//! Tauri commands: books, import, reader, progress, bookmarks, settings.

use std::cmp::Ordering;
use std::collections::HashMap;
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
    /// True until the background first-launch seeding check has finished.
    pub seeding: std::sync::atomic::AtomicBool,
}

impl AppState {
    pub fn new(db: Db, data_dir: PathBuf) -> Self {
        Self {
            db,
            data_dir,
            bibles: Mutex::default(),
            chapters: Mutex::default(),
            seeding: std::sync::atomic::AtomicBool::new(true),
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
pub async fn list_books(state: State<'_, AppState>, category: Option<String>, search: Option<String>) -> Result<Vec<BookWithProgress>, String> {
    let conn = state.db.lock();
    let mut all = fetch_books(&conn)?;
    if let Some(cat) = category {
        all.retain(|b| b.book.category == cat);
    }
    if let Some(q) = search {
        let q = q.to_lowercase();
        all.retain(|b| {
            b.book.title.to_lowercase().contains(&q) || b.book.author.to_lowercase().contains(&q)
        });
    }
    // Alphabetical with natural number ordering (Volume 2 before Volume 10).
    all.sort_by(|x, y| natural_cmp(&x.book.title, &y.book.title));
    Ok(all)
}

#[tauri::command]
pub async fn get_book(state: State<'_, AppState>, id: i64) -> Result<Option<BookWithProgress>, String> {
    let conn = state.db.lock();
    Ok(fetch_books(&conn)?.into_iter().find(|b| b.book.id == id))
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
    // Parse metadata + cover from the source file (before copying it in).
    let parsed = epub_parser::parse_epub(src_path)?;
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
            index_book_for_search(conn, &dest, cat, id);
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
/// the exe already contains every book. Reuses `import_book` with indexing off to
/// keep startup fast; returns the number of books seeded.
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
    Ok(imported.len())
}

/// Store each chapter's plain text in `book_chapters` for full-text search.
/// Takes an already-locked connection (callers hold the lock); must NOT re-lock or we deadlock.
fn index_book_for_search(conn: &rusqlite::Connection, path: &PathBuf, category: &str, book_id: i64) {
    // Bibles are indexed per real chapter so a search hit opens at the right place.
    let texts: Vec<String> = if category == "Bibles" {
        match build_bible_model(path.to_str().unwrap()) {
            Some(books) => {
                let mut t = Vec::new();
                for b in books.iter() { for ch in &b.chapters { t.push(bible::chapter_text(b, ch)); } }
                t
            }
            None => match epub_parser::all_chapter_texts(path.to_str().unwrap(), &parsed_chapters(path)) {
                Ok(t) => t,
                Err(e) => { eprintln!("could not index chapters for search: {}", e); return; }
            },
        }
    } else {
        match epub_parser::all_chapter_texts(path.to_str().unwrap(), &parsed_chapters(path)) {
            Ok(t) => t,
            Err(e) => { eprintln!("could not index chapters for search: {}", e); return; }
        }
    };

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

/// Convenience: the spine chapters of a book's EPUB (for raw-text indexing fallback).
fn parsed_chapters(path: &PathBuf) -> Vec<epub_parser::Chapter> {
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

#[tauri::command]
pub async fn search_books(state: State<'_, AppState>, query: String) -> Result<Vec<SearchHit>, String> {
    let needle = query.trim();
    if needle.is_empty() { return Ok(Vec::new()); }

    let conn = state.db.lock();

    // All books — file_path lets us lazily index books imported before search existed.
    let mut stmt = conn.prepare("SELECT id, title, author, category, file_path FROM books").map_err(db_err)?;
    let row_iter = stmt.query_map((), |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    }).map_err(db_err)?;
    let mut books: Vec<(i64, String, String, String, String)> = Vec::new();
    for row in row_iter {
        books.push(row.map_err(db_err)?);
    }

    // Chapter index grouped by book.
    let mut stmt2 = conn.prepare("SELECT book_id, chapter_index, text FROM book_chapters ORDER BY book_id, chapter_index").map_err(db_err)?;
    let crow_iter = stmt2.query_map((), |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    }).map_err(db_err)?;
    drop(stmt);
    let mut chapters_by_book: std::collections::HashMap<i64, Vec<(i32, String)>> = std::collections::HashMap::new();
    for row in crow_iter {
        let (bid, ci, text) = row.map_err(db_err)?;
        chapters_by_book.entry(bid).or_default().push((ci, text));
    }

    // Lazily index any book imported before full-text search existed.
    for (id, _t, _a, category, file_path) in &books {
        if !chapters_by_book.contains_key(id) {
            let path_buf = PathBuf::from(file_path);
            index_book_for_search(&*conn, &path_buf, category, *id);
            // Re-read the freshly-indexed rows so this search can use them.
            let mut s = conn.prepare("SELECT chapter_index, text FROM book_chapters WHERE book_id = ? ORDER BY chapter_index").map_err(db_err)?;
            let it = s.query_map([*id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err)?;
            let mut texts: Vec<(i32, String)> = Vec::new();
            for row in it { texts.push(row.map_err(db_err)?); }
            chapters_by_book.insert(*id, texts);
        }
    }

    let mut hits: Vec<SearchHit> = Vec::new();
    for (id, title, author, category, _fp) in &books {
        if let Some(snippet) = highlight_first(title, needle) {
            hits.push(SearchHit {
                book_id: *id, match_type: "title".into(), chapter_index: 0,
                snippet, title: title.clone(), author: author.clone(), category: category.clone(),
            });
        } else if let Some(snippet) = highlight_first(author, needle) {
            hits.push(SearchHit {
                book_id: *id, match_type: "author".into(), chapter_index: 0,
                snippet, title: title.clone(), author: author.clone(), category: category.clone(),
            });
        }
        // Full-text: first matching chapter surfaces the book.
        if let Some(chs) = chapters_by_book.get(id) {
            for (ci, text) in chs {
                if let Some(snippet) = snippet_around(text, needle) {
                    hits.push(SearchHit {
                        book_id: *id, match_type: "text".into(), chapter_index: *ci,
                        snippet, title: title.clone(), author: author.clone(), category: category.clone(),
                    });
                    break;
                }
            }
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

/// A random verse from a random Bible in the library, picked fresh on every call.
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

    // Pick a random Bible book.
    let offset = fastrand::u64(0..count as u64) as usize;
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

    // Flatten every verse into candidates with the FLAT reader index,
    // matching get_chapters / get_bible_toc.
    let mut candidates: Vec<(usize, String, u32, u32, String)> = Vec::new();
    let mut flat_index = 0usize;
    for b in books.iter() {
        for ch in &b.chapters {
            for v in &ch.verses {
                candidates.push((flat_index, b.name.clone(), ch.chapter_no, v.number, v.text.clone()));
            }
            flat_index += 1;
        }
    }
    if candidates.is_empty() {
        return Ok(None);
    }

    // Random pick each time the daily verse is requested.
    let idx = fastrand::usize((0)..candidates.len());
    let (flat_idx, book_name, chapter_no, verse_number, text) = &candidates[idx];
    Ok(Some(DailyVerse {
        book_id,
        book_title,
        book_name: book_name.clone(),
        chapter_index: *flat_idx,
        chapter_no: *chapter_no,
        verse_number: *verse_number,
        text: text.clone(),
    }))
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

/// Build (and cache) the normalized chapter model for a Bible book. Shared via
/// `Arc` so a page turn does not copy the whole Bible.
fn bible_model(state: &AppState, book_id: i64, file_path: &str) -> Option<Arc<Vec<bible::Book>>> {
    if let Some(m) = relock(&state.bibles).get(&book_id) { return Some(m.clone()); }

    // Parse without holding the lock so other Bibles stay usable meanwhile.
    let model = Arc::new(build_bible_model(file_path)?);
    let mut cache = relock(&state.bibles);
    // Keep a few Bibles warm (re-opening is instant) without holding the whole library.
    if cache.len() >= 8 { cache.clear(); }
    cache.insert(book_id, model.clone());
    Some(model)
}

/// Parse an EPUB into a canonical book/chapter/verse model. Tries the whole-Bible
/// formats first (one file holding the entire Bible), then per-book inline markers.
pub fn build_bible_model(file_path: &str) -> Option<Vec<bible::Book>> {
    let parsed = epub_parser::parse_epub(file_path).ok()?;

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
    Ok(conn.query_row("SELECT id, book_id, chapter_index, scroll_offset, created_at FROM bookmarks WHERE id = ?", [id], |r| {
        Ok(BookmarkRow {
            id: r.get(0)?,
            book_id: r.get(1)?,
            chapter_index: r.get(2)?,
            scroll_offset: r.get(3)?,
            created_at: r.get(4)?,
        })
    }).map_err(|e| e.to_string())?)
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

fn map_highlight_row(r: &rusqlite::Row) -> rusqlite::Result<HighlightRow> {
    Ok(HighlightRow {
        id: r.get(0)?,
        book_id: r.get(1)?,
        chapter_index: r.get(2)?,
        scroll_offset: r.get(3)?,
        text: r.get(4)?,
        verse_number: r.get(5)?,
        created_at: r.get(6)?,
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

#[tauri::command]
pub async fn add_highlight(state: State<'_, AppState>, book_id: i64, chapter_index: i32, scroll_offset: f64, text: String, verse_number: Option<i32>) -> Result<HighlightRow, String> {
    let conn = state.db.lock();
    conn.execute(
        "INSERT INTO highlights (book_id, chapter_index, scroll_offset, text, verse_number) VALUES (?, ?, ?, ?, ?)",
        (book_id, chapter_index, scroll_offset, text, verse_number),
    ).map_err(db_err)?;
    let id = conn.last_insert_rowid();
    Ok(conn.query_row("SELECT id, book_id, chapter_index, scroll_offset, text, verse_number, created_at FROM highlights WHERE id = ?", [id], map_highlight_row).map_err(|e| e.to_string())?)
}

#[tauri::command]
pub async fn list_highlights(state: State<'_, AppState>, book_id: i64) -> Result<Vec<HighlightRow>, String> {
    let conn = state.db.lock();
    let mut stmt = conn.prepare("SELECT id, book_id, chapter_index, scroll_offset, text, verse_number, created_at FROM highlights WHERE book_id = ? ORDER BY created_at DESC").map_err(db_err)?;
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
    Ok(conn.query_row("SELECT id, book_id, chapter_index, scroll_offset, text, verse_number, created_at FROM notes WHERE id = ?", [id], map_note_row).map_err(|e| e.to_string())?)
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
mod tests {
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
