use std::sync::atomic::Ordering;

use tauri::{AppHandle, Manager};

use crate::{browser, core::store::AppState};

pub fn tabs(app: &AppHandle, ids: Vec<u32>) -> Result<(), String> {
    #[cfg(windows)]
    return windows::begin(app, ids, None);

    #[cfg(not(windows))]
    for id in ids {
        browser::close(app, id)?;
    }
    #[cfg(not(windows))]
    Ok(())
}

pub fn window(app: &AppHandle) {
    #[cfg(windows)]
    {
        let state = app.state::<AppState>();
        if state.closing.load(Ordering::Acquire) {
            return;
        }
        let (mut ids, active) = {
            let store = state.store_guard();
            let active = store.tabs.active_id;
            let ids = store
                .tabs
                .tabs
                .iter()
                .filter(|tab| tab.id != active)
                .map(|tab| tab.id)
                .collect::<Vec<_>>();
            (ids, active)
        };
        ids.push(active);
        if let Err(error) = windows::begin(app, ids, Some(active)) {
            browser::emit(app, "au://notice", error);
        }
    }
    #[cfg(not(windows))]
    save_and_close(app);
}

fn save_and_close(app: &AppHandle) {
    let Some(window) = app.get_window("main") else {
        return;
    };
    if app.state::<AppState>().closing.swap(true, Ordering::AcqRel) {
        return;
    }
    app.state::<crate::window_size::WindowSize>()
        .observe(&window);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let save_app = app.clone();
        let result = tauri::async_runtime::spawn_blocking(move || {
            crate::window_size::WindowSize::save(&save_app);
            save_app.state::<AppState>().save_before_exit()
        })
        .await
        .unwrap_or_else(|_| Err("Не удалось сохранить профиль".into()));
        let _ = browser::on_main(app, move |app| {
            let result = result.and_then(|()| {
                #[cfg(windows)]
                crate::site_ui::cancel_all(app);
                window.destroy().map_err(|error| error.to_string())
            });
            if let Err(error) = result {
                app.state::<AppState>()
                    .closing
                    .store(false, Ordering::Release);
                #[cfg(windows)]
                windows::restore_active(app);
                browser::emit(app, "au://notice", error);
            }
            Ok(())
        })
        .await;
    });
}

#[cfg(windows)]
mod windows {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;
    use crate::core::urls;

    struct Queue {
        remaining: VecDeque<u32>,
        pending: Option<u32>,
        window_active: Option<u32>,
    }

    thread_local! {
        static QUEUE: RefCell<Option<Queue>> = const { RefCell::new(None) };
    }

    pub(super) fn begin(
        app: &AppHandle,
        ids: Vec<u32>,
        window_active: Option<u32>,
    ) -> Result<(), String> {
        if app.state::<AppState>().closing.load(Ordering::Acquire) {
            return Ok(());
        }
        let started = QUEUE.with_borrow_mut(|queue| {
            if queue.is_some() {
                return false;
            }
            *queue = Some(Queue {
                remaining: ids.into(),
                pending: None,
                window_active,
            });
            true
        });
        if !started {
            return Err("Сначала завершите текущий запрос на закрытие".into());
        }
        advance(app);
        Ok(())
    }

    fn loaded_view(app: &AppHandle, id: u32) -> Option<tauri::Webview> {
        app.get_webview(&format!("tab-{id}")).filter(|view| {
            view.url()
                .is_ok_and(|url| urls::is_web(&url) || urls::local_html(&url))
        })
    }

    fn advance(app: &AppHandle) {
        loop {
            let Some((id, window)) = QUEUE.with_borrow_mut(|queue| {
                let queue = queue.as_mut()?;
                let id = queue.remaining.pop_front()?;
                queue.pending = Some(id);
                Some((id, queue.window_active.is_some()))
            }) else {
                let original = QUEUE.with_borrow_mut(|queue| queue.take()?.window_active);
                if let Some(active) = original {
                    finish_window(app, active);
                }
                return;
            };
            if let Some(view) = loaded_view(app, id) {
                if let Err(error) = crate::windows::probe_tab_close(app, id, &view) {
                    cancel(app, id);
                    browser::emit(app, "au://notice", error);
                }
                return;
            }
            if !window {
                if let Err(error) = browser::close(app, id) {
                    cancel(app, id);
                    browser::emit(app, "au://notice", error);
                    return;
                }
            }
        }
    }

    fn finish_window(app: &AppHandle, active: u32) {
        let state = app.state::<AppState>();
        let ids = {
            let store = state.store_guard();
            store.tabs.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>()
        };
        let unchecked = ids
            .into_iter()
            .filter(|id| loaded_view(app, *id).is_some())
            .collect::<Vec<_>>();
        if !unchecked.is_empty() {
            if let Err(error) = begin(app, unchecked, Some(active)) {
                browser::emit(app, "au://notice", error);
            }
            return;
        }
        {
            let mut store = state.store_guard();
            if store.tabs.tabs.iter().any(|tab| tab.id == active) {
                store.tabs.active_id = active;
            }
        }
        save_and_close(app);
    }

    pub fn accepted(app: &AppHandle, id: u32) {
        let mode = QUEUE.with_borrow(|queue| {
            queue
                .as_ref()
                .filter(|queue| queue.pending == Some(id))
                .map(|queue| queue.window_active.is_some())
        });
        let Some(window) = mode else { return };
        let result = if window {
            browser::detach_view(app, id).map(|()| {
                let _ = crate::layout::relayout(app);
            })
        } else {
            browser::close(app, id)
        };
        if let Err(error) = result {
            cancel(app, id);
            browser::emit(app, "au://notice", error);
            return;
        }
        advance(app);
    }

    pub fn cancel(app: &AppHandle, id: u32) {
        let restore = QUEUE.with_borrow_mut(|queue| {
            if queue
                .as_ref()
                .is_some_and(|queue| queue.pending == Some(id))
            {
                return queue
                    .take()
                    .is_some_and(|queue| queue.window_active.is_some());
            }
            false
        });
        if restore {
            browser::defer(app, |app| restore_active(&app));
        }
    }

    pub(super) fn restore_active(app: &AppHandle) {
        if app.state::<AppState>().closing.load(Ordering::Acquire) {
            return;
        }
        if browser::active_webview(app).is_none() {
            let active = app.state::<AppState>().store_guard().tabs.active_id;
            if let Err(error) = browser::activate(app, active, true) {
                browser::emit(app, "au://notice", error);
            }
        }
    }
}

#[cfg(windows)]
pub use windows::{accepted, cancel};
