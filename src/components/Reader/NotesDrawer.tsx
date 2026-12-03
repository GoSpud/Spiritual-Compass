import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { HL_COLORS, hlColor, type Highlight, type Note } from "../../types";

interface SelectedText {
  text: string;
  verse: number | null;
}

interface ChapterInfo {
  index: number;
  title: string;
  href: string;
}

/** Copy to the clipboard, falling back to the legacy path for WebView2 contexts
 *  where the async clipboard API is unavailable (insecure context). */
async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    /* fall through to the legacy path */
  }
  try {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(ta);
    return ok;
  } catch {
    return false;
  }
}

export function NotesDrawer({
  bookId,
  bookTitle,
  open,
  onClose,
  chapterIndex,
  getScrollOffset,
  getSelection,
  clearSelection,
  onJump,
  onHighlightsChanged,
  getOrdinal,
}: {
  bookId: number;
  /** Book title, used to label the quotations people share. */
  bookTitle: string;
  open: boolean;
  onClose: () => void;
  /** The chapter currently on screen — new notes/highlights are attached to it. */
  chapterIndex: number;
  /** Returns the current scroll fraction (0–1) of the reader. */
  getScrollOffset: () => number;
  /** Returns the remembered page selection (text + verse), or null. */
  getSelection: () => SelectedText | null;
  /** Clears the remembered selection (after a highlight is persisted). */
  clearSelection: () => void;
  /** Jump to a saved highlight/note position. */
  onJump: (chapterIndex: number, scrollOffset: number, verse: number | null) => void;
  /** Pushes the current highlights up so the reader can paint the page. */
  onHighlightsChanged: (highlights: Highlight[]) => void;
  /** Which repeat of the selected text on the page this selection is (0 = first). */
  getOrdinal: (text: string) => number | null;
}) {
  const [highlights, setHighlights] = useState<Highlight[]>([]);
  const [notes, setNotes] = useState<Note[]>([]);
  const [chapters, setChapters] = useState<ChapterInfo[]>([]);
  const [noteText, setNoteText] = useState("");
  const [marker, setMarker] = useState<string>(HL_COLORS[0]!.name);
  const [hint, setHint] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const noteRef = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    if (!open) return;
    setHint(null);
    setNoteText("");
    Promise.all([
      invoke<Highlight[]>("list_highlights", { bookId }).catch(() => []),
      invoke<Note[]>("list_notes", { bookId }).catch(() => []),
      invoke<ChapterInfo[]>("get_chapters", { bookId }).catch(() => []),
    ]).then(([h, n, chapters]) => {
      setHighlights(h);
      setNotes(n);
      setChapters(chapters);
      onHighlightsChanged(h);
    });
  }, [open, bookId]);

  async function refresh() {
    const [h, n] = await Promise.all([
      invoke<Highlight[]>("list_highlights", { bookId }).catch(() => []),
      invoke<Note[]>("list_notes", { bookId }).catch(() => []),
    ]);
    setHighlights(h);
    setNotes(n);
    onHighlightsChanged(h);
  }

  async function addHighlight() {
    const sel = getSelection();
    if (!sel || !sel.text) {
      setHint("Select some text on the page first, then add the highlight.");
      return;
    }
    // Work out which repeat of this text was selected while the selection and
    // the page are both still on screen.
    const ordinal = getOrdinal(sel.text);
    setBusy(true);
    try {
      await invoke("add_highlight", {
        bookId,
        chapterIndex,
        scrollOffset: getScrollOffset(),
        text: sel.text,
        verseNumber: sel.verse,
        color: marker,
        ordinal,
      });
      setHint(null);
      window.getSelection()?.removeAllRanges();
      clearSelection();
      await refresh();
    } catch (e) {
      setHint(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function addNote() {
    const text = noteText.trim();
    if (!text) return;
    setBusy(true);
    try {
      await invoke("add_note", {
        bookId,
        chapterIndex,
        scrollOffset: getScrollOffset(),
        text,
        verseNumber: getSelection()?.verse ?? null,
      });
      setNoteText("");
      setHint(null);
      await refresh();
    } catch (e) {
      setHint(String(e));
    } finally {
      setBusy(false);
    }
  }

  /** Cycle a saved highlight through the same marker colours as the palette. */
  async function recolor(id: number, current: string) {
    const idx = HL_COLORS.findIndex((c) => c.name === current);
    const next = HL_COLORS[(idx + 1 + HL_COLORS.length) % HL_COLORS.length]!;
    try {
      await invoke("set_highlight_color", { id, color: next.name });
      await refresh();
    } catch (e) {
      setHint(String(e));
    }
  }

  function getChapterTitle(index: number): string {
    const chapter = chapters.find(c => c.index === index);
    return chapter ? chapter.title : `Chapter ${index + 1}`;
  }

  /** One shareable line: the text, then where it came from. */
  function shareText(e: Entry): string {
    const ref = `${getChapterTitle(e.chapter_index)}${e.verse_number != null ? `:${e.verse_number}` : ""}`;
    const body = e.kind === "note" ? e.text : `“${e.text}”`;
    return `${body} — ${ref}, ${bookTitle}`;
  }

  async function copyOne(e: Entry) {
    const ok = await copyText(shareText(e));
    setHint(ok ? "Copied — paste it wherever you want to share it." : "The clipboard could not be reached; copy the text by hand.");
  }

  async function copyAll() {
    if (entries.length === 0) return;
    const text = [
      `Notes & highlights — ${bookTitle}`,
      "",
      ...entries.map((e) => shareText(e)),
    ].join("\n\n");
    const ok = await copyText(text);
    setHint(ok ? `Copied ${entries.length} item${entries.length === 1 ? "" : "s"} to the clipboard.` : "The clipboard could not be reached; copy the text by hand.");
  }

  function jump(item: { chapter_index: number; scroll_offset: number; verse_number: number | null }) {
    onClose();
    onJump(item.chapter_index, item.scroll_offset, item.verse_number);
  }

  type Entry = {
    kind: "highlight" | "note";
    id: number;
    chapter_index: number;
    scroll_offset: number;
    text: string;
    verse_number: number | null;
    created_at: string;
    color?: string;
  };

  if (!open) return null;

  const entries: Entry[] = [
    ...highlights.map((h) => ({ kind: "highlight" as const, id: h.id, chapter_index: h.chapter_index, scroll_offset: h.scroll_offset, text: h.text, verse_number: h.verse_number, created_at: h.created_at, color: h.color })),
    ...notes.map((n) => ({ kind: "note" as const, id: n.id, chapter_index: n.chapter_index, scroll_offset: n.scroll_offset, text: n.text, verse_number: n.verse_number, created_at: n.created_at })),
  ].sort((a, b) => (a.created_at < b.created_at ? 1 : -1));

  return (
    <div className="fixed inset-0 z-40 flex justify-end" onClick={onClose}>
      <div className="absolute inset-0" style={{ background: "rgba(0,0,0,0.25)" }} />

      <aside
        className="relative h-full w-80 flex flex-col themed-surface"
        style={{ background: "var(--bg-elevated)", borderLeft: "1px solid var(--border)" }}
        onClick={(e) => e.stopPropagation()}
      >
        <header className="flex items-center justify-between px-4 py-3 border-b" style={{ borderColor: "var(--border)" }}>
          <h2 className="text-sm font-semibold">Notes &amp; Highlights</h2>
          <div className="flex items-center gap-2">
            {entries.length > 0 && (
              <button
                onClick={copyAll}
                className="rounded-md px-2 py-1 text-xs transition-opacity hover:opacity-70"
                style={{ background: "var(--bg)", border: "1px solid var(--border)" }}
                title="Copy every note and highlight, with references"
              >
                Copy all
              </button>
            )}
            <button onClick={onClose} className="text-lg leading-none opacity-70 hover:opacity-100">×</button>
          </div>
        </header>

        <div className="flex-1 overflow-y-auto p-3 space-y-2">
          {entries.length === 0 ? (
            <p className="text-sm px-1 py-6 text-center" style={{ color: "var(--text-muted)" }}>
              No notes or highlights yet.
            </p>
          ) : (
            entries.map((e) => (
              <div key={`${e.kind}-${e.id}`} className="group rounded-lg px-3 py-2 themed-surface" style={{ background: "var(--bg)" }}>
                <button onClick={() => jump(e)} className="w-full text-left">
                  <p className="text-xs leading-tight flex items-center gap-1.5" style={{ color: "var(--text-muted)" }}>
                    <span>{e.kind === "highlight" ? "🖊" : "📝"}</span>
                    <span>{getChapterTitle(e.chapter_index)}</span>
                    {e.verse_number != null && <span>· v{e.verse_number}</span>}
                    <span>· {new Date(e.created_at).toLocaleDateString()}</span>
                  </p>
                  <p
                    className="mt-1 text-sm leading-snug line-clamp-3"
                    style={e.color ? { background: hlColor(e.color).bg, color: hlColor(e.color).fg } : undefined}
                  >
                    {e.text}
                  </p>
                </button>
                <div className="flex items-center justify-end gap-2 mt-1">
                  {e.kind === "highlight" && (
                    <button
                      onClick={() => recolor(e.id, e.color ?? "yellow")}
                      className="opacity-60 group-hover:opacity-100 transition-opacity rounded-full"
                      style={{ width: 14, height: 14, background: hlColor(e.color ?? "yellow").bg, border: "1px solid var(--border)" }}
                      title={`Marker: ${e.color ?? "yellow"} — click for the next colour`}
                      aria-label="Change highlight colour"
                    />
                  )}
                  <button
                    onClick={() => copyOne(e)}
                    className="opacity-40 group-hover:opacity-100 transition-opacity text-xs"
                    style={{ color: "var(--text-muted)" }}
                    aria-label={`Copy ${e.kind}`}
                    title="Copy this with its reference, ready to share"
                  >
                    Copy
                  </button>
                  <button
                    onClick={() =>
                      invoke(e.kind === "highlight" ? "delete_highlight" : "delete_note", { id: e.id })
                        .then(() => refresh())
                        .catch((err) => setHint(String(err)))
                    }
                    className="opacity-40 group-hover:opacity-100 transition-opacity text-red-500 text-xs"
                    aria-label={`Delete ${e.kind}`}
                  >
                    ✕
                  </button>
                </div>
              </div>
            ))
          )}
        </div>

        <footer className="p-3 border-t space-y-2" style={{ borderColor: "var(--border)" }}>
          <textarea
            ref={noteRef}
            value={noteText}
            onChange={(e) => setNoteText(e.target.value)}
            placeholder="Write a note at the current position…"
            rows={2}
            className="w-full rounded-lg px-3 py-2 text-sm resize-none outline-none border themed-surface"
            style={{ background: "var(--bg)", borderColor: "var(--border)", color: "var(--text)" }}
          />
          <div className="flex items-center gap-2 flex-wrap">
            <span className="text-[11px]" style={{ color: "var(--text-muted)" }}>Marker</span>
            <div className="flex items-center gap-1.5">
              {HL_COLORS.map((c) => (
                <button
                  key={c.name}
                  onClick={() => setMarker(c.name)}
                  className="rounded-full transition-transform hover:scale-110"
                  style={{
                    width: 18,
                    height: 18,
                    background: c.bg,
                    boxShadow: marker === c.name ? "0 0 0 2px var(--accent)" : "none",
                    border: "1px solid var(--border)",
                  }}
                  title={`${c.name} marker`}
                  aria-label={`${c.name} marker`}
                  aria-pressed={marker === c.name}
                />
              ))}
            </div>
          </div>
          {hint && (
            <p className="text-[11px] leading-snug" style={{ color: "var(--text-muted)" }}>{hint}</p>
          )}
          <div className="flex gap-2">
            <button
              onClick={addNote}
              disabled={busy || !noteText.trim()}
              className="flex-1 rounded-lg py-2 text-sm font-medium transition-opacity hover:opacity-80 disabled:opacity-40"
              style={{ background: "var(--accent)", color: "#1c1a17" }}
            >
              + Add note
            </button>
            <button
              onClick={addHighlight}
              disabled={busy}
              className="flex-1 rounded-lg py-2 text-sm font-medium transition-opacity hover:opacity-80 disabled:opacity-40"
              style={{ background: hlColor(marker).bg, color: hlColor(marker).fg }}
            >
              + Highlight
            </button>
          </div>
        </footer>
      </aside>
    </div>
  );
}
