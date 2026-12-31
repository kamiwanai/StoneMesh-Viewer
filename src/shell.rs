use crate::i18n::tr;
use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use windows::{
    core::*,
    Win32::{
        System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
        UI::Shell::{
            FileOperation, IFileOperation, IFileOperationProgressSink,
            IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName,
            FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
            SIGDN_FILESYSPATH,
        },
    },
};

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
