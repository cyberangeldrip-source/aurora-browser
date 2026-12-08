use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Read};
use std::path::{Component, Path};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, Webview, WindowEvent};
use url::Url;
use webview2_com::take_pwstr;
use webview2_com::AcceleratorKeyPressedEventHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_2, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
};
use windows::core::{Interface, PWSTR};
use zip::ZipArchive;

use crate::{core::store::AppState, windows_extensions};

const MAX_PACKAGE: u64 = 64 * 1024 * 1024;
const MAX_EXPANDED: u64 = 256 * 1024 * 1024;
const POPUP_LABEL: &str = "extension-popup";

#[derive(Clone, Serialize)]
pub struct Details {
    id: String,
    name: String,
    version: String,
    permissions: Vec<String>,
}

struct Package {
    bytes: Vec<u8>,
    signed: crx3::Verified,
    details: Details,
    grants: Value,
    popup: Option<String>,
}

#[derive(Default)]
pub struct ChromeStore(
    Mutex<Option<Package>>,
    tokio::sync::Mutex<()>,
    tokio::sync::Mutex<()>,
);

#[derive(Serialize, Deserialize)]
struct Managed {
    name: String,
    version: String,
    grants: Value,
    popup: Option<String>,
}

fn managed_path(app: &AppHandle, id: &str) -> std::path::PathBuf {
    app.state::<AppState>()
        .data_dir
        .join("ChromeExtensions")
        .join(format!("{id}.json"))
}

fn managed(app: &AppHandle, id: &str) -> Option<Managed> {
    if store_id(id).as_deref() != Some(id) {
        return None;
    }
    serde_json::from_slice(&fs::read(managed_path(app, id)).ok()?).ok()
}

fn chrome_version(raw: &str) -> Option<[u16; 4]> {
    let mut version = [0; 4];
    for (index, part) in raw.split('.').enumerate() {
        *version.get_mut(index)? = part.parse().ok()?;
    }
    Some(version)
}

fn store_id(input: &str) -> Option<String> {
    let input = input.trim();
    let id = if let Ok(url) = Url::parse(input) {
        if url.scheme() != "https"
            || url.host_str() != Some("chromewebstore.google.com")
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let mut path = url.path_segments()?;
        if path.next()? != "detail" {
            return None;
        }
        path.rfind(|segment| !segment.is_empty())?.to_owned()
    } else {
        input.to_owned()
    };
    (id.len() == 32 && id.bytes().all(|byte| (b'a'..=b'p').contains(&byte))).then_some(id)
}

pub fn store_install_intent(target: &Url, source: Option<&Url>) -> Option<Option<String>> {
    let id = target.path().strip_prefix("/_aurora_install/")?;
    if target.scheme() != "https" || target.host_str() != Some("chromewebstore.google.com") {
        return None;
    }
    let allowed = target.port().is_none()
        && target.username().is_empty()
        && target.password().is_none()
        && target.query().is_none()
        && target.fragment().is_none()
        && source.and_then(|url| store_id(url.as_str())).as_deref() == Some(id);
    Some(allowed.then(|| id.to_owned()))
}

fn inspect_package(bytes: Vec<u8>, id: &str) -> Result<Package, String> {
    let signed = crx3::verify(
        &bytes,
        &crx3::Policy {
            required_keys: &[crx3::WEBSTORE_PUBLISHER_KEY_HASH],
            any_of: &[],
        },
    )
    .map_err(|error| format!("Подпись Chrome Web Store не прошла проверку: {error}"))?;
    if signed.id != id || signed.diff {
        return Err("Пакет не соответствует выбранному расширению".into());
    }
    let mut archive = ZipArchive::new(Cursor::new(&bytes[signed.archive_offset as usize..]))
        .map_err(|error| error.to_string())?;
    let manifest = read_json(&mut archive, "manifest.json").ok_or("Недопустимый manifest.json")?;
    let mut name = manifest["name"]
        .as_str()
        .ok_or("В манифесте нет имени")?
        .to_owned();
    if let Some(message) = name
        .strip_prefix("__MSG_")
        .and_then(|value| value.strip_suffix("__"))
    {
        if let Some(locale) = manifest["default_locale"].as_str().filter(|value| {
            value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        }) {
            if let Some(messages) =
                read_json(&mut archive, &format!("_locales/{locale}/messages.json"))
            {
                if let Some(translated) = messages.as_object().and_then(|map| {
                    map.iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case(message))
                        .and_then(|(_, value)| value["message"].as_str())
                }) {
                    name = translated.to_owned();
                }
            }
        }
    }
    let version = manifest["version"]
        .as_str()
        .ok_or("В манифесте нет версии")?
        .to_owned();
    let mut permissions: Vec<_> = [
        "permissions",
        "host_permissions",
        "optional_permissions",
        "optional_host_permissions",
    ]
    .into_iter()
    .filter_map(|field| manifest[field].as_array())
    .flatten()
    .filter_map(Value::as_str)
    .map(str::to_owned)
    .collect();
    if let Some(scripts) = manifest["content_scripts"].as_array() {
        for script in scripts {
            if let Some(matches) = script["matches"].as_array() {
                permissions.extend(matches.iter().filter_map(Value::as_str).map(str::to_owned));
            }
        }
    }
    permissions.sort();
    permissions.dedup();
    let popup = manifest["action"]["default_popup"]
        .as_str()
        .or_else(|| manifest["browser_action"]["default_popup"].as_str())
        .or_else(|| manifest["options_ui"]["page"].as_str())
        .or_else(|| manifest["options_page"].as_str())
        .filter(|path| {
            !path.starts_with('/')
                && !path.contains(['\\', ':'])
                && valid_archive_path(Path::new(path))
        })
        .map(str::to_owned);
    let injected_sites: Vec<_> = manifest["content_scripts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|script| {
            serde_json::json!([
                script["matches"],
                script["exclude_matches"],
                script["include_globs"],
                script["exclude_globs"],
                script["all_frames"],
                script["match_about_blank"],
                script["match_origin_as_fallback"]
            ])
        })
        .collect();
    let grants = serde_json::json!([
        manifest["permissions"],
        manifest["host_permissions"],
        manifest["optional_permissions"],
        manifest["optional_host_permissions"],
        injected_sites,
        manifest["externally_connectable"],
    ]);
    Ok(Package {
        bytes,
        signed,
        grants,
        popup,
        details: Details {
            id: id.into(),
            name,
            version,
            permissions,
        },
    })
}

fn read_json(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<Value> {
    let file = archive.by_name(name).ok()?;
    if file.size() > 1024 * 1024 {
        return None;
    }
    serde_json::from_reader(file.take(1024 * 1024 + 1)).ok()
}

fn valid_archive_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|component| {
            let Component::Normal(segment) = component else {
                return false;
            };
            let segment = segment.to_string_lossy();
            let stem = segment
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_uppercase();
            !segment.ends_with(['.', ' '])
                && !segment.contains(['<', '>', '"', '|', '?', '*', ':'])
                && !matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                && !stem
                    .strip_prefix("COM")
                    .or_else(|| stem.strip_prefix("LPT"))
                    .is_some_and(|suffix| {
                        matches!(
                            suffix,
                            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                        )
                    })
        })
}

fn download(id: &str, version: &str) -> Result<Package, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::custom(|hop| {
            if hop.previous().len() < 5
                && hop.url().scheme() == "https"
                && matches!(
                    hop.url().host_str(),
                    Some(
                        "clients2.google.com"
                            | "clients2.googleusercontent.com"
                            | "chromewebstore.googleusercontent.com"
                    )
                )
                && hop.url().port().is_none()
            {
                hop.follow()
            } else {
                hop.error("Unexpected Chrome Web Store redirect")
            }
        }))
        .build()
        .map_err(|error| error.to_string())?;
    let extension = format!("id={id}&uc");
    let mut url =
        Url::parse("https://clients2.google.com/service/update2/crx").expect("fixed store URL");
    url.query_pairs_mut().extend_pairs([
        ("response", "redirect"),
        ("prodversion", version),
        ("acceptformat", "crx3"),
        ("x", &extension),
    ]);
    let response = client
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    response
        .take(MAX_PACKAGE + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_PACKAGE {
        return Err("Слишком большой пакет расширения".into());
    }
    if bytes.is_empty() {
        return Err("Магазин не вернул пакет для этой версии движка".into());
    }
    inspect_package(bytes, id)
}

fn unpack(package: Package, destination: &Path) -> Result<tempfile::TempDir, String> {
    fs::create_dir_all(destination).map_err(|error| error.to_string())?;
    let directory = tempfile::Builder::new()
        .prefix("store-")
        .tempdir_in(destination)
        .map_err(|error| error.to_string())?;
    let mut archive = ZipArchive::new(Cursor::new(
        &package.bytes[package.signed.archive_offset as usize..],
    ))
    .map_err(|error| error.to_string())?;
    let mut remaining = MAX_EXPANDED;
    for index in 0..archive.len() {
        let file = archive.by_index(index).map_err(|error| error.to_string())?;
        let path = file
            .enclosed_name()
            .filter(|path| {
                file.name().is_ok_and(|name| !name.contains('\\')) && valid_archive_path(path)
            })
            .ok_or("Недопустимый путь внутри пакета")?;
        if file.is_symlink() || file.size() > remaining {
            return Err("Недопустимый файл внутри пакета расширения".into());
        }
        if path.starts_with("_metadata") {
            continue;
        }
        let output = directory.path().join(path);
        if file.is_dir() {
            fs::create_dir_all(&output).map_err(|error| error.to_string())?;
            continue;
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut target = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
            .map_err(|error| error.to_string())?;
        let copied = io::copy(&mut file.take(remaining + 1), &mut target)
            .map_err(|error| error.to_string())?;
        remaining = remaining
            .checked_sub(copied)
            .ok_or("Распакованный пакет слишком большой")?;
    }
    let path = directory.path().join("manifest.json");
    let bytes = fs::read(&path).map_err(|error| error.to_string())?;
    let mut manifest: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if let Some(key) = manifest.get("key") {
        if key
            .as_str()
            .and_then(|key| STANDARD.decode(key).ok())
            .as_deref()
            != Some(&package.signed.public_key)
        {
            return Err("Ключ в манифесте отличается от подписанного ключа".into());
        }
    } else {
        manifest["key"] = Value::String(STANDARD.encode(&package.signed.public_key));
        fs::write(
            &path,
            serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(directory)
}

async fn runtime_version(view: &Webview) -> Result<String, String> {
    let (send, mut receive) = tauri::async_runtime::channel(1);
    view.with_webview(move |platform| unsafe {
        let result = (|| {
            let environment = platform
                .controller()
                .CoreWebView2()?
                .cast::<ICoreWebView2_2>()?
                .Environment()?;
            let mut raw = PWSTR::null();
            environment.BrowserVersionString(&mut raw)?;
            Ok::<_, windows::core::Error>(take_pwstr(raw))
        })();
        let _ = send.try_send(result);
    })
    .map_err(|error| error.to_string())?;
    let value = receive
        .recv()
        .await
        .ok_or("Версия WebView2 недоступна")?
        .map_err(|error| error.to_string())?;
    Ok(value.split_whitespace().next().unwrap_or(&value).to_owned())
}

#[tauri::command]
pub async fn inspect_store_extension(app: AppHandle, input: String) -> Result<Details, String> {
    let id = store_id(&input).ok_or("Нужна ссылка на расширение Chrome Web Store или его ID")?;
    let view = windows_extensions::normal_view(&app)?;
    let version = runtime_version(&view).await?;
    let package = tauri::async_runtime::spawn_blocking(move || download(&id, &version))
        .await
        .map_err(|error| error.to_string())??;
    let details = package.details.clone();
    *app.state::<ChromeStore>()
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(package);
    Ok(details)
}

#[tauri::command]
pub async fn install_store_extension(
    app: AppHandle,
    id: String,
    accepted: bool,
) -> Result<(), String> {
    let package = app
        .state::<ChromeStore>()
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        .filter(|package| package.signed.id == id)
        .ok_or("Сначала проверьте пакет расширения")?;
    if !accepted {
        return Ok(());
    }
    let state = app.state::<ChromeStore>();
    let _operation = state.1.lock().await;
    let view = windows_extensions::normal_view(&app)?;
    let installed =
        windows_extensions::request(view.clone(), windows_extensions::Request::List).await?;
    if installed.iter().any(|entry| entry.id == id) {
        return Err("Это расширение уже установлено".into());
    }
    install_package(&app, view, package).await
}

async fn install_package(app: &AppHandle, view: Webview, package: Package) -> Result<(), String> {
    let id = package.signed.id.clone();
    let record = Managed {
        name: package.details.name.clone(),
        version: package.details.version.clone(),
        grants: package.grants.clone(),
        popup: package.popup.clone(),
    };
    let directory = app.state::<AppState>().data_dir.join("ChromeExtensions");
    let extracted = tauri::async_runtime::spawn_blocking(move || unpack(package, &directory))
        .await
        .map_err(|error| error.to_string())??;
    let result = windows_extensions::request(
        view,
        windows_extensions::Request::Install(extracted.path().into()),
    )
    .await?;
    if !result.iter().any(|entry| entry.id == id) {
        return Err("WebView2 не подтвердил установку".into());
    }
    let _extension_path = extracted.keep();
    crate::core::store::write_file(
        &managed_path(app, &id),
        &serde_json::to_vec(&record).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    crate::browser::emit(app, "au://extensions", ());
    Ok(())
}

pub fn has_popup(app: &AppHandle, id: &str) -> bool {
    managed(app, id).is_some_and(|entry| entry.popup.is_some())
}

#[tauri::command]
pub async fn open_extension_popup(
    app: AppHandle,
    id: String,
    anchor_right: f64,
    anchor_bottom: f64,
) -> Result<(), String> {
    let _opening = app.state::<ChromeStore>().inner().2.lock().await;
    let view = windows_extensions::normal_view(&app)?;
    if app
        .state::<AppState>()
        .store_guard()
        .active()
        .is_some_and(|tab| tab.private)
    {
        return Err("Откройте обычную вкладку для доступа к расширению".into());
    }
    let installed = windows_extensions::request(view, windows_extensions::Request::List).await?;
    if !installed
        .iter()
        .any(|entry| entry.id == id && entry.enabled)
    {
        return Err("Расширение выключено или удалено".into());
    }
    let record = managed(&app, &id).ok_or("У этого расширения нет доступной панели")?;
    let popup = record
        .popup
        .ok_or("У этого расширения нет доступной панели")?;
    if !valid_archive_path(Path::new(&popup)) || popup.contains(['\\', ':']) {
        return Err("Недопустимый путь к панели расширения".into());
    }
    let base =
        Url::parse(&format!("chrome-extension://{id}/")).map_err(|error| error.to_string())?;
    let url = base.join(&popup).map_err(|error| error.to_string())?;
    if let Some(window) = app.get_webview_window(POPUP_LABEL) {
        return window.destroy().map_err(|error| error.to_string());
    }
    let main = app.get_window("main").ok_or("Окно Aurora закрыто")?;
    let scale = main.scale_factor().map_err(|error| error.to_string())?;
    let origin = main.inner_position().map_err(|error| error.to_string())?;
    let client = main.inner_size().map_err(|error| error.to_string())?;
    let strip_top = crate::layout::chrome_top(&main, 1.0).map_err(|error| error.to_string())?;
    let right = f64::from(origin.x) + anchor_right.clamp(0.0, f64::from(client.width));
    let below = f64::from(origin.y)
        + anchor_bottom.clamp(0.0, f64::from(client.height))
        + (strip_top + 6.0) * scale;
    let monitor = main
        .monitor_from_point(right, below)
        .map_err(|error| error.to_string())?
        .or(main.current_monitor().map_err(|error| error.to_string())?)
        .ok_or("Монитор окна Aurora недоступен")?;
    let work = monitor.work_area();
    let top = f64::from(work.position.y);
    let work_bottom = top + f64::from(work.size.height);
    let desired_height = (570.0 * scale).round();
    let enough_room = (180.0 * scale).min(f64::from(work.size.height));
    let y = below.clamp(top, (work_bottom - enough_room).max(top));
    let size = PhysicalSize::new(
        ((400.0 * scale).round() as u32).min(work.size.width).max(1),
        desired_height.min(work_bottom - y).floor().max(1.0) as u32,
    );
    let x = (right - f64::from(size.width)).clamp(
        f64::from(work.position.x),
        f64::from(work.position.x) + f64::from(work.size.width.saturating_sub(size.width)),
    );
    let logical = size.to_logical::<f64>(scale);
    let mut builder = tauri::webview::WebviewWindowBuilder::new(
        &app,
        POPUP_LABEL,
        tauri::WebviewUrl::External(url),
    )
    .owner_raw(main.hwnd().map_err(|error| error.to_string())?)
    .title(record.name)
    .decorations(false)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .inner_size(logical.width, logical.height)
    .visible(false)
    .skip_taskbar(true)
    .browser_extensions_enabled(true)
    .on_navigation(move |url| url.scheme() == "chrome-extension" && url.host_str() == Some(&id))
    .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny);
    if std::env::var_os("AURORA_DATA_DIR").is_some()
        || !app.state::<crate::profiles::ActiveProfile>().id.is_empty()
    {
        builder = builder.data_directory(app.state::<AppState>().data_dir.join("WebView"));
    }
    let window = builder.build().map_err(|error| error.to_string())?;
    let result = (|| {
        window.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32))?;
        window.set_size(size)?;
        let popup = window.clone();
        let activated = AtomicBool::new(false);
        window.on_window_event(move |event| match event {
            WindowEvent::Focused(true) => activated.store(true, Ordering::Relaxed),
            WindowEvent::Focused(false) if activated.load(Ordering::Relaxed) => {
                let _ = popup.destroy();
            }
            _ => {}
        });
        let keyboard_app = app.clone();
        window.with_webview(move |webview| unsafe {
            let _ = webview.controller().add_AcceleratorKeyPressed(
                &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut kind = Default::default();
                    let mut key = 0;
                    args.KeyEventKind(&mut kind)?;
                    args.VirtualKey(&mut key)?;
                    if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && key == 0x1B {
                        args.SetHandled(true)?;
                        crate::browser::defer(&keyboard_app, |app| close_popup(&app));
                    }
                    Ok(())
                })),
                &mut 0,
            );
        })?;
        window.show()?;
        window.set_focus()
    })();
    if let Err(error) = result {
        let _ = window.destroy();
        return Err(error.to_string());
    }
    Ok(())
}

pub fn close_popup(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(POPUP_LABEL) {
        let _ = window.destroy();
    }
}

pub fn start_updates(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            let checkpoint = app
                .state::<AppState>()
                .data_dir
                .join("chrome-store-check.json");
            let now = crate::core::store::now_secs();
            let checked = fs::read(&checkpoint)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<u64>(&bytes).ok())
                .unwrap_or_default();
            let enabled = app
                .state::<AppState>()
                .store_guard()
                .settings
                .extension_updates;
            if enabled
                && now.saturating_sub(checked) >= 24 * 3600
                && update_store_extensions(app.clone()).await.is_ok()
            {
                let _ = crate::core::store::write_file(&checkpoint, now.to_string().as_bytes());
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
}

#[tauri::command]
pub async fn update_store_extensions(app: AppHandle) -> Result<u32, String> {
    let state = app.state::<ChromeStore>();
    let _operation = state
        .1
        .try_lock()
        .map_err(|_| "Уже выполняется операция с расширениями")?;
    let view = windows_extensions::normal_view(&app)?;
    let installed =
        windows_extensions::request(view.clone(), windows_extensions::Request::List).await?;
    let version = runtime_version(&view).await?;
    let mut updated = 0;
    for item in installed.into_iter().filter(|item| item.enabled) {
        let Some(old) = managed(&app, &item.id) else {
            continue;
        };
        let id = item.id;
        let version = version.clone();
        let Ok(Ok(new)) =
            tauri::async_runtime::spawn_blocking(move || download(&id, &version)).await
        else {
            continue;
        };
        let (Some(before), Some(after)) = (
            chrome_version(&old.version),
            chrome_version(&new.details.version),
        ) else {
            continue;
        };
        if after > before
            && old.grants == new.grants
            && install_package(&app, view.clone(), new).await.is_ok()
        {
            updated += 1;
        }
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_intent_is_bound_to_the_current_store_detail() {
        let id = "jddgbeighonaipjikdnfdpiefhoomlae";
        let target = Url::parse(&format!(
            "https://chromewebstore.google.com/_aurora_install/{id}"
        ))
        .unwrap();
        let detail = Url::parse(&format!(
            "https://chromewebstore.google.com/detail/example/{id}?hl=ru"
        ))
        .unwrap();
        assert_eq!(
            store_install_intent(&target, Some(&detail)),
            Some(Some(id.into()))
        );
        assert_eq!(store_install_intent(&target, None), Some(None));
        let forged = Url::parse(&format!("https://example.org/detail/{id}")).unwrap();
        assert_eq!(store_install_intent(&target, Some(&forged)), Some(None));
        let other =
            Url::parse("https://chromewebstore.google.com/detail/ddkjiahejlhfcafbddmgiahcphecmpfh")
                .unwrap();
        assert_eq!(store_install_intent(&target, Some(&other)), Some(None));
    }

    #[test]
    fn store_links_are_scoped_to_google_and_valid_extension_ids() {
        let id = "ddkjiahejlhfcafbddmgiahcphecmpfh";
        assert_eq!(
            store_id(&format!(
                "https://chromewebstore.google.com/detail/example/{id}"
            )),
            Some(id.into())
        );
        assert_eq!(
            store_id(&format!(
                "https://chromewebstore.google.com.evil.example/detail/{id}"
            )),
            None
        );
        assert!(inspect_package(Vec::new(), id).is_err());
        assert!(valid_archive_path(Path::new(
            "_locales/en_US/messages.json"
        )));
        assert!(valid_archive_path(Path::new("common/icons.svg")));
        assert!(!valid_archive_path(Path::new("../manifest.json")));
        assert!(!valid_archive_path(Path::new("NUL.txt")));
        assert!(chrome_version("8.11.21") > chrome_version("8.9.0.12"));
        assert_eq!(chrome_version("8.11.21"), chrome_version("8.11.21.0"));
        assert!(chrome_version("8.11.21.0.1").is_none());
    }
}
