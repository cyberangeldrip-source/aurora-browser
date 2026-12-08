#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod activation;
mod browser;
#[cfg(all(windows, target_arch = "x86_64"))]
mod chrome_store;
mod closing;
mod commands;
mod core;
mod downloads;
#[cfg(windows)]
mod find;
mod migration;
mod onboarding;
#[cfg(windows)]
mod os_integration;
mod pages;
mod profiles;
#[cfg(windows)]
mod site_ui;
#[cfg(windows)]
mod tab_previews;
#[cfg(all(windows, target_arch = "x86_64"))]
mod update;
mod window_size;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_dialog;
#[cfg(windows)]
mod windows_extensions;
#[cfg(windows)]
mod windows_protection;

use tauri::utils::config::WindowEffectsConfig;
use tauri::utils::{WindowEffect, WindowEffectState};
use tauri::{Manager, WebviewUrl};

use crate::core::{store::AppState, urls};

pub mod layout {
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::Mutex;
    use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Rect};

    use crate::core::store::AppState;

    #[derive(Default)]
    pub struct ActiveView(Mutex<Option<String>>);

    #[derive(Default)]
    pub struct ChromeBounds(Mutex<Option<(f64, f64, f64)>>);

    pub struct NativeDragEdge;

    pub fn chrome_top(window: &tauri::Window, strip: f64) -> tauri::Result<f64> {
        // A maximized window's resize frame is offscreen. Leave the first
        // physical pixel of the client area to Windows, above the WebView.
        if strip > 0.0
            && window.try_state::<NativeDragEdge>().is_some()
            && window.is_maximized()?
            && !window.is_fullscreen()?
        {
            return Ok(1.0 / window.scale_factor()?);
        }
        Ok(0.0)
    }

    pub fn metrics(app: &AppHandle) -> tauri::Result<(f64, f64, f64, f64)> {
        let state = app.state::<AppState>();
        let window = app.get_window("main").ok_or(tauri::Error::WindowNotFound)?;
        let scale = window.scale_factor()?;
        let size = window.inner_size()?;
        let width = f64::from(size.width) / scale;
        let height = f64::from(size.height) / scale;
        let (compact, show_tabs, show_bookmarks) = {
            let settings = &state.store_guard().settings;
            (
                settings.compact,
                settings.show_tab_row,
                settings.show_bookmark_bar,
            )
        };
        let strip = if state.media_fullscreen.load(Relaxed) != 0 {
            0.0
        } else {
            let address = if compact { 42.0 } else { 52.0 };
            address + if show_tabs { 44.0 } else { 0.0 } + if show_bookmarks { 36.0 } else { 0.0 }
        };
        let available = (height - strip).max(0.0);
        let overlay = if state.onboarding.pending() {
            available
        } else {
            f64::from(state.ui_overlay.load(Relaxed)).min(available)
        };
        Ok((width, height, strip, overlay))
    }

    pub fn relayout(app: &AppHandle) -> tauri::Result<()> {
        let (width, height, strip, overlay) = metrics(app)?;
        if width < 1.0 || height < 1.0 {
            return Ok(());
        }
        let state = app.state::<AppState>();
        let active = state.store_guard().active().map(|tab| tab.label.clone());
        let visibility = app.state::<ActiveView>();
        let (previous, active, changed) = {
            let mut visible = visibility
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let desired = active
                .filter(|_| {
                    !state.onboarding.pending() && (cfg!(windows) || overlay == 0.0 || strip == 0.0)
                })
                .filter(|label| app.get_webview(label).is_some());
            let changed = *visible != desired;
            let previous = if changed { visible.clone() } else { None };
            *visible = desired.clone();
            (previous, desired, changed)
        };
        if let Some(view) = active.and_then(|label| app.get_webview(&label)) {
            view.set_bounds(Rect {
                position: LogicalPosition::new(0.0, strip).into(),
                size: LogicalSize::new(width, (height - strip).max(1.0)).into(),
            })?;
            if changed {
                view.show()?;
            }
        }
        if let Some(view) = previous.and_then(|label| app.get_webview(&label)) {
            view.hide()?;
        }
        if changed && state.ui_overlay.load(Relaxed) == 10_000 {
            crate::browser::set_page_covered(app, true);
        }
        position_chrome(app, width, strip, overlay, changed)
    }

    pub fn update_overlay(app: &AppHandle) -> tauri::Result<()> {
        if !cfg!(windows) {
            return relayout(app);
        }
        let (width, _, strip, overlay) = metrics(app)?;
        position_chrome(app, width, strip, overlay, false)
    }

    fn position_chrome(
        app: &AppHandle,
        width: f64,
        strip: f64,
        overlay: f64,
        _restack: bool,
    ) -> tauri::Result<()> {
        if let Some(ui) = app.get_webview("ui") {
            let state = app.state::<ChromeBounds>();
            let previous = *state.0.lock().unwrap_or_else(|error| error.into_inner());
            if strip == 0.0 && overlay == 0.0 {
                if previous.is_some() {
                    ui.hide()?;
                    *state.0.lock().unwrap_or_else(|error| error.into_inner()) = None;
                }
                return Ok(());
            }
            let top = chrome_top(&ui.window(), strip)?;
            let bounds = (width.max(1.0), (strip + overlay - top).max(1.0), top);
            #[cfg(windows)]
            if overlay > 0.0 && (_restack || previous != Some(bounds)) {
                crate::windows::raise(&ui);
            }
            if previous != Some(bounds) {
                ui.set_bounds(Rect {
                    position: LogicalPosition::new(0.0, bounds.2).into(),
                    size: LogicalSize::new(bounds.0, bounds.1).into(),
                })?;
                if previous.is_none() {
                    ui.show()?;
                }
                *state.0.lock().unwrap_or_else(|error| error.into_inner()) = Some(bounds);
            }
        }
        Ok(())
    }

    pub fn set_theme(app: &AppHandle) {
        if let Some(window) = app.get_window("main") {
            let state = app.state::<AppState>();
            let theme = match state.store_guard().settings.theme.as_str() {
                "system" => None,
                "light" => Some(tauri::Theme::Light),
                _ => Some(tauri::Theme::Dark),
            };
            let _ = window.set_theme(theme);
        }
    }
}

fn run(launch: activation::Launch) -> tauri::Result<()> {
    let invoke: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
        commands::navigate,
        commands::tab_action,
        commands::add_tab,
        commands::activate_tab,
        commands::close_tab,
        commands::move_tab,
        commands::tab_context_action,
        commands::edit_tab_group,
        commands::toggle_tab_group,
        commands::reopen_tab,
        commands::ui_state,
        commands::save_settings,
        commands::set_site_protection,
        onboarding::finish_onboarding,
        commands::set_ui_overlay,
        commands::glass_frame,
        commands::wait_glass_scroll,
        commands::scroll_page_under_chrome,
        commands::toggle_bookmark,
        commands::bookmark_in_folder,
        commands::edit_bookmark,
        commands::move_bookmark,
        commands::remove_bookmark_by_id,
        commands::history_clear,
        commands::support_report,
        commands::suggest,
        commands::plugins_list,
        commands::plugin_set_enabled,
        commands::plugin_get_code,
        commands::plugin_set_code,
        commands::plugins_open_folder,
        commands::export_data,
        commands::import_data,
        commands::browser_sources,
        commands::preview_browser_import,
        commands::import_browser,
        commands::import_bookmark_html,
        commands::profiles_list,
        commands::profile_create,
        commands::profile_open,
        commands::window_ctl,
        commands::window_state,
        commands::win_drag,
        commands::focus_chrome,
        commands::downloads_state,
        commands::download_action,
        commands::open_downloads_folder,
    ];
    #[cfg(windows)]
    let vault_invoke: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
        commands::import_password_csv,
        commands::password_accounts,
        commands::fill_password,
        commands::browser_extensions,
        windows_extensions::choose_extension_folder,
        commands::password_manage,
        os_integration::system_integration,
        os_integration::set_autostart,
        os_integration::default_browser_settings,
        site_ui::site_request,
        site_ui::resolve_site_request,
        site_ui::site_permissions,
        site_ui::set_site_permission,
        site_ui::clear_current_site_data,
        site_ui::clear_profile_site_data,
        find::find_page,
        windows::clipboard_text,
        windows_dialog::choose_download_directory,
        commands::choose_browser_source,
        tab_previews::tab_preview,
    ];
    #[cfg(all(windows, target_arch = "x86_64"))]
    let update_invoke: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
        update::update_check,
        chrome_store::inspect_store_extension,
        chrome_store::install_store_extension,
        chrome_store::open_extension_popup,
        chrome_store::update_store_extensions,
        update::update_install,
        update::update_last_result,
    ];
    tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol("aurora", |ctx, request, responder| {
            if request.uri().path().trim_matches('/') == "do" {
                let app = ctx.app_handle().clone();
                let webview = ctx.webview_label().to_owned();
                tauri::async_runtime::spawn_blocking(move || {
                    responder.respond(pages::handle(&app, &webview, request));
                });
            } else {
                responder.respond(pages::handle(
                    ctx.app_handle(),
                    ctx.webview_label(),
                    request,
                ));
            }
        })
        .setup(move |app| {
            let root = match std::env::var_os("AURORA_DATA_DIR") {
                Some(path) => std::path::PathBuf::from(path),
                None => app.path().app_data_dir()?,
            };
            let profile = profiles::ActiveProfile::from_args(root)?;
            let path = profile.path();
            let state = match AppState::init(path.clone()) {
                Ok(state) => state,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    activation::send(&path, &launch)?;
                    std::process::exit(0);
                }
                Err(error) => return Err(error.into()),
            };
            if let Some(target) = &launch.target {
                let mut store = state.store_guard();
                if store.tabs.tabs.len() == 1 && store.tabs.tabs[0].url == urls::page_home() {
                    let tab = &mut store.tabs.tabs[0];
                    *tab = core::model::Tab::new(tab.id, target.clone());
                } else {
                    let tab = store.allocate_tab(target.clone());
                    store.tabs.active_id = tab.id;
                    store.tabs.tabs.push(tab);
                }
            }
            let chrome_profile = state.data_dir.join("Chrome");
            app.manage(state);
            #[cfg(windows)]
            tauri::async_runtime::spawn_blocking(crate::core::protection::warm_lists);
            app.manage(migration::ChosenSources::default());
            app.manage(profile);
            app.manage(layout::ActiveView::default());
            app.manage(layout::ChromeBounds::default());
            #[cfg(windows)]
            app.manage(tab_previews::TabPreviews::default());
            #[cfg(all(windows, target_arch = "x86_64"))]
            app.manage(update::Updater::default());
            #[cfg(all(windows, target_arch = "x86_64"))]
            app.manage(chrome_store::ChromeStore::default());
            app.manage(activation::watch(app.handle(), &path)?);

            let size = window_size::WindowSize::load(app.handle(), &path);
            app.manage(window_size::WindowSize::new(size));
            let mut builder = tauri::window::WindowBuilder::new(app, "main")
                .title("Aurora")
                .inner_size(size.width, size.height)
                .min_inner_size(
                    window_size::MIN_WIDTH.min(size.width),
                    window_size::MIN_HEIGHT.min(size.height),
                )
                .maximized(size.maximized)
                .decorations(false)
                .transparent(cfg!(any(windows, target_os = "macos")))
                .resizable(true)
                .center()
                .shadow(true)
                .visible(false);
            if cfg!(windows) {
                builder = builder.effects(WindowEffectsConfig {
                    effects: vec![WindowEffect::Mica],
                    state: Some(WindowEffectState::Active),
                    radius: None,
                    color: None,
                    interactive: false,
                });
            }
            let window = builder.build()?;
            #[cfg(windows)]
            match crate::windows::install_top_drag_edge(&window) {
                Ok(()) => {
                    app.manage(layout::NativeDragEdge);
                }
                Err(error) => {
                    eprintln!("Aurora: не удалось настроить верхнюю границу окна: {error}");
                }
            }
            layout::set_theme(app.handle());
            let (width, _, strip, overlay) = layout::metrics(app.handle())?;
            let top = layout::chrome_top(&window, strip)?;
            let mut chrome =
                tauri::webview::WebviewBuilder::new("ui", WebviewUrl::App("strip.html".into()))
                    .accept_first_mouse(true)
                    .data_directory(chrome_profile)
                    .transparent(true)
                    .on_navigation(urls::is_chrome)
                    .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny);
            if app.try_state::<layout::NativeDragEdge>().is_some() {
                chrome = chrome.initialization_script("window.__AURORA_NATIVE_DRAG_EDGE__ = true;");
            }
            let _ui = window.add_child(
                chrome,
                tauri::LogicalPosition::new(0.0, top),
                tauri::LogicalSize::new(width, (strip + overlay - top).max(1.0)),
            )?;
            #[cfg(windows)]
            crate::windows::install_chrome(&_ui);

            let handle = app.handle().clone();
            let sizing_window = window.clone();
            window.on_window_event(move |event| {
                if matches!(
                    event,
                    tauri::WindowEvent::Resized(_) | tauri::WindowEvent::ScaleFactorChanged { .. }
                ) {
                    handle
                        .state::<window_size::WindowSize>()
                        .observe(&sizing_window);
                    let _ = layout::relayout(&handle);
                    browser::emit(&handle, "au://viewport", ());
                }
            });

            window.show()?;
            #[cfg(all(windows, target_arch = "x86_64"))]
            chrome_store::start_updates(app.handle().clone());
            browser::defer(app.handle(), move |app| {
                let active = app.state::<AppState>().store_guard().tabs.active_id;
                if !app.state::<AppState>().onboarding.pending() {
                    match browser::activate(&app, active, false) {
                        Ok(()) => {
                            #[cfg(all(windows, target_arch = "x86_64"))]
                            app.state::<update::Updater>().startup_ready();
                        }
                        Err(error) => browser::emit(&app, "au://notice", error),
                    }
                }
                activation::drain(&app);
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            #[cfg(all(windows, target_arch = "x86_64"))]
            if matches!(
                event,
                tauri::WindowEvent::Moved(_)
                    | tauri::WindowEvent::Resized(_)
                    | tauri::WindowEvent::ScaleFactorChanged { .. }
                    | tauri::WindowEvent::CloseRequested { .. }
            ) {
                chrome_store::close_popup(window.app_handle());
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                browser::defer(window.app_handle(), |app| closing::window(&app));
            }
        })
        .invoke_handler(move |request: tauri::ipc::Invoke<tauri::Wry>| {
            if request.message.webview_ref().label() == "ui" {
                #[cfg(all(windows, target_arch = "x86_64"))]
                if matches!(
                    request.message.command(),
                    "update_check"
                        | "update_install"
                        | "update_last_result"
                        | "inspect_store_extension"
                        | "install_store_extension"
                        | "open_extension_popup"
                        | "update_store_extensions"
                ) {
                    return update_invoke(request);
                }
                #[cfg(windows)]
                if matches!(
                    request.message.command(),
                    "import_password_csv"
                        | "password_accounts"
                        | "fill_password"
                        | "browser_extensions"
                        | "choose_extension_folder"
                        | "password_manage"
                        | "system_integration"
                        | "set_autostart"
                        | "default_browser_settings"
                        | "site_request"
                        | "resolve_site_request"
                        | "site_permissions"
                        | "set_site_permission"
                        | "clear_current_site_data"
                        | "clear_profile_site_data"
                        | "find_page"
                        | "clipboard_text"
                        | "choose_download_directory"
                        | "choose_browser_source"
                        | "tab_preview"
                ) {
                    return vault_invoke(request);
                }
                invoke(request)
            } else {
                request
                    .resolver
                    .reject("Команда доступна только интерфейсу Aurora");
                true
            }
        })
        .run(tauri::generate_context!())
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    if let Some(command) = args.next() {
        #[cfg(all(windows, target_arch = "x86_64"))]
        if command == "--apply-update" {
            if let Err(error) = update::apply_worker() {
                eprintln!("Aurora: {error}");
                std::process::exit(1);
            }
            return;
        }
        if command == "--import-brave" {
            print_migration_result(migration::migrate_brave());
            return;
        }
        #[cfg(windows)]
        if command == "--import-passwords" {
            let result = args
                .next()
                .ok_or("Укажите файл CSV".into())
                .and_then(|path| migration::passwords::import_file(std::path::Path::new(&path)));
            print_migration_result(result);
            return;
        }
        #[cfg(windows)]
        if command == "--register-browser" || command == "--unregister-browser" {
            let result = if command == "--register-browser" {
                os_integration::register_browser()
            } else {
                os_integration::unregister_browser()
            };
            if let Err(error) = result {
                eprintln!("Aurora: {error}");
                std::process::exit(1);
            }
            return;
        }
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    let _runtime_guard = update::runtime_guard();
    let result = activation::Launch::parse(std::env::args_os().skip(1))
        .and_then(|launch| run(launch).map_err(|error| error.to_string()));
    if let Err(error) = result {
        eprintln!("Aurora: {error}");
        #[cfg(windows)]
        {
            use ::windows::core::HSTRING;
            use ::windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
            let message = HSTRING::from(format!("Не удалось запустить Aurora.\n\n{error}"));
            let title = ::windows::core::w!("Aurora");
            // No application window is available after a startup error.
            unsafe { MessageBoxW(None, &message, title, MB_OK | MB_ICONERROR) };
        }
        std::process::exit(1);
    }
}

fn print_migration_result(result: Result<impl serde::Serialize, String>) {
    match result {
        Ok(summary) => println!(
            "{}",
            serde_json::to_string(&summary).expect("valid summary")
        ),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}
