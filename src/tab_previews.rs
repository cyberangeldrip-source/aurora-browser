use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Manager, Webview};

use crate::core::store::AppState;

const CAPACITY: usize = 8;
const MAX_IMAGE_BYTES: usize = 400_000;

struct Frame {
    id: u32,
    address: String,
    image: String,
}

#[derive(Default)]
pub struct TabPreviews {
    frames: Mutex<VecDeque<Frame>>,
    scheduled: AtomicU64,
}

impl TabPreviews {
    fn contains(&self, id: u32, address: &str) -> bool {
        self.frames
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .any(|frame| frame.id == id && frame.address == address)
    }

    fn image(&self, id: u32, address: &str) -> Option<String> {
        self.frames
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .find(|frame| frame.id == id && frame.address == address)
            .map(|frame| frame.image.clone())
    }

    fn remember(&self, frame: Frame) {
        let mut frames = self
            .frames
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        frames.retain(|entry| entry.id != frame.id);
        frames.push_front(frame);
        frames.truncate(CAPACITY);
    }

    pub fn forget(&self, id: u32) {
        self.frames
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|frame| frame.id != id);
    }

    pub fn clear(&self) {
        self.scheduled.fetch_add(1, Relaxed);
        self.frames
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }
}

fn ready_address(app: &AppHandle, id: u32, active_only: bool) -> Option<String> {
    let state = app.state::<AppState>();
    let store = state.store_guard();
    if !store.settings.tab_previews || (active_only && store.tabs.active_id != id) {
        return None;
    }
    let tab = store.tabs.tabs.iter().find(|tab| tab.id == id)?;
    (!tab.private && !tab.loading && !tab.failed).then(|| tab.url.clone())
}

fn matching_view(app: &AppHandle, id: u32, address: &str) -> Option<Webview> {
    let view = app.get_webview(&format!("tab-{id}"))?;
    view.url()
        .is_ok_and(|url| url.as_str() == address)
        .then_some(view)
}

pub fn schedule(app: &AppHandle, id: u32) {
    let Some(address) = ready_address(app, id, true) else {
        return;
    };
    let previews = app.state::<TabPreviews>();
    if previews.contains(id, &address) {
        return;
    }
    let ticket = previews.scheduled.fetch_add(1, Relaxed);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(210)).await;
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if handle.state::<TabPreviews>().scheduled.load(Relaxed) != ticket.wrapping_add(1)
                || ready_address(&handle, id, true).as_deref() != Some(&address)
            {
                return;
            }
            if let Some(view) = matching_view(&handle, id, &address) {
                capture(&handle, view, id, address, |_| {});
            }
        });
    });
}

fn capture(
    app: &AppHandle,
    view: Webview,
    id: u32,
    address: String,
    on_image: impl FnOnce(&str) + Send + 'static,
) {
    let handle = app.clone();
    crate::windows::capture_page_frame(&view, 38, move |image| {
        if image.len() <= MAX_IMAGE_BYTES
            && ready_address(&handle, id, false).as_deref() == Some(&address)
        {
            handle.state::<TabPreviews>().remember(Frame {
                id,
                address,
                image: image.to_owned(),
            });
            on_image(image);
        }
    });
}

#[tauri::command]
pub async fn tab_preview(app: AppHandle, id: u32) -> Option<String> {
    let address = ready_address(&app, id, false)?;
    if let Some(image) = app.state::<TabPreviews>().image(id, &address) {
        return Some(image);
    }
    let (send, mut receive) = tauri::async_runtime::channel(1);
    let handle = app.clone();
    app.run_on_main_thread(move || {
        if ready_address(&handle, id, true).as_deref() == Some(&address) {
            if let Some(view) = matching_view(&handle, id, &address) {
                capture(&handle, view, id, address, move |image| {
                    let _ = send.try_send(image.to_owned());
                });
            }
        }
    })
    .ok()?;
    tokio::time::timeout(Duration::from_secs(1), receive.recv())
        .await
        .ok()?
}
