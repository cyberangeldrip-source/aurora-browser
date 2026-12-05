use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Window};

pub const MIN_WIDTH: f64 = 660.0;
pub const MIN_HEIGHT: f64 = 450.0;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct SavedSize {
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
}

impl Default for SavedSize {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 820.0,
            maximized: false,
        }
    }
}

fn fit(saved: SavedSize, work_width: f64, work_height: f64) -> SavedSize {
    let defaults = SavedSize::default();
    let clamp = |value: f64, min: f64, max: f64, default: f64| {
        let value = if value.is_finite() { value } else { default };
        value.clamp(min.min(max), max)
    };
    SavedSize {
        width: clamp(saved.width, MIN_WIDTH, work_width, defaults.width),
        height: clamp(saved.height, MIN_HEIGHT, work_height, defaults.height),
        maximized: saved.maximized,
    }
}

pub struct WindowSize(Mutex<SavedSize>);

impl WindowSize {
    pub fn load(app: &AppHandle, profile: &Path) -> SavedSize {
        let saved = std::fs::read(profile.join("window.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let monitor = app.primary_monitor().ok().flatten();
        let (width, height) = monitor
            .map(|monitor| {
                let area = monitor
                    .work_area()
                    .size
                    .to_logical::<f64>(monitor.scale_factor());
                (area.width.max(1.0), area.height.max(1.0))
            })
            .unwrap_or((3_840.0, 2_160.0));
        fit(saved, width, height)
    }

    pub fn new(size: SavedSize) -> Self {
        Self(Mutex::new(size))
    }

    pub fn observe(&self, window: &Window) {
        if window.is_minimized().unwrap_or(true) || window.is_fullscreen().unwrap_or(true) {
            return;
        }
        let Ok(maximized) = window.is_maximized() else {
            return;
        };
        let mut previous = self.0.lock().unwrap_or_else(|error| error.into_inner());
        previous.maximized = maximized;
        if maximized {
            return;
        }
        if let (Ok(size), Ok(scale)) = (window.inner_size(), window.scale_factor()) {
            let size = size.to_logical::<f64>(scale);
            if size.width >= 1.0 && size.height >= 1.0 {
                previous.width = size.width;
                previous.height = size.height;
            }
        }
    }

    pub fn save(app: &AppHandle) {
        let state = app.state::<crate::core::store::AppState>();
        let size = *app
            .state::<Self>()
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Ok(bytes) = serde_json::to_vec(&size) {
            let _ = crate::core::store::write_file(&state.data_dir.join("window.json"), &bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_from_another_monitor_respects_the_current_work_area() {
        let saved = SavedSize {
            width: 2_560.0,
            height: 1_440.0,
            maximized: true,
        };
        let size = fit(saved, 1280.0, 720.0);
        assert_eq!((size.width, size.height), (1280.0, 720.0));
        assert!(size.maximized);
        let size = fit(saved, 500.0, 400.0);
        assert_eq!((size.width, size.height), (500.0, 400.0));
    }
}
