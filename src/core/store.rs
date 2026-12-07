use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::core::history_db;
use crate::core::model::{
    BackupTab, Bookmark, HistoryEntry, Settings, Tab, TabGroup, TabGroupEdit, TabsState,
};
use crate::core::plugins::PluginManager;
use crate::core::protection::Stats;
use crate::core::urls;
use crate::downloads::{Download, Downloads};

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

enum SaveJob {
    Settings(Settings),
    Tabs(TabsState),
    RecentlyClosed(Vec<Tab>),
    History(Vec<HistoryEntry>),
    Visit(HistoryEntry, Option<(u64, u64)>),
    Bookmarks(Vec<Bookmark>),
    Downloads(Vec<Download>),
    Protection(Stats),
    Flush(Sender<Result<(), String>>),
}

pub fn write_file(path: &Path, data: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or(io::ErrorKind::InvalidInput)?
        .to_string_lossy();
    let temp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = File::create(&temp)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        )),
    }
}

fn load_profile_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    notices: &mut Vec<String>,
) -> io::Result<Option<T>> {
    let current = read_optional(path)?;
    if let Some(value) = current
        .as_deref()
        .and_then(|bytes| serde_json::from_slice(bytes).ok())
    {
        return Ok(Some(value));
    }
    let backup = read_optional(&path.with_extension("json.bak"))?;
    let recovered = backup
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<T>(bytes).ok());
    if current.is_some() {
        let mut random = [0; 8];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let damaged =
            path.with_extension(format!("json.{:016x}.damaged", u64::from_le_bytes(random)));
        fs::copy(path, &damaged)?;
        if recovered.is_none() {
            fs::remove_file(path)?;
            notices.push(format!(
                "Повреждённый файл сохранён отдельно: {}",
                damaged.display()
            ));
        }
    }
    if let (Some(bytes), Some(_)) = (backup, &recovered) {
        write_file(path, &bytes)?;
        if let Some(name) = path.file_name() {
            notices.push(format!(
                "Из резервной копии восстановлен {}",
                name.to_string_lossy()
            ));
        }
    }
    Ok(recovered)
}

fn save_snapshot<T: serde::Serialize + serde::de::DeserializeOwned>(
    dir: &Path,
    name: &str,
    pending: &mut Option<T>,
    errors: &mut Vec<String>,
) {
    let Some(value) = pending.as_ref() else {
        return;
    };
    let path = dir.join(name);
    let result = (|| {
        let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
        if let Some(previous) = read_optional(&path)? {
            if previous == bytes {
                return Ok(());
            }
            if serde_json::from_slice::<T>(&previous).is_ok() {
                write_file(&path.with_extension("json.bak"), &previous)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Файл профиля повреждён. Перезапустите Aurora для восстановления.",
                ));
            }
        }
        write_file(&path, &bytes)
    })();
    match result {
        Ok(()) => *pending = None,
        Err(error) => errors.push(format!("{name}: {error}")),
    }
}

fn saver_loop(dir: PathBuf, rx: Receiver<SaveJob>, mut db: rusqlite::Connection) {
    let mut settings = None;
    let mut tabs = None;
    let mut recently_closed = None;
    let mut history = Vec::new();
    let mut bookmarks = None;
    let mut downloads = None;
    let mut protection = None;
    let mut history_needs_backup = true;
    while let Ok(first) = rx.recv() {
        let mut flushes = Vec::new();
        let mut errors = Vec::new();
        for job in std::iter::once(first).chain(rx.try_iter().take(511)) {
            match job {
                SaveJob::Settings(value) => settings = Some(value),
                SaveJob::Tabs(value) => tabs = Some(value),
                SaveJob::RecentlyClosed(value) => recently_closed = Some(value),
                job @ SaveJob::History(_) => {
                    history.clear();
                    history.push(job);
                }
                job @ SaveJob::Visit(_, _) => history.push(job),
                SaveJob::Bookmarks(value) => bookmarks = Some(value),
                SaveJob::Downloads(value) => downloads = Some(value),
                SaveJob::Protection(value) => protection = Some(value),
                SaveJob::Flush(reply) => flushes.push(reply),
            }
        }
        save_snapshot(&dir, "settings.json", &mut settings, &mut errors);
        save_snapshot(&dir, "tabs.json", &mut tabs, &mut errors);
        if let Some(closed) = recently_closed.as_ref() {
            let result = (|| {
                let path = dir.join("closed-tabs.json");
                let bytes = serde_json::to_vec(closed).map_err(io::Error::other)?;
                if read_optional(&path)?.as_deref() != Some(&bytes) {
                    write_file(&path, &bytes)?;
                }
                Ok::<_, io::Error>(())
            })();
            match result {
                Ok(()) => recently_closed = None,
                Err(error) => errors.push(format!("closed-tabs.json: {error}")),
            }
        }
        if !history.is_empty() {
            let saved = (|| -> io::Result<()> {
                if matches!(history.first(), Some(SaveJob::History(_))) {
                    // A previous snapshot must never restore explicitly deleted visits.
                    history_db::invalidate_backup(&dir)?;
                }
                save_history_batch(&mut db, &history).map_err(io::Error::other)
            })();
            match saved {
                Ok(()) => {
                    history.clear();
                    history_needs_backup = true;
                }
                Err(error) => errors.push(format!("История: {error}")),
            }
        }
        if !flushes.is_empty() && history.is_empty() && history_needs_backup {
            match history_db::backup(&db, &dir) {
                Ok(()) => history_needs_backup = false,
                Err(error) => errors.push(format!("Резервная копия истории: {error}")),
            }
        }
        save_snapshot(&dir, "bookmarks.json", &mut bookmarks, &mut errors);
        save_snapshot(&dir, "downloads.json", &mut downloads, &mut errors);
        save_snapshot(&dir, "protection.json", &mut protection, &mut errors);
        let result = if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(". "))
        };
        if let Err(error) = &result {
            eprintln!("Aurora: {error}");
        }
        for reply in flushes {
            let _ = reply.send(result.clone());
        }
    }
}

fn save_history_batch(db: &mut rusqlite::Connection, history: &[SaveJob]) -> rusqlite::Result<()> {
    let transaction = db.transaction()?;
    for job in history {
        match job {
            SaveJob::History(entries) => {
                transaction.execute("DELETE FROM visits", [])?;
                for entry in entries {
                    history_db::write_visit(&transaction, entry)?;
                }
            }
            SaveJob::Visit(entry, oldest) => {
                history_db::write_visit(&transaction, entry)?;
                if let Some((ts, id)) = oldest {
                    transaction.execute(
                        "DELETE FROM visits WHERE (ts,id) < (?1,?2)",
                        rusqlite::params![ts, id],
                    )?;
                }
            }
            _ => unreachable!(),
        }
    }
    transaction.commit()
}

fn default_bookmarks() -> Vec<Bookmark> {
    [
        ("https://github.com/", "GitHub"),
        ("https://www.youtube.com/", "YouTube"),
        ("https://ru.wikipedia.org/", "Википедия"),
        ("https://habr.com/", "Хабр"),
        ("https://vk.com/", "VK"),
        ("https://web.telegram.org/", "Telegram"),
        ("https://www.rust-lang.org/", "Rust"),
        ("https://music.yandex.ru/", "Яндекс Музыка"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (url, title))| Bookmark {
        id: index as u64 + 1,
        url: url.into(),
        title: title.into(),
        folder: Vec::new(),
        on_bar: Some(true),
    })
    .collect()
}

pub struct Store {
    pub settings: Settings,
    pub tabs: TabsState,
    pub history: Vec<HistoryEntry>,
    pub bookmarks: Vec<Bookmark>,
    next_tab_id: u32,
    next_history_id: u64,
    next_bookmark_id: u64,
    last_history_prune_day: u64,
}

fn load_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn move_before<T, K: Copy + PartialEq>(
    items: &mut Vec<T>,
    id: K,
    before: Option<K>,
    key: impl Fn(&T) -> K,
) -> bool {
    let Some(from) = items.iter().position(|item| key(item) == id) else {
        return false;
    };
    let spot = match before {
        Some(id) => match items.iter().position(|item| key(item) == id) {
            Some(spot) => spot,
            None => return false,
        },
        None => items.len(),
    };
    let to = spot - usize::from(from < spot);
    if from == to {
        return false;
    }
    let moved = items.remove(from);
    items.insert(to, moved);
    true
}

fn group_name(input: &str) -> Result<String, String> {
    let name = input.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err("Введите название группы до 64 символов".into());
    }
    Ok(name.to_owned())
}

const RECENTLY_CLOSED_LIMIT: usize = 25;

impl Store {
    fn default_tabs(homepage: &str) -> TabsState {
        TabsState {
            tabs: vec![Tab::new(1, homepage.to_owned())],
            active_id: 1,
            recently_closed: Vec::new(),
        }
    }

    fn load(
        dir: &Path,
        mut history: Vec<HistoryEntry>,
        notices: &mut Vec<String>,
    ) -> io::Result<Self> {
        let mut settings: Settings =
            load_profile_json(&dir.join("settings.json"), notices)?.unwrap_or_default();
        settings.sanitize();

        let saved_tabs = load_profile_json(&dir.join("tabs.json"), notices)?;
        let mut tabs: TabsState = if settings.restore_session {
            saved_tabs.unwrap_or_default()
        } else {
            TabsState::default()
        };
        let mut seen = std::collections::HashSet::new();
        tabs.tabs
            .retain(|tab| tab.id != 0 && tab.id != u32::MAX && seen.insert(tab.id));
        for tab in &mut tabs.tabs {
            tab.label = format!("tab-{}", tab.id);
            let restored = urls::restore_url(&tab.url);
            if urls::is_internal(&restored) || tab.title.trim().is_empty() {
                tab.title = urls::title_for_url(&restored);
            }
            tab.url = restored;
            if tab.pinned {
                tab.group = None;
            }
        }
        tabs.tabs.sort_by_key(|tab| !tab.pinned);
        if tabs.tabs.is_empty() {
            let defaults = Self::default_tabs(&settings.homepage);
            tabs.active_id = defaults.active_id;
            tabs.tabs = defaults.tabs;
            seen.insert(tabs.active_id);
        }
        if tabs.tabs.iter().all(|tab| tab.id != tabs.active_id) {
            tabs.active_id = tabs.tabs[0].id;
        }

        history
            .retain(|entry| entry.id < i64::MAX as u64 && urls::bookmark_url(&entry.url).is_some());
        if history.len() > crate::migration::HISTORY_LIMIT {
            history.drain(..history.len() - crate::migration::HISTORY_LIMIT);
        }

        let bookmarks_file = dir.join("bookmarks.json");
        let bookmarks =
            load_profile_json(&bookmarks_file, notices)?.unwrap_or_else(default_bookmarks);

        if settings.record_history && settings.restore_session {
            tabs.recently_closed = load_json(&dir.join("closed-tabs.json")).unwrap_or_default();
            tabs.recently_closed.retain(|tab| {
                tab.id != 0
                    && tab.id != u32::MAX
                    && urls::web_address_without_credentials(&tab.url).is_some()
                    && seen.insert(tab.id)
            });
            let excess = tabs
                .recently_closed
                .len()
                .saturating_sub(RECENTLY_CLOSED_LIMIT);
            tabs.recently_closed.drain(..excess);
        } else {
            tabs.recently_closed.clear();
        }
        let next_tab_id = seen.into_iter().max().unwrap_or(0) + 1;
        let next_history_id = history.iter().map(|entry| entry.id).max().unwrap_or(0) + 1;
        let mut store = Self {
            settings,
            tabs,
            history,
            bookmarks: Vec::new(),
            next_tab_id,
            next_history_id,
            next_bookmark_id: 1,
            last_history_prune_day: 0,
        };
        store.replace_bookmarks(bookmarks);
        store.prune_history();
        Ok(store)
    }

    pub fn active(&self) -> Option<&Tab> {
        self.tabs
            .tabs
            .iter()
            .find(|tab| tab.id == self.tabs.active_id)
    }

    pub fn tab_mut(&mut self, id: u32) -> Option<&mut Tab> {
        self.tabs.tabs.iter_mut().find(|tab| tab.id == id)
    }

    pub fn prune_history(&mut self) {
        let now = now_secs();
        self.last_history_prune_day = now / 86_400;
        let days = self.settings.history_retention_days;
        if days != 0 {
            let cutoff = now.saturating_sub(u64::from(days) * 86_400);
            self.history.retain(|entry| entry.ts >= cutoff);
        }
    }

    pub fn push_history(&mut self, url: &str, title: &str) -> bool {
        if !self.settings.record_history || urls::bookmark_url(url).is_none() {
            return false;
        }
        let now = now_secs();
        if let Some(last) = self.history.last_mut() {
            if last.url == url && now.saturating_sub(last.ts) < 5 {
                if last.title == title {
                    return false;
                }
                last.title = title.to_owned();
                return true;
            }
        }
        if now / 86_400 != self.last_history_prune_day {
            self.prune_history();
        }
        self.history.push(HistoryEntry {
            id: self.next_history_id,
            url: url.into(),
            title: title.into(),
            ts: now,
        });
        self.next_history_id = self.next_history_id.wrapping_add(1).max(1);
        if self.history.len() > crate::migration::HISTORY_LIMIT {
            self.history.remove(0);
        }
        true
    }

    pub fn merge_history(&mut self, entries: Vec<HistoryEntry>) -> usize {
        use std::collections::HashSet;
        if entries.is_empty() {
            return 0;
        }
        let days = self.settings.history_retention_days;
        let cutoff = if days == 0 {
            0
        } else {
            now_secs().saturating_sub(u64::from(days) * 86_400)
        };
        let first = self.next_history_id;
        let mut seen: HashSet<_> = self
            .history
            .iter()
            .map(|entry| (entry.url.clone(), entry.ts))
            .collect();
        for mut entry in entries {
            let Some(url) = urls::bookmark_url(&entry.url) else {
                continue;
            };
            if entry.ts < cutoff || !seen.insert((url.clone(), entry.ts)) {
                continue;
            }
            entry.url = url;
            if entry.title.trim().is_empty() {
                entry.title = urls::title_for_url(&entry.url);
            }
            entry.id = self.next_history_id;
            self.next_history_id = self.next_history_id.wrapping_add(1).max(1);
            self.history.push(entry);
        }
        self.history
            .sort_unstable_by_key(|entry| (entry.ts, entry.id));
        self.history.drain(
            ..self
                .history
                .len()
                .saturating_sub(crate::migration::HISTORY_LIMIT),
        );
        self.history
            .iter()
            .filter(|entry| entry.id >= first)
            .count()
    }

    pub fn add_imported_tab(
        &mut self,
        url: String,
        title: &str,
        group: Option<crate::core::model::TabGroup>,
    ) {
        let mut tab = self.allocate_tab(url);
        if !title.trim().is_empty() {
            tab.title = title.trim().to_owned();
        }
        tab.group = group;
        self.tabs.tabs.push(tab);
    }

    pub fn merge_backup_tabs(&mut self, tabs: Vec<BackupTab>) -> usize {
        use std::collections::HashMap;

        let mut existing = HashMap::new();
        let mut groups = HashMap::new();
        for tab in self.tabs.tabs.iter().filter(|tab| !tab.private) {
            if let Some(group) = &tab.group {
                groups
                    .entry(group.id.clone())
                    .or_insert_with(|| group.clone());
            }
            *existing
                .entry((
                    tab.url.clone(),
                    tab.pinned,
                    tab.group.as_ref().map(|g| g.id.clone()),
                ))
                .or_insert(0_usize) += 1;
        }
        let count = self.tabs.tabs.len();
        for saved in tabs {
            let Some(url) = urls::web_address_without_credentials(&saved.url) else {
                continue;
            };
            let group = saved.group.filter(|group| {
                !saved.pinned
                    && !group.id.is_empty()
                    && group.id.len() <= 128
                    && !group.id.chars().any(char::is_control)
                    && group_name(&group.name).is_ok()
                    && group.color < 9
            });
            let key = (
                url.clone(),
                saved.pinned,
                group.as_ref().map(|group| group.id.clone()),
            );
            let duplicates = existing.entry(key).or_default();
            if *duplicates > 0 {
                *duplicates -= 1;
                continue;
            }
            let mut tab = self.allocate_tab(url);
            let title: String = saved.title.trim().chars().take(512).collect();
            if !title.is_empty() {
                tab.title = title;
            }
            tab.pinned = saved.pinned;
            tab.muted = saved.muted;
            tab.group = group.map(|group| groups.entry(group.id.clone()).or_insert(group).clone());
            self.tabs.tabs.push(tab);
        }
        self.tabs.tabs.sort_by_key(|tab| !tab.pinned);
        self.tabs.tabs.len() - count
    }

    pub fn replace_bookmarks(&mut self, mut bookmarks: Vec<Bookmark>) {
        let mut ids = std::collections::HashSet::new();
        bookmarks.retain_mut(|bookmark| {
            let Some(url) = urls::bookmark_url(&bookmark.url) else {
                return false;
            };
            bookmark.url = url;
            bookmark.id != u64::MAX
        });
        let mut next_id = bookmarks
            .iter()
            .map(|bookmark| bookmark.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        for bookmark in &mut bookmarks {
            if bookmark.id == 0 || !ids.insert(bookmark.id) {
                while ids.contains(&next_id) || next_id == u64::MAX {
                    next_id = next_id.wrapping_add(1).max(1);
                }
                bookmark.id = next_id;
                ids.insert(next_id);
                next_id = next_id.wrapping_add(1).max(1);
            }
        }
        self.next_bookmark_id = next_id;
        self.bookmarks = bookmarks;
    }

    pub fn add_bookmark(&mut self, url: String, title: &str) {
        self.add_bookmark_in(url, title, Vec::new());
    }

    pub fn add_bookmark_in(&mut self, url: String, title: &str, folder: Vec<String>) {
        self.insert_bookmark(Bookmark {
            id: 0,
            url,
            title: title.into(),
            folder,
            on_bar: Some(true),
        });
    }

    pub fn insert_bookmark(&mut self, mut bookmark: Bookmark) -> u64 {
        while self.next_bookmark_id == u64::MAX
            || self
                .bookmarks
                .iter()
                .any(|bookmark| bookmark.id == self.next_bookmark_id)
        {
            self.next_bookmark_id = self.next_bookmark_id.wrapping_add(1).max(1);
        }
        bookmark.title = if bookmark.title.trim().is_empty() {
            urls::title_for_url(&bookmark.url)
        } else {
            bookmark.title.trim().to_owned()
        };
        let id = self.next_bookmark_id;
        bookmark.id = id;
        self.bookmarks.push(bookmark);
        self.next_bookmark_id = self.next_bookmark_id.wrapping_add(1).max(1);
        id
    }

    pub fn remove_bookmark(&mut self, id: u64) -> bool {
        let before = self.bookmarks.len();
        self.bookmarks.retain(|bookmark| bookmark.id != id);
        self.bookmarks.len() != before
    }

    pub fn edit_bookmark(
        &mut self,
        id: u64,
        title: String,
        folder: Vec<String>,
        whole_folder: bool,
        on_bar: Option<bool>,
    ) -> Result<bool, String> {
        let index = self
            .bookmarks
            .iter()
            .position(|bookmark| bookmark.id == id)
            .ok_or("Закладка больше недоступна")?;
        let bookmark = &self.bookmarks[index];
        let previous_bar = bookmark.is_on_bar();
        let on_bar = on_bar.unwrap_or(previous_bar);
        let title = title.trim();
        if title.is_empty() || (title != bookmark.title && title.chars().count() > 512) {
            return Err("Введите название закладки до 512 символов".into());
        }
        if folder != bookmark.folder
            && (folder.len() > 32
                || folder.iter().any(|name| {
                    name.trim().is_empty()
                        || name.chars().any(char::is_control)
                        || name.chars().count() > 256
                }))
        {
            return Err("Укажите до 32 папок с названиями до 256 символов".into());
        }
        if bookmark.title == title && bookmark.folder == folder && previous_bar == on_bar {
            return Ok(false);
        }
        if whole_folder && (bookmark.folder != folder || previous_bar != on_bar) {
            let from = bookmark.folder.clone();
            if from.is_empty()
                || folder.is_empty()
                || (folder != from && on_bar == previous_bar && folder.starts_with(&from))
            {
                return Err("Выберите путь папки за пределами исходной папки".into());
            }
            if self.bookmarks.iter().any(|item| {
                item.is_on_bar() == previous_bar
                    && item.folder.starts_with(&from)
                    && item.folder.len() - from.len() + folder.len() > 32
            }) {
                return Err("Новый путь вложенной папки превышает 32 уровня".into());
            }
            for item in &mut self.bookmarks {
                if item.is_on_bar() == previous_bar && item.folder.starts_with(&from) {
                    item.folder.splice(..from.len(), folder.iter().cloned());
                    item.on_bar = Some(on_bar);
                }
            }
        } else {
            self.bookmarks[index].folder = folder;
            self.bookmarks[index].on_bar = Some(on_bar);
        }
        self.bookmarks[index].title = title.to_owned();
        Ok(true)
    }

    pub fn move_bookmark(&mut self, id: u64, before: Option<u64>) -> bool {
        move_before(&mut self.bookmarks, id, before, |item| item.id)
    }

    pub fn move_favorite(&mut self, id: u64, before: Option<u64>) -> bool {
        let visible: Vec<_> = self
            .bookmarks
            .iter()
            .enumerate()
            .filter(|(_, item)| item.is_on_bar())
            .take(12)
            .collect();
        if !visible.iter().any(|(_, item)| item.id == id)
            || before.is_some_and(|id| !visible.iter().any(|(_, item)| item.id == id))
        {
            return false;
        }
        let before = before.or_else(|| {
            self.bookmarks
                .get(visible.last()?.0 + 1)
                .map(|item| item.id)
        });
        self.move_bookmark(id, before)
    }

    pub fn move_bookmark_bar(&mut self, id: u64, before: Option<u64>) -> bool {
        let Some(source) = self
            .bookmarks
            .iter()
            .find(|item| item.id == id && item.is_on_bar())
        else {
            return false;
        };
        let folder = source.folder.first().cloned();
        let belongs = |item: &Bookmark| {
            item.is_on_bar()
                && (item.id == id
                    || folder
                        .as_ref()
                        .is_some_and(|name| item.folder.first() == Some(name)))
        };
        if before.is_some_and(|id| {
            !self
                .bookmarks
                .iter()
                .any(|item| item.id == id && item.is_on_bar() && !belongs(item))
        }) {
            return false;
        }
        let moved: Vec<_> = self
            .bookmarks
            .extract_if(.., |item| belongs(item))
            .collect();
        let index = before
            .and_then(|id| self.bookmarks.iter().position(|item| item.id == id))
            .unwrap_or(self.bookmarks.len());
        self.bookmarks.splice(index..index, moved);
        true
    }

    pub fn allocate_tab(&mut self, url: String) -> Tab {
        while self.next_tab_id == u32::MAX
            || self
                .tabs
                .tabs
                .iter()
                .chain(&self.tabs.recently_closed)
                .any(|tab| tab.id == self.next_tab_id)
        {
            self.next_tab_id = self.next_tab_id.wrapping_add(1).max(1);
        }
        let tab = Tab::new(self.next_tab_id, url);
        self.next_tab_id = self.next_tab_id.wrapping_add(1).max(1);
        tab
    }

    pub fn remove_tab(&mut self, id: u32) -> Option<Tab> {
        let index = self.tabs.tabs.iter().position(|tab| tab.id == id)?;
        let tab = self.tabs.tabs.remove(index);
        if self.tabs.active_id == id {
            self.tabs.active_id = self
                .tabs
                .tabs
                .get(index)
                .or_else(|| self.tabs.tabs.last())
                .map_or(0, |next| next.id);
        }
        Some(tab)
    }

    pub fn remember_closed(&mut self, tab: Tab) {
        if tab.private {
            return;
        }
        self.tabs.recently_closed.push(tab);
        if self.tabs.recently_closed.len() > RECENTLY_CLOSED_LIMIT {
            self.tabs.recently_closed.remove(0);
        }
    }

    pub fn move_tab(&mut self, id: u32, before: Option<u32>) -> bool {
        let Some(pinned) = self
            .tabs
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .map(|tab| tab.pinned)
        else {
            return false;
        };
        let first_normal = self
            .tabs
            .tabs
            .iter()
            .find(|tab| !tab.pinned)
            .map(|tab| tab.id);
        let before = match before {
            Some(id) => {
                let Some(target) = self.tabs.tabs.iter().find(|tab| tab.id == id) else {
                    return false;
                };
                if target.pinned == pinned {
                    Some(id)
                } else {
                    first_normal
                }
            }
            None if pinned => first_normal,
            None => None,
        };
        move_before(&mut self.tabs.tabs, id, before, |tab| tab.id)
    }

    pub fn set_pinned(&mut self, id: u32, pinned: bool) -> Result<(), String> {
        let index = self
            .tabs
            .tabs
            .iter()
            .position(|tab| tab.id == id)
            .ok_or("Вкладка закрыта")?;
        if self.tabs.tabs[index].pinned != pinned {
            let mut tab = self.tabs.tabs.remove(index);
            tab.pinned = pinned;
            if pinned {
                tab.group = None;
            }
            let boundary = self.tabs.tabs.iter().take_while(|tab| tab.pinned).count();
            self.tabs.tabs.insert(boundary, tab);
        }
        Ok(())
    }

    pub fn edit_tab_group(&mut self, id: u32, edit: TabGroupEdit) -> Result<(), String> {
        let index = self
            .tabs
            .tabs
            .iter()
            .position(|tab| tab.id == id)
            .ok_or("Вкладка больше недоступна")?;
        let tab = &self.tabs.tabs[index];
        if tab.pinned {
            return Err("Сначала открепите вкладку, чтобы добавить её в группу".into());
        }
        let private = tab.private;
        let group = match edit {
            TabGroupEdit::Create { name } => {
                let name = group_name(&name)?;
                let mut bytes = [0u8; 8];
                getrandom::fill(&mut bytes).map_err(|_| "Не удалось создать группу")?;
                let key = u64::from_le_bytes(bytes);
                Some(TabGroup {
                    id: format!("aurora-{key:016x}"),
                    name,
                    color: (key % 9) as u8,
                    collapsed: false,
                })
            }
            TabGroupEdit::Join { id } => Some(
                self.tabs
                    .tabs
                    .iter()
                    .filter(|tab| tab.private == private)
                    .filter_map(|tab| tab.group.as_ref())
                    .find(|group| group.id == id)
                    .ok_or("Группа больше недоступна")?
                    .clone(),
            ),
            TabGroupEdit::Rename { name } => {
                let mut group = tab.group.clone().ok_or("У вкладки нет группы")?;
                group.name = group_name(&name)?;
                self.update_tab_group(private, &group);
                return Ok(());
            }
            TabGroupEdit::Remove => None,
            TabGroupEdit::Ungroup => {
                let group = tab.group.as_ref().ok_or("У вкладки нет группы")?.id.clone();
                for tab in self
                    .tabs
                    .tabs
                    .iter_mut()
                    .chain(&mut self.tabs.recently_closed)
                {
                    if tab.private == private
                        && tab.group.as_ref().is_some_and(|item| item.id == group)
                    {
                        tab.group = None;
                    }
                }
                return Ok(());
            }
        };
        self.tabs.tabs[index].group = group;
        Ok(())
    }

    pub fn toggle_tab_group(&mut self, id: u32) -> Result<(), String> {
        let tab = self
            .tabs
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .ok_or("Вкладка больше недоступна")?;
        let private = tab.private;
        let mut group = tab.group.clone().ok_or("У вкладки нет группы")?;
        group.collapsed = !group.collapsed;
        self.update_tab_group(private, &group);
        Ok(())
    }

    fn update_tab_group(&mut self, private: bool, group: &TabGroup) {
        for tab in &mut self.tabs.tabs {
            if tab.private == private && tab.group.as_ref().is_some_and(|item| item.id == group.id)
            {
                tab.group = Some(group.clone());
            }
        }
        for tab in &mut self.tabs.recently_closed {
            if tab.private == private && tab.group.as_ref().is_some_and(|item| item.id == group.id)
            {
                tab.group = Some(group.clone());
            }
        }
    }

    pub fn closed_tab(&self, id: Option<u32>) -> Option<&Tab> {
        let closed = &self.tabs.recently_closed;
        id.map_or_else(
            || closed.last(),
            |id| closed.iter().find(|tab| tab.id == id),
        )
    }

    pub fn forget_closed(&mut self, id: u32) {
        self.tabs.recently_closed.retain(|tab| tab.id != id);
    }
}

pub struct AppState {
    pub data_dir: PathBuf,
    pub onboarding: crate::onboarding::Onboarding,
    pub store: Mutex<Store>,
    pub plugins: Mutex<PluginManager>,
    downloads: Mutex<Downloads>,
    protection: Mutex<Stats>,
    #[cfg(windows)]
    pub protection_reloads: Mutex<std::collections::HashSet<u32>>,
    pub session_token: String,
    pub ui_overlay: AtomicU32,
    pub media_fullscreen: AtomicU32,
    pub pre_media_fullscreen: AtomicBool,
    pub closing: AtomicBool,
    pub recovery_notices: Vec<String>,
    saver: Sender<SaveJob>,
    _profile_lock: File,
}

impl AppState {
    pub fn init(data_dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&data_dir)?;
        let profile_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(data_dir.join("profile.lock"))?;
        profile_lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
            fs::TryLockError::Error(error) => error,
        })?;
        let onboarding = crate::onboarding::Onboarding::load(&data_dir)?;
        let legacy = data_dir.join("history.json");
        let mut imported_legacy = false;
        let mut recovery_notices = Vec::new();
        let (db, history) = history_db::open(
            &data_dir,
            || {
                let entries = load_json::<Vec<HistoryEntry>>(&legacy);
                imported_legacy = entries.is_some();
                let mut entries = entries.unwrap_or_default();
                entries.retain(|entry| entry.id < i64::MAX as u64 && entry.ts <= i64::MAX as u64);
                entries
            },
            &mut recovery_notices,
        )?;
        let disk_history_count = history.len();
        let store = Store::load(&data_dir, history, &mut recovery_notices)?;
        let downloads = Downloads::from_saved(
            load_profile_json(&data_dir.join("downloads.json"), &mut recovery_notices)?
                .unwrap_or_default(),
        );
        let protection =
            load_profile_json(&data_dir.join("protection.json"), &mut recovery_notices)?
                .unwrap_or_default();
        if imported_legacy {
            if let Err(error) = fs::remove_file(&legacy) {
                eprintln!("Aurora: не удалось удалить прежний файл истории: {error}");
            }
        }
        let plugins = PluginManager::init(&data_dir);
        let mut nonce = [0u8; 32];
        getrandom::fill(&mut nonce).map_err(|error| io::Error::other(error.to_string()))?;
        let session_token = nonce.iter().map(|byte| format!("{byte:02x}")).collect();

        let (saver, receiver) = channel();
        if disk_history_count != store.history.len() {
            let _ = saver.send(SaveJob::History(store.history.clone()));
        }
        let dir = data_dir.clone();
        std::thread::Builder::new()
            .name("aurora-saver".into())
            .spawn(move || saver_loop(dir, receiver, db))?;

        Ok(Self {
            data_dir,
            onboarding,
            store: Mutex::new(store),
            plugins: Mutex::new(plugins),
            downloads: Mutex::new(downloads),
            protection: Mutex::new(protection),
            #[cfg(windows)]
            protection_reloads: Mutex::default(),
            session_token,
            ui_overlay: AtomicU32::new(0),
            media_fullscreen: AtomicU32::new(0),
            pre_media_fullscreen: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            recovery_notices,
            saver,
            _profile_lock: profile_lock,
        })
    }

    pub fn store_guard(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn plugins_guard(&self) -> MutexGuard<'_, PluginManager> {
        self.plugins
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub fn save_tabs(&self, store: &Store) {
        let mut session = TabsState::default();
        if store.settings.restore_session {
            session.tabs = store
                .tabs
                .tabs
                .iter()
                .filter(|tab| !tab.private)
                .cloned()
                .collect();
            session.active_id = if session
                .tabs
                .iter()
                .any(|tab| tab.id == store.tabs.active_id)
            {
                store.tabs.active_id
            } else {
                session.tabs.last().map_or(0, |tab| tab.id)
            };
        }
        let _ = self.saver.send(SaveJob::Tabs(session));
    }

    pub fn save_closed_tabs(&self, store: &Store) {
        let closed = if store.settings.restore_session && store.settings.record_history {
            store
                .tabs
                .recently_closed
                .iter()
                .filter(|tab| {
                    !tab.private && urls::web_address_without_credentials(&tab.url).is_some()
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let _ = self.saver.send(SaveJob::RecentlyClosed(closed));
    }

    pub fn save_settings(&self, store: &Store) {
        let _ = self.saver.send(SaveJob::Settings(store.settings.clone()));
    }

    pub fn save_history(&self, store: &Store) {
        let _ = self.saver.send(SaveJob::History(store.history.clone()));
    }

    pub fn save_visit(&self, entry: &HistoryEntry, oldest: Option<&HistoryEntry>) {
        let _ = self.saver.send(SaveJob::Visit(
            entry.clone(),
            oldest.map(|entry| (entry.ts, entry.id)),
        ));
    }

    pub fn save_bookmarks(&self, store: &Store) {
        let _ = self.saver.send(SaveJob::Bookmarks(store.bookmarks.clone()));
    }

    pub fn downloads_guard(&self) -> MutexGuard<'_, Downloads> {
        self.downloads
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub fn save_downloads(&self) {
        let _ = self
            .saver
            .send(SaveJob::Downloads(self.downloads_guard().persisted()));
    }

    pub fn protection_stats(&self) -> Stats {
        *self
            .protection
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub fn record_block(&self, bytes: u64) {
        let mut stats = self
            .protection
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        stats.record(bytes);
        if stats.blocked % 16 == 1 {
            let _ = self.saver.send(SaveJob::Protection(*stats));
        }
    }

    pub fn flush_saves(&self) -> Result<(), String> {
        let (reply, done) = channel();
        self.saver
            .send(SaveJob::Flush(reply))
            .map_err(|_| "Сохранение профиля недоступно".to_owned())?;
        done.recv_timeout(Duration::from_secs(5))
            .map_err(|_| "Сохранение профиля не завершилось. Повторите попытку.".to_owned())?
    }

    pub fn save_before_exit(&self) -> Result<(), String> {
        {
            let store = self.store_guard();
            self.save_settings(&store);
            self.save_tabs(&store);
            self.save_closed_tabs(&store);
            self.save_bookmarks(&store);
        }
        self.save_downloads();
        let _ = self
            .saver
            .send(SaveJob::Protection(self.protection_stats()));
        self.flush_saves()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_path(name: &str) -> PathBuf {
        let token = getrandom::u64().unwrap();
        std::env::temp_dir().join(format!("aurora-{name}-{token:016x}"))
    }

    #[test]
    fn failed_write_is_reported_and_a_later_flush_retries_it() {
        let dir = test_path("save-test");
        fs::create_dir_all(&dir).unwrap();
        let state = AppState::init(dir.clone()).unwrap();
        let path = dir.join("bookmarks.json");
        fs::create_dir(&path).unwrap();
        {
            let mut store = state.store_guard();
            store.add_bookmark("https://example.org/".into(), "After retry");
            state.save_bookmarks(&store);
        }
        assert!(state.flush_saves().unwrap_err().contains("bookmarks.json"));
        fs::remove_dir(&path).unwrap();
        state.flush_saves().unwrap();
        assert!(load_json::<Vec<Bookmark>>(&path)
            .unwrap()
            .iter()
            .any(|entry| entry.title == "After retry"));
        drop(state);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clearing_history_removes_visits_from_the_recovery_snapshot() {
        let dir = test_path("history-erase");
        let state = AppState::init(dir.clone()).unwrap();
        {
            let mut store = state.store_guard();
            assert!(store.push_history("https://example.invalid/", "Test visit"));
            state.save_visit(store.history.last().unwrap(), store.history.first());
        }
        state.flush_saves().unwrap();
        {
            let previous = rusqlite::Connection::open(dir.join("history.sqlite3.bak")).unwrap();
            assert_eq!(history_db::read(&previous).unwrap().len(), 1);
        }
        {
            let mut store = state.store_guard();
            store.history.clear();
            state.save_history(&store);
        }
        state.flush_saves().unwrap();
        let snapshot = rusqlite::Connection::open(dir.join("history.sqlite3.bak")).unwrap();
        assert!(history_db::read(&snapshot).unwrap().is_empty());
        drop(snapshot);
        drop(state);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn recovers_a_damaged_snapshot_without_losing_the_original_bytes() {
        let dir = test_path("profile-recovery-test");
        fs::create_dir_all(&dir).unwrap();
        let settings = dir.join("settings.json");
        fs::write(&settings, b"broken json").unwrap();
        fs::write(dir.join("settings.json.bak"), br#"{"theme":"light"}"#).unwrap();
        let state = AppState::init(dir.clone()).unwrap();
        assert_eq!(state.store_guard().settings.theme, "light");
        assert_eq!(state.recovery_notices.len(), 1);
        let original = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .find(|entry| entry.path().extension().is_some_and(|ext| ext == "damaged"))
            .unwrap();
        assert_eq!(fs::read(original.path()).unwrap(), b"broken json");
        assert_eq!(load_json::<Settings>(&settings).unwrap().theme, "light");
        drop(state);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_large_history_and_updates_one_visit() {
        let dir = test_path("history-test");
        fs::create_dir_all(&dir).unwrap();
        let total = 50_000u64;
        let now = now_secs();
        let entries: Vec<_> = (1..=total)
            .map(|id| HistoryEntry {
                id,
                title: format!("Visit {id}"),
                url: format!("https://example.org/{id}"),
                ts: now - total + id,
            })
            .collect();
        write_file(
            &dir.join("history.json"),
            &serde_json::to_vec(&entries).unwrap(),
        )
        .unwrap();
        let state = AppState::init(dir.clone()).unwrap();
        assert!(!dir.join("history.json").exists());
        {
            let mut store = state.store_guard();
            assert_eq!(store.history.len(), total as usize);
            assert!(store.push_history("https://example.org/latest", "Latest"));
            state.save_visit(store.history.last().unwrap(), store.history.first());
        }
        state.flush_saves().unwrap();
        let db = rusqlite::Connection::open(dir.join("history.sqlite3")).unwrap();
        let entries = history_db::read(&db).unwrap();
        assert_eq!(entries.len(), total as usize);
        assert_eq!(entries.first().unwrap().id, 2);
        assert_eq!(entries.last().unwrap().url, "https://example.org/latest");
        drop(db);
        drop(state);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn editing_bookmark_keeps_its_address_and_id() {
        let mut store = Store::load(
            &std::env::temp_dir().join("aurora-bookmark-edit-test-empty-profile"),
            Vec::new(),
            &mut Vec::new(),
        )
        .unwrap();
        store.replace_bookmarks(Vec::new());
        store.add_bookmark("https://example.org/".to_owned(), "Old name");
        let id = store.bookmarks[0].id;
        let folder = vec!["Работа".to_owned(), "Проект / Код".to_owned()];
        assert!(store
            .edit_bookmark(id, "  New name  ".to_owned(), folder.clone(), false, None)
            .unwrap());
        assert!(store
            .edit_bookmark(id, "Bad edit".to_owned(), vec!["".to_owned()], false, None)
            .is_err());
        let bookmark = &store.bookmarks[0];
        assert_eq!(bookmark.id, id);
        assert_eq!(bookmark.url, "https://example.org/");
        assert_eq!(bookmark.title, "New name");
        assert_eq!(bookmark.folder, folder);
    }

    #[test]
    fn toolbar_reorder_moves_a_folder_as_one_item_and_retains_legacy_bookmarks() {
        let mut store =
            Store::load(&test_path("toolbar-reorder"), Vec::new(), &mut Vec::new()).unwrap();
        store.replace_bookmarks(Vec::new());
        for (host, folder) in [("a", "Work"), ("b", ""), ("c", "Work"), ("d", "Work")] {
            store.add_bookmark_in(
                format!("https://{host}.example/"),
                host,
                (!folder.is_empty())
                    .then(|| folder.to_owned())
                    .into_iter()
                    .collect(),
            );
        }
        store.bookmarks[0].on_bar = None;
        store.bookmarks[3].on_bar = Some(false);
        let a = store.bookmarks[0].id;
        let b = store.bookmarks[1].id;
        let c = store.bookmarks[2].id;
        let d = store.bookmarks[3].id;
        assert!(!store.move_bookmark_bar(a, Some(c)));
        assert!(!store.move_bookmark_bar(a, Some(d)));
        assert!(store.move_bookmark_bar(a, None));
        assert_eq!(
            store
                .bookmarks
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            [b, d, a, c]
        );
    }

    #[test]
    fn moving_a_bookmark_folder_retains_children_and_rejects_cycles() {
        let mut store = Store::load(
            &std::env::temp_dir().join("aurora-bookmark-folder-test-empty-profile"),
            Vec::new(),
            &mut Vec::new(),
        )
        .unwrap();
        store.replace_bookmarks(Vec::new());
        store.add_bookmark_in("https://example.org/".into(), "A", vec!["Work".into()]);
        store.add_bookmark_in(
            "https://example.com/".into(),
            "B",
            vec!["Work".into(), "Research".into()],
        );
        let (a, b) = (store.bookmarks[0].id, store.bookmarks[1].id);
        assert!(store
            .edit_bookmark(
                a,
                "A".into(),
                vec!["Work".into(), "Nested".into()],
                true,
                None
            )
            .is_err());
        assert!(store
            .edit_bookmark(
                a,
                "A".into(),
                vec!["Archive".into(), "Work".into()],
                true,
                None
            )
            .unwrap());
        assert!(store.move_bookmark(b, Some(a)));
        assert_eq!(store.bookmarks[0].folder, ["Archive", "Work", "Research"]);
        assert_eq!(store.bookmarks[1].folder, ["Archive", "Work"]);
    }

    #[test]
    fn closed_tabs_survive_restart_and_are_removed_when_history_is_disabled() {
        let id = getrandom::u64().unwrap();
        let dir = std::env::temp_dir().join(format!("aurora-recent-tabs-{id:016x}"));
        let public = "https://example.invalid/recent";
        {
            let state = AppState::init(dir.clone()).unwrap();
            let mut store = state.store_guard();
            let recent = store.allocate_tab(public.into());
            store.remember_closed(recent);
            let mut private = store.allocate_tab("https://example.invalid/private".into());
            private.private = true;
            store.remember_closed(private);
            state.save_closed_tabs(&store);
            drop(store);
            state.flush_saves().unwrap();
        }
        {
            let state = AppState::init(dir.clone()).unwrap();
            let mut store = state.store_guard();
            assert_eq!(store.tabs.recently_closed.len(), 1);
            assert_eq!(store.closed_tab(None).unwrap().url, public);
            let remembered_id = store.closed_tab(None).unwrap().id;
            assert_eq!(
                store.closed_tab(Some(remembered_id)).unwrap().id,
                remembered_id
            );
            assert_ne!(store.allocate_tab(public.into()).id, remembered_id);
            store.settings.record_history = false;
            state.save_settings(&store);
            state.save_closed_tabs(&store);
            drop(store);
            state.flush_saves().unwrap();
        }
        let saved: Vec<Tab> = load_json(&dir.join("closed-tabs.json")).unwrap();
        assert!(saved.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tab_backups_preserve_groups_and_do_not_duplicate_or_export_private_tabs() {
        let mut store = Store::load(
            &std::env::temp_dir().join("aurora-tab-backup-test-empty-profile"),
            Vec::new(),
            &mut Vec::new(),
        )
        .unwrap();
        let mut tab = Tab::new(88, "https://example.invalid/".into());
        tab.group = Some(TabGroup {
            id: "fixture".into(),
            name: "Research".into(),
            color: 8,
            collapsed: true,
        });
        tab.muted = true;
        tab.private = true;
        assert!(BackupTab::from_open_tab(&tab).is_none());
        tab.private = false;
        let snapshot = || vec![BackupTab::from_open_tab(&tab).unwrap()];
        assert_eq!(store.merge_backup_tabs(snapshot()), 1);
        assert_eq!(store.merge_backup_tabs(snapshot()), 0);
        let restored = store.tabs.tabs.last().unwrap();
        assert_eq!(restored.group, tab.group);
        assert!(restored.muted);
        assert_ne!(restored.id, tab.id);
        assert!(
            urls::web_address_without_credentials("https://user:password@example.invalid/")
                .is_none()
        );
        assert!(urls::web_address_without_credentials("file:///C:/test.html").is_none());
    }

    #[test]
    fn groups_keep_members_in_sync_and_respect_private_tabs() {
        let mut store = Store::load(
            &std::env::temp_dir().join("aurora-tab-group-test-empty-profile"),
            Vec::new(),
            &mut Vec::new(),
        )
        .unwrap();
        let first = store.tabs.tabs[0].id;
        let second = store.allocate_tab("https://example.org/".into());
        let mut third = store.allocate_tab("https://example.com/".into());
        third.private = true;
        let (second_id, third_id) = (second.id, third.id);
        store.tabs.tabs.extend([second, third]);
        store
            .edit_tab_group(
                first,
                TabGroupEdit::Create {
                    name: "Work".into(),
                },
            )
            .unwrap();
        let id = store.tabs.tabs[0].group.as_ref().unwrap().id.clone();
        assert!(store
            .edit_tab_group(third_id, TabGroupEdit::Join { id: id.clone() })
            .is_err());
        store
            .edit_tab_group(second_id, TabGroupEdit::Join { id })
            .unwrap();
        store
            .edit_tab_group(
                second_id,
                TabGroupEdit::Rename {
                    name: "Research".into(),
                },
            )
            .unwrap();
        store.toggle_tab_group(first).unwrap();
        let group = store.tabs.tabs[0].group.as_ref().unwrap();
        assert_eq!(group.name, "Research");
        assert!(group.collapsed);
        assert_eq!(Some(group), store.tabs.tabs[1].group.as_ref());
        assert!(store.tabs.tabs[2].group.is_none());
        store.edit_tab_group(first, TabGroupEdit::Ungroup).unwrap();
        assert_eq!(store.tabs.tabs.len(), 3);
        assert!(store.tabs.tabs.iter().all(|tab| tab.group.is_none()));
    }

    #[test]
    fn moving_tabs_preserves_the_active_tab_and_rejects_stale_targets() {
        let mut store = Store::load(
            &std::env::temp_dir().join("aurora-reorder-test-empty-profile"),
            Vec::new(),
            &mut Vec::new(),
        )
        .unwrap();
        let first = store.tabs.tabs[0].id;
        let second = store.allocate_tab("https://example.com/".into());
        let third = store.allocate_tab("https://example.org/".into());
        let (second_id, third_id) = (second.id, third.id);
        store.tabs.tabs.extend([second, third]);
        store.tabs.active_id = second_id;
        assert!(store.move_tab(third_id, Some(first)));
        assert!(store.move_tab(first, None));
        assert!(!store.move_tab(second_id, Some(u32::MAX)));
        assert_eq!(store.tabs.active_id, second_id);
        let order: Vec<_> = store.tabs.tabs.iter().map(|tab| tab.id).collect();
        assert_eq!(order, [third_id, second_id, first]);
    }

    #[test]
    fn pinned_tabs_stay_before_regular_tabs_when_reordered() {
        let mut store = Store::load(
            &std::env::temp_dir().join("aurora-pinned-tab-test-empty-profile"),
            Vec::new(),
            &mut Vec::new(),
        )
        .unwrap();
        let first = store.tabs.tabs[0].id;
        let second = store.allocate_tab("https://example.com/".into());
        let third = store.allocate_tab("https://example.org/".into());
        let (second_id, third_id) = (second.id, third.id);
        store.tabs.tabs.extend([second, third]);
        store.set_pinned(third_id, true).unwrap();
        store.set_pinned(second_id, true).unwrap();
        assert!(store.move_tab(third_id, None));
        assert!(!store.move_tab(first, Some(third_id)));
        assert!(store
            .edit_tab_group(
                third_id,
                TabGroupEdit::Create {
                    name: "Group".into()
                }
            )
            .is_err());
        assert_eq!(
            store.tabs.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [second_id, third_id, first]
        );
        store.set_pinned(second_id, false).unwrap();
        assert_eq!(store.tabs.tabs[0].id, third_id);
        assert_eq!(store.tabs.active_id, first);
    }
}
