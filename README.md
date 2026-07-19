# notepad_html

A small, fast, **GPU-accelerated WYSIWYG notes editor** that saves in **HTML**.

notepad_html is built to keep the no-frills ease of a plain notepad while letting
you write **beautiful, richly formatted notes** — bold, italic, colors,
highlights, headings, lists, quotes, dividers — and have them open identically
in any web browser. Notes are stored as a single self-contained `.html` file,
so what you see in the editor is exactly what you get everywhere else.

It also works as a **multi-note workspace**: point it at any folder and the
left sidebar lists every note inside, with **automatic saving** and automatic
filenames derived from each note's title.

```
 ┌─ notepad_html ──────────────────────────────────────────────────────────┐
 │ ☰ │ ↶ ↷ │ B I U S̶ │ A  H │ 15 │ P  •  1.  — │                  ⋯ │
 ├──────────────┬───────────────────────────────────────────────────────────┤
 │ My Notes     │                                                           │
 │ 📂  ＋  ⟳    │                                                           │
 │ ───────────  │                                                           │
 │ Shopping•    │                                                           │
 │ Ideas        │   Write here…  (所见即所得)                                 │
 │ 2026-07-16   │                                                           │
 │ …            │                                                           │
 ├──────────────┴───────────────────────────────────────────────────────────┤
 │  ● Saved   •   HTML   •   142 chars   •   shopping-list.html             │
 └──────────────────────────────────────────────────────────────────────────┘
```

## Why

Plain-text notepads are fast but visually flat. Full word processors are heavy
and store notes in proprietary formats. notepad_html sits in between: a tiny native
binary (≈8 MB, no runtime, no installer) that renders rich text on the GPU and
persists it as clean, portable HTML.

## Features

**Workspace & multiple notes**
- Open any **folder** as a notes workspace — the sidebar lists every `.html`,
  `.txt`, `.md`, and `.log` file inside it (newest first).
- **Create, switch, rename, and delete** notes from the sidebar.
- **Automatic saving**: notes save to disk 2 seconds after you stop typing.
- **Automatic filenames**: a new note is named after its first line (the
  title); empty notes get a timestamp like `2026-07-16 1430.html`.
- Switching notes auto-saves the current one first — nothing is lost.
- **Drag a folder** onto the window to open it as a workspace.

**Inline formatting**
- **Bold**, *italic*, <u>underline</u>, ~~strikethrough~~
- Text **color** and background **highlight**, with one-click clear
- Compact font **size** picker

**Paragraph / block structure**
- Headings H1, H2, H3 and body paragraphs
- Bulleted (`•`) and numbered (`1.`) lists, with **indent / outdent** for nesting
- **Block quote** and horizontal **divider**

**Editing**
- Full **undo / redo** (snapshot-based, 500 levels)
- Mouse selection (click, double/triple-click for word/paragraph), drag-select
- Keyboard caret movement (arrows, Home/End, Ctrl+arrows) and selection
- Blinking caret, auto-scroll to keep the caret visible
- **IME** support for Chinese/Japanese/Korean input (candidate window at caret)
- Robust **Unicode** handling (CJK, emoji, combining text)

**Files**
- Saves as a **single self-contained `.html`** file — inline styles, embedded
  CSS, no external dependencies. Opens identically in any browser.
- Imports existing HTML (tolerant of malformed markup), including files written
  by other editors
- Also reads/writes plain `.txt` (with automatic encoding detection via
  `chardetng` + `encoding_rs`)
- Native open/save dialogs via `rfd`

## Keyboard shortcuts

| Action | Shortcut |
|---|---|
| Save | `Ctrl+S` |
| Save As… | `Ctrl+Shift+S` |
| Open… | `Ctrl+O` |
| New note | `Ctrl+N` |
| Toggle sidebar | `Ctrl+Shift+B` |
| Undo / Redo | `Ctrl+Z` / `Ctrl+Y` |
| Bold / Italic / Underline | `Ctrl+B` / `Ctrl+I` / `Ctrl+U` |
| Select all | `Ctrl+A` |
| Indent / outdent selected lines | `Tab` / `Shift+Tab` |
| Move line up / down | `Alt+Up` / `Alt+Down` |
| Duplicate line up / down | `Alt+Shift+Up` / `Alt+Shift+Down` |
| Delete current line | `Ctrl+D` |

Formatting buttons in the toolbar apply to the current selection (or the word
at the caret).

## Building

notepad_html is pure Rust. You need Rust 1.80 or newer.

```sh
# Debug build + run
cargo run

# Optimized release build (the intended way to use it)
cargo build --release
# → target/release/notepad_html.exe   (≈8 MB)
```

The release profile uses `opt-level = 3`, fat LTO, single codegen unit, symbol
stripping, and `panic = abort` for a small, fast binary.

### Opening a file from the command line

```sh
notepad_html path/to/notes.html
```

## How it works

**Architecture.** Six modules:

| Module | Responsibility |
|---|---|
| `doc.rs` | The rich-text document model: `Document` → `Paragraph` → `TextRun`, with caret/selection coordinates, mutation, and undo/redo. |
| `html.rs` | HTML **import** (tolerant tokenizer + recursive parser) and **export** (clean, indented, self-contained HTML). |
| `editor/` | The WYSIWYG widget: `paint.rs` builds a per-paragraph `LayoutJob`, shapes galleys, and handles pointer/keyboard; `view.rs` holds selection/caret/scroll state and the theme. |
| `workspace.rs` | The folder-of-notes sidebar: scans a directory for notes, create/delete/rename, automatic filename derivation, and collision-safe paths. |
| `app.rs` | The `eframe::App`: top toolbar, left sidebar, bottom status bar, file I/O, autosave, global shortcuts. |
| `encoding.rs` | BOM sniffing + character-set detection for `.txt` round-tripping. |

**Rendering.** Each frame, every paragraph is turned into an egui `LayoutJob`
whose sections carry per-run `TextFormat` (font family, size, color,
background, italics, underline/strikethrough stroke). egui shapes and lays out
the text on the GPU, so the editor stays smooth even for long documents. The
embedded **Segoe UI** (regular/bold/italic/bold-italic) and **Consolas** fonts
are registered as named font families, so weight and style are real — not
synthesized.

**Autosave.** The document tracks a monotonic `generation` counter that bumps
on every edit. Each frame, if the generation has advanced past the last saved
value, a 2-second idle timer is armed; when it fires the note is written to
disk (and, on its first save, renamed from `untitled.html` to a filename
derived from its title). Switching notes or closing a note saves first, so no
edits are lost between notes.

**HTML round-trip.** A core guarantee: a document saved and re-opened keeps its
text, paragraph structure, block kinds, alignment, and inline styles. This is
locked down by 88 unit tests (`cargo test`).

## Testing

```sh
cargo test
```

88 tests cover the document model (insert/delete/backspace/merge, style
application, run normalization, undo/redo, unicode), the HTML layer (export
structure, entity decoding, malformed-input robustness, full
text/style/structure round-trips), the editor input pipeline and formatting
behavior, and the workspace (folder scanning, note create/delete/rename,
filename sanitization).

## License

MIT.
