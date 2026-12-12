import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { BibleTocBook, BookWithProgress } from "../../types";

/**
 * Bibles open here rather than straight into Genesis 1: choose the book, then
 * the chapter, and only then does the reader mount and load any text. A Bible
 * that already has saved progress never reaches this screen — the reader
 * resumes where it left off instead.
 */
export function BiblePicker({ book, onPick, onBack }: {
  book: BookWithProgress;
  /** Called with the flat chapter index the reader should open at. */
  onPick: (chapterIndex: number) => void;
  onBack: () => void;
}) {
  const [toc, setToc] = useState<BibleTocBook[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  // The book whose chapters are shown; null = the book list.
  const [open, setOpen] = useState<BibleTocBook | null>(null);

  useEffect(() => {
    let stale = false;
    invoke<BibleTocBook[]>("get_bible_toc", { bookId: book.id })
      .then((t) => { if (!stale) setToc(t); })
      .catch((e) => { if (!stale) { setError(String(e)); setToc([]); } });
    return () => { stale = true; };
  }, [book.id]);

  const loading = toc === null && error === null;

  return (
    <div className="h-full overflow-y-auto" style={{ background: "var(--bg)" }}>
      {/* Three equal columns: back button left, title dead centre, empty spacer
          right. A plain flex row leaves the title sitting next to the button
          instead of centred in the bar. */}
      <header
        className="sticky top-0 z-10 grid items-center gap-2 px-4 py-4"
        style={{ background: "var(--bg-elevated)", borderBottom: "1px solid var(--border)", gridTemplateColumns: "1fr auto 1fr" }}
      >
        <button
          onClick={() => (open ? setOpen(null) : onBack())}
          className="justify-self-start text-sm px-2 py-1 rounded transition-opacity hover:opacity-70"
          style={{ color: "var(--text-muted)" }}
        >
          ← {open ? "All books" : "Library"}
        </button>
        <div className="min-w-0 text-center">
          <h1 className="text-base font-semibold truncate" style={{ color: "var(--text)" }}>
            {book.title}
          </h1>
          <p className="text-xs truncate" style={{ color: "var(--text-muted)" }}>
            {open ? `${open.name} — choose a chapter` : "Choose a book to start reading"}
          </p>
        </div>
        <span aria-hidden="true" />
      </header>

      <div className="px-6 py-5">
        {loading && (
          <p className="text-sm py-10 text-center" style={{ color: "var(--text-muted)" }}>
            Loading…
          </p>
        )}
        {error && (
          <p className="text-sm py-10 text-center" style={{ color: "var(--text-muted)" }}>
            Could not open this Bible: {error}
          </p>
        )}

        {/* The sixtieth-and-first screen: the books themselves. */}
        {toc && !open && (
          <div className="grid gap-2" style={{ gridTemplateColumns: "repeat(auto-fill, minmax(170px, 1fr))" }}>
            {toc.map((b) => (
              <button
                key={b.no}
                onClick={() => setOpen(b)}
                className="text-left px-3 py-2 rounded-lg transition-opacity hover:opacity-70"
                style={{ background: "var(--surface)", border: "1px solid var(--border)" }}
              >
                <span className="block text-sm font-medium" style={{ color: "var(--text)" }}>
                  {b.name}
                </span>
                <span className="block text-xs mt-0.5" style={{ color: "var(--text-muted)" }}>
                  {b.chapters.length} {b.chapters.length === 1 ? "chapter" : "chapters"}
                </span>
              </button>
            ))}
          </div>
        )}

        {/* Chapters of the chosen book. */}
        {toc && open && (
          <div className="grid gap-2" style={{ gridTemplateColumns: "repeat(auto-fill, minmax(64px, 1fr))" }}>
            {open.chapters.map((c) => (
              <button
                key={c.index}
                onClick={() => onPick(c.index)}
                title={`${c.verse_count} verses`}
                className="px-2 py-2 rounded-lg transition-opacity hover:opacity-70"
                style={{ background: "var(--surface)", border: "1px solid var(--border)" }}
              >
                <span className="block text-sm text-center" style={{ color: "var(--text)" }}>
                  {c.chapter_no}
                </span>
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
