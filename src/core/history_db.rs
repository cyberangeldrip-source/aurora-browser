use std::{fs, io, path::Path};

use rusqlite::{params, Connection, ErrorCode, OpenFlags, Transaction};

use crate::core::model::HistoryEntry;

const DATABASE: &str = "history.sqlite3";
const BACKUP: &str = "history.sqlite3.bak";

pub fn open(
    dir: &Path,
    mut legacy: impl FnMut() -> Vec<HistoryEntry>,
    notices: &mut Vec<String>,
) -> io::Result<(Connection, Vec<HistoryEntry>)> {
    let path = dir.join(DATABASE);
    match open_and_read(&path, &mut legacy) {
        Ok(history) => Ok(history),
        Err(error) if damaged(&error) => {
            let backup = dir.join(BACKUP);
            let recovery = if backup.try_exists()? {
                match Connection::open_with_flags(&backup, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .and_then(|db| read(&db))
                {
                    Ok(_) => Some(fs::read(&backup)?),
                    Err(error) if damaged(&error) => None,
                    Err(error) => return Err(history_error(error)),
                }
            } else {
                None
            };
            let mut random = [0; 8];
            getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
            let archive = dir.join(format!(
                "history-damaged-{:016x}",
                u64::from_le_bytes(random)
            ));
            fs::create_dir(&archive)?;
            fs::copy(&path, archive.join(DATABASE))?;
            for name in ["history.sqlite3-wal", "history.sqlite3-shm"] {
                let source = dir.join(name);
                if source.try_exists()? {
                    fs::copy(&source, archive.join(name))?;
                }
            }
            for name in ["history.sqlite3-wal", "history.sqlite3-shm"] {
                remove_if_present(&dir.join(name))?;
            }
            if let Some(bytes) = recovery {
                super::store::write_file(&path, &bytes)?;
                notices.push("История восстановлена из резервной копии.".into());
            } else {
                // Move the original out of the way only after copying all related files.
                fs::remove_file(&path)?;
                notices.push(
                    "Aurora открыла новую историю. Повреждённая база сохранена отдельно.".into(),
                );
            }
            open_and_read(&path, legacy).map_err(history_error)
        }
        Err(error) => Err(history_error(error)),
    }
}

fn damaged(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

fn history_error(error: rusqlite::Error) -> io::Error {
    io::Error::other(format!("Не удалось открыть историю Aurora. {error}"))
}

fn open_and_read(
    path: &Path,
    legacy: impl FnOnce() -> Vec<HistoryEntry>,
) -> rusqlite::Result<(Connection, Vec<HistoryEntry>)> {
    let mut connection = Connection::open(path)?;
    connection.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
        CREATE TABLE IF NOT EXISTS visits (id INTEGER PRIMARY KEY, url TEXT NOT NULL,
            title TEXT NOT NULL, ts INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS visits_order ON visits(ts,id);",
    )?;
    let version: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == 0 {
        let transaction = connection.transaction()?;
        for entry in legacy() {
            write_visit(&transaction, &entry)?;
        }
        transaction.pragma_update(None, "user_version", 1)?;
        transaction.commit()?;
    }
    let visits = read(&connection)?;
    Ok((connection, visits))
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn invalidate_backup(dir: &Path) -> io::Result<()> {
    remove_if_present(&dir.join(BACKUP))
}

pub fn backup(db: &Connection, dir: &Path) -> io::Result<()> {
    let temporary = dir.join("history.sqlite3.backup-pending");
    remove_if_present(&temporary)?;
    let result = (|| {
        db.execute("VACUUM INTO ?1", [temporary.to_string_lossy().as_ref()])
            .map_err(io::Error::other)?;
        fs::OpenOptions::new()
            .write(true)
            .open(&temporary)?
            .sync_all()?;
        fs::rename(&temporary, dir.join(BACKUP))
    })();
    if result.is_err() {
        let _ = remove_if_present(&temporary);
    }
    result
}

pub fn read(db: &Connection) -> rusqlite::Result<Vec<HistoryEntry>> {
    let mut query = db.prepare("SELECT id,url,title,ts FROM visits ORDER BY ts,id")?;
    let rows = query.query_map([], |row| {
        Ok(HistoryEntry {
            id: row.get(0)?,
            url: row.get(1)?,
            title: row.get(2)?,
            ts: row.get(3)?,
        })
    })?;
    rows.collect()
}

pub fn write_visit(db: &Transaction<'_>, value: &HistoryEntry) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO visits(id,url,title,ts) VALUES (?1,?2,?3,?4)
        ON CONFLICT(id) DO UPDATE SET url=excluded.url,title=excluded.title,ts=excluded.ts",
        params![value.id, value.url, value.title, value.ts],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_a_corrupt_database_from_a_complete_wal_snapshot() {
        let dir =
            std::env::temp_dir().join(format!("aurora-history-db-recovery-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut notices = Vec::new();
        let (mut db, _) = open(&dir, Vec::new, &mut notices).unwrap();
        let transaction = db.transaction().unwrap();
        write_visit(
            &transaction,
            &HistoryEntry {
                id: 1,
                url: "https://example.invalid/".into(),
                title: "Test visit".into(),
                ts: 1,
            },
        )
        .unwrap();
        transaction.commit().unwrap();
        backup(&db, &dir).unwrap();
        drop(db);

        fs::write(dir.join(DATABASE), b"Damaged history fixture").unwrap();
        let (db, history) = open(&dir, Vec::new, &mut notices).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].title, "Test visit");
        assert_eq!(notices.len(), 1);
        let archive = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("history-damaged-")
            })
            .unwrap();
        assert_eq!(
            fs::read(archive.path().join(DATABASE)).unwrap(),
            b"Damaged history fixture"
        );
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preserves_corrupt_original_without_a_backup() {
        let dir =
            std::env::temp_dir().join(format!("aurora-history-db-fresh-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(DATABASE), b"Damaged history fixture").unwrap();
        let (db, visits) = open(&dir, Vec::new, &mut Vec::new()).unwrap();
        assert!(visits.is_empty());
        assert!(fs::read_dir(&dir).unwrap().flatten().any(|entry| entry
            .file_name()
            .to_string_lossy()
            .starts_with("history-damaged-")));
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }
}
