#![windows_subsystem = "windows"]
mod api;
mod blender;
mod browser;
mod compare;
mod fbx;
mod fbx_compat;
mod gif_export;
mod gltf_loader;
mod gltf_rig;
mod graphics;
mod hotkeys;
mod i18n;
mod json;
mod library;
mod model;
mod obj;
mod refs;
mod rename_ui;
mod report;
mod rig;
mod rig_ui;
mod settings;
mod settings_ui;
mod shell;
mod ui;
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{Com::*, LibraryLoader::*},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
};
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if l.0 != 0 {
                let r = &*(l.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}
unsafe fn start() -> Result<()> {
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    settings::init();
    let options = api::parse_args(std::env::args_os().skip(1))
        .map_err(|error| Error::new(E_INVALIDARG, error))?;
    let path = options.path.or_else(|| {
        if options.port.is_none() && !options.stdio {
            ui::pick(HWND::default())
        } else {
            None
        }
    });
    let path = path.map(|path| std::path::absolute(&path).unwrap_or(path));
    let instance: HINSTANCE = GetModuleHandleW(None)?.into();
    let class = w!("StoneMeshViewer");
    // Resource 1 is the multi-size icon group in assets/StoneMeshViewer.rc.
    let load_icon = |width, height| -> Result<HICON> {
        let handle = LoadImageW(
            instance,
            PCWSTR(std::ptr::without_provenance(1)),
            IMAGE_ICON,
            GetSystemMetrics(width),
            GetSystemMetrics(height),
            LR_SHARED,
        )?;
        Ok(HICON(handle.0))
    };
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        hIcon: load_icon(SM_CXICON, SM_CYICON)?,
        hIconSm: load_icon(SM_CXSMICON, SM_CYSMICON)?,
        lpfnWndProc: Some(proc),
        hInstance: instance,
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
        ..Default::default()
    };
    if RegisterClassExW(&wc) == 0 {
        return Err(Error::from_win32());
    }
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        class,
        w!("StoneMesh Viewer"),
        WS_POPUP,
        0,
        0,
        800,
        600,
        None,
        None,
        instance,
        None,
    )?;
    ui::run(hwnd, path, options.port, options.headless, options.stdio)
}
fn main() {
    let headless = std::env::args_os().skip(1).any(|arg| arg == "--headless");
    unsafe {
        if let Err(e) = start() {
            eprintln!("{e}");
            if headless {
                std::process::exit(1);
            }
            MessageBoxW(
                None,
                &HSTRING::from(e.to_string()),
                w!("StoneMesh Viewer"),
                MB_ICONERROR,
            );
        }
    }
}
