import { useEffect, useCallback, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { invokeSerial } from "./ipc";
import { LibraryView } from "./components/Library/LibraryView";
import { ReaderView } from "./components/Reader/ReaderView";
import { BiblePicker } from "./components/Reader/BiblePicker";
import type { BookWithProgress, Category, ReadingProgress } from "./types";
import { CATEGORIES } from "./types";

// Remember which book was last opened so the library can offer a
// "Continue reading" card. Persisted via the settings KV.
function rememberLastRead(book: BookWithProgress) {
  invokeSerial("set_setting", { key: "lastBookId", value: String(book.id) }).catch(() => {});
}

export default function App() {
  const [openBook, setOpenBook] = useState<BookWithProgress | null>(null);
  // When set, the reader opens at this chapter instead of the saved position.
  const [initialChapter, setInitialChapter] = useState<number | null>(null);
  // Lifted books state — persists across unmount/remount when navigating to/from reader.
  const [books, setBooks] = useState<BookWithProgress[]>([]);
  // A Bible clicked from the shelf waits here for its book and chapter to be
  // chosen. Never shown when saved progress exists (resume instead), or when a
  // search result asked for one specific chapter.
  const [biblePick, setBiblePick] = useState<BookWithProgress | null>(null);

  // The visible category lives here rather than in LibraryView so it survives a
  // trip into the reader: LibraryView unmounts on open, and if the filter lived
  // there it would reset to the default and flash "EGW Library" before the
  // saved value was read back from settings. Loaded once, kept for the session.
  const [filter, setFilter] = useState<Category>("EGW Library");
  useEffect(() => {
    invoke<string>("get_setting", { key: "lastFilter" })
      .then((saved: string) => {
        if (CATEGORIES.includes(saved as Category)) setFilter(saved as Category);
      })
      .catch(() => {});
  }, []);
  const changeFilter = useCallback((c: Category) => {
    setFilter(c);
    invokeSerial("set_setting", { key: "lastFilter", value: c }).catch(() => {});
  }, []);

  // Opening from the shelf. Bibles have real internal structure, so a fresh one
  // goes to the book/chapter picker rather than straight into Genesis 1; one that
  // already has saved progress resumes where reading stopped.
  const openFromShelf = useCallback(async (b: BookWithProgress) => {
    setInitialChapter(null);
    rememberLastRead(b);
    if (b.category !== "Bibles") { setOpenBook(b); return; }
    const progress = await invoke<ReadingProgress | null>("get_progress", { bookId: b.id }).catch(() => null);
    if (progress) setOpenBook(b);
    else setBiblePick(b);
  }, []);

  const loadBooks = useCallback(async () => {
    try {
      const rows: BookWithProgress[] = await invoke("list_books");
      setBooks(rows);
    } catch (e) {
      console.error("failed to list books", e);
    }
  }, []);

  // First launch sets up the bundled library in the background. Show a notice
  // while it runs and load the books once it reports ready.
  // null = not known yet: render nothing, so the library does not mount (and
  // queue DB calls behind the seed) or flash empty before we know.
  const [seeding, setSeeding] = useState<boolean | null>(null);
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    let ready = false;
    (async () => {
      // Subscribe before asking, so a finish in between is not missed.
      const off = await listen("library-ready", () => {
        ready = true;
        setSeeding(false);
        void loadBooks();
      });
      if (disposed) { off(); return; }
      unlisten = off;
      const busy = await invoke<boolean>("library_seeding").catch(() => false);
      // The event may have arrived while we were asking; it wins.
      if (disposed || ready) return;
      setSeeding(busy);
      if (!busy) void loadBooks();
    })();
    return () => { disposed = true; unlisten?.(); };
  }, [loadBooks]);

  // The full-text index finishes after the books are on disk (phase 2 of first
  // launch), so search can briefly return nothing while it catches up.
  const [searchReady, setSearchReady] = useState(true);
  useEffect(() => {
    let disposed = false;
    let off: (() => void) | undefined;
    void (async () => {
      const ready = await invoke<boolean>("search_ready").catch(() => true);
      if (!disposed) setSearchReady(ready);
      if (disposed) return;
      const un = await listen("search-ready", () => setSearchReady(true));
      if (disposed) un(); else off = un;
    })();
    return () => { disposed = true; off?.(); };
  }, []);

  if (seeding === null) return null;
  if (seeding) {
    return (
      <div className="h-full flex flex-col items-center justify-center gap-3" style={{ color: "var(--text-muted)" }}>
        <span className="inline-block h-6 w-6 animate-spin rounded-full border-2 border-t-transparent" style={{ borderColor: "var(--accent)" }} />
        <p className="text-sm">Setting up your library…</p>
        <p className="text-xs opacity-70">This happens only on first launch.</p>
      </div>
    );
  }

  if (biblePick) {
    return (
      <BiblePicker
        book={biblePick}
        onPick={(chapterIndex) => {
          setInitialChapter(chapterIndex);
          setOpenBook(biblePick);
          setBiblePick(null);
        }}
        onBack={() => setBiblePick(null)}
      />
    );
  }

  return openBook ? (
    <ReaderView
      book={openBook}
      initialChapter={initialChapter}
      onBack={() => { loadBooks(); setOpenBook(null); setInitialChapter(null); }}
    />
  ) : (
    <LibraryView
      books={books}
      filter={filter}
      onFilterChange={changeFilter}
      onBookChanged={loadBooks}
      onOpenBook={openFromShelf}
      onOpenAt={(b, ch) => { setInitialChapter(ch); setOpenBook(b); rememberLastRead(b); }}
      searchReady={searchReady}
    />
  );
}
