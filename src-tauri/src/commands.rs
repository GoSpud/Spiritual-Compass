//! Tauri commands: books, import, reader, progress, bookmarks, settings.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use rusqlite::{OptionalExtension, TransactionBehavior};
use serde::Serialize;

use tauri::State;

use crate::bible;
use crate::db::Db;
use crate::epub_parser;

/// Shared app state managed by Tauri.
pub struct AppState {
    pub db: Db,
    /// App data directory (books/, covers/ live under it).
    pub data_dir: PathBuf,
    /// Normalized Bible models, cached per book id so page turns never re-parse.
    pub bibles: Mutex<HashMap<i64, Arc<Vec<bible::Book>>>>,
    /// Spine chapter lists, cached per book id so page turns never re-parse the EPUB.
    pub chapters: Mutex<HashMap<i64, Arc<Vec<epub_parser::Chapter>>>>,
    /// One slot per Bible currently being parsed, so concurrent callers wait for a
    /// parse that is already under way instead of each starting their own.
    pub bible_parsing: Mutex<HashMap<i64, Arc<Mutex<()>>>>,
    /// True until the background first-launch seeding check has finished.
    pub seeding: std::sync::atomic::AtomicBool,
    /// True once the search index has been checked to cover every book, so the
    /// check does not repeat on every keystroke.
    pub search_index_ready: std::sync::atomic::AtomicBool,
}

impl AppState {
    pub fn new(db: Db, data_dir: PathBuf) -> Self {
        Self {
            db,
            data_dir,
            bibles: Mutex::default(),
            chapters: Mutex::default(),
            bible_parsing: Mutex::default(),
            seeding: std::sync::atomic::AtomicBool::new(true),
            search_index_ready: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Drop cached parse results for a book whose file or category changed.
    fn forget_book(&self, book_id: i64) {
        relock(&self.bibles).remove(&book_id);
        relock(&self.chapters).remove(&book_id);
    }
}

/// Lock a cache mutex, recovering it if a previous holder panicked
/// (the caches hold plain data, so a poisoned one is still usable).
fn relock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

const CATEGORIES: [&str; 4] = ["EGW Library", "Devotionals", "Biographies", "Bibles"];

/// Marker colours a highlight may use. Whitelisted because the value ends up in
/// a CSS declaration in the webview — an arbitrary string from the DB could
/// otherwise smuggle styling into the page. Must match `HL_COLORS` in src/types.ts.
const HL_COLORS: [&str; 6] = ["yellow", "green", "blue", "pink", "orange", "purple"];

/// A colour name we will actually render; anything else becomes the default.
fn safe_color(c: Option<String>) -> String {
    match c {
        Some(c) if HL_COLORS.contains(&c.as_str()) => c,
        _ => "yellow".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct BookRow {
    pub id: i64,
    pub title: String,
    pub author: String,
    pub category: String,
    pub file_path: String,
    pub cover_path: Option<String>,
    pub added_at: String,
}

#[derive(Serialize)]
pub struct BookWithProgress {
    #[serde(flatten)]
    pub book: BookRow,
    /// 0..100 or null when the book has never been opened.
    pub percent: Option<f64>,
}

#[derive(Serialize)]
pub struct ChapterInfo {
    pub index: usize,
    pub title: String,
    pub href: String,
}

/// One book of a normalized Bible, for the Book/Chapter/Verse navigator.
#[derive(Serialize)]
pub struct TocBook {
    pub no: u32,
    pub name: String,
    pub chapters: Vec<TocChapter>,
}

#[derive(Serialize)]
pub struct TocChapter {
    /// Flat reader index (books concatenated in order) — what the reader navigates by.
    pub index: usize,
    #[serde(rename = "chapter_no")]
    pub chapter_no: u32,
    #[serde(rename = "verse_count")]
    pub verse_count: usize,
}

/// One verse entry for the Bible chapter navigator sidebar.
#[derive(Serialize)]
pub struct TocVerse {
    pub number: u32,
    pub text: String,
}

#[derive(Serialize)]
pub struct ProgressRow {
    pub book_id: i64,
    pub chapter_index: i32,
    pub scroll_offset: f64,
    pub percent: f64,
    pub updated_at: String,
}

#[derive(Serialize)]
pub struct BookmarkRow {
    pub id: i64,
    pub book_id: i64,
    pub chapter_index: i32,
    pub scroll_offset: f64,
    pub created_at: String,
}

#[derive(Serialize)]
pub struct HighlightRow {
    pub id: i64,
    pub book_id: i64,
    pub chapter_index: i32,
    pub scroll_offset: f64,
    pub text: String,
    pub verse_number: Option<i32>,
    /// One of `HL_COLORS`; drives the marker colour in the reader.
    pub color: String,
    /// Which repeat of this text on the page was selected (0 = first). `None`
    /// for highlights saved before this existed, which mark every repeat.
    pub ordinal: Option<i64>,
    pub created_at: String,
}

#[derive(Serialize)]
pub struct NoteRow {
    pub id: i64,
    pub book_id: i64,
    pub chapter_index: i32,
    pub scroll_offset: f64,
    pub text: String,
    pub verse_number: Option<i32>,
    pub created_at: String,
}

#[derive(Serialize)]
pub struct ImportResult {
    pub id: i64,
    pub title: String,
    pub author: String,
    pub category: String,
}

#[derive(Serialize)]
pub struct ImportFailure {
    pub path: String,
    pub error: String,
}

#[derive(Serialize)]
pub struct ImportReport {
    pub imported: Vec<ImportResult>,
    pub failed: Vec<ImportFailure>,
}

/// One deterministic verse to feature on the library's daily card.
#[derive(Serialize)]
pub struct DailyVerse {
    pub book_id: i64,
    pub book_title: String,
    pub book_name: String,
    pub chapter_index: usize,
    pub chapter_no: u32,
    pub verse_number: u32,
    pub text: String,
}

/// Convert a rusqlite error into our command error type (a plain `String`).
fn db_err(e: rusqlite::Error) -> String {
    e.to_string()
}

/// Case-insensitive natural comparison of titles: runs of digits compare as numbers,
/// so "Volume 2" sorts before "Volume 10" while plain text stays alphabetical.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let mut na: u128 = 0;
            while i < a.len() && a[i].is_ascii_digit() {
                na = na.saturating_mul(10).saturating_add(a[i].to_digit(10).unwrap() as u128);
                i += 1;
            }
            let mut nb: u128 = 0;
            while j < b.len() && b[j].is_ascii_digit() {
                nb = nb.saturating_mul(10).saturating_add(b[j].to_digit(10).unwrap() as u128);
                j += 1;
            }
            match na.cmp(&nb) {
                Ordering::Equal => {}
                other => return other,
            }
        } else if a[i] != b[j] {
            return a[i].cmp(&b[j]);
        } else {
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

// ---------------------------------------------------------------------------
// Books
// ---------------------------------------------------------------------------

/// Whether first-launch seeding is still running. Deliberately synchronous: it
/// runs on the main thread, so it answers at once even while other (async)
/// commands are parked on worker threads waiting for the DB lock seeding holds.
#[tauri::command]
pub fn library_seeding(state: State<'_, AppState>) -> Result<bool, String> {
    Ok(state.seeding.load(std::sync::atomic::Ordering::SeqCst))
}

/// Whether the full-text index already covers every book. False only while the
/// background indexing of phase 2 runs, so the UI can say search is warming up
/// instead of returning an empty result set that looks like "nothing found".
#[tauri::command]
pub fn search_ready(state: State<'_, AppState>) -> Result<bool, String> {
    Ok(state.search_index_ready.load(std::sync::atomic::Ordering::SeqCst))
}

fn fetch_books(conn: &rusqlite::Connection) -> Result<Vec<BookWithProgress>, String> {
    let mut stmt = conn.prepare(
        "SELECT b.id, b.title, b.author, b.category, b.file_path, b.cover_path, b.added_at,
                COALESCE(p.percent, NULL) AS percent
         FROM books b LEFT JOIN reading_progress p ON p.book_id = b.id
         ORDER BY b.added_at DESC",
    ).map_err(db_err)?;
    let rows = stmt.query_map((), |row| {
        Ok(BookWithProgress {
            book: BookRow {
                id: row.get(0)?,
                title: row.get(1)?,
                author: row.get(2)?,
                category: row.get(3)?,
                file_path: row.get(4)?,
                cover_path: row.get(5)?,
                added_at: row.get(6)?,
            },
            percent: row.get(7)?,
        })
    }).map_err(db_err)?;
    let mut out = Vec::new();
    for r in rows { out.push(r.map_err(db_err)?); }
    Ok(out)
}

#[tauri::command]
/// Every book with its reading progress. Filtering and search are done in the
/// UI over this one list, so the shelf never re-queries while you type.
pub async fn list_books(state: State<'_, AppState>) -> Result<Vec<BookWithProgress>, String> {
    let conn = state.db.lock();
    let mut all = fetch_books(&conn)?;
    // Alphabetical with natural number ordering (Volume 2 before Volume 10).
    all.sort_by(|x, y| natural_cmp(&x.book.title, &y.book.title));
    Ok(all)
}

#[tauri::command]
pub async fn delete_book(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    // Remove the stored .epub and cover files, then the row (cascades progress/bookmarks).
    let conn = state.db.lock();
    if let Ok((file_path, cover_path)) = conn.query_row(
        "SELECT file_path, cover_path FROM books WHERE id = ?",
        [id],
        |r| {
            let fp: String = r.get(0)?;
            let cp: Option<String> = r.get(1)?;
            Ok((fp, cp))
        },
    ) {
        // Only delete files that really live inside the app data dir. Compare
        // canonical paths so ".." segments or links cannot escape it.
        let data_dir = std::fs::canonicalize(&state.data_dir).ok();
        let in_data_dir = |p: &str| -> bool {
            match (&data_dir, std::fs::canonicalize(p)) {
                (Some(dir), Ok(file)) => file.starts_with(dir),
                _ => false,
            }
        };
        if in_data_dir(&file_path) {
            let _ = std::fs::remove_file(&file_path);
        }
        if let Some(c) = cover_path {
            if in_data_dir(&c) {
                let _ = std::fs::remove_file(&c);
            }
        }
    }
    conn.execute("DELETE FROM books WHERE id = ?", [id]).map_err(db_err)?;
    drop(conn);
    state.forget_book(id);
    Ok(())
}

#[tauri::command]
pub async fn update_book_category(state: State<'_, AppState>, id: i64, category: String) -> Result<(), String> {
    if !CATEGORIES.contains(&category.as_str()) {
        return Err(format!("unknown category '{}'", category));
    }
    let conn = state.db.lock();
    conn.execute("UPDATE books SET category = ? WHERE id = ?", (category, id)).map_err(db_err)?;
    // Bibles and other books number their chapters differently, so the search
    // index built under the old category would open the wrong chapter. Drop it;
    // search re-indexes the book lazily under its new category.
    conn.execute("DELETE FROM book_chapters WHERE book_id = ?", [id]).map_err(db_err)?;
    drop(conn);
    // The rows we just deleted must come back, so let the next search re-check
    // the library (it indexes any book with no chapter rows). Without this the
    // flag stays set from startup and the book is unsearchable until restart.
    state.search_index_ready.store(false, std::sync::atomic::Ordering::SeqCst);
    state.forget_book(id);
    Ok(())
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

/// Import a single EPUB from `src_path` into the library. Shared by the user-facing
/// `import_epubs` command and first-launch seeding so both stay byte-for-byte identical.
/// When `index` is true the book's chapter text is also stored for full-text search;
/// seeding passes false to keep first launch fast (search indexes lazily on first use).
///
/// All-or-nothing: the database work runs inside a savepoint, so a failed copy
/// or cover write leaves no half-imported row, and any files already written
/// are removed. Works both on its own and inside a caller's transaction.
pub fn import_book(conn: &rusqlite::Connection, data_dir: &Path, src_path: &str, category: &str, index: bool) -> Result<ImportResult, String> {
    let cat = category;
    // Parse metadata + cover from the source file (before copying it in). Chapter
    // titles are only consumed by the indexing branch below, so a plain import
    // skips reading every chapter file just to name chapters nobody will see.
    let parsed = if index {
        epub_parser::parse_epub(src_path)?
    } else {
        epub_parser::parse_epub_meta(src_path)?
    };
    // Bibles often ship with no OPF title — name them after the original file
    // (e.g. "King James Version.epub" -> "King James Version").
    let fname = src_path.rsplit(['/', '\\']).next().unwrap_or("Unknown Title");
    let stem = if let Some(s) = fname.strip_suffix(".epub") { s }
                else if let Some(s) = fname.strip_suffix(".epub.zip") { s }
                else { fname };
    let title = if !parsed.title.is_empty() {
        parsed.title
    } else if cat == "Bibles" {
        stem.to_string()
    } else {
        "Unknown Title".into()
    };
    let author = parsed.author;

    conn.execute_batch("SAVEPOINT import_book").map_err(db_err)?;
    let mut written: Vec<PathBuf> = Vec::new();
    let result = (|| -> Result<i64, String> {
        // Insert the book row first so we get a unique id to name files by.
        // file_path is filled in right after the copy below.
        conn.execute(
            "INSERT INTO books (title, author, category, file_path) VALUES (?, ?, ?, ?)",
            (title.as_str(), author.as_str(), cat, ""),
        ).map_err(db_err)?;
        let id = conn.last_insert_rowid();

        // Copy into the app data dir so the library is self-contained. Name the file
        // after the book's own row id (like covers) so re-importing can never
        // overwrite an existing book's file — each import gets a fresh, unique id.
        let books_dir = data_dir.join("books");
        std::fs::create_dir_all(&books_dir).map_err(|e| e.to_string())?;
        let dest = books_dir.join(format!("book_{}.epub", id));
        written.push(dest.clone()); // before the copy, so a partial file is cleaned up too
        std::fs::copy(src_path, &dest).map_err(|e| format!("could not copy {}: {}", src_path, e))?;
        conn.execute("UPDATE books SET file_path = ? WHERE id = ?", (dest.to_string_lossy().to_string(), id)).map_err(db_err)?;

        // Save the cover named after the book id.
        if let Some(bytes) = &parsed.cover_bytes {
            let covers_dir = data_dir.join("covers");
            std::fs::create_dir_all(&covers_dir).map_err(|e| e.to_string())?;
            let ext = parsed.cover_ext.clone().unwrap_or_else(|| "jpg".into());
            let cover_file = covers_dir.join(format!("{}.{}", id, ext));
            written.push(cover_file.clone());
            std::fs::write(&cover_file, bytes).map_err(|e| e.to_string())?;
            conn.execute("UPDATE books SET cover_path = ? WHERE id = ?", (cover_file.to_string_lossy().to_string(), id)).map_err(db_err)?;
        }

        // Index each chapter's plain text so the library can full-text search inside books.
        if index {
            // Reuse the spine we just parsed instead of opening the EPUB again.
            index_book_for_search(conn, &dest, cat, id, Some(&parsed.chapters));
        }
        Ok(id)
    })();

    // When this savepoint is the outermost one, RELEASE is the commit and can fail
    // (e.g. SQLITE_BUSY); treat that like any other failure and roll back.
    let result = result.and_then(|id| conn.execute_batch("RELEASE import_book").map(|_| id).map_err(db_err));
    match result {
        Ok(id) => Ok(ImportResult { id, title, author, category: cat.to_string() }),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO import_book; RELEASE import_book");
            for f in &written { let _ = std::fs::remove_file(f); }
            Err(e)
        }
    }
}

#[tauri::command]
pub async fn import_epubs(state: State<'_, AppState>, paths: Vec<String>, category: Option<String>) -> Result<ImportReport, String> {
    let cat = category.unwrap_or_else(|| "EGW Library".to_string());
    if !CATEGORIES.contains(&cat.as_str()) {
        return Err(format!("unknown category '{}'", cat));
    }
    let mut report = ImportReport { imported: Vec::new(), failed: Vec::new() };
    for path in &paths {
        let lower = path.to_lowercase();
        if !lower.ends_with(".epub") && !lower.ends_with(".epub.zip") {
            report.failed.push(ImportFailure { path: path.clone(), error: "not an .epub file".into() });
            continue;
        }
        // Lock per book so other commands (e.g. the library list) can run between books.
        let conn = state.db.lock();
        match import_book(&conn, &state.data_dir, path, &cat, true) {
            Ok(r) => report.imported.push(r),
            Err(e) => {
                eprintln!("import failed for {}: {}", path, e);
                report.failed.push(ImportFailure { path: path.clone(), error: e });
            }
        }
    }
    Ok(report)
}

const SEEDED_KEY: &str = "library_seeded";

/// On first launch seed the app with the full embedded library so a fresh copy of
/// the exe already contains every book. Reuses `import_book`, indexing each book
/// as it lands so the EPUBs are opened once, not once per pass; returns the
/// number of books seeded.
///
/// The whole seed is one IMMEDIATE transaction that also records a "seeded" flag:
/// if the app is closed part-way, nothing is committed and the next launch starts
/// over, and a second instance launched at the same time waits for the first to
/// finish and then sees the flag instead of seeding a duplicate library.
pub fn seed_library_if_empty(db: &Db, data_dir: &Path) -> Result<usize, String> {
    let mut conn = db.lock();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
    let mark_seeded = |tx: &rusqlite::Transaction| {
        tx.execute("INSERT OR REPLACE INTO settings (key, value) VALUES (?, '1')", [SEEDED_KEY]).map(|_| ())
    };
    let seeded_flag: Option<String> = tx
        .query_row("SELECT value FROM settings WHERE key = ?", [SEEDED_KEY], |r| r.get(0))
        .optional()
        .map_err(db_err)?;
    if seeded_flag.is_some() {
        return Ok(0);
    }
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM books", [], |r| r.get(0)).map_err(db_err)?;
    if count > 0 {
        // A library from a build that predates the flag: it was seeded then.
        mark_seeded(&tx).map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        return Ok(0);
    }

    // Seeding writes ~100 MB of EPUB text and chapter rows in a single
    // transaction. SQLite's crash-safe defaults fsync per commit and journal
    // every page, which is most of first-launch time; relax them for the seed
    // only (a part-way failure rolls back the transaction anyway) and restore
    // them once it commits.
    let _ = tx.execute_batch("PRAGMA synchronous=OFF; PRAGMA cache_size=-20000;");

    let tmp = std::env::temp_dir().join(format!("sc_seed_{}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;

    // Any failure aborts the whole seed: the transaction rolls back (nothing is
    // marked seeded, so the next launch retries) and the files copied so far are
    // removed. The embedded books are fixed and all parse (see the
    // `all_embedded_books_parse` test), so a failure here is environmental.
    let mut imported: Vec<i64> = Vec::new();
    let outcome = (|| -> Result<(), String> {
        for (i, (bytes, category)) in crate::embedded_library::books().into_iter().enumerate() {
            // Materialize the embedded bytes to a temp file so import_book can parse + copy.
            let tmp_path = tmp.join(format!("book_{}.epub", i));
            std::fs::write(&tmp_path, bytes).map_err(|e| e.to_string())?;
            // Copy the book without indexing it. Extracting and storing every
            // chapter's text is the bulk of the first-launch wait, and nothing in
            // this phase needs it: the library reads the `books` rows and a book
            // is read straight from its EPUB. `ensure_search_index` indexes any
            // book whose text is missing, so this work simply moves to the
            // background phase where the "Setting up…" screen is already gone.
            let r = import_book(&tx, data_dir, &tmp_path.to_string_lossy(), category, false);
            let _ = std::fs::remove_file(&tmp_path);
            let r = r.map_err(|e| format!("embedded book {}: {}", i, e))?;
            imported.push(r.id);
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&tmp);

    // Delete copied files only while this transaction still holds SQLite's write
    // lock: once it rolls back, another instance may reuse the same row ids
    // (and so the same file names) for its own seed.
    let remove_copied = |imported: &[i64]| {
        for id in imported {
            let _ = std::fs::remove_file(data_dir.join("books").join(format!("book_{}.epub", id)));
            for ext in ["png", "jpg", "jpeg", "webp", "gif"] {
                let _ = std::fs::remove_file(data_dir.join("covers").join(format!("{}.{}", id, ext)));
            }
        }
    };
    if let Err(e) = outcome.and_then(|_| mark_seeded(&tx).map_err(db_err)) {
        remove_copied(&imported);
        drop(tx); // rolls back
        return Err(format!("seeding failed, will retry next launch: {}", e));
    }
    if let Err(e) = tx.commit() {
        // Rare (the write lock is already ours). The rollback has released the
        // lock, so files may now be racing another instance; still remove ours.
        remove_copied(&imported);
        return Err(format!("seeding failed, will retry next launch: {}", e));
    }
    // Back to crash-safe defaults for everything after the seed. This reuses the
    // connection locked at the top of the function: `Db` is an ordinary
    // (non-reentrant) mutex and that guard is still held, so locking it a second
    // time here deadlocked the seeding thread for good. The library had already
    // committed by then, but `library-ready` was never emitted and every later
    // command queued behind a lock nobody was going to release — so a first
    // launch sat on "Setting up your library…" until it was restarted.
    let _ = conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA cache_size=0;");
    drop(conn);
    Ok(imported.len())
}

/// Store each chapter's plain text in `book_chapters` for full-text search.
/// Takes an already-locked connection (callers hold the lock); must NOT re-lock or we deadlock.
/// `chapters` is the book's spine when the caller already parsed the EPUB (the
/// import path does): re-parsing a 99 MB library just to learn the chapter list
/// again is one of the slower parts of first-launch setup.
/// Read a book's chapters as plain text. This is pure file work and touches
/// nothing in the database, which is what lets the caller do it without holding
/// the database lock.
fn chapter_texts_for(path: &Path, category: &str, chapters: Option<&[epub_parser::Chapter]>) -> Option<Vec<String>> {
    // Look up the spine once so both fallback branches can use it.
    let owned: Vec<epub_parser::Chapter>;
    let spine = match chapters {
        Some(c) => c,
        None => { owned = parsed_chapters(path); &owned }
    };
    // Bibles are indexed per real chapter so a search hit opens at the right place.
    if category == "Bibles" {
        if let Some(books) = build_bible_model(path.to_str().unwrap()) {
            let mut t = Vec::new();
            for b in books.iter() { for ch in &b.chapters { t.push(bible::chapter_text(b, ch)); } }
            return Some(t);
        }
    }
    match epub_parser::all_chapter_texts(path.to_str().unwrap(), spine) {
        Ok(t) => Some(t),
        Err(e) => { eprintln!("could not index chapters for search: {}", e); None }
    }
}

/// Store a book's chapter text. The triggers keep the search index in step.
fn insert_chapter_texts(conn: &rusqlite::Connection, book_id: i64, texts: &[String]) {
    let mut stmt = match conn.prepare("INSERT INTO book_chapters (book_id, chapter_index, text) VALUES (?, ?, ?)") {
        Ok(s) => s,
        Err(e) => { eprintln!("could not prepare index insert: {}", e); return; }
    };
    for (i, text) in texts.iter().enumerate() {
        if let Err(e) = stmt.execute((book_id, i as i32, text.as_str())) {
            eprintln!("index row {} failed: {}", i, e);
        }
    }
}

fn index_book_for_search(conn: &rusqlite::Connection, path: &Path, category: &str, book_id: i64, chapters: Option<&[epub_parser::Chapter]>) {
    if let Some(texts) = chapter_texts_for(path, category, chapters) {
        insert_chapter_texts(conn, book_id, &texts);
    }
}

/// Convenience: the spine chapters of a book's EPUB (for raw-text indexing fallback).
fn parsed_chapters(path: &Path) -> Vec<epub_parser::Chapter> {
    match epub_parser::parse_epub(path.to_str().unwrap()) {
        Ok(p) => p.chapters,
        Err(e) => { eprintln!("could not parse for indexing: {}", e); Vec::new() }
    }
}

// ---------------------------------------------------------------------------
// Full-text search across the whole library (title + author + chapter content).
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct SearchHit {
    pub book_id: i64,
    pub title: String,
    pub author: String,
    pub category: String,
    /// Where the match lives: "title" | "author" | "text".
    #[serde(rename = "matchType")]
    pub match_type: String,
    /// 0-based chapter index (only meaningful when match_type == "text").
    #[serde(rename = "chapterIndex")]
    pub chapter_index: i32,
    /// A short snippet around the match with <mark>…</mark> highlighting.
    pub snippet: String,
}

/// Make the library searchable: store the chapter text of any book that has
/// none, then make sure the full-text index over that text has been built.
/// The books whose chapter text has not been stored yet.
fn missing_books(conn: &rusqlite::Connection) -> Result<Vec<(i64, String, String)>, String> {
    let mut stmt = conn
        .prepare("SELECT id, category, file_path FROM books WHERE id NOT IN (SELECT DISTINCT book_id FROM book_chapters)")
        .map_err(db_err)?;
    let rows = stmt.query_map((), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(db_err)?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

/// Whether the chapter table is still empty, which decides whether a backfill
/// can be trusted to have produced a complete index.
fn is_index_empty(conn: &rusqlite::Connection) -> Result<bool, String> {
    conn.query_row("SELECT count(*) = 0 FROM book_chapters", [], |r| r.get(0)).map_err(db_err)
}

/// Whether all three triggers that keep the search index in step are present.
fn search_triggers_intact(conn: &rusqlite::Connection) -> Result<i64, String> {
    conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'trigger' AND name IN \
         ('book_chapters_fts_ai', 'book_chapters_fts_ad', 'book_chapters_fts_au')",
        [],
        |r| r.get(0),
    ).map_err(db_err)
}

/// Record that the index now matches this build's tokenizer.
fn set_fts_version(conn: &rusqlite::Connection) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
        (FTS_VERSION_KEY, FTS_VERSION),
    ).map_err(db_err)?;
    Ok(())
}

pub fn ensure_search_index(conn: &rusqlite::Connection) -> Result<(), String> {
    let missing = missing_books(conn)?;
    if !missing.is_empty() {
        let started = std::time::Instant::now();
        let started_empty = is_index_empty(conn)?;
        // The shortcut below is only sound while the triggers that keep the index
        // in step are the ones doing the work.
        let triggers_intact = search_triggers_intact(conn)?;
        // One transaction for the whole backfill. Indexing a fresh install means
        // inserting a chapter row for every chapter of every book (~25k rows), and
        // outside a transaction each of those is its own fsync — enough to turn
        // this phase into minutes. Failure rolls the whole thing back, which just
        // leaves the books looking un-indexed so the next launch tries again.
        conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        for (id, category, file_path) in &missing {
            index_book_for_search(conn, &PathBuf::from(file_path), category, *id, None);
        }
        conn.execute_batch("COMMIT").map_err(|e| {
            let _ = conn.execute_batch("ROLLBACK");
            db_err(e)
        })?;
        eprintln!("indexed the chapter text of {} books in {:?}", missing.len(), started.elapsed());
        // Those rows went in through the triggers that keep the index in step,
        // and the table started empty — so the index is already complete for this
        // build's tokenizer. Rebuilding would re-tokenize every chapter to reach
        // the same place, spending ~20s of a fresh install a second time.
        if started_empty && triggers_intact == 3 {
            set_fts_version(conn)?;
            return Ok(());
        }
    }
    build_fts_if_stale(conn)
}

/// Bump when the FTS schema or tokenizer changes so every library re-indexes.
const FTS_VERSION_KEY: &str = "search_fts_version";
const FTS_VERSION: &str = "1";

/// Build the full-text index once per `FTS_VERSION`, then leave it to the
/// triggers on `book_chapters` (imports, deletes and edits all keep it in step).
///
/// Row counting cannot tell whether this index was ever built: `book_chapters_fts`
/// is an external-content table, so `count(*)` reads `book_chapters` and always
/// agrees with it - an index that was created but never populated looks perfect
/// and searches come back empty. `integrity-check` doesn't spot it either.
/// So the marker below is what records "this library has been indexed".
fn build_fts_if_stale(conn: &rusqlite::Connection) -> Result<(), String> {
    let built: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [FTS_VERSION_KEY], |r| r.get(0))
        .optional()
        .map_err(db_err)?;
    if built.as_deref() == Some(FTS_VERSION) { return Ok(()); }

    let chapters: i64 = conn.query_row("SELECT count(*) FROM book_chapters", [], |r| r.get(0)).map_err(db_err)?;
    let started = std::time::Instant::now();
    conn.execute("INSERT INTO book_chapters_fts(book_chapters_fts) VALUES ('rebuild')", [])
        .map_err(db_err)?;
    // Record it only after the rebuild finishes: if the app is closed part-way,
    // the next launch rebuilds instead of trusting a half-built index.
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
        (FTS_VERSION_KEY, FTS_VERSION),
    ).map_err(db_err)?;
    eprintln!("built the search index for {} chapters in {:?}", chapters, started.elapsed());
    Ok(())
}

/// Index any book whose chapter text is missing, one book at a time.
///
/// This is the first-launch background phase, and it is deliberately *not* one
/// long transaction the way [`ensure_search_index`] does it. Holding the
/// database lock for the whole run measured an 18-second stall: every other
/// command queues behind the same mutex, so someone who clicked a book while
/// the index was still being built got a frozen window. Here the slow part —
/// reading and decompressing the book — happens with no lock held at all, and
/// the lock is taken only to insert one book's rows.
///
/// Committing per book does mean a crash part-way through leaves some books
/// un-indexed, which is harmless: this is derived data, the next launch simply
/// indexes whatever is still missing.
pub fn ensure_search_index_responsive(db: &crate::db::Db) -> Result<(), String> {
    let missing: Vec<(i64, String, String)> = {
        let conn = db.lock();
        missing_books(&conn)?
    };
    if !missing.is_empty() {
        let started = std::time::Instant::now();
        let (started_empty, triggers_intact) = {
            let conn = db.lock();
            (is_index_empty(&conn)?, search_triggers_intact(&conn)?)
        };
        // Indexing is derived data: a crash part-way through just leaves books to
        // index on the next launch, so it does not pay for an fsync per book. With
        // WAL those commits are cheap, which is what makes handing the lock back
        // between books affordable. Measured: 19.8s for the phase and a 0.46s
        // worst-case wait for other commands, against 23.1s and 18.0s for one
        // long transaction, and 61.2s and 3.4s for per-book commits without WAL.
        {
            let conn = db.lock();
            let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        }
        for (id, category, file_path) in &missing {
            let texts = match chapter_texts_for(&PathBuf::from(file_path), category, None) {
                Some(t) => t,
                None => continue,
            };
            {
                let conn = db.lock();
                conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
                let outcome = insert_chapter_texts_checked(&conn, *id, &texts);
                conn.execute_batch("COMMIT").map_err(|e| {
                    let _ = conn.execute_batch("ROLLBACK");
                    db_err(e)
                })?;
                outcome?;
            }
        }
        // Back to the durable default for everything after the bulk insert.
        {
            let conn = db.lock();
            let _ = conn.execute_batch("PRAGMA synchronous=FULL;");
        }
        eprintln!("indexed the chapter text of {} books in {:?}", missing.len(), started.elapsed());
        // Those rows went in through the triggers that keep the index in step,
        // and the table started empty — so the index is already complete for this
        // build's tokenizer. Rebuilding would re-tokenize every chapter to reach
        // the same place.
        if started_empty && triggers_intact == 3 {
            let conn = db.lock();
            return set_fts_version(&conn);
        }
    }
    let conn = db.lock();
    build_fts_if_stale(&conn)
}

/// Index one book inside a transaction that the caller has already opened.
fn insert_chapter_texts_checked(conn: &rusqlite::Connection, book_id: i64, texts: &[String]) -> Result<(), String> {
    let mut stmt = conn
        .prepare("INSERT INTO book_chapters (book_id, chapter_index, text) VALUES (?, ?, ?)")
        .map_err(db_err)?;
    for (i, text) in texts.iter().enumerate() {
        stmt.execute((book_id, i as i32, text.as_str())).map_err(db_err)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn search_books(state: State<'_, AppState>, query: String) -> Result<Vec<SearchHit>, String> {
    let needle = query.trim().to_string();
    if needle.is_empty() { return Ok(Vec::new()); }
    let conn = state.db.lock();
    if !state.search_index_ready.load(std::sync::atomic::Ordering::SeqCst) {
        match ensure_search_index(&conn) {
            Ok(()) => state.search_index_ready.store(true, std::sync::atomic::Ordering::SeqCst),
            Err(e) => eprintln!("could not verify the search index: {}", e),
        }
    }
    search_library(&conn, &needle)
}

/// The alphanumeric words of the query, in order. Used to build the full-text
/// query; punctuation is simply a separator, so "Steps to Christ" becomes three
/// terms. Case is left alone - the index tokenizer folds it.
fn query_tokens(q: &str) -> Vec<String> {
    q.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Cap on how many books' passages a single search reports. Title and author
/// matches are listed separately and always shown, so this only bounds the
/// (potentially thousands of) full-text hits.
const MAX_TEXT_HITS: usize = 50;
/// Sentinels FTS5 puts around each matched word; swapped for <mark> tags after
/// the snippet is HTML-escaped. Chosen because they never occur in book text.
const MARK_ON: &str = "\u{1}";
const MARK_OFF: &str = "\u{2}";

/// Passages matching the query, best first, at most one per book.
///
/// Two queries: the words as an exact phrase, then each word as a prefix. The
/// phrase is tried first so "Steps to Christ" surfaces that book's opening
/// passages before books that merely mention all three words apart. If the
/// index is missing or the query syntax is rejected, fall back to a LIKE scan.
/// Books in `exclude` are skipped - they are already in the results as a title
/// or author match, and listing the same book twice reads as a glitch.
fn fts_text_hits(conn: &rusqlite::Connection, tokens: &[String], cap: usize, exclude: &HashSet<i64>) -> Result<Vec<SearchHit>, String> {
    let mut expressions = Vec::new();
    if tokens.len() > 1 { expressions.push(format!("\"{}\"", tokens.join(" "))); }
    expressions.push(tokens.iter().map(|t| format!("\"{}\"*", t)).collect::<Vec<_>>().join(" AND "));
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    for expr in expressions {
        if hits.len() >= cap { break; }
        // The snippet has to be built in the same query as the match: FTS5 only
        // knows where the match was while the MATCH is being evaluated, so a
        // second query that asks for snippets by row id returns unmarked text.
        // Snippets are also the expensive part (each one re-reads and re-tokenizes
        // a whole chapter), so the row limit is deliberately modest - the extra
        // rows would mostly be further chapters of books we already have.
        let mut stmt = match conn.prepare(
            "SELECT c.book_id, c.chapter_index, b.title, b.author, b.category,
                    snippet(book_chapters_fts, -1, ?1, ?2, '…', 12)
             FROM book_chapters_fts
             JOIN book_chapters c ON c.id = book_chapters_fts.rowid
             JOIN books b ON b.id = c.book_id
             WHERE book_chapters_fts MATCH ?3
             ORDER BY bm25(book_chapters_fts)
             LIMIT ?4",
        ) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("full-text index unavailable ({}); using a plain scan", e);
                return text_hits_like(conn, &tokens.join(" "), cap, exclude);
            }
        };
        let rows = match stmt.query_map(
            rusqlite::params![MARK_ON, MARK_OFF, expr, (cap * 3) as i64],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i32>(1)?, r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?)),
        ) {
            Ok(it) => it,
            Err(e) => {
                eprintln!("full-text query failed ({}); using a plain scan", e);
                return text_hits_like(conn, &tokens.join(" "), cap, exclude);
            }
        };
        for row in rows {
            let (book_id, chapter_index, title, author, category, snippet) = match row {
                Ok(v) => v,
                Err(e) => { eprintln!("search row failed: {}", e); continue; }
            };
            if exclude.contains(&book_id) || !seen.insert(book_id) { continue; }
            hits.push(SearchHit {
                book_id, title, author, category,
                snippet: mark_snippet(&snippet),
                chapter_index,
                match_type: "text".into(),
            });
            if hits.len() >= cap { break; }
        }
    }
    Ok(hits)
}

/// Turn an FTS5 snippet into HTML: escape the text, then turn the sentinels into
/// <mark> tags so only the matched words are highlighted.
fn mark_snippet(raw: &str) -> String {
    escape_html(raw).replace(MARK_ON, "<mark>").replace(MARK_OFF, "</mark>")
}

/// The old search: scan chapter text with LIKE. Only used when the full-text
/// index is unavailable, so it is capped by rows rather than by relevance.
fn text_hits_like(conn: &rusqlite::Connection, needle: &str, cap: usize, exclude: &HashSet<i64>) -> Result<Vec<SearchHit>, String> {
    let pattern = format!("%{}%", needle.replace('\x5c', "\x5c\x5c").replace('%', "\x5c%").replace('_', "\x5c_"));
    let mut stmt = conn
        .prepare(
            "SELECT c.book_id, c.chapter_index, c.text, b.title, b.author, b.category
             FROM book_chapters c JOIN books b ON b.id = c.book_id
             WHERE c.text LIKE ? ESCAPE '\x5c'
             ORDER BY c.book_id, c.chapter_index
             LIMIT 500",
        )
        .map_err(db_err)?;
    let rows = stmt.query_map([pattern], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i32>(1)?, r.get::<_, String>(2)?,
            r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?))
    }).map_err(db_err)?;
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    for row in rows {
        let (book_id, chapter_index, text, title, author, category) = row.map_err(db_err)?;
        if exclude.contains(&book_id) || !seen.insert(book_id) { continue; }
        if let Some(snippet) = snippet_around(&text, needle) {
            hits.push(SearchHit {
                book_id, chapter_index, title, author, category, snippet,
                match_type: "text".into(),
            });
            if hits.len() >= cap { break; }
        }
    }
    Ok(hits)
}

/// Titles, authors, then matching passages - in that order, because someone
/// searching their library starts by looking for a book. Split out from the
/// `search_books` command so it can be tested without a Tauri runtime.
fn search_library(conn: &rusqlite::Connection, query: &str) -> Result<Vec<SearchHit>, String> {
    let needle = query.trim();
    if needle.is_empty() { return Ok(Vec::new()); }

    let mut hits: Vec<SearchHit> = Vec::new();
    {
        let mut stmt = conn
            .prepare("SELECT id, title, author, category FROM books")
            .map_err(db_err)?;
        let books: Vec<(i64, String, String, String)> = stmt
            .query_map((), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(db_err)?
            .filter_map(|r| r.ok())
            .collect();
        for (book_id, title, author, category) in books {
            // One hit per book: by title if the title matches, otherwise author.
            let (match_type, snippet) = match (highlight_first(&title, needle), highlight_first(&author, needle)) {
                (Some(s), _) => ("title", s),
                (None, Some(s)) => ("author", s),
                (None, None) => continue,
            };
            hits.push(SearchHit {
                book_id, title, author, category, snippet,
                match_type: match_type.into(),
                chapter_index: 0,
            });
        }
    }
    // Alphabetical, matching how the shelves are ordered.
    hits.sort_by(|a, b| natural_cmp(&a.title, &b.title));

    // A book already listed by title or author is not listed again for a passage.
    let listed: HashSet<i64> = hits.iter().map(|h| h.book_id).collect();

    let tokens = query_tokens(needle);
    if !tokens.is_empty() {
        match fts_text_hits(conn, &tokens, MAX_TEXT_HITS, &listed) {
            Ok(mut text_hits) => hits.append(&mut text_hits),
            Err(e) => eprintln!("full-text search failed: {}", e),
        }
    }
    Ok(hits)
}

/// Case-insensitive search for `needle` in `text`. Returns `text` as chars plus the
/// matched char range in the ORIGINAL text. Lowercasing can change a string's
/// length (e.g. 'İ' becomes two chars), so matching runs on a lowered copy that
/// remembers which original char each lowered char came from.
fn find_ci(text: &str, needle: &str) -> Option<(Vec<char>, usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let mut lower: Vec<char> = Vec::with_capacity(chars.len());
    let mut origin: Vec<usize> = Vec::with_capacity(chars.len());
    for (i, c) in chars.iter().enumerate() {
        for lc in c.to_lowercase() {
            lower.push(lc);
            origin.push(i);
        }
    }
    let n: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if n.is_empty() || lower.len() < n.len() { return None; }
    let s = (0..=lower.len() - n.len()).find(|&i| lower[i..i + n.len()] == n[..])?;
    let start = origin[s];
    let end = origin[s + n.len() - 1] + 1;
    Some((chars, start, end))
}

/// Escape text for safe insertion into HTML (search results are rendered as HTML
/// so the <mark> tags show; everything else must stay inert text).
fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Escaped HTML for chars[a..b].
fn escaped_range(chars: &[char], a: usize, b: usize) -> String {
    escape_html(&chars[a..b].iter().collect::<String>())
}

/// The whole of `text`, HTML-escaped, with its first case-insensitive match of
/// `needle` wrapped in <mark>; `None` when there is no match.
fn highlight_first(text: &str, needle: &str) -> Option<String> {
    let (chars, start, end) = find_ci(text, needle)?;
    Some(format!(
        "{}<mark>{}</mark>{}",
        escaped_range(&chars, 0, start),
        escaped_range(&chars, start, end),
        escaped_range(&chars, end, chars.len()),
    ))
}

/// A short HTML-escaped snippet centered on the first case-insensitive match, with <mark>.
fn snippet_around(text: &str, needle: &str) -> Option<String> {
    let (chars, start, end) = find_ci(text, needle)?;
    const WIN_BEFORE: usize = 45;
    const WIN_AFTER: usize = 60;
    let begin = start.saturating_sub(WIN_BEFORE);
    let stop = (end + WIN_AFTER).min(chars.len());
    let mut out = String::new();
    if begin > 0 { out.push('…'); }
    out.push_str(&escaped_range(&chars, begin, start));
    out.push_str("<mark>");
    out.push_str(&escaped_range(&chars, start, end));
    out.push_str("</mark>");
    out.push_str(&escaped_range(&chars, end, stop));
    if stop < chars.len() { out.push('…'); }
    Some(out)
}

/// A verse chosen by the calendar day, so the card shows the same verse all day
/// (and a new one tomorrow) instead of changing on every visit.
/// `None` when there is no Bible or its file cannot be parsed.
#[tauri::command]
pub async fn daily_verse(state: State<'_, AppState>) -> Result<Option<DailyVerse>, String> {
    let conn = state.db.lock();
    // Count available Bibles first.
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM books WHERE category = 'Bibles'", [], |r| r.get(0))
        .unwrap_or(0);
    if count == 0 {
        drop(conn);
        return Ok(None);
    }

    // One derived number per day drives every choice below, which is what makes
    // the pick stable within a day without storing anything.
    let day = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0);

    // Pick a Bible for today.
    let offset = (mix(day) % count as u64) as usize;
    let row: Result<(i64, String, String), _> = conn.query_row(
        "SELECT id, file_path, title FROM books WHERE category = 'Bibles' LIMIT 1 OFFSET ?",
        [offset],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    );
    drop(conn);
    let Ok((book_id, file_path, book_title)) = row else {
        return Ok(None);
    };

    let Some(books) = bible_model(&state, book_id, &file_path) else {
        return Ok(None);
    };
    if books.is_empty() {
        return Ok(None);
    }

    // Count the verses first rather than building a candidate list: a whole
    // canon is ~31k verses, and cloning every one of them to read a single one
    // back was the expensive part of opening the library.
    let total: usize = books.iter().map(|b| b.chapters.iter().map(|c| c.verses.len()).sum::<usize>()).sum();
    if total == 0 {
        return Ok(None);
    }
    let wanted = (mix(day ^ 0x2545_f491_4f6c_dd1d) % total as u64) as usize;

    // Walk to that verse, using the FLAT reader index that get_chapters /
    // get_bible_toc navigate by, and copy only the verse we land on.
    let mut seen = 0usize;
    let mut flat_index = 0usize;
    for b in books.iter() {
        for ch in &b.chapters {
            for v in &ch.verses {
                if seen == wanted {
                    return Ok(Some(DailyVerse {
                        book_id,
                        book_title,
                        book_name: b.name.clone(),
                        chapter_index: flat_index,
                        chapter_no: ch.chapter_no,
                        verse_number: v.number,
                        text: v.text.clone(),
                    }));
                }
                seen += 1;
            }
            flat_index += 1;
        }
    }
    Ok(None)
}

/// A small bijective hash (splitmix64), so consecutive days land on scattered
/// verses instead of wandering through the canon one book at a time.
fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

// ---------------------------------------------------------------------------
// Reader (chapters + chapter HTML)
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_chapters(state: State<'_, AppState>, book_id: i64) -> Result<Vec<ChapterInfo>, String> {
    let conn = state.db.lock();
    let (file_path, category): (String, String) = conn
        .query_row("SELECT file_path, category FROM books WHERE id = ?", [book_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|_| "book not found".to_string())?;
    drop(conn);

    // Bibles get real per-chapter navigation from the normalized model.
    if category == "Bibles" {
        if let Some(books) = bible_model(&state, book_id, &file_path) {
            let mut out = Vec::new();
            for b in books.iter() {
                for ch in &b.chapters {
                    out.push(ChapterInfo { index: out.len(), title: b.chapter_title(ch), href: String::new() });
                }
            }
            return Ok(out);
        }
    }

    let chapters = spine_chapters(&state, book_id, &file_path)?;
    Ok(chapters.iter().enumerate().map(|(i, c)| ChapterInfo {
        index: i,
        title: c.title.clone(),
        href: c.href.clone(),
    }).collect())
}

/// Book/Chapter/Verse table of contents for a normalized Bible.
#[tauri::command]
pub async fn get_bible_toc(state: State<'_, AppState>, book_id: i64) -> Result<Vec<TocBook>, String> {
    let conn = state.db.lock();
    let (file_path, category): (String, String) = conn
        .query_row("SELECT file_path, category FROM books WHERE id = ?", [book_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|_| "book not found".to_string())?;
    drop(conn);

    if category != "Bibles" { return Ok(Vec::new()); }

    let Some(books) = bible_model(&state, book_id, &file_path) else { return Ok(Vec::new()); };
    let mut out: Vec<TocBook> = Vec::new();
    for b in books.iter() {
        let mut chapters = Vec::new();
        for ch in &b.chapters {
            chapters.push(TocChapter { index: out.iter().map(|x| x.chapters.len()).sum::<usize>() + chapters.len(), chapter_no: ch.chapter_no, verse_count: ch.verses.len() });
        }
        out.push(TocBook { no: b.no, name: b.name.clone(), chapters });
    }
    Ok(out)
}

/// Verse list for a single Bible chapter, used by the sidebar navigator.
#[tauri::command]
pub async fn get_bible_chapter_verses(
    state: State<'_, AppState>,
    book_id: i64,
    chapter_index: usize,
) -> Result<Vec<TocVerse>, String> {
    let conn = state.db.lock();
    let (file_path, category): (String, String) = conn
        .query_row("SELECT file_path, category FROM books WHERE id = ?", [book_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|_| "book not found".to_string())?;
    drop(conn);

    if category != "Bibles" { return Ok(Vec::new()); }

    let Some(books) = bible_model(&state, book_id, &file_path) else { return Ok(Vec::new()); };
    let mut idx = 0usize;
    for b in books.iter() {
        for ch in &b.chapters {
            if idx == chapter_index {
                return Ok(ch.verses.iter().map(|v| TocVerse {
                    number: v.number,
                    text: v.text.clone(),
                }).collect());
            }
            idx += 1;
        }
    }
    Err("chapter index out of range".into())
}

#[tauri::command]
pub async fn get_chapter_html(state: State<'_, AppState>, book_id: i64, chapter_index: usize) -> Result<String, String> {
    let conn = state.db.lock();
    let (file_path, category): (String, String) = conn
        .query_row("SELECT file_path, category FROM books WHERE id = ?", [book_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|_| "book not found".to_string())?;
    drop(conn);

    // Bibles render from the normalized model: one clean page per real chapter.
    if category == "Bibles" {
        if let Some(books) = bible_model(&state, book_id, &file_path) {
            let mut idx = 0usize;
            for b in books.iter() {
                for ch in &b.chapters {
                    if idx == chapter_index { return Ok(bible::render_chapter_html(b, ch)); }
                    idx += 1;
                }
            }
            return Err("chapter index out of range".into());
        }
    }

    // Non-Bibles (or an unrecognized Bible layout): raw spine rendering, sanitized
    // because book markup is untrusted and is rendered as live HTML.
    let chapters = spine_chapters(&state, book_id, &file_path)?;
    let Some(ch) = chapters.get(chapter_index) else {
        return Err("chapter index out of range".into());
    };
    let raw = epub_parser::read_chapter_html(&file_path, &ch.href)?;
    Ok(epub_parser::sanitize_html(&raw))
}

/// The book's spine chapters, parsed once and cached (parse_epub opens every
/// chapter to find its title, far too slow to repeat on each page turn).
fn spine_chapters(state: &AppState, book_id: i64, file_path: &str) -> Result<Arc<Vec<epub_parser::Chapter>>, String> {
    if let Some(c) = relock(&state.chapters).get(&book_id) { return Ok(c.clone()); }
    let parsed = Arc::new(epub_parser::parse_epub(file_path)?.chapters);
    let mut cache = relock(&state.chapters);
    if cache.len() >= 32 { cache.clear(); }
    cache.insert(book_id, parsed.clone());
    Ok(parsed)
}

/// How many Bible models to keep warm. The library ships nine Bibles and
/// switching between them is the common case, so this deliberately clears that
/// number: with the old cap of 8, opening a ninth Bible threw all eight away and
/// every switch afterwards re-parsed a whole Bible (~0.8s each).
const BIBLE_CACHE_MAX: usize = 12;

/// Build (and cache) the normalized chapter model for a Bible book. Shared via
/// `Arc` so a page turn does not copy the whole Bible.
fn bible_model(state: &AppState, book_id: i64, file_path: &str) -> Option<Arc<Vec<bible::Book>>> {
    if let Some(m) = relock(&state.bibles).get(&book_id) { return Some(m.clone()); }

    // Claim this Bible's slot before parsing. Parsing happens outside the cache
    // lock so other Bibles stay usable meanwhile, but opening a Bible fires
    // get_chapters, get_bible_toc and get_chapter_html together — without the
    // slot each of those would decompress and parse the whole book again.
    let slot = relock(&state.bible_parsing)
        .entry(book_id)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();

    let model = {
        let _slot = slot.lock();
        // Whoever held the slot first may have filled the cache while we waited.
        let cached = relock(&state.bibles).get(&book_id).cloned();
        match cached {
            Some(m) => Some(m),
            None => {
                let model = build_bible_model(file_path).map(Arc::new);
                if let Some(m) = model.clone() {
                    let mut cache = relock(&state.bibles);
                    if cache.len() >= BIBLE_CACHE_MAX {
                        // Drop one entry rather than the whole cache: clearing
                        // everything made every later open cold all over again.
                        if let Some(stale) = cache.keys().next().copied() { cache.remove(&stale); }
                    }
                    cache.insert(book_id, m);
                }
                model
            }
        }
    };

    relock(&state.bible_parsing).remove(&book_id);
    model
}

/// Parse an EPUB into a canonical book/chapter/verse model. Tries the whole-Bible
/// formats first (one file holding the entire Bible), then per-book inline markers.
pub fn build_bible_model(file_path: &str) -> Option<Vec<bible::Book>> {
    // Metadata-only parse: it walks the spine for the chapter list but leaves the
    // titles empty. `all_chapter_raw` below reads those same files, so asking for
    // titles here would decompress every chapter of the Bible twice.
    let parsed = epub_parser::parse_epub_meta(file_path).ok()?;

    // Read every spine HTML file once into memory (one pass over the zip, no
    // image inlining — this is for parsing, not display).
    let files = epub_parser::all_chapter_raw(file_path, &parsed.chapters).ok()?;

    // Whole-bible in one file (escaped-XML or calibre layouts).
    for html in &files {
        if let Some(books) = bible::normalize_whole_bible(html) { return Some(books); }
    }

    // Per-book files (KJV-style): each spine item is one book; keep the ones that parse.
    let mut books: Vec<bible::Book> = Vec::new();
    for html in &files {
        if let Some(chapters) = bible::parse_inline_book(html) {
            let no = (books.len() + 1) as u32;
            books.push(bible::Book {
                no,
                name: bible::book_name(no).unwrap_or("Unknown").to_string(),
                chapters,
            });
        }
    }
    if books.is_empty() { None } else { Some(books) }
}

// ---------------------------------------------------------------------------
// Reading progress
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn save_progress(state: State<'_, AppState>, book_id: i64, chapter_index: i32, scroll_offset: f64, percent: f64) -> Result<(), String> {
    let conn = state.db.lock();
    conn.execute(
        "INSERT INTO reading_progress (book_id, chapter_index, scroll_offset, percent, updated_at)
         VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP)
         ON CONFLICT(book_id) DO UPDATE SET
            chapter_index = excluded.chapter_index,
            scroll_offset = excluded.scroll_offset,
            percent = excluded.percent,
            updated_at = CURRENT_TIMESTAMP",
        (book_id, chapter_index, scroll_offset, percent),
    ).map_err(db_err)?;
    Ok(())
}

#[tauri::command]
pub async fn get_progress(state: State<'_, AppState>, book_id: i64) -> Result<Option<ProgressRow>, String> {
    let conn = state.db.lock();
    match conn.query_row(
        "SELECT chapter_index, scroll_offset, percent, updated_at FROM reading_progress WHERE book_id = ?",
        [book_id],
        |r| Ok(ProgressRow {
            book_id,
            chapter_index: r.get(0)?,
            scroll_offset: r.get(1)?,
            percent: r.get(2)?,
            updated_at: r.get(3)?,
        }),
    ) {
        Ok(row) => Ok(Some(row)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Bookmarks
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn add_bookmark(state: State<'_, AppState>, book_id: i64, chapter_index: i32, scroll_offset: f64) -> Result<BookmarkRow, String> {
    let conn = state.db.lock();
    conn.execute(
        "INSERT INTO bookmarks (book_id, chapter_index, scroll_offset) VALUES (?, ?, ?)",
        (book_id, chapter_index, scroll_offset),
    ).map_err(db_err)?;
    let id = conn.last_insert_rowid();
    conn.query_row("SELECT id, book_id, chapter_index, scroll_offset, created_at FROM bookmarks WHERE id = ?", [id], |r| {
        Ok(BookmarkRow {
            id: r.get(0)?,
            book_id: r.get(1)?,
            chapter_index: r.get(2)?,
            scroll_offset: r.get(3)?,
            created_at: r.get(4)?,
        })
    }).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_bookmarks(state: State<'_, AppState>, book_id: i64) -> Result<Vec<BookmarkRow>, String> {
    let conn = state.db.lock();
    let mut stmt = conn.prepare("SELECT id, book_id, chapter_index, scroll_offset, created_at FROM bookmarks WHERE book_id = ? ORDER BY created_at DESC").map_err(db_err)?;
    let rows = stmt.query_map([book_id], |r| {
        Ok(BookmarkRow {
            id: r.get(0)?,
            book_id: r.get(1)?,
            chapter_index: r.get(2)?,
            scroll_offset: r.get(3)?,
            created_at: r.get(4)?,
        })
    }).map_err(db_err)?;
    let mut out = Vec::new();
    for r in rows { out.push(r.map_err(db_err)?); }
    Ok(out)
}

#[tauri::command]
pub async fn delete_bookmark(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    let conn = state.db.lock();
    conn.execute("DELETE FROM bookmarks WHERE id = ?", [id]).map_err(db_err)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Highlights & notes
// ---------------------------------------------------------------------------

/// Column list shared by every highlights SELECT, so adding one (like `color`)
/// cannot leave a query and `map_highlight_row` disagreeing.
const HIGHLIGHT_COLS: &str = "id, book_id, chapter_index, scroll_offset, text, verse_number, color, ordinal, created_at";

fn map_highlight_row(r: &rusqlite::Row) -> rusqlite::Result<HighlightRow> {
    Ok(HighlightRow {
        id: r.get(0)?,
        book_id: r.get(1)?,
        chapter_index: r.get(2)?,
        scroll_offset: r.get(3)?,
        text: r.get(4)?,
        verse_number: r.get(5)?,
        color: r.get(6)?,
        ordinal: r.get(7)?,
        created_at: r.get(8)?,
    })
}

fn map_note_row(r: &rusqlite::Row) -> rusqlite::Result<NoteRow> {
    Ok(NoteRow {
        id: r.get(0)?,
        book_id: r.get(1)?,
        chapter_index: r.get(2)?,
        scroll_offset: r.get(3)?,
        text: r.get(4)?,
        verse_number: r.get(5)?,
        created_at: r.get(6)?,
    })
}

// Every argument is a separate field the notes drawer sends; bundling them into a
// struct would only move the same list into a `#[derive(Deserialize)]` type.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn add_highlight(state: State<'_, AppState>, book_id: i64, chapter_index: i32, scroll_offset: f64, text: String, verse_number: Option<i32>, color: Option<String>, ordinal: Option<i64>) -> Result<HighlightRow, String> {
    let color = safe_color(color);
    let conn = state.db.lock();
    conn.execute(
        "INSERT INTO highlights (book_id, chapter_index, scroll_offset, text, verse_number, color, ordinal) VALUES (?, ?, ?, ?, ?, ?, ?)",
        (book_id, chapter_index, scroll_offset, text, verse_number, color, ordinal),
    ).map_err(db_err)?;
    let id = conn.last_insert_rowid();
    conn.query_row(&format!("SELECT {} FROM highlights WHERE id = ?", HIGHLIGHT_COLS), [id], map_highlight_row).map_err(|e| e.to_string())
}

/// Recolour an existing highlight — the marker palette in the notes drawer.
#[tauri::command]
pub async fn set_highlight_color(state: State<'_, AppState>, id: i64, color: String) -> Result<HighlightRow, String> {
    let color = safe_color(Some(color));
    let conn = state.db.lock();
    let n = conn.execute("UPDATE highlights SET color = ? WHERE id = ?", (&color, id)).map_err(db_err)?;
    if n == 0 { return Err("highlight not found".into()); }
    conn.query_row(&format!("SELECT {} FROM highlights WHERE id = ?", HIGHLIGHT_COLS), [id], map_highlight_row).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_highlights(state: State<'_, AppState>, book_id: i64) -> Result<Vec<HighlightRow>, String> {
    let conn = state.db.lock();
    let mut stmt = conn.prepare(&format!("SELECT {} FROM highlights WHERE book_id = ? ORDER BY created_at DESC", HIGHLIGHT_COLS)).map_err(db_err)?;
    let rows = stmt.query_map([book_id], map_highlight_row).map_err(db_err)?;
    let mut out = Vec::new();
    for r in rows { out.push(r.map_err(db_err)?); }
    Ok(out)
}

#[tauri::command]
pub async fn delete_highlight(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    let conn = state.db.lock();
    conn.execute("DELETE FROM highlights WHERE id = ?", [id]).map_err(db_err)?;
    Ok(())
}

#[tauri::command]
pub async fn add_note(state: State<'_, AppState>, book_id: i64, chapter_index: i32, scroll_offset: f64, text: String, verse_number: Option<i32>) -> Result<NoteRow, String> {
    let conn = state.db.lock();
    conn.execute(
        "INSERT INTO notes (book_id, chapter_index, scroll_offset, text, verse_number) VALUES (?, ?, ?, ?, ?)",
        (book_id, chapter_index, scroll_offset, text, verse_number),
    ).map_err(db_err)?;
    let id = conn.last_insert_rowid();
    conn.query_row("SELECT id, book_id, chapter_index, scroll_offset, text, verse_number, created_at FROM notes WHERE id = ?", [id], map_note_row).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_notes(state: State<'_, AppState>, book_id: i64) -> Result<Vec<NoteRow>, String> {
    let conn = state.db.lock();
    let mut stmt = conn.prepare("SELECT id, book_id, chapter_index, scroll_offset, text, verse_number, created_at FROM notes WHERE book_id = ? ORDER BY created_at DESC").map_err(db_err)?;
    let rows = stmt.query_map([book_id], map_note_row).map_err(db_err)?;
    let mut out = Vec::new();
    for r in rows { out.push(r.map_err(db_err)?); }
    Ok(out)
}

#[tauri::command]
pub async fn delete_note(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    let conn = state.db.lock();
    conn.execute("DELETE FROM notes WHERE id = ?", [id]).map_err(db_err)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_setting(state: State<'_, AppState>, key: String) -> Result<Option<String>, String> {
    let conn = state.db.lock();
    match conn.query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0)) {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(db_err(e)),
    }
}

#[tauri::command]
pub async fn set_setting(state: State<'_, AppState>, key: String, value: String) -> Result<(), String> {
    let conn = state.db.lock();
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, value),
    ).map_err(db_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {    /// The whole first launch, end to end: seed, then index the way the app
    /// actually does it in the background, then search. This is the path that
    /// once deadlocked, so it is worth the ~20s it takes to run.
    #[test]
    fn first_launch_indexes_every_book_and_search_works() {
        use std::sync::Arc;
        let dir = std::env::temp_dir().join(format!("sc_first_launch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(crate::db::Db::new(dir.join("test.db").to_str().unwrap()).unwrap());

        let seeded = super::seed_library_if_empty(&db, &dir).unwrap();
        assert_eq!(seeded, 157, "every embedded book should be imported");

        super::ensure_search_index_responsive(&db).unwrap();

        let conn = db.lock();
        let still_missing = super::missing_books(&conn).unwrap();
        assert!(still_missing.is_empty(), "{} books were left un-indexed", still_missing.len());
        // The bulk phase lowers durability to commit cheaply and puts it back.
        let sync: i64 = conn.pragma_query_value(None, "synchronous", |r| r.get(0)).unwrap();
        assert_eq!(sync, 2, "synchronous should be restored to FULL after indexing");
        let hits = super::search_library(&conn, "righteousness").unwrap();
        assert!(!hits.is_empty(), "search should find something in a freshly indexed library");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
    use super::*;

    #[test]
    fn natural_ordering() {
        assert_eq!(natural_cmp("Volume 2", "Volume 10"), Ordering::Less);
        assert_eq!(natural_cmp("Volume 10", "Volume 9"), Ordering::Greater);
        assert_eq!(natural_cmp("a", "A"), Ordering::Equal);
        assert_eq!(natural_cmp("The Acts of the Apostles", "the acts of the apostles"), Ordering::Equal);
    }

    /// Regression: search output is rendered as HTML, so book text must be escaped.
    #[test]
    fn search_snippets_are_escaped() {
        let hl = highlight_first("<img src=x onerror=alert(1)> Grace", "grace").unwrap();
        assert_eq!(hl, "&lt;img src=x onerror=alert(1)&gt; <mark>Grace</mark>");
        let sn = snippet_around("a <b>bold</b> & faith", "faith").unwrap();
        assert!(sn.contains("&lt;b&gt;") && sn.contains("&amp;") && sn.ends_with("<mark>faith</mark>"), "{sn}");
        assert!(highlight_first("nothing here", "grace").is_none());
    }

    /// Regression: lowercasing 'İ' yields two chars, which used to misalign indices
    /// and panic while the database lock was held.
    #[test]
    fn search_handles_length_changing_lowercase() {
        assert_eq!(highlight_first("İİİ Book", "book").unwrap(), "İİİ <mark>Book</mark>");
        assert_eq!(highlight_first("İstanbul", "İSTAN").unwrap(), "<mark>İstan</mark>bul");
        assert!(snippet_around(&"İ".repeat(200), "x").is_none());
        let long = format!("{}grace", "İ".repeat(200));
        assert!(snippet_around(&long, "GRACE").unwrap().contains("<mark>grace</mark>"));
    }

    /// Seeding is all-or-nothing, so every embedded book must import cleanly.
    #[test]
    fn all_embedded_books_parse() {
        let tmp = std::env::temp_dir().join(format!("sc_embedded_test_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        for (i, (bytes, _cat)) in crate::embedded_library::books().into_iter().enumerate() {
            let p = tmp.join(format!("b{}.epub", i));
            std::fs::write(&p, bytes).unwrap();
            let parsed = epub_parser::parse_epub(p.to_str().unwrap());
            assert!(parsed.is_ok(), "embedded book {} failed to parse: {:?}", i, parsed.err());
            let _ = std::fs::remove_file(&p);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Write a minimal valid EPUB (container, OPF, one chapter) for tests.
    fn write_test_epub(path: &std::path::Path) {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        w.start_file("META-INF/container.xml", o).unwrap();
        w.write_all(br#"<container><rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles></container>"#).unwrap();
        w.start_file("OEBPS/content.opf", o).unwrap();
        w.write_all(br#"<package><metadata><dc:title>Test Book</dc:title><dc:creator>A</dc:creator></metadata>
            <manifest><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest>
            <spine><itemref idref="c1"/></spine></package>"#).unwrap();
        w.start_file("OEBPS/c1.xhtml", o).unwrap();
        w.write_all(b"<html><body><h1>One</h1><p>Hello</p></body></html>").unwrap();
        w.finish().unwrap();
    }

    /// Imports are all-or-nothing: a failure after the row is inserted rolls it back.
    #[test]
    fn failed_import_leaves_no_row() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::Db::migrate(&conn).unwrap();
        let tmp = std::env::temp_dir().join(format!("sc_import_test_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let epub = tmp.join("ok.epub");
        write_test_epub(&epub);

        // A data "dir" that is really a file makes creating books/ fail after the INSERT.
        let not_a_dir = tmp.join("not_a_dir");
        std::fs::write(&not_a_dir, b"x").unwrap();
        assert!(import_book(&conn, &not_a_dir, epub.to_str().unwrap(), "Devotionals", false).is_err());
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM books", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "failed import left a row behind");

        // And the same book imports cleanly into a real directory.
        let data = tmp.join("data");
        let r = import_book(&conn, &data, epub.to_str().unwrap(), "Devotionals", true).unwrap();
        assert_eq!(r.title, "Test Book");
        let fp: String = conn.query_row("SELECT file_path FROM books WHERE id = ?", [r.id], |r| r.get(0)).unwrap();
        assert!(std::path::Path::new(&fp).exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Regression for the reported bug: searching the library looked like it did
    /// nothing because every keystroke re-read every chapter of every book and
    /// scanned the text in Rust (5-6 s per keystroke, each one queued behind the
    /// database lock). Search now answers from SQLite's FTS5 index. These tests
    /// cover the index build and the shape of the results.
    #[test]
    fn library_search_covers_titles_authors_and_passages() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::Db::migrate(&conn).unwrap();
        let add_book = |id: i64, title: &str, author: &str, category: &str| {
            conn.execute(
                "INSERT INTO books (id, title, author, category, file_path) VALUES (?, ?, ?, ?, ?)",
                (id, title, author, category, format!("books/{}.epub", id)),
            ).unwrap();
        };
        let add_chapter = |book_id: i64, index: i32, text: &str| {
            conn.execute(
                "INSERT INTO book_chapters (book_id, chapter_index, text) VALUES (?, ?, ?)",
                (book_id, index, text),
            ).unwrap();
        };
        add_book(1, "Steps to Christ", "Ellen G. White", "Devotionals");
        add_book(2, "Testimonies for the Church", "Ellen G. White", "EGW Library");
        add_chapter(1, 0, "If we would know the preparation of the heart, we must yield to the Holy Spirit.");
        add_chapter(1, 1, "Christ is our righteousness, and this is our pledge of acceptance.");
        add_chapter(2, 0, "The church must be prepared for the great day.");
        ensure_search_index(&conn).unwrap();

        // A phrase that only exists inside chapter text still finds the book,
        // and the phrase itself is marked for the UI to highlight.
        let hits = search_library(&conn, "preparation of the heart").unwrap();
        assert_eq!(hits.len(), 1, "passages: {:?}", describe(&hits));
        assert_eq!((hits[0].book_id, hits[0].match_type.as_str(), hits[0].chapter_index), (1, "text", 0));
        assert!(hits[0].snippet.contains("<mark>preparation of the heart</mark>"), "snippet: {}", hits[0].snippet);

        // Words spread across a chapter match too - prefix AND, not just phrases.
        let hits = search_library(&conn, "pledge acceptance").unwrap();
        assert_eq!(hits.len(), 1, "AND query: {:?}", describe(&hits));
        assert_eq!((hits[0].book_id, hits[0].chapter_index), (1, 1));

        // Typing half a word still works: "prepar" matches both "preparation"
        // and "prepared". Order is by relevance, so compare the set of titles.
        let prefix_hits = search_library(&conn, "prepar").unwrap();
        let mut titles: Vec<&str> = prefix_hits.iter().map(|h| h.title.as_str()).collect();
        titles.sort_unstable();
        assert_eq!(titles, vec!["Steps to Christ", "Testimonies for the Church"], "prefix query");
        assert!(prefix_hits.iter().all(|h| h.match_type == "text"), "prefix query: {:?}", describe(&prefix_hits));

        // Titles and authors come first, alphabetical, one row per book.
        let hits = search_library(&conn, "white").unwrap();
        assert_eq!(describe(&hits), vec![("Steps to Christ", "author"), ("Testimonies for the Church", "author")]);

        // A book matched by title isn't repeated as a passage hit.
        let hits = search_library(&conn, "Steps to Christ").unwrap();
        assert_eq!(describe(&hits), vec![("Steps to Christ", "title")]);

        // A library whose index was never built still becomes searchable. The
        // row counts of an external-content table always match the chapters
        // table, so nothing but the recorded version exposes this state - which
        // is exactly the case a library upgraded from an older build is in.
        conn.execute_batch(
            "DROP TRIGGER book_chapters_fts_ai;
             DROP TRIGGER book_chapters_fts_ad;
             DROP TRIGGER book_chapters_fts_au;
             DROP TABLE book_chapters_fts;",
        ).unwrap();
        conn.execute("DELETE FROM settings WHERE key = 'search_fts_version'", []).unwrap();
        crate::db::Db::migrate(&conn).unwrap(); // recreates the empty index, as an upgraded app does
        assert!(search_library(&conn, "righteousness").unwrap().is_empty(), "index should read as empty");
        ensure_search_index(&conn).unwrap();
        assert_eq!(describe(&search_library(&conn, "righteousness").unwrap()), vec![("Steps to Christ", "text")]);

        // The full-text index also keeps working after a delete (the triggers).
        conn.execute("DELETE FROM book_chapters WHERE book_id = 1", []).unwrap();
        ensure_search_index(&conn).unwrap();
        let hits = search_library(&conn, "righteousness").unwrap();
        assert!(hits.is_empty(), "deleted chapters still matched: {:?}", describe(&hits));

        // And a query that matches nothing returns nothing quickly.
        assert!(search_library(&conn, "zzzznotaword").unwrap().is_empty());
    }

    /// (title, match type) for each hit - readable failures in the asserts above.
    fn describe(hits: &[SearchHit]) -> Vec<(&str, &str)> {
        hits.iter().map(|h| (h.title.as_str(), h.match_type.as_str())).collect()
    }


    /// The two parse entry points differ only in titles. `parse_epub_meta` skips
    /// reading chapter files, so it must still return the same spine in the same
    /// order: callers lean on the href list, and silently reordering or dropping
    /// entries would corrupt every book indexed through it.
    #[test]
    fn meta_parse_keeps_the_spine_but_skips_titles() {
        let tmp = std::env::temp_dir().join(format!("sc_meta_parse_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let epub = tmp.join("t.epub");
        write_test_epub(&epub);
        let p = epub.to_str().unwrap();

        let full = epub_parser::parse_epub(p).unwrap();
        let meta = epub_parser::parse_epub_meta(p).unwrap();

        assert_eq!(full.chapters.len(), 1);
        assert_eq!(full.chapters[0].title, "One", "the full parse should read chapter titles");
        assert_eq!(meta.chapters.len(), full.chapters.len(), "the meta parse lost spine entries");
        assert_eq!(meta.chapters[0].href, full.chapters[0].href, "spine paths or order changed");
        assert!(meta.chapters[0].title.is_empty(), "the meta parse should not read titles");
        // Everything else is unaffected by which entry point was used.
        assert_eq!(meta.title, full.title);
        assert_eq!(meta.author, full.author);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Real-data regression: run the full normalization pipeline against every Bible
    /// EPUB in the user's library and assert canonical structure (66 books / 1189
    /// chapters, correct first/last book names). Skips gracefully if a file is absent.
    #[test]
    fn normalizes_real_bible_epubs() {
        // Point SC_TEST_BIBLE_DIR at a folder holding the Bible EPUBs below to run this.
        let Ok(dir) = std::env::var("SC_TEST_BIBLE_DIR") else {
            eprintln!("skipping: set SC_TEST_BIBLE_DIR to a folder of Bible EPUBs to run");
            return;
        };
        for name in [
            "King James Version.epub",
            "New International Version.epub",
            "Christian Standard Bible.epub",
            "English Standard Version.epub",
            "New King James Version.epub",
            "New American Standard Bible-1995.epub",
            "New Revised Standard Version.epub",
            "Revised Standard Version.epub",
            "Legacy Standard Bible.epub",
        ] {
            let path = format!("{}/{}", dir, name);
            if !std::path::Path::new(&path).exists() { eprintln!("skipping {}: not found", name); continue; }

            let model = build_bible_model(&path).unwrap_or_else(|| panic!("{}: failed to normalize", name));
            assert!(!model.is_empty(), "{}: empty model", name);

            // Every translation must resolve to the full 66-book canon.
            assert_eq!(model.len(), 66, "{}: expected 66 books, got {}", name, model.len());
            let total_chapters: usize = model.iter().map(|b| b.chapters.len()).sum();
            assert_eq!(total_chapters, 1189, "{}: expected 1189 chapters, got {}", name, total_chapters);
            // And a full canon's worth of verses (~29k–31.5k depending on translation) —
            // catches broken verse splits without pinning an exact number.
            let total_verses: usize = model.iter().flat_map(|b| b.chapters.iter()).map(|c| c.verses.len()).sum();
            assert!((28_000..=32_500).contains(&total_verses), "{}: verse count {} out of range", name, total_verses);

            // Spot-check canonical book names and a known chapter count.
            let genesis = &model[0];
            assert_eq!(genesis.name, "Genesis", "{}: first book should be Genesis", name);
            assert!(!genesis.chapters.is_empty(), "{}: Genesis has no chapters", name);
            let revelation = &model[65];
            assert_eq!(revelation.name, "Revelation", "{}: last book should be Revelation", name);

            // Render a real chapter to confirm the reading path works end-to-end.
            let html = bible::render_chapter_html(genesis, &genesis.chapters[0]);
            assert!(html.contains("Genesis 1"), "{}: rendered HTML missing title", name);
        }
    }

}
