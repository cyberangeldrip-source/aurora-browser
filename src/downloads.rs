use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const HISTORY_LIMIT: usize = 150;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Paused,
    Complete,
    Interrupted,
    Canceled,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Download {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
    pub status: Status,
    pub received: u64,
    pub total: Option<u64>,
    pub can_resume: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub source_page: Option<String>,
    #[serde(default)]
    pub private: bool,
}

#[derive(Default)]
pub struct Downloads {
    entries: Vec<Download>,
    next_id: u64,
}

impl Downloads {
    pub fn from_saved(mut entries: Vec<Download>) -> Self {
        let mut ids = std::collections::HashSet::new();
        entries.retain(|item| {
            !item.private && item.id != 0 && item.id != u64::MAX && ids.insert(item.id)
        });
        entries.truncate(HISTORY_LIMIT);
        for item in &mut entries {
            if matches!(item.status, Status::Running | Status::Paused) {
                item.status = Status::Interrupted;
                item.error = Some("Браузер был закрыт до завершения загрузки".into());
            }
            item.can_resume = false;
        }
        let next_id = entries.iter().map(|item| item.id).max().unwrap_or(0) + 1;
        Self { entries, next_id }
    }

    #[cfg(windows)]
    pub fn start(
        &mut self,
        path: PathBuf,
        total: Option<u64>,
        private: bool,
        source_page: Option<String>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let name = file_name(&path);
        self.entries.insert(
            0,
            Download {
                id,
                name,
                path,
                status: Status::Running,
                received: 0,
                total,
                can_resume: false,
                error: None,
                source_page,
                private,
            },
        );
        self.trim();
        id
    }

    fn trim(&mut self) {
        // A private session must not evict records from the saved history.
        let mut counts = [0; 2];
        self.entries.retain(|item| {
            if item.can_resume || matches!(item.status, Status::Running | Status::Paused) {
                return true;
            }
            let count = &mut counts[usize::from(item.private)];
            *count += 1;
            *count <= HISTORY_LIMIT
        });
    }

    pub fn merge_imported(&mut self, entries: Vec<Download>) -> usize {
        let first = self.next_id.max(1);
        self.next_id = first;
        let mut known: std::collections::HashSet<_> = self
            .entries
            .iter()
            .filter(|item| !item.private)
            .map(|item| item.path.clone())
            .collect();
        for mut item in entries {
            if known.insert(item.path.clone()) {
                item.id = self.next_id;
                self.next_id = self.next_id.wrapping_add(1).max(1);
                self.entries.push(item);
            }
        }
        self.trim();
        self.entries.iter().filter(|item| item.id >= first).count()
    }

    #[cfg(windows)]
    pub fn progress(&mut self, id: u64, received: u64, total: Option<u64>) {
        if let Some(item) = self.entries.iter_mut().find(|item| item.id == id) {
            item.received = received;
            item.total = total;
        }
    }

    #[cfg(windows)]
    pub fn update(
        &mut self,
        id: u64,
        status: Status,
        can_resume: bool,
        path: Option<PathBuf>,
        error: Option<&str>,
    ) {
        if let Some(item) = self.entries.iter_mut().find(|item| item.id == id) {
            item.status = status;
            item.can_resume = can_resume;
            item.error = error.map(str::to_owned);
            if let Some(path) = path {
                item.name = file_name(&path);
                item.path = path;
            }
        }
        self.trim();
    }

    pub fn visible(&self, private: bool) -> Vec<Download> {
        self.entries
            .iter()
            .filter(|item| item.private == private)
            .cloned()
            .collect()
    }

    pub fn persisted(&self) -> Vec<Download> {
        self.entries
            .iter()
            .filter(|item| !item.private)
            .take(HISTORY_LIMIT)
            .cloned()
            .map(|mut item| {
                item.source_page = None;
                item
            })
            .collect()
    }
}

#[cfg(windows)]
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Файл".into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn private_downloads_do_not_evict_public_history() {
        let mut downloads = Downloads::from_saved(Vec::new());
        for private in [false, true] {
            for _ in 0..=HISTORY_LIMIT {
                let id = downloads.start("video.mp4".into(), None, private, None);
                downloads.update(id, Status::Complete, false, None, None);
            }
        }
        assert_eq!(downloads.visible(true).len(), HISTORY_LIMIT);
        assert_eq!(downloads.persisted().len(), HISTORY_LIMIT);
        assert!(downloads.persisted().iter().all(|item| !item.private));
    }

    #[test]
    fn download_source_pages_remain_session_only() {
        let mut downloads = Downloads::from_saved(Vec::new());
        downloads.start(
            PathBuf::from("fixture.zip"),
            None,
            false,
            Some("https://example.invalid/page".into()),
        );
        assert!(downloads.visible(false)[0].source_page.is_some());
        assert!(downloads.persisted()[0].source_page.is_none());
    }
}
