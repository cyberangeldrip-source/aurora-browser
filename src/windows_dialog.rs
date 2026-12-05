use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager};
use windows::core::{w, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog, ILCreateFromPathW, ILFree, IShellItem,
    SHCreateItemFromParsingName, SHOpenFolderAndSelectItems, FILEOPENDIALOGOPTIONS,
    FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};

fn owner(app: &AppHandle) -> Result<HWND, String> {
    app.get_window("main")
        .ok_or("Окно Aurora было закрыто")?
        .hwnd()
        .map_err(|error| error.to_string())
}

fn create_picker(
    class: &GUID,
    title: PCWSTR,
    options: FILEOPENDIALOGOPTIONS,
) -> windows::core::Result<IFileDialog> {
    unsafe {
        let dialog: IFileDialog = CoCreateInstance(class, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_DONTADDTORECENT
                | options,
        )?;
        dialog.SetTitle(title)?;
        Ok(dialog)
    }
}

fn choose(
    dialog: &IFileDialog,
    owner: HWND,
    directory: Option<&Path>,
) -> windows::core::Result<Option<PathBuf>> {
    unsafe {
        if let Some(directory) = directory.filter(|path| path.is_absolute() && path.is_dir()) {
            let folder: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(directory.as_os_str()), None)?;
            dialog.SetFolder(&folder)?;
        }
        match dialog.Show(Some(owner)) {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(error) => return Err(error),
        }
        let raw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        Ok(Some(path))
    }
}

pub fn save_file(app: &AppHandle, suggested: &Path) -> Result<Option<PathBuf>, String> {
    let owner = owner(app)?;
    let result = create_picker(&FileSaveDialog, w!("Сохранить файл"), FOS_OVERWRITEPROMPT)
        .and_then(|dialog| unsafe {
            if let Some(name) = suggested.file_name() {
                dialog.SetFileName(&HSTRING::from(name))?;
            }
            if let Some(extension) = suggested.extension() {
                dialog.SetDefaultExtension(&HSTRING::from(extension))?;
            }
            choose(&dialog, owner, suggested.parent())
        });
    result.map_err(|error| format!("Не удалось открыть «Сохранить как». {error}"))
}

#[tauri::command]
pub async fn choose_download_directory(app: AppHandle) -> Result<Option<PathBuf>, String> {
    crate::browser::on_main(app, |app| {
        let path = app
            .state::<crate::core::store::AppState>()
            .store_guard()
            .settings
            .download_directory
            .clone();
        let fallback = app.path().download_dir().ok();
        let directory = if path.is_empty() {
            fallback.as_deref()
        } else {
            Some(Path::new(&path))
        };
        choose_directory(app, w!("Выберите папку загрузок"), directory)
    })
    .await
}

pub fn choose_directory(
    app: &AppHandle,
    title: PCWSTR,
    directory: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let owner = owner(app)?;
    if crate::windows::DOWNLOAD_PICKER_OPEN.with(|open| open.replace(true)) {
        return Err("Сначала закройте открытое окно выбора файла или папки".into());
    }
    let result = create_picker(&FileOpenDialog, title, FOS_PICKFOLDERS)
        .and_then(|dialog| choose(&dialog, owner, directory));
    crate::windows::DOWNLOAD_PICKER_OPEN.with(|open| open.set(false));
    crate::windows::resume_download_pickers(app);
    result.map_err(|error| format!("Не удалось открыть выбор папки. {error}"))
}

pub fn reveal_file(path: &Path) -> Result<(), String> {
    unsafe {
        let item = ILCreateFromPathW(&HSTRING::from(path.as_os_str()));
        if item.is_null() {
            return Err("Проводник не нашёл файл".into());
        }
        let result = SHOpenFolderAndSelectItems(item, None, 0);
        ILFree(Some(item));
        result.map_err(|error| format!("Не удалось показать файл в Проводнике. {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    #[test]
    fn windows_supports_the_native_download_pickers() {
        let check = std::thread::spawn(|| unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let result = (|| {
                let save =
                    create_picker(&FileSaveDialog, w!("Сохранить файл"), FOS_OVERWRITEPROMPT)?;
                let folder = create_picker(&FileOpenDialog, w!("Выберите папку"), FOS_PICKFOLDERS)?;
                Ok::<_, windows::core::Error>((save.GetOptions()?, folder.GetOptions()?))
            })();
            CoUninitialize();
            result
        });
        let (save, folder) = check.join().unwrap().unwrap();
        let common = FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_DONTADDTORECENT;
        assert_eq!(
            save & (common | FOS_OVERWRITEPROMPT),
            common | FOS_OVERWRITEPROMPT
        );
        assert_eq!(
            folder & (common | FOS_PICKFOLDERS),
            common | FOS_PICKFOLDERS
        );
    }
}
