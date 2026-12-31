use crate::{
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
const CLASS: PCWSTR = w!("StoneMeshViewerSettings");
const WM_MOUSELEAVE: u32 = 0x2a3;

const W: i32 = 420;
const H: i32 = 252;
const HEADER_H: i32 = 42;
const CLOSE_W: i32 = 42;
const PAD: i32 = 22;
const ROW_X: i32 = 14;
const ROW_W: i32 = W - 2 * ROW_X;
const ROW_Y: i32 = 52;
const ROW_H: i32 = 40;
const ROW_GAP: i32 = 6;
const BOX: i32 = 20;
const LANG_LABEL_Y: i32 = 150;
const LANG_Y: i32 = 176;
const LANG_H: i32 = 36;
const LANG_W: i32 = 120;
const LANG_GAP: i32 = 8;
const HINT_Y: i32 = 218;
const LANGS: [LangPref; 3] = [LangPref::System, LangPref::En, LangPref::Ru];

static OPEN: AtomicIsize = AtomicIsize::new(0);

struct State {
    owner: HWND,
    hover: (i32, i32),
    close_pressed: bool,
    font: HFONT,
}

impl State {
    unsafe fn new(owner: HWND) -> Self {
        Self {
            owner,
            hover: (-1, -1),
            close_pressed: false,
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

        for (i, (label, hint, checked)) in [
            (lang.polygon_edges(), "C", settings.edges),
            (lang.textures(), "V", settings.textures),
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
                rect(ROW_X + 12, row.top, box_x - 10 - (ROW_X + 12), ROW_H),
                label,
                false,
                true,
            );
            text(dc, rect(box_x - 30, row.top, 24, ROW_H), hint, true, false);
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
        text(
            dc,
            rect(PAD, HINT_Y, W - 2 * PAD, 24),
            lang.settings_saved(),
            false,
            false,
        );

        SelectObject(dc, old);
        let _ = EndPaint(hwnd, &paint);
    }

    unsafe fn click(&mut self, hwnd: HWND, x: i32, y: i32) {
        for i in 0..2 {
            if in_rect(row_rect(i), x, y) {
                settings::update(|s| {
                    if i == 0 {
                        s.edges = !s.edges;
                    } else {
                        s.textures = !s.textures;
                    }
                });
                notify(self.owner);
                let _ = InvalidateRect(hwnd, None, false);
                return;
            }
        }
        for (i, pref) in LANGS.into_iter().enumerate() {
            if in_rect(lang_rect(i), x, y) {
                if settings::get().language != pref {
                    settings::update(|s| s.language = pref);
                    let title = HSTRING::from(Lang::current().settings_title());
                    let _ = SetWindowTextW(hwnd, &title);
                    notify(self.owner);
                }
                let _ = InvalidateRect(hwnd, None, false);
                return;
            }
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.font);
        }
    }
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
        WM_KEYDOWN if wparam.0 as u16 == 27 => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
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

pub unsafe fn open(owner: HWND) -> Result<()> {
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

    let raw = Box::into_raw(Box::new(State::new(owner)));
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
    fn settings_message_does_not_collide_with_api_or_library_wake() {
        assert_ne!(super::CHANGED, crate::api::WAKE);
        assert_ne!(super::CHANGED, crate::library::DONE);
    }
}