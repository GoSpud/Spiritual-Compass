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

            // First launch: seed the full embedded library so a fresh copy of the exe
            // already contains every book (no import step for the end user). This
            // takes several seconds, so it runs in the background: the window opens
            // at once, shows a "setting up" message while `library_seeding` is true,
            // and reloads on the `library-ready` event. After the first launch this
            // is an instant flag check.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let state = handle.state::<AppState>();
                // Even if setup panics, clear the flag and send the event so the
                // window never stays on the "setting up" screen.
                //
                // Search readiness is part of setup: chapter text is stored for
                // any book that has none and the full-text index is built once.
                // Doing it here keeps that cost off the first keystroke — search
                // would otherwise stall while it indexed the whole library.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    commands::seed_library_if_empty(&state.db, &state.data_dir)?;
                    let conn = state.db.lock();
                    commands::ensure_search_index(&conn)
                }));
                match result {
                    // Search index verified: searches can skip the check.
                    Ok(Ok(_)) => state.search_index_ready.store(true, std::sync::atomic::Ordering::SeqCst),
                    Ok(Err(e)) => eprintln!("could not finish first-launch setup: {}", e),
                    Err(_) => eprintln!("first-launch setup panicked"),
                }
                state.seeding.store(false, std::sync::atomic::Ordering::SeqCst);
                let _ = handle.emit("library-ready", ());
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::library_seeding,
            commands::list_books,
            commands::search_books,
            commands::get_book,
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
