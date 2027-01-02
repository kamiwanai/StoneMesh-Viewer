use crate::{
    api::{self, ApiEndpoint},
    blender,
    browser::{Browser, Edit as BrowserEdit, Layout as BrowserLayout, Sort, FORMATS},
    compare::{
        self, CompareError, CompareLimits, CompareOptions, CompareStatus, PixelRect, ViewComparison,
    },
    gif_export,
    graphics::{self, Camera, CommonFrame, ComparePasses, LineBatch, Renderer, Scene, SIDE},
    hotkeys::{Command, Key, Mode},
    i18n::{tr, tr_owned, Lang},
    json::Json,
    library::*,
    model, rename_ui,
    report::{self, Report, ReportRow, Verdict},
    rig, rig_ui, settings,
    settings_ui::{self, CHANGED},
    shell,
};
use std::{
    ffi::OsString,
    fmt::Write as _,
    mem::size_of,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Instant,
};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::{Direct3D11::ID3D11Device, Gdi::*},
        System::{
            Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
            Threading::{AttachThreadInput, GetCurrentThreadId},
        },
        UI::{
            Controls::Dialogs::*, HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
};
const TILE: i32 = 152;
const CLOSE_W: i32 = 48;
const GEAR_W: i32 = 42;
const BLENDER_X: i32 = 308;
const BLENDER_W: i32 = 42;
const HEADER_GAP: i32 = 8;
const DIR_TEXT_BASE_X: i32 = 316;
const DIR_TEXT_X: i32 = BLENDER_X + BLENDER_W + HEADER_GAP;
const RIG_X: i32 = DIR_TEXT_X;
const RIG_W: i32 = 126;
const HEADER_H: i32 = 42;
const COUNTER_W: i32 = 130;
const NOTICE_TIMER: usize = 1;
const NOTICE_TIME: u32 = 3000;
// Below the default ~15.6 ms timer tick so an active notice paints about once per frame.
const NOTICE_FRAME_MS: u32 = 15;
const NOTICE_Y: i32 = 18;
const NOTICE_H: i32 = 48;
const NOTICE_BTN_W: i32 = 96;
const LABEL_MARGIN: i32 = 10;
const LABEL_HEIGHT: i32 = 24;
const LABEL_COLOR: u32 = 0x30e030;

fn notice_rect(w: i32) -> RECT {
    let width = (w - 48).clamp(240, 760);
    rect((w - width) / 2, NOTICE_Y, width, NOTICE_H)
}
fn notice_button_rect(w: i32) -> RECT {
    let r = notice_rect(w);
    rect(r.right - 8 - NOTICE_BTN_W, r.top + 7, NOTICE_BTN_W, 30)
}
fn in_rect(r: RECT, x: i32, y: i32) -> bool {
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}
fn notice_hit(w: i32, pos: Option<(i32, i32)>) -> (bool, bool) {
    let over_notice = pos.is_some_and(|(cx, cy)| in_rect(notice_rect(w), cx, cy));
    let over_button = pos.is_some_and(|(cx, cy)| in_rect(notice_button_rect(w), cx, cy));
    (over_notice, over_button)
}
fn notice_progress_width(width: i32, remaining_ms: u32) -> i32 {
    let width = width.max(0);
    let remaining = remaining_ms.min(NOTICE_TIME);
    ((width as f32) * remaining as f32 / NOTICE_TIME as f32).round() as i32
}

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
fn blender_rect() -> RECT {
    rect(BLENDER_X, 0, BLENDER_W, HEADER_H)
}
fn over_blender(x: i32, y: i32) -> bool {
    in_rect(blender_rect(), x, y)
}
fn counter_x(w: i32) -> i32 {
    w - CLOSE_W - GEAR_W - 8 - COUNTER_W
}
fn blender_visible(w: i32) -> bool {
    blender_rect().right + HEADER_GAP <= counter_x(w)
}
fn blender_hit(w: i32, x: i32, y: i32) -> bool {
    blender_visible(w) && over_blender(x, y)
}
fn rig_button_rect() -> RECT {
    rect(RIG_X, 6, RIG_W, HEADER_H - 10)
}
fn rig_button_visible(w: i32) -> bool {
    rig_button_rect().right + HEADER_GAP <= counter_x(w)
}
fn rig_button_hit(w: i32, x: i32, y: i32) -> bool {
    rig_button_visible(w) && in_rect(rig_button_rect(), x, y)
}
fn dir_text_x(w: i32) -> i32 {
    if rig_button_visible(w) {
        rig_button_rect().right + HEADER_GAP
    } else if blender_visible(w) {
        DIR_TEXT_X
    } else {
        DIR_TEXT_BASE_X
    }
}
unsafe fn draw_close(dc: HDC, w: i32, hover: bool) {
    draw_close_at(dc, close_rect(w), hover, 7, 2);
}
unsafe fn draw_close_at(dc: HDC, r: RECT, hover: bool, radius: i32, stroke: i32) {
    fill(dc, r, if hover { 0x606060 } else { 0x303030 });
    let pen = CreatePen(PS_SOLID, stroke, COLORREF(0xffffff));
    let old = SelectObject(dc, pen);
    let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    for d in [-radius, radius] {
        let _ = MoveToEx(dc, x - radius, y - d, None);
        let _ = LineTo(dc, x + radius, y + d);
    }
    SelectObject(dc, old);
    let _ = DeleteObject(pen);
}
unsafe fn draw_gear(dc: HDC, w: i32, hover: bool) {
    draw_gear_at(dc, gear_rect(w), hover, 1.0);
}
unsafe fn draw_gear_at(dc: HDC, r: RECT, hover: bool, scale: f32) {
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
            let radius = radius * scale;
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
    let r = (3.0 * scale).round().max(1.0) as i32;
    let _ = Ellipse(dc, cx - r, cy - r, cx + r + 1, cy + r + 1);
    SelectObject(dc, old_hole_pen);
    SelectObject(dc, old_hole_brush);
    let _ = DeleteObject(hole_pen);
    let _ = DeleteObject(hole_brush);
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    let _ = DeleteObject(pen);
    let _ = DeleteObject(brush);
}
unsafe fn draw_blender(dc: HDC, hover: bool) {
    let r = blender_rect();
    let background = if hover { 0x383838 } else { 0x181818 };
    if hover {
        fill(dc, r, background);
    }
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let brush = CreateSolidBrush(COLORREF(0x0d7de8));
    let pen = CreatePen(PS_SOLID, 1, COLORREF(0x0d7de8));
    let old_brush = SelectObject(dc, brush);
    let old_pen = SelectObject(dc, pen);
    let _ = Ellipse(dc, cx - 10, cy - 10, cx + 11, cy + 11);
    let cut_pen = CreatePen(PS_SOLID, 2, COLORREF(background));
    let old_cut = SelectObject(dc, cut_pen);
    for step in 0..3 {
        let angle = -std::f32::consts::FRAC_PI_2 + step as f32 * std::f32::consts::TAU / 3.;
        let (dx, dy) = (angle.cos(), angle.sin());
        let _ = MoveToEx(
            dc,
            cx + (dx * 4.5).round() as i32,
            cy + (dy * 4.5).round() as i32,
            None,
        );
        let _ = LineTo(
            dc,
            cx + (dx * 11.5).round() as i32,
            cy + (dy * 11.5).round() as i32,
        );
    }
    SelectObject(dc, old_cut);
    let _ = DeleteObject(cut_pen);
    for (radius, color) in [(6, 0xffffff_u32), (4, 0xb06c2b_u32)] {
        let inner_brush = CreateSolidBrush(COLORREF(color));
        let inner_pen = CreatePen(PS_SOLID, 1, COLORREF(color));
        let old_inner_brush = SelectObject(dc, inner_brush);
        let old_inner_pen = SelectObject(dc, inner_pen);
        let _ = Ellipse(
            dc,
            cx - radius,
            cy - radius,
            cx + radius + 1,
            cy + radius + 1,
        );
        SelectObject(dc, old_inner_pen);
        SelectObject(dc, old_inner_brush);
        let _ = DeleteObject(inner_pen);
        let _ = DeleteObject(inner_brush);
    }
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    let _ = DeleteObject(pen);
    let _ = DeleteObject(brush);
}
const TOP: i32 = 82;
const BOTTOM: i32 = TOP + 165;
const WM_MOUSELEAVE: u32 = 0x2a3;
const PAIR_DONE: u32 = WM_APP + 30;
const PAIR_STEP: u32 = WM_APP + 31;
const PAIR_COMPARE_DONE: u32 = WM_APP + 32;
const PASTE_DONE: u32 = WM_APP + 33;
const RIG_DONE: u32 = WM_APP + 34;
const RIG_TIMER: usize = 2;
const GIF_TIMER: usize = 3;
const PAIR_COMPARE_LONG_SIDE: u32 = 768;
const PAIR_INFO_H: i32 = 84;
const REPORT_VISIBLE_ROWS: usize = 4;
const REPORT_ROW_H: i32 = 22;
const REPORT_PAD: i32 = 8;
const REPORT_BUTTON_H: i32 = 30;
const REPORT_BUTTON_GAP: i32 = 6;
// Messages a modal dialog can dispatch and drop before it returns.
// Handlers drain real queues/state and ignore empty re-posts, so posting each
// once after the dialog cannot fake a completion or loop indefinitely.
fn modal_repost_messages() -> [u32; 7] {
    [
        DONE,
        PAIR_DONE,
        PAIR_STEP,
        PAIR_COMPARE_DONE,
        PASTE_DONE,
        RIG_DONE,
        api::WAKE,
    ]
}

unsafe fn notify(hwnd: HWND, message: u32) {
    if !hwnd.is_invalid() {
        let _ = PostMessageW(hwnd, message, WPARAM(0), LPARAM(0));
    }
}

unsafe fn repost_modal(hwnd: HWND) {
    if !hwnd.is_invalid() && IsWindow(hwnd).as_bool() {
        for message in modal_repost_messages() {
            notify(hwnd, message);
        }
    }
}

unsafe fn choose_file(
    hwnd: HWND,
    filter: PCWSTR,
    save: bool,
    def_ext: PCWSTR,
    default_name: &str,
    prompt_overwrite: bool,
) -> Option<PathBuf> {
    let mut file = [0u16; 32768];
    for (index, unit) in default_name.encode_utf16().enumerate() {
        if index + 1 < file.len() {
            file[index] = unit;
        }
    }
    let mut flags = if save {
        OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER | OFN_DONTADDTORECENT
    } else {
        OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER | OFN_DONTADDTORECENT
    };
    if save && prompt_overwrite {
        flags |= OFN_OVERWRITEPROMPT;
    }
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as _,
        hwndOwner: hwnd,
        lpstrFilter: filter,
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as _,
        lpstrDefExt: def_ext,
        Flags: flags,
        ..Default::default()
    };
    let ok = if save {
        GetSaveFileNameW(&mut ofn).as_bool()
    } else {
        GetOpenFileNameW(&mut ofn).as_bool()
    };
    // The modal dialog may already have dispatched our worker notifications.
    repost_modal(hwnd);
    if !ok {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(
        &file[..file.iter().position(|v| *v == 0)?],
    )))
}

pub unsafe fn pick(hwnd: HWND) -> Option<PathBuf> {
    choose_file(
        hwnd,
        Lang::current().filter(),
        false,
        PCWSTR::null(),
        "",
        false,
    )
}

unsafe fn pick_report(hwnd: HWND) -> Option<PathBuf> {
    choose_file(
        hwnd,
        Lang::current().report_filter(),
        false,
        PCWSTR::null(),
        "",
        false,
    )
}

unsafe fn pick_journal(hwnd: HWND) -> Option<PathBuf> {
    let lang = Lang::current();
    choose_file(
        hwnd,
        lang.journal_filter(),
        true,
        w!("jsonl"),
        lang.journal_default_name(),
        false,
    )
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
fn srect(r: rig_ui::Rect) -> RECT {
    rect(r.left, r.top, r.width, r.height)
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
unsafe fn text_units(dc: HDC, mut r: RECT, units: &mut [u16], center: bool, bright: bool) {
    SetTextColor(dc, COLORREF(if bright { 0xffffff } else { 0xbcbcbc }));
    DrawTextW(
        dc,
        units,
        &mut r,
        DT_VCENTER
            | DT_SINGLELINE
            | DT_NOPREFIX
            | DT_END_ELLIPSIS
            | if center { DT_CENTER } else { DT_LEFT },
    );
}
unsafe fn text_cached(dc: HDC, r: RECT, s: &str, center: bool, bright: bool) {
    let mut units = [0u16; 128];
    let mut len = 0usize;
    for unit in s.encode_utf16() {
        if len < units.len() {
            units[len] = unit;
            len += 1;
        } else {
            if len > 0 {
                units[len - 1] = 0x2026;
            }
            break;
        }
    }
    text_units(dc, r, &mut units[..len], center, bright);
}
struct Utf16Text<const N: usize> {
    units: [u16; N],
    len: usize,
}
impl<const N: usize> Utf16Text<N> {
    fn new() -> Self {
        Self {
            units: [0; N],
            len: 0,
        }
    }
}
impl<const N: usize> std::fmt::Write for Utf16Text<N> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for unit in s.encode_utf16() {
            if self.len < self.units.len() {
                self.units[self.len] = unit;
                self.len += 1;
            } else {
                break;
            }
        }
        Ok(())
    }
}
fn selection_camera(previous: Camera) -> Camera {
    Camera {
        yaw: previous.yaw,
        pitch: previous.pitch,
        ..Camera::default()
    }
}
fn model_label(path: Option<&Path>, pair: bool, panel: bool) -> Option<String> {
    if pair || panel {
        return None;
    }
    path.map(name)
}
fn label_rect(w: i32, h: i32) -> Option<RECT> {
    let width = w - LABEL_MARGIN * 2;
    let height = (h - LABEL_MARGIN * 2).min(LABEL_HEIGHT);
    (width > 0 && height > 0).then(|| rect(LABEL_MARGIN, LABEL_MARGIN, width, height))
}
unsafe fn label_text(dc: HDC, mut r: RECT, s: &str) {
    let mut utf: Vec<_> = s.encode_utf16().collect();
    SetTextColor(dc, COLORREF(LABEL_COLOR));
    DrawTextW(
        dc,
        &mut utf,
        &mut r,
        DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS | DT_LEFT,
    );
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeStep {
    Idle,
    Redraw,
    Clear,
}

struct NoticeTimer {
    remaining_ms: u32,
    last_ms: u64,
    paused: bool,
    button_hover: bool,
}

impl NoticeTimer {
    fn new(now_ms: u64) -> Self {
        Self {
            remaining_ms: NOTICE_TIME,
            last_ms: now_ms,
            paused: false,
            button_hover: false,
        }
    }
    fn resume(&mut self, now_ms: u64) {
        self.last_ms = now_ms;
        self.paused = false;
        self.button_hover = false;
    }
    fn set_hover(&mut self, over_notice: bool, over_button: bool) -> bool {
        let changed = self.paused != over_notice || self.button_hover != over_button;
        self.paused = over_notice;
        self.button_hover = over_button;
        changed
    }
    fn hover(&mut self, now_ms: u64, over_notice: bool, over_button: bool) -> NoticeStep {
        if self.paused == over_notice {
            let changed = self.set_hover(over_notice, over_button);
            return if changed {
                NoticeStep::Redraw
            } else {
                NoticeStep::Idle
            };
        }
        self.tick(now_ms, over_notice, over_button)
    }
    fn tick(&mut self, now_ms: u64, over_notice: bool, over_button: bool) -> NoticeStep {
        let was_paused = self.paused;
        let changed = self.set_hover(over_notice, over_button);
        if was_paused && self.paused {
            self.last_ms = now_ms;
            return if changed {
                NoticeStep::Redraw
            } else {
                NoticeStep::Idle
            };
        }
        let elapsed = if was_paused {
            0
        } else {
            now_ms.saturating_sub(self.last_ms).min(u32::MAX as u64) as u32
        };
        self.last_ms = now_ms;
        if elapsed >= self.remaining_ms {
            self.remaining_ms = 0;
            return NoticeStep::Clear;
        }
        self.remaining_ms -= elapsed;
        if elapsed > 0 || changed {
            NoticeStep::Redraw
        } else {
            NoticeStep::Idle
        }
    }
}

struct Notice {
    message: String,
    file: String,
    undo: shell::Recycled,
    timer: NoticeTimer,
}
struct PasteJob {
    rx: mpsc::Receiver<shell::PasteOutcome>,
    dir: PathBuf,
    clipboard: shell::ClipboardSnapshot,
}
struct RigLoaded {
    rig: rig::Rig,
    skin: Option<graphics::SkinScene>,
}
struct RigCompletion {
    generation: u64,
    path: PathBuf,
    result: std::result::Result<RigLoaded, String>,
}
enum RigState {
    Off,
    Loading {
        generation: u64,
        path: PathBuf,
    },
    Ready {
        rig: Box<rig::Rig>,
        skin: Option<graphics::SkinScene>,
        pose: rig::Pose,
        links: Vec<(usize, usize)>,
        hierarchy: Vec<String>,
        title: String,
        clip_labels: Vec<String>,
        playback: rig_ui::RigPlayback,
        frame: rig_ui::RigFrame,
    },
    Failed {
        message: String,
    },
}
struct GifJob {
    writer: gif_export::Writer,
    target: graphics::SnapshotTarget,
    plan: gif_export::Plan,
    index: u32,
    saved_playback: rig_ui::RigPlayback,
    camera: Camera,
    textured: bool,
    edges: bool,
    filename: String,
    variant: Option<usize>,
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
    browser: bool,
    browser_state: Browser,
    browser_edit: Option<(HWND, BrowserEdit)>,
    browser_status: String,
    browser_dpi: u32,
    browser_font: HFONT,
    hover: (i32, i32),
    full: bool,
    edges: bool,
    textures: bool,
    cam: Camera,
    drag: u32,
    close_pressed: bool,
    last: (i32, i32),
    w: i32,
    h: i32,
    wheel: i32,
    trace: bool,
    epoch: Instant,
    pending: Option<(Instant, bool)>,
    notice: Option<Notice>,
    paste: Option<PasteJob>,
    close_pending: bool,
    font: HFONT,
    lang: Lang,
    pair: bool,
    pair_cam: Camera,
    pair_side: PairSide,
    pair_source: Option<PathBuf>,
    pair_candidate: Option<PathBuf>,
    pair_state: PairState,
    pair_compare: Option<PairCompare>,
    pair_gen: u64,
    pair_running: Option<Arc<AtomicBool>>,
    pair_pending: Option<PairRequest>,
    pair_tx: mpsc::Sender<PairCompletion>,
    pair_rx: mpsc::Receiver<PairCompletion>,
    pair_compare_gen: u64,
    compare_tx: mpsc::Sender<CompareCompletion>,
    compare_rx: mpsc::Receiver<CompareCompletion>,
    pair_report: Option<PairReport>,
    rig_mode: bool,
    rig_gen: u64,
    rig_token: Option<Arc<AtomicBool>>,
    rig_tx: mpsc::Sender<RigCompletion>,
    rig_rx: mpsc::Receiver<RigCompletion>,
    rig_state: RigState,
    rig_lines: Option<LineBatch>,
    rig_points: Vec<[f32; 3]>,
    rig_skin_buffers: graphics::SkinUpdateBuffers,
    rig_last_tick: Option<Instant>,
    rig_scrubbing: bool,
    rig_message: Option<String>,
    gif_job: Option<GifJob>,
    gif_base_camera: bool,
    gif_status: String,
    material_variant: Option<usize>,
    variant_open: bool,
    variant_scroll: usize,
    blender_tip: Option<blender::Tooltip>,
}
fn json_number(value: f32) -> Json {
    Json::Num((value as f64 * 1000.0).round() / 1000.0)
}

fn json_precise(value: f32) -> Json {
    Json::Num((value as f64 * 1_000_000.0).round() / 1_000_000.0)
}

fn json_vec3(value: [f32; 3]) -> Json {
    Json::Arr(value.iter().map(|number| json_precise(*number)).collect())
}

fn json_strings(values: &[String]) -> Json {
    Json::Arr(values.iter().cloned().map(Json::Str).collect())
}

fn camera_json(camera: &Camera) -> Json {
    Json::Obj(vec![
        ("yaw_deg".into(), json_number(camera.yaw.to_degrees())),
        ("pitch_deg".into(), json_number(camera.pitch.to_degrees())),
        ("zoom".into(), json_number(camera.zoom)),
        ("pan_x".into(), json_number(camera.x)),
        ("pan_y".into(), json_number(camera.y)),
    ])
}

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

fn supported_model(path: &Path) -> bool {
    matches!(extension(path).as_str(), "obj" | "fbx" | "glb" | "gltf")
}

fn same_path(a: &Path, b: &Path) -> bool {
    let normalize = |path: &Path| {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    !b.as_os_str().is_empty() && normalize(a) == normalize(b)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PairSide {
    Source,
    Candidate,
}
impl PairSide {
    fn toggled(self) -> Self {
        match self {
            Self::Source => Self::Candidate,
            Self::Candidate => Self::Source,
        }
    }
}

struct PairReady {
    frame: CommonFrame,
    source: Scene,
    candidate: Scene,
}

enum PairFailure {
    Source(String),
    Candidate(String),
    Frame(String),
}

enum PairState {
    Empty,
    Loading { generation: u64 },
    Ready(Box<PairReady>),
    Failed(PairFailure),
}

enum PairCompare {
    Reference {
        generation: u64,
        token: Arc<AtomicBool>,
        camera: Camera,
        viewport: (u32, u32),
        frame: CommonFrame,
    },
    Candidate {
        generation: u64,
        token: Arc<AtomicBool>,
        camera: Camera,
        viewport: (u32, u32),
        frame: CommonFrame,
        reference: ComparePasses,
    },
    Metrics {
        generation: u64,
        token: Arc<AtomicBool>,
        camera: Camera,
        viewport: (u32, u32),
    },
    Done {
        result: std::result::Result<ViewComparison, CompareError>,
        camera: Camera,
        viewport: (u32, u32),
    },
}

struct PairRequest {
    generation: u64,
    source: PathBuf,
    candidate: PathBuf,
}

struct PairCompletion {
    generation: u64,
    result: std::result::Result<PairReady, PairFailure>,
}

struct CompareCompletion {
    generation: u64,
    result: std::result::Result<ViewComparison, CompareError>,
}

struct PairReport {
    report: Report,
    selected: usize,
    journal: Option<PathBuf>,
    message: String,
    last_verdict: Option<Verdict>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PairButton {
    Back,
    Source,
    Candidate,
    Compare,
    Flip,
    Jump,
    Report,
}

struct PairLayout {
    bar_h: i32,
    back: RECT,
    source: RECT,
    candidate: RECT,
    compare: RECT,
    flip: RECT,
    jump: RECT,
    report: RECT,
}

fn pair_button_at(layout: &PairLayout, x: i32, y: i32) -> Option<PairButton> {
    if in_rect(layout.back, x, y) {
        Some(PairButton::Back)
    } else if in_rect(layout.source, x, y) {
        Some(PairButton::Source)
    } else if in_rect(layout.candidate, x, y) {
        Some(PairButton::Candidate)
    } else if in_rect(layout.compare, x, y) {
        Some(PairButton::Compare)
    } else if in_rect(layout.flip, x, y) {
        Some(PairButton::Flip)
    } else if in_rect(layout.jump, x, y) {
        Some(PairButton::Jump)
    } else if in_rect(layout.report, x, y) {
        Some(PairButton::Report)
    } else {
        None
    }
}

fn pair_layout(w: i32) -> PairLayout {
    if w >= 760 {
        let back = rect(8, 8, 76, 30);
        let compare = rect(w - 8 - 92, 8, 92, 30);
        let usable = (compare.left - 8 - back.right - 16).max(160);
        let source_w = (usable * 48 / 100).max(80);
        let candidate_w = (usable - source_w).max(80);
        let source = rect(back.right + 8, 8, source_w, 30);
        let candidate = rect(source.right + 8, 8, candidate_w, 30);
        let flip = rect(8, 44, 160, 30);
        let jump = rect(w - 8 - 160, 44, 160, 30);
        let report = rect(flip.right + 8, 44, 180, 30);
        return PairLayout {
            bar_h: 82,
            back,
            source,
            candidate,
            compare,
            flip,
            jump,
            report,
        };
    }
    let left = 8;
    let avail = (w - left * 2).max(60);
    let row = |y: i32, width: i32| rect(left, y, width.min(avail), 30);
    let mut y = 8;
    let (back, compare) = if avail >= 76 + 8 + 92 {
        let back = row(y, 76);
        let compare = rect(left + avail - 92, y, 92, 30);
        y += 38;
        (back, compare)
    } else {
        let back = row(y, 76);
        y += 38;
        let compare = row(y, 92);
        y += 38;
        (back, compare)
    };
    let source = row(y, avail);
    y += 38;
    let candidate = row(y, avail);
    y += 38;
    let (flip, jump) = if avail >= 160 + 8 + 160 {
        let flip = row(y, 160);
        let jump = rect(left + avail - 160, y, 160, 30);
        y += 38;
        (flip, jump)
    } else {
        let flip = row(y, 160);
        y += 38;
        let jump = row(y, 160);
        y += 38;
        (flip, jump)
    };
    let report = row(y, 180);
    y += 38;
    PairLayout {
        bar_h: y + 6,
        back,
        source,
        candidate,
        compare,
        flip,
        jump,
        report,
    }
}

#[derive(Clone, Copy)]
struct ReportPanelLayout {
    panel: RECT,
    header: RECT,
    close: RECT,
    rows: [RECT; REPORT_VISIBLE_ROWS],
    row_start: usize,
    row_count: usize,
    prev: RECT,
    next: RECT,
    journal: RECT,
    accept: RECT,
    reject: RECT,
}

fn report_panel_layout(
    w: i32,
    h: i32,
    total_rows: usize,
    selected: usize,
) -> Option<ReportPanelLayout> {
    let visible = total_rows.min(REPORT_VISIBLE_ROWS);
    let row_start = selected
        .saturating_sub(REPORT_VISIBLE_ROWS / 2)
        .min(total_rows.saturating_sub(visible));
    let left = 8;
    let right = (w - 8).max(left + 60);
    let inner_left = left + REPORT_PAD;
    let inner_w = right - left - REPORT_PAD * 2;
    if inner_w < 120 {
        return None;
    }
    let header_h = 24;
    let rows_top = REPORT_PAD + header_h + 4;
    let controls_top = rows_top + visible as i32 * REPORT_ROW_H + 4;
    let close_w = 84.min(inner_w);
    let specs = [(0usize, 96), (1, 96), (2, 104), (3, 92), (4, 92)];
    let mut controls = [RECT::default(); 5];
    let mut x = 0;
    let mut y = 0;
    let mut bottom = 0;
    for (index, width) in specs {
        let bw = width.min(inner_w);
        if x > 0 && x + bw > inner_w {
            x = 0;
            y += REPORT_BUTTON_H + 4;
        }
        controls[index] = rect(x, y, bw, REPORT_BUTTON_H);
        x += bw + REPORT_BUTTON_GAP;
        bottom = y + REPORT_BUTTON_H;
    }
    let height = controls_top + bottom + REPORT_PAD;
    let min_top = pair_layout(w).bar_h + 4;
    let max_bottom = h - PAIR_INFO_H - 4;
    let top = (max_bottom - height).max(min_top);
    if top + height > max_bottom {
        return None;
    }
    let panel = rect(left, top, right - left, height);
    let close = rect(
        inner_left + inner_w - close_w,
        top + REPORT_PAD,
        close_w,
        header_h,
    );
    let header = rect(
        inner_left,
        top + REPORT_PAD,
        (inner_w - close_w - 8).max(0),
        header_h,
    );
    let mut rows = [RECT::default(); REPORT_VISIBLE_ROWS];
    for (slot, row) in rows.iter_mut().enumerate() {
        if slot < visible {
            *row = rect(
                inner_left,
                top + rows_top + slot as i32 * REPORT_ROW_H,
                inner_w,
                REPORT_ROW_H - 2,
            );
        }
    }
    let offset = |r: RECT| {
        rect(
            inner_left + r.left,
            top + controls_top + r.top,
            r.right - r.left,
            r.bottom - r.top,
        )
    };
    Some(ReportPanelLayout {
        panel,
        header,
        close,
        rows,
        row_start,
        row_count: visible,
        prev: offset(controls[0]),
        next: offset(controls[1]),
        journal: offset(controls[2]),
        accept: offset(controls[3]),
        reject: offset(controls[4]),
    })
}

// Maps the worst tile from the compare snapshot into the current pair viewport.
// Pan, zoom and viewport aspect changes stay affine; a changed yaw/pitch hides
// the overlay because the snapshot region no longer matches the screen.
fn tile_overlay_rect(
    tile: PixelRect,
    compare_view: (u32, u32),
    compare_cam: Camera,
    now_view: (u32, u32),
    now_cam: Camera,
) -> Option<(f32, f32, f32, f32)> {
    let (cw, ch) = compare_view;
    let (nw, nh) = now_view;
    if cw == 0 || ch == 0 || nw == 0 || nh == 0 {
        return None;
    }
    if compare_cam.yaw != now_cam.yaw || compare_cam.pitch != now_cam.pitch {
        return None;
    }
    if !(compare_cam.zoom.is_finite()
        && compare_cam.zoom > 0.0
        && now_cam.zoom.is_finite()
        && now_cam.zoom > 0.0)
    {
        return None;
    }
    let cm = cw.min(ch) as f32;
    let nm = nw.min(nh) as f32;
    let kx = (now_cam.zoom / compare_cam.zoom) * (nm / nw as f32) / (cm / cw as f32);
    let ky = (now_cam.zoom / compare_cam.zoom) * (nm / nh as f32) / (cm / ch as f32);
    let map = |x: f32, y: f32| -> (f32, f32) {
        let nx = x / cw as f32 * 2.0 - 1.0;
        let ny = 1.0 - y / ch as f32 * 2.0;
        let ndc_x = kx * (nx - compare_cam.x) + now_cam.x;
        let ndc_y = ky * (ny - compare_cam.y) + now_cam.y;
        (
            (ndc_x * 0.5 + 0.5) * nw as f32,
            (0.5 - ndc_y * 0.5) * nh as f32,
        )
    };
    let x0 = tile.x as f32;
    let y0 = tile.y as f32;
    let x1 = (tile.x + tile.width) as f32;
    let y1 = (tile.y + tile.height) as f32;
    let corners = [map(x0, y0), map(x1, y0), map(x1, y1), map(x0, y1)];
    let left = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
    let right = corners
        .iter()
        .map(|c| c.0)
        .fold(f32::NEG_INFINITY, f32::max);
    let top = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
    let bottom = corners
        .iter()
        .map(|c| c.1)
        .fold(f32::NEG_INFINITY, f32::max);
    if ![left, right, top, bottom].iter().all(|v| v.is_finite()) {
        return None;
    }
    Some((left, top, right, bottom))
}

// Preview viewport for pair comparison: bounded long side, aspect preserved and
// capped by CompareLimits. Coordinates of worst tiles live in this reduced space
// and are mapped to the window by tile_overlay_rect/jump_camera.
fn compare_viewport(
    w: u32,
    h: u32,
    limits: &CompareLimits,
) -> std::result::Result<(u32, u32), CompareError> {
    if w == 0 || h == 0 {
        return Ok((w, h));
    }
    if limits.max_viewport_side == 0 || limits.max_viewport_pixels == 0 {
        return Err(CompareError::InvalidInput(
            tr(
                "Invalid compare limits",
                "Некорректные ограничения сравнения",
            )
            .into(),
        ));
    }
    let long_limit = PAIR_COMPARE_LONG_SIDE.min(limits.max_viewport_side);
    let long = w.max(h);
    let scale = (long_limit as f64 / long as f64).min(1.0);
    let mut cw = ((w as f64 * scale).round() as u32).max(1).min(w);
    let mut ch = ((h as f64 * scale).round() as u32).max(1).min(h);
    let pixel_limit = limits.max_viewport_pixels as f64;
    let pixels = cw as f64 * ch as f64;
    if pixels > pixel_limit {
        let fit = (pixel_limit / pixels).sqrt();
        cw = ((cw as f64 * fit).floor() as u32).max(1);
        ch = ((ch as f64 * fit).floor() as u32).max(1);
        // floor().max(1) can overshoot the pixel cap for very skewed aspects;
        // bound the larger side to the largest value the cap can represent.
        if cw as usize * ch as usize > limits.max_viewport_pixels {
            if cw >= ch {
                cw = (limits.max_viewport_pixels / ch as usize).max(1) as u32;
            } else {
                ch = (limits.max_viewport_pixels / cw as usize).max(1) as u32;
            }
        }
    }
    let valid = cw > 0
        && ch > 0
        && cw <= limits.max_viewport_side
        && ch <= limits.max_viewport_side
        && cw as usize * ch as usize <= limits.max_viewport_pixels;
    if !valid {
        return Err(CompareError::LimitExceeded(
            tr(
                "Viewport exceeds compare limits",
                "Область просмотра превышает ограничения сравнения",
            )
            .into(),
        ));
    }
    Ok((cw, ch))
}

// Centers the tile region in the current viewport and zooms enough to inspect it
// while keeping the source-anchored orientation/fit from the compare snapshot.
// No arbitrary pan clamp: the exact finite transform must center any tile/corner.
fn jump_camera(
    compare_cam: Camera,
    compare_view: (u32, u32),
    now_view: (u32, u32),
    tile: PixelRect,
) -> Camera {
    let (cw, ch) = compare_view;
    let (nw, nh) = now_view;
    if cw == 0
        || ch == 0
        || nw == 0
        || nh == 0
        || !compare_cam.zoom.is_finite()
        || compare_cam.zoom <= 0.0
        || !compare_cam.x.is_finite()
        || !compare_cam.y.is_finite()
        || tile.width == 0
        || tile.height == 0
    {
        return compare_cam;
    }
    let center_x = tile.x as f32 + tile.width as f32 * 0.5;
    let center_y = tile.y as f32 + tile.height as f32 * 0.5;
    let nx = center_x / cw as f32 * 2.0 - 1.0;
    let ny = 1.0 - center_y / ch as f32 * 2.0;
    let cm = cw.min(ch) as f32;
    let nm = nw.min(nh) as f32;
    let ax = (nx - compare_cam.x) * (nm / nw as f32) / (cm / cw as f32);
    let ay = (ny - compare_cam.y) * (nm / nh as f32) / (cm / ch as f32);
    let fit_factor = (0.45
        * (cw as f32 / tile.width.max(1) as f32).min(ch as f32 / tile.height.max(1) as f32))
    .clamp(1.0, 8.0);
    let zoom = (compare_cam.zoom * fit_factor).clamp(0.03, 80.0);
    let ratio = zoom / compare_cam.zoom;
    let x = -ratio * ax;
    let y = -ratio * ay;
    if !x.is_finite() || !y.is_finite() || !zoom.is_finite() {
        return compare_cam;
    }
    Camera {
        zoom,
        x,
        y,
        ..compare_cam
    }
}

fn report_camera(row: &ReportRow, now_view: (u32, u32)) -> Camera {
    let base = row
        .camera
        .map(|camera| Camera {
            yaw: camera.yaw_deg.to_radians(),
            pitch: camera.pitch_deg.to_radians(),
            zoom: camera.zoom,
            x: camera.pan_x,
            y: camera.pan_y,
        })
        .unwrap_or_default();
    match (row.defect, row.viewport) {
        (Some(tile), Some(viewport)) => jump_camera(
            base,
            (viewport.width, viewport.height),
            now_view,
            PixelRect {
                x: tile.x,
                y: tile.y,
                width: tile.width,
                height: tile.height,
            },
        ),
        _ => base,
    }
}

fn compare_error_detail(error: &CompareError) -> String {
    match error {
        CompareError::Cancelled => String::new(),
        CompareError::InvalidInput(message)
        | CompareError::LimitExceeded(message)
        | CompareError::RenderFailed(message) => message.clone(),
        CompareError::Incomplete { detail, .. } => detail.clone().unwrap_or_default(),
    }
}

fn parse_pair_model(path: &Path) -> std::result::Result<model::Model, String> {
    let data = model::read(path, 256 << 20)?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    match extension(path).as_str() {
        "obj" => crate::obj::load(&data, dir),
        "fbx" => crate::fbx::load(&data, dir),
        "glb" | "gltf" => crate::gltf_loader::load(&data, dir),
        _ => Err(tr("Unknown format", "Неизвестный формат").into()),
    }
}

unsafe fn load_pair(
    device: &ID3D11Device,
    source: PathBuf,
    candidate: PathBuf,
    viewport: (u32, u32),
    token: &Arc<AtomicBool>,
) -> std::result::Result<PairReady, PairFailure> {
    let stale = || token.load(Ordering::Relaxed);
    let cancelled = || PairFailure::Frame(tr("Cancelled", "Отменено").into());
    if stale() {
        return Err(cancelled());
    }
    let source_model = parse_pair_model(&source).map_err(PairFailure::Source)?;
    if stale() {
        return Err(cancelled());
    }
    let frame = CommonFrame::source_anchored(&source_model, Camera::default(), viewport)
        .map_err(PairFailure::Frame)?;
    let source_scene = graphics::upload_in_frame(device, source_model, &frame, &stale)
        .map_err(PairFailure::Source)?;
    if stale() {
        return Err(cancelled());
    }
    let candidate_model = parse_pair_model(&candidate).map_err(PairFailure::Candidate)?;
    if stale() {
        return Err(cancelled());
    }
    let candidate_scene = graphics::upload_in_frame(device, candidate_model, &frame, &stale)
        .map_err(PairFailure::Candidate)?;
    Ok(PairReady {
        frame,
        source: source_scene,
        candidate: candidate_scene,
    })
}

unsafe fn draw_pair_button(dc: HDC, r: RECT, label: &str, hover: bool, active: bool) {
    fill(dc, r, if active { 0x3c3c3c } else { 0x242424 });
    if active {
        fill(
            dc,
            rect(r.left, r.bottom - 2, r.right - r.left, 2),
            0x808080,
        );
    }
    if hover {
        fill(dc, rect(r.left, r.top, r.right - r.left, 1), 0x606060);
    }
    text(dc, r, label, true, active || hover);
}

fn json_file(path: &Path, index: usize, count: usize) -> Json {
    let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    Json::Obj(vec![
        ("name".into(), Json::Str(name(path))),
        (
            "path".into(),
            Json::Str(path.to_string_lossy().into_owned()),
        ),
        ("index".into(), Json::Num(index as f64)),
        ("count".into(), Json::Num(count as f64)),
        ("format".into(), Json::Str(extension(path))),
        ("size_bytes".into(), Json::Num(size as f64)),
    ])
}

impl View {
    fn info_json(&self) -> Json {
        let (state, error) = match self.lib.get(self.idx) {
            Some(Ok(_)) => ("ready", Json::Null),
            Some(Err(message)) => ("error", Json::Str(message.clone())),
            None if self.lib.files.is_empty() => ("empty", Json::Null),
            None => ("loading", Json::Null),
        };
        let current = self.lib.files.get(self.idx);
        let file = current
            .map(|path| json_file(path, self.idx, self.lib.files.len()))
            .unwrap_or(Json::Null);
        let model = match (self.lib.get(self.idx), current) {
            (Some(Ok(scene)), Some(path)) => {
                let meta = &scene.meta;
                let textures = meta
                    .textures
                    .iter()
                    .map(|texture| {
                        Json::Obj(vec![
                            ("name".into(), Json::Str(texture.name.clone())),
                            ("source".into(), Json::Str(texture.source.clone())),
                            (
                                "path".into(),
                                texture
                                    .path
                                    .as_ref()
                                    .map(|path| Json::Str(path.clone()))
                                    .unwrap_or(Json::Null),
                            ),
                        ])
                    })
                    .collect();
                Json::Obj(vec![
                    ("format".into(), Json::Str(extension(path))),
                    (
                        "file_size_bytes".into(),
                        Json::Num(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) as f64),
                    ),
                    ("vertices".into(), Json::Num(scene.vertices as f64)),
                    ("parts".into(), Json::Num(scene.parts as f64)),
                    (
                        "textured_parts".into(),
                        Json::Num(scene.textured_parts as f64),
                    ),
                    ("faces".into(), Json::Num(scene.faces as f64)),
                    (
                        "quads".into(),
                        scene
                            .quads
                            .map(|quads| Json::Num(quads as f64))
                            .unwrap_or(Json::Null),
                    ),
                    ("triangles".into(), Json::Num(scene.triangles as f64)),
                    ("gpu_bytes".into(), Json::Num(scene.bytes as f64)),
                    (
                        "bounds".into(),
                        Json::Obj(vec![
                            ("min".into(), json_vec3(meta.bounds_min)),
                            ("max".into(), json_vec3(meta.bounds_max)),
                            ("size".into(), json_vec3(meta.dimensions)),
                            ("center".into(), json_vec3(meta.center)),
                        ]),
                    ),
                    ("materials".into(), json_strings(&meta.material_names)),
                    (
                        "material_variants".into(),
                        Json::Arr(
                            scene
                                .variant_ids
                                .iter()
                                .filter_map(|&id| meta.material_variants.get(id).cloned())
                                .map(Json::Str)
                                .collect(),
                        ),
                    ),
                    ("textures".into(), Json::Arr(textures)),
                    (
                        "missing_textures".into(),
                        json_strings(&meta.missing_textures),
                    ),
                    (
                        "uv".into(),
                        Json::Obj(vec![
                            ("has_uvs".into(), Json::Bool(meta.has_uvs)),
                            ("sets".into(), Json::Num(meta.uv_sets as f64)),
                        ]),
                    ),
                    ("animations".into(), json_strings(&meta.animations)),
                    (
                        "skeleton".into(),
                        Json::Obj(vec![
                            ("bones".into(), Json::Num(meta.bones as f64)),
                            ("skins".into(), Json::Num(meta.skins as f64)),
                            ("skinned".into(), Json::Bool(meta.skinned)),
                        ]),
                    ),
                    ("lods".into(), json_strings(&meta.lods)),
                    ("nodes".into(), Json::Num(meta.nodes as f64)),
                    ("meshes".into(), Json::Num(meta.meshes as f64)),
                    (
                        "content_hash".into(),
                        if meta.content_hash.is_empty() {
                            Json::Null
                        } else {
                            Json::Str(meta.content_hash.clone())
                        },
                    ),
                ])
            }
            _ => Json::Null,
        };
        Json::Obj(vec![
            ("app".into(), Json::Str("StoneMesh Viewer".into())),
            ("version".into(), Json::Str(api::VERSION.into())),
            ("state".into(), Json::Str(state.into())),
            ("error".into(), error),
            ("file".into(), file),
            (
                "directory".into(),
                if self.dir.as_os_str().is_empty() {
                    Json::Null
                } else {
                    Json::Str(self.dir.to_string_lossy().into_owned())
                },
            ),
            ("file_count".into(), Json::Num(self.lib.files.len() as f64)),
            ("model".into(), model),
            ("camera".into(), camera_json(&self.cam)),
            (
                "view".into(),
                Json::Obj(vec![
                    ("textures".into(), Json::Bool(self.textures)),
                    ("browser".into(), Json::Bool(self.browser)),
                    ("client_width".into(), Json::Num(self.w as f64)),
                    ("client_height".into(), Json::Num(self.h as f64)),
                    ("browser_dpi".into(), Json::Num(self.browser_dpi as f64)),
                    (
                        "browser_columns".into(),
                        Json::Num(self.browser_dims().0 as f64),
                    ),
                    (
                        "browser_rows".into(),
                        Json::Num(self.browser_dims().1 as f64),
                    ),
                    (
                        "browser_matches".into(),
                        Json::Num(self.browser_state.entries.len() as f64),
                    ),
                    (
                        "browser_search".into(),
                        Json::Str(self.browser_state.search.clone()),
                    ),
                    ("browser_list".into(), Json::Bool(self.browser_state.list)),
                    ("edges".into(), Json::Bool(self.edges)),
                    (
                        "material_variant".into(),
                        self.material_variant
                            .and_then(|id| {
                                self.lib
                                    .get(self.idx)?
                                    .as_ref()
                                    .ok()?
                                    .meta
                                    .material_variants
                                    .get(id)
                                    .cloned()
                            })
                            .map(Json::Str)
                            .unwrap_or(Json::Null),
                    ),
                ]),
            ),
        ])
    }

    fn api_models(&self, request: &api::Request) -> api::Response {
        let raw_dir = request
            .query("dir")
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let dir = match raw_dir {
            Some(raw) => std::path::absolute(Path::new(raw)).unwrap_or_else(|_| PathBuf::from(raw)),
            None if !self.dir.as_os_str().is_empty() => self.dir.clone(),
            None => {
                return api::Response::error(
                    400,
                    "no_directory",
                    "no folder is open; pass ?dir=<absolute path>",
                )
            }
        };
        if !dir.is_dir() {
            return api::Response::error(
                404,
                "directory_not_found",
                format!("folder not found: {}", dir.display()),
            );
        }
        let (files, dirs) = list(&dir);
        let current = same_path(&dir, &self.dir);
        let count = files.len();
        let file_items: Vec<Json> = files
            .into_iter()
            .enumerate()
            .map(|(i, path)| {
                let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
                Json::Obj(vec![
                    ("name".into(), Json::Str(name(&path))),
                    (
                        "path".into(),
                        Json::Str(path.to_string_lossy().into_owned()),
                    ),
                    ("size_bytes".into(), Json::Num(size as f64)),
                    ("current".into(), Json::Bool(current && i == self.idx)),
                ])
            })
            .collect();
        let dir_items: Vec<Json> = dirs
            .into_iter()
            .map(|path| {
                Json::Obj(vec![
                    ("name".into(), Json::Str(name(&path))),
                    (
                        "path".into(),
                        Json::Str(path.to_string_lossy().into_owned()),
                    ),
                ])
            })
            .collect();
        let value = Json::Obj(vec![
            (
                "directory".into(),
                Json::Str(dir.to_string_lossy().into_owned()),
            ),
            ("current".into(), Json::Bool(current)),
            (
                "current_index".into(),
                if current {
                    Json::Num(self.idx as f64)
                } else {
                    Json::Null
                },
            ),
            ("count".into(), Json::Num(count as f64)),
            ("files".into(), Json::Arr(file_items)),
            ("directories".into(), Json::Arr(dir_items)),
        ]);
        api::Response::json(200, &value)
    }

    fn api_open(&mut self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let Some(raw) = body
            .get("path")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
        else {
            return (
                api::Response::error(400, "bad_request", "path is required"),
                false,
            );
        };
        let path = std::path::absolute(Path::new(raw)).unwrap_or_else(|_| PathBuf::from(raw));
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                return (
                    api::Response::error(
                        404,
                        "path_not_found",
                        format!("{}: {error}", path.display()),
                    ),
                    false,
                )
            }
        };
        if !metadata.is_dir() && !(metadata.is_file() && supported_model(&path)) {
            return (
                api::Response::error(
                    400,
                    "unsupported_path",
                    "path must be an OBJ, FBX, GLB, or glTF file, or a folder",
                ),
                false,
            );
        }
        // MCP/API open and step promise default framing; interactive navigation
        // alone retains orbit. Explicit API paths must not be hidden by a UI filter.
        self.cam = Camera::default();
        if self.browser {
            self.browser_state.search.clear();
            self.browser_state.format = 0;
        }
        unsafe { self.folder(path) };
        (api::Response::json(200, &self.info_json()), true)
    }

    fn api_step(&mut self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let delta = match body.get("delta") {
            None | Some(Json::Null) => 1,
            Some(value) => match value.as_i64() {
                Some(delta) => delta,
                None => {
                    return (
                        api::Response::error(400, "bad_request", "delta must be an integer"),
                        false,
                    )
                }
            },
        };
        if self.lib.files.is_empty() {
            return (
                api::Response::error(409, "no_models", "the current folder has no models"),
                false,
            );
        }
        if delta != 0 {
            let count = self.lib.files.len() as i64;
            let target = (self.idx as i64 + delta).rem_euclid(count) as usize;
            self.cam = Camera::default();
            if self.browser && !self.browser_state.entries.contains(&target) {
                self.browser_state.search.clear();
                self.browser_state.format = 0;
                self.browser_state.rebuild(&self.lib.files);
            }
            unsafe { self.select(target, if delta < 0 { -1 } else { 1 }) };
        }
        (api::Response::json(200, &self.info_json()), delta != 0)
    }

    fn api_camera(&mut self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let patch = match api::CameraPatch::from_json(&body) {
            Ok(patch) => patch,
            Err(error) => return (api::Response::error(400, "bad_request", error), false),
        };
        let changed = patch.apply(&mut self.cam);
        (api::Response::json(200, &self.info_json()), changed)
    }

    fn api_view(&mut self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let mut changed = false;
        for (key, slot) in [("textures", &mut self.textures), ("edges", &mut self.edges)] {
            match body.get(key) {
                None | Some(Json::Null) => {}
                Some(Json::Bool(value)) => {
                    changed |= *slot != *value;
                    *slot = *value;
                }
                Some(_) => {
                    return (
                        api::Response::error(
                            400,
                            "bad_request",
                            format!("{key} must be true or false"),
                        ),
                        false,
                    )
                }
            }
        }
        (api::Response::json(200, &self.info_json()), changed)
    }

    fn api_check_references(&self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let Some(raw) = body
            .get("path")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
        else {
            return (
                api::Response::error(400, "bad_request", "path is required"),
                false,
            );
        };
        let path = std::path::absolute(Path::new(raw)).unwrap_or_else(|_| PathBuf::from(raw));
        if !path.is_file() {
            return (
                api::Response::error(
                    404,
                    "path_not_found",
                    format!("file not found: {}", path.display()),
                ),
                false,
            );
        }
        match crate::refs::check(&path) {
            Ok(value) => (api::Response::json(200, &value), false),
            Err(error) => (
                api::Response::error(422, "reference_check_error", error),
                false,
            ),
        }
    }

    // Explicit, local-only browser capture: model screenshots remain model-only by default.
    unsafe fn browser_png(&self) -> Result<Vec<u8>> {
        let w = self.w;
        let h = self.h;
        if !self.browser
            || w <= 0
            || h <= 0
            || w > 4096
            || h > 4096
            || (w as i64 * h as i64) > 8_388_608
        {
            return Err(E_INVALIDARG.into());
        }
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(Error::from_win32());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as _,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let image = match CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bm) => bm,
            Err(e) => {
                let _ = DeleteDC(dc);
                return Err(e);
            }
        };
        if bits.is_null() {
            let _ = DeleteObject(image);
            let _ = DeleteDC(dc);
            return Err(E_FAIL.into());
        }
        let old = SelectObject(dc, image);
        self.paint(dc);
        let _ = GdiFlush();
        let mut rgba =
            std::slice::from_raw_parts(bits.cast::<u8>(), w as usize * h as usize * 4).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(image);
        let _ = DeleteDC(dc);
        for p in rgba.chunks_exact_mut(4) {
            p.swap(0, 2);
            p[3] = 255;
        }
        crate::graphics::encode_png(w as u32, h as u32, &rgba)
    }
    fn api_screenshot(
        &mut self,
        request: &api::Request,
        query: bool,
        renderer: &mut Renderer,
    ) -> (api::Response, bool) {
        if query
            && request
                .query
                .iter()
                .any(|(k, v)| k == "browser" && v == "true")
        {
            if !self.browser {
                return (
                    api::Response::error(409, "browser_closed", "open the file browser first"),
                    false,
                );
            }
            return (
                match unsafe { self.browser_png() } {
                    Ok(png) => api::Response::png(png),
                    Err(e) => api::Response::error(500, "render_error", e.to_string()),
                },
                false,
            );
        }
        let options = if query {
            api::ShotOptions::from_query(&request.query)
        } else {
            match request.json() {
                Ok(body) => api::ShotOptions::from_json(&body),
                Err(response) => return (response, false),
            }
        };
        let options = match options {
            Ok(options) => options,
            Err(error) => return (api::Response::error(400, "bad_request", error), false),
        };
        let redraw = options.camera.apply(&mut self.cam);
        let (w, h) = (options.width, options.height);
        let textured = options.textures.unwrap_or(self.textures);
        let edges = options.edges.unwrap_or(self.edges);
        let rgba = {
            let scene = match self.lib.get(self.idx) {
                Some(Ok(scene)) => scene,
                Some(Err(error)) => {
                    return (
                        api::Response::error(422, "model_error", error.clone()),
                        redraw,
                    )
                }
                None if self.lib.files.is_empty() => {
                    return (
                        api::Response::error(409, "no_model", "open a model first"),
                        redraw,
                    )
                }
                None => {
                    return (
                        api::Response::error(
                            409,
                            "model_loading",
                            "the model is still loading; retry the screenshot",
                        ),
                        redraw,
                    )
                }
            };
            let skin = if self.rig_mode && !self.pair {
                match &self.rig_state {
                    RigState::Ready { skin, .. } => skin.as_ref(),
                    _ => None,
                }
            } else {
                None
            };
            match unsafe {
                renderer.snapshot(
                    (w, h),
                    scene,
                    skin,
                    self.material_variant,
                    self.cam,
                    textured,
                    edges,
                )
            } {
                Ok(rgba) => rgba,
                Err(error) => {
                    return (
                        api::Response::error(
                            500,
                            "render_error",
                            format!("could not render screenshot: {error}"),
                        ),
                        redraw,
                    )
                }
            }
        };
        let png = match unsafe { crate::graphics::encode_png(w, h, &rgba) } {
            Ok(png) => png,
            Err(error) => {
                return (
                    api::Response::error(
                        500,
                        "render_error",
                        format!("could not encode PNG: {error}"),
                    ),
                    redraw,
                )
            }
        };
        if let Some(save) = options.save {
            let path =
                std::path::absolute(Path::new(&save)).unwrap_or_else(|_| PathBuf::from(&save));
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                if let Err(error) = std::fs::create_dir_all(parent) {
                    return (
                        api::Response::error(
                            500,
                            "io_error",
                            format!("could not create {}: {error}", parent.display()),
                        ),
                        redraw,
                    );
                }
            }
            if let Err(error) = std::fs::write(&path, &png) {
                return (
                    api::Response::error(
                        500,
                        "io_error",
                        format!("could not write {}: {error}", path.display()),
                    ),
                    redraw,
                );
            }
            let value = Json::Obj(vec![
                (
                    "saved".into(),
                    Json::Str(path.to_string_lossy().into_owned()),
                ),
                ("width".into(), Json::Num(w as f64)),
                ("height".into(), Json::Num(h as f64)),
                ("bytes".into(), Json::Num(png.len() as f64)),
                ("mime_type".into(), Json::Str("image/png".into())),
                ("info".into(), self.info_json()),
            ]);
            (api::Response::json(200, &value), redraw)
        } else {
            (api::Response::png(png), redraw)
        }
    }

    fn api_handle(
        &mut self,
        request: &api::Request,
        renderer: &mut Renderer,
        headless: bool,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> (api::Response, bool) {
        let method = request.method.as_str();
        let path = if request.path.len() > 1 {
            request.path.trim_end_matches('/')
        } else {
            request.path.as_str()
        };
        if self.gif_job.is_some()
            && !matches!(
                (method, path),
                (
                    "GET",
                    "/health" | "/v1/health" | "/v1/info" | "/v1/models" | "/v1/capabilities"
                )
            )
        {
            return (
                api::Response::error(409, "gif_export_busy", "GIF export is running"),
                false,
            );
        }
        match (method, path) {
            ("GET", "/health" | "/v1/health") => {
                let value = Json::Obj(vec![
                    ("ok".into(), Json::Bool(true)),
                    ("app".into(), Json::Str("StoneMesh Viewer".into())),
                    ("version".into(), Json::Str(api::VERSION.into())),
                    ("api_version".into(), Json::Num(1.)),
                    ("pid".into(), Json::Num(std::process::id() as f64)),
                ]);
                (api::Response::json(200, &value), false)
            }
            ("GET", "/v1/info") => (api::Response::json(200, &self.info_json()), false),
            ("GET", "/v1/models") => (self.api_models(request), false),
            ("POST", "/v1/open") => self.api_open(request),
            ("POST", "/v1/step") => self.api_step(request),
            ("POST", "/v1/camera") => self.api_camera(request),
            ("POST", "/v1/view") => self.api_view(request),
            ("GET" | "POST", "/v1/screenshot") => {
                self.api_screenshot(request, method == "GET", renderer)
            }
            ("POST", "/v1/check_references") => self.api_check_references(request),
            ("GET", "/v1/capabilities") => (
                api::Response::json(200, &api::compare_capabilities(headless)),
                false,
            ),
            ("POST", "/v1/compare") => (
                api::compare_endpoint(request, renderer, headless, cancel),
                false,
            ),
            _ if matches!(
                path,
                "/health"
                    | "/v1/health"
                    | "/v1/info"
                    | "/v1/models"
                    | "/v1/open"
                    | "/v1/step"
                    | "/v1/camera"
                    | "/v1/view"
                    | "/v1/screenshot"
                    | "/v1/check_references"
                    | "/v1/capabilities"
                    | "/v1/compare"
            ) =>
            {
                (
                    api::Response::error(
                        405,
                        "method_not_allowed",
                        format!("{method} is not allowed for {path}"),
                    ),
                    false,
                )
            }
            _ => (
                api::Response::error(404, "not_found", format!("unknown endpoint: {path}")),
                false,
            ),
        }
    }

    fn browser_layout(&self) -> BrowserLayout {
        BrowserLayout::new(self.w, self.h, self.browser_dpi, self.browser_state.list)
    }
    fn browser_left(&self) -> i32 {
        self.browser_layout().left()
    }
    fn browser_top(&self) -> i32 {
        self.browser_layout().top()
    }
    fn browser_dims(&self) -> (usize, usize) {
        self.browser_layout().dimensions()
    }
    fn browser_max_start(&self) -> usize {
        let (cols, rows) = self.browser_dims();
        self.browser_state
            .entries
            .len()
            .div_ceil(cols)
            .saturating_sub(rows)
            * cols
    }
    fn browser_keep_selected(&mut self) {
        self.browser_state.sidebar_scroll = self.browser_state.sidebar_scroll.min(
            self.browser_state
                .places
                .len()
                .saturating_sub(self.browser_sidebar_rows()),
        );
        let (cols, rows) = self.browser_dims();
        self.start = (self.start / cols * cols).min(self.browser_max_start());
        if let Some(pos) = self
            .browser_state
            .entries
            .iter()
            .position(|&i| i == self.idx)
        {
            if pos < self.start || pos >= self.start + cols * rows {
                self.start = (pos / cols * cols).min(self.browser_max_start());
            }
        }
    }
    fn browser_hit(&self, x: i32, y: i32) -> Option<usize> {
        let offset = self.browser_layout().cell(x, y)?;
        self.browser_state.entries.get(self.start + offset).copied()
    }
    fn browser_has_selection(&self) -> bool {
        !self.browser || self.browser_state.entries.contains(&self.idx)
    }
    unsafe fn browser_rebuild(&mut self) {
        self.browser_state.rebuild(&self.lib.files);
        self.start = 0;
        if !self.browser_has_selection() {
            if let Some(i) = self.browser_state.entries.first().copied() {
                self.select(i, 1);
                return;
            }
        }
        self.browser_keep_selected();
        self.plan();
    }
    fn browser_preview_top(&self) -> i32 {
        self.browser_layout().preview_top()
    }
    fn browser_sidebar_rows(&self) -> usize {
        self.browser_layout().sidebar_rows()
    }
    fn browser_address_rect(&self) -> RECT {
        self.browser_layout().address()
    }
    fn browser_search_rect(&self) -> RECT {
        self.browser_layout().search()
    }
    fn browser_button(&self, index: i32) -> RECT {
        self.browser_layout().button(index)
    }
    fn browser_filter_button(&self, index: i32) -> RECT {
        self.browser_layout().filter(index)
    }
    fn browser_active_font(&self) -> HFONT {
        if self.browser_font.is_invalid() {
            self.font
        } else {
            self.browser_font
        }
    }
    // Query the actual physical client, including hidden windows used by the local API.
    // WM_SIZE is sent synchronously to WndProc, so this also runs before the next API call.
    unsafe fn sync_view_metrics(&mut self) -> bool {
        let mut r = RECT::default();
        if GetClientRect(self.hwnd, &mut r).is_err() || r.right <= 0 || r.bottom <= 0 {
            return false;
        }
        let dpi = GetDpiForWindow(self.hwnd);
        let dpi = if dpi == 0 { 96 } else { dpi };
        let resized = self.w != r.right || self.h != r.bottom;
        let dpi_changed = self.browser_dpi != dpi;
        if !resized && !dpi_changed {
            return true;
        }
        self.w = r.right;
        self.h = r.bottom;
        self.browser_dpi = dpi;
        if dpi_changed {
            let font = CreateFontW(
                -self.browser_layout().px(14),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                w!("Segoe UI"),
            );
            if !font.is_invalid() {
                let old = self.browser_font;
                self.browser_font = font;
                if let Some((edit, _)) = self.browser_edit {
                    SendMessageW(edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
                }
                if !old.is_invalid() {
                    let _ = DeleteObject(old);
                }
            }
        }
        if self.browser {
            self.browser_keep_selected();
            if let Some((edit, kind)) = self.browser_edit {
                let r = if kind == BrowserEdit::Search {
                    self.browser_search_rect()
                } else {
                    self.browser_address_rect()
                };
                let _ = SetWindowPos(
                    edit,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        self.plan();
        self.sync_blender_tooltip();
        true
    }
    unsafe fn browser_close_edit(&mut self) {
        if let Some((hwnd, _)) = self.browser_edit.take() {
            let _ = DestroyWindow(hwnd);
            let _ = SetFocus(self.hwnd);
        }
    }
    unsafe fn browser_begin_edit(&mut self, kind: BrowserEdit) {
        self.browser_close_edit();
        let (r, value) = match kind {
            BrowserEdit::Address => (
                self.browser_address_rect(),
                self.dir.to_string_lossy().into_owned(),
            ),
            BrowserEdit::Search => (
                self.browser_search_rect(),
                self.browser_state.search.clone(),
            ),
            BrowserEdit::NewFolder => (self.browser_address_rect(), String::new()),
        };
        let r = rect(r.left, r.top, r.right - r.left, r.bottom - r.top);
        let style = WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(0x0080); // ES_AUTOHSCROLL
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            &HSTRING::from(value),
            style,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            self.hwnd,
            None,
            None,
            None,
        ) else {
            return;
        };
        SendMessageW(
            hwnd,
            WM_SETFONT,
            WPARAM(self.browser_active_font().0 as usize),
            LPARAM(1),
        );
        SendMessageW(hwnd, 0x00b1, WPARAM(0), LPARAM(-1)); // EM_SETSEL
        let _ = SetFocus(hwnd);
        self.browser_edit = Some((hwnd, kind));
        self.browser_status = if kind == BrowserEdit::NewFolder {
            self.lang.pick("New folder name (Enter)", "\u{041d}\u{0430}\u{0437}\u{0432}\u{0430}\u{043d}\u{0438}\u{0435} \u{043f}\u{0430}\u{043f}\u{043a}\u{0438} (Enter)").into()
        } else {
            String::new()
        };
    }
    unsafe fn browser_commit_edit(&mut self) {
        let Some((hwnd, kind)) = self.browser_edit else {
            return;
        };
        let len = GetWindowTextLengthW(hwnd).clamp(0, 32767) as usize;
        let mut buf = vec![0u16; len + 1];
        let got = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        let value = OsString::from_wide(&buf[..got.min(len)]);
        self.browser_close_edit();
        match kind {
            BrowserEdit::Address => {
                let p = PathBuf::from(&value);
                let p = if p.is_absolute() { p } else { self.dir.join(p) };
                if p.is_dir()
                    || (p.is_file()
                        && matches!(extension(&p).as_str(), "glb" | "gltf" | "fbx" | "obj"))
                {
                    self.folder(p);
                } else {
                    self.browser_status = self.lang.pick("Folder or model not found", "\u{041f}\u{0430}\u{043f}\u{043a}\u{0430} \u{0438}\u{043b}\u{0438} \u{043c}\u{043e}\u{0434}\u{0435}\u{043b}\u{044c} \u{043d}\u{0435} \u{043d}\u{0430}\u{0439}\u{0434}\u{0435}\u{043d}\u{0430}").into();
                }
            }
            BrowserEdit::Search => {
                self.browser_state.search = value.to_string_lossy().into_owned();
                self.browser_rebuild();
            }
            BrowserEdit::NewFolder => {
                let p = PathBuf::from(&value);
                let valid = matches!(
                    (p.components().next(), p.components().nth(1)),
                    (Some(std::path::Component::Normal(_)), None)
                ) && !value.to_string_lossy().ends_with(['.', ' '])
                    && !value.to_string_lossy().contains([':', '/', '\\']);
                if valid {
                    match std::fs::create_dir(self.dir.join(p)) {
                        Ok(()) => self.refresh(),
                        Err(e) => self.browser_status = e.to_string(),
                    }
                } else {
                    self.browser_status = self.lang.pick("Invalid folder name", "\u{041d}\u{0435}\u{0432}\u{0435}\u{0440}\u{043d}\u{043e}\u{0435} \u{0438}\u{043c}\u{044f}").into();
                }
            }
        }
    }
    unsafe fn browser_history(&mut self, back: bool) {
        let (from, to) = if back {
            (
                &mut self.browser_state.back,
                &mut self.browser_state.forward,
            )
        } else {
            (
                &mut self.browser_state.forward,
                &mut self.browser_state.back,
            )
        };
        let Some(target) = from.pop() else {
            return;
        };
        if !target.is_dir() {
            self.browser_status = self.lang.pick("Folder unavailable", "\u{041f}\u{0430}\u{043f}\u{043a}\u{0430} \u{043d}\u{0435}\u{0434}\u{043e}\u{0441}\u{0442}\u{0443}\u{043f}\u{043d}\u{0430}").into();
            return;
        }
        to.push(self.dir.clone());
        self.browser_state.history_move = true;
        self.folder(target);
    }
    unsafe fn toggle_browser(&mut self) {
        self.browser_close_edit();
        self.browser = !self.browser;
        self.panel = self.browser;
        self.hover = (-1, -1);
        self.variant_open = false;
        if self.browser {
            if self.rig_mode {
                self.cancel_rig_mode();
            }
            self.browser_state.refresh_meta(&self.lib.files);
            self.browser_state.rebuild(&self.lib.files);
            if !self.browser_has_selection() {
                self.browser_state.search.clear();
                self.browser_state.format = 0;
            }
            self.browser_state.refresh_places(&self.dir, &self.dirs);
            self.browser_rebuild();
        } else {
            let cols = (self.w / TILE).max(1) as usize;
            self.start = self
                .idx
                .saturating_sub(cols / 2)
                .min(self.lib.files.len().saturating_sub(cols));
        }
        self.plan();
        self.sync_blender_tooltip();
    }
    fn visible(&self) -> Vec<usize> {
        if self.browser {
            let (cols, rows) = self.browser_dims();
            self.browser_state
                .entries
                .iter()
                .skip(self.start)
                .take(cols * rows)
                .copied()
                .collect()
        } else if self.panel {
            (self.start..self.start + ((self.w + TILE - 1) / TILE) as usize).collect()
        } else {
            Vec::new()
        }
    }
    fn plan(&mut self) {
        let visible = self.visible();
        self.lib.plan(self.idx, self.direction, visible)
    }
    fn save_view_settings(&self) {
        settings::update(|s| {
            s.edges = self.edges;
            s.textures = self.textures;
        });
    }
    fn pair_viewport(&self) -> (u32, u32) {
        (self.w.max(1) as u32, self.h.max(1) as u32)
    }
    fn cancel_pair_token(&mut self) {
        if let Some(token) = &self.pair_running {
            token.store(true, Ordering::Relaxed);
        }
        self.pair_pending = None;
        self.pair_gen = self.pair_gen.wrapping_add(1);
    }
    fn cancel_pair_compare(&mut self) {
        if let Some(
            PairCompare::Reference { token, .. }
            | PairCompare::Candidate { token, .. }
            | PairCompare::Metrics { token, .. },
        ) = &self.pair_compare
        {
            token.store(true, Ordering::Relaxed);
        }
        self.pair_compare_gen = self.pair_compare_gen.wrapping_add(1);
    }
    fn clear_pair_compare(&mut self) {
        self.cancel_pair_compare();
        self.pair_compare = None;
    }
    fn release_pair(&mut self) {
        self.cancel_pair_token();
        self.clear_pair_compare();
        self.pair_state = PairState::Empty;
        self.pair_source = None;
        self.pair_candidate = None;
        self.pair_side = PairSide::Source;
        self.pair_cam = Camera::default();
        self.pair_report = None;
        if self.drag != 0 {
            self.drag = 0;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }
    unsafe fn enter_pair(&mut self) {
        self.cancel_rig_mode();
        self.release_pair();
        self.pair = true;
        self.panel = false;
        self.browser = false;
        self.browser_close_edit();
        self.close_pressed = false;
        self.sync_blender_tooltip();
    }
    unsafe fn exit_pair(&mut self) {
        self.release_pair();
        self.pair = false;
    }
    unsafe fn set_pair_source(&mut self, path: PathBuf, renderer: &Renderer) {
        self.cancel_pair_token();
        self.clear_pair_compare();
        self.pair_state = PairState::Empty;
        self.pair_source = Some(path);
        self.pair_side = PairSide::Source;
        self.pair_cam = Camera::default();
        if self.pair_candidate.is_some() {
            self.start_pair_load(renderer);
        }
    }
    unsafe fn set_pair_candidate(&mut self, path: PathBuf, renderer: &Renderer) {
        self.cancel_pair_token();
        self.clear_pair_compare();
        self.pair_state = PairState::Empty;
        self.pair_candidate = Some(path);
        self.pair_side = PairSide::Source;
        self.pair_cam = Camera::default();
        if self.pair_source.is_some() {
            self.start_pair_load(renderer);
        }
    }
    unsafe fn start_pair_load(&mut self, renderer: &Renderer) {
        let (Some(source), Some(candidate)) =
            (self.pair_source.clone(), self.pair_candidate.clone())
        else {
            return;
        };
        if let Some(token) = &self.pair_running {
            token.store(true, Ordering::Relaxed);
        }
        self.pair_pending = None;
        self.pair_gen = self.pair_gen.wrapping_add(1);
        let generation = self.pair_gen;
        self.clear_pair_compare();
        self.pair_state = PairState::Loading { generation };
        let request = PairRequest {
            generation,
            source,
            candidate,
        };
        if self.pair_running.is_some() {
            self.pair_pending = Some(request);
        } else {
            self.launch_pair_request(request, renderer);
        }
    }
    unsafe fn launch_pair_request(&mut self, request: PairRequest, renderer: &Renderer) {
        let generation = request.generation;
        let source = request.source;
        let candidate = request.candidate;
        let token = Arc::new(AtomicBool::new(false));
        let worker_token = token.clone();
        let viewport = self.pair_viewport();
        let device = renderer.device.clone();
        let tx = self.pair_tx.clone();
        let hwnd = self.hwnd.0 as usize;
        self.pair_running = Some(token);
        let spawned = std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(move || {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    model::with_cancel(worker_token.clone(), || {
                        load_pair(&device, source, candidate, viewport, &worker_token)
                    })
                }))
                .unwrap_or_else(|_| {
                    Err(PairFailure::Frame(
                        tr("Pair loading failed", "Ошибка загрузки пары").into(),
                    ))
                });
                let _ = tx.send(PairCompletion { generation, result });
                notify(HWND(hwnd as _), PAIR_DONE);
                CoUninitialize();
            });
        if let Err(error) = spawned {
            self.pair_running = None;
            if matches!(&self.pair_state, PairState::Loading { generation: current } if *current == generation)
            {
                self.pair_state = PairState::Failed(PairFailure::Frame(error.to_string()));
            }
        }
    }
    unsafe fn pair_click(&mut self, x: i32, y: i32, renderer: &Renderer) {
        let layout = pair_layout(self.w);
        if let Some(button) = pair_button_at(&layout, x, y) {
            match button {
                PairButton::Back => self.exit_pair(),
                PairButton::Source => {
                    if let Some(path) = pick(self.hwnd) {
                        self.set_pair_source(path, renderer);
                    }
                }
                PairButton::Candidate => {
                    if let Some(path) = pick(self.hwnd) {
                        self.set_pair_candidate(path, renderer);
                    }
                }
                PairButton::Compare => self.run_pair_compare(),
                PairButton::Flip => self.pair_side = self.pair_side.toggled(),
                PairButton::Jump => self.jump_to_worst(),
                PairButton::Report => self.open_report_dialog(renderer),
            }
            return;
        }
        if let Some(panel) = self.pair_report_layout() {
            if in_rect(panel.panel, x, y) {
                if in_rect(panel.close, x, y) {
                    self.pair_report = None;
                } else if in_rect(panel.prev, x, y) {
                    self.navigate_report_problem(-1, renderer);
                } else if in_rect(panel.next, x, y) {
                    self.navigate_report_problem(1, renderer);
                } else if in_rect(panel.journal, x, y) {
                    self.choose_report_journal();
                } else if in_rect(panel.accept, x, y) {
                    self.save_report_verdict(Verdict::Accepted);
                } else if in_rect(panel.reject, x, y) {
                    self.save_report_verdict(Verdict::Rejected);
                } else {
                    for slot in 0..panel.row_count {
                        if in_rect(panel.rows[slot], x, y) {
                            self.open_report_row(panel.row_start + slot, renderer);
                            break;
                        }
                    }
                }
                return;
            }
        }
        if y >= layout.bar_h && y < self.h - PAIR_INFO_H {
            self.drag = WM_LBUTTONDOWN;
            self.last = (x, y);
            SetCapture(self.hwnd);
        }
    }
    fn pair_report_layout(&self) -> Option<ReportPanelLayout> {
        self.pair_report.as_ref().and_then(|pair| {
            report_panel_layout(self.w, self.h, pair.report.rows.len(), pair.selected)
        })
    }
    unsafe fn open_report_dialog(&mut self, renderer: &Renderer) {
        let Some(path) = pick_report(self.hwnd) else {
            return;
        };
        match Report::load(&path) {
            Ok(report) => {
                let selected = report
                    .rows
                    .iter()
                    .position(|row| row.is_problem())
                    .unwrap_or(0);
                let has_rows = !report.rows.is_empty();
                let message = if has_rows {
                    String::new()
                } else {
                    self.lang.report_no_entries().to_owned()
                };
                self.pair_report = Some(PairReport {
                    report,
                    selected,
                    journal: None,
                    message,
                    last_verdict: None,
                });
                if has_rows {
                    self.open_report_row(selected, renderer);
                }
            }
            Err(error) => {
                self.pair_report = Some(PairReport {
                    report: Report {
                        path,
                        rows: Vec::new(),
                    },
                    selected: 0,
                    journal: None,
                    message: self.lang.report_load_failed(&error),
                    last_verdict: None,
                });
            }
        }
    }
    unsafe fn open_report_row(&mut self, index: usize, renderer: &Renderer) {
        let Some(row) = self.pair_report.as_ref().and_then(|pair| {
            pair.report
                .rows
                .get(index)
                .map(|row| (row.clone(), pair.report.path.clone()))
        }) else {
            return;
        };
        let (row, report_path) = row;
        let source = report::resolve_path(&report_path, &row.asset);
        let candidate = report::resolve_path(&report_path, &row.candidate);
        if let Some(pair) = self.pair_report.as_mut() {
            pair.selected = index;
            pair.last_verdict = None;
        }
        let source_text = source.to_string_lossy().into_owned();
        let candidate_text = candidate.to_string_lossy().into_owned();
        let path_error = if !source.is_file() {
            Some(self.lang.report_missing_path(&source_text))
        } else if !candidate.is_file() {
            Some(self.lang.report_missing_path(&candidate_text))
        } else if !supported_model(&source) {
            Some(self.lang.report_unsupported_path(&source_text))
        } else if !supported_model(&candidate) {
            Some(self.lang.report_unsupported_path(&candidate_text))
        } else {
            None
        };
        self.cancel_pair_token();
        self.clear_pair_compare();
        self.pair_source = Some(source);
        self.pair_candidate = Some(candidate);
        self.pair_side = PairSide::Source;
        self.pair_cam = report_camera(&row, self.pair_viewport());
        if let Some(message) = path_error {
            self.pair_state = PairState::Failed(PairFailure::Frame(message.clone()));
            if let Some(pair) = self.pair_report.as_mut() {
                pair.message = message;
            }
            return;
        }
        self.pair_state = PairState::Empty;
        let restored = self
            .lang
            .report_restored(
                row.camera.is_some(),
                row.defect.is_some() && row.viewport.is_some(),
            )
            .to_owned();
        if let Some(pair) = self.pair_report.as_mut() {
            pair.message = restored;
        }
        self.start_pair_load(renderer);
    }
    unsafe fn navigate_report_problem(&mut self, step: isize, renderer: &Renderer) {
        let Some(pair) = &self.pair_report else {
            return;
        };
        let problems: Vec<usize> = pair
            .report
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.is_problem())
            .map(|(index, _)| index)
            .collect();
        if problems.is_empty() {
            return;
        }
        let current = pair.selected;
        let target = match problems.iter().position(|index| *index == current) {
            Some(position) => {
                let next = (position as isize + step).rem_euclid(problems.len() as isize) as usize;
                problems[next]
            }
            None if step > 0 => problems[0],
            None => problems[problems.len() - 1],
        };
        if target != current {
            self.open_report_row(target, renderer);
        }
    }
    unsafe fn choose_report_journal(&mut self) {
        let Some(path) = pick_journal(self.hwnd) else {
            return;
        };
        let checked = {
            let Some(pair) = &self.pair_report else {
                return;
            };
            (
                report::check_journal_path(&path, &pair.report),
                self.lang.report_journal_selected(&name(&path)),
            )
        };
        match checked {
            (Ok(()), message) => {
                if let Some(pair) = self.pair_report.as_mut() {
                    pair.journal = Some(path);
                    pair.message = message;
                }
            }
            (Err(error), _) => {
                let message = self.lang.report_journal_error(&error);
                if let Some(pair) = self.pair_report.as_mut() {
                    pair.message = message;
                }
            }
        }
    }
    fn save_report_verdict(&mut self, verdict: Verdict) {
        let (missing_row, missing_journal) = match &self.pair_report {
            Some(pair) => (
                pair.report.rows.get(pair.selected).is_none(),
                pair.journal.is_none(),
            ),
            None => return,
        };
        if missing_row {
            let message = self.lang.report_no_entries().to_owned();
            if let Some(pair) = self.pair_report.as_mut() {
                pair.message = message;
            }
            return;
        }
        if missing_journal {
            let message = self.lang.report_journal_missing().to_owned();
            if let Some(pair) = self.pair_report.as_mut() {
                pair.message = message;
            }
            return;
        }
        let result = {
            let Some(pair) = &self.pair_report else {
                return;
            };
            let Some(row) = pair.report.rows.get(pair.selected) else {
                return;
            };
            let Some(journal) = pair.journal.as_deref() else {
                return;
            };
            (
                report::append_verdict(journal, &pair.report, row, verdict),
                name(journal),
            )
        };
        match result {
            (Ok(()), journal) => {
                let message = self.lang.report_verdict_saved(verdict, &journal);
                if let Some(pair) = self.pair_report.as_mut() {
                    pair.message = message;
                    pair.last_verdict = Some(verdict);
                }
            }
            (Err(error), _) => {
                let message = self.lang.report_journal_error(&error);
                if let Some(pair) = self.pair_report.as_mut() {
                    pair.message = message;
                }
            }
        }
    }
    fn run_pair_compare(&mut self) {
        self.cancel_pair_compare();
        self.pair_compare = None;
        let options = CompareOptions::default();
        let limits = CompareLimits::default();
        let camera = self.pair_cam;
        let viewport = match compare_viewport(self.w.max(1) as u32, self.h.max(1) as u32, &limits) {
            Ok(viewport) => viewport,
            Err(error) => {
                self.pair_compare = Some(PairCompare::Done {
                    result: Err(error),
                    camera,
                    viewport: (1, 1),
                });
                return;
            }
        };
        let validation = {
            let PairState::Ready(ready) = &self.pair_state else {
                return;
            };
            compare::validate_view_request(viewport, &options, &limits).and_then(|_| {
                ready.frame.with_view(camera, viewport).map_err(|message| {
                    CompareError::Incomplete {
                        reason: compare::IncompleteReason::InvalidFrame,
                        detail: Some(message),
                    }
                })
            })
        };
        let generation = self.pair_compare_gen;
        let token = Arc::new(AtomicBool::new(false));
        match validation {
            Ok(frame) => {
                self.pair_compare = Some(PairCompare::Reference {
                    generation,
                    token,
                    camera,
                    viewport,
                    frame,
                });
                unsafe { notify(self.hwnd, PAIR_STEP) };
            }
            Err(error) => {
                self.pair_compare = Some(PairCompare::Done {
                    result: Err(error),
                    camera,
                    viewport,
                });
            }
        }
    }
    fn jump_to_worst(&mut self) {
        let (camera, viewport, rect) = match &self.pair_compare {
            Some(PairCompare::Done {
                result: Ok(comparison),
                camera,
                viewport,
            }) => match comparison.worst_tiles.first() {
                Some(tile) => (*camera, *viewport, tile.rect),
                None => return,
            },
            _ => return,
        };
        self.pair_cam = jump_camera(camera, viewport, self.pair_viewport(), rect);
    }
    fn pair_overlay_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let (camera, viewport, rect) = match &self.pair_compare {
            Some(PairCompare::Done {
                result: Ok(comparison),
                camera,
                viewport,
            }) => {
                let tile = comparison.worst_tiles.first()?;
                (*camera, *viewport, tile.rect)
            }
            _ => return None,
        };
        tile_overlay_rect(rect, viewport, camera, self.pair_viewport(), self.pair_cam)
    }
    fn pair_has_worst(&self) -> bool {
        match &self.pair_compare {
            Some(PairCompare::Done {
                result: Ok(comparison),
                ..
            }) => !comparison.worst_tiles.is_empty(),
            _ => false,
        }
    }
    unsafe fn paint_pair(&self, dc: HDC) {
        let (w, h) = (self.w, self.h);
        let lang = self.lang;
        let (mx, my) = self.hover;
        let layout = pair_layout(w);
        if let Some((left, top, right, bottom)) = self.pair_overlay_rect() {
            let area = rect(0, layout.bar_h, w, (h - layout.bar_h - PAIR_INFO_H).max(0));
            let l = (left.round() as i32).max(area.left);
            let t = (top.round() as i32).max(area.top);
            let r = (right.round() as i32).min(area.right);
            let b = (bottom.round() as i32).min(area.bottom);
            if r - l >= 2 && b - t >= 2 {
                let color = 0x40d0ff;
                fill(dc, rect(l, t, r - l, 2), color);
                fill(dc, rect(l, b - 2, r - l, 2), color);
                fill(dc, rect(l, t, 2, b - t), color);
                fill(dc, rect(r - 2, t, 2, b - t), color);
            }
        }
        fill(dc, rect(0, 0, w, layout.bar_h), 0x141414);
        fill(dc, rect(0, layout.bar_h - 1, w, 1), 0x303030);
        draw_pair_button(
            dc,
            layout.back,
            lang.pair_back(),
            in_rect(layout.back, mx, my),
            false,
        );
        let source_label = match &self.pair_source {
            Some(path) => lang.pair_source_value(&name(path)),
            None => lang.pair_source_empty().to_owned(),
        };
        draw_pair_button(
            dc,
            layout.source,
            &source_label,
            in_rect(layout.source, mx, my),
            false,
        );
        let candidate_label = match &self.pair_candidate {
            Some(path) => lang.pair_candidate_value(&name(path)),
            None => lang.pair_candidate_empty().to_owned(),
        };
        draw_pair_button(
            dc,
            layout.candidate,
            &candidate_label,
            in_rect(layout.candidate, mx, my),
            false,
        );
        let can_compare = matches!(&self.pair_state, PairState::Ready(_));
        draw_pair_button(
            dc,
            layout.compare,
            lang.pair_compare(),
            in_rect(layout.compare, mx, my),
            can_compare,
        );
        let flip_label = match self.pair_side {
            PairSide::Source => lang.pair_flip_source(),
            PairSide::Candidate => lang.pair_flip_candidate(),
        };
        draw_pair_button(
            dc,
            layout.flip,
            flip_label,
            in_rect(layout.flip, mx, my),
            true,
        );
        let can_jump = self.pair_has_worst();
        let worst_key = settings::get()
            .hotkeys
            .get(Command::Worst)
            .label(lang == Lang::Ru);
        draw_pair_button(
            dc,
            layout.jump,
            &lang.pair_jump(&worst_key),
            in_rect(layout.jump, mx, my),
            can_jump,
        );
        draw_pair_button(
            dc,
            layout.report,
            lang.report_button(),
            in_rect(layout.report, mx, my),
            self.pair_report.is_some(),
        );
        if let (Some(pair), Some(panel)) = (&self.pair_report, self.pair_report_layout()) {
            fill(dc, panel.panel, 0x181818);
            fill(
                dc,
                rect(
                    panel.panel.left,
                    panel.panel.top,
                    panel.panel.right - panel.panel.left,
                    1,
                ),
                0x505050,
            );
            let title = lang.report_panel_title(
                &name(&pair.report.path),
                pair.report.rows.len(),
                pair.report.problem_count(),
            );
            text(dc, panel.header, &title, false, true);
            draw_pair_button(
                dc,
                panel.close,
                lang.report_close(),
                in_rect(panel.close, mx, my),
                false,
            );
            for slot in 0..panel.row_count {
                let index = panel.row_start + slot;
                let Some(row) = pair.report.rows.get(index) else {
                    continue;
                };
                let r = panel.rows[slot];
                let selected = index == pair.selected;
                let hover = in_rect(r, mx, my);
                fill(
                    dc,
                    r,
                    if selected {
                        0x353535
                    } else if hover {
                        0x2a2a2a
                    } else {
                        0x202020
                    },
                );
                let source = pair.report.source_path(row);
                let candidate = pair.report.candidate_path(row);
                let mut line_text = lang.report_row_text(
                    &row.status,
                    &row.reasons_text(),
                    &source.to_string_lossy(),
                    &candidate.to_string_lossy(),
                );
                if selected {
                    if let Some(verdict) = pair.last_verdict {
                        line_text = format!("[{}] {line_text}", lang.verdict_label(verdict));
                    }
                }
                text(dc, r, &line_text, false, selected || hover);
            }
            let has_problems = pair.report.problem_count() > 0;
            draw_pair_button(
                dc,
                panel.prev,
                lang.report_prev_problem(),
                in_rect(panel.prev, mx, my),
                has_problems,
            );
            draw_pair_button(
                dc,
                panel.next,
                lang.report_next_problem(),
                in_rect(panel.next, mx, my),
                has_problems,
            );
            draw_pair_button(
                dc,
                panel.journal,
                lang.report_journal(),
                in_rect(panel.journal, mx, my),
                true,
            );
            let can_verdict =
                pair.journal.is_some() && pair.report.rows.get(pair.selected).is_some();
            draw_pair_button(
                dc,
                panel.accept,
                lang.report_accept(),
                in_rect(panel.accept, mx, my),
                can_verdict,
            );
            draw_pair_button(
                dc,
                panel.reject,
                lang.report_reject(),
                in_rect(panel.reject, mx, my),
                can_verdict,
            );
        }
        let base_y = h - PAIR_INFO_H;
        fill(dc, rect(0, base_y, w, PAIR_INFO_H), 0x121212);
        fill(dc, rect(0, base_y, w, 1), 0x303030);
        let line = |i: i32| rect(12, base_y + 6 + i * 24, (w - 24).max(0), 22);
        let status0: String;
        let mut status1 = String::new();
        let mut warning: Option<&'static str> = None;
        match &self.pair_state {
            PairState::Empty => {
                status0 = lang.pair_empty().to_owned();
            }
            PairState::Loading { .. } => {
                status0 = lang.pair_loading(
                    &name(self.pair_source.as_deref().unwrap_or(Path::new(""))),
                    &name(self.pair_candidate.as_deref().unwrap_or(Path::new(""))),
                );
            }
            PairState::Failed(failure) => {
                status0 = match failure {
                    PairFailure::Source(error) => lang.pair_source_failed(
                        &name(self.pair_source.as_deref().unwrap_or(Path::new(""))),
                        error,
                    ),
                    PairFailure::Candidate(error) => lang.pair_candidate_failed(
                        &name(self.pair_candidate.as_deref().unwrap_or(Path::new(""))),
                        error,
                    ),
                    PairFailure::Frame(error) => lang.pair_load_failed(error),
                };
            }
            PairState::Ready(_) => match &self.pair_compare {
                None => {
                    status0 = lang.pair_no_compare().to_owned();
                }
                Some(PairCompare::Done {
                    result: Ok(comparison),
                    ..
                }) => {
                    status0 = lang.pair_summary(
                        comparison.tiles_with_differences,
                        comparison.coverage.missing_pixels,
                        comparison.coverage.extra_pixels,
                        comparison.depth.mismatch_pixels,
                        comparison.base_color.changed_pixels,
                        comparison.alpha.visible.missing_pixels
                            + comparison.alpha.visible.extra_pixels,
                    );
                    status1 = match comparison.worst_tiles.first() {
                        Some(tile) => {
                            let reasons: Vec<&'static str> =
                                tile.reasons.iter().map(|r| lang.tile_reason(*r)).collect();
                            lang.pair_worst(
                                1,
                                comparison.worst_tiles.len(),
                                tile.rect.x,
                                tile.rect.y,
                                tile.rect.width,
                                tile.rect.height,
                                &reasons.join(", "),
                            )
                        }
                        None => lang.pair_no_worst().to_owned(),
                    };
                    if comparison.alpha.blend.blend_dependent {
                        warning = Some(lang.pair_blend_warning());
                    }
                }
                Some(PairCompare::Done {
                    result: Err(error), ..
                }) => {
                    status0 = match error.status() {
                        CompareStatus::Cancelled => lang.pair_compare_cancelled().to_owned(),
                        CompareStatus::Incomplete => {
                            lang.pair_incomplete(error.code(), &compare_error_detail(error))
                        }
                        CompareStatus::Complete | CompareStatus::Error => {
                            lang.pair_error(error.code(), &compare_error_detail(error))
                        }
                    };
                }
                Some(_) => {
                    status0 = lang.pair_compare_working().to_owned();
                }
            },
        }
        if let Some(pair) = &self.pair_report {
            if let Some(row) = pair.report.rows.get(pair.selected) {
                let source = pair.report.source_path(row);
                let candidate = pair.report.candidate_path(row);
                status1 = lang.report_row_text(
                    &row.status,
                    &row.reasons_text(),
                    &source.to_string_lossy(),
                    &candidate.to_string_lossy(),
                );
            }
        }
        text(dc, line(0), &status0, false, true);
        if !status1.is_empty() {
            text(dc, line(1), &status1, false, true);
        }
        let report_message = self
            .pair_report
            .as_ref()
            .map(|pair| pair.message.as_str())
            .filter(|message| !message.is_empty());
        let bindings = settings::get().hotkeys;
        let pair_hint = lang.pair_hint(
            &bindings.get(Command::Flip).label(lang == Lang::Ru),
            &bindings.get(Command::Worst).label(lang == Lang::Ru),
        );
        let hint = report_message.or(warning).unwrap_or(&pair_hint);
        text(
            dc,
            line(2),
            hint,
            false,
            report_message.is_none() && warning.is_none(),
        );
        if !matches!(&self.pair_state, PairState::Ready(_)) {
            let center = rect(
                20,
                layout.bar_h + (h - layout.bar_h - PAIR_INFO_H) / 2 - 24,
                (w - 40).max(0),
                48,
            );
            text(dc, center, &status0, true, true);
        }
    }
    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis().min(u64::MAX as u128) as u64
    }
    unsafe fn start_notice_timer(&self) -> bool {
        SetTimer(self.hwnd, NOTICE_TIMER, NOTICE_FRAME_MS, None) != 0
    }
    unsafe fn sync_notice_hover(&mut self, pos: Option<(i32, i32)>, now_ms: u64) -> bool {
        let hwnd = self.hwnd;
        let w = self.w;
        let (step, was_paused, paused) = {
            let Some(notice) = &mut self.notice else {
                return false;
            };
            let (over_notice, over_button) = notice_hit(w, pos);
            let was_paused = notice.timer.paused;
            let step = notice.timer.hover(now_ms, over_notice, over_button);
            (step, was_paused, notice.timer.paused)
        };
        if step == NoticeStep::Clear {
            self.notice = None;
            let _ = KillTimer(hwnd, NOTICE_TIMER);
            return true;
        }
        if was_paused != paused {
            if paused {
                let _ = KillTimer(hwnd, NOTICE_TIMER);
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    ..Default::default()
                });
            } else if !self.start_notice_timer() {
                self.notice = None;
                let _ = KillTimer(hwnd, NOTICE_TIMER);
                return true;
            }
        }
        step == NoticeStep::Redraw
    }
    unsafe fn paint_notice(&self, dc: HDC) {
        let Some(notice) = &self.notice else {
            return;
        };
        let w = self.w;
        let r = notice_rect(w);
        fill(dc, r, 0x303030);
        fill(dc, rect(r.left, r.top, r.right - r.left, 1), 0x606060);
        let button = notice_button_rect(w);
        let over = notice.timer.button_hover || in_rect(button, self.hover.0, self.hover.1);
        fill(dc, button, if over { 0x555555 } else { 0x404040 });
        text(dc, button, self.lang.cancel(), true, true);
        text(
            dc,
            RECT {
                left: r.left + 16,
                top: r.top,
                right: button.left - 12,
                bottom: r.bottom - 4,
            },
            &notice.message,
            false,
            true,
        );
        let bar_y = r.bottom - 4;
        let width = r.right - r.left;
        fill(dc, rect(r.left, bar_y, width, 4), 0x181818);
        let progress = notice_progress_width(width, notice.timer.remaining_ms);
        if progress > 0 {
            fill(dc, rect(r.left, bar_y, progress, 4), 0xffffff);
        }
    }
    unsafe fn stop_rig_timer(&self) {
        let _ = KillTimer(self.hwnd, RIG_TIMER);
    }
    unsafe fn start_rig_timer(&self) -> bool {
        SetTimer(self.hwnd, RIG_TIMER, rig_ui::RIG_FRAME_MS, None) != 0
    }
    unsafe fn reset_rig_work(&mut self) {
        let _ = KillTimer(self.hwnd, GIF_TIMER);
        self.gif_job = None;
        self.gif_status.clear();
        if let Some(token) = self.rig_token.take() {
            token.store(true, Ordering::Relaxed);
        }
        self.stop_rig_timer();
        self.rig_gen = self.rig_gen.wrapping_add(1);
        self.rig_state = RigState::Off;
        self.rig_lines = None;
        self.rig_points = Vec::new();
        self.rig_skin_buffers = graphics::SkinUpdateBuffers::default();
        self.rig_last_tick = None;
        if self.rig_scrubbing {
            self.rig_scrubbing = false;
            let _ = ReleaseCapture();
        }
    }
    unsafe fn cancel_rig_mode(&mut self) {
        self.reset_rig_work();
        self.rig_mode = false;
        self.rig_message = None;
    }
    unsafe fn rig_error(&mut self, message: String) {
        let _ = KillTimer(self.hwnd, GIF_TIMER);
        self.gif_job = None;
        self.stop_rig_timer();
        self.rig_state = RigState::Failed { message };
        self.rig_lines = None;
        self.rig_points = Vec::new();
        self.rig_skin_buffers = graphics::SkinUpdateBuffers::default();
        self.rig_last_tick = None;
        if self.rig_scrubbing {
            self.rig_scrubbing = false;
            let _ = ReleaseCapture();
        }
    }
    unsafe fn toggle_rig(&mut self, renderer: &Renderer) -> bool {
        if self.rig_mode {
            self.cancel_rig_mode();
            return true;
        }
        let Some(path) = self.lib.files.get(self.idx).cloned() else {
            return false;
        };
        self.rig_message = None;
        if !rig_ui::supports_rig(&path) {
            self.rig_message = Some(if rig_ui::is_fbx(&path) {
                self.lang.rig_fbx_unsupported().into()
            } else {
                self.lang.rig_only_gltf().into()
            });
            return true;
        }
        if !matches!(self.lib.get(self.idx), Some(Ok(_))) {
            self.rig_message = Some(self.lang.rig_model_loading().into());
            return true;
        }
        self.reset_rig_work();
        if self.panel {
            self.panel = false;
            self.browser = false;
            self.browser_close_edit();
            self.plan();
            self.sync_blender_tooltip();
        }
        let generation = self.rig_gen;
        self.rig_mode = true;
        self.rig_state = RigState::Loading {
            generation,
            path: path.clone(),
        };
        self.launch_rig_load(path, generation, renderer.device.clone());
        true
    }
    unsafe fn launch_rig_load(&mut self, path: PathBuf, generation: u64, device: ID3D11Device) {
        let token = Arc::new(AtomicBool::new(false));
        let worker_token = token.clone();
        let tx = self.rig_tx.clone();
        let hwnd = self.hwnd.0 as usize;
        let worker_path = path.clone();
        let spawned = std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    model::with_cancel(worker_token.clone(), || {
                        let data = model::read(&worker_path, 256 << 20)?;
                        let parent = worker_path
                            .parent()
                            .filter(|parent| !parent.as_os_str().is_empty())
                            .unwrap_or_else(|| Path::new("."));
                        let loaded = crate::gltf_rig::load_gltf_rig_with_skin(&data, parent)?;
                        let skin = if loaded
                            .rig
                            .meshes
                            .iter()
                            .any(|mesh| !mesh.indices.is_empty())
                        {
                            Some(graphics::build_skin_scene(
                                &device,
                                &loaded.rig,
                                loaded.skin,
                            )?)
                        } else {
                            None
                        };
                        Ok(RigLoaded {
                            rig: loaded.rig,
                            skin,
                        })
                    })
                }))
                .unwrap_or_else(|_| Err(tr("Rig parsing failed", "Ошибка разбора рига").into()));
                let _ = tx.send(RigCompletion {
                    generation,
                    path: worker_path,
                    result,
                });
                notify(HWND(hwnd as _), RIG_DONE);
            });
        match spawned {
            Ok(_) => self.rig_token = Some(token),
            Err(error) => {
                self.rig_token = None;
                self.rig_error(tr_owned(
                    format!("Could not start rig load: {error}"),
                    format!("Не удалось запустить загрузку рига: {error}"),
                ));
            }
        }
    }
    unsafe fn activate_rig(
        &mut self,
        renderer: &Renderer,
        loaded: RigLoaded,
    ) -> std::result::Result<(), String> {
        let RigLoaded { rig, mut skin } = loaded;
        let scene = self
            .lib
            .get(self.idx)
            .and_then(|loaded| loaded.as_ref().ok())
            .ok_or_else(|| tr("Model is still loading", "Модель ещё загружается").to_string())?;
        let frame = rig_ui::RigFrame::from_bounds(
            scene.meta.bounds_min,
            scene.meta.bounds_max,
            scene.meta.dimensions,
        )
        .ok_or_else(|| tr("Invalid frame", "Некорректный кадр").to_string())?;
        let fit = scene.fit;
        let skin_index = rig_ui::selected_skin(&rig);
        let links = skin_index
            .map(|index| rig_ui::skeleton_links(&rig, index))
            .unwrap_or_default();
        let hierarchy = rig_ui::hierarchy_lines(&rig, skin_index, rig_ui::MAX_OVERLAY_LINES);
        let joints = skin_index
            .and_then(|index| rig.skins.get(index))
            .map(|skin| skin.joints.len())
            .unwrap_or(rig.nodes.len());
        let title = self.lang.rig_title(joints, rig.clips.len());
        let clip_labels = rig
            .clips
            .iter()
            .enumerate()
            .map(|(index, clip)| {
                self.lang
                    .rig_clip_prefix(index + 1, rig.clips.len(), &clip.name)
            })
            .collect();
        let playback = rig_ui::RigPlayback::new(
            rig.clips.len(),
            rig.clips.first().map(|clip| clip.duration).unwrap_or(0.0),
        );
        let mut pose = crate::rig::Pose {
            trs: Vec::new(),
            local: Vec::new(),
            global: Vec::new(),
        };
        if rig.clips.is_empty() {
            rig.rest_pose_into(&mut pose);
        } else {
            rig.pose_into(&mut pose, 0, 0.0)
                .map_err(|error| error.to_string())?;
        }
        let capacity = links.len().saturating_mul(2).max(2);
        let mut lines = LineBatch::new(&renderer.device, capacity).map_err(|e| e.to_string())?;
        self.rig_points.clear();
        rig_ui::skeleton_vertices(&rig, &links, &pose, &frame, &mut self.rig_points)
            .map_err(|error| error.to_string())?;
        renderer
            .update_lines(&mut lines, &self.rig_points)
            .map_err(|e| e.to_string())?;
        self.rig_skin_buffers = graphics::SkinUpdateBuffers::default();
        if let Some(skin_scene) = skin.as_mut() {
            skin_scene.fit = fit;
            skin_scene.variant = self.material_variant;
            renderer
                .update_skin(skin_scene, &rig, &pose, &frame, &mut self.rig_skin_buffers)
                .map_err(|e| e.to_string())?;
        }
        let playing = playback.playing;
        self.rig_state = RigState::Ready {
            rig: Box::new(rig),
            skin,
            pose,
            links,
            hierarchy,
            title,
            clip_labels,
            playback,
            frame,
        };
        self.rig_lines = Some(lines);
        if playing {
            self.rig_last_tick = Some(Instant::now());
            if !self.start_rig_timer() {
                if let RigState::Ready { playback, .. } = &mut self.rig_state {
                    playback.playing = false;
                }
            }
        }
        Ok(())
    }
    unsafe fn rig_refresh_pose(&mut self, renderer: &Renderer) -> std::result::Result<(), String> {
        let View {
            rig_state,
            rig_lines,
            rig_points,
            rig_skin_buffers,
            ..
        } = self;
        let RigState::Ready {
            rig,
            skin,
            pose,
            links,
            playback,
            frame,
            ..
        } = rig_state
        else {
            return Ok(());
        };
        let frame = *frame;
        if rig.clips.is_empty() {
            rig.rest_pose_into(pose);
        } else {
            rig.pose_into(pose, playback.clip, playback.time)
                .map_err(|error| error.to_string())?;
        }
        let mut points = std::mem::take(rig_points);
        points.clear();
        let map_result =
            rig_ui::skeleton_vertices(&**rig, links.as_slice(), &*pose, &frame, &mut points)
                .map_err(|error| error.to_string());
        let update_result = if map_result.is_ok() {
            match rig_lines {
                Some(lines) => renderer
                    .update_lines(lines, &points)
                    .map_err(|error| error.to_string()),
                None => Ok(()),
            }
        } else {
            Ok(())
        };
        let skin_result = if map_result.is_ok() && update_result.is_ok() {
            match skin {
                Some(skin_scene) => renderer
                    .update_skin(skin_scene, &**rig, &*pose, &frame, rig_skin_buffers)
                    .map_err(|error| error.to_string()),
                None => Ok(()),
            }
        } else {
            Ok(())
        };
        *rig_points = points;
        map_result?;
        update_result?;
        skin_result?;
        Ok(())
    }
    unsafe fn rig_set_clip(&mut self, renderer: &Renderer, delta: isize) -> bool {
        let mut stop_timer = false;
        let mut reset_tick = false;
        let changed = match &mut self.rig_state {
            RigState::Ready { rig, playback, .. } => {
                match rig_ui::step_clip(playback.clip, rig.clips.len(), delta) {
                    Some(next) if next != playback.clip => {
                        playback.clip = next;
                        playback.time = 0.0;
                        if rig_ui::RigPlayback::duration(rig, next) <= 0.0 {
                            playback.playing = false;
                            stop_timer = true;
                        } else if playback.playing {
                            reset_tick = true;
                        }
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if stop_timer {
            self.stop_rig_timer();
            self.rig_last_tick = None;
        }
        if reset_tick {
            self.rig_last_tick = Some(Instant::now());
        }
        if changed {
            if let Err(error) = self.rig_refresh_pose(renderer) {
                self.rig_error(error);
            }
        }
        changed
    }
    unsafe fn rig_toggle_play(&mut self, _renderer: &Renderer) -> bool {
        let (mut start, mut stop) = (false, false);
        let toggled = match &mut self.rig_state {
            RigState::Ready { rig, playback, .. } => {
                let duration = rig_ui::RigPlayback::duration(rig, playback.clip);
                if playback.toggle(duration) {
                    start = true;
                } else {
                    stop = true;
                }
                true
            }
            _ => false,
        };
        if !toggled {
            return false;
        }
        if stop {
            self.stop_rig_timer();
            self.rig_last_tick = None;
        }
        if start {
            self.rig_last_tick = Some(Instant::now());
            if !self.start_rig_timer() {
                self.rig_error(
                    tr(
                        "Could not start playback timer",
                        "Не удалось запустить таймер воспроизведения",
                    )
                    .into(),
                );
            }
        }
        true
    }
    unsafe fn rig_seek(&mut self, renderer: &Renderer, x: i32) -> bool {
        let Some(layout) = self.rig_layout() else {
            return false;
        };
        let fraction = rig_ui::timeline_fraction(layout.timeline, x);
        let changed = match &mut self.rig_state {
            RigState::Ready { rig, playback, .. } => {
                let duration = rig_ui::RigPlayback::duration(rig, playback.clip);
                playback.seek(fraction, duration)
            }
            _ => false,
        };
        if changed {
            if let Err(error) = self.rig_refresh_pose(renderer) {
                self.rig_error(error);
            }
        }
        changed
    }
    fn gif_available(&self) -> bool {
        matches!(&self.rig_state, RigState::Ready { rig, skin: Some(_), playback, .. }
            if rig_ui::RigPlayback::duration(rig, playback.clip) > 0.0)
    }
    unsafe fn gif_error(&mut self, error: &str) {
        self.gif_status = self.lang.pick("GIF failed", "Ошибка GIF").into();
        let title = HSTRING::from(self.lang.pick("GIF export", "Экспорт GIF"));
        let message = HSTRING::from(error);
        MessageBoxW(self.hwnd, &message, &title, MB_OK | MB_ICONERROR);
        repost_modal(self.hwnd);
    }
    unsafe fn resume_gif_playback(
        &mut self,
        renderer: &Renderer,
        saved: rig_ui::RigPlayback,
    ) -> std::result::Result<(), String> {
        if let RigState::Ready { playback, .. } = &mut self.rig_state {
            *playback = saved;
        } else {
            return Err(self
                .lang
                .pick("Animation unloaded", "Анимация выгружена")
                .into());
        }
        if let Err(error) = self.rig_refresh_pose(renderer) {
            if let RigState::Ready { playback, .. } = &mut self.rig_state {
                playback.playing = false;
            }
            self.rig_last_tick = None;
            self.stop_rig_timer();
            return Err(error);
        }
        self.rig_last_tick = if saved.playing {
            Some(Instant::now())
        } else {
            None
        };
        if saved.playing && !self.start_rig_timer() {
            if let RigState::Ready { playback, .. } = &mut self.rig_state {
                playback.playing = false;
            }
            return Err(self
                .lang
                .pick(
                    "Could not resume animation timer",
                    "Не удалось возобновить анимацию",
                )
                .into());
        }
        if self.trace {
            if let RigState::Ready { playback, .. } = &self.rig_state {
                eprintln!(
                    "gif restored {} {:.9} {}",
                    playback.clip, playback.time, playback.playing
                );
            }
        }
        Ok(())
    }
    unsafe fn start_gif(&mut self, renderer: &Renderer) -> bool {
        if self.gif_job.is_some() || !self.gif_available() {
            return false;
        }
        let Some(model_path) = self.lib.files.get(self.idx) else {
            return false;
        };
        let RigState::Ready { rig, playback, .. } = &self.rig_state else {
            return false;
        };
        let saved = *playback;
        let duration = rig_ui::RigPlayback::duration(rig, saved.clip);
        let Some(plan) =
            gif_export::Plan::new(duration, (self.w.max(0) as u32, self.h.max(0) as u32))
        else {
            self.gif_error(self.lang.pick(
                "Invalid or too long animation (maximum 10 minutes)",
                "Некорректная или слишком длинная анимация (максимум 10 минут)",
            ));
            return true;
        };
        let filename = gif_export::default_name(model_path, &rig.clips[saved.clip].name);
        let filter = self.lang.pick(
            "Animated GIF (*.gif)\0*.gif\0\0",
            "Анимированный GIF (*.gif)\0*.gif\0\0",
        );
        let filter = HSTRING::from(filter);
        let camera = if self.gif_base_camera {
            Camera::default()
        } else {
            self.cam
        };
        if self.trace {
            eprintln!(
                "gif saved {} {:.9} {}",
                saved.clip, saved.time, saved.playing
            );
        }
        self.stop_rig_timer();
        let Some(destination) = choose_file(
            self.hwnd,
            PCWSTR(filter.as_ptr()),
            true,
            w!("gif"),
            &filename,
            true,
        ) else {
            if let Err(error) = self.resume_gif_playback(renderer, saved) {
                self.gif_error(&error);
            }
            return true;
        };
        let replace = destination.exists();
        let filename = name(&destination);
        let setup = (|| -> std::result::Result<GifJob, String> {
            let target = renderer
                .snapshot_target(plan.size)
                .map_err(|e| e.to_string())?;
            let writer = gif_export::Writer::new(destination, plan.size, replace)?;
            Ok(GifJob {
                writer,
                target,
                plan,
                index: 0,
                saved_playback: saved,
                camera,
                textured: self.textures,
                edges: self.edges,
                filename,
                variant: self.material_variant,
            })
        })();
        match setup {
            Ok(job) => {
                if SetTimer(self.hwnd, GIF_TIMER, rig_ui::RIG_FRAME_MS, None) == 0 {
                    drop(job);
                    let _ = self.resume_gif_playback(renderer, saved);
                    self.gif_error(self.lang.pick(
                        "Could not start export timer",
                        "Не удалось запустить таймер экспорта",
                    ));
                } else {
                    if let RigState::Ready { playback, .. } = &mut self.rig_state {
                        playback.playing = false;
                    }
                    self.gif_status = self.lang.pick("Esc to cancel", "Esc — отмена").into();
                    self.gif_job = Some(job);
                }
            }
            Err(error) => {
                let restored = self.resume_gif_playback(renderer, saved);
                self.gif_error(
                    &restored
                        .err()
                        .map_or(error.clone(), |e| format!("{error}\n{e}")),
                );
            }
        }
        true
    }
    unsafe fn stop_gif(
        &mut self,
        renderer: &Renderer,
        cancel: bool,
        error: Option<String>,
    ) -> bool {
        let _ = KillTimer(self.hwnd, GIF_TIMER);
        let Some(job) = self.gif_job.take() else {
            return false;
        };
        let restored = self.resume_gif_playback(renderer, job.saved_playback);
        if let Some(error) = error.or_else(|| restored.err()) {
            drop(job);
            self.gif_error(&error);
        } else if cancel {
            drop(job);
            self.gif_status = self.lang.pick("Cancelled", "Отменено").into();
        } else {
            let filename = job.filename.clone();
            match job.writer.finish() {
                Ok(()) => {
                    self.gif_status = tr_owned(
                        format!("Saved: {filename}"),
                        format!("Сохранено: {filename}"),
                    )
                }
                Err(error) => self.gif_error(&error),
            }
        }
        true
    }
    unsafe fn gif_tick(&mut self, renderer: &Renderer) -> bool {
        let Some(mut job) = self.gif_job.take() else {
            let _ = KillTimer(self.hwnd, GIF_TIMER);
            return false;
        };
        let (time, delay) = job.plan.sample(job.index);
        let result = (|| -> std::result::Result<(), String> {
            let RigState::Ready { playback, .. } = &mut self.rig_state else {
                return Err(self
                    .lang
                    .pick("Animation unloaded", "Анимация выгружена")
                    .into());
            };
            playback.clip = job.saved_playback.clip;
            playback.time = time;
            self.rig_refresh_pose(renderer)?;
            let scene = self
                .lib
                .get(self.idx)
                .and_then(|loaded| loaded.as_ref().ok())
                .ok_or_else(|| {
                    self.lang
                        .pick("Model unloaded", "Модель выгружена")
                        .to_owned()
                })?;
            let RigState::Ready {
                skin: Some(skin), ..
            } = &self.rig_state
            else {
                return Err(self
                    .lang
                    .pick(
                        "Animated mesh unavailable",
                        "Анимированная сетка недоступна",
                    )
                    .into());
            };
            let mut pixels = renderer
                .snapshot_frame(
                    &job.target,
                    scene,
                    Some(skin),
                    job.variant,
                    job.camera,
                    job.textured,
                    job.edges,
                )
                .map_err(|e| e.to_string())?;
            job.writer.write(&mut pixels, delay)?;
            Ok(())
        })();
        if result.is_ok() {
            job.index += 1;
        }
        let complete = job.index == job.plan.frames;
        self.gif_job = Some(job);
        if complete || result.is_err() {
            return self.stop_gif(renderer, false, result.err());
        }
        true
    }
    fn rig_layout(&self) -> Option<rig_ui::RigLayout> {
        if self.pair || self.panel || !self.rig_mode {
            return None;
        }
        let lines = match &self.rig_state {
            RigState::Ready { hierarchy, .. } => hierarchy.len(),
            RigState::Loading { .. } | RigState::Failed { .. } => 1,
            RigState::Off => return None,
        };
        Some(rig_ui::layout(self.w, self.h, lines))
    }
    fn rig_hit_zone(&self, x: i32, y: i32) -> bool {
        self.rig_layout()
            .is_some_and(|layout| rig_ui::hit_test(&layout, x, y) != rig_ui::RigHit::None)
    }
    unsafe fn rig_mouse_down(&mut self, renderer: &Renderer, x: i32, y: i32) -> Option<bool> {
        let layout = self.rig_layout()?;
        if !matches!(&self.rig_state, RigState::Ready { .. }) {
            return layout.panel.contains(x, y).then_some(false);
        }
        match rig_ui::hit_test(&layout, x, y) {
            rig_ui::RigHit::None => None,
            rig_ui::RigHit::Panel => Some(false),
            rig_ui::RigHit::PrevClip => Some(self.rig_set_clip(renderer, -1)),
            rig_ui::RigHit::NextClip => Some(self.rig_set_clip(renderer, 1)),
            rig_ui::RigHit::PlayPause => Some(self.rig_toggle_play(renderer)),
            rig_ui::RigHit::ExportGif => Some(self.start_gif(renderer)),
            rig_ui::RigHit::GifBase => {
                if self.gif_available() {
                    self.gif_base_camera = !self.gif_base_camera;
                }
                Some(true)
            }
            rig_ui::RigHit::Timeline => {
                let has_duration = match &self.rig_state {
                    RigState::Ready { rig, playback, .. } => {
                        rig_ui::RigPlayback::duration(rig, playback.clip) > 0.0
                    }
                    _ => false,
                };
                if !has_duration {
                    return Some(false);
                }
                self.rig_scrubbing = true;
                let _ = SetCapture(self.hwnd);
                let _ = self.rig_seek(renderer, x);
                Some(true)
            }
        }
    }
    unsafe fn rig_timer_tick(&mut self, renderer: &Renderer) -> bool {
        let now = Instant::now();
        let last = self.rig_last_tick;
        self.rig_last_tick = Some(now);
        let dt = last
            .map(|last| now.saturating_duration_since(last).as_secs_f32())
            .unwrap_or(0.0);
        let mut need_pose = false;
        let mut stop = false;
        if let RigState::Ready { rig, playback, .. } = &mut self.rig_state {
            if !playback.playing {
                stop = true;
            } else {
                let duration = rig_ui::RigPlayback::duration(rig, playback.clip);
                if duration <= 0.0 {
                    playback.playing = false;
                    stop = true;
                } else if playback.advance(dt, duration) {
                    need_pose = true;
                }
            }
        } else {
            stop = true;
        }
        if stop {
            self.stop_rig_timer();
        }
        if need_pose {
            if let Err(error) = self.rig_refresh_pose(renderer) {
                self.rig_error(error);
            }
            return true;
        }
        false
    }
    fn variant_scene(&self) -> Option<&Scene> {
        if self.panel || self.pair {
            return None;
        }
        self.lib
            .get(self.idx)?
            .as_ref()
            .ok()
            .filter(|scene| !scene.variant_ids.is_empty())
    }
    fn variant_layout(&self) -> Option<(RECT, usize)> {
        let scene = self.variant_scene()?;
        let width = (self.w - 20).clamp(0, 280);
        if width == 0 {
            return None;
        }
        let y = if self.w < 650 {
            self.rig_layout().map_or(42, |rig| {
                let below = rig.panel.bottom() + 4;
                if below + 80 < self.h - 102 {
                    below
                } else {
                    42
                }
            })
        } else {
            42
        };
        let button = rect(self.w - width - 10, y, width, 28);
        let rows = (scene.variant_ids.len() + 1)
            .min(10)
            .min(((self.h - button.bottom - 32) / 24).max(0) as usize);
        (rows > 0).then_some((button, rows))
    }
    fn variant_zone(&self, x: i32, y: i32) -> bool {
        self.variant_layout().is_some_and(|(button, rows)| {
            in_rect(button, x, y)
                || self.variant_open
                    && in_rect(
                        rect(
                            button.left,
                            button.bottom,
                            button.right - button.left,
                            rows as i32 * 24,
                        ),
                        x,
                        y,
                    )
        })
    }
    unsafe fn paint_variant(&self, dc: HDC) {
        let Some((button, rows)) = self.variant_layout() else {
            return;
        };
        let Some(scene) = self.variant_scene() else {
            return;
        };
        let label = self
            .material_variant
            .and_then(|id| scene.meta.material_variants.get(id).map(String::as_str))
            .unwrap_or(self.lang.pick("Original", "Оригинал"));
        fill(dc, button, 0x303030);
        let mut title = Utf16Text::<192>::new();
        let _ = write!(
            &mut title,
            "{}: {label}",
            self.lang.pick("Material", "Материал")
        );
        text_units(
            dc,
            rect(
                button.left + 6,
                button.top,
                button.right - button.left - 30,
                28,
            ),
            &mut title.units[..title.len],
            false,
            true,
        );
        text_cached(
            dc,
            rect(button.right - 24, button.top, 24, 28),
            if self.variant_open { "▲" } else { "▼" },
            true,
            true,
        );
        if !self.variant_open {
            return;
        }
        let count = scene.variant_ids.len() + 1;
        let scroll = self.variant_scroll.min(count.saturating_sub(rows));
        for row in 0..rows {
            let i = scroll + row;
            let id = if i == 0 {
                None
            } else {
                Some(scene.variant_ids[i - 1])
            };
            let label = id
                .and_then(|id| scene.meta.material_variants.get(id).map(String::as_str))
                .unwrap_or(self.lang.pick("Original", "Оригинал"));
            let r = rect(
                button.left,
                button.bottom + row as i32 * 24,
                button.right - button.left,
                24,
            );
            let selected = id == self.material_variant;
            fill(dc, r, if selected { 0x484848 } else { 0x202020 });
            text_cached(
                dc,
                rect(r.left + 4, r.top, 19, 24),
                if selected { "✓" } else { "" },
                true,
                true,
            );
            text_cached(
                dc,
                rect(r.left + 24, r.top, r.right - r.left - 30, 24),
                label,
                false,
                true,
            );
        }
    }
    unsafe fn select_variant(&mut self, renderer: &Renderer, id: Option<usize>) {
        let previous = self.material_variant;
        if previous == id {
            return;
        }
        self.material_variant = id;
        if let RigState::Ready {
            skin: Some(skin), ..
        } = &mut self.rig_state
        {
            skin.variant = id;
            if let Err(error) = self.rig_refresh_pose(renderer) {
                self.material_variant = previous;
                if let RigState::Ready {
                    skin: Some(skin), ..
                } = &mut self.rig_state
                {
                    skin.variant = previous;
                }
                if self.rig_refresh_pose(renderer).is_err() {
                    self.rig_error(error);
                }
            }
        }
        if self.trace {
            if let RigState::Ready { playback, .. } = &self.rig_state {
                eprintln!(
                    "variant selected {:?} {} {:.9} {}",
                    self.material_variant, playback.clip, playback.time, playback.playing
                );
            } else {
                eprintln!("variant selected {:?} static", self.material_variant);
            }
        }
    }
    unsafe fn variant_mouse_down(&mut self, renderer: &Renderer, x: i32, y: i32) -> bool {
        let Some((button, rows)) = self.variant_layout() else {
            self.variant_open = false;
            return false;
        };
        if in_rect(button, x, y) {
            self.variant_open = !self.variant_open;
            if self.variant_open {
                let Some(scene) = self.variant_scene() else {
                    return true;
                };
                let index = self
                    .material_variant
                    .and_then(|id| scene.variant_ids.iter().position(|&v| v == id))
                    .map_or(0, |i| i + 1);
                self.variant_scroll = index.saturating_sub(rows - 1);
            }
            return true;
        }
        if !self.variant_open {
            return false;
        }
        self.variant_open = false;
        if in_rect(
            rect(
                button.left,
                button.bottom,
                button.right - button.left,
                rows as i32 * 24,
            ),
            x,
            y,
        ) {
            if let Some(scene) = self.variant_scene() {
                let count = scene.variant_ids.len() + 1;
                let index = self.variant_scroll.min(count.saturating_sub(rows))
                    + (y - button.bottom) as usize / 24;
                let selected = if index == 0 {
                    None
                } else {
                    scene.variant_ids.get(index - 1).copied()
                };
                self.select_variant(renderer, selected);
            }
        }
        true
    }
    unsafe fn paint_rig(&self, dc: HDC) {
        let Some(layout) = self.rig_layout() else {
            return;
        };
        let panel = srect(layout.panel);
        fill(dc, panel, 0x202020);
        fill(
            dc,
            rect(panel.left, panel.top, panel.right - panel.left, 1),
            0x606060,
        );
        let header = rect(
            panel.left + 8,
            panel.top + 4,
            panel.right - panel.left - 16,
            22,
        );
        match &self.rig_state {
            RigState::Loading { path, .. } => {
                let message = self.lang.rig_loading(&name(path));
                text(dc, header, &message, false, true);
            }
            RigState::Failed { message } => {
                let message = self.lang.rig_failed(message);
                text(dc, header, &message, false, true);
            }
            RigState::Ready {
                rig,
                hierarchy,
                title,
                clip_labels,
                playback,
                ..
            } => {
                text_cached(dc, header, title, false, true);
                let rows = (((panel.bottom - (panel.top + 26)) / 18).max(0) as usize)
                    .min(rig_ui::MAX_OVERLAY_LINES + 1);
                for (i, line) in hierarchy.iter().take(rows).enumerate() {
                    let row = rect(
                        panel.left + 8,
                        panel.top + 26 + i as i32 * 18,
                        panel.right - panel.left - 16,
                        18,
                    );
                    text_cached(dc, row, line, false, false);
                }
                let bar = srect(layout.bar);
                fill(dc, bar, 0x181818);
                let strip = rect(bar.left, bar.top - 22, bar.right - bar.left, 20);
                fill(dc, strip, 0x181818);
                let duration = rig_ui::RigPlayback::duration(rig, playback.clip);
                let label_rect = rect(
                    strip.left + 6,
                    strip.top,
                    strip.right - strip.left - 12,
                    strip.bottom - strip.top,
                );
                match clip_labels.get(playback.clip) {
                    Some(prefix) => {
                        let mut buffer = Utf16Text::<192>::new();
                        let _ = write!(
                            &mut buffer,
                            "{prefix}{:.2} / {:.2}{}",
                            playback.time,
                            duration,
                            self.lang.rig_time_unit()
                        );
                        let len = buffer.len;
                        text_units(dc, label_rect, &mut buffer.units[..len], false, true);
                    }
                    None => text_cached(dc, label_rect, self.lang.rig_no_clips(), false, true),
                }
                let play_enabled = duration > 0.0;
                let play_label = if playback.playing {
                    self.lang.rig_pause()
                } else {
                    self.lang.rig_play()
                };
                fill(
                    dc,
                    srect(layout.play),
                    if play_enabled { 0x383838 } else { 0x181818 },
                );
                text_cached(dc, srect(layout.play), play_label, true, play_enabled);
                let clips_enabled = rig.clips.len() > 1;
                fill(
                    dc,
                    srect(layout.prev),
                    if clips_enabled { 0x383838 } else { 0x181818 },
                );
                text_cached(dc, srect(layout.prev), "<", true, clips_enabled);
                fill(
                    dc,
                    srect(layout.next),
                    if clips_enabled { 0x383838 } else { 0x181818 },
                );
                text_cached(dc, srect(layout.next), ">", true, clips_enabled);
                let timeline = srect(layout.timeline);
                fill(dc, timeline, 0x303030);
                if duration > 0.0 {
                    let fraction = (playback.time / duration).clamp(0.0, 1.0);
                    let width = ((timeline.right - timeline.left) as f32 * fraction).round() as i32;
                    fill(
                        dc,
                        rect(
                            timeline.left,
                            timeline.top,
                            width,
                            timeline.bottom - timeline.top,
                        ),
                        0xffffff,
                    );
                }
                let gif_enabled = self.gif_available();
                if layout.gif.height > 0 {
                    fill(
                        dc,
                        srect(layout.gif),
                        if gif_enabled { 0x383838 } else { 0x181818 },
                    );
                    if let Some(job) = &self.gif_job {
                        let label = format!("{}/{} ×", job.index, job.plan.frames);
                        text_cached(dc, srect(layout.gif), &label, true, true);
                    } else {
                        text_cached(
                            dc,
                            srect(layout.gif),
                            self.lang.pick("Export GIF", "Экспорт GIF"),
                            true,
                            gif_enabled,
                        );
                    }
                    fill(dc, srect(layout.gif_base), 0x202020);
                    let label = if self.gif_base_camera {
                        self.lang.pick("[x] Base view", "[x] Базовый ракурс")
                    } else {
                        self.lang.pick("[ ] Base view", "[ ] Базовый ракурс")
                    };
                    text_cached(dc, srect(layout.gif_base), label, true, gif_enabled);
                    if layout.gif_status.width > 0 {
                        text_cached(dc, srect(layout.gif_status), &self.gif_status, false, true);
                    }
                }
            }
            RigState::Off => {}
        }
    }
    unsafe fn folder(&mut self, path: PathBuf) {
        let dir = if path.is_dir() {
            path.clone()
        } else {
            path.parent().unwrap_or(&path).to_owned()
        };
        let changed = self.dir != dir;
        self.browser_state.record_folder(&self.dir, &dir);
        if changed {
            self.browser_state.search.clear();
            self.browser_state.format = 0;
        }
        self.browser_status.clear();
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
        if self.browser {
            self.browser_state.refresh_meta(&self.lib.files);
            self.browser_state.rebuild(&self.lib.files);
            self.browser_state.refresh_places(&self.dir, &self.dirs);
            let selected = if self.browser_state.entries.contains(&idx) {
                idx
            } else {
                self.browser_state.entries.first().copied().unwrap_or(idx)
            };
            self.select(selected, 1);
        } else {
            self.select(idx, 1);
        }
    }
    unsafe fn select(&mut self, idx: usize, dir: isize) {
        if self.rig_mode || self.rig_token.is_some() || !matches!(&self.rig_state, RigState::Off) {
            self.cancel_rig_mode();
        } else {
            self.rig_message = None;
        }
        self.pending = Some((Instant::now(), self.lib.get(idx).is_some()));
        self.idx = idx;
        self.direction = dir;
        self.cam = selection_camera(self.cam);
        self.material_variant = None;
        self.variant_open = false;
        self.variant_scroll = 0;
        if self.browser {
            self.browser_keep_selected();
        } else {
            let cols = (self.w / TILE).max(1) as usize;
            let max_start = self.lib.files.len().saturating_sub(cols);
            if idx < self.start || idx >= self.start + cols {
                self.start = idx.saturating_sub(cols / 2).min(max_start);
            } else {
                self.start = self.start.min(max_start);
            }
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
        if self.browser {
            let entries = &self.browser_state.entries;
            if entries.is_empty() {
                return;
            }
            let pos = entries.iter().position(|&i| i == self.idx).unwrap_or(0);
            let i = entries[(pos as isize + dir).rem_euclid(entries.len() as isize) as usize];
            if i != self.idx {
                self.select(i, dir.signum());
            }
            return;
        }
        if !self.lib.files.is_empty() {
            let i = (self.idx as isize + dir).rem_euclid(self.lib.files.len() as isize);
            if i as usize != self.idx {
                self.select(i as usize, dir.signum());
            }
        }
    }
    unsafe fn delete_current(&mut self) {
        if !self.browser_has_selection() {
            return;
        }
        let Some(path) = self.lib.files.get(self.idx).cloned() else {
            return;
        };
        let file = name(&path);
        let title = HSTRING::from(self.lang.delete_title());
        let question = HSTRING::from(self.lang.confirm_delete(&file));
        let answer = MessageBoxW(
            self.hwnd,
            &question,
            &title,
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        );
        repost_modal(self.hwnd);
        if answer != IDYES {
            return;
        }
        let recycled = match shell::recycle(&path) {
            Ok(recycled) => recycled,
            Err(error) => {
                let message = HSTRING::from(self.lang.delete_failed(&file, &error));
                MessageBoxW(self.hwnd, &message, &title, MB_OK | MB_ICONERROR);
                repost_modal(self.hwnd);
                return;
            }
        };
        self.lib.remove(self.idx);
        if self.browser {
            self.browser_state.refresh_meta(&self.lib.files);
            self.browser_state.rebuild(&self.lib.files);
        }
        let next = self.idx.min(self.lib.files.len().saturating_sub(1));
        self.select(next, 1);
        if self.browser {
            self.browser_rebuild();
        }
        let now_ms = self.now_ms();
        self.notice = Some(Notice {
            message: self.lang.deleted_to_recycle_bin(&file),
            file,
            undo: recycled,
            timer: NoticeTimer::new(now_ms),
        });
        if !self.start_notice_timer() {
            self.notice = None;
        }
    }
    unsafe fn undo_delete(&mut self) {
        let Some(notice) = self.notice.take() else {
            return;
        };
        let _ = KillTimer(self.hwnd, NOTICE_TIMER);
        match shell::restore(&notice.undo) {
            Ok(()) => self.folder(notice.undo.original.clone()),
            Err(error) => {
                let title = HSTRING::from(self.lang.delete_title());
                let message = HSTRING::from(self.lang.restore_failed(&notice.file, &error));
                MessageBoxW(self.hwnd, &message, &title, MB_OK | MB_ICONERROR);
                repost_modal(self.hwnd);
                let mut notice = notice;
                notice.timer.resume(self.now_ms());
                self.notice = Some(notice);
                if !self.start_notice_timer() {
                    self.notice = None;
                }
            }
        }
    }
    unsafe fn begin_rename(&mut self) {
        if !self.browser_has_selection() {
            return;
        }
        if self.pair {
            return;
        }
        let Some(path) = self.lib.files.get(self.idx).cloned() else {
            return;
        };
        let outcome = rename_ui::open(self.hwnd, &path, self.font);
        if outcome.quit || self.hwnd.is_invalid() || !IsWindow(self.hwnd).as_bool() {
            return;
        }
        repost_modal(self.hwnd);
        let Some(new_path) = outcome.path else {
            return;
        };
        if new_path != path && self.lib.files.get(self.idx) == Some(&path) {
            if self.rig_mode
                || self.rig_token.is_some()
                || !matches!(&self.rig_state, RigState::Off)
            {
                self.cancel_rig_mode();
            }
            self.lib.set_path(self.idx, new_path.clone());
            if self.browser {
                self.browser_state.refresh_meta(&self.lib.files);
                self.browser_rebuild();
            }
            let title = format!("{}  —  StoneMesh Viewer", name(&new_path));
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
            self.plan();
        }
    }
    unsafe fn request_close(&mut self) {
        if self.paste.is_some() {
            // shortcut: OS forced shutdown can still kill the one-shot paste worker;
            // normal close waits for PASTE_DONE and the final receiver wait in run().
            self.close_pending = true;
        } else {
            self.cancel_rig_mode();
            self.cancel_pair_token();
            self.cancel_pair_compare();
            PostQuitMessage(0);
        }
    }
    unsafe fn refresh(&mut self) {
        if let Some(path) = self.lib.files.get(self.idx).cloned() {
            self.folder(path);
        } else if !self.dir.as_os_str().is_empty() {
            self.folder(self.dir.clone());
        }
    }
    unsafe fn show_properties(&mut self) {
        if !self.browser_has_selection() {
            return;
        }
        let Some(path) = self.lib.files.get(self.idx).cloned() else {
            return;
        };
        let result = shell::properties(self.hwnd, &path);
        repost_modal(self.hwnd);
        if let Err(error) = result {
            let title = HSTRING::from(tr("Properties", "Свойства"));
            let message = HSTRING::from(error);
            MessageBoxW(self.hwnd, &message, &title, MB_OK | MB_ICONERROR);
            repost_modal(self.hwnd);
        }
    }
    unsafe fn clipboard_error(&self, error: &str) {
        let title = HSTRING::from(tr("Clipboard", "Буфер обмена"));
        let message = HSTRING::from(error);
        MessageBoxW(self.hwnd, &message, &title, MB_OK | MB_ICONERROR);
        repost_modal(self.hwnd);
    }
    unsafe fn copy_current(&mut self, cut: bool) {
        if !self.browser_has_selection() {
            return;
        }
        let Some(path) = self.lib.files.get(self.idx).cloned() else {
            return;
        };
        if let Err(error) = shell::copy_to_clipboard(self.hwnd, &path, cut) {
            self.clipboard_error(&error);
        }
    }
    unsafe fn paste_clipboard(&mut self) {
        if self.pair || self.paste.is_some() || self.dir.as_os_str().is_empty() {
            return;
        }
        let (work, clipboard) = match shell::prepare_paste(self.hwnd, &self.dir) {
            Ok(Some(pair)) => pair,
            Ok(None) => return,
            Err(error) => {
                self.clipboard_error(&error);
                return;
            }
        };
        let (tx, rx) = mpsc::channel::<shell::PasteOutcome>();
        let hwnd = self.hwnd.0 as usize;
        let spawned = std::thread::Builder::new().spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work.execute()))
                .unwrap_or_else(|_| shell::PasteOutcome {
                    done: 0,
                    error: Some(tr("Paste failed", "Ошибка вставки").to_string()),
                });
            let _ = tx.send(outcome);
            notify(HWND(hwnd as _), PASTE_DONE);
        });
        match spawned {
            Ok(_) => {
                self.paste = Some(PasteJob {
                    rx,
                    dir: self.dir.clone(),
                    clipboard,
                });
            }
            Err(error) => {
                let message = tr_owned(
                    format!("Could not start paste: {error}"),
                    format!("Не удалось запустить вставку: {error}"),
                );
                self.clipboard_error(&message);
            }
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
    unsafe fn sync_blender_tooltip(&mut self) {
        if let Some(tip) = &mut self.blender_tip {
            tip.set_visible(self.panel && !self.browser && !self.pair && blender_visible(self.w));
        }
    }
    unsafe fn refresh_blender_tooltip_text(&mut self) {
        if let Some(tip) = &mut self.blender_tip {
            tip.set_text(self.lang.open_in_blender());
        }
    }
    unsafe fn open_in_blender(&self) {
        let (message, icon) = match self.lib.files.get(self.idx) {
            Some(path) => match blender::open_model(path) {
                Ok(()) => return,
                Err(blender::BlenderError::UnsupportedFormat) => {
                    (self.lang.blender_unsupported().to_owned(), MB_ICONWARNING)
                }
                Err(blender::BlenderError::MissingModel) => {
                    (self.lang.blender_missing_file().to_owned(), MB_ICONWARNING)
                }
                Err(blender::BlenderError::BlenderNotFound) => {
                    (self.lang.blender_not_found().to_owned(), MB_ICONINFORMATION)
                }
                Err(blender::BlenderError::LaunchFailed(error)) => {
                    (self.lang.blender_launch_failed(&error), MB_ICONERROR)
                }
            },
            None => (self.lang.blender_unsupported().to_owned(), MB_ICONWARNING),
        };
        let title = HSTRING::from("Blender");
        let message = HSTRING::from(message);
        MessageBoxW(self.hwnd, &message, &title, MB_OK | icon);
        repost_modal(self.hwnd);
    }
    unsafe fn browser_context(&mut self, x: i32, y: i32) {
        self.browser_close_edit();
        let file = self.browser_hit(x, y);
        if let Some(i) = file {
            if i != self.idx {
                self.select(i, 1);
            }
        }
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let l = self.lang;
        let items=[
            (1,l.pick("Copy","\u{041a}\u{043e}\u{043f}\u{0438}\u{0440}\u{043e}\u{0432}\u{0430}\u{0442}\u{044c}"),file.is_some()),
            (2,l.pick("Cut","\u{0412}\u{044b}\u{0440}\u{0435}\u{0437}\u{0430}\u{0442}\u{044c}"),file.is_some()),
            (3,l.pick("Paste","\u{0412}\u{0441}\u{0442}\u{0430}\u{0432}\u{0438}\u{0442}\u{044c}"),true),
            (4,l.pick("Rename","\u{041f}\u{0435}\u{0440}\u{0435}\u{0438}\u{043c}\u{0435}\u{043d}\u{043e}\u{0432}\u{0430}\u{0442}\u{044c}"),file.is_some()),
            (5,l.pick("Move to Recycle Bin","\u{0412} \u{043a}\u{043e}\u{0440}\u{0437}\u{0438}\u{043d}\u{0443}"),file.is_some()),
            (6,l.pick("Properties","\u{0421}\u{0432}\u{043e}\u{0439}\u{0441}\u{0442}\u{0432}\u{0430}"),file.is_some()),
            (7,l.pick("New folder","\u{041d}\u{043e}\u{0432}\u{0430}\u{044f} \u{043f}\u{0430}\u{043f}\u{043a}\u{0430}"),true),
            (8,l.pick("Refresh","\u{041e}\u{0431}\u{043d}\u{043e}\u{0432}\u{0438}\u{0442}\u{044c}"),true),
        ];
        for (id, label, enabled) in items {
            let _ = AppendMenuW(
                menu,
                if enabled {
                    MF_STRING
                } else {
                    MF_STRING | MF_GRAYED
                },
                id,
                &HSTRING::from(label),
            );
        }
        let mut pt = POINT { x, y };
        let _ = ClientToScreen(self.hwnd, &mut pt);
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            self.hwnd,
            None,
        )
        .0;
        let _ = DestroyMenu(menu);
        repost_modal(self.hwnd);
        match id {
            1 if file.is_some() => self.copy_current(false),
            2 if file.is_some() => self.copy_current(true),
            3 => self.paste_clipboard(),
            4 if file.is_some() => self.begin_rename(),
            5 if file.is_some() => self.delete_current(),
            6 if file.is_some() => self.show_properties(),
            7 => self.browser_begin_edit(BrowserEdit::NewFolder),
            8 => self.refresh(),
            _ => {}
        }
    }
    unsafe fn browser_click(&mut self, x: i32, y: i32) {
        self.browser_close_edit();
        self.browser_status.clear();
        if in_rect(self.browser_layout().close(), x, y) {
            self.close_pressed = true;
            SetCapture(self.hwnd);
            return;
        }
        if in_rect(self.browser_layout().gear(), x, y) {
            let _ = settings_ui::open(self.hwnd, true);
            return;
        }
        for i in 0..7 {
            if in_rect(self.browser_button(i), x, y) {
                match i {
                    0 => self.browser_history(true),
                    1 => self.browser_history(false),
                    2 => {
                        if let Some(p) = self.dir.parent() {
                            self.folder(p.to_owned());
                        }
                    }
                    3 => self.refresh(),
                    4 => self.browser_begin_edit(BrowserEdit::NewFolder),
                    5 => {
                        if let Some(p) = pick(self.hwnd) {
                            self.folder(p);
                        }
                    }
                    6 => self.toggle_browser(),
                    _ => {}
                }
                return;
            }
        }
        if in_rect(self.browser_address_rect(), x, y) {
            self.browser_begin_edit(BrowserEdit::Address);
            return;
        }
        if in_rect(self.browser_search_rect(), x, y) {
            self.browser_begin_edit(BrowserEdit::Search);
            return;
        }
        for i in 0..4 {
            if in_rect(self.browser_filter_button(i), x, y) {
                match i {
                    0 => {
                        self.browser_state.format = (self.browser_state.format + 1) % FORMATS.len()
                    }
                    1 => self.browser_state.sort = self.browser_state.sort.next(),
                    2 => self.browser_state.descending = !self.browser_state.descending,
                    3 => self.browser_state.list = !self.browser_state.list,
                    _ => {}
                }
                self.browser_rebuild();
                return;
            }
        }
        if x < self.browser_left() && (self.browser_top()..self.browser_preview_top()).contains(&y)
        {
            let row = ((y - self.browser_top()) / self.browser_layout().sidebar_row()) as usize;
            if let Some((p, _, _)) = self
                .browser_state
                .places
                .get(self.browser_state.sidebar_scroll + row)
            {
                let p = p.clone();
                if p != self.dir {
                    if p.is_dir() {
                        self.folder(p);
                    } else {
                        self.browser_status = self.lang.pick("Folder unavailable", "\u{041f}\u{0430}\u{043f}\u{043a}\u{0430} \u{043d}\u{0435}\u{0434}\u{043e}\u{0441}\u{0442}\u{0443}\u{043f}\u{043d}\u{0430}").into();
                    }
                }
            }
        } else if let Some(i) = self.browser_hit(x, y) {
            if i != self.idx {
                self.select(i, if i < self.idx { -1 } else { 1 });
            }
        }
    }
    unsafe fn browser_thumb(&self, dc: HDC, i: usize, x: i32, y: i32, side: i32) {
        if side < 1 {
            return;
        }
        if let Some(v) = self.lib.thumbs.get(&i).filter(|v| !v.is_empty()) {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as _,
                    biWidth: SIDE as i32,
                    biHeight: -(SIDE as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            StretchDIBits(
                dc,
                x,
                y,
                side,
                side,
                0,
                0,
                SIDE as i32,
                SIDE as i32,
                Some(v.as_ptr().cast()),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        } else {
            text(
                dc,
                rect(x, y, side, side),
                if self.lib.thumbs.contains_key(&i) {
                    "?"
                } else {
                    "..."
                },
                true,
                false,
            );
        }
    }
    unsafe fn paint_browser(&self, dc: HDC) {
        let (w, h) = (self.w, self.h);
        let layout = self.browser_layout();
        let px = |n| layout.px(n);
        let left = layout.left();
        let top = layout.top();
        let status_h = layout.status();
        let sidebar_row = layout.sidebar_row();
        fill(dc, rect(0, 0, w, h), 0x181818);
        fill(dc, rect(0, 0, w, top), 0x242424);
        fill(
            dc,
            rect(0, top, left, (h - top - status_h).max(0)),
            0x202020,
        );
        fill(
            dc,
            rect(left - 1, top, 1, (h - top - status_h).max(0)),
            0x555555,
        );
        let (mx, my) = self.hover;
        let button = |r: RECT, label: &str, enabled: bool| {
            fill(
                dc,
                r,
                if enabled && in_rect(r, mx, my) {
                    0x505050
                } else {
                    0x303030
                },
            );
            text(dc, r, label, true, enabled);
        };
        let buttons = [
            "<",
            ">",
            self.lang.up(),
            self.lang.pick("Refresh", "\u{041e}\u{0431}\u{043d}."),
            self.lang
                .pick("+ Folder", "+ \u{041f}\u{0430}\u{043f}\u{043a}\u{0430}"),
            self.lang.open(),
            self.lang.pick("View", "\u{0412}\u{0438}\u{0434}"),
        ];
        for (i, label) in buttons.iter().enumerate() {
            let enabled = match i {
                0 => !self.browser_state.back.is_empty(),
                1 => !self.browser_state.forward.is_empty(),
                2 => self.dir.parent().is_some(),
                _ => true,
            };
            button(self.browser_button(i as i32), label, enabled);
        }
        draw_gear_at(
            dc,
            layout.gear(),
            in_rect(layout.gear(), mx, my),
            layout.dpi as f32 / 120.,
        );
        draw_close_at(
            dc,
            layout.close(),
            in_rect(layout.close(), mx, my),
            px(6),
            px(2).max(1),
        );
        for (r, value, enabled) in [
            (
                self.browser_address_rect(),
                self.dir.to_string_lossy().into_owned(),
                true,
            ),
            (
                self.browser_search_rect(),
                if self.browser_state.search.is_empty() {
                    self.lang.pick("Search file names...","\u{041f}\u{043e}\u{0438}\u{0441}\u{043a} \u{0444}\u{0430}\u{0439}\u{043b}\u{043e}\u{0432}...").into()
                } else {
                    self.browser_state.search.clone()
                },
                !self.browser_state.search.is_empty(),
            ),
        ] {
            fill(dc, r, 0x101010);
            fill(
                dc,
                rect(r.left, r.bottom - 1, r.right - r.left, 1),
                0x666666,
            );
            text(
                dc,
                rect(
                    r.left + px(6),
                    r.top,
                    (r.right - r.left - px(12)).max(0),
                    r.bottom - r.top,
                ),
                &value,
                false,
                enabled,
            );
        }
        let format = FORMATS[self.browser_state.format].to_uppercase();
        let kind = if format.is_empty() {
            self.lang
                .pick("All 3D files", "\u{0412}\u{0441}\u{0435} 3D")
                .to_owned()
        } else {
            format
        };
        let sort = match self.browser_state.sort {
            Sort::Name => self.lang.pick("Name", "\u{0418}\u{043c}\u{044f}"),
            Sort::Type => self.lang.pick("Type", "\u{0422}\u{0438}\u{043f}"),
            Sort::Size => self
                .lang
                .pick("Size", "\u{0420}\u{0430}\u{0437}\u{043c}\u{0435}\u{0440}"),
            Sort::Date => self.lang.pick("Date", "\u{0414}\u{0430}\u{0442}\u{0430}"),
        };
        let filters = [
            format!("{kind}  >"),
            format!(
                "{}: {sort}  >",
                self.lang.pick("Sort", "\u{0421}\u{043e}\u{0440}\u{0442}.")
            ),
            if self.browser_state.descending {
                "Z - A / 9 - 0".into()
            } else {
                "A - Z / 0 - 9".into()
            },
            if self.browser_state.list {
                self.lang
                    .pick(
                        "List  >",
                        "\u{0421}\u{043f}\u{0438}\u{0441}\u{043e}\u{043a}  >",
                    )
                    .into()
            } else {
                self.lang
                    .pick("Grid  >", "\u{0421}\u{0435}\u{0442}\u{043a}\u{0430}  >")
                    .into()
            },
        ];
        for (i, label) in filters.iter().enumerate() {
            button(self.browser_filter_button(i as i32), label, true);
        }
        for (row, (p, label, depth)) in self
            .browser_state
            .places
            .iter()
            .skip(self.browser_state.sidebar_scroll)
            .take(self.browser_sidebar_rows())
            .enumerate()
        {
            let y = top + row as i32 * sidebar_row;
            let selected = p == &self.dir;
            let r = rect(px(2), y, (left - px(4)).max(0), sidebar_row);
            if selected || in_rect(r, mx, my) {
                fill(dc, r, if selected { 0x465747 } else { 0x383838 });
            }
            let x = (px(6) + *depth as i32 * px(10)).min(left / 2);
            text(
                dc,
                rect(x, y, (left - x - px(4)).max(0), sidebar_row),
                &format!("{} {}", if selected { "v" } else { ">" }, label),
                false,
                true,
            );
        }
        let sidebar_count = self.browser_state.places.len();
        let sidebar_rows = self.browser_sidebar_rows();
        if sidebar_rows > 0 && sidebar_count > sidebar_rows {
            let track = sidebar_rows as i32 * sidebar_row;
            let len = (track as usize * sidebar_rows / sidebar_count).max(px(12) as usize) as i32;
            let offset = (track - len) as usize * self.browser_state.sidebar_scroll
                / (sidebar_count - sidebar_rows);
            fill(
                dc,
                rect(left - px(3), top + offset as i32, px(2).max(1), len),
                0x777777,
            );
        }
        let preview_y = self.browser_preview_top();
        if preview_y < h - status_h {
            fill(
                dc,
                rect(0, preview_y, left, (h - status_h - preview_y).max(0)),
                0x151515,
            );
            fill(dc, rect(0, preview_y, left, 1), 0x555555);
            if self.browser_has_selection() {
                if let Some(path) = self.lib.files.get(self.idx) {
                    let side = (left - px(12))
                        .min((h - status_h - preview_y - px(64)).max(0))
                        .min(px(176));
                    self.browser_thumb(dc, self.idx, (left - side) / 2, preview_y + px(4), side);
                    let y = preview_y + side + px(6);
                    text(
                        dc,
                        rect(px(6), y, (left - px(12)).max(0), px(19)),
                        &name(path),
                        false,
                        true,
                    );
                    let size = self.browser_state.meta.get(self.idx).map_or(0, |m| m.0);
                    text(
                        dc,
                        rect(px(6), y + px(19), (left - px(12)).max(0), px(18)),
                        &format!(
                            "{}  |  {:.1} KB",
                            extension(path).to_uppercase(),
                            size as f64 / 1024.
                        ),
                        false,
                        false,
                    );
                    if let Some(Ok(s)) = self.lib.get(self.idx) {
                        text(
                            dc,
                            rect(px(6), y + px(37), (left - px(12)).max(0), px(18)),
                            &format!(
                                "{}: {}",
                                self.lang.pick(
                                    "Triangles",
                                    "\u{0422}\u{0440}\u{0435}\u{0443}\u{0433}. "
                                ),
                                s.triangles
                            ),
                            false,
                            true,
                        );
                    }
                }
            }
        }
        let (cols, _) = self.browser_dims();
        for (offset, i) in self.visible().into_iter().enumerate() {
            let path = &self.lib.files[i];
            let selected = i == self.idx;
            let x = left + (offset % cols) as i32 * layout.tile();
            let y = top + (offset / cols) as i32 * layout.row();
            let tile_w = if self.browser_state.list {
                w - left
            } else {
                layout.tile()
            };
            let row_h = layout.row();
            let r = rect(
                x + px(2),
                y + px(1),
                (tile_w - px(4)).max(0),
                (row_h - px(2)).max(0),
            );
            let over = in_rect(r, mx, my);
            fill(
                dc,
                r,
                if selected {
                    0x537352
                } else if over {
                    0x414141
                } else {
                    0x303030
                },
            );
            if self.browser_state.list {
                self.browser_thumb(dc, i, x + px(5), y + px(2), px(20));
                let wide = tile_w >= px(480);
                let right = if wide { px(202) } else { px(62) };
                text(
                    dc,
                    rect(x + px(30), y, (tile_w - right - px(30)).max(0), row_h),
                    &name(path),
                    false,
                    true,
                );
                text(
                    dc,
                    rect(w - right + px(3), y, px(52), row_h),
                    &extension(path).to_uppercase(),
                    false,
                    false,
                );
                if wide {
                    let (size, modified) =
                        self.browser_state.meta.get(i).copied().unwrap_or_default();
                    let size = if size >= 1024 * 1024 {
                        format!("{:.1} MB", size as f64 / 1048576.)
                    } else {
                        format!("{:.1} KB", size as f64 / 1024.)
                    };
                    text(dc, rect(w - px(140), y, px(74), row_h), &size, false, false);
                    let age = modified
                        .and_then(|m| m.elapsed().ok())
                        .map(|d| d.as_secs() / 86400);
                    let date = age.map(|days| format!("{days} d")).unwrap_or_default();
                    text(dc, rect(w - px(62), y, px(57), row_h), &date, false, false);
                }
            } else {
                let inner = rect(
                    x + px(4),
                    y + px(3),
                    (tile_w - px(8)).max(0),
                    (row_h - px(6)).max(0),
                );
                fill(dc, inner, if selected { 0x303b30 } else { 0x101010 });
                let side = (tile_w - px(10))
                    .max(1)
                    .min(px(100))
                    .min((row_h - px(29)).max(1));
                self.browser_thumb(dc, i, x + (tile_w - side) / 2, y + px(4), side);
                text(
                    dc,
                    rect(
                        x + px(6),
                        y + side + px(6),
                        (tile_w - px(12)).max(0),
                        (row_h - side - px(9)).max(0),
                    ),
                    &name(path),
                    true,
                    true,
                );
            }
        }
        let (cols, rows) = self.browser_dims();
        let total = self.browser_state.entries.len().div_ceil(cols);
        if total > rows {
            let track = (h - top - status_h).max(0);
            let len = (track as usize * rows / total)
                .max(px(12) as usize)
                .min(track as usize) as i32;
            let offset = (track - len) as usize * (self.start / cols) / (total - rows);
            fill(
                dc,
                rect(w - px(3), top + offset as i32, px(2).max(1), len),
                0x777777,
            );
        }
        if self.browser_state.entries.is_empty() {
            text(dc,rect(left,top,(w-left).max(0),(h-top-status_h).max(0)),self.lang.pick("No matching models","\u{041d}\u{0435}\u{0442} \u{043f}\u{043e}\u{0434}\u{0445}\u{043e}\u{0434}\u{044f}\u{0449}\u{0438}\u{0445} \u{043c}\u{043e}\u{0434}\u{0435}\u{043b}\u{0435}\u{0439}"),true,false);
        }
        fill(dc, rect(0, (h - status_h).max(0), w, status_h), 0x292929);
        let status = if !self.browser_status.is_empty() {
            self.browser_status.clone()
        } else {
            format!(
                "{} / {}  |  {}  |  Enter / Esc",
                self.browser_state.entries.len(),
                self.lib.files.len(),
                self.dir.display()
            )
        };
        text(
            dc,
            rect(px(6), (h - status_h).max(0), (w - px(12)).max(0), status_h),
            &status,
            false,
            true,
        );
    }
    unsafe fn paint(&self, dc: HDC) {
        let old = SelectObject(
            dc,
            if self.browser {
                self.browser_active_font()
            } else {
                self.font
            },
        );
        SetBkMode(dc, TRANSPARENT);
        if self.pair {
            self.paint_pair(dc);
            self.paint_notice(dc);
            SelectObject(dc, old);
            return;
        }
        if self.browser {
            self.paint_browser(dc);
            self.paint_notice(dc);
            SelectObject(dc, old);
            return;
        }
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
        if let Some(label) = model_label(
            self.lib.files.get(self.idx).map(PathBuf::as_path),
            self.pair,
            self.panel,
        ) {
            if let Some(r) = label_rect(w, h) {
                label_text(dc, r, &label);
            }
        }
        if self.panel {
            fill(dc, rect(0, 0, w, BOTTOM), 0x181818);
            let (mx, my) = self.hover;
            for (x, label) in [
                (8, self.lang.up()),
                (108, self.lang.open()),
                (208, self.lang.pair_button()),
            ] {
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
            if blender_visible(w) {
                draw_blender(dc, over_blender(mx, my));
            }
            if rig_button_visible(w) {
                let button = rig_button_rect();
                fill(
                    dc,
                    button,
                    if self.rig_mode || rig_button_hit(w, mx, my) {
                        0x505050
                    } else {
                        0x303030
                    },
                );
                text(
                    dc,
                    button,
                    self.lang.pick("Rig / animation", "Риг / анимация"),
                    true,
                    true,
                );
            }
            let counter_x = counter_x(w);
            let dir_x = dir_text_x(w);
            text(
                dc,
                rect(dir_x, 2, (counter_x - 8 - dir_x).max(0), 40),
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
            for i in self
                .visible()
                .into_iter()
                .take_while(|i| *i < self.lib.files.len())
            {
                let x = (i - self.start) as i32 * TILE;
                let tile_y = TOP;
                let tile_w = TILE;
                let selected = i == self.idx;
                let over = (x..x + tile_w).contains(&mx) && (tile_y..tile_y + 153).contains(&my);
                fill(
                    dc,
                    rect(x + 5, tile_y, (tile_w - 7).max(0), 153),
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
                    rect(x + 7, tile_y + 2, (tile_w - 11).max(0), 149),
                    if selected { 0x383838 } else { 0x101010 },
                );
                let side = SIDE as i32;
                let dest_side = side.min((tile_w - 12).max(1));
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
                        x + (tile_w - dest_side) / 2,
                        tile_y + 5,
                        dest_side,
                        dest_side,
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
                        rect(x, tile_y, tile_w, side),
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
                    rect(x + 13, tile_y + 116, (tile_w - 24).max(0), 33),
                    &name(&self.lib.files[i]),
                    true,
                    selected || over,
                );
            }
        }
        if self.rig_mode && !self.panel {
            self.paint_rig(dc);
        } else if !self.rig_mode {
            if let Some(message) = &self.rig_message {
                let width = (w - 40).max(0).min(600);
                if width > 0 {
                    let r = rect((w - width) / 2, h - 72, width, 30);
                    fill(dc, r, 0x202020);
                    fill(dc, rect(r.left, r.top, r.right - r.left, 1), 0x606060);
                    text(
                        dc,
                        rect(r.left + 10, r.top, r.right - r.left - 20, r.bottom - r.top),
                        message,
                        true,
                        true,
                    );
                }
            }
        }
        self.paint_variant(dc);
        self.paint_notice(dc);
        SelectObject(dc, old);
    }
    unsafe fn event(&mut self, msg: &MSG, renderer: &Renderer) -> bool {
        if let Some((edit, _)) = self.browser_edit {
            if msg.hwnd == edit && msg.message == WM_KEYDOWN {
                if msg.wParam.0 == 13 {
                    self.browser_commit_edit();
                    return true;
                }
                if msg.wParam.0 == 27 {
                    self.browser_close_edit();
                    return true;
                }
            }
        }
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
        if self.gif_job.is_some() {
            match msg.message {
                WM_TIMER if msg.wParam.0 == GIF_TIMER => return self.gif_tick(renderer),
                WM_TIMER if msg.wParam.0 == RIG_TIMER => return false,
                WM_KEYDOWN | WM_SYSKEYDOWN if key == VK_ESCAPE.0 => {
                    return self.stop_gif(renderer, true, None)
                }
                WM_LBUTTONDOWN
                    if self
                        .rig_layout()
                        .is_some_and(|layout| layout.gif.contains(x, y)) =>
                {
                    return self.stop_gif(renderer, true, None);
                }
                WM_KEYDOWN | WM_SYSKEYDOWN | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_LBUTTONUP
                | WM_RBUTTONUP | WM_LBUTTONDBLCLK | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
                | WM_MOUSEMOVE => return false,
                _ => {}
            }
        } else if msg.message == WM_TIMER && msg.wParam.0 == GIF_TIMER {
            return false;
        }
        if msg.message == WM_KEYDOWN && key == VK_ESCAPE.0 && self.variant_open {
            self.variant_open = false;
            return true;
        }
        if msg.message == WM_LBUTTONDOWN && self.variant_mouse_down(renderer, x, y) {
            return true;
        }
        if msg.message == WM_MOUSEWHEEL && self.variant_open {
            if let Some((_, rows)) = self.variant_layout() {
                let count = self.variant_scene().map_or(0, |s| s.variant_ids.len() + 1);
                let delta = (msg.wParam.0 >> 16) as i16 as i32 / 120;
                self.variant_scroll = (self.variant_scroll as i32 - delta)
                    .clamp(0, count.saturating_sub(rows) as i32)
                    as usize;
                return true;
            }
        }
        match msg.message {
            settings_ui::RIG_REQUEST if !self.pair => return self.toggle_rig(renderer),
            CHANGED => {
                let saved = settings::get();
                let previous_lang = self.lang;
                self.lang = Lang::current();
                self.edges = saved.edges;
                self.textures = saved.textures;
                if self.lang != previous_lang {
                    if self.rig_mode
                        || self.rig_token.is_some()
                        || !matches!(&self.rig_state, RigState::Off)
                    {
                        self.cancel_rig_mode();
                    }
                    self.rig_message = None;
                    self.lib.clear_errors();
                    self.plan();
                    self.refresh_blender_tooltip_text();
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
            RIG_DONE => {
                let mut redraw = false;
                while let Ok(done) = self.rig_rx.try_recv() {
                    let loading = match &self.rig_state {
                        RigState::Loading { generation, path } => {
                            Some((*generation, path.as_path()))
                        }
                        _ => None,
                    };
                    let current_path = self.lib.files.get(self.idx).map(PathBuf::as_path);
                    let cancelled = self
                        .rig_token
                        .as_ref()
                        .is_some_and(|token| token.load(Ordering::Relaxed));
                    if !rig_ui::accepts_completion(
                        self.rig_mode,
                        cancelled,
                        loading,
                        current_path,
                        done.generation,
                        &done.path,
                    ) {
                        continue;
                    }
                    self.rig_token = None;
                    match done.result {
                        Ok(loaded) => {
                            if let Err(message) = self.activate_rig(renderer, loaded) {
                                self.rig_state = RigState::Failed { message };
                                self.rig_lines = None;
                                self.rig_points = Vec::new();
                                self.rig_skin_buffers = graphics::SkinUpdateBuffers::default();
                                self.stop_rig_timer();
                            }
                            redraw = true;
                        }
                        Err(message) => {
                            self.rig_state = RigState::Failed { message };
                            self.rig_lines = None;
                            self.rig_points = Vec::new();
                            self.rig_skin_buffers = graphics::SkinUpdateBuffers::default();
                            redraw = true;
                        }
                    }
                }
                return redraw;
            }
            PAIR_DONE => {
                let mut redraw = false;
                while let Ok(done) = self.pair_rx.try_recv() {
                    let running = self.pair_running.take();
                    let cancelled = running
                        .as_ref()
                        .is_some_and(|token| token.load(Ordering::Relaxed));
                    let current = match &self.pair_state {
                        PairState::Loading { generation } => Some(*generation),
                        _ => None,
                    };
                    if !cancelled && current == Some(done.generation) {
                        self.pair_state = match done.result {
                            Ok(ready) => PairState::Ready(Box::new(ready)),
                            Err(failure) => PairState::Failed(failure),
                        };
                        self.clear_pair_compare();
                        redraw = true;
                    }
                }
                if self.pair_running.is_none() {
                    if let Some(request) = self.pair_pending.take() {
                        self.launch_pair_request(request, renderer);
                        redraw = true;
                    }
                }
                return redraw;
            }
            PAIR_STEP => {
                let stage = matches!(
                    &self.pair_compare,
                    Some(PairCompare::Reference { .. }) | Some(PairCompare::Candidate { .. })
                );
                if !stage {
                    return false;
                }
                let Some(state) = self.pair_compare.take() else {
                    return false;
                };
                match state {
                    PairCompare::Reference {
                        generation,
                        token,
                        camera,
                        viewport,
                        frame,
                    } => {
                        if token.load(Ordering::Relaxed) {
                            return false;
                        }
                        let rendered = {
                            let PairState::Ready(ready) = &self.pair_state else {
                                return false;
                            };
                            renderer.render_passes(&ready.source, &frame)
                        };
                        match rendered {
                            Ok(reference) => {
                                self.pair_compare = Some(PairCompare::Candidate {
                                    generation,
                                    token,
                                    camera,
                                    viewport,
                                    frame,
                                    reference,
                                });
                                notify(self.hwnd, PAIR_STEP);
                                return true;
                            }
                            Err(error) => {
                                self.pair_compare = Some(PairCompare::Done {
                                    result: Err(CompareError::RenderFailed(error.to_string())),
                                    camera,
                                    viewport,
                                });
                                return true;
                            }
                        }
                    }
                    PairCompare::Candidate {
                        generation,
                        token,
                        camera,
                        viewport,
                        frame,
                        reference,
                    } => {
                        if token.load(Ordering::Relaxed) {
                            return false;
                        }
                        let rendered = {
                            let PairState::Ready(ready) = &self.pair_state else {
                                return false;
                            };
                            renderer.render_passes(&ready.candidate, &frame)
                        };
                        match rendered {
                            Ok(candidate) => {
                                let options = CompareOptions::default();
                                let limits = CompareLimits::default();
                                let tx = self.compare_tx.clone();
                                let hwnd = self.hwnd.0 as usize;
                                let worker_token = token.clone();
                                let spawned = std::thread::Builder::new()
                                    .stack_size(4 << 20)
                                    .spawn(move || {
                                        let result = std::panic::catch_unwind(
                                            std::panic::AssertUnwindSafe(|| {
                                                model::with_cancel(worker_token.clone(), || {
                                                    compare::compare_view(
                                                        &reference, &candidate, &options, &limits,
                                                    )
                                                })
                                            }),
                                        )
                                        .unwrap_or_else(|_| {
                                            Err(CompareError::RenderFailed(
                                                tr("Comparison failed", "Ошибка сравнения").into(),
                                            ))
                                        });
                                        let _ = tx.send(CompareCompletion { generation, result });
                                        notify(HWND(hwnd as _), PAIR_COMPARE_DONE);
                                    });
                                match spawned {
                                    Ok(_) => {
                                        self.pair_compare = Some(PairCompare::Metrics {
                                            generation,
                                            token,
                                            camera,
                                            viewport,
                                        });
                                    }
                                    Err(error) => {
                                        self.pair_compare = Some(PairCompare::Done {
                                            result: Err(CompareError::RenderFailed(
                                                error.to_string(),
                                            )),
                                            camera,
                                            viewport,
                                        });
                                    }
                                }
                                return true;
                            }
                            Err(error) => {
                                self.pair_compare = Some(PairCompare::Done {
                                    result: Err(CompareError::RenderFailed(error.to_string())),
                                    camera,
                                    viewport,
                                });
                                return true;
                            }
                        }
                    }
                    _ => return false,
                }
            }
            PAIR_COMPARE_DONE => {
                let mut redraw = false;
                while let Ok(done) = self.compare_rx.try_recv() {
                    let (generation, token, camera, viewport) = match &self.pair_compare {
                        Some(PairCompare::Metrics {
                            generation,
                            token,
                            camera,
                            viewport,
                        }) => (*generation, token.clone(), *camera, *viewport),
                        _ => continue,
                    };
                    if done.generation != generation || token.load(Ordering::Relaxed) {
                        continue;
                    }
                    self.pair_compare = Some(PairCompare::Done {
                        result: done.result,
                        camera,
                        viewport,
                    });
                    redraw = true;
                }
                return redraw;
            }
            PASTE_DONE => {
                let received = match &self.paste {
                    Some(job) => job.rx.try_recv(),
                    None => return false,
                };
                let outcome = match received {
                    Ok(outcome) => outcome,
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(mpsc::TryRecvError::Disconnected) => shell::PasteOutcome {
                        done: 0,
                        error: Some(tr("Paste failed", "Ошибка вставки").to_string()),
                    },
                };
                let Some(job) = self.paste.take() else {
                    return false;
                };
                let done = outcome.done;
                let closing = self.close_pending;
                let mut redraw = false;
                if done > 0 && !closing && !self.pair && same_path(&self.dir, &job.dir) {
                    self.refresh();
                    redraw = true;
                }
                if outcome.error.is_none() && done > 0 {
                    shell::clear_cut_clipboard(self.hwnd, job.clipboard);
                }
                if let Some(error) = outcome.error {
                    let message = if done > 0 {
                        tr_owned(
                            format!(
                                "{done} file(s) were processed before the error. The remaining files were not pasted; select and copy them again:\n{error}"
                            ),
                            format!(
                                "Обработано файлов до ошибки: {done}. Остальные файлы не вставлены; выберите и скопируйте их заново:\n{error}"
                            ),
                        )
                    } else {
                        error
                    };
                    if !self.hwnd.is_invalid() && IsWindow(self.hwnd).as_bool() {
                        self.clipboard_error(&message);
                    }
                }
                if closing {
                    self.cancel_rig_mode();
                    self.cancel_pair_token();
                    self.cancel_pair_compare();
                    PostQuitMessage(0);
                    return false;
                }
                return redraw;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if self.browser && GetKeyState(17) < 0 && GetKeyState(18) >= 0 {
                    match key {
                        76 => {
                            self.browser_begin_edit(BrowserEdit::Address);
                            return true;
                        }
                        70 => {
                            self.browser_begin_edit(BrowserEdit::Search);
                            return true;
                        }
                        _ => {}
                    }
                }
                let first = msg.lParam.0 & (1 << 30) == 0;
                let chord = Key::new(
                    key,
                    GetKeyState(17) < 0,
                    GetKeyState(16) < 0,
                    GetKeyState(18) < 0,
                );
                let mode = if self.pair {
                    Mode::Pair
                } else if self.browser {
                    Mode::Browser
                } else if self.rig_mode {
                    Mode::Rig
                } else {
                    Mode::Viewer
                };
                let resolved = if GetKeyState(91) < 0 || GetKeyState(92) < 0 {
                    None
                } else {
                    settings::get().hotkeys.resolve(chord, mode, first)
                };
                let Some(command) = resolved else {
                    if msg.message == WM_SYSKEYDOWN {
                        let _ = TranslateMessage(msg);
                        DispatchMessageW(msg);
                    }
                    return false;
                };
                match command {
                    Command::Browser => self.toggle_browser(),
                    Command::BrowserUp => self.step(-(self.browser_dims().0 as isize)),
                    Command::BrowserDown => self.step(self.browser_dims().0 as isize),
                    Command::BrowserParent => {
                        if let Some(dir) = self.dir.parent() {
                            self.folder(dir.to_owned());
                        }
                    }
                    Command::Escape if self.browser => self.toggle_browser(),
                    Command::Escape if self.pair => self.exit_pair(),
                    Command::Escape if self.rig_mode => return self.toggle_rig(renderer),
                    Command::Escape => self.request_close(),
                    Command::Settings => {
                        let _ = settings_ui::open(self.hwnd, !self.pair);
                        return false;
                    }
                    Command::Prev => self.step(-1),
                    Command::Next => self.step(1),
                    Command::Delete => self.delete_current(),
                    Command::Copy => self.copy_current(false),
                    Command::Cut => self.copy_current(true),
                    Command::Paste => self.paste_clipboard(),
                    Command::Open => {
                        if let Some(p) = pick(self.hwnd) {
                            self.folder(p);
                        }
                    }
                    Command::Undo => self.undo_delete(),
                    Command::Rename => self.begin_rename(),
                    Command::Refresh => self.refresh(),
                    Command::Properties => self.show_properties(),
                    Command::Edges => {
                        self.edges = !self.edges;
                        self.save_view_settings();
                    }
                    Command::Textures => {
                        self.textures = !self.textures;
                        self.save_view_settings();
                    }
                    Command::Pair => self.enter_pair(),
                    Command::Flip => self.pair_side = self.pair_side.toggled(),
                    Command::Worst => self.jump_to_worst(),
                    Command::Rig => return self.toggle_rig(renderer),
                    Command::Play => return self.rig_toggle_play(renderer),
                    Command::PrevClip => return self.rig_set_clip(renderer, -1),
                    Command::NextClip => return self.rig_set_clip(renderer, 1),
                }
            }
            WM_TIMER if msg.wParam.0 == NOTICE_TIMER => {
                let now_ms = self.now_ms();
                let mut cursor = POINT::default();
                let pos = (GetCursorPos(&mut cursor).is_ok()
                    && ScreenToClient(self.hwnd, &mut cursor).as_bool())
                .then_some((cursor.x, cursor.y));
                if let Some((cx, cy)) = pos {
                    if (0..self.w).contains(&cx) && (0..self.h).contains(&cy) {
                        self.hover = (cx, cy);
                    } else if self.drag == 0 {
                        self.hover = (-1, -1);
                    }
                }
                let mut redraw = self.sync_notice_hover(pos, now_ms);
                let (over_notice, over_button) = notice_hit(self.w, pos);
                let hwnd = self.hwnd;
                let step = match &mut self.notice {
                    Some(notice) => notice.timer.tick(now_ms, over_notice, over_button),
                    None => {
                        let _ = KillTimer(hwnd, NOTICE_TIMER);
                        return redraw;
                    }
                };
                match step {
                    NoticeStep::Idle => {}
                    NoticeStep::Redraw => redraw = true,
                    NoticeStep::Clear => {
                        self.notice = None;
                        let _ = KillTimer(hwnd, NOTICE_TIMER);
                        redraw = true;
                    }
                }
                return redraw;
            }
            WM_TIMER if msg.wParam.0 == RIG_TIMER => return self.rig_timer_tick(renderer),
            WM_LBUTTONDBLCLK if self.notice.is_some() && in_rect(notice_rect(self.w), x, y) => {}
            WM_LBUTTONDBLCLK if self.pair => {}
            WM_LBUTTONDBLCLK if self.browser => {
                if let Some(i) = self.browser_hit(x, y) {
                    if i != self.idx {
                        self.select(i, 1);
                    }
                    self.toggle_browser();
                }
            }
            WM_LBUTTONDBLCLK if !self.panel => {
                if !self.rig_hit_zone(x, y) && !self.variant_zone(x, y) {
                    self.toggle();
                }
            }
            WM_LBUTTONDOWN if self.notice.is_some() && in_rect(notice_rect(self.w), x, y) => {
                if in_rect(notice_button_rect(self.w), x, y) {
                    self.undo_delete();
                }
            }
            WM_LBUTTONDOWN if self.pair => self.pair_click(x, y, renderer),
            WM_RBUTTONDOWN if self.pair => {
                let bar_h = pair_layout(self.w).bar_h;
                if y >= bar_h && y < self.h - PAIR_INFO_H {
                    self.drag = msg.message;
                    self.last = (x, y);
                    SetCapture(self.hwnd);
                }
            }
            WM_LBUTTONDOWN if self.browser => {
                self.browser_click(x, y);
            }
            WM_LBUTTONDOWN if self.panel => {
                if over_close(self.w, x, y) {
                    self.close_pressed = true;
                    SetCapture(self.hwnd);
                    return false;
                }
                if over_gear(self.w, x, y) {
                    let _ = settings_ui::open(self.hwnd, true);
                    return false;
                }
                if !self.browser && rig_button_hit(self.w, x, y) {
                    return self.toggle_rig(renderer);
                }
                if !self.browser && blender_hit(self.w, x, y) {
                    if let Some(tip) = &self.blender_tip {
                        tip.pop();
                    }
                    self.open_in_blender();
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
                    } else if (208..302).contains(&x) {
                        if self.browser {
                            self.toggle_browser();
                        } else {
                            self.enter_pair();
                        }
                    }
                } else if y < TOP {
                    if let Some(dir) = self.dirs.get(self.dir_start + (x / TILE) as usize) {
                        self.folder(dir.clone())
                    }
                } else {
                    let i = if self.browser {
                        self.browser_hit(x, y)
                    } else {
                        Some(self.start + (x / TILE) as usize).filter(|i| *i < self.lib.files.len())
                    };
                    if let Some(i) = i.filter(|i| *i != self.idx) {
                        self.select(i, if i < self.idx { -1 } else { 1 })
                    }
                }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN if !self.panel => {
                if msg.message == WM_LBUTTONDOWN {
                    if let Some(handled) = self.rig_mouse_down(renderer, x, y) {
                        return handled;
                    }
                }
                self.drag = msg.message;
                self.last = (x, y);
                SetCapture(self.hwnd);
                return false;
            }
            WM_RBUTTONUP if self.browser => {
                self.browser_context(x, y);
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_CANCELMODE | WM_CAPTURECHANGED => {
                let was_scrub = self.rig_scrubbing;
                self.rig_scrubbing = false;
                let close = self.close_pressed
                    && msg.message == WM_LBUTTONUP
                    && if self.browser {
                        in_rect(self.browser_layout().close(), x, y)
                    } else {
                        over_close(self.w, x, y)
                    };
                self.close_pressed = false;
                self.drag = 0;
                let _ = ReleaseCapture();
                if close {
                    self.request_close();
                }
                return was_scrub;
            }
            WM_MOUSEMOVE => {
                let previous_hover = self.hover;
                self.hover = (x, y);
                let now_ms = self.now_ms();
                let notice_redraw = self.sync_notice_hover(Some((x, y)), now_ms);
                if self.rig_scrubbing {
                    if self.rig_layout().is_some() {
                        let _ = self.rig_seek(renderer, x);
                        return true;
                    }
                    self.rig_scrubbing = false;
                }
                if self.drag != 0 {
                    let (dx, dy) = ((x - self.last.0) as f32, (y - self.last.1) as f32);
                    self.last = (x, y);
                    let cam = if self.pair {
                        &mut self.pair_cam
                    } else {
                        &mut self.cam
                    };
                    if self.drag == WM_LBUTTONDOWN {
                        cam.yaw -= dx * 0.009;
                        cam.pitch += dy * 0.009;
                    } else {
                        cam.x += dx * 2. / self.w as f32;
                        cam.y -= dy * 2. / self.h as f32;
                    }
                } else if self.pair {
                    let layout = pair_layout(self.w);
                    let before = pair_button_at(&layout, previous_hover.0, previous_hover.1);
                    let after = pair_button_at(&layout, x, y);
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        ..Default::default()
                    });
                    return before != after || notice_redraw;
                } else {
                    let show =
                        self.browser || self.close_pressed || y < 7 || (self.panel && y < BOTTOM);
                    if show != self.panel {
                        self.panel = show;
                        self.plan();
                        self.sync_blender_tooltip();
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
                        return notice_redraw;
                    }
                }
                if self.panel && self.drag == 0 {
                    if let Some(tip) = &self.blender_tip {
                        tip.relay(msg);
                    }
                }
            }
            WM_MOUSELEAVE if self.pair => {
                let now_ms = self.now_ms();
                let notice_redraw = self.sync_notice_hover(None, now_ms);
                let layout = pair_layout(self.w);
                let was = pair_button_at(&layout, self.hover.0, self.hover.1).is_some()
                    || (self.notice.is_some()
                        && in_rect(notice_button_rect(self.w), self.hover.0, self.hover.1));
                self.hover = (-1, -1);
                if !was && !notice_redraw {
                    return false;
                }
            }
            WM_MOUSELEAVE if self.browser => {
                self.hover = (-1, -1);
                let now_ms = self.now_ms();
                self.sync_notice_hover(None, now_ms);
            }
            WM_MOUSELEAVE if self.panel => {
                let now_ms = self.now_ms();
                let _ = self.sync_notice_hover(None, now_ms);
                self.panel = false;
                self.sync_blender_tooltip();
                self.plan()
            }
            WM_MOUSELEAVE if self.notice.is_some() => {
                self.hover = (-1, -1);
                let now_ms = self.now_ms();
                return self.sync_notice_hover(None, now_ms);
            }
            WM_MOUSEWHEEL => {
                self.wheel += (msg.wParam.0 >> 16) as i16 as i32;
                let n = self.wheel / 120;
                self.wheel %= 120;
                if n == 0 {
                    return false;
                }
                if self.pair {
                    if key & 8 != 0 {
                        self.pair_cam.zoom =
                            (self.pair_cam.zoom * 1.14f32.powi(n)).clamp(0.03, 80.);
                        return true;
                    }
                    return false;
                }
                if self.browser {
                    if self.hover.0 < self.browser_left() {
                        self.browser_state.sidebar_scroll =
                            (self.browser_state.sidebar_scroll as isize - n as isize * 3).clamp(
                                0,
                                self.browser_state
                                    .places
                                    .len()
                                    .saturating_sub(self.browser_sidebar_rows())
                                    as isize,
                            ) as usize;
                    } else {
                        let (cols, _) = self.browser_dims();
                        self.start = (self.start as isize - n as isize * 2 * cols as isize)
                            .clamp(0, self.browser_max_start() as isize)
                            as usize;
                        self.plan();
                    }
                } else if self.panel {
                    let cols = (self.w / TILE).max(1) as usize;
                    let scroll = |v: usize, len: usize| {
                        (v as i32 - n * 2).clamp(0, len.saturating_sub(cols) as i32) as usize
                    };
                    if self.hover.1 < TOP {
                        self.dir_start = scroll(self.dir_start, self.dirs.len())
                    } else {
                        self.start = if self.browser {
                            let (cols, _) = self.browser_dims();
                            (self.start as isize - n as isize * 2 * cols as isize)
                                .clamp(0, self.browser_max_start() as isize)
                                as usize
                        } else {
                            scroll(self.start, self.lib.files.len())
                        };
                        self.plan()
                    }
                } else if key & 8 != 0 {
                    self.cam.zoom = (self.cam.zoom * 1.14f32.powi(n)).clamp(0.03, 80.)
                } else {
                    self.step(-n as isize)
                }
            }
            WM_CLOSE => {
                self.request_close();
                return false;
            }
            WM_SYSCOMMAND if (msg.wParam.0 & 0xFFF0) == SC_CLOSE as usize => {
                self.request_close();
                return false;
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
unsafe fn serve_api_calls(
    server: &ApiEndpoint,
    view: &mut View,
    renderer: &mut Renderer,
    headless: bool,
) -> bool {
    let mut redraw = false;
    while let Ok(call) = server.try_recv() {
        view.sync_view_metrics();
        if call.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            continue;
        }
        let cancel = call.cancel.clone();
        let (response, changed) = view.api_handle(&call.request, renderer, headless, cancel);
        redraw |= changed;
        let _ = call.reply.send(response);
    }
    redraw
}

unsafe fn draw_view(renderer: &mut Renderer, view: &mut View) -> Result<()> {
    if view.hwnd.is_invalid() || !IsWindow(view.hwnd).as_bool() {
        return Ok(());
    }
    if !view.sync_view_metrics() {
        return Ok(());
    }
    let item = view.lib.get(view.idx);
    let skin = if view.rig_mode && !view.pair {
        match &view.rig_state {
            RigState::Ready {
                skin: Some(skin), ..
            } => Some(skin),
            _ => None,
        }
    } else {
        None
    };
    let scene = if view.browser {
        None
    } else if view.pair {
        match &view.pair_state {
            PairState::Ready(ready) => Some(match view.pair_side {
                PairSide::Source => &ready.source,
                PairSide::Candidate => &ready.candidate,
            }),
            _ => None,
        }
    } else {
        item.and_then(|s| s.as_ref().ok())
    };
    let cam = if view.pair { view.pair_cam } else { view.cam };
    let lines = if view.rig_mode && !view.pair {
        view.rig_lines.as_ref()
    } else {
        None
    };
    renderer.draw(
        (view.w as _, view.h as _),
        scene,
        skin,
        if view.pair {
            None
        } else {
            view.material_variant
        },
        cam,
        view.textures,
        view.edges,
        lines,
        |dc| view.paint(dc),
    )?;
    if !view.pair && item.is_some() {
        if let Some((start, hit)) = view.pending.take() {
            if view.trace {
                eprintln!(
                    "shown {} {} {} {:.3} {} {}",
                    view.epoch.elapsed().as_micros(),
                    view.idx,
                    hit,
                    start.elapsed().as_secs_f64() * 1000.,
                    scene.is_some() || skin.is_some(),
                    view.lib.bytes
                )
            }
        }
    }
    Ok(())
}

pub unsafe fn run(
    hwnd: HWND,
    path: Option<PathBuf>,
    api_port: Option<u16>,
    headless: bool,
    stdio: bool,
) -> Result<()> {
    let epoch = Instant::now();
    let mut renderer = Renderer::new(hwnd)?;
    let saved = settings::get();
    let (pair_tx, pair_rx) = mpsc::channel();
    let (compare_tx, compare_rx) = mpsc::channel();
    let (rig_tx, rig_rx) = mpsc::channel();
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
        browser: false,
        browser_state: Browser::default(),
        browser_edit: None,
        browser_status: String::new(),
        browser_dpi: 96,
        browser_font: CreateFontW(-14, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI")),
        hover: (-1, -1),
        full: false,
        edges: saved.edges,
        textures: saved.textures,
        cam: Camera::default(),
        drag: 0,
        close_pressed: false,
        last: (0, 0),
        w: 1000,
        h: 700,
        wheel: 0,
        trace: std::env::var_os("STONEMESH_TRACE").is_some(),
        epoch,
        pending: None,
        notice: None,
        paste: None,
        close_pending: false,
        font: CreateFontW(-17, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI")),
        lang: Lang::current(),
        pair: false,
        pair_cam: Camera::default(),
        pair_side: PairSide::Source,
        pair_source: None,
        pair_candidate: None,
        pair_state: PairState::Empty,
        pair_compare: None,
        pair_gen: 0,
        pair_running: None,
        pair_pending: None,
        pair_tx,
        pair_rx,
        pair_compare_gen: 0,
        compare_tx,
        compare_rx,
        pair_report: None,
        rig_mode: false,
        rig_gen: 0,
        rig_token: None,
        rig_tx,
        rig_rx,
        rig_state: RigState::Off,
        rig_lines: None,
        rig_points: Vec::new(),
        rig_skin_buffers: graphics::SkinUpdateBuffers::default(),
        rig_last_tick: None,
        rig_scrubbing: false,
        rig_message: None,
        gif_job: None,
        gif_base_camera: false,
        gif_status: String::new(),
        material_variant: None,
        variant_open: false,
        variant_scroll: 0,
        blender_tip: blender::Tooltip::new(hwnd, Lang::current().open_in_blender(), blender_rect()),
    };
    if !headless {
        view.toggle();
        let fg = GetForegroundWindow();
        let fg_thread = if fg.is_invalid() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let thread = GetCurrentThreadId();
        if fg_thread != 0 && fg_thread != thread {
            let _ = AttachThreadInput(thread, fg_thread, true);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        if fg_thread != 0 && fg_thread != thread {
            let _ = AttachThreadInput(thread, fg_thread, false);
        }
    }
    view.sync_view_metrics();
    if let Some(path) = path {
        view.folder(path);
    }
    let api_server = if stdio {
        Some(ApiEndpoint::start_stdio(hwnd).map_err(|error| Error::new(E_FAIL, error))?)
    } else if let Some(port) = api_port {
        Some(ApiEndpoint::start_http(hwnd, port).map_err(|error| Error::new(E_FAIL, error))?)
    } else {
        None
    };
    let mut msg = MSG::default();
    loop {
        if hwnd.is_invalid() || !IsWindow(hwnd).as_bool() {
            break;
        }
        let mut api_redraw = false;
        if let Some(server) = &api_server {
            api_redraw = serve_api_calls(server, &mut view, &mut renderer, headless);
            if server.stop_requested() {
                break;
            }
        }
        if api_redraw && !headless {
            draw_view(&mut renderer, &mut view)?;
        }
        let got = GetMessageW(&mut msg, None, 0, 0);
        if got.0 <= 0 {
            break;
        }
        if msg.message == api::WAKE {
            continue;
        }
        if !view.event(&msg, &renderer) {
            continue;
        }
        if hwnd.is_invalid() || !IsWindow(hwnd).as_bool() {
            break;
        }
        // Apply every step but skip obsolete draws when key repeat outruns Present.
        if view.pending.is_some() {
            let mut next = MSG::default();
            if PeekMessageW(&mut next, hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_NOREMOVE).as_bool()
                && next.message == WM_KEYDOWN
                && matches!(next.wParam.0, 37 | 39)
                && GetKeyState(17) >= 0
                && GetKeyState(16) >= 0
                && GetKeyState(91) >= 0
                && GetKeyState(92) >= 0
            {
                continue;
            }
        }
        if !headless {
            draw_view(&mut renderer, &mut view)?;
        }
    }
    view.cancel_rig_mode();
    view.cancel_pair_token();
    view.cancel_pair_compare();
    if let Some(job) = view.paste.take() {
        // Wait for the one-shot worker before exit; OS forced termination can still interrupt it.
        let _ = job.rx.recv();
    }
    let _ = DeleteObject(view.font);
    if !view.browser_font.is_invalid() {
        let _ = DeleteObject(view.browser_font);
    }
    Ok(())
}

#[cfg(test)]
mod pair_tests {
    use super::*;

    fn tile(x: u32, y: u32, width: u32, height: u32) -> PixelRect {
        PixelRect {
            x,
            y,
            width,
            height,
        }
    }

    fn overlaps(a: RECT, b: RECT) -> bool {
        a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
    }

    #[test]
    fn pair_layout_keeps_buttons_inside_window_and_apart() {
        for width in [200, 240, 320, 480, 759, 760, 800, 1000, 1440] {
            let l = pair_layout(width);
            let buttons = [
                l.back,
                l.source,
                l.candidate,
                l.compare,
                l.flip,
                l.jump,
                l.report,
            ];
            for (i, r) in buttons.iter().enumerate() {
                assert!(r.left >= 0 && r.right <= width, "width {width} rect {r:?}");
                assert!(
                    r.top >= 0 && r.bottom <= l.bar_h,
                    "width {width} rect {r:?}"
                );
                assert!(r.right > r.left && r.bottom > r.top);
                for other in buttons.iter().skip(i + 1) {
                    assert!(
                        !overlaps(*r, *other),
                        "width {width} overlaps {r:?} and {other:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn compare_viewport_caps_long_side_preserves_aspect_and_limits() {
        let limits = CompareLimits::default();
        assert_eq!(compare_viewport(1200, 600, &limits).unwrap(), (768, 384));
        assert_eq!(compare_viewport(600, 1200, &limits).unwrap(), (384, 768));
        assert_eq!(compare_viewport(500, 400, &limits).unwrap(), (500, 400));
        assert_eq!(compare_viewport(1000, 700, &limits).unwrap(), (768, 538));
        assert_eq!(compare_viewport(0, 700, &limits).unwrap(), (0, 700));
        assert!(
            compare::validate_view_request((768, 384), &CompareOptions::default(), &limits).is_ok()
        );
        let tiny = CompareLimits {
            max_viewport_side: 512,
            max_viewport_pixels: 100_000,
            ..CompareLimits::default()
        };
        let (w, h) = compare_viewport(1200, 600, &tiny).unwrap();
        assert!(w > 0 && h > 0 && w <= 512 && h <= 512);
        assert!((w as usize) * (h as usize) <= 100_000);
        let aspect = w as f32 / h as f32;
        assert!((aspect - 2.0).abs() < 0.05, "{w}x{h}");
        assert!(compare::validate_view_request((w, h), &CompareOptions::default(), &tiny).is_ok());
    }

    #[test]
    fn compare_viewport_skewed_aspect_never_exceeds_tiny_pixel_limit() {
        let limits = CompareLimits {
            max_viewport_pixels: 100,
            ..CompareLimits::default()
        };
        let (w, h) = compare_viewport(4000, 1, &limits).unwrap();
        assert_eq!((w, h), (100, 1));
        assert!(w as usize * h as usize <= limits.max_viewport_pixels);
        assert!(
            compare::validate_view_request((w, h), &CompareOptions::default(), &limits).is_ok()
        );
        let (w, h) = compare_viewport(1, 4000, &limits).unwrap();
        assert_eq!((w, h), (1, 100));
        let one = CompareLimits {
            max_viewport_pixels: 1,
            ..CompareLimits::default()
        };
        assert_eq!(compare_viewport(4000, 1, &one).unwrap(), (1, 1));
        let invalid = CompareLimits {
            max_viewport_pixels: 0,
            ..CompareLimits::default()
        };
        assert!(compare_viewport(4000, 1, &invalid).is_err());
    }

    #[test]
    fn modal_repost_covers_every_worker_wakeup_once() {
        let messages = modal_repost_messages();
        assert_eq!(
            messages,
            [
                DONE,
                PAIR_DONE,
                PAIR_STEP,
                PAIR_COMPARE_DONE,
                PASTE_DONE,
                RIG_DONE,
                api::WAKE
            ]
        );
        let mut unique = messages.to_vec();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), messages.len());
    }

    #[test]
    fn modal_repost_helpers_cover_every_modal_dialog() {
        let source = include_str!("ui.rs");
        let source = source.split("#[cfg(test)]").next().unwrap_or(source);
        // Every modal MessageBoxW in production code must be followed by a
        // repost_modal call before the function returns.
        let mut calls = 0usize;
        let mut rest = source;
        while let Some(pos) = rest.find("MessageBoxW(") {
            calls += 1;
            let tail = &rest[pos..];
            let window = &tail[..tail.len().min(700)];
            assert!(
                window.contains("repost_modal("),
                "MessageBoxW modal path without repost_modal near offset {calls}"
            );
            rest = &tail[10..];
        }
        assert!(calls >= 4);
        for name in [
            "GetOpenFileNameW",
            "GetSaveFileNameW",
            "rename_ui::open",
            "shell::properties",
            "settings_ui::open",
        ] {
            assert!(source.contains(name), "missing modal path {name}");
        }
        let choose = source.find("GetOpenFileNameW").expect("choose_file modal");
        let choose_tail = &source[choose..source.len().min(choose + 900)];
        assert!(choose_tail.contains("repost_modal("));
        let rename = source.find("rename_ui::open").expect("rename modal");
        let rename_tail = &source[rename..source.len().min(rename + 900)];
        assert!(rename_tail.contains("repost_modal("));
    }

    #[test]
    fn rig_frame_path_reuses_pose_buffers_and_cached_overlay_text() {
        let source = include_str!("ui.rs");
        let prod = source.split("#[cfg(test)]").next().unwrap_or(source);
        let prod = prod.replace("\r\n", "\n");
        let prod = prod.as_str();
        assert!(
            !prod.contains("rig.pose("),
            "per-frame Rig::pose must not be used"
        );
        assert!(prod.contains("rig.pose_into("));
        assert!(prod.contains("rest_pose_into("));
        let start = prod.find("unsafe fn paint_rig").expect("paint_rig");
        let tail = &prod[start..];
        let end = tail.find("unsafe fn folder").unwrap_or(tail.len());
        let paint = &tail[..end];
        assert!(!paint.contains("rig_title"));
        assert!(!paint.contains("rig_clip("));
        assert!(!paint.contains("rig_clip_prefix"));
        assert!(prod.contains("text_cached("));
        assert!(prod.contains("Utf16Text::<192>::new()"));
        assert!(prod.contains("if playback.playing {"));
        let start = prod.find("unsafe fn draw_view").expect("draw_view");
        let tail = &prod[start..];
        let end = tail.find("pub unsafe fn run").unwrap_or(tail.len());
        let draw = &tail[..end];
        assert!(
            !draw.contains("else if skin.is_some()"),
            "static scene must stay available for mixed unskinned parts"
        );
        assert!(draw.contains("renderer.draw("));
        assert!(draw.contains("scene,\n        skin,"));
    }

    #[test]
    fn jump_camera_centers_worst_tile_and_overlay_round_trips() {
        let compare_cam = Camera {
            yaw: 0.5,
            pitch: 0.2,
            zoom: 1.3,
            x: 0.1,
            y: -0.2,
        };
        let compare_view = (1000, 700);
        let region = tile(640, 96, 32, 32);
        let now_view = (1000, 700);
        let jumped = jump_camera(compare_cam, compare_view, now_view, region);
        assert!(jumped.zoom > compare_cam.zoom);
        assert_eq!(jumped.yaw, compare_cam.yaw);
        assert_eq!(jumped.pitch, compare_cam.pitch);
        let (l, t, r, b) =
            tile_overlay_rect(region, compare_view, compare_cam, now_view, jumped).unwrap();
        let cx = (l + r) * 0.5;
        let cy = (t + b) * 0.5;
        assert!((cx - now_view.0 as f32 * 0.5).abs() < 0.01);
        assert!((cy - now_view.1 as f32 * 0.5).abs() < 0.01);
        assert!(r - l > 32.0 && b - t > 32.0);
    }

    #[test]
    fn jump_camera_centers_after_resize_pan_and_corner_tiles() {
        let compare_cam = Camera {
            yaw: 0.46,
            pitch: 0.29,
            zoom: 1.25,
            x: 1.5,
            y: -1.2,
        };
        let compare_view = (1200, 600);
        let now_view = (900, 1100);
        let corners = [
            tile(0, 0, 32, 32),
            tile(compare_view.0 - 32, 0, 32, 32),
            tile(0, compare_view.1 - 32, 32, 32),
            tile(compare_view.0 - 32, compare_view.1 - 32, 32, 32),
            tile(584, 284, 32, 32),
        ];
        for region in corners {
            let jumped = jump_camera(compare_cam, compare_view, now_view, region);
            assert!(jumped.x.is_finite() && jumped.y.is_finite());
            assert!(jumped.zoom > compare_cam.zoom);
            let (l, t, r, b) =
                tile_overlay_rect(region, compare_view, compare_cam, now_view, jumped).unwrap();
            let cx = (l + r) * 0.5;
            let cy = (t + b) * 0.5;
            assert!(
                (cx - now_view.0 as f32 * 0.5).abs() < 0.05,
                "tile {region:?} cx {cx}"
            );
            assert!(
                (cy - now_view.1 as f32 * 0.5).abs() < 0.05,
                "tile {region:?} cy {cy}"
            );
        }
        let limits = CompareLimits::default();
        let reduced = compare_viewport(compare_view.0, compare_view.1, &limits).unwrap();
        assert_eq!(reduced, (768, 384));
        let region = tile(reduced.0 - 32, 0, 32, 32);
        let jumped = jump_camera(compare_cam, reduced, now_view, region);
        let (l, t, r, b) =
            tile_overlay_rect(region, reduced, compare_cam, now_view, jumped).unwrap();
        assert!(((l + r) * 0.5 - now_view.0 as f32 * 0.5).abs() < 0.05);
        assert!(((t + b) * 0.5 - now_view.1 as f32 * 0.5).abs() < 0.05);
    }

    #[test]
    fn jump_camera_rejects_invalid_camera() {
        let region = tile(0, 0, 32, 32);
        let zero_zoom = Camera {
            zoom: 0.0,
            ..Camera::default()
        };
        assert_eq!(
            jump_camera(zero_zoom, (800, 600), (800, 600), region),
            zero_zoom
        );
        let nan_x = Camera {
            x: f32::NAN,
            ..Camera::default()
        };
        assert!(jump_camera(nan_x, (800, 600), (800, 600), region)
            .x
            .is_nan());
    }

    #[test]
    fn overlay_follows_pan_zoom_and_hides_on_rotation() {
        let cam = Camera::default();
        let region = tile(0, 0, 32, 32);
        let view = (800, 600);
        let (l0, t0, r0, b0) = tile_overlay_rect(region, view, cam, view, cam).unwrap();
        assert!((l0 - 0.0).abs() < 1e-3 && (t0 - 0.0).abs() < 1e-3);
        assert!((r0 - 32.0).abs() < 1e-3 && (b0 - 32.0).abs() < 1e-3);
        let zoomed = Camera { zoom: 2.0, ..cam };
        let (l1, t1, r1, b1) = tile_overlay_rect(region, view, cam, view, zoomed).unwrap();
        assert!(r1 - l1 > r0 - l0 && b1 - t1 > b0 - t0);
        let resized = (1200, 600);
        assert!(tile_overlay_rect(region, view, cam, resized, cam).is_some());
        let rotated = Camera {
            yaw: cam.yaw + 0.1,
            ..cam
        };
        assert!(tile_overlay_rect(region, view, cam, view, rotated).is_none());
    }

    #[test]
    fn selection_camera_preserves_orientation_and_resets_fit_only() {
        let initial = Camera::default();
        assert_eq!(
            initial,
            Camera {
                yaw: 0.46,
                pitch: 0.29,
                zoom: 1.,
                x: 0.,
                y: 0.
            }
        );
        assert_eq!(selection_camera(initial), initial);
        let previous = Camera {
            yaw: (-144f32).to_radians(),
            pitch: 23f32.to_radians(),
            zoom: 2.7,
            x: 0.35,
            y: -0.4,
        };
        let next = selection_camera(previous);
        assert_eq!(next.yaw, previous.yaw);
        assert_eq!(next.pitch, previous.pitch);
        assert_eq!(next.zoom, 1.);
        assert_eq!((next.x, next.y), (0., 0.));
        assert_eq!(Camera::default(), initial);
    }

    #[test]
    fn pair_side_toggles_both_ways() {
        assert_eq!(PairSide::Source.toggled(), PairSide::Candidate);
        assert_eq!(PairSide::Candidate.toggled(), PairSide::Source);
    }

    #[test]
    fn compare_error_detail_never_hides_partial_reason() {
        let err = CompareError::Incomplete {
            reason: compare::IncompleteReason::MissingRender,
            detail: Some("missing".into()),
        };
        assert_eq!(compare_error_detail(&err), "missing");
        assert_eq!(compare_error_detail(&CompareError::Cancelled), "");
        assert_eq!(
            compare_error_detail(&CompareError::RenderFailed("gpu".into())),
            "gpu"
        );
    }

    #[test]
    fn report_panel_layout_bounds_rows_and_controls() {
        for width in [200, 320, 480, 759, 760, 1000, 1440] {
            let height = 700;
            for total in [0usize, 1, 5, 100] {
                for selected in [0, total.saturating_sub(1)] {
                    let p = report_panel_layout(width, height, total, selected).unwrap();
                    assert!(p.panel.left >= 0 && p.panel.right <= width);
                    assert!(p.panel.top >= pair_layout(width).bar_h);
                    assert!(p.panel.bottom <= height - PAIR_INFO_H);
                    assert_eq!(p.row_count, total.min(REPORT_VISIBLE_ROWS));
                    if total > 0 {
                        assert!(selected >= p.row_start && selected < p.row_start + p.row_count);
                    }
                    let mut all = vec![p.close, p.prev, p.next, p.journal, p.accept, p.reject];
                    all.extend((0..p.row_count).map(|slot| p.rows[slot]));
                    for (i, r) in all.iter().enumerate() {
                        assert!(r.left >= p.panel.left && r.right <= p.panel.right);
                        assert!(r.top >= p.panel.top && r.bottom <= p.panel.bottom);
                        assert!(r.right > r.left && r.bottom > r.top);
                        for other in all.iter().skip(i + 1) {
                            assert!(!overlaps(*r, *other), "{width}x{height} {r:?} {other:?}");
                        }
                    }
                }
            }
        }
        assert!(report_panel_layout(140, 700, 5, 0).is_none());
        assert!(report_panel_layout(200, 400, 5, 0).is_none());
        assert!(report_panel_layout(1000, 200, 5, 0).is_none());
    }

    #[test]
    fn report_camera_restores_stored_camera_and_defect() {
        let stored = crate::report::ReportCamera {
            yaw_deg: -144.0,
            pitch_deg: 23.0,
            zoom: 1.27,
            pan_x: 0.1,
            pan_y: -0.2,
        };
        let make = |camera, viewport, defect| ReportRow {
            line: 1,
            schema: 1,
            asset: "a.glb".into(),
            attempt: Some(1),
            profile: None,
            source_hash: None,
            settings_hash: None,
            engine_version: None,
            status: "review".into(),
            reasons: vec!["GEOMETRY".into()],
            candidate: "b.glb".into(),
            camera,
            viewport,
            defect,
        };
        let only = report_camera(&make(Some(stored), None, None), (1000, 700));
        assert!((only.yaw - stored.yaw_deg.to_radians()).abs() < 1e-6);
        assert_eq!(
            (only.zoom, only.x, only.y),
            (stored.zoom, stored.pan_x, stored.pan_y)
        );
        let viewport = crate::report::ReportViewport {
            width: 768,
            height: 432,
        };
        let defect = crate::report::ReportTile {
            x: 32,
            y: 64,
            width: 32,
            height: 32,
        };
        let restored = report_camera(
            &make(Some(stored), Some(viewport), Some(defect)),
            (1000, 700),
        );
        assert!(restored.zoom > stored.zoom && restored.zoom.is_finite());
        let stored_cam = Camera {
            yaw: stored.yaw_deg.to_radians(),
            pitch: stored.pitch_deg.to_radians(),
            zoom: stored.zoom,
            x: stored.pan_x,
            y: stored.pan_y,
        };
        let (l, t, r, b) = tile_overlay_rect(
            tile(32, 64, 32, 32),
            (768, 432),
            stored_cam,
            (1000, 700),
            restored,
        )
        .unwrap();
        assert!(((l + r) * 0.5 - 500.0).abs() < 0.05);
        assert!(((t + b) * 0.5 - 350.0).abs() < 0.05);
        assert_eq!(
            report_camera(&make(None, None, None), (1000, 700)),
            Camera::default()
        );
    }
}

#[cfg(test)]
mod label_tests {
    use super::*;

    #[test]
    fn model_label_shows_current_filename_only_in_plain_view() {
        let path = Path::new(r"E:\модели\Кот 猫.glb");
        assert_eq!(
            model_label(Some(path), false, false).as_deref(),
            Some("Кот 猫.glb")
        );
        assert_eq!(model_label(None, false, false), None);
        assert_eq!(model_label(Some(path), true, false), None);
        assert_eq!(model_label(Some(path), false, true), None);
    }

    #[test]
    fn label_rect_stays_small_inside_top_left_without_background() {
        let r = label_rect(1000, 700).unwrap();
        assert_eq!((r.left, r.top), (LABEL_MARGIN, LABEL_MARGIN));
        assert_eq!(r.right, 1000 - LABEL_MARGIN);
        assert_eq!(r.bottom - r.top, LABEL_HEIGHT);
        assert!(r.bottom < 700 - 27);
        assert!(label_rect(LABEL_MARGIN * 2, 700).is_none());
        assert!(label_rect(1000, LABEL_MARGIN * 2).is_none());
        let tiny = label_rect(LABEL_MARGIN * 2 + 1, LABEL_MARGIN * 2 + 5).unwrap();
        assert_eq!(
            (tiny.right, tiny.bottom),
            (LABEL_MARGIN + 1, LABEL_MARGIN + 5)
        );
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    fn frame() -> u64 {
        NOTICE_FRAME_MS as u64
    }

    #[test]
    fn notice_timer_expires_at_real_boundary() {
        let start = 1000u64;
        let mut timer = NoticeTimer::new(start);
        assert_eq!(timer.remaining_ms, NOTICE_TIME);
        assert_eq!(
            timer.tick(start + NOTICE_TIME as u64 - 1, false, false),
            NoticeStep::Redraw
        );
        assert_eq!(timer.remaining_ms, 1);
        assert_eq!(
            timer.tick(start + NOTICE_TIME as u64, false, false),
            NoticeStep::Clear
        );
        assert_eq!(timer.remaining_ms, 0);

        let mut fresh = NoticeTimer::new(0);
        assert_eq!(
            fresh.tick(NOTICE_TIME as u64, false, false),
            NoticeStep::Clear
        );
        let mut stalled = NoticeTimer::new(0);
        assert_eq!(
            stalled.tick(NOTICE_TIME as u64 * 10, false, false),
            NoticeStep::Clear
        );
        assert_eq!(stalled.remaining_ms, 0);
    }

    #[test]
    fn notice_timer_active_frames_redraw_every_tick_and_cancel_stops_them() {
        let mut timer = NoticeTimer::new(0);
        let mut now = 0u64;
        let mut redraws = 0u32;
        let expected = (NOTICE_TIME + NOTICE_FRAME_MS - 1) / NOTICE_FRAME_MS;
        loop {
            now += frame();
            match timer.tick(now, false, false) {
                NoticeStep::Redraw => redraws += 1,
                NoticeStep::Clear => {
                    redraws += 1;
                    break;
                }
                NoticeStep::Idle => panic!("active frame must redraw at {now}"),
            }
            assert!(now <= NOTICE_TIME as u64 + frame());
        }
        assert_eq!(redraws, expected);
        assert!(now >= NOTICE_TIME as u64);
        assert!(now < NOTICE_TIME as u64 + frame());
        assert_eq!(NoticeTimer::new(0).tick(0, false, false), NoticeStep::Idle);

        let cancel_after = 2u64;
        let mut active = Some(NoticeTimer::new(0));
        let mut control = NoticeTimer::new(0);
        let mut active_redraws = 0u32;
        let mut control_redraws = 0u32;
        for step in 1..=expected as u64 {
            if step == cancel_after + 1 {
                let removed = active.take();
                assert_eq!(
                    removed.map(|timer| timer.remaining_ms),
                    Some(NOTICE_TIME - cancel_after as u32 * NOTICE_FRAME_MS)
                );
            }
            if let Some(timer) = active.as_mut() {
                if timer.tick(step * frame(), false, false) != NoticeStep::Idle {
                    active_redraws += 1;
                }
            }
            if control.tick(step * frame(), false, false) != NoticeStep::Idle {
                control_redraws += 1;
            }
        }
        assert_eq!(active_redraws, cancel_after as u32);
        assert_eq!(control_redraws, expected);
        assert!(active.is_none());
    }

    #[test]
    fn notice_timer_pause_and_resume_preserve_real_remaining() {
        let mut timer = NoticeTimer::new(0);
        let active = frame() * 10;
        assert_eq!(timer.tick(active, false, false), NoticeStep::Redraw);
        let remaining = timer.remaining_ms;
        assert_eq!(remaining, NOTICE_TIME - active as u32);
        assert_eq!(
            timer.tick(active + frame(), true, false),
            NoticeStep::Redraw
        );
        assert!(timer.paused);
        let paused_remaining = remaining - NOTICE_FRAME_MS;
        assert_eq!(timer.remaining_ms, paused_remaining);
        assert_eq!(
            timer.tick(active + frame() * 3, true, false),
            NoticeStep::Idle
        );
        assert_eq!(timer.remaining_ms, paused_remaining);
        assert_eq!(
            timer.tick(active + frame() * 4, true, true),
            NoticeStep::Redraw
        );
        assert_eq!(timer.remaining_ms, paused_remaining);
        let resumed_at = active + frame() * 5;
        assert_eq!(timer.tick(resumed_at, false, false), NoticeStep::Redraw);
        assert!(!timer.paused);
        assert!(!timer.button_hover);
        assert_eq!(timer.remaining_ms, paused_remaining);
        assert_eq!(
            timer.tick(resumed_at + frame(), false, false),
            NoticeStep::Redraw
        );
        assert_eq!(timer.remaining_ms, paused_remaining - NOTICE_FRAME_MS);
    }

    #[test]
    fn notice_timer_delayed_hover_consumes_elapsed_active_time() {
        let delayed = 985u64;
        let remaining = NOTICE_TIME - delayed as u32;
        let mut timer = NoticeTimer::new(0);
        assert_eq!(timer.hover(delayed, true, false), NoticeStep::Redraw);
        assert!(timer.paused);
        assert_eq!(timer.remaining_ms, remaining);
        assert_eq!(timer.tick(delayed + 500, true, false), NoticeStep::Idle);
        assert_eq!(timer.remaining_ms, remaining);
        assert_eq!(
            timer.hover(delayed + 2000, false, false),
            NoticeStep::Redraw
        );
        assert!(!timer.paused);
        assert_eq!(timer.remaining_ms, remaining);
        assert_eq!(
            timer.tick(delayed + 2000 + frame(), false, false),
            NoticeStep::Redraw
        );
        assert_eq!(timer.remaining_ms, remaining - NOTICE_FRAME_MS);

        let mut delayed_tick = NoticeTimer::new(0);
        assert_eq!(delayed_tick.tick(delayed, true, false), NoticeStep::Redraw);
        assert_eq!(delayed_tick.remaining_ms, remaining);
        assert_eq!(
            delayed_tick.tick(delayed + frame(), true, true),
            NoticeStep::Redraw
        );
        assert_eq!(delayed_tick.remaining_ms, remaining);

        let mut active_hover = NoticeTimer::new(0);
        assert_eq!(
            active_hover.hover(frame() * 5, false, false),
            NoticeStep::Idle
        );
        assert_eq!(active_hover.remaining_ms, NOTICE_TIME);
        assert_eq!(
            active_hover.tick(frame() * 5, false, false),
            NoticeStep::Redraw
        );
        assert_eq!(
            active_hover.remaining_ms,
            NOTICE_TIME - (frame() * 5) as u32
        );

        let mut expired_hover = NoticeTimer::new(0);
        assert_eq!(
            expired_hover.hover(NOTICE_TIME as u64, true, false),
            NoticeStep::Clear
        );
        assert_eq!(expired_hover.remaining_ms, 0);
        let mut expired_tick = NoticeTimer::new(0);
        assert_eq!(
            expired_tick.tick(NOTICE_TIME as u64 + delayed, true, false),
            NoticeStep::Clear
        );
        assert_eq!(expired_tick.remaining_ms, 0);
    }

    #[test]
    fn notice_timer_resume_after_restore_error_keeps_remaining() {
        let mut timer = NoticeTimer::new(0);
        assert_eq!(timer.tick(frame(), false, false), NoticeStep::Redraw);
        let remaining = timer.remaining_ms;
        assert_eq!(timer.tick(frame() * 2, true, true), NoticeStep::Redraw);
        let paused_remaining = remaining - NOTICE_FRAME_MS;
        assert_eq!(timer.remaining_ms, paused_remaining);
        let resume_at = frame() * 20;
        timer.resume(resume_at);
        assert!(!timer.paused);
        assert!(!timer.button_hover);
        assert_eq!(timer.remaining_ms, paused_remaining);
        assert_eq!(timer.tick(resume_at, false, false), NoticeStep::Idle);
        assert_eq!(
            timer.tick(resume_at + frame(), false, false),
            NoticeStep::Redraw
        );
        assert_eq!(timer.remaining_ms, paused_remaining - NOTICE_FRAME_MS);
    }

    #[test]
    fn notice_timer_replacement_resets_progress_and_hover() {
        let mut old = NoticeTimer::new(0);
        assert_eq!(old.tick(frame() * 10, false, false), NoticeStep::Redraw);
        assert_eq!(old.tick(frame() * 11, true, true), NoticeStep::Redraw);
        let replaced_at = frame() * 12;
        let mut replacement = NoticeTimer::new(replaced_at);
        assert_eq!(replacement.remaining_ms, NOTICE_TIME);
        assert!(!replacement.paused);
        assert!(!replacement.button_hover);
        assert_eq!(
            replacement.tick(replaced_at + frame(), false, false),
            NoticeStep::Redraw
        );
        assert_eq!(replacement.remaining_ms, NOTICE_TIME - NOTICE_FRAME_MS);
    }

    #[test]
    fn notice_progress_width_has_no_fake_progress() {
        let width = 400;
        assert_eq!(notice_progress_width(width, 0), 0);
        assert_eq!(notice_progress_width(width, NOTICE_TIME), width);
        assert_eq!(notice_progress_width(width, NOTICE_TIME * 2), width);
        let mid = notice_progress_width(width, NOTICE_TIME / 2);
        assert!((199..=201).contains(&mid), "{mid}");
        for remaining in [
            0,
            1,
            NOTICE_TIME / 3,
            NOTICE_TIME / 2,
            NOTICE_TIME - 1,
            NOTICE_TIME,
        ] {
            let px = notice_progress_width(width, remaining);
            assert!((0..=width).contains(&px));
        }
        assert_eq!(notice_progress_width(-10, NOTICE_TIME), 0);
    }
}

#[cfg(test)]
mod blender_button_tests {
    use super::*;

    #[test]
    fn blender_button_fits_header_without_overlapping_controls() {
        let button = blender_rect();
        assert_eq!((button.left, button.top), (BLENDER_X, 0));
        assert_eq!(
            (button.right, button.bottom),
            (BLENDER_X + BLENDER_W, HEADER_H)
        );
        assert_eq!(button.right, 350);
        assert_eq!(DIR_TEXT_X, 358);
        assert!(over_blender(button.left, button.top));
        assert!(over_blender(button.right - 1, button.bottom - 1));
        assert!(!over_blender(button.right, button.bottom));
        assert!(blender_visible(586));
        assert_eq!(counter_x(586), button.right + HEADER_GAP);
        for w in [586, 800, 1000, 1920] {
            let header = rect(0, 0, w, HEADER_H);
            assert!(blender_visible(w), "visible at {w}");
            assert!(blender_hit(w, button.left, button.top), "hit at {w}");
            assert_eq!(
                dir_text_x(w),
                if rig_button_visible(w) {
                    rig_button_rect().right + HEADER_GAP
                } else {
                    DIR_TEXT_X
                }
            );
            assert!(button.left >= 302, "after Pair button");
            assert!(button.right <= DIR_TEXT_X);
            assert!(button.right + HEADER_GAP <= counter_x(w));
            for other in [
                close_rect(w),
                gear_rect(w),
                rect(counter_x(w), 0, COUNTER_W, HEADER_H),
                rect(8, 6, 94, 32),
                rect(108, 6, 94, 32),
                rect(208, 6, 94, 32),
                rig_button_rect(),
            ] {
                assert!(
                    !(button.left < other.right
                        && other.left < button.right
                        && button.top < other.bottom
                        && other.top < button.bottom)
                );
            }
            assert!(header.left < button.left && button.right < header.right);
        }
    }

    #[test]
    fn rig_button_has_room_or_is_hidden() {
        let rig = rig_button_rect();
        assert!(rig.left >= blender_rect().right + HEADER_GAP);
        for w in [320, 586, 700] {
            assert!(!rig_button_visible(w));
            assert!(!rig_button_hit(w, rig.left, rig.top));
        }
        for w in [720, 800, 1920] {
            assert!(rig_button_visible(w));
            assert!(rig_button_hit(w, rig.left, rig.top));
            assert!(rig.right + HEADER_GAP <= counter_x(w));
            assert!(dir_text_x(w) >= rig.right + HEADER_GAP);
        }
    }
    #[test]
    fn blender_button_and_tooltip_are_disabled_when_header_is_narrow() {
        let button = blender_rect();
        assert!(DIR_TEXT_BASE_X > 302);
        for w in [320, 550, 585] {
            assert!(!blender_visible(w), "hidden at {w}");
            assert!(button.right + HEADER_GAP > counter_x(w));
            assert!(!blender_hit(w, button.left, button.top));
            assert!(!blender_hit(w, button.right - 1, button.bottom - 1));
            assert_eq!(dir_text_x(w), DIR_TEXT_BASE_X);
            assert!((counter_x(w) - 8 - dir_text_x(w)).max(0) >= 0);
        }
    }
}
