import { hlColor } from "../../types";

/**
 * Paint saved highlights back onto the page.
 *
 * Chapter HTML arrives as a string from Rust, so the marks are applied to the
 * live DOM after render rather than baked into the HTML: the text we stored is
 * a plain selection string, and turning that into offsets inside untrusted book
 * markup would mean re-parsing the page in Rust for every highlight.
 *
 * A passage can repeat on a page (refrains, repeated verses), so each highlight
 * also stores which repeat was selected — see `ordinal` / `findSelectionOrdinal`.
 */

const MARK_CLASS = "sc-hl";

export interface MarkTarget {
  id: number;
  text: string;
  color: string;
  /** 0 = first repeat of this text on the page; null = mark the first one. */
  ordinal: number | null;
}

/** Collapse runs of whitespace so a selection stored from one layout still
 *  matches the same passage rendered with different line breaks/indentation. */
function collapseWs(s: string): string {
  return s.replace(/\s+/g, " ").trim();
}

interface PageIndex {
  nodes: Text[];
  /** Offsets into `raw` for every character of the normalised text. */
  map: number[];
  /** The page text, lower-cased and whitespace-normalised, for matching. */
  lower: string;
}

/** Walk the page once into a searchable string plus the text nodes behind it. */
function indexPage(root: HTMLElement): PageIndex | null {
  const nodes: Text[] = [];
  let raw = "";
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  while (walker.nextNode()) {
    const t = walker.currentNode as Text;
    if (t.nodeValue) {
      nodes.push(t);
      raw += t.nodeValue;
    }
  }
  if (raw.length === 0) return null;

  let lower = "";
  const map: number[] = [];
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i]!;
    if (/\s/.test(ch)) {
      // Keep a single space between words, never at a boundary we just left.
      if (lower.length > 0 && !lower.endsWith(" ")) {
        lower += " ";
        map.push(i);
      }
      continue;
    }
    lower += ch.toLowerCase();
    map.push(i);
  }
  return { nodes, map, lower };
}

/** Raw text offsets of every occurrence of `needle` on the page. */
function occurrences(lower: string, map: number[], needle: string): { start: number; end: number }[] {
  const out: { start: number; end: number }[] = [];
  let from = 0;
  for (;;) {
    const at = lower.indexOf(needle, from);
    if (at < 0) return out;
    from = at + needle.length;
    out.push({ start: map[at]!, end: map[at + needle.length - 1]! + 1 });
  }
}

/** Where the live selection sits in the page's raw text, or null if it is not
 *  inside `root`. */
function selectionRawOffset(root: HTMLElement, index: PageIndex): number | null {
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed || !root.contains(sel.anchorNode)) return null;
  let acc = 0;
  for (const node of index.nodes) {
    if (node === sel.anchorNode) return acc + sel.anchorOffset;
    // A selection anchored on an element (rare) counts as its first character.
    if (sel.anchorNode instanceof Element && sel.anchorNode.contains(node)) return acc;
    acc += node.nodeValue?.length ?? 0;
  }
  return null;
}

/** Which repeat of `text` the reader actually selected, for `add_highlight`. */
export function findSelectionOrdinal(root: HTMLElement, text: string): number | null {
  const needle = collapseWs(text).toLowerCase();
  if (!needle) return null;
  const index = indexPage(root);
  if (!index) return 0;
  const found = occurrences(index.lower, index.map, needle);
  if (found.length === 0) return 0;
  const at = selectionRawOffset(root, index);
  if (at == null) return 0;
  const containing = found.findIndex((o) => at >= o.start && at < o.end);
  if (containing >= 0) return containing;
  // Selection anchored just outside the match (trailing punctuation, etc.):
  // take the next repeat after it, else the last one.
  const after = found.findIndex((o) => o.start >= at);
  return after >= 0 ? after : found.length - 1;
}

export function applyHighlights(root: HTMLElement, highlights: MarkTarget[]): void {
  // Clear our marks from the previous pass and re-join split text nodes, so
  // repeated passes cannot fragment the page or stack marks inside marks.
  root.querySelectorAll(`.${MARK_CLASS}`).forEach((m) => {
    const parent = m.parentNode;
    if (!parent) return;
    while (m.firstChild) parent.insertBefore(m.firstChild, m);
    parent.removeChild(m);
  });
  root.normalize();

  const index = indexPage(root);
  if (!index) return;

  type Range = { start: number; end: number; id: number; color: string };
  const ranges: Range[] = [];
  const taken: { start: number; end: number }[] = [];
  for (const h of [...highlights].sort((a, b) => collapseWs(b.text).length - collapseWs(a.text).length)) {
    const needle = collapseWs(h.text).toLowerCase();
    if (!needle) continue;
    const found = occurrences(index.lower, index.map, needle);
    if (found.length === 0) continue;
    // Only the repeat the reader marked. Highlights saved before `ordinal`
    // existed fall back to the first one.
    const pick = h.ordinal == null ? 0 : Math.min(Math.max(h.ordinal, 0), found.length - 1);
    const r = found[pick]!;
    // Overlaps would nest <mark> elements and read as a muddy smear.
    if (taken.some((t) => r.start < t.end && r.end > t.start)) continue;
    taken.push({ start: r.start, end: r.end });
    ranges.push({ start: r.start, end: r.end, id: h.id, color: h.color });
  }

  // A range is wrapped one text node at a time. A Bible chapter is one `<p>`
  // per verse, so a selection that runs from one verse into the next spans
  // several elements — a single <mark> could only live inside the first of them
  // and the rest would come out unmarked. Each covered node gets its own mark
  // with the same colour instead, which reads as one continuous highlight
  // (see the box-decoration-break rule in index.css).
  ranges.sort((a, b) => b.start - a.start);
  const c0 = (color: string) => hlColor(color);
  for (const r of ranges) {
    let acc = 0;
    for (const n of index.nodes) {
      const len = n.nodeValue?.length ?? 0;
      const from = Math.max(r.start, acc);
      const to = Math.min(r.end, acc + len);
      // Skip covered stretches that hold no text — the newline between two
      // verse `<p>`s, indentation, etc. Marking those paints a stray colour
      // block in the gap between paragraphs.
      const covered = to > from ? n.nodeValue?.slice(from - acc, to - acc) ?? "" : "";
      if (to > from && covered.trim() && n.parentNode) {
        const tail = n.splitText(from - acc);
        tail.splitText(to - from); // the remainder after the covered part
        const mark = document.createElement("mark");
        mark.className = MARK_CLASS;
        mark.dataset.hlId = String(r.id);
        const c = c0(r.color);
        mark.style.background = c.bg;
        mark.style.color = c.fg;
        n.parentNode.insertBefore(mark, tail);
        mark.appendChild(tail);
      }
      acc += len;
      if (acc >= r.end) break;
    }
  }


}
