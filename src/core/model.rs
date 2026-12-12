//! Модель данных Aurora: настройки, вкладки, история, закладки, плагины.

use serde::{Deserialize, Serialize};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

// ---------- Тема / палитра ----------

// ---------- Настройки ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub pinned_extensions: Vec<String>,
    pub extension_updates: bool,
    pub protection_mode: super::protection::Mode,
    pub protection_sites: std::collections::BTreeMap<String, super::protection::Mode>,
    pub show_protection_stats: bool,
    /// "dark" | "light" | "system"
    pub theme: String,
    /// HEX-цвет акцента, например "#7C5CFF"
    pub accent: String,
    /// Плотность стеклянных панелей: 0.0 .. 0.45
    pub glass_opacity: f64,
    pub optical_glass: bool,
    /// Размытие в px: 0 .. 64
    pub blur_strength: f64,
    /// Плавные анимации
    pub animations: bool,
    pub animated_wallpaper: bool,
    /// Компактная строка адреса
    pub compact: bool,
    /// Показывать ряд вкладок
    pub show_tab_row: bool,
    pub tab_previews: bool,
    pub show_bookmark_bar: bool,
    pub download_directory: String,
    pub ask_download_location: bool,
    /// "google" | "yandex" | "duckduckgo" | "bing"
    pub search_engine: String,
    /// Стартовая страница
    pub homepage: String,
    /// Хранение истории, дней. 0 — вечно
    pub history_retention_days: u32,
    /// Масштаб интерфейса 0.85 .. 1.15
    pub ui_scale: f64,
    pub restore_session: bool,
    pub record_history: bool,
}

impl Settings {
    pub fn protection_for(&self, site: &str) -> super::protection::Mode {
        use super::protection::Mode;
        if self.protection_mode == Mode::Off {
            return Mode::Off;
        }
        self.protection_sites
            .get(site)
            .copied()
            .unwrap_or(self.protection_mode)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            pinned_extensions: Vec::new(),
            extension_updates: true,
            protection_mode: super::protection::Mode::Standard,
            protection_sites: Default::default(),
            show_protection_stats: true,
            theme: "dark".into(),
            accent: "#7C5CFF".into(),
            glass_opacity: 0.16,
            optical_glass: true,
            blur_strength: 22.0,
            animations: true,
            animated_wallpaper: true,
            compact: false,
            show_tab_row: true,
            tab_previews: true,
            show_bookmark_bar: true,
            download_directory: String::new(),
            ask_download_location: false,
            search_engine: "google".into(),
            homepage: "aurora://home/".into(),
            history_retention_days: 30,
            ui_scale: 1.0,
            restore_session: true,
            record_history: true,
        }
    }
}

impl Settings {
    /// Клампит значения в безопасные диапазоны (после чтения JSON-файла).
    pub fn sanitize(&mut self) {
        let mut pinned = std::collections::HashSet::new();
        self.pinned_extensions.retain(|id| {
            id.len() == 32
                && id.bytes().all(|byte| matches!(byte, b'a'..=b'p'))
                && pinned.insert(id.clone())
        });
        if !matches!(self.theme.as_str(), "light" | "dark" | "system") {
            self.theme = "dark".into();
        }
        if self.accent.len() != 7
            || !self.accent.starts_with('#')
            || !self.accent[1..].bytes().all(|c| c.is_ascii_hexdigit())
        {
            self.accent = "#7C5CFF".into();
        }
        self.glass_opacity = self.glass_opacity.clamp(0.0, 0.45);
        self.blur_strength = self.blur_strength.clamp(0.0, 64.0);
        self.search_engine = match self.search_engine.as_str() {
            "yandex" | "duckduckgo" | "bing" => self.search_engine.clone(),
            _ => "google".into(),
        };
        self.history_retention_days = self.history_retention_days.min(3650);
        self.ui_scale = self.ui_scale.clamp(0.85, 1.15);
        self.homepage = crate::core::urls::resolve_input(&self.homepage, self);
        self.download_directory = self.download_directory.trim().to_owned();
        if self.download_directory.len() > 4096
            || !std::path::Path::new(&self.download_directory).is_absolute()
        {
            self.download_directory.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Settings;

    #[test]
    fn pinned_extensions_keep_first_occurrence_in_user_order() {
        let first = "b".repeat(32);
        let second = "a".repeat(32);
        let mut settings = Settings {
            pinned_extensions: vec![
                first.clone(),
                "invalid".into(),
                second.clone(),
                first.clone(),
            ],
            ..Settings::default()
        };
        settings.sanitize();
        assert_eq!(settings.pinned_extensions, [first, second]);
    }

    #[test]
    fn glass_preserves_zero_density_and_one_pixel_blur() {
        for blur in [0.0, 1.0, 22.0] {
            let mut settings: Settings = serde_json::from_value(serde_json::json!({
                "glass_opacity": 0.0, "blur_strength": blur
            }))
            .unwrap();
            settings.sanitize();
            assert_eq!(settings.glass_opacity, 0.0);
            assert_eq!(settings.blur_strength, blur);
        }
    }
}

// ---------- Вкладки ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tab {
    pub id: u32,
    /// Label webview-а этой вкладки (у каждой вкладки — свой живой webview).
    /// Поле с default, чтобы старые tabs.json из прошлых версий открывались.
    #[serde(default)]
    pub label: String,
    pub url: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<TabGroup>,
    #[serde(
        default,
        skip_deserializing,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub private: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    #[serde(default, skip)]
    pub loading: bool,
    #[serde(default, skip)]
    pub failed: bool,
    #[serde(skip)]
    pub problem: Option<&'static str>,
    #[serde(default, skip)]
    pub can_back: bool,
    #[serde(default, skip)]
    pub can_forward: bool,
    #[serde(default, skip)]
    pub zoom: Option<f64>,
    #[serde(skip)]
    pub favicon: Option<std::sync::Arc<[u8]>>,
    #[serde(skip)]
    pub favicon_revision: u32,
}

impl Tab {
    pub fn new(id: u32, url: String) -> Self {
        Self {
            id,
            label: format!("tab-{id}"),
            title: crate::core::urls::title_for_url(&url),
            group: None,
            url,
            private: false,
            pinned: false,
            muted: false,
            loading: false,
            failed: false,
            problem: None,
            can_back: false,
            can_forward: false,
            zoom: None,
            favicon: None,
            favicon_revision: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabGroup {
    pub id: String,
    pub name: String,
    pub color: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collapsed: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum TabGroupEdit {
    Create { name: String },
    Rename { name: String },
    Join { id: String },
    Remove,
    Ungroup,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TabsState {
    pub tabs: Vec<Tab>,
    pub active_id: u32,
    #[serde(skip)]
    pub recently_closed: Vec<Tab>,
}

#[derive(Serialize, Deserialize)]
pub struct BackupTab {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub muted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<TabGroup>,
}

impl BackupTab {
    pub fn from_open_tab(tab: &Tab) -> Option<Self> {
        if tab.private {
            return None;
        }
        Some(Self {
            url: crate::core::urls::web_address_without_credentials(&tab.url)?,
            title: tab.title.clone(),
            pinned: tab.pinned,
            muted: tab.muted,
            group: tab.group.clone(),
        })
    }
}

// ---------- История ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: u64,
    pub url: String,
    pub title: String,
    /// Unix-время в секундах
    pub ts: u64,
}

// ---------- Закладки ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: u64,
    pub url: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_bar: Option<bool>,
}

impl Bookmark {
    pub fn is_on_bar(&self) -> bool {
        self.on_bar.unwrap_or(true)
    }
}

// ---------- Плагины ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    /// Где выполняется: "web" (http/https) | "all" (включая внутренние страницы)
    #[serde(default = "default_run_on")]
    pub run_on: String,
    /// Теги: "adblock", "privacy", "cosmetic", "custom"…
    #[serde(default)]
    pub permissions: Vec<String>,
}

fn default_run_on() -> String {
    "web".into()
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginInfo {
    pub manifest: PluginManifest,
    pub enabled: bool,
    pub has_css: bool,
    pub has_js: bool,
    pub hosts: Vec<String>,
}
