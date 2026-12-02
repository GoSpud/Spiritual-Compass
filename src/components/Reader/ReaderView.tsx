import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { invokeSerial } from "../../ipc";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { BookWithProgress, ReadingProgress } from "../../types";
import { useTheme } from "../../theme/ThemeProvider";
import { TEXT_COLOR_ORDER } from "../../theme/ThemeProvider";
import type { ThemeName } from "../../theme/ThemeProvider";
import { BookmarkDrawer } from "./BookmarkDrawer";
import { NotesDrawer } from "./NotesDrawer";
import { GoToDrawer } from "./GoToDrawer";
import type { BibleTocBook } from "./GoToDrawer";

interface ChapterInfo {
  index: number;
  title: string;
  href: string;
}

const FONT_SIZES = [14, 16, 18, 20, 22, 24];
const LINE_HEIGHTS = [1.5, 1.7, 1.9, 2.1];

export function ReaderView({ book, initialChapter, onBack }: {
  book: BookWithProgress;
  initialChapter?: number | null;
  onBack: () => void;
}) {
  const { theme, setTheme, textColor, setTextColor } = useTheme();

  const [chapters, setChapters] = useState<ChapterInfo[]>([]);
  const [chapterIndex, setChapterIndex] = useState(0);
  const [html, setHtml] = useState("");
  // Which chapter `html` belongs to. Scroll restores and jumps wait until this
  // matches `chapterIndex`, so they never measure the previous chapter's page.
  const [htmlIndex, setHtmlIndex] = useState(-1);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const cycleTextColor = () => {
    const idx = TEXT_COLOR_ORDER.indexOf(textColor);
    setTextColor(TEXT_COLOR_ORDER[(idx + 1) % TEXT_COLOR_ORDER.length]);
  };

  // Reader settings (persisted via settings table).
  const [fontSize, setFontSize] = useState(18);
  const [lineHeight, setLineHeight] = useState(1.7);

  const [bookmarksOpen, setBookmarksOpen] = useState(false);
  const [notesOpen, setNotesOpen] = useState(false);
  const [navOpen, setNavOpen] = useState(false);
  const [toc, setToc] = useState<BibleTocBook[] | null>(null);
  // Verse to scroll to once the current chapter HTML is in the DOM.
  const [pendingVerse, setPendingVerse] = useState<number | null>(null);
  // Remembered page selection (text + verse) for highlighting.
  const selectionRef = useRef<{ text: string; verse: number | null } | null>(null);
  // Scroll offset to apply once a cross-chapter jump target renders.
  // Tagged with its chapter so it is never applied to a different page.
  // `anchor` (an element id/name) wins over `off` (a 0..1 scroll fraction).
  const pendingScrollRef = useRef<{ chapter: number; off?: number; anchor?: string } | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const restoreDoneRef = useRef(false);
  // Saved position from the mount effect, applied by the restore effect once
  // the page is rendered — avoids a second get_progress round-trip.
  const pendingRestoreRef = useRef<{ chapterIndex: number; scrollOffset: number } | null>(null);

  // Drag-to-flip: a horizontal swipe turns the page (like turning a book page).
  const dragStart = useRef<{ x: number; y: number } | null>(null);
  const [dragging, setDragging] = useState(false);

  // Cache of loaded chapter HTML so a turn never waits on the backend.
  const cacheRef = useRef(new Map<number, string>());

  // Slide transition state. While a turn is in flight we render an overlay
  // "track" holding both pages side by side and slide it horizontally — one
  // rigid motion with no vertical component, like an e-reader page slide.
  const [slide, setSlide] = useState<{ dir: "next" | "prev"; outHtml: string; inHtml: string; off: number; inIndex: number } | null>(null);
  const turnBusyRef = useRef(false);

  // Load chapters + restore last position on mount.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [ch, progress, firstHtml] = await Promise.all([
          invoke<ChapterInfo[]>("get_chapters", { bookId: book.id }),
          invoke<ReadingProgress | null>("get_progress", { bookId: book.id }).catch(() => null),
          invoke<string>("get_chapter_html", { bookId: book.id, chapterIndex: 0 }).catch(() => ""),
        ]);
        console.log(`[loadProgress] book=${book.id} progress=`, progress);
        if (cancelled) return;
        setChapters(ch);
        if (firstHtml) {
          cacheRef.current.set(0, firstHtml);
          setHtml(firstHtml);
          setHtmlIndex(0);
        }

        // Bibles get the Book/Chapter/Verse navigator.
        if (book.category === "Bibles") {
          invoke<BibleTocBook[]>("get_bible_toc", { bookId: book.id })
            .then((t) => { if (!cancelled && t.length > 0) setToc(t); })
            .catch(() => {});
        }

        // A search result can ask us to open at a specific chapter.
        const start = ch.length === 0
          ? 0
          : initialChapter != null
            ? Math.min(initialChapter, ch.length - 1)
            : progress
              ? Math.min(Math.max(progress.chapter_index, 0), ch.length - 1)
              : 0;
        // Remember the saved position so the restore effect below can scroll to it.
        pendingRestoreRef.current = initialChapter != null || !progress
          ? null
          : { chapterIndex: start, scrollOffset: progress.scroll_offset };
        setChapterIndex(start);
        setLoading(false);
      } catch (e) {
        console.error(e);
        setError(String(e));
        setLoading(false);
      }
    })();
    return () => { cancelled = true; };
  }, [book.id]);

  // Mouse back button (button 4) returns to the library/menu.
  useEffect(() => {
    function onMouseDown(e: MouseEvent) {
      if (e.button === 3) leave(); // browser/mouse "back" button
    }
    window.addEventListener("mousedown", onMouseDown);
    return () => window.removeEventListener("mousedown", onMouseDown);
  }, [onBack]);

  // Keyboard: left/right arrows turn pages (but not while typing, e.g. a note).
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      const t = e.target as HTMLElement | null;
      if (t && (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.tagName === "SELECT" || t.isContentEditable)) return;
      if (e.key === "ArrowRight") {
        e.preventDefault();
        go(1);
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        go(-1);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [go]);

  // Remember page selections for highlighting (only when the selection is inside the reader).
  useEffect(() => {
    function onSelectionChange() {
      const sel = window.getSelection();
      if (!sel || sel.isCollapsed) return;
      const text = sel.toString().trim();
      if (!text) return;
      if (!scrollRef.current?.contains(sel.anchorNode)) return;
      let verse: number | null = null;
      let node: Node | null = sel.anchorNode;
      while (node) {
        if (node instanceof Element) {
          const v = node.closest("[data-verse]");
          if (v) {
            verse = Number(v.getAttribute("data-verse"));
            break;
          }
        }
        node = node.parentNode;
      }
      selectionRef.current = { text, verse };
    }
    document.addEventListener("selectionchange", onSelectionChange);
    return () => document.removeEventListener("selectionchange", onSelectionChange);
  }, []);

  // Forget any remembered selection when the chapter changes.
  useEffect(() => {
    selectionRef.current = null;
  }, [chapterIndex]);

  // Load chapter HTML whenever the index changes (served from cache when possible).
  useEffect(() => {
    if (chapters.length === 0 || chapterIndex < 0 || chapterIndex >= chapters.length) return;
    let cancelled = false;
    const cached = cacheRef.current.get(chapterIndex);
    if (cached != null) {
      setHtml(cached);
      setHtmlIndex(chapterIndex);
      setError(null);
      setLoading(false);
      preloadNeighbors(chapterIndex);
      return;
    }
    setLoading(true);
    invoke<string>("get_chapter_html", { bookId: book.id, chapterIndex })
      .then((h) => {
        if (cancelled) return;
        cacheRef.current.set(chapterIndex, h);
        setHtml(h);
        setHtmlIndex(chapterIndex);
        setError(null);
        preloadNeighbors(chapterIndex);
      })
      .catch((e) => { if (!cancelled) setError(String(e)); })
      .finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [book.id, chapterIndex, chapters.length]);

  // Keep adjacent pages warm so a turn never has to wait on the backend.
  function preloadNeighbors(i: number) {
    for (const j of [i - 1, i + 1]) {
      if (j >= 0 && j < chapters.length && !cacheRef.current.has(j)) {
        invoke<string>("get_chapter_html", { bookId: book.id, chapterIndex: j })
          .then((h) => { cacheRef.current.set(j, h); })
          .catch(() => {});
      }
    }
  }

  // Restore the saved scroll offset after the first chapter renders.
  const pageReady = !loading && htmlIndex === chapterIndex;
  useEffect(() => {
    if (restoreDoneRef.current || !pageReady) return;
    const restore = pendingRestoreRef.current;
    if (!restore) return;
    if (restore.chapterIndex !== chapterIndex) return;
    const el = scrollRef.current;
    if (!el) return;
    restoreDoneRef.current = true;
    const max = Math.max(0, el.scrollHeight - el.clientHeight);
    el.scrollTop = restore.scrollOffset * max;
  }, [pageReady, chapterIndex, book.id]);

  // Apply a pending cross-chapter jump offset once the target chapter renders.
  useEffect(() => {
    const pending = pendingScrollRef.current;
    if (pending == null) return;
    // The reader moved away from the jump's target before it rendered: drop it,
    // so returning to that chapter later does not reapply a stale offset.
    if (pending.chapter !== chapterIndex) { pendingScrollRef.current = null; return; }
    if (!pageReady) return;
    const el = scrollRef.current;
    if (!el) return;
    pendingScrollRef.current = null;
    if (pending.anchor != null) {
      if (!scrollToAnchor(pending.anchor)) el.scrollTop = 0;
      return;
    }
    const max = Math.max(1, el.scrollHeight - el.clientHeight);
    el.scrollTop = (pending.off ?? 0) * max;
  }, [pageReady, chapterIndex]);

  // Scroll the current page to the element a link fragment names (id, or the
  // older <a name="...">). Returns false when there is no such element.
  function scrollToAnchor(anchor: string): boolean {
    const root = scrollRef.current;
    if (!root || !anchor) return false;
    const q = CSS.escape(anchor);
    const target = root.querySelector(`[id="${q}"], a[name="${q}"]`);
    if (!target) return false;
    target.scrollIntoView({ block: "start" });
    return true;
  }

  // Book links must never navigate the app's window (there is no way back).
  // Web links open in the default browser; links to another part of the book
  // jump to that chapter and spot; anything unresolvable is ignored.
  function onContentClick(e: React.MouseEvent) {
    const a = (e.target as Element | null)?.closest?.("a[href]");
    if (!a) return;
    e.preventDefault();
    if (draggedRef.current) return; // the pointer-up of a page-turn swipe
    if (turnBusyRef.current) return; // mid-slide the click lands on the hidden old page
    const href = a.getAttribute("href") ?? "";
    if (/^(https?:|mailto:)/i.test(href)) {
      openUrl(href).catch((err) => console.error("could not open link", err));
      return;
    }
    if (/^[a-z][a-z0-9+.-]*:/i.test(href)) return; // other schemes: ignore
    const hashAt = href.indexOf("#");
    const path = hashAt >= 0 ? href.slice(0, hashAt) : href;
    const anchor = hashAt >= 0 ? safeDecode(href.slice(hashAt + 1)) : "";
    if (!path) {
      scrollToAnchor(anchor);
      return;
    }
    const target = resolveBookHref(chapters[chapterIndex]?.href ?? "", path);
    const idx = chapters.findIndex((c) => safeDecode(c.href) === target);
    if (idx < 0) return; // e.g. a front-matter page the reader does not show
    if (idx === chapterIndex) {
      if (!scrollToAnchor(anchor)) scrollRef.current?.scrollTo({ top: 0 });
      return;
    }
    pendingScrollRef.current = { chapter: idx, anchor: anchor || undefined, off: 0 };
    if (scrollRef.current) scrollRef.current.scrollTop = 0; // as jumpTo does
    setChapterIndex(idx);
  }

  // Persist reader settings.
  useEffect(() => { invokeSerial("set_setting", { key: "fontSize", value: String(fontSize) }).catch(() => {}); }, [fontSize]);
  useEffect(() => { invokeSerial("set_setting", { key: "lineHeight", value: String(lineHeight) }).catch(() => {}); }, [lineHeight]);

  // Load persisted reader settings.
  useEffect(() => {
    invoke<string>("get_setting", { key: "fontSize" }).then((v) => v && setFontSize(Number(v))).catch(() => {});
    invoke<string>("get_setting", { key: "lineHeight" }).then((v) => v && setLineHeight(Number(v))).catch(() => {});
  }, []);

  const scrollFraction = useCallback((): number => {
    const el = scrollRef.current;
    if (!el) return 0;
    const max = Math.max(1, el.scrollHeight - el.clientHeight);
    return Math.min(1, Math.max(0, el.scrollTop / max));
  }, []);

  // Keep a ref to the latest save fn so every save path (autosave interval,
  // explicit leave) uses the current position, not a stale closure.
  const saveRef = useRef(saveProgress);
  saveRef.current = saveProgress;
  const saveProgressNow = useCallback(() => saveRef.current(), []);

  // Autosave progress every ~5s while reading.
  useEffect(() => {
    if (chapters.length === 0) return;
    const id = setInterval(() => saveRef.current(), 5000);
    return () => clearInterval(id);
  }, [chapters.length]);

  // Save progress when the window is closed, not just on the 5 s timer.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    getCurrentWindow()
      .onCloseRequested(async () => { await saveRef.current(); })
      .then((fn) => { if (disposed) fn(); else unlisten = fn; })
      .catch(() => {});
    return () => { disposed = true; unlisten?.(); };
  }, []);

  function saveProgress(): Promise<void> {
    // Nothing to save until the book's chapters are known, or while a chapter is
    // still loading (the scroll position would belong to no real page and
    // would overwrite the last good save).
    // A page-turn slide also resets the scroll to 0 mid-animation, so skip then too.
    if (chapters.length === 0 || !pageReady || turnBusyRef.current) return Promise.resolve();
    const total = chapters.length;
    const safeChapter = Math.max(0, Math.min(chapterIndex, chapters.length - 1));
    const percent = Math.round(((safeChapter + scrollFraction()) / total) * 100);
    console.log(`[saveProgress] book=${book.id} ch=${safeChapter}/${chapters.length - 1} pct=${percent}`);
    return invokeSerial("save_progress", {
      bookId: book.id,
      chapterIndex: safeChapter,
      scrollOffset: scrollFraction(),
      percent,
    }).then(() => console.log(`[saveProgress] ok book=${book.id} pct=${percent}`)).catch((e) => console.error("save_progress failed", e));
  }

  // Explicit leave: persist the current position, then go back.
  function leave() {
    // Wait for the save so the library's refresh shows the new progress.
    void saveProgressNow().finally(onBack);
  }

  async function go(delta: number) {
    const next = Math.min(chapters.length - 1, Math.max(0, chapterIndex + delta));
    if (next === chapterIndex || turnBusyRef.current) return; // ignore while a slide is in flight
    // Make sure the target page is in hand before starting the slide.
    let toHtml = cacheRef.current.get(next);
    if (toHtml == null) {
      try {
        toHtml = await invoke<string>("get_chapter_html", { bookId: book.id, chapterIndex: next });
      } catch {
        return; // couldn't load it — stay put
      }
      cacheRef.current.set(next, toHtml);
    }
    turnBusyRef.current = true;
    // Freeze at the top so the absolute overlay aligns to the visible area;
    // `off` remembers where you were so the outgoing page shows your spot.
    const scroller = scrollRef.current;
    const off = scroller?.scrollTop ?? 0;
    if (scroller) scroller.scrollTop = 0;
    setSlide({ dir: delta > 0 ? "next" : "prev", outHtml: html, inHtml: toHtml, off, inIndex: next });
  }

  function finishTurn() {
    turnBusyRef.current = false;
    if (slide) {
      // Commit the incoming chapter. Scroll is already 0 and the base will
      // render inHtml at its top — identical to what was on top of the
      // overlay, so nothing jumps when the slide unmounts.
      setChapterIndex(slide.inIndex);
      setHtml(slide.inHtml);
      setHtmlIndex(slide.inIndex);
    }
    setSlide(null);
  }

  // --- Drag-to-flip: a horizontal swipe turns the page like turning a book page. ---
  const claimedDrag = useRef(false);
  // Set when a pointer-up ends a swipe, so the click that follows is ignored.
  const draggedRef = useRef(false);
  function onPointerDown(e: React.PointerEvent) {
    dragStart.current = { x: e.clientX, y: e.clientY };
    claimedDrag.current = false;
    draggedRef.current = false;
    setDragging(true);
  }
  function onPointerMove(e: React.PointerEvent) {
    if (!dragStart.current) return;
    const dx = e.clientX - dragStart.current.x;
    const dy = e.clientY - dragStart.current.y;
    // Only claim the gesture once it's clearly horizontal, so vertical scrolling still works.
    if (!claimedDrag.current && Math.abs(dx) > 18 && Math.abs(dx) > Math.abs(dy) * 1.2) {
      claimedDrag.current = true;
    }
  }
  function onPointerUp(e: React.PointerEvent) {
    const start = dragStart.current;
    if (start && claimedDrag.current) {
      draggedRef.current = true;
      const dx = e.clientX - start.x;
      // Drag left → next chapter, drag right → previous chapter.
      if (dx <= -60) go(1);
      else if (dx >= 60) go(-1);
    }
    dragStart.current = null;
    claimedDrag.current = false;
    setDragging(false);
  }
  function onPointerCancel() {
    dragStart.current = null;
    claimedDrag.current = false;
    setDragging(false);
  }

  const themeOrder: ThemeName[] = ["light", "dark", "reading"];
  function cycleTheme() {
    const next = themeOrder[(themeOrder.indexOf(theme) + 1) % themeOrder.length];
    setTheme(next);
  }

  // Jump to a book/chapter/verse from the navigator.
  function jumpTo(flatIndex: number, verse: number) {
    const el = scrollRef.current;
    if (el) el.scrollTop = 0; // reset before the chapter loads
    setChapterIndex(flatIndex);
    setPendingVerse(verse > 0 ? verse : null);
  }

  // Scroll to the requested verse once its HTML is rendered.
  useEffect(() => {
    if (pendingVerse == null || !pageReady) return;
    const v = document.querySelector(`.bible-vnum[data-verse="${pendingVerse}"]`);
    if (v) v.scrollIntoView({ block: "center" });
    setPendingVerse(null);
  }, [html, pendingVerse, pageReady]);

  async function addBookmarkAtCurrent() {
    await invoke("add_bookmark", {
      bookId: book.id,
      chapterIndex,
      scrollOffset: scrollFraction(),
    });
  }

  return (
    <div className="flex h-full flex-col">
      {/* Top bar */}
      <header
        className="flex items-center justify-between px-4 py-2.5 border-b themed-surface shrink-0"
        style={{ borderColor: "var(--border)", background: "var(--reader-surface)" }}
      >
        <button onClick={leave} className="text-sm flex items-center gap-1.5 hover:opacity-80 transition-opacity">
          ← Library
        </button>
        <div className="flex-1 text-center px-4 min-w-0">
          <p className="text-sm font-medium truncate">{book.title}</p>
        </div>
        <div className="flex items-center gap-4">
          <button onClick={() => setBookmarksOpen(true)} className="text-sm flex items-center gap-1.5 hover:opacity-80 transition-opacity" title="Bookmarks">
            🔖 Bookmarks
          </button>
          <button onClick={() => setNotesOpen(true)} className="text-sm flex items-center gap-1.5 hover:opacity-80 transition-opacity" title="Notes & highlights">
            📝 Notes
          </button>
        </div>
      </header>

      {/* Content — drag left/right to turn the page */}
      <div className="relative flex-1 min-h-0">
        <div
          ref={scrollRef}
          className="h-full overflow-y-auto select-none"
          style={{ cursor: dragging ? "grabbing" : "grab", touchAction: "pan-y", background: "var(--reader-bg)" }}
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={onPointerUp}
          onPointerCancel={onPointerCancel}
          onClick={onContentClick}
          onAuxClick={(e) => { if ((e.target as Element | null)?.closest?.("a[href]")) e.preventDefault(); }}
        >
          {loading ? (
            <div className="h-full flex flex-col items-center justify-center gap-3" style={{ color: "var(--text-muted)" }}>
              <div className="h-6 w-6 animate-spin rounded-full border-2 border-current border-t-transparent" />
              <p className="text-xs">Loading chapter...</p>
            </div>
          ) : error ? (
            <div className="h-full flex items-center justify-center px-8 text-center">
              <p style={{ color: "var(--text-muted)" }}>Could not open this chapter: {error}</p>
            </div>
          ) : (
            <div className="page-stage">
              <article
                className="font-reading mx-auto max-w-[46rem] px-8 py-10"
                style={{ fontSize: `${fontSize}px`, lineHeight }}
                dangerouslySetInnerHTML={{ __html: html }}
              />
            </div>
          )}
        </div>
        {slide && (
          <div className="slide-viewport">
            <div className={`slide-track slide-${slide.dir}`} onAnimationEnd={finishTurn}>
              {slide.dir === "next" ? (
                <>
                  <section className="slide-page" style={{ marginTop: -slide.off }}>
                    <div className="font-reading mx-auto max-w-[46rem] px-8 py-10" style={{ fontSize: `${fontSize}px`, lineHeight }} dangerouslySetInnerHTML={{ __html: slide.outHtml }} />
                  </section>
                  <section className="slide-page">
                    <div className="font-reading mx-auto max-w-[46rem] px-8 py-10" style={{ fontSize: `${fontSize}px`, lineHeight }} dangerouslySetInnerHTML={{ __html: slide.inHtml }} />
                  </section>
                </>
              ) : (
                <>
                  <section className="slide-page">
                    <div className="font-reading mx-auto max-w-[46rem] px-8 py-10" style={{ fontSize: `${fontSize}px`, lineHeight }} dangerouslySetInnerHTML={{ __html: slide.inHtml }} />
                  </section>
                  <section className="slide-page" style={{ marginTop: -slide.off }}>
                    <div className="font-reading mx-auto max-w-[46rem] px-8 py-10" style={{ fontSize: `${fontSize}px`, lineHeight }} dangerouslySetInnerHTML={{ __html: slide.outHtml }} />
                  </section>
                </>
              )}
            </div>
          </div>
        )}
      </div>

      {/* Bottom toolbar */}
      <footer
        className="flex items-center justify-between gap-2 px-4 py-2.5 border-t themed-surface shrink-0"
        style={{ borderColor: "var(--border)", background: "var(--reader-surface)" }}
      >
        <div className="flex items-center gap-1">
          <ToolButton label="Previous chapter" disabled={chapterIndex === 0} onClick={() => go(-1)}>←</ToolButton>
          <span className="text-xs px-2 tabular-nums" style={{ color: "var(--text-muted)" }}>
            {chapters.length > 0 ? `${chapterIndex + 1} / ${chapters.length}` : ""}
          </span>
          {chapters.length > 0 && (
            <ToolButton label="Go to chapter" onClick={() => setNavOpen(true)}>Go To</ToolButton>
          )}
          <ToolButton label="Next chapter" disabled={chapterIndex >= chapters.length - 1} onClick={() => go(1)}>→</ToolButton>
        </div>

        <div className="flex items-center gap-1">
          <ToolButton label="Decrease font size" disabled={fontSize <= FONT_SIZES[0]} onClick={() => setFontSize((s) => Math.max(FONT_SIZES[0], s - 2))}>A−</ToolButton>
          <ToolButton label="Increase font size" disabled={fontSize >= FONT_SIZES[FONT_SIZES.length - 1]} onClick={() => setFontSize((s) => Math.min(FONT_SIZES[FONT_SIZES.length - 1], s + 2))}>A+</ToolButton>
          <ToolButton label="Cycle line spacing" onClick={() => setLineHeight(LINE_HEIGHTS[(LINE_HEIGHTS.indexOf(lineHeight) + 1) % LINE_HEIGHTS.length])}>¶</ToolButton>
          <ToolButton label={`Text color: ${textColor}`} onClick={cycleTextColor}>A▾</ToolButton>
        </div>

        <button
          onClick={cycleTheme}
          className="rounded-lg px-3 py-1.5 text-xs font-medium transition-opacity hover:opacity-80"
          style={{ background: "var(--accent-soft)", color: "var(--accent)" }}
          title="Cycle theme (Light / Dark / Reading)"
        >
          {theme === "light" ? "☀ Light" : theme === "dark" ? "🌙 Dark" : "📜 Reading"}
        </button>
      </footer>

      <GoToDrawer
        open={navOpen}
        toc={toc}
        chapters={chapters}
        currentChapterIndex={chapterIndex}
        onClose={() => setNavOpen(false)}
        onJump={jumpTo}
      />
      <BookmarkDrawer bookId={book.id} open={bookmarksOpen} onClose={() => setBookmarksOpen(false)} onAdd={addBookmarkAtCurrent} onJump={(ch, off) => {
        if (ch !== chapterIndex) {
          // Apply the offset once the target chapter has rendered, not to this one.
          pendingScrollRef.current = { chapter: ch, off };
          setChapterIndex(ch);
          return;
        }
        requestAnimationFrame(() => {
          const el = scrollRef.current;
          if (!el) return;
          const max = Math.max(1, el.scrollHeight - el.clientHeight);
          el.scrollTop = off * max;
        });
      }} />
      <NotesDrawer
        bookId={book.id}
        open={notesOpen}
        onClose={() => setNotesOpen(false)}
        chapterIndex={chapterIndex}
        getScrollOffset={scrollFraction}
        getSelection={() => selectionRef.current}
        clearSelection={() => { selectionRef.current = null; }}
        onJump={(ch, off, verse) => {
          if (ch !== chapterIndex) setChapterIndex(ch);
          if (verse != null) {
            setPendingVerse(verse);
          } else if (ch === chapterIndex) {
            requestAnimationFrame(() => {
              const el = scrollRef.current;
              if (!el) return;
              const max = Math.max(1, el.scrollHeight - el.clientHeight);
              el.scrollTop = off * max;
            });
          } else {
            pendingScrollRef.current = { chapter: ch, off };
          }
        }}
      />
    </div>
  );
}

function ToolButton({ label, disabled, onClick, children }: { label: string; disabled?: boolean; onClick: () => void; children: React.ReactNode }) {
  return (
    <button
      aria-label={label}
      title={label}
      disabled={disabled}
      onClick={onClick}
      className="rounded-lg px-2.5 py-1 text-sm transition-opacity hover:opacity-80 disabled:opacity-40"
      style={{ background: "var(--bg)" }}
    >
      {children}
    </button>
  );
}

/** Resolve a link inside a book (relative to the current chapter's archive path)
 *  to an archive path comparable with the chapter list's hrefs. */
function resolveBookHref(currentHref: string, link: string): string {
  const decoded = safeDecode(link);
  const parts = link.startsWith("/") ? [] : safeDecode(currentHref).split("/").slice(0, -1);
  for (const seg of decoded.split("/")) {
    if (seg === "" || seg === ".") continue;
    if (seg === "..") parts.pop();
    else parts.push(seg);
  }
  return parts.join("/");
}

function safeDecode(s: string): string {
  try { return decodeURIComponent(s); } catch { return s; }
}
