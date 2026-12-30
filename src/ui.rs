use crate::{
    graphics::{Camera, Renderer, SIDE},
    library::*,
};
use std::{
    ffi::OsString,
    mem::size_of,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    time::Instant,
};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};
const TILE: i32 = 152;
const CLOSE_W: i32 = 48;
const HEADER_H: i32 = 42;

fn close_rect(w: i32) -> RECT {
    rect(w - CLOSE_W, 0, CLOSE_W, HEADER_H)
}
fn over_close(w: i32, x: i32, y: i32) -> bool {
    let r = close_rect(w);
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}
unsafe fn draw_close(dc: HDC, w: i32, hover: bool) {
    fill(dc, close_rect(w), if hover { 0x606060 } else { 0x303030 });
    let pen = CreatePen(PS_SOLID, 2, COLORREF(0xffffff));
    let old = SelectObject(dc, pen);
    let (x, y) = (w - CLOSE_W / 2, HEADER_H / 2);
    for d in [-7, 7] {
        let _ = MoveToEx(dc, x - 7, y - d, None);
        let _ = LineTo(dc, x + 7, y + d);
    }
    SelectObject(dc, old);
    let _ = DeleteObject(pen);
}
const TOP: i32 = 82;
const BOTTOM: i32 = TOP + 165;
const WM_MOUSELEAVE: u32 = 0x2a3;
pub unsafe fn pick(hwnd: HWND) -> Option<PathBuf> {
    let mut file = [0u16; 32768];
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as _,
        hwndOwner: hwnd,
        lpstrFilter: w!("Модели  (*.fbx, *.obj, *.glb, *.gltf)\0*.fbx;*.obj;*.glb;*.gltf\0"),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as _,
        Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER | OFN_DONTADDTORECENT,
        ..Default::default()
    };
    let ok = GetOpenFileNameW(&mut ofn).as_bool();
    // The modal dialog may already have dispatched our worker notifications.
    if !hwnd.is_invalid() {
        let _ = PostMessageW(hwnd, DONE, WPARAM(0), LPARAM(0));
    }
    if !ok {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(
        &file[..file.iter().position(|v| *v == 0)?],
    )))
}
fn name(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
unsafe fn fill(dc: HDC, r: RECT, c: u32) {
    let b = CreateSolidBrush(COLORREF(c));
    FillRect(dc, &r, b);
    let _ = DeleteObject(b);
}
unsafe fn text(dc: HDC, mut r: RECT, s: &str, center: bool, bright: bool) {
    let mut utf: Vec<_> = s.encode_utf16().collect();
    SetTextColor(dc, COLORREF(if bright { 0xffffff } else { 0xbcbcbc }));
    DrawTextW(
        dc,
        &mut utf,
        &mut r,
        DT_VCENTER
            | DT_SINGLELINE
            | DT_NOPREFIX
            | DT_END_ELLIPSIS
            | if center { DT_CENTER } else { DT_LEFT },
    );
}
struct View {
    hwnd: HWND,
    lib: Library,
    dir: PathBuf,
    dirs: Vec<PathBuf>,
    idx: usize,
    dir_start: usize,
    start: usize,
    direction: isize,
    panel: bool,
    hover: (i32, i32),
    full: bool,
    counts: bool,
    textures: bool,
    cam: Camera,
    drag: u32,
    last: (i32, i32),
    w: i32,
    h: i32,
    wheel: i32,
    trace: bool,
    epoch: Instant,
    pending: Option<(Instant, bool)>,
    font: HFONT,
}
impl View {
    fn visible(&self) -> std::ops::Range<usize> {
        self.start..if self.panel {
            self.start + ((self.w + TILE - 1) / TILE) as usize
        } else {
            self.start
        }
    }
    fn plan(&mut self) {
        self.lib.plan(self.idx, self.direction, self.visible())
    }
    unsafe fn folder(&mut self, path: PathBuf) {
        let dir = if path.is_dir() {
            path.clone()
        } else {
            path.parent().unwrap_or(&path).to_owned()
        };
        let (files, dirs) = list(&dir);
        let selected = path.to_string_lossy().to_lowercase();
        let idx = files
            .iter()
            .position(|p| p == &path || p.to_string_lossy().to_lowercase() == selected)
            .unwrap_or(0);
        self.lib.reset(files);
        self.dirs = dirs;
        self.dir = dir;
        self.dir_start = 0;
        self.start = 0;
        self.select(idx, 1);
    }
    unsafe fn select(&mut self, idx: usize, dir: isize) {
        self.pending = Some((Instant::now(), self.lib.get(idx).is_some()));
        self.idx = idx;
        self.direction = dir;
        self.cam = Camera::default();
        let cols = (self.w / TILE).max(1) as usize;
        if idx < self.start || idx >= self.start + cols {
            self.start = idx
                .saturating_sub(cols / 2)
                .min(self.lib.files.len().saturating_sub(cols));
        }
        self.plan();
        let title = if let Some(p) = self.lib.files.get(idx) {
            format!("{}  —  StoneMesh Viewer", name(p))
        } else {
            "StoneMesh Viewer".to_owned()
        };
        let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
        if self.trace {
            eprintln!(
                "target {} {} {}",
                self.epoch.elapsed().as_micros(),
                idx,
                self.lib.get(idx).is_some()
            )
        }
    }
    unsafe fn step(&mut self, dir: isize) {
        if !self.lib.files.is_empty() {
            let i = (self.idx as isize + dir).rem_euclid(self.lib.files.len() as isize);
            self.select(i as usize, dir.signum())
        }
    }
    unsafe fn toggle(&mut self) {
        self.full = !self.full;
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(
            MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST),
            &mut info,
        );
        let (style, r) = if self.full {
            (WS_POPUP, info.rcMonitor)
        } else {
            let mut r = info.rcWork;
            let dx = (r.right - r.left) / 8;
            let dy = (r.bottom - r.top) / 8;
            r.left += dx;
            r.top += dy;
            r.right -= dx;
            r.bottom -= dy;
            (WS_OVERLAPPEDWINDOW, r)
        };
        SetWindowLongPtrW(self.hwnd, GWL_STYLE, (style | WS_VISIBLE).0 as _);
        let _ = SetWindowPos(
            self.hwnd,
            HWND_TOP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
    }
    unsafe fn paint(&self, dc: HDC) {
        let old = SelectObject(dc, self.font);
        SetBkMode(dc, TRANSPARENT);
        let (w, h) = (self.w, self.h);
        let status = match self.lib.get(self.idx) {
            Some(Ok(s)) => {
                if self.counts {
                    fill(dc, rect(15, h - 56, 640.min(w - 30), 40), 0x161616);
                    text(dc, rect(27, h - 56, w - 48, 40), &s.stats, false, true)
                }
                None
            }
            Some(Err(e)) => Some(format!(
                "{}    /    Не удалось открыть модель    ·    {}",
                name(&self.lib.files[self.idx]),
                e
            )),
            None if self.lib.files.is_empty() => {
                Some("Нет моделей в папке. Открыть файл — Ctrl+O".to_owned())
            }
            None => Some(format!("Загрузка     {}", name(&self.lib.files[self.idx]))),
        };
        if let Some(s) = status {
            fill(dc, rect(0, 0, w, h), 0);
            text(dc, rect(20, h / 2 - 24, w - 40, 48), &s, true, true)
        }
        if self.panel {
            fill(dc, rect(0, 0, w, BOTTOM), 0x181818);
            let (mx, my) = self.hover;
            for (x, label) in [(8, "↑  Вверх"), (108, "Открыть…")] {
                fill(
                    dc,
                    rect(x, 6, 94, 32),
                    if (x..x + 94).contains(&mx) && my < 42 {
                        0x505050
                    } else {
                        0x303030
                    },
                );
                text(dc, rect(x, 6, 94, 32), label, true, true);
            }
            text(
                dc,
                rect(220, 2, w - 365 - CLOSE_W, 40),
                &self.dir.to_string_lossy(),
                false,
                true,
            );
            text(
                dc,
                rect(w - 140 - CLOSE_W, 2, 130, 40),
                &format!(
                    "{}  /  {}",
                    (self.idx + 1).min(self.lib.files.len()),
                    self.lib.files.len()
                ),
                true,
                false,
            );
            draw_close(dc, w, over_close(w, mx, my));
            if self.dirs.is_empty() {
                text(
                    dc,
                    rect(16, 43, w - 20, 32),
                    "Нет вложенных папок",
                    false,
                    false,
                )
            }
            for (i, p) in self
                .dirs
                .iter()
                .skip(self.dir_start)
                .take(((self.w + TILE - 1) / TILE) as usize)
                .enumerate()
            {
                let x = i as i32 * TILE;
                let over = (x..x + TILE).contains(&mx) && (42..TOP).contains(&my);
                fill(
                    dc,
                    rect(x + 6, 45, TILE - 8, 30),
                    if over { 0x454545 } else { 0x242424 },
                );
                text(
                    dc,
                    rect(x + 14, 45, TILE - 24, 30),
                    &format!("›  {}", name(p)),
                    false,
                    over,
                );
            }
            for i in self.visible().take_while(|i| *i < self.lib.files.len()) {
                let x = (i - self.start) as i32 * TILE;
                let selected = i == self.idx;
                let over = (x..x + TILE).contains(&mx) && my >= TOP;
                fill(
                    dc,
                    rect(x + 5, TOP, TILE - 7, 153),
                    if selected {
                        0xffffff
                    } else if over {
                        0x777777
                    } else {
                        0x303030
                    },
                );
                fill(
                    dc,
                    rect(x + 7, TOP + 2, TILE - 11, 149),
                    if selected { 0x383838 } else { 0x101010 },
                );
                let side = SIDE as i32;
                if let Some(v) = self.lib.thumbs.get(&i).filter(|v| !v.is_empty()) {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: size_of::<BITMAPINFOHEADER>() as _,
                            biWidth: side,
                            biHeight: -side,
                            biPlanes: 1,
                            biBitCount: 32,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    StretchDIBits(
                        dc,
                        x + (TILE - side) / 2,
                        TOP + 5,
                        side,
                        side,
                        0,
                        0,
                        side,
                        side,
                        Some(v.as_ptr().cast()),
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                } else {
                    text(
                        dc,
                        rect(x, TOP, TILE, side),
                        if self.lib.thumbs.contains_key(&i) {
                            "×"
                        } else {
                            "…"
                        },
                        true,
                        false,
                    )
                }
                text(
                    dc,
                    rect(x + 13, TOP + 116, TILE - 24, 33),
                    &name(&self.lib.files[i]),
                    true,
                    selected || over,
                );
            }
        }
        SelectObject(dc, old);
    }
    unsafe fn event(&mut self, msg: &MSG) -> bool {
        let (x, y) = (
            msg.lParam.0 as i16 as i32,
            (msg.lParam.0 >> 16) as i16 as i32,
        );
        let key = msg.wParam.0 as u16;
        match msg.message {
            DONE => {
                let mut redraw = false;
                for (i, ms, full) in self.lib.accept(self.idx) {
                    if self.trace {
                        eprintln!(
                            "loaded {} {i} {ms:.3} {full} {}",
                            self.epoch.elapsed().as_micros(),
                            self.lib.bytes
                        )
                    }
                    redraw |= (full && i == self.idx) || self.visible().contains(&i);
                }
                if self.trace && self.lib.idle() {
                    eprintln!("idle {}", self.epoch.elapsed().as_micros())
                }
                return redraw;
            }
            WM_KEYDOWN => {
                let first = msg.lParam.0 & (1 << 30) == 0;
                match key {
                    27 => PostQuitMessage(0),
                    37 => self.step(-1),
                    39 => self.step(1),
                    67 if first => self.counts = !self.counts,
                    86 if first => self.textures = !self.textures,
                    79 if first && GetKeyState(17) < 0 => {
                        if let Some(p) = pick(self.hwnd) {
                            self.folder(p)
                        }
                    }
                    _ => return false,
                }
            }
            WM_LBUTTONDBLCLK if !self.panel => self.toggle(),
            WM_LBUTTONDOWN if self.panel => {
                if over_close(self.w, x, y) {
                    PostQuitMessage(0);
                    return false;
                }
                if y < HEADER_H {
                    if (8..102).contains(&x) {
                        if let Some(dir) = self.dir.parent() {
                            self.folder(dir.to_owned())
                        }
                    } else if (108..202).contains(&x) {
                        if let Some(p) = pick(self.hwnd) {
                            self.folder(p)
                        }
                    }
                } else if y < TOP {
                    if let Some(dir) = self.dirs.get(self.dir_start + (x / TILE) as usize) {
                        self.folder(dir.clone())
                    }
                } else {
                    let i = self.start + (x / TILE) as usize;
                    if i < self.lib.files.len() {
                        self.select(i, if i < self.idx { -1 } else { 1 })
                    }
                }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN if !self.panel => {
                self.drag = msg.message;
                self.last = (x, y);
                SetCapture(self.hwnd);
                return false;
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_CANCELMODE | WM_CAPTURECHANGED => {
                self.drag = 0;
                let _ = ReleaseCapture();
                return false;
            }
            WM_MOUSEMOVE => {
                self.hover = (x, y);
                if self.drag != 0 {
                    let (dx, dy) = ((x - self.last.0) as f32, (y - self.last.1) as f32);
                    self.last = (x, y);
                    if self.drag == WM_LBUTTONDOWN {
                        self.cam.yaw -= dx * 0.009;
                        self.cam.pitch += dy * 0.009;
                    } else {
                        self.cam.x += dx * 2. / self.w as f32;
                        self.cam.y -= dy * 2. / self.h as f32;
                    }
                } else {
                    let show = y < 7 || (self.panel && y < BOTTOM);
                    if show != self.panel {
                        self.panel = show;
                        self.plan();
                        let mut cursor = POINT::default();
                        if show
                            && GetCursorPos(&mut cursor).is_ok()
                            && WindowFromPoint(cursor) == self.hwnd
                        {
                            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                                dwFlags: TME_LEAVE,
                                hwndTrack: self.hwnd,
                                ..Default::default()
                            });
                        }
                    } else if !show {
                        return false;
                    }
                }
            }
            WM_MOUSELEAVE if self.panel => {
                self.panel = false;
                self.plan()
            }
            WM_MOUSEWHEEL => {
                self.wheel += (msg.wParam.0 >> 16) as i16 as i32;
                let n = self.wheel / 120;
                self.wheel %= 120;
                if n == 0 {
                    return false;
                }
                if self.panel {
                    let cols = (self.w / TILE).max(1) as usize;
                    let scroll = |v: usize, len: usize| {
                        (v as i32 - n * 2).clamp(0, len.saturating_sub(cols) as i32) as usize
                    };
                    if self.hover.1 < TOP {
                        self.dir_start = scroll(self.dir_start, self.dirs.len())
                    } else {
                        self.start = scroll(self.start, self.lib.files.len());
                        self.plan()
                    }
                } else if key & 8 != 0 {
                    self.cam.zoom = (self.cam.zoom * 1.14f32.powi(n)).clamp(0.03, 80.)
                } else {
                    self.step(-n as isize)
                }
            }
            WM_PAINT => {
                let _ = ValidateRect(self.hwnd, None);
            }
            _ => {
                let _ = TranslateMessage(msg);
                DispatchMessageW(msg);
                return false;
            }
        }
        true
    }
}
pub unsafe fn run(hwnd: HWND, path: PathBuf) -> Result<()> {
    let epoch = Instant::now();
    let mut renderer = Renderer::new(hwnd)?;
    let mut view = View {
        hwnd,
        lib: Library::new(&renderer.device, hwnd),
        dir: PathBuf::new(),
        dirs: vec![],
        idx: 0,
        dir_start: 0,
        start: 0,
        direction: 1,
        panel: false,
        hover: (-1, -1),
        full: false,
        counts: false,
        textures: true,
        cam: Camera::default(),
        drag: 0,
        last: (0, 0),
        w: 1000,
        h: 700,
        wheel: 0,
        trace: std::env::var_os("STONEMESH_TRACE").is_some(),
        epoch,
        pending: None,
        font: CreateFontW(-17, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI")),
    };
    view.toggle();
    let _ = SetForegroundWindow(hwnd);
    view.folder(path);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
        if !view.event(&msg) {
            continue;
        }
        // Apply every step but skip obsolete draws when key repeat outruns Present.
        if view.pending.is_some() {
            let mut next = MSG::default();
            if PeekMessageW(&mut next, hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_NOREMOVE).as_bool()
                && next.message == WM_KEYDOWN
                && matches!(next.wParam.0, 37 | 39)
            {
                continue;
            }
        }
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r)?;
        if r.right <= 0 || r.bottom <= 0 {
            continue;
        }
        if view.w != r.right {
            view.w = r.right;
            view.plan()
        }
        view.h = r.bottom;
        let item = view.lib.get(view.idx);
        let scene = item.and_then(|s| s.as_ref().ok());
        renderer.draw(
            (view.w as _, view.h as _),
            scene,
            view.cam,
            view.textures,
            view.panel || view.counts || scene.is_none(),
            |dc| view.paint(dc),
        )?;
        if item.is_some() {
            if let Some((start, hit)) = view.pending.take() {
                if view.trace {
                    eprintln!(
                        "shown {} {} {} {:.3} {} {}",
                        epoch.elapsed().as_micros(),
                        view.idx,
                        hit,
                        start.elapsed().as_secs_f64() * 1000.,
                        scene.is_some(),
                        view.lib.bytes
                    )
                }
            }
        }
    }
    let _ = DeleteObject(view.font);
    Ok(())
}
