use crate::{
    i18n::{tr, tr_owned},
    shell,
};
use std::{
    ffi::{c_void, OsStr, OsString},
    mem::size_of,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::Gdi::{
            GetMonitorInfoW, GetSysColorBrush, MonitorFromWindow, COLOR_BTNFACE, HFONT,
            MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

const CLASS: PCWSTR = w!("StoneMeshRenameDialog");
const CLIENT_W: i32 = 380;
const CLIENT_H: i32 = 152;
const ID_OK: usize = 1;
const ID_CANCEL: usize = 2;
const ID_EDIT: usize = 100;
const ID_SHOW_EXTENSION: usize = 101;
// EM_SETSEL from the edit control and static styles; Win32_UI_Controls /
// Win32_System_SystemServices are not enabled.
const EM_SETSEL: u32 = 0x00B1;
const SS_NOPREFIX: u32 = 0x0080;
const SS_PATHELLIPSIS: u32 = 0x8000;

#[derive(Default)]
pub struct RenameOutcome {
    pub path: Option<PathBuf>,
    pub quit: bool,
}

struct State {
    owner: HWND,
    path: PathBuf,
    title: String,
    original_name: OsString,
    original_ext: Option<OsString>,
    show_extension: bool,
    edit: HWND,
    checkbox: HWND,
    result: Option<PathBuf>,
    font: HFONT,
}

fn wide_str(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

impl State {
    fn owner_alive(&self) -> bool {
        !self.owner.is_invalid() && unsafe { IsWindow(self.owner).as_bool() }
    }

    unsafe fn edit_text(&self) -> OsString {
        let len = GetWindowTextLengthW(self.edit).max(0) as usize;
        let mut buffer = vec![0u16; len + 1];
        let got = GetWindowTextW(self.edit, &mut buffer).max(0) as usize;
        buffer.truncate(got.min(len));
        OsString::from_wide(&buffer)
    }

    unsafe fn set_edit(&self, text: &OsStr, select_end: usize) {
        let wide = wide_str(text);
        let _ = SetWindowTextW(self.edit, PCWSTR(wide.as_ptr()));
        SendMessageW(self.edit, EM_SETSEL, WPARAM(0), LPARAM(select_end as isize));
    }

    unsafe fn focus_edit_select_all(&self) {
        let _ = SetFocus(self.edit);
        SendMessageW(self.edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
    }

    unsafe fn toggle_extension(&mut self, checked: bool) {
        if checked == self.show_extension {
            return;
        }
        let current = self.edit_text();
        if checked {
            let stem_units = current.encode_wide().count();
            let mut full = current;
            if let Some(extension) = &self.original_ext {
                full.push(".");
                full.push(extension.as_os_str());
            }
            self.show_extension = true;
            self.set_edit(&full, stem_units);
        } else {
            let stem = shell::split_file_name(Path::new(&current)).0;
            let units = stem.encode_wide().count();
            self.show_extension = false;
            self.set_edit(&stem, units);
        }
    }

    unsafe fn commit(&mut self, hwnd: HWND) {
        if !self.owner_alive() {
            let _ = DestroyWindow(hwnd);
            return;
        }
        let text = self.edit_text();
        let title = HSTRING::from(self.title.as_str());
        let outcome = if self.show_extension {
            match shell::validate_rename_full(&text) {
                Ok((_, extension)) => {
                    if self.original_ext.as_deref() != Some(extension.as_os_str()) {
                        let suffix = format!(".{}", extension.to_string_lossy());
                        let question = HSTRING::from(tr_owned(
                            format!("Change the file extension to {suffix}?"),
                            format!("Изменить расширение файла на {suffix}?"),
                        ));
                        if MessageBoxW(
                            hwnd,
                            &question,
                            &title,
                            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                        ) != IDYES
                        {
                            if IsWindow(hwnd).as_bool() && self.owner_alive() {
                                self.focus_edit_select_all();
                            }
                            return;
                        }
                    }
                    if !self.owner_alive() {
                        let _ = DestroyWindow(hwnd);
                        return;
                    }
                    shell::rename_full(&self.path, &text)
                }
                Err(problem) => Err(problem.message().to_string()),
            }
        } else {
            shell::rename(&self.path, &text)
        };
        match outcome {
            Ok(new_path) => {
                self.result = Some(new_path);
                let _ = DestroyWindow(hwnd);
            }
            Err(error) => {
                if !self.owner_alive() || !IsWindow(hwnd).as_bool() {
                    let _ = DestroyWindow(hwnd);
                    return;
                }
                let message = HSTRING::from(error);
                MessageBoxW(hwnd, &message, &title, MB_OK | MB_ICONERROR);
                if self.owner_alive() && IsWindow(hwnd).as_bool() {
                    self.focus_edit_select_all();
                }
            }
        }
    }
}

unsafe fn create_child(
    parent: HWND,
    instance: HINSTANCE,
    class: PCWSTR,
    text: &OsStr,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    id: usize,
    font: HFONT,
) -> Option<HWND> {
    let wide = wide_str(text);
    let hwnd = CreateWindowExW(
        ex_style,
        class,
        PCWSTR(wide.as_ptr()),
        WS_CHILD | WS_VISIBLE | style,
        x,
        y,
        width,
        height,
        parent,
        HMENU(id as isize as *mut c_void),
        instance,
        None,
    )
    .ok()?;
    SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    Some(hwnd)
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if msg == WM_NCDESTROY {
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if ptr == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ptr as *mut State);
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if code == BN_CLICKED {
                match id {
                    ID_OK => state.commit(hwnd),
                    ID_CANCEL => {
                        let _ = DestroyWindow(hwnd);
                    }
                    ID_SHOW_EXTENSION => {
                        let checked =
                            SendMessageW(state.checkbox, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0;
                        state.toggle_extension(checked);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            if !state.owner.is_invalid() && IsWindow(state.owner).as_bool() {
                let _ = EnableWindow(state.owner, true);
                let _ = SetForegroundWindow(state.owner);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub unsafe fn open(owner: HWND, path: &Path, font: HFONT) -> RenameOutcome {
    let instance: HINSTANCE = match GetModuleHandleW(None) {
        Ok(module) => module.into(),
        Err(_) => return RenameOutcome::default(),
    };
    let cursor = match LoadCursorW(None, IDC_ARROW) {
        Ok(cursor) => cursor,
        Err(_) => return RenameOutcome::default(),
    };
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(dialog_proc),
        hInstance: instance,
        lpszClassName: CLASS,
        hCursor: cursor,
        hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
        style: CS_HREDRAW | CS_VREDRAW,
        ..Default::default()
    };
    let _ = RegisterClassExW(&wc);

    let Some(original_name) = path.file_name() else {
        return RenameOutcome::default();
    };
    let original_name = original_name.to_os_string();
    let (stem, original_ext) = shell::split_file_name(path);
    let mut state = Box::new(State {
        owner,
        path: path.to_path_buf(),
        title: tr("Rename", "Переименование").to_string(),
        original_name,
        original_ext,
        show_extension: false,
        edit: HWND::default(),
        checkbox: HWND::default(),
        result: None,
        font,
    });
    let raw = &mut *state as *mut State;

    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
    let ex_style = WS_EX_DLGMODALFRAME | WS_EX_TOOLWINDOW | WS_EX_CONTROLPARENT;
    let mut bounds = RECT {
        left: 0,
        top: 0,
        right: CLIENT_W,
        bottom: CLIENT_H,
    };
    let _ = AdjustWindowRectEx(&mut bounds, style, false, ex_style);
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let mut owner_rect = RECT::default();
    let _ = GetWindowRect(owner, &mut owner_rect);
    let mut x = owner_rect.left + (owner_rect.right - owner_rect.left - width) / 2;
    let mut y = owner_rect.top + (owner_rect.bottom - owner_rect.top - height) / 2;
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as _,
        ..Default::default()
    };
    if GetMonitorInfoW(
        MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
        &mut monitor,
    )
    .as_bool()
    {
        x = x.clamp(
            monitor.rcWork.left,
            (monitor.rcWork.right - width).max(monitor.rcWork.left),
        );
        y = y.clamp(
            monitor.rcWork.top,
            (monitor.rcWork.bottom - height).max(monitor.rcWork.top),
        );
    }

    let title = HSTRING::from(tr("Rename", "Переименование"));
    let dialog = match CreateWindowExW(
        ex_style,
        CLASS,
        &title,
        style,
        x,
        y,
        width,
        height,
        owner,
        None,
        instance,
        Some(raw as *const c_void),
    ) {
        Ok(dialog) => dialog,
        Err(_) => return RenameOutcome::default(),
    };
    let edit = {
        let state = &mut *raw;
        let original = state.original_name.clone();
        if create_child(
            dialog,
            instance,
            w!("STATIC"),
            original.as_os_str(),
            WINDOW_STYLE(SS_NOPREFIX | SS_PATHELLIPSIS),
            WINDOW_EX_STYLE(0),
            16,
            12,
            348,
            20,
            0,
            font,
        )
        .is_none()
        {
            let _ = DestroyWindow(dialog);
            return RenameOutcome::default();
        }
        let Some(edit) = create_child(
            dialog,
            instance,
            w!("EDIT"),
            stem.as_os_str(),
            WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            WS_EX_CLIENTEDGE,
            16,
            38,
            348,
            24,
            ID_EDIT,
            font,
        ) else {
            let _ = DestroyWindow(dialog);
            return RenameOutcome::default();
        };
        state.edit = edit;
        let Some(checkbox) = create_child(
            dialog,
            instance,
            w!("BUTTON"),
            OsStr::new(tr("Show extension", "Показать расширение")),
            WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            WINDOW_EX_STYLE(0),
            16,
            72,
            300,
            22,
            ID_SHOW_EXTENSION,
            font,
        ) else {
            let _ = DestroyWindow(dialog);
            return RenameOutcome::default();
        };
        state.checkbox = checkbox;
        let ok = OsStr::new(tr("OK", "ОК"));
        let cancel = OsStr::new(tr("Cancel", "Отмена"));
        for (text, style, px, id) in [
            (ok, BS_DEFPUSHBUTTON, 166, ID_OK),
            (cancel, BS_PUSHBUTTON, 268, ID_CANCEL),
        ] {
            if create_child(
                dialog,
                instance,
                w!("BUTTON"),
                text,
                WS_TABSTOP | WINDOW_STYLE(style as u32),
                WINDOW_EX_STYLE(0),
                px,
                108,
                96,
                28,
                id,
                font,
            )
            .is_none()
            {
                let _ = DestroyWindow(dialog);
                return RenameOutcome::default();
            }
        }
        edit
    };
    SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
    let _ = EnableWindow(owner, false);
    let _ = ShowWindow(dialog, SW_SHOW);
    let _ = SetForegroundWindow(dialog);
    let _ = SetFocus(edit);

    let mut quit = false;
    let mut message = MSG::default();
    loop {
        if !IsWindow(dialog).as_bool() {
            break;
        }
        if !owner.is_invalid() && !IsWindow(owner).as_bool() {
            let _ = DestroyWindow(dialog);
            break;
        }
        let got = GetMessageW(&mut message, None, 0, 0);
        if got.0 <= 0 {
            if IsWindow(dialog).as_bool() {
                let _ = DestroyWindow(dialog);
            }
            if got.0 == 0 {
                quit = true;
                PostQuitMessage(message.wParam.0 as i32);
            }
            break;
        }
        if message.hwnd == owner
            && (message.message == WM_CLOSE
                || (message.message == WM_SYSCOMMAND
                    && (message.wParam.0 & 0xFFF0) == SC_CLOSE as usize))
        {
            continue;
        }
        if message.message == WM_KEYDOWN
            && (message.hwnd == dialog || IsChild(dialog, message.hwnd).as_bool())
        {
            let key = message.wParam.0 as u16;
            if key == 27 {
                let _ = SendMessageW(dialog, WM_COMMAND, WPARAM(ID_CANCEL), LPARAM(0));
                continue;
            }
            if key == 13 && message.lParam.0 & (1 << 30) == 0 {
                let _ = SendMessageW(dialog, WM_COMMAND, WPARAM(ID_OK), LPARAM(0));
                continue;
            }
        }
        if !IsDialogMessageW(dialog, &message).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    if !quit && !owner.is_invalid() && IsWindow(owner).as_bool() {
        let _ = EnableWindow(owner, true);
        let _ = SetForegroundWindow(owner);
        let _ = SetFocus(owner);
    }
    let path = state.result.take();
    RenameOutcome { path, quit }
}
