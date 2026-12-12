use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::browser;
use crate::core::{
    model::{BackupTab, Bookmark, PluginInfo, Settings, TabGroupEdit, APP_VERSION},
    store::AppState,
    urls,
};
use crate::downloads::{Download, Status};
use crate::layout;
use crate::migration;

#[tauri::command]
pub fn navigate(app: AppHandle, input: String) -> Result<(), String> {
    browser::visit(&app, &input)
}

#[tauri::command]
pub fn tab_action(app: AppHandle, action: String, id: Option<u32>) -> Result<(), String> {
    if id.is_some_and(|id| app.state::<AppState>().store_guard().tabs.active_id != id) {
        return Ok(());
    }
    if action == "home" {
        let state = app.state::<AppState>();
        let home = {
            let store = state.store_guard();
            if store.active().is_some_and(|tab| tab.private) {
                urls::page("private")
            } else {
                store.settings.homepage.clone()
            }
        };
        return browser::visit(&app, &home);
    }
    let view = match browser::active_webview(&app) {
        Some(view) => view,
        None if action == "reload" => {
            let state = app.state::<AppState>();
            let id = state.store_guard().tabs.active_id;
            return browser::activate(&app, id, true);
        }
        None => return Err("Нет активной страницы".into()),
    };
    let state = app.state::<AppState>();
    match action.as_str() {
        "devtools" => view.open_devtools(),
        "zoom-in" | "zoom-out" | "zoom-reset" => {
            let scale = {
                let mut store = state.store_guard();
                let id = store.tabs.active_id;
                let tab = store.tab_mut(id).ok_or("Вкладка закрыта")?;
                let previous = tab.zoom.unwrap_or(1.0);
                let scale = match action.as_str() {
                    "zoom-in" => (previous + 0.1).min(3.0),
                    "zoom-out" => (previous - 0.1).max(0.5),
                    _ => 1.0,
                };
                tab.zoom = Some(scale);
                scale
            };
            view.set_zoom(scale).map_err(|error| error.to_string())?;
            browser::sync(&app);
        }
        "back" | "forward" | "reload" | "stop" | "print" => {
            #[cfg(windows)]
            {
                let active_id = state.store_guard().tabs.active_id;
                let protection_changed = action == "reload"
                    && state
                        .protection_reloads
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&active_id);
                crate::windows::action(
                    &view,
                    if protection_changed {
                        "reload-uncached"
                    } else {
                        &action
                    },
                )
                .map_err(|error| error.to_string())?;
            }
            #[cfg(not(windows))]
            {
                let script = match action.as_str() {
                    "back" => "history.back()",
                    "forward" => "history.forward()",
                    "reload" => "location.reload()",
                    "stop" => "window.stop()",
                    "print" => "window.print()",
                    _ => unreachable!(),
                };
                view.eval(script).map_err(|error| error.to_string())?;
            }
        }
        _ => return Err("Неизвестная команда вкладки".into()),
    }
    Ok(())
}

#[tauri::command]
pub async fn add_tab(
    app: AppHandle,
    url: Option<String>,
    private: Option<bool>,
) -> Result<(), String> {
    browser::on_main(app, move |app| {
        browser::new_tab(app, url, None, private.unwrap_or(false)).map(|_| ())
    })
    .await
}

#[tauri::command]
pub async fn activate_tab(app: AppHandle, id: u32) -> Result<(), String> {
    browser::on_main(app, move |app| browser::activate(app, id, true)).await
}

#[tauri::command]
pub async fn close_tab(app: AppHandle, id: u32) -> Result<(), String> {
    browser::on_main(app, move |app| crate::closing::tabs(app, vec![id])).await
}

#[tauri::command]
pub fn move_tab(app: AppHandle, id: u32, before: Option<u32>) -> bool {
    let state = app.state::<AppState>();
    {
        let mut store = state.store_guard();
        if !store.move_tab(id, before) {
            return false;
        }
        state.save_tabs(&store);
    }
    browser::sync(&app);
    true
}

#[tauri::command]
pub fn edit_tab_group(app: AppHandle, id: u32, edit: TabGroupEdit) -> Result<(), String> {
    let state = app.state::<AppState>();
    {
        let mut store = state.store_guard();
        store.edit_tab_group(id, edit)?;
        state.save_tabs(&store);
    }
    browser::sync(&app);
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextAction {
    Reload,
    Pin,
    Unpin,
    Mute,
    Unmute,
    NewInGroup,
    CloseGroup,
    CloseOthers,
    CloseRight,
}

#[tauri::command]
pub async fn tab_context_action(
    app: AppHandle,
    id: u32,
    action: ContextAction,
) -> Result<(), String> {
    browser::on_main(app, move |app| {
        let state = app.state::<AppState>();
        match action {
            ContextAction::Pin | ContextAction::Unpin => {
                let mut store = state.store_guard();
                store.set_pinned(id, matches!(action, ContextAction::Pin))?;
                state.save_tabs(&store);
            }
            ContextAction::Mute | ContextAction::Unmute => {
                #[cfg(windows)]
                {
                    let muted = matches!(action, ContextAction::Mute);
                    let mut store = state.store_guard();
                    let tab = store.tab_mut(id).ok_or("Вкладка закрыта")?;
                    if let Some(view) = app.get_webview(&tab.label) {
                        crate::windows::set_muted(&view, muted)
                            .map_err(|error| error.to_string())?;
                    }
                    tab.muted = muted;
                    state.save_tabs(&store);
                }
                #[cfg(not(windows))]
                return Err("Управление звуком вкладки доступно в Windows".into());
            }
            ContextAction::Reload => {
                let label = state
                    .store_guard()
                    .tab_mut(id)
                    .ok_or("Вкладка закрыта")?
                    .label
                    .clone();
                if let Some(view) = app.get_webview(&label) {
                    #[cfg(windows)]
                    crate::windows::action(&view, "reload").map_err(|error| error.to_string())?;
                    #[cfg(not(windows))]
                    view.eval("location.reload()")
                        .map_err(|error| error.to_string())?;
                }
            }
            ContextAction::NewInGroup => {
                let (private, group) = {
                    let mut store = state.store_guard();
                    let tab = store.tab_mut(id).ok_or("Вкладка закрыта")?;
                    (
                        tab.private,
                        tab.group.as_ref().ok_or("У вкладки нет группы")?.id.clone(),
                    )
                };
                browser::new_tab(app, None, None, private)?;
                let mut store = state.store_guard();
                let active = store.tabs.active_id;
                store.edit_tab_group(active, TabGroupEdit::Join { id: group })?;
                state.save_tabs(&store);
            }
            ContextAction::CloseGroup | ContextAction::CloseOthers | ContextAction::CloseRight => {
                let targets = {
                    let store = state.store_guard();
                    let tabs = &store.tabs.tabs;
                    let index = tabs
                        .iter()
                        .position(|tab| tab.id == id)
                        .ok_or("Вкладка закрыта")?;
                    let anchor = &tabs[index];
                    tabs.iter()
                        .enumerate()
                        .filter(|(position, tab)| match action {
                            ContextAction::CloseGroup => {
                                anchor.group.as_ref().is_some_and(|group| {
                                    tab.private == anchor.private
                                        && tab
                                            .group
                                            .as_ref()
                                            .is_some_and(|item| item.id == group.id)
                                })
                            }
                            ContextAction::CloseOthers => !tab.pinned && tab.id != id,
                            ContextAction::CloseRight => !tab.pinned && *position > index,
                            _ => false,
                        })
                        .map(|(_, tab)| tab.id)
                        .collect::<Vec<_>>()
                };
                return crate::closing::tabs(app, targets.into_iter().rev().collect());
            }
        }
        browser::sync(app);
        Ok(())
    })
    .await
}

#[tauri::command]
pub fn toggle_tab_group(app: AppHandle, id: u32) -> Result<(), String> {
    let state = app.state::<AppState>();
    {
        let mut store = state.store_guard();
        store.toggle_tab_group(id)?;
        state.save_tabs(&store);
    }
    browser::sync(&app);
    Ok(())
}

#[tauri::command]
pub async fn reopen_tab(app: AppHandle, id: Option<u32>) -> Result<(), String> {
    browser::on_main(app, move |app| browser::reopen(app, id)).await
}

#[tauri::command]
pub fn ui_state(app: AppHandle) -> Value {
    let state = app.state::<AppState>();
    let store = state.store_guard();
    let tab = store.active();
    let url = tab.map_or("", |tab| &tab.url);
    let tabs: Vec<_> = store
        .tabs
        .tabs
        .iter()
        .map(|tab| {
            json!({
                "id": tab.id,
                "url": tab.url,
                "title": tab.title,
                "private": tab.private,
                "pinned": tab.pinned,
                "muted": tab.muted,
                "group": tab.group,
                "faviconRevision": tab.favicon_revision,
            })
        })
        .collect();
    let private = tab.is_some_and(|tab| tab.private);
    let recently_closed: Vec<_> = if private {
        Vec::new()
    } else {
        store
            .tabs
            .recently_closed
            .iter()
            .rev()
            .map(
                |tab| json!({"id": tab.id, "title": tab.title, "url": tab.url, "group": tab.group}),
            )
            .collect()
    };
    let protection_site = url::Url::parse(url).ok().and_then(|url| {
        crate::core::protection::site_key(&url).map(|site| {
            (
                site.to_owned(),
                store.settings.protection_sites.get(site).copied(),
            )
        })
    });
    json!({
        "settings": store.settings,
        "tabs": tabs,
        "activeTabId": store.tabs.active_id,
        "private": private,
        "mediaFullscreen": state.media_fullscreen.load(Relaxed) != 0,
        "currentUrl": url,
        "protectionSite": protection_site,
        "loading": tab.is_some_and(|tab| tab.loading),
        "failed": tab.is_some_and(|tab| tab.failed),
        "problem": tab.and_then(|tab| tab.problem),
        "canBack": tab.is_some_and(|tab| tab.can_back),
        "canForward": tab.is_some_and(|tab| tab.can_forward),
        "zoom": tab.and_then(|tab| tab.zoom).unwrap_or(1.0),
        "bookmarked": store.bookmarks.iter().any(|bookmark| bookmark.url == url),
        "canBookmark": urls::bookmark_url(url).is_some(),
        "canReopen": !recently_closed.is_empty(),
        "recentlyClosed": recently_closed,
        "bookmarks": store.bookmarks,
        "meta": {
            "version": APP_VERSION,
            "dataDir": state.data_dir.display().to_string(),
            "updates": cfg!(all(windows, target_arch = "x86_64")),
            "chromeStore": cfg!(all(windows, target_arch = "x86_64")),
            "welcome": state.onboarding.pending(),
            "recoveryNotices": state.recovery_notices,
        },
    })
}

#[tauri::command]
pub fn save_settings(app: AppHandle, mut settings: Settings) -> Settings {
    settings.sanitize();
    let state = app.state::<AppState>();
    let (update_page, update_layout, update_theme, update_wallpaper, update_material) = {
        let mut store = state.store_guard();
        settings
            .protection_sites
            .clone_from(&store.settings.protection_sites);
        let new_theme = settings.theme != store.settings.theme;
        let animations_changed = settings.animations != store.settings.animations;
        let update_wallpaper =
            animations_changed || settings.animated_wallpaper != store.settings.animated_wallpaper;
        let update_material = settings.optical_glass != store.settings.optical_glass
            || settings.glass_opacity != store.settings.glass_opacity
            || settings.blur_strength != store.settings.blur_strength;
        let update_page = new_theme
            || settings.show_protection_stats != store.settings.show_protection_stats
            || settings.accent != store.settings.accent
            || animations_changed
            || settings.search_engine != store.settings.search_engine;
        let update_layout = settings.compact != store.settings.compact
            || settings.show_tab_row != store.settings.show_tab_row
            || settings.show_bookmark_bar != store.settings.show_bookmark_bar;
        let changed_retention =
            settings.history_retention_days != store.settings.history_retention_days;
        let changed_restore = settings.restore_session != store.settings.restore_session
            || settings.record_history != store.settings.record_history;
        if settings.record_history != store.settings.record_history {
            store.tabs.recently_closed.clear();
        }
        #[cfg(windows)]
        if settings.protection_mode != store.settings.protection_mode {
            mark_protection_reload(&state, &store, |site| {
                settings.protection_for(site) != store.settings.protection_for(site)
            });
        }
        store.settings = settings.clone();
        if changed_retention {
            store.prune_history();
            state.save_history(&store);
        }
        if changed_restore {
            state.save_tabs(&store);
            state.save_closed_tabs(&store);
        }
        state.save_settings(&store);
        (
            update_page,
            update_layout,
            new_theme,
            update_wallpaper,
            update_material,
        )
    };
    if update_theme {
        layout::set_theme(&app);
    }
    #[cfg(windows)]
    if !settings.tab_previews {
        app.state::<crate::tab_previews::TabPreviews>().clear();
    }
    if update_layout {
        let _ = layout::relayout(&app);
    }
    if update_wallpaper {
        browser::set_wallpaper(&app, settings.animated_wallpaper && settings.animations);
    }
    if update_material {
        browser::set_glass_material(&app, &settings);
    }
    if update_page {
        browser::refresh_internal(&app);
    }
    settings
}

#[tauri::command]
pub fn set_site_protection(
    app: AppHandle,
    id: u32,
    address: String,
    mode: Option<crate::core::protection::Mode>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut store = state.store_guard();
    let tab = store
        .active()
        .filter(|tab| tab.id == id && tab.url == address && !tab.private)
        .ok_or("Сайт уже сменился или открыт в приватной вкладке")?;
    let url = url::Url::parse(&tab.url).map_err(|error| error.to_string())?;
    let key =
        crate::core::protection::site_key(&url).ok_or("Для этой страницы нет настройки защиты")?;
    #[cfg(windows)]
    let previous = store.settings.protection_for(key);
    if let Some(mode) = mode {
        store.settings.protection_sites.insert(key.to_owned(), mode);
    } else {
        store.settings.protection_sites.remove(key);
    }
    #[cfg(windows)]
    if previous != store.settings.protection_for(key) {
        mark_protection_reload(&state, &store, |site| site == key);
    }
    state.save_settings(&store);
    drop(store);
    browser::sync(&app);
    Ok(())
}

#[cfg(windows)]
fn mark_protection_reload(
    state: &AppState,
    store: &crate::core::store::Store,
    changed: impl Fn(&str) -> bool,
) {
    let mut pending = state
        .protection_reloads
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    pending.retain(|id| store.tabs.tabs.iter().any(|tab| tab.id == *id));
    for tab in &store.tabs.tabs {
        if url::Url::parse(&tab.url)
            .ok()
            .is_some_and(|url| crate::core::protection::site_key(&url).is_some_and(&changed))
        {
            pending.insert(tab.id);
        }
    }
}

#[tauri::command]
pub fn set_ui_overlay(app: AppHandle, pixels: u32) -> Result<(), String> {
    let pixels = pixels.min(10_000);
    let state = app.state::<AppState>();
    let previous = state.ui_overlay.swap(pixels, Relaxed);
    if previous == pixels {
        return Ok(());
    }
    if let Err(error) = layout::update_overlay(&app) {
        state.ui_overlay.store(previous, Relaxed);
        return Err(error.to_string());
    }
    Ok(())
}

#[tauri::command]
pub async fn glass_frame(app: AppHandle, id: u32) -> Option<Value> {
    #[cfg(windows)]
    {
        let (send, mut receive) = tauri::async_runtime::channel(1);
        let handle = app.clone();
        app.run_on_main_thread(move || {
            if !handle.state::<AppState>().store_guard().active().is_some_and(|tab| tab.id == id && !tab.private) {
                return;
            }
            let Ok((width, height, top, _)) = layout::metrics(&handle) else { return };
            let Some(window) = handle.get_window("main") else { return };
            let Ok(chrome_top) = layout::chrome_top(&window, top) else { return };
            let Some(view) = browser::active_webview(&handle) else { return };
            if width > 0.0 && height > top {
                crate::windows::capture_page_frame(&view, 76, move |image| {
                    let _ = send.try_send(json!({ "image": image, "width": width, "height": height - top, "top": top - chrome_top }));
                });
            }
        }).ok()?;
        tokio::time::timeout(std::time::Duration::from_millis(650), receive.recv())
            .await
            .ok()?
    }
    #[cfg(not(windows))]
    {
        let _ = (app, id);
        None
    }
}

#[derive(serde::Deserialize)]
pub struct PageWheel {
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    modifiers: u8,
}

#[tauri::command]
pub fn set_glass_stream(
    app: AppHandle,
    id: u32,
    frames: tauri::ipc::Channel,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let handle = app.clone();
        app.run_on_main_thread(move || {
            crate::windows::stop_glass_stream();
            if !handle
                .state::<AppState>()
                .store_guard()
                .active()
                .is_some_and(|tab| tab.id == id && !tab.private)
            {
                return;
            }
            let Ok((width, height, strip, _)) = layout::metrics(&handle) else {
                return;
            };
            let Some(window) = handle.get_window("main") else {
                return;
            };
            let Ok(chrome_top) = layout::chrome_top(&window, strip) else {
                return;
            };
            if let Some(view) = browser::active_webview(&handle) {
                crate::windows::start_glass_stream(
                    &view,
                    id,
                    [width, height - strip, strip - chrome_top],
                    frames,
                );
            }
        })
        .map_err(|error| error.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = (app, id, frames);
        Ok(())
    }
}

#[tauri::command]
pub fn stop_glass_stream(app: AppHandle) -> Result<(), String> {
    #[cfg(windows)]
    return app
        .run_on_main_thread(crate::windows::stop_glass_stream)
        .map_err(|error| error.to_string());
    #[cfg(not(windows))]
    {
        let _ = app;
        Ok(())
    }
}

#[tauri::command]
pub async fn wait_glass_scroll(app: AppHandle, id: u32) -> bool {
    #[cfg(windows)]
    {
        let (send, mut receive) = tauri::async_runtime::channel(1);
        let handle = app.clone();
        let queued = app.run_on_main_thread(move || {
            let state = handle.state::<AppState>();
            if state.ui_overlay.load(Relaxed) == 0
                || !state
                    .store_guard()
                    .active()
                    .is_some_and(|tab| tab.id == id && !tab.private)
            {
                return;
            }
            if let Some(view) = browser::active_webview(&handle) {
                crate::windows::wait_page_scroll(&view, move |moved| {
                    let _ = send.try_send(moved);
                });
            }
        });
        if queued.is_err() {
            return false;
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), receive.recv())
            .await
            .ok()
            .flatten()
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let _ = (app, id);
        false
    }
}

#[tauri::command]
pub fn scroll_page_under_chrome(app: AppHandle, id: u32, wheel: PageWheel) -> Result<(), String> {
    #[cfg(windows)]
    {
        let handle = app.clone();
        app.run_on_main_thread(move || {
            let state = handle.state::<AppState>();
            if state.ui_overlay.load(Relaxed) == 0 || state.store_guard().tabs.active_id != id {
                return;
            }
            let Ok((width, height, strip, _)) = layout::metrics(&handle) else {
                return;
            };
            let Some(window) = handle.get_window("main") else {
                return;
            };
            let Ok(top) = layout::chrome_top(&window, strip) else {
                return;
            };
            let y = wheel.y + top - strip;
            if !(0.0..width).contains(&wheel.x) || !(0.0..height - strip).contains(&y) {
                return;
            }
            if let Some(view) = browser::active_webview(&handle) {
                crate::windows::scroll_page(
                    &view,
                    wheel.x,
                    y,
                    wheel.dx.clamp(-8192.0, 8192.0),
                    wheel.dy.clamp(-8192.0, 8192.0),
                    wheel.modifiers & 15,
                );
            }
        })
        .map_err(|error| error.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = (
            app,
            id,
            wheel.x,
            wheel.y,
            wheel.dx,
            wheel.dy,
            wheel.modifiers,
        );
        Ok(())
    }
}

#[tauri::command]
pub fn toggle_bookmark(app: AppHandle) -> Result<bool, String> {
    let state = app.state::<AppState>();
    let bookmarked = {
        let mut store = state.store_guard();
        let tab = store.active().ok_or("Нет активной вкладки")?;
        let url = urls::bookmark_url(&tab.url).ok_or("Можно сохранять закладки на сайты")?;
        let title = tab.title.clone();
        let previous = store
            .bookmarks
            .iter()
            .find(|bookmark| bookmark.url == url)
            .map(|bookmark| bookmark.id);
        let bookmarked = if let Some(id) = previous {
            store.remove_bookmark(id);
            false
        } else {
            store.add_bookmark(url, &title);
            true
        };
        state.save_bookmarks(&store);
        bookmarked
    };
    #[cfg(windows)]
    if bookmarked {
        let active_id = state.store_guard().tabs.active_id;
        if let Some(view) = browser::active_webview(&app) {
            crate::windows::capture_bookmarked_page(&view, active_id);
        }
    }
    browser::sync(&app);
    browser::refresh_home(&app);
    Ok(bookmarked)
}

#[tauri::command]
pub fn bookmark_in_folder(app: AppHandle, folder: Vec<String>) -> Result<String, String> {
    let state = app.state::<AppState>();
    let (active, notice) = {
        let mut store = state.store_guard();
        if folder.is_empty()
            || !store
                .bookmarks
                .iter()
                .any(|bookmark| bookmark.is_on_bar() && bookmark.folder.starts_with(&folder))
        {
            return Err("Папка закладок больше недоступна".into());
        }
        let tab = store.active().ok_or("Нет активной вкладки")?;
        let active = tab.id;
        let url = urls::bookmark_url(&tab.url).ok_or("Можно сохранять закладки на сайты")?;
        let title = tab.title.clone();
        let previous = store
            .bookmarks
            .iter()
            .find(|bookmark| bookmark.url == url)
            .map(|bookmark| (bookmark.id, bookmark.title.clone()));
        let notice = if let Some((id, title)) = previous {
            if !store.edit_bookmark(id, title, folder, false, Some(true))? {
                return Ok("Страница уже в этой папке".into());
            }
            "Закладка перемещена в папку"
        } else {
            store.add_bookmark_in(url, &title, folder);
            "Закладка добавлена в папку"
        };
        state.save_bookmarks(&store);
        (active, notice)
    };
    #[cfg(windows)]
    if let Some(view) = app.get_webview(&format!("tab-{active}")) {
        crate::windows::capture_bookmarked_page(&view, active);
    }
    #[cfg(not(windows))]
    let _ = active;
    browser::sync(&app);
    browser::refresh_home(&app);
    Ok(notice.into())
}

#[tauri::command]
pub fn edit_bookmark(
    app: AppHandle,
    id: u64,
    title: String,
    folder: Vec<String>,
    whole_folder: Option<bool>,
    on_bar: Option<bool>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    {
        let mut store = state.store_guard();
        if !store.edit_bookmark(id, title, folder, whole_folder.unwrap_or(false), on_bar)? {
            return Ok(());
        }
        state.save_bookmarks(&store);
    }
    browser::sync(&app);
    browser::refresh_home(&app);
    Ok(())
}

#[tauri::command]
pub fn move_bookmark(app: AppHandle, id: u64, before: Option<u64>, bar: Option<bool>) -> bool {
    reorder_bookmark(&app, id, before, bar.unwrap_or(false))
}

pub(crate) fn reorder_bookmark(app: &AppHandle, id: u64, before: Option<u64>, bar: bool) -> bool {
    let state = app.state::<AppState>();
    {
        let mut store = state.store_guard();
        let changed = if bar {
            store.move_bookmark_bar(id, before)
        } else {
            store.move_bookmark(id, before)
        };
        if !changed {
            return false;
        }
        state.save_bookmarks(&store);
    }
    browser::sync(app);
    browser::refresh_home(app);
    true
}

#[tauri::command]
pub fn remove_bookmark_by_id(app: AppHandle, id: u64) -> bool {
    let state = app.state::<AppState>();
    let removed = {
        let mut store = state.store_guard();
        let removed = store.remove_bookmark(id);
        if removed {
            state.save_bookmarks(&store);
        }
        removed
    };
    if removed {
        browser::sync(&app);
        browser::refresh_home(&app);
    }
    removed
}

#[tauri::command]
pub fn support_report() -> String {
    let runtime = tauri::webview_version().unwrap_or_else(|_| "версия недоступна".into());
    #[cfg(windows)]
    let system = {
        let current = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
        let build = current.as_ref().ok().and_then(|key| {
            let number: String = key.get_value("CurrentBuildNumber").ok()?;
            let number: u32 = number.parse().ok()?;
            Some(match key.get_value::<u32, _>("UBR") {
                Ok(revision) => format!("{number}.{revision}"),
                Err(_) => number.to_string(),
            })
        });
        build.map_or_else(
            || "Windows".into(),
            |build| format!("Windows, сборка {build}"),
        )
    };
    #[cfg(not(windows))]
    let system = std::env::consts::OS;
    let engine = if cfg!(windows) { "WebView2" } else { "WebKit" };
    format!(
        "Aurora {}\n{engine} {runtime}\n{system} ({})",
        crate::core::model::APP_VERSION,
        std::env::consts::ARCH
    )
}

#[tauri::command]
pub async fn history_clear(app: AppHandle) -> Result<(), String> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        let mut store = state.store_guard();
        store.history.clear();
        store.tabs.recently_closed.clear();
        state.save_history(&store);
        state.save_closed_tabs(&store);
        drop(store);
        state.flush_saves()
    })
    .await
    .map_err(|_| "Не удалось очистить историю")??;
    browser::on_main(app, |app| {
        browser::refresh_history(app);
        browser::sync(app);
        Ok(())
    })
    .await
}

#[tauri::command]
pub fn suggest(app: AppHandle, q: String) -> Vec<Value> {
    let needle = q.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let state = app.state::<AppState>();
    let store = state.store_guard();
    let mut seen = HashSet::new();
    let mut matches = |url: &str, title: &str| {
        (matches_suggestion(url, &needle) || matches_suggestion(title, &needle))
            && seen.insert(url.to_owned())
    };
    let active = store.active();
    let private = active.is_some_and(|tab| tab.private);
    let mut result = Vec::with_capacity(10);
    result.extend(
        store
            .tabs
            .tabs
            .iter()
            .filter(|tab| tab.id != store.tabs.active_id && tab.private == private)
            .filter(|tab| matches(&tab.url, &tab.title))
            .take(3)
            .map(|tab| json!({"kind":"tab", "id": tab.id, "title": tab.title, "url": tab.url })),
    );
    if private {
        return result;
    }
    result.extend(
        store
            .bookmarks
            .iter()
            .filter(|item| matches(&item.url, &item.title))
            .take(3)
            .map(|item| json!({ "kind": "bookmark", "title": item.title, "url": item.url })),
    );
    result.extend(
        store
            .history
            .iter()
            .rev()
            .filter(|item| matches(&item.url, &item.title))
            .take(5)
            .map(|item| json!({ "kind": "history", "title": item.title, "url": item.url })),
    );
    result
}

fn matches_suggestion(text: &str, lowercase: &str) -> bool {
    if !text.is_ascii() || !lowercase.is_ascii() {
        return text.to_lowercase().contains(lowercase);
    }
    let bytes = lowercase.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return true;
    };
    text.as_bytes().windows(bytes.len()).any(|window| {
        window[0].to_ascii_lowercase() == first && window[1..].eq_ignore_ascii_case(rest)
    })
}

#[tauri::command]
pub async fn plugins_list(app: AppHandle) -> Vec<PluginInfo> {
    let state = app.state::<AppState>();
    let mut plugins = state.plugins_guard();
    plugins.refresh();
    plugins.list().to_vec()
}

#[tauri::command]
pub async fn plugin_set_enabled(app: AppHandle, id: String, enabled: bool) -> Result<(), String> {
    app.state::<AppState>()
        .plugins_guard()
        .set_enabled(&id, enabled)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn plugin_get_code(app: AppHandle, id: String) -> Result<(String, String), String> {
    app.state::<AppState>()
        .plugins_guard()
        .get_code(&id)
        .ok_or_else(|| "Плагин не найден".into())
}

#[tauri::command]
pub async fn plugin_set_code(
    app: AppHandle,
    id: String,
    css: String,
    js: String,
    hosts: Option<String>,
) -> Result<(), String> {
    app.state::<AppState>()
        .plugins_guard()
        .set_code(&id, &css, &js, hosts.as_deref())
        .map_err(|error| error.to_string())
}

fn open_folder(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let executable = "explorer.exe";
    #[cfg(target_os = "macos")]
    let executable = "open";
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let executable = "xdg-open";
    std::process::Command::new(executable)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub fn downloads_state(app: AppHandle) -> Vec<Download> {
    let state = app.state::<AppState>();
    let private = state.store_guard().active().is_some_and(|tab| tab.private);
    let entries = state.downloads_guard().visible(private);
    entries
}

#[tauri::command]
pub fn open_downloads_folder(app: AppHandle) -> Result<(), String> {
    let custom = app
        .state::<AppState>()
        .store_guard()
        .settings
        .download_directory
        .clone();
    let folder = if custom.is_empty() {
        app.path()
            .download_dir()
            .map_err(|error| error.to_string())?
    } else {
        std::path::PathBuf::from(custom)
    };
    if !folder.is_dir() {
        return Err("Папка загрузок недоступна".into());
    }
    open_folder(&folder)
}

#[tauri::command]
pub async fn download_action(app: AppHandle, id: u64, action: String) -> Result<(), String> {
    browser::on_main(app, move |app| {
        let item = downloads_state(app.clone())
            .into_iter()
            .find(|item| item.id == id)
            .ok_or("Загрузка недоступна в текущем сеансе")?;
        let action = action.as_str();
        if action == "source"
            && matches!(item.status, Status::Interrupted | Status::Canceled)
            && !item.can_resume
        {
            let address = item.source_page.ok_or("Исходная страница недоступна")?;
            return browser::new_tab(app, Some(address), None, item.private).map(|_| ());
        }
        #[cfg(windows)]
        if action == "open" && item.status == Status::Complete {
            return crate::windows::open_download(&item.path);
        }
        #[cfg(windows)]
        if action == "drag" && item.status == Status::Complete {
            let window = app.get_window("main").ok_or("Окно Aurora закрыто")?;
            return crate::windows::drag_download(&window, &item.path);
        }
        if action == "folder" {
            #[cfg(windows)]
            if item.status == Status::Complete && item.path.is_absolute() && item.path.is_file() {
                return crate::windows_dialog::reveal_file(&item.path);
            }
            let folder = item
                .path
                .parent()
                .filter(|path| path.is_absolute() && path.is_dir())
                .ok_or("Папка файла недоступна")?;
            return open_folder(folder);
        }
        let allowed = match action {
            "pause" => item.status == Status::Running,
            "resume" => item.can_resume,
            "cancel" => matches!(item.status, Status::Running | Status::Paused) || item.can_resume,
            _ => false,
        };
        if !allowed {
            return Err("Эта команда сейчас недоступна".into());
        }
        #[cfg(windows)]
        return crate::windows::control_download(id, action);
        #[cfg(not(windows))]
        Err("Управление загрузками доступно в Windows".into())
    })
    .await
}

#[tauri::command]
pub fn plugins_open_folder(app: AppHandle) -> Result<(), String> {
    let path = app.state::<AppState>().plugins_guard().dir().to_owned();
    open_folder(&path)
}

#[tauri::command]
pub fn export_data(app: AppHandle) -> Result<String, String> {
    let state = app.state::<AppState>();
    let store = state.store_guard();
    let tabs = store
        .tabs
        .tabs
        .iter()
        .filter_map(BackupTab::from_open_tab)
        .collect::<Vec<_>>();
    serde_json::to_string_pretty(&json!({
        "app": "aurora-browser",
        "version": 2,
        "settings": store.settings,
        "bookmarks": store.bookmarks,
        "tabs": tabs,
    }))
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn import_data(app: AppHandle, payload: String) -> Result<String, String> {
    #[derive(serde::Deserialize)]
    struct Import {
        settings: Option<Settings>,
        bookmarks: Option<Vec<Bookmark>>,
        tabs: Option<Vec<BackupTab>>,
    }
    if payload.len() > 8 * 1024 * 1024 {
        return Err("Допустимый размер файла — до 8 МБ".into());
    }
    let data: Import =
        serde_json::from_str(&payload).map_err(|error| format!("Некорректный JSON. {error}"))?;
    if data.settings.is_none() && data.bookmarks.is_none() && data.tabs.is_none() {
        return Err("В файле нет настроек, закладок или вкладок Aurora".into());
    }
    let results = browser::on_main(app.clone(), move |app| {
        let mut results = Vec::new();
        if let Some(settings) = data.settings {
            save_settings(app.clone(), settings);
            results.push("Настройки обновлены".to_owned());
        }
        if let Some(bookmarks) = data.bookmarks {
            let state = app.state::<AppState>();
            let mut store = state.store_guard();
            store.replace_bookmarks(bookmarks);
            state.save_bookmarks(&store);
            results.push(format!(
                "Закладок импортировано — {}",
                store.bookmarks.len()
            ));
            drop(store);
            browser::refresh_home(app);
        }
        if let Some(tabs) = data.tabs {
            let state = app.state::<AppState>();
            let mut store = state.store_guard();
            let added = store.merge_backup_tabs(tabs);
            state.save_tabs(&store);
            results.push(format!("Вкладок добавлено — {added}"));
        }
        browser::sync(app);
        Ok(results)
    })
    .await?;
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().flush_saves())
        .await
        .map_err(|_| "Не удалось сохранить импортированные данные")??;
    Ok(results.join(". "))
}

#[tauri::command]
pub async fn browser_sources(app: AppHandle) -> Result<Vec<migration::Source>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut sources = migration::sources();
        sources.extend(app.state::<migration::ChosenSources>().all());
        sources
    })
    .await
    .map_err(|_| "Не удалось определить браузеры".into())
}

#[cfg(windows)]
#[tauri::command]
pub async fn choose_browser_source(
    app: AppHandle,
) -> Result<Option<Vec<migration::Source>>, String> {
    let path = browser::on_main(app.clone(), |app| {
        crate::windows_dialog::choose_directory(
            app,
            windows::core::w!("Выберите папку профиля браузера"),
            None,
        )
    })
    .await?;
    let Some(path) = path else { return Ok(None) };
    tauri::async_runtime::spawn_blocking(move || {
        let sources = migration::scan_chosen_directory(&path)?;
        Ok(Some(
            app.state::<migration::ChosenSources>().replace(sources),
        ))
    })
    .await
    .map_err(|_| "Не удалось проверить выбранную папку")?
}

#[tauri::command]
pub async fn preview_browser_import(
    app: AppHandle,
    id: String,
    fields: migration::Selection,
) -> Result<migration::Preview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let chosen = app.state::<migration::ChosenSources>();
        migration::read_browser(&chosen, &id, fields).map(Into::into)
    })
    .await
    .map_err(|_| "Не удалось подготовить предпросмотр")?
}

#[tauri::command]
pub async fn import_browser(
    app: AppHandle,
    id: String,
    fields: migration::Selection,
) -> Result<migration::Summary, String> {
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let data =
            migration::read_browser(&handle.state::<migration::ChosenSources>(), &id, fields)?;
        let state = handle.state::<AppState>();
        let report = migration::apply(&state, data);
        state.flush_saves()?;
        Ok::<_, String>(report)
    })
    .await
    .map_err(|_| "Не удалось завершить перенос")??;
    browser::sync(&app);
    if result.bookmarks_changed {
        browser::refresh_home(&app);
    }
    if result.history != 0 {
        browser::refresh_history(&app);
    }
    if result.downloads != 0 {
        browser::emit(&app, "au://downloads", ());
    }
    Ok(result)
}

#[tauri::command]
pub async fn import_bookmark_html(
    app: AppHandle,
    payload: String,
) -> Result<migration::Summary, String> {
    let handle = app.clone();
    let report = tauri::async_runtime::spawn_blocking(move || {
        let mut data = migration::BrowserData::default();
        data.bookmarks = migration::html_bookmarks(&payload)?;
        let state = handle.state::<AppState>();
        let summary = migration::apply(&state, data);
        state.flush_saves()?;
        Ok::<_, String>(summary)
    })
    .await
    .map_err(|_| "Не удалось прочитать закладки")??;
    browser::sync(&app);
    if report.bookmarks_changed {
        browser::refresh_home(&app);
    }
    Ok(report)
}

#[cfg(windows)]
#[tauri::command]
pub async fn import_password_csv(
    app: AppHandle,
    payload: String,
) -> Result<migration::passwords::PasswordImport, String> {
    let profile = app.state::<AppState>().data_dir.clone();
    let text = zeroize::Zeroizing::new(payload);
    tauri::async_runtime::spawn_blocking(move || migration::passwords::import(&profile, text))
        .await
        .map_err(|_| "Не удалось завершить импорт паролей")?
}

#[cfg(windows)]
fn password_target(app: &AppHandle) -> Option<(String, tauri::Webview)> {
    let state = app.state::<AppState>();
    let store = state.store_guard();
    let tab = store.active().filter(|tab| !tab.private && !tab.failed)?;
    Some((
        migration::passwords::origin(&tab.url)?,
        app.get_webview(&tab.label)?,
    ))
}

#[cfg(windows)]
#[tauri::command]
pub async fn password_manage(
    app: AppHandle,
    action: String,
    site: String,
    username: String,
    password: Option<String>,
    id: Option<String>,
) -> Result<Vec<migration::passwords::VaultRecord>, String> {
    let dir = app.state::<AppState>().data_dir.clone();
    let password = password.map(zeroize::Zeroizing::new);
    tauri::async_runtime::spawn_blocking(move || {
        migration::passwords::manage(&dir, &action, &site, username, password, id)
    })
    .await
    .map_err(|_| "Ошибка хранилища")?
}

#[cfg(windows)]
#[tauri::command]
pub async fn browser_extensions(
    app: AppHandle,
    action: String,
    value: String,
    enabled: Option<bool>,
) -> Result<Vec<crate::windows_extensions::Extension>, String> {
    use crate::windows_extensions::{self, Request};
    let request = match action.as_str() {
        "list" => Request::List,
        "install" => Request::Install(windows_extensions::folder(&value)?),
        "enable" => Request::Enable(value, enabled.unwrap_or(false)),
        "remove" => Request::Remove(value),
        _ => return Err("Неизвестное действие с расширением".into()),
    };
    let view = windows_extensions::normal_view(&app)?;
    let mut records = windows_extensions::request(view.clone(), request).await?;
    if action == "list" {
        records = windows_extensions::with_icons(view, records).await;
    }
    #[cfg(target_arch = "x86_64")]
    for extension in &mut records {
        extension.has_popup = crate::chrome_store::has_popup(&app, &extension.id);
    }
    Ok(records)
}

#[cfg(windows)]
#[tauri::command]
pub async fn password_accounts(
    app: AppHandle,
) -> Result<Vec<migration::passwords::VaultRecord>, String> {
    let Some((site, _)) = password_target(&app) else {
        return Ok(Vec::new());
    };
    let profile = app.state::<AppState>().data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || migration::passwords::accounts(&profile, &site))
        .await
        .map_err(|_| "Не удалось открыть хранилище")?
}

#[cfg(windows)]
#[tauri::command]
pub async fn fill_password(
    app: AppHandle,
    id: String,
    username: String,
    tab: u32,
) -> Result<&'static str, String> {
    let (site, view) =
        password_target(&app).ok_or("Откройте обычную вкладку с HTTPS-страницей входа")?;
    if view.label() != format!("tab-{tab}") {
        return Err("Вкладка изменилась. Откройте сохранённые входы заново.".into());
    }
    let profile = app.state::<AppState>().data_dir.clone();
    migration::passwords::fill(view, &profile, &site, &id, &username).await
}

#[tauri::command]
pub fn window_ctl(app: AppHandle, action: &str) -> Result<(), String> {
    let window = app.get_window("main").ok_or("Окно было закрыто")?;
    let result = match action {
        "minimize" => window.minimize(),
        "maximize" => {
            if window.is_maximized().unwrap_or_default() {
                window.unmaximize()
            } else {
                window.maximize()
            }
        }
        "fullscreen" => {
            let state = app.state::<AppState>();
            if state.media_fullscreen.load(Relaxed) != 0 {
                if let Some(view) = browser::active_webview(&app) {
                    let _ = view.eval("document.exitFullscreen().catch(() => {})");
                }
                return Ok(());
            }
            window.is_fullscreen().and_then(|current| {
                window.set_fullscreen(!current)?;
                state.manual_fullscreen.store(!current, Relaxed);
                Ok(())
            })
        }
        "close" => window.close(),
        _ => return Err("Неизвестная команда окна".into()),
    };
    result.map_err(|error| error.to_string())
}

#[tauri::command]
pub fn profiles_list(app: AppHandle) -> Value {
    let active = app.state::<crate::profiles::ActiveProfile>();
    json!({ "current": active.id, "profiles": crate::profiles::list(&active.root) })
}

#[tauri::command]
pub fn profile_create(app: AppHandle, name: String) -> Result<crate::profiles::Profile, String> {
    crate::profiles::create(&app.state::<crate::profiles::ActiveProfile>().root, &name)
}

#[tauri::command]
pub fn profile_open(app: AppHandle, id: String) -> Result<(), String> {
    crate::profiles::launch(&app.state::<crate::profiles::ActiveProfile>(), &id)
}

#[tauri::command]
pub fn window_state(app: AppHandle) -> Value {
    let window = app.get_window("main");
    json!({
        "maximized": window.as_ref().and_then(|window| window.is_maximized().ok()).unwrap_or_default(),
        "fullscreen": window.and_then(|window| window.is_fullscreen().ok()).unwrap_or_default(),
    })
}

#[tauri::command]
pub fn win_drag(app: AppHandle) -> Result<(), String> {
    app.get_window("main")
        .ok_or("Окно было закрыто")?
        .start_dragging()
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub fn focus_chrome(app: AppHandle) -> Result<(), String> {
    app.get_webview("ui")
        .ok_or_else(|| "Окно было закрыто".to_owned())?
        .set_focus()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::matches_suggestion;

    #[test]
    fn suggestions_keep_ascii_and_unicode_case_matching() {
        for text in ["Aurora Project", "Справка Aurora", "Kelvin", "Straße", ""] {
            for query in [
                "aurora",
                "project",
                "справка",
                "kelvin",
                "straße",
                "",
                "needle",
            ] {
                assert_eq!(
                    matches_suggestion(text, query),
                    text.to_lowercase().contains(query),
                    "{text:?} / {query:?}",
                );
            }
        }
    }
}
