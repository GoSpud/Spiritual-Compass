# Spiritual Compass

A calm, focused e-book reader and library for Windows — built with **Rust + Tauri 2** on the backend and **React + TypeScript + Tailwind CSS v4** in the webview. Fully offline: no cloud, no telemetry.

*v1.2.0 · Windows (Linux installers are produced by CI)*

## Features

- **Ships with 150+ books** (nine Bibles, the EGW library, devotionals, biographies) embedded in the executable and seeded into the app data dir on first launch — no downloads
- **Import more `.epub` books** (multi-select) — metadata and cover extracted automatically
- **Four categories**: EGW Library · Devotionals · Biographies · Bibles, with title/author filter **and full-text search** through the book text (SQLite FTS5, with snippets)
- **Reader** with chapter navigation; Bibles get a dedicated **book → chapter → verse** navigator, plus a verse-of-the-day card on the library screen
- **Drag-to-flip page turns** — swipe sideways to turn the page; selecting text always wins over the swipe
- **Colored highlights** — drag over any passage, pick one of six markers, and it paints right onto the page. Repeated phrases stay distinct: the exact occurrence you selected is the one marked, across paragraph and verse breaks
- **Notes & highlights drawer** — recolor by clicking a swatch, copy one, or copy/share everything as `“text” — John 3:16, Book Title`
- **Reading progress** — autosaves every ~5 s and on close; restores your exact position on relaunch; shows % on library cards
- **Bookmarks** — add at current position, jump back instantly, delete
- **Three themes** (Light · Dark · Reading) and a **text-color** choice (auto · black · white · yellow · green · blue · gray), plus font size (A−/A+) and line spacing — all persisted across restarts

## Data model (SQLite in the app data dir)

| Table               | Purpose                                                          |
| ------------------- | ---------------------------------------------------------------- |
| `books`             | title, author, category, file/cover paths                        |
| `reading_progress`  | chapter index + scroll offset + percent per book                 |
| `bookmarks`         | saved positions per book                                         |
| `highlights`        | selected text + color + `ordinal` (which repeat on the page)     |
| `notes`             | typed notes anchored to a chapter/verse                          |
| `book_chapters`     | plain text of each chapter, feeding search                       |
| `book_chapters_fts` | FTS5 virtual table over `book_chapters` (rebuilt when stale)     |
| `settings`          | theme, text color, font size, line height, last filter, …        |

Schema changes are applied with `CREATE TABLE IF NOT EXISTS` plus idempotent
`ALTER TABLE … ADD COLUMN` (checked via `pragma_table_info`), so existing
libraries upgrade in place.

## Development

Prerequisites: Rust (stable), Node 18+, and the **MSVC C++ build tools** (Visual Studio Build Tools with the "Desktop development with C++" workload) — required to link Tauri on Windows.

```powershell
# install frontend deps
npm install

# run in dev mode (Vite HMR + Rust rebuilds)
cargo tauri dev
```

### Tests

```powershell
cd src-tauri
cargo test --lib
```

Two tests use real books and skip unless pointed at them:

- `SC_TEST_EPUB` — path to any `.epub` (e.g. one from `src-tauri/embedded_books/`).
- `SC_TEST_BIBLE_DIR` — folder holding the nine Bible EPUBs named as in `normalizes_real_bible_epubs` (`King James Version.epub`, …).

## Production build (.exe installer)

```powershell
cargo tauri build
```

Outputs land in `src-tauri/target/release/bundle/`:

- **NSIS** — `Spiritual Compass Setup.x86_...` (primary deliverable; installs to Program Files, adds a Start Menu entry and desktop shortcut)
- **MSI** — machine-wide installer alternative

The installed app is fully self-contained: no Node or Rust toolchain needed at runtime.

## Project layout

```
├─ index.html               # webview entry
├─ src/                     # React frontend
│  ├─ App.tsx               # Library ⇄ Reader routing, shelf filter state
│  ├─ ipc.ts / types.ts     # invoke() wrapper, shared types + highlight colors
│  ├─ theme/ThemeProvider   # persisted themes, text color, font size, spacing
│  ├─ styles/index.css      # design tokens (CSS custom properties), mark.sc-hl
│  └─ components/
│     ├─ Library/           # sidebar, book grid, import dialog, verse of the day
│     └─ Reader/            # ReaderView (paging, selection, toolbar)
│        ├─ highlightMarks.ts   # paints saved highlights onto the live DOM
│        ├─ BookmarkDrawer.tsx  # bookmarks
│        └─ NotesDrawer.tsx     # notes + highlights: color, copy, share, delete
├─ src-tauri/               # Rust backend
│  ├─ tauri.conf.json       # window + NSIS/MSI bundling config
│  ├─ embedded_books/       # the bundled library (EPUB bytes)
│  └─ src/
│     ├─ main.rs / lib.rs       # app entry, DB state, command registration
│     ├─ db.rs                  # SQLite schema + idempotent column migrations
│     ├─ epub_parser.rs         # zip + quick-xml EPUB parsing, asset inlining
│     ├─ bible.rs               # Bible-specific chapter/verse HTML + TOC
│     ├─ embedded_library.rs    # generated: embeds embedded_books at compile time
│     └─ commands.rs            # Tauri commands: library/import/reader/progress/
│                               # bookmarks/highlights/notes/search/settings
├─ scripts/generate-icons.mjs        # dependency-free PNG/ICO compass icon generator
├─ scripts/generate_embedded_library.py  # regenerates embedded_library.rs
└─ .github/workflows/build.yml       # CI: cargo test + Windows (NSIS/MSI) and Linux installers
```

## Notes & limitations

- EPUBs are parsed directly (`zip` + `quick-xml`); DRM-protected files are not supported.
- Cover images and chapter assets are served from the app data dir; covers use Tauri's asset protocol, in-chapter images are inlined as data URIs by Rust.
- Category names are fixed: `EGW Library`, `Devotionals`, `Biographies`, `Bibles`. Books in the `Bibles` category get special handling in `bible.rs` (one `<p>` per verse with a `data-verse` number, book/chapter/verse TOC).
- Highlights are stored as **text + ordinal**, not DOM ranges: `highlightMarks.ts` re-finds each string in the rendered page (whitespace-normalized, case-insensitive, longest match first) and wraps it in `<mark>` per text node. Overlapping matches and whitespace-only stretches are skipped, so a highlight survives re-renders and theme changes.
- The search index is built lazily on the first search and rebuilt when its version stamp (`search_fts_version`) changes — first search on a fresh library can take a moment.
- The bundled library lives in `src-tauri/embedded_books/`; after adding or renaming a book, regenerate `embedded_library.rs` with `python scripts/generate_embedded_library.py`.
