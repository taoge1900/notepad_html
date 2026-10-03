//! The notepad_html application: eframe::App with toolbar, top bar, status bar,
//! file open/save (HTML + plain text), and a formatting palette.

use crate::doc::ParagraphKind;
use crate::editor::{font_choices, Editor, EditorTheme};
use crate::encoding;
use crate::html;
use crate::workspace::{NoteEntry, Workspace};
use egui::{
    Color32, EventFilter, FontFamily, FontId, Key, Layout, Modifiers, PointerButton, RichText,
    TextStyle, Ui, ViewportCommand,
};
use rfd::FileDialog;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Fixed-height, single-line rows keep sidebar virtualization and text
/// alignment deterministic even for very long filenames.
const SIDEBAR_NOTE_ROW_HEIGHT: f32 = 26.0;
const FORMAT_BUTTON_SIZE: [f32; 2] = [28.0, 24.0];
const COLOR_ARROW_BUTTON_SIZE: [f32; 2] = [20.0, 24.0];
const AUTOSAVE_DELAY: Duration = Duration::from_secs(2);
const APP_STORAGE_NAME: &str = "notepad_html";
const DEFAULT_NOTES_FOLDER_NAME: &str = "notepad_html";
// Read-only migration identifiers for builds released under the former name.
// New files and settings are never written to either legacy location.
const LEGACY_APP_STORAGE_NAME: &str = "notepad5";
const LEGACY_DEFAULT_NOTES_FOLDER_NAME: &str = "Notepad5";
const CONFIG_PATH_FILES: [&str; 4] = [
    "last_workspace_folder.txt",
    "last_dialog_folder.txt",
    "last_note.txt",
    "last_folder.txt",
];

/// File kind currently loaded.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Html,
    Text,
    Untitled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineEnding {
    Lf,
    CrLf,
    Cr,
}

/// Which native dialog a worker thread is running for the main window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    OpenFile,
    SaveAs,
    WorkspaceFolder,
}

/// How a [`FileDialog`] is completed once shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogMode {
    PickFile,
    PickFolder,
    SaveFile,
}

/// A native dialog currently shown by a worker thread. rfd's blocking dialogs
/// run their own native modal message pump; keeping that pump off the UI
/// thread matters because a modal loop inside `update()` lets window messages
/// re-enter eframe/winit event handling, which re-locks internal
/// `std::sync::Mutex`es the same thread already holds — a self-deadlock that
/// froze the window ("Not Responding", impossible to activate or close).
struct PendingDialog {
    kind: DialogKind,
    rx: std::sync::mpsc::Receiver<(DialogKind, Option<PathBuf>)>,
}

pub struct NotepadHtmlApp {
    pub editor: Editor,
    theme: EditorTheme,
    path: Option<PathBuf>,
    kind: FileKind,
    /// Original text encoding, retained so editing a legacy text file does not
    /// silently convert it to UTF-8 or discard its BOM on save.
    text_encoding: String,
    text_has_bom: bool,
    text_line_ending: LineEnding,
    /// Color swatch source for the font-color picker.
    font_color: Color32,
    highlight: Color32,
    /// Last explicitly chosen size. The compact toolbar shows one size control
    /// instead of four visually repetitive buttons.
    font_size: f32,
    /// Last explicitly chosen editor font; drives the toolbar font menu's
    /// checkmark and label. Kept in sync with the editor's carry style.
    font_family: FontFamily,
    show_about: bool,
    /// Toolbar flash message (status).
    flash: Option<String>,
    /// The folder-of-notes workspace shown in the left sidebar.
    workspace: Workspace,
    /// Whether the sidebar is visible.
    show_sidebar: bool,
    /// Last time the document content changed (for 2s-idle autosave).
    last_edit_time: Option<Instant>,
    /// Document generation at the last disk write (to skip no-op saves).
    last_saved_generation: u64,
    /// Document generation observed last frame (to detect edits between frames).
    last_tracked_generation: u64,
    /// Stable path avoids deleting the wrong row when autosave re-sorts notes.
    confirm_delete: Option<PathBuf>,
    last_window_title: String,
    cached_char_generation: u64,
    cached_total_chars: usize,
    /// A stable path, rather than a row index, keeps keyboard focus attached to
    /// the same note when autosave re-sorts the workspace by modified time.
    sidebar_focus_request: Option<PathBuf>,
    /// Screen-space anchor captured when a mouse text selection is completed.
    /// Keeping it fixed makes the floating formatting controls easy to click;
    /// following the live pointer would make the toolbar run away from it.
    selection_toolbar_anchor: Option<egui::Pos2>,
    /// Native dialog in flight on a worker thread, polled each frame.
    pending_dialog: Option<PendingDialog>,
}

impl NotepadHtmlApp {
    pub fn new(initial: Option<PathBuf>) -> Self {
        let mut app = Self::blank();
        // Always start with a usable notes workspace. Prefer the last valid
        // Windows folder; on first launch (or after an obsolete WSL folder was
        // remembered), create and open Documents/notepad_html automatically.
        // Opening an explicit file still keeps that startup workspace in the
        // sidebar without replacing the requested document.
        app.initialize_startup_workspace(initial.is_none());
        if let Some(p) = initial {
            if let Err(e) = app.open_path(p) {
                app.flash = Some(format!("Open failed: {}", e));
            }
        }
        app
    }

    fn initialize_startup_workspace(&mut self, load_active_note: bool) {
        let folder = match load_last_workspace_folder() {
            Some(folder) => Ok(folder),
            None => default_notes_folder(),
        };
        let folder = match folder {
            Ok(folder) => folder,
            Err(error) => {
                self.flash = Some(format!(
                    "Could not create the default notes folder: {error}"
                ));
                return;
            }
        };

        let opened = self.open_startup_folder(folder.clone(), load_active_note);

        if !opened {
            self.flash = Some(format!(
                "Could not open the default notes folder {}",
                folder.display()
            ));
        }
    }

    fn open_startup_folder(&mut self, folder: PathBuf, load_active_note: bool) -> bool {
        if load_active_note {
            // `false` also means a successfully opened but empty workspace, so
            // inspect the root after the call rather than treating it as an
            // error. Existing workspaces resume their last active note.
            self.open_workspace_folder(folder.clone(), true);
            self.workspace.root.as_ref() == Some(&folder)
        } else {
            let opened = self.workspace.open_folder(folder.clone());
            if opened {
                save_last_workspace_folder(&folder);
                save_last_dialog_folder(&folder);
            }
            opened
        }
    }

    /// Construct an isolated empty application state. Keeping restoration out
    /// of this initializer also lets filesystem tests avoid reading or
    /// modifying the user's persisted workspace.
    fn blank() -> Self {
        Self {
            editor: Editor::new(),
            theme: EditorTheme::dark(),
            path: None,
            kind: FileKind::Untitled,
            text_encoding: "UTF-8".to_string(),
            text_has_bom: false,
            text_line_ending: LineEnding::Lf,
            font_color: Color32::from_rgb(0xE0, 0x39, 0x2B),
            highlight: Color32::from_rgb(0xFF, 0xF0, 0x59),
            font_size: 15.0,
            font_family: FontFamily::Monospace,
            show_about: false,
            flash: None,
            workspace: Workspace::default(),
            show_sidebar: true,
            last_edit_time: None,
            last_saved_generation: 0,
            last_tracked_generation: 0,
            confirm_delete: None,
            last_window_title: String::new(),
            cached_char_generation: u64::MAX,
            cached_total_chars: 0,
            sidebar_focus_request: None,
            selection_toolbar_anchor: None,
            pending_dialog: None,
        }
    }

    /// Open `folder` as the notes workspace, optionally persisting it as the
    /// last folder. Loads the most recently modified note if any. Returns true
    /// if the folder opened with at least one note.
    fn open_workspace_folder(&mut self, folder: PathBuf, persist: bool) -> bool {
        if !self.workspace.open_folder(folder.clone()) {
            return false;
        }
        if persist {
            save_last_workspace_folder(&folder);
            save_last_dialog_folder(&folder);
        }
        self.show_sidebar = true;
        if !self.workspace.notes.is_empty() {
            let idx = load_last_note()
                .and_then(|path| self.workspace.find_by_path_index(&path))
                .unwrap_or(0);
            self.load_note(idx);
            true
        } else {
            self.editor.set_document(crate::doc::Document::new());
            self.path = None;
            self.kind = FileKind::Untitled;
            self.text_encoding = "UTF-8".to_string();
            self.text_has_bom = false;
            self.text_line_ending = LineEnding::Lf;
            self.last_saved_generation = self.editor.doc.generation();
            false
        }
    }

    fn title(&self) -> String {
        let name = self
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Untitled".to_string());
        let dot = if self.editor.doc.dirty() { " •" } else { "" };
        format!("notepad_html — {}{}", name, dot)
    }

    fn new_doc(&mut self) {
        if !self.save_before_replacing_document() {
            return;
        }
        // If a workspace is open, create a real file in it and load it; this is
        // the "new note" path. Otherwise fall back to a standalone untitled doc.
        if self.workspace.is_open() {
            if let Some(idx) = self.workspace.create_note() {
                self.load_note(idx);
                self.flash = Some("New note".to_string());
                return;
            }
            // Do not silently fall through to a detached blank document. A
            // failed workspace create would otherwise make it look as though
            // the note existed even though nothing was written to disk.
            self.flash = Some("Could not create note in this folder".to_string());
            return;
        }
        self.editor.set_document(crate::doc::Document::new());
        self.path = None;
        self.kind = FileKind::Untitled;
        self.text_encoding = "UTF-8".to_string();
        self.text_has_bom = false;
        self.text_line_ending = LineEnding::Lf;
        self.last_saved_generation = self.editor.doc.generation();
        self.flash = Some("New document".to_string());
    }

    fn open_path(&mut self, path: PathBuf) -> std::io::Result<()> {
        let bytes = std::fs::read(&path)?;
        let decoded = encoding::decode(&bytes);
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let is_html = ext == "html" || ext == "htm";
        let parse_as_html = is_html || (!is_text_path(&path) && looks_like_html(&decoded.text));
        let (doc, kind, text_encoding, text_has_bom, text_line_ending) = if parse_as_html {
            (
                html::import_html(&decoded.text),
                FileKind::Html,
                "UTF-8".to_string(),
                false,
                LineEnding::Lf,
            )
        } else {
            let line_ending = detect_line_ending(&decoded.text);
            let normalized = normalize_line_endings(&decoded.text);
            (
                crate::doc::Document::from_plain_text(&normalized),
                FileKind::Text,
                decoded.label,
                decoded.has_bom,
                line_ending,
            )
        };
        self.editor.set_document(doc);
        if let Some(parent) = path.parent() {
            save_last_dialog_folder(parent);
        }
        self.path = Some(path);
        self.kind = kind;
        self.text_encoding = text_encoding;
        self.text_has_bom = text_has_bom;
        self.text_line_ending = text_line_ending;
        self.last_saved_generation = self.editor.doc.generation();
        if self.workspace.root.as_deref() == self.path.as_deref().and_then(Path::parent) {
            if let Some(path) = &self.path {
                save_last_note(path);
            }
        }
        self.flash = Some("File opened".to_string());
        Ok(())
    }

    /// Load a note from the workspace into the editor by index.
    fn load_note(&mut self, idx: usize) {
        let Some(entry) = self.workspace.notes.get(idx).cloned() else {
            return;
        };
        let bytes = match std::fs::read(&entry.path) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.flash = Some(format!("Open failed: {}", e));
                return;
            }
        };
        let decoded = encoding::decode(&bytes);
        let is_html = entry.kind == crate::workspace::NoteKind::Html;
        let (doc, kind, text_encoding, text_has_bom, text_line_ending) = if is_html {
            (
                html::import_html(&decoded.text),
                FileKind::Html,
                "UTF-8".to_string(),
                false,
                LineEnding::Lf,
            )
        } else {
            let line_ending = detect_line_ending(&decoded.text);
            let normalized = normalize_line_endings(&decoded.text);
            (
                crate::doc::Document::from_plain_text(&normalized),
                FileKind::Text,
                decoded.label,
                decoded.has_bom,
                line_ending,
            )
        };
        self.editor.set_document(doc);
        save_last_note(&entry.path);
        self.path = Some(entry.path);
        self.kind = kind;
        self.text_encoding = text_encoding;
        self.text_has_bom = text_has_bom;
        self.text_line_ending = text_line_ending;
        self.last_saved_generation = self.editor.doc.generation();
        self.flash = Some(format!("Opened {}", entry.name));
    }

    /// Save the current note to disk, deriving a filename from the title if the
    /// note is still named `untitled*.html`. Silent variant (no flash). Returns
    /// true if saved successfully.
    fn save_current_silent(&mut self) -> bool {
        let Some(path) = self.path.clone() else {
            return false;
        };
        if !self.editor.doc.dirty() {
            return true;
        }
        // First-time naming: a freshly created note is named
        // "<YYYY-MM-DD_HHMMSS> Untitled.html". Once the user types a real
        // title, rename it to "<same date prefix> <title>.html" (keeping the
        // original creation timestamp rather than the current clock, so the
        // sort order and creation time stay stable). Matches notepad4's
        // QuickNotes behaviour of deriving the filename from the first line.
        if self.workspace.is_open() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                // Detect the "Untitled" placeholder: the stem ends with
                // " Untitled" (date prefix + Untitled).
                let stem = name
                    .strip_suffix(".html")
                    .or_else(|| name.strip_suffix(".htm"));
                if matches!(stem, Some(s) if s.ends_with(" Untitled")) {
                    let title = html::doc_title(&self.editor.doc);
                    let trimmed = title.trim();
                    let has_title = !trimmed.is_empty() && trimmed != "Untitled";
                    if has_title {
                        if let Some(date_prefix) = stem.and_then(|s| s.strip_suffix(" Untitled")) {
                            let summary: String = crate::workspace::sanitize_filename(trimmed)
                                .chars()
                                .take(40)
                                .collect();
                            if !summary.is_empty() {
                                let new_name = format!("{} {}.html", date_prefix, summary);
                                let new_path = path
                                    .parent()
                                    .map(|p| p.join(&new_name))
                                    .unwrap_or(path.clone());
                                if new_path != path
                                    && !new_path.exists()
                                    && std::fs::rename(&path, &new_path).is_ok()
                                {
                                    // Re-scan after the filesystem rename.
                                    // Calling `Workspace::rename` here
                                    // would try to rename the now-missing
                                    // old path a second time and leave a
                                    // stale sidebar entry.
                                    self.path = Some(new_path.clone());
                                    save_last_note(&new_path);
                                    self.workspace.refresh_and_locate(&new_path);
                                }
                            }
                        }
                    }
                }
            }
        }
        self.write_to_silent(self.path.clone().unwrap_or(path))
    }

    /// Save without a file dialog. Untitled documents receive a unique HTML
    /// filename derived from the local timestamp and their first non-empty
    /// line, then become ordinary workspace notes for subsequent autosaves.
    fn save_current_auto(&mut self) -> bool {
        if self.path.is_some() {
            return self.save_current_silent();
        }

        let root = match self.ensure_auto_save_folder() {
            Ok(root) => root,
            Err(error) => {
                self.flash = Some(format!("Auto-save failed: {}", error));
                return false;
            }
        };
        let stem = crate::workspace::note_filename_dated(&self.editor.doc);
        let path = crate::workspace::unique_path(&root, &stem, "html");
        if !self.write_to_silent(path.clone()) {
            return false;
        }

        self.path = Some(path.clone());
        self.kind = FileKind::Html;
        save_last_workspace_folder(&root);
        save_last_dialog_folder(&root);
        save_last_note(&path);
        self.flash = path
            .file_name()
            .map(|name| format!("Auto-saved {}", name.to_string_lossy()));
        true
    }

    /// Resolve the destination for an automatically named note. A selected
    /// workspace is authoritative; otherwise create a visible per-user
    /// `Documents/notepad_html` workspace and remember it for future launches.
    fn ensure_auto_save_folder(&mut self) -> std::io::Result<PathBuf> {
        if let Some(root) = self.workspace.root.clone() {
            if !is_wsl_path(&root) {
                std::fs::create_dir_all(&root)?;
                return Ok(root);
            }
        }

        let root = default_notes_folder()?;
        if !self.workspace.open_folder(root.clone()) {
            return Err(std::io::Error::other(format!(
                "could not open notes folder {}",
                root.display()
            )));
        }
        self.show_sidebar = true;
        save_last_workspace_folder(&root);
        Ok(root)
    }

    /// Write the current document to `path` without touching flash. Returns
    /// true on success and records the generation we saved at.
    fn write_to_silent(&mut self, path: PathBuf) -> bool {
        let result = self.write_file_contents(&path);
        match result {
            Ok(()) => {
                self.editor.doc.set_clean();
                self.last_saved_generation = self.editor.doc.generation();
                self.update_workspace_after_save(&path);
                true
            }
            Err(error) => {
                self.flash = Some(format!("Save failed: {}", error));
                false
            }
        }
    }

    fn write_file_contents(&mut self, path: &Path) -> std::io::Result<()> {
        let text_file = is_text_path(path);
        let bytes = if text_file {
            let text = self.editor.plain_text();
            let text = encode_line_endings(&text, self.text_line_ending);
            let (label, bom) = if self.kind == FileKind::Text {
                (self.text_encoding.as_str(), self.text_has_bom)
            } else {
                ("UTF-8", false)
            };
            encoding::encode(&text, label, bom)
        } else {
            html::export_html(&self.editor.doc).into_bytes()
        };
        std::fs::write(path, bytes)?;
        self.kind = if text_file {
            FileKind::Text
        } else {
            FileKind::Html
        };
        if text_file && self.text_encoding.is_empty() {
            self.text_encoding = "UTF-8".to_string();
            self.text_has_bom = false;
            self.text_line_ending = LineEnding::Lf;
        }
        Ok(())
    }

    fn update_workspace_after_save(&mut self, path: &Path) {
        let belongs_to_workspace = self.workspace.root.as_deref() == path.parent();
        if !belongs_to_workspace {
            return;
        }
        if !self.workspace.refresh_entry(path) {
            self.workspace.refresh();
        }
        save_last_note(path);
    }

    fn dialog_start_folder(&self) -> Option<PathBuf> {
        self.path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| self.workspace.root.clone())
            .or_else(load_last_dialog_folder)
            .or_else(load_last_workspace_folder)
    }

    /// Show `dialog` on a worker thread and record the result channel. The
    /// result is applied by [`Self::poll_dialog_result`] on a later frame.
    fn spawn_dialog(&mut self, kind: DialogKind, dialog: FileDialog, mode: DialogMode) {
        if self.pending_dialog.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = match mode {
                DialogMode::PickFile => dialog.pick_file(),
                DialogMode::PickFolder => dialog.pick_folder(),
                DialogMode::SaveFile => dialog.save_file(),
            };
            let _ = tx.send((kind, result));
        });
        self.pending_dialog = Some(PendingDialog { kind, rx });
    }

    /// Apply a finished native dialog's result. Runs each frame so the modal
    /// dialog never executes inside the UI thread's event processing.
    fn poll_dialog_result(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.pending_dialog else {
            return;
        };
        // Keep waking the UI thread so the result is picked up promptly even
        // when the window is otherwise idle.
        ctx.request_repaint_after(Duration::from_millis(150));
        let (kind, result) = match pending.rx.try_recv() {
            Ok(pair) => pair,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => (pending.kind, None),
        };
        self.pending_dialog = None;
        match kind {
            DialogKind::OpenFile => {
                if let Some(p) = result {
                    if !self.save_before_replacing_document() {
                        return;
                    }
                    if let Err(e) = self.open_path(p) {
                        self.flash = Some(format!("Open failed: {}", e));
                    }
                }
            }
            DialogKind::SaveAs => {
                if let Some(p) = result {
                    self.write_to(p);
                }
            }
            DialogKind::WorkspaceFolder => {
                if let Some(folder) = result {
                    if !self.save_before_replacing_document() {
                        return;
                    }
                    let has_notes = self.open_workspace_folder(folder, true);
                    self.flash = Some(if has_notes {
                        "Folder opened".to_string()
                    } else {
                        "Folder is empty".to_string()
                    });
                }
            }
        }
    }

    fn choose_workspace_folder(&mut self) {
        if self.pending_dialog.is_some() {
            return;
        }
        let mut dialog = FileDialog::new();
        if let Some(folder) = self
            .workspace
            .root
            .clone()
            .or_else(load_last_dialog_folder)
            .or_else(load_last_workspace_folder)
        {
            dialog = dialog.set_directory(folder);
        }
        self.spawn_dialog(DialogKind::WorkspaceFolder, dialog, DialogMode::PickFolder);
    }

    fn open_dialog(&mut self) {
        if self.pending_dialog.is_some() {
            return;
        }
        let mut dialog =
            FileDialog::new().add_filter("Documents", &["html", "htm", "txt", "md", "log"]);
        if let Some(folder) = self.dialog_start_folder() {
            dialog = dialog.set_directory(folder);
        }
        self.spawn_dialog(DialogKind::OpenFile, dialog, DialogMode::PickFile);
    }

    /// Returns true if saved.
    fn save(&mut self) -> bool {
        if let Some(path) = self.path.clone() {
            self.write_to(path)
        } else {
            self.save_current_auto()
        }
    }

    fn save_as(&mut self) -> bool {
        if self.pending_dialog.is_some() {
            return false;
        }
        let mut dlg = FileDialog::new();
        if let Some(folder) = self.dialog_start_folder() {
            dlg = dlg.set_directory(folder);
        }
        let current_name = self
            .path
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str());
        match self.kind {
            FileKind::Html => {
                dlg = dlg
                    .add_filter("HTML", &["html"])
                    .set_file_name(current_name.unwrap_or("note.html"));
            }
            FileKind::Text => {
                dlg = dlg
                    .add_filter("Text", &["txt", "md", "log"])
                    .add_filter("HTML", &["html"])
                    .set_file_name(current_name.unwrap_or("note.txt"));
            }
            FileKind::Untitled => {
                dlg = dlg
                    .add_filter("HTML", &["html"])
                    .add_filter("Text", &["txt", "md", "log"])
                    .set_file_name("note.html");
            }
        }
        self.spawn_dialog(DialogKind::SaveAs, dlg, DialogMode::SaveFile);
        true
    }

    fn write_to(&mut self, path: PathBuf) -> bool {
        let result = self.write_file_contents(&path);
        match result {
            Ok(()) => {
                self.editor.doc.set_clean();
                self.last_saved_generation = self.editor.doc.generation();
                self.update_workspace_after_save(&path);
                self.path = Some(path);
                if let Some(parent) = self.path.as_deref().and_then(Path::parent) {
                    save_last_dialog_folder(parent);
                }
                self.flash = Some("Saved".to_string());
                true
            }
            Err(e) => {
                self.flash = Some(format!("Save failed: {}", e));
                false
            }
        }
    }

    fn save_before_replacing_document(&mut self) -> bool {
        if !self.editor.doc.dirty() {
            return true;
        }
        self.save_current_auto()
    }

    /// Switch notes from the sidebar while keeping keyboard ownership in the
    /// list. The target is resolved by path after saving because autosave may
    /// reorder the modified-time-sorted rows.
    fn activate_sidebar_note(&mut self, target: &Path) -> bool {
        if self.path.as_deref() == Some(target) {
            self.editor.want_focus = false;
            return true;
        }
        if !self.save_before_replacing_document() {
            return false;
        }
        let Some(index) = self.workspace.find_by_path_index(target) else {
            return false;
        };
        self.load_note(index);
        let opened = self.path.as_deref() == Some(target);
        if opened {
            // `load_note` normally returns focus to the editor. Sidebar
            // navigation explicitly overrides that so repeated arrows work.
            self.editor.want_focus = false;
        }
        opened
    }

    /// Protect dirty documents from a native window-close request. Known files
    /// are flushed immediately; standalone untitled documents require Save As
    /// and remain open when the dialog is cancelled or the write fails.
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) || !self.editor.doc.dirty() {
            return;
        }

        if !self.save_current_auto() {
            // Failed writes are the only reason to refuse closing: silently
            // losing the document would be worse than keeping the window open.
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
    }

    fn handle_global_keys(&mut self, ctx: &egui::Context) {
        // Ctrl+S / Ctrl+Shift+S, Ctrl+O, Ctrl+N / Ctrl+Shift+N, Ctrl+B.
        // Use input_mut so we can consume the key presses.
        let save_as_pressed =
            ctx.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::S));
        if save_as_pressed {
            self.save_as();
        }
        let save_pressed = ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::S));
        if save_pressed {
            self.save();
        }
        let open_pressed = ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::O));
        if open_pressed {
            self.open_dialog();
        }
        // Ctrl+N: new note in workspace (or new standalone doc).
        let new_pressed = ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::N));
        if new_pressed {
            self.new_doc();
        }
        // Ctrl+Shift+N kept as an alternate new-doc shortcut.
        let new_shift_pressed =
            ctx.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::N));
        if new_shift_pressed {
            self.new_doc();
        }
        // Ctrl+B: toggle sidebar. (Bold is Ctrl+B only inside the editor; the
        // editor's own key handling runs first when focused, so this global
        // binding only fires when the editor didn't consume it — but to avoid
        // shadowing editor bold we DO NOT bind Ctrl+B globally. Use a
        // different shortcut for the sidebar.)
        let toggle_sidebar_pressed =
            ctx.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::B));
        if toggle_sidebar_pressed {
            self.show_sidebar = !self.show_sidebar;
        }
    }

    /// Handle files/folders dragged onto the window. A folder opens as a
    /// workspace; a supported file opens directly.
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|d| d.path.clone())
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        for path in dropped {
            if path.is_dir() {
                // Open as workspace.
                if !self.save_before_replacing_document() {
                    return;
                }
                let has_notes = self.open_workspace_folder(path, true);
                self.flash = Some(if has_notes {
                    "Folder opened".to_string()
                } else {
                    "Folder is empty".to_string()
                });
                return;
            } else if path.is_file() {
                if !is_supported_document_path(&path) {
                    self.flash = Some(format!("Unsupported file: {}", path.display()));
                    continue;
                }
                if !self.save_before_replacing_document() {
                    return;
                }
                if let Err(e) = self.open_path(path) {
                    self.flash = Some(format!("Open failed: {}", e));
                }
                return;
            }
        }
    }
}

impl eframe::App for NotepadHtmlApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_close_request(ctx);
        self.poll_dialog_result(ctx);

        // Window title reflects file name + dirty flag, but native viewport
        // commands only need to be sent when that value actually changes.
        let title = self.title();
        if title != self.last_window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.last_window_title = title;
        }

        // Global shortcuts (work even when focus is in editor).
        self.handle_global_keys(ctx);

        // --- Handle drag-and-dropped folders/files ---
        self.handle_dropped_files(ctx);

        egui::TopBottomPanel::top("top_bar")
            .exact_height(32.0)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                self.toolbar(ui);
            });

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.set_min_height(24.0);
            self.status_bar(ui);
        });

        // --- Sidebar (notes workspace) ---
        if self.show_sidebar {
            self.sidebar(ctx);
        }

        // --- Confirm-delete modal ---
        if self.confirm_delete.is_some() {
            self.confirm_delete_modal(ctx);
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            let resp = self.editor.show(ui, &self.theme);
            if resp.drag_started_by(PointerButton::Primary) {
                self.selection_toolbar_anchor = None;
            }
            if (resp.drag_stopped_by(PointerButton::Primary)
                || resp.double_clicked()
                || resp.triple_clicked())
                && !self.editor.selection().is_empty()
            {
                self.selection_toolbar_anchor = ctx
                    .input(|input| input.pointer.latest_pos())
                    .map(|position| position + egui::vec2(12.0, 16.0));
            }
            // Clicking the editor clears flash.
            if resp.clicked() {
                self.flash = None;
            }
            // If no workspace is open, show a hint banner across the top.
            if !self.workspace.is_open() {
                self.workspace_hint(ui);
            }
        });

        // A collapsed selection has nothing to format. Escape also provides a
        // predictable way to dismiss the overlay without changing the text.
        if self.editor.selection().is_empty() || ctx.input(|input| input.key_pressed(Key::Escape)) {
            self.selection_toolbar_anchor = None;
        }
        self.selection_toolbar(ctx);

        // Track after every editor and toolbar surface has run. Formatting
        // controls can mutate the document while the editor is unfocused, so
        // sampling generation before the toolbar caused autosave to stall.
        self.track_document_changes();

        // --- Autosave: 2s after the last edit ---
        if !self.editor.doc.dirty() {
            self.last_edit_time = None;
        } else if let Some(t) = self.last_edit_time {
            let remaining = AUTOSAVE_DELAY.saturating_sub(t.elapsed());
            if remaining.is_zero() {
                let saved = self.save_current_auto();
                self.last_edit_time = if saved { None } else { Some(Instant::now()) };
                if saved {
                    // Saving happens after the status bar is painted. Wake one
                    // final frame so "Modified" immediately becomes "Saved".
                    ctx.request_repaint();
                }
            } else {
                // eframe is reactive. Toolbar clicks remove editor focus, so
                // explicitly wake the UI when the idle-save deadline arrives.
                ctx.request_repaint_after(remaining);
            }
        }

        if self.show_about {
            self.about_modal(ctx);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Flush edits newer than the two-second autosave delay when the window
        // closes normally. Untitled documents are handled by the intercepted
        // close request in `update`, where cancellation is still possible.
        if self.editor.doc.dirty() {
            self.save_current_auto();
        }
    }
}

impl NotepadHtmlApp {
    fn track_document_changes(&mut self) {
        let generation = self.editor.doc.generation();
        if generation != self.cached_char_generation {
            self.cached_total_chars = self.editor.doc.total_chars();
            self.cached_char_generation = generation;
        }
        if generation == self.last_tracked_generation {
            return;
        }

        // Only arm autosave when the current state differs from disk. Loading
        // and marking a document clean also advance state, but are not edits.
        if generation != self.last_saved_generation {
            self.last_edit_time = Some(Instant::now());
        }
        self.last_tracked_generation = generation;
    }

    fn selection_toolbar(&mut self, ctx: &egui::Context) {
        let Some(anchor) = self.selection_toolbar_anchor else {
            return;
        };

        egui::Area::new(egui::Id::new("selection_format_toolbar"))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor)
            .movable(false)
            .constrain(true)
            .fade_in(false)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .inner_margin(egui::Margin::symmetric(5.0, 4.0))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        ui.horizontal(|ui| self.inline_style_controls(ui));
                    });
            });
    }

    /// Shared inline-format surface used by the fixed toolbar and the compact
    /// selection popup. One command path keeps toggle and color semantics
    /// identical regardless of where the user invokes them.
    fn inline_style_controls(&mut self, ui: &mut Ui) {
        if ui
            .add_sized(
                FORMAT_BUTTON_SIZE,
                egui::Button::new(RichText::new("B").strong()),
            )
            .on_hover_text("Bold (Ctrl+B)")
            .clicked()
        {
            self.editor.toggle_bold();
        }
        if ui
            .add_sized(
                FORMAT_BUTTON_SIZE,
                egui::Button::new(RichText::new("I").italics()),
            )
            .on_hover_text("Italic (Ctrl+I)")
            .clicked()
        {
            self.editor.toggle_italic();
        }
        if ui
            .add_sized(
                FORMAT_BUTTON_SIZE,
                egui::Button::new(RichText::new("U").underline()),
            )
            .on_hover_text("Underline (Ctrl+U)")
            .clicked()
        {
            self.editor.toggle_underline();
        }
        if ui
            .add_sized(
                FORMAT_BUTTON_SIZE,
                egui::Button::new(RichText::new("S").strikethrough()),
            )
            .on_hover_text("Strikethrough")
            .clicked()
        {
            self.editor.toggle_strikethrough();
        }

        ui.separator();

        let (apply_font_color, font_color_changed, clear_font_color) = split_color_button(
            ui,
            &mut self.font_color,
            "A",
            "Apply current text color",
            "Choose text color",
            "Default text color",
        );
        if apply_font_color {
            self.editor.toggle_color(self.font_color);
        }
        if font_color_changed {
            self.editor.set_color(self.font_color);
        }
        if clear_font_color {
            self.editor.clear_color();
        }

        let (apply_highlight, highlight_changed, clear_highlight) = split_color_button(
            ui,
            &mut self.highlight,
            "H",
            "Apply current highlight color",
            "Choose highlight color",
            "No highlight",
        );
        if apply_highlight {
            self.editor.toggle_highlight(self.highlight);
        }
        if highlight_changed {
            self.editor.set_highlight(self.highlight);
        }
        if clear_highlight {
            self.editor.clear_highlight();
        }
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        let mut new_note = false;
        let mut open_file = false;
        let mut open_folder = false;
        let mut save_now = false;
        let mut save_as = false;
        let mut show_about = false;

        // Use the full top-panel height as one shared vertical coordinate
        // system. A plain horizontal row only reserves its content height,
        // allowing nested menu/split controls to land on subtly different Y
        // positions.
        ui.horizontal_centered(|ui| {
            // Keep the writing surface quiet: workspace and uncommon file
            // commands live in the sidebar or the overflow menu instead of
            // being duplicated as a row of labelled buttons.
            if ui
                .add_sized(
                    FORMAT_BUTTON_SIZE,
                    egui::Button::new("☰").selected(self.show_sidebar),
                )
                .on_hover_text("Toggle notes sidebar (Ctrl+Shift+B)")
                .clicked()
            {
                self.show_sidebar = !self.show_sidebar;
            }

            ui.separator();

            // --- Undo/redo ---
            if history_button(ui, self.editor.doc.can_undo(), false, "Undo (Ctrl+Z)").clicked() {
                self.editor.undo();
            }
            if history_button(ui, self.editor.doc.can_redo(), true, "Redo (Ctrl+Y)").clicked() {
                self.editor.redo();
            }

            ui.separator();

            // --- Inline format group ---
            self.inline_style_controls(ui);

            ui.separator();

            // Font family: mixed Consolas+CJK stacks sit unevenly for some
            // users, and single-script fonts (SimSun, SimHei, YaHei) render
            // Chinese and Latin on one shared baseline.
            let font_label = font_choices()
                .iter()
                .find(|choice| choice.family == self.font_family)
                .map(|choice| choice.short)
                .unwrap_or("Aa");
            let font_menu = toolbar_menu_button(ui, [78.0, FORMAT_BUTTON_SIZE[1]], font_label, |ui| {
                for choice in font_choices() {
                    if ui
                        .selectable_label(self.font_family == choice.family, choice.label)
                        .clicked()
                    {
                        self.font_family = choice.family.clone();
                        self.editor.set_font_family(choice.family.clone());
                        ui.close_menu();
                    }
                }
            });
            font_menu.response.on_hover_text("字体 Font");

            // One compact selector replaces four adjacent size buttons.
            let size_menu = toolbar_menu_button(
                ui,
                FORMAT_BUTTON_SIZE,
                format!("{}", self.font_size as i32),
                |ui| {
                    for size in [12.0, 15.0, 18.0, 24.0] {
                        if ui
                            .selectable_label(self.font_size == size, format!("{} pt", size as i32))
                            .clicked()
                        {
                            self.font_size = size;
                            self.editor.set_font_size(size);
                            ui.close_menu();
                        }
                    }
                },
            );
            size_menu.response.on_hover_text("Font size");

            ui.separator();

            // Paragraph semantics belong in one selector. This keeps headings
            // available without making the app look like a web-page editor.
            let paragraph_menu = toolbar_menu_button(ui, FORMAT_BUTTON_SIZE, "P", |ui| {
                if ui.button("Body").clicked() {
                    self.editor.set_paragraph_kind(ParagraphKind::Body);
                    ui.close_menu();
                }
                if ui.button("Heading 1").clicked() {
                    self.editor.set_paragraph_kind(ParagraphKind::Heading1);
                    ui.close_menu();
                }
                if ui.button("Heading 2").clicked() {
                    self.editor.set_paragraph_kind(ParagraphKind::Heading2);
                    ui.close_menu();
                }
                if ui.button("Heading 3").clicked() {
                    self.editor.set_paragraph_kind(ParagraphKind::Heading3);
                    ui.close_menu();
                }
                if ui.button("Quote").clicked() {
                    self.editor.set_paragraph_kind(ParagraphKind::Quote);
                    ui.close_menu();
                }
            });
            paragraph_menu.response.on_hover_text("Paragraph style");

            if ui
                .add_sized(FORMAT_BUTTON_SIZE, egui::Button::new("•"))
                .on_hover_text("Bulleted list")
                .clicked()
            {
                self.editor
                    .set_paragraph_kind(ParagraphKind::Bullet { level: 0 });
            }
            if ui
                .add_sized(FORMAT_BUTTON_SIZE, egui::Button::new("1."))
                .on_hover_text("Numbered list")
                .clicked()
            {
                self.editor
                    .set_paragraph_kind(ParagraphKind::Numbered { level: 0 });
            }
            if ui
                .add_sized(FORMAT_BUTTON_SIZE, egui::Button::new("—"))
                .on_hover_text("Insert divider")
                .clicked()
            {
                self.editor.insert_divider();
            }

            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                let more = toolbar_menu_button(ui, FORMAT_BUTTON_SIZE, "⋯", |ui| {
                    if ui.button("New note    Ctrl+N").clicked() {
                        new_note = true;
                        ui.close_menu();
                    }
                    if ui.button("Open file…    Ctrl+O").clicked() {
                        open_file = true;
                        ui.close_menu();
                    }
                    if ui.button("Change notes folder…").clicked() {
                        open_folder = true;
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Save now    Ctrl+S").clicked() {
                        save_now = true;
                        ui.close_menu();
                    }
                    if ui.button("Save as…    Ctrl+Shift+S").clicked() {
                        save_as = true;
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("About notepad_html").clicked() {
                        show_about = true;
                        ui.close_menu();
                    }
                });
                more.response.on_hover_text("More");
            });
        });

        // Run commands after the menu closes so native dialogs never open from
        // inside an egui menu callback.
        if new_note {
            self.new_doc();
        }
        if open_file {
            self.open_dialog();
        }
        if open_folder {
            self.choose_workspace_folder();
        }
        if save_now {
            self.save();
        }
        if save_as {
            self.save_as();
        }
        if show_about {
            self.show_about = true;
        }
    }

    fn status_bar(&self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let kind = match self.kind {
                FileKind::Html => "HTML",
                FileKind::Text => "Text",
                FileKind::Untitled => "Untitled",
            };
            ui.label(
                RichText::new(format!("{}  •  {} chars", kind, self.cached_total_chars))
                    .color(Color32::from_rgb(0xAA, 0xAA, 0xAA))
                    .text_style(TextStyle::Small),
            );
            ui.separator();
            let dirty = if self.editor.doc.dirty() {
                "Modified"
            } else {
                "Saved"
            };
            ui.label(
                RichText::new(dirty)
                    .color(Color32::from_rgb(0x9A, 0xA0, 0xA6))
                    .text_style(TextStyle::Small),
            );
            if let Some(p) = &self.path {
                ui.separator();
                ui.label(
                    RichText::new(p.display().to_string())
                        .color(Color32::from_rgb(0x80, 0x80, 0x80))
                        .text_style(TextStyle::Small),
                );
            }
            if let Some(flash) = &self.flash {
                ui.separator();
                ui.label(
                    RichText::new(flash)
                        .color(Color32::from_rgb(0x4E, 0xC9, 0xB0))
                        .text_style(TextStyle::Small),
                );
            }
        });
    }

    fn about_modal(&mut self, ctx: &egui::Context) {
        let mut open = self.show_about;
        let mut close_clicked = false;
        egui::Window::new("About notepad_html")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    ui.heading("notepad_html");
                    ui.label("A GPU-accelerated WYSIWYG notes editor.");
                    ui.label("Saves beautiful, self-contained HTML notes.");
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Rust + egui • Single binary • What you see is what you get")
                            .color(Color32::from_rgb(0x9A, 0xA0, 0xA6))
                            .text_style(TextStyle::Small),
                    );
                    ui.add_space(8.0);
                    ui.label("Shortcuts:");
                    ui.label("  Ctrl+B/I/U  bold / italic / underline");
                    ui.label("  Ctrl+S  save   •   Ctrl+Shift+S  save as");
                    ui.label("  Ctrl+O  open   •   Ctrl+Z / Ctrl+Y  undo/redo");
                    ui.label("  Ctrl+A  select all");
                    ui.label("  Tab / Shift+Tab  indent / outdent selected lines");
                    ui.label("  Alt+↑/↓  move lines   •   Alt+Shift+↑/↓  copy lines");
                    ui.label("  Ctrl+D  delete current / selected lines");
                    ui.label("  Ctrl+N  new note   •   Ctrl+Shift+B  sidebar");
                    ui.label("  Drag a folder onto the window to open it");
                    ui.add_space(6.0);
                    if ui.button("Close").clicked() {
                        close_clicked = true;
                    }
                });
            });
        if close_clicked {
            open = false;
        }
        self.show_about = open;
    }

    /// The left sidebar: folder header + note list.
    fn sidebar(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::side_top_panel(ctx.style().as_ref())
            .fill(Color32::from_rgb(0x18, 0x1C, 0x21));
        egui::SidePanel::left("sidebar")
            .resizable(true)
            .width_range(180.0..=320.0)
            .default_width(240.0)
            .frame(frame)
            .show(ctx, |ui| {
                // Explicit sidebar palette: the panel remains readable even if
                // platform/theme defaults use a light panel fill.
                let visuals = &mut ui.style_mut().visuals;
                visuals.selection.bg_fill = Color32::from_rgb(0x25, 0x53, 0x4D);
                visuals.selection.stroke =
                    egui::Stroke::new(1.0_f32, Color32::from_rgb(0xE8, 0xFF, 0xFB));
                visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x2A, 0x31, 0x39);
                visuals.widgets.active.weak_bg_fill = Color32::from_rgb(0x31, 0x3B, 0x45);

                // Header: folder name + actions.
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.workspace.title())
                            .strong()
                            .color(Color32::from_rgb(0xF2, 0xF5, 0xF7)),
                    );
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("⟳").on_hover_text("Refresh").clicked() {
                            // Save current first, then refresh.
                            self.save_current_silent();
                            self.workspace.refresh();
                        }
                        if ui.button("＋").on_hover_text("New note").clicked() {
                            self.new_doc();
                        }
                        if ui
                            .button("📂")
                            .on_hover_text("Open another folder")
                            .clicked()
                        {
                            self.choose_workspace_folder();
                        }
                    });
                });
                ui.separator();

                if self.workspace.notes.is_empty() {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("No notes here yet.\nClick ＋ to create one.")
                            .color(Color32::from_rgb(0x9A, 0xA6, 0xB2))
                            .text_style(TextStyle::Small),
                    );
                } else {
                    // Virtualize the list: large workspaces only build the
                    // handful of rows currently visible in the sidebar.
                    let current_path = self.path.clone();
                    let dirty = self.editor.doc.dirty();
                    let focus_request = self.sidebar_focus_request.clone();
                    let focus_index = focus_request
                        .as_deref()
                        .and_then(|path| self.workspace.find_by_path_index(path));
                    let mut requested_activation: Option<(PathBuf, bool)> = None;
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut scroll_area = egui::ScrollArea::vertical()
                        .id_salt("workspace_notes")
                        .auto_shrink([false, false]);
                    if let Some(index) = focus_index {
                        // Keep two preceding rows visible for context. This
                        // also guarantees show_rows materializes a target just
                        // beyond the previous virtualized viewport.
                        scroll_area = scroll_area.vertical_scroll_offset(
                            (index.saturating_sub(2) as f32) * SIDEBAR_NOTE_ROW_HEIGHT,
                        );
                    }
                    scroll_area.show_rows(
                        ui,
                        SIDEBAR_NOTE_ROW_HEIGHT,
                        self.workspace.notes.len(),
                        |ui, rows| {
                            for idx in rows {
                                let entry: NoteEntry = self.workspace.notes[idx].clone();
                                ui.push_id(&entry.path, |ui| {
                                    let selected = current_path.as_ref() == Some(&entry.path);
                                    let dot = if selected && dirty { " •" } else { "" };
                                    let label = format!("{}{}", entry.name, dot);
                                    let resp = sidebar_note_row(ui, &label, selected);

                                    if focus_request.as_ref() == Some(&entry.path) {
                                        resp.request_focus();
                                        self.sidebar_focus_request = None;
                                        self.editor.want_focus = false;
                                    }

                                    if resp.clicked() {
                                        // Request before installing the filter so
                                        // even the first arrow after a click is
                                        // owned by the list row.
                                        resp.request_focus();
                                        requested_activation = Some((entry.path.clone(), false));
                                    }

                                    if resp.has_focus() {
                                        ui.memory_mut(|memory| {
                                            memory.set_focus_lock_filter(
                                                resp.id,
                                                EventFilter {
                                                    horizontal_arrows: true,
                                                    vertical_arrows: true,
                                                    ..Default::default()
                                                },
                                            );
                                        });
                                        let direction = ui.input_mut(|input| {
                                            if input.consume_key(Modifiers::NONE, Key::ArrowUp) {
                                                -1
                                            } else if input
                                                .consume_key(Modifiers::NONE, Key::ArrowDown)
                                            {
                                                1
                                            } else {
                                                0
                                            }
                                        });
                                        let target_index = match direction {
                                            -1 => idx.checked_sub(1),
                                            1 if idx + 1 < self.workspace.notes.len() => {
                                                Some(idx + 1)
                                            }
                                            _ => None,
                                        };
                                        if let Some(target_index) = target_index {
                                            requested_activation = Some((
                                                self.workspace.notes[target_index].path.clone(),
                                                true,
                                            ));
                                        }
                                    }

                                    resp.context_menu(|ui| {
                                        if ui.button("🗑 Delete…").clicked() {
                                            self.confirm_delete = Some(entry.path.clone());
                                            ui.close_menu();
                                        }
                                        if ui.button("Reveal in folder").clicked() {
                                            reveal_in_explorer(&entry.path);
                                            ui.close_menu();
                                        }
                                        if selected && ui.button("Rename from title").clicked() {
                                            let stem =
                                                crate::workspace::note_filename(&self.editor.doc);
                                            let extension = entry
                                                .path
                                                .extension()
                                                .and_then(|ext| ext.to_str())
                                                .unwrap_or("html");
                                            let new_name = format!("{}.{}", stem, extension);
                                            if new_name != entry.name {
                                                if let Some(i) =
                                                    self.workspace.find_by_path_index(&entry.path)
                                                {
                                                    if let Some(new_path) =
                                                        self.workspace.rename(i, &new_name)
                                                    {
                                                        self.path = Some(new_path.clone());
                                                        save_last_note(&new_path);
                                                    }
                                                }
                                            }
                                            ui.close_menu();
                                        }
                                    });
                                });
                            }
                        },
                    );

                    if let Some((target, defer_focus)) = requested_activation {
                        let activated = self.activate_sidebar_note(&target);
                        if defer_focus || !activated {
                            self.sidebar_focus_request = if activated {
                                Some(target)
                            } else {
                                self.path.clone()
                            };
                            ctx.request_repaint();
                        } else {
                            // A clicked response already owns focus; prevent
                            // the freshly loaded editor from reclaiming it.
                            self.editor.want_focus = false;
                        }
                    }
                }
            });
    }

    /// Modal asking for confirmation before deleting a note.
    fn confirm_delete_modal(&mut self, ctx: &egui::Context) {
        let target = match self.confirm_delete.clone() {
            Some(path) => path,
            None => return,
        };
        let name = self
            .workspace
            .notes
            .iter()
            .find(|note| note.path == target)
            .map(|n| n.name.clone())
            .unwrap_or_else(|| target.display().to_string());
        let mut open = true;
        let mut action: Option<bool> = None;
        egui::Window::new("Delete note?")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    ui.add_space(4.0);
                    ui.label(format!("Delete “{}”?", name));
                    ui.label(
                        RichText::new("This permanently removes the file.")
                            .color(Color32::from_rgb(0x9A, 0xA0, 0xA6))
                            .text_style(TextStyle::Small),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Delete").clicked() {
                            action = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            action = Some(false);
                        }
                    });
                });
            });
        if !open {
            self.confirm_delete = None;
            return;
        }
        match action {
            Some(true) => {
                let Some(idx) = self.workspace.find_by_path_index(&target) else {
                    self.flash = Some(format!("Delete failed: {} no longer exists", name));
                    self.confirm_delete = None;
                    return;
                };
                let deleted_path = self.workspace.delete(idx);
                if deleted_path.is_none() {
                    self.flash = Some(format!("Delete failed: {}", name));
                    self.confirm_delete = None;
                    return;
                }
                self.flash = Some(format!("Deleted {}", name));
                // If we deleted the currently-open note, load the next available.
                if let Some(dp) = &deleted_path {
                    if self.path.as_ref() == Some(dp) {
                        if !self.workspace.notes.is_empty() {
                            let next = idx.min(self.workspace.notes.len() - 1);
                            self.load_note(next);
                        } else {
                            self.editor.set_document(crate::doc::Document::new());
                            self.path = None;
                            self.kind = FileKind::Untitled;
                            self.text_encoding = "UTF-8".to_string();
                            self.text_has_bom = false;
                            self.text_line_ending = LineEnding::Lf;
                            self.last_saved_generation = self.editor.doc.generation();
                        }
                    }
                }
                self.confirm_delete = None;
            }
            Some(false) => self.confirm_delete = None,
            None => {}
        }
    }

    /// A faint hint banner shown at the top of the editor when no workspace is
    /// open, telling the user how to start managing multiple notes.
    fn workspace_hint(&self, ui: &mut Ui) {
        let rect = ui.max_rect();
        let banner = egui::Rect::from_min_size(
            rect.min + egui::vec2(16.0, 8.0),
            egui::vec2((rect.width() - 32.0).max(200.0), 48.0),
        );
        let painter = ui.painter();
        painter.rect_filled(
            banner,
            6.0,
            Color32::from_rgba_premultiplied(0x38, 0x79, 0xFF, 0x33),
        );
        let _ = painter.text(
            banner.center(),
            egui::Align2::CENTER_CENTER,
            "Click 📁 Folder… (or drag a folder in) to manage multiple notes",
            FontId::proportional(11.0),
            Color32::from_rgb(0xCC, 0xDD, 0xFF),
        );
        // We don't want the hint to consume layout space permanently, so we
        // advance the cursor a little to avoid overlap with the first text.
        ui.allocate_space(egui::vec2(0.0, 56.0));
    }
}

/// Reveal a file in the OS file manager (Windows Explorer).
fn reveal_in_explorer(path: &std::path::Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe")
            .args(["/select,", &path.display().to_string()])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .args(["-R", &path.display().to_string()])
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(dir) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        }
    }
}

fn sidebar_note_row(ui: &mut Ui, label: &str, selected: bool) -> egui::Response {
    let size = egui::vec2(ui.available_width(), SIDEBAR_NOTE_ROW_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    // One pixel above and below gives adjacent rows a stable visual gap while
    // retaining the entire 26px rectangle as the click/focus target.
    let visual_rect = rect.shrink2(egui::vec2(0.0, 1.0));
    let fill = if selected {
        Color32::from_rgb(0x25, 0x53, 0x4D)
    } else if response.is_pointer_button_down_on() {
        Color32::from_rgb(0x31, 0x3B, 0x45)
    } else if response.hovered() {
        Color32::from_rgb(0x2A, 0x31, 0x39)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(visual_rect, 3.0, fill);

    if selected {
        ui.painter().rect_stroke(
            visual_rect,
            3.0,
            egui::Stroke::new(1.0_f32, Color32::from_rgb(0x56, 0x83, 0x7C)),
        );
        let accent = egui::Rect::from_min_max(
            visual_rect.left_top(),
            egui::pos2(visual_rect.left() + 3.0, visual_rect.bottom()),
        );
        ui.painter()
            .rect_filled(accent, 1.0, Color32::from_rgb(0x4E, 0xC9, 0xB0));
    } else if response.has_focus() {
        ui.painter().rect_stroke(
            visual_rect,
            3.0,
            egui::Stroke::new(1.0_f32, Color32::from_rgb(0x67, 0x73, 0x80)),
        );
    }

    // Draw directly instead of using SelectableLabel: its wrapping/centering
    // changes with selection state and breaks fixed-height virtualized rows.
    let text_left = visual_rect.left() + 8.0;
    let text_right = (visual_rect.right() - 5.0).max(text_left);
    let text_clip = egui::Rect::from_min_max(
        egui::pos2(text_left, visual_rect.top()),
        egui::pos2(text_right, visual_rect.bottom()),
    );
    let text_color = if selected {
        Color32::WHITE
    } else {
        Color32::from_rgb(0xC3, 0xCC, 0xD5)
    };
    ui.painter().with_clip_rect(text_clip).text(
        egui::pos2(text_left, visual_rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.0),
        text_color,
    );

    response.on_hover_text(label)
}

/// A split color control: the large left button immediately applies the
/// current color; the small arrow only opens the picker. Changing a color in
/// the picker also applies it, matching familiar Office-style color tools.
fn split_color_button(
    ui: &mut Ui,
    color: &mut Color32,
    symbol: &str,
    apply_tooltip: &str,
    picker_title: &str,
    clear_label: &str,
) -> (bool, bool, bool) {
    let mut apply_clicked = false;
    let mut color_changed = false;
    let mut clear_clicked = false;
    let group_size = egui::vec2(
        FORMAT_BUTTON_SIZE[0] + 1.0 + COLOR_ARROW_BUTTON_SIZE[0],
        FORMAT_BUTTON_SIZE[1],
    );
    ui.allocate_ui_with_layout(
        group_size,
        Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 1.0;
            let main = ui
                .add_sized(
                    FORMAT_BUTTON_SIZE,
                    egui::Button::new(RichText::new(symbol).size(14.0)),
                )
                .on_hover_text(apply_tooltip);
            apply_clicked = main.clicked();

            // The colored underline communicates which color a main-button click
            // will apply without turning the whole button into a low-contrast
            // swatch for very bright/dark colors.
            let strip = egui::Rect::from_min_max(
                egui::pos2(main.rect.left() + 4.0, main.rect.bottom() - 5.0),
                egui::pos2(main.rect.right() - 4.0, main.rect.bottom() - 2.0),
            );
            ui.painter().rect_filled(strip, 0.5, *color);

            // Use the widely supported filled triangle instead of the tiny `▾`
            // glyph. On some Windows font stacks the latter looked like an empty
            // square, making this necessary picker control appear broken.
            let menu = toolbar_menu_button(
                ui,
                COLOR_ARROW_BUTTON_SIZE,
                RichText::new("▼").size(12.0),
                |ui| {
                    // Let content determine the popup width. The old forced
                    // 280 px minimum left a large unused strip beside egui's
                    // picker on common DPI settings.
                    ui.spacing_mut().slider_width = 204.0;
                    ui.label(RichText::new(picker_title).strong());
                    ui.add_space(2.0);
                    if common_color_palette(ui, color) {
                        color_changed = true;
                        ui.close_menu();
                    }
                    ui.add_space(3.0);
                    if ui.button(clear_label).clicked() {
                        clear_clicked = true;
                        ui.close_menu();
                        return;
                    }
                    ui.separator();
                    ui.label("Custom color");
                    color_changed |= egui::color_picker::color_picker_color32(
                        ui,
                        color,
                        egui::color_picker::Alpha::Opaque,
                    );
                },
            );
            menu.response.on_hover_text(format!("{}…", picker_title));
        },
    );
    (apply_clicked, color_changed, clear_clicked)
}

/// Compact two-row palette for the colors used most often in notes. Returns
/// true when a swatch was chosen; the caller applies it immediately.
fn common_color_palette(ui: &mut Ui, color: &mut Color32) -> bool {
    const COLORS: [(u8, u8, u8); 16] = [
        (0x18, 0x18, 0x18),
        (0x4A, 0x4A, 0x4A),
        (0x80, 0x80, 0x80),
        (0xC8, 0xC8, 0xC8),
        (0xF5, 0xF5, 0xF5),
        (0xE0, 0x39, 0x2B),
        (0xF2, 0x8C, 0x28),
        (0xFF, 0xE0, 0x45),
        (0x2E, 0xA0, 0x43),
        (0x16, 0x8C, 0x7A),
        (0x25, 0xB7, 0xC7),
        (0x2F, 0x6F, 0xD6),
        (0x24, 0x3B, 0x82),
        (0x7A, 0x4D, 0xB5),
        (0xC2, 0x3A, 0xA5),
        (0x8A, 0x55, 0x32),
    ];

    let mut changed = false;
    for row in COLORS.chunks(8) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for &(red, green, blue) in row {
                let swatch = Color32::from_rgb(red, green, blue);
                let selected = *color == swatch;
                let border = if selected {
                    egui::Stroke::new(2.0_f32, ui.visuals().selection.stroke.color)
                } else {
                    egui::Stroke::new(1.0_f32, Color32::from_gray(100))
                };
                let response = ui
                    .add_sized(
                        [22.0, 22.0],
                        egui::Button::new("").fill(swatch).stroke(border),
                    )
                    .on_hover_text(format!("#{red:02X}{green:02X}{blue:02X}"));
                if response.clicked() {
                    *color = swatch;
                    changed = true;
                }
            }
        });
    }
    changed
}

/// A menu trigger with the same deterministic geometry as the rest of the
/// toolbar. The stock menu button sizes itself from its label, which made the
/// size, paragraph and overflow controls visibly uneven beside fixed buttons.
fn toolbar_menu_button<R>(
    ui: &mut Ui,
    size: [f32; 2],
    title: impl Into<egui::WidgetText>,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    ui.allocate_ui_with_layout(
        egui::vec2(size[0], size[1]),
        Layout::centered_and_justified(egui::Direction::LeftToRight),
        |ui| {
            egui::menu::menu_custom_button(
                ui,
                egui::Button::new(title).min_size(egui::vec2(size[0], size[1])),
                add_contents,
            )
        },
    )
    .inner
}

/// Undo/redo icons are painted as vectors instead of relying on Unicode arrow
/// glyphs. Several Windows font stacks rendered `↶` and `↷` as empty squares,
/// which made these standard actions look like two broken buttons.
fn history_button(ui: &mut Ui, enabled: bool, redo: bool, tooltip: &str) -> egui::Response {
    let response = ui
        .add_enabled_ui(enabled, |ui| {
            ui.add_sized(FORMAT_BUTTON_SIZE, egui::Button::new(""))
        })
        .inner;

    let center = response.rect.center();
    let mirror = if redo { -1.0 } else { 1.0 };
    // Half-pixel vertical offset centers the exact -5..4 icon bounds inside
    // the even-height button and keeps both arrowheads pixel-symmetric.
    let point = |x: f32, y: f32| egui::pos2(center.x + x * mirror, center.y + y + 0.5);
    let color = ui.style().interact(&response).fg_stroke.color;
    let stroke = egui::Stroke::new(1.5_f32, color);

    // A single cubic gives the shaft a horizontal start and a vertical tail;
    // redo is an exact horizontal mirror of undo.
    ui.painter().add(egui::Shape::CubicBezier(
        egui::epaint::CubicBezierShape::from_points_stroke(
            [
                point(-5.0, -2.0),
                point(2.0, -2.0),
                point(5.0, -1.0),
                point(5.0, 4.0),
            ],
            false,
            Color32::TRANSPARENT,
            stroke,
        ),
    ));
    ui.painter()
        .line_segment([point(-5.0, -2.0), point(-2.0, -5.0)], stroke);
    ui.painter()
        .line_segment([point(-5.0, -2.0), point(-2.0, 1.0)], stroke);

    response.on_hover_text(tooltip)
}

/// Heuristic: does the text look like an HTML document?
fn looks_like_html(s: &str) -> bool {
    let head = s.chars().take(512).collect::<String>().to_lowercase();
    head.contains("<html") || head.contains("<!doctype html") || head.contains("<body")
}

fn is_text_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "txt" | "md" | "log"))
        .unwrap_or(false)
}

fn is_supported_document_path(path: &Path) -> bool {
    is_text_path(path)
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| matches!(extension.to_ascii_lowercase().as_str(), "html" | "htm"))
            .unwrap_or(false)
}

fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let (mut crlf, mut lf, mut cr) = (0usize, 0usize, 0usize);
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => {
                crlf += 1;
                index += 2;
            }
            b'\r' => {
                cr += 1;
                index += 1;
            }
            b'\n' => {
                lf += 1;
                index += 1;
            }
            _ => index += 1,
        }
    }
    if crlf >= lf && crlf >= cr && crlf > 0 {
        LineEnding::CrLf
    } else if cr > lf && cr > 0 {
        LineEnding::Cr
    } else {
        LineEnding::Lf
    }
}

fn normalize_line_endings(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            normalized.push('\n');
        } else {
            normalized.push(ch);
        }
    }
    Cow::Owned(normalized)
}

fn encode_line_endings(text: &str, ending: LineEnding) -> Cow<'_, str> {
    match ending {
        LineEnding::Lf => Cow::Borrowed(text),
        LineEnding::CrLf => Cow::Owned(text.replace('\n', "\r\n")),
        LineEnding::Cr => Cow::Owned(text.replace('\n', "\r")),
    }
}

// ---- persistence of the last opened notes folder ----
//
// notepad4 keeps a Notes directory always available; we instead remember the
// last folder the user opened and restore it on the next launch so the sidebar
// (and quick-note workflow) is immediately usable again. No extra dependency:
// we store one path per file in `<config_dir>/notepad_html/`.

fn env_absolute_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn config_base_dirs() -> Vec<PathBuf> {
    if cfg!(target_os = "windows") {
        let mut dirs = Vec::with_capacity(2);
        if let Some(app_data) = env_absolute_path("APPDATA") {
            dirs.push(app_data);
        }
        if let Some(home) = env_absolute_path("USERPROFILE") {
            let fallback = home.join("AppData").join("Roaming");
            if !dirs.iter().any(|dir| migration_paths_equal(dir, &fallback)) {
                dirs.push(fallback);
            }
        }
        dirs
    } else if cfg!(target_os = "macos") {
        env_absolute_path("HOME")
            .map(|home| vec![home.join("Library/Application Support")])
            .unwrap_or_default()
    } else {
        env_absolute_path("XDG_CONFIG_HOME")
            .or_else(|| env_absolute_path("HOME").map(|home| home.join(".config")))
            .into_iter()
            .collect()
    }
}

/// Resolve the per-user config directory, copying missing settings from the
/// legacy product directory once. The old directory is retained as a backup.
fn config_dir() -> Option<PathBuf> {
    for base in config_base_dirs() {
        let dir = base.join(APP_STORAGE_NAME);
        if std::fs::create_dir_all(&dir).is_ok() {
            copy_legacy_config_files(&base.join(LEGACY_APP_STORAGE_NAME), &dir);
            return Some(dir);
        }
    }
    None
}

fn copy_legacy_config_files(legacy: &Path, current: &Path) {
    if !legacy.is_dir() {
        return;
    }
    for name in CONFIG_PATH_FILES {
        let source = legacy.join(name);
        let destination = current.join(name);
        if source.is_file() && !destination.exists() {
            let _ = std::fs::copy(source, destination);
        }
    }
}

fn user_home_dir() -> Option<PathBuf> {
    if cfg!(target_os = "windows") {
        env_absolute_path("USERPROFILE")
    } else {
        env_absolute_path("HOME")
    }
}

fn default_notes_roots() -> Option<(PathBuf, PathBuf)> {
    let documents = user_home_dir()
        .filter(|path| !is_wsl_path(path))?
        .join("Documents");
    Some((
        documents.join(LEGACY_DEFAULT_NOTES_FOLDER_NAME),
        documents.join(DEFAULT_NOTES_FOLDER_NAME),
    ))
}

/// A visible fallback workspace used only when the user has never selected a
/// notes folder. Keeping generated notes under Documents makes automatic
/// saving discoverable instead of burying user content beside app settings.
fn default_notes_folder() -> std::io::Result<PathBuf> {
    let root = match default_notes_roots() {
        Some((legacy, current)) => {
            copy_legacy_note_files(&legacy, &current)?;
            current
        }
        None => config_dir()
            .map(|dir| dir.join("Notes"))
            .ok_or_else(|| std::io::Error::other("no per-user notes directory is available"))?,
    };
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

/// Copy regular files that do not already exist in the new default workspace.
/// This is deliberately non-destructive: the former directory stays available
/// as a backup, and an existing destination note is never overwritten.
fn copy_legacy_note_files(legacy: &Path, current: &Path) -> std::io::Result<()> {
    if !legacy.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(current)?;
    for entry in std::fs::read_dir(legacy)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let destination = current.join(entry.file_name());
        if !destination.exists() {
            std::fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

fn migration_paths_equal(left: &Path, right: &Path) -> bool {
    if cfg!(target_os = "windows") {
        left.to_string_lossy()
            .replace('/', "\\")
            .eq_ignore_ascii_case(&right.to_string_lossy().replace('/', "\\"))
    } else {
        left == right
    }
}

/// Map the former default workspace (or a file directly inside it) into the
/// new one after copying its contents. Custom user-selected folders are left
/// untouched even if their names happen to contain the old product name.
fn remap_legacy_default_path(path: PathBuf) -> PathBuf {
    let Some((legacy, current)) = default_notes_roots() else {
        return path;
    };
    let maps_root = migration_paths_equal(&path, &legacy);
    let maps_child = path
        .parent()
        .is_some_and(|parent| migration_paths_equal(parent, &legacy));
    if !maps_root && !maps_child {
        return path;
    }
    if copy_legacy_note_files(&legacy, &current).is_err() {
        return path;
    }
    if maps_root {
        current
    } else {
        if let Some(name) = path.file_name() {
            let mapped = current.join(name);
            if mapped.exists() {
                return mapped;
            }
        }
        path
    }
}

/// WSL paths are useful for development, but they are a surprising and fragile
/// default storage location for a native Windows notes app. Existing files are
/// never moved or deleted; these paths are only excluded from automatic folder
/// restoration/creation.
fn is_wsl_path(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('/', "\\").to_lowercase();
    normalized.starts_with("\\\\wsl$\\")
        || normalized.starts_with("\\\\wsl.localhost\\")
        || normalized.starts_with("\\mnt\\")
        || normalized.starts_with("\\home\\")
}

fn load_config_path(name: &str) -> Option<PathBuf> {
    let path = config_dir()?.join(name);
    let s = std::fs::read_to_string(&path).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

#[cfg(not(test))]
fn save_config_path(name: &str, path: &Path) {
    let Some(dir) = config_dir() else { return };
    let _ = std::fs::write(dir.join(name), path.to_string_lossy().as_bytes());
}

/// Unit tests exercise real save paths in temporary directories, but must
/// never overwrite the interactive application's remembered workspace.
#[cfg(test)]
fn save_config_path(_name: &str, _path: &Path) {}

/// Load the last opened notes folder. The old filename is accepted as a
/// migration path for builds that predate separate workspace/dialog state.
fn load_last_workspace_folder() -> Option<PathBuf> {
    load_config_path("last_workspace_folder.txt")
        .or_else(|| load_config_path("last_folder.txt"))
        .filter(|path| !is_wsl_path(path))
        .map(remap_legacy_default_path)
        .filter(|path| path.is_dir())
}

fn save_last_workspace_folder(folder: &Path) {
    save_config_path("last_workspace_folder.txt", folder);
}

fn load_last_dialog_folder() -> Option<PathBuf> {
    load_config_path("last_dialog_folder.txt")
        .map(remap_legacy_default_path)
        .filter(|path| path.is_dir())
}

fn save_last_dialog_folder(folder: &Path) {
    save_config_path("last_dialog_folder.txt", folder);
}

fn load_last_note() -> Option<PathBuf> {
    load_config_path("last_note.txt")
        .map(remap_legacy_default_path)
        .filter(|path| path.is_file())
}

fn save_last_note(path: &Path) {
    save_config_path("last_note.txt", path);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_folder(label: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "notepad_html-{label}-{}-{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn untitled_document_auto_saves_into_workspace_with_generated_name() {
        let root = unique_test_folder("auto-save");
        std::fs::create_dir_all(&root).expect("create test workspace");
        let mut app = NotepadHtmlApp::blank();
        assert!(app.workspace.open_folder(root.clone()));
        app.editor.insert_text("自动标题\n正文");

        assert!(app.save_current_auto());
        let path = app.path.clone().expect("generated note path");
        assert_eq!(path.parent(), Some(root.as_path()));
        assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("html"));
        assert!(
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains("自动标题")),
            "generated filename should include the note title"
        );
        assert!(path.is_file());
        assert!(!app.editor.doc.dirty());
        assert!(app.workspace.find_by_path_index(&path).is_some());

        std::fs::remove_file(path).expect("remove generated test note");
        std::fs::remove_dir(root).expect("remove test workspace");
    }

    #[test]
    fn startup_opens_an_empty_default_workspace_without_a_picker() {
        let root = unique_test_folder("startup-default");
        std::fs::create_dir_all(&root).expect("create default workspace");
        let mut app = NotepadHtmlApp::blank();

        assert!(app.open_startup_folder(root.clone(), true));
        assert_eq!(app.workspace.root.as_ref(), Some(&root));
        assert!(app.workspace.is_open());
        assert!(app.show_sidebar);
        assert!(app.path.is_none());

        std::fs::remove_dir(root).expect("remove default workspace");
    }

    #[test]
    fn sidebar_arrow_down_opens_next_note_and_keeps_list_focus() {
        let root = unique_test_folder("sidebar-navigation");
        std::fs::create_dir_all(&root).expect("create test workspace");
        let first_file = root.join("a.html");
        let second_file = root.join("b.html");
        std::fs::write(&first_file, b"<p>first</p>").expect("write first note");
        std::fs::write(&second_file, b"<p>second</p>").expect("write second note");

        let mut app = NotepadHtmlApp::blank();
        assert!(app.workspace.open_folder(root.clone()));
        let first_path = app.workspace.notes[0].path.clone();
        let second_path = app.workspace.notes[1].path.clone();
        app.load_note(0);
        app.editor.want_focus = false;
        app.sidebar_focus_request = Some(first_path);

        let ctx = egui::Context::default();
        let input = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(500.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        // One pass resolves the requested row focus; a stable second pass
        // installs the row's arrow-key focus lock.
        for _ in 0..2 {
            let _ = ctx.run(input(Vec::new()), |ctx| app.sidebar(ctx));
        }
        let arrow_down = egui::Event::Key {
            key: Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let _ = ctx.run(input(vec![arrow_down]), |ctx| app.sidebar(ctx));

        assert_eq!(app.path.as_ref(), Some(&second_path));
        assert!(!app.editor.want_focus);
        assert_eq!(app.sidebar_focus_request.as_ref(), Some(&second_path));

        std::fs::remove_file(first_file).expect("remove first test note");
        std::fs::remove_file(second_file).expect("remove second test note");
        std::fs::remove_dir(root).expect("remove test workspace");
    }

    #[test]
    fn text_extensions_never_take_the_html_save_path() {
        for name in ["note.txt", "README.md", "trace.LOG"] {
            assert!(is_text_path(Path::new(name)), "{name}");
        }
        for name in ["note.html", "note.htm", "extensionless"] {
            assert!(!is_text_path(Path::new(name)), "{name}");
        }
        assert!(is_supported_document_path(Path::new("note.html")));
        assert!(!is_supported_document_path(Path::new("program.exe")));
    }

    #[test]
    fn text_line_endings_are_normalized_for_editing_and_restored_for_save() {
        let original = "a\r\nb\r\nc";
        assert!(matches!(detect_line_ending(original), LineEnding::CrLf));
        let normalized = normalize_line_endings(original);
        assert_eq!(normalized, "a\nb\nc");
        assert_eq!(encode_line_endings(&normalized, LineEnding::CrLf), original);

        assert!(matches!(detect_line_ending("a\rb\r"), LineEnding::Cr));
        assert_eq!(normalize_line_endings("a\rb\r"), "a\nb\n");
    }

    #[test]
    fn toolbar_only_edit_arms_the_autosave_timer() {
        let mut app = NotepadHtmlApp::blank();
        app.editor.replace_with_plain_text("format me");
        let saved_generation = app.editor.doc.generation();
        app.last_saved_generation = saved_generation;
        app.last_tracked_generation = saved_generation;
        app.cached_char_generation = saved_generation;
        app.last_edit_time = None;

        app.editor.select_all();
        app.editor.toggle_bold();
        assert!(app.editor.doc.dirty());
        assert!(app.last_edit_time.is_none());

        app.track_document_changes();

        assert!(app.last_edit_time.is_some());
        assert_eq!(app.last_tracked_generation, app.editor.doc.generation());
    }

    #[test]
    fn native_windows_paths_are_not_mistaken_for_wsl_paths() {
        assert!(is_wsl_path(Path::new(
            r"\\wsl.localhost\Ubuntu\home\user\notes"
        )));
        assert!(is_wsl_path(Path::new(r"\\wsl$\Ubuntu\home\user\notes")));
        assert!(is_wsl_path(Path::new("/mnt/d/notes")));
        assert!(is_wsl_path(Path::new("/home/user/notes")));
        assert!(!is_wsl_path(Path::new(
            r"C:\Users\Administrator\Documents\notepad_html"
        )));
        assert!(!is_wsl_path(Path::new(r"D:\Notes")));
    }

    #[test]
    fn legacy_notes_are_copied_without_overwriting_or_deleting_source() {
        let root = unique_test_folder("legacy-notes-migration");
        let legacy = root.join("legacy");
        let current = root.join("current");
        std::fs::create_dir_all(&legacy).expect("create legacy notes folder");
        std::fs::create_dir_all(&current).expect("create current notes folder");

        let copied_source = legacy.join("copied.html");
        let shared_source = legacy.join("shared.html");
        let shared_destination = current.join("shared.html");
        std::fs::write(&copied_source, "legacy-only").expect("write legacy-only note");
        std::fs::write(&shared_source, "legacy-version").expect("write legacy shared note");
        std::fs::write(&shared_destination, "current-version").expect("write current shared note");

        copy_legacy_note_files(&legacy, &current).expect("migrate legacy notes");

        assert_eq!(
            std::fs::read_to_string(current.join("copied.html")).expect("read copied note"),
            "legacy-only"
        );
        assert_eq!(
            std::fs::read_to_string(&shared_destination).expect("read preserved current note"),
            "current-version"
        );
        assert_eq!(
            std::fs::read_to_string(&shared_source).expect("read retained legacy note"),
            "legacy-version"
        );

        std::fs::remove_dir_all(root).expect("remove migration test folder");
    }

    #[test]
    fn legacy_path_comparison_matches_windows_case_insensitively() {
        let mixed_case = PathBuf::from(format!(
            r"C:\Users\Administrator\Documents\{LEGACY_DEFAULT_NOTES_FOLDER_NAME}"
        ));
        let lowercase = PathBuf::from(format!(
            r"c:/users/administrator/documents/{}",
            LEGACY_DEFAULT_NOTES_FOLDER_NAME.to_ascii_lowercase()
        ));
        assert!(migration_paths_equal(&mixed_case, &lowercase));
    }
}
