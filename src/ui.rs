use crate::{
    graphics::{Camera, Renderer, SIDE},
    i18n::Lang,
    library::*,
    settings,
    settings_ui::{self, CHANGED},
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
const GEAR_W: i32 = 42;
const HEADER_H: i32 = 42;
const COUNTER_W: i32 = 130;

fn close_rect(w: i32) -> RECT {
    rect(w - CLOSE_W, 0, CLOSE_W, HEADER_H)
}
fn gear_rect(w: i32) -> RECT {
    rect(w - CLOSE_W - GEAR_W, 0, GEAR_W, HEADER_H)
}
fn over_close(w: i32, x: i32, y: i32) -> bool {
    let r = close_rect(w);
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}
fn over_gear(w: i32, x: i32, y: i32) -> bool {
    let r = gear_rect(w);
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}
fn counter_x(w: i32) -> i32 {
    w - CLOSE_W - GEAR_W - 8 - COUNTER_W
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
unsafe fn draw_gear(dc: HDC, w: i32, hover: bool) {
    let r = gear_rect(w);
    let background = if hover { 0x383838 } else { 0x181818 };
    if hover {
        fill(dc, r, background);
    }
    let foreground = if hover { 0xffffff } else { 0xbcbcbc };
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let mut points = [POINT::default(); 32];
    let step = std::f32::consts::TAU / 8.;
    for tooth in 0..8 {
        let center = tooth as f32 * step + step * 0.5;
        let shape = [(-0.30, 6.2), (-0.18, 9.2), (0.18, 9.2), (0.30, 6.2)];
        for (corner, (offset, radius)) in shape.into_iter().enumerate() {
            let angle = center + offset * step;
            points[tooth * 4 + corner] = POINT {
                x: cx + (angle.cos() * radius).round() as i32,
                y: cy + (angle.sin() * radius).round() as i32,
            };
        }
    }
    let pen = CreatePen(PS_SOLID, 1, COLORREF(foreground));
    let brush = CreateSolidBrush(COLORREF(foreground));
    let old_pen = SelectObject(dc, pen);
    let old_brush = SelectObject(dc, brush);
    let _ = Polygon(dc, &points);
    let hole_pen = CreatePen(PS_SOLID, 1, COLORREF(background));
    let hole_brush = CreateSolidBrush(COLORREF(background));
    let old_hole_pen = SelectObject(dc, hole_pen);
    let old_hole_brush = SelectObject(dc, hole_brush);
    let _ = Ellipse(dc, cx - 3, cy - 3, cx + 4, cy + 4);
    SelectObject(dc, old_hole_pen);
    SelectObject(dc, old_hole_brush);
    let _ = DeleteObject(hole_pen);
    let _ = DeleteObject(hole_brush);
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    let _ = DeleteObject(pen);
    let _ = DeleteObject(brush);
}
const TOP: i32 = 82;
const BOTTOM: i32 = TOP + 165;
const WM_MOUSELEAVE: u32 = 0x2a3;
pub unsafe fn pick(hwnd: HWND) -> Option<PathBuf> {
    let mut file = [0u16; 32768];
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as _,
        hwndOwner: hwnd,
        lpstrFilter: Lang::current().filter(),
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
    edges: bool,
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
    lang: Lang,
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
    fn save_view_settings(&self) {
        settings::update(|s| {
            s.edges = self.edges;
            s.textures = self.textures;
        });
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
                let stats = self.lang.stats(s.faces, s.quads, s.triangles);
                text(dc, rect(6, h - 27, w - 6, 26), &stats, false, true);
                None
            }
            Some(Err(e)) => Some(
                self.lang
                    .failed_to_open(&name(&self.lib.files[self.idx]), e),
            ),
            None if self.lib.files.is_empty() => Some(self.lang.no_models().to_owned()),
            None => Some(self.lang.loading(&name(&self.lib.files[self.idx]))),
        };
        if let Some(s) = status {
            fill(dc, rect(0, 0, w, h), 0);
            text(dc, rect(20, h / 2 - 24, w - 40, 48), &s, true, true)
        }
        if self.panel {
            fill(dc, rect(0, 0, w, BOTTOM), 0x181818);
            let (mx, my) = self.hover;
            for (x, label) in [(8, self.lang.up()), (108, self.lang.open())] {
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
            let counter_x = counter_x(w);
            text(
                dc,
                rect(220, 2, (counter_x - 8 - 220).max(0), 40),
                &self.dir.to_string_lossy(),
                false,
                true,
            );
            text(
                dc,
                rect(counter_x, 2, COUNTER_W, 40),
                &format!(
                    "{}  /  {}",
                    (self.idx + 1).min(self.lib.files.len()),
                    self.lib.files.len()
                ),
                true,
                false,
            );
            draw_gear(dc, w, over_gear(w, mx, my));
            draw_close(dc, w, over_close(w, mx, my));
            if self.dirs.is_empty() {
                text(
                    dc,
                    rect(16, 43, w - 20, 32),
                    self.lang.no_subfolders(),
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
        if msg.hwnd != self.hwnd {
            let _ = TranslateMessage(msg);
            DispatchMessageW(msg);
            return false;
        }
        let (x, y) = (
            msg.lParam.0 as i16 as i32,
            (msg.lParam.0 >> 16) as i16 as i32,
        );
        let key = msg.wParam.0 as u16;
        match msg.message {
            CHANGED => {
                let saved = settings::get();
                let previous_lang = self.lang;
                self.lang = Lang::current();
                self.edges = saved.edges;
                self.textures = saved.textures;
                if self.lang != previous_lang {
                    self.lib.clear_errors();
                    self.plan();
                }
                return true;
            }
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
                    67 if first => {
                        self.edges = !self.edges;
                        self.save_view_settings();
                    }
                    86 if first => {
                        self.textures = !self.textures;
                        self.save_view_settings();
                    }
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
                if over_gear(self.w, x, y) {
                    let _ = settings_ui::open(self.hwnd);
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
    let saved = settings::get();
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
        edges: saved.edges,
        textures: saved.textures,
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
        lang: Lang::current(),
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
            view.edges,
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
