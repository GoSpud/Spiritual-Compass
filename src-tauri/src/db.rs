use std::sync::{Mutex, MutexGuard};
use rusqlite::{Connection, Result};

/// Shared database connection guarded by a mutex so Tauri commands can be
/// called from multiple threads safely.
pub struct Db(pub Mutex<Connection>);

impl Db {
    /// Open (or create) the database at `path` and ensure all tables exist.
    pub fn new(path: &str) -> Result<Self> {
        let conn = Connection::open(path)?;
        // SQLite only enforces REFERENCES ... ON DELETE CASCADE when this is on,
        // and the setting is per connection.
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // WAL mode. There is only one connection here, so this is not about
        // letting readers overlap with a writer — that is already serialised by
        // the mutex below. It is about making commits cheap: first-launch
        // indexing commits once per book so it can hand the lock back between
        // books, and 157 fsyncing commits turned that phase into 61 seconds.
        // Under WAL the same work takes 19.8s. The setting is persistent (it
        // lives in the database file), so existing installs convert on first
        // open, and SQLite adds -wal and -shm files beside the database.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // A second app instance waits for the first (e.g. during first-launch
        // seeding) instead of failing immediately with SQLITE_BUSY.
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        Self::migrate(&conn)?;
        Ok(Self(Mutex::new(conn)))
    }

    /// Lock the connection for a read/write operation.
    ///
    /// A panic in one command must not take down every later command, so a
    /// poisoned lock is recovered: SQLite keeps the connection consistent and
    /// any open transaction rolls back when its guard drops.
    pub fn lock(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn migrate(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS books (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                author TEXT NOT NULL DEFAULT '',
                category TEXT NOT NULL CHECK (category IN ('EGW Library','Devotionals','Biographies','Bibles')),
                file_path TEXT NOT NULL,
                cover_path TEXT,
                added_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE IF NOT EXISTS reading_progress (
                book_id INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
                chapter_index INTEGER NOT NULL DEFAULT 0,
                scroll_offset REAL NOT NULL DEFAULT 0.0,
                percent REAL NOT NULL DEFAULT 0.0,
                updated_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE IF NOT EXISTS bookmarks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                chapter_index INTEGER NOT NULL,
                scroll_offset REAL NOT NULL DEFAULT 0.0,
                created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE IF NOT EXISTS highlights (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                chapter_index INTEGER NOT NULL,
                scroll_offset REAL NOT NULL DEFAULT 0.0,
                text TEXT NOT NULL DEFAULT '',
                verse_number INTEGER,
                color TEXT NOT NULL DEFAULT 'yellow',
                -- Which repeat of this text on the page the reader selected
                -- (0 = first), so a repeated sentence is only marked where it
                -- was actually highlighted. NULL for highlights saved earlier.
                ordinal INTEGER,
                created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE IF NOT EXISTS notes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                chapter_index INTEGER NOT NULL,
                scroll_offset REAL NOT NULL DEFAULT 0.0,
                text TEXT NOT NULL,
                verse_number INTEGER,
                created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE IF NOT EXISTS book_chapters (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                chapter_index INTEGER NOT NULL,
                text TEXT NOT NULL DEFAULT ''
            );

            CREATE INDEX IF NOT EXISTS idx_book_chapters_book ON book_chapters(book_id);

            CREATE INDEX IF NOT EXISTS idx_highlights_book ON highlights(book_id);

            CREATE INDEX IF NOT EXISTS idx_notes_book ON notes(book_id);

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            -- Earlier builds could leave a row with no file when an import's
            -- copy step failed. Such a book can never be opened.
            DELETE FROM books WHERE file_path = '';

            -- Earlier builds ran without foreign_keys, so deleting a book left
            -- its child rows behind. Remove those orphans.
            DELETE FROM reading_progress WHERE book_id NOT IN (SELECT id FROM books);
            DELETE FROM bookmarks WHERE book_id NOT IN (SELECT id FROM books);
            DELETE FROM highlights WHERE book_id NOT IN (SELECT id FROM books);
            DELETE FROM notes WHERE book_id NOT IN (SELECT id FROM books);
            DELETE FROM book_chapters WHERE book_id NOT IN (SELECT id FROM books);",
        )?;
        Self::create_search_index(conn)?;
        Self::add_missing_columns(conn)?;
        Ok(())
    }

    /// Highlights gained a colour (the marker palette) and a repeat index (which
    /// copy of a repeated passage was marked). `CREATE TABLE IF NOT EXISTS` never
    /// changes an existing table, so an older library is altered in place: old
    /// highlights default to yellow and mark their first occurrence.
    fn add_missing_columns(conn: &Connection) -> Result<()> {
        let has_column = |table: &str, column: &str| -> bool {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
                (table, column),
                |r| r.get(0),
            )
            .unwrap_or(false)
        };
        if !has_column("highlights", "color") {
            conn.execute_batch(
                "ALTER TABLE highlights ADD COLUMN color TEXT NOT NULL DEFAULT 'yellow';",
            )?;
        }
        if !has_column("highlights", "ordinal") {
            conn.execute_batch("ALTER TABLE highlights ADD COLUMN ordinal INTEGER;")?;
        }
        Ok(())
    }

    /// The full-text index over `book_chapters.text`, plus triggers that keep it
    /// in step with the chapter table so imports and deletes stay searchable.
    fn create_search_index(conn: &Connection) -> Result<()> {
        let ddl = "
            CREATE VIRTUAL TABLE IF NOT EXISTS book_chapters_fts USING fts5(
                text,
                content='book_chapters',
                content_rowid='id',
                tokenize='porter unicode61 remove_diacritics 2'
            );

            CREATE TRIGGER IF NOT EXISTS book_chapters_fts_ai AFTER INSERT ON book_chapters BEGIN
                INSERT INTO book_chapters_fts(rowid, text) VALUES (new.id, new.text);
            END;

            CREATE TRIGGER IF NOT EXISTS book_chapters_fts_ad AFTER DELETE ON book_chapters BEGIN
                INSERT INTO book_chapters_fts(book_chapters_fts, rowid, text) VALUES('delete', old.id, old.text);
            END;

            CREATE TRIGGER IF NOT EXISTS book_chapters_fts_au AFTER UPDATE ON book_chapters BEGIN
                INSERT INTO book_chapters_fts(book_chapters_fts, rowid, text) VALUES('delete', old.id, old.text);
                INSERT INTO book_chapters_fts(rowid, text) VALUES (new.id, new.text);
            END;";
        if let Err(e) = conn.execute_batch(ddl) {
            // Search still works (plain scan), so a missing index is not fatal.
            eprintln!("full-text search index unavailable, falling back to slow search: {}", e);
        }
        Ok(())
    }
}
