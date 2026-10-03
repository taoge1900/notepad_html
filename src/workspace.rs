//! Workspace: a folder of notes shown in the left sidebar.
//!
//! The workspace is simply a user-chosen directory. We list the `.html`,
//! `.htm`, `.txt`, `.md` and `.log` files directly inside it (non-recursive)
//! and let the user switch between them. New notes are created as `.html`
//! files inside the root; their filename is later derived from the first
//! non-empty line (the note title) on the first autosave.

use crate::doc::Document;
use crate::html;
use rfd::FileDialog;
use std::cmp::Ordering;
use std::fs::DirEntry;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Supported note file kinds (by extension).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoteKind {
    Html,
    Text,
}

impl NoteKind {
    /// Infer the kind from a file extension. Returns `None` for unsupported.
    pub fn from_extension(ext: &str) -> Option<Self> {
        if ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm") {
            Some(Self::Html)
        } else if ext.eq_ignore_ascii_case("txt")
            || ext.eq_ignore_ascii_case("md")
            || ext.eq_ignore_ascii_case("log")
        {
            Some(Self::Text)
        } else {
            None
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Text => "txt",
        }
    }
}

/// One entry in the sidebar.
#[derive(Clone, Debug)]
pub struct NoteEntry {
    pub path: PathBuf,
    pub name: String,
    pub kind: NoteKind,
    pub modified: Option<SystemTime>,
}

impl NoteEntry {
    /// Build an entry from a directory path. Skips unsupported extensions.
    pub fn from_path(path: PathBuf) -> Option<Self> {
        let metadata = std::fs::metadata(&path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let kind = NoteKind::from_extension(path.extension()?.to_str()?)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let modified = metadata.modified().ok();
        Some(Self {
            path,
            name,
            kind,
            modified,
        })
    }

    /// Directory scans already have a `DirEntry`; reusing its file type and
    /// metadata avoids redundant path lookups for every note.
    fn from_dir_entry(entry: DirEntry) -> Option<Self> {
        if !entry.file_type().ok()?.is_file() {
            return None;
        }
        let path = entry.path();
        let kind = NoteKind::from_extension(path.extension()?.to_str()?)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let modified = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok());
        Some(Self {
            path,
            name,
            kind,
            modified,
        })
    }
}

fn note_order(left: &NoteEntry, right: &NoteEntry) -> Ordering {
    right
        .modified
        .cmp(&left.modified)
        .then_with(|| left.name.cmp(&right.name))
}

/// A folder of notes.
#[derive(Clone, Debug, Default)]
pub struct Workspace {
    /// The opened folder; normally initialized to the app's default notes
    /// directory at startup, but kept optional for recoverable I/O failures.
    pub root: Option<PathBuf>,
    /// Notes found in `root`, sorted by modified time (newest first).
    pub notes: Vec<NoteEntry>,
}

impl Workspace {
    pub fn is_open(&self) -> bool {
        self.root.is_some()
    }

    /// Root folder display name (for the sidebar header).
    pub fn title(&self) -> String {
        self.root
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "No folder".to_string())
    }

    /// Scan `root` (non-recursive) and (re)build `notes`. Returns the count.
    pub fn refresh(&mut self) -> usize {
        self.notes.clear();
        if let Some(root) = &self.root {
            if let Ok(rd) = std::fs::read_dir(root) {
                for entry in rd.flatten() {
                    if let Some(n) = NoteEntry::from_dir_entry(entry) {
                        self.notes.push(n);
                    }
                }
            }
            // Newest first; entries without mtime sort last.
            self.notes.sort_unstable_by(note_order);
        }
        self.notes.len()
    }

    /// Pick a folder via a native dialog and scan it. Returns true if opened.
    ///
    /// Warning: rfd's blocking dialogs run a native modal message pump. Never
    /// call this on the UI thread (see `app::spawn_dialog` for the threaded
    /// pattern) — the modal pump re-enters event handling and can deadlock.
    pub fn open_folder_dialog(&mut self) -> bool {
        let mut dialog = FileDialog::new();
        if let Some(root) = &self.root {
            dialog = dialog.set_directory(root);
        }
        if let Some(p) = dialog.pick_folder() {
            self.root = Some(p);
            self.refresh();
            true
        } else {
            false
        }
    }

    /// Open a specific folder (no dialog). Returns true on success.
    pub fn open_folder(&mut self, path: PathBuf) -> bool {
        if !path.is_dir() {
            return false;
        }
        self.root = Some(path);
        self.refresh();
        true
    }

    /// Create a fresh empty HTML note in `root`. Returns its entry index.
    ///
    /// The file is named immediately with a notepad4-style dated name
    /// (`YYYY-MM-DD_HHMMSS Untitled.html`); as the user types a title, later
    /// autosave renames it to `... <title>.html`. Collisions get a ` (n)`
    /// suffix.
    pub fn create_note(&mut self) -> Option<usize> {
        let root = self.root.clone()?;
        let stem = note_filename_dated(&Document::new());
        let path = unique_path(&root, &stem, "html");
        // Empty file is a valid (empty) HTML body.
        if std::fs::write(&path, b"").is_err() {
            return None;
        }
        let entry = NoteEntry::from_path(path.clone())?;
        Some(self.insert_sorted(entry))
    }

    /// Find the index of the note whose path matches `path`.
    pub fn find_by_path_index(&self, path: &Path) -> Option<usize> {
        self.notes.iter().position(|n| n.path == path)
    }

    /// Delete the file at `idx` and remove it from the list. Returns the path.
    pub fn delete(&mut self, idx: usize) -> Option<PathBuf> {
        let entry = self.notes.get(idx)?;
        let path = entry.path.clone();
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return None;
            }
        }
        self.notes.remove(idx);
        Some(path)
    }

    /// Rename a note's file to `new_name` (basename only). Resolves collisions
    /// by appending a counter. Updates the entry. Returns the new path.
    pub fn rename(&mut self, idx: usize, new_name: &str) -> Option<PathBuf> {
        let entry = self.notes.get(idx)?.clone();
        let root = entry.path.parent()?;
        let clean = sanitize_filename(new_name);
        if clean.is_empty() {
            return None;
        }
        // Preserve extension if the new name lacks one.
        let (stem, has_ext) = split_name_ext(&clean);
        let ext = if has_ext {
            Path::new(&clean)
                .extension()
                .map(|e| e.to_string_lossy().to_string())
                .unwrap_or_else(|| "html".to_string())
        } else {
            "html".to_string()
        };
        let requested_path = root.join(format!("{}.{}", stem, ext));
        if requested_path == entry.path {
            return Some(entry.path);
        }
        let new_path = unique_path(root, &stem, &ext);
        if std::fs::rename(&entry.path, &new_path).is_err() {
            return None;
        }
        if let Some(e) = self.notes.get_mut(idx) {
            e.path = new_path.clone();
            e.name = new_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or(clean);
            e.modified = std::fs::metadata(&new_path)
                .ok()
                .and_then(|m| m.modified().ok());
            e.kind = NoteKind::from_extension(&ext).unwrap_or(NoteKind::Html);
        }
        let updated = self.notes.remove(idx);
        self.insert_sorted(updated);
        Some(new_path)
    }

    /// Re-scan and return the index of `path` after a refresh.
    pub fn refresh_and_locate(&mut self, path: &Path) -> Option<usize> {
        self.refresh();
        self.find_by_path_index(path)
    }

    /// Refresh metadata for one known note after a save, without rescanning the
    /// entire directory. Keeps autosave cost independent of workspace size.
    pub fn refresh_entry(&mut self, path: &Path) -> bool {
        let Some(index) = self.find_by_path_index(path) else {
            return false;
        };
        let Some(entry) = NoteEntry::from_path(path.to_path_buf()) else {
            return false;
        };
        self.notes.remove(index);
        self.insert_sorted(entry);
        true
    }

    fn insert_sorted(&mut self, entry: NoteEntry) -> usize {
        let index = self
            .notes
            .binary_search_by(|candidate| note_order(candidate, &entry))
            .unwrap_or_else(|index| index);
        self.notes.insert(index, entry);
        index
    }
}

// ---- filename helpers ----

/// Characters forbidden in filenames on Windows (and unpleasant elsewhere).
const FORBIDDEN: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Strip forbidden chars + control chars + trim dots/spaces from the ends.
pub fn sanitize_filename(s: &str) -> String {
    let mut out: String = s
        .chars()
        .filter(|c| !FORBIDDEN.contains(c) && !c.is_control())
        .collect();
    // Windows forbids trailing dots/spaces.
    while out.ends_with(['.', ' ']) {
        out.pop();
    }
    out.trim().to_string()
}

/// Split `name` into `(stem, has_extension)` for rename purposes. `has_ext`
/// is true only if there is a non-empty extension after the last dot, and the
/// stem is non-empty (so "notes" → ("notes", false), "a.b" → ("a", true)).
fn split_name_ext(name: &str) -> (String, bool) {
    match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), true),
        _ => (name.to_string(), false),
    }
}

/// Return `root/base.ext`, appending ` (2)`, ` (3)`, … if it already exists.
/// Matches notepad4's collision handling (`... (n)` before the extension).
pub fn unique_path(root: &Path, base: &str, ext: &str) -> PathBuf {
    let base = sanitize_filename(base);
    let base = if base.is_empty() {
        "Untitled".to_string()
    } else {
        base
    };
    let mut candidate = root.join(format!("{}.{}", base, ext));
    if !candidate.exists() {
        return candidate;
    }
    let mut n = 2u32;
    loop {
        candidate = root.join(format!("{} ({}).{}", base, n, ext));
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

/// Derive a sensible note filename (without extension) from a document.
///
/// Uses the first non-empty paragraph's text (the title). If the document is
/// empty, falls back to a compact local timestamp like `2026-07-16 1430`.
/// Returns a sanitized, length-limited stem (no extension, no dot).
pub fn note_filename(doc: &Document) -> String {
    let title = html::doc_title(doc);
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed == "Untitled" {
        return timestamp_stem();
    }
    let stem = sanitize_filename(trimmed);
    if stem.is_empty() {
        timestamp_stem()
    } else {
        // Limit length so we don't produce pathologically long filenames.
        stem.chars().take(80).collect()
    }
}

/// notepad4-style dated note filename (no extension):
/// `YYYY-MM-DD_HHMMSS <summary>`. The summary is the first non-empty line,
/// sanitized and capped at 40 chars (matching notepad4's
/// `NOTES_TREE_SUMMARY_MAX`). Empty/untitled documents use "Untitled" as the
/// summary so the date prefix still makes the file sortable and unique.
pub fn note_filename_dated(doc: &Document) -> String {
    let ts = timestamp_filename_stem();
    let title = html::doc_title(doc);
    let trimmed = title.trim();
    let summary = if trimmed.is_empty() || trimmed == "Untitled" {
        "Untitled".to_string()
    } else {
        let s = sanitize_filename(trimmed);
        if s.is_empty() {
            "Untitled".to_string()
        } else {
            s.chars().take(40).collect()
        }
    };
    format!("{} {}", ts, summary)
}

/// Compact local timestamp stem (no extension), `YYYY-MM-DD HHMM`.
pub fn timestamp_stem() -> String {
    let (y, mo, d, h, mi, _s) = local_ymdhms();
    format!("{:04}-{:02}-{:02} {:02}{:02}", y, mo, d, h, mi)
}

/// Date+time stem for note filenames, `YYYY-MM-DD_HHMMSS` (underscore between
/// date and time, no separators in the time — matches notepad4's
/// `%04u-%02u-%02u_%02u%02u%02u` QuickNotes naming).
pub fn timestamp_filename_stem() -> String {
    let (y, mo, d, h, mi, s) = local_ymdhms();
    format!("{:04}-{:02}-{:02}_{:02}{:02}{:02}", y, mo, d, h, mi, s)
}

#[cfg(target_os = "windows")]
fn local_ymdhms() -> (u32, u32, u32, u32, u32, u32) {
    #[repr(C)]
    struct WindowsSystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(system_time: *mut WindowsSystemTime);
    }
    let mut time = WindowsSystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    // SAFETY: `time` is a valid writable SYSTEMTIME-compatible structure for
    // the duration of this synchronous Windows API call.
    unsafe { GetLocalTime(&mut time) };
    (
        time.year as u32,
        time.month as u32,
        time.day as u32,
        time.hour as u32,
        time.minute as u32,
        time.second as u32,
    )
}

#[cfg(not(target_os = "windows"))]
fn local_ymdhms() -> (u32, u32, u32, u32, u32, u32) {
    // The standard library has no portable local-time conversion. Non-Windows
    // builds use UTC rather than spawning a process or adding a large runtime
    // dependency solely for note filenames.
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    unix_to_ymdhms(secs)
}

/// Tiny civil-calendar conversion (UTC) from Unix seconds. Good enough for a
/// filename timestamp.
fn unix_to_ymdhms(secs: u64) -> (u32, u32, u32, u32, u32, u32) {
    let days = (secs / 86400) as i64;
    let rem = (secs % 86400) as u32;
    let h = rem / 3600;
    let mi = (rem % 3600) / 60;
    let s = rem % 60;
    // Days since 1970-01-01 → civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 {
        z / 146_097
    } else {
        (z - 146_096) / 146_097
    };
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    let y = (if m <= 2 { y + 1 } else { y }) as u32;
    (y, m, d, h, mi, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Document;
    use std::fs;

    /// A unique scratch dir under the system temp root; cleaned up on drop.
    /// Each instance uses a unique counter-suffixed path so parallel tests
    /// don't stomp on each other.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let mut p = std::env::temp_dir();
            p.push(format!("np5-test-{}-{}", std::process::id(), n));
            let _ = fs::create_dir_all(&p);
            Self(p)
        }
        fn touch(&self, name: &str, contents: &str) -> PathBuf {
            let f = self.0.join(name);
            fs::write(&f, contents).unwrap();
            f
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn refresh_lists_supported_extensions_only() {
        let t = TempDir::new();
        t.touch("a.html", "<p>a</p>");
        t.touch("b.txt", "b");
        t.touch("c.md", "# c");
        t.touch("d.log", "d");
        t.touch("e.exe", "bin");
        t.touch("f.jpg", "img");
        let mut ws = Workspace::default();
        ws.open_folder(t.0.clone());
        let kinds: Vec<&str> = ws.notes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(ws.notes.len(), 4, "only html/txt/md/log: {:?}", kinds);
        assert!(kinds.contains(&"a.html"));
        assert!(kinds.contains(&"b.txt"));
        assert!(kinds.contains(&"c.md"));
        assert!(kinds.contains(&"d.log"));
    }

    #[test]
    fn refresh_excludes_subdirectories() {
        let t = TempDir::new();
        t.touch("a.html", "x");
        let sub = t.0.join("sub.html");
        let _ = fs::create_dir(&sub); // a directory named sub.html — must be skipped
        let mut ws = Workspace::default();
        ws.open_folder(t.0.clone());
        assert_eq!(ws.notes.len(), 1);
        assert_eq!(ws.notes[0].name, "a.html");
    }

    #[test]
    fn create_note_makes_unique_untitled() {
        let t = TempDir::new();
        t.touch("untitled.html", "old");
        let mut ws = Workspace::default();
        ws.open_folder(t.0.clone());
        let idx = ws.create_note().expect("create");
        let name = ws.notes[idx].name.clone();
        // New notes get a dated name `YYYY-MM-DD_HHMMSS Untitled.html`.
        assert!(
            name.ends_with(" Untitled.html"),
            "expected dated untitled name, got {:?}",
            name
        );
        assert_ne!(name, "untitled.html", "should not collide with existing");
        assert!(ws.notes[idx].path.exists());
    }

    #[test]
    fn delete_removes_file_and_entry() {
        let t = TempDir::new();
        let f = t.touch("gone.html", "x");
        let mut ws = Workspace::default();
        ws.open_folder(t.0.clone());
        let idx = ws.find_by_path_index(&f).unwrap();
        ws.delete(idx).unwrap();
        assert!(!f.exists());
        assert!(ws.find_by_path_index(&f).is_none());
    }

    #[test]
    fn rename_changes_path_and_avoids_collision() {
        let t = TempDir::new();
        t.touch("keep.html", "x");
        let f = t.touch("rename-me.html", "y");
        let mut ws = Workspace::default();
        ws.open_folder(t.0.clone());
        let idx = ws.find_by_path_index(&f).unwrap();
        // Rename to an existing name → should get a suffixed variant, not clobber.
        let new = ws.rename(idx, "keep.html").unwrap();
        assert!(new
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("keep"));
        assert!(new.exists());
        assert!(!f.exists(), "old path should be gone");
    }

    #[test]
    fn renaming_to_the_existing_name_is_a_noop() {
        let t = TempDir::new();
        let original = t.touch("same.html", "hello");
        let mut ws = Workspace::default();
        ws.open_folder(t.0.clone());
        let idx = ws.find_by_path_index(&original).unwrap();
        let renamed = ws.rename(idx, "same.html").unwrap();
        assert_eq!(renamed, original);
        assert_eq!(ws.notes.len(), 1);
        assert!(!t.0.join("same (2).html").exists());
    }

    #[test]
    fn sanitize_strips_forbidden_and_trailing_dots() {
        assert_eq!(sanitize_filename("a<b>:c?d"), "abcd");
        assert_eq!(sanitize_filename("name.. "), "name");
        assert_eq!(sanitize_filename("hello/world"), "helloworld");
    }

    #[test]
    fn note_filename_uses_first_line_and_falls_back_to_timestamp() {
        let mut doc = Document::new();
        // Empty document → timestamp.
        let stem = note_filename(&doc);
        assert!(
            stem.len() >= 14 && stem.as_bytes()[4] == b'-',
            "empty doc should yield timestamp stem, got {:?}",
            stem
        );
        // With a title → that title, sanitized.
        doc = Document::from_plain_text("My Cool Note\nsecond line");
        assert_eq!(note_filename(&doc), "My Cool Note");
        // Forbidden chars get stripped.
        doc = Document::from_plain_text("a/b:c?d");
        assert_eq!(note_filename(&doc), "abcd");
    }

    #[test]
    fn unique_path_appends_counter() {
        let t = TempDir::new();
        let first = unique_path(&t.0, "base", "html");
        fs::write(&first, b"x").unwrap();
        let second = unique_path(&t.0, "base", "html");
        assert_ne!(first, second);
        assert!(
            second.to_string_lossy().contains("base (2)"),
            "expected ' (2)' suffix, got {:?}",
            second
        );
    }

    #[test]
    fn timestamp_stem_is_well_formed() {
        let s = timestamp_stem();
        // "YYYY-MM-DD HHMM"
        assert_eq!(s.len(), 14 + 1, "{}", s); // 16 chars with space
        assert_eq!(s.as_bytes()[4], b'-');
        assert_eq!(s.as_bytes()[10], b' ');
    }

    #[test]
    fn timestamp_filename_stem_is_well_formed() {
        let s = timestamp_filename_stem();
        // "YYYY-MM-DD_HHMMSS" — 17 chars.
        assert_eq!(s.len(), 17, "{}", s);
        assert_eq!(s.as_bytes()[4], b'-');
        assert_eq!(s.as_bytes()[10], b'_');
    }

    #[test]
    fn note_filename_dated_has_prefix_and_summary() {
        // Empty doc → date prefix + "Untitled".
        let doc = Document::new();
        let name = note_filename_dated(&doc);
        assert!(
            name.ends_with(" Untitled"),
            "empty doc → '<ts> Untitled', got {:?}",
            name
        );
        assert_eq!(name.as_bytes()[4], b'-');
        assert_eq!(name.as_bytes()[10], b'_');

        // Titled doc → date prefix + summary (<= 40 chars).
        let doc = Document::from_plain_text("购物清单\nsecond line");
        let name = note_filename_dated(&doc);
        assert!(
            name.ends_with(" 购物清单"),
            "titled doc → '<ts> 购物清单', got {:?}",
            name
        );
    }
}
