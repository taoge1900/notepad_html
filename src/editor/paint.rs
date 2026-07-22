//! Painting + interaction for the WYSIWYG editor.
//!
//! Each frame we walk paragraphs top-to-bottom, build a [`LayoutJob`] per
//! paragraph (with per-run [`TextFormat`]), shape it into a [`Galley`], cache
//! the result, and paint the blocks with selection/caret overlays. Pointer
//! clicks are hit-tested against the galleys to produce [`Caret`]s, and
//! keyboard/text events are routed to [`Editor`](super::Editor) mutation
//! methods.

use super::{view::ParagraphLayoutCache, Editor, EditorTheme};
use crate::doc::{Align, Caret, Paragraph, ParagraphKind, Selection};
use egui::{
    text::{CCursor, LayoutJob, TextFormat, TextWrapping},
    Align2, Color32, Context, EventFilter, FontFamily, FontId, Galley, Key, Modifiers, Painter,
    Pos2, Rect, Response, Sense, Stroke, Ui, Vec2,
};
use std::sync::Arc;

/// Margin (px) around the editor content inside the visible rect.
const PADDING: f32 = 18.0;
/// Compact clickable bookmark gutter flush with the editor's left edge.
const MARK_GUTTER_WIDTH: f32 = 18.0;
/// Breathing room between the gutter divider and document content.
const MARK_TEXT_GAP: f32 = 6.0;
/// Compact bookmark dimensions; the vertical position is derived from the
/// actual first shaped text row rather than a fixed top offset.
const LINE_MARK_HEIGHT: f32 = 8.0;
const LINE_MARK_HALF_WIDTH: f32 = 3.0;
/// Spacing between paragraphs (px).
const PARA_GAP: f32 = 3.0;
/// Horizontal indent per list/quote nesting level (px).
const LEVEL_INDENT: f32 = 26.0;
/// Base body font size (pt).
pub const BODY_SIZE: f32 = 15.0;

/// Install Segoe UI (regular/bold/italic/bolditalic) + Consolas equivalents as
/// named FontFamilies, so the editor can switch weight/style per run. Called
/// once at startup.
///
/// We also try to load regular and bold system CJK fonts (Microsoft YaHei on
/// Windows) as fallbacks. Without them, Chinese/Japanese/Korean glyphs either
/// render as `?` or stay visually regular when Bold is enabled. Loading them
/// from the OS instead of embedding them keeps the binary small.
pub fn install_fonts(ctx: &Context) {
    let mut fonts = egui::FontDefinitions::default();

    // --- Proportional: Segoe UI variants ---
    insert_font(
        &mut fonts,
        "SegoeUI-Regular",
        include_bytes!("../../assets/fonts/SegoeUI-Regular.ttf"),
    );
    insert_font(
        &mut fonts,
        "SegoeUI-Bold",
        include_bytes!("../../assets/fonts/SegoeUI-Bold.ttf"),
    );
    insert_font(
        &mut fonts,
        "SegoeUI-Italic",
        include_bytes!("../../assets/fonts/SegoeUI-Italic.ttf"),
    );
    insert_font(
        &mut fonts,
        "SegoeUI-BoldItalic",
        include_bytes!("../../assets/fonts/SegoeUI-BoldItalic.ttf"),
    );
    // --- Monospace: Consolas variants ---
    insert_font(
        &mut fonts,
        "Consolas-Regular",
        include_bytes!("../../assets/fonts/Consolas-Regular.ttf"),
    );
    insert_font(
        &mut fonts,
        "Consolas-Bold",
        include_bytes!("../../assets/fonts/Consolas-Bold.ttf"),
    );
    insert_font(
        &mut fonts,
        "Consolas-Italic",
        include_bytes!("../../assets/fonts/Consolas-Italic.ttf"),
    );

    // --- CJK fallback: load a system font at runtime (not embedded) ---
    // Microsoft YaHei (msyh.ttc) ships with every Windows install since Vista
    // and covers Simplified Chinese, plus basic CJK. We append it to the END of
    // every font stack so Latin glyphs still come from Segoe/Consolas, and CJK
    // glyphs fall through to YaHei. If the file is missing we just skip it —
    // Latin text still works.
    let cjk_fallbacks = load_system_cjk_fonts(&mut fonts);

    // Named families map to a stack (first hit wins), with CJK at the end.
    fonts
        .families
        .entry(FontFamily::Name("Body".into()))
        .or_default()
        .extend(["SegoeUI-Regular".into(), "SegoeUI-Bold".into()]);
    fonts
        .families
        .entry(FontFamily::Name("BodyBold".into()))
        .or_default()
        .extend(["SegoeUI-Bold".into(), "SegoeUI-Regular".into()]);
    fonts
        .families
        .entry(FontFamily::Name("BodyItalic".into()))
        .or_default()
        .extend(["SegoeUI-Italic".into(), "SegoeUI-Regular".into()]);
    fonts
        .families
        .entry(FontFamily::Name("BodyBoldItalic".into()))
        .or_default()
        .extend(["SegoeUI-BoldItalic".into(), "SegoeUI-Regular".into()]);
    fonts
        .families
        .entry(FontFamily::Name("Mono".into()))
        .or_default()
        .extend(["Consolas-Regular".into(), "Consolas-Bold".into()]);
    fonts
        .families
        .entry(FontFamily::Name("MonoBold".into()))
        .or_default()
        .extend(["Consolas-Bold".into(), "Consolas-Regular".into()]);
    fonts
        .families
        .entry(FontFamily::Name("MonoItalic".into()))
        .or_default()
        .extend(["Consolas-Italic".into(), "Consolas-Regular".into()]);
    fonts
        .families
        .entry(FontFamily::Name("MonoBoldItalic".into()))
        .or_default()
        .extend(["Consolas-Italic".into(), "Consolas-Bold".into()]);

    // Also make the built-in Proportional/Monospace fall back to our fonts.
    if let Some(v) = fonts.families.get_mut(&FontFamily::Proportional) {
        v.insert(0, "SegoeUI-Regular".into());
    }
    if let Some(v) = fonts.families.get_mut(&FontFamily::Monospace) {
        v.insert(0, "Consolas-Regular".into());
    }

    if let Some(cjk) = cjk_fallbacks {
        append_cjk_fallbacks(&mut fonts, &cjk);
    }

    ctx.set_fonts(fonts);
}

struct CjkFallbacks {
    regular: String,
    bold: Option<String>,
}

fn append_cjk_fallbacks(fonts: &mut egui::FontDefinitions, cjk: &CjkFallbacks) {
    // Bold families must try the real CJK bold face before the regular CJK
    // fallback. Otherwise regular YaHei satisfies every Chinese glyph first,
    // making the Bold command appear to work only on Latin text.
    if let Some(bold) = &cjk.bold {
        for family in ["BodyBold", "BodyBoldItalic", "MonoBold", "MonoBoldItalic"] {
            if let Some(stack) = fonts.families.get_mut(&FontFamily::Name(family.into())) {
                push_font_once(stack, bold);
            }
        }
    }
    for stack in fonts.families.values_mut() {
        push_font_once(stack, &cjk.regular);
    }
}

fn push_font_once(stack: &mut Vec<String>, font: &str) {
    if !stack.iter().any(|candidate| candidate == font) {
        stack.push(font.to_owned());
    }
}

/// Try to locate and register regular and bold system CJK faces. On Windows we
/// prefer Microsoft YaHei (`msyh.ttc` + `msyhbd.ttc`) and fall back to the
/// corresponding Traditional Chinese, Japanese or Korean system fonts.
///
/// Font installation runs once from the eframe creation hook, so each selected
/// file moves directly into egui without an extra retained copy.
fn load_system_cjk_fonts(fonts: &mut egui::FontDefinitions) -> Option<CjkFallbacks> {
    #[cfg(target_os = "windows")]
    {
        let regular_candidates = [
            "C:\\Windows\\Fonts\\msyh.ttc",    // Microsoft YaHei (Simplified CN)
            "C:\\Windows\\Fonts\\msjh.ttc",    // Microsoft JhengHei (Traditional CN)
            "C:\\Windows\\Fonts\\YuGothR.ttc", // Yu Gothic (JP)
            "C:\\Windows\\Fonts\\malgun.ttf",  // Malgun Gothic (KR)
            "C:\\Windows\\Fonts\\simhei.ttf",  // SimHei (fallback CN)
            "C:\\Windows\\Fonts\\simsun.ttc",  // SimSun (fallback CN)
        ];
        let bold_candidates = [
            "C:\\Windows\\Fonts\\msyhbd.ttc",   // Microsoft YaHei Bold
            "C:\\Windows\\Fonts\\msjhbd.ttc",   // Microsoft JhengHei Bold
            "C:\\Windows\\Fonts\\YuGothB.ttc",  // Yu Gothic Bold
            "C:\\Windows\\Fonts\\malgunbd.ttf", // Malgun Gothic Bold
            "C:\\Windows\\Fonts\\simhei.ttf",   // naturally heavy fallback
        ];

        let regular_bytes = regular_candidates
            .iter()
            .find_map(|path| std::fs::read(path).ok())?;
        let regular = "SystemCJK-Regular".to_string();
        fonts
            .font_data
            .insert(regular.clone(), egui::FontData::from_owned(regular_bytes));

        let bold = bold_candidates
            .iter()
            .find_map(|path| std::fs::read(path).ok())
            .map(|bytes| {
                let name = "SystemCJK-Bold".to_string();
                fonts
                    .font_data
                    .insert(name.clone(), egui::FontData::from_owned(bytes));
                name
            });
        Some(CjkFallbacks { regular, bold })
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

fn insert_font(fonts: &mut egui::FontDefinitions, name: &str, bytes: &'static [u8]) {
    fonts
        .font_data
        .insert(name.to_owned(), egui::FontData::from_static(bytes));
}

/// The main entry point. Paints the editor and processes input.
pub fn paint(editor: &mut Editor, ui: &mut Ui, theme: &EditorTheme) -> Response {
    // A stable id that survives across frames — required so egui can track
    // focus and route keyboard/text events to this widget. We allocate the
    // rect first, then register an interactive widget on it with this id.
    let id = ui.make_persistent_id("np5-editor");
    let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    editor.view.content_rect = rect;

    // Advance caret blink.
    editor
        .view
        .blink_step(ui.ctx().input(|i| i.stable_dt.min(0.1)));

    // Register the editor as an interactive widget. This is what lets egui
    // hold focus on us and deliver Event::Text / key events — a manually
    // request_focus()d id that was never interact()ed is dropped immediately,
    // which is why the caret flashed and input was lost.
    let response = ui.interact(rect, id, Sense::click_and_drag());

    // Focus management.
    if editor.want_focus {
        ui.memory_mut(|m| m.request_focus(id));
        editor.want_focus = false;
    }
    if response.clicked() || response.drag_started() {
        ui.memory_mut(|m| m.request_focus(id));
    }
    // While we hold focus, stop egui from auto-scrolling / interfering.
    let has_focus = response.has_focus();
    editor.view.has_focus = has_focus;
    if has_focus {
        // This custom editor consumes arrow keys for caret navigation. Without
        // an EventFilter, egui also interprets the same event as spatial focus
        // navigation at the start of the frame and moves focus to a toolbar
        // button after we have already moved the caret.
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                id,
                EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    // Escape intentionally retains normal dismissal semantics.
                    ..Default::default()
                },
            );
        });
    }

    // Apply wheel movement before calculating screen-space paragraph origins,
    // otherwise scrolling is always rendered one frame late.
    handle_wheel(editor, &response);

    // Shape/layout once, then resolve pointer movement against those galleys.
    let mut layouts = layout_document(editor, ui, rect);
    handle_pointer(editor, &response, &layouts);

    // Text input mutates the document. If that happened, rebuild only the
    // changed paragraph via the persistent layout cache before painting, so
    // typed text and its caret appear in the same frame.
    if has_focus {
        let generation_before_input = editor.doc.generation();
        handle_keyboard(editor, ui.ctx(), &layouts);
        if editor.doc.generation() != generation_before_input {
            layouts = layout_document(editor, ui, rect);
        }
    }

    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, theme.bg);

    paint_paragraphs(editor, &painter, theme, &layouts, rect);

    // Record content height for scrolling.
    editor.view.content_height = layouts
        .last()
        .map(|l| l.origin.y - rect.top() + editor.view.scroll_y + l.size.y + PADDING)
        .unwrap_or(0.0);

    if has_focus {
        // Enable the OS input method editor (IME) so CJK (Chinese/Japanese/
        // Korean) input works, and position the candidate window at the caret.
        //
        // egui-winit drives the IME from `PlatformOutput::ime` (see
        // egui-winit `handle_platform_output`: it calls `window.set_ime_allowed`
        // and `set_ime_cursor_area` based on this field). Sending
        // `ViewportCommand::IMEAllowed` is NOT sufficient on its own — the
        // backend only enables the OS IME when `PlatformOutput::ime` is `Some`.
        // This is exactly how egui's built-in `TextEdit` does it.
        //
        // Convention (mirroring egui's TextEdit): `rect` = the editor's text
        // bounds (the region the IME popup should avoid covering), and
        // `cursor_rect` = the caret line (where the popup should anchor).
        // egui-winit forwards `rect` to winit's `set_ime_cursor_area`, so it
        // must be a sensible on-screen area; we use the caret line for both.
        let caret_rect = caret_ime_rect(editor, &layouts, rect);
        ui.ctx().output_mut(|o| {
            o.ime = Some(egui::output::IMEOutput {
                rect: caret_rect,
                cursor_rect: caret_rect,
            });
        });
        // eframe is reactive rather than continuously repainting. Schedule the
        // next blink boundary without burning CPU on a permanent 60 FPS loop.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(265));
    } else {
        // Leaving `PlatformOutput::ime` as `None` disables the IME; we also
        // clear any in-progress preedit so it doesn't linger.
        editor.view.preedit = None;
    }

    if editor.view.ensure_visible {
        if ensure_caret_visible(&mut editor.view, &layouts, rect) {
            ui.ctx().request_repaint();
        }
        editor.view.ensure_visible = false;
    }

    response
}

// ---------------- LAYOUT ----------------

struct ParaLayoutEntry {
    index: usize,
    origin: Pos2,
    size: Vec2,
    galley: Arc<Galley>,
    marker_text: String,
    /// Width reserved for list marker / quote bar / indent (px).
    chrome_left: f32,
    block_kind: ParagraphKind,
    block_align: Align,
    marked: bool,
    /// Inner text origin (screen coords).
    text_origin: Pos2,
}

fn layout_document(editor: &mut Editor, ui: &Ui, rect: Rect) -> Vec<ParaLayoutEntry> {
    let mut out: Vec<ParaLayoutEntry> = Vec::with_capacity(editor.doc.paragraph_count());
    let mut y = rect.top() + PADDING - editor.view.scroll_y;
    let content_left = rect.left() + MARK_GUTTER_WIDTH + MARK_TEXT_GAP;
    let inner_width = (rect.width() - MARK_GUTTER_WIDTH - MARK_TEXT_GAP - PADDING).max(120.0);

    let mut ol_counters: [u32; 7] = [0; 7];

    editor
        .view
        .layout_cache
        .resize_with(editor.doc.paragraph_count(), || None);

    for (i, p) in editor.doc.paragraphs.iter().enumerate() {
        let (marker_text, new_counters) = marker_for(&p.style.kind, &ol_counters);
        ol_counters = new_counters;

        let size_pt = block_size(&p.style.kind);
        let indent = indent_for(&p.style.kind) + LEVEL_INDENT * p.style.indent as f32;
        let chrome_left = indent;
        let text_width = (inner_width - chrome_left - 8.0).max(80.0);

        let width_bits = text_width.to_bits();
        let galley = match editor.view.layout_cache[i].as_ref() {
            Some(cached) if cached.text_width_bits == width_bits && cached.source == *p => {
                cached.galley.clone()
            }
            _ => {
                let job = build_job(p, size_pt, text_width);
                let galley = ui.ctx().fonts(|f| f.layout_job(job));
                editor.view.layout_cache[i] = Some(ParagraphLayoutCache {
                    source: p.clone(),
                    text_width_bits: width_bits,
                    galley: galley.clone(),
                });
                galley
            }
        };

        let vpad = vpad_for(&p.style.kind);
        let extra = extra_height(&p.style.kind);
        let block_h = galley.size().y + vpad * 2.0 + extra;

        let origin = Pos2::new(content_left, y);
        let text_origin = Pos2::new(
            content_left + chrome_left,
            y + vpad + extra_top(&p.style.kind),
        );

        out.push(ParaLayoutEntry {
            index: i,
            origin,
            size: Vec2::new(inner_width, block_h),
            galley,
            marker_text,
            chrome_left,
            block_kind: p.style.kind.clone(),
            block_align: p.style.align,
            marked: p.style.marked,
            text_origin,
        });

        y += block_h + PARA_GAP;
    }
    out
}

fn marker_for(kind: &ParagraphKind, ol_counters: &[u32; 7]) -> (String, [u32; 7]) {
    let mut counters = *ol_counters;
    let m = match kind {
        ParagraphKind::Bullet { level } => {
            let lvl = (*level as usize).min(2);
            let sym = match lvl {
                0 => "•",
                1 => "◦",
                _ => "▪",
            };
            format!("{}  ", sym)
        }
        ParagraphKind::Numbered { level } => {
            let lvl = (*level as usize).min(6);
            counters[lvl] = counters[lvl].saturating_add(1);
            for c in counters.iter_mut().take(7).skip(lvl + 1) {
                *c = 0;
            }
            let n = counters[lvl];
            match lvl {
                0 => format!("{}.  ", n),
                1 => format!("{}.  ", lowercase_letter(n)),
                _ => format!("{}.  ", lowercase_roman(n)),
            }
        }
        _ => {
            // Non-list: reset counters so the next list restarts at 1.
            counters = [0; 7];
            String::new()
        }
    };
    (m, counters)
}

fn lowercase_letter(n: u32) -> String {
    let mut s = String::new();
    let mut n = n;
    while n > 0 {
        n -= 1;
        s.insert(0, (b'a' + (n % 26) as u8) as char);
        n /= 26;
    }
    s
}

fn lowercase_roman(n: u32) -> String {
    let pairs = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut s = String::new();
    let mut n = n;
    for (v, sym) in pairs {
        while n >= v {
            s.push_str(sym);
            n -= v;
        }
    }
    s
}

fn indent_for(kind: &ParagraphKind) -> f32 {
    match kind {
        ParagraphKind::Bullet { level } | ParagraphKind::Numbered { level } => {
            LEVEL_INDENT * (*level as f32 + 1.0)
        }
        ParagraphKind::Quote => 16.0,
        _ => 0.0,
    }
}

fn block_size(kind: &ParagraphKind) -> f32 {
    match kind {
        ParagraphKind::Heading1 => 26.0,
        ParagraphKind::Heading2 => 21.0,
        ParagraphKind::Heading3 => 18.0,
        _ => BODY_SIZE,
    }
}

fn vpad_for(_kind: &ParagraphKind) -> f32 {
    2.0
}

fn extra_height(kind: &ParagraphKind) -> f32 {
    match kind {
        ParagraphKind::Heading1 => 10.0,
        ParagraphKind::Heading2 => 8.0,
        ParagraphKind::Heading3 => 6.0,
        ParagraphKind::Divider => 14.0,
        _ => 0.0,
    }
}

fn extra_top(kind: &ParagraphKind) -> f32 {
    match kind {
        ParagraphKind::Heading1 => 8.0,
        ParagraphKind::Heading2 => 6.0,
        ParagraphKind::Heading3 => 4.0,
        _ => 0.0,
    }
}

fn build_job(p: &Paragraph, size_pt: f32, text_width: f32) -> LayoutJob {
    let mut job = LayoutJob {
        wrap: TextWrapping {
            max_width: text_width,
            max_rows: usize::MAX,
            break_anywhere: false,
            overflow_character: None,
        },
        halign: match p.style.align {
            Align::Left => egui::Align::LEFT,
            Align::Center => egui::Align::Center,
            Align::Right => egui::Align::RIGHT,
        },
        ..Default::default()
    };

    if p.runs.is_empty() {
        // Empty paragraph: insert a ZWSP so the row has height.
        let fmt = base_format(
            size_pt,
            &crate::doc::TextStyle::default(),
            Color32::TRANSPARENT,
        );
        job.append("\u{200B}", 0.0, fmt);
        return job;
    }

    for r in &p.runs {
        let size = if r.style.size > 0.0 {
            r.style.size
        } else {
            size_pt
        };
        let fmt = base_format(size, &r.style, run_text_color(&p.style.kind));
        job.append(&r.text, 0.0, fmt);
    }
    job
}

fn run_text_color(kind: &ParagraphKind) -> Color32 {
    // Placeholder; actual color is resolved in paint via theme. Here we use a
    // transparent sentinel and override at draw? Instead, give a sensible default.
    match kind {
        ParagraphKind::Heading1 => Color32::from_rgb(0xF5, 0xF5, 0xF5),
        ParagraphKind::Heading2 => Color32::from_rgb(0xE6, 0xE6, 0xE6),
        ParagraphKind::Heading3 => Color32::from_rgb(0xCF, 0xCF, 0xCF),
        _ => Color32::from_rgb(0xD4, 0xD4, 0xD4),
    }
}

fn base_format(size_pt: f32, style: &crate::doc::TextStyle, default_color: Color32) -> TextFormat {
    let family = family_for(style);
    let color = style.color.unwrap_or(default_color);
    let mut fmt = TextFormat::simple(FontId::new(size_pt, family), color);
    fmt.italics = style.italic;
    if style.underline {
        fmt.underline = Stroke::new(1.0_f32, color);
    }
    if style.strikethrough {
        fmt.strikethrough = Stroke::new(1.0_f32, color);
    }
    if let Some(c) = style.background {
        fmt.background = c;
    }
    fmt
}

fn family_for(style: &crate::doc::TextStyle) -> FontFamily {
    let mono = matches!(style.family, FontFamily::Monospace);
    match (mono, style.bold, style.italic) {
        (false, false, false) => FontFamily::Name("Body".into()),
        (false, true, false) => FontFamily::Name("BodyBold".into()),
        (false, false, true) => FontFamily::Name("BodyItalic".into()),
        (false, true, true) => FontFamily::Name("BodyBoldItalic".into()),
        (true, false, false) => FontFamily::Name("Mono".into()),
        (true, true, false) => FontFamily::Name("MonoBold".into()),
        (true, false, true) => FontFamily::Name("MonoItalic".into()),
        (true, true, true) => FontFamily::Name("MonoBoldItalic".into()),
    }
}

// ---------------- PAINT ----------------

fn paint_paragraphs(
    editor: &Editor,
    painter: &Painter,
    theme: &EditorTheme,
    layouts: &[ParaLayoutEntry],
    rect: Rect,
) {
    let (sel_start, sel_end) = editor.doc.clamp_selection(editor.view.selection);

    // A dedicated margin matches Notepad4's bookmark interaction and keeps
    // marker clicks separate from text selection/caret hit-testing.
    let gutter_right = rect.left() + MARK_GUTTER_WIDTH;
    painter.line_segment(
        [
            Pos2::new(gutter_right, rect.top()),
            Pos2::new(gutter_right, rect.bottom()),
        ],
        Stroke::new(1.0_f32, theme.divider),
    );

    for entry in layouts {
        // Cull off-screen.
        let top = entry.origin.y;
        let bot = top + entry.size.y;
        if bot < rect.top() - 40.0 || top > rect.bottom() + 40.0 {
            continue;
        }

        paint_line_mark(painter, theme, entry);
        paint_block_chrome(painter, theme, entry);
        paint_selection_in_para(painter, theme, entry, sel_start, sel_end);
        painter.galley(entry.text_origin, entry.galley.clone(), theme.text);
        if editor.view.has_focus && editor.view.blink_visible {
            paint_caret(editor, painter, theme, entry);
        }
        // While a CJK IME composition is in progress, render the composing
        // (preedit) string inline at the caret. Many Windows IMEs — especially
        // Microsoft Pinyin on Win10/11 in candidate mode, and Sogou — draw
        // their candidate list as a separate top-level window that winit's
        // `ImmSetCandidateWindow` hint can't reliably surface in a GPU/GL
        // window (the popup simply never appears, though `Commit` events still
        // arrive). Painting the preedit inline guarantees the user always sees
        // what they're typing, independent of whether the OS popup shows.
        if editor.view.has_focus && editor.view.caret.para == entry.index {
            if let Some(preedit) = editor.view.preedit.as_ref().filter(|s| !s.is_empty()) {
                paint_preedit(editor, painter, theme, entry, preedit);
            }
        }
    }
}

fn paint_line_mark(painter: &Painter, theme: &EditorTheme, entry: &ParaLayoutEntry) {
    if !entry.marked {
        return;
    }

    // A compact bookmark ribbon remains crisp at high DPI and does not depend
    // on a symbol font being installed on Windows.
    let center = line_mark_center(entry);
    let top = center.y - LINE_MARK_HEIGHT * 0.5;
    let notch_y = top + LINE_MARK_HEIGHT - 2.0;
    let points = vec![
        Pos2::new(center.x - LINE_MARK_HALF_WIDTH, top),
        Pos2::new(center.x + LINE_MARK_HALF_WIDTH, top),
        Pos2::new(center.x + LINE_MARK_HALF_WIDTH, top + LINE_MARK_HEIGHT),
        Pos2::new(center.x, notch_y),
        Pos2::new(center.x - LINE_MARK_HALF_WIDTH, top + LINE_MARK_HEIGHT),
    ];
    painter.add(egui::Shape::convex_polygon(
        points,
        theme.caret,
        Stroke::NONE,
    ));
}

fn line_mark_center(entry: &ParaLayoutEntry) -> Pos2 {
    let center_x = entry.origin.x - MARK_TEXT_GAP - MARK_GUTTER_WIDTH * 0.5;
    let row_center_y = entry
        .galley
        .rows
        .first()
        .map(|row| (row.min_y() + row.max_y()) * 0.5)
        .unwrap_or(BODY_SIZE * 0.5);
    Pos2::new(center_x, entry.text_origin.y + row_center_y)
}

/// Paint the IME composing string at the caret with an underline — the
/// conventional preedit appearance. Laid out with the same font as body text.
fn paint_preedit(
    editor: &Editor,
    painter: &Painter,
    theme: &EditorTheme,
    entry: &ParaLayoutEntry,
    preedit: &str,
) {
    let caret = editor.view.caret;
    let cursor = entry
        .galley
        .from_ccursor(CCursor::new(galley_char_index(&entry.galley, caret.offset)));
    let r = entry.galley.pos_from_cursor(&cursor);
    let x = entry.text_origin.x + r.left();
    let y0 = entry.text_origin.y + r.top();
    let h = r.height().max(14.0);

    // Use the paragraph's own font size so the preedit matches surrounding text.
    let size_pt = block_size(&entry.block_kind);
    let font = FontId::proportional(size_pt);
    let galley = painter.ctx().fonts(|f| {
        f.layout(
            preedit.to_string(),
            font,
            theme.text,
            f32::INFINITY, // no wrapping; preedit is short and ephemeral
        )
    });

    // Draw the preedit text, then a solid underline beneath it.
    painter.galley(Pos2::new(x, y0), galley.clone(), theme.text);
    let underline_y = y0 + h - 1.0;
    painter.line_segment(
        [
            Pos2::new(x, underline_y),
            Pos2::new(x + galley.size().x, underline_y),
        ],
        Stroke::new(1.5_f32, theme.caret),
    );
}

fn paint_block_chrome(painter: &Painter, theme: &EditorTheme, entry: &ParaLayoutEntry) {
    let tl = entry.origin;
    match &entry.block_kind {
        ParagraphKind::Divider => {
            let y = tl.y + entry.size.y * 0.5;
            painter.line_segment(
                [Pos2::new(tl.x, y), Pos2::new(tl.x + entry.size.x, y)],
                Stroke::new(1.5_f32, theme.divider),
            );
        }
        ParagraphKind::Quote => {
            let x = tl.x + 4.0;
            painter.line_segment(
                [
                    Pos2::new(x, tl.y + 4.0),
                    Pos2::new(x, tl.y + entry.size.y - 4.0),
                ],
                Stroke::new(3.0_f32, theme.quote_bar),
            );
        }
        ParagraphKind::Bullet { .. } | ParagraphKind::Numbered { .. }
            if !entry.marker_text.is_empty() =>
        {
            let mo = Pos2::new(tl.x + entry.chrome_left - LEVEL_INDENT, tl.y + 5.0);
            painter.text(
                mo,
                Align2::LEFT_TOP,
                &entry.marker_text,
                FontId::new(BODY_SIZE, FontFamily::Name("Body".into())),
                theme.marker,
            );
        }
        _ => {}
    }
}

fn paint_selection_in_para(
    painter: &Painter,
    theme: &EditorTheme,
    entry: &ParaLayoutEntry,
    sel_start: Caret,
    sel_end: Caret,
) {
    if sel_start == sel_end {
        return;
    }
    let i = entry.index;
    if i < sel_start.para || i > sel_end.para {
        return;
    }
    let start_off = if i == sel_start.para {
        sel_start.offset
    } else {
        0
    };
    let end_off = if i == sel_end.para {
        sel_end.offset
    } else {
        // entire paragraph text length
        text_char_len(&entry.galley)
    };
    if start_off >= end_off {
        return;
    }
    let start_cursor = entry
        .galley
        .from_ccursor(CCursor::new(galley_char_index(&entry.galley, start_off)));
    let end_cursor = entry
        .galley
        .from_ccursor(CCursor::new(galley_char_index(&entry.galley, end_off)));
    let r1 = entry.galley.pos_from_cursor(&start_cursor);
    let r2 = entry.galley.pos_from_cursor(&end_cursor);

    let to = entry.text_origin;
    // If same row, single rect.
    if (r1.top() - r2.top()).abs() < 1.0 {
        let x0 = to.x + r1.left().min(r2.left());
        let x1 = to.x + r1.right().max(r2.right());
        let screen = Rect::from_min_max(
            Pos2::new(x0, to.y + r1.top()),
            Pos2::new(x1, to.y + r1.bottom()),
        );
        painter.rect_filled(screen, 0.0, theme.selection);
        return;
    }
    // Multi-row: first row from start to row end, full middle rows, last row from row start to end.
    let (top_r, bot_r) = if r1.top() < r2.top() {
        (r1, r2)
    } else {
        (r2, r1)
    };
    let row_h = entry
        .galley
        .rows
        .first()
        .map(|r| r.height())
        .unwrap_or(18.0);
    // First partial row.
    let first_x0 = to.x + top_r.left();
    // Approx row width = galley width.
    let galley_w = entry.galley.size().x;
    painter.rect_filled(
        Rect::from_min_max(
            Pos2::new(first_x0, to.y + top_r.top()),
            Pos2::new(to.x + galley_w, to.y + top_r.bottom()),
        ),
        0.0,
        theme.selection,
    );
    // Middle full rows.
    let mut y = top_r.bottom();
    while y + 0.5 < bot_r.top() {
        painter.rect_filled(
            Rect::from_min_max(
                Pos2::new(to.x, to.y + y),
                Pos2::new(to.x + galley_w, to.y + y + row_h),
            ),
            0.0,
            theme.selection,
        );
        y += row_h;
    }
    // Last partial row.
    painter.rect_filled(
        Rect::from_min_max(
            Pos2::new(to.x, to.y + bot_r.top()),
            Pos2::new(to.x + bot_r.right(), to.y + bot_r.bottom()),
        ),
        0.0,
        theme.selection,
    );
}

fn paint_caret(editor: &Editor, painter: &Painter, theme: &EditorTheme, entry: &ParaLayoutEntry) {
    let caret = editor.view.caret;
    if caret.para != entry.index {
        return;
    }
    let cursor = entry
        .galley
        .from_ccursor(CCursor::new(galley_char_index(&entry.galley, caret.offset)));
    let r = entry.galley.pos_from_cursor(&cursor);
    let x = entry.text_origin.x + r.left();
    let y0 = entry.text_origin.y + r.top();
    let h = r.height().max(14.0);
    painter.line_segment(
        [Pos2::new(x, y0), Pos2::new(x, y0 + h)],
        Stroke::new(2.0_f32, theme.caret),
    );
}

/// Character length of the paragraph represented by a galley. This must not be
/// derived from glyph count: ligatures, combining marks and emoji can map a
/// different number of glyphs to the same Unicode scalar sequence.
fn text_char_len(galley: &Galley) -> usize {
    galley.job.text.chars().filter(|&c| c != '\u{200B}').count()
}

/// Map a document character offset to egui's `CCursor` index. `CCursor` is
/// explicitly character-based (not a UTF-8 byte offset), so the mapping is an
/// identity plus bounds clamping. The synthetic ZWSP exists only for an empty
/// paragraph, whose sole valid document offset is zero.
fn galley_char_index(galley: &Galley, char_off: usize) -> usize {
    char_off.min(text_char_len(galley))
}

// ---------------- POINTER ----------------

fn handle_pointer(editor: &mut Editor, response: &Response, layouts: &[ParaLayoutEntry]) {
    // Count clicks for double/triple click.
    // egui's triple-click response may also satisfy the double-click state, so
    // the more specific gesture must be checked first.
    if response.triple_clicked() {
        editor.view.click_count = 3;
    } else if response.double_clicked() {
        editor.view.click_count = 2;
    } else if response.drag_started_by(egui::PointerButton::Primary)
        || response.clicked_by(egui::PointerButton::Primary)
    {
        editor.view.click_count = 1;
    }

    // A single click in the marker gutter toggles the logical line bookmark
    // without moving the caret or starting a text selection. Ignore the later
    // clicks of a multi-click sequence so they do not undo the first toggle.
    if response.clicked_by(egui::PointerButton::Primary)
        && !response.double_clicked()
        && !response.triple_clicked()
    {
        if let Some(pos) = response.interact_pointer_pos() {
            if let Some(paragraph) = mark_gutter_hit(response.rect, layouts, pos) {
                editor.toggle_line_mark(paragraph);
                return;
            }
        }
    }

    if response.clicked() || response.drag_started_by(egui::PointerButton::Primary) {
        // A click-and-drag response becomes `drag_started` only after the
        // pointer has crossed egui's drag threshold. Using the live pointer
        // here shifts the selection anchor in the drag direction (often by
        // one character). Preserve the position where the button was actually
        // pressed; the live pointer below remains the moving selection end.
        let start_pos = if response.drag_started_by(egui::PointerButton::Primary) {
            response.ctx.input(|input| input.pointer.press_origin())
        } else {
            response.interact_pointer_pos()
        };
        if let Some(pos) = start_pos {
            let caret = hit_test(editor, layouts, pos);
            if editor.view.click_count >= 3 {
                // Paragraph selection.
                let len = editor.doc.para_len(caret.para);
                editor.view.selection = Selection {
                    anchor: Caret {
                        para: caret.para,
                        offset: 0,
                    },
                    caret: Caret {
                        para: caret.para,
                        offset: len,
                    },
                };
                editor.view.caret = Caret {
                    para: caret.para,
                    offset: len,
                };
            } else if editor.view.click_count == 2 {
                if let Some((a, b)) = word_bounds_at(editor, caret) {
                    editor.view.selection = Selection {
                        anchor: a,
                        caret: b,
                    };
                    editor.view.caret = b;
                }
            } else {
                editor.view.selection = Selection::caret_only(caret);
                editor.view.caret = caret;
                // A plain click moves the caret: carry style follows the new
                // position so typing matches surrounding text.
                editor.sync_last_style();
            }
            editor.doc.break_undo_group();
            editor.view.preferred_x = None;
            editor.view.blink_reset();
            editor.view.ensure_visible = true;
        }
    }

    if response.dragged_by(egui::PointerButton::Primary) {
        if let Some(pos) = response.interact_pointer_pos() {
            let caret = hit_test(editor, layouts, pos);
            editor.view.selection.caret = caret;
            editor.view.caret = caret;
            editor.doc.break_undo_group();
            editor.view.preferred_x = None;
            editor.view.blink_reset();
            editor.view.ensure_visible = true;
        }
    }
}

fn mark_gutter_hit(rect: Rect, layouts: &[ParaLayoutEntry], pos: Pos2) -> Option<usize> {
    let gutter_left = rect.left();
    let gutter_right = gutter_left + MARK_GUTTER_WIDTH;
    if pos.x < gutter_left || pos.x >= gutter_right {
        return None;
    }

    let first = layouts.first()?;
    let last = layouts.last()?;
    if pos.y < first.origin.y || pos.y > last.origin.y + last.size.y {
        return None;
    }

    let mut previous = first;
    for entry in layouts {
        let top = entry.origin.y;
        let bottom = top + entry.size.y;
        if pos.y <= bottom {
            if pos.y < top {
                let previous_bottom = previous.origin.y + previous.size.y;
                return Some(if pos.y < previous_bottom + (top - previous_bottom) * 0.5 {
                    previous.index
                } else {
                    entry.index
                });
            }
            return Some(entry.index);
        }
        previous = entry;
    }
    Some(last.index)
}

fn handle_wheel(editor: &mut Editor, response: &Response) {
    if !response.hovered() {
        return;
    }
    let delta = response.ctx.input(|i| i.smooth_scroll_delta.y);
    if delta != 0.0 {
        let max_scroll = (editor.view.content_height - response.rect.height()).max(0.0);
        editor.view.scroll_y = (editor.view.scroll_y - delta).clamp(0.0, max_scroll);
    }
}

fn word_bounds_at(editor: &Editor, at: Caret) -> Option<(Caret, Caret)> {
    let p = editor.doc.paragraph(at.para)?;
    let chars: Vec<char> = p.text().chars().collect();
    if chars.is_empty() {
        return None;
    }
    let mut start = at.offset.min(chars.len());
    let mut end = start;
    while start > 0 && is_word_char(chars[start - 1]) {
        start -= 1;
    }
    while end < chars.len() && is_word_char(chars[end]) {
        end += 1;
    }
    if start == end {
        return None;
    }
    Some((
        Caret {
            para: at.para,
            offset: start,
        },
        Caret {
            para: at.para,
            offset: end,
        },
    ))
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn hit_test(editor: &Editor, layouts: &[ParaLayoutEntry], pos: Pos2) -> Caret {
    let Some(first) = layouts.first() else {
        return editor.doc.end_caret();
    };
    if pos.y < first.origin.y {
        return Caret {
            para: first.index,
            offset: 0,
        };
    }

    let mut previous: Option<&ParaLayoutEntry> = None;
    for entry in layouts {
        let top = entry.origin.y;
        let bot = top + entry.size.y;
        if pos.y < top {
            let previous = previous.expect("first paragraph handled above");
            let previous_bottom = previous.origin.y + previous.size.y;
            let gap_midpoint = previous_bottom + (top - previous_bottom) * 0.5;
            return if pos.y < gap_midpoint {
                Caret {
                    para: previous.index,
                    offset: text_char_len(&previous.galley),
                }
            } else {
                Caret {
                    para: entry.index,
                    offset: 0,
                }
            };
        }
        if pos.y >= top && pos.y <= bot {
            let local = Vec2::new(pos.x - entry.text_origin.x, pos.y - entry.text_origin.y);
            let cursor = entry.galley.cursor_from_pos(local);
            let char_off = cursor.ccursor.index.min(text_char_len(&entry.galley));
            return Caret {
                para: entry.index,
                offset: char_off,
            };
        }
        previous = Some(entry);
    }
    editor.doc.end_caret()
}

// ---------------- KEYBOARD ----------------

fn handle_keyboard(editor: &mut Editor, ctx: &Context, layouts: &[ParaLayoutEntry]) {
    let mut input = ctx.input(|i| i.clone());
    let mods = input.modifiers;
    let mut had_ime_commit = false;

    // Handle IME events first, regardless of composition state. We do this
    // before any key handling so a just-committed candidate is inserted even
    // if a stray key event came in the same frame.
    for event in &input.events {
        match event {
            // IME composition finished — the user picked a candidate. Treat
            // the committed string exactly like typed text.
            egui::Event::Ime(egui::ImeEvent::Commit(t)) => {
                if !t.is_empty() {
                    had_ime_commit = true;
                    editor.insert_text(t);
                    editor.view.preedit = None;
                }
            }
            // IME is composing: keep the candidate string so we can render it
            // inline as a preview at the caret.
            egui::Event::Ime(egui::ImeEvent::Preedit(t)) => {
                editor.view.preedit = if t.is_empty() { None } else { Some(t.clone()) };
            }
            egui::Event::Ime(egui::ImeEvent::Enabled) => {
                // IME just enabled by the OS — nothing to insert yet.
            }
            egui::Event::Ime(egui::ImeEvent::Disabled) => {
                editor.view.preedit = None;
            }
            _ => {}
        }
    }

    // A commit can arrive in the same frame as the Enter/Space used to choose
    // the candidate. The committed text is the complete editor action; do not
    // also interpret that key or a mirrored Text event.
    if had_ime_commit {
        return;
    }

    // While an IME composition is in progress, the candidate window owns keys
    // like Backspace/Arrows/Enter (the user uses them to pick or cancel a
    // candidate). We must NOT also handle them as editor actions, otherwise
    // we'd fight the IME. This mirrors egui's built-in TextEdit
    // (`remove_ime_incompatible_events`). Only do this while composing.
    if editor.view.preedit.is_some() {
        return;
    }

    if input.consume_key(Modifiers::CTRL, Key::Z) {
        editor.undo();
        return;
    }
    if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Z)
        || input.consume_key(Modifiers::CTRL, Key::Y)
    {
        editor.redo();
        return;
    }
    if input.consume_key(Modifiers::CTRL, Key::A) {
        editor.select_all();
        return;
    }
    if input.consume_key(Modifiers::CTRL, Key::D) {
        editor.delete_selected_lines();
        return;
    }
    if input.consume_key(Modifiers::CTRL, Key::B) {
        editor.toggle_bold();
        return;
    }
    if input.consume_key(Modifiers::CTRL, Key::I) {
        editor.toggle_italic();
        return;
    }
    if input.consume_key(Modifiers::CTRL, Key::U) {
        editor.toggle_underline();
        return;
    }

    // Desktop integrations translate the native clipboard shortcuts into
    // semantic Copy/Cut/Paste events and intentionally omit the C/X/V key
    // event. Handle those first, while retaining direct key support for test
    // harnesses and integrations that only forward keyboard events.
    let copy_requested = input
        .events
        .iter()
        .any(|event| matches!(event, egui::Event::Copy))
        || input.consume_key(Modifiers::CTRL, Key::C);
    if copy_requested {
        copy_selection(editor, ctx);
        return;
    }
    let cut_requested = input
        .events
        .iter()
        .any(|event| matches!(event, egui::Event::Cut))
        || input.consume_key(Modifiers::CTRL, Key::X);
    if cut_requested {
        if editor.view.selection.is_empty() {
            copy_current_line(editor, ctx);
            editor.delete_selected_lines();
        } else {
            copy_selection(editor, ctx);
            editor.backspace();
        }
        return;
    }
    let pasted_text = input.events.iter().find_map(|event| match event {
        egui::Event::Paste(text) => Some(text.clone()),
        _ => None,
    });
    if let Some(text) = pasted_text {
        editor.doc.break_undo_group();
        editor.insert_text(&text);
        editor.doc.break_undo_group();
        return;
    }
    if input.consume_key(Modifiers::CTRL, Key::V) {
        return;
    }

    // VS Code-compatible line/block editing. Check the most specific modifier
    // combination first because egui's logical modifier matching ignores an
    // extra Shift modifier for less-specific shortcuts.
    if input.consume_key(Modifiers::ALT | Modifiers::SHIFT, Key::ArrowUp) {
        editor.duplicate_selected_lines(-1);
        return;
    }
    if input.consume_key(Modifiers::ALT | Modifiers::SHIFT, Key::ArrowDown) {
        editor.duplicate_selected_lines(1);
        return;
    }
    if input.consume_key(Modifiers::ALT, Key::ArrowUp) {
        editor.move_selected_lines(-1);
        return;
    }
    if input.consume_key(Modifiers::ALT, Key::ArrowDown) {
        editor.move_selected_lines(1);
        return;
    }
    if input.consume_key(Modifiers::SHIFT, Key::Tab) {
        editor.list_outdent();
        return;
    }
    if input.consume_key(Modifiers::NONE, Key::Tab) {
        editor.list_indent();
        return;
    }

    let shift = mods.shift;
    if input.consume_key(Modifiers::CTRL, Key::ArrowLeft) {
        move_word_left(editor, shift);
    } else if input.consume_key(Modifiers::CTRL, Key::ArrowRight) {
        move_word_right(editor, shift);
    } else if input.consume_key(Modifiers::CTRL, Key::Home) {
        move_home(editor, layouts, shift, true);
    } else if input.consume_key(Modifiers::CTRL, Key::End) {
        move_end(editor, layouts, shift, true);
    } else if input.consume_key(Modifiers::NONE, Key::ArrowLeft) {
        move_left(editor, shift);
    } else if input.consume_key(Modifiers::NONE, Key::ArrowRight) {
        move_right(editor, shift);
    } else if input.consume_key(Modifiers::NONE, Key::ArrowUp) {
        move_vertical(editor, layouts, shift, -1);
    } else if input.consume_key(Modifiers::NONE, Key::ArrowDown) {
        move_vertical(editor, layouts, shift, 1);
    } else if input.consume_key(Modifiers::NONE, Key::Home) {
        move_home(editor, layouts, shift, false);
    } else if input.consume_key(Modifiers::NONE, Key::End) {
        move_end(editor, layouts, shift, false);
    } else if input.consume_key(Modifiers::NONE, Key::PageUp) {
        for _ in 0..8 {
            move_vertical(editor, layouts, shift, -1);
        }
    } else if input.consume_key(Modifiers::NONE, Key::PageDown) {
        for _ in 0..8 {
            move_vertical(editor, layouts, shift, 1);
        }
    }

    if input.consume_key(Modifiers::NONE, Key::Backspace) {
        editor.backspace();
        return;
    }
    if input.consume_key(Modifiers::NONE, Key::Delete) {
        editor.delete_forward();
        return;
    }
    if input.consume_key(Modifiers::NONE, Key::Enter) {
        editor.insert_newline();
        return;
    }

    // Plain text input (non-IME). IME events were handled at the top of this
    // function; here we only care about direct `Event::Text` (Latin keystrokes
    // and pasted text that arrives as a text event).
    for event in &input.events {
        match event {
            egui::Event::Text(t) if !t.is_empty() => {
                editor.insert_text(t);
            }
            _ => {}
        }
    }
}

fn copy_selection(editor: &Editor, ctx: &Context) {
    let (a, b) = editor.doc.clamp_selection(editor.view.selection);
    if a == b {
        return;
    }
    let mut text = String::new();
    for i in a.para..=b.para {
        let p = match editor.doc.paragraph(i) {
            Some(p) => p,
            None => continue,
        };
        let plen = p.char_len();
        let start = if i == a.para { a.offset } else { 0 };
        let end = if i == b.para { b.offset } else { plen };
        if start < end {
            text.push_str(&para_slice_text(p, start, end));
        }
        if i < b.para {
            text.push('\n');
        }
    }
    ctx.copy_text(text);
}

/// Match code-editor line-cut semantics: with no selection, Ctrl+X puts the
/// complete logical line plus a line break on the clipboard before removing
/// that paragraph from the document.
fn copy_current_line(editor: &Editor, ctx: &Context) {
    let Some(paragraph) = editor.doc.paragraph(editor.view.caret.para) else {
        return;
    };
    let mut text = paragraph.text();
    text.push('\n');
    ctx.copy_text(text);
}

fn para_slice_text(p: &Paragraph, start: usize, end: usize) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    for r in &p.runs {
        let len = r.text.chars().count();
        let rs = pos;
        let re = pos + len;
        if re <= start {
            pos = re;
            continue;
        }
        if rs >= end {
            break;
        }
        let s = start.max(rs) - rs;
        let e = end.min(re) - rs;
        let piece: String = r.text.chars().skip(s).take(e - s).collect();
        out.push_str(&piece);
        pos = re;
    }
    out
}

// ---------------- MOVEMENT ----------------

fn move_left(editor: &mut Editor, shift: bool) {
    if !shift && !editor.view.selection.is_empty() {
        let (start, _) = editor.doc.clamp_selection(editor.view.selection);
        editor.move_caret_internal(start, false);
        return;
    }
    let c = editor.view.caret;
    let new = if c.offset > 0 {
        Caret {
            para: c.para,
            offset: c.offset - 1,
        }
    } else if c.para > 0 {
        Caret {
            para: c.para - 1,
            offset: editor.doc.para_len(c.para - 1),
        }
    } else {
        c
    };
    editor.move_caret_internal(new, shift);
}

fn move_right(editor: &mut Editor, shift: bool) {
    if !shift && !editor.view.selection.is_empty() {
        let (_, end) = editor.doc.clamp_selection(editor.view.selection);
        editor.move_caret_internal(end, false);
        return;
    }
    let c = editor.view.caret;
    let plen = editor.doc.para_len(c.para);
    let new = if c.offset < plen {
        Caret {
            para: c.para,
            offset: c.offset + 1,
        }
    } else if c.para + 1 < editor.doc.paragraph_count() {
        Caret {
            para: c.para + 1,
            offset: 0,
        }
    } else {
        c
    };
    editor.move_caret_internal(new, shift);
}

fn move_word_left(editor: &mut Editor, shift: bool) {
    if !shift && !editor.view.selection.is_empty() {
        let (start, _) = editor.doc.clamp_selection(editor.view.selection);
        editor.move_caret_internal(start, false);
        return;
    }
    let c = editor.view.caret;
    if c.offset == 0 {
        move_left(editor, shift);
        return;
    }
    let Some(paragraph) = editor.doc.paragraph(c.para) else {
        return;
    };
    let chars: Vec<char> = paragraph.text().chars().collect();
    let mut offset = c.offset.min(chars.len());
    while offset > 0 && !is_word_char(chars[offset - 1]) {
        offset -= 1;
    }
    while offset > 0 && is_word_char(chars[offset - 1]) {
        offset -= 1;
    }
    editor.move_caret_internal(
        Caret {
            para: c.para,
            offset,
        },
        shift,
    );
}

fn move_word_right(editor: &mut Editor, shift: bool) {
    if !shift && !editor.view.selection.is_empty() {
        let (_, end) = editor.doc.clamp_selection(editor.view.selection);
        editor.move_caret_internal(end, false);
        return;
    }
    let c = editor.view.caret;
    let Some(paragraph) = editor.doc.paragraph(c.para) else {
        return;
    };
    let chars: Vec<char> = paragraph.text().chars().collect();
    if c.offset >= chars.len() {
        move_right(editor, shift);
        return;
    }
    let mut offset = c.offset;
    while offset < chars.len() && is_word_char(chars[offset]) {
        offset += 1;
    }
    while offset < chars.len() && !is_word_char(chars[offset]) {
        offset += 1;
    }
    editor.move_caret_internal(
        Caret {
            para: c.para,
            offset,
        },
        shift,
    );
}

fn move_home(editor: &mut Editor, layouts: &[ParaLayoutEntry], shift: bool, ctrl: bool) {
    let c = editor.view.caret;
    let new = if ctrl {
        Caret::ZERO
    } else {
        visual_row_edge(layouts, c, false).unwrap_or(Caret {
            para: c.para,
            offset: 0,
        })
    };
    editor.move_caret_internal(new, shift);
}

fn move_end(editor: &mut Editor, layouts: &[ParaLayoutEntry], shift: bool, ctrl: bool) {
    let c = editor.view.caret;
    let new = if ctrl {
        editor.doc.end_caret()
    } else {
        visual_row_edge(layouts, c, true).unwrap_or(Caret {
            para: c.para,
            offset: editor.doc.para_len(c.para),
        })
    };
    editor.move_caret_internal(new, shift);
}

fn visual_row_edge(layouts: &[ParaLayoutEntry], caret: Caret, end: bool) -> Option<Caret> {
    let entry = layouts.get(caret.para)?;
    let cursor = entry
        .galley
        .from_ccursor(CCursor::new(galley_char_index(&entry.galley, caret.offset)));
    let row = entry.galley.rows.get(cursor.rcursor.row)?;
    let y = (row.min_y() + row.max_y()) * 0.5;
    let x = if end {
        f32::INFINITY
    } else {
        f32::NEG_INFINITY
    };
    let hit = entry.galley.cursor_from_pos(Vec2::new(x, y));
    Some(Caret {
        para: caret.para,
        offset: hit.ccursor.index.min(text_char_len(&entry.galley)),
    })
}

fn move_vertical(editor: &mut Editor, layouts: &[ParaLayoutEntry], shift: bool, dir: i32) {
    let c = editor.view.caret;
    let Some(entry) = layouts.get(c.para) else {
        return;
    };
    let cursor = entry
        .galley
        .from_ccursor(CCursor::new(galley_char_index(&entry.galley, c.offset)));
    let current_rect = entry.galley.pos_from_cursor(&cursor);
    let preferred_x = editor.view.preferred_x.unwrap_or(current_rect.left());
    let target_row = cursor.rcursor.row as i32 + dir;

    if target_row >= 0 && (target_row as usize) < entry.galley.rows.len() {
        let row = &entry.galley.rows[target_row as usize];
        let hit = entry
            .galley
            .cursor_from_pos(Vec2::new(preferred_x, (row.min_y() + row.max_y()) * 0.5));
        editor.move_caret_internal(
            Caret {
                para: c.para,
                offset: hit.ccursor.index.min(text_char_len(&entry.galley)),
            },
            shift,
        );
        editor.view.preferred_x = Some(preferred_x);
        return;
    }

    let target_para = c.para as i32 + dir.signum();
    if target_para < 0 || target_para as usize >= layouts.len() {
        return;
    }
    let target_para = target_para as usize;
    let target = &layouts[target_para];
    let y = if dir < 0 {
        target.galley.size().y - 1.0
    } else {
        1.0
    };
    let hit = target.galley.cursor_from_pos(Vec2::new(preferred_x, y));
    editor.move_caret_internal(
        Caret {
            para: target_para,
            offset: hit.ccursor.index.min(text_char_len(&target.galley)),
        },
        shift,
    );
    editor.view.preferred_x = Some(preferred_x);
}

// ---------------- SCROLL ----------------

/// A small rect at the current caret position, used as the IME candidate
/// window anchor so CJK input popups appear right where you're typing.
fn caret_ime_rect(editor: &Editor, layouts: &[ParaLayoutEntry], _view_rect: Rect) -> Rect {
    let caret = editor.view.caret;
    for entry in layouts {
        if entry.index == caret.para {
            let galley = &entry.galley;
            let char_off = caret.offset.min(text_char_len(galley));
            let r = galley.pos_from_ccursor(CCursor {
                index: galley_char_index(galley, char_off),
                prefer_next_row: false,
            });
            let x = entry.text_origin.x + r.left();
            let y = entry.text_origin.y + r.top();
            return Rect::from_min_size(
                Pos2::new(x, y),
                Vec2::new(r.width().max(1.0), r.height().max(14.0)),
            );
        }
    }
    editor.view.content_rect
}

fn ensure_caret_visible(
    view: &mut super::ViewState,
    layouts: &[ParaLayoutEntry],
    rect: Rect,
) -> bool {
    let caret = view.caret;
    let old_scroll = view.scroll_y;
    for entry in layouts {
        if entry.index != caret.para {
            continue;
        }
        let cursor = entry
            .galley
            .from_ccursor(CCursor::new(galley_char_index(&entry.galley, caret.offset)));
        let r = entry.galley.pos_from_cursor(&cursor);
        let y = entry.text_origin.y + r.top();
        let h = r.height().max(14.0);
        let view_top = rect.top();
        let view_bot = rect.bottom();
        if y < view_top + 32.0 {
            view.scroll_y = (view.scroll_y + (y - view_top - 32.0)).max(0.0);
        } else if y + h > view_bot - 32.0 {
            view.scroll_y = (view.scroll_y + (y + h - view_bot + 32.0)).max(0.0);
        }
        return view.scroll_y != old_scroll;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bold_cjk_face_precedes_regular_cjk_fallback() {
        let mut fonts = egui::FontDefinitions::default();
        let bold_family = FontFamily::Name("BodyBold".into());
        fonts
            .families
            .insert(bold_family.clone(), vec!["LatinBold".into()]);
        let cjk = CjkFallbacks {
            regular: "CjkRegular".into(),
            bold: Some("CjkBold".into()),
        };

        append_cjk_fallbacks(&mut fonts, &cjk);

        assert_eq!(
            fonts.families.get(&bold_family).unwrap(),
            &["LatinBold", "CjkBold", "CjkRegular"]
        );
    }

    #[test]
    fn marker_gutter_hit_targets_line_and_mark_centers_on_text_row() {
        let ctx = Context::default();
        install_fonts(&ctx);
        let mut editor = Editor::new();
        editor.replace_with_plain_text("first\nsecond\nthird");
        let mut second_line_hit = None;
        let mut left_edge_hit = None;
        let mut text_area_hit = None;

        let _ = ctx.run(editor_test_input(Vec::new()), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let rect = ui.max_rect();
                let layouts = layout_document(&mut editor, ui, rect);
                let second_y = layouts[1].origin.y + layouts[1].size.y * 0.5;
                let first_row = layouts[1].galley.rows.first().expect("shaped text row");
                let expected_text_center =
                    layouts[1].text_origin.y + (first_row.min_y() + first_row.max_y()) * 0.5;
                assert!((line_mark_center(&layouts[1]).y - expected_text_center).abs() < 0.01);
                assert!(LINE_MARK_HEIGHT < first_row.height());
                second_line_hit = mark_gutter_hit(
                    rect,
                    &layouts,
                    Pos2::new(rect.left() + MARK_GUTTER_WIDTH * 0.5, second_y),
                );
                left_edge_hit =
                    mark_gutter_hit(rect, &layouts, Pos2::new(rect.left() + 1.0, second_y));
                text_area_hit = mark_gutter_hit(
                    rect,
                    &layouts,
                    Pos2::new(layouts[1].text_origin.x + 8.0, second_y),
                );
            });
        });

        assert_eq!(second_line_hit, Some(1));
        assert_eq!(left_edge_hit, Some(1));
        assert_eq!(text_area_hit, None);
    }

    #[test]
    fn drag_selection_anchor_uses_mouse_press_origin() {
        let ctx = Context::default();
        install_fonts(&ctx);
        let mut editor = Editor::new();
        editor.replace_with_plain_text("abcdefghi");
        let theme = EditorTheme::dark();
        let mut start = Pos2::ZERO;
        let mut end = Pos2::ZERO;
        let mut expected_start = Caret::ZERO;
        let mut expected_end = Caret::ZERO;

        // Resolve stable screen positions inside `a` and near `f` from the
        // same shaped galley used by production hit-testing.
        let _ = ctx.run(editor_test_input(Vec::new()), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let rect = ui.max_rect();
                let layouts = layout_document(&mut editor, ui, rect);
                let entry = &layouts[0];
                let row = entry.galley.rows.first().expect("shaped text row");
                let x0 = entry.galley.pos_from_ccursor(CCursor::new(0)).left();
                let x1 = entry.galley.pos_from_ccursor(CCursor::new(1)).left();
                let x6 = entry.galley.pos_from_ccursor(CCursor::new(6)).left();
                let y = entry.text_origin.y + (row.min_y() + row.max_y()) * 0.5;
                start = Pos2::new(entry.text_origin.x + x0 + (x1 - x0) * 0.2, y);
                end = Pos2::new(entry.text_origin.x + x6, y);
                expected_start = hit_test(&editor, &layouts, start);
                expected_end = hit_test(&editor, &layouts, end);
                // Register the interactive editor rect for the following
                // pointer frames; egui resolves interaction ownership from
                // widget geometry retained across frames.
                paint(&mut editor, ui, &theme);
            });
        });
        assert_eq!(expected_start, Caret { para: 0, offset: 0 });
        assert!(expected_end.offset > expected_start.offset);

        // Pressing alone remains a potential click. Moving far enough on the
        // next frame starts the drag; the selection must still anchor at the
        // original press position rather than this later pointer position.
        let press = vec![
            egui::Event::PointerMoved(start),
            egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ];
        let _ = ctx.run(editor_test_input(press), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                paint(&mut editor, ui, &theme);
            });
        });
        let _ = ctx.run(
            editor_test_input(vec![egui::Event::PointerMoved(end)]),
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    paint(&mut editor, ui, &theme);
                });
            },
        );

        assert_eq!(editor.selection().anchor, expected_start);
        assert_eq!(editor.selection().caret, expected_end);
    }

    fn editor_test_input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
            events,
            ..Default::default()
        }
    }

    #[test]
    fn editor_navigation_keys_do_not_move_focus_to_the_toolbar() {
        let ctx = Context::default();
        install_fonts(&ctx);
        let mut editor = Editor::new();
        let theme = EditorTheme::dark();
        let mut editor_id = None;

        // First pass gives the editor focus; the second pass installs egui's
        // focus-lock filter for the now-stable focused widget.
        for _ in 0..2 {
            let _ = ctx.run(editor_test_input(Vec::new()), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let _toolbar_target = ui.button("Toolbar target");
                    editor_id = Some(paint(&mut editor, ui, &theme).id);
                });
            });
        }
        let editor_id = editor_id.expect("editor response id");
        assert!(ctx.memory(|memory| memory.has_focus(editor_id)));

        let arrow_up = egui::Event::Key {
            key: Key::ArrowUp,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let _ = ctx.run(editor_test_input(vec![arrow_up]), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _toolbar_target = ui.button("Toolbar target");
                let _editor_response = paint(&mut editor, ui, &theme);
            });
        });

        assert!(
            ctx.memory(|memory| memory.has_focus(editor_id)),
            "arrow navigation must keep keyboard focus in the editor"
        );

        let tab = egui::Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let _ = ctx.run(editor_test_input(vec![tab]), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _toolbar_target = ui.button("Toolbar target");
                let _editor_response = paint(&mut editor, ui, &theme);
            });
        });
        assert!(ctx.memory(|memory| memory.has_focus(editor_id)));
        assert_eq!(editor.doc.paragraph(0).unwrap().style.indent, 1);
    }

    #[test]
    fn unicode_caret_offsets_stay_character_based() {
        let ctx = Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let galley = ctx.fonts(|fonts| {
                fonts.layout(
                    "A中😀e\u{301}".to_string(),
                    FontId::proportional(BODY_SIZE),
                    Color32::WHITE,
                    f32::INFINITY,
                )
            });

            assert_eq!(text_char_len(&galley), 5);
            for offset in 0..=5 {
                assert_eq!(galley_char_index(&galley, offset), offset);
                let cursor = galley.from_ccursor(CCursor::new(offset));
                assert_eq!(cursor.ccursor.index, offset);
            }

            // The old bug passed UTF-8 bytes (1, 4, 8, ...) to CCursor. At the
            // second visible character that would already jump to the end.
            assert_eq!("A中".len(), 4);
            assert_eq!(galley_char_index(&galley, 2), 2);
        });
    }

    /// End-to-end check of the text-input pipeline: build a real egui
    /// Context, inject an Event::Text, run handle_keyboard, and confirm the
    /// document receives the typed text. This pins down that input routing
    /// works independently of the GUI focus machinery.
    #[test]
    fn handle_keyboard_inserts_text_from_event() {
        let ctx = Context::default();
        let mut editor = Editor::new();

        // Inject a Text event for the current frame.
        ctx.input_mut(|i| {
            i.events.push(egui::Event::Text("Hello".to_string()));
        });

        handle_keyboard(&mut editor, &ctx, &[]);

        assert_eq!(editor.doc.to_plain_text(), "Hello");
    }

    #[test]
    fn handle_keyboard_backspace_deletes() {
        let ctx = Context::default();
        let mut editor = Editor::new();
        editor.insert_text("abc");

        ctx.input_mut(|i| {
            i.events.push(egui::Event::Key {
                key: Key::Backspace,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
                physical_key: None,
            });
        });

        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.to_plain_text(), "ab");
    }

    #[test]
    fn handle_keyboard_enter_splits_paragraph() {
        let ctx = Context::default();
        let mut editor = Editor::new();
        editor.insert_text("ab");

        ctx.input_mut(|i| {
            i.events.push(egui::Event::Key {
                key: Key::Enter,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
                physical_key: None,
            });
        });

        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.paragraph_count(), 2);
    }

    /// Multiple text events in one frame should all be inserted in order.
    #[test]
    fn handle_keyboard_multiple_text_events_concatenate() {
        let ctx = Context::default();
        let mut editor = Editor::new();

        ctx.input_mut(|i| {
            i.events.push(egui::Event::Text("foo".to_string()));
            i.events.push(egui::Event::Text("bar".to_string()));
        });

        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.to_plain_text(), "foobar");
    }

    #[test]
    fn handle_keyboard_ime_commit_inserts_cjk() {
        // A committed IME candidate must be inserted as text, end-to-end
        // through the real event pipeline.
        let ctx = Context::default();
        let mut editor = Editor::new();
        ctx.input_mut(|i| {
            i.events
                .push(egui::Event::Ime(egui::ImeEvent::Commit("你好".to_string())));
        });
        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.to_plain_text(), "你好");
        assert!(editor.view.preedit.is_none(), "commit should clear preedit");
    }

    #[test]
    fn handle_keyboard_ime_preedit_stores_but_does_not_insert() {
        // While composing (Preedit set), the candidate must NOT be inserted as
        // document text, and it must suppress key handling (Backspace etc.).
        let ctx = Context::default();
        let mut editor = Editor::new();
        editor.insert_text("x");
        // Start composing a candidate.
        ctx.input_mut(|i| {
            i.events
                .push(egui::Event::Ime(egui::ImeEvent::Preedit("ni".to_string())));
            i.events.push(egui::Event::Key {
                key: Key::Backspace,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
                physical_key: None,
            });
        });
        handle_keyboard(&mut editor, &ctx, &[]);
        // Existing "x" untouched (backspace was suppressed), no preedit text
        // inserted into the doc, but the preedit string is remembered.
        assert_eq!(editor.doc.to_plain_text(), "x");
        assert_eq!(editor.view.preedit.as_deref(), Some("ni"));
    }

    #[test]
    fn paste_event_works_without_a_separate_ctrl_v_key_event() {
        let ctx = Context::default();
        let mut editor = Editor::new();
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Paste("粘贴😀".to_string()));
        });
        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.to_plain_text(), "粘贴😀");
    }

    #[test]
    fn native_copy_event_copies_the_rich_editor_selection() {
        let ctx = Context::default();
        let mut editor = Editor::new();
        editor.replace_with_plain_text("A中B\nCD");
        editor.view.selection = Selection {
            anchor: Caret { para: 0, offset: 1 },
            caret: Caret { para: 1, offset: 1 },
        };
        editor.view.caret = editor.view.selection.caret;
        ctx.input_mut(|input| input.events.push(egui::Event::Copy));

        handle_keyboard(&mut editor, &ctx, &[]);

        assert_eq!(ctx.output(|output| output.copied_text.clone()), "中B\nC");
        assert_eq!(editor.doc.to_plain_text(), "A中B\nCD");
    }

    #[test]
    fn native_cut_event_copies_then_removes_the_selection() {
        let ctx = Context::default();
        let mut editor = Editor::new();
        editor.replace_with_plain_text("A中B\nCD");
        editor.view.selection = Selection {
            anchor: Caret { para: 0, offset: 1 },
            caret: Caret { para: 1, offset: 1 },
        };
        editor.view.caret = editor.view.selection.caret;
        ctx.input_mut(|input| input.events.push(egui::Event::Cut));

        handle_keyboard(&mut editor, &ctx, &[]);

        assert_eq!(ctx.output(|output| output.copied_text.clone()), "中B\nC");
        assert_eq!(editor.doc.to_plain_text(), "AD");
    }

    #[test]
    fn empty_selection_ctrl_x_copies_and_deletes_the_current_line() {
        let ctx = Context::default();
        let mut editor = Editor::new();
        editor.replace_with_plain_text("one\ntwo\nthree");
        editor.move_caret_internal(Caret { para: 1, offset: 1 }, false);
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Key {
                key: Key::X,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::CTRL,
                physical_key: None,
            });
        });
        handle_keyboard(&mut editor, &ctx, &[]);

        assert_eq!(ctx.output(|output| output.copied_text.clone()), "two\n");
        assert_eq!(editor.doc.to_plain_text(), "one\nthree");
        assert_eq!(editor.caret(), Caret { para: 1, offset: 1 });

        editor.undo();
        assert_eq!(editor.doc.to_plain_text(), "one\ntwo\nthree");
    }

    #[test]
    fn ctrl_arrow_moves_by_word() {
        let mut editor = Editor::new();
        editor.insert_text("hello, 世界");
        editor.move_caret_internal(Caret::ZERO, false);
        move_word_right(&mut editor, false);
        assert_eq!(editor.caret(), Caret { para: 0, offset: 7 });
        move_word_right(&mut editor, false);
        assert_eq!(editor.caret(), Caret { para: 0, offset: 9 });
        move_word_left(&mut editor, false);
        assert_eq!(editor.caret(), Caret { para: 0, offset: 7 });
    }

    #[test]
    fn tab_and_shift_tab_indent_selected_lines() {
        let mut editor = Editor::new();
        editor.replace_with_plain_text("one\ntwo\nthree");
        editor.view.selection = Selection {
            anchor: Caret { para: 0, offset: 1 },
            caret: Caret { para: 2, offset: 0 },
        };
        editor.view.caret = editor.view.selection.caret;

        let ctx = Context::default();
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Key {
                key: Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        });
        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.paragraph(0).unwrap().style.indent, 1);
        assert_eq!(editor.doc.paragraph(1).unwrap().style.indent, 1);
        assert_eq!(editor.doc.paragraph(2).unwrap().style.indent, 0);

        let ctx = Context::default();
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Key {
                key: Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::SHIFT,
            });
        });
        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.paragraph(0).unwrap().style.indent, 0);
        assert_eq!(editor.doc.paragraph(1).unwrap().style.indent, 0);
    }

    #[test]
    fn shift_tab_removes_leading_spaces_from_selected_lines() {
        let mut editor = Editor::new();
        editor.replace_with_plain_text("      one\n  two\nthree");
        editor.view.selection = Selection {
            anchor: Caret { para: 0, offset: 6 },
            caret: Caret { para: 2, offset: 0 },
        };
        editor.view.caret = editor.view.selection.caret;

        let ctx = Context::default();
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Key {
                key: Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::SHIFT,
            });
        });
        handle_keyboard(&mut editor, &ctx, &[]);

        assert_eq!(editor.doc.to_plain_text(), "    one\ntwo\nthree");
        assert_eq!(editor.selection().anchor, Caret { para: 0, offset: 4 });
        assert_eq!(editor.selection().caret, Caret { para: 2, offset: 0 });

        editor.undo();
        assert_eq!(editor.doc.to_plain_text(), "      one\n  two\nthree");
    }

    #[test]
    fn three_hyphens_then_enter_inserts_a_divider() {
        let mut editor = Editor::new();
        editor.insert_text("---");
        let ctx = Context::default();
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        });

        handle_keyboard(&mut editor, &ctx, &[]);

        assert_eq!(editor.doc.paragraph_count(), 2);
        assert!(matches!(
            editor.doc.paragraph(0).unwrap().style.kind,
            ParagraphKind::Divider
        ));
        assert_eq!(editor.doc.paragraph(0).unwrap().char_len(), 0);
        assert_eq!(editor.caret(), Caret { para: 1, offset: 0 });

        editor.undo();
        assert_eq!(editor.doc.to_plain_text(), "---");
    }

    #[test]
    fn alt_arrow_shortcuts_move_and_duplicate_lines() {
        let mut editor = Editor::new();
        editor.replace_with_plain_text("one\ntwo\nthree");
        editor.move_caret_internal(Caret { para: 1, offset: 1 }, false);

        let ctx = Context::default();
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Key {
                key: Key::ArrowUp,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::ALT,
            });
        });
        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.to_plain_text(), "two\none\nthree");
        assert_eq!(editor.caret(), Caret { para: 0, offset: 1 });

        let ctx = Context::default();
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Key {
                key: Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::ALT | Modifiers::SHIFT,
            });
        });
        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.to_plain_text(), "two\ntwo\none\nthree");
        assert_eq!(editor.caret(), Caret { para: 1, offset: 1 });
    }

    #[test]
    fn ctrl_d_deletes_the_current_line_and_is_undoable() {
        let mut editor = Editor::new();
        editor.replace_with_plain_text("one\ntwo\nthree");
        editor.move_caret_internal(Caret { para: 1, offset: 1 }, false);
        let ctx = Context::default();
        ctx.input_mut(|input| {
            input.events.push(egui::Event::Key {
                key: Key::D,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::CTRL,
            });
        });

        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.to_plain_text(), "one\nthree");
        assert_eq!(editor.caret(), Caret { para: 1, offset: 1 });

        editor.undo();
        assert_eq!(editor.doc.to_plain_text(), "one\ntwo\nthree");
        assert_eq!(editor.caret(), Caret { para: 1, offset: 1 });
    }

    #[test]
    fn ime_commit_does_not_also_apply_the_candidate_key() {
        let ctx = Context::default();
        let mut editor = Editor::new();
        ctx.input_mut(|input| {
            input
                .events
                .push(egui::Event::Ime(egui::ImeEvent::Commit("你".to_string())));
            input.events.push(egui::Event::Key {
                key: Key::Enter,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
                physical_key: None,
            });
            input.events.push(egui::Event::Text("你".to_string()));
        });
        handle_keyboard(&mut editor, &ctx, &[]);
        assert_eq!(editor.doc.to_plain_text(), "你");
    }
}
