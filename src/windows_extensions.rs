use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, BrowserExtensionEnableCompletedHandler, BrowserExtensionRemoveCompletedHandler,
    ProfileAddBrowserExtensionCompletedHandler, ProfileGetBrowserExtensionsCompletedHandler,
};
use windows::core::{Interface, BOOL, HSTRING, PWSTR};

#[derive(Serialize)]
pub struct Extension {
    pub id: String,
    name: String,
    pub enabled: bool,
    pub has_popup: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
}

fn is_runtime_extension(id: &str) -> bool {
    matches!(
        id,
        // The WebView2 profile list also contains the bundled clipboard and PDF components.
        "dgiklkfkllikcanfonkcabmbdfmgleag" | "mhjfbmdgcfjbbpaeojofohoefgiehjai"
    )
}

unsafe fn describe(item: &ICoreWebView2BrowserExtension) -> windows::core::Result<Extension> {
    let mut value = PWSTR::null();
    item.Id(&mut value)?;
    let id = take_pwstr(value);
    item.Name(&mut value)?;
    let name = take_pwstr(value);
    let mut enabled = BOOL::default();
    item.IsEnabled(&mut enabled)?;
    Ok(Extension {
        id,
        name,
        enabled: enabled.as_bool(),
        has_popup: false,
        icon: None,
    })
}

pub fn folder(raw: &str) -> Result<std::path::PathBuf, String> {
    let path = std::path::Path::new(raw.trim().trim_matches('"'));
    if !path.is_absolute() {
        return Err("Укажите полный путь к папке расширения".into());
    }
    let path = path
        .canonicalize()
        .map_err(|_| "Папка расширения не найдена")?;
    let manifest = path.join("manifest.json");
    let meta = std::fs::metadata(&manifest).map_err(|_| "В папке нет manifest.json")?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return Err("Недопустимый manifest.json".into());
    }
    Ok(path)
}

pub fn normal_view(app: &AppHandle) -> Result<Webview, String> {
    let state = app.state::<crate::core::store::AppState>();
    let view = state
        .store_guard()
        .tabs
        .tabs
        .iter()
        .filter(|tab| !tab.private)
        .find_map(|tab| app.get_webview(&tab.label));
    view.ok_or_else(|| "Откройте обычную вкладку для управления расширениями".into())
}

#[tauri::command]
pub async fn choose_extension_folder(app: AppHandle) -> Result<Option<std::path::PathBuf>, String> {
    crate::browser::on_main(app, |app| {
        let chrome = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .map(|path| path.join("Google/Chrome/User Data/Default/Extensions"));
        crate::windows_dialog::choose_directory(
            app,
            windows::core::w!("Выберите папку расширения с manifest.json"),
            chrome.as_deref(),
        )
    })
    .await
}

pub enum Request {
    List,
    Install(std::path::PathBuf),
    Enable(String, bool),
    Remove(String),
}

pub async fn with_icons(view: Webview, mut records: Vec<Extension>) -> Vec<Extension> {
    if records.is_empty() {
        return records;
    }
    let (send, mut receive) = tauri::async_runtime::channel(1);
    if view
        .with_webview(move |platform| unsafe {
            let profile = (|| {
                let profile = platform
                    .controller()
                    .CoreWebView2()
                    .ok()?
                    .cast::<ICoreWebView2_13>()
                    .ok()?
                    .Profile()
                    .ok()?;
                let mut raw = PWSTR::null();
                profile.ProfilePath(&mut raw).ok()?;
                Some(PathBuf::from(take_pwstr(raw)))
            })();
            let _ = send.try_send(profile);
        })
        .is_err()
    {
        return records;
    }
    let Some(Some(profile)) = receive.recv().await else {
        return records;
    };
    tauri::async_runtime::spawn_blocking(move || {
        let prefs = ["Secure Preferences", "Preferences"]
            .into_iter()
            .filter_map(|name| read_json(&profile.join(name), 8 * 1024 * 1024))
            .collect::<Vec<_>>();
        for extension in &mut records {
            extension.icon = prefs.iter().find_map(|prefs| {
                let path = prefs["extensions"]["settings"][&extension.id]["path"].as_str()?;
                let path = Path::new(path);
                let folder = if path.is_absolute() {
                    path.to_owned()
                } else {
                    profile.join("Extensions").join(path)
                };
                original_icon(&folder)
            });
        }
        records
    })
    .await
    .unwrap_or_default()
}

fn read_bytes(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn read_json(path: &Path, limit: u64) -> Option<Value> {
    serde_json::from_slice(&read_bytes(path, limit)?).ok()
}

fn original_icon(folder: &Path) -> Option<String> {
    let folder = fs::canonicalize(folder).ok()?;
    let manifest = read_json(&folder.join("manifest.json"), 1024 * 1024)?;
    for fields in [
        &manifest["action"]["default_icon"],
        &manifest["browser_action"]["default_icon"],
        &manifest["page_action"]["default_icon"],
        &manifest["icons"],
    ] {
        let mut candidates = Vec::new();
        if let Some(path) = fields.as_str() {
            candidates.push((32, path));
        }
        if let Some(icons) = fields.as_object() {
            candidates.extend(
                icons
                    .iter()
                    .filter_map(|(size, path)| Some((size.parse::<u32>().ok()?, path.as_str()?))),
            );
            candidates.sort_unstable_by_key(|(size, _)| (*size < 32, size.abs_diff(32)));
        }
        if let Some(icon) = candidates
            .into_iter()
            .find_map(|(_, path)| icon_data(&folder, path))
        {
            return Some(icon);
        }
    }
    None
}

fn icon_data(folder: &Path, path: &str) -> Option<String> {
    let path = fs::canonicalize(folder.join(path)).ok()?;
    if !path.starts_with(folder) {
        return None;
    }
    let mime = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "jpg" | "jpeg" => "image/jpeg",
        _ => return None,
    };
    Some(format!(
        "data:{mime};base64,{}",
        STANDARD.encode(read_bytes(&path, 256 * 1024)?)
    ))
}

pub async fn request(view: Webview, request: Request) -> Result<Vec<Extension>, String> {
    let (send, mut receive) = tauri::async_runtime::channel(1);
    view.with_webview(move |platform| unsafe {
        let response = send.clone();
        let result = (|| -> windows::core::Result<()> {
            let profile = platform
                .controller()
                .CoreWebView2()?
                .cast::<ICoreWebView2_13>()?
                .Profile()?
                .cast::<ICoreWebView2Profile7>()?;
            if let Request::Install(path) = request {
                let handler = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(
                    move |result, extension| {
                        let result = result
                            .and_then(|_| extension.as_ref().map(describe_owned).transpose())
                            .map(|item| item.into_iter().collect())
                            .map_err(|error| error.to_string());
                        let _ = send.try_send(result);
                        Ok(())
                    },
                ));
                return profile.AddBrowserExtension(&HSTRING::from(path.as_os_str()), &handler);
            }
            let handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(
                move |result, list| {
                    let outcome = (|| -> windows::core::Result<()> {
                        result?;
                        let Some(list) = list else {
                            let _ = send.try_send(Ok(Vec::new()));
                            return Ok(());
                        };
                        let mut count = 0;
                        list.Count(&mut count)?;
                        let mut extensions = Vec::new();
                        for index in 0..count {
                            let item = list.GetValueAtIndex(index)?;
                            let information = describe(&item)?;
                            if is_runtime_extension(&information.id) {
                                continue;
                            }
                            match &request {
                                Request::Enable(id, enabled) if *id == information.id => {
                                    let done = send.clone();
                                    let cb = BrowserExtensionEnableCompletedHandler::create(
                                        Box::new(move |status| {
                                            let _ = done.try_send(
                                                status
                                                    .map(|_| Vec::new())
                                                    .map_err(|e| e.to_string()),
                                            );
                                            Ok(())
                                        }),
                                    );
                                    return item.Enable(*enabled, &cb);
                                }
                                Request::Remove(id) if *id == information.id => {
                                    let done = send.clone();
                                    let cb = BrowserExtensionRemoveCompletedHandler::create(
                                        Box::new(move |status| {
                                            let _ = done.try_send(
                                                status
                                                    .map(|_| Vec::new())
                                                    .map_err(|e| e.to_string()),
                                            );
                                            Ok(())
                                        }),
                                    );
                                    return item.Remove(&cb);
                                }
                                _ => extensions.push(information),
                            }
                        }
                        let _ = send.try_send(if matches!(request, Request::List) {
                            Ok(extensions)
                        } else {
                            Err("Расширение не найдено".into())
                        });
                        Ok(())
                    })();
                    if let Err(error) = outcome {
                        let _ = send.try_send(Err(error.to_string()));
                    }
                    Ok(())
                },
            ));
            profile.GetBrowserExtensions(&handler)
        })();
        if let Err(error) = result {
            let _ = response.try_send(Err(error.to_string()));
        }
    })
    .map_err(|error| error.to_string())?;
    receive.recv().await.ok_or("WebView2 не ответил")?
}

fn describe_owned(item: &ICoreWebView2BrowserExtension) -> windows::core::Result<Extension> {
    unsafe { describe(item) }
}
