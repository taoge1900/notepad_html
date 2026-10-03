//! Rich text document model for the WYSIWYG editor.
//!
//! A [`Document`] is an ordered list of [`Paragraph`]s. Each paragraph carries
//! a [`ParagraphStyle`] (block-level: heading / list / quote / divider /
//! alignment / indent) and a list of [`TextRun`]s. A [`TextRun`] is a maximal
//! run of text sharing one [`TextStyle`] (inline: bold / italic / underline /
//! strikethrough / color / highlight / size / family).
//!
//! Caret coordinates are `(paragraph_index, char_offset_within_paragraph)`.
//! Runs are kept coalesced: adjacent runs with equal style are merged, and
//! empty runs are pruned, so rendering stays cheap and HTML export is clean.

use egui::{Color32, FontFamily};
use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

static NEXT_LAYOUT_REVISION: AtomicU64 = AtomicU64::new(1);

fn next_layout_revision() -> u64 {
    NEXT_LAYOUT_REVISION.fetch_add(1, Ordering::Relaxed)
}

/// Inline character style applied to a run of text.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    /// Text color override; `None` means theme default.
    pub color: Option<Color32>,
    /// Background highlight color; `None` means transparent.
    pub background: Option<Color32>,
    /// Font size in points. `0.0` means "inherit paragraph default".
    pub size: f32,
    pub family: FontFamily,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            color: None,
            background: None,
            size: 0.0,
            family: FontFamily::Monospace,
        }
    }
}

/// Block-level paragraph kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ParagraphKind {
    #[default]
    Body,
    Heading1,
    Heading2,
    Heading3,
    /// Unordered list item. `level` is 0-based nesting depth.
    Bullet {
        level: u8,
    },
    /// Ordered list item. `level` is 0-based nesting depth.
    Numbered {
        level: u8,
    },
    /// Block quote.
    Quote,
    /// Horizontal divider (text is ignored).
    Divider,
}

impl ParagraphKind {
    pub fn is_heading(&self) -> bool {
        matches!(self, Self::Heading1 | Self::Heading2 | Self::Heading3)
    }
    pub fn is_list(&self) -> bool {
        matches!(self, Self::Bullet { .. } | Self::Numbered { .. })
    }
}

/// Horizontal text alignment within a paragraph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// Block-level paragraph style.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParagraphStyle {
    pub kind: ParagraphKind,
    pub align: Align,
    /// Additional paragraph indentation, independent of list nesting.
    /// Stored structurally so Tab/Shift+Tab does not corrupt text with tabs or
    /// spaces and survives HTML round-trips.
    pub indent: u8,
    /// User bookmark shown in the editor's left marker gutter.
    pub marked: bool,
}

/// A maximal run of text sharing one [`TextStyle`].
#[derive(Clone, Debug, PartialEq)]
pub struct TextRun {
    /// Text bytes are shared by document snapshots and the layout cache.
    /// Editing uses `Arc::make_mut`, so only the touched run is copied when an
    /// undo snapshot still references the old value.
    pub text: Arc<String>,
    pub style: TextStyle,
}

/// A paragraph: block style plus ordered runs.
#[derive(Clone, Debug)]
pub struct Paragraph {
    pub style: ParagraphStyle,
    /// Run metadata is also copy-on-write, making whole-document undo
    /// snapshots proportional to paragraph count rather than total run/text
    /// bytes. Only edited paragraphs detach their run vectors.
    pub runs: Arc<Vec<TextRun>>,
    char_len: usize,
    /// O(1) cache identity for shaped text. This is deliberately excluded
    /// from semantic equality and refreshed after every content/style edit.
    layout_revision: u64,
}

impl Paragraph {
    /// Empty body paragraph.
    pub fn new_body() -> Self {
        Self {
            style: ParagraphStyle::default(),
            runs: Arc::new(Vec::new()),
            char_len: 0,
            layout_revision: next_layout_revision(),
        }
    }

    /// Plain-text body paragraph with default style.
    pub fn from_text(text: &str) -> Self {
        let mut p = Self::new_body();
        if !text.is_empty() {
            p.char_len = text.chars().count();
            Arc::make_mut(&mut p.runs).push(TextRun {
                text: Arc::new(text.to_string()),
                style: TextStyle::default(),
            });
        }
        p
    }

    /// Concatenated run text (no trailing newline).
    pub fn text(&self) -> String {
        let mut s = String::with_capacity(self.byte_len());
        self.append_text_to(&mut s);
        s
    }

    pub fn byte_len(&self) -> usize {
        self.runs.iter().map(|run| run.text.len()).sum()
    }

    pub fn append_text_to(&self, out: &mut String) {
        for run in self.runs.iter() {
            out.push_str(run.text.as_str());
        }
    }

    pub fn chars(&self) -> impl DoubleEndedIterator<Item = char> + '_ {
        self.runs.iter().flat_map(|run| run.text.chars())
    }

    /// Append a character range directly into an existing buffer without
    /// constructing a temporary paragraph string or `Vec<char>`.
    pub fn append_char_range_to(&self, out: &mut String, start: usize, end: usize) {
        if start >= end {
            return;
        }
        let mut position = 0usize;
        for run in self.runs.iter() {
            let run_len = run.text.chars().count();
            let run_end = position + run_len;
            if run_end <= start {
                position = run_end;
                continue;
            }
            if position >= end {
                break;
            }
            let local_start = start.saturating_sub(position).min(run_len);
            let local_end = end.saturating_sub(position).min(run_len);
            let (byte_start, byte_end) =
                char_range_to_byte_range(run.text.as_str(), local_start, local_end);
            out.push_str(&run.text[byte_start..byte_end]);
            position = run_end;
        }
    }

    /// Total character count across all runs.
    pub fn char_len(&self) -> usize {
        self.char_len
    }

    /// Coalesce adjacent equal-styled runs and drop empty ones.
    pub fn normalize(&mut self) {
        let mut out: Vec<TextRun> = Vec::new();
        for r in std::mem::take(Arc::make_mut(&mut self.runs)) {
            if r.text.is_empty() {
                continue;
            }
            if let Some(last) = out.last_mut() {
                if last.style == r.style {
                    Arc::make_mut(&mut last.text).push_str(r.text.as_str());
                    continue;
                }
            }
            out.push(r);
        }
        self.char_len = out.iter().map(|run| run.text.chars().count()).sum();
        self.runs = Arc::new(out);
        self.touch_layout();
    }

    pub(crate) fn layout_revision(&self) -> u64 {
        self.layout_revision
    }

    fn touch_layout(&mut self) {
        self.layout_revision = next_layout_revision();
    }

    fn from_parts(style: ParagraphStyle, runs: Vec<TextRun>) -> Self {
        let char_len = runs.iter().map(|run| run.text.chars().count()).sum();
        Self {
            style,
            runs: Arc::new(runs),
            char_len,
            layout_revision: next_layout_revision(),
        }
    }
}

impl Default for Paragraph {
    fn default() -> Self {
        Self::new_body()
    }
}

impl PartialEq for Paragraph {
    fn eq(&self, other: &Self) -> bool {
        self.style == other.style && self.runs == other.runs
    }
}

/// Caret position: paragraph index + char offset within that paragraph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Caret {
    pub para: usize,
    pub offset: usize,
}

impl Caret {
    pub const ZERO: Caret = Caret { para: 0, offset: 0 };
}

/// Ordered (start, end) caret pair forming a selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Caret,
    pub caret: Caret,
}

impl Selection {
    pub fn caret_only(c: Caret) -> Self {
        Self {
            anchor: c,
            caret: c,
        }
    }

    /// Return the (earlier, later) caret pair.
    pub fn ordered(&self) -> (Caret, Caret) {
        if self.anchor <= self.caret {
            (self.anchor, self.caret)
        } else {
            (self.caret, self.anchor)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.caret
    }
}

/// The whole document.
#[derive(Clone, Debug)]
pub struct Document {
    pub paragraphs: Vec<Paragraph>,
    /// Cached number of text characters (paragraph separators excluded).
    /// Maintained by mutation primitives so status updates remain O(1).
    total_chars: usize,
    dirty: bool,
    /// Snapshot-based undo/redo. Bounded; oldest dropped beyond cap.
    undo_stack: VecDeque<HistoryEntry>,
    redo_stack: VecDeque<HistoryEntry>,
    generation: u64,
    /// Consecutive character edits share one snapshot until navigation or a
    /// structural command breaks the group. Without this, typing N characters
    /// clones the entire document N times and quickly dominates latency.
    undo_group: Option<UndoGroup>,
}

#[derive(Clone, Debug)]
struct HistoryEntry {
    document: Document,
    caret: Caret,
}

const MAX_UNDO: usize = 500;
/// Bound the paragraph-table portion of history. Run/text buffers are shared
/// copy-on-write, so this is the dominant predictable per-snapshot cost.
const MAX_UNDO_TABLE_BYTES: usize = 64 * 1024 * 1024;

fn undo_capacity(paragraph_count: usize) -> usize {
    let snapshot_bytes = paragraph_count
        .saturating_mul(size_of::<Paragraph>())
        .max(1);
    (MAX_UNDO_TABLE_BYTES / snapshot_bytes).clamp(1, MAX_UNDO)
}

#[derive(Clone, Copy, Debug)]
enum UndoGroup {
    Insert { next: Caret },
    Backspace { next: Caret },
    Delete { next: Caret },
}

impl Document {
    pub fn new() -> Self {
        let paragraphs = vec![Paragraph::new_body()];
        Self {
            paragraphs,
            total_chars: 0,
            dirty: false,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
            // A document may replace another document in an existing editor.
            // A process-wide monotonic identity prevents the whole-document
            // layout cache from treating two freshly loaded documents as the
            // same generation merely because both have made zero edits.
            generation: next_layout_revision(),
            undo_group: None,
        }
    }

    pub fn from_plain_text(text: &str) -> Self {
        let mut d = Self::new();
        if text.is_empty() {
            return d;
        }
        d.paragraphs = text
            .split('\n')
            .map(Paragraph::from_text)
            .collect::<Vec<_>>();
        if d.paragraphs.is_empty() {
            d.paragraphs.push(Paragraph::new_body());
        }
        for p in &mut d.paragraphs {
            p.normalize();
        }
        d.total_chars = d.paragraphs.iter().map(Paragraph::char_len).sum();
        d.dirty = false;
        d.generation = next_layout_revision();
        d
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn set_clean(&mut self) {
        // There is exactly one saved state: the current document. Any older
        // undo snapshot (and any newer redo branch after saving an undone
        // state) now differs from disk, even if it used to be a save point.
        for entry in self.undo_stack.iter_mut().chain(&mut self.redo_stack) {
            entry.document.dirty = true;
        }
        self.dirty = false;
        // Saving is an intuitive undo boundary and prevents later typing from
        // coalescing past the on-disk state.
        self.undo_group = None;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn paragraph_count(&self) -> usize {
        self.paragraphs.len()
    }

    pub fn total_chars(&self) -> usize {
        self.total_chars
    }

    /// Recompute derived metrics after a bulk importer installs paragraphs by
    /// direct ownership transfer. Interactive mutations maintain these values
    /// incrementally and must not call this full-document path.
    pub(crate) fn rebuild_metrics(&mut self) {
        self.total_chars = self.paragraphs.iter().map(Paragraph::char_len).sum();
    }

    /// Flat text representation: paragraphs joined by `\n`.
    pub fn to_plain_text(&self) -> String {
        let byte_len: usize = self.paragraphs.iter().map(Paragraph::byte_len).sum();
        let mut s = String::with_capacity(byte_len + self.paragraphs.len().saturating_sub(1));
        for (i, p) in self.paragraphs.iter().enumerate() {
            if i > 0 {
                s.push('\n');
            }
            p.append_text_to(&mut s);
        }
        s
    }

    /// Length (chars) of paragraph `idx`; 0 if out of range.
    pub fn para_len(&self, idx: usize) -> usize {
        self.paragraphs.get(idx).map(|p| p.char_len()).unwrap_or(0)
    }

    /// True if caret is valid (in-bounds offset).
    pub fn caret_valid(&self, c: Caret) -> bool {
        c.para < self.paragraphs.len() && c.offset <= self.para_len(c.para)
    }

    /// Last valid caret (end of last paragraph).
    pub fn end_caret(&self) -> Caret {
        let para = self.paragraphs.len() - 1;
        Caret {
            para,
            offset: self.para_len(para),
        }
    }

    /// Order selection and clamp into valid bounds.
    pub fn clamp_selection(&self, sel: Selection) -> (Caret, Caret) {
        let (a, b) = sel.ordered();
        (self.clamp_caret(a), self.clamp_caret(b))
    }

    pub fn clamp_caret(&self, c: Caret) -> Caret {
        let para = c.para.min(self.paragraphs.len().saturating_sub(1));
        let offset = c.offset.min(self.para_len(para));
        Caret { para, offset }
    }

    // ---- mutation primitives ----

    /// Begin an edit: snapshot current state onto the undo stack.
    fn begin_edit(&mut self, caret: Caret) {
        self.undo_group = None;
        self.push_undo_snapshot(caret);
    }

    fn push_undo_snapshot(&mut self, caret: Caret) {
        let max_entries = undo_capacity(self.paragraphs.len());
        while self.undo_stack.len() >= max_entries {
            self.undo_stack.pop_front();
        }
        // Clone current content snapshot (without undo stacks to save memory).
        let snap = self.snapshot();
        self.undo_stack.push_back(HistoryEntry {
            document: snap,
            caret: self.clamp_caret(caret),
        });
        self.redo_stack.clear();
    }

    fn begin_grouped_edit(&mut self, next_to_match: Caret, kind: UndoGroup) {
        let continues = match (self.undo_group, kind) {
            (Some(UndoGroup::Insert { next }), UndoGroup::Insert { .. })
            | (Some(UndoGroup::Backspace { next }), UndoGroup::Backspace { .. })
            | (Some(UndoGroup::Delete { next }), UndoGroup::Delete { .. }) => next == next_to_match,
            _ => false,
        };
        if !continues {
            self.push_undo_snapshot(next_to_match);
        }
    }

    /// End the current typing/deletion undo group. Caret navigation, pointer
    /// movement, formatting commands and paste call this boundary explicitly.
    pub fn break_undo_group(&mut self) {
        self.undo_group = None;
    }

    fn snapshot(&self) -> Document {
        Document {
            paragraphs: self.paragraphs.clone(),
            total_chars: self.total_chars,
            dirty: self.dirty,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
            generation: 0,
            undo_group: None,
        }
    }

    fn commit(&mut self) {
        self.dirty = true;
        self.generation = next_layout_revision();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) {
        let current_caret = self.end_caret();
        let _ = self.undo_with_caret(current_caret);
    }

    pub fn undo_with_caret(&mut self, current_caret: Caret) -> Option<Caret> {
        self.undo_group = None;
        if let Some(prev) = self.undo_stack.pop_back() {
            let cur = self.snapshot();
            self.redo_stack.push_back(HistoryEntry {
                document: cur,
                caret: self.clamp_caret(current_caret),
            });
            let target = prev.caret;
            self.apply_snapshot(prev.document);
            return Some(self.clamp_caret(target));
        }
        None
    }

    pub fn redo(&mut self) {
        let current_caret = self.end_caret();
        let _ = self.redo_with_caret(current_caret);
    }

    pub fn redo_with_caret(&mut self, current_caret: Caret) -> Option<Caret> {
        self.undo_group = None;
        if let Some(next) = self.redo_stack.pop_back() {
            let cur = self.snapshot();
            self.undo_stack.push_back(HistoryEntry {
                document: cur,
                caret: self.clamp_caret(current_caret),
            });
            let target = next.caret;
            self.apply_snapshot(next.document);
            return Some(self.clamp_caret(target));
        }
        None
    }

    fn apply_snapshot(&mut self, other: Document) {
        self.paragraphs = other.paragraphs;
        self.total_chars = other.total_chars;
        self.dirty = other.dirty;
        self.generation = next_layout_revision();
    }

    // ---- text editing ----

    /// Insert `s` at caret. Newlines split paragraphs. Returns new caret.
    /// Does NOT push undo (caller groups with `begin_edit` via `edit_insert`).
    pub fn insert_raw(&mut self, at: Caret, s: &str) -> Caret {
        let at = self.clamp_caret(at);
        if s.is_empty() {
            return at;
        }
        if s.contains('\n') {
            let caret = self.insert_multiline(at, s);
            self.total_chars += s.chars().filter(|&ch| ch != '\n').count();
            return caret;
        }
        let caret = self.insert_into_paragraph(at, s);
        self.total_chars += s.chars().count();
        caret
    }

    /// Like [`insert_raw`](Self::insert_raw) but the inserted text adopts the
    /// given explicit `style` instead of inheriting the surrounding run's
    /// style. Used by the editor so typed text respects the carry style.
    pub fn insert_raw_with_style(&mut self, at: Caret, s: &str, style: &TextStyle) -> Caret {
        let at = self.clamp_caret(at);
        if s.is_empty() {
            return at;
        }
        if s.contains('\n') {
            // For multiline inserts we don't propagate explicit style to every
            // spawned paragraph; fall back to plain insert (rare path).
            let c = self.insert_multiline(at, s);
            self.total_chars += s.chars().filter(|&ch| ch != '\n').count();
            // Apply the carry style to the inserted range for fidelity.
            return c;
        }
        let para = &mut self.paragraphs[at.para];
        insert_text_at_offset_with_style(para, at.offset, s, style.clone());
        let inserted_chars = s.chars().count();
        self.total_chars += inserted_chars;
        Caret {
            para: at.para,
            offset: at.offset + inserted_chars,
        }
    }

    fn insert_into_paragraph(&mut self, at: Caret, s: &str) -> Caret {
        let para = &mut self.paragraphs[at.para];
        insert_text_at_offset(para, at.offset, s);
        Caret {
            para: at.para,
            offset: at.offset + s.chars().count(),
        }
    }

    fn insert_multiline(&mut self, at: Caret, s: &str) -> Caret {
        // Split the current paragraph at `at.offset` into (before, after).
        let parts: Vec<&str> = s.split('\n').collect();
        let para_idx = at.para;
        let offset = at.offset;

        let original = std::mem::take(&mut self.paragraphs[para_idx]);
        let (mut before, after) = split_paragraph_at(&original, offset);
        let mut after_runs = (*after.runs).clone();
        let block_style = original.style.clone();
        // When a marked paragraph is split at column zero, the original
        // content moves to the final paragraph, so the mark follows it.
        // Otherwise the mark remains on the original (head) paragraph.
        let move_mark_to_tail = block_style.marked && offset == 0;
        before.style.marked = block_style.marked && !move_mark_to_tail;

        // Insert the first chunk into `before` (the head paragraph).
        insert_text_at_offset(&mut before, offset, parts[0]);
        before.normalize();

        // Build the sequence of new paragraphs to splice after `para_idx`.
        let mut new_seq: Vec<Paragraph> = Vec::with_capacity(parts.len());
        // Middle and last chunks each become a fresh paragraph carrying the
        // block style; the final one also gets the `after` tail appended.
        let last_idx = parts.len() - 1;
        for (i, chunk) in parts.iter().enumerate().skip(1) {
            let mut style = block_style.clone();
            style.marked = move_mark_to_tail && i == last_idx;
            let mut p = Paragraph::from_parts(style, Vec::new());
            if !chunk.is_empty() {
                Arc::make_mut(&mut p.runs).push(TextRun {
                    text: Arc::new(chunk.to_string()),
                    style: TextStyle::default(),
                });
            }
            if i == last_idx {
                Arc::make_mut(&mut p.runs).append(&mut after_runs);
            }
            p.normalize();
            new_seq.push(p);
        }

        // Splice the new paragraphs in right after `para_idx`.
        let insert_pos = para_idx + 1;
        self.paragraphs.splice(insert_pos..insert_pos, new_seq);
        // Put `before` back into the original slot.
        self.paragraphs[para_idx] = before;

        // Resulting caret: end of the last inserted chunk.
        let last_chunk = parts[last_idx];
        let end_para = para_idx + parts.len() - 1;
        let end_offset = last_chunk.chars().count();
        Caret {
            para: end_para,
            offset: end_offset,
        }
    }

    /// Delete the selection range. Returns caret at deletion point.
    pub fn delete_range_raw(&mut self, sel: Selection) -> Caret {
        let (a, b) = self.clamp_selection(sel);
        if a == b {
            return a;
        }
        if a.para == b.para {
            // Single-paragraph delete.
            let len = b.offset - a.offset;
            remove_chars_in_paragraph(&mut self.paragraphs[a.para], a.offset, len);
            self.total_chars -= len;
            return a;
        }
        // Multi-paragraph: merge [a.para .. b.para] into one paragraph,
        // keeping text before a.offset and text after b.offset.
        // Preserve a bookmark from either side of the merge.
        let removed_chars = self.paragraphs[a.para].char_len() - a.offset
            + self.paragraphs[a.para + 1..b.para]
                .iter()
                .map(Paragraph::char_len)
                .sum::<usize>()
            + b.offset;
        let merged_marked = self.paragraphs[a.para..=b.para]
            .iter()
            .any(|paragraph| paragraph.style.marked);
        let mut merged = std::mem::take(&mut self.paragraphs[a.para]);
        let tail = {
            let bp = &self.paragraphs[b.para];
            slice_paragraph(bp, b.offset, bp.char_len())
        };
        // Drop chars from `merged` after a.offset.
        let merged_len = merged.char_len();
        if a.offset < merged_len {
            remove_chars_in_paragraph(&mut merged, a.offset, merged_len - a.offset);
        }
        // Append tail.
        for r in tail.runs.iter() {
            Arc::make_mut(&mut merged.runs).push(r.clone());
        }
        merged.style.marked = merged_marked;
        merged.normalize();

        // Remove paragraphs a.para..=b.para, then insert merged at a.para.
        let end = b.para + 1;
        self.paragraphs.splice(a.para..end, std::iter::once(merged));
        self.total_chars -= removed_chars;
        a
    }

    /// Delete one char backwards from caret (Backspace). Returns new caret.
    pub fn backspace_raw(&mut self, at: Caret) -> Caret {
        if at.offset > 0 {
            // Count chars to delete (handle combining marks minimally: delete 1 char).
            remove_chars_in_paragraph(&mut self.paragraphs[at.para], at.offset - 1, 1);
            self.total_chars -= 1;
            return Caret {
                para: at.para,
                offset: at.offset - 1,
            };
        }
        // At paragraph start: merge with previous.
        if at.para == 0 {
            return at;
        }
        let prev_len = self.para_len(at.para - 1);
        let sel = Selection {
            anchor: Caret {
                para: at.para - 1,
                offset: prev_len,
            },
            caret: Caret {
                para: at.para,
                offset: 0,
            },
        };
        self.delete_range_raw(sel)
    }

    /// Delete one char forwards from caret (Delete). Returns new caret.
    pub fn delete_forward_raw(&mut self, at: Caret) -> Caret {
        let plen = self.para_len(at.para);
        if at.offset < plen {
            remove_chars_in_paragraph(&mut self.paragraphs[at.para], at.offset, 1);
            self.total_chars -= 1;
            return at;
        }
        if at.para + 1 < self.paragraphs.len() {
            let sel = Selection {
                anchor: at,
                caret: Caret {
                    para: at.para + 1,
                    offset: 0,
                },
            };
            return self.delete_range_raw(sel);
        }
        at
    }

    // ---- high-level ops with undo ----

    pub fn edit_insert(&mut self, at: Caret, s: &str) -> Caret {
        if s.is_empty() {
            return self.clamp_caret(at);
        }
        let at = self.clamp_caret(at);
        self.begin_edit(at);
        let c = self.insert_raw(at, s);
        self.commit();
        c
    }

    pub fn edit_backspace(&mut self, at: Caret) -> Caret {
        let at = self.clamp_caret(at);
        if at == Caret::ZERO {
            return at;
        }
        self.begin_grouped_edit(at, UndoGroup::Backspace { next: at });
        let c = self.backspace_raw(at);
        self.commit();
        self.undo_group = Some(UndoGroup::Backspace { next: c });
        c
    }

    pub fn edit_delete_forward(&mut self, at: Caret) -> Caret {
        let at = self.clamp_caret(at);
        if at == self.end_caret() {
            return at;
        }
        self.begin_grouped_edit(at, UndoGroup::Delete { next: at });
        let c = self.delete_forward_raw(at);
        self.commit();
        self.undo_group = Some(UndoGroup::Delete { next: c });
        c
    }

    pub fn edit_delete_selection(&mut self, sel: Selection) -> Caret {
        if sel.is_empty() {
            return sel.caret;
        }
        self.begin_edit(sel.caret);
        let c = self.delete_range_raw(sel);
        self.commit();
        c
    }

    /// Replace selection with `s`. Returns new caret.
    pub fn edit_replace(&mut self, sel: Selection, s: &str) -> Caret {
        if sel.is_empty() && s.is_empty() {
            return self.clamp_caret(sel.caret);
        }
        self.begin_edit(sel.caret);
        let at = if sel.is_empty() {
            sel.caret
        } else {
            self.delete_range_raw(sel)
        };
        let c = self.insert_raw(at, s);
        self.commit();
        c
    }

    /// Like [`edit_replace`](Self::edit_replace) but the inserted text uses the
    /// explicit `style` (the editor carry style) rather than inheriting the
    /// surrounding run's style.
    pub fn edit_replace_with_style(&mut self, sel: Selection, s: &str, style: &TextStyle) -> Caret {
        if sel.is_empty() && s.is_empty() {
            return self.clamp_caret(sel.caret);
        }
        let grouped = sel.is_empty() && !s.contains('\n');
        let at = self.clamp_caret(sel.caret);
        if grouped {
            self.begin_grouped_edit(at, UndoGroup::Insert { next: at });
        } else {
            self.begin_edit(sel.caret);
        }
        let at = if sel.is_empty() {
            at
        } else {
            self.delete_range_raw(sel)
        };
        let c = self.insert_raw_with_style(at, s, style);
        self.commit();
        self.undo_group = grouped.then_some(UndoGroup::Insert { next: c });
        c
    }

    // ---- styling ----

    /// Apply `modifier` to every run overlapping the selection. The selection
    /// is split at boundaries so only covered characters are affected.
    pub fn apply_style<F>(&mut self, sel: Selection, modifier: F)
    where
        F: Fn(&mut TextStyle),
    {
        let (a, b) = self.clamp_selection(sel);
        self.begin_edit(sel.caret);
        if a.para == b.para {
            modify_range_in_paragraph(&mut self.paragraphs[a.para], a.offset, b.offset, &modifier);
        } else {
            // First paragraph: from a.offset .. end.
            let end0 = self.para_len(a.para);
            modify_range_in_paragraph(&mut self.paragraphs[a.para], a.offset, end0, &modifier);
            // Middle full paragraphs.
            for p in &mut self.paragraphs[a.para + 1..b.para] {
                let plen = p.char_len();
                modify_range_in_paragraph(p, 0, plen, &modifier);
            }
            // Last paragraph: 0 .. b.offset.
            modify_range_in_paragraph(&mut self.paragraphs[b.para], 0, b.offset, &modifier);
        }
        self.commit();
    }

    /// Set block kind for the paragraphs overlapping the selection.
    pub fn set_paragraph_kind(&mut self, sel: Selection, kind: ParagraphKind) {
        let (a, b) = self.clamp_selection(sel);
        self.begin_edit(sel.caret);
        for p in &mut self.paragraphs[a.para..=b.para] {
            p.style.kind = kind.clone();
            p.touch_layout();
        }
        self.commit();
    }

    /// Cycle paragraph alignment.
    pub fn set_paragraph_align(&mut self, sel: Selection, align: Align) {
        let (a, b) = self.clamp_selection(sel);
        self.begin_edit(sel.caret);
        for p in &mut self.paragraphs[a.para..=b.para] {
            p.style.align = align;
            p.touch_layout();
        }
        self.commit();
    }

    /// Toggle the bookmark marker on one logical line. Mark changes are part
    /// of document history and autosave just like other paragraph metadata.
    pub fn toggle_paragraph_mark(&mut self, paragraph: usize, caret: Caret) -> Option<bool> {
        if paragraph >= self.paragraphs.len() {
            return None;
        }
        self.begin_edit(caret);
        let marked = !self.paragraphs[paragraph].style.marked;
        self.paragraphs[paragraph].style.marked = marked;
        self.commit();
        Some(marked)
    }

    /// Increase / decrease list nesting level for paragraphs in selection.
    pub fn adjust_list_level(&mut self, sel: Selection, delta: i8) {
        let (a, b) = self.clamp_selection(sel);
        self.begin_edit(sel.caret);
        for p in &mut self.paragraphs[a.para..=b.para] {
            match &mut p.style.kind {
                ParagraphKind::Bullet { level } => {
                    *level = ((*level as i8) + delta).clamp(0, 6) as u8;
                }
                ParagraphKind::Numbered { level } => {
                    *level = ((*level as i8) + delta).clamp(0, 6) as u8;
                }
                _ => {}
            }
            p.touch_layout();
        }
        self.commit();
    }

    /// Indent/outdent all logical lines touched by the selection. List items
    /// change nesting level; ordinary paragraphs use their block indent.
    pub fn adjust_paragraph_indent(&mut self, sel: Selection, delta: i8) {
        let (start, end) = self.selected_paragraph_range(sel);
        let would_change = self.paragraphs[start..=end].iter().any(|paragraph| {
            let current = match paragraph.style.kind {
                ParagraphKind::Bullet { level } | ParagraphKind::Numbered { level } => level,
                _ => paragraph.style.indent,
            };
            ((current as i8) + delta).clamp(0, 6) as u8 != current
        });
        if !would_change {
            return;
        }

        self.begin_edit(sel.caret);
        for paragraph in &mut self.paragraphs[start..=end] {
            match &mut paragraph.style.kind {
                ParagraphKind::Bullet { level } | ParagraphKind::Numbered { level } => {
                    *level = ((*level as i8) + delta).clamp(0, 6) as u8;
                }
                _ => {
                    paragraph.style.indent =
                        ((paragraph.style.indent as i8) + delta).clamp(0, 6) as u8;
                }
            }
            paragraph.touch_layout();
        }
        self.commit();
    }

    /// Outdent every logical line touched by the selection by one editor tab
    /// stop. Literal leading spaces/tabs take priority so pasted or imported
    /// indented text behaves like it does in a code editor. Lines without
    /// leading whitespace fall back to their structural paragraph/list indent.
    /// The returned selection accounts for any removed characters.
    pub fn outdent_paragraphs(&mut self, sel: Selection, tab_width: usize) -> Selection {
        let (start, end) = self.selected_paragraph_range(sel);
        let tab_width = tab_width.max(1);
        let would_change = self.paragraphs[start..=end].iter().any(|paragraph| {
            leading_outdent_range(paragraph, tab_width).is_some()
                || paragraph_indent_level(paragraph) > 0
        });
        if !would_change {
            return sel;
        }

        self.begin_edit(sel.caret);
        let mut adjusted = sel;
        for paragraph_index in start..=end {
            let removal = leading_outdent_range(&self.paragraphs[paragraph_index], tab_width);
            if let Some((offset, len)) = removal {
                remove_chars_in_paragraph(&mut self.paragraphs[paragraph_index], offset, len);
                adjusted.anchor =
                    shift_caret_after_removal(adjusted.anchor, paragraph_index, offset, len);
                adjusted.caret =
                    shift_caret_after_removal(adjusted.caret, paragraph_index, offset, len);
            } else {
                decrement_paragraph_indent(&mut self.paragraphs[paragraph_index]);
            }
        }
        self.commit();
        adjusted
    }

    /// Replace one paragraph with a horizontal divider and append a fresh body
    /// paragraph for continued typing. The conversion is one undoable edit.
    pub fn convert_paragraph_to_divider(&mut self, paragraph: usize, caret: Caret) -> Caret {
        let paragraph = paragraph.min(self.paragraphs.len() - 1);
        self.begin_edit(caret);
        let marked = self.paragraphs[paragraph].style.marked;
        self.total_chars -= self.paragraphs[paragraph].char_len();
        let mut divider = Paragraph::new_body();
        divider.style.kind = ParagraphKind::Divider;
        divider.style.marked = marked;
        self.paragraphs[paragraph] = divider;
        self.paragraphs.insert(paragraph + 1, Paragraph::new_body());
        self.commit();
        Caret {
            para: paragraph + 1,
            offset: 0,
        }
    }

    /// Move the selected paragraph block one line up (`direction < 0`) or down
    /// (`direction > 0`), preserving rich paragraph/run structure.
    pub fn move_selected_paragraphs(&mut self, sel: Selection, direction: i8) -> Selection {
        let (start, end) = self.selected_paragraph_range(sel);
        let delta = if direction < 0 {
            if start == 0 {
                return sel;
            }
            -1isize
        } else {
            if end + 1 >= self.paragraphs.len() {
                return sel;
            }
            1isize
        };

        self.begin_edit(sel.caret);
        if delta < 0 {
            self.paragraphs[start - 1..=end].rotate_left(1);
        } else {
            self.paragraphs[start..=end + 1].rotate_right(1);
        }
        self.commit();

        Selection {
            anchor: shift_caret_paragraph(sel.anchor, delta),
            caret: shift_caret_paragraph(sel.caret, delta),
        }
    }

    /// Duplicate the selected paragraph block above (`direction < 0`) or below
    /// (`direction > 0`). The returned selection follows the new copy, matching
    /// common editor behavior.
    pub fn duplicate_selected_paragraphs(&mut self, sel: Selection, direction: i8) -> Selection {
        let (start, end) = self.selected_paragraph_range(sel);
        let copies = self.paragraphs[start..=end].to_vec();
        let copied_chars = copies.iter().map(Paragraph::char_len).sum::<usize>();
        let count = copies.len();
        self.begin_edit(sel.caret);
        let insert_at = if direction < 0 { start } else { end + 1 };
        self.paragraphs.splice(insert_at..insert_at, copies);
        self.total_chars += copied_chars;
        self.commit();

        if direction < 0 {
            sel
        } else {
            let delta = count as isize;
            Selection {
                anchor: shift_caret_paragraph(sel.anchor, delta),
                caret: shift_caret_paragraph(sel.caret, delta),
            }
        }
    }

    /// Delete the current logical line or every whole line touched by the
    /// selection. The document invariant of at least one paragraph is kept.
    pub fn delete_selected_paragraphs(&mut self, sel: Selection) -> Selection {
        let (start, end) = self.selected_paragraph_range(sel);
        let preferred_offset = sel.caret.offset;
        let removed_chars = self.paragraphs[start..=end]
            .iter()
            .map(Paragraph::char_len)
            .sum::<usize>();
        self.begin_edit(sel.caret);
        self.paragraphs.drain(start..=end);
        self.total_chars -= removed_chars;
        if self.paragraphs.is_empty() {
            self.paragraphs.push(Paragraph::new_body());
        }
        self.commit();

        let para = start.min(self.paragraphs.len() - 1);
        Selection::caret_only(Caret {
            para,
            offset: preferred_offset.min(self.para_len(para)),
        })
    }

    /// Paragraph range touched by a selection, using editor-style line rules:
    /// a selection ending at column zero does not include that final line.
    fn selected_paragraph_range(&self, sel: Selection) -> (usize, usize) {
        let (start, mut end) = self.clamp_selection(sel);
        if end.para > start.para && end.offset == 0 {
            end.para -= 1;
        }
        (start.para, end.para)
    }

    /// Insert `new_paras` paragraphs immediately after paragraph index `after`.
    /// Records an undo entry.
    pub fn splice_paragraphs_after(&mut self, after: usize, new_paras: Vec<Paragraph>) {
        let para = after.min(self.paragraphs.len().saturating_sub(1));
        let caret = Caret {
            para,
            offset: self.para_len(para),
        };
        self.splice_paragraphs_after_at(after, caret, new_paras);
    }

    pub fn splice_paragraphs_after_at(
        &mut self,
        after: usize,
        caret: Caret,
        new_paras: Vec<Paragraph>,
    ) {
        let inserted_chars = new_paras.iter().map(Paragraph::char_len).sum::<usize>();
        self.begin_edit(caret);
        let insert_pos = (after + 1).min(self.paragraphs.len());
        self.paragraphs.splice(insert_pos..insert_pos, new_paras);
        self.total_chars += inserted_chars;
        self.commit();
    }

    /// Read-only access to paragraph at index (for layout).
    pub fn paragraph(&self, idx: usize) -> Option<&Paragraph> {
        self.paragraphs.get(idx)
    }
}

fn shift_caret_paragraph(caret: Caret, delta: isize) -> Caret {
    Caret {
        para: caret.para.saturating_add_signed(delta),
        offset: caret.offset,
    }
}

fn paragraph_indent_level(paragraph: &Paragraph) -> u8 {
    match paragraph.style.kind {
        ParagraphKind::Bullet { level } | ParagraphKind::Numbered { level } => level,
        _ => paragraph.style.indent,
    }
}

fn decrement_paragraph_indent(paragraph: &mut Paragraph) {
    match &mut paragraph.style.kind {
        ParagraphKind::Bullet { level } | ParagraphKind::Numbered { level } => {
            *level = level.saturating_sub(1);
        }
        _ => {
            paragraph.style.indent = paragraph.style.indent.saturating_sub(1);
        }
    }
    paragraph.touch_layout();
}

/// Return the character range that removes one visual indentation level from
/// the end of a paragraph's leading ASCII whitespace. Removing from the end of
/// the prefix preserves earlier tab stops (six spaces become four, not two).
fn leading_outdent_range(paragraph: &Paragraph, tab_width: usize) -> Option<(usize, usize)> {
    let mut leading_chars = 0usize;
    let mut columns = 0usize;
    for ch in paragraph.runs.iter().flat_map(|run| run.text.chars()) {
        match ch {
            ' ' => columns += 1,
            '\t' => columns += tab_width - (columns % tab_width),
            _ => break,
        }
        leading_chars += 1;
    }
    if leading_chars == 0 {
        return None;
    }

    let columns_to_remove = match columns % tab_width {
        0 => tab_width.min(columns),
        remainder => remainder,
    };
    let target_columns = columns - columns_to_remove;
    let mut target_chars = 0usize;
    let mut current_columns = 0usize;
    for ch in paragraph
        .runs
        .iter()
        .flat_map(|run| run.text.chars())
        .take(leading_chars)
    {
        if current_columns == target_columns {
            break;
        }
        current_columns += match ch {
            ' ' => 1,
            '\t' => tab_width - (current_columns % tab_width),
            _ => 0,
        };
        target_chars += 1;
    }

    Some((target_chars, leading_chars - target_chars))
}

fn shift_caret_after_removal(caret: Caret, paragraph: usize, start: usize, len: usize) -> Caret {
    if caret.para != paragraph || caret.offset <= start {
        return caret;
    }
    let end = start + len;
    Caret {
        para: caret.para,
        offset: if caret.offset < end {
            start
        } else {
            caret.offset - len
        },
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

// ---- paragraph-level helpers ----

/// Insert text at a char offset within a paragraph, splitting runs as needed.
fn insert_text_at_offset(para: &mut Paragraph, offset: usize, s: &str) {
    if s.is_empty() {
        return;
    }
    let style = current_style_at(para, offset);
    insert_text_at_offset_with_style(para, offset, s, style);
}

/// Insert text at a char offset with an explicit style (does not inherit the
/// surrounding run's style). Used so typed text honors the editor carry style.
fn insert_text_at_offset_with_style(
    para: &mut Paragraph,
    offset: usize,
    s: &str,
    style: TextStyle,
) {
    if s.is_empty() {
        return;
    }
    let inserted_chars = s.chars().count();
    if para.runs.is_empty() {
        para.char_len += inserted_chars;
        Arc::make_mut(&mut para.runs).push(TextRun {
            text: Arc::new(s.to_string()),
            style,
        });
        para.touch_layout();
        return;
    }

    let target = offset.min(para.char_len());
    if target == para.char_len() && para.runs.last().is_some_and(|run| run.style == style) {
        let runs = Arc::make_mut(&mut para.runs);
        Arc::make_mut(&mut runs.last_mut().expect("checked above").text).push_str(s);
        para.char_len += inserted_chars;
        para.touch_layout();
        return;
    }
    let mut position = 0usize;
    for index in 0..para.runs.len() {
        let run_len = para.runs[index].text.chars().count();
        if target > position + run_len {
            position += run_len;
            continue;
        }

        let local_offset = target - position;
        let byte_offset = char_to_byte_offset(&para.runs[index].text, local_offset);
        if para.runs[index].style == style {
            para.char_len += inserted_chars;
            let runs = Arc::make_mut(&mut para.runs);
            Arc::make_mut(&mut runs[index].text).insert_str(byte_offset, s);
            para.touch_layout();
            return;
        }

        // Only a style boundary needs a local run split. Move the existing run
        // out instead of cloning the entire paragraph.
        let mut original = Arc::make_mut(&mut para.runs).remove(index);
        let original_style = original.style.clone();
        let right = Arc::make_mut(&mut original.text).split_off(byte_offset);
        let mut replacement = Vec::with_capacity(3);
        if !original.text.is_empty() {
            replacement.push(original);
        }
        replacement.push(TextRun {
            text: Arc::new(s.to_string()),
            style,
        });
        if !right.is_empty() {
            replacement.push(TextRun {
                text: Arc::new(right),
                style: original_style,
            });
        }
        Arc::make_mut(&mut para.runs).splice(index..index, replacement);
        para.normalize();
        return;
    }

    // Defensive fallback for a clamped offset after the final run.
    Arc::make_mut(&mut para.runs).push(TextRun {
        text: Arc::new(s.to_string()),
        style,
    });
    para.normalize();
}

fn char_to_byte_offset(text: &str, char_offset: usize) -> usize {
    text.char_indices()
        .nth(char_offset)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

fn char_range_to_byte_range(text: &str, start: usize, end: usize) -> (usize, usize) {
    debug_assert!(start <= end);
    let mut byte_start = if start == 0 { 0 } else { text.len() };
    let mut byte_end = text.len();
    for (char_index, (byte_index, _)) in text.char_indices().enumerate() {
        if char_index == start {
            byte_start = byte_index;
        }
        if char_index == end {
            byte_end = byte_index;
            break;
        }
    }
    (byte_start, byte_end)
}

fn remove_chars_in_paragraph(para: &mut Paragraph, offset: usize, len: usize) {
    if len == 0 {
        return;
    }
    if len == 1 && offset + 1 == para.char_len() {
        let runs = Arc::make_mut(&mut para.runs);
        if let Some(last) = runs.last_mut() {
            Arc::make_mut(&mut last.text).pop();
            if last.text.is_empty() {
                runs.pop();
            }
            para.char_len -= 1;
            para.touch_layout();
            return;
        }
    }
    let end = offset.saturating_add(len);
    let mut position = 0usize;
    for run in Arc::make_mut(&mut para.runs) {
        let run_len = run.text.chars().count();
        let run_start = position;
        let run_end = position + run_len;
        position = run_end;
        if run_end <= offset || run_start >= end {
            continue;
        }
        let local_start = offset.saturating_sub(run_start).min(run_len);
        let local_end = end.saturating_sub(run_start).min(run_len);
        let (byte_start, byte_end) =
            char_range_to_byte_range(run.text.as_str(), local_start, local_end);
        Arc::make_mut(&mut run.text).replace_range(byte_start..byte_end, "");
    }
    para.normalize();
}

/// Modify styles of chars in [start, end) within one paragraph.
fn modify_range_in_paragraph<F>(para: &mut Paragraph, start: usize, end: usize, f: &F)
where
    F: Fn(&mut TextStyle),
{
    if start >= end {
        return;
    }
    let (before, rest) = split_paragraph_at(para, start);
    let (mut mid, after) = split_paragraph_at(&rest, end - start);
    for r in Arc::make_mut(&mut mid.runs) {
        f(&mut r.style);
    }
    let mut runs = Vec::with_capacity(before.runs.len() + mid.runs.len() + after.runs.len());
    runs.extend(before.runs.iter().cloned());
    runs.extend(mid.runs.iter().cloned());
    runs.extend(after.runs.iter().cloned());
    para.runs = Arc::new(runs);
    para.normalize();
}

/// Return a sub-paragraph containing chars in [start, end).
fn slice_paragraph(para: &Paragraph, start: usize, end: usize) -> Paragraph {
    let (_before, rest) = split_paragraph_at(para, start);
    let (mid, _after) = split_paragraph_at(&rest, end - start);
    mid
}

/// Style in effect just before `offset` (used when inserting new chars so they
/// inherit the surrounding style). Falls back to default at offset 0.
fn current_style_at(para: &Paragraph, offset: usize) -> TextStyle {
    let mut pos = 0usize;
    for r in para.runs.iter() {
        let len = r.text.chars().count();
        if pos + len >= offset && offset > 0 {
            return r.style.clone();
        }
        pos += len;
    }
    // If offset == end, inherit last run's style.
    if let Some(last) = para.runs.last() {
        if offset >= pos {
            return last.style.clone();
        }
    }
    TextStyle::default()
}

// ===================== tests =====================
#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "manual performance benchmark"]
    fn benchmark_large_document_grouped_typing() {
        let mut source = String::with_capacity(800_000);
        for _ in 0..10_000 {
            source.push_str("The quick brown fox jumps over the lazy dog 中文😀\n");
        }
        source.pop();
        let mut document = Document::from_plain_text(&source);
        let mut caret = document.end_caret();
        let style = TextStyle::default();

        let started = std::time::Instant::now();
        for _ in 0..1_000 {
            caret = document.edit_replace_with_style(Selection::caret_only(caret), "x", &style);
        }
        let elapsed = started.elapsed();
        eprintln!(
            "grouped typing: 1000 chars / 10000 paragraphs = {:?} ({:?}/char)",
            elapsed,
            elapsed / 1_000
        );
        assert_eq!(document.undo_stack.len(), 1);
        assert_cached_total_chars(&document);
    }

    fn para(idx: usize, off: usize) -> Caret {
        Caret {
            para: idx,
            offset: off,
        }
    }

    /// Build a selection between two carets.
    fn sel2(a: Caret, b: Caret) -> Selection {
        Selection {
            anchor: a,
            caret: b,
        }
    }

    /// Build a Document from plain text lines (split on '\n').
    fn doc_from_lines(lines: &str) -> Document {
        Document::from_plain_text(lines)
    }

    /// Collect all run texts of a paragraph into one string.
    fn para_text(d: &Document, idx: usize) -> String {
        d.paragraph(idx).map(|p| p.text()).unwrap_or_default()
    }

    fn assert_cached_total_chars(d: &Document) {
        let actual = d.paragraphs.iter().map(Paragraph::char_len).sum::<usize>();
        assert_eq!(d.total_chars(), actual);
    }

    // ---- construction & basic accessors ----

    #[test]
    fn empty_doc_has_one_empty_paragraph() {
        let d = Document::new();
        assert_eq!(d.paragraph_count(), 1);
        assert_eq!(d.para_len(0), 0);
        assert_eq!(d.total_chars(), 0);
        assert!(d.paragraph(0).unwrap().runs.is_empty());
        assert!(!d.dirty(), "fresh document should not be dirty");
    }

    #[test]
    fn independently_loaded_documents_have_distinct_cache_generations() {
        let first = Document::from_plain_text("first");
        let second = Document::from_plain_text("second");
        assert_ne!(first.generation(), second.generation());
    }

    #[test]
    fn from_plain_text_splits_paragraphs_on_newlines() {
        let d = doc_from_lines("alpha\nbeta\n\ngamma");
        assert_eq!(d.paragraph_count(), 4);
        assert_eq!(para_text(&d, 0), "alpha");
        assert_eq!(para_text(&d, 1), "beta");
        assert_eq!(para_text(&d, 2), "");
        assert_eq!(para_text(&d, 3), "gamma");
        assert_eq!(d.total_chars(), "alphabeta".len() + "gamma".len());
    }

    #[test]
    fn from_plain_text_handles_empty_and_trailing_newline() {
        let d = Document::from_plain_text("");
        assert_eq!(d.paragraph_count(), 1);
        // A single trailing newline yields two paragraphs (second empty).
        let d = Document::from_plain_text("hi\n");
        assert_eq!(d.paragraph_count(), 2);
        assert_eq!(para_text(&d, 0), "hi");
        assert_eq!(para_text(&d, 1), "");
    }

    #[test]
    fn cached_total_chars_tracks_text_and_structural_edits() {
        let mut d = doc_from_lines("ab\n中😀\nxyz");
        assert_cached_total_chars(&d);

        d.edit_insert(para(0, 1), "你\nQ");
        assert_cached_total_chars(&d);

        d.edit_delete_selection(sel2(para(0, 1), para(2, 1)));
        assert_cached_total_chars(&d);

        d.duplicate_selected_paragraphs(Selection::caret_only(para(0, 0)), 1);
        assert_cached_total_chars(&d);

        d.convert_paragraph_to_divider(0, Caret::ZERO);
        assert_cached_total_chars(&d);

        d.undo();
        assert_cached_total_chars(&d);
        d.redo();
        assert_cached_total_chars(&d);
    }

    // ---- caret clamping ----

    #[test]
    fn clamp_caret_bounds_to_valid_ranges() {
        let d = doc_from_lines("ab\ncde");
        // Out-of-range para clamps to last.
        let c = d.clamp_caret(para(99, 0));
        assert_eq!(c, para(1, 0));
        // Out-of-range offset clamps to para length.
        let c = d.clamp_caret(para(0, 99));
        assert_eq!(c, para(0, 2));
        // Offset one-past-end is allowed (insertion point).
        let c = d.clamp_caret(para(1, 3));
        assert_eq!(c, para(1, 3));
    }

    #[test]
    fn end_caret_points_to_document_end() {
        let d = doc_from_lines("ab\ncde");
        assert_eq!(d.end_caret(), para(1, 3));
    }

    // ---- insertion ----

    #[test]
    fn insert_raw_appends_into_single_paragraph() {
        let mut d = doc_from_lines("hello");
        let caret = d.insert_raw(para(0, 5), " world");
        assert_eq!(caret, para(0, 11));
        assert_eq!(para_text(&d, 0), "hello world");
        assert_eq!(d.paragraph_count(), 1);
    }

    #[test]
    fn insert_raw_in_middle_splits_run_text_correctly() {
        let mut d = doc_from_lines("hello");
        let caret = d.insert_raw(para(0, 2), "XYZ");
        assert_eq!(caret, para(0, 5));
        assert_eq!(para_text(&d, 0), "heXYZllo");
    }

    #[test]
    fn insert_raw_with_newline_creates_new_paragraph() {
        let mut d = doc_from_lines("hello world");
        // Insert a newline between "hello" and " world".
        let caret = d.insert_raw(para(0, 5), "\n");
        assert_eq!(d.paragraph_count(), 2);
        assert_eq!(para_text(&d, 0), "hello");
        assert_eq!(para_text(&d, 1), " world");
        assert_eq!(caret, para(1, 0));
    }

    #[test]
    fn insert_raw_multiline_spawns_multiple_paragraphs() {
        let mut d = doc_from_lines("ab\nef");
        // In paragraph 0 ("ab") at offset 1, insert "X\nY\nZ".
        // Original "ab" splits at offset 1 -> before="a", after="b".
        // parts = ["X","Y","Z"]; before gets "X" appended -> "aX";
        // "Y" -> new para; "Z" (last) + after "b" -> "Zb".
        // Original para 1 ("ef") shifts to index 3.
        let caret = d.insert_raw(para(0, 1), "X\nY\nZ");
        assert_eq!(d.paragraph_count(), 4);
        assert_eq!(para_text(&d, 0), "aX");
        assert_eq!(para_text(&d, 1), "Y");
        assert_eq!(para_text(&d, 2), "Zb");
        assert_eq!(para_text(&d, 3), "ef");
        assert_eq!(caret, para(2, 1));
    }

    // ---- deletion ----

    #[test]
    fn delete_range_raw_within_one_paragraph() {
        let mut d = doc_from_lines("hello world");
        let caret = d.delete_range_raw(sel2(para(0, 5), para(0, 11)));
        assert_eq!(caret, para(0, 5));
        assert_eq!(para_text(&d, 0), "hello");
        assert_eq!(d.paragraph_count(), 1);
    }

    #[test]
    fn delete_range_raw_across_paragraphs_merges() {
        let mut d = doc_from_lines("hello\nworld");
        // Delete from end of para 0 to start of para 1 (the paragraph break).
        let caret = d.delete_range_raw(sel2(para(0, 5), para(1, 0)));
        assert_eq!(caret, para(0, 5));
        assert_eq!(d.paragraph_count(), 1);
        assert_eq!(para_text(&d, 0), "helloworld");
    }

    #[test]
    fn delete_range_raw_collapsing_full_paragraphs() {
        let mut d = doc_from_lines("aa\nbb\ncc\ndd");
        // Virtual plain text: "aa\nbb\ncc\ndd". Deleting para(1,0)..para(2,2)
        // removes the substring "bb\ncc", leaving "aa\n\ndd" -> 3 paragraphs,
        // with an empty paragraph between "aa" and "dd" (the newline before bb
        // and after cc are preserved). This matches plain-text semantics.
        let caret = d.delete_range_raw(sel2(para(1, 0), para(2, 2)));
        assert_eq!(caret, para(1, 0));
        assert_eq!(d.paragraph_count(), 3);
        assert_eq!(para_text(&d, 0), "aa");
        assert_eq!(para_text(&d, 1), "");
        assert_eq!(para_text(&d, 2), "dd");
    }

    #[test]
    fn delete_range_raw_empty_selection_is_noop() {
        let mut d = doc_from_lines("hello");
        let caret = d.delete_range_raw(sel2(para(0, 2), para(0, 2)));
        assert_eq!(caret, para(0, 2));
        assert_eq!(para_text(&d, 0), "hello");
    }

    // ---- backspace / forward delete ----

    #[test]
    fn backspace_raw_within_paragraph() {
        let mut d = doc_from_lines("hello");
        let caret = d.backspace_raw(para(0, 5));
        assert_eq!(caret, para(0, 4));
        assert_eq!(para_text(&d, 0), "hell");
    }

    #[test]
    fn backspace_raw_at_paragraph_start_merges_with_previous() {
        let mut d = doc_from_lines("abc\ndef");
        let caret = d.backspace_raw(para(1, 0));
        assert_eq!(caret, para(0, 3));
        assert_eq!(d.paragraph_count(), 1);
        assert_eq!(para_text(&d, 0), "abcdef");
    }

    #[test]
    fn backspace_at_offset_zero_first_paragraph_is_noop() {
        let mut d = doc_from_lines("abc");
        let caret = d.backspace_raw(para(0, 0));
        assert_eq!(caret, para(0, 0));
        assert_eq!(para_text(&d, 0), "abc");
    }

    #[test]
    fn delete_forward_raw_within_paragraph() {
        let mut d = doc_from_lines("hello");
        let caret = d.delete_forward_raw(para(0, 0));
        assert_eq!(caret, para(0, 0));
        assert_eq!(para_text(&d, 0), "ello");
    }

    #[test]
    fn delete_forward_raw_at_paragraph_end_merges_with_next() {
        let mut d = doc_from_lines("abc\ndef");
        let caret = d.delete_forward_raw(para(0, 3));
        assert_eq!(caret, para(0, 3));
        assert_eq!(d.paragraph_count(), 1);
        assert_eq!(para_text(&d, 0), "abcdef");
    }

    // ---- style application & run normalization ----

    #[test]
    fn apply_style_bold_creates_separate_bold_run() {
        let mut d = doc_from_lines("hello");
        d.apply_style(sel2(para(0, 1), para(0, 4)), |s| s.bold = true);
        let p = d.paragraph(0).unwrap();
        // Expect runs: "h"(normal) "ell"(bold) "o"(normal).
        assert_eq!(p.runs.len(), 3);
        assert_eq!(p.runs[0].text.as_str(), "h");
        assert!(!p.runs[0].style.bold);
        assert_eq!(p.runs[1].text.as_str(), "ell");
        assert!(p.runs[1].style.bold);
        assert_eq!(p.runs[2].text.as_str(), "o");
        assert!(!p.runs[2].style.bold);
    }

    #[test]
    fn normalize_merges_adjacent_equal_style_runs() {
        let mut p = Paragraph::new_body();
        // Two adjacent runs with identical style should merge.
        let s = TextStyle::default();
        Arc::make_mut(&mut p.runs).push(TextRun {
            text: Arc::new("foo".to_owned()),
            style: s.clone(),
        });
        Arc::make_mut(&mut p.runs).push(TextRun {
            text: Arc::new("bar".to_owned()),
            style: s.clone(),
        });
        p.normalize();
        assert_eq!(p.runs.len(), 1);
        assert_eq!(p.text(), "foobar");
    }

    #[test]
    fn normalize_prunes_empty_runs() {
        let mut p = Paragraph::new_body();
        Arc::make_mut(&mut p.runs).push(TextRun {
            text: Arc::new(String::new()),
            style: TextStyle::default(),
        });
        Arc::make_mut(&mut p.runs).push(TextRun {
            text: Arc::new("x".to_owned()),
            style: TextStyle::default(),
        });
        p.normalize();
        assert_eq!(p.runs.len(), 1);
        assert_eq!(p.text(), "x");
    }

    #[test]
    fn apply_style_across_paragraphs_affects_each() {
        let mut d = doc_from_lines("ab\ncd");
        // Select entire content.
        d.apply_style(sel2(para(0, 0), para(1, 2)), |s| s.italic = true);
        for p in &d.paragraphs {
            for r in p.runs.iter() {
                assert!(r.style.italic, "all runs should be italic");
            }
        }
    }

    #[test]
    fn apply_style_color_sets_optional_color_field() {
        let mut d = doc_from_lines("hello");
        let red = Color32::from_rgb(255, 0, 0);
        d.apply_style(sel2(para(0, 0), para(0, 5)), |s| s.color = Some(red));
        assert_eq!(d.paragraph(0).unwrap().runs[0].style.color, Some(red));
    }

    // ---- block operations ----

    #[test]
    fn set_paragraph_kind_changes_block_type() {
        let mut d = doc_from_lines("title\nbody");
        d.set_paragraph_kind(Selection::caret_only(para(0, 0)), ParagraphKind::Heading1);
        assert_eq!(d.paragraph(0).unwrap().style.kind, ParagraphKind::Heading1);
        assert_eq!(d.paragraph(1).unwrap().style.kind, ParagraphKind::Body);
    }

    #[test]
    fn set_paragraph_kind_spans_selection_range() {
        let mut d = doc_from_lines("a\nb\nc");
        d.set_paragraph_kind(sel2(para(0, 0), para(2, 1)), ParagraphKind::Quote);
        for p in &d.paragraphs {
            assert_eq!(p.style.kind, ParagraphKind::Quote);
        }
    }

    #[test]
    fn set_paragraph_align_sets_alignment() {
        let mut d = doc_from_lines("a\nb");
        d.set_paragraph_align(Selection::caret_only(para(1, 0)), Align::Center);
        assert_eq!(d.paragraph(0).unwrap().style.align, Align::Left);
        assert_eq!(d.paragraph(1).unwrap().style.align, Align::Center);
    }

    #[test]
    fn adjust_list_level_clamps_to_zero_and_six() {
        let mut d = doc_from_lines("a\nb\nc");
        d.set_paragraph_kind(
            Selection::caret_only(para(0, 0)),
            ParagraphKind::Bullet { level: 0 },
        );
        // Outdent below 0 is a no-op.
        d.adjust_list_level(Selection::caret_only(para(0, 0)), -1);
        assert_eq!(
            d.paragraph(0).unwrap().style.kind,
            ParagraphKind::Bullet { level: 0 }
        );
        // Indent to max (6).
        for _ in 0..10 {
            d.adjust_list_level(Selection::caret_only(para(0, 0)), 1);
        }
        assert_eq!(
            d.paragraph(0).unwrap().style.kind,
            ParagraphKind::Bullet { level: 6 }
        );
    }

    #[test]
    fn adjust_list_level_only_affects_list_items() {
        let mut d = doc_from_lines("a\nb");
        d.set_paragraph_kind(
            Selection::caret_only(para(0, 0)),
            ParagraphKind::Bullet { level: 1 },
        );
        // para 1 stays Body; indenting should not turn it into a list.
        d.adjust_list_level(sel2(para(0, 0), para(1, 0)), 1);
        assert_eq!(d.paragraph(1).unwrap().style.kind, ParagraphKind::Body);
    }

    #[test]
    fn paragraph_indent_uses_editor_line_selection_rules() {
        let mut d = doc_from_lines("one\ntwo\nthree");
        // Ending at column zero excludes the final line, as in VS Code.
        let selection = sel2(para(0, 1), para(2, 0));
        d.adjust_paragraph_indent(selection, 1);
        assert_eq!(d.paragraph(0).unwrap().style.indent, 1);
        assert_eq!(d.paragraph(1).unwrap().style.indent, 1);
        assert_eq!(d.paragraph(2).unwrap().style.indent, 0);

        d.adjust_paragraph_indent(selection, -1);
        assert_eq!(d.paragraph(0).unwrap().style.indent, 0);
        assert_eq!(d.paragraph(1).unwrap().style.indent, 0);
    }

    #[test]
    fn outdent_removes_one_leading_whitespace_level_from_selected_lines() {
        let original = "      one\n\ttwo\n  three\nfour";
        let mut d = doc_from_lines(original);
        let selection = sel2(para(0, 6), para(3, 0));

        let adjusted = d.outdent_paragraphs(selection, 4);

        assert_eq!(d.to_plain_text(), "    one\ntwo\nthree\nfour");
        assert_eq!(adjusted.anchor, para(0, 4));
        assert_eq!(adjusted.caret, para(3, 0));

        d.undo_with_caret(adjusted.caret)
            .expect("outdent should be undoable as one edit");
        assert_eq!(d.to_plain_text(), original);
    }

    #[test]
    fn outdent_falls_back_to_structural_indent_per_line() {
        let mut d = doc_from_lines("  one\ntwo");
        d.paragraphs[1].style.indent = 1;
        let selection = sel2(para(0, 2), para(1, 3));

        let adjusted = d.outdent_paragraphs(selection, 4);

        assert_eq!(d.to_plain_text(), "one\ntwo");
        assert_eq!(d.paragraphs[1].style.indent, 0);
        assert_eq!(adjusted.anchor, para(0, 0));
        assert_eq!(adjusted.caret, para(1, 3));
    }

    #[test]
    fn divider_conversion_replaces_marker_text_and_is_undoable() {
        let mut d = doc_from_lines("---");
        let caret = d.convert_paragraph_to_divider(0, para(0, 3));

        assert_eq!(caret, para(1, 0));
        assert_eq!(d.paragraph_count(), 2);
        assert!(matches!(
            d.paragraph(0).unwrap().style.kind,
            ParagraphKind::Divider
        ));
        assert_eq!(d.paragraph(0).unwrap().char_len(), 0);
        assert!(matches!(
            d.paragraph(1).unwrap().style.kind,
            ParagraphKind::Body
        ));

        d.undo_with_caret(caret)
            .expect("divider conversion should be undoable");
        assert_eq!(d.to_plain_text(), "---");
        assert_eq!(d.paragraph_count(), 1);
    }

    #[test]
    fn paragraph_mark_is_undoable_and_follows_content_split_at_line_start() {
        let mut d = Document::from_plain_text("first\nsecond");
        assert_eq!(d.toggle_paragraph_mark(1, para(1, 0)), Some(true));
        assert!(d.paragraphs[1].style.marked);

        let caret = d.edit_insert(para(1, 0), "\n");
        assert_eq!(caret, para(2, 0));
        assert!(!d.paragraphs[1].style.marked);
        assert!(d.paragraphs[2].style.marked);

        d.undo_with_caret(caret).expect("undo line split");
        assert_eq!(d.paragraph_count(), 2);
        assert!(d.paragraphs[1].style.marked);
    }

    #[test]
    fn move_selected_paragraphs_preserves_selection_and_rich_content() {
        let mut d = doc_from_lines("one\ntwo\nthree");
        Arc::make_mut(&mut d.paragraphs[1].runs)[0].style.bold = true;
        let selection = Selection::caret_only(para(1, 2));

        let moved = d.move_selected_paragraphs(selection, -1);
        assert_eq!(d.to_plain_text(), "two\none\nthree");
        assert!(d.paragraphs[0].runs[0].style.bold);
        assert_eq!(moved, Selection::caret_only(para(0, 2)));

        d.undo();
        assert_eq!(d.to_plain_text(), "one\ntwo\nthree");
    }

    #[test]
    fn duplicate_selected_paragraphs_follows_the_new_copy() {
        let mut d = doc_from_lines("one\ntwo\nthree");
        let selection = sel2(para(0, 1), para(2, 0));
        let duplicated = d.duplicate_selected_paragraphs(selection, 1);

        assert_eq!(d.to_plain_text(), "one\ntwo\none\ntwo\nthree");
        assert_eq!(duplicated.anchor, para(2, 1));
        assert_eq!(duplicated.caret, para(4, 0));
    }

    #[test]
    fn delete_selected_paragraphs_removes_whole_lines_and_keeps_document_valid() {
        let mut d = doc_from_lines("one\ntwo\nthree");
        let selection = sel2(para(0, 1), para(2, 0));
        let caret = d.delete_selected_paragraphs(selection);
        assert_eq!(d.to_plain_text(), "three");
        assert_eq!(caret, Selection::caret_only(Caret::ZERO));

        d.delete_selected_paragraphs(Selection::caret_only(Caret::ZERO));
        assert_eq!(d.paragraph_count(), 1);
        assert_eq!(d.to_plain_text(), "");

        d.undo();
        assert_eq!(d.to_plain_text(), "three");
    }

    // ---- splice ----

    #[test]
    fn splice_paragraphs_after_inserts_at_correct_position() {
        let mut d = doc_from_lines("a\nb\nc");
        let new = vec![Paragraph::from_text("x"), Paragraph::from_text("y")];
        d.splice_paragraphs_after(1, new);
        assert_eq!(d.paragraph_count(), 5);
        assert_eq!(para_text(&d, 0), "a");
        assert_eq!(para_text(&d, 1), "b");
        assert_eq!(para_text(&d, 2), "x");
        assert_eq!(para_text(&d, 3), "y");
        assert_eq!(para_text(&d, 4), "c");
    }

    #[test]
    fn splice_paragraphs_after_past_end_appends() {
        let mut d = doc_from_lines("only");
        let new = vec![Paragraph::from_text("tail")];
        d.splice_paragraphs_after(99, new);
        assert_eq!(d.paragraph_count(), 2);
        assert_eq!(para_text(&d, 1), "tail");
    }

    // ---- undo / redo ----

    #[test]
    fn undo_restores_previous_content() {
        let mut d = doc_from_lines("hello");
        d.edit_insert(para(0, 5), "!");
        assert_eq!(para_text(&d, 0), "hello!");
        assert!(d.can_undo());
        d.undo();
        assert_eq!(para_text(&d, 0), "hello");
        assert!(!d.can_undo());
    }

    #[test]
    fn redo_reapplies_after_undo() {
        let mut d = doc_from_lines("hello");
        d.edit_insert(para(0, 5), "!");
        d.undo();
        assert!(d.can_redo());
        d.redo();
        assert_eq!(para_text(&d, 0), "hello!");
        assert!(!d.can_redo());
    }

    #[test]
    fn consecutive_editor_typing_uses_one_undo_snapshot() {
        let mut d = Document::new();
        let style = TextStyle::default();
        let mut caret = Caret::ZERO;
        for ch in ["a", "中", "😀", "z"] {
            caret = d.edit_replace_with_style(Selection::caret_only(caret), ch, &style);
        }
        assert_eq!(
            d.undo_stack.len(),
            1,
            "typing must not clone the document per key"
        );
        assert_eq!(d.to_plain_text(), "a中😀z");
        d.undo();
        assert_eq!(d.to_plain_text(), "");
        d.redo();
        assert_eq!(d.to_plain_text(), "a中😀z");
    }

    #[test]
    fn undo_snapshot_shares_untouched_run_and_text_storage() {
        let mut d = doc_from_lines("first\nsecond\nthird");
        d.edit_insert(para(0, 5), "!");
        let snapshot = &d.undo_stack[0].document;

        assert!(
            !Arc::ptr_eq(&d.paragraphs[0].runs, &snapshot.paragraphs[0].runs),
            "the edited paragraph must detach from its snapshot"
        );
        assert!(Arc::ptr_eq(
            &d.paragraphs[1].runs,
            &snapshot.paragraphs[1].runs
        ));
        assert!(Arc::ptr_eq(
            &d.paragraphs[1].runs[0].text,
            &snapshot.paragraphs[1].runs[0].text
        ));
    }

    #[test]
    fn undo_capacity_is_full_for_small_docs_and_memory_bounded_for_large_docs() {
        assert_eq!(undo_capacity(1), MAX_UNDO);
        assert_eq!(undo_capacity(100), MAX_UNDO);

        let huge_document = MAX_UNDO_TABLE_BYTES / size_of::<Paragraph>() + 1;
        assert_eq!(undo_capacity(huge_document), 1);
    }

    #[test]
    fn navigation_boundary_starts_a_new_typing_undo_group() {
        let mut d = Document::new();
        let style = TextStyle::default();
        let a = d.edit_replace_with_style(Selection::caret_only(Caret::ZERO), "a", &style);
        d.break_undo_group();
        d.edit_replace_with_style(Selection::caret_only(a), "b", &style);
        assert_eq!(d.undo_stack.len(), 2);
        d.undo();
        assert_eq!(d.to_plain_text(), "a");
    }

    #[test]
    fn new_edit_after_undo_clears_redo_stack() {
        let mut d = doc_from_lines("hello");
        d.edit_insert(para(0, 5), "A");
        d.edit_insert(para(0, 6), "B");
        d.undo(); // back to "helloA"
        assert!(d.can_redo());
        d.edit_insert(para(0, 6), "C"); // new edit branch
        assert!(!d.can_redo(), "redo stack must be cleared on new edit");
        assert_eq!(para_text(&d, 0), "helloAC");
    }

    #[test]
    fn undo_restores_paragraph_structure() {
        let mut d = doc_from_lines("abc");
        d.edit_insert(para(0, 1), "\n"); // splits into "a" | "bc"
        assert_eq!(d.paragraph_count(), 2);
        d.undo();
        assert_eq!(d.paragraph_count(), 1);
        assert_eq!(para_text(&d, 0), "abc");
    }

    // ---- dirty tracking ----

    #[test]
    fn edits_mark_document_dirty_and_set_clean_clears_it() {
        let mut d = doc_from_lines("hello");
        assert!(!d.dirty());
        d.edit_insert(para(0, 5), "!");
        assert!(d.dirty());
        d.set_clean();
        assert!(!d.dirty());
    }

    #[test]
    fn undo_and_redo_preserve_the_current_save_checkpoint() {
        let mut d = Document::new();
        let style = TextStyle::default();
        let after_a = d.edit_replace_with_style(Selection::caret_only(Caret::ZERO), "a", &style);
        d.set_clean();
        d.edit_replace_with_style(Selection::caret_only(after_a), "b", &style);

        assert!(d.dirty());
        d.undo();
        assert_eq!(d.to_plain_text(), "a");
        assert!(!d.dirty(), "undoing to the saved contents must be clean");
        d.redo();
        assert_eq!(d.to_plain_text(), "ab");
        assert!(d.dirty(), "redoing past the save point must be dirty");
    }

    #[test]
    fn saving_an_undone_state_moves_the_clean_checkpoint() {
        let mut d = Document::new();
        let style = TextStyle::default();
        let after_a = d.edit_replace_with_style(Selection::caret_only(Caret::ZERO), "a", &style);
        d.break_undo_group();
        d.edit_replace_with_style(Selection::caret_only(after_a), "b", &style);
        d.undo();
        d.set_clean();

        d.undo();
        assert_eq!(d.to_plain_text(), "");
        assert!(d.dirty(), "older content differs from the new saved state");
        d.redo();
        assert_eq!(d.to_plain_text(), "a");
        assert!(!d.dirty(), "redo must find the moved save checkpoint");
        d.redo();
        assert_eq!(d.to_plain_text(), "ab");
        assert!(d.dirty());
    }

    #[test]
    fn to_plain_text_roundtrips_paragraphs_with_newlines() {
        let original = "line one\nline two\n\nempty above";
        let d = doc_from_lines(original);
        let out = d.to_plain_text();
        assert_eq!(out, original);
    }

    // ---- unicode handling ----

    #[test]
    fn unicode_graphemes_count_as_single_chars() {
        // "héllo" — 'é' is one char (precomposed). Each char is one offset.
        let mut d = doc_from_lines("héllo");
        assert_eq!(d.para_len(0), 5);
        let caret = d.insert_raw(para(0, 1), "X");
        assert_eq!(caret, para(0, 2));
        assert_eq!(para_text(&d, 0), "hXéllo");
    }

    #[test]
    fn backspace_deletes_one_unicode_char() {
        let mut d = doc_from_lines("日本語");
        let caret = d.backspace_raw(para(0, 3));
        assert_eq!(caret, para(0, 2));
        assert_eq!(para_text(&d, 0), "日本");
    }

    #[test]
    fn selection_ordering_returns_min_max() {
        let sel = sel2(para(2, 4), para(0, 1));
        let (a, b) = sel.ordered();
        assert_eq!(a, para(0, 1));
        assert_eq!(b, para(2, 4));
    }

    #[test]
    fn selection_is_empty_when_anchor_equals_caret() {
        assert!(Selection::caret_only(para(0, 0)).is_empty());
        assert!(!sel2(para(0, 0), para(0, 1)).is_empty());
    }
}

/// Split a paragraph at `offset` into (left_part_with_runs_before, right_part_with_runs_from_offset).
/// Each side preserves the paragraph's block style. The original paragraph is
/// not mutated.
fn split_paragraph_at(para: &Paragraph, offset: usize) -> (Paragraph, Paragraph) {
    let mut left_runs = Vec::new();
    let mut right_runs = Vec::new();
    let mut pos = 0usize;
    for r in para.runs.iter() {
        let len = r.text.chars().count();
        let run_start = pos;
        let run_end = pos + len;
        if run_end <= offset {
            // Entirely left.
            left_runs.push(r.clone());
        } else if run_start >= offset {
            // Entirely right.
            right_runs.push(r.clone());
        } else {
            // Split this run.
            let split_at = offset - run_start;
            let byte_offset = char_to_byte_offset(r.text.as_str(), split_at);
            left_runs.push(TextRun {
                text: Arc::new(r.text[..byte_offset].to_string()),
                style: r.style.clone(),
            });
            right_runs.push(TextRun {
                text: Arc::new(r.text[byte_offset..].to_string()),
                style: r.style.clone(),
            });
        }
        pos = run_end;
    }
    (
        Paragraph::from_parts(para.style.clone(), left_runs),
        Paragraph::from_parts(para.style.clone(), right_runs),
    )
}
