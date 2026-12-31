// Contact-sheet composition for the MCP server: WIC decode/encode + GDI labels.
use std::ptr::{null, null_mut};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::{Gdi::*, Imaging::*},
        System::Com::{StructuredStorage::CreateStreamOnHGlobal, *},
    },
};

pub struct Tile {
    pub title: String,
    pub subtitle: String,
    pub png: Option<Vec<u8>>,
    pub error: Option<String>,
}

#[derive(Clone, Copy)]
pub struct Options {
    pub columns: u32,
    pub tile_w: u32,
    pub tile_h: u32,
    pub label_h: u32,
    pub gap: u32,
    pub padding: u32,
}

impl Options {
    pub fn actual_columns(&self, count: usize) -> u32 {
        self.columns.clamp(1, 12).min(count.max(1) as u32)
    }
    pub fn grid_size(&self, count: usize) -> (u32, u32) {
        if count == 0 {
            return (self.padding * 2, self.padding * 2);
        }
        let columns = self.actual_columns(count);
        let rows = (count as u32).div_ceil(columns);
        let cell_h = self.tile_h + self.label_h;
        (
            self.padding * 2
                + columns * self.tile_w
                + (columns - 1) * self.gap,
            self.padding * 2 + rows * cell_h + (rows - 1) * self.gap,
        )
    }
    pub fn cell_origin(&self, index: usize, count: usize) -> (i32, i32) {
        let columns = self.actual_columns(count);
        let col = index as u32 % columns;
        let row = index as u32 / columns;
        let cell_h = self.tile_h + self.label_h;
        (
            (self.padding + col * (self.tile_w + self.gap)) as i32,
            (self.padding + row * (cell_h + self.gap)) as i32,
        )
    }
}

unsafe fn decode_png(data: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let stream = factory.CreateStream()?;
    stream.InitializeFromMemory(data)?;
    let decoder =
        factory.CreateDecoderFromStream(&stream, null(), WICDecodeMetadataCacheOnDemand)?;
    let frame = decoder.GetFrame(0)?;
    let (mut w, mut h) = (0u32, 0u32);
    frame.GetSize(&mut w, &mut h)?;
    if w == 0 || h == 0 || w as u64 * h as u64 > 16_777_216 {
        return Err(Error::from(E_INVALIDARG));
    }
    let source: IWICBitmapSource = frame.cast()?;
    let converted = WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &source)?;
    let mut rgba = vec![0u8; w as usize * h as usize * 4];
    converted.CopyPixels(null(), w * 4, &mut rgba)?;
    Ok((w, h, rgba))
}

unsafe fn encode_png(w: u32, h: u32, pixels: &[u8]) -> Result<Vec<u8>> {
    if w == 0 || h == 0 || pixels.len() != (w as usize * h as usize * 4) {
        return Err(E_INVALIDARG.into());
    }
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let stream = factory.CreateStream()?;
    let memory = CreateStreamOnHGlobal(None, TRUE)?;
    stream.InitializeFromIStream(&memory)?;
    let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, null())?;
    encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
    let (mut frame, mut bag) = (None, None);
    encoder.CreateNewFrame(&mut frame, &mut bag)?;
    let frame = frame.unwrap();
    frame.Initialize(None::<&windows::Win32::System::Com::StructuredStorage::IPropertyBag2>)?;
    frame.SetSize(w, h)?;
    let mut format = GUID_WICPixelFormat32bppRGBA;
    frame.SetPixelFormat(&mut format)?;
    let (converted, stride): (Option<Vec<u8>>, u32) =
        if format == GUID_WICPixelFormat32bppBGRA {
            let mut data = Vec::with_capacity(pixels.len());
            for px in pixels.chunks_exact(4) {
                data.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
            (Some(data), w * 4)
        } else if format == GUID_WICPixelFormat24bppBGR || format == GUID_WICPixelFormat24bppRGB {
            let mut data = Vec::with_capacity(w as usize * h as usize * 3);
            let bgr = format == GUID_WICPixelFormat24bppBGR;
            for px in pixels.chunks_exact(4) {
                if bgr {
                    data.extend_from_slice(&[px[2], px[1], px[0]]);
                } else {
                    data.extend_from_slice(&[px[0], px[1], px[2]]);
                }
            }
            (Some(data), w * 3)
        } else {
            (None, w * 4)
        };
    let data = converted.as_deref().unwrap_or(pixels);
    frame.WritePixels(h, stride, data)?;
    frame.Commit()?;
    encoder.Commit()?;
    let mut end = 0u64;
    memory.Seek(0, STREAM_SEEK_END, Some(&mut end))?;
    memory.Seek(0, STREAM_SEEK_SET, None)?;
    if end > u32::MAX as u64 {
        return Err(E_OUTOFMEMORY.into());
    }
    let mut png = vec![0u8; end as usize];
    let mut read = 0u32;
    memory
        .Read(png.as_mut_ptr().cast(), end as u32, Some(&mut read))
        .ok()?;
    png.truncate(read as usize);
    Ok(png)
}

unsafe fn fill_rect_bgra(
    bits: *mut u8,
    stride: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bgra: [u8; 4],
) {
    for row in y..y + h {
        for col in x..x + w {
            let offset = row as usize * stride + col as usize * 4;
            *bits.add(offset) = bgra[0];
            *bits.add(offset + 1) = bgra[1];
            *bits.add(offset + 2) = bgra[2];
            *bits.add(offset + 3) = bgra[3];
        }
    }
}

unsafe fn draw_label(dc: HDC, rect: RECT, text: &str, color: u32) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut bounds = rect;
    SetTextColor(dc, COLORREF(color));
    DrawTextW(
        dc,
        &mut wide,
        &mut bounds,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
}

unsafe fn compose_inner(tiles: &[Tile], options: &Options) -> Result<Vec<u8>> {
    let count = tiles.len();
    let (sheet_w, sheet_h) = options.grid_size(count);
    if sheet_w == 0 || sheet_h == 0 || sheet_w as u64 * sheet_h as u64 > 64_000_000 {
        return Err(Error::new(
            E_INVALIDARG,
            format!("contact sheet would be too large: {sheet_w}x{sheet_h}"),
        ));
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: sheet_w as i32,
            biHeight: -(sheet_h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = null_mut();
    let bitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
    if bits.is_null() {
        let _ = DeleteObject(bitmap);
        return Err(Error::from(E_INVALIDARG));
    }
    let stride = sheet_w as usize * 4;
    let pixels = bits as *mut u8;
    fill_rect_bgra(
        pixels,
        stride,
        0,
        0,
        sheet_w as i32,
        sheet_h as i32,
        [0x10, 0x10, 0x10, 0xff],
    );
    for (index, tile) in tiles.iter().enumerate() {
        let (cx, cy) = options.cell_origin(index, count);
        let tw = options.tile_w as i32;
        let th = options.tile_h as i32;
        let lh = options.label_h as i32;
        let label_bg = if tile.error.is_some() {
            fill_rect_bgra(pixels, stride, cx, cy, tw, th, [0x14, 0x18, 0x30, 0xff]);
            [0x18, 0x12, 0x2c, 0xff]
        } else {
            fill_rect_bgra(pixels, stride, cx, cy, tw, th, [0x00, 0x00, 0x00, 0xff]);
            [0x18, 0x18, 0x18, 0xff]
        };
        fill_rect_bgra(pixels, stride, cx, cy + th, tw, lh, label_bg);
        if let (Some(png), None) = (&tile.png, &tile.error) {
            match decode_png(png) {
                Ok((w, h, rgba)) => {
                    let w = w as i32;
                    let h = h as i32;
                    let copy_w = w.min(tw);
                    let copy_h = h.min(th);
                    let ox = cx + (tw - copy_w) / 2;
                    let oy = cy + (th - copy_h) / 2;
                    for row in 0..copy_h {
                        for col in 0..copy_w {
                            let src = (row as usize * w as usize + col as usize) * 4;
                            let dst = (oy + row) as usize * stride + (ox + col) as usize * 4;
                            *pixels.add(dst) = rgba[src + 2];
                            *pixels.add(dst + 1) = rgba[src + 1];
                            *pixels.add(dst + 2) = rgba[src];
                            *pixels.add(dst + 3) = 0xff;
                        }
                    }
                }
                Err(error) => {
                    fill_rect_bgra(pixels, stride, cx, cy, tw, th, [0x14, 0x18, 0x30, 0xff]);
                    let _ = error;
                }
            }
        }
    }

    let dc = CreateCompatibleDC(None);
    let old_bitmap = SelectObject(dc, bitmap);
    SetBkMode(dc, TRANSPARENT);
    let title_font = CreateFontW(-15, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI"));
    let sub_font = CreateFontW(-13, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI"));
    for (index, tile) in tiles.iter().enumerate() {
        let (cx, cy) = options.cell_origin(index, count);
        let tw = options.tile_w as i32;
        let top = cy + options.tile_h as i32;
        let lh = options.label_h as i32;
        let title_rect = RECT {
            left: cx + 8,
            top,
            right: cx + tw - 8,
            bottom: top + lh / 2 + 2,
        };
        let sub_rect = RECT {
            left: cx + 8,
            top: top + lh / 2 - 2,
            right: cx + tw - 8,
            bottom: top + lh,
        };
        let old_font = SelectObject(dc, title_font);
        draw_label(
            dc,
            title_rect,
            &tile.title,
            if tile.error.is_some() { 0x008080ff } else { 0x00f0f0f0 },
        );
        SelectObject(dc, sub_font);
        draw_label(
            dc,
            sub_rect,
            &tile.subtitle,
            if tile.error.is_some() { 0x009090e0 } else { 0x00b8b8b8 },
        );
        SelectObject(dc, old_font);
    }
    let _ = SelectObject(dc, old_bitmap);
    let _ = GdiFlush();
    let _ = DeleteObject(title_font);
    let _ = DeleteObject(sub_font);
    let _ = DeleteDC(dc);

    let mut rgba = vec![0u8; sheet_w as usize * sheet_h as usize * 4];
    for row in 0..sheet_h as usize {
        for col in 0..sheet_w as usize {
            let src = row * stride + col * 4;
            let dst = (row * sheet_w as usize + col) * 4;
            let b = *pixels.add(src);
            let g = *pixels.add(src + 1);
            let r = *pixels.add(src + 2);
            rgba[dst] = r;
            rgba[dst + 1] = g;
            rgba[dst + 2] = b;
            rgba[dst + 3] = 0xff;
        }
    }
    let _ = DeleteObject(bitmap);
    encode_png(sheet_w, sheet_h, &rgba)
}

pub fn compose(tiles: &[Tile], options: &Options) -> std::result::Result<Vec<u8>, String> {
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let result = unsafe { compose_inner(tiles, options) }.map_err(|error| error.to_string());
    if initialized {
        unsafe { CoUninitialize() };
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> Options {
        Options {
            columns: 4,
            tile_w: 256,
            tile_h: 256,
            label_h: 44,
            gap: 12,
            padding: 12,
        }
    }

    #[test]
    fn grid_layout_accounts_for_padding_gaps_and_labels() {
        let options = opts();
        assert_eq!(options.grid_size(1), (12 * 2 + 256, 12 * 2 + 256 + 44));
        assert_eq!(options.grid_size(5), (12 * 2 + 4 * 256 + 3 * 12, 12 * 2 + 2 * 300 + 12));
        assert_eq!(options.cell_origin(0, 5), (12, 12));
        assert_eq!(options.cell_origin(4, 5), (12, 12 + 300 + 12));
        let narrow = Options { columns: 6, ..options };
        assert_eq!(narrow.actual_columns(2), 2);
        assert_eq!(narrow.grid_size(2), (12 * 2 + 2 * 256 + 12, 12 * 2 + 256 + 44));
    }

    #[test]
    fn composes_error_tiles_into_png() {
        let tiles = vec![
            Tile {
                title: "broken.fbx".into(),
                subtitle: "parse error".into(),
                png: None,
                error: Some("parse error".into()),
            },
            Tile {
                title: "ok.obj".into(),
                subtitle: "12 triangles".into(),
                png: None,
                error: Some("render error".into()),
            },
        ];
        let png = compose(&tiles, &opts()).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        unsafe {
            let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let (w, h, _) = decode_png(&png).unwrap();
            if initialized {
                CoUninitialize();
            }
            let (expected_w, expected_h) = opts().grid_size(2);
            assert_eq!((w, h), (expected_w, expected_h));
        }
    }
}
