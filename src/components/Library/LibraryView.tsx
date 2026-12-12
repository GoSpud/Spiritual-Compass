import { useEffect, useMemo, useRef, useState, type CSSProperties, type RefObject } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import type { BookWithProgress, Category, SearchHit, DailyVerse, ImportReport } from "../../types";
import { CATEGORIES, MAX_TEXT_SEARCH_HITS, categoryLabel } from "../../types";
import { BookCard } from "./BookCard";
import { ImportDialog } from "./ImportDialog";
import { useTheme } from "../../theme/ThemeProvider";

type Filter = Category;

const FILTERS: Filter[] = [...CATEGORIES];

const FILTER_ICONS: Record<Filter, string> = {
  "EGW Library": "📖",
  "Devotionals": "🕯️",
  "Biographies": "👤",
  "Bibles": "✝️",
};

// Shelf geometry, kept in step with the CSS in index.css.
//
// The number of books on a plank used to be a fixed 6 and each book was sized
// from the *viewport* (13.5vw). That is wrong twice over: the sidebar takes a
// fixed 256px off the front of the shelf, so a width measured from the whole
// window always overshoots, and because the sidebar keeps its size while the
// window shrinks it eats a bigger share each time — so the shelf overflowed by
// 85px on a 1280 window and by 155px on a 900 one. Books now fit the space the
// shelf actually has, and the count adapts to it instead of being pinned.
const SHELF_GAP = 14;
const SHELF_MIN_BOOK = 104; // a cover narrower than this stops being readable
const SHELF_MAX_COLS = 6;
// Two more measurements the old count left out, both of which it treated as
// though they were not there: the measuring wrapper's own px-6 padding, and the
// row's 6px each side. Together they are 60px of room the books do not get,
// which is enough to pick one column too many and squeeze every cover below
// SHELF_MIN_BOOK. The plank is also capped and centred, and the books inherit
// that cap rather than the width of whatever holds it.
const SHELF_ROW_PAD = 12;
const SHELF_MAX_SECTION = 1240;

/** Content-box width — the basis ResizeObserver reports, padding excluded. */
function contentWidth(el: HTMLElement): number {
  const s = getComputedStyle(el);
  return el.clientWidth - parseFloat(s.paddingLeft || "0") - parseFloat(s.paddingRight || "0");
}

/** How many books fit on one plank, measured from the shelf's own width. */
function useShelfColumns(ref: RefObject<HTMLElement | null>): number {
  const [cols, setCols] = useState(SHELF_MAX_COLS);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = (w: number) => {
      // clientWidth includes the element's own padding; ResizeObserver's
      // contentRect excludes it. Measuring one on mount and the other on
      // resize gave two different answers for the same element, so the shelf
      // was chunked for one count and drawn for another until something
      // resized it. Both now measure the content box.
      // A zero reading means nothing has been laid out yet.
      const outer = w > 0 ? w : window.innerWidth;
      const shelf = Math.min(outer, SHELF_MAX_SECTION) - SHELF_ROW_PAD;
      // Largest count whose books still clear the minimum width.
      const fit = Math.floor((shelf + SHELF_GAP) / (SHELF_MIN_BOOK + SHELF_GAP));
      setCols(Math.max(1, Math.min(SHELF_MAX_COLS, fit)));
    };
    measure(contentWidth(el));
    const ro = new ResizeObserver((entries) => {
      for (const e of entries) measure(e.contentRect.width);
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref]);
  return cols;
}

export function LibraryView({ books, filter, onFilterChange, onBookChanged, onOpenBook, onOpenAt, searchReady }: {
  books: BookWithProgress[];
  /** The visible category — owned by App so it survives a trip into the reader. */
  filter: Filter;
  onFilterChange: (f: Filter) => void;
  onBookChanged: () => void;
  onOpenBook: (b: BookWithProgress) => void;
  onOpenAt?: (b: BookWithProgress, chapterIndex: number) => void;
  /** False while the background full-text index is still being built. */
  searchReady?: boolean;
}) {
  const { theme, setTheme } = useTheme();
  const [search, setSearch] = useState("");
  const [importing, setImporting] = useState(false);
  // Files the last import could not add, shown until dismissed.
  const [importFailures, setImportFailures] = useState<ImportReport["failed"]>([]);

  // Import flow: after picking files we ask which category they go into first.
  const [pendingPaths, setPendingPaths] = useState<string[] | null>(null);
  const [pickCategory, setPickCategory] = useState<Category>("EGW Library");

  // Full-text search results (null = not currently searching).
  const [hits, setHits] = useState<SearchHit[] | null>(null);
  // Search result cache (query -> results) to avoid repeated backend calls.
  const searchCacheRef = useRef<Map<string, SearchHit[]>>(new Map());
  // Bumped whenever the library changes, so cached (now stale) results are
  // dropped and the current query is re-run against the new books.
  const [searchEpoch, setSearchEpoch] = useState(0);
  // Keyboard navigation for book cards.
  const [focusedBookId, setFocusedBookId] = useState<number | null>(null);


  // Today's daily verse (from the backend deterministic pick).
  const [daily, setDaily] = useState<DailyVerse | null>(null);

  const isSearching = search.trim().length > 0;

  // Search results replace the shelves in the same scrolling panel, so scroll
  // back to the top when they take over (and when the shelves come back).
  const mainRef = useRef<HTMLElement>(null);
  useEffect(() => { mainRef.current?.scrollTo({ top: 0 }); }, [isSearching]);

  // The element whose width decides how many books fit on a plank.
  const shelfRef = useRef<HTMLDivElement>(null);
  const cols = useShelfColumns(shelfRef);

  // Fetch today's daily verse once on mount.
  useEffect(() => {
    invoke<DailyVerse | null>("daily_verse")
      .then(setDaily)
      .catch(() => setDaily(null));
  }, []);

  // Imports and deletes change what search can return, so drop the cached
  // results and re-run whatever is currently typed. The same applies when the
  // background index finishes: results cached before it was ready are partial.
  useEffect(() => {
    searchCacheRef.current.clear();
    setSearchEpoch((n) => n + 1);
  }, [books, searchReady]);

  // Run full-text search as the user types (debounced). The delay only batches
  // keystrokes - a query itself answers in milliseconds off the full-text index.
  useEffect(() => {
    if (!isSearching) { setHits(null); return; }
    const q = search.trim();
    let cancelled = false;
    const t = setTimeout(async () => {
      try {
        const cached = searchCacheRef.current.get(q);
        if (cached) { if (!cancelled) setHits(cached); return; }
        const res: SearchHit[] = await invoke("search_books", { query: q });
        searchCacheRef.current.set(q, res);
        if (!cancelled) setHits(res);
      } catch (e) {
        console.error("search failed", e);
        if (!cancelled) setHits([]);
      }
    }, 220);
    return () => { cancelled = true; clearTimeout(t); };
  }, [search, isSearching, searchEpoch]);

  const visible = useMemo(
    () => books.filter((b) => b.category === filter),
    [books, filter],
  );

  // Chunk the visible books into shelf rows (one row per wooden plank).
  const shelfRows = useMemo(() => {
    const rows: BookWithProgress[][] = [];
    for (let i = 0; i < visible.length; i += cols) {
      rows.push(visible.slice(i, i + cols));
    }
    return rows;
  }, [visible, cols]);

  // Keyboard navigation: arrow keys move focus between books, Enter opens, Escape clears search.
  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape" && search) { setSearch(""); return; }
      if (e.key !== "ArrowDown" && e.key !== "ArrowUp" && e.key !== "Enter") return;
      const tag = document.activeElement?.tagName;
      if (tag === "INPUT" || tag === "TEXTAREA") return;
      const allIds = visible.map(b => b.id);
      if (!allIds.length) return;
      e.preventDefault();
      if (e.key === "ArrowDown") {
        const idx = allIds.indexOf(focusedBookId ?? -1);
        setFocusedBookId(allIds[Math.min(idx + 1, allIds.length - 1)]);
      } else if (e.key === "ArrowUp") {
        const idx = allIds.indexOf(focusedBookId ?? 0);
        setFocusedBookId(allIds[Math.max(idx - 1, 0)]);
      } else if (e.key === "Enter" && focusedBookId != null) {
        const book = books.find(b => b.id === focusedBookId);
        if (book) onOpenBook(book);
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [visible, books, focusedBookId, search, onOpenBook]);

  async function pickFiles() {
    const selected: string | string[] | null = await open({
      multiple: true,
      filters: [{ name: "EPUB", extensions: ["epub"] }],
    });
    if (!selected) return;
    setPendingPaths(Array.isArray(selected) ? selected : [selected]);
  }

  async function confirmImport() {
    if (!pendingPaths) return;
    try {
      setImporting(true);
      const report: ImportReport = await invoke("import_epubs", { paths: pendingPaths, category: pickCategory });
      setImportFailures(report.failed);
      await onBookChanged();
      // Jump to the chosen category so the user sees their books land there.
      onFilterChange(pickCategory);
    } catch (e) {
      console.error("import failed", e);
      setImportFailures(pendingPaths.map((path) => ({ path, error: String(e) })));
    } finally {
      setImporting(false);
      setPendingPaths(null);
    }
  }

  function cancelImport() { setPendingPaths(null); }

  return (
    <div className="flex h-full">
      {/* Sidebar */}
      <aside className="library-sidebar shrink-0 border-r themed-surface flex flex-col" style={{ borderColor: "var(--border)" }}>
        <div className="p-4 space-y-2">
          <div className="px-2 text-[11px] font-semibold uppercase tracking-wider opacity-50">
            Categories
          </div>
          {FILTERS.map((f) => (
            <button
              key={f}
              onClick={() => onFilterChange(f)}
              className={`filter-btn ${filter === f ? "is-active" : ""}`}
              aria-pressed={filter === f}
            >
              <span className="filter-icon" aria-hidden="true">{FILTER_ICONS[f]}</span>
              <span className="flex-1">{categoryLabel(f)}</span>
              {filter === f && <span className="filter-chevron" aria-hidden="true">›</span>}
            </button>
          ))}
        </div>

        <div className="px-4 pb-6">
          <input
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Search books…"
            className="w-full rounded-lg px-3 py-2 text-sm outline-none border themed-surface"
            style={{ borderColor: "var(--border)", background: "var(--bg-elevated)" }}
          />
        </div>

        <footer className="mt-auto px-4 pb-4 pt-6 shrink-0">
          <button
            onClick={() => { const themes = ["light", "dark", "reading"] as const; setTheme(themes[(themes.indexOf(theme) + 1) % 3]!); }}
            className="rounded-lg px-3 py-1.5 text-xs font-medium transition-opacity hover:opacity-80"
            style={{ background: "var(--accent-soft)", color: "var(--accent)" }}
            title="Cycle theme (Light / Dark / Reading)"
          >
            {theme === "light" ? "☀ Light" : theme === "dark" ? "🌙 Dark" : "📜 Reading"}
          </button>
        </footer>
      </aside>

      {/* Main */}
      <main className="flex-1 overflow-y-auto" ref={mainRef}>
        <header className="sticky top-0 z-10 flex items-center justify-between px-6 py-4 themed-surface" style={{ background: "var(--bg)" }}>
          <h1 className="text-lg font-semibold">{categoryLabel(filter)}</h1>
          <button
            onClick={pickFiles}
            disabled={importing || pendingPaths !== null}
            className="rounded-lg px-4 py-2 text-sm font-medium transition-opacity disabled:opacity-50"
            style={{ background: "var(--accent)", color: "#1c1a17" }}
          >
            {importing ? "Importing…" : "Import EPUB"}
          </button>
        </header>

        {importFailures.length > 0 && (
          <div role="alert" className="mx-6 mb-3 rounded-lg px-4 py-3 text-sm flex items-start justify-between gap-4"
               style={{ background: "var(--accent-soft)", border: "1px solid var(--border)" }}>
            <div className="min-w-0">
              <p className="font-medium">
                Could not import {importFailures.length} {importFailures.length === 1 ? "file" : "files"}:
              </p>
              <ul className="mt-1 space-y-0.5" style={{ color: "var(--text-muted)" }}>
                {importFailures.map((f) => (
                  <li key={f.path} className="truncate" title={f.path}>
                    {f.path.split(/[\\/]/).pop()} — {f.error}
                  </li>
                ))}
              </ul>
            </div>
            <button onClick={() => setImportFailures([])} className="shrink-0 hover:opacity-80" aria-label="Dismiss">✕</button>
          </div>
        )}

        <div className="px-6 pb-2" ref={shelfRef}>
          {!isSearching && daily && (() => {
            const dvBook = books.find((b) => b.id === daily.book_id);
            if (!dvBook) return null;
            return (
              <button
                onClick={() => (onOpenAt ? onOpenAt(dvBook, daily.chapter_index) : onOpenBook(dvBook))}
                className="devotion-card themed-surface"
                title={`Today's verse — ${daily.book_name} ${daily.chapter_no}:${daily.verse_number}`}
              >
                <span className="devotion-card-icon" aria-hidden="true">✝️</span>
                <span className="devotion-card-body">
                  <span className="devotion-card-eyebrow">Daily verse</span>
                  <span className="devotion-card-text">{daily.text}</span>
                  <span className="devotion-card-ref">
                    {daily.book_name} {daily.chapter_no}:{daily.verse_number} — {daily.book_title}
                  </span>
                </span>
              </button>
            );
          })()}
          {isSearching ? (
            hits === null ? (
              <p className="text-sm py-10 text-center" style={{ color: "var(--text-muted)" }}>Searching…</p>
            ) : hits.length === 0 ? (
              searchReady === false ? (
                // On first launch the index is still being built in the background;
                // an empty list here is not "nothing found", so say what is happening.
                <p className="text-sm py-10 text-center" style={{ color: "var(--text-muted)" }}>
                  Search is still getting ready — this only happens once, right after install.
                </p>
              ) : (
                <EmptyState filter={filter} onImport={pickFiles} noResults={search.trim()} />
              )
            ) : (
              <>
                <SearchSummary hits={hits} query={search.trim()} />
                <SearchResults hits={hits} books={books} onOpenAt={(b, ch) => onOpenAt?.(b, ch)} onOpenBook={onOpenBook} />
              </>
            )
          ) : visible.length === 0 ? (
            <EmptyState filter={filter} onImport={pickFiles} />
          ) : (
            <div className="space-y-7 pb-8">
              {shelfRows.map((row, i) => (
                <section
                  key={i}
                  className={row.length < cols ? "shelf-section is-short" : "shelf-section"}
                  style={{ "--shelf-cols": cols } as CSSProperties}
                >
                  <div className="shelf-row">
                    {row.map((b) => (
                      <BookCard key={b.id} book={b} onOpen={() => onOpenBook(b)} onDeleted={onBookChanged} isFocused={focusedBookId === b.id} onFocus={() => setFocusedBookId(b.id)} />
                    ))}
                  </div>
                  <div className="shelf-plank" aria-hidden="true" />
                  <div className="shelf-captions">
                    {row.map((b) => (
                      <p key={b.id} className="shelf-caption" title={b.title}>{b.title}</p>
                    ))}
                  </div>
                </section>
              ))}
            </div>
          )}
        </div>
      </main>

      {pendingPaths !== null ? (
        <CategoryPicker
          count={pendingPaths.length}
          category={pickCategory}
          setCategory={setPickCategory}
          onConfirm={confirmImport}
          onCancel={cancelImport}
        />
      ) : importing && <ImportDialog />}
    </div>
  );
}

function CategoryPicker({ count, category, setCategory, onConfirm, onCancel }: {
  count: number;
  category: Category;
  setCategory: (c: Category) => void;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center" style={{ background: "rgba(0,0,0,0.35)" }}>
      <div
        className="rounded-xl px-6 py-5 themed-surface w-[24rem]"
        style={{ background: "var(--bg-elevated)", border: "1px solid var(--border)", boxShadow: "var(--shadow)" }}
      >
        <p className="text-sm font-medium mb-3">
          {count === 1 ? "Where should this book go?" : `Where should these ${count} books go?`}
        </p>
        <div className="space-y-1.5 mb-4">
          {CATEGORIES.map((c) => (
            <button
              key={c}
              onClick={() => setCategory(c)}
              className={`w-full text-left px-3 py-2 rounded-lg text-sm transition-colors ${
                category === c ? "font-medium" : "hover:bg-black/5 dark:hover:bg-white/10"
              }`}
              style={category === c ? { background: "var(--accent-soft)", color: "var(--accent)" } : undefined}
            >
              {categoryLabel(c)}
            </button>
          ))}
        </div>
        <div className="flex gap-2 justify-end">
          <button onClick={onCancel} className="rounded-lg px-3 py-1.5 text-sm" style={{ background: "var(--bg)" }}>
            Cancel
          </button>
          <button
            onClick={onConfirm}
            className="rounded-lg px-4 py-1.5 text-sm font-medium"
            style={{ background: "var(--accent)", color: "#1c1a17" }}
          >
            Import into {categoryLabel(category)}
          </button>
        </div>
      </div>
    </div>
  );
}

function EmptyState({ filter, onImport, noResults }: { filter: Filter; onImport: () => void; noResults?: string }) {
  const label = categoryLabel(filter).toLowerCase();
  if (noResults) {
    return (
      <div className="flex flex-col items-center justify-center py-24 text-center">
        <div className="mb-4 text-5xl opacity-60">🔎</div>
        <p className="text-base mb-1">No matches for “{noResults}”.</p>
        <p className="text-sm" style={{ color: "var(--text-muted)" }}>
          We searched titles, authors, and the full text of every book.
        </p>
      </div>
    );
  }
  return (
    <div className="flex flex-col items-center justify-center py-24 text-center">
      <div className="mb-4 text-5xl opacity-60">📖</div>
      <p className="text-base mb-1">No {label} yet.</p>
      <p className="text-sm mb-6" style={{ color: "var(--text-muted)" }}>
        Import an .epub to get started.
      </p>
      <button
        onClick={onImport}
        className="rounded-lg px-4 py-2 text-sm font-medium"
        style={{ background: "var(--accent)", color: "#1c1a17" }}
      >
        Import EPUB
      </button>
    </div>
  );
}

/** How many books a search found, and whether the passage list was cut short. */
function SearchSummary({ hits, query }: { hits: SearchHit[]; query: string }) {
  const bookCount = new Set(hits.map((h) => h.book_id)).size;
  const passageCount = hits.filter((h) => h.matchType === "text").length;
  return (
    <p className="search-summary">
      {bookCount} {bookCount === 1 ? "book" : "books"} match “{query}”
      {passageCount >= MAX_TEXT_SEARCH_HITS
        ? ` · showing the ${MAX_TEXT_SEARCH_HITS} books with the closest passages`
        : ""}
    </p>
  );
}

function SearchResults({ hits, books, onOpenAt, onOpenBook }: {
  hits: SearchHit[];
  books: BookWithProgress[];
  onOpenAt?: (b: BookWithProgress, chapterIndex: number) => void;
  onOpenBook: (b: BookWithProgress) => void;
}) {
  // Group hits by book so a single book with several match types shows once.
  const byBook = new Map<number, SearchHit[]>();
  for (const h of hits) {
    if (!byBook.has(h.book_id)) byBook.set(h.book_id, []);
    byBook.get(h.book_id)!.push(h);
  }

  return (
    <div className="space-y-3">
      {[...byBook.entries()].map(([bookId, bookHits]) => {
        // A hit carries its own title/author/category, so the row still renders
        // if the book list hasn't arrived (or no longer has that book). Only
        // opening the book needs the full record, which has the file path.
        const book = books.find((b) => b.id === bookId);
        // Prefer a text hit so clicking can jump to the matching chapter.
        const textHit = bookHits.find((h) => h.matchType === "text");
        const first = bookHits[0];
        const title = book?.title ?? first.title;
        const author = book?.author ?? first.author;
        const category = book?.category ?? first.category;
        return (
          <button
            key={bookId}
            onClick={() => book && (textHit && onOpenAt ? onOpenAt(book, textHit.chapterIndex) : onOpenBook(book))}
            disabled={!book}
            title={book ? undefined : "Still loading this book — try again in a moment"}
            className="search-result"
          >
            <div className="search-result-head">
              <p className="search-result-title truncate">
                {first.matchType === "title"
                  ? <span dangerouslySetInnerHTML={{ __html: first.snippet }} />
                  : title}
              </p>
              <span className="search-result-tag">
                {first.matchType === "text" ? "in text" : first.matchType}
              </span>
            </div>
            <p className="search-result-meta truncate">
              {first.matchType === "author"
                ? <span dangerouslySetInnerHTML={{ __html: first.snippet }} />
                : author || "Unknown author"}
              {" · "}{categoryLabel(category)}
            </p>
            {textHit && (
              <p className="search-result-snippet"
                 dangerouslySetInnerHTML={{ __html: textHit.snippet }} />
            )}
          </button>
        );
      })}
    </div>
  );
}
