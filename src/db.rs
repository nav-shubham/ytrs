use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::Path;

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
}
