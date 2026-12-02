import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { invokeSerial } from "../../ipc";
import { open } from "@tauri-apps/plugin-dialog";
import type { BookWithProgress, Category, SearchHit, DailyVerse, ImportReport } from "../../types";
import { CATEGORIES, categoryLabel } from "../../types";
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

// Books per shelf row — each row is rendered as books standing on a plank.
const PER_SHELF = 6;

export function LibraryView({ books, onBookChanged, onOpenBook, onOpenAt }: {
  books: BookWithProgress[];
  onBookChanged: () => void;
  onOpenBook: (b: BookWithProgress) => void;
  onOpenAt?: (b: BookWithProgress, chapterIndex: number) => void;
}) {
  const { theme, setTheme } = useTheme();
  const [filter, setFilter] = useState<Filter>(() => "EGW Library");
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
  // Keyboard navigation for book cards.
  const [focusedBookId, setFocusedBookId] = useState<number | null>(null);


  // Today's daily verse (from the backend deterministic pick).
  const [daily, setDaily] = useState<DailyVerse | null>(null);

  const isSearching = search.trim().length > 0;

  // Restore last-used category filter from settings.
  useEffect(() => {
    invoke<string>("get_setting", { key: "lastFilter" })
      .then((saved: string) => {
        if (CATEGORIES.includes(saved as Filter)) setFilter(saved as Filter);
      })
      .catch(() => {});
  }, []);

  // Persist category filter whenever it changes (skip the initial mount
  // so we don't overwrite the saved value with the default "EGW Library").
  const hasLoaded = useRef(false);

  useEffect(() => {
    if (hasLoaded.current) {
      invokeSerial("set_setting", { key: "lastFilter", value: filter }).catch(() => {});
    } else {
      hasLoaded.current = true;
    }
  }, [filter]);

  // Fetch today's daily verse once on mount.
  useEffect(() => {
    invoke<DailyVerse | null>("daily_verse")
      .then(setDaily)
      .catch(() => setDaily(null));
  }, []);

  // Run full-text search as the user types (debounced).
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
    }, 400);
    return () => { cancelled = true; clearTimeout(t); };
  }, [search, isSearching]);

  const visible = useMemo(
    () => books.filter((b) => b.category === filter),
    [books, filter],
  );

  // Chunk the visible books into shelf rows (one row per wooden plank).
  const shelfRows = useMemo(() => {
    const rows: BookWithProgress[][] = [];
    for (let i = 0; i < visible.length; i += PER_SHELF) {
      rows.push(visible.slice(i, i + PER_SHELF));
    }
    return rows;
  }, [visible]);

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
      setFilter(pickCategory);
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
      <aside className="w-64 shrink-0 border-r themed-surface flex flex-col" style={{ borderColor: "var(--border)" }}>
        <div className="p-4 space-y-2">
          <div className="px-2 text-[11px] font-semibold uppercase tracking-wider opacity-50">
            Categories
          </div>
          {FILTERS.map((f) => (
            <button
              key={f}
              onClick={() => setFilter(f)}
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
      <main className="flex-1 overflow-y-auto">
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

        <div className="px-6 pb-2">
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
              <EmptyState filter={filter} onImport={pickFiles} noResults={search.trim()} />
            ) : (
              <SearchResults hits={hits} books={books} onOpenAt={(b, ch) => onOpenAt?.(b, ch)} onOpenBook={onOpenBook} />
            )
          ) : visible.length === 0 ? (
            <EmptyState filter={filter} onImport={pickFiles} />
          ) : (
            <div className="space-y-7 pb-8">
              {shelfRows.map((row, i) => (
                <section
                  key={i}
                  className={row.length < PER_SHELF ? "shelf-section is-short" : "shelf-section"}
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
        const book = books.find((b) => b.id === bookId);
        if (!book) return null;
        // Prefer a text hit so we can jump to the matching chapter.
        const textHit = bookHits.find((h) => h.matchType === "text");
        const first = bookHits[0];
        return (
          <button
            key={bookId}
            onClick={() => onOpenAt && textHit ? onOpenAt(book, textHit.chapterIndex) : onOpenBook(book)}
            className="w-full text-left rounded-xl p-4 themed-surface transition-colors hover:bg-black/5 dark:hover:bg-white/10"
            style={{ background: "var(--surface)", border: "1px solid var(--border)" }}
          >
            <div className="flex items-center justify-between gap-3">
              <p className="text-sm font-medium truncate">{book.title}</p>
              <span
                className="shrink-0 text-[10px] px-1.5 py-0.5 rounded font-medium"
                style={{ background: "var(--accent-soft)", color: "var(--accent)" }}
              >
                {first.matchType === "text" ? "in text" : first.matchType}
              </span>
            </div>
            <p className="mt-1.5 text-sm leading-relaxed line-clamp-3" style={{ color: "var(--text-muted)" }}
               dangerouslySetInnerHTML={{ __html: first.snippet }} />
          </button>
        );
      })}
    </div>
  );
}
