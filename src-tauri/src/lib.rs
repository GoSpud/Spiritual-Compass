pub mod db;
pub mod bible;
mod epub_parser;
mod embedded_library;
mod commands;

use tauri::{Emitter, Manager};

use crate::commands::AppState;
use crate::db::Db;

/// Run the application: open the database in the app data dir and start Tauri.
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data_dir = app.path().app_local_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let db_path = data_dir.join("spiritual_compass.db");
            let db = Db::new(db_path.to_str().unwrap())?;
            app.manage(AppState::new(db, data_dir));

            // First launch happens in two phases, because the second one is much
            // slower than the first and only search depends on it:
            //
            //   1. seed the embedded library  -> `library-ready`  (browse + read)
            //   2. index chapter text for FTS -> `search-ready`   (search)
            //
            // The window shows a "setting up" message during phase 1 only. Books
            // appear as soon as they are on disk; the search index finishes
            // quietly in the background instead of holding the whole library
            // behind it. After the first launch both phases are instant flag
            // checks.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let state = handle.state::<AppState>();
                // Even if phase 1 panics, clear the flag and send the event so the
                // window never stays on the "setting up" screen.
                let seeded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    commands::seed_library_if_empty(&state.db, &state.data_dir)
                }));
                match seeded {
                    Ok(Err(e)) => eprintln!("could not seed the embedded library: {}", e),
                    Err(_) => eprintln!("library seeding panicked"),
                    Ok(Ok(_)) => {}
                }
                state.seeding.store(false, std::sync::atomic::Ordering::SeqCst);
                let _ = handle.emit("library-ready", ());

                // Phase 2: store each book's chapter text and build the full-text
                // index once. Doing it here rather than on the first keystroke
                // keeps search from stalling the moment someone types.
                let indexed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // The responsive variant, not `ensure_search_index`: this takes
                    // the one database lock per book instead of for the whole run,
                    // so the library stays clickable while the index is built.
                    commands::ensure_search_index_responsive(&state.db)
                }));
                match indexed {
                    // Search index verified: searches can skip the check.
                    Ok(Ok(_)) => state.search_index_ready.store(true, std::sync::atomic::Ordering::SeqCst),
                    Ok(Err(e)) => eprintln!("could not build the search index: {}", e),
                    Err(_) => eprintln!("search indexing panicked"),
                }
                let _ = handle.emit("search-ready", ());
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::library_seeding,
            commands::search_ready,
            commands::list_books,
            commands::search_books,
            commands::delete_book,
            commands::update_book_category,
            commands::import_epubs,
            commands::get_chapters,
            commands::get_bible_toc,
            commands::get_bible_chapter_verses,
            commands::get_chapter_html,
            commands::save_progress,
            commands::get_progress,
            commands::add_bookmark,
            commands::list_bookmarks,
            commands::delete_bookmark,
            commands::add_highlight,
            commands::set_highlight_color,
            commands::list_highlights,
            commands::delete_highlight,
            commands::add_note,
            commands::list_notes,
            commands::delete_note,
            commands::get_setting,
            commands::set_setting,
            commands::daily_verse
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
