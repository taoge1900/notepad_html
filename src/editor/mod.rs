//! The WYSIWYG rich text editor widget.
//!
//! Architecture:
//!   - [`Editor`] holds the [`Document`] and selection, plus a [`ViewState`]
//!     (scroll, blink, focus).
//!   - Each frame, [`paint`] reflows visible paragraphs via [`LayoutJob`]→`Galley`,
//!     paints them with selection/caret overlays, and handles pointer + keyboard
//!     input.
//!   - All editing commands are exposed as methods on `Editor` so the toolbar
//!     can call them directly (e.g. `editor.toggle_bold()`).

mod paint;
mod view;

pub use paint::{font_choices, install_fonts};
pub use view::{EditorTheme, ViewState};

use crate::doc::{Align, Caret, Document, ParagraphKind, Selection, TextStyle};
use egui::{Color32, FontFamily, Ui};

const EDITOR_TAB_WIDTH: usize = 4;

/// The editor widget. Owns document + view + interaction state.
pub struct Editor {
    pub doc: Document,
    pub view: ViewState,
    /// Pending focus request (e.g. after open/new).
    pub want_focus: bool,
    /// Carry style used when typing at a collapsed caret.
    pub last_style: TextStyle,
}

impl Editor {
    pub fn new() -> Self {
        Self {
            doc: Document::new(),
            view: ViewState::default(),
            want_focus: true,
            last_style: TextStyle::default(),
        }
    }

    pub fn set_document(&mut self, doc: Document) {
        self.doc = doc;
        self.view = ViewState::default();
        self.want_focus = true;
    }

    pub fn plain_text(&self) -> String {
        self.doc.to_plain_text()
    }

    pub fn replace_with_plain_text(&mut self, text: &str) {
        self.set_document(Document::from_plain_text(text));
    }

    // -------- selection helpers --------

    pub fn selection(&self) -> Selection {
        self.view.selection
    }

    pub fn caret(&self) -> Caret {
        self.view.caret
    }

    /// Move caret, optionally extending the selection (Shift). Used internally
    /// by the movement handlers in paint.rs.
    pub fn move_caret_internal(&mut self, target: Caret, extend: bool) {
        self.doc.break_undo_group();
        self.view.preferred_x = None;
        let target = self.doc.clamp_caret(target);
        if extend {
            self.view.selection.caret = target;
        } else {
            self.view.selection = Selection::caret_only(target);
        }
        self.view.caret = target;
        // After a plain caret move (no selection extension), the carry style
        // should follow the surrounding text again — so typing here matches
        // the text around the new caret position.
        if !extend {
            self.sync_last_style();
        }
        self.view.blink_reset();
        self.view.ensure_visible = true;
    }

    // -------- text edits --------

    pub fn insert_text(&mut self, s: &str) {
        self.view.preferred_x = None;
        let sel = self.view.selection;
        // If there's no selection, typed text adopts the carry style
        // (`last_style`), so toggling bold with an empty selection and then
        // typing actually produces bold text. When replacing a selection we
        // keep the carry style as-is too (it represents the "current" typing
        // style).
        if sel.is_empty() {
            let style = self.last_style.clone();
            let c = self.doc.edit_replace_with_style(sel, s, &style);
            self.view.selection = Selection::caret_only(c);
            self.view.caret = c;
        } else {
            let c = self.doc.edit_replace(sel, s);
            self.view.selection = Selection::caret_only(c);
            self.view.caret = c;
            self.sync_last_style();
        }
        self.view.blink_reset();
        self.view.ensure_visible = true;
    }

    /// Insert a normal newline, except for the compact `---` divider shortcut.
    /// The shortcut is intentionally exact and only applies to an unselected
    /// body paragraph with the caret at its end, avoiding surprising changes
    /// inside headings, lists, or longer text.
    pub fn insert_newline(&mut self) {
        let selection = self.view.selection;
        let convert_to_divider = selection.is_empty()
            && self
                .doc
                .paragraph(selection.caret.para)
                .is_some_and(|paragraph| {
                    matches!(paragraph.style.kind, ParagraphKind::Body)
                        && selection.caret.offset == paragraph.char_len()
                        && paragraph.char_len() == 3
                        && paragraph
                            .runs
                            .iter()
                            .flat_map(|run| run.text.chars())
                            .eq("---".chars())
                });

        if convert_to_divider {
            let caret = self
                .doc
                .convert_paragraph_to_divider(selection.caret.para, selection.caret);
            self.finish_block_command(Selection::caret_only(caret));
        } else {
            self.insert_text("\n");
        }
    }

    /// Recompute the carry style (`last_style`) from the runs surrounding the
    /// current caret. Called after the caret moves or a selection collapses so
    /// that subsequent typing naturally matches the surrounding text. A
    /// direct style toggle (bold/italic/...) with an empty selection bypasses
    /// this so the toggled state sticks for the next typed characters.
    pub fn sync_last_style(&mut self) {
        if let Some(st) = self.style_at(self.view.caret) {
            self.last_style = st;
        }
    }

    fn style_at(&self, at: Caret) -> Option<TextStyle> {
        let p = self.doc.paragraphs.get(at.para)?;
        let mut pos = 0usize;
        for r in p.runs.iter() {
            let len = r.text.chars().count();
            if pos + len >= at.offset && at.offset > 0 {
                return Some(r.style.clone());
            }
            pos += len;
        }
        if let Some(last) = p.runs.last() {
            return Some(last.style.clone());
        }
        Some(TextStyle::default())
    }

    pub fn backspace(&mut self) {
        self.view.preferred_x = None;
        let sel = self.view.selection;
        let c = if sel.is_empty() {
            self.doc.edit_backspace(sel.caret)
        } else {
            self.doc.edit_delete_selection(sel)
        };
        self.view.selection = Selection::caret_only(c);
        self.view.caret = c;
        self.view.blink_reset();
        self.view.ensure_visible = true;
    }

    pub fn delete_forward(&mut self) {
        self.view.preferred_x = None;
        let sel = self.view.selection;
        let c = if sel.is_empty() {
            self.doc.edit_delete_forward(sel.caret)
        } else {
            self.doc.edit_delete_selection(sel)
        };
        self.view.selection = Selection::caret_only(c);
        self.view.caret = c;
        self.view.blink_reset();
        self.view.ensure_visible = true;
    }

    // -------- formatting --------

    pub fn toggle_bold(&mut self) {
        self.toggle_bool(|s| s.bold = !s.bold);
    }
    pub fn toggle_italic(&mut self) {
        self.toggle_bool(|s| s.italic = !s.italic);
    }
    pub fn toggle_underline(&mut self) {
        self.toggle_bool(|s| s.underline = !s.underline);
    }
    pub fn toggle_strikethrough(&mut self) {
        self.toggle_bool(|s| s.strikethrough = !s.strikethrough);
    }

    /// Toggle a boolean style across the selection. If the selection is empty,
    /// we flip the carry style (so typing applies it going forward). When a
    /// non-empty selection is formatted, only the selected characters change —
    /// the carry style is left at the selection's pre-format style so typing
    /// continues in the original (un-formatted) style, matching what users
    /// expect from Word/browsers.
    fn toggle_bool<F>(&mut self, apply: F)
    where
        F: Fn(&mut TextStyle),
    {
        let sel = self.view.selection;
        if sel.is_empty() {
            self.doc.break_undo_group();
            (apply)(&mut self.last_style);
            return;
        }
        // Capture the style at the caret side BEFORE formatting, so the carry
        // style reflects the original text rather than the just-applied toggle.
        let carry = self.style_at(sel.caret);
        self.doc.apply_style(sel, apply);
        if let Some(st) = carry {
            self.last_style = st;
        }
    }

    pub fn set_color(&mut self, c: Color32) {
        self.apply_inline(|s| s.color = Some(c));
    }

    /// Toggle the current text color. A uniformly matching selection clears
    /// back to the theme color; mixed or differently colored text receives the
    /// requested color. With a collapsed caret this toggles the typing style.
    pub fn toggle_color(&mut self, c: Color32) {
        let selection = self.view.selection;
        let should_clear = if selection.is_empty() {
            self.last_style.color == Some(c)
        } else {
            self.selected_text_all(selection, |style| style.color == Some(c))
        };
        if should_clear {
            self.clear_color();
        } else {
            self.set_color(c);
        }
    }

    pub fn clear_color(&mut self) {
        self.apply_inline(|s| s.color = None);
    }

    pub fn set_highlight(&mut self, c: Color32) {
        self.apply_inline(|s| s.background = Some(c));
    }

    /// Toggle the current highlight using the same semantics as text color.
    pub fn toggle_highlight(&mut self, c: Color32) {
        let selection = self.view.selection;
        let should_clear = if selection.is_empty() {
            self.last_style.background == Some(c)
        } else {
            self.selected_text_all(selection, |style| style.background == Some(c))
        };
        if should_clear {
            self.clear_highlight();
        } else {
            self.set_highlight(c);
        }
    }

    pub fn clear_highlight(&mut self) {
        self.apply_inline(|s| s.background = None);
    }

    pub fn set_font_size(&mut self, pt: f32) {
        self.apply_inline(move |s| s.size = pt);
    }

    pub fn set_font_family(&mut self, family: FontFamily) {
        self.apply_inline(move |s| s.family = family.clone());
    }

    fn apply_inline<F>(&mut self, f: F)
    where
        F: Fn(&mut TextStyle),
    {
        let sel = self.view.selection;
        if sel.is_empty() {
            self.doc.break_undo_group();
            f(&mut self.last_style);
        } else {
            // Keep the carry style at the pre-format value (see toggle_bool).
            let carry = self.style_at(sel.caret);
            self.doc.apply_style(sel, f);
            if let Some(st) = carry {
                self.last_style = st;
            }
        }
    }

    /// Whether every actual character touched by `selection` satisfies a style
    /// predicate. Paragraph separators have no inline style and are ignored.
    fn selected_text_all<F>(&self, selection: Selection, predicate: F) -> bool
    where
        F: Fn(&TextStyle) -> bool,
    {
        let (start, end) = self.doc.clamp_selection(selection);
        let mut saw_text = false;

        for paragraph_index in start.para..=end.para {
            let paragraph = &self.doc.paragraphs[paragraph_index];
            let range_start = if paragraph_index == start.para {
                start.offset
            } else {
                0
            };
            let range_end = if paragraph_index == end.para {
                end.offset
            } else {
                paragraph.char_len()
            };
            if range_start >= range_end {
                continue;
            }

            let mut run_start = 0usize;
            for run in paragraph.runs.iter() {
                let run_end = run_start + run.text.chars().count();
                if run_start < range_end && range_start < run_end {
                    saw_text = true;
                    if !predicate(&run.style) {
                        return false;
                    }
                }
                run_start = run_end;
                if run_start >= range_end {
                    break;
                }
            }
        }

        saw_text
    }

    pub fn set_paragraph_kind(&mut self, kind: ParagraphKind) {
        self.doc.set_paragraph_kind(self.view.selection, kind);
    }

    pub fn set_align(&mut self, align: Align) {
        self.doc.set_paragraph_align(self.view.selection, align);
    }

    pub fn toggle_line_mark(&mut self, paragraph: usize) {
        if self
            .doc
            .toggle_paragraph_mark(paragraph, self.view.caret)
            .is_some()
        {
            self.view.blink_reset();
        }
    }

    pub fn list_indent(&mut self) {
        self.doc.adjust_paragraph_indent(self.view.selection, 1);
    }

    pub fn list_outdent(&mut self) {
        let selection = self
            .doc
            .outdent_paragraphs(self.view.selection, EDITOR_TAB_WIDTH);
        self.finish_block_command(selection);
    }

    pub fn move_selected_lines(&mut self, direction: i8) {
        let selection = self
            .doc
            .move_selected_paragraphs(self.view.selection, direction);
        self.finish_block_command(selection);
    }

    pub fn duplicate_selected_lines(&mut self, direction: i8) {
        let selection = self
            .doc
            .duplicate_selected_paragraphs(self.view.selection, direction);
        self.finish_block_command(selection);
    }

    pub fn delete_selected_lines(&mut self) {
        let selection = self.doc.delete_selected_paragraphs(self.view.selection);
        self.finish_block_command(selection);
    }

    fn finish_block_command(&mut self, selection: Selection) {
        self.view.selection = selection;
        self.view.caret = selection.caret;
        self.view.preferred_x = None;
        self.view.blink_reset();
        self.view.ensure_visible = true;
        self.sync_last_style();
    }

    pub fn insert_divider(&mut self) {
        let c = self.view.caret;
        let para = c.para;
        let mut divider = crate::doc::Paragraph::new_body();
        divider.style.kind = ParagraphKind::Divider;
        let body = crate::doc::Paragraph::new_body();
        self.doc
            .splice_paragraphs_after_at(para, c, vec![divider, body]);
        let new_caret = Caret {
            para: para + 2,
            offset: 0,
        };
        self.view.selection = Selection::caret_only(new_caret);
        self.view.caret = new_caret;
        self.view.blink_reset();
        self.view.ensure_visible = true;
    }

    // -------- history --------

    pub fn undo(&mut self) {
        if let Some(caret) = self.doc.undo_with_caret(self.view.caret) {
            self.view.caret = caret;
            self.view.selection = Selection::caret_only(caret);
            self.sync_last_style();
            self.view.blink_reset();
        }
        self.view.ensure_visible = true;
    }

    pub fn redo(&mut self) {
        if let Some(caret) = self.doc.redo_with_caret(self.view.caret) {
            self.view.caret = caret;
            self.view.selection = Selection::caret_only(caret);
            self.sync_last_style();
            self.view.blink_reset();
        }
        self.view.ensure_visible = true;
    }

    pub fn select_all(&mut self) {
        self.doc.break_undo_group();
        self.view.preferred_x = None;
        let end = self.doc.end_caret();
        self.view.selection = Selection {
            anchor: Caret::ZERO,
            caret: end,
        };
        self.view.caret = end;
        self.view.blink_reset();
        self.view.ensure_visible = true;
    }

    // -------- the main paint+interact entry point --------

    /// Render the editor inside `ui` and return its response.
    pub fn show(&mut self, ui: &mut Ui, theme: &EditorTheme) -> egui::Response {
        paint::paint(self, ui, theme)
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use crate::doc::Caret;

    fn c(para: usize, off: usize) -> Caret {
        Caret { para, offset: off }
    }

    /// Toggle bold on a selection [start, end) in paragraph 0.
    fn toggle_bold_sel(editor: &mut Editor, start: usize, end: usize) {
        editor.view.selection = Selection {
            anchor: c(0, start),
            caret: c(0, end),
        };
        editor.view.caret = c(0, end);
        editor.toggle_bold();
    }

    /// Toggle bold at a collapsed caret position.
    fn toggle_bold_caret(editor: &mut Editor, off: usize) {
        editor.view.selection = Selection::caret_only(c(0, off));
        editor.view.caret = c(0, off);
        editor.toggle_bold();
    }

    // ---- Bug 2: bold behavior ----

    #[test]
    fn empty_selection_toggle_bold_then_type_produces_bold() {
        // Empty selection + Bold should enter a continuous bold-typing mode.
        let mut editor = Editor::new();
        editor.insert_text("hi");
        // Caret at end, no selection.
        editor.view.selection = Selection::caret_only(c(0, 2));
        editor.view.caret = c(0, 2);
        editor.toggle_bold();
        // Type more — it should be bold.
        editor.insert_text("X");
        let p = editor.doc.paragraph(0).unwrap();
        let x_run = p.runs.iter().find(|r| r.text.contains('X')).unwrap();
        assert!(
            x_run.style.bold,
            "typed text after empty-selection bold should be bold"
        );
    }

    #[test]
    fn selection_toggle_bold_only_affects_selection_not_subsequent_input() {
        // Select some text, bold it. Subsequent typing should NOT be bold.
        let mut editor = Editor::new();
        editor.insert_text("hello");
        // Reset carry style to plain (insert_text syncs it).
        editor.view.selection = Selection::caret_only(c(0, 0));
        editor.view.caret = c(0, 0);
        editor.sync_last_style();
        // Bold "ell" (chars 1..4).
        toggle_bold_sel(&mut editor, 1, 4);
        let p = editor.doc.paragraph(0).unwrap();
        let bold_run = p.runs.iter().find(|r| r.text.contains("ell")).unwrap();
        assert!(bold_run.style.bold, "the selected text should be bold");

        // Now type at the end (caret at offset 4, end of bolded region).
        editor.view.selection = Selection::caret_only(c(0, 5));
        editor.view.caret = c(0, 5);
        editor.sync_last_style();
        editor.insert_text("!");
        let p = editor.doc.paragraph(0).unwrap();
        let bang_run = p.runs.iter().find(|r| r.text.contains('!')).unwrap();
        assert!(
            !bang_run.style.bold,
            "typing after a bolded selection should NOT be bold"
        );
    }

    #[test]
    fn caret_move_resets_carry_style_to_surrounding() {
        // After moving the caret into a bold region, typing should be bold
        // (it matches the surrounding text).
        let mut editor = Editor::new();
        editor.insert_text("hello");
        // Bold the whole thing.
        toggle_bold_sel(&mut editor, 0, 5);
        // Click at offset 2 (inside the bold text).
        editor.view.selection = Selection::caret_only(c(0, 2));
        editor.view.caret = c(0, 2);
        editor.sync_last_style();
        editor.insert_text("Z");
        let p = editor.doc.paragraph(0).unwrap();
        let z_run = p.runs.iter().find(|r| r.text.contains('Z')).unwrap();
        assert!(
            z_run.style.bold,
            "typing inside a bold region should be bold"
        );
    }

    #[test]
    fn color_on_selection_does_not_affect_subsequent_input() {
        // Same contract for color: coloring a selection should not make the
        // following typed text colored.
        let mut editor = Editor::new();
        editor.insert_text("hello");
        editor.view.selection = Selection::caret_only(c(0, 0));
        editor.view.caret = c(0, 0);
        editor.sync_last_style();
        let red = Color32::from_rgb(255, 0, 0);

        editor.view.selection = Selection {
            anchor: c(0, 0),
            caret: c(0, 3),
        };
        editor.view.caret = c(0, 3);
        editor.set_color(red);

        editor.view.selection = Selection::caret_only(c(0, 5));
        editor.view.caret = c(0, 5);
        editor.sync_last_style();
        editor.insert_text("?");
        let p = editor.doc.paragraph(0).unwrap();
        let q_run = p.runs.iter().find(|r| r.text.contains('?')).unwrap();
        assert!(
            q_run.style.color.is_none(),
            "typing after a colored selection should not inherit the color"
        );
    }

    #[test]
    fn clicking_current_color_twice_applies_then_clears_selection() {
        let mut editor = Editor::new();
        editor.insert_text("hello");
        editor.view.selection = Selection {
            anchor: c(0, 0),
            caret: c(0, 5),
        };
        editor.view.caret = c(0, 5);
        let red = Color32::from_rgb(255, 0, 0);

        editor.toggle_color(red);
        assert!(editor
            .doc
            .paragraph(0)
            .unwrap()
            .runs
            .iter()
            .all(|run| run.style.color == Some(red)));

        editor.toggle_color(red);
        assert!(editor
            .doc
            .paragraph(0)
            .unwrap()
            .runs
            .iter()
            .all(|run| run.style.color.is_none()));
    }

    #[test]
    fn mixed_selection_gets_current_color_before_it_can_be_cleared() {
        let mut editor = Editor::new();
        editor.insert_text("hello");
        let red = Color32::from_rgb(255, 0, 0);

        editor.view.selection = Selection {
            anchor: c(0, 0),
            caret: c(0, 2),
        };
        editor.view.caret = c(0, 2);
        editor.set_color(red);

        editor.view.selection = Selection {
            anchor: c(0, 0),
            caret: c(0, 5),
        };
        editor.view.caret = c(0, 5);
        editor.toggle_color(red);

        assert!(editor
            .doc
            .paragraph(0)
            .unwrap()
            .runs
            .iter()
            .all(|run| run.style.color == Some(red)));
    }

    #[test]
    fn highlight_and_collapsed_color_use_toggle_semantics() {
        let mut editor = Editor::new();
        editor.insert_text("note");
        let yellow = Color32::from_rgb(255, 240, 89);
        editor.view.selection = Selection {
            anchor: c(0, 0),
            caret: c(0, 4),
        };
        editor.view.caret = c(0, 4);

        editor.toggle_highlight(yellow);
        assert!(editor
            .doc
            .paragraph(0)
            .unwrap()
            .runs
            .iter()
            .all(|run| run.style.background == Some(yellow)));
        editor.toggle_highlight(yellow);
        assert!(editor
            .doc
            .paragraph(0)
            .unwrap()
            .runs
            .iter()
            .all(|run| run.style.background.is_none()));

        let red = Color32::from_rgb(255, 0, 0);
        editor.view.selection = Selection::caret_only(c(0, 4));
        editor.view.caret = c(0, 4);
        editor.toggle_color(red);
        editor.insert_text("X");
        editor.toggle_color(red);
        editor.insert_text("Y");

        let paragraph = editor.doc.paragraph(0).unwrap();
        let x = paragraph
            .runs
            .iter()
            .find(|run| run.text.contains('X'))
            .unwrap();
        let y = paragraph
            .runs
            .iter()
            .find(|run| run.text.contains('Y'))
            .unwrap();
        assert_eq!(x.style.color, Some(red));
        assert_eq!(y.style.color, None);
    }

    // ---- IME commit inserts text ----

    #[test]
    fn ime_commit_inserts_cjk_text() {
        // Verified via paint::tests with a real Context; here we just confirm
        // the editor's insert_text path handles CJK strings.
        let mut editor = Editor::new();
        editor.insert_text("你好");
        assert_eq!(editor.doc.to_plain_text(), "你好");
        assert_eq!(editor.doc.para_len(0), 2);
    }

    #[test]
    fn undo_redo_restore_the_corresponding_caret() {
        let mut editor = Editor::new();
        editor.insert_text("A中😀");
        assert_eq!(editor.caret(), c(0, 3));

        editor.undo();
        assert_eq!(editor.doc.to_plain_text(), "");
        assert_eq!(editor.caret(), Caret::ZERO);

        editor.redo();
        assert_eq!(editor.doc.to_plain_text(), "A中😀");
        assert_eq!(editor.caret(), c(0, 3));
    }
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}
