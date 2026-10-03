//! Minimal HTML import/export for the rich text document model.
//!
//! We support a small, well-defined subset of HTML sufficient for notes:
//!   - Block: `<p>`, `<h1>`..`<h3>`, `<ul>`, `<ol>`, `<li>`, `<blockquote>`,
//!     `<hr>`, `<div>`, `<br>` (treated as paragraph break).
//!   - Inline: `<b>`/`<strong>`, `<i>`/`<em>`, `<u>`, `<s>`/`<del>`, `<mark>`,
//!     `<span style="...">`, `<font color="...">`, `<sub>`/`<sup>` (ignored).
//!   - Alignment, paragraph indentation and line marks via block attributes.
//!
//! Export produces clean, indented HTML with inline `style=` attributes — no
//! external CSS dependency — so a single `.html` file is self-contained and
//! opens identically in any browser.

use crate::doc::{Align, Document, Paragraph, ParagraphKind, ParagraphStyle, TextRun, TextStyle};
use egui::{Color32, FontFamily};
use std::fmt::Write as _;
use std::sync::Arc;

// --------------------------- EXPORT ---------------------------

/// Serialize a [`Document`] to a standalone HTML string.
pub fn export_html(doc: &Document) -> String {
    let mut out = String::new();
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n");
    out.push_str("<meta charset=\"utf-8\">\n");
    out.push_str("<meta name=\"generator\" content=\"notepad_html\">\n");
    out.push_str("<title>");
    append_html_escaped(&mut out, &doc_title(doc));
    out.push_str("</title>\n");
    out.push_str("<style>\n");
    out.push_str(DEFAULT_CSS);
    out.push_str("\n</style>\n");
    out.push_str("</head>\n<body>\n");

    // Compute ordered-list counters per nesting level while emitting valid
    // list containers. Older builds wrote top-level <li> elements and also
    // embedded a literal bullet, producing invalid HTML and duplicate markers.
    let mut ol_counters: [u32; 7] = [0; 7];
    let mut open_list: Option<bool> = None; // true = ol, false = ul

    for p in &doc.paragraphs {
        let list_kind = match p.style.kind {
            ParagraphKind::Bullet { .. } => Some(false),
            ParagraphKind::Numbered { .. } => Some(true),
            _ => None,
        };
        if list_kind != open_list {
            if let Some(was_ordered) = open_list {
                out.push_str(if was_ordered { "</ol>\n" } else { "</ul>\n" });
            }
            if let Some(is_ordered) = list_kind {
                out.push_str(if is_ordered {
                    "<ol class=\"np5-list\">\n"
                } else {
                    "<ul class=\"np5-list\">\n"
                });
                if is_ordered {
                    ol_counters = [0; 7];
                }
            }
            open_list = list_kind;
        }

        match p.style.kind {
            ParagraphKind::Numbered { level } => {
                let level = (level as usize).min(6);
                ol_counters[level] = ol_counters[level].saturating_add(1);
                for counter in ol_counters.iter_mut().skip(level + 1) {
                    *counter = 0;
                }
                export_list_item(p, Some(ol_counters[level]), &mut out);
            }
            ParagraphKind::Bullet { .. } => export_list_item(p, None, &mut out),
            _ => export_paragraph(p, &mut out),
        }
    }
    if let Some(was_ordered) = open_list {
        out.push_str(if was_ordered { "</ol>\n" } else { "</ul>\n" });
    }

    out.push_str("</body>\n</html>\n");
    out
}

pub fn doc_title(doc: &Document) -> String {
    for p in &doc.paragraphs {
        let mut title = String::with_capacity(96);
        let mut pending_whitespace = String::new();
        let mut title_chars = 0usize;
        for ch in p.chars().skip_while(|ch| ch.is_whitespace()) {
            if ch.is_whitespace() {
                if title_chars + pending_whitespace.chars().count() < 80 {
                    pending_whitespace.push(ch);
                }
                continue;
            }
            for whitespace in pending_whitespace.drain(..) {
                if title_chars == 80 {
                    return title;
                }
                title.push(whitespace);
                title_chars += 1;
            }
            if title_chars == 80 {
                return title;
            }
            title.push(ch);
            title_chars += 1;
        }
        if !title.is_empty() {
            return title;
        }
    }
    "Untitled".to_string()
}

fn export_paragraph(p: &Paragraph, out: &mut String) {
    if p.style.kind == ParagraphKind::Divider {
        out.push_str("<hr");
        append_block_style_attrs(p, out);
        out.push_str(">\n");
        return;
    }
    let tag = block_tag(&p.style.kind);
    out.push('<');
    out.push_str(tag);
    append_block_style_attrs(p, out);
    out.push('>');
    if p.runs.is_empty() {
        out.push_str("<br>");
    } else {
        append_paragraph_body_html(p, out);
    }
    out.push_str("</");
    out.push_str(tag);
    out.push_str(">\n");
}

fn export_list_item(p: &Paragraph, value: Option<u32>, out: &mut String) {
    let (kind, level) = match p.style.kind {
        ParagraphKind::Bullet { level } => ("ul", level),
        ParagraphKind::Numbered { level } => ("ol", level),
        _ => return,
    };
    out.push_str("  <li class=\"");
    let _ = write!(out, "np5-{kind}-{level}");
    out.push('"');
    if let Some(value) = value {
        let _ = write!(out, " value=\"{value}\"");
    }
    append_block_style_attrs(p, out);
    out.push('>');
    if p.runs.is_empty() {
        out.push_str("<br>");
    } else {
        append_paragraph_body_html(p, out);
    }
    out.push_str("</li>\n");
}

fn block_tag(kind: &ParagraphKind) -> &'static str {
    match kind {
        ParagraphKind::Heading1 => "h1",
        ParagraphKind::Heading2 => "h2",
        ParagraphKind::Heading3 => "h3",
        ParagraphKind::Quote => "blockquote",
        ParagraphKind::Bullet { .. } | ParagraphKind::Numbered { .. } => "li",
        ParagraphKind::Body => "p",
        ParagraphKind::Divider => "hr",
    }
}

fn align_str(a: Align) -> &'static str {
    match a {
        Align::Left => "left",
        Align::Center => "center",
        Align::Right => "right",
    }
}

fn append_block_style_attrs(p: &Paragraph, out: &mut String) {
    let has_align = p.style.align != Align::Left;
    let has_indent = p.style.indent > 0;
    if has_align || has_indent {
        out.push_str(" style=\"");
        if has_align {
            out.push_str("text-align:");
            out.push_str(align_str(p.style.align));
        }
        if has_indent {
            if has_align {
                out.push(';');
            }
            out.push_str("margin-left:");
            let _ = write!(out, "{}", u16::from(p.style.indent) * 26);
            out.push_str("px");
        }
        out.push('"');
    }
    if has_indent {
        out.push_str(" data-np5-indent=\"");
        let _ = write!(out, "{}", p.style.indent);
        out.push('"');
    }
    if p.style.marked {
        out.push_str(" data-np5-mark=\"true\"");
    }
}

fn append_paragraph_body_html(p: &Paragraph, out: &mut String) {
    for r in p.runs.iter() {
        append_run_html(r, out);
    }
}

fn append_run_html(r: &TextRun, out: &mut String) {
    out.push_str("<span style=\"");
    let mut needs_separator = false;
    let mut push_static_style = |style: &'static str, out: &mut String| {
        if needs_separator {
            out.push(';');
        }
        out.push_str(style);
        needs_separator = true;
    };
    if r.style.bold {
        push_static_style("font-weight:bold", out);
    }
    if r.style.italic {
        push_static_style("font-style:italic", out);
    }
    if r.style.underline {
        push_static_style("text-decoration:underline", out);
    }
    if r.style.strikethrough {
        push_static_style("text-decoration:line-through", out);
    }
    if r.style.size > 0.0 {
        if needs_separator {
            out.push(';');
        }
        let _ = write!(out, "font-size:{}pt", r.style.size);
        needs_separator = true;
    }
    if let Some(c) = r.style.color {
        if needs_separator {
            out.push(';');
        }
        out.push_str("color:");
        append_color_hex(out, c);
        needs_separator = true;
    }
    if let Some(c) = r.style.background {
        if needs_separator {
            out.push(';');
        }
        out.push_str("background-color:");
        append_color_hex(out, c);
        needs_separator = true;
    }
    let family = match &r.style.family {
        FontFamily::Monospace => "monospace,'Consolas','Courier New'",
        FontFamily::Name(name) => match &**name {
            "SimSun" => "'SimSun','宋体',serif",
            "SimHei" => "'SimHei','黑体',sans-serif",
            "YaHei" => "'Microsoft YaHei','微软雅黑',sans-serif",
            _ => "inherit",
        },
        _ => "inherit",
    };
    if needs_separator {
        out.push(';');
    }
    out.push_str("font-family:");
    out.push_str(family);
    out.push_str("\">");
    append_html_escaped(out, r.text.as_str());
    out.push_str("</span>");
}

fn color_hex(c: Color32) -> String {
    let mut out = String::with_capacity(7);
    append_color_hex(&mut out, c);
    out
}

fn append_color_hex(out: &mut String, c: Color32) {
    let _ = write!(out, "#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b());
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    append_html_escaped(&mut out, s);
    out
}

fn append_html_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

const DEFAULT_CSS: &str = "body{font-family:'Segoe UI',Arial,sans-serif;font-size:14pt;line-height:1.55;color:#222;background:#fff;max-width:820px;margin:24px auto;padding:0 16px;}
h1{font-size:28pt;margin:18pt 0 8pt;}
h2{font-size:22pt;margin:16pt 0 6pt;}
h3{font-size:18pt;margin:14pt 0 4pt;}
p{margin:4pt 0;}
blockquote{margin:8pt 0;padding:4pt 12pt;border-left:4px solid #cfe;margin-left:0;color:#345;}
hr{border:none;border-top:1px solid #ddd;margin:12pt 0;}
ul.np5-list,ol.np5-list{margin:4pt 0;padding:0;}
li.np5-ul-0{list-style:disc;margin-left:24px;}
li.np5-ul-1{list-style:circle;margin-left:48px;}
li.np5-ul-2{list-style:square;margin-left:72px;}
li.np5-ol-0{list-style:decimal;margin-left:24px;}
li.np5-ol-1{list-style:lower-alpha;margin-left:48px;}
li.np5-ol-2{list-style:lower-roman;margin-left:72px;}";

// --------------------------- IMPORT ---------------------------

/// Parse an HTML string into a [`Document`]. Tolerant of malformed input —
/// unknown tags are ignored and their text content preserved.
pub fn import_html(html: &str) -> Document {
    let mut parser = Parser::new();
    tokenize(html, |token| parser.feed(token));
    parser.finish()
}

#[derive(Debug, Clone)]
enum Token<'a> {
    OpenTag {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    CloseTag {
        name: String,
    },
    Text(&'a str),
    Comment,
    Doctype,
}

fn tokenize(src: &str, mut emit: impl FnMut(Token<'_>)) {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let n = bytes.len();
    while i < n {
        if bytes[i] == b'<' {
            // Tag.
            if bytes[i..].starts_with(b"<!--") {
                if let Some(relative_end) = src[i + 4..].find("-->") {
                    i += 4 + relative_end + 3;
                } else {
                    i = n;
                }
                emit(Token::Comment);
                continue;
            }
            if starts_with_ascii_case_insensitive(bytes, i, b"<!doctype") {
                if let Some(relative_end) = bytes[i..].iter().position(|&byte| byte == b'>') {
                    i += relative_end + 1;
                } else {
                    i = n;
                }
                emit(Token::Doctype);
                continue;
            }
            // Closing tag?
            if i + 1 < n && bytes[i + 1] == b'/' {
                let mut j = i + 2;
                let start = j;
                while j < n && bytes[j] != b'>' {
                    j += 1;
                }
                emit(Token::CloseTag {
                    name: src[start..j].trim().to_ascii_lowercase(),
                });
                i = (j + 1).min(n);
                continue;
            }
            // Opening tag.
            let mut j = i + 1;
            let name_start = j;
            while j < n && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' && bytes[j] != b'/' {
                j += 1;
            }
            let name = src[name_start..j].to_ascii_lowercase();
            // Parse attributes until '>' or '/>'.
            let mut attrs: Vec<(String, String)> = Vec::new();
            let mut self_closing = false;
            while j < n && bytes[j] != b'>' {
                if bytes[j] == b'/' {
                    self_closing = true;
                    j += 1;
                    continue;
                }
                if bytes[j].is_ascii_whitespace() {
                    j += 1;
                    continue;
                }
                // Attribute name.
                let a_start = j;
                while j < n
                    && !bytes[j].is_ascii_whitespace()
                    && bytes[j] != b'='
                    && bytes[j] != b'>'
                    && bytes[j] != b'/'
                {
                    j += 1;
                }
                let aname = src[a_start..j].to_ascii_lowercase();
                let mut aval = String::new();
                // Skip ws.
                while j < n && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < n && bytes[j] == b'=' {
                    j += 1;
                    while j < n && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < n && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let quote = bytes[j];
                        j += 1;
                        let v_start = j;
                        while j < n && bytes[j] != quote {
                            j += 1;
                        }
                        aval.push_str(&src[v_start..j]);
                        if j < n {
                            j += 1;
                        }
                    } else {
                        let v_start = j;
                        while j < n
                            && !bytes[j].is_ascii_whitespace()
                            && bytes[j] != b'>'
                            && bytes[j] != b'/'
                        {
                            j += 1;
                        }
                        aval.push_str(&src[v_start..j]);
                    }
                }
                if !aname.is_empty() {
                    attrs.push((aname, aval));
                }
            }
            if j < n && bytes[j] == b'>' {
                j += 1;
            }
            // <br>, <hr>, <img> ... are self-closing by HTML rules.
            if matches!(
                name.as_str(),
                "br" | "hr" | "img" | "meta" | "link" | "input"
            ) {
                self_closing = true;
            }
            // Raw-text elements: their textual content (CSS, JS, the title
            // string) is NOT document text — skip from here to the matching
            // close tag so it never reaches the parser as a Text run.
            let is_raw_text = !self_closing && is_raw_text_element(&name);
            let raw_text_end = is_raw_text.then(|| find_close_tag(src, j, &name)).flatten();
            let unterminated_raw_text = is_raw_text && raw_text_end.is_none();
            emit(Token::OpenTag {
                name,
                attrs,
                self_closing,
            });
            if let Some(end) = raw_text_end {
                i = end;
            } else if unterminated_raw_text {
                i = n;
            } else {
                i = j;
            }
        } else {
            // Text run until next '<'.
            let start = i;
            i = src[start..]
                .find('<')
                .map_or(n, |relative_end| start + relative_end);
            emit(Token::Text(&src[start..i]));
        }
    }
}

fn starts_with_ascii_case_insensitive(haystack: &[u8], at: usize, needle: &[u8]) -> bool {
    haystack
        .get(at..at.saturating_add(needle.len()))
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(needle))
}

/// HTML elements whose content is raw text (not parsed as markup) and which
/// carry no document content we care about, so we skip them entirely on import.
fn is_raw_text_element(name: &str) -> bool {
    matches!(name, "style" | "script" | "title" | "head" | "noscript")
}

/// Find the index just past the closing tag `</name>` starting from `from`.
/// Case-insensitive on the tag name.
fn find_close_tag(src: &str, from: usize, name: &str) -> Option<usize> {
    let bytes = src.as_bytes();
    let name = name.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        i += src[i..].find('<')?;
        let name_start = i + 2;
        let name_end = name_start + name.len();
        let is_match = bytes.get(i + 1) == Some(&b'/')
            && bytes
                .get(name_start..name_end)
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name))
            && bytes
                .get(name_end)
                .is_some_and(|byte| *byte == b'>' || *byte == b'/' || byte.is_ascii_whitespace());
        if is_match {
            let relative_end = bytes[name_end..].iter().position(|&byte| byte == b'>')?;
            return Some(name_end + relative_end + 1);
        }
        i += 1;
    }
    None
}

// ---- recursive-descent-ish builder over the token stream ----

struct Parser {
    paragraphs: Vec<Paragraph>,
    cur: Paragraph,
    style_stack: Vec<TextStyle>,
    pending_block: Option<ParagraphStyle>,
    /// Open list context stack to assign levels.
    list_stack: Vec<bool>, // true = ol, false = ul
}

impl Parser {
    fn new() -> Self {
        Self {
            paragraphs: Vec::new(),
            cur: Paragraph::new_body(),
            style_stack: vec![TextStyle::default()],
            pending_block: None,
            list_stack: Vec::new(),
        }
    }

    fn current_style(&self) -> TextStyle {
        self.style_stack.last().cloned().unwrap_or_default()
    }

    fn push_text(&mut self, raw: &str) {
        let mut text = decode_entities_impl(raw, true);
        let started_with_space = text.starts_with(' ');
        let trim_start = text.len() - text.trim_start_matches(|c: char| c.is_whitespace()).len();
        // Collapse repeated whitespace from the left boundary only; keep internal.
        if trim_start == text.len() && self.cur.runs.is_empty() {
            return;
        }
        if trim_start == text.len() {
            // Keep a single space between words across tags.
            if let Some(last) = Arc::make_mut(&mut self.cur.runs).last_mut() {
                if !last.text.ends_with(' ') {
                    Arc::make_mut(&mut last.text).push(' ');
                }
            }
            return;
        }
        if started_with_space {
            // Preserve exactly one leading space if there was an ASCII-space
            // boundary, matching the previous parser semantics.
            text.replace_range(..trim_start, " ");
        } else {
            text.drain(..trim_start);
        }
        let style = self.current_style();
        Arc::make_mut(&mut self.cur.runs).push(TextRun {
            text: Arc::new(text),
            style,
        });
    }

    fn flush(&mut self) {
        // Merge trailing spaces.
        let mut p = std::mem::take(&mut self.cur);
        p.normalize();
        // Trim overall whitespace at boundaries for clean output.
        trim_paragraph_edges(&mut p);
        p.normalize();
        if !p.runs.is_empty() || self.pending_block_is_real() {
            // Apply pending block style to the just-finished paragraph.
            if let Some(bs) = self.pending_block.take() {
                p.style = bs;
            }
            self.paragraphs.push(p);
        } else {
            // Empty paragraph: keep as a blank body line only if we have content already.
            if !self.paragraphs.is_empty() {
                // Drop empty lines from import to keep notes tidy.
            } else {
                self.paragraphs.push(p);
            }
        }
    }

    fn pending_block_is_real(&self) -> bool {
        self.pending_block.is_some()
    }

    fn feed(&mut self, tok: Token<'_>) {
        match tok {
            Token::Text(t) => self.push_text(t),
            Token::Comment | Token::Doctype => {}
            Token::OpenTag {
                name,
                attrs,
                self_closing,
            } => self.on_open(&name, &attrs, self_closing),
            Token::CloseTag { name } => self.on_close(&name),
        }
    }

    fn on_open(&mut self, name: &str, attrs: &[(String, String)], self_closing: bool) {
        match name {
            "br" => {
                // Treat as paragraph break.
                self.flush();
                return;
            }
            "hr" => {
                self.flush();
                let mut p = Paragraph::new_body();
                p.style = paragraph_style_from_attrs(ParagraphKind::Divider, attrs);
                self.paragraphs.push(p);
                return;
            }
            "h1" | "h2" | "h3" => {
                self.flush();
                let kind = match name {
                    "h1" => ParagraphKind::Heading1,
                    "h2" => ParagraphKind::Heading2,
                    _ => ParagraphKind::Heading3,
                };
                let bs = paragraph_style_from_attrs(kind, attrs);
                self.pending_block = Some(bs);
            }
            "blockquote" => {
                self.flush();
                let bs = paragraph_style_from_attrs(ParagraphKind::Quote, attrs);
                self.pending_block = Some(bs);
            }
            "p" | "div" => {
                self.flush();
                let bs = paragraph_style_from_attrs(ParagraphKind::Body, attrs);
                self.pending_block = Some(bs);
            }
            "ul" => {
                self.list_stack.push(false);
            }
            "ol" => {
                self.list_stack.push(true);
            }
            "li" => {
                self.flush();
                let kind = if let Some(kind) = list_kind_from_attrs(attrs) {
                    kind
                } else if let Some(&is_ol) = self.list_stack.last() {
                    let level = self.list_stack.len().saturating_sub(1).min(6) as u8;
                    if is_ol {
                        ParagraphKind::Numbered { level }
                    } else {
                        ParagraphKind::Bullet { level }
                    }
                } else {
                    ParagraphKind::Bullet { level: 0 }
                };
                let bs = paragraph_style_from_attrs(kind, attrs);
                self.pending_block = Some(bs);
            }
            "b" | "strong" => {
                let mut s = self.current_style();
                s.bold = true;
                self.style_stack.push(s);
            }
            "i" | "em" => {
                let mut s = self.current_style();
                s.italic = true;
                self.style_stack.push(s);
            }
            "u" => {
                let mut s = self.current_style();
                s.underline = true;
                self.style_stack.push(s);
            }
            "s" | "del" | "strike" => {
                let mut s = self.current_style();
                s.strikethrough = true;
                self.style_stack.push(s);
            }
            "mark" => {
                let mut s = self.current_style();
                s.background = Some(Color32::from_rgb(0xFF, 0xF0, 0x59));
                self.style_stack.push(s);
            }
            "font" => {
                let mut s = self.current_style();
                if let Some(c) = attr(attrs, "color").and_then(parse_css_color) {
                    s.color = Some(c);
                }
                if let Some(sz) = attr(attrs, "size") {
                    if let Ok(v) = sz.parse::<f32>() {
                        s.size = html_font_size_to_pt(v);
                    }
                }
                // Also honor inline style="..." on <font> for parity.
                apply_style_attr(&mut s, attrs);
                self.style_stack.push(s);
            }
            "span" => {
                let mut s = self.current_style();
                apply_style_attr(&mut s, attrs);
                self.style_stack.push(s);
            }
            "code" | "pre" => {
                let mut s = self.current_style();
                s.family = FontFamily::Monospace;
                self.style_stack.push(s);
            }
            _ => {}
        }
        if self_closing {
            // For self-closing variants of inline tags, immediately pop.
            match name {
                "b" | "strong" | "i" | "em" | "u" | "s" | "del" | "strike" | "mark" | "font"
                | "span" | "code" => {
                    self.style_stack.pop();
                }
                _ => {}
            }
        }
    }

    fn on_close(&mut self, name: &str) {
        match name {
            "h1" | "h2" | "h3" | "p" | "div" | "blockquote" | "li" => {
                self.flush();
            }
            "ul" | "ol" => {
                self.list_stack.pop();
            }
            "b" | "strong" | "i" | "em" | "u" | "s" | "del" | "strike" | "mark" | "font"
            | "span" | "code" | "pre" => {
                self.style_stack.pop();
            }
            _ => {}
        }
    }

    fn finish(mut self) -> Document {
        self.flush();
        // Trim leading/trailing empty body paragraphs. The exported HTML wraps
        // content in <body>\n<p>...</p>\n</body>; the whitespace around the
        // tags produces blank paragraphs that should not accumulate on each
        // save/load round-trip. We only drop truly empty Body paragraphs —
        // an intentional blank line *between* content is preserved.
        while self.paragraphs.len() > 1 {
            let p = &self.paragraphs[0];
            if p.runs.is_empty()
                && p.style.kind == ParagraphKind::Body
                && p.style.align == Align::Left
                && p.style.indent == 0
            {
                self.paragraphs.remove(0);
            } else {
                break;
            }
        }
        while self.paragraphs.len() > 1 {
            let last = self.paragraphs.len() - 1;
            let p = &self.paragraphs[last];
            if p.runs.is_empty()
                && p.style.kind == ParagraphKind::Body
                && p.style.align == Align::Left
                && p.style.indent == 0
            {
                self.paragraphs.pop();
            } else {
                break;
            }
        }
        if self.paragraphs.is_empty() {
            self.paragraphs.push(Paragraph::new_body());
        }
        let mut d = Document::new();
        d.paragraphs = self.paragraphs;
        d.rebuild_metrics();
        d.set_clean();
        d
    }
}

fn trim_paragraph_edges(p: &mut Paragraph) {
    // Trim leading whitespace from the first run, trailing from the last.
    if let Some(first) = Arc::make_mut(&mut p.runs).first_mut() {
        let trimmed: String = first.text.trim_start().to_string();
        first.text = Arc::new(trimmed);
    }
    if let Some(last) = Arc::make_mut(&mut p.runs).last_mut() {
        let trimmed: String = last.text.trim_end().to_string();
        last.text = Arc::new(trimmed);
    }
    Arc::make_mut(&mut p.runs).retain(|r| !r.text.is_empty());
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn list_kind_from_attrs(attrs: &[(String, String)]) -> Option<ParagraphKind> {
    for class in attr(attrs, "class")?.split_ascii_whitespace() {
        if let Some(level) = class
            .strip_prefix("np5-ul-")
            .and_then(|value| value.parse::<u8>().ok())
        {
            return Some(ParagraphKind::Bullet {
                level: level.min(6),
            });
        }
        if let Some(level) = class
            .strip_prefix("np5-ol-")
            .and_then(|value| value.parse::<u8>().ok())
        {
            return Some(ParagraphKind::Numbered {
                level: level.min(6),
            });
        }
    }
    None
}

fn align_from_attrs(attrs: &[(String, String)]) -> Align {
    if let Some(style) = attr(attrs, "style") {
        if let Some(a) = extract_css(style, "text-align") {
            return align_from_str(&a);
        }
    }
    if let Some(a) = attr(attrs, "align") {
        return align_from_str(a);
    }
    Align::Left
}

fn paragraph_style_from_attrs(kind: ParagraphKind, attrs: &[(String, String)]) -> ParagraphStyle {
    ParagraphStyle {
        kind,
        align: align_from_attrs(attrs),
        indent: indent_from_attrs(attrs),
        marked: attr(attrs, "data-np5-mark").is_some_and(|value| {
            matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1")
        }),
    }
}

fn indent_from_attrs(attrs: &[(String, String)]) -> u8 {
    if let Some(indent) =
        attr(attrs, "data-np5-indent").and_then(|value| value.trim().parse::<u8>().ok())
    {
        return indent.min(6);
    }
    let Some(margin) = attr(attrs, "style").and_then(|style| extract_css(style, "margin-left"))
    else {
        return 0;
    };
    let number: String = margin
        .trim()
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    let Ok(mut pixels) = number.parse::<f32>() else {
        return 0;
    };
    if margin.trim().to_ascii_lowercase().ends_with("pt") {
        pixels *= 4.0 / 3.0;
    }
    (pixels / 26.0).round().clamp(0.0, 6.0) as u8
}

fn align_from_str(s: &str) -> Align {
    match s.trim().to_lowercase().as_str() {
        "center" => Align::Center,
        "right" => Align::Right,
        _ => Align::Left,
    }
}

fn apply_style_attr(s: &mut TextStyle, attrs: &[(String, String)]) {
    if let Some(style) = attr(attrs, "style") {
        if let Some(v) = extract_css(style, "color") {
            if let Some(c) = parse_css_color(&v) {
                s.color = Some(c);
            }
        }
        if let Some(v) = extract_css(style, "background-color") {
            if let Some(c) = parse_css_color(&v) {
                s.background = Some(c);
            }
        } else if let Some(v) = extract_css(style, "background") {
            if let Some(c) = parse_css_color(&v) {
                s.background = Some(c);
            }
        }
        if let Some(v) = extract_css(style, "font-weight") {
            let lv = v.trim().to_lowercase();
            if lv == "bold" || lv == "700" || lv == "800" || lv == "900" {
                s.bold = true;
            }
        }
        if let Some(v) = extract_css(style, "font-style") {
            if v.trim() == "italic" {
                s.italic = true;
            }
        }
        if let Some(v) = extract_css(style, "text-decoration") {
            let lv = v.trim().to_lowercase();
            if lv.contains("underline") {
                s.underline = true;
            }
            if lv.contains("line-through") {
                s.strikethrough = true;
            }
        }
        if let Some(v) = extract_css(style, "font-size") {
            if let Some(pt) = parse_pt(&v) {
                s.size = pt;
            }
        }
        if let Some(v) = extract_css(style, "font-family") {
            let lv = v.trim().to_lowercase();
            s.family = if lv.contains("mono") || lv.contains("consol") || lv.contains("courier") {
                FontFamily::Monospace
            } else if lv.contains("simsun") || lv.contains("宋体") {
                FontFamily::Name("SimSun".into())
            } else if lv.contains("yahei") || lv.contains("雅黑") {
                FontFamily::Name("YaHei".into())
            } else if lv.contains("simhei") || lv.contains("黑体") {
                FontFamily::Name("SimHei".into())
            } else if lv.contains("segoe") {
                FontFamily::Proportional
            } else {
                s.family.clone()
            };
        }
    }
}

fn extract_css(style: &str, prop: &str) -> Option<String> {
    for decl in style.split(';') {
        let mut it = decl.splitn(2, ':');
        if let (Some(k), Some(v)) = (it.next(), it.next()) {
            if k.trim().eq_ignore_ascii_case(prop) {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn parse_css_color(raw: &str) -> Option<Color32> {
    let s = raw.trim();
    if let Some(h) = s.strip_prefix('#') {
        if h.len() == 6 {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            return Some(Color32::from_rgb(r, g, b));
        }
        if h.len() == 3 {
            let r = u8::from_str_radix(&format!("{0}{0}", &h[0..1]), 16).ok()?;
            let g = u8::from_str_radix(&format!("{0}{0}", &h[1..2]), 16).ok()?;
            let b = u8::from_str_radix(&format!("{0}{0}", &h[2..3]), 16).ok()?;
            return Some(Color32::from_rgb(r, g, b));
        }
    }
    if let Some(rest) = s.strip_prefix("rgb(") {
        let inner = rest.trim_end_matches(')');
        let parts: Vec<&str> = inner.split(',').map(|x| x.trim()).collect();
        if parts.len() == 3 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            return Some(Color32::from_rgb(r, g, b));
        }
    }
    // Named colors — a small palette.
    named_color(s)
}

fn named_color(s: &str) -> Option<Color32> {
    let s = s.to_lowercase();
    Some(match s.as_str() {
        "red" => Color32::from_rgb(0xE0, 0x39, 0x2B),
        "green" => Color32::from_rgb(0x2E, 0x7D, 0x32),
        "blue" => Color32::from_rgb(0x1B, 0x6F, 0xD6),
        "yellow" => Color32::from_rgb(0xFF, 0xEB, 0x3B),
        "orange" => Color32::from_rgb(0xFB, 0x8C, 0x00),
        "purple" => Color32::from_rgb(0x8E, 0x24, 0xAA),
        "black" => Color32::from_rgb(0x1A, 0x1A, 0x1A),
        "white" => Color32::from_rgb(0xFF, 0xFF, 0xFF),
        "gray" | "grey" => Color32::from_rgb(0x80, 0x80, 0x80),
        _ => return None,
    })
}

fn parse_pt(v: &str) -> Option<f32> {
    let v = v.trim().to_lowercase();
    let v = v.trim_end_matches("pt");
    let v = v.trim_end_matches("px");
    v.parse::<f32>().ok()
}

fn html_font_size_to_pt(html_size: f32) -> f32 {
    // HTML <font size> is 1..7; map roughly to points.
    match html_size as i32 {
        1 => 9.0,
        2 => 11.0,
        3 => 14.0,
        4 => 16.0,
        5 => 19.0,
        6 => 24.0,
        _ => 32.0,
    }
}

fn decode_entities(s: &str) -> String {
    decode_entities_impl(s, false)
}

fn decode_entities_impl(s: &str, normalize_newlines: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            // Named/numeric entities are short. Bounding the search avoids a
            // quadratic scan on malformed text containing many bare '&'s.
            let search_end = (i + 34).min(bytes.len());
            if let Some(semi) = find_byte(&bytes[..search_end], i + 1, b';') {
                let ent = std::str::from_utf8(&bytes[i + 1..semi]).unwrap_or("");
                if let Some(c) = entity_to_char(ent) {
                    out.push(if normalize_newlines && matches!(c, '\n' | '\r') {
                        ' '
                    } else {
                        c
                    });
                    i = semi + 1;
                    continue;
                }
            }
        }
        // Safe UTF-8 boundary push.
        let ch = s[i..].chars().next().unwrap_or('\u{FFFD}');
        out.push(if normalize_newlines && matches!(ch, '\n' | '\r') {
            ' '
        } else {
            ch
        });
        i += ch.len_utf8();
    }
    out
}

fn find_byte(bytes: &[u8], from: usize, needle: u8) -> Option<usize> {
    (from..bytes.len()).find(|&i| bytes[i] == needle)
}

fn entity_to_char(ent: &str) -> Option<char> {
    if let Some(num) = ent.strip_prefix('#') {
        let n = if let Some(h) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            u32::from_str_radix(h, 16).ok()?
        } else {
            num.parse::<u32>().ok()?
        };
        return char::from_u32(n);
    }
    Some(match ent {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{00A0}',
        "copy" => '\u{00A9}',
        "reg" => '\u{00AE}',
        "trade" => '\u{2122}',
        "hellip" => '\u{2026}',
        "mdash" => '\u{2014}',
        "ndash" => '\u{2013}',
        "ldquo" => '\u{201C}',
        "rdquo" => '\u{201D}',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "laquo" => '\u{00AB}',
        "raquo" => '\u{00BB}',
        "deg" => '\u{00B0}',
        "plusmn" => '\u{00B1}',
        "times" => '\u{00D7}',
        "divide" => '\u{00F7}',
        "frac12" => '\u{00BD}',
        "frac14" => '\u{00BC}',
        "frac34" => '\u{00BE}',
        "micro" => '\u{00B5}',
        "para" => '\u{00B6}',
        "middot" => '\u{00B7}',
        "bull" => '\u{2022}',
        "dagger" => '\u{2020}',
        "Dagger" => '\u{2021}',
        "permil" => '\u{2030}',
        "euro" => '\u{20AC}',
        "pound" => '\u{00A3}',
        "cent" => '\u{00A2}',
        "yen" => '\u{00A5}',
        "sect" => '\u{00A7}',
        // Latin-1 accented letters.
        "Agrave" => '\u{00C0}',
        "Aacute" => '\u{00C1}',
        "Acirc" => '\u{00C2}',
        "Atilde" => '\u{00C3}',
        "Auml" => '\u{00C4}',
        "Aring" => '\u{00C5}',
        "AElig" => '\u{00C6}',
        "Ccedil" => '\u{00C7}',
        "Egrave" => '\u{00C8}',
        "Eacute" => '\u{00C9}',
        "Ecirc" => '\u{00CA}',
        "Euml" => '\u{00CB}',
        "Igrave" => '\u{00CC}',
        "Iacute" => '\u{00CD}',
        "Icirc" => '\u{00CE}',
        "Iuml" => '\u{00CF}',
        "ETH" => '\u{00D0}',
        "Ntilde" => '\u{00D1}',
        "Ograve" => '\u{00D2}',
        "Oacute" => '\u{00D3}',
        "Ocirc" => '\u{00D4}',
        "Otilde" => '\u{00D5}',
        "Ouml" => '\u{00D6}',
        "Oslash" => '\u{00D8}',
        "Ugrave" => '\u{00D9}',
        "Uacute" => '\u{00DA}',
        "Ucirc" => '\u{00DB}',
        "Uuml" => '\u{00DC}',
        "Yacute" => '\u{00DD}',
        "THORN" => '\u{00DE}',
        "szlig" => '\u{00DF}',
        "agrave" => '\u{00E0}',
        "aacute" => '\u{00E1}',
        "acirc" => '\u{00E2}',
        "atilde" => '\u{00E3}',
        "auml" => '\u{00E4}',
        "aring" => '\u{00E5}',
        "aelig" => '\u{00E6}',
        "ccedil" => '\u{00E7}',
        "egrave" => '\u{00E8}',
        "eacute" => '\u{00E9}',
        "ecirc" => '\u{00EA}',
        "euml" => '\u{00EB}',
        "igrave" => '\u{00EC}',
        "iacute" => '\u{00ED}',
        "icirc" => '\u{00EE}',
        "iuml" => '\u{00EF}',
        "eth" => '\u{00F0}',
        "ntilde" => '\u{00F1}',
        "ograve" => '\u{00F2}',
        "oacute" => '\u{00F3}',
        "ocirc" => '\u{00F4}',
        "otilde" => '\u{00F5}',
        "ouml" => '\u{00F6}',
        "oslash" => '\u{00F8}',
        "ugrave" => '\u{00F9}',
        "uacute" => '\u{00FA}',
        "ucirc" => '\u{00FB}',
        "uuml" => '\u{00FC}',
        "yacute" => '\u{00FD}',
        "thorn" => '\u{00FE}',
        "yuml" => '\u{00FF}',
        _ => return None,
    })
}

// ===================== tests =====================
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "manual performance benchmark"]
    fn benchmark_large_html_round_trip() {
        let mut source = String::with_capacity(800_000);
        for _ in 0..10_000 {
            source.push_str("The quick brown fox & jumps < over > 中文😀\n");
        }
        source.pop();
        let document = Document::from_plain_text(&source);

        let export_started = std::time::Instant::now();
        let exported = export_html(&document);
        let export_elapsed = export_started.elapsed();
        let import_started = std::time::Instant::now();
        let imported = import_html(&exported);
        let import_elapsed = import_started.elapsed();
        eprintln!(
            "HTML round-trip: {} bytes, export {:?}, import {:?}",
            exported.len(),
            export_elapsed,
            import_elapsed
        );
        assert_eq!(imported.to_plain_text(), document.to_plain_text());
    }
    use crate::doc::{Align, Caret, Paragraph, ParagraphKind, Selection};

    /// Helper: build a body paragraph with one run.
    fn body(text: &str) -> Paragraph {
        Paragraph::from_text(text)
    }

    /// Helper: build a one-paragraph document.
    fn one(text: &str) -> Document {
        Document::from_plain_text(text)
    }

    /// Concatenate all run texts across a document.
    fn all_text(d: &Document) -> String {
        d.paragraphs
            .iter()
            .map(|p| p.text())
            .collect::<Vec<_>>()
            .join("\n")
    }

    // ---- export basic structure ----

    #[test]
    fn export_empty_doc_is_valid_html() {
        let d = Document::new();
        let html = export_html(&d);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("</html>"));
        // An empty body paragraph exports as <p><br></p>.
        assert!(html.contains("<p><br></p>"));
    }

    #[test]
    fn export_single_paragraph_wraps_in_p_tag() {
        let d = one("Hello world");
        let html = export_html(&d);
        assert!(html.contains("<p>"));
        assert!(html.contains("Hello world"));
        assert!(html.contains("</p>"));
    }

    #[test]
    fn export_escapes_html_special_characters() {
        let d = one("a < b & c > d");
        let html = export_html(&d);
        assert!(html.contains("a &lt; b &amp; c &gt; d"));
        // Make sure raw unescaped chars are NOT present in the body.
        assert!(!html.contains("a < b"));
    }

    #[test]
    fn export_heading_uses_correct_tag() {
        let mut d = one("Title");
        d.set_paragraph_kind(Selection::caret_only(Caret::ZERO), ParagraphKind::Heading1);
        let html = export_html(&d);
        // Each run is wrapped in a span, so check the tag and text separately.
        assert!(html.contains("<h1>"));
        assert!(html.contains("Title"));
        assert!(html.contains("</h1>"));
    }

    #[test]
    fn export_divider_is_hr() {
        let mut d = Document::new();
        d.paragraphs[0].style.kind = ParagraphKind::Divider;
        let html = export_html(&d);
        assert!(html.contains("<hr>"));
    }

    #[test]
    fn export_center_alignment_emits_text_align_style() {
        let mut d = one("centered");
        d.set_paragraph_align(Selection::caret_only(Caret::ZERO), Align::Center);
        let html = export_html(&d);
        assert!(html.contains("text-align:center"));
    }

    // ---- export inline styles ----

    #[test]
    fn export_bold_run_emits_font_weight_bold() {
        let mut d = one("hello");
        d.apply_style(
            Selection {
                anchor: Caret { para: 0, offset: 0 },
                caret: Caret { para: 0, offset: 5 },
            },
            |s| s.bold = true,
        );
        let html = export_html(&d);
        assert!(html.contains("font-weight:bold"));
    }

    #[test]
    fn export_highlight_emits_background_color() {
        let mut d = one("note");
        let yellow = Color32::from_rgb(255, 255, 0);
        d.apply_style(
            Selection {
                anchor: Caret { para: 0, offset: 0 },
                caret: Caret { para: 0, offset: 4 },
            },
            |s| s.background = Some(yellow),
        );
        let html = export_html(&d);
        assert!(html.contains("background-color:#FFFF00"));
    }

    #[test]
    fn export_color_emits_lowercase_hex() {
        let mut d = one("red");
        d.apply_style(
            Selection {
                anchor: Caret { para: 0, offset: 0 },
                caret: Caret { para: 0, offset: 3 },
            },
            |s| s.color = Some(Color32::from_rgb(0xFF, 0x00, 0xAB)),
        );
        let html = export_html(&d);
        assert!(html.contains("color:#FF00AB"));
    }

    #[test]
    fn named_font_families_round_trip() {
        for (name, css) in [
            ("SimSun", "font-family:'SimSun','宋体',serif"),
            ("SimHei", "font-family:'SimHei','黑体',sans-serif"),
            ("YaHei", "font-family:'Microsoft YaHei','微软雅黑',sans-serif"),
        ] {
            let mut d = one("中英混排");
            d.apply_style(
                Selection {
                    anchor: Caret { para: 0, offset: 0 },
                    caret: Caret { para: 0, offset: 5 },
                },
                |s| s.family = FontFamily::Name(name.into()),
            );
            let html = export_html(&d);
            assert!(html.contains(css), "{name} export missing {css} in:\n{html}");
            let d2 = import_html(&html);
            assert_eq!(d2.paragraphs[0].runs[0].style.family, FontFamily::Name(name.into()));
        }
    }

    // ---- round trip: text content preservation ----

    #[test]
    fn round_trip_plain_text_preserved() {
        let original = "first line\nsecond line\n\nfourth after blank";
        let d = Document::from_plain_text(original);
        let html = export_html(&d);
        let d2 = import_html(&html);
        assert_eq!(all_text(&d), all_text(&d2));
    }

    #[test]
    fn round_trip_paragraph_count_preserved() {
        let d = Document::from_plain_text("a\nb\nc\nd\ne");
        let html = export_html(&d);
        let d2 = import_html(&html);
        assert_eq!(d.paragraph_count(), d2.paragraph_count());
    }

    #[test]
    fn round_trip_preserves_blank_paragraphs_between_content() {
        let original = Document::from_plain_text("above\n\nbelow");
        let imported = import_html(&export_html(&original));
        assert_eq!(imported.paragraph_count(), 3);
        assert_eq!(imported.to_plain_text(), "above\n\nbelow");
    }

    #[test]
    fn round_trip_unicode_text_preserved() {
        let original = "日本語テスト\nemoji test 😀🎉\ncafé résumé";
        let d = Document::from_plain_text(original);
        let html = export_html(&d);
        let d2 = import_html(&html);
        assert_eq!(all_text(&d), all_text(&d2));
    }

    #[test]
    fn round_trip_special_chars_preserved() {
        let original = "5 < 10 & 3 > 1, \"quoted\" 'apostrophe'";
        let d = Document::from_plain_text(original);
        let html = export_html(&d);
        let d2 = import_html(&html);
        assert_eq!(all_text(&d), all_text(&d2));
    }

    // ---- round trip: structure preservation ----

    #[test]
    fn round_trip_heading_kind_preserved() {
        let mut d = Document::from_plain_text("My Heading");
        d.set_paragraph_kind(Selection::caret_only(Caret::ZERO), ParagraphKind::Heading2);
        let html = export_html(&d);
        let d2 = import_html(&html);
        assert_eq!(d2.paragraph(0).unwrap().style.kind, ParagraphKind::Heading2);
    }

    #[test]
    fn round_trip_alignment_preserved() {
        let mut d = Document::from_plain_text("right text");
        d.set_paragraph_align(Selection::caret_only(Caret::ZERO), Align::Right);
        let html = export_html(&d);
        let d2 = import_html(&html);
        assert_eq!(d2.paragraph(0).unwrap().style.align, Align::Right);
    }

    #[test]
    fn round_trip_paragraph_indent_is_structural() {
        let mut d = Document::from_plain_text("indented");
        d.paragraphs[0].style.indent = 3;
        let exported = export_html(&d);
        assert!(exported.contains("margin-left:78px"));
        assert!(exported.contains("data-np5-indent=\"3\""));

        let imported = import_html(&exported);
        assert_eq!(imported.paragraph(0).unwrap().style.indent, 3);
    }

    #[test]
    fn round_trip_line_mark_is_preserved_as_editor_metadata() {
        let mut doc = Document::from_plain_text("marked line\nplain line");
        doc.paragraphs[0].style.marked = true;

        let exported = export_html(&doc);
        assert!(exported.contains("data-np5-mark=\"true\""));

        let imported = import_html(&exported);
        assert!(imported.paragraphs[0].style.marked);
        assert!(!imported.paragraphs[1].style.marked);
    }

    #[test]
    fn round_trip_divider_preserved() {
        let mut d = Document::from_plain_text("above");
        d.paragraphs[0].style.kind = ParagraphKind::Divider;
        let html = export_html(&d);
        let d2 = import_html(&html);
        assert_eq!(d2.paragraph_count(), 1);
        assert_eq!(d2.paragraph(0).unwrap().style.kind, ParagraphKind::Divider);
    }

    #[test]
    fn export_lists_use_valid_containers_without_literal_markers() {
        let mut d = Document::from_plain_text("one\ntwo");
        d.paragraphs[0].style.kind = ParagraphKind::Bullet { level: 0 };
        d.paragraphs[1].style.kind = ParagraphKind::Bullet { level: 1 };
        let exported = export_html(&d);
        assert!(exported.contains("<ul class=\"np5-list\">"));
        assert!(exported.contains("<li class=\"np5-ul-0\">"));
        assert!(exported.contains("<li class=\"np5-ul-1\">"));
        assert!(!exported.contains("<span class=\"marker\">"));
        assert_eq!(
            exported.matches("<ul").count(),
            exported.matches("</ul>").count()
        );
    }

    #[test]
    fn round_trip_list_kind_and_level_are_preserved() {
        let mut d = Document::from_plain_text("first\nnested\nsecond");
        d.paragraphs[0].style.kind = ParagraphKind::Numbered { level: 0 };
        d.paragraphs[1].style.kind = ParagraphKind::Numbered { level: 2 };
        d.paragraphs[2].style.kind = ParagraphKind::Numbered { level: 0 };
        let exported = export_html(&d);
        assert!(exported.contains("value=\"1\""));
        assert!(exported.contains("value=\"2\""));
        let imported = import_html(&exported);
        assert_eq!(imported.paragraph_count(), 3);
        assert_eq!(
            imported.paragraphs[0].style.kind,
            ParagraphKind::Numbered { level: 0 }
        );
        assert_eq!(
            imported.paragraphs[1].style.kind,
            ParagraphKind::Numbered { level: 2 }
        );
        assert_eq!(
            imported.paragraphs[2].style.kind,
            ParagraphKind::Numbered { level: 0 }
        );
    }

    // ---- round trip: inline styles ----

    #[test]
    fn round_trip_bold_preserved() {
        let mut d = one("bold text");
        d.apply_style(
            Selection {
                anchor: Caret::ZERO,
                caret: Caret { para: 0, offset: 9 },
            },
            |s| s.bold = true,
        );
        let html = export_html(&d);
        let d2 = import_html(&html);
        let runs = &d2.paragraph(0).unwrap().runs;
        assert!(
            runs.iter().any(|r| r.style.bold),
            "some run should be bold after round-trip"
        );
    }

    #[test]
    fn round_trip_italic_preserved() {
        let mut d = one("italic text");
        d.apply_style(
            Selection {
                anchor: Caret::ZERO,
                caret: Caret {
                    para: 0,
                    offset: 11,
                },
            },
            |s| s.italic = true,
        );
        let html = export_html(&d);
        let d2 = import_html(&html);
        let runs = &d2.paragraph(0).unwrap().runs;
        assert!(runs.iter().any(|r| r.style.italic));
    }

    #[test]
    fn round_trip_strikethrough_preserved() {
        let mut d = one("struck");
        d.apply_style(
            Selection {
                anchor: Caret::ZERO,
                caret: Caret { para: 0, offset: 6 },
            },
            |s| s.strikethrough = true,
        );
        let html = export_html(&d);
        let d2 = import_html(&html);
        let runs = &d2.paragraph(0).unwrap().runs;
        assert!(runs.iter().any(|r| r.style.strikethrough));
    }

    #[test]
    fn round_trip_text_color_preserved() {
        let mut d = one("colored");
        let blue = Color32::from_rgb(0x12, 0x34, 0x56);
        d.apply_style(
            Selection {
                anchor: Caret::ZERO,
                caret: Caret { para: 0, offset: 7 },
            },
            |s| s.color = Some(blue),
        );
        let html = export_html(&d);
        let d2 = import_html(&html);
        let runs = &d2.paragraph(0).unwrap().runs;
        assert!(
            runs.iter().any(|r| r.style.color == Some(blue)),
            "color should survive round-trip"
        );
    }

    #[test]
    fn round_trip_highlight_preserved() {
        let mut d = one("marked");
        let hl = Color32::from_rgb(0xFF, 0xEB, 0x3B);
        d.apply_style(
            Selection {
                anchor: Caret::ZERO,
                caret: Caret { para: 0, offset: 6 },
            },
            |s| s.background = Some(hl),
        );
        let html = export_html(&d);
        let d2 = import_html(&html);
        let runs = &d2.paragraph(0).unwrap().runs;
        assert!(
            runs.iter().any(|r| r.style.background == Some(hl)),
            "highlight should survive round-trip"
        );
    }

    // ---- import robustness ----

    #[test]
    fn import_handles_malformed_html_without_panic() {
        // Unclosed tags, stray text, weird nesting.
        let inputs = [
            "<p>hello",
            "just text no tags",
            "<div><span>nest</div></span>",
            "<p>a<b>b</p>c",
            "",
            "<<<>>>",
            "<p></p><p></p>",
        ];
        for inp in inputs {
            let d = import_html(inp);
            // Should always yield at least one paragraph.
            assert!(d.paragraph_count() >= 1);
        }
    }

    #[test]
    fn import_empty_string_yields_empty_document() {
        let d = import_html("");
        assert!(d.paragraph_count() >= 1);
    }

    #[test]
    fn import_html_entities_decoded() {
        let d = import_html("<p>caf&eacute; &amp; tea &lt;water&gt;</p>");
        let text = d.paragraph(0).unwrap().text();
        assert!(text.contains("café"));
        assert!(text.contains("&"));
        assert!(text.contains("<water>"));
    }

    // ---- self-contained output ----

    #[test]
    fn export_output_is_self_contained_html_document() {
        let d = one("test");
        let html = export_html(&d);
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("<html"));
        assert!(html.contains("<head>"));
        assert!(html.contains("<meta charset=\"utf-8\">"));
        assert!(html.contains("<style>"));
        assert!(html.contains("<body>"));
        assert!(html.contains("</html>"));
    }

    #[test]
    fn export_title_derived_from_first_non_empty_paragraph() {
        let d = Document::from_plain_text("\n\nReal Title Here\nbody");
        let html = export_html(&d);
        assert!(html.contains("<title>Real Title Here</title>"));
    }

    #[test]
    fn export_title_falls_back_to_untitled_for_empty_doc() {
        let d = Document::new();
        let html = export_html(&d);
        assert!(html.contains("<title>Untitled</title>"));
    }

    #[test]
    fn color_hex_is_uppercase_zero_padded() {
        assert_eq!(color_hex(Color32::from_rgb(0, 0, 0)), "#000000");
        assert_eq!(color_hex(Color32::from_rgb(255, 255, 255)), "#FFFFFF");
        assert_eq!(color_hex(Color32::from_rgb(0x0A, 0xBC, 0x1F)), "#0ABC1F");
    }

    #[test]
    fn html_escape_covers_all_required_chars() {
        assert_eq!(html_escape("a&b"), "a&amp;b");
        assert_eq!(html_escape("a<b"), "a&lt;b");
        assert_eq!(html_escape("a>b"), "a&gt;b");
        assert_eq!(html_escape("a\"b"), "a&quot;b");
        // Plain text passes through unchanged.
        assert_eq!(html_escape("plain"), "plain");
    }

    #[test]
    fn decode_entities_handles_named_and_numeric() {
        assert_eq!(entity_to_char("amp"), Some('&'));
        assert_eq!(entity_to_char("lt"), Some('<'));
        assert_eq!(entity_to_char("#65"), Some('A'));
        assert_eq!(entity_to_char("#x41"), Some('A'));
        assert_eq!(entity_to_char("unknown"), None);
    }
}
