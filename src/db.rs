use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct Item {
    pub id: i64,
    #[allow(dead_code)]
    pub video_id: String,
    pub url: String,
    pub title: String,
    pub playlist: Option<String>,
    pub quality: String,
    pub status: String,
    pub attempts: i64,
    pub error: Option<String>,
    pub file_path: Option<String>,
    #[allow(dead_code)]
    pub added_at: String,
    #[allow(dead_code)]
    pub finished_at: Option<String>,
}

pub struct NewItem<'a> {
    pub video_id: &'a str,
    pub url: &'a str,
    pub title: &'a str,
    pub playlist: Option<&'a str>,
    pub quality: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertResult {
    Added(i64),
    Duplicate { id: i64, status: String },
}

/// Returns current UTC timestamp formatted as `YYYY-MM-DDTHH:MM:SSZ` without extra crates.
pub fn now_utc_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    unix_secs_to_iso(secs)
}

fn unix_secs_to_iso(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Opens the SQLite database at `db_path` using the default journal mode (not WAL).
pub fn open_db(db_path: &Path) -> Result<Connection> {
    let conn = Connection::open(db_path)
        .with_context(|| format!("failed to open SQLite database at {}", db_path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .context("failed to set SQLite busy timeout")?;
    conn.execute_batch("PRAGMA journal_mode = DELETE; PRAGMA foreign_keys = ON;")
        .context("failed to configure SQLite pragmas")?;
    Ok(conn)
}

/// Opens the database and ensures the `items` table exists.
pub fn init_db(db_path: &Path) -> Result<Connection> {
    let conn = open_db(db_path)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS items (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            video_id    TEXT NOT NULL,
            url         TEXT NOT NULL,
            title       TEXT NOT NULL,
            playlist    TEXT,
            quality     TEXT NOT NULL,
            status      TEXT NOT NULL CHECK (status IN ('queued', 'downloading', 'done', 'failed')),
            attempts    INTEGER NOT NULL DEFAULT 0,
            error       TEXT,
            file_path   TEXT,
            added_at    TEXT NOT NULL,
            finished_at TEXT,
            UNIQUE (video_id, quality)
        );",
    )
    .context("failed to create items table")?;
    Ok(conn)
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: row.get(0)?,
        video_id: row.get(1)?,
        url: row.get(2)?,
        title: row.get(3)?,
        playlist: row.get(4)?,
        quality: row.get(5)?,
        status: row.get(6)?,
        attempts: row.get(7)?,
        error: row.get(8)?,
        file_path: row.get(9)?,
        added_at: row.get(10)?,
        finished_at: row.get(11)?,
    })
}

pub fn insert_item(conn: &Connection, item: &NewItem<'_>) -> Result<InsertResult> {
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, status FROM items WHERE video_id = ?1 AND quality = ?2;",
            params![item.video_id, item.quality],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .context("failed to check for existing item")?;

    if let Some((id, status)) = existing {
        return Ok(InsertResult::Duplicate { id, status });
    }

    let added_at = now_utc_iso();
    conn.execute(
        "INSERT INTO items (video_id, url, title, playlist, quality, status, attempts, added_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'queued', 0, ?6);",
        params![
            item.video_id,
            item.url,
            item.title,
            item.playlist,
            item.quality,
            added_at
        ],
    )
    .context("failed to insert queue item")?;

    Ok(InsertResult::Added(conn.last_insert_rowid()))
}

pub fn get_item(conn: &Connection, id: i64) -> Result<Option<Item>> {
    conn.query_row(
        "SELECT id, video_id, url, title, playlist, quality, status, attempts,
                error, file_path, added_at, finished_at
         FROM items WHERE id = ?1;",
        params![id],
        row_to_item,
    )
    .optional()
    .context("failed to fetch item")
}

pub fn list_items(conn: &Connection, status_filter: Option<&str>) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    if let Some(status) = status_filter {
        let mut stmt = conn.prepare(
            "SELECT id, video_id, url, title, playlist, quality, status, attempts,
                    error, file_path, added_at, finished_at
             FROM items WHERE status = ?1 ORDER BY id ASC;",
        )?;
        let rows = stmt.query_map(params![status], row_to_item)?;
        for row in rows {
            items.push(row?);
        }
    } else {
        let mut stmt = conn.prepare(
            "SELECT id, video_id, url, title, playlist, quality, status, attempts,
                    error, file_path, added_at, finished_at
             FROM items ORDER BY id ASC;",
        )?;
        let rows = stmt.query_map([], row_to_item)?;
        for row in rows {
            items.push(row?);
        }
    }
    Ok(items)
}

pub fn next_queued_item(conn: &Connection) -> Result<Option<Item>> {
    conn.query_row(
        "SELECT id, video_id, url, title, playlist, quality, status, attempts,
                error, file_path, added_at, finished_at
         FROM items WHERE status = 'queued' ORDER BY id ASC LIMIT 1;",
        [],
        row_to_item,
    )
    .optional()
    .context("failed to query next queued item")
}

pub fn reset_downloading_to_queued(conn: &Connection) -> Result<usize> {
    let count = conn
        .execute(
            "UPDATE items SET status = 'queued' WHERE status = 'downloading';",
            [],
        )
        .context("failed to reset downloading rows")?;
    Ok(count)
}

pub fn mark_downloading(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE items SET status = 'downloading', attempts = attempts + 1, error = NULL
         WHERE id = ?1;",
        params![id],
    )
    .context("failed to mark item as downloading")?;
    Ok(())
}

pub fn requeue_after_interrupt(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(
        "UPDATE items
         SET status = 'queued', attempts = CASE WHEN attempts > 0 THEN attempts - 1 ELSE 0 END
         WHERE id = ?1;",
        params![id],
    )
    .context("failed to requeue interrupted item")?;
    Ok(())
}

pub fn requeue_with_error(conn: &Connection, id: i64, error: &str) -> Result<()> {
    conn.execute(
        "UPDATE items SET status = 'queued', error = ?2 WHERE id = ?1;",
        params![id, error],
    )
    .context("failed to requeue item after error")?;
    Ok(())
}

pub fn mark_done(conn: &Connection, id: i64, rel_file_path: &str) -> Result<()> {
    let finished_at = now_utc_iso();
    conn.execute(
        "UPDATE items
         SET status = 'done', file_path = ?2, error = NULL, finished_at = ?3
         WHERE id = ?1;",
        params![id, rel_file_path, finished_at],
    )
    .context("failed to mark item as done")?;
    Ok(())
}

pub fn mark_failed(conn: &Connection, id: i64, error: &str) -> Result<()> {
    let finished_at = now_utc_iso();
    conn.execute(
        "UPDATE items
         SET status = 'failed', error = ?2, finished_at = ?3
         WHERE id = ?1;",
        params![id, error, finished_at],
    )
    .context("failed to mark item as failed")?;
    Ok(())
}

pub fn retry_item(conn: &Connection, id: i64) -> Result<bool> {
    let changed = conn
        .execute(
            "UPDATE items
             SET status = 'queued', attempts = 0, error = NULL, finished_at = NULL
             WHERE id = ?1 AND status IN ('failed', 'downloading');",
            params![id],
        )
        .context("failed to retry item")?;
    Ok(changed > 0)
}

pub fn retry_all_failed(conn: &Connection) -> Result<usize> {
    let changed = conn
        .execute(
            "UPDATE items
             SET status = 'queued', attempts = 0, error = NULL, finished_at = NULL
             WHERE status = 'failed';",
            [],
        )
        .context("failed to retry failed items")?;
    Ok(changed)
}

pub fn remove_item(conn: &Connection, id: i64) -> Result<Option<Item>> {
    let item = get_item(conn, id)?;
    if item.is_some() {
        conn.execute("DELETE FROM items WHERE id = ?1;", params![id])
            .context("failed to remove item from database")?;
    }
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn init_db_uses_delete_journal_mode_and_creates_items() {
        let dir = std::env::temp_dir().join(format!("ytrs_db_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("ytrs.db");

        let conn = init_db(&db_path).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "delete");

        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM items;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);

        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_deduplicates_by_video_id_and_quality() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                video_id TEXT NOT NULL,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                playlist TEXT,
                quality TEXT NOT NULL,
                status TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                error TEXT,
                file_path TEXT,
                added_at TEXT NOT NULL,
                finished_at TEXT,
                UNIQUE (video_id, quality)
            );",
        )
        .unwrap();

        let item = NewItem {
            video_id: "abc123",
            url: "https://youtu.be/abc123",
            title: "Test Video",
            playlist: None,
            quality: "720",
        };
        let first = insert_item(&conn, &item).unwrap();
        assert!(matches!(first, InsertResult::Added(1)));

        let dup = insert_item(&conn, &item).unwrap();
        assert_eq!(
            dup,
            InsertResult::Duplicate {
                id: 1,
                status: "queued".to_string()
            }
        );

        let other_q = NewItem {
            quality: "audio",
            ..item
        };
        assert!(matches!(
            insert_item(&conn, &other_q).unwrap(),
            InsertResult::Added(2)
        ));
    }

    #[test]
    fn unix_timestamp_formats_iso_utc() {
        assert_eq!(unix_secs_to_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(unix_secs_to_iso(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn recover_retry_and_remove_item_behave_correctly() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                video_id TEXT NOT NULL,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                playlist TEXT,
                quality TEXT NOT NULL,
                status TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                error TEXT,
                file_path TEXT,
                added_at TEXT NOT NULL,
                finished_at TEXT,
                UNIQUE (video_id, quality)
            );",
        )
        .unwrap();

        let item = NewItem {
            video_id: "vid1",
            url: "https://youtu.be/vid1",
            title: "Crash Test",
            playlist: None,
            quality: "720",
        };
        let id = match insert_item(&conn, &item).unwrap() {
            InsertResult::Added(id) => id,
            _ => panic!("expected insert"),
        };

        // Simulate crash mid-download.
        mark_downloading(&conn, id).unwrap();
        assert_eq!(get_item(&conn, id).unwrap().unwrap().status, "downloading");
        assert_eq!(reset_downloading_to_queued(&conn).unwrap(), 1);
        assert_eq!(get_item(&conn, id).unwrap().unwrap().status, "queued");

        // Simulate exhausting attempts -> failed -> retry.
        mark_failed(&conn, id, "boom").unwrap();
        assert_eq!(get_item(&conn, id).unwrap().unwrap().status, "failed");
        assert_eq!(retry_all_failed(&conn).unwrap(), 1);
        let retried = get_item(&conn, id).unwrap().unwrap();
        assert_eq!(retried.status, "queued");
        assert_eq!(retried.attempts, 0);
        assert!(retried.error.is_none());

        // Single retry returns false when already queued.
        assert!(!retry_item(&conn, id).unwrap());

        // Remove returns the removed item and deletes row.
        let removed = remove_item(&conn, id).unwrap().unwrap();
        assert_eq!(removed.id, id);
        assert!(get_item(&conn, id).unwrap().is_none());
    }
}
