#![windows_subsystem = "windows"]
mod fbx;
mod fbx_compat;
mod gltf_loader;
mod graphics;
mod i18n;
mod library;
mod model;
mod obj;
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
    let Some(path) = std::env::args_os()
        .nth(1)
        .map(std::path::PathBuf::from)
        .or_else(|| ui::pick(HWND::default()))
    else {
        return Ok(());
    };
    let path = std::path::absolute(&path).unwrap_or(path);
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
    ui::run(hwnd, path)
}
fn main() {
    unsafe {
        if let Err(e) = start() {
            eprintln!("{e}");
            MessageBoxW(
                None,
                &HSTRING::from(e.to_string()),
                w!("StoneMesh Viewer"),
                MB_ICONERROR,
            );
        }
    }
}
