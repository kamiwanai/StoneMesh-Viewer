//! Open the selected model in a locally installed Blender.
//!
//! The pure command builder, extension check and discovery candidates stay
//! free of Win32 imports so they can be tested without building the viewer.
//! Win32 registry lookup, process launch and the native tooltip live in the
//! `win32` module below.

use std::{
    cmp::Ordering,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

/// Fixed Blender Python importer. The model path is read from argv after `--`
/// and is never interpolated into this source text.
pub const IMPORT_EXPR: &str = r#"import bpy, os, sys
p = sys.argv[sys.argv.index("--") + 1]
e = os.path.splitext(p)[1].lower()
if e in (".glb", ".gltf"):
    bpy.ops.import_scene.gltf(filepath=p)
elif e == ".fbx":
    bpy.ops.import_scene.fbx(filepath=p)
elif e == ".obj":
    try:
        bpy.ops.wm.obj_import(filepath=p)
    except AttributeError:
        bpy.ops.import_scene.obj(filepath=p)
else:
    raise SystemExit("Unsupported model format")
"#;

pub const SUPPORTED_EXTENSIONS: [&str; 4] = ["glb", "gltf", "fbx", "obj"];
pub const LAUNCH_FLAGS: [&str; 3] = ["--factory-startup", "--disable-autoexec", "--python-expr"];
/// Native tooltip hover delay before the tooltip is shown.
pub const TOOLTIP_DELAY_MS: u32 = 700;
const MAX_STANDARD_DIRS: usize = 64;
const MAX_REGISTRY_BYTES: u32 = 65536;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlenderError {
    UnsupportedFormat,
    MissingModel,
    BlenderNotFound,
    LaunchFailed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

pub fn is_supported_model(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            SUPPORTED_EXTENSIONS.contains(&lower.as_str())
        })
}

/// Accept only an already-absolute path with a drive root, local to this
/// machine, ending in `blender.exe`. Relative, drive-relative, root-relative,
/// UNC and device paths are rejected without consulting or changing the CWD.
pub fn is_absolute_local_blender_path(path: &Path) -> bool {
    use std::{
        os::windows::ffi::OsStrExt,
        path::{Component, Prefix},
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.is_empty()
        || matches!(
            wide.last(),
            Some(&unit) if unit == '\\' as u16 || unit == '/' as u16
        )
    {
        return false;
    }
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return false;
    }
    if !matches!(components.next(), Some(Component::RootDir)) {
        return false;
    }
    let mut name = None;
    for component in components {
        match component {
            Component::Normal(part) => name = Some(part),
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return false;
            }
        }
    }
    name.is_some_and(|name| {
        name.to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case("blender.exe"))
    })
}

pub fn valid_blender(path: &Path) -> bool {
    is_absolute_local_blender_path(path) && path.is_file()
}

fn take_number(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> u64 {
    let mut value = 0u64;
    while let Some(unit) = chars.peek().copied() {
        if !unit.is_ascii_digit() {
            break;
        }
        chars.next();
        value = value
            .saturating_mul(10)
            .saturating_add((unit as u8 - b'0') as u64);
    }
    value
}

/// Natural version comparison for Blender directories, so `Blender 4.10`
/// sorts after `Blender 4.2`.
pub fn natural_version_cmp(left: &str, right: &str) -> Ordering {
    let mut left = left.chars().peekable();
    let mut right = right.chars().peekable();
    loop {
        match (left.peek().copied(), right.peek().copied()) {
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                let order = take_number(&mut left).cmp(&take_number(&mut right));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(a), Some(b)) => {
                let order = a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                left.next();
                right.next();
            }
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

pub fn sort_blender_dirs(dirs: &mut [PathBuf]) {
    dirs.sort_by(|left, right| {
        let left_name = left
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        let right_name = right
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        natural_version_cmp(&left_name, &right_name).then_with(|| left.cmp(right))
    });
}

/// Build an argument vector without any shell. The model path is the final,
/// separate argument after `--`; the importer expression is a constant.
pub fn build_launch(blender: &Path, model: &Path) -> Result<LaunchPlan, BlenderError> {
    if !is_supported_model(model) {
        return Err(BlenderError::UnsupportedFormat);
    }
    let mut args = Vec::with_capacity(LAUNCH_FLAGS.len() + 3);
    for flag in LAUNCH_FLAGS {
        args.push(OsString::from(flag));
    }
    args.push(OsString::from(IMPORT_EXPR));
    args.push(OsString::from("--"));
    args.push(model.as_os_str().to_owned());
    Ok(LaunchPlan {
        program: blender.to_path_buf(),
        args,
    })
}

/// Split a PATH-like value into `dir\blender.exe` candidates, trimming quotes
/// and whitespace without touching the file system.
pub fn path_candidates(path_var: Option<&OsStr>) -> Vec<PathBuf> {
    let Some(var) = path_var else {
        return Vec::new();
    };
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = var.encode_wide().collect();
    let is_trim = |unit: &u16| matches!(*unit as u32, 0x20 | 0x09 | 0x22);
    let mut out = Vec::new();
    for part in wide.split(|unit| *unit == b';' as u16) {
        let start = part
            .iter()
            .position(|unit| !is_trim(unit))
            .unwrap_or(part.len());
        let end = part
            .iter()
            .rposition(|unit| !is_trim(unit))
            .map_or(start, |index| index + 1);
        if start >= end {
            continue;
        }
        let dir = PathBuf::from(OsString::from_wide(&part[start..end]));
        let candidate = dir.join("blender.exe");
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// Standard per-user and per-machine Blender install roots, in lookup order.
pub fn standard_roots(
    program_files: Option<&Path>,
    program_files_x86: Option<&Path>,
    local_appdata: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push = |path: PathBuf| {
        if !path.as_os_str().is_empty() && !out.contains(&path) {
            out.push(path);
        }
    };
    if let Some(root) = program_files {
        push(root.join("Blender Foundation"));
    }
    if let Some(root) = program_files_x86 {
        push(root.join("Blender Foundation"));
    }
    if let Some(root) = local_appdata {
        push(root.join("Programs").join("Blender Foundation"));
    }
    out
}

// --- win32 ---
mod win32 {
    use super::{
        build_launch, is_supported_model, path_candidates, sort_blender_dirs, standard_roots,
        valid_blender, BlenderError, TOOLTIP_DELAY_MS,
    };
    use std::{
        ffi::OsString,
        mem::size_of,
        os::windows::ffi::OsStringExt,
        path::{Path, PathBuf},
    };
    use windows::{
        core::{w, PCWSTR, PWSTR},
        Win32::{
            Foundation::*,
            System::{
                LibraryLoader::GetModuleHandleW,
                Registry::{
                    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS,
                    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY,
                    RRF_SUBKEY_WOW6464KEY,
                },
            },
            UI::{
                Controls::{
                    InitCommonControls, TOOLTIPS_CLASSW, TOOLTIP_FLAGS, TTDT_INITIAL, TTM_ACTIVATE,
                    TTM_ADDTOOLW, TTM_DELTOOLW, TTM_POP, TTM_RELAYEVENT, TTM_SETDELAYTIME,
                    TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
                },
                WindowsAndMessaging::*,
            },
        },
    };

    const APP_PATH_SUBKEY: PCWSTR =
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\blender.exe");

    fn read_app_path(hkey: HKEY, view: REG_ROUTINE_FLAGS) -> Option<PathBuf> {
        unsafe {
            let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | view;
            let mut size = 0u32;
            let status = RegGetValueW(
                hkey,
                APP_PATH_SUBKEY,
                PCWSTR::null(),
                flags,
                None,
                None,
                Some(&mut size),
            );
            if status.0 != 0 || size < 2 || size > super::MAX_REGISTRY_BYTES {
                return None;
            }
            let mut buffer = vec![0u16; (size as usize + 1) / 2];
            let status = RegGetValueW(
                hkey,
                APP_PATH_SUBKEY,
                PCWSTR::null(),
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
                Some(&mut size),
            );
            if status.0 != 0 {
                return None;
            }
            let len = buffer
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(buffer.len());
            let value = OsString::from_wide(&buffer[..len]);
            let trimmed: String = value
                .to_string_lossy()
                .trim()
                .trim_matches('"')
                .trim()
                .to_owned();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        }
    }

    fn app_path_candidates() -> Vec<PathBuf> {
        let mut out = Vec::new();
        for hkey in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [RRF_SUBKEY_WOW6464KEY, RRF_SUBKEY_WOW6432KEY] {
                if let Some(path) = read_app_path(hkey, view) {
                    if !out.contains(&path) {
                        out.push(path);
                    }
                }
            }
        }
        out
    }

    fn standard_candidates() -> Vec<PathBuf> {
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
        let program_files_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
        let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let roots = standard_roots(
            program_files.as_deref(),
            program_files_x86.as_deref(),
            local_appdata.as_deref(),
        );
        let mut out = Vec::new();
        for root in roots {
            let direct = root.join("blender.exe");
            if valid_blender(&direct) {
                out.push(direct);
            }
            let Ok(entries) = std::fs::read_dir(&root) else {
                continue;
            };
            let mut dirs = Vec::new();
            for entry in entries.flatten().take(super::MAX_STANDARD_DIRS) {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                }
            }
            sort_blender_dirs(&mut dirs);
            dirs.reverse();
            for dir in dirs {
                let candidate = dir.join("blender.exe");
                if valid_blender(&candidate) {
                    out.push(candidate);
                }
            }
        }
        out
    }

    pub fn find_blender() -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH");
        for candidate in path_candidates(path_var.as_deref()) {
            if valid_blender(&candidate) {
                return Some(candidate);
            }
        }
        for candidate in app_path_candidates() {
            if valid_blender(&candidate) {
                return Some(candidate);
            }
        }
        for candidate in standard_candidates() {
            if valid_blender(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Resolve the executable locally, build the fixed importer command and
    /// spawn Blender without a shell. Never saves or modifies the model.
    pub fn open_model(model: &Path) -> Result<(), BlenderError> {
        if !is_supported_model(model) {
            return Err(BlenderError::UnsupportedFormat);
        }
        if !model.is_file() {
            return Err(BlenderError::MissingModel);
        }
        let model = std::path::absolute(model).unwrap_or_else(|_| model.to_path_buf());
        let blender = find_blender().ok_or(BlenderError::BlenderNotFound)?;
        if !valid_blender(&blender) {
            return Err(BlenderError::BlenderNotFound);
        }
        let plan = build_launch(&blender, &model)?;
        let mut command = std::process::Command::new(&plan.program);
        command.args(&plan.args);
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| BlenderError::LaunchFailed(error.to_string()))
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Native Win32 tooltip registered for the Blender button rectangle.
    /// The main loop handles mouse messages directly, so mouse input is
    /// forwarded explicitly with TTM_RELAYEVENT instead of TTF_SUBCLASS.
    pub struct Tooltip {
        hwnd: HWND,
        owner: HWND,
        rect: RECT,
        text: Vec<u16>,
        visible: bool,
    }

    impl Tooltip {
        pub unsafe fn new(owner: HWND, text: &str, rect: RECT) -> Option<Self> {
            InitCommonControls();
            let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                TOOLTIPS_CLASSW,
                PCWSTR::null(),
                WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                owner,
                None,
                instance,
                None,
            )
            .ok()?;
            let _ = SendMessageW(
                hwnd,
                TTM_SETDELAYTIME,
                WPARAM(TTDT_INITIAL as usize),
                LPARAM(TOOLTIP_DELAY_MS as isize),
            );
            let _ = SendMessageW(hwnd, TTM_ACTIVATE, WPARAM(1), LPARAM(0));
            Some(Self {
                hwnd,
                owner,
                rect,
                text: wide(text),
                visible: false,
            })
        }

        fn info(&mut self) -> TTTOOLINFOW {
            TTTOOLINFOW {
                cbSize: size_of::<TTTOOLINFOW>() as u32,
                uFlags: TOOLTIP_FLAGS(0),
                hwnd: self.owner,
                uId: 1,
                rect: self.rect,
                lpszText: PWSTR(self.text.as_mut_ptr()),
                ..Default::default()
            }
        }

        pub unsafe fn set_visible(&mut self, visible: bool) {
            if self.visible == visible {
                return;
            }
            if visible {
                let mut info = self.info();
                if SendMessageW(
                    self.hwnd,
                    TTM_ADDTOOLW,
                    WPARAM(0),
                    LPARAM(&mut info as *mut TTTOOLINFOW as isize),
                )
                .0 != 0
                {
                    self.visible = true;
                }
            } else {
                self.visible = false;
                let _ = SendMessageW(self.hwnd, TTM_POP, WPARAM(0), LPARAM(0));
                let mut info = self.info();
                let _ = SendMessageW(
                    self.hwnd,
                    TTM_DELTOOLW,
                    WPARAM(0),
                    LPARAM(&mut info as *mut TTTOOLINFOW as isize),
                );
            }
        }

        pub unsafe fn set_text(&mut self, text: &str) {
            let mut next = wide(text);
            if self.visible {
                let mut info = TTTOOLINFOW {
                    cbSize: size_of::<TTTOOLINFOW>() as u32,
                    uFlags: TOOLTIP_FLAGS(0),
                    hwnd: self.owner,
                    uId: 1,
                    rect: self.rect,
                    lpszText: PWSTR(next.as_mut_ptr()),
                    ..Default::default()
                };
                let _ = SendMessageW(
                    self.hwnd,
                    TTM_UPDATETIPTEXTW,
                    WPARAM(0),
                    LPARAM(&mut info as *mut TTTOOLINFOW as isize),
                );
            }
            self.text = next;
        }

        pub unsafe fn relay(&self, msg: &MSG) {
            if self.visible {
                let _ = SendMessageW(
                    self.hwnd,
                    TTM_RELAYEVENT,
                    WPARAM(0),
                    LPARAM(msg as *const MSG as isize),
                );
            }
        }

        pub unsafe fn pop(&self) {
            if self.visible {
                let _ = SendMessageW(self.hwnd, TTM_POP, WPARAM(0), LPARAM(0));
            }
        }
    }

    impl Drop for Tooltip {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

pub use win32::{open_model, Tooltip};

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn accepts_only_model_extensions_case_insensitively() {
        for name in ["a.glb", "a.GLB", "a.gltf", "a.Fbx", "a.OBJ"] {
            assert!(is_supported_model(Path::new(name)), "{name}");
        }
        for name in [
            "a.blend",
            "a.exe",
            "a.py",
            "a.glb.exe",
            "a.glb ",
            "a.obj.txt",
            "a",
            "",
        ] {
            assert!(!is_supported_model(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn command_keeps_exact_path_as_single_argument_after_double_dash() {
        let blender = Path::new(r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe");
        let model = Path::new("E:\\Модели и копии\\Кот & \"тест\"; $(calc) %TEMP% | ^ 猫.glb");
        let plan = build_launch(blender, model).unwrap();
        assert_eq!(plan.program, blender);
        assert_eq!(plan.args.len(), 6);
        assert_eq!(plan.args[0], "--factory-startup");
        assert_eq!(plan.args[1], "--disable-autoexec");
        assert_eq!(plan.args[2], "--python-expr");
        assert_eq!(plan.args[3], IMPORT_EXPR);
        assert_eq!(plan.args[4], "--");
        assert_eq!(plan.args[5], model.as_os_str());
        assert_eq!(plan.args.iter().filter(|arg| *arg == "--").count(), 1);
        assert_eq!(plan.args.last().unwrap(), model.as_os_str());
        assert!(!IMPORT_EXPR.contains("Кот"));
        assert!(!IMPORT_EXPR.contains("Модели"));
        assert!(IMPORT_EXPR.contains("sys.argv.index(\"--\") + 1"));
        assert!(IMPORT_EXPR.contains("import_scene.gltf"));
        assert!(IMPORT_EXPR.contains("import_scene.fbx"));
        assert!(IMPORT_EXPR.contains("wm.obj_import"));
        assert!(IMPORT_EXPR.contains("import_scene.obj"));

        let mut command = Command::new(&plan.program);
        command.args(&plan.args);
        let args: Vec<OsString> = command.get_args().map(|arg| arg.to_os_string()).collect();
        assert_eq!(command.get_program(), plan.program.as_os_str());
        assert_eq!(args, plan.args);
    }

    #[test]
    fn command_accepts_uppercase_extension_and_metacharacters_without_shell() {
        let plan = build_launch(
            Path::new(r"E:\Tools & Blender\blender.exe"),
            Path::new(r"E:\a b\модель (1) & ^ %PATH% !x!.GLB"),
        )
        .unwrap();
        assert_eq!(plan.program, Path::new(r"E:\Tools & Blender\blender.exe"));
        let last = plan.args.last().unwrap();
        assert_eq!(last, OsStr::new(r"E:\a b\модель (1) & ^ %PATH% !x!.GLB"));
    }

    #[test]
    fn unsupported_extensions_fail_before_command_construction() {
        for bad in ["x.blend", "x.py", "x.glb.exe", "x", "x.obj.bat"] {
            assert_eq!(
                build_launch(Path::new("blender.exe"), Path::new(bad)),
                Err(BlenderError::UnsupportedFormat),
                "{bad}"
            );
        }
    }

    #[test]
    fn path_candidates_trim_quotes_skip_empty_and_preserve_unicode() {
        let value = OsString::from(
            r#""C:\Program Files\Blender Foundation\Blender 4.2";; E:\Инструменты\Blender; "C:\Program Files\Blender Foundation\Blender 4.2";"#,
        );
        let candidates = path_candidates(Some(&value));
        assert_eq!(
            candidates,
            vec![
                PathBuf::from(r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe"),
                PathBuf::from(r"E:\Инструменты\Blender\blender.exe"),
            ]
        );
        assert!(path_candidates(None).is_empty());
        assert!(path_candidates(Some(OsStr::new(" ; ; "))).is_empty());
    }

    #[test]
    fn standard_roots_are_bounded_and_ordered() {
        let roots = standard_roots(
            Some(Path::new(r"C:\Program Files")),
            Some(Path::new(r"C:\Program Files (x86)")),
            Some(Path::new(r"C:\Users\me\AppData\Local")),
        );
        assert_eq!(
            roots,
            vec![
                PathBuf::from(r"C:\Program Files\Blender Foundation"),
                PathBuf::from(r"C:\Program Files (x86)\Blender Foundation"),
                PathBuf::from(r"C:\Users\me\AppData\Local\Programs\Blender Foundation"),
            ]
        );
        assert!(standard_roots(None, None, None).is_empty());
        let same = standard_roots(
            Some(Path::new(r"C:\Program Files")),
            Some(Path::new(r"C:\Program Files")),
            None,
        );
        assert_eq!(
            same,
            vec![PathBuf::from(r"C:\Program Files\Blender Foundation")]
        );
    }

    #[test]
    fn blender_guard_accepts_only_absolute_local_drive_paths() {
        for good in [
            r"C:\Tools\Blender\blender.exe",
            r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe",
            r"C:/Tools/Blender/blender.exe",
            r"C:\Инструменты\Blender\BLENDER.EXE",
            r"e:\Blender\blender.exe",
            r"\\?\C:\Tools\Blender\blender.exe",
        ] {
            assert!(is_absolute_local_blender_path(Path::new(good)), "{good}");
        }
        for bad in [
            "",
            "blender.exe",
            r".\blender.exe",
            r"..\tools\blender.exe",
            r"tools\blender.exe",
            r"C:blender.exe",
            r"C:Tools\blender.exe",
            r"\Tools\blender.exe",
            r"/Tools/blender.exe",
            r"\\server\share\Blender\blender.exe",
            r"//server/share/Blender/blender.exe",
            r"\\?\UNC\server\share\Blender\blender.exe",
            r"\\.\C:\Tools\blender.exe",
            r"C:\Tools\blender.exe\",
            r"C:\Tools\blender.exe/",
            r"C:\Tools\blender.exe:stream",
            r"C:\Tools\notblender.exe",
            r"C:\Tools\blender.exe\extra",
            r"C:\Tools\..\blender.exe",
            r#""C:\Tools\Blender\blender.exe""#,
        ] {
            assert!(!is_absolute_local_blender_path(Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn path_candidates_validate_quoted_relative_and_absolute_entries() {
        let value = OsString::from(
            r#""E:\Инструменты\Blender"; ".\relative"; "C:drive-relative"; "..\up"; C:\Mixed/Separators"#,
        );
        let candidates = path_candidates(Some(&value));
        assert_eq!(candidates.len(), 5);
        assert!(is_absolute_local_blender_path(&candidates[0]));
        assert!(!is_absolute_local_blender_path(&candidates[1]));
        assert!(!is_absolute_local_blender_path(&candidates[2]));
        assert!(!is_absolute_local_blender_path(&candidates[3]));
        assert!(is_absolute_local_blender_path(&candidates[4]));
    }

    #[test]
    fn valid_blender_requires_absolute_existing_local_executable() {
        let dir = std::env::temp_dir().join(format!("sm14-blender-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("blender.exe");
        std::fs::write(&exe, b"").unwrap();
        assert!(valid_blender(&exe));
        let other = dir.join("other.exe");
        std::fs::write(&other, b"").unwrap();
        assert!(!valid_blender(&other));
        assert!(!valid_blender(Path::new(r".\blender.exe")));
        assert!(!valid_blender(Path::new(r"..\tools\blender.exe")));
        assert!(!valid_blender(Path::new(r"\Tools\blender.exe")));
        assert!(!valid_blender(Path::new(r"\\server\share\blender.exe")));
        let missing = dir.join("missing").join("blender.exe");
        assert!(!valid_blender(&missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blender_directories_sort_naturally_by_version() {
        let mut dirs = vec![
            PathBuf::from(r"C:\Program Files\Blender Foundation\Blender 4.2"),
            PathBuf::from(r"C:\Program Files\Blender Foundation\Blender 4.10"),
            PathBuf::from(r"C:\Program Files\Blender Foundation\Blender 3.6"),
            PathBuf::from(r"C:\Program Files\Blender Foundation\Blender 4.0"),
        ];
        sort_blender_dirs(&mut dirs);
        let names: Vec<_> = dirs
            .iter()
            .map(|dir| dir.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["Blender 3.6", "Blender 4.0", "Blender 4.2", "Blender 4.10"]
        );
        assert_eq!(
            natural_version_cmp("Blender 4.10", "Blender 4.2"),
            Ordering::Greater
        );
    }
}
