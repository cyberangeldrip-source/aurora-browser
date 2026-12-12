use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tauri::{Manager, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{take_pwstr, *};
use windows::core::{Interface, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsZoomed, SetWindowPos, HTCAPTION, HTCLIENT, HTTOP, HWND_TOP, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNORMAL, WM_NCDESTROY, WM_NCHITTEST, WM_NCRBUTTONDOWN,
    WM_NCRBUTTONUP,
};

use crate::{browser, core::urls};

struct CloseProbe {
    target: url::Url,
    navigation: Option<u64>,
}

thread_local! {
    static CLOSE_PROBES: RefCell<HashMap<u32, CloseProbe>> = RefCell::new(HashMap::new());
}

pub fn close_probe_allowed(tab: u32, target: &url::Url) -> bool {
    CLOSE_PROBES.with_borrow(|probes| {
        probes
            .get(&tab)
            .is_some_and(|probe| probe.target == *target)
    })
}

pub fn tab_close_pending(tab: u32) -> bool {
    CLOSE_PROBES.with_borrow(|probes| probes.contains_key(&tab))
}

pub fn cancel_tab_close(tab: u32) {
    CLOSE_PROBES.with_borrow_mut(|probes| probes.remove(&tab));
}

pub fn probe_tab_close(
    app: &tauri::AppHandle,
    tab: u32,
    view: &Webview,
) -> std::result::Result<(), String> {
    if tab_close_pending(tab) {
        return Ok(());
    }
    let mut random = [0; 8];
    getrandom::fill(&mut random).map_err(|error| error.to_string())?;
    let mut target = url::Url::parse("about:blank").expect("fixed URL");
    target.set_fragment(Some(&format!(
        "aurora-close-{:016x}",
        u64::from_le_bytes(random)
    )));
    CLOSE_PROBES.with_borrow_mut(|probes| {
        probes.insert(
            tab,
            CloseProbe {
                target: target.clone(),
                navigation: None,
            },
        );
    });
    if let Err(error) = view.navigate(target.clone()) {
        cancel_tab_close(tab);
        return Err(error.to_string());
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(65)).await;
        browser::defer(&handle, move |app| {
            if close_probe_allowed(tab, &target) {
                cancel_tab_close(tab);
                crate::site_ui::cancel_tab(&app, tab);
                crate::closing::cancel(&app, tab);
                browser::emit(
                    &app,
                    "au://notice",
                    "Вкладка не закрылась. Повторите попытку.",
                );
            }
        });
    });
    Ok(())
}

fn track_tab_close(tab: u32, target: Option<&url::Url>, navigation: u64) -> bool {
    CLOSE_PROBES.with_borrow_mut(|probes| {
        let Some(probe) = probes.get_mut(&tab) else {
            return false;
        };
        if target == Some(&probe.target) {
            probe.navigation = Some(navigation);
            true
        } else {
            probes.remove(&tab);
            false
        }
    })
}

fn finish_tab_probe(tab: u32, navigation: u64) -> Option<CloseProbe> {
    CLOSE_PROBES.with_borrow_mut(|probes| {
        if probes
            .get(&tab)
            .is_some_and(|probe| probe.navigation == Some(navigation))
        {
            probes.remove(&tab)
        } else {
            None
        }
    })
}

fn source(view: &ICoreWebView2) -> Option<url::Url> {
    let mut raw = PWSTR::null();
    // WebView2 allocates the returned string with CoTaskMemAlloc.
    unsafe { view.Source(&mut raw).ok()? };
    url::Url::parse(&take_pwstr(raw)).ok()
}

fn title(view: &ICoreWebView2) -> windows::core::Result<String> {
    let mut raw = PWSTR::null();
    unsafe { view.DocumentTitle(&mut raw)? };
    Ok(take_pwstr(raw))
}

pub fn install(view: &Webview, id: u32, muted: bool) -> tauri::Result<()> {
    let app = view.app_handle().clone();
    view.with_webview(move |platform| {
        // The callbacks and controller stay on WebView2's STA UI thread.
        let result = unsafe { attach_events(platform.controller(), &app, id, muted) };
        if let Err(error) = result {
            eprintln!("Aurora: tab {id}: {error}");
        }
    })
}

unsafe fn attach_events(
    controller: ICoreWebView2Controller,
    app: &tauri::AppHandle,
    id: u32,
    muted: bool,
) -> windows::core::Result<()> {
    let view = controller.CoreWebView2()?;
    if let Err(error) = crate::windows_protection::attach(&view, app, id) {
        eprintln!("Aurora: блокировка запросов недоступна для вкладки {id}: {error}");
    }
    if muted {
        if let Ok(audio) = view.cast::<ICoreWebView2_8>() {
            let _ = audio.SetIsMuted(true);
        }
    }
    let mut token = 0;

    let navigation = Rc::new(Cell::new(0));
    let changed_document = Rc::new(Cell::new(false));
    let download_navigation = Rc::new(RefCell::new((None::<url::Url>, false)));
    let external = Rc::new(Cell::new(false));
    let external_handled = Rc::new(Cell::new(false));
    let external_available =
        crate::site_ui::attach_external(&view, app, id, external_handled.clone()).is_ok();
    let starting_navigation = navigation.clone();
    let starting_document = changed_document.clone();
    let starting_external = external.clone();
    let starting_external_handled = external_handled.clone();
    let starting_download = download_navigation.clone();
    let start_app = app.clone();
    view.add_NavigationStarting(
        &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
            if let Some(args) = args {
                let mut raw = PWSTR::null();
                args.Uri(&mut raw)?;
                let target = url::Url::parse(&take_pwstr(raw)).ok();
                #[cfg(all(windows, target_arch = "x86_64"))]
                if let Some(intent) = target.as_ref().and_then(|target| {
                    if !target.path().starts_with("/_aurora_install/") {
                        return None;
                    }
                    let current = sender.as_ref().and_then(source);
                    crate::chrome_store::store_install_intent(target, current.as_ref())
                }) {
                    args.SetCancel(true)?;
                    if let Some(extension) = intent.filter(|_| {
                        start_app
                            .state::<crate::core::store::AppState>()
                            .store_guard()
                            .active()
                            .is_some_and(|tab| tab.id == id && !tab.private)
                    }) {
                        browser::emit(&start_app, "au://store-install", (id, extension));
                    }
                    return Ok(());
                }
                #[cfg(not(target_arch = "x86_64"))]
                let _ = sender;
                let mut navigation_id = 0;
                args.NavigationId(&mut navigation_id)?;
                if starting_navigation.replace(navigation_id) != navigation_id {
                    starting_document.set(false);
                }
                let probing = tab_close_pending(id);
                if track_tab_close(id, target.as_ref(), navigation_id) {
                    return Ok(());
                }
                if probing {
                    crate::closing::cancel(&start_app, id);
                }
                let is_external = target.as_ref().is_some_and(urls::external_protocol);
                *starting_download.borrow_mut() = (target, false);
                starting_external.set(is_external);
                starting_external_handled.set(false);
                if is_external {
                    let mut initiated = BOOL::default();
                    args.IsUserInitiated(&mut initiated)?;
                    if !external_available || !initiated.as_bool() {
                        starting_external_handled.set(true);
                        args.SetCancel(true)?;
                        if !external_available && initiated.as_bool() {
                            browser::emit(
                                &start_app,
                                "au://notice",
                                "Для открытия внешних приложений обновите WebView2",
                            );
                        }
                    }
                    return Ok(());
                }
                browser::set_loading(&start_app, id, true);
            }
            Ok(())
        })),
        &mut token,
    )?;

    let address_app = app.clone();
    let source_document = changed_document.clone();
    let background_controller = controller.cast::<ICoreWebView2Controller2>().ok();
    view.add_SourceChanged(
        &SourceChangedEventHandler::create(Box::new(move |sender, args| {
            if let (Some(sender), Some(args)) = (sender, args) {
                if let Some(url) = source(&sender) {
                    if close_probe_allowed(id, &url) {
                        return Ok(());
                    }
                    let mut new_document = BOOL::default();
                    args.IsNewDocument(&mut new_document)?;
                    if new_document.as_bool() {
                        if let Some(controller) = &background_controller {
                            let tauri::window::Color(r, g, b, a) =
                                browser::page_background(&address_app, &url);
                            let _ = controller.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                                A: a,
                                R: r,
                                G: g,
                                B: b,
                            });
                        }
                        source_document.set(true);
                        crate::site_ui::cancel_tab(&address_app, id);
                        crate::find::stop(id);
                    }
                    browser::source_changed(&address_app, id, &url, !new_document.as_bool());
                }
            }
            Ok(())
        })),
        &mut token,
    )?;

    let history_app = app.clone();
    view.add_HistoryChanged(
        &HistoryChangedEventHandler::create(Box::new(move |sender, _| {
            if let Some(sender) = sender {
                let (mut back, mut forward) = (BOOL::default(), BOOL::default());
                sender.CanGoBack(&mut back)?;
                sender.CanGoForward(&mut forward)?;
                browser::history_changed(&history_app, id, back.as_bool(), forward.as_bool());
            }
            Ok(())
        })),
        &mut token,
    )?;

    let title_app = app.clone();
    view.add_DocumentTitleChanged(
        &DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
            if let Some(sender) = sender {
                if let Some(url) = source(&sender) {
                    browser::update_title(&title_app, id, &url, &title(&sender)?);
                }
            }
            Ok(())
        })),
        &mut token,
    )?;

    let load_app = app.clone();
    let completed_download = download_navigation.clone();
    let completed_document = changed_document.clone();
    view.add_NavigationCompleted(
        &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
            if let (Some(sender), Some(args)) = (sender, args) {
                let mut navigation_id = 0;
                args.NavigationId(&mut navigation_id)?;
                let closing = CLOSE_PROBES.with_borrow(|probes| {
                    probes
                        .get(&id)
                        .is_some_and(|probe| probe.navigation == Some(navigation_id))
                });
                if closing {
                    let mut success = BOOL::default();
                    args.IsSuccess(&mut success)?;
                    browser::defer(&load_app, move |app| {
                        if let Some(probe) = finish_tab_probe(id, navigation_id) {
                            let accepted = success.as_bool()
                                && app.get_webview(&format!("tab-{id}")).is_some_and(|view| {
                                    view.url().as_ref().is_ok_and(|url| url == &probe.target)
                                });
                            if accepted {
                                crate::closing::accepted(&app, id);
                            } else {
                                crate::closing::cancel(&app, id);
                            }
                        }
                    });
                    return Ok(());
                }
                if navigation.get() != 0 && navigation.get() != navigation_id {
                    return Ok(());
                }
                if external.replace(false) {
                    browser::cancel_loading(&load_app, id);
                    if !external_handled.replace(false)
                        && load_app
                            .state::<crate::core::store::AppState>()
                            .store_guard()
                            .tabs
                            .active_id
                            == id
                    {
                        browser::emit(
                            &load_app,
                            "au://notice",
                            "Приложение для этой ссылки не найдено",
                        );
                    }
                    return Ok(());
                }
                if completed_download.borrow().1 && !completed_document.get() {
                    browser::download_replaces_navigation(&load_app, id);
                    return Ok(());
                }
                let mut success = BOOL::default();
                args.IsSuccess(&mut success)?;
                if let Some(url) = source(&sender) {
                    if success.as_bool() {
                        browser::update_title(&load_app, id, &url, &title(&sender)?);
                        browser::completed(&load_app, id, &url, None);
                    } else {
                        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                        args.WebErrorStatus(&mut status)?;
                        let mut http_status = 0;
                        if let Ok(extended) =
                            args.cast::<ICoreWebView2NavigationCompletedEventArgs2>()
                        {
                            let _ = extended.HttpStatusCode(&mut http_status);
                        }
                        if navigation_was_interrupted(status, http_status, completed_document.get())
                        {
                            browser::cancel_loading(&load_app, id);
                        } else {
                            browser::completed(&load_app, id, &url, Some(page_problem(status)));
                        }
                    }
                }
            }
            Ok(())
        })),
        &mut token,
    )?;

    let process_app = app.clone();
    view.add_ProcessFailed(
        &ProcessFailedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            args.ProcessFailedKind(&mut kind)?;
            let (problem, replace) = match kind {
                COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => ("engine", true),
                COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => ("engine", false),
                COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => {
                    ("unresponsive", false)
                }
                _ => return Ok(()),
            };
            browser::defer(&process_app, move |app| {
                browser::engine_failed(&app, id, problem, replace)
            });
            Ok(())
        })),
        &mut token,
    )?;

    let zoom_app = app.clone();
    controller.add_ZoomFactorChanged(
        &ZoomFactorChangedEventHandler::create(Box::new(move |sender, _| {
            if let Some(sender) = sender {
                let mut zoom = 1.0;
                sender.ZoomFactor(&mut zoom)?;
                browser::zoom_changed(&zoom_app, id, zoom);
            }
            Ok(())
        })),
        &mut token,
    )?;

    let media_app = app.clone();
    let media_revision = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    view.add_ContainsFullScreenElementChanged(
        &ContainsFullScreenElementChangedEventHandler::create(Box::new(move |sender, _| {
            if let Some(sender) = sender {
                let mut fullscreen = BOOL::default();
                sender.ContainsFullScreenElement(&mut fullscreen)?;
                // Deferred callbacks can arrive out of order on rapid enter/exit.
                use std::sync::atomic::Ordering::Relaxed;
                let revision = media_revision.clone();
                let current = revision.fetch_add(1, Relaxed) + 1;
                browser::defer(&media_app, move |app| {
                    if revision.load(Relaxed) == current {
                        browser::media_fullscreen(&app, id, fullscreen.as_bool())
                    }
                });
            }
            Ok(())
        })),
        &mut token,
    )?;

    let _ = crate::find::attach(&view, app, id);
    attach_shortcuts(&controller, app, false)?;
    attach_popups(&view, app, id, &mut token)?;
    let download_app = app.clone();
    attach_downloads(&view, app, id, &mut token, move |args| {
        if changed_document.get() {
            return;
        }
        let address = (|| {
            let operation = unsafe { args.DownloadOperation() }.ok()?;
            let mut raw = PWSTR::null();
            unsafe { operation.Uri(&mut raw) }.ok()?;
            url::Url::parse(&take_pwstr(raw)).ok()
        })();
        let mut current = download_navigation.borrow_mut();
        if address.is_some() && current.0 == address {
            current.1 = true;
            drop(current);
            browser::download_replaces_navigation(&download_app, id);
        }
    })?;
    crate::site_ui::attach(&view, app, id);
    if let Ok(icons) = view.cast::<ICoreWebView2_15>() {
        let icon_app = app.clone();
        let _ = icons.add_FaviconChanged(
            &FaviconChangedEventHandler::create(Box::new(move |sender, _| {
                if let Some(sender) = sender {
                    capture_site_icon(&sender, &icon_app, id);
                }
                Ok(())
            })),
            &mut token,
        );
    }
    Ok(())
}

fn navigation_was_interrupted(
    status: COREWEBVIEW2_WEB_ERROR_STATUS,
    http_status: i32,
    changed_document: bool,
) -> bool {
    status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED
        || (!changed_document
            && (status == COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN
                || (status == COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED
                    && (200..300).contains(&http_status))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_drag_exposes_the_real_file_in_windows_shell_format() {
        use std::io::Write;
        use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::{
            OleInitialize, OleUninitialize, ReleaseStgMedium, CF_HDROP,
        };
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

        let mut fixture = tempfile::Builder::new()
            .prefix("Aurora — тест ")
            .suffix(".txt")
            .tempfile()
            .unwrap();
        fixture.write_all(b"drag fixture").unwrap();
        let path = fixture.path();
        let result = unsafe {
            OleInitialize(None).unwrap();
            let result = (|| {
                let data = download_drag_data(path)?;
                let mut medium = data.GetData(&FORMATETC {
                    cfFormat: CF_HDROP.0,
                    ptd: std::ptr::null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: -1,
                    tymed: TYMED_HGLOBAL.0 as u32,
                })?;
                let drop = HDROP(medium.u.hGlobal.0);
                let count = DragQueryFileW(drop, u32::MAX, None);
                let mut name = vec![0; DragQueryFileW(drop, 0, None) as usize + 1];
                let size = DragQueryFileW(drop, 0, Some(&mut name));
                ReleaseStgMedium(&mut medium);
                Ok::<_, windows::core::Error>((
                    count,
                    String::from_utf16_lossy(&name[..size as usize]),
                ))
            })();
            OleUninitialize();
            result
        };
        let (count, name) = result.unwrap();
        assert_eq!(count, 1);
        // The shell can expand the short Windows name of the temp directory.
        assert_eq!(
            std::fs::canonicalize(name).unwrap(),
            std::fs::canonicalize(path).unwrap()
        );
    }

    #[test]
    fn retry_source_is_a_page_and_not_the_original_download_url() {
        let url = |raw| url::Url::parse(raw).unwrap();
        assert!(download_source_page(
            url("https://e.invalid/file#here"),
            url("https://e.invalid/file")
        )
        .is_none());
        assert!(download_source_page(
            url("https://user:password@e.invalid/page"),
            url("https://e.invalid/file")
        )
        .is_none());
        assert!(
            download_source_page(url("file:///C:/test.html"), url("https://e.invalid/file"))
                .is_none()
        );
        assert_eq!(
            download_source_page(url("https://e.invalid/page"), url("https://e.invalid/file"))
                .as_deref(),
            Some("https://e.invalid/page")
        );
    }

    #[test]
    fn download_suggestion_leaves_an_existing_file_intact() {
        let directory =
            std::env::temp_dir().join(format!("aurora-download-path-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let existing = directory.join("report.txt");
        std::fs::write(&existing, b"existing").unwrap();
        assert_eq!(
            free_download_path(&existing).unwrap(),
            directory.join("report (1).txt")
        );
        assert_eq!(std::fs::read(&existing).unwrap(), b"existing");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn tab_close_requires_the_matching_target_and_navigation() {
        let tab = 9;
        let target = url::Url::parse("about:blank#aurora-close-test").unwrap();
        CLOSE_PROBES.with_borrow_mut(|probes| {
            probes.insert(
                tab,
                CloseProbe {
                    target: target.clone(),
                    navigation: None,
                },
            );
        });
        assert!(close_probe_allowed(tab, &target));
        assert!(!close_probe_allowed(tab + 1, &target));
        assert!(track_tab_close(tab, Some(&target), 42));
        assert!(finish_tab_probe(tab, 41).is_none());
        assert!(finish_tab_probe(tab, 42).is_some());
        assert!(!tab_close_pending(tab));
    }

    #[test]
    fn a_successful_response_without_a_new_document_can_be_a_download() {
        let aborted = COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED;
        assert!(navigation_was_interrupted(aborted, 200, false));
        assert!(!navigation_was_interrupted(aborted, 0, false));
        assert!(!navigation_was_interrupted(aborted, 200, true));
        assert!(!navigation_was_interrupted(
            COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED,
            0,
            false
        ));
    }
}

fn page_problem(status: COREWEBVIEW2_WEB_ERROR_STATUS) -> &'static str {
    match status {
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => "dns",
        COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => "offline",
        COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => "timeout",
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED => "tls",
        _ => "connection",
    }
}

unsafe fn attach_shortcuts(
    controller: &ICoreWebView2Controller,
    app: &tauri::AppHandle,
    downloads_only: bool,
) -> windows::core::Result<()> {
    let keyboard_app = app.clone();
    controller.add_AcceleratorKeyPressed(
        &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
            args.KeyEventKind(&mut kind)?;
            if !matches!(
                kind,
                COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
            ) {
                return Ok(());
            }
            let mut key = 0;
            args.VirtualKey(&mut key)?;
            let ctrl = GetKeyState(i32::from(VK_CONTROL.0)) < 0;
            let alt = GetKeyState(i32::from(VK_MENU.0)) < 0;
            let shift = GetKeyState(i32::from(VK_SHIFT.0)) < 0;
            let Some(action) = shortcut(key, ctrl, alt, shift) else {
                return Ok(());
            };
            if downloads_only && action != "downloads" {
                return Ok(());
            }
            args.SetHandled(true)?;
            let mut physical = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
            args.PhysicalKeyStatus(&mut physical)?;
            if !physical.WasKeyDown.as_bool() {
                browser::defer(&keyboard_app, move |app| {
                    if matches!(action, "address" | "settings" | "tab-list") {
                        if let Some(chrome) = app.get_webview("ui") {
                            let _ = chrome.set_focus();
                        }
                    }
                    browser::emit(&app, "au://shortcut", action);
                });
            }
            Ok(())
        })),
        &mut 0,
    )
}

fn capture_site_icon(view: &ICoreWebView2, app: &tauri::AppHandle, id: u32) {
    use crate::core::store::AppState;
    use crate::pages::site_icons;

    let Some(url) = source(view) else { return };
    if !urls::is_web(&url) {
        return;
    }
    let Ok(native) = view.cast::<ICoreWebView2_15>() else {
        return;
    };
    let app = app.clone();
    let callback = GetFaviconCompletedHandler::create(Box::new(move |result, stream| {
        result?;
        if let Some(stream) = stream {
            let mut bytes = vec![0; site_icons::MAX_ICON_BYTES + 1];
            let mut copied = 0;
            unsafe {
                stream
                    .Read(
                        bytes.as_mut_ptr().cast(),
                        bytes.len() as u32,
                        Some(&mut copied),
                    )
                    .ok()?
            };
            bytes.truncate(copied as usize);
            if !site_icons::is_png(&bytes) {
                return Ok(());
            }
            let state = app.state::<AppState>();
            let bytes: std::sync::Arc<[u8]> = bytes.into();
            let private = {
                let mut store = state.store_guard();
                let Some(tab) = store.tab_mut(id) else {
                    return Ok(());
                };
                if tab.url != url.as_str() || tab.favicon.as_deref() == Some(&*bytes) {
                    return Ok(());
                }
                tab.favicon = Some(bytes.clone());
                tab.favicon_revision = tab.favicon_revision.wrapping_add(1);
                tab.private
            };
            browser::sync(&app);
            if !private {
                if let Some(path) = site_icons::cache_path(&state.data_dir, &url) {
                    tauri::async_runtime::spawn_blocking(move || site_icons::store(&path, &bytes));
                }
            }
        }
        Ok(())
    }));
    let _ = unsafe { native.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &callback) };
}

pub fn capture_bookmarked_page(view: &Webview, id: u32) {
    let app = view.app_handle().clone();
    let _ = view.with_webview(move |platform| {
        if let Ok(view) = unsafe { platform.controller().CoreWebView2() } {
            capture_site_icon(&view, &app, id);
        }
    });
}

fn shortcut(key: u32, ctrl: bool, alt: bool, shift: bool) -> Option<&'static str> {
    match (key, ctrl, alt, shift) {
        (0x4C, true, false, false) | (0x44, false, true, false) => Some("address"),
        (0x54, true, false, false) => Some("newtab"),
        (0x54, true, false, true) => Some("reopen"),
        (0x4E, true, false, true) => Some("private"),
        (0x57, true, false, false) => Some("close"),
        (0x52, true, false, _) | (0x74, false, false, _) => Some("reload"),
        (0x44, true, false, false) => Some("bookmark"),
        (0x48, true, false, false) => Some("history"),
        (0x4A, true, false, false) => Some("downloads"),
        (0x50, true, false, false) => Some("print"),
        (0x46, true, false, false) => Some("find"),
        (0xBC, true, false, false) => Some("settings"),
        (0x09, true, false, false) => Some("next-tab"),
        (0x09, true, false, true) => Some("previous-tab"),
        (0x31..=0x39, true, false, false) => Some(
            [
                "tab-1", "tab-2", "tab-3", "tab-4", "tab-5", "tab-6", "tab-7", "tab-8", "tab-9",
            ][(key - 0x31) as usize],
        ),
        (0x25, false, true, false) => Some("back"),
        (0x27, false, true, false) => Some("forward"),
        (0x7A, false, false, false) => Some("fullscreen"),
        (0x49, true, false, true) | (0x7B, false, false, false) => Some("devtools"),
        _ => None,
    }
}

type PopupRequest = (
    ICoreWebView2NewWindowRequestedEventArgs,
    ICoreWebView2Deferral,
);

thread_local! {
    static NEXT_POPUP: Cell<u64> = const { Cell::new(0) };
    static PENDING_POPUPS: RefCell<HashMap<u64, PopupRequest>> = RefCell::new(HashMap::new());
}

unsafe fn attach_popups(
    view: &ICoreWebView2,
    app: &tauri::AppHandle,
    opener_id: u32,
    token: &mut i64,
) -> windows::core::Result<()> {
    let popup_app = app.clone();
    view.add_NewWindowRequested(
        &NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
            let Some(args) = args else { return Ok(()) };
            let mut initiated = BOOL::default();
            args.IsUserInitiated(&mut initiated)?;
            if !initiated.as_bool() {
                return Ok(());
            }
            let mut raw = PWSTR::null();
            args.Uri(&mut raw)?;
            let raw = take_pwstr(raw);
            let Ok(url) = url::Url::parse(&raw) else {
                return Ok(());
            };
            if urls::external_protocol(&url) {
                if let Some(origin) = sender.as_ref().and_then(source) {
                    return crate::site_ui::external_popup(
                        &popup_app, opener_id, &origin, &url, &args,
                    );
                }
                return args.SetHandled(true);
            }
            if !urls::is_web(&url) && raw != "about:blank" {
                return Ok(());
            }
            let deferral = args.GetDeferral()?;
            let key = NEXT_POPUP.with(|next| {
                let key = next.get();
                next.set(key.wrapping_add(1));
                key
            });
            PENDING_POPUPS.with_borrow_mut(|pending| pending.insert(key, (args, deferral)));
            browser::defer(&popup_app, move |app| {
                complete_popup(&app, opener_id, raw, key)
            });
            Ok(())
        })),
        token,
    )?;

    let close_app = app.clone();
    view.add_WindowCloseRequested(
        &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
            // Only windows created by web content may be closed by the site.
            if is_popup(opener_id) {
                browser::defer(&close_app, move |app| {
                    let _ = crate::closing::tabs(&app, vec![opener_id]);
                });
            }
            Ok(())
        })),
        token,
    )
}

thread_local! {
    static POPUPS: RefCell<std::collections::HashSet<u32>> = RefCell::new(std::collections::HashSet::new());
}

fn is_popup(id: u32) -> bool {
    POPUPS.with_borrow(|popups| popups.contains(&id))
}

pub fn forget_popup(id: u32) {
    POPUPS.with_borrow_mut(|popups| {
        popups.remove(&id);
    });
}

fn complete_popup(app: &tauri::AppHandle, opener_id: u32, address: String, key: u64) {
    if app.get_webview(&format!("tab-{opener_id}")).is_some() {
        let private = browser::is_private(app, opener_id);
        match browser::new_tab(app, Some(address.clone()), Some("about:blank"), private) {
            Ok(view) => {
                if let Ok(id) = view.label().trim_start_matches("tab-").parse() {
                    POPUPS.with_borrow_mut(|popups| {
                        popups.insert(id);
                    });
                }
                let fallback = view.clone();
                if view
                    .with_webview(move |platform| unsafe {
                        let Some((args, deferral)) =
                            PENDING_POPUPS.with_borrow_mut(|pending| pending.remove(&key))
                        else {
                            return;
                        };
                        let attached = platform
                            .controller()
                            .CoreWebView2()
                            .and_then(|native| args.SetNewWindow(&native));
                        let _ = deferral.Complete();
                        if attached.is_err() {
                            if let Ok(url) = url::Url::parse(&address) {
                                let _ = fallback.navigate(url);
                            }
                        }
                        let _ = fallback.set_focus();
                    })
                    .is_ok()
                {
                    return;
                }
            }
            Err(message) => browser::emit(app, "au://notice", message),
        }
    }
    if let Some((_, deferral)) = PENDING_POPUPS.with_borrow_mut(|pending| pending.remove(&key)) {
        let _ = unsafe { deferral.Complete() };
    }
}

thread_local! {
    static ACTIVE_DOWNLOADS: RefCell<HashMap<u64, ICoreWebView2DownloadOperation>> = RefCell::new(HashMap::new());
    static SAVE_PICKERS: RefCell<VecDeque<PendingSave>> = const { RefCell::new(VecDeque::new()) };
    pub(crate) static DOWNLOAD_PICKER_OPEN: Cell<bool> = const { Cell::new(false) };
}

struct PendingSave {
    tab: u32,
    args: ICoreWebView2DownloadStartingEventArgs,
    deferral: ICoreWebView2Deferral,
    suggestion: PathBuf,
    source_page: Option<String>,
}

fn queue_download_picker(
    app: &tauri::AppHandle,
    tab: u32,
    args: ICoreWebView2DownloadStartingEventArgs,
    suggestion: PathBuf,
    source_page: Option<String>,
) -> windows::core::Result<()> {
    unsafe {
        args.SetHandled(true)?;
        args.SetCancel(true)?;
    }
    if SAVE_PICKERS.with_borrow(|queue| queue.len() >= 8) {
        browser::emit(
            app,
            "au://notice",
            "Слишком много запросов на сохранение файла",
        );
        return Ok(());
    }
    let deferral = unsafe { args.GetDeferral()? };
    SAVE_PICKERS.with_borrow_mut(|queue| {
        queue.push_back(PendingSave {
            tab,
            args,
            deferral,
            suggestion,
            source_page,
        });
    });
    // The Windows picker pumps messages. Leave the WebView2 callback before showing it.
    resume_download_pickers(app);
    Ok(())
}

pub(crate) fn resume_download_pickers(app: &tauri::AppHandle) {
    if SAVE_PICKERS.with_borrow(|queue| !queue.is_empty()) {
        browser::defer(app, show_download_picker);
    }
}

fn show_download_picker(app: tauri::AppHandle) {
    if DOWNLOAD_PICKER_OPEN.with(Cell::get) {
        return;
    }
    let Some(save) = SAVE_PICKERS.with_borrow_mut(VecDeque::pop_front) else {
        return;
    };
    DOWNLOAD_PICKER_OPEN.with(|open| open.set(true));
    let view_label = if save.tab == 0 {
        "ui".to_owned()
    } else {
        format!("tab-{}", save.tab)
    };
    if app.get_webview(&view_label).is_some() {
        let suggested = free_download_path(&save.suggestion).unwrap_or(save.suggestion);
        let outcome = crate::windows_dialog::save_file(&app, &suggested).and_then(|path| {
            let Some(path) = path.filter(|_| app.get_webview(&view_label).is_some()) else {
                return Ok(());
            };
            download_parent(&path)?;
            if download_path_in_use(&path) {
                return Err("Этот файл уже загружается. Выберите другое имя.".into());
            }
            start_download(&app, save.tab, &save.args, path, save.source_page)
        });
        if let Err(message) = outcome {
            browser::emit(&app, "au://notice", message);
        }
    }
    let _ = unsafe { save.deferral.Complete() };
    DOWNLOAD_PICKER_OPEN.with(|open| open.set(false));
    resume_download_pickers(&app);
}

unsafe fn attach_downloads(
    view: &ICoreWebView2,
    app: &tauri::AppHandle,
    tab_id: u32,
    token: &mut i64,
    on_start: impl Fn(&ICoreWebView2DownloadStartingEventArgs) + 'static,
) -> windows::core::Result<()> {
    use crate::core::store::AppState;

    let view = view.cast::<ICoreWebView2_4>()?;
    let app = app.clone();
    view.add_DownloadStarting(
        &DownloadStartingEventHandler::create(Box::new(move |sender, args| {
            let Some(args) = args else { return Ok(()) };
            on_start(&args);
            let source_page = sender.as_ref().and_then(source).and_then(|document| {
                let operation = args.DownloadOperation().ok()?;
                let mut uri = PWSTR::null();
                operation.Uri(&mut uri).ok()?;
                let download = url::Url::parse(&take_pwstr(uri)).ok()?;
                download_source_page(document, download)
            });
            let state = app.state::<AppState>();
            let (directory, ask) = {
                let store = state.store_guard();
                (
                    store.settings.download_directory.clone(),
                    store.settings.ask_download_location,
                )
            };
            let mut raw = PWSTR::null();
            args.ResultFilePath(&mut raw)?;
            let suggested = std::path::PathBuf::from(take_pwstr(raw));
            let requested = if directory.is_empty() {
                suggested
            } else if let Some(name) = suggested.file_name() {
                std::path::Path::new(&directory).join(name)
            } else {
                suggested
            };
            if ask {
                return queue_download_picker(&app, tab_id, args, requested, source_page);
            }
            if let Err(message) = free_download_path(&requested)
                .and_then(|path| start_download(&app, tab_id, &args, path, source_page))
            {
                args.SetHandled(true)?;
                args.SetCancel(true)?;
                browser::emit(&app, "au://notice", message);
            }
            Ok(())
        })),
        token,
    )
}

fn start_download(
    app: &tauri::AppHandle,
    tab: u32,
    args: &ICoreWebView2DownloadStartingEventArgs,
    path: PathBuf,
    source_page: Option<String>,
) -> std::result::Result<(), String> {
    unsafe {
        args.SetResultFilePath(&HSTRING::from(path.as_os_str()))
            .and_then(|_| args.SetHandled(true))
            .map_err(|error| error.to_string())?;
    }
    let operation = unsafe { args.DownloadOperation() }.map_err(|error| error.to_string())?;
    let (_, total) = download_size(&operation);
    let state = app.state::<crate::core::store::AppState>();
    let id = state
        .downloads_guard()
        .start(path, total, browser::is_private(app, tab), source_page);
    let progress_app = app.clone();
    let status_app = app.clone();
    unsafe {
        let _ = operation.add_BytesReceivedChanged(
            &BytesReceivedChangedEventHandler::create(Box::new(move |operation, _| {
                if let Some(operation) = operation {
                    let (received, total) = download_size(&operation);
                    progress_app
                        .state::<crate::core::store::AppState>()
                        .downloads_guard()
                        .progress(id, received, total);
                }
                Ok(())
            })),
            &mut 0,
        );
        let _ = operation.add_StateChanged(
            &StateChangedEventHandler::create(Box::new(move |operation, _| {
                if let Some(operation) = operation {
                    update_download(&status_app, id, &operation)?;
                }
                Ok(())
            })),
            &mut 0,
        );
        args.SetCancel(false).map_err(|error| error.to_string())?;
    }
    ACTIVE_DOWNLOADS.with_borrow_mut(|items| items.insert(id, operation));
    state.save_downloads();
    browser::emit(app, "au://downloads", ());
    browser::emit(app, "au://notice", "Загрузка началась");
    Ok(())
}

fn download_source_page(mut document: url::Url, mut download: url::Url) -> Option<String> {
    let address = urls::web_address_without_credentials(document.as_str())?;
    document.set_fragment(None);
    download.set_fragment(None);
    (document != download).then_some(address)
}

fn download_parent(path: &Path) -> std::result::Result<&Path, String> {
    path.parent()
        .filter(|parent| path.is_absolute() && parent.is_dir())
        .ok_or_else(|| "Папка для сохранения недоступна".into())
}

fn download_path_in_use(path: &Path) -> bool {
    ACTIVE_DOWNLOADS.with_borrow(|items| {
        items.values().filter_map(download_path).any(|used| {
            used == path
                || used
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy())
        })
    })
}

fn free_download_path(requested: &Path) -> std::result::Result<PathBuf, String> {
    let folder = download_parent(requested)?;
    let stem = requested.file_stem().ok_or("Укажите имя файла")?;
    for index in 0..1000 {
        let candidate = if index == 0 {
            requested.to_owned()
        } else {
            let mut name = stem.to_os_string();
            name.push(format!(" ({index})"));
            if let Some(extension) = requested.extension() {
                name.push(".");
                name.push(extension);
            }
            folder.join(name)
        };
        if !candidate.try_exists().map_err(|error| error.to_string())?
            && !download_path_in_use(&candidate)
        {
            return Ok(candidate);
        }
    }
    Err("Не удалось подобрать свободное имя файла".into())
}

pub fn open_download(path: &std::path::Path) -> std::result::Result<(), String> {
    if !path.is_absolute() || !path.is_file() {
        return Err("Файл загрузки недоступен".into());
    }
    let result = unsafe {
        ShellExecuteW(
            None,
            windows::core::w!("open"),
            &HSTRING::from(path.as_os_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err("Windows не смогла открыть файл".into())
    }
}

pub fn drag_download(
    window: &tauri::Window,
    path: &std::path::Path,
) -> std::result::Result<(), String> {
    use windows::Win32::System::Ole::{
        IDropSource, OleInitialize, OleUninitialize, DROPEFFECT_COPY,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, VK_LBUTTON,
    };
    use windows::Win32::UI::Shell::SHDoDragDrop;

    if !path.is_absolute() || !path.is_file() {
        return Err("Файл загрузки недоступен".into());
    }
    let owner = window.hwnd().map_err(|error| error.to_string())?;
    unsafe {
        if GetAsyncKeyState(i32::from(VK_LBUTTON.0)) >= 0 {
            return Ok(());
        }
        OleInitialize(None).map_err(|error| error.to_string())?;
        let result = (|| {
            let data = download_drag_data(path)?;
            let _ = ReleaseCapture();
            SHDoDragDrop(Some(owner), &data, None::<&IDropSource>, DROPEFFECT_COPY)
        })();
        OleUninitialize();
        result
            .map(|_| ())
            .map_err(|error| format!("Не удалось перетащить файл: {error}"))
    }
}

unsafe fn download_drag_data(
    path: &std::path::Path,
) -> windows::core::Result<windows::Win32::System::Com::IDataObject> {
    use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName};
    let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
    item.BindToHandler(None, &BHID_DataObject)
}

fn download_path(operation: &ICoreWebView2DownloadOperation) -> Option<std::path::PathBuf> {
    let mut path = PWSTR::null();
    unsafe { operation.ResultFilePath(&mut path).ok()? };
    let path = std::path::PathBuf::from(take_pwstr(path));
    path.is_absolute().then_some(path)
}

fn download_size(operation: &ICoreWebView2DownloadOperation) -> (u64, Option<u64>) {
    let mut received = 0;
    let mut total = -1;
    unsafe {
        let _ = operation.BytesReceived(&mut received);
        let _ = operation.TotalBytesToReceive(&mut total);
    }
    (received.max(0) as u64, u64::try_from(total).ok())
}

fn update_download(
    app: &tauri::AppHandle,
    id: u64,
    operation: &ICoreWebView2DownloadOperation,
) -> windows::core::Result<()> {
    use crate::core::store::AppState;
    use crate::downloads::Status;

    let mut native_status = COREWEBVIEW2_DOWNLOAD_STATE::default();
    unsafe { operation.State(&mut native_status)? };
    let mut can_resume = BOOL::default();
    let mut error = None;
    let status = match native_status {
        COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED => Status::Complete,
        COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED => {
            let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
            unsafe {
                let _ = operation.InterruptReason(&mut reason);
                let _ = operation.CanResume(&mut can_resume);
            }
            match reason {
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED => Status::Paused,
                COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED => Status::Canceled,
                _ => {
                    error = Some(match reason {
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE => {
                            "Недостаточно места на диске"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED => {
                            "Отказано в доступе к папке"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY
                        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS
                        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED => {
                            "Загрузка заблокирована проверкой безопасности"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED => {
                            "Нет подключения к сети"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT => {
                            "Истекло время ожидания ответа"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FORBIDDEN
                        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_UNAUTHORIZED => {
                            "Сервер отклонил запрос"
                        }
                        _ => "Не удалось получить или сохранить файл",
                    });
                    Status::Interrupted
                }
            }
        }
        _ => Status::Running,
    };
    let can_resume = can_resume.as_bool() && status != Status::Canceled;
    let state = app.state::<AppState>();
    let (received, total) = download_size(operation);
    {
        let mut downloads = state.downloads_guard();
        downloads.progress(id, received, total);
        downloads.update(id, status, can_resume, download_path(operation), error);
    }
    if status != Status::Running && status != Status::Paused && !can_resume {
        ACTIVE_DOWNLOADS.with_borrow_mut(|items| items.remove(&id));
    }
    state.save_downloads();
    browser::emit(app, "au://downloads", ());
    match status {
        Status::Complete => browser::emit(app, "au://notice", "Файл загружен"),
        Status::Interrupted => browser::emit(app, "au://notice", "Загрузка прервана"),
        _ => {}
    }
    Ok(())
}

pub fn control_download(id: u64, action: &str) -> std::result::Result<(), String> {
    let operation = ACTIVE_DOWNLOADS
        .with_borrow(|items| items.get(&id).cloned())
        .ok_or("Загрузка уже завершилась")?;
    unsafe {
        match action {
            "pause" => operation.Pause(),
            "resume" => operation.Resume(),
            "cancel" => operation.Cancel(),
            _ => return Err("Неизвестное действие".into()),
        }
    }
    .map_err(|error| error.to_string())
}

pub fn install_chrome(view: &Webview) {
    let app = view.app_handle().clone();
    let _ = view.with_webview(move |platform| unsafe {
        let controller = platform.controller();
        let _ = attach_shortcuts(&controller, &app, true);
        if let Ok(view) = controller.CoreWebView2() {
            if let Ok(settings) = view.Settings() {
                let _ = settings.SetAreDefaultContextMenusEnabled(false);
            }
            let _ = attach_downloads(&view, &app, 0, &mut 0, |_| {});
        }
    });
}

pub fn install_top_drag_edge(window: &tauri::Window) -> tauri::Result<()> {
    let hwnd = window.hwnd()?;
    if !unsafe { SetWindowSubclass(hwnd, Some(top_drag_hit_test), 1, 0) }.as_bool() {
        return Err(tauri::Error::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

unsafe extern "system" fn top_drag_hit_test(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(top_drag_hit_test), id);
    }
    if matches!(message, WM_NCRBUTTONDOWN | WM_NCRBUTTONUP)
        && wparam.0 == HTCAPTION as usize
        && is_top_drag_pixel(hwnd, lparam, true)
    {
        return LRESULT(0);
    }
    let hit = DefSubclassProc(hwnd, message, wparam, lparam);
    if message == WM_NCHITTEST {
        let resize_edge = hit.0 == HTTOP as isize;
        let maximized_client = hit.0 == HTCLIENT as isize && IsZoomed(hwnd).as_bool();
        if (resize_edge || maximized_client) && is_top_drag_pixel(hwnd, lparam, resize_edge) {
            return LRESULT(HTCAPTION as isize);
        }
    }
    hit
}

fn is_top_drag_pixel(hwnd: HWND, lparam: LPARAM, include_outer_edge: bool) -> bool {
    // Keep the remaining top resize border and both corners available.
    let mut point = POINT {
        x: i32::from(lparam.0 as i16),
        y: i32::from((lparam.0 >> 16) as i16),
    };
    let mut frame = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut frame) }.is_ok() && point.y == frame.top {
        // A maximized window has a hidden outer resize frame. Fullscreen does not.
        return include_outer_edge;
    }
    unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() && point.y == 0
}

pub fn action(view: &Webview, action: &str) -> tauri::Result<()> {
    let action = action.to_owned();
    let app = view.app_handle().clone();
    view.with_webview(move |platform| unsafe {
        let result =
            platform
                .controller()
                .CoreWebView2()
                .and_then(|native| match action.as_str() {
                    "back" => native.GoBack(),
                    "forward" => native.GoForward(),
                    "reload" => native.Reload(),
                    "reload-uncached" => {
                        let fallback = native.clone();
                        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                            move |result, _| {
                                if result.is_err() {
                                    fallback.Reload()
                                } else {
                                    Ok(())
                                }
                            },
                        ));
                        native
                            .CallDevToolsProtocolMethod(
                                windows::core::w!("Page.reload"),
                                windows::core::w!("{\"ignoreCache\":true}"),
                                &done,
                            )
                            .or_else(|_| native.Reload())
                    }
                    "stop" => native.Stop(),
                    "print" => match native.cast::<ICoreWebView2_16>() {
                        Ok(print) => print.ShowPrintUI(COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER),
                        Err(_) => native.ExecuteScript(
                            windows::core::w!("window.print()"),
                            None::<&ICoreWebView2ExecuteScriptCompletedHandler>,
                        ),
                    },
                    _ => Ok(()),
                });
        if let Err(error) = result {
            browser::emit(&app, "au://notice", error.to_string());
        }
    })
}

pub fn set_muted(view: &Webview, muted: bool) -> tauri::Result<()> {
    view.with_webview(move |platform| unsafe {
        if let Ok(audio) = platform
            .controller()
            .CoreWebView2()
            .and_then(|view| view.cast::<ICoreWebView2_8>())
        {
            let _ = audio.SetIsMuted(muted);
        }
    })
}

#[tauri::command]
pub fn clipboard_text() -> std::result::Result<String, String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    unsafe {
        OpenClipboard(None).map_err(|_| "Буфер обмена занят. Повторите вставку.")?;
        let read = || {
            const UNICODE_TEXT: u32 = 13;
            let handle =
                GetClipboardData(UNICODE_TEXT).map_err(|_| "В буфере обмена нет текста")?;
            let block = HGLOBAL(handle.0);
            let length = GlobalSize(block) / 2;
            let pointer = GlobalLock(block).cast::<u16>();
            if pointer.is_null() {
                return Err("Не удалось прочитать буфер обмена");
            }
            let words = std::slice::from_raw_parts(pointer, length.min(65536));
            let end = words
                .iter()
                .position(|&word| word == 0)
                .unwrap_or(words.len());
            let text = String::from_utf16_lossy(&words[..end]);
            let _ = GlobalUnlock(block);
            Ok(text)
        };
        let result = read();
        let _ = CloseClipboard();
        result.map_err(str::to_owned)
    }
}

pub fn raise(view: &Webview) {
    let _ = view.with_webview(|platform| unsafe {
        let mut container = HWND::default();
        if platform.controller().ParentWindow(&mut container).is_ok() && !container.is_invalid() {
            let _ = SetWindowPos(
                container,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    });
}

struct GlassStream {
    view: ICoreWebView2,
    receiver: ICoreWebView2DevToolsProtocolEventReceiver,
    token: i64,
}

thread_local! {
    static GLASS_STREAM: RefCell<Option<GlassStream>> = const { RefCell::new(None) };
}

pub fn stop_glass_stream() {
    let stream = GLASS_STREAM.with_borrow_mut(Option::take);
    if let Some(stream) = stream {
        unsafe {
            let _ = stream
                .receiver
                .remove_DevToolsProtocolEventReceived(stream.token);
            let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
            let _ = stream.view.CallDevToolsProtocolMethod(
                windows::core::w!("Page.stopScreencast"),
                windows::core::w!("{}"),
                &done,
            );
        }
    }
}

pub fn start_glass_stream(view: &Webview, id: u32, bounds: [f64; 3], frames: tauri::ipc::Channel) {
    use base64::Engine;
    let app = view.app_handle().clone();
    let _ = view.with_webview(move |platform| unsafe {
        let Ok(view) = platform.controller().CoreWebView2() else { return };
        let Ok(receiver) = view.GetDevToolsProtocolEventReceiver(windows::core::w!("Page.screencastFrame")) else { return };
        let sender = view.clone();
        let mut token = 0;
        let mut last_sent = std::time::Instant::now() - std::time::Duration::from_secs(1);
        let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let mut raw = PWSTR::null();
            args.ParameterObjectAsJson(&mut raw)?;
            let json = take_pwstr(raw);
            #[derive(serde::Deserialize)]
            struct Frame<'a> {
                data: &'a str,
                #[serde(rename = "sessionId")]
                session: u32,
            }
            let Ok(frame) = serde_json::from_str::<Frame<'_>>(&json) else { return Ok(()) };
            let ack = HSTRING::from(format!(r#"{{"sessionId":{}}}"#, frame.session));
            let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
            let _ = sender.CallDevToolsProtocolMethod(windows::core::w!("Page.screencastFrameAck"), &ack, &done);
            let now = std::time::Instant::now();
            if now.duration_since(last_sent).as_millis() < 12
                || !app.state::<crate::core::store::AppState>().store_guard().active().is_some_and(|tab| tab.id == id && !tab.private)
            {
                return Ok(());
            }
            let mut body = Vec::with_capacity(24 + frame.data.len() * 3 / 4 + 3);
            for value in bounds {
                body.extend_from_slice(&value.to_le_bytes());
            }
            if base64::engine::general_purpose::STANDARD.decode_vec(frame.data, &mut body).is_ok() {
                last_sent = now;
                let _ = frames.send(tauri::ipc::InvokeResponseBody::Raw(body));
            }
            Ok(())
        }));
        if receiver.add_DevToolsProtocolEventReceived(&handler, &mut token).is_err() { return }
        GLASS_STREAM.with_borrow_mut(|slot| {
            *slot = Some(GlassStream { view: view.clone(), receiver, token });
        });
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|result, _| {
            if let Err(error) = result { eprintln!("Aurora: поток стекла WebView2: {error}"); }
            Ok(())
        }));
        let _ = view.CallDevToolsProtocolMethod(
            windows::core::w!("Page.startScreencast"),
            windows::core::w!(r#"{"format":"jpeg","quality":77,"maxWidth":1440,"maxHeight":1080,"everyNthFrame":1}"#),
            &done,
        );
    });
}

pub fn wait_page_scroll(view: &Webview, on_scroll: impl FnOnce(bool) + Send + 'static) {
    // Listen only while a visible glass surface requests frames. The listener
    // removes itself on scroll, timeout or navigation, without page IPC bindings.
    let expression = r#"new Promise(resolve => {
        const finish = moved => {
            clearTimeout(timer);
            removeEventListener('scroll', scrolled, true);
            resolve(moved);
        };
        const scrolled = () => finish(true);
        const timer = setTimeout(() => finish(false), 1250);
        addEventListener('scroll', scrolled, { capture: true, passive: true, once: true });
    })"#;
    let _ = view.with_webview(move |platform| unsafe {
        let Ok(native) = platform.controller().CoreWebView2() else {
            return;
        };
        let request = serde_json::json!({
            "expression": expression,
            "awaitPromise": true,
            "returnByValue": true
        });
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
            move |result, response| {
                let moved = result.is_ok()
                    && serde_json::from_str::<serde_json::Value>(&response)
                        .ok()
                        .is_some_and(|output| output["result"]["value"] == true);
                on_scroll(moved);
                Ok(())
            },
        ));
        let _ = native.CallDevToolsProtocolMethod(
            windows::core::w!("Runtime.evaluate"),
            &HSTRING::from(request.to_string()),
            &done,
        );
    });
}

pub fn scroll_page(view: &Webview, x: f64, y: f64, dx: f64, dy: f64, modifiers: u8) {
    let _ = view.with_webview(move |platform| unsafe {
        let controller = platform.controller();
        let mut zoom = 1.0;
        if controller.ZoomFactor(&mut zoom).is_err() || zoom <= 0.0 {
            return;
        }
        let Ok(native) = controller.CoreWebView2() else {
            return;
        };
        let params = serde_json::json!({
            "type": "mouseWheel", "x": x / zoom, "y": y / zoom,
            "deltaX": dx / zoom, "deltaY": dy / zoom, "modifiers": modifiers,
            "pointerType": "mouse"
        });
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
        let _ = native.CallDevToolsProtocolMethod(
            windows::core::w!("Input.dispatchMouseEvent"),
            &HSTRING::from(params.to_string()),
            &done,
        );
    });
}

pub fn capture_page_frame(
    view: &Webview,
    quality: u8,
    on_image: impl FnOnce(&str) + Send + 'static,
) {
    let _ = view.with_webview(move |platform| unsafe {
        let Ok(native) = platform.controller().CoreWebView2() else {
            return;
        };
        let callback =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, payload| {
                if result.is_ok() {
                    #[derive(serde::Deserialize)]
                    struct Screenshot<'a> {
                        data: &'a str,
                    }
                    if let Ok(frame) = serde_json::from_str::<Screenshot<'_>>(&payload) {
                        on_image(frame.data);
                    }
                }
                Ok(())
            }));
        let parameters = HSTRING::from(format!(
            r#"{{"format":"jpeg","quality":{quality},"captureBeyondViewport":false}}"#
        ));
        let _ = native.CallDevToolsProtocolMethod(
            windows::core::w!("Page.captureScreenshot"),
            &parameters,
            &callback,
        );
    });
}
