use anyhow::{Context, Result};
use chrono::{DateTime, Local, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SCHEMA_VERSION: i64 = 2;

#[derive(Debug, Clone)]
pub struct Item {
    pub id: i64,
    pub video_id: String,
    pub url: String,
    pub title: String,
    pub playlist: Option<String>,
    pub outputs: String,
    pub quality: i64,
    pub lang: Option<String>,
    pub keep_sponsors: bool,
    pub use_cookies: bool,
    pub status: String,
    pub attempts: i64,
    pub error: Option<String>,
    #[allow(dead_code)]
    pub added_at: String,
    #[allow(dead_code)]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemFile {
    pub kind: String,
    pub path: String,
}

pub struct NewItem<'a> {
    pub video_id: &'a str,
    pub url: &'a str,
    pub title: &'a str,
    pub playlist: Option<&'a str>,
    pub outputs: &'a str,
    pub quality: i64,
    pub lang: Option<&'a str>,
    pub keep_sponsors: bool,
    pub use_cookies: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertResult {
    Added(i64),
    Duplicate { id: i64, status: String },
}

/// Returns current UTC timestamp formatted as `YYYY-MM-DDTHH:MM:SSZ`.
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

/// Opens the database and ensures the v2 schema exists, migrating v1 in one transaction.
pub fn init_db(db_path: &Path) -> Result<Connection> {
    let mut conn = open_db(db_path)?;
    ensure_schema(&mut conn)?;
    Ok(conn)
}

pub fn ensure_schema(conn: &mut Connection) -> Result<()> {
    let user_version: i64 = conn
        .query_row("PRAGMA user_version;", [], |r| r.get(0))
        .context("failed to read PRAGMA user_version")?;

    if user_version >= SCHEMA_VERSION {
        return Ok(());
    }

    let has_items_table: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'items';",
            [],
            |r| r.get(0),
        )
        .context("failed to inspect sqlite_master")?;

    if !has_items_table {
        create_v2_tables(conn)?;
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))
            .context("failed to set PRAGMA user_version")?;
        return Ok(());
    }

    migrate_v1_to_v2(conn)
}

fn create_v2_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS items (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            video_id      TEXT NOT NULL,
            url           TEXT NOT NULL,
            title         TEXT NOT NULL,
            playlist      TEXT,
            outputs       TEXT NOT NULL,
            quality       INTEGER NOT NULL,
            lang          TEXT,
            keep_sponsors INTEGER NOT NULL DEFAULT 0,
            use_cookies   INTEGER NOT NULL DEFAULT 0,
            status        TEXT NOT NULL CHECK (status IN ('queued', 'downloading', 'done', 'failed')),
            attempts      INTEGER NOT NULL DEFAULT 0,
            error         TEXT,
            added_at      TEXT NOT NULL,
            finished_at   TEXT,
            UNIQUE (video_id, outputs, quality)
        );
        CREATE TABLE IF NOT EXISTS files (
            id      INTEGER PRIMARY KEY AUTOINCREMENT,
            item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
            kind    TEXT NOT NULL,
            path    TEXT NOT NULL
        );",
    )
    .context("failed to create v2 schema tables")?;
    Ok(())
}

fn migrate_v1_to_v2(conn: &mut Connection) -> Result<()> {
    let tx = conn
        .transaction()
        .context("failed to start v1->v2 migration transaction")?;

    // Check whether v1 `file_path` column exists.
    let has_file_path: bool = {
        let mut stmt = tx.prepare("PRAGMA table_info(items);")?;
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        cols.iter().any(|c| c == "file_path")
    };

    tx.execute_batch(
        "CREATE TABLE items_v2 (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            video_id      TEXT NOT NULL,
            url           TEXT NOT NULL,
            title         TEXT NOT NULL,
            playlist      TEXT,
            outputs       TEXT NOT NULL,
            quality       INTEGER NOT NULL,
            lang          TEXT,
            keep_sponsors INTEGER NOT NULL DEFAULT 0,
            use_cookies   INTEGER NOT NULL DEFAULT 0,
            status        TEXT NOT NULL CHECK (status IN ('queued', 'downloading', 'done', 'failed')),
            attempts      INTEGER NOT NULL DEFAULT 0,
            error         TEXT,
            added_at      TEXT NOT NULL,
            finished_at   TEXT,
            UNIQUE (video_id, outputs, quality)
        );",
    )
    .context("failed to create items_v2")?;

    let mut migrated_files: Vec<(i64, String, String)> = Vec::new();
    if has_file_path {
        let mut stmt = tx.prepare(
            "SELECT id, video_id, url, title, playlist, quality, status, attempts,
                    error, file_path, added_at, finished_at
             FROM items ORDER BY id ASC;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, Option<String>>(11)?,
            ))
        })?;

        for row in rows {
            let (
                id,
                video_id,
                url,
                title,
                playlist,
                old_quality,
                status,
                attempts,
                error,
                file_path,
                added_at,
                finished_at,
            ) = row?;

            let (outputs, quality_num, kind) = if old_quality.trim().eq_ignore_ascii_case("audio") {
                ("audio", 0i64, "audio")
            } else {
                let q = old_quality.trim().parse::<i64>().unwrap_or(720);
                ("video", q, "video")
            };

            tx.execute(
                "INSERT INTO items_v2
                    (id, video_id, url, title, playlist, outputs, quality, lang,
                     keep_sponsors, use_cookies, status, attempts, error, added_at, finished_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, 0, 0, ?8, ?9, ?10, ?11, ?12);",
                params![
                    id,
                    video_id,
                    url,
                    title,
                    playlist,
                    outputs,
                    quality_num,
                    status,
                    attempts,
                    error,
                    added_at,
                    finished_at
                ],
            )?;

            if let Some(fp) = file_path {
                if !fp.trim().is_empty() {
                    migrated_files.push((id, kind.to_string(), fp));
                }
            }
        }
    }

    tx.execute_batch(
        "DROP TABLE items;
         ALTER TABLE items_v2 RENAME TO items;
         CREATE TABLE IF NOT EXISTS files (
             id      INTEGER PRIMARY KEY AUTOINCREMENT,
             item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
             kind    TEXT NOT NULL,
             path    TEXT NOT NULL
         );",
    )
    .context("failed to swap items table and create files table")?;

    for (item_id, kind, path) in migrated_files {
        tx.execute(
            "INSERT INTO files (item_id, kind, path) VALUES (?1, ?2, ?3);",
            params![item_id, kind, path],
        )?;
    }

    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))
        .context("failed to update PRAGMA user_version")?;
    tx.commit()
        .context("failed to commit v1->v2 migration transaction")?;
    Ok(())
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: row.get(0)?,
        video_id: row.get(1)?,
        url: row.get(2)?,
        title: row.get(3)?,
        playlist: row.get(4)?,
        outputs: row.get(5)?,
        quality: row.get(6)?,
        lang: row.get(7)?,
        keep_sponsors: row.get::<_, i64>(8)? != 0,
        use_cookies: row.get::<_, i64>(9)? != 0,
        status: row.get(10)?,
        attempts: row.get(11)?,
        error: row.get(12)?,
        added_at: row.get(13)?,
        finished_at: row.get(14)?,
    })
}

pub fn insert_item(conn: &Connection, item: &NewItem<'_>) -> Result<InsertResult> {
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, status FROM items WHERE video_id = ?1 AND outputs = ?2 AND quality = ?3;",
            params![item.video_id, item.outputs, item.quality],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .context("failed to check for existing item")?;

    if let Some((id, status)) = existing {
        return Ok(InsertResult::Duplicate { id, status });
    }

    let added_at = now_utc_iso();
    conn.execute(
        "INSERT INTO items
            (video_id, url, title, playlist, outputs, quality, lang,
             keep_sponsors, use_cookies, status, attempts, added_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'queued', 0, ?10);",
        params![
            item.video_id,
            item.url,
            item.title,
            item.playlist,
            item.outputs,
            item.quality,
            item.lang,
            i64::from(item.keep_sponsors),
            i64::from(item.use_cookies),
            added_at
        ],
    )
    .context("failed to insert queue item")?;

    Ok(InsertResult::Added(conn.last_insert_rowid()))
}

pub fn get_item(conn: &Connection, id: i64) -> Result<Option<Item>> {
    conn.query_row(
        "SELECT id, video_id, url, title, playlist, outputs, quality, lang,
                keep_sponsors, use_cookies, status, attempts, error, added_at, finished_at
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
            "SELECT id, video_id, url, title, playlist, outputs, quality, lang,
                    keep_sponsors, use_cookies, status, attempts, error, added_at, finished_at
             FROM items WHERE status = ?1 ORDER BY id ASC;",
        )?;
        let rows = stmt.query_map(params![status], row_to_item)?;
        for row in rows {
            items.push(row?);
        }
    } else {
        let mut stmt = conn.prepare(
            "SELECT id, video_id, url, title, playlist, outputs, quality, lang,
                    keep_sponsors, use_cookies, status, attempts, error, added_at, finished_at
             FROM items ORDER BY id ASC;",
        )?;
        let rows = stmt.query_map([], row_to_item)?;
        for row in rows {
            items.push(row?);
        }
    }
    Ok(items)
}

pub fn list_files_for_item(conn: &Connection, item_id: i64) -> Result<Vec<ItemFile>> {
    let mut stmt =
        conn.prepare("SELECT kind, path FROM files WHERE item_id = ?1 ORDER BY id ASC;")?;
    let rows = stmt.query_map(params![item_id], |r| {
        Ok(ItemFile {
            kind: r.get(0)?,
            path: r.get(1)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn replace_item_files(conn: &Connection, item_id: i64, files: &[ItemFile]) -> Result<()> {
    conn.execute("DELETE FROM files WHERE item_id = ?1;", params![item_id])
        .context("failed to clear previous item files")?;
    for f in files {
        conn.execute(
            "INSERT INTO files (item_id, kind, path) VALUES (?1, ?2, ?3);",
            params![item_id, f.kind, f.path],
        )
        .context("failed to record output file")?;
    }
    Ok(())
}

pub fn next_queued_item(conn: &Connection) -> Result<Option<Item>> {
    conn.query_row(
        "SELECT id, video_id, url, title, playlist, outputs, quality, lang,
                keep_sponsors, use_cookies, status, attempts, error, added_at, finished_at
         FROM items WHERE status = 'queued' ORDER BY id ASC LIMIT 1;",
        [],
        row_to_item,
    )
    .optional()
    .context("failed to query next queued item")
}

pub fn count_queued(conn: &Connection) -> Result<usize> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM items WHERE status = 'queued';",
            [],
            |r| r.get(0),
        )
        .context("failed to count queued items")?;
    Ok(count.max(0) as usize)
}

/// Counts distinct `video_id`s marked `done` on `target_date` in the local timezone.
pub fn count_done_today(conn: &Connection) -> Result<usize> {
    let today = Local::now().date_naive();
    count_done_on_local_date(conn, today)
}

pub fn count_done_on_local_date(conn: &Connection, target_date: NaiveDate) -> Result<usize> {
    let mut stmt =
        conn.prepare("SELECT video_id, finished_at FROM items WHERE status = 'done';")?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;

    let mut distinct_videos: HashSet<String> = HashSet::new();
    for row in rows {
        let (video_id, finished_opt) = row?;
        let Some(finished_str) = finished_opt else {
            continue;
        };
        if let Ok(dt) = DateTime::parse_from_rfc3339(&finished_str) {
            if dt.with_timezone(&Local).date_naive() == target_date {
                distinct_videos.insert(video_id);
            }
        }
    }
    Ok(distinct_videos.len())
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

pub fn mark_done(conn: &Connection, id: i64, files: &[ItemFile]) -> Result<()> {
    let finished_at = now_utc_iso();
    replace_item_files(conn, id, files)?;
    conn.execute(
        "UPDATE items SET status = 'done', error = NULL, finished_at = ?2 WHERE id = ?1;",
        params![id, finished_at],
    )
    .context("failed to mark item as done")?;
    Ok(())
}

pub fn mark_failed(conn: &Connection, id: i64, error: &str) -> Result<()> {
    let finished_at = now_utc_iso();
    conn.execute(
        "UPDATE items SET status = 'failed', error = ?2, finished_at = ?3 WHERE id = ?1;",
        params![id, error, finished_at],
    )
    .context("failed to mark item as failed")?;
    Ok(())
}

pub fn retry_item(conn: &Connection, id: i64, set_cookies: bool) -> Result<bool> {
    let changed = if set_cookies {
        conn.execute(
            "UPDATE items
             SET status = 'queued', attempts = 0, error = NULL, finished_at = NULL, use_cookies = 1
             WHERE id = ?1 AND status IN ('failed', 'downloading');",
            params![id],
        )
    } else {
        conn.execute(
            "UPDATE items
             SET status = 'queued', attempts = 0, error = NULL, finished_at = NULL
             WHERE id = ?1 AND status IN ('failed', 'downloading');",
            params![id],
        )
    }
    .context("failed to retry item")?;
    Ok(changed > 0)
}

pub fn retry_all_failed(conn: &Connection, set_cookies: bool) -> Result<usize> {
    let changed = if set_cookies {
        conn.execute(
            "UPDATE items
             SET status = 'queued', attempts = 0, error = NULL, finished_at = NULL, use_cookies = 1
             WHERE status = 'failed';",
            [],
        )
    } else {
        conn.execute(
            "UPDATE items
             SET status = 'queued', attempts = 0, error = NULL, finished_at = NULL
             WHERE status = 'failed';",
            [],
        )
    }
    .context("failed to retry failed items")?;
    Ok(changed)
}

pub fn remove_item(conn: &Connection, id: i64) -> Result<Option<(Item, Vec<ItemFile>)>> {
    let item = get_item(conn, id)?;
    if let Some(it) = item {
        let files = list_files_for_item(conn, id)?;
        conn.execute("DELETE FROM items WHERE id = ?1;", params![id])
            .context("failed to remove item from database")?;
        Ok(Some((it, files)))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn init_db_uses_delete_journal_mode_and_sets_user_version_2() {
        let dir = std::env::temp_dir().join(format!("ytrs_db_v2_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("ytrs.db");

        let conn = init_db(&db_path).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "delete");

        let ver: i64 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, SCHEMA_VERSION);

        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_v1_items_and_file_paths_in_one_transaction() {
        let mut conn = Connection::open_in_memory().unwrap();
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
            );
            INSERT INTO items VALUES
                (1, 'v1', 'https://youtu.be/v1', 'Vid 720', NULL, '720', 'done', 1, NULL,
                 'downloads/Vid 720 [v1].mp4', '2026-12-30T10:00:00Z', '2026-12-30T10:01:00Z'),
                (2, 'v2', 'https://youtu.be/v2', 'Aud', 'MyList', 'audio', 'done', 1, NULL,
                 'downloads/MyList/Aud [v2].m4a', '2026-12-30T10:02:00Z', '2026-12-30T10:03:00Z'),
                (3, 'v3', 'https://youtu.be/v3', 'Queued 1080', NULL, '1080', 'queued', 0, NULL,
                 NULL, '2026-12-30T10:04:00Z', NULL);",
        )
        .unwrap();

        ensure_schema(&mut conn).unwrap();

        let ver: i64 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 2);

        let i1 = get_item(&conn, 1).unwrap().unwrap();
        assert_eq!(i1.outputs, "video");
        assert_eq!(i1.quality, 720);
        let f1 = list_files_for_item(&conn, 1).unwrap();
        assert_eq!(f1[0].kind, "video");
        assert_eq!(f1[0].path, "downloads/Vid 720 [v1].mp4");

        let i2 = get_item(&conn, 2).unwrap().unwrap();
        assert_eq!(i2.outputs, "audio");
        assert_eq!(i2.quality, 0);
        assert_eq!(i2.playlist.as_deref(), Some("MyList"));
        let f2 = list_files_for_item(&conn, 2).unwrap();
        assert_eq!(f2[0].kind, "audio");
        assert_eq!(f2[0].path, "downloads/MyList/Aud [v2].m4a");

        let i3 = get_item(&conn, 3).unwrap().unwrap();
        assert_eq!(i3.outputs, "video");
        assert_eq!(i3.quality, 1080);
        assert!(list_files_for_item(&conn, 3).unwrap().is_empty());

        // Re-running ensure_schema is a no-op.
        ensure_schema(&mut conn).unwrap();
    }

    #[test]
    fn quota_counts_distinct_videos_finished_on_local_date() {
        let mut conn = Connection::open_in_memory().unwrap();
        ensure_schema(&mut conn).unwrap();

        let now = Local::now();
        let today = now.date_naive();
        let today_iso = now.to_utc().to_rfc3339();
        let yesterday_iso = (now - chrono::Duration::days(2)).to_utc().to_rfc3339();

        conn.execute(
            "INSERT INTO items (video_id, url, title, outputs, quality, status, added_at, finished_at)
             VALUES ('a', 'u', 'A', 'video', 720, 'done', ?1, ?1),
                    ('a', 'u', 'A', 'audio', 0, 'done', ?1, ?1),
                    ('b', 'u', 'B', 'video', 720, 'done', ?1, ?1),
                    ('c', 'u', 'C', 'video', 720, 'done', ?2, ?2),
                    ('d', 'u', 'D', 'video', 720, 'failed', ?1, ?1);",
            params![today_iso, yesterday_iso],
        )
        .unwrap();

        // 'a' (two outputs) + 'b' = 2 distinct videos today. 'c' was 2 days ago, 'd' failed.
        assert_eq!(count_done_on_local_date(&conn, today).unwrap(), 2);
    }

    #[test]
    fn unix_timestamp_formats_iso_utc() {
        assert_eq!(unix_secs_to_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(unix_secs_to_iso(1_700_000_000), "2023-11-14T22:13:20Z");
    }
}
