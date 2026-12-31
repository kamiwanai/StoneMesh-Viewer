use crate::i18n::{tr, tr_owned};
use std::{
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use windows::{
    core::*,
    Win32::{
        Foundation::{GlobalFree, BOOL, HANDLE, HGLOBAL, HWND},
        Storage::FileSystem::{CopyFileW, MoveFileExW, MOVEFILE_COPY_ALLOWED, MOVE_FILE_FLAGS},
        System::{
            Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
                GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            Memory::{
                GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
            },
        },
        UI::Shell::{
            DragQueryFileW, FileOperation, IFileOperation, IFileOperationProgressSink,
            IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName,
            SHObjectProperties, CFSTR_PREFERREDDROPEFFECT, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO,
            FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, HDROP, SHOP_FILEPATH, SIGDN_FILESYSPATH,
        },
    },
};

const MAX_COMPONENT_UNITS: usize = 255;
const RESERVED_BASE_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
// Standard CF_HDROP clipboard format and shell drop-effect values.
const CF_HDROP_FORMAT: u32 = 15;
const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
// DROPFILES: pFiles, POINT, fNC and fWide before the UTF-16 path list.
const DROPFILES_SIZE: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameProblem {
    Empty,
    InvalidCharacters,
    ReservedName,
    TrailingDotOrSpace,
    TooLong,
    MissingExtension,
    UnsupportedExtension,
}

impl RenameProblem {
    pub fn message(self) -> &'static str {
        match self {
            Self::Empty => tr(
                "The file name cannot be empty",
                "Имя файла не может быть пустым",
            ),
            Self::InvalidCharacters => tr(
                "The file name contains characters that Windows does not allow",
                "Имя содержит символы, недопустимые в Windows",
            ),
            Self::ReservedName => tr(
                "This name is reserved by Windows",
                "Это имя зарезервировано Windows",
            ),
            Self::TrailingDotOrSpace => tr(
                "The file name cannot end with a dot or a space",
                "Имя файла не может заканчиваться точкой или пробелом",
            ),
            Self::TooLong => tr("The file name is too long", "Слишком длинное имя файла"),
            Self::MissingExtension => tr(
                "Specify a supported file extension",
                "Укажите поддерживаемое расширение файла",
            ),
            Self::UnsupportedExtension => tr(
                "Supported extensions: OBJ, FBX, GLB, glTF",
                "Поддерживаются расширения: OBJ, FBX, GLB, glTF",
            ),
        }
    }
}

/// Validate an Explorer-style stem; the original extension is appended later.
pub fn validate_stem(stem: &str) -> std::result::Result<(), RenameProblem> {
    if stem.is_empty() {
        return Err(RenameProblem::Empty);
    }
    if stem == "." || stem == ".." || stem.ends_with('.') || stem.ends_with(' ') {
        return Err(RenameProblem::TrailingDotOrSpace);
    }
    if stem.chars().any(|c| {
        (c as u32) < 32 || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    }) {
        return Err(RenameProblem::InvalidCharacters);
    }
    let base = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let upper = base.to_ascii_uppercase();
    let digit = |suffix: &str| {
        let mut chars = suffix.chars();
        matches!(
            chars.next(),
            Some('1'..='9' | '\u{00b9}' | '\u{00b2}' | '\u{00b3}')
        ) && chars.next().is_none()
    };
    if RESERVED_BASE_NAMES.contains(&upper.as_str())
        || upper.strip_prefix("COM").is_some_and(digit)
        || upper.strip_prefix("LPT").is_some_and(digit)
    {
        return Err(RenameProblem::ReservedName);
    }
    Ok(())
}

/// Split a file name like Explorer: the last dot starts the preserved extension,
/// including leading-dot model names such as `.obj`.
pub fn split_file_name(path: &Path) -> (OsString, Option<OsString>) {
    let Some(name) = path.file_name() else {
        return (OsString::new(), None);
    };
    let units: Vec<u16> = name.encode_wide().collect();
    match units.iter().rposition(|&unit| unit == b'.' as u16) {
        Some(dot) if dot + 1 < units.len() => (
            OsString::from_wide(&units[..dot]),
            Some(OsString::from_wide(&units[dot + 1..])),
        ),
        _ => (name.to_os_string(), None),
    }
}

fn destination_with_extension(
    path: &Path,
    stem: &str,
    extension: Option<&OsStr>,
) -> std::result::Result<PathBuf, RenameProblem> {
    validate_stem(stem)?;
    let units =
        stem.encode_utf16().count() + extension.map_or(0, |ext| 1 + ext.encode_wide().count());
    if units > MAX_COMPONENT_UNITS {
        return Err(RenameProblem::TooLong);
    }
    let parent = path.parent().ok_or(RenameProblem::InvalidCharacters)?;
    let mut name = OsString::from(stem);
    if let Some(extension) = extension {
        name.push(".");
        name.push(extension);
    }
    Ok(parent.join(name))
}

pub fn supported_extension(extension: &str) -> bool {
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "obj" | "fbx" | "glb" | "gltf"
    )
}

/// Validate an editable full filename including a supported extension.
pub fn validate_rename_full(full_name: &OsStr) -> std::result::Result<(OsString, OsString), RenameProblem> {
    let name = full_name.to_str().ok_or(RenameProblem::InvalidCharacters)?;
    validate_stem(name)?;
    let (stem, extension) = split_file_name(Path::new(name));
    if stem.is_empty() {
        return Err(RenameProblem::Empty);
    }
    let stem_text = stem.to_str().ok_or(RenameProblem::InvalidCharacters)?;
    validate_stem(stem_text)?;
    let extension = extension.ok_or(RenameProblem::MissingExtension)?;
    let ext = extension.to_str().ok_or(RenameProblem::InvalidCharacters)?;
    if !supported_extension(ext) {
        return Err(RenameProblem::UnsupportedExtension);
    }
    let width = stem.encode_wide().count() + 1 + extension.encode_wide().count();
    if width > MAX_COMPONENT_UNITS {
        return Err(RenameProblem::TooLong);
    }
    Ok((stem, extension))
}

pub fn rename_destination(path: &Path, stem: &OsStr) -> std::result::Result<PathBuf, RenameProblem> {
    let stem = stem.to_str().ok_or(RenameProblem::InvalidCharacters)?;
    let (_, extension) = split_file_name(path);
    destination_with_extension(path, stem, extension.as_deref())
}

pub fn rename_full_destination(path: &Path, full_name: &OsStr) -> std::result::Result<PathBuf, RenameProblem> {
    let (stem, extension) = validate_rename_full(full_name)?;
    let stem = stem.to_str().ok_or(RenameProblem::InvalidCharacters)?;
    destination_with_extension(path, stem, Some(extension.as_os_str()))
}

fn same_path_case_insensitive(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

fn localized_error(en: &str, ru: &str, error: impl std::fmt::Display) -> String {
    tr_owned(format!("{en}: {error}"), format!("{ru}: {error}"))
}

fn commit_rename(absolute: &Path, destination: PathBuf) -> std::result::Result<PathBuf, String> {
    if destination == absolute {
        return Ok(destination);
    }
    if destination.exists() && !same_path_case_insensitive(absolute, &destination) {
        return Err(tr(
            "A file with this name already exists in the folder",
            "Файл с таким именем уже есть в папке",
        )
        .into());
    }
    let source_wide = wide(absolute)?;
    let destination_wide = wide(&destination)?;
    if let Err(error) = unsafe {
        MoveFileExW(
            PCWSTR(source_wide.as_ptr()),
            PCWSTR(destination_wide.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    } {
        return Err(localized_error(
            "Could not rename the file",
            "Не удалось переименовать файл",
            error,
        ));
    }
    if !destination.exists() {
        return Err(tr("Could not rename the file", "Не удалось переименовать файл").into());
    }
    Ok(destination)
}

/// Rename only the model file in place, preserving its extension. Never overwrites.
pub fn rename(path: &Path, stem: &OsStr) -> std::result::Result<PathBuf, String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let destination =
        rename_destination(&absolute, stem).map_err(|problem| problem.message().to_string())?;
    commit_rename(&absolute, destination)
}

/// Rename with an explicit validated full name; extension changes need UI confirmation.
pub fn rename_full(path: &Path, full_name: &OsStr) -> std::result::Result<PathBuf, String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let destination = rename_full_destination(&absolute, full_name)
        .map_err(|problem| problem.message().to_string())?;
    commit_rename(&absolute, destination)
}

fn clipboard_hdrop(paths: &[PathBuf]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&(DROPFILES_SIZE as u32).to_le_bytes());
    data.extend_from_slice(&[0u8; 12]);
    data.extend_from_slice(&1i32.to_le_bytes());
    for path in paths {
        for unit in path.as_os_str().encode_wide() {
            data.extend_from_slice(&unit.to_le_bytes());
        }
        data.extend_from_slice(&0u16.to_le_bytes());
    }
    data.extend_from_slice(&0u16.to_le_bytes());
    data
}

unsafe fn clipboard_global(bytes: &[u8]) -> std::result::Result<HGLOBAL, String> {
    let hglobal = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()).map_err(|error| {
        localized_error(
            "Could not allocate clipboard memory",
            "Не удалось выделить память буфера обмена",
            error,
        )
    })?;
    let ptr = GlobalLock(hglobal);
    if ptr.is_null() {
        let _ = GlobalFree(hglobal);
        return Err(tr(
            "Could not lock clipboard memory",
            "Не удалось заблокировать память буфера обмена",
        )
        .into());
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
    let _ = GlobalUnlock(hglobal);
    Ok(hglobal)
}

/// Put one file on the Windows clipboard as CF_HDROP; cut only sets the move effect.
pub unsafe fn copy_to_clipboard(
    owner: HWND,
    path: &Path,
    cut: bool,
) -> std::result::Result<(), String> {
    let absolute = std::path::absolute(path).map_err(|error| error.to_string())?;
    let payload = clipboard_hdrop(&[absolute]);
    let effect_format = RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT);
    if effect_format == 0 {
        return Err(tr(
            "Could not register the clipboard file format",
            "Не удалось зарегистрировать формат буфера обмена",
        )
        .into());
    }
    let effect: u32 = if cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };
    let hdrop = clipboard_global(&payload)?;
    let heffect = match clipboard_global(&effect.to_le_bytes()) {
        Ok(handle) => handle,
        Err(error) => {
            let _ = GlobalFree(hdrop);
            return Err(error);
        }
    };
    if let Err(error) = OpenClipboard(owner) {
        let _ = GlobalFree(hdrop);
        let _ = GlobalFree(heffect);
        return Err(localized_error(
            "Could not open the clipboard",
            "Не удалось открыть буфер обмена",
            error,
        ));
    }
    // Win32 cannot atomically replace two clipboard formats: once EmptyClipboard succeeds,
    // a later SetClipboardData failure cannot restore the previous clipboard contents.
    if let Err(error) = EmptyClipboard() {
        let _ = GlobalFree(hdrop);
        let _ = GlobalFree(heffect);
        let _ = CloseClipboard();
        return Err(localized_error(
            "Could not clear the clipboard",
            "Не удалось очистить буфер обмена",
            error,
        ));
    }
    if let Err(error) = SetClipboardData(CF_HDROP_FORMAT, HANDLE(hdrop.0)) {
        let _ = GlobalFree(hdrop);
        let _ = GlobalFree(heffect);
        let _ = CloseClipboard();
        return Err(localized_error(
            "Could not set clipboard data",
            "Не удалось записать данные в буфер обмена",
            error,
        ));
    }
    if let Err(error) = SetClipboardData(effect_format, HANDLE(heffect.0)) {
        let _ = GlobalFree(heffect);
        let _ = EmptyClipboard();
        let _ = CloseClipboard();
        return Err(localized_error(
            "Could not set clipboard data",
            "Не удалось записать данные в буфер обмена",
            error,
        ));
    }
    let _ = CloseClipboard();
    Ok(())
}

pub struct ClipboardSnapshot {
    paths: Vec<PathBuf>,
    cut: bool,
    sequence: u32,
}

pub struct PasteWork {
    items: Vec<(PathBuf, PathBuf)>,
    cut: bool,
}

#[derive(Debug)]
pub struct PasteOutcome {
    pub done: usize,
    pub error: Option<String>,
}

/// Read CF_HDROP and the preferred drop effect while the clipboard is open.
unsafe fn read_open_clipboard() -> std::result::Result<Option<(Vec<PathBuf>, bool)>, String> {
    let handle = match GetClipboardData(CF_HDROP_FORMAT) {
        Ok(handle) => handle,
        Err(_) => return Ok(None),
    };
    let hdrop = HDROP(handle.0);
    let count = DragQueryFileW(hdrop, u32::MAX, None);
    if count == 0 {
        return Ok(None);
    }
    let mut paths = Vec::with_capacity(count as usize);
    for index in 0..count {
        let length = DragQueryFileW(hdrop, index, None) as usize;
        if length == 0 {
            continue;
        }
        let mut buffer = vec![0u16; length + 1];
        let copied = DragQueryFileW(hdrop, index, Some(buffer.as_mut_slice())) as usize;
        if copied == 0 {
            continue;
        }
        buffer.truncate(copied);
        paths.push(PathBuf::from(OsString::from_wide(&buffer)));
    }
    if paths.is_empty() {
        return Ok(None);
    }
    let mut cut = false;
    let effect_format = RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT);
    if effect_format != 0 {
        if let Ok(effect_handle) = GetClipboardData(effect_format) {
            let hglobal = HGLOBAL(effect_handle.0);
            if GlobalSize(hglobal) >= std::mem::size_of::<u32>() {
                let ptr = GlobalLock(hglobal);
                if !ptr.is_null() {
                    let effect = std::ptr::read_unaligned(ptr.cast::<u32>() as *const u32);
                    let _ = GlobalUnlock(hglobal);
                    cut = effect & DROPEFFECT_MOVE != 0;
                }
            }
        }
    }
    Ok(Some((paths, cut)))
}

unsafe fn read_clipboard_files(
    owner: HWND,
) -> std::result::Result<Option<(Vec<PathBuf>, bool, u32)>, String> {
    if IsClipboardFormatAvailable(CF_HDROP_FORMAT).is_err() {
        return Ok(None);
    }
    if let Err(error) = OpenClipboard(owner) {
        return Err(localized_error(
            "Could not open the clipboard",
            "Не удалось открыть буфер обмена",
            error,
        ));
    }
    let result = (|| -> std::result::Result<Option<(Vec<PathBuf>, bool, u32)>, String> {
        let sequence = GetClipboardSequenceNumber();
        let Some((paths, cut)) = read_open_clipboard()? else {
            return Ok(None);
        };
        Ok(Some((paths, cut, sequence)))
    })();
    let _ = CloseClipboard();
    result
}

/// Clear our own cut clipboard after a complete move only if it still holds the
/// same paths with MOVE and the clipboard sequence/owner did not change.
pub unsafe fn clear_cut_clipboard(owner: HWND, snapshot: ClipboardSnapshot) {
    if !snapshot.cut || GetClipboardSequenceNumber() != snapshot.sequence {
        return;
    }
    if GetClipboardOwner().ok() != Some(owner) {
        return;
    }
    if OpenClipboard(owner).is_err() {
        return;
    }
    let mut clear = false;
    if GetClipboardSequenceNumber() == snapshot.sequence {
        if let Ok(Some((paths, cut))) = read_open_clipboard() {
            clear = cut && paths == snapshot.paths;
        }
    }
    if clear {
        let _ = EmptyClipboard();
    }
    let _ = CloseClipboard();
}

fn file_error(
    action_en: &str,
    action_ru: &str,
    name: &str,
    error: impl std::fmt::Display,
) -> String {
    tr_owned(
        format!("{action_en} \"{name}\": {error}"),
        format!("{action_ru} «{name}»: {error}"),
    )
}

/// Validate and build a paste plan on the UI thread; file work runs off-thread.
/// Preflights every destination and never overwrites or deletes a user file.
pub unsafe fn prepare_paste(
    owner: HWND,
    destination: &Path,
) -> std::result::Result<Option<(PasteWork, ClipboardSnapshot)>, String> {
    let Some((sources, cut, sequence)) = read_clipboard_files(owner)? else {
        return Ok(None);
    };
    if !destination.is_dir() {
        return Err(tr(
            "The current folder is unavailable",
            "Текущая папка недоступна",
        )
        .into());
    }
    let destination = std::path::absolute(destination).map_err(|error| error.to_string())?;
    let snapshot_paths = sources.clone();
    let mut plan: Vec<(PathBuf, PathBuf)> = Vec::new();
    for source in sources {
        let source = std::path::absolute(&source).unwrap_or(source);
        let name = source
            .file_name()
            .ok_or_else(|| tr("Invalid file path", "Некорректный путь к файлу").to_string())?
            .to_string_lossy()
            .into_owned();
        let metadata = std::fs::metadata(&source)
            .map_err(|error| file_error("Could not paste", "Не удалось вставить", &name, error))?;
        if !metadata.is_file() {
            return Err(file_error(
                "Could not paste",
                "Не удалось вставить",
                &name,
                tr(
                    "the source is not a regular file",
                    "источник не является обычным файлом",
                ),
            ));
        }
        let target = destination.join(&name);
        let same = same_path_case_insensitive(&source, &target);
        if same {
            if cut {
                continue;
            }
            return Err(localized_error(
                "A file with this name already exists in the folder",
                "Файл с таким именем уже есть в папке",
                &name,
            ));
        }
        if target.exists()
            || plan
                .iter()
                .any(|(_, planned)| same_path_case_insensitive(planned, &target))
        {
            return Err(localized_error(
                "A file with this name already exists in the folder",
                "Файл с таким именем уже есть в папке",
                &name,
            ));
        }
        plan.push((source, target));
    }
    if plan.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        PasteWork { items: plan, cut },
        ClipboardSnapshot {
            paths: snapshot_paths,
            cut,
            sequence,
        },
    )))
}

impl PasteWork {
    /// One-shot worker body: copy or move planned files, stopping at the first error.
    pub fn execute(self) -> PasteOutcome {
        let mut done = 0;
        for (source, target) in self.items {
            let name = source.file_name().unwrap_or_default().to_string_lossy();
            let source_wide = match wide(&source) {
                Ok(value) => value,
                Err(error) => {
                    return PasteOutcome {
                        done,
                        error: Some(file_error(
                            "Could not paste",
                            "Не удалось вставить",
                            &name,
                            error,
                        )),
                    }
                }
            };
            let target_wide = match wide(&target) {
                Ok(value) => value,
                Err(error) => {
                    return PasteOutcome {
                        done,
                        error: Some(file_error(
                            "Could not paste",
                            "Не удалось вставить",
                            &name,
                            error,
                        )),
                    }
                }
            };
            let result = unsafe {
                if self.cut {
                    MoveFileExW(
                        PCWSTR(source_wide.as_ptr()),
                        PCWSTR(target_wide.as_ptr()),
                        MOVEFILE_COPY_ALLOWED,
                    )
                } else {
                    CopyFileW(
                        PCWSTR(source_wide.as_ptr()),
                        PCWSTR(target_wide.as_ptr()),
                        BOOL(1),
                    )
                }
            };
            if let Err(error) = result {
                let (action_en, action_ru) = if self.cut {
                    ("Could not move", "Не удалось переместить")
                } else {
                    ("Could not copy", "Не удалось скопировать")
                };
                return PasteOutcome {
                    done,
                    error: Some(file_error(action_en, action_ru, &name, error)),
                };
            }
            done += 1;
        }
        PasteOutcome { done, error: None }
    }
}

/// Open the native Windows file properties dialog for one path.
pub unsafe fn properties(owner: HWND, path: &Path) -> std::result::Result<(), String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let wide_path = wide(&absolute)?;
    if !SHObjectProperties(
        owner,
        SHOP_FILEPATH,
        PCWSTR(wide_path.as_ptr()),
        PCWSTR::null(),
    )
    .as_bool()
    {
        return Err(tr(
            "Could not open file properties",
            "Не удалось открыть свойства файла",
        )
        .into());
    }
    Ok(())
}

pub struct Recycled {
    item: IShellItem,
    pub original: PathBuf,
}

fn wide(path: &Path) -> std::result::Result<Vec<u16>, String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    Ok(absolute
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect())
}

#[windows::core::implement(IFileOperationProgressSink)]
struct Sink {
    created: Arc<Mutex<Option<IShellItem>>>,
}

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hrresult: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psznewname: &PCWSTR,
        _hrrename: HRESULT,
        _psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
        _hrmove: HRESULT,
        _psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
        _hrcopy: HRESULT,
        _psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: Option<&IShellItem>,
        _hrdelete: HRESULT,
        psinewlycreated: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        if let Some(item) = psinewlycreated {
            *self.this.created.lock().unwrap_or_else(|e| e.into_inner()) = Some(item.clone());
        }
        Ok(())
    }
    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Option<&IShellItem>,
        _psznewname: &PCWSTR,
        _psztemplatename: &PCWSTR,
        _dwfileattributes: u32,
        _hrnew: HRESULT,
        _psinewitem: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Move a file to the Windows Recycle Bin using the shell file operation.
pub unsafe fn recycle(path: &Path) -> std::result::Result<Recycled, String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let wide_path = wide(&absolute)?;
    let item: IShellItem =
        SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None).map_err(|e| e.to_string())?;
    let operation: IFileOperation =
        CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
    operation
        .SetOperationFlags(
            FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT,
        )
        .map_err(|e| e.to_string())?;
    let created = Arc::new(Mutex::new(None));
    let sink: IFileOperationProgressSink = Sink {
        created: created.clone(),
    }
    .into();
    let cookie = operation.Advise(&sink).map_err(|e| e.to_string())?;
    let outcome = (|| {
        operation
            .DeleteItem(&item, None)
            .map_err(|e| e.to_string())?;
        operation.PerformOperations().map_err(|e| e.to_string())?;
        if operation
            .GetAnyOperationsAborted()
            .map_err(|e| e.to_string())?
            .as_bool()
            || absolute.exists()
        {
            return Err(tr(
                "The file is still in its original folder",
                "Файл остался в исходной папке",
            )
            .into());
        }
        let recycled = created
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| {
                tr(
                    "Could not find the file in the Recycle Bin",
                    "Не удалось найти файл в корзине",
                )
                .to_string()
            })?;
        Ok(Recycled {
            item: recycled,
            original: absolute,
        })
    })();
    let _ = operation.Unadvise(cookie);
    outcome
}

fn recycle_metadata(path: &Path) -> Option<PathBuf> {
    let mut name: Vec<u16> = path.file_name()?.encode_wide().collect();
    if name.len() < 2 || name[0] != '$' as u16 || name[1] != 'R' as u16 {
        return None;
    }
    name[0] = '$' as u16;
    name[1] = 'I' as u16;
    Some(path.with_file_name(OsString::from_wide(&name)))
}

unsafe fn display_path(item: &IShellItem) -> Option<PathBuf> {
    let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let result = PathBuf::from(name.to_string().ok()?);
    CoTaskMemFree(Some(name.0.cast()));
    Some(result)
}

/// Put a recycled file back into its original folder.
pub unsafe fn restore(recycled: &Recycled) -> std::result::Result<(), String> {
    if recycled.original.exists() {
        return Err(tr(
            "A file with this name already exists in the folder",
            "Файл с таким именем уже есть в папке",
        )
        .into());
    }
    let metadata = display_path(&recycled.item)
        .as_deref()
        .and_then(recycle_metadata);
    let name = recycled
        .original
        .file_name()
        .ok_or_else(|| tr("Invalid file path", "Некорректный путь к файлу").to_string())?;
    let parent = recycled
        .original
        .parent()
        .ok_or_else(|| tr("Invalid file path", "Некорректный путь к файлу").to_string())?;
    let wide_parent = wide(parent)?;
    let destination: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_parent.as_ptr()), None)
        .map_err(|e| e.to_string())?;
    let wide_name: Vec<u16> = name.encode_wide().chain(std::iter::once(0)).collect();
    let operation: IFileOperation =
        CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
    operation
        .SetOperationFlags(FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT)
        .map_err(|e| e.to_string())?;
    operation
        .MoveItem(
            &recycled.item,
            &destination,
            PCWSTR(wide_name.as_ptr()),
            None,
        )
        .map_err(|e| e.to_string())?;
    operation.PerformOperations().map_err(|e| e.to_string())?;
    if operation
        .GetAnyOperationsAborted()
        .map_err(|e| e.to_string())?
        .as_bool()
        || !recycled.original.exists()
    {
        return Err(tr("Could not restore the file", "Не удалось вернуть файл").into());
    }
    if let Some(metadata) = metadata {
        let _ = std::fs::remove_file(metadata);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_validation_rejects_windows_invalid_stems() {
        assert_eq!(validate_stem(""), Err(RenameProblem::Empty));
        assert_eq!(validate_stem("."), Err(RenameProblem::TrailingDotOrSpace));
        assert_eq!(validate_stem(".."), Err(RenameProblem::TrailingDotOrSpace));
        assert_eq!(
            validate_stem("name."),
            Err(RenameProblem::TrailingDotOrSpace)
        );
        assert_eq!(
            validate_stem("name "),
            Err(RenameProblem::TrailingDotOrSpace)
        );
        for bad in [
            "a/b", "a\\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", "a\0b",
        ] {
            assert_eq!(
                validate_stem(bad),
                Err(RenameProblem::InvalidCharacters),
                "{bad:?}"
            );
        }
        for reserved in [
            "CON",
            "prn",
            "Aux",
            "NUL",
            "com1",
            "COM9",
            "lpt1",
            "LPT9",
            "nul.foo",
            "COM¹",
            "com²",
            "LPT³",
            "CONIN$",
            "conout$.txt",
        ] {
            assert_eq!(
                validate_stem(reserved),
                Err(RenameProblem::ReservedName),
                "{reserved:?}"
            );
        }
        assert_eq!(validate_stem("COM0"), Ok(()));
        assert_eq!(validate_stem(".hidden"), Ok(()));
        assert_eq!(validate_stem(".txt"), Ok(()));
        assert_eq!(validate_stem("v1.final"), Ok(()));
    }

    #[test]
    fn split_name_preserves_extension_for_leading_dot_and_multi_dot() {
        assert_eq!(
            split_file_name(Path::new("C:\\models\\.obj")),
            (OsString::new(), Some(OsString::from("obj")))
        );
        assert_eq!(
            split_file_name(Path::new("C:\\models\\.model.obj")),
            (OsString::from(".model"), Some(OsString::from("obj")))
        );
        assert_eq!(
            split_file_name(Path::new("model.tar.GLB")),
            (OsString::from("model.tar"), Some(OsString::from("GLB")))
        );
        assert_eq!(
            split_file_name(Path::new("model")),
            (OsString::from("model"), None)
        );
    }

    #[test]
    fn explicit_full_name_requires_supported_extension() {
        assert_eq!(
            validate_rename_full(OsStr::new("new.obj")),
            Ok((OsString::from("new"), OsString::from("obj")))
        );
        assert_eq!(
            validate_rename_full(OsStr::new("new.GLB")),
            Ok((OsString::from("new"), OsString::from("GLB")))
        );
        assert_eq!(
            validate_rename_full(OsStr::new(".obj")),
            Err(RenameProblem::Empty)
        );
        assert_eq!(
            validate_rename_full(OsStr::new("new")),
            Err(RenameProblem::MissingExtension)
        );
        assert_eq!(
            validate_rename_full(OsStr::new("new.exe")),
            Err(RenameProblem::UnsupportedExtension)
        );
        assert_eq!(
            validate_rename_full(OsStr::new("foo..obj")),
            Err(RenameProblem::TrailingDotOrSpace)
        );
        assert_eq!(
            validate_rename_full(OsStr::new("bad/name.obj")),
            Err(RenameProblem::InvalidCharacters)
        );
        assert_eq!(
            rename_full_destination(Path::new("C:\\models\\old.obj"), OsStr::new("new.fbx")),
            Ok(PathBuf::from("C:\\models\\new.fbx"))
        );
    }

    #[test]
    fn clipboard_hdrop_builds_wide_dropfiles_list() {
        let data = clipboard_hdrop(&[PathBuf::from("C:\\модель.obj")]);
        assert_eq!(&data[..4], &(DROPFILES_SIZE as u32).to_le_bytes());
        assert_eq!(&data[4..16], &[0u8; 12]);
        assert_eq!(&data[16..20], &1i32.to_le_bytes());
        let units: Vec<u16> = data[20..]
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect();
        let mut expected: Vec<u16> = "C:\\модель.obj".encode_utf16().collect();
        expected.extend([0, 0]);
        assert_eq!(units, expected);
    }

    #[test]
    fn rename_destination_preserves_extension_and_checks_length() {
        let source = Path::new("C:\\models\\Модель.GLB");
        assert_eq!(
            rename_destination(source, OsStr::new("Новое имя")),
            Ok(PathBuf::from("C:\\models\\Новое имя.GLB"))
        );
        assert_eq!(
            rename_destination(Path::new("C:\\models\\.obj"), OsStr::new("new")),
            Ok(PathBuf::from("C:\\models\\new.obj"))
        );
        assert_eq!(
            rename_destination(Path::new("C:\\models\\a.obj"), OsStr::new(".hidden")),
            Ok(PathBuf::from("C:\\models\\.hidden.obj"))
        );
        assert_eq!(
            rename_destination(Path::new("C:\\models\\a.obj"), OsStr::new("v1.final")),
            Ok(PathBuf::from("C:\\models\\v1.final.obj"))
        );
        assert_eq!(
            rename_destination(Path::new("C:\\models\\a.obj"), OsStr::new("name.")),
            Err(RenameProblem::TrailingDotOrSpace)
        );
        let long = "a".repeat(252);
        assert_eq!(
            rename_destination(Path::new("a.obj"), OsStr::new(&long)),
            Err(RenameProblem::TooLong)
        );
        let limit = "a".repeat(251);
        assert!(rename_destination(Path::new("a.obj"), OsStr::new(&limit)).is_ok());
        let lone_surrogate = OsString::from_wide(&[0xD800]);
        assert_eq!(
            rename_destination(Path::new("a.obj"), &lone_surrogate),
            Err(RenameProblem::InvalidCharacters)
        );
    }
}
