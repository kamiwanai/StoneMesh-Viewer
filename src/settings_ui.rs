use crate::{
    hotkeys::{AssignError, Bindings, Command, Key, SPECS},
    i18n::{Lang, LangPref},
    settings,
};
use std::{
    mem::size_of,
    sync::atomic::{AtomicIsize, Ordering},
};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

// Keep settings notifications distinct from api::WAKE (WM_APP + 20).
pub const CHANGED: u32 = WM_APP + 21;
pub const RIG_REQUEST: u32 = WM_APP + 22;
const CLASS: PCWSTR = w!("StoneMeshViewerSettings");
const WM_MOUSELEAVE: u32 = 0x2a3;

const W: i32 = 590;
const H: i32 = 632;
const HEADER_H: i32 = 42;
const CLOSE_W: i32 = 42;
const PAD: i32 = 22;
const ROW_X: i32 = 14;
const ROW_W: i32 = W - 2 * ROW_X;
const TAB_Y: i32 = 48;
const TAB_H: i32 = 34;
const ROW_Y: i32 = 100;
const ROW_H: i32 = 40;
const ROW_GAP: i32 = 6;
const BOX: i32 = 20;
const LANG_LABEL_Y: i32 = 198;
const LANG_Y: i32 = 224;
const LANG_H: i32 = 36;
const LANG_W: i32 = 176;
const LANG_GAP: i32 = 8;
const HINT_Y: i32 = 602;
const KEY_Y: i32 = 92;
const KEY_H: i32 = 21;
const RESET_Y: i32 = KEY_Y + KEY_H * SPECS.len() as i32 + 8;
const LANGS: [LangPref; 3] = [LangPref::System, LangPref::En, LangPref::Ru];

static OPEN: AtomicIsize = AtomicIsize::new(0);

struct State {
    owner: HWND,
    hover: (i32, i32),
    close_pressed: bool,
    font: HFONT,
    hotkeys_tab: bool,
    selected: usize,
    capture: Option<Command>,
    feedback: String,
    can_rig: bool,
}

impl State {
    unsafe fn new(owner: HWND, can_rig: bool) -> Self {
        Self {
            owner,
            hover: (-1, -1),
            close_pressed: false,
            hotkeys_tab: false,
            selected: 0,
            capture: None,
            feedback: String::new(),
            can_rig,
            font: CreateFontW(-17, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI")),
        }
    }

    unsafe fn paint(&self, hwnd: HWND) {
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut paint);
        let old = SelectObject(dc, self.font);
        SetBkMode(dc, TRANSPARENT);
        let settings = settings::get();
        let lang = Lang::current();
        let (mx, my) = self.hover;

        fill(dc, rect(0, 0, W, H), 0x181818);
        fill(dc, rect(0, 0, W, HEADER_H), 0x202020);
        fill(dc, rect(0, HEADER_H - 1, W, 1), 0x303030);
        frame(dc, rect(0, 0, W, H), 0x404040);
        text(
            dc,
            rect(18, 0, W - 18 - CLOSE_W - 8, HEADER_H),
            lang.settings_title(),
            false,
            true,
        );
        draw_close(dc, in_rect(close_rect(), mx, my));

        for (i, label) in [
            lang.pick("General", "Общие"),
            lang.pick("Keyboard shortcuts", "Горячие клавиши"),
        ]
        .into_iter()
        .enumerate()
        {
            let r = tab_rect(i);
            let selected = self.hotkeys_tab == (i == 1);
            fill(
                dc,
                r,
                if selected {
                    0x454545
                } else if in_rect(r, mx, my) {
                    0x383838
                } else {
                    0x272727
                },
            );
            if selected {
                frame(dc, r, 0x808080);
            }
            text(dc, r, label, true, selected);
        }
        if self.hotkeys_tab {
            self.paint_shortcuts(dc, lang, &settings.hotkeys);
        } else {
            self.paint_general(dc, lang, &settings);
        }
        SelectObject(dc, old);
        let _ = EndPaint(hwnd, &paint);
    }

    unsafe fn paint_general(&self, dc: HDC, lang: Lang, settings: &settings::Settings) {
        let (mx, my) = self.hover;
        let ru = lang == Lang::Ru;
        for (i, (label, command, checked)) in [
            (lang.polygon_edges(), Command::Edges, settings.edges),
            (lang.textures(), Command::Textures, settings.textures),
        ]
        .into_iter()
        .enumerate()
        {
            let row = row_rect(i);
            fill(
                dc,
                row,
                if in_rect(row, mx, my) {
                    0x282828
                } else {
                    0x202020
                },
            );
            let box_x = ROW_X + ROW_W - 14 - BOX;
            text(
                dc,
                rect(ROW_X + 12, row.top, box_x - 154 - (ROW_X + 12), ROW_H),
                label,
                false,
                true,
            );
            text(
                dc,
                rect(box_x - 150, row.top, 136, ROW_H),
                &settings.hotkeys.get(command).label(ru),
                true,
                false,
            );
            draw_checkbox(dc, box_x, row.top + (ROW_H - BOX) / 2, checked);
        }
        text(
            dc,
            rect(PAD, LANG_LABEL_Y, W - 2 * PAD, 24),
            lang.language_label(),
            false,
            false,
        );
        for (i, pref) in LANGS.into_iter().enumerate() {
            let r = lang_rect(i);
            let selected = settings.language == pref;
            let over = in_rect(r, mx, my);
            fill(
                dc,
                r,
                if selected {
                    0x505050
                } else if over {
                    0x3c3c3c
                } else {
                    0x303030
                },
            );
            if selected {
                frame(dc, r, 0xffffff);
            }
            text(dc, r, pref.label(lang), true, selected || over);
        }
        let r = rig_rect();
        fill(
            dc,
            r,
            if !self.can_rig {
                0x202020
            } else if in_rect(r, mx, my) {
                0x505050
            } else {
                0x303030
            },
        );
        let label = format!(
            "{} ({})",
            lang.pick("Rig / animations", "Риг / анимации"),
            settings.hotkeys.get(Command::Rig).label(ru)
        );
        text(dc, r, &label, true, self.can_rig);
        text(
            dc,
            rect(PAD, 310, W - 2 * PAD, 24),
            if self.can_rig {
                lang.pick(
                    "GLB / glTF · skeleton, clips and playback",
                    "GLB / glTF · скелет, клипы и воспроизведение",
                )
            } else {
                lang.pick(
                    "Exit pair comparison first",
                    "Сначала выйдите из режима сравнения",
                )
            },
            false,
            false,
        );
        text(
            dc,
            rect(PAD, 348, W - 2 * PAD, 28),
            lang.pick("Mouse controls", "Управление мышью"),
            false,
            true,
        );
        let pairs = [
            ("Left drag", "ЛКМ + движение", "Orbit", "Вращать модель"),
            ("Right drag", "ПКМ + движение", "Pan", "Переместить камеру"),
            (
                "Click thumbnail / folder",
                "Клик по превью / папке",
                "Open model / folder",
                "Открыть модель / папку",
            ),
            ("Ctrl + wheel", "Ctrl + колесо", "Zoom", "Масштаб"),
            (
                "Wheel on scene",
                "Колесо над моделью",
                "Browse models",
                "Листать модели",
            ),
            (
                "Wheel on top panel",
                "Колесо над панелью",
                "Scroll thumbnails / folders",
                "Прокрутить превью / папки",
            ),
            (
                "Hover top edge",
                "Навести на верхний край",
                "Show browser and tools",
                "Показать навигацию и инструменты",
            ),
            (
                "Double-click scene",
                "Двойной клик по модели",
                "Fullscreen / windowed",
                "Полный экран / окно",
            ),
            (
                "Rig playback bar",
                "Шкала в режиме рига",
                "Click / drag to seek",
                "Клик / перетаскивание: перемотка",
            ),
        ];
        for (i, (en, ru_key, en_action, ru_action)) in pairs.into_iter().enumerate() {
            let y = 376 + i as i32 * 25;
            text(
                dc,
                rect(PAD, y, 205, 24),
                lang.pick(en, ru_key),
                false,
                true,
            );
            text(
                dc,
                rect(PAD + 212, y, W - 2 * PAD - 212, 24),
                lang.pick(en_action, ru_action),
                false,
                false,
            );
        }
        text(
            dc,
            rect(PAD, HINT_Y, W - 2 * PAD, 24),
            if self.feedback.is_empty() {
                lang.settings_saved()
            } else {
                &self.feedback
            },
            false,
            false,
        );
    }

    unsafe fn paint_shortcuts(&self, dc: HDC, lang: Lang, keys: &Bindings) {
        let ru = lang == Lang::Ru;
        let (mx, my) = self.hover;
        for (i, spec) in SPECS.iter().enumerate() {
            let r = key_rect(i);
            let capturing = self.capture == Some(spec.command);
            let selected = self.selected == i;
            let over = in_rect(r, mx, my);
            fill(
                dc,
                r,
                if capturing {
                    0x585858
                } else if selected || over {
                    0x343434
                } else if i % 2 == 0 {
                    0x202020
                } else {
                    0x181818
                },
            );
            let binding = if capturing {
                lang.pick("Press a key…", "Нажмите клавишу…").to_owned()
            } else {
                keys.get(spec.command).label(ru)
            };
            text(
                dc,
                rect(ROW_X + 10, r.top, 300, KEY_H),
                spec.label(ru),
                false,
                spec.rebindable || selected,
            );
            text(
                dc,
                rect(ROW_X + 315, r.top, 160, KEY_H),
                &binding,
                true,
                true,
            );
            text(
                dc,
                rect(W - 102, r.top, 78, KEY_H),
                if spec.rebindable {
                    lang.pick("Change", "Изменить")
                } else {
                    lang.pick("Fixed", "Фикс.")
                },
                true,
                spec.rebindable,
            );
        }
        let reset = reset_rect();
        fill(
            dc,
            reset,
            if in_rect(reset, mx, my) {
                0x505050
            } else {
                0x303030
            },
        );
        text(
            dc,
            reset,
            lang.pick("Reset shortcuts", "Сбросить клавиши"),
            true,
            true,
        );
        text(
            dc,
            rect(PAD, RESET_Y, W - 240, 32),
            lang.pick("Alt+F4 — Windows close", "Alt+F4 — закрыть окно"),
            false,
            false,
        );
        let hint = if !self.feedback.is_empty() {
            self.feedback.as_str()
        } else if self.capture.is_some() {
            lang.pick(
                "Press a key combination or Esc to cancel.",
                "Нажмите сочетание клавиш или Esc для отмены.",
            )
        } else {
            lang.pick(
                "Click an editable row. Fixed keys preserve Windows controls.",
                "Кликните по строке «Изменить». Фиксированные — как в Windows.",
            )
        };
        text(
            dc,
            rect(PAD, HINT_Y, W - 2 * PAD, 24),
            hint,
            false,
            !self.feedback.is_empty(),
        );
    }

    unsafe fn click(&mut self, hwnd: HWND, x: i32, y: i32) {
        for i in 0..2 {
            if in_rect(tab_rect(i), x, y) {
                self.hotkeys_tab = i == 1;
                self.capture = None;
                self.feedback.clear();
                let _ = InvalidateRect(hwnd, None, false);
                return;
            }
        }
        if self.hotkeys_tab {
            self.feedback.clear();
            self.capture = None;
            let lang = Lang::current();
            if in_rect(reset_rect(), x, y) {
                let saved = settings::update(|s| s.hotkeys = Bindings::default());
                self.feedback = if saved {
                    lang.pick(
                        "Default shortcuts restored.",
                        "Клавиши по умолчанию восстановлены.",
                    )
                } else {
                    save_error(lang)
                }
                .into();
                notify(self.owner);
            } else if let Some((i, spec)) = SPECS
                .iter()
                .enumerate()
                .find(|(i, _)| in_rect(key_rect(*i), x, y))
            {
                self.selected = i;
                if spec.rebindable {
                    self.capture = Some(spec.command);
                } else {
                    self.feedback = lang
                        .pick(
                            "This shortcut is fixed.",
                            "Эту клавишу нельзя переназначить.",
                        )
                        .into();
                }
            }
            let _ = InvalidateRect(hwnd, None, false);
            return;
        }
        if self.can_rig && in_rect(rig_rect(), x, y) {
            let _ = PostMessageW(self.owner, RIG_REQUEST, WPARAM(0), LPARAM(0));
            let _ = DestroyWindow(hwnd);
            return;
        }
        for i in 0..2 {
            if in_rect(row_rect(i), x, y) {
                let saved = settings::update(|s| {
                    if i == 0 {
                        s.edges = !s.edges;
                    } else {
                        s.textures = !s.textures;
                    }
                });
                self.feedback = if saved {
                    String::new()
                } else {
                    save_error(Lang::current()).into()
                };
                notify(self.owner);
                let _ = InvalidateRect(hwnd, None, false);
                return;
            }
        }
        for (i, pref) in LANGS.into_iter().enumerate() {
            if in_rect(lang_rect(i), x, y) {
                if settings::get().language != pref {
                    let saved = settings::update(|s| s.language = pref);
                    let title = HSTRING::from(Lang::current().settings_title());
                    let _ = SetWindowTextW(hwnd, &title);
                    self.feedback = if saved {
                        String::new()
                    } else {
                        save_error(Lang::current()).into()
                    };
                    notify(self.owner);
                }
                let _ = InvalidateRect(hwnd, None, false);
                return;
            }
        }
    }

    unsafe fn key_down(&mut self, hwnd: HWND, vk: u16, first: bool) -> bool {
        let lang = Lang::current();
        if let Some(command) = self.capture {
            if !first || matches!(vk, 16..=18 | 91 | 92 | 160..=165) {
                return true;
            }
            if vk == 27 {
                self.capture = None;
                self.feedback.clear();
            } else {
                let key = Key::new(
                    vk,
                    GetKeyState(17) < 0,
                    GetKeyState(16) < 0,
                    GetKeyState(18) < 0,
                );
                let mut keys = settings::get().hotkeys;
                let result = if GetKeyState(91) < 0 || GetKeyState(92) < 0 {
                    Err(AssignError::Invalid)
                } else {
                    keys.assign(command, key)
                };
                match result {
                    Ok(()) => {
                        let saved = settings::update(|s| s.hotkeys = keys);
                        self.capture = None;
                        self.feedback = if saved {
                            lang.pick("Shortcut saved.", "Горячая клавиша сохранена.")
                        } else {
                            save_error(lang)
                        }
                        .into();
                        notify(self.owner);
                    }
                    Err(AssignError::Conflict(other)) => {
                        self.feedback = format!(
                            "{}: {}",
                            lang.pick("Already assigned", "Уже назначено"),
                            SPECS[other as usize].label(lang == Lang::Ru)
                        );
                    }
                    Err(_) => {
                        self.feedback = lang
                            .pick(
                                "Reserved or unsupported key. Try another.",
                                "Клавиша зарезервирована или не поддерживается.",
                            )
                            .into();
                    }
                }
            }
        } else if vk == 9 && first {
            self.hotkeys_tab = !self.hotkeys_tab;
            self.feedback.clear();
        } else if self.hotkeys_tab && matches!(vk, 38 | 40) {
            self.selected = if vk == 38 {
                self.selected.saturating_sub(1)
            } else {
                (self.selected + 1).min(SPECS.len() - 1)
            };
            self.feedback.clear();
        } else if self.hotkeys_tab && vk == 13 && first {
            let spec = &SPECS[self.selected];
            if spec.rebindable {
                self.capture = Some(spec.command);
                self.feedback.clear();
            }
        } else {
            return false;
        }
        let _ = InvalidateRect(hwnd, None, false);
        true
    }
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.font);
        }
    }
}

fn save_error(lang: Lang) -> &'static str {
    lang.pick(
        "Applied for this session; could not save settings.",
        "Применено на сеанс; не удалось сохранить настройки.",
    )
}

fn notify(owner: HWND) {
    unsafe {
        let _ = PostMessageW(owner, CHANGED, WPARAM(0), LPARAM(0));
    }
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn in_rect(r: RECT, x: i32, y: i32) -> bool {
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}

fn close_rect() -> RECT {
    rect(W - CLOSE_W, 0, CLOSE_W, HEADER_H)
}

fn tab_rect(index: usize) -> RECT {
    let width = (W - 2 * ROW_X - 6) / 2;
    rect(ROW_X + index as i32 * (width + 6), TAB_Y, width, TAB_H)
}
fn key_rect(index: usize) -> RECT {
    rect(ROW_X, KEY_Y + index as i32 * KEY_H, ROW_W, KEY_H)
}
fn reset_rect() -> RECT {
    rect(W - ROW_X - 194, RESET_Y, 194, 32)
}
fn rig_rect() -> RECT {
    rect(ROW_X, 274, ROW_W, 34)
}
fn row_rect(index: usize) -> RECT {
    rect(
        ROW_X,
        ROW_Y + index as i32 * (ROW_H + ROW_GAP),
        ROW_W,
        ROW_H,
    )
}

fn lang_rect(index: usize) -> RECT {
    rect(
        PAD + index as i32 * (LANG_W + LANG_GAP),
        LANG_Y,
        LANG_W,
        LANG_H,
    )
}

unsafe fn fill(dc: HDC, r: RECT, color: u32) {
    let brush = CreateSolidBrush(COLORREF(color));
    FillRect(dc, &r, brush);
    let _ = DeleteObject(brush);
}

unsafe fn frame(dc: HDC, r: RECT, color: u32) {
    let brush = CreateSolidBrush(COLORREF(color));
    FrameRect(dc, &r, brush);
    let _ = DeleteObject(brush);
}

unsafe fn text(dc: HDC, mut r: RECT, value: &str, center: bool, bright: bool) {
    let mut utf: Vec<_> = value.encode_utf16().collect();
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

unsafe fn draw_close(dc: HDC, hover: bool) {
    fill(dc, close_rect(), if hover { 0x606060 } else { 0x303030 });
    let pen = CreatePen(PS_SOLID, 2, COLORREF(0xffffff));
    let old = SelectObject(dc, pen);
    let (x, y) = (W - CLOSE_W / 2, HEADER_H / 2);
    for d in [-6, 6] {
        let _ = MoveToEx(dc, x - 6, y - d, None);
        let _ = LineTo(dc, x + 6, y + d);
    }
    SelectObject(dc, old);
    let _ = DeleteObject(pen);
}

unsafe fn draw_checkbox(dc: HDC, x: i32, y: i32, checked: bool) {
    let r = rect(x, y, BOX, BOX);
    if checked {
        fill(dc, r, 0xffffff);
        let pen = CreatePen(PS_SOLID, 2, COLORREF(0x101010));
        let old = SelectObject(dc, pen);
        let _ = MoveToEx(dc, x + 4, y + 10, None);
        let _ = LineTo(dc, x + 8, y + 14);
        let _ = LineTo(dc, x + 16, y + 5);
        SelectObject(dc, old);
        let _ = DeleteObject(pen);
    } else {
        fill(dc, r, 0x101010);
        frame(dc, r, 0x808080);
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            state.paint(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            if state.hover != (x, y) {
                state.hover = (x, y);
                let _ = InvalidateRect(hwnd, None, false);
            }
            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                ..Default::default()
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.hover = (-1, -1);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            if in_rect(close_rect(), x, y) {
                state.close_pressed = true;
                let _ = SetCapture(hwnd);
            } else {
                state.click(hwnd, x, y);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            if state.close_pressed {
                state.close_pressed = false;
                let _ = ReleaseCapture();
                if in_rect(close_rect(), x, y) {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_CANCELMODE | WM_CAPTURECHANGED => {
            state.close_pressed = false;
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN if !(wparam.0 as u16 == 115 && GetKeyState(18) < 0) => {
            let vk = wparam.0 as u16;
            let first = lparam.0 & (1 << 30) == 0;
            if state.key_down(hwnd, vk, first) {
                return LRESULT(0);
            }
            if vk == 27 {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CHAR | WM_SYSCHAR => LRESULT(0),
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            if !state.owner.is_invalid() {
                let _ = EnableWindow(state.owner, true);
                let _ = SetForegroundWindow(state.owner);
                let _ = InvalidateRect(state.owner, None, false);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            OPEN.store(0, Ordering::Relaxed);
            drop(Box::from_raw(ptr));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub unsafe fn open(owner: HWND, can_rig: bool) -> Result<()> {
    let existing = OPEN.load(Ordering::Relaxed);
    if existing != 0 {
        let hwnd = HWND(existing as _);
        if IsWindow(hwnd).as_bool() {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(hwnd);
            return Ok(());
        }
        OPEN.store(0, Ordering::Relaxed);
    }
    let instance: HINSTANCE = GetModuleHandleW(None)?.into();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(proc),
        hInstance: instance,
        lpszClassName: CLASS,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        style: CS_HREDRAW | CS_VREDRAW,
        ..Default::default()
    };
    let _ = RegisterClassExW(&wc);

    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as _,
        ..Default::default()
    };
    let (mut x, mut y) = (0, 0);
    if GetMonitorInfoW(
        MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
        &mut monitor,
    )
    .as_bool()
    {
        x = monitor.rcWork.left + ((monitor.rcWork.right - monitor.rcWork.left - W) / 2).max(0);
        y = monitor.rcWork.top + ((monitor.rcWork.bottom - monitor.rcWork.top - H) / 2).max(0);
    }

    let raw = Box::into_raw(Box::new(State::new(owner, can_rig)));
    let title = HSTRING::from(Lang::current().settings_title());
    let hwnd = match CreateWindowExW(
        WS_EX_TOOLWINDOW,
        CLASS,
        &title,
        WS_POPUP | WS_VISIBLE,
        x,
        y,
        W,
        H,
        owner,
        None,
        instance,
        Some(raw as *const core::ffi::c_void),
    ) {
        Ok(hwnd) => hwnd,
        Err(error) => {
            drop(Box::from_raw(raw));
            return Err(error);
        }
    };
    OPEN.store(hwnd.0 as isize, Ordering::Relaxed);
    let _ = EnableWindow(owner, false);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(hwnd);
    Ok(())
}

#[cfg(test)]
mod message_tests {
    #[test]
    fn settings_hotkey_rows_and_actions_fit() {
        use super::*;
        let first = key_rect(0);
        let last = key_rect(SPECS.len() - 1);
        assert!(first.top >= tab_rect(1).bottom);
        assert!(last.bottom <= reset_rect().top);
        assert!(reset_rect().bottom <= HINT_Y);
        assert!(HINT_Y + 24 <= H);
        assert!(lang_rect(2).right <= W);
        for i in 0..SPECS.len() {
            let row = key_rect(i);
            let y = (row.top + row.bottom) / 2;
            assert_eq!(
                SPECS
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| in_rect(key_rect(*j), row.left, y))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn settings_message_does_not_collide_with_api_or_library_wake() {
        assert_ne!(super::CHANGED, crate::api::WAKE);
        assert_ne!(super::CHANGED, crate::library::DONE);
        assert_ne!(super::RIG_REQUEST, crate::api::WAKE);
        assert_ne!(super::RIG_REQUEST, crate::library::DONE);
        assert_ne!(super::RIG_REQUEST, super::CHANGED);
    }
}
