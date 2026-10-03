//! View state for the WYSIWYG editor: caret, selection, scroll, blink.

use crate::doc::{Align, Caret, ParagraphKind, Selection};
use egui::{Color32, Galley, Pos2, Rect, Vec2};
use std::sync::Arc;

/// Shaped text for one paragraph. A monotonic revision makes cache validation
/// O(1); cloning/comparing the paragraph here would still scan all text on
/// every caret-blink frame.
#[derive(Clone)]
pub(crate) struct ParagraphLayoutCache {
    pub source_revision: u64,
    pub text_width_bits: u32,
    pub galley: Arc<Galley>,
}

#[derive(Clone)]
pub(crate) struct ParaLayoutEntry {
    pub index: usize,
    pub origin: Pos2,
    pub size: Vec2,
    pub galley: Arc<Galley>,
    pub marker_text: String,
    pub chrome_left: f32,
    pub block_kind: ParagraphKind,
    pub block_align: Align,
    pub marked: bool,
    pub text_origin: Pos2,
}

#[derive(Clone)]
pub(crate) struct DocumentLayoutCache {
    pub document_generation: u64,
    pub geometry_bits: [u32; 4],
    pub entries: Arc<Vec<ParaLayoutEntry>>,
}

/// Visual theme for the editor surface.
#[derive(Clone)]
pub struct EditorTheme {
    pub bg: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub caret: Color32,
    pub selection: Color32,
    pub quote_bar: Color32,
    pub divider: Color32,
    pub marker: Color32,
    pub heading1: Color32,
    pub heading2: Color32,
    pub heading3: Color32,
}

impl EditorTheme {
    pub fn dark() -> Self {
        Self {
            bg: Color32::from_rgb(0x1E, 0x1E, 0x1E),
            text: Color32::from_rgb(0xD4, 0xD4, 0xD4),
            text_dim: Color32::from_rgb(0x80, 0x80, 0x80),
            caret: Color32::from_rgb(0x4E, 0xC9, 0xB0),
            selection: Color32::from_rgba_premultiplied(0x38, 0x79, 0xFF, 0x80),
            quote_bar: Color32::from_rgb(0x4F, 0x80, 0xA0),
            divider: Color32::from_rgb(0x55, 0x55, 0x55),
            marker: Color32::from_rgb(0x9A, 0xA0, 0xA6),
            heading1: Color32::from_rgb(0xF5, 0xF5, 0xF5),
            heading2: Color32::from_rgb(0xE6, 0xE6, 0xE6),
            heading3: Color32::from_rgb(0xCF, 0xCF, 0xCF),
        }
    }

    pub fn light() -> Self {
        Self {
            bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            text: Color32::from_rgb(0x22, 0x22, 0x22),
            text_dim: Color32::from_rgb(0x88, 0x88, 0x88),
            caret: Color32::from_rgb(0x00, 0x66, 0xCC),
            selection: Color32::from_rgba_premultiplied(0x4D, 0x76, 0xE0, 0x70),
            quote_bar: Color32::from_rgb(0xAA, 0xCC, 0xE0),
            divider: Color32::from_rgb(0xCC, 0xCC, 0xCC),
            marker: Color32::from_rgb(0x55, 0x66, 0x77),
            heading1: Color32::from_rgb(0x11, 0x11, 0x11),
            heading2: Color32::from_rgb(0x22, 0x22, 0x22),
            heading3: Color32::from_rgb(0x33, 0x33, 0x33),
        }
    }
}

impl Default for EditorTheme {
    fn default() -> Self {
        Self::dark()
    }
}

/// Persistent view state across frames.
#[derive(Clone)]
pub struct ViewState {
    pub caret: Caret,
    pub selection: Selection,
    /// Scroll offset within the document (y in px).
    pub scroll_y: f32,
    /// Total content height (px). Updated during paint.
    pub content_height: f32,
    /// Caret blink phase accumulator (seconds).
    pub blink_t: f32,
    /// Whether caret should be visible this frame.
    pub blink_visible: bool,
    /// When true, scroll the caret into view after the next paint.
    pub ensure_visible: bool,
    /// Desired horizontal x while moving through visual rows with Up/Down.
    /// Preserves the column when traversing a temporarily shorter row.
    pub preferred_x: Option<f32>,
    /// Whether the editor has keyboard focus.
    pub has_focus: bool,
    /// Persistent shaped-text cache. Entries are validated against the source
    /// paragraph and available width before reuse.
    pub(crate) layout_cache: Vec<Option<ParagraphLayoutCache>>,
    /// Fully resolved paragraph positions. Reused wholesale on blink/repaint
    /// frames when the document, width, origin and scroll offset are stable.
    pub(crate) document_layout_cache: Option<DocumentLayoutCache>,
    /// Last frame's content rect.
    pub content_rect: Rect,
    /// Pending click count for multi-click (word/paragraph select).
    pub click_count: u32,
    /// Current IME preedit (composition) string, shown inline at the caret
    /// while CJK input is in progress. `None` when not composing.
    pub preedit: Option<String>,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            caret: Caret::ZERO,
            selection: Selection::caret_only(Caret::ZERO),
            scroll_y: 0.0,
            content_height: 0.0,
            blink_t: 0.0,
            blink_visible: true,
            ensure_visible: true,
            preferred_x: None,
            has_focus: false,
            layout_cache: Vec::new(),
            document_layout_cache: None,
            content_rect: Rect::NOTHING,
            click_count: 0,
            preedit: None,
        }
    }
}

impl ViewState {
    pub fn blink_reset(&mut self) {
        self.blink_t = 0.0;
        self.blink_visible = true;
    }

    pub fn blink_step(&mut self, dt: f32) {
        self.blink_t += dt;
        const PERIOD: f32 = 1.06;
        let phase = self.blink_t % PERIOD;
        self.blink_visible = phase < PERIOD * 0.5;
    }
}
