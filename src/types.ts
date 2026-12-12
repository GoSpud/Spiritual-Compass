export type Category = "EGW Library" | "Devotionals" | "Biographies" | "Bibles";

export const CATEGORIES: Category[] = [
  "EGW Library",
  "Devotionals",
  "Biographies",
  "Bibles",
];

/** User-facing labels for the fixed stored category values. */
export const CATEGORY_LABELS: Record<Category, string> = {
  "EGW Library": "EGW Library",
  "Devotionals": "Devotionals",
  "Biographies": "EGW Biographies",
  "Bibles": "Bibles",
};

export function categoryLabel(c: Category): string {
  return CATEGORY_LABELS[c];
}

export interface Book {
  id: number;
  title: string;
  author: string;
  category: Category;
  file_path: string;
  cover_path: string | null;
  added_at: string;
}

export interface ReadingProgress {
  book_id: number;
  chapter_index: number;
  scroll_offset: number;
  percent: number;
  updated_at: string;
}

/** A book with its progress (nullable) joined in. */
export interface BookWithProgress extends Book {
  percent: number | null;
}

/**
 * Marker colours for highlights. `bg` is what paints the passage in the reader
 * and the swatch in the notes drawer; `name` is what gets stored, whitelisted
 * against `HL_COLORS` in src-tauri/src/commands.rs.
 */
export interface HighlightColor {
  name: string;
  bg: string;
  /** Text colour that stays readable on `bg`. */
  fg: string;
}

export const HL_COLORS: HighlightColor[] = [
  { name: "yellow", bg: "#ffe9a8", fg: "#1c1a17" },
  { name: "green",  bg: "#c6ecc0", fg: "#14260f" },
  { name: "blue",   bg: "#c2ddf7", fg: "#0d1f33" },
  { name: "pink",   bg: "#f6c9dc", fg: "#33101c" },
  { name: "orange", bg: "#ffd3b0", fg: "#33190a" },
  { name: "purple", bg: "#dcd0f2", fg: "#1f1440" },
];

export function hlColor(name: string): HighlightColor {
  return HL_COLORS.find((c) => c.name === name) ?? HL_COLORS[0]!;
}

export interface Highlight {
  id: number;
  book_id: number;
  chapter_index: number;
  scroll_offset: number;
  text: string;
  verse_number: number | null;
  color: string;
  /** Which repeat of this text on the page was marked (0 = first). */
  ordinal: number | null;
  created_at: string;
}

export interface Note {
  id: number;
  book_id: number;
  chapter_index: number;
  scroll_offset: number;
  text: string;
  verse_number: number | null;
  created_at: string;
}

/**
 * How many books' passages a search reports at most. Mirrors `MAX_TEXT_HITS`
 * in src-tauri/src/commands.rs; the library view uses it to say when a long
 * list was cut short.
 */
export const MAX_TEXT_SEARCH_HITS = 50;

/** One full-text search hit across the library. */
export interface SearchHit {
  book_id: number;
  title: string;
  author: string;
  category: Category;
  matchType: "title" | "author" | "text";
  chapterIndex: number;
  snippet: string; // contains <mark>…</mark> highlighting
}

/** One deterministic verse to feature on the library's daily card. */
export interface DailyVerse {
  book_id: number;
  book_title: string;
  book_name: string;
  chapter_index: number;
  chapter_no: number;
  verse_number: number;
  text: string;
}

/** Outcome of `import_epubs`: books added, and files that could not be imported. */
export interface ImportReport {
  imported: { id: number; title: string; author: string; category: string }[];
  failed: { path: string; error: string }[];
}

/** One chapter in a Bible's table of contents. `index` is the flat chapter index
 *  the reader works with; `chapter_no` is the number printed in the text. */
export interface BibleTocChapter {
  index: number;
  chapter_no: number;
  verse_count: number;
}

/** A real book inside a Bible translation (Genesis, Romans, …). */
export interface BibleTocBook {
  no: number;
  name: string;
  chapters: BibleTocChapter[];
}

/** A verse inside a Bible chapter, for the navigator sidebar. */
export interface TocVerse {
  number: number;
  text: string;
}
