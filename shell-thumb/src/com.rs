// Minimal in-proc COM server: IThumbnailProvider + IInitializeWithStream.
// It never loads external code or reads files directly; the Shell gives us an
// IStream. Default COM isolation (dllhost/prevhost) applies because registration
// never sets DisableProcessIsolation.
use crate::core::{self as thumb_core, Deadline, ThumbError};
use std::{ffi::c_void, io, ptr, sync::Mutex};
use windows::{
    core::{implement, Error, Interface, Result, GUID, HRESULT},
    Win32::{
        Foundation::{
            BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG,
            E_POINTER, HANDLE, S_FALSE,
        },
        Graphics::Gdi::{
            CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
            HBITMAP, HDC, RGBQUAD,
        },
        System::Com::{
            IClassFactory, IClassFactory_Impl, IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
        },
        UI::Shell::PropertiesSystem::{IInitializeWithStream, IInitializeWithStream_Impl},
        UI::Shell::{IThumbnailProvider, IThumbnailProvider_Impl, WTSAT_ARGB, WTS_ALPHATYPE},
    },
};

// Registration scripts use the same CLSID.
pub const CLSID_THUMB_PROVIDER: GUID = GUID::from_u128(0x7c4f3a52_9d61_4e2b_a8f4_5b2e6d1c9a70);
// Standard Shell thumbnail handler IID (HKCR\...\ShellEx key).
#[allow(dead_code)]
pub const IID_THUMBNAIL_PROVIDER: GUID = GUID::from_u128(0xe357fccd_a995_4576_b01f_234630154e96);

struct StreamReader<'a>(&'a IStream);

impl io::Read for StreamReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize) as u32;
        let mut read = 0u32;
        let hr = unsafe {
            self.0
                .Read(buf.as_mut_ptr().cast(), len, Some(&mut read as *mut u32))
        };
        if hr.is_err() {
            return Err(io::Error::other(format!(
                "IStream::Read failed: 0x{:08X}",
                hr.0 as u32
            )));
        }
        if read > len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IStream::Read reported more bytes than requested",
            ));
        }
        Ok(read as usize)
    }
}

fn thumbnail_from_stream(
    stream: &IStream,
    cx: u32,
) -> std::result::Result<thumb_core::Thumbnail, ThumbError> {
    let deadline = Deadline::after(thumb_core::TIME_LIMIT);
    let declared = unsafe {
        let mut stat = STATSTG::default();
        match stream.Stat(&mut stat, STATFLAG_NONAME) {
            Ok(()) => Some(stat.cbSize),
            Err(_) => None,
        }
    };
    // A legal shell file stream is seekable; always decode from the beginning.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.map_err(|_| ThumbError::Io)?;
    let mut reader = StreamReader(stream);
    let data = thumb_core::read_limited(&mut reader, declared, thumb_core::MAX_INPUT_BYTES, deadline)?;
    thumb_core::render_glb(&data, cx, deadline)
}

#[implement(IThumbnailProvider, IInitializeWithStream)]
#[derive(Default)]
struct ThumbProvider {
    stream: Mutex<Option<IStream>>,
}

impl IInitializeWithStream_Impl for ThumbProvider_Impl {
    fn Initialize(&self, pstream: Option<&IStream>, _grfmode: u32) -> Result<()> {
        let Some(stream) = pstream else {
            return Err(Error::from(E_INVALIDARG));
        };
        let mut slot = self.stream.lock().map_err(|_| Error::from(E_FAIL))?;
        if slot.is_some() {
            return Err(Error::from(E_FAIL));
        }
        // AddRef the shell-owned stream; we never write to it.
        *slot = Some(stream.clone());
        Ok(())
    }
}

impl IThumbnailProvider_Impl for ThumbProvider_Impl {
    fn GetThumbnail(
        &self,
        cx: u32,
        phbmp: *mut HBITMAP,
        pdwalpha: *mut WTS_ALPHATYPE,
    ) -> Result<()> {
        if phbmp.is_null() || pdwalpha.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *phbmp = HBITMAP::default();
            *pdwalpha = WTS_ALPHATYPE::default();
        }
        if cx == 0 {
            return Err(Error::from(E_INVALIDARG));
        }
        // One thumbnail per provider instance; the Shell creates a new instance per file.
        let mut guard = self.stream.lock().map_err(|_| Error::from(E_FAIL))?;
        let stream = guard.take().ok_or_else(|| Error::from(E_FAIL))?;
        drop(guard);
        // Any parse/render/timeout/limit failure returns HRESULT failure, so the
        // Shell keeps its ordinary icon fallback instead of caching a fake image.
        let thumbnail = thumbnail_from_stream(&stream, cx).map_err(|_| Error::from(E_FAIL))?;
        if thumbnail.bgra.len() != thumbnail.width as usize * thumbnail.height as usize * 4 {
            return Err(Error::from(E_FAIL));
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: thumbnail.width as i32,
                biHeight: -(thumbnail.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD::default()],
        };
        let mut bits: *mut c_void = ptr::null_mut();
        let hbmp = unsafe {
            CreateDIBSection(
                HDC::default(),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                HANDLE::default(),
                0,
            )
        }?;
        if bits.is_null() {
            unsafe {
                let _ = DeleteObject(hbmp);
            }
            return Err(Error::from(E_FAIL));
        }
        unsafe {
            ptr::copy_nonoverlapping(
                thumbnail.bgra.as_ptr(),
                bits.cast::<u8>(),
                thumbnail.bgra.len(),
            );
            *phbmp = hbmp;
            *pdwalpha = WTSAT_ARGB;
        }
        Ok(())
    }
}

#[implement(IClassFactory)]
struct ThumbFactory;

impl IClassFactory_Impl for ThumbFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Option<&windows::core::IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *ppvobject = ptr::null_mut();
        }
        if punkouter.is_some() {
            return Err(Error::from(CLASS_E_NOAGGREGATION));
        }
        let provider: windows::core::IUnknown = ThumbProvider::default().into();
        let hr = unsafe { provider.query(riid, ppvobject) };
        hr.ok()
    }

    fn LockServer(&self, _flock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// COM in-proc server entry point. Only our CLSID is served; all other classes fail.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = ptr::null_mut();
    if *rclsid != CLSID_THUMB_PROVIDER {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = ThumbFactory.into();
    factory.query(riid, ppv)
}

/// Keep the DLL loaded for the lifetime of the short-lived surrogate process.
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}
