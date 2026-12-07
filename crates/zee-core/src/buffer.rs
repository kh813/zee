//! Core text buffer (`Editor`) data model, editing operations, and save pipeline.
//!
//! # Two-Phase Save Architecture
//! GUI frontends must never run blocking filesystem I/O (`File::create`, `write_all`, `flush`)
//! or syntax compilation on the UI main thread—doing so stalls the platform event loop and
//! triggers the macOS spinning cursor ("beachball") or Windows "Not Responding" state on slow
//! volumes (network mounts, Google Drive, iCloud, antivirus scans).
//!
//! To support both synchronous callers (CLI/TUI, unit tests) and non-blocking async GUI saves
//! without duplicating encoding or cleanup logic, saving is split into three composable steps:
//! 1. [`Editor::prepare_save_payload`] (UI thread, fast in-memory): optionally runs
//!    [`Editor::cleanup_on_save_for_path`], serializes the rope with line-ending conversion and
//!    character encoding/BOM, and captures a `(snapshot_undo_len, snapshot_fingerprint)` pair.
//! 2. [`Editor::write_save_payload_to_disk`] (background thread, blocking I/O): writes the
//!    serialized bytes to disk and flushes the file handle.
//! 3. [`Editor::mark_saved`] (UI thread, fast in-memory): matched by [`Editor::id`] so tab
//!    switching/reordering/closing during background I/O cannot mark the wrong buffer clean,
//!    and verified against `(snapshot_undo_len, snapshot_fingerprint)` so edits made while the
//!    write was in flight keep `is_modified() == true`.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use anyhow::Result;
use ropey::Rope;
use crate::{Encoding, LineEnding, ViMode};
use encoding_rs::*;

/// Typed error returned when [`Editor::from_file`] refuses to open a binary file.
///
/// Frontends (GUI and TUI) downcast via `err.downcast_ref::<BinaryFileError>()` or call
/// [`format_open_file_error`] to show a localized alert instead of opening garbled binary bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryFileError {
    pub path: PathBuf,
    pub extension: Option<String>,
}

impl BinaryFileError {
    pub fn new(path: &Path) -> Self {
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        Self {
            path: path.to_path_buf(),
            extension,
        }
    }
}

impl std::fmt::Display for BinaryFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.path.display().to_string());
        write!(f, "'{}' is a binary file and cannot be opened in a text editor.", name)
    }
}

impl std::error::Error for BinaryFileError {}

/// Returns the default file extension (without leading dot) for a buffer's active syntax,
/// falling back to `"txt"` for Plain Text or syntaxes without extensions.
pub fn default_extension_for_syntax(syntax: Option<&crate::syntax::SyntaxHighlighter>) -> &str {
    syntax
        .and_then(|h| {
            h.def
                .meta
                .extensions
                .iter()
                .map(|ext| ext.trim().trim_start_matches('.'))
                .find(|ext| !ext.is_empty())
        })
        .unwrap_or("txt")
}

/// Returns the default suggested filename for an untitled buffer's first Save As dialog
/// (e.g. `"untitled.txt"`, or `"untitled.md"` when Markdown syntax is selected).
pub fn default_untitled_save_filename(syntax: Option<&crate::syntax::SyntaxHighlighter>) -> String {
    format!("untitled.{}", default_extension_for_syntax(syntax))
}

/// Returns true if `file_name` is an intentional extensionless filename (such as a dotfile
/// like `.gitignore` or a standard project file like `Makefile` / `Dockerfile` / `LICENSE`).
fn is_known_extensionless_filename(file_name: &str) -> bool {
    if file_name.starts_with('.') {
        return true;
    }
    matches!(
        file_name.to_ascii_lowercase().as_str(),
        "makefile"
            | "gnumakefile"
            | "dockerfile"
            | "containerfile"
            | "vagrantfile"
            | "gemfile"
            | "rakefile"
            | "justfile"
            | "procfile"
            | "brewfile"
            | "cmakelists"
            | "license"
            | "licence"
            | "readme"
            | "changelog"
            | "authors"
            | "notice"
            | "copying"
            | "codeowners"
    )
}

/// Ensures a first-time save path for an untitled buffer has a file extension (defaulting
/// to `.txt`, or the active syntax's primary extension).
///
/// Paths that already have an extension, dotfiles (e.g. `.env`, `.gitignore`), and well-known
/// extensionless filenames (`Makefile`, `Dockerfile`, `LICENSE`, etc.) are preserved unchanged.
pub fn ensure_default_extension(
    path: PathBuf,
    syntax: Option<&crate::syntax::SyntaxHighlighter>,
) -> PathBuf {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return path;
    };
    if file_name.is_empty()
        || path.extension().is_some()
        || is_known_extensionless_filename(file_name)
    {
        return path;
    }
    let ext = default_extension_for_syntax(syntax);
    let completed_name = format!("{}.{}", file_name, ext);
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(completed_name),
        _ => PathBuf::from(completed_name),
    }
}

/// Known binary file extensions refused by [`Editor::from_file`] before reading disk contents.
///
/// Checked before `File::open` so accidentally clicking or dropping large executables, shared
/// libraries, archives, or media files fails instantaneously with zero memory allocation.
pub const BINARY_EXTENSIONS: &[&str] = &[
    // Executables, shared libraries, compiled objects & bytecode
    "exe", "dll", "so", "dylib", "bin", "app", "msi", "apk", "deb", "rpm", "wasm",
    "o", "obj", "a", "lib", "pdb", "sys", "drv", "com", "elf", "macho",
    "class", "pyc", "pyo", "pyd", "elc", "beam", "rlib", "rmeta",
    // Raster / proprietary images (SVG is XML text and intentionally excluded)
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "icns", "tiff", "tif",
    "psd", "ai", "heic", "heif", "avif", "raw", "cr2", "nef",
    // Audio & video
    "mp3", "wav", "ogg", "flac", "aac", "m4a", "wma", "opus", "aiff",
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "3gp",
    // Archives, packages & disk images
    "zip", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "7z", "rar",
    "iso", "dmg", "pkg", "zst", "lz4", "cab", "jar", "war", "ear", "whl", "nupkg",
    // Binary documents & office formats
    "pdf", "doc", "docx", "xls", "xlsx", "xlsm", "xlsb", "ppt", "pptx",
    "odt", "ods", "odp", "pages", "numbers", "key",
    // Databases, fonts & OS binary metadata
    "db", "sqlite", "sqlite3", "parquet", "mdb", "accdb",
    "ttf", "otf", "woff", "woff2", "eot", "ds_store",
];

/// Formats a file-open error into a localized `(title, message)` pair suitable for alert dialogs
/// across both GUI (`DialogType::Message`) and TUI (`MessageDialog`).
pub fn format_open_file_error(
    err: &anyhow::Error,
    path: &Path,
    i18n: &crate::i18n::I18n,
) -> (String, String) {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| path.display().to_string());

    if err.downcast_ref::<BinaryFileError>().is_some() {
        let title = i18n.get("error.binary_file_title").to_string();
        let message = i18n
            .get("error.binary_file_message")
            .replace("{name}", &file_name);
        (title, message)
    } else {
        let title = i18n.get("error").to_string();
        let message = i18n
            .get("error.failed_to_open")
            .replace("{path}", &path.display().to_string())
            .replace("{error}", &err.to_string());
        (title, message)
    }
}

/// Generates a process-unique monotonic identifier for each [`Editor`] instance.
///
/// Used by asynchronous GUI operations (such as background file saves) to locate the exact
/// buffer when an async task finishes, even if the user switched, reordered, or closed tabs
/// while disk I/O was in flight.
fn next_editor_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Immutable snapshot of a buffer ready to be written to disk on a background thread.
///
/// Created on the UI thread by [`Editor::prepare_save_payload`] and consumed by
/// [`Editor::write_save_payload_to_disk`], then acknowledged back on the UI thread via
/// [`Editor::mark_saved`].
#[derive(Debug, Clone)]
pub struct SavePayload {
    pub target_path: PathBuf,
    pub bytes: Vec<u8>,
    /// `undo_stack.len()` captured immediately after save-time cleanup.
    pub snapshot_undo_len: usize,
    /// Content/encoding/line-ending fingerprint captured at snapshot time so concurrent edits
    /// (including Undo + new Insert that keep `undo_stack.len()` unchanged) are never lost.
    pub snapshot_fingerprint: u64,
    /// True if the buffer had no syntax highlighter at snapshot time (e.g. first Save As
    /// from an untitled document) so the background task can compile one off the UI thread.
    pub needs_syntax_detection: bool,
}

#[derive(Debug, Clone)]
pub struct EditDelta {
    pub char_range: Range<usize>,
    pub old_text: String,
    pub new_text: String,
    pub line_range: Range<usize>,
    /// Transaction / typing group ID (`0` = standalone ungrouped delta; `> 0` = deltas sharing
    /// the same non-zero ID undo and redo together as one atomic step).
    pub group_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypingGroupKind {
    Insert,
    Backspace,
    Delete,
}

#[derive(Debug, Clone, Copy)]
struct TypingGroupState {
    group_id: u64,
    kind: TypingGroupKind,
    last_at: std::time::Instant,
    last_cursor: usize,
    ended_with_whitespace: bool,
}

/// Pause duration after which continuous typing starts a new Undo word/chunk group.
const TYPING_UNDO_GROUP_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(600);

/// Snapshot of a backing file's OS metadata captured when opened, reloaded, or saved by Zee.
///
/// Used for two purposes without blocking the UI thread:
/// 1. Synchronizing `Editor::read_only` with OS file permissions (`permissions().readonly()`).
/// 2. Detecting external modifications on disk (auto-reload when clean; conflict prompt when dirty
///    or right before saving).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskMetadataSnapshot {
    pub modified: Option<std::time::SystemTime>,
    pub len: u64,
    pub read_only: bool,
}

impl DiskMetadataSnapshot {
    pub fn from_metadata(meta: &std::fs::Metadata) -> Self {
        Self {
            modified: meta.modified().ok(),
            len: meta.len(),
            read_only: meta.permissions().readonly(),
        }
    }

    pub fn from_path(path: &Path) -> std::io::Result<Self> {
        std::fs::metadata(path).map(|m| Self::from_metadata(&m))
    }

    /// Compares content-relevant metadata (`modified` timestamp and byte `len`) while ignoring
    /// permission-only toggles so external `chmod` alone does not trigger a false conflict dialog.
    pub fn same_disk_version(&self, other: &Self) -> bool {
        self.modified == other.modified && self.len == other.len
    }
}

/// Result of comparing an open buffer's last known [`DiskMetadataSnapshot`] with the current file
/// on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalChangeStatus {
    /// Buffer is untitled / has no backing file on disk.
    NoBackingFile,
    /// Disk file matches the last known snapshot (or matches an external version the user
    /// explicitly chose to ignore during passive focus checks).
    Unchanged,
    /// File on disk was modified outside Zee since it was opened, reloaded, or saved.
    Modified(DiskMetadataSnapshot),
    /// File on disk was deleted or moved away.
    Deleted,
}

/// Decoded file contents and disk metadata read off the UI thread so GUI auto-reload and
/// conflict reload never perform blocking filesystem I/O on the main thread.
#[derive(Debug, Clone)]
pub struct ReloadPayload {
    pub content: String,
    pub encoding: Encoding,
    pub line_ending: LineEnding,
    pub disk_snapshot: Option<DiskMetadataSnapshot>,
}

pub struct Editor {
    /// Process-unique identifier for correlating async tasks (e.g. background save) with this
    /// exact buffer instance regardless of tab index changes.
    pub id: u64,
    pub rope: Rope,
    pub path: Option<PathBuf>,
    pub encoding: Encoding,
    pub line_ending: LineEnding,
    pub read_only: bool,
    /// Last known on-disk metadata captured on open, reload, or save.
    pub disk_snapshot: Option<DiskMetadataSnapshot>,
    /// Disk metadata for an external modification the user explicitly chose to keep local edits
    /// over, preventing repeated focus-change prompts until the file changes again on disk.
    pub acknowledged_external_snapshot: Option<DiskMetadataSnapshot>,
    pub pinned: bool,
    pub vi_mode: crate::ViMode,
    
    pub undo_stack: Vec<EditDelta>,
    pub redo_stack: Vec<EditDelta>,
    pub saved_undo_len: usize,
    pub modified_since_save: bool,
    next_undo_group_id: u64,
    active_undo_group: Option<u64>,
    undo_group_depth: usize,
    typing_group: Option<TypingGroupState>,

    pub cursor: usize, // char index
    pub selection_anchor: Option<usize>,
    pub selection: Option<Range<usize>>, // char index range
    pub scroll_row: usize,
    pub scroll_vrow: usize, // Visual row offset within the logical line
    pub scroll_col: usize,

    pub find_results: Vec<crate::search::Match>,
    pub current_match_idx: Option<usize>,
    pub search_status: Option<String>,

    pub syntax_highlighter: Option<crate::syntax::SyntaxHighlighter>,
    pub line_states: Vec<crate::syntax::LineState>,
    pub line_tokens: Vec<Option<Vec<crate::syntax::TokenSpan>>>,
    pub last_inline_find: Option<(char, bool, bool)>,
    pub marks: HashMap<char, usize>,
    pub jump_origin: Option<usize>,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

impl Editor {
    pub fn new() -> Self {
        Self {
            id: next_editor_id(),
            rope: Rope::new(),
            path: None,
            encoding: Encoding::Utf8,
            line_ending: LineEnding::os_default(),
            read_only: false,
            disk_snapshot: None,
            acknowledged_external_snapshot: None,
            pinned: false,
            vi_mode: crate::ViMode::Insert,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            saved_undo_len: 0,
            modified_since_save: false,
            next_undo_group_id: 1,
            active_undo_group: None,
            undo_group_depth: 0,
            typing_group: None,
            cursor: 0,
            selection_anchor: None,
            selection: None,
            scroll_row: 0,
            scroll_vrow: 0,
            scroll_col: 0,
            find_results: Vec::new(),
            current_match_idx: None,
            search_status: None,
            syntax_highlighter: None,
            line_states: vec![crate::syntax::LineState::Normal],
            line_tokens: vec![None],
            last_inline_find: None,
            marks: HashMap::new(),
            jump_origin: None,
        }
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Returns `true` if `path` has a known binary extension (e.g. `.exe`, `.dll`, `.so`,
    /// `.dylib`, `.png`, `.zip`, `.pdf`), versioned Linux shared library name (e.g. `libfoo.so.6`),
    /// or macOS `.DS_Store` metadata filename.
    pub fn is_binary_extension(path: &Path) -> bool {
        if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
            let lower_name = file_name.to_ascii_lowercase();
            if lower_name == ".ds_store" || lower_name.contains(".so.") {
                return true;
            }
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let lower_ext = ext.to_ascii_lowercase();
            return BINARY_EXTENSIONS.contains(&lower_ext.as_str());
        }
        false
    }

    /// Sniffs the leading bytes of a file (up to 8 KiB) to detect extensionless binaries
    /// (such as ELF / Mach-O executables or files containing NUL bytes), while explicitly
    /// permitting valid UTF-16 LE / UTF-16 BE text files identified by their BOM.
    pub fn is_binary_content(bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        // UTF-16 text files legitimately contain NUL bytes in ASCII characters
        if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
            return false;
        }
        // Well-known binary file magic signatures (for extensionless binaries)
        const MAGIC_PREFIXES: &[&[u8]] = &[
            b"\x7FELF",                       // Linux/Unix ELF executable / shared object
            &[0xFE, 0xED, 0xFA, 0xCE],        // Mach-O 32-bit BE
            &[0xFE, 0xED, 0xFA, 0xCF],        // Mach-O 64-bit BE
            &[0xCE, 0xFA, 0xED, 0xFE],        // Mach-O 32-bit LE
            &[0xCF, 0xFA, 0xED, 0xFE],        // Mach-O 64-bit LE
            &[0xCA, 0xFE, 0xBA, 0xBE],        // Mach-O Universal / Java class
            b"\0asm",                         // WebAssembly binary
            b"\x89PNG\r\n\x1A\n",             // PNG
            &[0xFF, 0xD8, 0xFF],              // JPEG
            b"GIF87a",                        // GIF87a
            b"GIF89a",                        // GIF89a
            b"PK\x03\x04",                    // ZIP / DOCX / JAR
            &[0x1F, 0x8B],                    // GZIP
            b"%PDF-",                         // PDF
            b"SQLite format 3\0",             // SQLite DB
        ];
        if MAGIC_PREFIXES.iter().any(|magic| bytes.starts_with(magic)) {
            return true;
        }
        // Git-style NUL-byte check across the first 8 KiB
        let sample_len = bytes.len().min(8192);
        bytes[..sample_len].contains(&0u8)
    }

    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref().to_path_buf();

        // Fast-path extension guard: reject known binary files before opening or allocating
        if Self::is_binary_extension(&path) {
            return Err(BinaryFileError::new(&path).into());
        }

        let mut file = File::open(&path)?;
        let disk_snapshot = file.metadata().ok().map(|m| DiskMetadataSnapshot::from_metadata(&m));
        let is_read_only = disk_snapshot.map(|s| s.read_only).unwrap_or(false);

        // Peek up to 8 KiB before reading the entire file so extensionless binaries (ELF/Mach-O)
        // are rejected early without loading large binary payloads into memory.
        let mut head = vec![0u8; 8192];
        let mut head_len = 0usize;
        while head_len < head.len() {
            let n = file.read(&mut head[head_len..])?;
            if n == 0 {
                break;
            }
            head_len += n;
        }
        head.truncate(head_len);

        if Self::is_binary_content(&head) {
            return Err(BinaryFileError::new(&path).into());
        }

        let mut bytes = head;
        file.read_to_end(&mut bytes)?;

        let (encoding, content) = Self::decode_bytes(&bytes);

        let line_ending = if content.contains("\r\n") {
            LineEnding::Crlf
        } else if content.contains('\r') {
            LineEnding::Cr
        } else {
            LineEnding::Lf
        };

        let rope = Rope::from_str(&content);
        let line_count = rope.len_lines().max(1);
        let mut editor = Self {
            id: next_editor_id(),
            rope,
            path: Some(path.clone()),
            encoding,
            line_ending,
            read_only: is_read_only,
            disk_snapshot,
            acknowledged_external_snapshot: None,
            pinned: false,
            vi_mode: crate::ViMode::Insert,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            saved_undo_len: 0,
            modified_since_save: false,
            next_undo_group_id: 1,
            active_undo_group: None,
            undo_group_depth: 0,
            typing_group: None,
            cursor: 0,
            selection_anchor: None,
            selection: None,
            scroll_row: 0,
            scroll_vrow: 0,
            scroll_col: 0,
            find_results: Vec::new(),
            current_match_idx: None,
            search_status: None,
            syntax_highlighter: None,
            line_states: vec![crate::syntax::LineState::Normal; line_count],
            line_tokens: vec![None; line_count],
            last_inline_find: None,
            marks: HashMap::new(),
            jump_origin: None,
        };

        let first_line = if editor.rope.len_lines() > 0 {
            Some(editor.rope.line(0).to_string())
        } else {
            None
        };
        if let Some(highlighter) = Self::detect_syntax_with_content(&path, first_line.as_deref()) {
            editor.update_syntax(Some(highlighter));
        }

        Ok(editor)
    }

    /// Reads and decodes a file from disk into a [`ReloadPayload`] without touching any UI state.
    ///
    /// Safe to execute on a background thread (`cx.background_executor()`).
    pub fn read_reload_payload(path: &Path) -> Result<ReloadPayload> {
        let mut file = File::open(path)?;
        let disk_snapshot = file.metadata().ok().map(|m| DiskMetadataSnapshot::from_metadata(&m));
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;

        if Self::is_binary_content(&bytes) {
            return Err(BinaryFileError::new(path).into());
        }

        let (encoding, content) = Self::decode_bytes(&bytes);
        let line_ending = if content.contains("\r\n") {
            LineEnding::Crlf
        } else if content.contains('\r') {
            LineEnding::Cr
        } else {
            LineEnding::Lf
        };

        Ok(ReloadPayload {
            content,
            encoding,
            line_ending,
            disk_snapshot,
        })
    }

    /// Reads and decodes a file from disk using an explicitly requested [`Encoding`] without
    /// touching any UI state. Safe to execute on a background thread (`cx.background_executor()`).
    pub fn read_reload_payload_with_encoding(
        path: &Path,
        encoding: Encoding,
    ) -> Result<ReloadPayload> {
        let mut file = File::open(path)?;
        let disk_snapshot = file
            .metadata()
            .ok()
            .map(|m| DiskMetadataSnapshot::from_metadata(&m));
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;

        // Explicitly requested UTF-16 LE/BE may lack a BOM and legitimately contain NUL bytes.
        if !matches!(encoding, Encoding::Utf16Le | Encoding::Utf16Be)
            && Self::is_binary_content(&bytes)
        {
            return Err(BinaryFileError::new(path).into());
        }

        let content = Self::decode_bytes_with_encoding(&bytes, encoding);
        let line_ending = if content.contains("\r\n") {
            LineEnding::Crlf
        } else if content.contains('\r') {
            LineEnding::Cr
        } else {
            LineEnding::Lf
        };

        Ok(ReloadPayload {
            content,
            encoding,
            line_ending,
            disk_snapshot,
        })
    }

    /// Applies a pre-decoded [`ReloadPayload`] to this editor on the UI/caller thread,
    /// refreshing syntax caches, disk metadata snapshot, and `read_only` status while clamping
    /// the cursor into bounds.
    pub fn apply_reload_payload(&mut self, payload: ReloadPayload) {
        self.rope = Rope::from_str(&payload.content);
        self.encoding = payload.encoding;
        self.line_ending = payload.line_ending;
        self.disk_snapshot = payload.disk_snapshot;
        self.acknowledged_external_snapshot = None;
        if let Some(snap) = payload.disk_snapshot {
            self.read_only = snap.read_only;
        }
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.saved_undo_len = 0;
        self.modified_since_save = false;
        self.typing_group = None;
        self.cursor = self.cursor.min(self.rope.len_chars());
        self.selection_anchor = None;
        self.selection = None;
        self.find_results.clear();
        self.current_match_idx = None;

        let line_count = self.line_count();
        self.line_states = vec![crate::syntax::LineState::Normal; line_count];
        self.line_tokens = vec![None; line_count];
        self.update_line_states(0, line_count);

        if self.syntax_highlighter.is_none() {
            if let Some(path) = self.path.clone() {
                let first_line = if self.rope.len_lines() > 0 {
                    Some(self.rope.line(0).to_string())
                } else {
                    None
                };
                if let Some(highlighter) = Self::detect_syntax_with_content(&path, first_line.as_deref()) {
                    self.update_syntax(Some(highlighter));
                }
            }
        }
    }

    pub fn reload_from_disk(&mut self) -> Result<()> {
        let path = self.path.clone().ok_or_else(|| anyhow::anyhow!("Buffer has no associated file path"))?;
        let payload = Self::read_reload_payload(&path)?;
        self.apply_reload_payload(payload);
        Ok(())
    }

    /// Pure classification helper for external file modifications (headless unit-testable).
    ///
    /// When `acknowledged` is `Some(ack)` (passive focus checks), a disk snapshot matching `ack`
    /// is treated as `Unchanged` so Zee does not repeatedly prompt for the same external edit.
    /// Pre-save conflict checks pass `acknowledged = None` so `Cmd+S` always warns before
    /// overwriting a diverged file on disk.
    pub fn classify_external_change(
        baseline: Option<DiskMetadataSnapshot>,
        acknowledged: Option<DiskMetadataSnapshot>,
        current: std::result::Result<DiskMetadataSnapshot, std::io::ErrorKind>,
    ) -> ExternalChangeStatus {
        let Some(base) = baseline else {
            return ExternalChangeStatus::NoBackingFile;
        };
        match current {
            Ok(disk) => {
                if base.same_disk_version(&disk) {
                    ExternalChangeStatus::Unchanged
                } else if acknowledged.map(|ack| ack.same_disk_version(&disk)).unwrap_or(false) {
                    ExternalChangeStatus::Unchanged
                } else {
                    ExternalChangeStatus::Modified(disk)
                }
            }
            Err(std::io::ErrorKind::NotFound) => ExternalChangeStatus::Deleted,
            Err(_) => ExternalChangeStatus::Unchanged,
        }
    }

    /// Background-safe disk metadata probe for external change detection.
    pub fn check_external_change_on_disk(
        path: &Path,
        baseline: Option<DiskMetadataSnapshot>,
        acknowledged: Option<DiskMetadataSnapshot>,
    ) -> ExternalChangeStatus {
        let current = DiskMetadataSnapshot::from_path(path).map_err(|e| e.kind());
        Self::classify_external_change(baseline, acknowledged, current)
    }

    /// Checks whether this editor's backing file has changed on disk.
    ///
    /// Pass `ignore_acknowledged = true` before saving to always catch conflicts even if the
    /// user previously clicked "Keep Local Changes" on focus regain.
    pub fn detect_external_change(&self, ignore_acknowledged: bool) -> ExternalChangeStatus {
        let Some(path) = self.path.as_deref() else {
            return ExternalChangeStatus::NoBackingFile;
        };
        let ack = if ignore_acknowledged {
            None
        } else {
            self.acknowledged_external_snapshot
        };
        Self::check_external_change_on_disk(path, self.disk_snapshot, ack)
    }

    /// Updates the editor's recorded on-disk metadata after a successful write or permission sync.
    pub fn update_disk_snapshot(&mut self, snapshot: Option<DiskMetadataSnapshot>) {
        self.disk_snapshot = snapshot;
        self.acknowledged_external_snapshot = None;
        if let Some(snap) = snapshot {
            self.read_only = snap.read_only;
        }
    }

    pub fn detect_syntax(path: &Path) -> Option<crate::syntax::SyntaxHighlighter> {
        Self::detect_syntax_with_content(path, None)
    }

    pub fn detect_syntax_with_content(path: &Path, content: Option<&str>) -> Option<crate::syntax::SyntaxHighlighter> {
        let syntax_defs = crate::syntax::SyntaxDefinition::load_all();

        // 1. Check file extension (e.g. .sh, .bash, .py, .rs)
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if let Some(def) = syntax_defs.iter().find(|s| s.meta.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext))) {
                if let Ok(hl) = crate::syntax::SyntaxHighlighter::new(def.clone()) {
                    return Some(hl);
                }
            }
        }

        // 2. Check filename without leading dot (e.g. .bashrc -> bashrc, .zshrc -> zshrc)
        if let Some(file_name) = path.file_name().and_then(|f| f.to_str()) {
            let clean_name = file_name.trim_start_matches('.');
            if let Some(def) = syntax_defs.iter().find(|s| s.meta.extensions.iter().any(|e| e.eq_ignore_ascii_case(clean_name))) {
                if let Ok(hl) = crate::syntax::SyntaxHighlighter::new(def.clone()) {
                    return Some(hl);
                }
            }
        }

        // 3. Check Shebang from content first line
        if let Some(first_line) = content.and_then(|c| c.lines().next()) {
            if first_line.starts_with("#!") {
                let lower = first_line.to_lowercase();
                let matched_name = if lower.contains("bash") || lower.contains("/sh") || lower.contains("zsh") {
                    Some("Shell")
                } else if lower.contains("python") {
                    Some("Python")
                } else if lower.contains("node") || lower.contains("deno") || lower.contains("bun") {
                    Some("JavaScript")
                } else if lower.contains("ruby") {
                    Some("Ruby")
                } else if lower.contains("elixir") {
                    Some("Elixir")
                } else if lower.contains("lua") {
                    Some("Lua")
                } else if lower.contains("perl") {
                    Some("Perl")
                } else if lower.contains("php") {
                    Some("PHP")
                } else {
                    None
                };

                if let Some(name) = matched_name {
                    if let Some(def) = syntax_defs.iter().find(|s| s.meta.name.eq_ignore_ascii_case(name)) {
                        if let Ok(hl) = crate::syntax::SyntaxHighlighter::new(def.clone()) {
                            return Some(hl);
                        }
                    }
                }
            }
        }

        None
    }

    pub fn update_syntax(&mut self, highlighter: Option<crate::syntax::SyntaxHighlighter>) {
        self.syntax_highlighter = highlighter;
        self.line_states.fill(crate::syntax::LineState::Normal);
        self.line_tokens.fill(None);
        self.update_line_states(0, self.rope.len_lines());
    }

    pub fn highlight_line(&mut self, line_idx: usize) -> Vec<crate::syntax::TokenSpan> {
        if line_idx >= self.line_count() {
            return vec![];
        }
        if let Some(tokens) = self.line_tokens.get(line_idx).and_then(|t| t.as_ref()) {
            return tokens.clone();
        }

        if let Some(ref highlighter) = self.syntax_highlighter {
            let state = self
                .line_states
                .get(line_idx)
                .copied()
                .unwrap_or(crate::syntax::LineState::Normal);
            let text = self.rope.line(line_idx).to_string();
            let tokens = highlighter.highlight_line(&text, state);
            if line_idx < self.line_tokens.len() {
                self.line_tokens[line_idx] = Some(tokens.clone());
            }
            tokens
        } else {
            vec![]
        }
    }

    /// Shifts cached `line_states` and `line_tokens` entries after an edit changes the rope's line count,
    /// keeping unaffected lines below the edit aligned with their new rope indices.
    fn adjust_line_cache_for_edit(&mut self, old_line_start: usize, old_line_count: usize) {
        let new_line_count = self.rope.len_lines();
        if self.line_states.len() != old_line_count {
            self.line_states.resize(old_line_count, crate::syntax::LineState::Normal);
        }
        if self.line_tokens.len() != old_line_count {
            self.line_tokens.resize(old_line_count, None);
        }

        if new_line_count > old_line_count {
            let added = new_line_count - old_line_count;
            let insert_idx = (old_line_start + 1).min(self.line_states.len());
            self.line_states.splice(
                insert_idx..insert_idx,
                std::iter::repeat(crate::syntax::LineState::Normal).take(added),
            );
            self.line_tokens.splice(
                insert_idx..insert_idx,
                std::iter::repeat(None).take(added),
            );
        } else if new_line_count < old_line_count {
            let removed = old_line_count - new_line_count;
            let remove_start = (old_line_start + 1).min(self.line_states.len());
            let remove_end = (remove_start + removed).min(self.line_states.len());
            self.line_states.drain(remove_start..remove_end);
            self.line_tokens.drain(remove_start..remove_end);
            self.line_states.truncate(new_line_count);
            self.line_tokens.truncate(new_line_count);
        }
    }

    fn update_line_states(&mut self, from_line: usize, dirty_to_line: usize) {
        let line_count = self.rope.len_lines();
        if self.line_states.len() != line_count {
            self.line_states.resize(line_count, crate::syntax::LineState::Normal);
        }
        if self.line_tokens.len() != line_count {
            self.line_tokens.resize(line_count, None);
        }
        if line_count == 0 || from_line >= line_count {
            return;
        }

        let dirty_to_line = dirty_to_line.min(line_count);
        let mut affected_range = from_line..dirty_to_line;

        if let Some(ref highlighter) = self.syntax_highlighter {
            let mut current_state = if from_line == 0 {
                crate::syntax::LineState::Normal
            } else {
                // State at the START of `from_line` depends only on lines before `from_line`.
                self.line_states[from_line]
            };

            for i in from_line..line_count {
                let old_state = self.line_states[i];
                self.line_states[i] = current_state;

                let text = self.rope.line(i).to_string();
                let next_state = highlighter.next_line_state(&text, current_state);

                if i >= dirty_to_line
                    && i + 1 < line_count
                    && next_state == self.line_states[i + 1]
                    && current_state == old_state
                    && self.line_tokens[i].is_some()
                    && self.line_tokens[i + 1].is_some()
                {
                    // State stabilized and subsequent lines already have valid cached tokens
                    affected_range.end = i + 1;
                    break;
                }

                current_state = next_state;
                if i == line_count - 1 {
                    affected_range.end = line_count;
                }
            }

            // Parallel highlighting for the affected range using rayon
            use rayon::prelude::*;
            let highlighter_ref = highlighter;
            let lines: Vec<String> = (affected_range.start..affected_range.end)
                .map(|i| self.rope.line(i).to_string())
                .collect();
            let states: Vec<crate::syntax::LineState> = (affected_range.start..affected_range.end)
                .map(|i| self.line_states[i])
                .collect();

            let new_tokens: Vec<Vec<crate::syntax::TokenSpan>> = lines.par_iter().zip(states.par_iter())
                .map(|(line, state)| highlighter_ref.highlight_line(line, *state))
                .collect();

            for (i, tokens) in (affected_range.start..affected_range.end).zip(new_tokens) {
                if i < self.line_tokens.len() {
                    self.line_tokens[i] = Some(tokens);
                }
            }
        }
    }

    pub fn compute_line_break_segments(line_str: &str) -> Vec<usize> {
        if line_str.is_empty() {
            return vec![0];
        }
        let mut byte_to_char = vec![0; line_str.len() + 1];
        let mut char_count = 0;
        for (byte_idx, _) in line_str.char_indices() {
            byte_to_char[byte_idx] = char_count;
            char_count += 1;
        }
        byte_to_char[line_str.len()] = char_count;

        let mut breaks: Vec<usize> = unicode_linebreak::linebreaks(line_str)
            .map(|(b, _)| byte_to_char[b])
            .collect();
        if breaks.last() != Some(&char_count) {
            breaks.push(char_count);
        }
        breaks
    }

    #[allow(clippy::single_range_in_vec_init)]
    pub fn wrap_line(&self, line_idx: usize, width: usize, tab_size: usize) -> Vec<Range<usize>> {
        let tab_size = tab_size.max(1);
        if width == 0 { return vec![0..self.line(line_idx).len_chars()]; }
        let line = self.line(line_idx);

        let mut len_without_newline = line.len_chars();
        while len_without_newline > 0 {
            let c = line.char(len_without_newline - 1);
            if c == '\n' || c == '\r' {
                len_without_newline -= 1;
            } else {
                break;
            }
        }

        if len_without_newline == 0 {
            return vec![0..0];
        }

        let line_str: String = line.chars().take(len_without_newline).collect();
        let breaks = Self::compute_line_break_segments(&line_str);
        let chars: Vec<char> = line_str.chars().collect();

        use unicode_width::UnicodeWidthChar;

        let mut result = Vec::new();
        let mut line_start = 0;
        let mut cur_width = 0;
        let mut seg_start = 0;

        for seg_end in breaks {
            if seg_end <= seg_start {
                continue;
            }

            // Simulate adding segment `seg_start..seg_end` to current line
            let mut simulated_width = cur_width;
            for &c in &chars[seg_start..seg_end] {
                let w = if c == '\t' {
                    tab_size - (simulated_width % tab_size)
                } else {
                    c.width().unwrap_or(0)
                };
                simulated_width += w;
            }

            if simulated_width <= width {
                cur_width = simulated_width;
            } else {
                // If the current line already has content, wrap before this segment
                if seg_start > line_start {
                    result.push(line_start..seg_start);
                    line_start = seg_start;
                    cur_width = 0;
                }

                // Check if segment fits on a fresh line
                let mut fresh_width = 0;
                for &c in &chars[seg_start..seg_end] {
                    let w = if c == '\t' {
                        tab_size - (fresh_width % tab_size)
                    } else {
                        c.width().unwrap_or(0)
                    };
                    fresh_width += w;
                }

                if fresh_width <= width {
                    cur_width = fresh_width;
                } else {
                    // Segment itself is longer than width: fallback to character-by-character wrap
                    for (offset, &c) in chars[seg_start..seg_end].iter().enumerate() {
                        let idx = seg_start + offset;
                        let w = if c == '\t' {
                            tab_size - (cur_width % tab_size)
                        } else {
                            c.width().unwrap_or(0)
                        };

                        if cur_width + w > width && idx > line_start {
                            result.push(line_start..idx);
                            line_start = idx;
                            cur_width = 0;
                            let w_recomputed = if c == '\t' {
                                tab_size - (cur_width % tab_size)
                            } else {
                                c.width().unwrap_or(0)
                            };
                            cur_width += w_recomputed;
                        } else {
                            cur_width += w;
                        }
                    }
                }
            }

            seg_start = seg_end;
        }

        if line_start < len_without_newline {
            result.push(line_start..len_without_newline);
        } else if result.is_empty() {
            result.push(0..len_without_newline);
        }

        result
    }

    pub fn get_visual_col(&self, line_idx: usize, char_offset: usize, range: &Range<usize>, tab_size: usize) -> usize {
        let tab_size = tab_size.max(1);
        let line = self.rope.line(line_idx);
        let mut visual_x = 0;
        use unicode_width::UnicodeWidthChar;

        for (i, c) in line.chars().enumerate() {
            if i < range.start { continue; }
            if i >= char_offset { break; }
            if c == '\t' {
                visual_x += tab_size - (visual_x % tab_size);
            } else {
                visual_x += c.width().unwrap_or(0);
            }
        }
        visual_x
    }

    pub fn get_char_at_vcol(&self, line_idx: usize, range: Range<usize>, target_vcol: usize, tab_size: usize) -> usize {
        let tab_size = tab_size.max(1);
        let line = self.rope.line(line_idx);
        let mut visual_x = 0;
        let mut char_idx = self.rope.line_to_char(line_idx) + range.start;
        use unicode_width::UnicodeWidthChar;

        for (i, c) in line.chars().enumerate() {
            if i < range.start { continue; }
            if i >= range.end { break; }
            
            let char_w = if c == '\t' {
                tab_size - (visual_x % tab_size)
            } else {
                c.width().unwrap_or(0)
            };

            if visual_x + char_w > target_vcol {
                return char_idx;
            }

            visual_x += char_w;
            char_idx += 1;
            
            if c == '\n' || c == '\r' {
                return char_idx.saturating_sub(1);
            }
        }
        char_idx.saturating_sub(if range.end > range.start && self.is_line_ending(line.char(range.end - 1)) { 1 } else { 0 })
    }

    #[allow(clippy::single_range_in_vec_init)]
    pub fn wrap_line_px(
        &self,
        line_idx: usize,
        max_width_px: f32,
        ascii_width_px: f32,
        cjk_width_px: f32,
        tab_size: usize,
    ) -> Vec<Range<usize>> {
        if max_width_px <= 0.0 || ascii_width_px <= 0.0 {
            return vec![0..self.line(line_idx).len_chars()];
        }
        let line = self.line(line_idx);

        let mut len_without_newline = line.len_chars();
        while len_without_newline > 0 {
            let c = line.char(len_without_newline - 1);
            if c == '\n' || c == '\r' {
                len_without_newline -= 1;
            } else {
                break;
            }
        }

        if len_without_newline == 0 {
            return vec![0..0];
        }

        let line_str: String = line.chars().take(len_without_newline).collect();
        let breaks = Self::compute_line_break_segments(&line_str);
        let chars: Vec<char> = line_str.chars().collect();

        use unicode_width::UnicodeWidthChar;

        let tab_width_px = (tab_size.max(1) as f32 * ascii_width_px).max(1.0);
        let char_px_fn = |c: char, cur_px: f32| -> f32 {
            if c == '\t' {
                let col_px = cur_px % tab_width_px;
                tab_width_px - col_px
            } else if c.width() == Some(2) {
                cjk_width_px
            } else if c.width() == Some(0) {
                0.0
            } else {
                ascii_width_px
            }
        };

        let mut result = Vec::new();
        let mut line_start = 0;
        let mut cur_px = 0.0;
        let mut seg_start = 0;

        for seg_end in breaks {
            if seg_end <= seg_start {
                continue;
            }

            // Simulate adding segment `seg_start..seg_end` to current line
            let mut simulated_px = cur_px;
            for &c in &chars[seg_start..seg_end] {
                simulated_px += char_px_fn(c, simulated_px);
            }

            if simulated_px <= max_width_px + 0.01 {
                cur_px = simulated_px;
            } else {
                // If the current line already has content, wrap before this segment
                if seg_start > line_start {
                    result.push(line_start..seg_start);
                    line_start = seg_start;
                    cur_px = 0.0;
                }

                // Check if segment fits on a fresh line
                let mut fresh_px = 0.0;
                for &c in &chars[seg_start..seg_end] {
                    fresh_px += char_px_fn(c, fresh_px);
                }

                if fresh_px <= max_width_px + 0.01 {
                    cur_px = fresh_px;
                } else {
                    // Segment itself is longer than max_width_px: fallback to character-by-character wrap
                    for (offset, &c) in chars[seg_start..seg_end].iter().enumerate() {
                        let idx = seg_start + offset;
                        let px = char_px_fn(c, cur_px);

                        if cur_px + px > max_width_px + 0.01 && idx > line_start {
                            result.push(line_start..idx);
                            line_start = idx;
                            cur_px = 0.0;
                            let px_recomputed = char_px_fn(c, cur_px);
                            cur_px += px_recomputed;
                        } else {
                            cur_px += px;
                        }
                    }
                }
            }

            seg_start = seg_end;
        }

        if line_start < len_without_newline {
            result.push(line_start..len_without_newline);
        } else if result.is_empty() {
            result.push(0..len_without_newline);
        }

        result
    }

    pub fn get_visual_px(
        &self,
        line_idx: usize,
        char_offset: usize,
        range: &Range<usize>,
        ascii_width_px: f32,
        cjk_width_px: f32,
        tab_size: usize,
    ) -> f32 {
        let line = self.rope.line(line_idx);
        let mut visual_x = 0.0;
        let tab_width_px = (tab_size.max(1) as f32 * ascii_width_px).max(1.0);
        use unicode_width::UnicodeWidthChar;

        for (i, c) in line.chars().enumerate() {
            if i < range.start {
                continue;
            }
            if i >= char_offset {
                break;
            }
            let char_px = if c == '\t' {
                let col_px = visual_x % tab_width_px;
                tab_width_px - col_px
            } else if c.width() == Some(2) {
                cjk_width_px
            } else if c.width() == Some(0) {
                0.0
            } else {
                ascii_width_px
            };
            visual_x += char_px;
        }
        visual_x
    }

    pub fn get_char_at_v_px(
        &self,
        line_idx: usize,
        range: Range<usize>,
        target_x: f32,
        ascii_width_px: f32,
        cjk_width_px: f32,
        tab_size: usize,
    ) -> usize {
        let line = self.rope.line(line_idx);
        let mut visual_x = 0.0;
        let mut char_idx = self.rope.line_to_char(line_idx) + range.start;
        let tab_width_px = (tab_size.max(1) as f32 * ascii_width_px).max(1.0);
        use unicode_width::UnicodeWidthChar;

        for (i, c) in line.chars().enumerate() {
            if i < range.start {
                continue;
            }
            if i >= range.end {
                break;
            }

            let char_px = if c == '\t' {
                let col_px = visual_x % tab_width_px;
                tab_width_px - col_px
            } else if c.width() == Some(2) {
                cjk_width_px
            } else if c.width() == Some(0) {
                0.0
            } else {
                ascii_width_px
            };

            if visual_x + char_px / 2.0 > target_x {
                return char_idx;
            }

            visual_x += char_px;
            char_idx += 1;

            if c == '\n' || c == '\r' {
                return char_idx.saturating_sub(1);
            }
        }
        char_idx.saturating_sub(if range.end > range.start && self.is_line_ending(line.char(range.end - 1)) { 1 } else { 0 })
    }

    pub fn ensure_cursor_visible(&mut self, visible_lines: usize, visible_cols: usize, word_wrap: bool) {
        let visible_lines = visible_lines.max(1);
        let visible_cols = visible_cols.max(1);
        let line_count = self.line_count();
        if line_count == 0 {
            self.scroll_row = 0;
            self.scroll_col = 0;
            self.scroll_vrow = 0;
            return;
        }
        self.cursor = self.cursor.min(self.rope.len_chars());
        self.scroll_row = self.scroll_row.min(line_count.saturating_sub(1));

        let (cursor_line, cursor_vcol) = self.char_to_visual_col(self.cursor, 4);
        if cursor_line < self.scroll_row {
            self.scroll_row = cursor_line;
        } else if cursor_line >= self.scroll_row + visible_lines {
            self.scroll_row = cursor_line.saturating_sub(visible_lines.saturating_sub(1));
        }

        if !word_wrap {
            if cursor_vcol < self.scroll_col {
                self.scroll_col = cursor_vcol;
            } else if cursor_vcol >= self.scroll_col + visible_cols {
                self.scroll_col = cursor_vcol.saturating_sub(visible_cols.saturating_sub(1));
            }
        } else {
            self.scroll_col = 0;
        }
    }

    /// Ensures the cursor (and optionally a highlighted range such as a search match)
    /// is visible within a viewport described by pixel/character metrics.
    ///
    /// When `word_wrap` is enabled, vertical visibility is computed in visual (wrapped)
    /// rows using `wrap_line_px`, matching GUI `EditorView::render_lines`.
    /// When `word_wrap` is disabled, horizontal visibility uses pixel-accurate visual
    /// columns (accounting for tabs and CJK widths) so matches on long or CJK lines
    /// scroll cleanly into view.
    ///
    /// When `center_if_offscreen` is true and the target line is outside the current
    /// viewport, the viewport is centered around the target line so matched text is
    /// clearly visible with surrounding context.
    #[allow(clippy::too_many_arguments)]
    pub fn ensure_cursor_visible_with_metrics(
        &mut self,
        visible_lines: usize,
        visible_cols: usize,
        word_wrap: bool,
        tab_size: usize,
        wrap_width_px: f32,
        ascii_width_px: f32,
        cjk_width_px: f32,
        visible_range: Option<Range<usize>>,
        center_if_offscreen: bool,
    ) {
        let visible_lines = visible_lines.max(1);
        let visible_cols = visible_cols.max(1);
        let tab_size = tab_size.max(1);
        let ascii_w = if ascii_width_px > 0.0 { ascii_width_px } else { 8.0 };
        let cjk_w = if cjk_width_px > 0.0 { cjk_width_px } else { ascii_w * 2.0 };

        let line_count = self.line_count();
        if line_count == 0 {
            self.scroll_row = 0;
            self.scroll_col = 0;
            self.scroll_vrow = 0;
            return;
        }

        self.cursor = self.cursor.min(self.rope.len_chars());
        let max_valid_line = line_count.saturating_sub(1);
        self.scroll_row = self.scroll_row.min(max_valid_line);

        let (cursor_line, cursor_col) = self.char_to_line_col(self.cursor);

        if !word_wrap {
            if cursor_line < self.scroll_row || cursor_line >= self.scroll_row + visible_lines {
                if center_if_offscreen {
                    let max_scroll = line_count.saturating_sub(visible_lines);
                    self.scroll_row = cursor_line.saturating_sub(visible_lines / 2).min(max_scroll);
                    if cursor_line < self.scroll_row {
                        self.scroll_row = cursor_line;
                    } else if cursor_line >= self.scroll_row + visible_lines {
                        self.scroll_row = cursor_line.saturating_sub(visible_lines - 1);
                    }
                } else if cursor_line < self.scroll_row {
                    self.scroll_row = cursor_line;
                } else {
                    self.scroll_row = cursor_line.saturating_sub(visible_lines - 1);
                }
            }
            self.scroll_vrow = 0;

            // Horizontal scroll using pixel-accurate visual columns
            let line_len = self.rope.line(cursor_line).len_chars();
            let full_range = 0..line_len;
            let start_px = self.get_visual_px(cursor_line, cursor_col, &full_range, ascii_w, cjk_w, tab_size);
            let start_col = (start_px / ascii_w).floor().max(0.0) as usize;

            let end_col = if let Some(ref range) = visible_range {
                let r_start = range.start.min(range.end).min(self.rope.len_chars());
                let r_end = range.start.max(range.end).min(self.rope.len_chars());
                let (end_line, end_char_col) = self.char_to_line_col(r_end);
                if end_line == cursor_line && r_end > r_start {
                    let end_px = self.get_visual_px(cursor_line, end_char_col, &full_range, ascii_w, cjk_w, tab_size);
                    ((end_px / ascii_w).ceil().max(0.0) as usize).max(start_col + 1)
                } else {
                    start_col + 1
                }
            } else {
                start_col + 1
            };

            if end_col > self.scroll_col + visible_cols {
                let desired_scroll = end_col.saturating_sub(visible_cols);
                self.scroll_col = desired_scroll.min(start_col);
            }
            if start_col < self.scroll_col {
                self.scroll_col = start_col;
            } else if start_col >= self.scroll_col + visible_cols {
                self.scroll_col = start_col.saturating_sub(visible_cols - 1);
            }
        } else {
            let cursor_wraps = self.wrap_line_px(cursor_line, wrap_width_px, ascii_w, cjk_w, tab_size);
            let wraps_len = cursor_wraps.len();
            let mut cursor_v_idx = 0usize;
            for (v_idx, r) in cursor_wraps.iter().enumerate() {
                if cursor_col >= r.start && (cursor_col < r.end || v_idx + 1 == wraps_len) {
                    cursor_v_idx = v_idx;
                    break;
                }
            }

            let is_offscreen = if cursor_line < self.scroll_row {
                true
            } else if cursor_line == self.scroll_row {
                cursor_v_idx < self.scroll_vrow || (cursor_v_idx - self.scroll_vrow) >= visible_lines
            } else {
                let mut v_offset = 0usize;
                for l in self.scroll_row..cursor_line {
                    let n = self.wrap_line_px(l, wrap_width_px, ascii_w, cjk_w, tab_size).len().max(1);
                    let visible_from_line = if l == self.scroll_row {
                        n.saturating_sub(self.scroll_vrow)
                    } else {
                        n
                    };
                    v_offset += visible_from_line;
                    if v_offset >= visible_lines {
                        break;
                    }
                }
                v_offset + cursor_v_idx >= visible_lines
            };

            if is_offscreen {
                let target_v_from_top = if center_if_offscreen {
                    visible_lines / 2
                } else if cursor_line < self.scroll_row
                    || (cursor_line == self.scroll_row && cursor_v_idx < self.scroll_vrow)
                {
                    0
                } else {
                    visible_lines.saturating_sub(1)
                };

                if cursor_v_idx >= target_v_from_top {
                    self.scroll_row = cursor_line;
                    self.scroll_vrow = cursor_v_idx - target_v_from_top;
                } else {
                    let mut used = cursor_v_idx;
                    let mut new_scroll_row = cursor_line;
                    let mut l = cursor_line;
                    while l > 0 {
                        l -= 1;
                        let n = self.wrap_line_px(l, wrap_width_px, ascii_w, cjk_w, tab_size).len().max(1);
                        if used + n <= target_v_from_top {
                            used += n;
                            new_scroll_row = l;
                        } else {
                            break;
                        }
                    }
                    self.scroll_row = new_scroll_row;
                    self.scroll_vrow = 0;
                }
            }

            self.scroll_col = 0;
        }
    }

    fn decode_bytes(bytes: &[u8]) -> (Encoding, String) {
        // Use encoding_rs for BOM detection
        if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
            let (content, _, _) = enc.decode(&bytes[bom_len..]);
            let encoding = if enc == UTF_8 {
                Encoding::Utf8Bom
            } else if enc == UTF_16LE {
                Encoding::Utf16Le
            } else if enc == UTF_16BE {
                Encoding::Utf16Be
            } else {
                Encoding::Utf8 // Should not happen with for_bom
            };
            return (encoding, content.into_owned());
        }

        // Try UTF-8 first
        let (res, _enc, malformed) = UTF_8.decode(bytes);
        if !malformed {
            return (Encoding::Utf8, res.into_owned());
        }

        // Japanese encodings are common, try them
        for enc in &[SHIFT_JIS, EUC_JP, ISO_2022_JP] {
            let (res, _, malformed) = enc.decode(bytes);
            if !malformed {
                let encoding = if *enc == SHIFT_JIS {
                    Encoding::ShiftJis
                } else if *enc == EUC_JP {
                    Encoding::EucJp
                } else {
                    Encoding::Iso2022Jp
                };
                return (encoding, res.into_owned());
            }
        }

        // Fallback to Latin-1 (which never fails for any byte sequence)
        let (res, _, _) = WINDOWS_1252.decode(bytes);
        (Encoding::Latin1, res.into_owned())
    }

    pub fn decode_bytes_with_encoding(bytes: &[u8], encoding: Encoding) -> String {
        match encoding {
            Encoding::Utf8 => UTF_8.decode_without_bom_handling(bytes).0.into_owned(),
            Encoding::Utf8Bom => {
                let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
                UTF_8.decode_without_bom_handling(slice).0.into_owned()
            }
            Encoding::Utf16Le => {
                let slice = bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes);
                UTF_16LE.decode_without_bom_handling(slice).0.into_owned()
            }
            Encoding::Utf16Be => {
                let slice = bytes.strip_prefix(&[0xFE, 0xFF]).unwrap_or(bytes);
                UTF_16BE.decode_without_bom_handling(slice).0.into_owned()
            }
            Encoding::ShiftJis => SHIFT_JIS.decode_without_bom_handling(bytes).0.into_owned(),
            Encoding::EucJp => EUC_JP.decode_without_bom_handling(bytes).0.into_owned(),
            Encoding::Iso2022Jp => ISO_2022_JP.decode_without_bom_handling(bytes).0.into_owned(),
            Encoding::Latin1 => WINDOWS_1252.decode_without_bom_handling(bytes).0.into_owned(),
        }
    }

    pub fn line(&self, idx: usize) -> ropey::RopeSlice<'_> {
        self.rope.line(idx)
    }

    pub fn is_modified(&self) -> bool {
        self.modified_since_save || self.undo_stack.len() != self.saved_undo_len
    }

    pub fn char_to_line_col(&self, pos: usize) -> (usize, usize) {
        let pos = pos.min(self.rope.len_chars());
        let line = self.rope.char_to_line(pos);
        let line_start = self.rope.line_to_char(line);
        (line, pos - line_start)
    }

    pub fn char_to_visual_col(&self, pos: usize, tab_size: usize) -> (usize, usize) {
        let (line, col) = self.char_to_line_col(pos);
        let line_len = if line < self.rope.len_lines() {
            self.rope.line(line).len_chars()
        } else {
            0
        };
        let vcol = self.get_visual_col(line, col, &(0..line_len), tab_size);
        (line, vcol)
    }

    pub fn line_col_to_char(&self, line: usize, col: usize) -> usize {
        if line >= self.rope.len_lines() {
            return self.rope.len_chars();
        }
        let line_start = self.rope.line_to_char(line);
        let line_len = self.rope.line(line).len_chars();
        
        // Don't allow cursor after line ending unless it's the last line without one
        let mut max_col = line_len;
        if line < self.rope.len_lines() - 1 || (line_len > 0 && self.is_line_ending(self.rope.char(line_start + line_len - 1))) {
            max_col = self.get_line_max_col(line);
        }
        
        line_start + col.min(max_col)
    }

    fn is_line_ending(&self, c: char) -> bool {
        c == '\n' || c == '\r'
    }

    pub fn get_line_max_col(&self, line: usize) -> usize {
        let line_start = self.rope.line_to_char(line);
        let line_len = self.rope.line(line).len_chars();
        let mut max_col = line_len;
        if max_col > 0 {
            let last = self.rope.char(line_start + max_col - 1);
            if last == '\n' || last == '\r' {
                max_col -= 1;
                if max_col > 0 {
                    let last2 = self.rope.char(line_start + max_col - 1);
                    if last2 == '\r' {
                        max_col -= 1;
                    }
                }
            }
        }
        max_col
    }

    pub fn move_cursor_left(&mut self, extend_selection: bool) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        if self.cursor > 0 {
            self.cursor -= 1;
            // Never stop between `\r` and `\n` of a CRLF sequence
            if self.cursor > 0
                && self.cursor < self.rope.len_chars()
                && self.rope.char(self.cursor) == '\n'
                && self.rope.char(self.cursor - 1) == '\r'
            {
                self.cursor -= 1;
            }
        }

        if extend_selection {
            self.update_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_cursor_right(&mut self, extend_selection: bool) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        let len = self.rope.len_chars();
        if self.cursor < len {
            self.cursor += 1;
            // Never stop between `\r` and `\n` of a CRLF sequence
            if self.cursor < len
                && self.rope.char(self.cursor) == '\n'
                && self.rope.char(self.cursor - 1) == '\r'
            {
                self.cursor += 1;
            }
        }

        if extend_selection {
            self.update_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_cursor_up(&mut self, extend_selection: bool) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        let (line, col) = self.char_to_line_col(self.cursor);
        if line > 0 {
            self.cursor = self.line_col_to_char(line - 1, col);
        }

        if extend_selection {
            self.update_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_cursor_down(&mut self, extend_selection: bool) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        let (line, col) = self.char_to_line_col(self.cursor);
        if line < self.rope.len_lines().saturating_sub(1) {
            self.cursor = self.line_col_to_char(line + 1, col);
        } else if line == self.rope.len_lines().saturating_sub(1) {
             // Already on last line, but might want to move to end of line if we're not there
             self.cursor = self.line_col_to_char(line, self.get_line_max_col(line));
        }

        if extend_selection {
            self.update_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_cursor_vup(&mut self, width: usize, tab_size: usize, extend_selection: bool) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        let (line, col) = self.char_to_line_col(self.cursor);
        let wraps = self.wrap_line(line, width, tab_size);
        
        let mut v_idx = 0;
        for (i, range) in wraps.iter().enumerate() {
            if col >= range.start && (col < range.end || (col == range.end && i == wraps.len() - 1)) {
                v_idx = i;
                break;
            }
        }

        let current_vcol = self.get_visual_col(line, col, &wraps[v_idx], tab_size);

        if v_idx > 0 {
            let target_range = &wraps[v_idx - 1];
            self.cursor = self.get_char_at_vcol(line, target_range.clone(), current_vcol, tab_size);
        } else if line > 0 {
            let prev_line = line - 1;
            let prev_wraps = self.wrap_line(prev_line, width, tab_size);
            let target_range = prev_wraps.last().unwrap();
            self.cursor = self.get_char_at_vcol(prev_line, target_range.clone(), current_vcol, tab_size);
        }

        if extend_selection {
            self.update_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_cursor_vdown(&mut self, width: usize, tab_size: usize, extend_selection: bool) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        let (line, col) = self.char_to_line_col(self.cursor);
        let wraps = self.wrap_line(line, width, tab_size);
        
        let mut v_idx = 0;
        for (i, range) in wraps.iter().enumerate() {
            if col >= range.start && (col < range.end || (col == range.end && i == wraps.len() - 1)) {
                v_idx = i;
                break;
            }
        }

        let current_vcol = self.get_visual_col(line, col, &wraps[v_idx], tab_size);

        if v_idx + 1 < wraps.len() {
            let target_range = &wraps[v_idx + 1];
            self.cursor = self.get_char_at_vcol(line, target_range.clone(), current_vcol, tab_size);
        } else if line + 1 < self.line_count() {
            let next_line = line + 1;
            let next_wraps = self.wrap_line(next_line, width, tab_size);
            let target_range = &next_wraps[0];
            self.cursor = self.get_char_at_vcol(next_line, target_range.clone(), current_vcol, tab_size);
        } else if line == self.line_count().saturating_sub(1) {
            let target_range = wraps.last().unwrap();
            self.cursor = self.line_col_to_char(line, target_range.end);
        }

        if extend_selection {
            self.update_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_cursor_vup_px(
        &mut self,
        max_width_px: f32,
        ascii_width_px: f32,
        cjk_width_px: f32,
        tab_size: usize,
        extend_selection: bool,
    ) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        let (line, col) = self.char_to_line_col(self.cursor);
        let wraps = self.wrap_line_px(line, max_width_px, ascii_width_px, cjk_width_px, tab_size);
        
        let mut v_idx = 0;
        for (i, range) in wraps.iter().enumerate() {
            if col >= range.start && (col < range.end || (col == range.end && i == wraps.len() - 1)) {
                v_idx = i;
                break;
            }
        }

        let current_v_x = self.get_visual_px(line, col, &wraps[v_idx], ascii_width_px, cjk_width_px, tab_size);

        if v_idx > 0 {
            let target_range = &wraps[v_idx - 1];
            self.cursor = self.get_char_at_v_px(line, target_range.clone(), current_v_x, ascii_width_px, cjk_width_px, tab_size);
        } else if line > 0 {
            let prev_line = line - 1;
            let prev_wraps = self.wrap_line_px(prev_line, max_width_px, ascii_width_px, cjk_width_px, tab_size);
            let target_range = prev_wraps.last().unwrap();
            self.cursor = self.get_char_at_v_px(prev_line, target_range.clone(), current_v_x, ascii_width_px, cjk_width_px, tab_size);
        }

        if extend_selection {
            self.update_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_cursor_vdown_px(
        &mut self,
        max_width_px: f32,
        ascii_width_px: f32,
        cjk_width_px: f32,
        tab_size: usize,
        extend_selection: bool,
    ) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        let (line, col) = self.char_to_line_col(self.cursor);
        let wraps = self.wrap_line_px(line, max_width_px, ascii_width_px, cjk_width_px, tab_size);
        
        let mut v_idx = 0;
        for (i, range) in wraps.iter().enumerate() {
            if col >= range.start && (col < range.end || (col == range.end && i == wraps.len() - 1)) {
                v_idx = i;
                break;
            }
        }

        let current_v_x = self.get_visual_px(line, col, &wraps[v_idx], ascii_width_px, cjk_width_px, tab_size);

        if v_idx + 1 < wraps.len() {
            let target_range = &wraps[v_idx + 1];
            self.cursor = self.get_char_at_v_px(line, target_range.clone(), current_v_x, ascii_width_px, cjk_width_px, tab_size);
        } else if line + 1 < self.line_count() {
            let next_line = line + 1;
            let next_wraps = self.wrap_line_px(next_line, max_width_px, ascii_width_px, cjk_width_px, tab_size);
            let target_range = &next_wraps[0];
            self.cursor = self.get_char_at_v_px(next_line, target_range.clone(), current_v_x, ascii_width_px, cjk_width_px, tab_size);
        } else if line == self.line_count().saturating_sub(1) {
            let target_range = wraps.last().unwrap();
            self.cursor = self.line_col_to_char(line, target_range.end);
        }

        if extend_selection {
            self.update_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_cursor_home(&mut self, extend_selection: bool) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        let line = self.rope.char_to_line(self.cursor);
        self.cursor = self.rope.line_to_char(line);

        if extend_selection {
            self.update_selection();
        }
    }

    pub fn move_cursor_end(&mut self, extend_selection: bool) {
        if extend_selection {
            self.ensure_selection();
        } else {
            self.selection = None;
            self.selection_anchor = None;
        }

        let line = self.rope.char_to_line(self.cursor);
        self.cursor = self.line_col_to_char(line, self.get_line_max_col(line));

        if extend_selection {
            self.update_selection();
        }
    }

    pub fn move_word_forward(&mut self, extend_selection: bool) {
        if extend_selection { self.ensure_selection(); } else { self.selection = None; self.selection_anchor = None; }
        let mut pos = self.cursor;
        let len = self.rope.len_chars();
        if pos >= len { return; }

        let is_word_char = |c: char| c.is_alphanumeric() || c == '_';
        let start_char = self.rope.char(pos);
        
        if is_word_char(start_char) {
            while pos < len && is_word_char(self.rope.char(pos)) { pos += 1; }
        } else if !start_char.is_whitespace() {
            while pos < len && !is_word_char(self.rope.char(pos)) && !self.rope.char(pos).is_whitespace() { pos += 1; }
        }
        while pos < len && self.rope.char(pos).is_whitespace() { pos += 1; }
        
        self.cursor = pos;
        if extend_selection { self.update_selection(); }
    }

    pub fn move_word_backward(&mut self, extend_selection: bool) {
        if extend_selection { self.ensure_selection(); } else { self.selection = None; self.selection_anchor = None; }
        let mut pos = self.cursor;
        if pos == 0 { return; }

        let is_word_char = |c: char| c.is_alphanumeric() || c == '_';
        
        // Skip leading whitespace
        while pos > 0 && self.rope.char(pos - 1).is_whitespace() { pos -= 1; }
        if pos == 0 {
            self.cursor = 0;
            if extend_selection { self.update_selection(); }
            return;
        }

        let start_char = self.rope.char(pos - 1);
        if is_word_char(start_char) {
            while pos > 0 && is_word_char(self.rope.char(pos - 1)) { pos -= 1; }
        } else {
            while pos > 0 && !is_word_char(self.rope.char(pos - 1)) && !self.rope.char(pos - 1).is_whitespace() { pos -= 1; }
        }
        
        self.cursor = pos;
        if extend_selection { self.update_selection(); }
    }

    pub fn move_word_end(&mut self, extend_selection: bool) {
        if extend_selection { self.ensure_selection(); } else { self.selection = None; self.selection_anchor = None; }
        let mut pos = self.cursor;
        let len = self.rope.len_chars();
        if pos >= len.saturating_sub(1) { return; }

        let is_word_char = |c: char| c.is_alphanumeric() || c == '_';
        
        // Move to next char if we're at the start of current word
        pos += 1;
        while pos < len && self.rope.char(pos).is_whitespace() { pos += 1; }
        if pos >= len {
            self.cursor = len.saturating_sub(1);
            if extend_selection { self.update_selection(); }
            return;
        }

        let start_char = self.rope.char(pos);
        if is_word_char(start_char) {
            while pos < len - 1 && is_word_char(self.rope.char(pos + 1)) { pos += 1; }
        } else {
            while pos < len - 1 && !is_word_char(self.rope.char(pos + 1)) && !self.rope.char(pos + 1).is_whitespace() { pos += 1; }
        }
        
        self.cursor = pos;
        if extend_selection { self.update_selection(); }
    }

    pub fn move_bigword_forward(&mut self, extend_selection: bool) {
        if extend_selection { self.ensure_selection(); } else { self.selection = None; self.selection_anchor = None; }
        let mut pos = self.cursor;
        let len = self.rope.len_chars();
        if pos >= len { return; }

        while pos < len && !self.rope.char(pos).is_whitespace() { pos += 1; }
        while pos < len && self.rope.char(pos).is_whitespace() { pos += 1; }

        self.cursor = pos;
        if extend_selection { self.update_selection(); }
    }

    pub fn move_bigword_backward(&mut self, extend_selection: bool) {
        if extend_selection { self.ensure_selection(); } else { self.selection = None; self.selection_anchor = None; }
        let mut pos = self.cursor;
        if pos == 0 { return; }

        while pos > 0 && self.rope.char(pos - 1).is_whitespace() { pos -= 1; }
        while pos > 0 && !self.rope.char(pos - 1).is_whitespace() { pos -= 1; }

        self.cursor = pos;
        if extend_selection { self.update_selection(); }
    }

    pub fn move_bigword_end(&mut self, extend_selection: bool) {
        if extend_selection { self.ensure_selection(); } else { self.selection = None; self.selection_anchor = None; }
        let mut pos = self.cursor;
        let len = self.rope.len_chars();
        if pos >= len.saturating_sub(1) { return; }

        pos += 1;
        while pos < len && self.rope.char(pos).is_whitespace() { pos += 1; }
        if pos >= len {
            self.cursor = len.saturating_sub(1);
            if extend_selection { self.update_selection(); }
            return;
        }
        while pos < len - 1 && !self.rope.char(pos + 1).is_whitespace() { pos += 1; }

        self.cursor = pos;
        if extend_selection { self.update_selection(); }
    }

    pub fn move_to_first_non_blank(&mut self, extend_selection: bool) {
        if self.rope.len_chars() == 0 { return; }
        let line = self.rope.char_to_line(self.cursor);
        let line_str = self.rope.line(line).to_string();
        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
        let target = self.line_col_to_char(line, indent);
        if extend_selection {
            self.ensure_selection();
            self.cursor = target;
            self.update_selection();
        } else {
            self.cursor = target;
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_to_next_line_non_blank(&mut self, extend_selection: bool) {
        if self.rope.len_chars() == 0 { return; }
        let line = self.rope.char_to_line(self.cursor);
        if line + 1 < self.line_count() {
            let next_line = line + 1;
            let line_str = self.rope.line(next_line).to_string();
            let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
            let target = self.line_col_to_char(next_line, indent);
            if extend_selection {
                self.ensure_selection();
                self.cursor = target;
                self.update_selection();
            } else {
                self.cursor = target;
                self.selection = None;
                self.selection_anchor = None;
            }
        }
    }

    pub fn move_to_prev_line_non_blank(&mut self, extend_selection: bool) {
        if self.rope.len_chars() == 0 { return; }
        let line = self.rope.char_to_line(self.cursor);
        if line > 0 {
            let prev_line = line - 1;
            let line_str = self.rope.line(prev_line).to_string();
            let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
            let target = self.line_col_to_char(prev_line, indent);
            if extend_selection {
                self.ensure_selection();
                self.cursor = target;
                self.update_selection();
            } else {
                self.cursor = target;
                self.selection = None;
                self.selection_anchor = None;
            }
        }
    }

    pub fn ensure_selection(&mut self) {
        if self.selection.is_none() || self.selection_anchor.is_none() {
            self.selection_anchor = Some(self.cursor);
            self.selection = Some(self.cursor..self.cursor);
        }
    }

    pub fn update_selection(&mut self) {
        if let Some(anchor) = self.selection_anchor {
            match self.vi_mode {
                crate::ViMode::VisualLine => {
                    let (anchor_line, _) = self.char_to_line_col(anchor);
                    let (cursor_line, _) = self.char_to_line_col(self.cursor);
                    let start_line = anchor_line.min(cursor_line);
                    let end_line = anchor_line.max(cursor_line);
                    let start_char = self.rope.line_to_char(start_line);
                    let end_char = if end_line + 1 < self.rope.len_lines() {
                        self.rope.line_to_char(end_line + 1)
                    } else {
                        self.rope.len_chars()
                    };
                    self.selection = Some(start_char..end_char);
                }
                _ => {
                    let start = anchor.min(self.cursor);
                    let end = anchor.max(self.cursor);
                    if start == end && self.vi_mode != crate::ViMode::Visual && self.vi_mode != crate::ViMode::VisualBlock {
                        self.selection = None;
                    } else {
                        self.selection = Some(start..end);
                    }
                }
            }
        }
    }

    pub fn get_visual_block_ranges(&self) -> Vec<Range<usize>> {
        if let Some(anchor) = self.selection_anchor {
            let (anchor_line, anchor_col) = self.char_to_line_col(anchor);
            let (cursor_line, cursor_col) = self.char_to_line_col(self.cursor);

            let start_line = anchor_line.min(cursor_line);
            let end_line = anchor_line.max(cursor_line);
            let min_col = anchor_col.min(cursor_col);
            let max_col = anchor_col.max(cursor_col);

            let mut ranges = Vec::new();
            for l in start_line..=end_line {
                if l >= self.rope.len_lines() { break; }
                let line_max_col = self.get_line_max_col(l);
                let l_start_col = min_col.min(line_max_col);
                let l_end_col = (max_col + 1).min(line_max_col); // inclusive of cursor column
                if l_start_col <= l_end_col {
                    let start_char = self.line_col_to_char(l, l_start_col);
                    let end_char = self.line_col_to_char(l, l_end_col);
                    ranges.push(start_char..end_char);
                }
            }
            ranges
        } else {
            vec![]
        }
    }

    pub fn get_visual_block_text(&self) -> String {
        let ranges = self.get_visual_block_ranges();
        let mut text = String::new();
        for (i, r) in ranges.into_iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            if !r.is_empty() {
                text.push_str(&self.rope.slice(r).to_string());
            }
        }
        text
    }

    pub fn delete_visual_block(&mut self) -> Option<EditDelta> {
        if self.read_only {
            return None;
        }
        let ranges = self.get_visual_block_ranges();
        if ranges.is_empty() { return None; }

        // Compute the top-left landing position BEFORE deleting because `this.delete()` clears
        // `self.selection_anchor` and mutates `self.cursor`.
        let landing_target = self.selection_anchor.map(|anchor| {
            let (anchor_line, anchor_col) = self.char_to_line_col(anchor);
            let (cursor_line, cursor_col) = self.char_to_line_col(self.cursor);
            (anchor_line.min(cursor_line), anchor_col.min(cursor_col))
        });

        let mut deleted_text = String::new();
        // Delete from bottom to top to preserve character offsets of earlier lines
        self.with_undo_group(|this| {
            for (i, r) in ranges.iter().rev().enumerate() {
                if i > 0 {
                    deleted_text.insert(0, '\n');
                }
                if !r.is_empty() {
                    let piece = this.rope.slice(r.clone()).to_string();
                    deleted_text.insert_str(0, &piece);
                    this.delete(r.clone());
                }
            }
        });

        if let Some((target_line, target_col)) = landing_target {
            self.cursor = self.line_col_to_char(target_line, target_col);
        }

        self.selection = None;
        self.selection_anchor = None;
        self.vi_mode = crate::ViMode::Normal;
        None
    }

    pub fn insert_visual_block(&mut self, text: &str, is_append: bool) {
        if self.read_only {
            return;
        }
        if let Some(anchor) = self.selection_anchor {
            let (anchor_line, anchor_col) = self.char_to_line_col(anchor);
            let (cursor_line, cursor_col) = self.char_to_line_col(self.cursor);
            let start_line = anchor_line.min(cursor_line);
            let end_line = anchor_line.max(cursor_line);
            let target_col = if is_append {
                anchor_col.max(cursor_col) + 1
            } else {
                anchor_col.min(cursor_col)
            };

            // Insert from bottom to top as a single undoable transaction
            self.with_undo_group(|this| {
                for l in (start_line..=end_line).rev() {
                    if l >= this.rope.len_lines() { continue; }
                    let line_max = this.get_line_max_col(l);
                    let col = target_col.min(line_max);
                    let char_pos = this.line_col_to_char(l, col);
                    this.insert(char_pos, text);
                }
            });

            self.cursor = self.line_col_to_char(start_line, target_col + text.chars().count());
            self.selection = None;
            self.selection_anchor = None;
            self.vi_mode = crate::ViMode::Normal;
        }
    }

    pub fn replace(&mut self, range: Range<usize>, text: &str) -> EditDelta {
        if self.read_only {
            return EditDelta {
                char_range: range.start..range.start,
                old_text: String::new(),
                new_text: String::new(),
                line_range: 0..0,
                group_id: 0,
            };
        }
        self.typing_group = None;
        let old_line_count = self.rope.len_lines();
        let old_line_start = self.rope.char_to_line(range.start);
        let old_text = self.rope.slice(range.clone()).to_string();
        
        self.rope.remove(range.clone());
        self.rope.insert(range.start, text);
        self.redo_stack.clear();

        let new_char_count = text.chars().count();
        let new_line_end = self.rope.char_to_line(range.start + new_char_count);
        self.adjust_line_cache_for_edit(old_line_start, old_line_count);
        self.update_line_states(old_line_start, new_line_end + 1);

        let delta = EditDelta {
            char_range: range.clone(),
            old_text,
            new_text: text.to_string(),
            line_range: old_line_start..new_line_end + 1,
            group_id: self.active_undo_group.unwrap_or(0),
        };

        self.push_undo(delta.clone());
        self.cursor = range.start + new_char_count;
        self.selection = None;
        self.selection_anchor = None;
        delta
    }

    pub fn transform_selection_or_buffer(&mut self, transform_fn: impl FnOnce(&str) -> String) {
        if self.read_only {
            return;
        }
        if let Some(range) = self.selection.clone() {
            if range.start < range.end {
                let text = self.rope.slice(range.clone()).to_string();
                let transformed = transform_fn(&text);
                if transformed != text {
                    self.replace(range.clone(), &transformed);
                    self.selection = Some(range.start..self.cursor);
                }
                return;
            }
        }
        // Transform entire buffer
        let text = self.rope.to_string();
        let transformed = transform_fn(&text);
        if transformed != text {
            self.replace(0..self.rope.len_chars(), &transformed);
            self.cursor = self.cursor.min(self.rope.len_chars());
        }
    }

    pub fn convert_tabs_to_spaces(&mut self, tab_size: usize) {
        let spaces = " ".repeat(tab_size.max(1));
        self.transform_selection_or_buffer(|text| text.replace('\t', &spaces));
    }

    pub fn convert_spaces_to_tabs(&mut self, tab_size: usize) {
        let spaces = " ".repeat(tab_size.max(1));
        self.transform_selection_or_buffer(|text| text.replace(&spaces, "\t"));
    }

    pub fn is_markdown_or_text(&self) -> bool {
        if let Some(ref h) = self.syntax_highlighter {
            let name = h.def.meta.name.to_lowercase();
            if name == "markdown" || name == "plain text" || name == "text" {
                return true;
            }
            return false;
        }
        if let Some(ref path) = self.path {
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                let ext_lower = ext.to_lowercase();
                return ext_lower == "md" || ext_lower == "markdown" || ext_lower == "txt" || ext_lower == "text";
            }
            return true;
        }
        true
    }

    pub fn insert_newline_with_auto_indent(&mut self, tab_size: usize, expand_tab: bool) {
        if self.read_only {
            return;
        }
        self.with_undo_group(|this| {
            this.insert_newline_with_auto_indent_inner(tab_size, expand_tab);
        });
    }

    fn insert_newline_with_auto_indent_inner(&mut self, tab_size: usize, expand_tab: bool) {
        if let Some(range) = self.selection.clone() {
            self.delete(range);
        }

        if self.rope.len_lines() == 0 {
            self.insert(self.cursor, "\n");
            return;
        }

        let cur_line_idx = self.rope.char_to_line(self.cursor);
        let line_start_char = self.rope.line_to_char(cur_line_idx);
        let cur_line_str = self.rope.line(cur_line_idx).to_string();
        let col = self.cursor.saturating_sub(line_start_char);

        let before_cursor: String = cur_line_str.chars().take(col).collect();
        let after_cursor: String = cur_line_str.chars().skip(col).collect();

        let base_indent: String = cur_line_str
            .chars()
            .take_while(|c| (*c == ' ' || *c == '\t') && *c != '\r' && *c != '\n')
            .collect();

        let one_indent_unit = if expand_tab {
            " ".repeat(tab_size.max(1))
        } else {
            "\t".to_string()
        };

        let trimmed_before = before_cursor.trim_end();
        let trimmed_after = after_cursor.trim_start();

        // Case 1: Cursor is between matching brackets: {} or () or []
        let is_bracket_pair = (trimmed_before.ends_with('{') && trimmed_after.starts_with('}'))
            || (trimmed_before.ends_with('(') && trimmed_after.starts_with(')'))
            || (trimmed_before.ends_with('[') && trimmed_after.starts_with(']'));

        if is_bracket_pair {
            let to_insert = format!("\n{}{}\n{}", base_indent, one_indent_unit, base_indent);
            self.insert(self.cursor, &to_insert);
            self.cursor = line_start_char + before_cursor.chars().count() + 1 + base_indent.chars().count() + one_indent_unit.chars().count();
            return;
        }

        // Case 2: Markdown bullet or numbered list auto-continuation
        if self.is_markdown_or_text() {
            let after_indent_before_cursor = if before_cursor.len() >= base_indent.len() {
                &before_cursor[base_indent.len()..]
            } else {
                ""
            };

            let bullet_opt = if after_indent_before_cursor.starts_with("* ") {
                Some("* ")
            } else if after_indent_before_cursor.starts_with("- ") {
                Some("- ")
            } else if after_indent_before_cursor.starts_with("+ ") {
                Some("+ ")
            } else {
                None
            };

            if let Some(marker) = bullet_opt {
                let content_after = &after_indent_before_cursor[marker.len()..];
                let after_cursor_trimmed = after_cursor.trim();
                // If user pressed Enter on an empty bullet line (e.g. `* ` with no text),
                // delete the bullet marker to end the list.
                if content_after.trim().is_empty() && after_cursor_trimmed.is_empty() {
                    let marker_start = line_start_char + base_indent.chars().count();
                    let marker_end = line_start_char + before_cursor.chars().count();
                    self.delete(marker_start..marker_end);
                    return;
                }

                let to_insert = format!("\n{}{}", base_indent, marker);
                self.insert(self.cursor, &to_insert);
                return;
            }

            // Numbered list auto-continuation (e.g. `1. `, `2. `)
            let bytes = after_indent_before_cursor.as_bytes();
            let mut num_end = 0;
            while num_end < bytes.len() && bytes[num_end].is_ascii_digit() {
                num_end += 1;
            }
            if num_end > 0 && num_end + 1 < bytes.len() && bytes[num_end] == b'.' && (bytes[num_end + 1] == b' ' || bytes[num_end + 1] == b'\t') {
                if let Ok(num) = after_indent_before_cursor[..num_end].parse::<usize>() {
                    let marker_len = num_end + 2;
                    let content_after = &after_indent_before_cursor[marker_len..];
                    let after_cursor_trimmed = after_cursor.trim();
                    if content_after.trim().is_empty() && after_cursor_trimmed.is_empty() {
                        let marker_start = line_start_char + base_indent.chars().count();
                        let marker_end = line_start_char + before_cursor.chars().count();
                        self.delete(marker_start..marker_end);
                        return;
                    }

                    let next_marker = format!("{}. ", num.saturating_add(1));
                    let to_insert = format!("\n{}{}", base_indent, next_marker);
                    self.insert(self.cursor, &to_insert);
                    return;
                }
            }
        }

        // Case 3: Block opener: {, (, [, or :
        let opens_block = trimmed_before.ends_with('{')
            || trimmed_before.ends_with('(')
            || trimmed_before.ends_with('[')
            || trimmed_before.ends_with(':');

        let next_indent = if opens_block {
            format!("{}{}", base_indent, one_indent_unit)
        } else {
            base_indent
        };

        let to_insert = format!("\n{}", next_indent);
        self.insert(self.cursor, &to_insert);
    }

    pub fn toggle_comment(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        use crate::syntax::CommentSyntax;

        let comment_syntax = self.syntax_highlighter.as_ref()
            .and_then(|h| h.def.meta.comment_syntax())
            .or_else(|| {
                self.path.as_deref().and_then(Self::detect_syntax).and_then(|h| h.def.meta.comment_syntax())
            });

        let comment_syntax = match comment_syntax {
            Some(s) => s,
            None => return false,
        };

        let orig_cursor = self.cursor;
        let (start_line, end_line) = match self.selection {
            Some(ref range) if range.start < range.end => {
                let s_line = self.rope.char_to_line(range.start);
                let mut e_line = self.rope.char_to_line(range.end);
                if e_line > s_line && range.end == self.rope.line_to_char(e_line) {
                    e_line -= 1;
                }
                (s_line, e_line)
            }
            _ => {
                let cur = self.rope.char_to_line(self.cursor);
                (cur, cur)
            }
        };

        if start_line >= self.rope.len_lines() {
            return false;
        }
        let orig_col = orig_cursor.saturating_sub(self.rope.line_to_char(start_line));

        let lines: Vec<String> = (start_line..=end_line)
            .map(|l| self.rope.line(l).to_string())
            .collect();

        if lines.is_empty() {
            return false;
        }

        let old_single_line_len = lines[0].chars().count();

        let new_lines: Vec<String> = match comment_syntax {
            CommentSyntax::Line(ref prefix) => {
                let non_empty_lines: Vec<&String> = lines.iter()
                    .filter(|l| !l.trim().is_empty())
                    .collect();

                let all_commented = !non_empty_lines.is_empty() && non_empty_lines.iter().all(|l| {
                    l.trim_start().starts_with(prefix.as_str())
                });

                if all_commented {
                    // Uncomment
                    lines.into_iter().map(|line| {
                        let indent_len = line.chars().take_while(|c| c.is_whitespace() && *c != '\r' && *c != '\n').map(|c| c.len_utf8()).sum::<usize>();
                        let (indent, rest) = line.split_at(indent_len);
                        if rest.starts_with(prefix.as_str()) {
                            let mut after = &rest[prefix.len()..];
                            if after.starts_with(' ') {
                                after = &after[1..];
                            }
                            format!("{}{}", indent, after)
                        } else {
                            line
                        }
                    }).collect()
                } else {
                    // Comment
                    let min_indent = if non_empty_lines.is_empty() {
                        0
                    } else {
                        non_empty_lines.iter().map(|l| {
                            l.chars().take_while(|c| c.is_whitespace() && *c != '\r' && *c != '\n').count()
                        }).min().unwrap_or(0)
                    };

                    lines.into_iter().map(|line| {
                        if line.trim().is_empty() {
                            if start_line == end_line {
                                let (_, nl) = Self::strip_trailing_nl(&line);
                                format!("{} {}", prefix, nl.unwrap_or(""))
                            } else {
                                line
                            }
                        } else {
                            let indent_chars = line.chars().take_while(|c| c.is_whitespace() && *c != '\r' && *c != '\n').count();
                            let insert_at_chars = min_indent.min(indent_chars);
                            let byte_idx = line.char_indices().nth(insert_at_chars).map(|(i, _)| i).unwrap_or(0);
                            let sep = if prefix.ends_with(' ') { "" } else { " " };
                            format!("{}{}{}{}", &line[..byte_idx], prefix, sep, &line[byte_idx..])
                        }
                    }).collect()
                }
            }
            CommentSyntax::Block(ref start_tag, ref end_tag) => {
                let non_empty_lines: Vec<&String> = lines.iter()
                    .filter(|l| !l.trim().is_empty())
                    .collect();

                let all_commented = !non_empty_lines.is_empty() && non_empty_lines.iter().all(|l| {
                    let trimmed = l.trim();
                    trimmed.len() >= start_tag.len() + end_tag.len()
                        && trimmed.starts_with(start_tag.as_str())
                        && trimmed.ends_with(end_tag.as_str())
                });

                if all_commented {
                    // Uncomment
                    lines.into_iter().map(|line| {
                        let (content, nl) = Self::strip_trailing_nl(&line);
                        let line_ending = nl.unwrap_or("");
                        let indent_len = content.chars().take_while(|c| c.is_whitespace()).map(|c| c.len_utf8()).sum::<usize>();
                        let (indent, rest) = content.split_at(indent_len);
                        let rest_trimmed = rest.trim_end();
                        if rest_trimmed.len() >= start_tag.len() + end_tag.len()
                            && rest_trimmed.starts_with(start_tag.as_str())
                            && rest_trimmed.ends_with(end_tag.as_str())
                        {
                            let mut inner = &rest_trimmed[start_tag.len()..rest_trimmed.len() - end_tag.len()];
                            if inner.starts_with(' ') { inner = &inner[1..]; }
                            if inner.ends_with(' ') { inner = &inner[..inner.len() - 1]; }
                            format!("{}{}{}", indent, inner, line_ending)
                        } else {
                            line
                        }
                    }).collect()
                } else {
                    // Comment
                    lines.into_iter().map(|line| {
                        let (content, nl) = Self::strip_trailing_nl(&line);
                        let line_ending = nl.unwrap_or("");
                        if content.trim().is_empty() {
                            line
                        } else {
                            let indent_len = content.chars().take_while(|c| c.is_whitespace()).map(|c| c.len_utf8()).sum::<usize>();
                            let (indent, rest) = content.split_at(indent_len);
                            format!("{}{} {} {}{}", indent, start_tag, rest, end_tag, line_ending)
                        }
                    }).collect()
                }
            }
        };

        let start_char = self.rope.line_to_char(start_line);
        let end_char = if end_line + 1 < self.rope.len_lines() {
            self.rope.line_to_char(end_line + 1)
        } else {
            self.rope.len_chars()
        };

        let had_selection = self.selection.is_some();
        let new_text = new_lines.join("");
        self.replace(start_char..end_char, &new_text);

        if had_selection {
            let new_end_char = start_char + new_text.chars().count();
            self.selection_anchor = Some(start_char);
            self.cursor = new_end_char;
            self.selection = Some(start_char..new_end_char);
        } else {
            let new_line_str = self.rope.line(start_line).to_string();
            let new_single_line_len = new_line_str.chars().count();
            let max_col = new_line_str.trim_end_matches(['\r', '\n']).chars().count();
            let delta = new_single_line_len as isize - old_single_line_len as isize;
            let new_col = if delta >= 0 {
                orig_col + delta as usize
            } else {
                orig_col.saturating_sub((-delta) as usize)
            };
            self.cursor = self.line_col_to_char(start_line, new_col.min(max_col));
            self.selection = None;
            self.selection_anchor = None;
        }

        true
    }

    pub fn select_word(&mut self, pos: usize) {
        let range = self.find_word_bounds(pos);
        self.selection_anchor = Some(range.start);
        self.selection = Some(range.clone());
        self.cursor = range.end;
    }

    pub fn select_line(&mut self, line: usize) {
        if line >= self.rope.len_lines() { return; }
        let start = self.rope.line_to_char(line);
        let end = if line < self.rope.len_lines() - 1 {
            self.rope.line_to_char(line + 1)
        } else {
            self.rope.len_chars()
        };
        self.selection_anchor = Some(start);
        self.selection = Some(start..end);
        self.cursor = end;
    }

    pub fn select_all(&mut self) {
        self.selection_anchor = Some(0);
        self.selection = Some(0..self.rope.len_chars());
        self.cursor = self.rope.len_chars();
    }

    pub fn find_word_bounds(&self, pos: usize) -> Range<usize> {
        if self.rope.len_chars() == 0 { return 0..0; }
        let pos = pos.min(self.rope.len_chars().saturating_sub(1));
        let mut start = pos;
        let mut end = pos;
        
        let is_word_char = |c: char| c.is_alphanumeric() || c == '_';
        let initial_char = self.rope.char(pos);
        let target_is_word = is_word_char(initial_char);
        
        while start > 0 {
            if is_word_char(self.rope.char(start - 1)) != target_is_word {
                break;
            }
            start -= 1;
        }
        while end < self.rope.len_chars() {
            if is_word_char(self.rope.char(end)) != target_is_word {
                break;
            }
            end += 1;
        }
        start..end
    }

    /// Allocates a fresh non-zero Undo group ID.
    fn alloc_undo_group_id(&mut self) -> u64 {
        let id = self.next_undo_group_id;
        self.next_undo_group_id = self.next_undo_group_id.wrapping_add(1).max(1);
        id
    }

    /// Breaks any active interactive typing undo group (e.g., on save, navigation, or focus change)
    /// so subsequent typing starts a fresh undoable word/chunk.
    pub fn break_undo_group(&mut self) {
        self.typing_group = None;
    }

    /// Executes `f` inside a compound Undo/Redo transaction: every edit recorded inside `f`
    /// shares the same `group_id` and reverts/reapplies together in a single `undo()` / `redo()`.
    /// Supports safe nesting (inner calls join the outermost active transaction).
    pub fn with_undo_group<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.typing_group = None;
        if self.undo_group_depth == 0 {
            let gid = self.alloc_undo_group_id();
            self.active_undo_group = Some(gid);
        }
        self.undo_group_depth += 1;
        let result = f(self);
        self.undo_group_depth -= 1;
        if self.undo_group_depth == 0 {
            self.active_undo_group = None;
        }
        result
    }

    /// Interactive typing insert that coalesces contiguous single-line characters into word-level
    /// Undo chunks (breaking on whitespace-to-word transitions, newlines, cursor jumps, saves, or
    /// pauses exceeding 600ms).
    pub fn insert_typed(&mut self, pos: usize, text: &str) {
        self.insert_typed_at(pos, text, std::time::Instant::now());
    }

    /// Deterministic variant of [`Self::insert_typed`] taking an explicit `now` timestamp for tests.
    pub fn insert_typed_at(&mut self, pos: usize, text: &str, now: std::time::Instant) {
        if self.read_only || text.is_empty() {
            return;
        }

        let has_newline = text.contains('\n') || text.contains('\r');
        let first_is_ws = text.chars().next().map(|c| c.is_whitespace()).unwrap_or(false);
        let last_is_ws = text.chars().last().map(|c| c.is_whitespace()).unwrap_or(false);

        // Attempt in-place coalescing into the top Insert delta if within the same word/chunk
        // and we have NOT crossed a saved boundary (`undo_stack.len() != saved_undo_len`).
        if !has_newline
            && self.active_undo_group.is_none()
            && self.undo_stack.len() != self.saved_undo_len
        {
            if let Some(tg) = self.typing_group {
                let within_timeout = now.saturating_duration_since(tg.last_at) <= TYPING_UNDO_GROUP_TIMEOUT;
                let word_boundary_crossed = tg.ended_with_whitespace && !first_is_ws;
                if tg.kind == TypingGroupKind::Insert
                    && within_timeout
                    && pos == tg.last_cursor
                    && !word_boundary_crossed
                {
                    let can_merge = self
                        .undo_stack
                        .last()
                        .map(|top| {
                            top.group_id == tg.group_id
                                && top.old_text.is_empty()
                                && top.char_range.start + top.new_text.chars().count() == pos
                        })
                        .unwrap_or(false);

                    if can_merge {
                        let old_line_count = self.rope.len_lines();
                        let old_line_start = self.rope.char_to_line(pos);
                        self.rope.insert(pos, text);
                        self.redo_stack.clear();

                        let new_char_count = text.chars().count();
                        let new_line_end = self.rope.char_to_line(pos + new_char_count);
                        self.adjust_line_cache_for_edit(old_line_start, old_line_count);
                        self.update_line_states(old_line_start, new_line_end + 1);

                        if let Some(top) = self.undo_stack.last_mut() {
                            top.new_text.push_str(text);
                            top.line_range.end = top.line_range.end.max(new_line_end + 1);
                        }

                        self.cursor = pos + new_char_count;
                        self.selection = None;
                        self.selection_anchor = None;
                        for mpos in self.marks.values_mut() {
                            if *mpos >= pos {
                                *mpos += new_char_count;
                            }
                        }
                        if let Some(ref mut jpos) = self.jump_origin {
                            if *jpos >= pos {
                                *jpos += new_char_count;
                            }
                        }

                        self.typing_group = Some(TypingGroupState {
                            group_id: tg.group_id,
                            kind: TypingGroupKind::Insert,
                            last_at: now,
                            last_cursor: self.cursor,
                            ended_with_whitespace: last_is_ws,
                        });
                        return;
                    }
                }
            }
        }

        // Start a new typing group (newlines stay standalone and reset typing_group).
        if has_newline || self.active_undo_group.is_some() {
            self.typing_group = None;
            self.insert(pos, text);
        } else {
            let gid = self.alloc_undo_group_id();
            let prev_group = self.active_undo_group;
            self.active_undo_group = Some(gid);
            self.insert(pos, text);
            self.active_undo_group = prev_group;
            self.typing_group = Some(TypingGroupState {
                group_id: gid,
                kind: TypingGroupKind::Insert,
                last_at: now,
                last_cursor: self.cursor,
                ended_with_whitespace: last_is_ws,
            });
        }
    }

    /// Interactive single-character Backspace or forward Delete with contiguous coalescing
    /// (within 600ms, without crossing newlines or a saved boundary).
    pub fn delete_typed_at(&mut self, range: Range<usize>, is_backspace: bool, now: std::time::Instant) {
        if self.read_only || range.start >= range.end {
            return;
        }
        let deleted = self.rope.slice(range.clone()).to_string();
        let has_newline = deleted.contains('\n') || deleted.contains('\r');
        let kind = if is_backspace {
            TypingGroupKind::Backspace
        } else {
            TypingGroupKind::Delete
        };

        if !has_newline
            && self.active_undo_group.is_none()
            && self.undo_stack.len() != self.saved_undo_len
        {
            if let Some(tg) = self.typing_group {
                let within_timeout = now.saturating_duration_since(tg.last_at) <= TYPING_UNDO_GROUP_TIMEOUT;
                if tg.kind == kind && within_timeout {
                    let can_merge = self
                        .undo_stack
                        .last()
                        .map(|top| {
                            if top.group_id != tg.group_id || !top.new_text.is_empty() {
                                return false;
                            }
                            if is_backspace {
                                range.end == top.char_range.start && range.end == tg.last_cursor
                            } else {
                                range.start == top.char_range.start && range.start == tg.last_cursor
                            }
                        })
                        .unwrap_or(false);

                    if can_merge {
                        let old_line_count = self.rope.len_lines();
                        let old_line_start = self.rope.char_to_line(range.start);
                        self.rope.remove(range.clone());
                        self.redo_stack.clear();

                        let new_line_count = self.rope.len_lines();
                        let new_line_end = old_line_start.min(new_line_count.saturating_sub(1));
                        self.adjust_line_cache_for_edit(old_line_start, old_line_count);
                        self.update_line_states(old_line_start, new_line_end + 1);

                        let del_len = range.end.saturating_sub(range.start);
                        if let Some(top) = self.undo_stack.last_mut() {
                            if is_backspace {
                                top.old_text.insert_str(0, &deleted);
                                top.char_range.start = range.start;
                            } else {
                                top.old_text.push_str(&deleted);
                                top.char_range.end += del_len;
                            }
                        }

                        self.cursor = range.start;
                        self.selection = None;
                        self.selection_anchor = None;
                        for mpos in self.marks.values_mut() {
                            if *mpos >= range.end {
                                *mpos = mpos.saturating_sub(del_len);
                            } else if *mpos > range.start {
                                *mpos = range.start;
                            }
                        }
                        if let Some(ref mut jpos) = self.jump_origin {
                            if *jpos >= range.end {
                                *jpos = jpos.saturating_sub(del_len);
                            } else if *jpos > range.start {
                                *jpos = range.start;
                            }
                        }

                        self.typing_group = Some(TypingGroupState {
                            group_id: tg.group_id,
                            kind,
                            last_at: now,
                            last_cursor: self.cursor,
                            ended_with_whitespace: false,
                        });
                        return;
                    }
                }
            }
        }

        if has_newline || self.active_undo_group.is_some() {
            self.typing_group = None;
            self.delete(range);
        } else {
            let gid = self.alloc_undo_group_id();
            let prev_group = self.active_undo_group;
            self.active_undo_group = Some(gid);
            self.delete(range);
            self.active_undo_group = prev_group;
            self.typing_group = Some(TypingGroupState {
                group_id: gid,
                kind,
                last_at: now,
                last_cursor: self.cursor,
                ended_with_whitespace: false,
            });
        }
    }

    pub fn backspace_typed(&mut self) {
        if self.read_only {
            return;
        }
        if let Some(range) = self.selection.clone() {
            self.typing_group = None;
            self.delete(range);
        } else if self.cursor > 0 {
            let start = if self.cursor >= 2
                && self.rope.char(self.cursor - 1) == '\n'
                && self.rope.char(self.cursor - 2) == '\r'
            {
                self.cursor - 2
            } else {
                self.cursor - 1
            };
            let range = start..self.cursor;
            self.delete_typed_at(range, true, std::time::Instant::now());
        }
    }

    pub fn delete_forward_typed(&mut self) {
        if self.read_only {
            return;
        }
        if let Some(range) = self.selection.clone() {
            self.typing_group = None;
            self.delete(range);
        } else if self.cursor < self.rope.len_chars() {
            let end = if self.cursor + 1 < self.rope.len_chars()
                && self.rope.char(self.cursor) == '\r'
                && self.rope.char(self.cursor + 1) == '\n'
            {
                self.cursor + 2
            } else {
                self.cursor + 1
            };
            let range = self.cursor..end;
            self.delete_typed_at(range, false, std::time::Instant::now());
        }
    }

    pub fn insert(&mut self, pos: usize, text: &str) -> EditDelta {
        if self.read_only {
            return EditDelta {
                char_range: pos..pos,
                old_text: String::new(),
                new_text: String::new(),
                line_range: 0..0,
                group_id: 0,
            };
        }
        self.typing_group = None;
        let old_line_count = self.rope.len_lines();
        let old_line_start = self.rope.char_to_line(pos);
        let old_text = "".to_string();
        
        self.rope.insert(pos, text);
        self.redo_stack.clear();
        
        let new_char_count = text.chars().count();
        let new_line_end = self.rope.char_to_line(pos + new_char_count);
        
        self.adjust_line_cache_for_edit(old_line_start, old_line_count);
        self.update_line_states(old_line_start, new_line_end + 1);

        let delta = EditDelta {
            char_range: pos..pos,
            old_text,
            new_text: text.to_string(),
            line_range: old_line_start..new_line_end + 1,
            group_id: self.active_undo_group.unwrap_or(0),
        };
        
        self.push_undo(delta.clone());
        self.cursor = pos + new_char_count;
        self.selection = None;
        self.selection_anchor = None;

        for mpos in self.marks.values_mut() {
            if *mpos >= pos {
                *mpos += new_char_count;
            }
        }
        if let Some(ref mut jpos) = self.jump_origin {
            if *jpos >= pos {
                *jpos += new_char_count;
            }
        }

        delta
    }

    pub fn delete(&mut self, range: Range<usize>) -> EditDelta {
        if self.read_only {
            return EditDelta {
                char_range: range.start..range.start,
                old_text: String::new(),
                new_text: String::new(),
                line_range: 0..0,
                group_id: 0,
            };
        }
        self.typing_group = None;
        let old_line_count = self.rope.len_lines();
        let old_line_start = self.rope.char_to_line(range.start);
        let old_text = self.rope.slice(range.clone()).to_string();
        
        self.rope.remove(range.clone());
        self.redo_stack.clear();
        
        let new_line_count = self.rope.len_lines();
        let new_line_end = old_line_start.min(new_line_count.saturating_sub(1));
        
        self.adjust_line_cache_for_edit(old_line_start, old_line_count);
        self.update_line_states(old_line_start, new_line_end + 1);

        let delta = EditDelta {
            char_range: range.clone(),
            old_text,
            new_text: "".to_string(),
            line_range: old_line_start..old_line_start + 1, // Range after delete
            group_id: self.active_undo_group.unwrap_or(0),
        };
        
        self.push_undo(delta.clone());
        self.cursor = range.start;
        self.selection = None;
        self.selection_anchor = None;

        let del_len = range.end.saturating_sub(range.start);
        for mpos in self.marks.values_mut() {
            if *mpos >= range.end {
                *mpos = mpos.saturating_sub(del_len);
            } else if *mpos > range.start {
                *mpos = range.start;
            }
        }
        if let Some(ref mut jpos) = self.jump_origin {
            if *jpos >= range.end {
                *jpos = jpos.saturating_sub(del_len);
            } else if *jpos > range.start {
                *jpos = range.start;
            }
        }

        delta
    }

    fn count_undo_groups(&self) -> usize {
        let mut count = 0usize;
        let mut prev_group = 0u64;
        for d in &self.undo_stack {
            if d.group_id == 0 || d.group_id != prev_group {
                count += 1;
                prev_group = d.group_id;
            }
        }
        count
    }

    fn push_undo(&mut self, delta: EditDelta) {
        // If we previously undid past the saved point and are now branching with a new edit,
        // the saved state is no longer reachable on the undo stack.
        if self.saved_undo_len != usize::MAX && self.undo_stack.len() < self.saved_undo_len {
            self.saved_undo_len = usize::MAX;
        }
        self.undo_stack.push(delta);

        // Enforce the 1000-entry history limit by logical undo groups so large atomic
        // transactions (>1000 line edits in one `with_undo_group`) are never partially truncated.
        while self.count_undo_groups() > 1000 {
            let oldest_group = self.undo_stack[0].group_id;
            if oldest_group != 0 && self.active_undo_group == Some(oldest_group) {
                break;
            }
            let drop_count = if oldest_group == 0 {
                1
            } else {
                self.undo_stack
                    .iter()
                    .take_while(|d| d.group_id == oldest_group)
                    .count()
            };
            self.undo_stack.drain(0..drop_count);
            if self.saved_undo_len != usize::MAX {
                if self.saved_undo_len >= drop_count {
                    self.saved_undo_len -= drop_count;
                } else {
                    self.saved_undo_len = usize::MAX;
                }
            }
        }
    }

    fn apply_single_undo(&mut self, delta: &EditDelta) {
        let inverse = self.invert_delta(delta);

        let old_line_count = self.rope.len_lines();
        let pos = delta.char_range.start;
        let old_line_start = self.rope.char_to_line(pos);

        self.rope.remove(delta.char_range.start..(delta.char_range.start + delta.new_text.chars().count()));
        self.rope.insert(delta.char_range.start, &delta.old_text);

        let new_line_end = self.rope.char_to_line(pos + delta.old_text.chars().count());
        self.adjust_line_cache_for_edit(old_line_start, old_line_count);
        self.update_line_states(old_line_start, new_line_end + 1);

        self.redo_stack.push(inverse);
        self.cursor = delta.char_range.start;
        self.selection = None;
        self.selection_anchor = None;
    }

    pub fn undo(&mut self) -> Option<EditDelta> {
        if self.read_only {
            return None;
        }
        self.break_undo_group();
        let first = self.undo_stack.pop()?;
        let target_group = first.group_id;
        self.apply_single_undo(&first);

        if target_group != 0 {
            while self.undo_stack.last().map(|d| d.group_id) == Some(target_group) {
                if let Some(next_delta) = self.undo_stack.pop() {
                    self.apply_single_undo(&next_delta);
                }
            }
        }
        Some(first)
    }

    fn apply_single_redo(&mut self, delta: &EditDelta) {
        let inverse = self.invert_delta(delta);

        let old_line_count = self.rope.len_lines();
        let pos = delta.char_range.start;
        let old_line_start = self.rope.char_to_line(pos);

        self.rope.remove(delta.char_range.start..(delta.char_range.start + delta.new_text.chars().count()));
        self.rope.insert(delta.char_range.start, &delta.old_text);

        let new_line_end = self.rope.char_to_line(pos + delta.old_text.chars().count());
        self.adjust_line_cache_for_edit(old_line_start, old_line_count);
        self.update_line_states(old_line_start, new_line_end + 1);

        self.undo_stack.push(inverse);
        self.cursor = delta.char_range.start + delta.old_text.chars().count();
        self.selection = None;
        self.selection_anchor = None;
    }

    pub fn redo(&mut self) -> Option<EditDelta> {
        if self.read_only {
            return None;
        }
        self.break_undo_group();
        let first = self.redo_stack.pop()?;
        let target_group = first.group_id;
        self.apply_single_redo(&first);

        if target_group != 0 {
            while self.redo_stack.last().map(|d| d.group_id) == Some(target_group) {
                if let Some(next_delta) = self.redo_stack.pop() {
                    self.apply_single_redo(&next_delta);
                }
            }
        }
        Some(first)
    }

    fn invert_delta(&self, delta: &EditDelta) -> EditDelta {
        EditDelta {
            char_range: delta.char_range.start..(delta.char_range.start + delta.new_text.chars().count()),
            old_text: delta.new_text.clone(),
            new_text: delta.old_text.clone(),
            line_range: delta.line_range.clone(),
            group_id: delta.group_id,
        }
    }

    /// Returns true if the given file path has a Markdown extension.
    pub fn is_markdown_path(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "md" | "markdown" | "mdx" | "mkd" | "mdown"
                )
            })
            .unwrap_or(false)
    }

    /// Returns true if this buffer is a Markdown document (detected via active syntax
    /// highlighter or file extension).
    pub fn is_markdown(&self) -> bool {
        if let Some(ref hl) = self.syntax_highlighter {
            if hl.def.meta.name.eq_ignore_ascii_case("markdown") {
                return true;
            }
        }
        if let Some(ref path) = self.path {
            if Self::is_markdown_path(path) {
                return true;
            }
        }
        false
    }

    /// Cleans up trailing whitespace on each line and/or ensures the document ends with a newline character.
    /// Automatically skipped for Markdown buffers so trailing two-space hard line breaks
    /// and in-progress list items (e.g. `- `) are never altered on save.
    /// Returns true if the buffer was modified.
    pub fn cleanup_on_save(&mut self, trim_trailing_whitespace: bool, ensure_final_newline: bool) -> bool {
        self.cleanup_on_save_for_path(None, trim_trailing_whitespace, ensure_final_newline)
    }

    /// Like `cleanup_on_save`, but also checks `target_path` (e.g. during Save As from an
    /// untitled plain-text buffer to `memo.md`) so the very first save to a Markdown file
    /// never strips trailing spaces or appends a newline.
    pub fn cleanup_on_save_for_path(
        &mut self,
        target_path: Option<&Path>,
        trim_trailing_whitespace: bool,
        ensure_final_newline: bool,
    ) -> bool {
        if self.read_only
            || self.is_markdown()
            || target_path.map(Self::is_markdown_path).unwrap_or(false)
        {
            return false;
        }

        fn adjust_pos_after_delete(pos: usize, del_start: usize, del_end: usize) -> usize {
            if pos >= del_end {
                pos - (del_end - del_start)
            } else if pos > del_start {
                del_start
            } else {
                pos
            }
        }

        let mut modified = false;
        let mut cursor = self.cursor.min(self.rope.len_chars());
        let mut selection = self.selection.clone();
        let mut selection_anchor = self.selection_anchor;

        // Route all cleanup edits through `delete`/`insert` inside a single undo group so
        // `undo_stack`, `line_states`, and `line_tokens` always remain synchronized with `rope`
        // (never panicking if the user presses Undo after saving).
        self.with_undo_group(|this| {
            if trim_trailing_whitespace {
                let num_lines = this.rope.len_lines();
                // Process lines from bottom to top to keep character indices of earlier lines intact
                for line_idx in (0..num_lines).rev() {
                    let line_start_char = this.rope.line_to_char(line_idx);
                    let line_slice = this.rope.line(line_idx);
                    let line_str = line_slice.to_string();

                    let trimmed_end = line_str.trim_end_matches(['\r', '\n']);
                    let without_ws = trimmed_end.trim_end_matches([' ', '\t']);

                    if without_ws.len() < trimmed_end.len() {
                        let ws_chars_count = trimmed_end.chars().count() - without_ws.chars().count();
                        let del_start = line_start_char + without_ws.chars().count();
                        let del_end = del_start + ws_chars_count;
                        this.delete(del_start..del_end);
                        cursor = adjust_pos_after_delete(cursor, del_start, del_end);
                        if let Some(ref mut sel) = selection {
                            sel.start = adjust_pos_after_delete(sel.start, del_start, del_end);
                            sel.end = adjust_pos_after_delete(sel.end, del_start, del_end);
                        }
                        if let Some(ref mut anchor) = selection_anchor {
                            *anchor = adjust_pos_after_delete(*anchor, del_start, del_end);
                        }
                        modified = true;
                    }
                }
            }

            if ensure_final_newline && this.rope.len_chars() > 0 {
                let last_char = this.rope.char(this.rope.len_chars() - 1);
                if last_char != '\n' && last_char != '\r' {
                    // Keep the in-memory Rope LF-normalized; `prepare_save_payload`
                    // converts `\n` to `self.line_ending` (CRLF/CR/LF) when writing to disk.
                    let end = this.rope.len_chars();
                    this.insert(end, "\n");
                    modified = true;
                }
            }
        });

        if modified {
            let len = self.rope.len_chars();
            self.cursor = cursor.min(len);
            self.selection = selection.map(|sel| sel.start.min(len)..sel.end.min(len));
            self.selection_anchor = selection_anchor.map(|a| a.min(len));
            self.modified_since_save = true;
        }

        modified
    }

    /// Computes a lightweight fingerprint of the buffer's text content, encoding, and line
    /// ending style.
    ///
    /// # Design Note
    /// Comparing only `undo_stack.len()` is insufficient to detect concurrent edits during an
    /// asynchronous background save: if a user presses Undo and then inserts a different
    /// character while disk I/O is in flight, `undo_stack.len()` returns to its pre-save value
    /// even though the buffer content differs from what was written to disk. Comparing both
    /// `undo_stack.len()` and `content_fingerprint()` guarantees that any concurrent edit,
    /// encoding change, or reload keeps `is_modified() == true`.
    pub fn content_fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.rope.len_chars().hash(&mut hasher);
        for chunk in self.rope.chunks() {
            chunk.hash(&mut hasher);
        }
        std::mem::discriminant(&self.encoding).hash(&mut hasher);
        std::mem::discriminant(&self.line_ending).hash(&mut hasher);
        hasher.finish()
    }

    /// Phase 1 of the two-phase save pipeline (runs on the UI/caller thread, in-memory only).
    ///
    /// Optionally applies [`Self::cleanup_on_save_for_path`] (which automatically skips
    /// Markdown buffers and `.md`/`.markdown` target paths), converts line endings, encodes
    /// into the configured character encoding with BOM if required, and captures the buffer's
    /// snapshot state (`snapshot_undo_len`, `snapshot_fingerprint`, `needs_syntax_detection`).
    ///
    /// No filesystem I/O or syntax compilation happens here, so GUI callers can safely run
    /// this on the UI thread before handing the returned [`SavePayload`] to a background task.
    pub fn prepare_save_payload(
        &mut self,
        target_path: PathBuf,
        trim_trailing_whitespace: bool,
        ensure_final_newline: bool,
    ) -> SavePayload {
        if trim_trailing_whitespace || ensure_final_newline {
            self.cleanup_on_save_for_path(
                Some(&target_path),
                trim_trailing_whitespace,
                ensure_final_newline,
            );
        }

        let content = self.rope.to_string();
        let content = match self.line_ending {
            LineEnding::Lf => content.replace("\r\n", "\n").replace('\r', "\n"),
            LineEnding::Crlf => content.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n"),
            LineEnding::Cr => content.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r"),
        };

        // Note: `encoding_rs` follows the WHATWG standard where UTF-16LE/BE have no encoder
        // (calling `UTF_16LE.encode()` silently outputs UTF-8!). Encode UTF-16 directly from
        // Rust's `str::encode_utf16` so UTF-16 files are never corrupted on save.
        let bytes = match self.encoding {
            Encoding::Utf16Le => {
                let mut out = Vec::with_capacity(2 + content.len() * 2);
                out.extend_from_slice(&[0xFF, 0xFE]);
                for unit in content.encode_utf16() {
                    out.extend_from_slice(&unit.to_le_bytes());
                }
                out
            }
            Encoding::Utf16Be => {
                let mut out = Vec::with_capacity(2 + content.len() * 2);
                out.extend_from_slice(&[0xFE, 0xFF]);
                for unit in content.encode_utf16() {
                    out.extend_from_slice(&unit.to_be_bytes());
                }
                out
            }
            _ => {
                let encoder = match self.encoding {
                    Encoding::Utf8 | Encoding::Utf8Bom => UTF_8,
                    Encoding::ShiftJis => SHIFT_JIS,
                    Encoding::EucJp => EUC_JP,
                    Encoding::Iso2022Jp => ISO_2022_JP,
                    Encoding::Latin1 => WINDOWS_1252,
                    Encoding::Utf16Le | Encoding::Utf16Be => unreachable!(),
                };
                let mut out = match self.encoding {
                    Encoding::Utf8Bom => vec![0xEF, 0xBB, 0xBF],
                    _ => vec![],
                };
                let (encoded_bytes, _, _malformed) = encoder.encode(&content);
                out.extend_from_slice(&encoded_bytes);
                out
            }
        };

        SavePayload {
            target_path,
            bytes,
            snapshot_undo_len: self.undo_stack.len(),
            snapshot_fingerprint: self.content_fingerprint(),
            needs_syntax_detection: self.syntax_highlighter.is_none(),
        }
    }

    /// Phase 2 of the two-phase save pipeline (blocking disk I/O; safe to run on any thread).
    ///
    /// GUI callers MUST execute this on a background executor so slow volumes (network mounts,
    /// Google Drive, iCloud, antivirus hooks) cannot freeze the UI main thread.
    pub fn write_save_payload_to_disk(payload: &SavePayload) -> Result<()> {
        let mut file = File::create(&payload.target_path)?;
        file.write_all(&payload.bytes)?;
        file.flush()?;
        Ok(())
    }

    /// Writes `payload` to disk (safe on any background thread) and captures the resulting
    /// [`DiskMetadataSnapshot`] so callers can refresh external-change baselines without extra
    /// main-thread `stat` calls.
    pub fn write_save_payload_to_disk_with_snapshot(
        payload: &SavePayload,
    ) -> Result<Option<DiskMetadataSnapshot>> {
        Self::write_save_payload_to_disk(payload)?;
        Ok(DiskMetadataSnapshot::from_path(&payload.target_path).ok())
    }

    /// Phase 3 of the two-phase save pipeline (runs on the UI/caller thread after disk I/O).
    ///
    /// Updates `self.path` and clears the dirty state ONLY if the buffer has not been edited
    /// since [`Self::prepare_save_payload`] ran (verified via both `undo_stack.len()` and
    /// [`Self::content_fingerprint`]). If the user edited the buffer while disk I/O was in
    /// flight, `self.modified_since_save` remains `true` so subsequent edits are never silently
    /// treated as saved.
    ///
    /// If `detected_syntax` was compiled in the background and the editor still has no syntax
    /// highlighter, applies it now.
    pub fn mark_saved(
        &mut self,
        path: PathBuf,
        snapshot_undo_len: usize,
        snapshot_fingerprint: u64,
        detected_syntax: Option<crate::syntax::SyntaxHighlighter>,
    ) {
        self.path = Some(path);
        self.break_undo_group();
        let unchanged_since_snapshot = self.undo_stack.len() == snapshot_undo_len
            && self.content_fingerprint() == snapshot_fingerprint;
        if unchanged_since_snapshot {
            self.modified_since_save = false;
            self.saved_undo_len = snapshot_undo_len;
        } else {
            // Buffer diverged while the background write was in flight; keep it marked dirty.
            self.modified_since_save = true;
        }
        if self.syntax_highlighter.is_none() {
            if let Some(highlighter) = detected_syntax {
                self.update_syntax(Some(highlighter));
            }
        }
    }

    /// Synchronously saves the buffer to its associated path.
    ///
    /// Intended for CLI/TUI and unit tests. GUI callers should use the non-blocking 2-phase
    /// pipeline (`prepare_save_payload` -> background `write_save_payload_to_disk` -> `mark_saved`).
    pub fn save(&mut self) -> Result<()> {
        if let Some(path) = self.path.clone() {
            self.save_as(path)
        } else {
            anyhow::bail!("No path associated with buffer")
        }
    }

    /// Synchronously saves the buffer to `path` without modifying buffer text (callers that
    /// want save-time whitespace/newline cleanup invoke `cleanup_on_save_for_path` beforehand
    /// or use [`Self::prepare_save_payload`] directly).
    ///
    /// Delegates to the same three-step pipeline used by async GUI saves to guarantee identical
    /// encoding, line-ending conversion, dirty-flag handling, and syntax detection behavior.
    pub fn save_as<P: AsRef<Path>>(&mut self, path: P) -> Result<()> {
        let payload = self.prepare_save_payload(path.as_ref().to_path_buf(), false, false);
        let disk_snapshot = Self::write_save_payload_to_disk_with_snapshot(&payload)?;
        let detected_syntax = if payload.needs_syntax_detection {
            Self::detect_syntax(&payload.target_path)
        } else {
            None
        };
        self.mark_saved(
            payload.target_path,
            payload.snapshot_undo_len,
            payload.snapshot_fingerprint,
            detected_syntax,
        );
        self.update_disk_snapshot(disk_snapshot);
        Ok(())
    }

    pub fn find_matching_bracket(&self, cursor: usize) -> Option<usize> {
        let total_chars = self.rope.len_chars();
        if cursor >= total_chars {
            return None;
        }
        let line_idx = self.rope.char_to_line(cursor);
        let line_start = self.rope.line_to_char(line_idx);
        let line_end = line_start + self.rope.line(line_idx).len_chars();

        let bracket_chars = ['(', ')', '{', '}', '[', ']'];
        let mut start_pos = None;
        for pos in cursor..line_end {
            let ch = self.rope.char(pos);
            if bracket_chars.contains(&ch) {
                start_pos = Some(pos);
                break;
            }
        }
        let pos = start_pos?;
        let ch = self.rope.char(pos);
        let (target, forward) = match ch {
            '(' => (')', true),
            ')' => ('(', false),
            '{' => ('}', true),
            '}' => ('{', false),
            '[' => (']', true),
            ']' => ('[', false),
            _ => return None,
        };

        let mut depth = 0;
        if forward {
            for (i, c) in self.rope.chars_at(pos).enumerate() {
                if c == ch {
                    depth += 1;
                } else if c == target {
                    depth -= 1;
                    if depth == 0 {
                        return Some(pos + i);
                    }
                }
            }
        } else {
            let mut curr = pos;
            loop {
                let c = self.rope.char(curr);
                if c == ch {
                    depth += 1;
                } else if c == target {
                    depth -= 1;
                    if depth == 0 {
                        return Some(curr);
                    }
                }
                if curr == 0 {
                    break;
                }
                curr -= 1;
            }
        }
        None
    }

    /// Returns `(open_or_anchor_pos, matching_pos)` when the cursor is directly on or
    /// immediately after a bracket (`()`, `[]`, `{}`) and its matching counterpart exists
    /// within a bounded scan window (20,000 chars) so rendering never stalls on huge files.
    pub fn matching_bracket_pair(&self) -> Option<(usize, usize)> {
        let total_chars = self.rope.len_chars();
        if total_chars == 0 {
            return None;
        }
        let is_bracket = |c: char| matches!(c, '(' | ')' | '[' | ']' | '{' | '}');

        // Prefer the character directly under the cursor; otherwise check the character
        // immediately before the cursor (standard IDE behavior after typing `foo()`).
        let anchor = if self.cursor < total_chars && is_bracket(self.rope.char(self.cursor)) {
            self.cursor
        } else if self.cursor > 0 && self.cursor <= total_chars && is_bracket(self.rope.char(self.cursor - 1)) {
            self.cursor - 1
        } else {
            return None;
        };

        let ch = self.rope.char(anchor);
        let (target, forward) = match ch {
            '(' => (')', true),
            ')' => ('(', false),
            '[' => (']', true),
            ']' => ('[', false),
            '{' => ('}', true),
            '}' => ('{', false),
            _ => return None,
        };

        const MAX_SCAN_CHARS: usize = 20_000;
        let mut depth = 0usize;
        if forward {
            for (i, c) in self.rope.chars_at(anchor).take(MAX_SCAN_CHARS).enumerate() {
                if c == ch {
                    depth += 1;
                } else if c == target {
                    depth -= 1;
                    if depth == 0 {
                        return Some((anchor, anchor + i));
                    }
                }
            }
        } else {
            let mut curr = anchor;
            let mut steps = 0usize;
            loop {
                let c = self.rope.char(curr);
                if c == ch {
                    depth += 1;
                } else if c == target {
                    depth -= 1;
                    if depth == 0 {
                        return Some((curr, anchor));
                    }
                }
                if curr == 0 || steps >= MAX_SCAN_CHARS {
                    break;
                }
                curr -= 1;
                steps += 1;
            }
        }
        None
    }

    fn closing_pair_for(ch: char) -> Option<char> {
        match ch {
            '(' => Some(')'),
            '[' => Some(']'),
            '{' => Some('}'),
            '"' => Some('"'),
            '\'' => Some('\''),
            '`' => Some('`'),
            _ => None,
        }
    }

    fn is_closing_delimiter(ch: char) -> bool {
        matches!(ch, ')' | ']' | '}' | '"' | '\'' | '`')
    }

    fn is_empty_auto_close_pair(left: char, right: char) -> bool {
        Self::closing_pair_for(left) == Some(right)
    }

    /// Interactive text insertion with optional auto-closing brackets & quotes:
    /// - When `auto_close` is enabled and a selection is active, typing an opener wraps the
    ///   selected text with the matching pair (keeping inner text selected) in 1 Undo step.
    /// - Typing a closing delimiter that already sits immediately after the cursor skips over it.
    /// - Typing an opening bracket/quote inserts its closing pair (avoiding misfires like
    ///   English contractions `don't` or mid-word typing) and places the cursor inside.
    /// - Falls back to [`Self::insert_typed`] / grouped selection replacement otherwise.
    pub fn insert_with_auto_close(&mut self, text: &str, auto_close: bool) {
        if self.read_only || text.is_empty() {
            return;
        }

        let single_char = {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        };

        if auto_close {
            if let Some(ch) = single_char {
                // 1. Selection wrapping: wrap active selection with matching pair
                if let Some(range) = self.selection.clone() {
                    if range.start < range.end {
                        if let Some(close) = Self::closing_pair_for(ch) {
                            let selected = self.rope.slice(range.clone()).to_string();
                            let inner_chars = selected.chars().count();
                            let wrapped = format!("{}{}{}", ch, selected, close);
                            self.with_undo_group(|ed| {
                                ed.replace(range.clone(), &wrapped);
                            });
                            let inner_start = range.start + 1;
                            let inner_end = inner_start + inner_chars;
                            self.selection_anchor = Some(inner_start);
                            self.selection = Some(inner_start..inner_end);
                            self.cursor = inner_end;
                            return;
                        }
                    }
                } else {
                    let total_chars = self.rope.len_chars();
                    let next_char = if self.cursor < total_chars {
                        Some(self.rope.char(self.cursor))
                    } else {
                        None
                    };
                    let prev_char = if self.cursor > 0 {
                        Some(self.rope.char(self.cursor - 1))
                    } else {
                        None
                    };

                    // 2. Skip-over existing closing delimiter right after cursor
                    if Self::is_closing_delimiter(ch) && next_char == Some(ch) {
                        let is_quote = matches!(ch, '"' | '\'' | '`');
                        // For quotes, skip over unless immediately escaped with `\`
                        let escaped = is_quote && prev_char == Some('\\');
                        if !escaped {
                            self.break_undo_group();
                            self.cursor += 1;
                            self.selection = None;
                            self.selection_anchor = None;
                            return;
                        }
                    }

                    // 3. Auto-insert closing pair when followed by EOF, whitespace, or closing/punctuation
                    if let Some(close) = Self::closing_pair_for(ch) {
                        let next_allows = match next_char {
                            None => true,
                            Some(n) => {
                                n.is_whitespace()
                                    || matches!(n, ')' | ']' | '}' | ',' | ';' | '.' | ':' | '"' | '\'' | '`')
                            }
                        };
                        let is_quote = matches!(ch, '"' | '\'' | '`');
                        let prev_allows = if is_quote {
                            // Never auto-close quotes after identifier chars (e.g. `don't`, `foo'`, `r"`) or `\`
                            match prev_char {
                                None => true,
                                Some(p) => !p.is_alphanumeric() && p != '_' && p != '\\' && p != ch,
                            }
                        } else {
                            true
                        };

                        if next_allows && prev_allows {
                            let pair = format!("{}{}", ch, close);
                            let pos = self.cursor;
                            self.with_undo_group(|ed| {
                                ed.insert(pos, &pair);
                            });
                            self.cursor = pos + 1;
                            self.selection = None;
                            self.selection_anchor = None;
                            return;
                        }
                    }
                }
            }
        }

        // Standard insertion (grouped when replacing selection, word-grouped when typing)
        if let Some(range) = self.selection.clone() {
            self.with_undo_group(|ed| {
                ed.delete(range);
                ed.insert(ed.cursor, text);
            });
        } else {
            self.insert_typed(self.cursor, text);
        }
    }

    /// Interactive Backspace with optional empty-pair deletion (`(|)` -> `|`) as a single Undo step.
    pub fn backspace_with_auto_close(&mut self, auto_close: bool) {
        if self.read_only {
            return;
        }
        if auto_close && self.selection.is_none() && self.cursor > 0 && self.cursor < self.rope.len_chars() {
            let left = self.rope.char(self.cursor - 1);
            let right = self.rope.char(self.cursor);
            if Self::is_empty_auto_close_pair(left, right) {
                let start = self.cursor - 1;
                let end = self.cursor + 1;
                self.with_undo_group(|ed| {
                    ed.delete(start..end);
                });
                return;
            }
        }
        self.backspace_typed();
    }

    /// Returns the character range of a Vim text object at the cursor position.
    /// `obj` can be:
    /// - `'w'`: word
    /// - `'W'`: WORD (whitespace-delimited)
    /// - `'"'`, `'\''`, '`': quoted string
    /// - `'('`, `')'`, `'b'`: round brackets / parentheses
    /// - `'['`, `']'`: square brackets
    /// - `'{'`, `'}'`, `'B'`: curly braces
    /// - `'<'`, `'>'`: angle brackets
    /// `inside`: `true` for `i` (inner), `false` for `a` (around/outer)
    pub fn get_text_object_range(&self, obj: char, inside: bool) -> Option<Range<usize>> {
        let len = self.rope.len_chars();
        if len == 0 {
            return None;
        }
        let pos = self.cursor.min(len.saturating_sub(1));

        match obj {
            'w' => {
                let is_word_char = |c: char| c.is_alphanumeric() || c == '_';
                let is_ws = |c: char| c.is_whitespace();
                let ch = self.rope.char(pos);

                let (start, end) = if is_word_char(ch) {
                    let mut s = pos;
                    while s > 0 && is_word_char(self.rope.char(s - 1)) {
                        s -= 1;
                    }
                    let mut e = pos;
                    while e < len && is_word_char(self.rope.char(e)) {
                        e += 1;
                    }
                    (s, e)
                } else if is_ws(ch) {
                    let mut s = pos;
                    while s > 0 && is_ws(self.rope.char(s - 1)) {
                        s -= 1;
                    }
                    let mut e = pos;
                    while e < len && is_ws(self.rope.char(e)) {
                        e += 1;
                    }
                    (s, e)
                } else {
                    let mut s = pos;
                    while s > 0 && !is_word_char(self.rope.char(s - 1)) && !is_ws(self.rope.char(s - 1)) {
                        s -= 1;
                    }
                    let mut e = pos;
                    while e < len && !is_word_char(self.rope.char(e)) && !is_ws(self.rope.char(e)) {
                        e += 1;
                    }
                    (s, e)
                };

                if inside {
                    Some(start..end)
                } else {
                    let mut e = end;
                    while e < len && is_ws(self.rope.char(e)) && self.rope.char(e) != '\n' {
                        e += 1;
                    }
                    if e > end {
                        Some(start..e)
                    } else {
                        let mut s = start;
                        while s > 0 && is_ws(self.rope.char(s - 1)) && self.rope.char(s - 1) != '\n' {
                            s -= 1;
                        }
                        Some(s..end)
                    }
                }
            }
            'W' => {
                let is_ws = |c: char| c.is_whitespace();
                let ch = self.rope.char(pos);

                let (start, end) = if is_ws(ch) {
                    let mut s = pos;
                    while s > 0 && is_ws(self.rope.char(s - 1)) { s -= 1; }
                    let mut e = pos;
                    while e < len && is_ws(self.rope.char(e)) { e += 1; }
                    (s, e)
                } else {
                    let mut s = pos;
                    while s > 0 && !is_ws(self.rope.char(s - 1)) { s -= 1; }
                    let mut e = pos;
                    while e < len && !is_ws(self.rope.char(e)) { e += 1; }
                    (s, e)
                };

                if inside {
                    Some(start..end)
                } else {
                    let mut e = end;
                    while e < len && is_ws(self.rope.char(e)) && self.rope.char(e) != '\n' {
                        e += 1;
                    }
                    if e > end {
                        Some(start..e)
                    } else {
                        let mut s = start;
                        while s > 0 && is_ws(self.rope.char(s - 1)) && self.rope.char(s - 1) != '\n' {
                            s -= 1;
                        }
                        Some(s..end)
                    }
                }
            }
            '"' | '\'' | '`' => {
                let quote = obj;
                let line_idx = self.rope.char_to_line(pos);
                let line_start = self.rope.line_to_char(line_idx);
                let line_end = line_start + self.rope.line(line_idx).len_chars();

                let mut quotes = Vec::new();
                for p in line_start..line_end {
                    if self.rope.char(p) == quote {
                        let mut backslash_count = 0;
                        let mut b_pos = p;
                        while b_pos > line_start && self.rope.char(b_pos - 1) == '\\' {
                            backslash_count += 1;
                            b_pos -= 1;
                        }
                        if backslash_count % 2 == 0 {
                            quotes.push(p);
                        }
                    }
                }

                if quotes.len() < 2 {
                    return None;
                }

                let mut target_pair = None;
                for pair in quotes.chunks_exact(2) {
                    let (q1, q2) = (pair[0], pair[1]);
                    if pos >= q1 && pos <= q2 {
                        target_pair = Some((q1, q2));
                        break;
                    }
                }
                if target_pair.is_none() {
                    for pair in quotes.chunks_exact(2) {
                        let (q1, q2) = (pair[0], pair[1]);
                        if q1 > pos {
                            target_pair = Some((q1, q2));
                            break;
                        }
                    }
                }

                let (q1, q2) = target_pair?;
                if inside {
                    Some((q1 + 1)..q2)
                } else {
                    Some(q1..(q2 + 1))
                }
            }
            '(' | ')' | 'b' | '[' | ']' | '{' | '}' | 'B' | '<' | '>' => {
                let (open_ch, close_ch) = match obj {
                    '(' | ')' | 'b' => ('(', ')'),
                    '[' | ']' => ('[', ']'),
                    '{' | '}' | 'B' => ('{', '}'),
                    '<' | '>' => ('<', '>'),
                    _ => unreachable!(),
                };

                let mut curr = pos;
                let mut target_open = None;

                loop {
                    let ch = self.rope.char(curr);
                    if ch == open_ch {
                        let mut depth = 0;
                        let mut found_close = None;
                        for (i, c) in self.rope.chars_at(curr).enumerate() {
                            if c == open_ch {
                                depth += 1;
                            } else if c == close_ch {
                                depth -= 1;
                                if depth == 0 {
                                    found_close = Some(curr + i);
                                    break;
                                }
                            }
                        }
                        if let Some(close_pos) = found_close {
                            if close_pos >= pos {
                                target_open = Some((curr, close_pos));
                                break;
                            }
                        }
                    }
                    if curr == 0 { break; }
                    curr -= 1;
                }

                let (o, c) = target_open?;
                if inside {
                    Some((o + 1)..c)
                } else {
                    Some(o..(c + 1))
                }
            }
            _ => None,
        }
    }

    /// Delete all lines matching (or not matching if `invert` is true) the given regex `pattern`.
    /// Returns the number of lines deleted, or a regex error.
    pub fn global_delete(&mut self, pattern: &str, invert: bool) -> Result<usize, regex::Error> {
        let re = regex::Regex::new(pattern)?;
        if self.read_only {
            return Ok(0);
        }
        let total_lines = self.rope.len_lines();
        let mut new_text = String::new();
        let mut deleted_count = 0;
        let mut trailing_nl = false;
        let mut last_kept_had_nl = false;

        for (idx, line_slice) in self.rope.lines().enumerate() {
            let line_str = line_slice.to_string();
            // Skip ropey's phantom empty trailing slice after a final line ending
            if idx + 1 == total_lines && line_str.is_empty() && trailing_nl {
                break;
            }
            let (content, ending) = Self::strip_trailing_nl(&line_str);
            trailing_nl = ending.is_some();
            let is_match = re.is_match(content);
            let should_delete = if invert { !is_match } else { is_match };
            if should_delete {
                deleted_count += 1;
            } else {
                new_text.push_str(content);
                if let Some(nl) = ending {
                    new_text.push_str(nl);
                    last_kept_had_nl = true;
                } else {
                    last_kept_had_nl = false;
                }
            }
        }

        if deleted_count == 0 {
            return Ok(0);
        }

        if !trailing_nl && last_kept_had_nl {
            let trimmed_len = Self::strip_trailing_nl(&new_text).0.len();
            new_text.truncate(trimmed_len);
        }

        self.with_undo_group(|this| {
            let len = this.rope.len_chars();
            this.delete(0..len);
            if !new_text.is_empty() {
                this.insert(0, &new_text);
            }
        });
        self.cursor = self.cursor.min(self.rope.len_chars());
        self.selection = None;
        self.selection_anchor = None;

        Ok(deleted_count)
    }

    pub fn search_word_at_cursor(&mut self, forward: bool) {
        let range = self.find_word_bounds(self.cursor);
        let word = self.rope.slice(range).to_string();
        if word.is_empty() {
            return;
        }
        let query = crate::search::SearchQuery {
            pattern: word,
            flags: crate::search::SearchFlags {
                match_case: true,
                whole_word: true,
                use_regex: false,
            },
        };
        self.find_results = self.search(&query);
        if !self.find_results.is_empty() {
            if forward {
                let idx = self.find_results.iter().position(|m| m.char_range.start > self.cursor).unwrap_or(0);
                self.current_match_idx = Some(idx);
                let m = &self.find_results[idx];
                self.cursor = m.char_range.start;
                self.selection = Some(m.char_range.clone());
            } else {
                let idx = self.find_results.iter().rposition(|m| m.char_range.start < self.cursor).unwrap_or(self.find_results.len() - 1);
                self.current_match_idx = Some(idx);
                let m = &self.find_results[idx];
                self.cursor = m.char_range.start;
                self.selection = Some(m.char_range.clone());
            }
        }
    }

    pub fn find_next_match(&mut self) {
        if self.find_results.is_empty() {
            return;
        }
        let idx = match self.current_match_idx {
            Some(i) => (i + 1) % self.find_results.len(),
            None => 0,
        };
        self.current_match_idx = Some(idx);
        let len = self.rope.len_chars();
        let m = &self.find_results[idx];
        let start = m.char_range.start.min(len);
        let end = m.char_range.end.min(len).max(start);
        self.cursor = start;
        self.selection_anchor = Some(start);
        self.selection = Some(start..end);
    }

    pub fn find_prev_match(&mut self) {
        if self.find_results.is_empty() {
            return;
        }
        let idx = match self.current_match_idx {
            Some(i) if i == 0 || i > self.find_results.len() => self.find_results.len() - 1,
            Some(i) => i - 1,
            None => 0,
        };
        self.current_match_idx = Some(idx);
        let len = self.rope.len_chars();
        let m = &self.find_results[idx];
        let start = m.char_range.start.min(len);
        let end = m.char_range.end.min(len).max(start);
        self.cursor = start;
        self.selection_anchor = Some(start);
        self.selection = Some(start..end);
    }

    pub fn indent_line(&mut self, line: usize, expand_tab: bool, tab_size: usize) {
        if line >= self.line_count() {
            return;
        }
        let line_start = self.rope.line_to_char(line);
        let text = if expand_tab {
            " ".repeat(tab_size)
        } else {
            "\t".to_string()
        };
        self.insert(line_start, &text);
    }

    pub fn unindent_line(&mut self, line: usize, tab_size: usize) {
        if line >= self.line_count() {
            return;
        }
        let line_start = self.rope.line_to_char(line);
        let line_slice = self.rope.line(line);
        let line_str = line_slice.to_string();
        if line_str.starts_with('\t') {
            self.delete(line_start..line_start + 1);
        } else {
            let spaces = line_str.chars().take_while(|c| *c == ' ').take(tab_size).count();
            if spaces > 0 {
                self.delete(line_start..line_start + spaces);
            }
        }
    }

    pub fn indent_range(&mut self, start_line: usize, end_line: usize, expand_tab: bool, tab_size: usize) {
        if self.read_only {
            return;
        }
        let (s, e) = if start_line <= end_line { (start_line, end_line) } else { (end_line, start_line) };
        let last = e.min(self.line_count().saturating_sub(1));
        self.with_undo_group(|this| {
            for l in s..=last {
                this.indent_line(l, expand_tab, tab_size);
            }
        });
    }

    pub fn unindent_range(&mut self, start_line: usize, end_line: usize, tab_size: usize) {
        if self.read_only {
            return;
        }
        let (s, e) = if start_line <= end_line { (start_line, end_line) } else { (end_line, start_line) };
        let last = e.min(self.line_count().saturating_sub(1));
        self.with_undo_group(|this| {
            for l in s..=last {
                this.unindent_line(l, tab_size);
            }
        });
    }

    /// Returns the inclusive `(start_line, end_line)` range covered by the active selection,
    /// or `(cursor_line, cursor_line)` when nothing is selected.
    ///
    /// If a selection ends exactly at column 0 of a subsequent line (e.g. triple-click or
    /// Shift+Down line selection), that trailing line is excluded so line operations affect
    /// only the visually highlighted lines.
    pub fn selected_line_bounds(&self) -> (usize, usize) {
        if let Some(range) = &self.selection {
            if range.start < range.end {
                let start_line = self.rope.char_to_line(range.start);
                let mut end_line = self.rope.char_to_line(range.end);
                if end_line > start_line && range.end == self.rope.line_to_char(end_line) {
                    end_line -= 1;
                }
                return (start_line, end_line);
            }
        }
        let line = self.rope.char_to_line(self.cursor.min(self.rope.len_chars()));
        (line, line)
    }

    /// Returns `true` when the active selection spans multiple lines (or contains a newline),
    /// indicating that pressing `Tab` should indent selected lines rather than replace text.
    pub fn has_multiline_selection(&self) -> bool {
        if let Some(range) = &self.selection {
            if range.start < range.end {
                let s_line = self.rope.char_to_line(range.start);
                let e_line = self.rope.char_to_line(range.end);
                return e_line > s_line;
            }
        }
        false
    }

    /// Indents the active selection's lines (or current line) as a single Undo transaction,
    /// preserving and adjusting the cursor and selection offsets.
    pub fn indent_selection_or_line(&mut self, expand_tab: bool, tab_size: usize) -> bool {
        if self.read_only {
            return false;
        }
        let orig_cursor = self.cursor;
        let orig_selection = self.selection.clone();
        let orig_anchor = self.selection_anchor;
        let (start_line, end_line) = self.selected_line_bounds();
        let first_line_start = self.rope.line_to_char(start_line);
        let last = end_line.min(self.line_count().saturating_sub(1));
        let indent_text = if expand_tab {
            " ".repeat(tab_size.max(1))
        } else {
            "\t".to_string()
        };
        let indent_chars = indent_text.chars().count();
        let mut total_added = 0usize;
        let mut added_before_start = 0usize;
        let mut added_before_cursor = 0usize;

        self.with_undo_group(|this| {
            for l in start_line..=last {
                let line_start = this.rope.line_to_char(l);
                this.insert(line_start, &indent_text);
                total_added += indent_chars;
                if l == start_line {
                    added_before_start = indent_chars;
                }
                if line_start <= orig_cursor + added_before_cursor {
                    added_before_cursor += indent_chars;
                }
            }
        });

        if let Some(sel) = orig_selection {
            // Keep a selection that starts at column 0 anchored at column 0 so the newly
            // inserted indentation on the first line stays included symmetrically with the
            // remaining selected lines.
            let new_start = if sel.start == first_line_start {
                sel.start
            } else {
                sel.start + added_before_start
            };
            let new_end = sel.end + total_added;
            self.selection = Some(new_start..new_end);
            self.selection_anchor = orig_anchor.map(|a| {
                if a <= sel.start {
                    new_start
                } else {
                    new_end
                }
            });
            self.cursor = if orig_cursor <= sel.start {
                new_start
            } else {
                new_end
            };
        } else {
            self.cursor = orig_cursor + added_before_cursor;
            self.selection = None;
            self.selection_anchor = None;
        }
        total_added > 0
    }

    /// Unindents the active selection's lines (or current line) as a single Undo transaction,
    /// preserving and adjusting the cursor and selection offsets.
    pub fn unindent_selection_or_line(&mut self, tab_size: usize) -> bool {
        if self.read_only {
            return false;
        }
        let orig_cursor = self.cursor;
        let orig_selection = self.selection.clone();
        let orig_anchor = self.selection_anchor;
        let (start_line, end_line) = self.selected_line_bounds();
        let last = end_line.min(self.line_count().saturating_sub(1));
        let tab_w = tab_size.max(1);

        let mut total_removed = 0usize;
        let mut removed_first_line = 0usize;
        let mut removed_before_cursor = 0usize;
        let mut removed_before_sel_end = 0usize;
        let orig_cursor_line = self.rope.char_to_line(orig_cursor.min(self.rope.len_chars()));
        let orig_cursor_col = orig_cursor.saturating_sub(self.rope.line_to_char(orig_cursor_line));
        let orig_sel_start_col = orig_selection
            .as_ref()
            .map(|s| s.start.saturating_sub(self.rope.line_to_char(start_line)))
            .unwrap_or(0);
        let orig_sel_end_info = orig_selection.as_ref().map(|s| {
            let end_clamped = s.end.min(self.rope.len_chars());
            let end_line = self.rope.char_to_line(end_clamped);
            let end_col = end_clamped.saturating_sub(self.rope.line_to_char(end_line));
            (end_line, end_col)
        });

        self.with_undo_group(|this| {
            for l in start_line..=last {
                let line_start = this.rope.line_to_char(l);
                let line_str = this.rope.line(l).to_string();
                let remove_count = if line_str.starts_with('\t') {
                    1
                } else {
                    line_str.chars().take_while(|c| *c == ' ').take(tab_w).count()
                };
                if remove_count > 0 {
                    this.delete(line_start..line_start + remove_count);
                    total_removed += remove_count;
                    if l == start_line {
                        removed_first_line = remove_count;
                    }
                    if l < orig_cursor_line {
                        removed_before_cursor += remove_count;
                    } else if l == orig_cursor_line {
                        removed_before_cursor += remove_count.min(orig_cursor_col);
                    }
                    if let Some((sel_end_line, sel_end_col)) = orig_sel_end_info {
                        if l < sel_end_line {
                            removed_before_sel_end += remove_count;
                        } else if l == sel_end_line {
                            removed_before_sel_end += remove_count.min(sel_end_col);
                        }
                    }
                }
            }
        });

        if total_removed == 0 {
            self.cursor = orig_cursor;
            self.selection = orig_selection;
            self.selection_anchor = orig_anchor;
            return false;
        }

        if let Some(sel) = orig_selection {
            let start_shift = removed_first_line.min(orig_sel_start_col);
            let new_start = sel.start.saturating_sub(start_shift);
            let new_end = sel.end.saturating_sub(removed_before_sel_end).max(new_start);
            self.selection = Some(new_start..new_end);
            self.selection_anchor = orig_anchor.map(|a| {
                if a <= sel.start { new_start } else { new_end }
            });
            self.cursor = if orig_cursor <= sel.start { new_start } else { new_end };
        } else {
            self.cursor = orig_cursor.saturating_sub(removed_before_cursor);
            self.selection = None;
            self.selection_anchor = None;
        }
        true
    }

    fn preferred_newline_str(&self) -> &'static str {
        match self.line_ending {
            LineEnding::Crlf => "\r\n",
            LineEnding::Cr => "\r",
            LineEnding::Lf => "\n",
        }
    }

    fn strip_trailing_nl(s: &str) -> (&str, Option<&str>) {
        if let Some(stripped) = s.strip_suffix("\r\n") {
            (stripped, Some("\r\n"))
        } else if let Some(stripped) = s.strip_suffix('\n') {
            (stripped, Some("\n"))
        } else if let Some(stripped) = s.strip_suffix('\r') {
            (stripped, Some("\r"))
        } else {
            (s, None)
        }
    }

    /// Moves the current line (or all lines touched by the active selection) up by 1 line
    /// (`Alt+Up`), preserving cursor/selection offsets as a single Undo step.
    pub fn move_lines_up(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        let (start_line, end_line) = self.selected_line_bounds();
        if start_line == 0 {
            return false;
        }

        let orig_cursor = self.cursor;
        let orig_selection = self.selection.clone();
        let orig_anchor = self.selection_anchor;

        let above_line = start_line - 1;
        let above_start = self.rope.line_to_char(above_line);
        let block_start = self.rope.line_to_char(start_line);
        let block_end = if end_line + 1 < self.rope.len_lines() {
            self.rope.line_to_char(end_line + 1)
        } else {
            self.rope.len_chars()
        };

        let above_raw = self.rope.slice(above_start..block_start).to_string();
        let block_raw = self.rope.slice(block_start..block_end).to_string();
        let (above_body, above_nl) = Self::strip_trailing_nl(&above_raw);
        let (block_body, block_nl) = Self::strip_trailing_nl(&block_raw);
        let sep = above_nl.unwrap_or_else(|| self.preferred_newline_str());

        let mut reordered = String::with_capacity(above_raw.len() + block_raw.len());
        reordered.push_str(block_body);
        reordered.push_str(sep);
        reordered.push_str(above_body);
        if let Some(nl) = block_nl {
            reordered.push_str(nl);
        }

        let shift_up = above_raw.chars().count();
        self.with_undo_group(|this| {
            this.replace(above_start..block_end, &reordered);
        });

        let max_chars = self.rope.len_chars();
        self.cursor = orig_cursor.saturating_sub(shift_up).min(max_chars);
        self.selection = orig_selection.map(|r| {
            let s = r.start.saturating_sub(shift_up).min(max_chars);
            let e = r.end.saturating_sub(shift_up).min(max_chars);
            s..e
        });
        self.selection_anchor = orig_anchor.map(|a| a.saturating_sub(shift_up).min(max_chars));
        true
    }

    /// Moves the current line (or all lines touched by the active selection) down by 1 line
    /// (`Alt+Down`), preserving cursor/selection offsets as a single Undo step.
    pub fn move_lines_down(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        let (start_line, end_line) = self.selected_line_bounds();
        let total_lines = self.rope.len_lines();
        let below_line = end_line + 1;
        if below_line >= total_lines {
            return false;
        }
        // Ropey reports a trailing empty line when the file ends with `\n`; don't swap past it.
        if below_line == total_lines - 1 && self.rope.line(below_line).len_chars() == 0 {
            return false;
        }

        let orig_cursor = self.cursor;
        let orig_selection = self.selection.clone();
        let orig_anchor = self.selection_anchor;

        let block_start = self.rope.line_to_char(start_line);
        let below_start = self.rope.line_to_char(below_line);
        let below_end = if below_line + 1 < total_lines {
            self.rope.line_to_char(below_line + 1)
        } else {
            self.rope.len_chars()
        };

        let block_raw = self.rope.slice(block_start..below_start).to_string();
        let below_raw = self.rope.slice(below_start..below_end).to_string();
        let (block_body, block_nl) = Self::strip_trailing_nl(&block_raw);
        let (below_body, below_nl) = Self::strip_trailing_nl(&below_raw);
        let sep = block_nl.unwrap_or_else(|| self.preferred_newline_str());

        let mut reordered = String::with_capacity(block_raw.len() + below_raw.len());
        reordered.push_str(below_body);
        reordered.push_str(sep);
        reordered.push_str(block_body);
        if let Some(nl) = below_nl {
            reordered.push_str(nl);
        }

        let shift_down = below_body.chars().count() + sep.chars().count();
        self.with_undo_group(|this| {
            this.replace(block_start..below_end, &reordered);
        });

        let max_chars = self.rope.len_chars();
        self.cursor = (orig_cursor + shift_down).min(max_chars);
        self.selection = orig_selection.map(|r| {
            let s = (r.start + shift_down).min(max_chars);
            let e = (r.end + shift_down).min(max_chars);
            s..e
        });
        self.selection_anchor = orig_anchor.map(|a| (a + shift_down).min(max_chars));
        true
    }

    /// Duplicates the active selection inline, or duplicates the current line directly below
    /// (`Cmd/Ctrl+Shift+D`), as a single Undo step.
    pub fn duplicate_line_or_selection(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        if let Some(range) = self.selection.clone() {
            if range.start < range.end {
                let text = self.rope.slice(range.clone()).to_string();
                let len_chars = text.chars().count();
                self.with_undo_group(|this| {
                    this.insert(range.end, &text);
                });
                let new_start = range.end;
                let new_end = range.end + len_chars;
                self.selection_anchor = Some(new_start);
                self.selection = Some(new_start..new_end);
                self.cursor = new_end;
                return true;
            }
        }

        let line = self.rope.char_to_line(self.cursor.min(self.rope.len_chars()));
        let line_start = self.rope.line_to_char(line);
        let col = self.cursor.saturating_sub(line_start);
        let line_raw = self.rope.line(line).to_string();
        let (line_body, line_nl) = Self::strip_trailing_nl(&line_raw);
        let sep = line_nl.unwrap_or_else(|| self.preferred_newline_str());

        let insert_pos = line_start + line_body.chars().count();
        let to_insert = format!("{}{}", sep, line_body);
        self.with_undo_group(|this| {
            this.insert(insert_pos, &to_insert);
        });

        let dup_line_start = insert_pos + sep.chars().count();
        self.cursor = (dup_line_start + col.min(line_body.chars().count())).min(self.rope.len_chars());
        self.selection = None;
        self.selection_anchor = None;
        true
    }

    /// Deletes the current line or all lines touched by the active selection (`Cmd/Ctrl+Shift+K`)
    /// as a single Undo step, clamping the cursor onto the surviving line.
    pub fn delete_lines(&mut self) -> bool {
        if self.read_only || self.rope.len_chars() == 0 {
            return false;
        }
        let (start_line, end_line) = self.selected_line_bounds();
        let orig_col = self.cursor.saturating_sub(self.rope.line_to_char(
            self.rope.char_to_line(self.cursor.min(self.rope.len_chars())),
        ));

        let mut del_start = self.rope.line_to_char(start_line);
        let del_end = if end_line + 1 < self.rope.len_lines() {
            self.rope.line_to_char(end_line + 1)
        } else {
            self.rope.len_chars()
        };

        // If deleting the final line without a trailing newline, also delete the preceding newline
        // so no stray empty line is left behind.
        if del_end == self.rope.len_chars() && del_start > 0 {
            let prev_line_raw = self.rope.line(start_line - 1).to_string();
            let (_, prev_nl) = Self::strip_trailing_nl(&prev_line_raw);
            if let Some(nl) = prev_nl {
                del_start = del_start.saturating_sub(nl.chars().count());
            }
        }

        if del_start >= del_end {
            return false;
        }

        self.with_undo_group(|this| {
            this.delete(del_start..del_end);
        });

        let target_line = start_line.min(self.line_count().saturating_sub(1));
        let max_col = self.get_line_max_col(target_line);
        self.cursor = self.line_col_to_char(target_line, orig_col.min(max_col));
        self.selection = None;
        self.selection_anchor = None;
        true
    }

    pub fn toggle_case_at_cursor(&mut self) {
        if self.read_only || self.cursor >= self.rope.len_chars() {
            return;
        }
        let ch = self.rope.char(self.cursor);
        if ch == '\n' || ch == '\r' {
            return;
        }
        let swapped = if ch.is_uppercase() {
            ch.to_lowercase().to_string()
        } else {
            ch.to_uppercase().to_string()
        };
        let pos = self.cursor;
        self.with_undo_group(|this| {
            this.delete(pos..pos + 1);
            this.insert(pos, &swapped);
        });
        let (line, col) = self.char_to_line_col(self.cursor);
        let max_col = self.get_line_max_col(line);
        if col > max_col {
            self.cursor = self.line_col_to_char(line, max_col);
        }
    }

    pub fn change_case_range(&mut self, range: std::ops::Range<usize>, upper: Option<bool>) {
        if self.read_only {
            return;
        }
        let end = range.end.min(self.rope.len_chars());
        if range.start >= end {
            return;
        }
        let clamped = range.start..end;
        let slice = self.rope.slice(clamped.clone()).to_string();
        let transformed: String = match upper {
            Some(true) => slice.to_uppercase(),
            Some(false) => slice.to_lowercase(),
            None => slice.chars().map(|c| {
                if c.is_uppercase() {
                    c.to_lowercase().to_string()
                } else {
                    c.to_uppercase().to_string()
                }
            }).collect(),
        };
        self.with_undo_group(|this| {
            this.delete(clamped.clone());
            this.insert(clamped.start, &transformed);
        });
        self.cursor = clamped.start;
    }

    pub fn find_inline_char(&self, cursor: usize, ch: char, forward: bool, till: bool) -> Option<usize> {
        if cursor >= self.rope.len_chars() {
            return None;
        }
        let line = self.rope.char_to_line(cursor);
        let line_start = self.rope.line_to_char(line);
        let line_len = self.rope.line(line).len_chars();
        let line_end = line_start + line_len;

        if forward {
            if cursor + 1 >= line_end {
                return None;
            }
            for pos in (cursor + 1)..line_end {
                let c = self.rope.char(pos);
                if c == '\n' || c == '\r' {
                    break;
                }
                if c == ch {
                    if till {
                        return Some(pos.saturating_sub(1).max(cursor));
                    } else {
                        return Some(pos);
                    }
                }
            }
        } else {
            if cursor == line_start {
                return None;
            }
            let mut curr = cursor.saturating_sub(1);
            loop {
                let c = self.rope.char(curr);
                if c == ch {
                    if till {
                        return Some((curr + 1).min(cursor));
                    } else {
                        return Some(curr);
                    }
                }
                if curr == line_start {
                    break;
                }
                curr -= 1;
            }
        }
        None
    }

    pub fn find_and_record_inline_char(&mut self, ch: char, forward: bool, till: bool) -> Option<usize> {
        self.last_inline_find = Some((ch, forward, till));
        self.find_inline_char(self.cursor, ch, forward, till)
    }

    pub fn repeat_inline_find(&mut self, reverse: bool) -> Option<usize> {
        if let Some((ch, forward, till)) = self.last_inline_find {
            let actual_forward = if reverse { !forward } else { forward };
            self.find_inline_char(self.cursor, ch, actual_forward, till)
        } else {
            None
        }
    }

    pub fn set_mark(&mut self, mark: char) -> bool {
        let normalized = mark.to_ascii_lowercase();
        if normalized.is_ascii_lowercase() {
            self.marks.insert(normalized, self.cursor.min(self.rope.len_chars()));
            true
        } else {
            false
        }
    }

    pub fn jump_to_mark(&mut self, mark: char, line_only: bool, extend_selection: bool) -> bool {
        let target_pos = if mark == '\'' || mark == '`' {
            self.jump_origin
        } else {
            let normalized = mark.to_ascii_lowercase();
            self.marks.get(&normalized).copied()
        };

        if let Some(pos) = target_pos {
            let clamped = pos.min(self.rope.len_chars());
            let final_target = if line_only {
                let line = self.rope.char_to_line(clamped);
                let line_str = self.rope.line(line).to_string();
                let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                self.line_col_to_char(line, indent)
            } else {
                clamped
            };

            self.jump_origin = Some(self.cursor);
            if extend_selection {
                self.ensure_selection();
                self.cursor = final_target;
                self.update_selection();
            } else {
                self.cursor = final_target;
                self.selection = None;
                self.selection_anchor = None;
            }
            true
        } else {
            false
        }
    }

    pub fn move_to_next_paragraph(&mut self, extend_selection: bool) {
        if self.rope.len_chars() == 0 { return; }
        let num_lines = self.rope.len_lines();
        let cur_line = self.rope.char_to_line(self.cursor);
        
        let is_blank = |line_idx: usize| -> bool {
            if line_idx >= num_lines { return true; }
            let s = self.rope.line(line_idx).to_string();
            s.trim().is_empty()
        };

        let mut line = cur_line;
        // If currently on blank lines, skip them
        while line < num_lines && is_blank(line) {
            line += 1;
        }
        // Then move through text lines until blank line or EOF
        while line < num_lines && !is_blank(line) {
            line += 1;
        }

        let target_line = line.min(num_lines.saturating_sub(1));
        let target = self.rope.line_to_char(target_line);
        if extend_selection {
            self.ensure_selection();
            self.cursor = target;
            self.update_selection();
        } else {
            self.cursor = target;
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_to_prev_paragraph(&mut self, extend_selection: bool) {
        if self.rope.len_chars() == 0 { return; }
        let cur_line = self.rope.char_to_line(self.cursor);
        if cur_line == 0 {
            self.cursor = 0;
            if extend_selection { self.update_selection(); } else { self.selection = None; self.selection_anchor = None; }
            return;
        }

        let is_blank = |line_idx: usize| -> bool {
            let s = self.rope.line(line_idx).to_string();
            s.trim().is_empty()
        };

        let mut line = cur_line.saturating_sub(1);
        // If immediately on blank lines, skip upward
        while line > 0 && is_blank(line) {
            line -= 1;
        }
        // Then move upward through text lines until blank line or top
        while line > 0 && !is_blank(line) {
            line -= 1;
        }

        let target = self.rope.line_to_char(line);
        if extend_selection {
            self.ensure_selection();
            self.cursor = target;
            self.update_selection();
        } else {
            self.cursor = target;
            self.selection = None;
            self.selection_anchor = None;
        }
    }

    pub fn move_to_next_sentence(&mut self, extend_selection: bool) {
        let len = self.rope.len_chars();
        if len == 0 { return; }
        if extend_selection { self.ensure_selection(); } else { self.selection = None; self.selection_anchor = None; }

        let mut pos = self.cursor;
        if pos >= len { return; }

        let is_sentence_end_char = |c: char| matches!(c, '.' | '!' | '?');
        let is_close_bracket_quote = |c: char| matches!(c, ')' | ']' | '}' | '"' | '\'');

        // Step 1: Scan forward for next sentence ending
        while pos < len {
            let c = self.rope.char(pos);
            // Paragraph boundary (double newline) also ends sentence
            if c == '\n' {
                if pos + 1 < len && self.rope.char(pos + 1) == '\n' {
                    pos += 2;
                    while pos < len && (self.rope.char(pos) == ' ' || self.rope.char(pos) == '\t' || self.rope.char(pos) == '\n' || self.rope.char(pos) == '\r') {
                        pos += 1;
                    }
                    self.cursor = pos.min(len);
                    if extend_selection { self.update_selection(); }
                    return;
                }
            }

            if is_sentence_end_char(c) {
                let mut after_punct = pos + 1;
                while after_punct < len && is_close_bracket_quote(self.rope.char(after_punct)) {
                    after_punct += 1;
                }
                if after_punct < len {
                    let next_c = self.rope.char(after_punct);
                    if next_c == ' ' || next_c == '\t' || next_c == '\n' || next_c == '\r' {
                        // Found sentence end! Move past following whitespace to start of next sentence
                        let mut next_start = after_punct;
                        while next_start < len && (self.rope.char(next_start) == ' ' || self.rope.char(next_start) == '\t' || self.rope.char(next_start) == '\n' || self.rope.char(next_start) == '\r') {
                            next_start += 1;
                        }
                        if next_start > self.cursor {
                            self.cursor = next_start.min(len);
                            if extend_selection { self.update_selection(); }
                            return;
                        }
                    }
                }
            }
            pos += 1;
        }

        self.cursor = len;
        if extend_selection { self.update_selection(); }
    }

    pub fn move_to_prev_sentence(&mut self, extend_selection: bool) {
        let len = self.rope.len_chars();
        if len == 0 { return; }
        if extend_selection { self.ensure_selection(); } else { self.selection = None; self.selection_anchor = None; }

        let cur = self.cursor;
        if cur == 0 { return; }

        let is_sentence_end_char = |c: char| matches!(c, '.' | '!' | '?');
        let is_close_bracket_quote = |c: char| matches!(c, ')' | ']' | '}' | '"' | '\'');

        // Helper to check if a sentence ending occurs ending at or before end_idx
        // Return Some(start_of_next_sentence)
        // We scan backwards from cur.
        let mut target = 0;
        let mut scan = 0;
        while scan < cur {
            // Check paragraph break
            if self.rope.char(scan) == '\n' && scan + 1 < cur && self.rope.char(scan + 1) == '\n' {
                let mut start = scan + 2;
                while start < cur && (self.rope.char(start) == ' ' || self.rope.char(start) == '\t' || self.rope.char(start) == '\n' || self.rope.char(start) == '\r') {
                    start += 1;
                }
                if start < cur {
                    target = start;
                }
                scan += 1;
                continue;
            }

            if is_sentence_end_char(self.rope.char(scan)) {
                let mut after_punct = scan + 1;
                while after_punct < cur && is_close_bracket_quote(self.rope.char(after_punct)) {
                    after_punct += 1;
                }
                if after_punct < cur {
                    let next_c = self.rope.char(after_punct);
                    if next_c == ' ' || next_c == '\t' || next_c == '\n' || next_c == '\r' {
                        let mut next_start = after_punct;
                        while next_start < cur && (self.rope.char(next_start) == ' ' || self.rope.char(next_start) == '\t' || self.rope.char(next_start) == '\n' || self.rope.char(next_start) == '\r') {
                            next_start += 1;
                        }
                        if next_start < cur {
                            target = next_start;
                        }
                    }
                }
            }
            scan += 1;
        }

        self.cursor = target;
        if extend_selection { self.update_selection(); }
    }

    /// Performs Ex range substitution (e.g. `s/pattern/replacement/g`).
    /// Returns `Ok(count)` with the number of substitutions made, or an error message.
    pub fn substitute_range(
        &mut self,
        start_line_1based: usize,
        end_line_1based: usize,
        pattern: &str,
        replacement: &str,
        global: bool,
        ignore_case: bool,
    ) -> Result<usize, String> {
        if self.read_only {
            return Err("File is read-only".to_string());
        }
        if pattern.is_empty() {
            return Err("Empty pattern".to_string());
        }

        let num_lines = self.rope.len_lines();
        if num_lines == 0 {
            return Ok(0);
        }

        let start_line = start_line_1based.saturating_sub(1).min(num_lines.saturating_sub(1));
        let end_line = end_line_1based.saturating_sub(1).min(num_lines.saturating_sub(1));
        let (min_line, max_line) = if start_line <= end_line {
            (start_line, end_line)
        } else {
            (end_line, start_line)
        };

        let mut builder = regex::RegexBuilder::new(pattern);
        builder.case_insensitive(ignore_case);
        let re = builder.build().map_err(|e| format!("Invalid regex: {}", e))?;

        let mut total_subs = 0;
        let mut last_match_line: Option<usize> = None;

        // Process from max_line down to min_line in a single atomic Undo transaction
        self.with_undo_group(|this| {
            for line_idx in (min_line..=max_line).rev() {
                let line_slice = this.rope.line(line_idx);
                let line_str = line_slice.to_string();
                let line_start_char = this.rope.line_to_char(line_idx);

                // Separate line content from line ending so line endings aren't replaced accidentally
                let (content, ending) = if let Some(stripped) = line_str.strip_suffix("\r\n") {
                    (stripped, "\r\n")
                } else if let Some(stripped) = line_str.strip_suffix('\n') {
                    (stripped, "\n")
                } else if let Some(stripped) = line_str.strip_suffix('\r') {
                    (stripped, "\r")
                } else {
                    (line_str.as_str(), "")
                };

                // Expand captures directly against the full `content` so boundary assertions
                // like `\B` and capture groups work accurately without re-matching isolated slices.
                let matches: Vec<(usize, usize, String)> = if global {
                    re.captures_iter(content)
                        .filter_map(|caps| {
                            let m = caps.get(0)?;
                            let mut expanded = String::new();
                            caps.expand(replacement, &mut expanded);
                            Some((m.start(), m.end(), expanded))
                        })
                        .collect()
                } else if let Some(caps) = re.captures(content) {
                    if let Some(m) = caps.get(0) {
                        let mut expanded = String::new();
                        caps.expand(replacement, &mut expanded);
                        vec![(m.start(), m.end(), expanded)]
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };

                if matches.is_empty() {
                    continue;
                }

                total_subs += matches.len();

                // Reconstruct the new line text
                let mut new_content = String::new();
                let mut last_idx = 0;
                for (m_start, m_end, repl_text) in &matches {
                    new_content.push_str(&content[last_idx..*m_start]);
                    new_content.push_str(repl_text);
                    last_idx = *m_end;
                }
                new_content.push_str(&content[last_idx..]);
                new_content.push_str(ending);

                let old_line_len_chars = line_slice.len_chars();
                let line_range = line_start_char..(line_start_char + old_line_len_chars);
                this.replace(line_range, &new_content);

                if last_match_line.is_none() {
                    last_match_line = Some(line_idx);
                }
            }
        });

        if let Some(line_idx) = last_match_line {
            let clamped_line = line_idx.min(self.rope.len_lines().saturating_sub(1));
            self.cursor = self.rope.line_to_char(clamped_line).min(self.rope.len_chars());
        }

        Ok(total_subs)
    }
}

/// Normalizes a character typed in Vi normal/visual/command mode,
/// converting full-width (Zenkaku) characters, full-width symbols,
/// and Japanese IME key outputs to their ASCII equivalents.
pub fn normalize_vi_char(c: char) -> char {
    match c {
        // Full-width ASCII: ！ (U+FF01) through ～ (U+FF5E)
        '\u{FF01}'..='\u{FF5E}' => {
            char::from_u32(c as u32 - 0xFF01 + 0x21).unwrap_or(c)
        }
        // Ideographic full-width space
        '\u{3000}' => ' ',
        // Japanese IME Romaji/Hiragana key outputs
        'い' | 'イ' => 'i',
        'あ' | 'ア' => 'a',
        'え' | 'エ' => 'e',
        'お' | 'オ' => 'o',
        'う' | 'ウ' => 'u',
        // Japanese Nakaguro (slash key on Japanese layout)
        '・' => '/',
        // Wave dash / full-width tilde
        '〜' => '~',
        _ => c,
    }
}

/// Normalizes a key string typed in Vi normal/visual/command mode.
pub fn normalize_vi_key(key: &str) -> String {
    match key {
        "っ" | "ッ" => "dd".to_string(),
        "・" => "/".to_string(),
        "〜" => "~".to_string(),
        "　" => " ".to_string(),
        s if s.chars().count() == 1 => {
            let c = s.chars().next().unwrap();
            normalize_vi_char(c).to_string()
        }
        s => s.chars().map(normalize_vi_char).collect(),
    }
}

/// Resolves a raw key string and modifiers into the canonical input key or character,
/// taking into account whether vi mode is active, the current Vi mode, and whether
/// vi command (:ex) line mode is active.
pub fn resolve_key_stroke(raw_key: &str, shift: bool, vi_mode: Option<ViMode>, in_vi_cmd: bool) -> String {
    let is_insert = vi_mode == Some(ViMode::Insert);
    let is_vi_normal_or_visual = vi_mode.is_some() && !is_insert && !in_vi_cmd;

    if is_vi_normal_or_visual {
        let n = normalize_vi_key(raw_key);
        if shift && n.len() == 1 {
            n.to_uppercase()
        } else {
            n
        }
    } else if in_vi_cmd {
        if raw_key == "space" {
            " ".to_string()
        } else if raw_key.chars().count() == 1 {
            let norm = normalize_vi_char(raw_key.chars().next().unwrap());
            if shift && norm.is_ascii_lowercase() {
                norm.to_ascii_uppercase().to_string()
            } else {
                norm.to_string()
            }
        } else {
            raw_key.to_string()
        }
    } else {
        // Standard text editor input (vi Insert mode or vi-disabled regular editor mode)
        if shift && raw_key.len() == 1 {
            raw_key.to_uppercase()
        } else {
            raw_key.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_editor_insert_undo_redo() {
        let mut editor = Editor::new();
        assert_eq!(editor.rope.to_string(), "");
        assert!(!editor.is_modified());

        editor.insert(0, "Hello");
        assert_eq!(editor.rope.to_string(), "Hello");
        assert!(editor.is_modified());

        editor.undo();
        assert_eq!(editor.rope.to_string(), "");
        assert!(!editor.is_modified());

        editor.redo();
        assert_eq!(editor.rope.to_string(), "Hello");
        assert!(editor.is_modified());
    }

    #[test]
    fn test_editor_delete_undo_redo() {
        let mut editor = Editor::new();
        editor.insert(0, "Hello World");
        editor.saved_undo_len = editor.undo_stack.len();
        editor.modified_since_save = false;
        assert!(!editor.is_modified());

        editor.delete(5..11);
        assert_eq!(editor.rope.to_string(), "Hello");
        assert!(editor.is_modified());

        editor.undo();
        assert_eq!(editor.rope.to_string(), "Hello World");
        assert!(!editor.is_modified());

        editor.redo();
        assert_eq!(editor.rope.to_string(), "Hello");
        assert!(editor.is_modified());
    }

    #[test]
    fn test_undo_limit() {
        let mut editor = Editor::new();
        for i in 0..1005 {
            editor.insert(i, "a");
        }
        assert_eq!(editor.undo_stack.len(), 1000);
        assert!(editor.is_modified());
        
        // Undo all available
        for _ in 0..1000 {
            editor.undo();
        }
        assert_eq!(editor.undo_stack.len(), 0);
        // Should still be modified because we can't get back to original empty state
        assert!(editor.is_modified());
    }

    #[test]
    fn test_wrap_line() {
        let mut editor = Editor::new();
        editor.insert(0, "abcdefghij"); // 10 chars
        let wraps = editor.wrap_line(0, 4, 4); // width 4
        assert_eq!(wraps.len(), 3);
        assert_eq!(wraps[0], 0..4); // abcd
        assert_eq!(wraps[1], 4..8); // efgh
        assert_eq!(wraps[2], 8..10); // ij

        // Test with trailing newline
        let mut editor_nl = Editor::new();
        editor_nl.insert(0, "abcdefghij\n");
        let wraps_nl = editor_nl.wrap_line(0, 4, 4);
        assert_eq!(wraps_nl.len(), 3);
        assert_eq!(wraps_nl[0], 0..4);
        assert_eq!(wraps_nl[1], 4..8);
        assert_eq!(wraps_nl[2], 8..10); // newline stripped from range

        // Test with Japanese wide characters
        let mut editor_ja = Editor::new();
        editor_ja.insert(0, "Markdown (マークダウン) とは、プレーンテキスト形式で書式付きテキストを記述する軽量マークアップ言語である。\n");
        let wraps_ja = editor_ja.wrap_line(0, 96, 4);
        assert_eq!(wraps_ja.len(), 2);
        let line_chars: Vec<char> = editor_ja.rope.line(0).chars().collect();
        let chunk0: String = line_chars[wraps_ja[0].clone()].iter().collect();
        let chunk1: String = line_chars[wraps_ja[1].clone()].iter().collect();
        assert!(chunk0.ends_with('言'));
        assert_eq!(chunk1, "語である。");
    }

    #[test]
    fn test_move_cursor_vup_and_vdown() {
        let mut editor = Editor::new();
        editor.insert(0, "line 1 is a long sentence that will wrap\nline 2");
        // width 10
        let wraps = editor.wrap_line(0, 10, 4);
        assert!(wraps.len() > 1);

        editor.cursor = 0; // line 1 visual 0
        editor.move_cursor_vdown(10, 4, false);
        let (l, c) = editor.char_to_line_col(editor.cursor);
        assert_eq!(l, 0);
        assert_eq!(c, wraps[1].start);

        editor.move_cursor_vup(10, 4, false);
        assert_eq!(editor.cursor, 0);
    }

    #[test]
    fn test_syntax_detection_markdown() {
        let temp_dir = std::env::temp_dir();
        let md_file = temp_dir.join("test_led_syntax.md");
        std::fs::write(&md_file, "# Heading 1\n## Heading 2\n### Heading 3\n#### Heading 4\n##### Heading 5\n###### Heading 6\n`code`\n**bold**\n```\nlet x = 1;\n```\n* bullet\n- hyphen\n").unwrap();

        let editor = Editor::from_file(&md_file).unwrap();
        assert!(editor.syntax_highlighter.is_some());
        assert_eq!(editor.line_tokens.len(), 14);
        // Verify Heading1 through Heading6 tokens
        assert_eq!(editor.line_tokens[0].as_ref().unwrap()[0].token, crate::syntax::TokenType::Heading1);
        assert_eq!(editor.line_tokens[1].as_ref().unwrap()[0].token, crate::syntax::TokenType::Heading2);
        assert_eq!(editor.line_tokens[2].as_ref().unwrap()[0].token, crate::syntax::TokenType::Heading3);
        assert_eq!(editor.line_tokens[3].as_ref().unwrap()[0].token, crate::syntax::TokenType::Heading4);
        assert_eq!(editor.line_tokens[4].as_ref().unwrap()[0].token, crate::syntax::TokenType::Heading5);
        assert_eq!(editor.line_tokens[5].as_ref().unwrap()[0].token, crate::syntax::TokenType::Heading6);
        // Verify inline code token (inline_code)
        assert_eq!(editor.line_tokens[6].as_ref().unwrap()[0].token, crate::syntax::TokenType::InlineCode);
        // Verify bold token (bold)
        assert_eq!(editor.line_tokens[7].as_ref().unwrap()[0].token, crate::syntax::TokenType::Bold);
        // Verify code block tokens (code_block)
        assert_eq!(editor.line_tokens[8].as_ref().unwrap()[0].token, crate::syntax::TokenType::CodeBlock);
        // Verify list marker tokens (list_marker)
        assert_eq!(editor.line_tokens[11].as_ref().unwrap()[0].token, crate::syntax::TokenType::ListMarker);
        assert_eq!(editor.line_tokens[11].as_ref().unwrap()[0].byte_range, 0..1);
        assert_eq!(editor.line_tokens[12].as_ref().unwrap()[0].token, crate::syntax::TokenType::ListMarker);
        assert_eq!(editor.line_tokens[12].as_ref().unwrap()[0].byte_range, 0..1);
        let _ = std::fs::remove_file(&md_file);
    }

    #[test]
    fn test_syntax_detection_json() {
        let temp_dir = std::env::temp_dir();
        let json_file = temp_dir.join("test_syntax_sample.json");
        std::fs::write(&json_file, r#"{"name": "zee", "fast": true}"#).unwrap();

        let editor = Editor::from_file(&json_file).unwrap();
        assert!(editor.syntax_highlighter.is_some());
        assert_eq!(editor.syntax_highlighter.as_ref().unwrap().def.meta.name, "JSON");
        assert_eq!(editor.line_tokens.len(), 1);
        assert!(!editor.line_tokens[0].as_ref().unwrap().is_empty());
        let _ = std::fs::remove_file(&json_file);
    }

    #[test]
    fn test_syntax_detection_shell_script() {
        let temp_dir = std::env::temp_dir();

        // 1. With .sh extension
        let sh_file = temp_dir.join("deploy.sh");
        std::fs::write(&sh_file, "if [ \"$1\" = \"prod\" ]; then\n  echo \"deploying\"\nfi\n").unwrap();
        let editor = Editor::from_file(&sh_file).unwrap();
        assert!(editor.syntax_highlighter.is_some());
        assert_eq!(editor.syntax_highlighter.as_ref().unwrap().def.meta.name, "Shell");
        assert!(!editor.line_tokens[0].as_ref().unwrap().is_empty());
        let _ = std::fs::remove_file(&sh_file);

        // 2. Extensionless file with shebang
        let bin_script = temp_dir.join("my-custom-cli");
        std::fs::write(&bin_script, "#!/usr/bin/env bash\nVAR=\"test\"\necho $VAR\n").unwrap();
        let editor = Editor::from_file(&bin_script).unwrap();
        assert!(editor.syntax_highlighter.is_some());
        assert_eq!(editor.syntax_highlighter.as_ref().unwrap().def.meta.name, "Shell");
        let _ = std::fs::remove_file(&bin_script);
    }

    #[test]
    fn test_syntax_detection_all_new_languages() {
        let temp_dir = std::env::temp_dir();

        let yaml_file = temp_dir.join("config.yaml");
        std::fs::write(&yaml_file, "name: zee\nversion: 0.1.9\n").unwrap();
        let ed_yaml = Editor::from_file(&yaml_file).unwrap();
        assert_eq!(ed_yaml.syntax_highlighter.as_ref().unwrap().def.meta.name, "YAML");
        let _ = std::fs::remove_file(&yaml_file);

        let ts_file = temp_dir.join("app.tsx");
        std::fs::write(&ts_file, "const App: React.FC = () => <div>Hello</div>;\n").unwrap();
        let ed_ts = Editor::from_file(&ts_file).unwrap();
        assert_eq!(ed_ts.syntax_highlighter.as_ref().unwrap().def.meta.name, "TypeScript");
        let _ = std::fs::remove_file(&ts_file);

        let c_file = temp_dir.join("main.c");
        std::fs::write(&c_file, "int main() { return 0; }\n").unwrap();
        let ed_c = Editor::from_file(&c_file).unwrap();
        assert_eq!(ed_c.syntax_highlighter.as_ref().unwrap().def.meta.name, "C");
        let _ = std::fs::remove_file(&c_file);

        let cpp_file = temp_dir.join("main.cpp");
        std::fs::write(&cpp_file, "#include <iostream>\nint main() { std::cout << \"Hi\"; }\n").unwrap();
        let ed_cpp = Editor::from_file(&cpp_file).unwrap();
        assert_eq!(ed_cpp.syntax_highlighter.as_ref().unwrap().def.meta.name, "C++");
        let _ = std::fs::remove_file(&cpp_file);

        let sql_file = temp_dir.join("query.sql");
        std::fs::write(&sql_file, "SELECT id, name FROM users WHERE active = true;\n").unwrap();
        let ed_sql = Editor::from_file(&sql_file).unwrap();
        assert_eq!(ed_sql.syntax_highlighter.as_ref().unwrap().def.meta.name, "SQL");
        let _ = std::fs::remove_file(&sql_file);
    }

    #[test]
    fn test_visual_col_helpers() {
        let mut editor = Editor::new();
        editor.insert(0, "a\tbc"); // a (0), \t (1-3), b (4), c (5)
        let range = 0..4; // "a\tb"
        assert_eq!(editor.get_visual_col(0, 0, &range, 4), 0);
        assert_eq!(editor.get_visual_col(0, 1, &range, 4), 1);
        assert_eq!(editor.get_visual_col(0, 2, &range, 4), 4); // after tab
        
        assert_eq!(editor.get_char_at_vcol(0, 0..4, 0, 4), 0);
        assert_eq!(editor.get_char_at_vcol(0, 0..4, 1, 4), 1);
        assert_eq!(editor.get_char_at_vcol(0, 0..4, 2, 4), 1); // during tab
        assert_eq!(editor.get_char_at_vcol(0, 0..4, 4, 4), 2); // after tab
    }

    #[test]
    fn test_visual_line_selection() {
        let mut editor = Editor::new();
        editor.insert(0, "line 1\nline 2\nline 3\n");
        editor.vi_mode = crate::ViMode::VisualLine;
        editor.cursor = 0;
        editor.ensure_selection();
        editor.cursor = 8; // on line 2
        editor.update_selection();
        assert_eq!(editor.selection, Some(0..14)); // covers line 1 and line 2
    }

    #[test]
    fn test_visual_block_selection_and_deletion() {
        let mut editor = Editor::new();
        editor.insert(0, "apple\nbanana\ncherry\n");
        editor.vi_mode = crate::ViMode::VisualBlock;
        editor.cursor = 0; // line 0, col 0
        editor.ensure_selection();
        // move to line 2, col 2 ('c')
        let pos = editor.line_col_to_char(2, 2);
        editor.cursor = pos;
        
        let ranges = editor.get_visual_block_ranges();
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0], 0..3); // "app"
        assert_eq!(ranges[1], 6..9); // "ban"
        assert_eq!(ranges[2], 13..16); // "che"
        
        let block_text = editor.get_visual_block_text();
        assert_eq!(block_text, "app\nban\nche");

        editor.delete_visual_block();
        assert_eq!(editor.rope.to_string(), "le\nana\nrry\n");
    }

    #[test]
    fn test_visual_block_insert() {
        let mut editor = Editor::new();
        editor.insert(0, "one\ntwo\nthree\n");
        editor.vi_mode = crate::ViMode::VisualBlock;
        editor.cursor = 0; // line 0, col 0
        editor.ensure_selection();
        let pos = editor.line_col_to_char(2, 0);
        editor.cursor = pos; // line 2, col 0

        editor.insert_visual_block("// ", false);
        assert_eq!(editor.rope.to_string(), "// one\n// two\n// three\n");
    }

    #[test]
    fn test_ensure_cursor_visible() {
        let mut editor = Editor::new();
        // 100 lines, each with 120 characters
        let content = (0..100)
            .map(|i| format!("Line {:03}: {}", i, "x".repeat(110)))
            .collect::<Vec<_>>()
            .join("\n");
        editor.insert(0, &content);

        // Move cursor to line 50, col 90
        let pos = editor.line_col_to_char(50, 90);
        editor.cursor = pos;

        // When word_wrap is false
        editor.ensure_cursor_visible(30, 80, false);
        assert!(editor.scroll_row <= 50);
        assert!(editor.scroll_row + 30 > 50);
        assert!(editor.scroll_col <= 90);
        assert!(editor.scroll_col + 80 > 90);

        // When word_wrap is true, scroll_col is reset to 0
        editor.ensure_cursor_visible(30, 80, true);
        assert_eq!(editor.scroll_col, 0);
        assert!(editor.scroll_row <= 50);
        assert!(editor.scroll_row + 30 > 50);
    }

    #[test]
    fn test_transform_selection_or_buffer() {
        let mut editor = Editor::new();
        editor.insert(0, "hello world");
        
        // 1. Transform entire buffer
        editor.transform_selection_or_buffer(|t| t.to_uppercase());
        assert_eq!(editor.rope.to_string(), "HELLO WORLD");

        // Undo
        editor.undo();
        assert_eq!(editor.rope.to_string(), "hello world");

        // Redo
        editor.redo();
        assert_eq!(editor.rope.to_string(), "HELLO WORLD");

        // 2. Transform selection only
        editor.selection = Some(0..5); // "HELLO"
        editor.transform_selection_or_buffer(|t| t.to_lowercase());
        assert_eq!(editor.rope.to_string(), "hello WORLD");

        // Undo selection transform
        editor.undo();
        assert_eq!(editor.rope.to_string(), "HELLO WORLD");
    }

    #[test]
    fn test_cursor_line_col_multibyte_and_newlines() {
        let mut editor = Editor::new();
        // Insert Japanese and English text
        editor.insert(0, "こんにちは\nWorld 🌍!\n日本語とEnglish\n");

        // Line 0: "こんにちは\n" (5 chars + 1 newline)
        assert_eq!(editor.char_to_line_col(0), (0, 0));
        assert_eq!(editor.char_to_line_col(2), (0, 2));
        assert_eq!(editor.char_to_line_col(5), (0, 5));
        assert_eq!(editor.line_col_to_char(0, 0), 0);
        assert_eq!(editor.line_col_to_char(0, 2), 2);
        assert_eq!(editor.line_col_to_char(0, 5), 5);

        // Line 1: "World 🌍!\n" (9 chars)
        let l1_start = editor.line_col_to_char(1, 0);
        assert_eq!(l1_start, 6);
        assert_eq!(editor.char_to_line_col(6), (1, 0));
        assert_eq!(editor.char_to_line_col(12), (1, 6)); // '🌍' is char at index 6 in "World 🌍!"
        assert_eq!(editor.line_col_to_char(1, 6), 12);

        // Line 2: "日本語とEnglish\n"
        let l2_start = editor.line_col_to_char(2, 0);
        assert_eq!(editor.char_to_line_col(l2_start + 4), (2, 4));
        assert_eq!(editor.line_col_to_char(2, 4), l2_start + 4);
    }

    #[test]
    fn test_chunk_selection_and_cursor_split_logic() {
        // Test chunk splitting logic matching editor_view render_line_content
        let text = "function hello()";
        let chars: Vec<char> = text.chars().collect();
        let chunk_start_char = 10;
        let chunk_len = chars.len();

        // Cursor at column 8 in chunk ("function " -> cursor before 'h')
        let cursor_col = 9;
        let chunk_start_col = 0;
        assert!(cursor_col >= chunk_start_col && cursor_col <= chunk_start_col + chunk_len);
        let split_idx = cursor_col - chunk_start_col;
        let part1 = chars[..split_idx].iter().collect::<String>();
        let part2 = chars[split_idx..].iter().collect::<String>();
        assert_eq!(part1, "function ");
        assert_eq!(part2, "hello()");

        // Selection slicing logic
        // Selection is 12..17 ("uncti")
        let sel: std::ops::Range<usize> = 12..17;
        let sel_start = sel.start.saturating_sub(chunk_start_char);
        let sel_end = sel.end.saturating_sub(chunk_start_char);
        assert_eq!(sel_start, 2);
        assert_eq!(sel_end, 7);

        let before_sel = chars[..sel_start].iter().collect::<String>();
        let highlighted = chars[sel_start..sel_end.min(chunk_len)].iter().collect::<String>();
        let after_sel = chars[sel_end.min(chunk_len)..].iter().collect::<String>();
        assert_eq!(before_sel, "fu");
        assert_eq!(highlighted, "nctio");
        assert_eq!(after_sel, "n hello()");
    }

    #[test]
    fn test_cursor_overlay_position_and_text_stability() {
        let mut editor = Editor::new();
        let sample = "const message = 'Hello, 世界！';\t// Tab test\n";
        editor.insert(0, sample);

        let ascii_w: f32 = 8.428;
        let cjk_w: f32 = 14.0;
        let tab_size = 4;
        let line_len = editor.line(0).len_chars();
        let range = 0..line_len;

        // Verify that visual X offset increases monotonically and precisely without any split points
        let mut prev_x = 0.0;
        for col in 0..line_len {
            let vx = editor.get_visual_px(0, col, &range, ascii_w, cjk_w, tab_size);
            if col == 0 {
                assert_eq!(vx, 0.0);
            } else {
                assert!(vx > prev_x, "Cursor vx should strictly increase with column");
            }
            prev_x = vx;
        }

        // Verify wrapped line cursor row detection
        let max_w: f32 = 100.0;
        let wraps = editor.wrap_line_px(0, max_w, ascii_w, cjk_w, tab_size);
        let wraps_len = wraps.len();
        assert!(wraps_len > 1);

        for (v_idx, r) in wraps.iter().enumerate() {
            let is_last_vrow = v_idx == wraps_len - 1;
            for col in 0..line_len {
                let is_on_row = if is_last_vrow {
                    col >= r.start && col <= r.end
                } else {
                    col >= r.start && col < r.end
                };
                if col >= r.start && col < r.end {
                    assert!(is_on_row);
                }
            }
        }
    }

    #[test]
    fn test_mouse_hit_testing_calculation() {
        let mut editor = Editor::new();
        editor.insert(0, "Line 0: abcdef\nLine 1: 123456\nLine 2: 漢字テキスト\n");

        let line_height = 20.0_f32;
        let font_size = 14.0_f32;
        let char_width = font_size * 0.6; // 8.4
        let gutter_width = 52.0_f32;
        let sidebar_width = 220.0_f32;
        let top_offset = 36.0_f32; // tab_bar_height

        // Helper replicating mouse_pos_to_char_pos
        let mouse_to_char = |mouse_x: f32, mouse_y: f32, scroll_row: usize, scroll_col: usize| -> usize {
            let relative_y = mouse_y - top_offset;
            let line_idx = (relative_y / line_height).floor() as i32 + scroll_row as i32;
            let line_idx = line_idx.max(0).min(editor.line_count() as i32 - 1) as usize;

            let left_offset = sidebar_width + gutter_width;
            let relative_x = mouse_x - left_offset + (scroll_col as f32 * char_width);
            let col_idx = (relative_x / char_width).round() as i32;
            let col_idx = col_idx.max(0) as usize;

            editor.line_col_to_char(line_idx, col_idx)
        };

        // Click on Line 0, Col 0 (just past sidebar and gutter)
        let pos = mouse_to_char(sidebar_width + gutter_width + 1.0, top_offset + 5.0, 0, 0);
        assert_eq!(pos, 0);

        // Click on Line 1, Col 8 (mouse_y = top_offset + 25.0)
        let pos1 = mouse_to_char(sidebar_width + gutter_width + (char_width * 8.0), top_offset + 25.0, 0, 0);
        let (l, c) = editor.char_to_line_col(pos1);
        assert_eq!(l, 1);
        assert_eq!(c, 8);
    }

    #[test]
    fn test_visual_line_rendering_and_text_slicing() {
        let mut editor = Editor::new();
        let text = "Rust（ラスト）は、性能、信頼性、生産性を重視したマルチパラダイムの汎用プログラミング言語である。\n";
        editor.insert(0, text);

        let wraps = editor.wrap_line(0, 86, 4);
        assert_eq!(wraps.len(), 2);
        
        let line = editor.rope.line(0);
        let mut line_str = line.to_string();
        if line_str.ends_with('\n') {
            line_str.pop();
        }

        let char_offsets: Vec<usize> = line_str.char_indices().map(|(b, _)| b).collect();
        let total_chars = char_offsets.len();

        let slice_vrow = |range: std::ops::Range<usize>| -> String {
            let byte_start = if range.start >= total_chars { line_str.len() } else { char_offsets[range.start] };
            let byte_end = if range.end >= total_chars { line_str.len() } else { char_offsets[range.end] };
            line_str[byte_start..byte_end].to_string()
        };

        assert_eq!(slice_vrow(wraps[0].clone()), "Rust（ラスト）は、性能、信頼性、生産性を重視したマルチパラダイムの汎用プログラミング言");
        assert_eq!(slice_vrow(wraps[1].clone()), "語である。");
    }

    #[test]
    fn test_wrap_line_px_and_cursor_movement() {
        let mut editor = Editor::new();
        let text = "テキストエディタで手軽に書いた文書からHTMLを生成するために開発されたが、PowerPoint形式やLaTeX形式のファイルへ変換するソフトウェア（コンバータ) も開発されている。各コンバータの開発者によって拡張が施された各種の方言が存在する。\n";
        editor.insert(0, text);

        let ascii_w = 7.225;
        let cjk_w = 12.0;
        let max_w = 944.0;

        let wraps = editor.wrap_line_px(0, max_w, ascii_w, cjk_w, 4);
        assert_eq!(wraps.len(), 2);
        assert_eq!(wraps[0], 0..87);
        assert_eq!(wraps[1], 87..123);

        // Test cursor movement across pixel-wrapped visual lines
        editor.cursor = 0;
        editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, 4, false);
        let (line, col) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line, 0);
        assert_eq!(col, 87);

        editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, 4, false);
        let (line, col) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line, 0);
        assert_eq!(col, 0);
    }

    #[test]
    fn test_pixel_wrapping_prevents_premature_wrap_gap() {
        let mut editor = Editor::new();
        // Line 23 from sample.md
        let text = "テキストエディタで手軽に書いた文書からHTMLを生成するために開発されたが、PowerPoint形式やLaTeX形式のファイルへ変換するソフトウェア（コンバータ) も開発されている。各コンバータの開発者によって拡張が施された各種の方言が存在する。\n";
        editor.insert(0, text);

        let ascii_w: f32 = 7.225; // macOS 12pt Menlo monospace advance
        let cjk_w: f32 = 12.0;    // macOS 12pt Hiragino Sans advance
        let max_w: f32 = 944.0;   // Available viewport editor width

        // 1. Column-based wrapping (old approach) assumed 2 columns per CJK char:
        let wrap_cols = (max_w / ascii_w).floor() as usize; // 130 columns
        let old_wraps = editor.wrap_line(0, wrap_cols, 4);
        // The old approach wrapped at char 74 because 2 cols * 7.225 = 14.45px overestimated width by ~2.45px per CJK char
        assert_eq!(old_wraps[0].end, 74);

        // 2. Pixel-based wrapping (new approach) uses exact font metric advances:
        let new_wraps = editor.wrap_line_px(0, max_w, ascii_w, cjk_w, 4);
        assert_eq!(new_wraps[0].start, 0);
        // New approach packs up to char 87 (13 more characters in the line!)
        assert_eq!(new_wraps[0].end, 87);

        // Calculate the actual pixel width of the first line under new vs old wrapping:
        let calc_pixel_width = |range: std::ops::Range<usize>| -> f32 {
            let line = editor.line(0);
            let mut w: f32 = 0.0;
            for c in line.chars().skip(range.start).take(range.end - range.start) {
                if unicode_width::UnicodeWidthChar::width(c).unwrap_or(1) == 2 {
                    w += cjk_w;
                } else {
                    w += ascii_w;
                }
            }
            w
        };

        let old_rendered_w = calc_pixel_width(old_wraps[0].clone());
        let new_rendered_w = calc_pixel_width(new_wraps[0].clone());

        // Old wrap left a huge gap of > 140px (~146.7px)
        let old_gap = max_w - old_rendered_w;
        assert!(old_gap > 140.0, "Old wrapping should have left a premature wrap gap > 140px, was {}", old_gap);

        // New wrap leaves less than a single character width of gap (< 12px)
        let new_gap = max_w - new_rendered_w;
        assert!(new_gap < cjk_w, "New wrapping must fill the line within 1 character advance, gap was {}", new_gap);
        assert!(new_rendered_w <= max_w, "New wrapping must not exceed available width");
    }

    #[test]
    fn test_pure_cjk_wrapping_eliminates_gap() {
        let mut editor = Editor::new();
        // 66 Japanese characters
        let text = "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわをんアイウエオカキクケコサシスセソタチツテト\n";
        editor.insert(0, text);

        let ascii_w: f32 = 7.225;
        let cjk_w: f32 = 12.0;
        // Available width for exactly 40 CJK characters: 40 * 12.0 = 480.0px
        let max_w: f32 = 480.0;

        let wraps = editor.wrap_line_px(0, max_w, ascii_w, cjk_w, 4);
        assert_eq!(wraps[0].start, 0);
        assert_eq!(wraps[0].end, 40, "Exactly 40 fullwidth characters should fit in 480px");
        assert_eq!(wraps[1].start, 40);
        assert_eq!(wraps[1].end, 66);

        // Old column wrap would only fit 480 / 7.225 = 66 cols -> 33 CJK chars (leaving 7 * 12 = 84px gap)
        let old_wrap_cols = (max_w / ascii_w).floor() as usize;
        let old_wraps = editor.wrap_line(0, old_wrap_cols, 4);
        assert_eq!(old_wraps[0].end, 33);
        assert!(wraps[0].end > old_wraps[0].end);
    }

    #[test]
    fn test_pixel_visual_coordinate_roundtrip_and_snapping() {
        let mut editor = Editor::new();
        let text = "Hello世界！\tTestテスト\n";
        editor.insert(0, text);

        let ascii_w: f32 = 8.0;
        let cjk_w: f32 = 14.0;
        let tab_size = 4;
        let max_w: f32 = 500.0;

        let wraps = editor.wrap_line_px(0, max_w, ascii_w, cjk_w, tab_size);
        let range = wraps[0].clone();

        // Check roundtrip for every character: get_visual_px -> get_char_at_v_px returns the char
        let total_chars = range.end - range.start;
        for col in 0..total_chars {
            let vx = editor.get_visual_px(0, col, &range, ascii_w, cjk_w, tab_size);
            // Clicking slightly to the right of the start of the character (+1.0px) snaps to that character
            let found_char = editor.get_char_at_v_px(0, range.clone(), vx + 1.0, ascii_w, cjk_w, tab_size);
            assert_eq!(found_char, col, "Roundtrip failed for col {}", col);
        }

        // Clicking beyond the end of the line snaps to the end of the line (range.end)
        let far_x = 1000.0;
        let end_char = editor.get_char_at_v_px(0, range.clone(), far_x, ascii_w, cjk_w, tab_size);
        assert_eq!(end_char, range.end);
    }

    #[test]
    fn test_pixel_cursor_vertical_navigation_mixed_text() {
        let mut editor = Editor::new();
        // Line 0 has 20 ASCII chars
        // Line 1 has 20 CJK chars
        let text = "abcdefghijklmnopqrst\nあいうえおかきくけこさしすせそたちつてと\n";
        editor.insert(0, text);

        let ascii_w: f32 = 7.225;
        let cjk_w: f32 = 12.0;
        let tab_size = 4;
        let max_w: f32 = 200.0; // Lines will wrap into multiple visual lines

        let wraps_line0 = editor.wrap_line_px(0, max_w, ascii_w, cjk_w, tab_size);
        let wraps_line1 = editor.wrap_line_px(1, max_w, ascii_w, cjk_w, tab_size);
        assert!(!wraps_line0.is_empty());
        assert!(wraps_line1.len() >= 2);

        // Position cursor at col 10 in line 0
        editor.cursor = 10;
        let x0 = editor.get_visual_px(0, 10, &wraps_line0[0], ascii_w, cjk_w, tab_size);
        assert!((x0 - 72.25).abs() < 0.01);

        // Move down to Line 1 (CJK text)
        editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, false);
        let (l1, c1) = editor.char_to_line_col(editor.cursor);
        assert_eq!(l1, 1);
        // At ~72.25px in CJK text (each 12px), 72.25 / 12.0 = 6.02 -> col 6
        assert_eq!(c1, 6);

        // Move back up to Line 0
        editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, false);
        let (l0_again, c0_again) = editor.char_to_line_col(editor.cursor);
        assert_eq!(l0_again, 0);
        // Col 6 * 12.0 = 72.0px -> in ASCII text (each 7.225px), 72.0 / 7.225 = 9.96 -> snaps back to col 10!
        assert_eq!(c0_again, 10);
    }

    #[test]
    fn test_mouse_drag_selection_workflow() {
        let mut editor = Editor::new();
        editor.insert(0, "Hello World, this is a test.\n");

        // 1. Mouse down at character 6 ('W')
        let down_pos = 6;
        editor.cursor = down_pos;
        editor.selection = None;
        editor.selection_anchor = Some(down_pos);

        // 2. Mouse drag to character 11 ('d')
        let drag_pos1 = 11;
        editor.ensure_selection();
        editor.cursor = drag_pos1;
        editor.update_selection();
        assert_eq!(editor.selection, Some(6..11));
        assert_eq!(editor.selection_anchor, Some(6));

        // 3. Drag back to starting point (6)
        editor.cursor = 6;
        editor.update_selection();
        assert_eq!(editor.selection, None);
        // Anchor must NOT be lost!
        assert_eq!(editor.selection_anchor, Some(6));

        // 4. Drag backward to character 0 ('H')
        editor.cursor = 0;
        editor.update_selection();
        assert_eq!(editor.selection, Some(0..6));
        assert_eq!(editor.selection_anchor, Some(6));

        // 5. Drag forward to character 17 ('t')
        editor.cursor = 17;
        editor.update_selection();
        assert_eq!(editor.selection, Some(6..17));
        assert_eq!(editor.selection_anchor, Some(6));
    }

    #[test]
    fn test_find_matching_bracket() {
        let mut editor = Editor::new();
        editor.insert(0, "fn test(a: (i32, {b: [1, 2]})) -> bool { true }\n");

        // Cursor at index 7: '(' of fn test(
        assert_eq!(editor.find_matching_bracket(7), Some(29));
        // Cursor at matching ')' at index 29
        assert_eq!(editor.find_matching_bracket(29), Some(7));

        // Cursor at '{' of {b: ...} at index 17
        assert_eq!(editor.find_matching_bracket(17), Some(27));
        assert_eq!(editor.find_matching_bracket(27), Some(17));

        // Cursor at '[' at index 21
        assert_eq!(editor.find_matching_bracket(21), Some(26));
        assert_eq!(editor.find_matching_bracket(26), Some(21));

        // Cursor before bracket on the line (e.g. index 3 't' of test) finds first bracket '(' at 7 -> jumps to 29
        assert_eq!(editor.find_matching_bracket(3), Some(29));
    }

    #[test]
    fn test_search_word_and_navigate_matches() {
        let mut editor = Editor::new();
        editor.insert(0, "apple banana apple cherry apple date\n");

        // Cursor at first 'apple'
        editor.cursor = 2;
        editor.search_word_at_cursor(true);
        assert_eq!(editor.find_results.len(), 3);
        // Jump to next apple
        assert_eq!(editor.cursor, 13);

        // Next match
        editor.find_next_match();
        assert_eq!(editor.cursor, 26);

        // Wrap to first match
        editor.find_next_match();
        assert_eq!(editor.cursor, 0);

        // Previous match wraps to last match
        editor.find_prev_match();
        assert_eq!(editor.cursor, 26);
    }

    #[test]
    fn test_indent_and_unindent() {
        let mut editor = Editor::new();
        editor.insert(0, "line1\nline2\n");

        editor.indent_line(0, true, 4);
        assert_eq!(editor.rope.to_string(), "    line1\nline2\n");

        editor.unindent_line(0, 4);
        assert_eq!(editor.rope.to_string(), "line1\nline2\n");

        editor.indent_range(0, 1, false, 4);
        assert_eq!(editor.rope.to_string(), "\tline1\n\tline2\n");

        editor.unindent_range(0, 1, 4);
        assert_eq!(editor.rope.to_string(), "line1\nline2\n");
    }

    #[test]
    fn test_case_operations() {
        let mut editor = Editor::new();
        editor.insert(0, "Hello World\n");
        editor.cursor = 0;

        editor.toggle_case_at_cursor();
        assert_eq!(editor.rope.to_string(), "hello World\n");

        editor.change_case_range(0..5, Some(true));
        assert_eq!(editor.rope.to_string(), "HELLO World\n");

        editor.change_case_range(0..5, Some(false));
        assert_eq!(editor.rope.to_string(), "hello World\n");
    }

    #[test]
    fn test_find_inline_char() {
        let mut editor = Editor::new();
        editor.insert(0, "let foo = bar(baz);\n");

        // Forward 'f' from cursor 0 -> find 'b'
        assert_eq!(editor.find_inline_char(0, 'b', true, false), Some(10));
        // Forward 't' (till) from cursor 0 -> find 'b' (pos 9)
        assert_eq!(editor.find_inline_char(0, 'b', true, true), Some(9));

        // Backward 'F' from cursor 15 -> find 'b' at 14 ('baz')
        assert_eq!(editor.find_inline_char(15, 'b', false, false), Some(14));
        // Backward 'T' (till) from cursor 15 -> find 'b' at 14 -> till is 15
        assert_eq!(editor.find_inline_char(15, 'b', false, true), Some(15));
    }

    #[test]
    fn test_normalize_vi_char_and_key() {
        // Full-width Latin letters
        assert_eq!(normalize_vi_char('ｊ'), 'j');
        assert_eq!(normalize_vi_char('ｋ'), 'k');
        assert_eq!(normalize_vi_char('ｈ'), 'h');
        assert_eq!(normalize_vi_char('ｌ'), 'l');
        assert_eq!(normalize_vi_char('ｗ'), 'w');
        assert_eq!(normalize_vi_char('ｑ'), 'q');
        assert_eq!(normalize_vi_char('Ｇ'), 'G');

        // Full-width symbols
        assert_eq!(normalize_vi_char('：'), ':');
        assert_eq!(normalize_vi_char('／'), '/');
        assert_eq!(normalize_vi_char('・'), '/');
        assert_eq!(normalize_vi_char('〜'), '~');
        assert_eq!(normalize_vi_char('～'), '~');
        assert_eq!(normalize_vi_char('！'), '!');
        assert_eq!(normalize_vi_char('＄'), '$');
        assert_eq!(normalize_vi_char('％'), '%');
        assert_eq!(normalize_vi_char('＾'), '^');
        assert_eq!(normalize_vi_char('＊'), '*');
        assert_eq!(normalize_vi_char('\u{3000}'), ' ');

        // Full-width digits
        assert_eq!(normalize_vi_char('０'), '0');
        assert_eq!(normalize_vi_char('９'), '9');

        // Japanese Romaji/Kana outputs
        assert_eq!(normalize_vi_char('い'), 'i');
        assert_eq!(normalize_vi_char('イ'), 'i');
        assert_eq!(normalize_vi_char('あ'), 'a');
        assert_eq!(normalize_vi_char('ア'), 'a');
        assert_eq!(normalize_vi_char('お'), 'o');
        assert_eq!(normalize_vi_char('オ'), 'o');
        assert_eq!(normalize_vi_char('う'), 'u');
        assert_eq!(normalize_vi_char('ウ'), 'u');

        // normalize_vi_key tests
        assert_eq!(normalize_vi_key("っ"), "dd");
        assert_eq!(normalize_vi_key("ッ"), "dd");
        assert_eq!(normalize_vi_key("ｊ"), "j");
        assert_eq!(normalize_vi_key("い"), "i");
        assert_eq!(normalize_vi_key("・"), "/");
        assert_eq!(normalize_vi_key("：ｗｑ"), ":wq");
        assert_eq!(normalize_vi_key("："), ":");
    }

    #[test]
    fn test_resolve_key_stroke() {
        // 1. Regular non-vi editor or Insert mode:
        // Shift+e -> "E", e -> "e", space -> "space"
        assert_eq!(resolve_key_stroke("e", true, None, false), "E");
        assert_eq!(resolve_key_stroke("e", false, None, false), "e");
        assert_eq!(resolve_key_stroke("e", true, Some(ViMode::Insert), false), "E");
        assert_eq!(resolve_key_stroke("e", false, Some(ViMode::Insert), false), "e");
        assert_eq!(resolve_key_stroke("space", false, None, false), "space");

        // 2. Vi Normal mode:
        // Shift+e -> "E", e -> "e", Shift+g -> "G", g -> "g", Shift+4 ($) -> "$"
        assert_eq!(resolve_key_stroke("e", true, Some(ViMode::Normal), false), "E");
        assert_eq!(resolve_key_stroke("e", false, Some(ViMode::Normal), false), "e");
        assert_eq!(resolve_key_stroke("g", true, Some(ViMode::Normal), false), "G");
        assert_eq!(resolve_key_stroke("g", false, Some(ViMode::Normal), false), "g");
        // Japanese IME in Normal mode: "ｊ" -> "j", Shift + "ｊ" -> "J"
        assert_eq!(resolve_key_stroke("ｊ", false, Some(ViMode::Normal), false), "j");
        assert_eq!(resolve_key_stroke("ｊ", true, Some(ViMode::Normal), false), "J");
        assert_eq!(resolve_key_stroke("っ", false, Some(ViMode::Normal), false), "dd");

        // 3. Vi Command (:ex) mode:
        // Shift+e -> "E" (the bug report scenario!)
        assert_eq!(resolve_key_stroke("e", true, Some(ViMode::Normal), true), "E");
        assert_eq!(resolve_key_stroke("e", false, Some(ViMode::Normal), true), "e");
        assert_eq!(resolve_key_stroke("space", false, Some(ViMode::Normal), true), " ");
        // Japanese IME in Command mode: "ｗ" -> "w", Shift + "ｗ" -> "W"
        assert_eq!(resolve_key_stroke("ｗ", false, Some(ViMode::Normal), true), "w");
        assert_eq!(resolve_key_stroke("ｗ", true, Some(ViMode::Normal), true), "W");
        assert_eq!(resolve_key_stroke("・", false, Some(ViMode::Normal), true), "/");
        assert_eq!(resolve_key_stroke("：", false, Some(ViMode::Normal), true), ":");
    }

    #[test]
    fn test_japanese_kinsoku_shori_punctuation_and_brackets() {
        let mut editor = Editor::new();
        // Width 12 allows exactly 6 full-width (2-col) characters per line
        // Without kinsoku shori, "これは、テストです。" at width 6 cols (3 full-width chars) would break as:
        // Line 1: "これは" (3 chars, 6 cols)
        // Line 2: "、テス" (comma at start!)
        let text = "これは、テストです。";
        editor.insert(0, text);

        let wraps = editor.wrap_line(0, 6, 4);
        let chars: Vec<char> = text.chars().collect();
        for (i, range) in wraps.iter().enumerate() {
            let line_chunk: String = chars[range.clone()].iter().collect();
            let first_char = line_chunk.chars().next().unwrap();
            assert_ne!(first_char, '、', "Visual line {} must not start with '、'", i);
            assert_ne!(first_char, '。', "Visual line {} must not start with '。'", i);
        }

        // Check bracket kinsoku
        let bracket_text = "「これは、（テスト）です。」";
        let mut editor_bracket = Editor::new();
        editor_bracket.insert(0, bracket_text);
        let b_chars: Vec<char> = bracket_text.chars().collect();
        let b_wraps = editor_bracket.wrap_line(0, 8, 4); // 4 CJK chars per line
        for (i, range) in b_wraps.iter().enumerate() {
            let line_chunk: String = b_chars[range.clone()].iter().collect();
            let first_char = line_chunk.chars().next().unwrap();
            assert_ne!(first_char, '、', "Line {} must not start with comma", i);
            assert_ne!(first_char, '。', "Line {} must not start with period", i);
            assert_ne!(first_char, '）', "Line {} must not start with closing parenthesis", i);
            assert_ne!(first_char, '」', "Line {} must not start with closing quote", i);
            if i < b_wraps.len() - 1 {
                let last_char = line_chunk.chars().last().unwrap();
                assert_ne!(last_char, '「', "Line {} must not end with opening quote when text follows", i);
                assert_ne!(last_char, '（', "Line {} must not end with opening parenthesis when text follows", i);
            }
        }
    }

    #[test]
    fn test_english_word_wrapping_and_fallback() {
        let mut editor = Editor::new();
        let text = "The quick brown fox jumps over the lazy dog.";
        editor.insert(0, text);

        // Width 12
        let wraps = editor.wrap_line(0, 12, 4);
        let chars: Vec<char> = text.chars().collect();
        for range in &wraps {
            let chunk: String = chars[range.clone()].iter().collect();
            // Verify no words are sliced in the middle
            let words: Vec<&str> = chunk.split_whitespace().collect();
            for word in words {
                assert!(
                    ["The", "quick", "brown", "fox", "jumps", "over", "the", "lazy", "dog."].contains(&word),
                    "Word '{}' was split across lines in chunk '{}'", word, chunk
                );
            }
        }

        // Test emergency fallback for excessively long unbroken word
        let mut editor_long = Editor::new();
        editor_long.insert(0, "Supercalifragilisticexpialidocious");
        let wraps_long = editor_long.wrap_line(0, 10, 4);
        assert_eq!(wraps_long.len(), 4);
        assert_eq!(wraps_long[0], 0..10);
        assert_eq!(wraps_long[1], 10..20);
        assert_eq!(wraps_long[2], 20..30);
        assert_eq!(wraps_long[3], 30..34);
    }

    #[test]
    fn test_wrap_line_px_kinsoku_shori() {
        let mut editor = Editor::new();
        let text = "テキストエディタで手軽に書いた文書からHTMLを生成するために開発されたが、PowerPoint形式やLaTeX形式のファイルへ変換するソフトウェア（コンバータ）も開発されている。";
        editor.insert(0, text);

        let ascii_w = 7.225;
        let cjk_w = 12.0;
        let max_w = 400.0;

        let wraps = editor.wrap_line_px(0, max_w, ascii_w, cjk_w, 4);
        let chars: Vec<char> = text.chars().collect();
        for (i, range) in wraps.iter().enumerate() {
            let chunk: String = chars[range.clone()].iter().collect();
            let first_char = chunk.chars().next().unwrap();
            assert_ne!(first_char, '、', "Line {} in pixel wrap must not start with '、'", i);
            assert_ne!(first_char, '。', "Line {} in pixel wrap must not start with '。'", i);
            assert_ne!(first_char, '）', "Line {} in pixel wrap must not start with '）'", i);
            if i < wraps.len() - 1 {
                let last_char = chunk.chars().last().unwrap();
                assert_ne!(last_char, '（', "Line {} in pixel wrap must not end with '（'", i);
            }
        }
    }

    #[test]
    fn test_editor_reload_from_disk() {
        let temp_file = std::env::temp_dir().join("zee_test_reload.txt");
        std::fs::write(&temp_file, "Initial disk content\nLine 2").unwrap();

        let mut editor = Editor::from_file(&temp_file).unwrap();
        assert_eq!(editor.rope.to_string(), "Initial disk content\nLine 2");
        assert!(!editor.is_modified());

        // Modify buffer in editor
        editor.insert(0, "Changed: ");
        assert!(editor.is_modified());

        // Overwrite disk file from outside
        std::fs::write(&temp_file, "External update from git\nNew line").unwrap();

        // Reload
        editor.reload_from_disk().unwrap();
        assert_eq!(editor.rope.to_string(), "External update from git\nNew line");
        assert!(!editor.is_modified());

        let _ = std::fs::remove_file(temp_file);
    }

    #[test]
    fn test_cleanup_on_save() {
        let mut editor = Editor::new();
        editor.insert(0, "hello   \nworld\t\t \nfoo");
        
        // Trim trailing whitespace and ensure newline
        let modified = editor.cleanup_on_save(true, true);
        assert!(modified);
        assert_eq!(editor.rope.to_string(), "hello\nworld\nfoo\n");

        // Second cleanup does nothing
        let modified2 = editor.cleanup_on_save(true, true);
        assert!(!modified2);
        assert_eq!(editor.rope.to_string(), "hello\nworld\nfoo\n");

        // Test with flag off
        let mut editor2 = Editor::new();
        editor2.insert(0, "line 1   \nline 2");
        let modified_off = editor2.cleanup_on_save(false, false);
        assert!(!modified_off);
        assert_eq!(editor2.rope.to_string(), "line 1   \nline 2");

        // Test only trim whitespace
        let mut editor3 = Editor::new();
        editor3.insert(0, "abc   \ndef   ");
        editor3.cleanup_on_save(true, false);
        assert_eq!(editor3.rope.to_string(), "abc\ndef");

        // Test only ensure newline
        let mut editor4 = Editor::new();
        editor4.insert(0, "abc");
        editor4.cleanup_on_save(false, true);
        assert_eq!(editor4.rope.to_string(), "abc\n");

        // Regression test: CRLF editor keeps in-memory rope LF-normalized during cleanup_on_save
        // while serializing CRLF bytes on disk via prepare_save_payload.
        let mut crlf_editor = Editor::new();
        crlf_editor.line_ending = LineEnding::Crlf;
        crlf_editor.insert(0, "hello   \nworld\t ");
        assert!(crlf_editor.cleanup_on_save(true, true));
        assert_eq!(crlf_editor.rope.to_string(), "hello\nworld\n");
        assert!(!crlf_editor.rope.to_string().contains('\r'));
        let payload = crlf_editor.prepare_save_payload(std::path::PathBuf::from("test.txt"), false, false);
        assert_eq!(std::str::from_utf8(&payload.bytes).unwrap(), "hello\r\nworld\r\n");
    }

    #[test]
    fn test_cleanup_on_save_skips_markdown_and_preserves_cursor_line() {
        // 1. Markdown file by extension (.md) must NEVER be altered on save, even when both options are ON
        let mut md_by_path = Editor::new();
        md_by_path.path = Some(std::path::PathBuf::from("notes.md"));
        let md_text = "- aaaa\n- bbbb \n- ";
        md_by_path.insert(0, md_text);
        let cursor_before = md_by_path.cursor;
        assert!(md_by_path.is_markdown());
        assert!(!md_by_path.cleanup_on_save(true, true));
        assert_eq!(md_by_path.rope.to_string(), md_text, "Markdown list item '- ' and trailing spaces must stay intact");
        assert_eq!(md_by_path.cursor, cursor_before);

        // 2. Untitled buffer with Markdown syntax highlighter must also skip cleanup_on_save
        let mut md_by_syntax = Editor::new();
        let md_def = crate::syntax::SyntaxDefinition::builtins()
            .into_iter()
            .find(|b| b.meta.name == "Markdown")
            .expect("Markdown syntax builtin");
        md_by_syntax.update_syntax(Some(crate::syntax::SyntaxHighlighter::new(md_def).unwrap()));
        let hard_break_md = "line 1  \n- ";
        md_by_syntax.insert(0, hard_break_md);
        assert!(md_by_syntax.is_markdown());
        assert!(!md_by_syntax.cleanup_on_save(true, true));
        assert_eq!(md_by_syntax.rope.to_string(), hard_break_md, "Markdown two-space hard break must stay intact");

        // 3. Non-Markdown (e.g. Go file) with cleanup enabled trims whitespace and adds final newline,
        //    AND keeps cursor at end of the original line instead of jumping onto a new blank line!
        let mut go_ed = Editor::new();
        go_ed.path = Some(std::path::PathBuf::from("main.go"));
        go_ed.insert(0, "package main   \n\nfunc main() {} ");
        assert!(!go_ed.is_markdown());
        // Cursor is at end of line 2 (after trailing space)
        let (line_before, _) = go_ed.char_to_line_col(go_ed.cursor);
        assert_eq!(line_before, 2);

        assert!(go_ed.cleanup_on_save(true, true));
        assert_eq!(go_ed.rope.to_string(), "package main\n\nfunc main() {}\n");
        let (line_after, col_after) = go_ed.char_to_line_col(go_ed.cursor);
        assert_eq!(line_after, 2, "Cursor must stay on line 2 instead of jumping to the appended blank line 3");
        assert_eq!(col_after, "func main() {}".len());

        // 4. Untitled plain-text buffer (path=None, syntax=None) saved via Save As to `.md` must skip cleanup on the first save
        let mut untitled_to_md = Editor::new();
        assert!(untitled_to_md.path.is_none());
        assert!(untitled_to_md.syntax_highlighter.is_none());
        assert!(!untitled_to_md.is_markdown());
        untitled_to_md.insert(0, md_text);
        let untitled_cursor = untitled_to_md.cursor;
        assert!(
            !untitled_to_md.cleanup_on_save_for_path(Some(std::path::Path::new("memo.md")), true, true),
            "First Save As from untitled plain text to memo.md must skip auto-formatting"
        );
        assert_eq!(untitled_to_md.rope.to_string(), md_text);
        assert_eq!(untitled_to_md.cursor, untitled_cursor);

        // Saving untitled plain-text buffer via Save As to `.go` with cleanup ON still formats and preserves cursor line
        let mut untitled_to_go = Editor::new();
        untitled_to_go.insert(0, "package main   \nfunc main() {} ");
        assert!(untitled_to_go.cleanup_on_save_for_path(Some(std::path::Path::new("main.go")), true, true));
        assert_eq!(untitled_to_go.rope.to_string(), "package main\nfunc main() {}\n");
        assert_eq!(untitled_to_go.char_to_line_col(untitled_to_go.cursor), (1, "func main() {}".len()));
    }

    #[test]
    fn test_posix_vi_motions_and_inline_find_repeat() {
        let mut editor = Editor::new();
        editor.insert(0, "  first line with foo bar foo\n    second line\n\tthird line");

        // Test move_to_first_non_blank
        editor.cursor = 0;
        editor.move_to_first_non_blank(false);
        assert_eq!(editor.cursor, 2); // 'f'

        // Test move_to_next_line_non_blank
        editor.move_to_next_line_non_blank(false);
        assert_eq!(editor.cursor, 34); // 's' of "second" (offset 30 + 4)

        // Test move_to_prev_line_non_blank
        editor.move_to_prev_line_non_blank(false);
        assert_eq!(editor.cursor, 2);

        // Test find_and_record_inline_char & repeat_inline_find
        let pos1 = editor.find_and_record_inline_char('o', true, false);
        assert_eq!(pos1, Some(19)); // first 'o' in first "foo"
        editor.cursor = pos1.unwrap();

        // Repeat with ';' (same direction)
        let pos2 = editor.repeat_inline_find(false);
        assert_eq!(pos2, Some(20)); // second 'o' in first "foo"
        editor.cursor = pos2.unwrap();

        let pos3 = editor.repeat_inline_find(false);
        assert_eq!(pos3, Some(27)); // first 'o' in second "foo"
        editor.cursor = pos3.unwrap();

        // Repeat with ',' (reverse direction)
        let pos4 = editor.repeat_inline_find(true);
        assert_eq!(pos4, Some(20));

        // Test bigword motions
        let mut ed = Editor::new();
        ed.insert(0, "foo.bar(baz)  QUX_123=val;  end");
        ed.cursor = 0;

        ed.move_bigword_forward(false);
        assert_eq!(ed.cursor, 14); // 'Q'

        ed.move_bigword_end(false);
        assert_eq!(ed.cursor, 25); // ';'

        ed.move_bigword_backward(false);
        assert_eq!(ed.cursor, 14); // 'Q'
    }

    #[test]
    fn test_marks_and_jumps() {
        let mut editor = Editor::new();
        editor.insert(0, "line 1: start\n  line 2: middle\nline 3: end");

        // Set mark 'a' at character 7 (':' of line 1)
        editor.cursor = 7;
        assert!(editor.set_mark('a'));

        // Set mark 'b' at character 24 ('m' of line 2)
        editor.cursor = 24;
        assert!(editor.set_mark('b'));

        // Move elsewhere (end of document)
        editor.cursor = editor.rope.len_chars();

        // Exact jump to mark 'a' using `a
        assert!(editor.jump_to_mark('a', false, false));
        assert_eq!(editor.cursor, 7);

        // Jump to mark 'b' with line_only ('b)
        assert!(editor.jump_to_mark('b', true, false));
        assert_eq!(editor.cursor, 16); // 'l' (first non-blank of line 2)

        // Return to previous jump location using ''
        assert!(editor.jump_to_mark('\'', false, false));
        assert_eq!(editor.cursor, 7);

        // Test mark shift on insert
        editor.insert(0, "PREFIX ");
        assert_eq!(editor.marks.get(&'a'), Some(&14)); // 7 + 7 = 14
    }

    #[test]
    fn test_substitute_range() {
        let mut editor = Editor::new();
        editor.insert(0, "apple banana\napple cherry\nbanana date\n");

        // Substitute on line 1 only without global flag
        let res = editor.substitute_range(1, 1, "apple", "orange", false, false);
        assert_eq!(res.unwrap(), 1);
        assert_eq!(editor.rope.to_string(), "orange banana\napple cherry\nbanana date\n");

        // Global substitute on entire buffer
        let res = editor.substitute_range(1, 3, "banana", "grape", true, false);
        assert_eq!(res.unwrap(), 2);
        assert_eq!(editor.rope.to_string(), "orange grape\napple cherry\ngrape date\n");

        // Case-insensitive test
        let res = editor.substitute_range(1, 3, "ORANGE", "melon", false, true);
        assert_eq!(res.unwrap(), 1);
        assert_eq!(editor.rope.to_string(), "melon grape\napple cherry\ngrape date\n");
    }

    #[test]
    fn test_paragraph_motions() {
        let mut editor = Editor::new();
        editor.insert(0, "p1 line 1\np1 line 2\n\np2 line 1\np2 line 2\n\np3 line 1\n");
        editor.cursor = 0;

        // Move to next paragraph
        editor.move_to_next_paragraph(false);
        assert_eq!(editor.rope.char_to_line(editor.cursor), 2); // Blank line between p1 and p2

        editor.move_to_next_paragraph(false);
        assert_eq!(editor.rope.char_to_line(editor.cursor), 5); // Blank line between p2 and p3

        // Move to prev paragraph
        editor.move_to_prev_paragraph(false);
        assert_eq!(editor.rope.char_to_line(editor.cursor), 2);

        editor.move_to_prev_paragraph(false);
        assert_eq!(editor.rope.char_to_line(editor.cursor), 0);
    }

    #[test]
    fn test_sentence_motions() {
        let mut editor = Editor::new();
        editor.insert(0, "First sentence. Second sentence! Third sentence? Fourth.");
        editor.cursor = 0;

        // Move next sentence ')'
        editor.move_to_next_sentence(false);
        assert_eq!(editor.cursor, 16); // 'S' of Second

        editor.move_to_next_sentence(false);
        assert_eq!(editor.cursor, 33); // 'T' of Third

        editor.move_to_next_sentence(false);
        assert_eq!(editor.cursor, 49); // 'F' of Fourth

        // Move prev sentence '('
        editor.move_to_prev_sentence(false);
        assert_eq!(editor.cursor, 33); // 'T' of Third

        editor.move_to_prev_sentence(false);
        assert_eq!(editor.cursor, 16); // 'S' of Second

        editor.move_to_prev_sentence(false);
        assert_eq!(editor.cursor, 0); // 'F' of First
    }

    #[test]
    fn test_fullwidth_characters_visual_metrics_and_column_counts() {
        let mut editor = Editor::new();
        editor.insert(0, "@@@@＠＠＠＠＠");
        
        // 1. Column counts (char_to_visual_col)
        let expected_cols = [
            (0, 0),  // pos 0: Col 1
            (1, 1),  // pos 1: Col 2
            (2, 2),  // pos 2: Col 3
            (3, 3),  // pos 3: Col 4
            (4, 4),  // pos 4: Col 5 (before 1st ＠)
            (5, 6),  // pos 5: Col 7 (before 2nd ＠)
            (6, 8),  // pos 6: Col 9 (before 3rd ＠)
            (7, 10), // pos 7: Col 11 (before 4th ＠)
            (8, 12), // pos 8: Col 13 (before 5th ＠)
            (9, 14), // pos 9: Col 15 (after 5th ＠, end of line!)
        ];

        for (pos, expected_col) in expected_cols {
            let (line, vcol) = editor.char_to_visual_col(pos, 4);
            assert_eq!(line, 0, "Line should be 0 at pos {}", pos);
            assert_eq!(vcol, expected_col, "Visual column mismatch at pos {}", pos);
        }

        // 2. Pixel offsets (get_visual_px with 10.0 ascii and 20.0 cjk)
        let ascii_px = 10.0;
        let cjk_px = 20.0;
        let expected_pxs = [
            (0, 0.0),
            (1, 10.0),
            (2, 20.0),
            (3, 30.0),
            (4, 40.0),
            (5, 60.0),
            (6, 80.0),
            (7, 100.0),
            (8, 120.0),
            (9, 140.0),
        ];

        for (pos, expected_px) in expected_pxs {
            let px = editor.get_visual_px(0, pos, &(0..9), ascii_px, cjk_px, 4);
            assert_eq!(px, expected_px, "Visual px mismatch at pos {}", pos);
        }

        // 3. Mouse hit testing (get_char_at_v_px)
        assert_eq!(editor.get_char_at_v_px(0, 0..9, 34.0, ascii_px, cjk_px, 4), 3); // left half of char 3
        assert_eq!(editor.get_char_at_v_px(0, 0..9, 45.0, ascii_px, cjk_px, 4), 4); // 1st ＠ left half (40..50)
        assert_eq!(editor.get_char_at_v_px(0, 0..9, 55.0, ascii_px, cjk_px, 4), 5); // 1st ＠ right half (50..60), rounds to 2nd ＠
        assert_eq!(editor.get_char_at_v_px(0, 0..9, 125.0, ascii_px, cjk_px, 4), 8); // 5th ＠ left half (120..130)
        assert_eq!(editor.get_char_at_v_px(0, 0..9, 135.0, ascii_px, cjk_px, 4), 9); // 5th ＠ right half (130..140), rounds to end of line
        assert_eq!(editor.get_char_at_v_px(0, 0..9, 200.0, ascii_px, cjk_px, 4), 9); // past line end
    }

    #[test]
    fn test_toggle_comment_python_and_undo() {
        let syntaxes = crate::syntax::SyntaxDefinition::load_all();
        let py_def = syntaxes.into_iter().find(|s| s.meta.name.eq_ignore_ascii_case("python")).unwrap();
        let hl = crate::syntax::SyntaxHighlighter::new(py_def).unwrap();

        let mut editor = Editor::new();
        editor.update_syntax(Some(hl));
        editor.insert(0, "def foo():\n    x = 1\n    return x\n");
        editor.cursor = 0; // line 0

        // Single line toggle comment
        assert!(editor.toggle_comment());
        assert_eq!(editor.rope.to_string(), "# def foo():\n    x = 1\n    return x\n");

        // Single line toggle uncomment
        assert!(editor.toggle_comment());
        assert_eq!(editor.rope.to_string(), "def foo():\n    x = 1\n    return x\n");

        // Multi-line selection toggle comment
        let line1_start = editor.rope.line_to_char(1);
        let line2_end = editor.rope.line_to_char(3); // start of line 3
        editor.selection = Some(line1_start..line2_end);
        assert!(editor.toggle_comment());
        assert_eq!(editor.rope.to_string(), "def foo():\n    # x = 1\n    # return x\n");

        // Multi-line selection toggle uncomment
        assert!(editor.toggle_comment());
        assert_eq!(editor.rope.to_string(), "def foo():\n    x = 1\n    return x\n");

        // Test Undo
        editor.undo();
        assert_eq!(editor.rope.to_string(), "def foo():\n    # x = 1\n    # return x\n");
        editor.undo();
        assert_eq!(editor.rope.to_string(), "def foo():\n    x = 1\n    return x\n");
    }

    #[test]
    fn test_toggle_comment_rust() {
        let syntaxes = crate::syntax::SyntaxDefinition::load_all();
        let rs_def = syntaxes.into_iter().find(|s| s.meta.name.eq_ignore_ascii_case("rust")).unwrap();
        let hl = crate::syntax::SyntaxHighlighter::new(rs_def).unwrap();

        let mut editor = Editor::new();
        editor.update_syntax(Some(hl));
        editor.insert(0, "    let a = 10;\n    let b = 20;\n");
        editor.cursor = 4; // line 0

        assert!(editor.toggle_comment());
        assert_eq!(editor.rope.to_string(), "    // let a = 10;\n    let b = 20;\n");
        assert!(editor.toggle_comment());
        assert_eq!(editor.rope.to_string(), "    let a = 10;\n    let b = 20;\n");
    }

    #[test]
    fn test_toggle_comment_unknown_syntax_returns_false() {
        let mut editor = Editor::new();
        editor.insert(0, "plain text line\n");
        assert!(!editor.toggle_comment());
        assert_eq!(editor.rope.to_string(), "plain text line\n");
    }

    #[test]
    fn test_auto_indent_continuation() {
        let mut editor = Editor::new();
        editor.insert(0, "    line one");
        editor.cursor = editor.rope.len_chars();
        editor.insert_newline_with_auto_indent(4, true);
        assert_eq!(editor.rope.to_string(), "    line one\n    ");
    }

    #[test]
    fn test_auto_indent_block_opener() {
        let mut editor = Editor::new();
        editor.insert(0, "    def foo():");
        editor.cursor = editor.rope.len_chars();
        editor.insert_newline_with_auto_indent(4, true);
        assert_eq!(editor.rope.to_string(), "    def foo():\n        ");
    }

    #[test]
    fn test_auto_indent_between_brackets() {
        let mut editor = Editor::new();
        editor.insert(0, "    fn test() {}");
        editor.cursor = 15; // right between { and }
        editor.insert_newline_with_auto_indent(4, true);
        assert_eq!(editor.rope.to_string(), "    fn test() {\n        \n    }");
    }

    #[test]
    fn test_auto_indent_markdown_bullet_asterisk() {
        let mut editor = Editor::new();
        editor.path = Some(std::path::PathBuf::from("notes.md"));
        editor.insert(0, "* item 1");
        editor.cursor = editor.rope.len_chars();
        editor.insert_newline_with_auto_indent(4, true);
        assert_eq!(editor.rope.to_string(), "* item 1\n* ");
        assert_eq!(editor.cursor, editor.rope.len_chars());

        // Press Enter again on the empty bullet line -> should delete the bullet marker
        editor.insert_newline_with_auto_indent(4, true);
        assert_eq!(editor.rope.to_string(), "* item 1\n");
    }

    #[test]
    fn test_auto_indent_markdown_bullet_hyphen_indented() {
        let mut editor = Editor::new();
        editor.path = Some(std::path::PathBuf::from("README.md"));
        editor.insert(0, "    - nested item");
        editor.cursor = editor.rope.len_chars();
        editor.insert_newline_with_auto_indent(4, true);
        assert_eq!(editor.rope.to_string(), "    - nested item\n    - ");
        assert_eq!(editor.cursor, editor.rope.len_chars());

        // Press Enter on empty nested bullet line -> should delete nested bullet marker
        editor.insert_newline_with_auto_indent(4, true);
        assert_eq!(editor.rope.to_string(), "    - nested item\n    ");
    }

    #[test]
    fn test_auto_indent_markdown_numbered_list() {
        let mut editor = Editor::new();
        editor.path = Some(std::path::PathBuf::from("doc.md"));
        editor.insert(0, "1. step one");
        editor.cursor = editor.rope.len_chars();
        editor.insert_newline_with_auto_indent(4, true);
        assert_eq!(editor.rope.to_string(), "1. step one\n2. ");
        assert_eq!(editor.cursor, editor.rope.len_chars());
    }

    #[test]
    fn test_tab_and_space_conversion() {
        let mut editor = Editor::new();
        editor.insert(0, "\t\tlet x = 1;\n");
        editor.convert_tabs_to_spaces(4);
        assert_eq!(editor.rope.to_string(), "        let x = 1;\n");
        editor.convert_spaces_to_tabs(4);
        assert_eq!(editor.rope.to_string(), "\t\tlet x = 1;\n");
    }

    #[test]
    fn test_text_object_ranges() {
        let mut editor = Editor::new();
        editor.insert(0, "let msg = \"hello world\";\nlet sum = add(10, 20);\nlet config = { key: \"val\" };\n");

        // 1. Quoted string text object
        // Cursor on 'e' in "hello world" (pos = 12)
        editor.cursor = 12;
        let r_in = editor.get_text_object_range('"', true).unwrap();
        assert_eq!(&editor.rope.slice(r_in).to_string(), "hello world");
        let r_out = editor.get_text_object_range('"', false).unwrap();
        assert_eq!(&editor.rope.slice(r_out).to_string(), "\"hello world\"");

        // 2. Parentheses text object
        // Cursor on '1' in (10, 20)
        let pos_paren = editor.rope.to_string().find("10").unwrap();
        editor.cursor = pos_paren;
        let r_in_paren = editor.get_text_object_range('(', true).unwrap();
        assert_eq!(&editor.rope.slice(r_in_paren).to_string(), "10, 20");
        let r_out_paren = editor.get_text_object_range('(', false).unwrap();
        assert_eq!(&editor.rope.slice(r_out_paren).to_string(), "(10, 20)");

        // 3. Braces text object
        let pos_brace = editor.rope.to_string().find("key").unwrap();
        editor.cursor = pos_brace;
        let r_in_brace = editor.get_text_object_range('{', true).unwrap();
        assert_eq!(&editor.rope.slice(r_in_brace).to_string(), " key: \"val\" ");
        let r_out_brace = editor.get_text_object_range('{', false).unwrap();
        assert_eq!(&editor.rope.slice(r_out_brace).to_string(), "{ key: \"val\" }");

        // 4. Word text object
        editor.cursor = 4; // 'm' in 'msg'
        let r_in_w = editor.get_text_object_range('w', true).unwrap();
        assert_eq!(&editor.rope.slice(r_in_w).to_string(), "msg");
        let r_out_w = editor.get_text_object_range('w', false).unwrap();
        assert_eq!(&editor.rope.slice(r_out_w).to_string(), "msg ");
    }

    #[test]
    fn test_markdown_heading_highlighting_survives_line_insert_delete_replace_undo_redo() {
        let builtins = crate::syntax::SyntaxDefinition::builtins();
        let md_def = builtins.into_iter().find(|b| b.meta.name == "Markdown").unwrap();
        let hl = crate::syntax::SyntaxHighlighter::new(md_def).unwrap();

        let mut editor = Editor::new();
        editor.update_syntax(Some(hl));
        editor.insert(0, "line0\nline1\nline2\n# 見出し1\n## 見出し2\nplain\n");

        // Initial check: line 3 is Heading1, line 4 is Heading2, lines 0..3 & 5 are plain
        assert_eq!(editor.line_tokens[3].as_ref().unwrap()[0].token, crate::syntax::TokenType::Heading1);
        assert_eq!(editor.line_tokens[4].as_ref().unwrap()[0].token, crate::syntax::TokenType::Heading2);
        assert!(editor.line_tokens[2].as_ref().unwrap().is_empty());
        assert!(editor.line_tokens[5].as_ref().unwrap().is_empty());

        // 1. Insert 2 newlines at the top -> headings shift down to lines 5 and 6
        editor.insert(0, "\n\n");
        assert!(
            editor.line_tokens[3].as_ref().unwrap().is_empty(),
            "Plain line shifted into old heading index must not keep stale Heading1 token"
        );
        assert_eq!(
            editor.line_tokens[5].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading1),
            "# 見出し1 must retain Heading1 token after inserting lines above"
        );
        assert_eq!(
            editor.line_tokens[6].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading2),
            "## 見出し2 must retain Heading2 token after inserting lines above"
        );

        // 2. Delete 3 lines from the top -> headings shift up to lines 2 and 3
        let line3_start = editor.rope.line_to_char(3);
        editor.delete(0..line3_start);
        assert_eq!(
            editor.line_tokens[2].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading1),
            "# 見出し1 must retain Heading1 token after deleting lines above (must not turn black)"
        );
        assert_eq!(
            editor.line_tokens[3].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading2),
            "## 見出し2 must retain Heading2 token after deleting lines above"
        );
        assert!(editor.line_tokens[4].as_ref().unwrap().is_empty());

        // 3. Undo the deletion -> headings shift back down to lines 5 and 6
        editor.undo();
        assert_eq!(
            editor.line_tokens[5].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading1),
            "# 見出し1 must retain Heading1 token after undo"
        );
        assert_eq!(
            editor.line_tokens[6].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading2),
            "## 見出し2 must retain Heading2 token after undo"
        );

        // 4. Redo the deletion -> headings shift back up to lines 2 and 3
        editor.redo();
        assert_eq!(
            editor.line_tokens[2].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading1),
            "# 見出し1 must retain Heading1 token after redo"
        );

        // 5. Replace line 0..1 with 3 lines -> headings shift down to lines 4 and 5
        let line1_start = editor.rope.line_to_char(1);
        editor.replace(0..line1_start, "a\nb\nc\n");
        assert_eq!(
            editor.line_tokens[4].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading1),
            "# 見出し1 must retain Heading1 token after multiline replace above"
        );
        assert_eq!(
            editor.line_tokens[5].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading2),
            "## 見出し2 must retain Heading2 token after multiline replace above"
        );
    }

    #[test]
    fn test_markdown_multiline_fence_editing_quad_backticks_and_syntax_switch() {
        let builtins = crate::syntax::SyntaxDefinition::builtins();
        let md_def = builtins.iter().find(|b| b.meta.name == "Markdown").unwrap().clone();
        let rs_def = builtins.iter().find(|b| b.meta.name == "Rust").unwrap().clone();

        let mut editor = Editor::new();
        editor.update_syntax(Some(crate::syntax::SyntaxHighlighter::new(md_def.clone()).unwrap()));
        editor.insert(0, "intro\n```rust\nlet x = 1;\n```\n# 見出し1\n");

        // 1. Insert lines ABOVE the fenced code block -> inside stays CodeBlock, heading below stays Heading1
        editor.insert(0, "new0\nnew1\n");
        assert_eq!(
            editor.line_tokens[4].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::CodeBlock),
            "Code line inside fence must stay CodeBlock after inserting lines above"
        );
        assert_eq!(
            editor.line_tokens[6].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading1),
            "# 見出し1 below fence must stay Heading1 after inserting lines above"
        );

        // 2. Typing inline ```` ```` directly above # 見出し1 must NOT break Heading1
        let h1_start = editor.rope.line_to_char(6);
        editor.insert(h1_start, "```` ```` テスト文字列\n");
        assert_eq!(
            editor.line_tokens[7].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading1),
            "Inline ```` ```` must never break # 見出し1 on the following line"
        );

        // 3. Removing closing ``` fence turns # 見出し1 into CodeBlock; undo restores Heading1
        let close_fence_start = editor.rope.line_to_char(5);
        let close_fence_end = editor.rope.line_to_char(6);
        editor.delete(close_fence_start..close_fence_end);
        assert_eq!(
            editor.line_tokens[6].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::CodeBlock),
            "Unclosed fence above must propagate CodeBlock state to # 見出し1"
        );
        editor.undo();
        assert_eq!(
            editor.line_tokens[7].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading1),
            "Undo restoring closing fence must immediately restore Heading1"
        );

        // 4. Switching syntax from an unclosed Rust block comment to Markdown must reset stale InsideRegion
        let mut switch_ed = Editor::new();
        switch_ed.update_syntax(Some(crate::syntax::SyntaxHighlighter::new(rs_def).unwrap()));
        switch_ed.insert(0, "/* unclosed rust comment\n# 見出し1\n");
        assert_ne!(switch_ed.line_states[1], crate::syntax::LineState::Normal);
        switch_ed.update_syntax(Some(crate::syntax::SyntaxHighlighter::new(md_def).unwrap()));
        assert_eq!(switch_ed.line_states[1], crate::syntax::LineState::Normal);
        assert_eq!(
            switch_ed.line_tokens[1].as_ref().and_then(|t| t.first()).map(|s| s.token),
            Some(crate::syntax::TokenType::Heading1),
            "Switching syntax must clear stale InsideRegion states from previous language"
        );
    }

    #[test]
    fn test_ensure_cursor_visible_with_metrics_vertical_horizontal_wrap_and_cjk() {
        // 1. Vertical scroll + centering on offscreen jump (word_wrap = false)
        let mut editor = Editor::new();
        let content = (0..200)
            .map(|i| format!("Line {:03}: body text", i))
            .collect::<Vec<_>>()
            .join("\n");
        editor.insert(0, &content);
        editor.scroll_row = 0;

        // Jump to offscreen line 120 with viewport of 15 lines
        editor.cursor = editor.line_col_to_char(120, 0);
        editor.ensure_cursor_visible_with_metrics(15, 40, false, 4, 320.0, 8.0, 16.0, None, true);
        assert!(editor.scroll_row <= 120 && 120 < editor.scroll_row + 15);
        assert_eq!(editor.scroll_row, 113, "Offscreen jump should center target line in viewport");

        // Jump to another line already visible inside [113, 128) -> must not jitter scroll_row
        editor.cursor = editor.line_col_to_char(118, 0);
        editor.ensure_cursor_visible_with_metrics(15, 40, false, 4, 320.0, 8.0, 16.0, None, true);
        assert_eq!(editor.scroll_row, 113, "Already visible line must keep scroll_row stable");

        // Jump back up to offscreen line 10
        editor.cursor = editor.line_col_to_char(10, 0);
        editor.ensure_cursor_visible_with_metrics(15, 40, false, 4, 320.0, 8.0, 16.0, None, true);
        assert!(editor.scroll_row <= 10 && 10 < editor.scroll_row + 15);
        assert_eq!(editor.scroll_row, 3);

        // Jump to last line (199) -> must clamp to max scroll (200 - 15 = 185)
        editor.cursor = editor.line_col_to_char(199, 0);
        editor.ensure_cursor_visible_with_metrics(15, 40, false, 4, 320.0, 8.0, 16.0, None, true);
        assert_eq!(editor.scroll_row, 185);
        assert!(editor.scroll_row <= 199 && 199 < editor.scroll_row + 15);

        // 2. Horizontal scroll & full match range visibility on long ASCII and CJK lines
        let mut h_editor = Editor::new();
        let long_ascii = format!("{}NEEDLE_TEXT{}", "a".repeat(100), "b".repeat(50));
        let edge_ascii = format!("{}EDGE_WORD{}", "c".repeat(38), "d".repeat(20));
        let long_cjk = format!("{}日本語マッチ{}", "あ".repeat(30), "い".repeat(20));
        let huge_match = format!("{}{}", "x".repeat(100), "M".repeat(60));
        h_editor.insert(0, &format!("{}\n{}\n{}\n{}", long_ascii, edge_ascii, long_cjk, huge_match));

        // 2a. Match at col 100..111 with viewport width 40
        let start = h_editor.line_col_to_char(0, 100);
        let end = start + "NEEDLE_TEXT".chars().count();
        h_editor.cursor = start;
        h_editor.scroll_col = 0;
        h_editor.ensure_cursor_visible_with_metrics(15, 40, false, 4, 320.0, 8.0, 16.0, Some(start..end), true);
        assert!(h_editor.scroll_col <= 100, "Match start must be visible");
        assert!(111 <= h_editor.scroll_col + 40, "Entire match end must be visible");

        // 2b. Match starting near right edge (col 38..47) -> scrolls right so whole match fits
        let e_start = h_editor.line_col_to_char(1, 38);
        let e_end = e_start + "EDGE_WORD".chars().count();
        h_editor.cursor = e_start;
        h_editor.scroll_col = 0;
        h_editor.ensure_cursor_visible_with_metrics(15, 40, false, 4, 320.0, 8.0, 16.0, Some(e_start..e_end), true);
        assert!(h_editor.scroll_col <= 38);
        assert!(47 <= h_editor.scroll_col + 40, "Match straddling right edge must scroll fully into view");

        // 2c. CJK prefix of 30 full-width chars (= 60 visual cols) + 6 full-width chars (= 12 visual cols)
        // Character index 30 < 40, so naive char-index scroll would fail to scroll horizontally!
        let c_start = h_editor.line_col_to_char(2, 30);
        let c_end = c_start + "日本語マッチ".chars().count();
        h_editor.cursor = c_start;
        h_editor.scroll_col = 0;
        h_editor.ensure_cursor_visible_with_metrics(15, 40, false, 4, 320.0, 8.0, 16.0, Some(c_start..c_end), true);
        assert!(h_editor.scroll_col <= 60 && 72 <= h_editor.scroll_col + 40,
            "CJK match at visual cols 60..72 must scroll into 40-col viewport, got scroll_col={}", h_editor.scroll_col);

        // 2d. Match wider than viewport (len 60 in 40-col viewport) -> aligns start at left edge
        let h_start = h_editor.line_col_to_char(3, 100);
        let h_end = h_start + 60;
        h_editor.cursor = h_start;
        h_editor.scroll_col = 0;
        h_editor.ensure_cursor_visible_with_metrics(15, 40, false, 4, 320.0, 8.0, 16.0, Some(h_start..h_end), true);
        assert_eq!(h_editor.scroll_col, 100, "Overwide match must pin its start to left edge");

        // 3. Word wrap enabled: preceding wrapped lines push logical line 10 past 15 visual rows
        let mut w_editor = Editor::new();
        let mut wrapped_lines = Vec::new();
        for i in 0..10 {
            // 160 ASCII chars at 8px = 1280px -> 4 visual rows in 320px wrap width
            wrapped_lines.push(format!("L{:02} {}", i, "w".repeat(156)));
        }
        wrapped_lines.push("TARGET_LINE_AFTER_WRAPS".to_string());
        w_editor.insert(0, &wrapped_lines.join("\n"));
        w_editor.scroll_row = 0;
        w_editor.scroll_col = 25;
        w_editor.cursor = w_editor.line_col_to_char(10, 0);

        // Logical line 10 < 15, so naive non-wrap calculation would keep scroll_row = 0 (offscreen!)
        w_editor.ensure_cursor_visible_with_metrics(15, 40, true, 4, 320.0, 8.0, 16.0, None, true);
        assert_eq!(w_editor.scroll_col, 0, "word_wrap must reset scroll_col to 0");
        assert!(w_editor.scroll_row > 0, "scroll_row must advance past wrapped lines");
        let mut visual_rows_before_target = 0usize;
        for l in w_editor.scroll_row..10 {
            visual_rows_before_target += w_editor.wrap_line_px(l, 320.0, 8.0, 16.0, 4).len().max(1);
        }
        assert!(
            visual_rows_before_target < 15,
            "Target logical line 10 must render within 15 visual rows from scroll_row={}, got visual offset={}",
            w_editor.scroll_row,
            visual_rows_before_target
        );

        // 4. Shrinking document clamps stale scroll_row & zero viewport dimensions never panic
        editor.scroll_row = 180;
        let full_len = editor.rope.len_chars();
        editor.delete(0..full_len);
        editor.insert(0, "short\nfile\n");
        editor.cursor = 0;
        editor.ensure_cursor_visible_with_metrics(0, 0, false, 4, 320.0, 8.0, 16.0, None, true);
        assert!(editor.scroll_row < editor.line_count());
    }

    #[test]
    fn test_two_phase_save_pipeline_and_concurrent_edit_safety() {
        let temp_dir = std::env::temp_dir().join(format!(
            "zee_test_two_phase_save_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        // 1. Every Editor receives a process-unique ID
        let ed1 = Editor::new();
        let ed2 = Editor::new();
        assert_ne!(ed1.id, ed2.id, "Each Editor instance must have a unique id");

        // 2. Clean 2-phase save with UTF-8 BOM + CRLF + first-time syntax detection
        let rs_path = temp_dir.join("hello.rs");
        let mut editor = Editor::new();
        editor.encoding = Encoding::Utf8Bom;
        editor.line_ending = LineEnding::Crlf;
        editor.insert(0, "fn main() {}   \nlet x = 1;  ");
        assert!(editor.is_modified());

        let payload = editor.prepare_save_payload(rs_path.clone(), true, true);
        assert!(payload.needs_syntax_detection, "Untitled buffer needs syntax detection on first save");
        assert_eq!(&payload.bytes[..3], &[0xEF, 0xBB, 0xBF], "UTF-8 BOM must be preserved");
        assert_eq!(
            std::str::from_utf8(&payload.bytes[3..]).unwrap(),
            "fn main() {}\r\nlet x = 1;\r\n"
        );

        Editor::write_save_payload_to_disk(&payload).unwrap();
        let detected = Editor::detect_syntax(&payload.target_path);
        assert!(detected.is_some(), "Rust syntax highlighter must be detected for .rs");
        editor.mark_saved(
            payload.target_path.clone(),
            payload.snapshot_undo_len,
            payload.snapshot_fingerprint,
            detected,
        );
        assert!(!editor.is_modified(), "Clean save with no concurrent edits must clear modified flag");
        assert_eq!(editor.path.as_deref(), Some(rs_path.as_path()));
        assert!(editor.syntax_highlighter.is_some());

        // 3. Concurrent insert while background write is in flight keeps buffer dirty
        let len = editor.rope.len_chars();
        editor.insert(len, "// line 3\n");
        let payload2 = editor.prepare_save_payload(rs_path.clone(), false, false);
        assert!(!payload2.needs_syntax_detection, "Syntax already loaded; must not re-detect");
        Editor::write_save_payload_to_disk(&payload2).unwrap();
        // Simulate user typing while background write is still running
        let len_during = editor.rope.len_chars();
        editor.insert(len_during, "// typed during io");
        editor.mark_saved(
            payload2.target_path.clone(),
            payload2.snapshot_undo_len,
            payload2.snapshot_fingerprint,
            None,
        );
        assert!(
            editor.is_modified(),
            "Concurrent insert during background save must keep buffer marked dirty"
        );

        // 4. Undo + different Insert (identical undo_stack.len()!) during background write
        //    must STILL keep buffer dirty via content_fingerprint
        let payload3 = editor.prepare_save_payload(rs_path.clone(), false, false);
        let snap_undo_len = payload3.snapshot_undo_len;
        Editor::write_save_payload_to_disk(&payload3).unwrap();
        editor.undo();
        let len_after_undo = editor.rope.len_chars();
        editor.insert(len_after_undo, "// different edit!");
        assert_eq!(
            editor.undo_stack.len(),
            snap_undo_len,
            "Precondition: undo_stack.len() matches snapshot even though content diverged"
        );
        editor.mark_saved(
            payload3.target_path.clone(),
            payload3.snapshot_undo_len,
            payload3.snapshot_fingerprint,
            None,
        );
        assert!(
            editor.is_modified(),
            "Undo + different Insert during background save must remain dirty via content_fingerprint"
        );

        // 5. Untitled -> memo.md first Save As via prepare_save_payload skips Markdown cleanup
        let md_path = temp_dir.join("memo.md");
        let md_text = "- aaaa\n- bbbb \n- ";
        let mut md_editor = Editor::new();
        assert_eq!(md_editor.line_ending, LineEnding::os_default());
        md_editor.insert(0, md_text);
        let md_payload = md_editor.prepare_save_payload(md_path.clone(), true, true);
        assert!(md_payload.needs_syntax_detection);
        Editor::write_save_payload_to_disk(&md_payload).unwrap();
        assert_eq!(
            std::fs::read_to_string(&md_path).unwrap().replace("\r\n", "\n"),
            md_text,
            "Two-phase Save As to .md must preserve '- ' and trailing spaces without final newline"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_syntax_detection_for_all_builtin_languages_and_shebangs() {
        let cases = [
            ("build.bat", "Batch"),
            ("deploy.cmd", "Batch"),
            ("settings.ini", "INI"),
            (".editorconfig", "INI"),
            (".gitconfig", "INI"),
            ("app.rb", "Ruby"),
            ("Gemfile", "Ruby"),
            ("mix.exs", "Elixir"),
            ("server.ex", "Elixir"),
            ("Program.cs", "C#"),
            ("paper.tex", "LaTeX"),
            ("init.lua", "Lua"),
            ("Makefile", "Makefile"),
            ("rules.mk", "Makefile"),
            ("index.php", "PHP"),
            ("script.pl", "Perl"),
            ("Module.pm", "Perl"),
            ("figure.ps", "PostScript"),
            ("diagram.eps", "PostScript"),
            ("setup.ps1", "PowerShell"),
            ("query.sql", "SQL"),
            ("config.yaml", "YAML"),
            ("config.yml", "YAML"),
            ("Main.java", "Java"),
            ("Dockerfile", "Dockerfile"),
            ("changes.patch", "Diff"),
            ("page.html", "HTML"),
            ("styles.scss", "CSS"),
            ("app.js", "JavaScript"),
            ("app.tsx", "TypeScript"),
            ("layout.xml", "XML"),
            ("tsconfig.jsonc", "JSON"),
            ("application.log", "Log"),
        ];

        for (filename, expected) in cases {
            let hl = Editor::detect_syntax(Path::new(filename))
                .unwrap_or_else(|| panic!("Expected syntax '{}' for '{}'", expected, filename));
            assert_eq!(
                hl.def.meta.name, expected,
                "Wrong syntax detected for '{}'",
                filename
            );
        }

        // Shebang detection for extensionless scripts
        for (shebang, expected) in [
            ("#!/usr/bin/env ruby\nputs 'hi'\n", "Ruby"),
            ("#!/usr/bin/env elixir\nIO.puts(:ok)\n", "Elixir"),
            ("#!/usr/bin/env perl\nprint 1;\n", "Perl"),
            ("#!/usr/bin/env lua\nprint(1)\n", "Lua"),
            ("#!/usr/bin/env php\n<?php echo 1;\n", "PHP"),
        ] {
            let hl = Editor::detect_syntax_with_content(Path::new("run_script"), Some(shebang))
                .unwrap_or_else(|| panic!("Expected shebang syntax '{}'", expected));
            assert_eq!(hl.def.meta.name, expected);
        }
    }

    #[test]
    fn test_binary_file_rejection_by_extension_and_content() {
        // 1. Extension checks (including uppercase, versioned .so.*, and .DS_Store)
        for bin_name in [
            "app.exe", "APP.EXE", "kernel32.dll", "libfoo.so", "libssl.so.3",
            "libbar.dylib", "module.wasm", "image.png", "archive.zip", "doc.pdf", ".DS_Store",
        ] {
            assert!(
                Editor::is_binary_extension(Path::new(bin_name)),
                "Expected '{}' to be detected as binary extension",
                bin_name
            );
        }
        for text_name in [
            "notes.txt", "server.log", "main.rs", "icon.svg", "README.md", "data.json", "Makefile",
        ] {
            assert!(
                !Editor::is_binary_extension(Path::new(text_name)),
                "Expected '{}' NOT to be flagged as binary extension",
                text_name
            );
        }

        // 2. Editor::from_file rejects binary extensions with BinaryFileError before disk I/O
        let tmp_dir = std::env::temp_dir().join(format!("zee_test_binary_guard_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        for ext_name in ["tool.exe", "native.dll", "libx.so", "liby.dylib"] {
            let p = tmp_dir.join(ext_name);
            std::fs::write(&p, b"MZ\x90\x00\x03\x00").unwrap();
            let err = Editor::from_file(&p)
                .err()
                .unwrap_or_else(|| panic!("Editor::from_file must refuse '{}'", ext_name));
            assert!(
                err.downcast_ref::<BinaryFileError>().is_some(),
                "Error for '{}' must downcast to BinaryFileError",
                ext_name
            );

            // Verify localized alert formatting (EN & JA)
            let i18n_en = crate::i18n::I18n::load("en");
            let (title_en, msg_en) = format_open_file_error(&err, &p, &i18n_en);
            assert_eq!(title_en, "Cannot Open Binary File");
            assert!(msg_en.contains(ext_name));

            let i18n_ja = crate::i18n::I18n::load("ja");
            let (title_ja, msg_ja) = format_open_file_error(&err, &p, &i18n_ja);
            assert_eq!(title_ja, "バイナリファイルは開けません");
            assert!(msg_ja.contains(ext_name));
        }

        // 3. Extensionless ELF / Mach-O / NUL-byte binaries are rejected by header sniffing
        let elf_path = tmp_dir.join("compiled_cli");
        std::fs::write(&elf_path, b"\x7FELF\x02\x01\x01\x00\x00\x00").unwrap();
        let elf_err = Editor::from_file(&elf_path).err().expect("ELF binary must be rejected");
        assert!(elf_err.downcast_ref::<BinaryFileError>().is_some());

        let macho_path = tmp_dir.join("macos_bin");
        std::fs::write(&macho_path, &[0xCF, 0xFA, 0xED, 0xFE, 0x0C, 0x00, 0x00, 0x01]).unwrap();
        let macho_err = Editor::from_file(&macho_path).err().expect("Mach-O binary must be rejected");
        assert!(macho_err.downcast_ref::<BinaryFileError>().is_some());

        // 4. UTF-16 LE BOM text file (contains NUL bytes) MUST still open cleanly
        let utf16_path = tmp_dir.join("utf16_notes.txt");
        let mut utf16_bytes = vec![0xFFu8, 0xFE];
        for unit in "hello".encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&utf16_path, &utf16_bytes).unwrap();
        let utf16_ed = Editor::from_file(&utf16_path).expect("UTF-16 LE BOM text file must be allowed");
        assert_eq!(utf16_ed.rope.to_string(), "hello");

        // 5. .log file opens cleanly with Log syntax highlighter attached
        let log_path = tmp_dir.join("app.log");
        std::fs::write(&log_path, "20261204 19:18:22 INFO server started\n").unwrap();
        let log_ed = Editor::from_file(&log_path).expect(".log file must open cleanly");
        assert_eq!(
            log_ed.syntax_highlighter.as_ref().map(|h| h.def.meta.name.as_str()),
            Some("Log")
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_new_editor_defaults_and_untitled_extension_completion() {
        // 1. Default encoding is UTF-8 and default line ending matches the host OS
        let ed = Editor::new();
        assert_eq!(ed.encoding, Encoding::Utf8);
        assert_eq!(ed.line_ending, LineEnding::os_default());
        #[cfg(target_os = "windows")]
        assert_eq!(ed.line_ending, LineEnding::Crlf);
        #[cfg(not(target_os = "windows"))]
        assert_eq!(ed.line_ending, LineEnding::Lf);

        // 2. Default untitled filename and extension completion for Plain Text
        assert_eq!(default_extension_for_syntax(None), "txt");
        assert_eq!(default_untitled_save_filename(None), "untitled.txt");
        assert_eq!(
            ensure_default_extension(PathBuf::from("/tmp/memo"), None),
            PathBuf::from("/tmp/memo.txt")
        );
        assert_eq!(
            ensure_default_extension(PathBuf::from("notes"), None),
            PathBuf::from("notes.txt")
        );

        // 3. Paths with an explicit extension are preserved unchanged
        assert_eq!(
            ensure_default_extension(PathBuf::from("/tmp/notes.md"), None),
            PathBuf::from("/tmp/notes.md")
        );
        assert_eq!(
            ensure_default_extension(PathBuf::from("/tmp/app.log"), None),
            PathBuf::from("/tmp/app.log")
        );

        // 4. Dotfiles and well-known extensionless filenames are preserved unchanged
        for keep in [".gitignore", ".env", "Makefile", "Dockerfile", "LICENSE", "README"] {
            let p = PathBuf::from("/tmp").join(keep);
            assert_eq!(
                ensure_default_extension(p.clone(), None),
                p,
                "Extensionless special filename {} must not have .txt appended",
                keep
            );
        }

        // 5. Active syntax highlighter overrides the default extension (e.g. Markdown -> .md, Rust -> .rs)
        let md_def = crate::syntax::SyntaxDefinition::find_by_name("Markdown").expect("Markdown syntax must exist");
        let md_hl = crate::syntax::SyntaxHighlighter::new(md_def).expect("Markdown highlighter");
        assert_eq!(default_untitled_save_filename(Some(&md_hl)), "untitled.md");
        assert_eq!(
            ensure_default_extension(PathBuf::from("/tmp/readme_draft"), Some(&md_hl)),
            PathBuf::from("/tmp/readme_draft.md")
        );

        let rs_def = crate::syntax::SyntaxDefinition::find_by_name("Rust").expect("Rust syntax must exist");
        let rs_hl = crate::syntax::SyntaxHighlighter::new(rs_def).expect("Rust highlighter");
        assert_eq!(default_untitled_save_filename(Some(&rs_hl)), "untitled.rs");
        assert_eq!(
            ensure_default_extension(PathBuf::from("/tmp/scratch"), Some(&rs_hl)),
            PathBuf::from("/tmp/scratch.rs")
        );
    }

    #[test]
    fn test_read_only_os_permission_detection_and_edit_guards() {
        let dir = std::env::temp_dir().join(format!("zee_test_ro_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let ro_path = dir.join("readonly_sample.rs");
        let writable_copy = dir.join("writable_copy.rs");

        // Ensure writable first in case a prior run left it read-only
        if ro_path.exists() {
            if let Ok(meta) = std::fs::metadata(&ro_path) {
                let mut perms = meta.permissions();
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(&ro_path, perms);
            }
        }
        std::fs::write(&ro_path, "fn main() {\n    println!(\"hello\");\n}\n").unwrap();

        let mut perms = std::fs::metadata(&ro_path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_path, perms).unwrap();

        let mut editor = Editor::from_file(&ro_path).expect("Opening read-only file must succeed");
        assert!(editor.read_only, "Editor::from_file must detect OS read-only permission");
        assert!(
            editor.disk_snapshot.as_ref().map(|s| s.read_only).unwrap_or(false),
            "disk_snapshot must capture read_only=true"
        );

        let orig = editor.rope.to_string();
        // Every mutating operation must be a no-op on a read-only buffer
        editor.insert(0, "PREFIX");
        editor.delete(0..3);
        editor.replace(0..2, "XX");
        editor.insert_newline_with_auto_indent(4, true);
        assert!(!editor.toggle_comment());
        editor.transform_selection_or_buffer(|s| s.to_uppercase());
        assert!(editor.undo().is_none());
        assert!(editor.redo().is_none());
        assert_eq!(editor.rope.to_string(), orig);
        assert!(!editor.is_modified());
        assert!(editor.undo_stack.is_empty());

        // Saving a copy via Save As to a writable path must clear read_only
        editor.save_as(&writable_copy).expect("Save As to writable path must succeed");
        assert!(!editor.read_only, "Save As to writable file must clear read_only");
        editor.insert(0, "// editable\n");
        assert!(editor.rope.to_string().starts_with("// editable\n"));
        assert!(editor.is_modified());

        // Cleanup (restore writable permission first so Windows/macOS deletion succeeds)
        if let Ok(meta) = std::fs::metadata(&ro_path) {
            let mut p = meta.permissions();
            p.set_readonly(false);
            let _ = std::fs::set_permissions(&ro_path, p);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_external_file_change_detection_auto_reload_and_acknowledgement() {
        use std::time::{Duration, UNIX_EPOCH};

        let snap_v1 = DiskMetadataSnapshot {
            modified: Some(UNIX_EPOCH + Duration::from_secs(1000)),
            len: 42,
            read_only: false,
        };
        let snap_v1_ro = DiskMetadataSnapshot {
            read_only: true,
            ..snap_v1
        };
        let snap_v2 = DiskMetadataSnapshot {
            modified: Some(UNIX_EPOCH + Duration::from_secs(2000)),
            len: 55,
            read_only: false,
        };
        let snap_v3 = DiskMetadataSnapshot {
            modified: Some(UNIX_EPOCH + Duration::from_secs(3000)),
            len: 60,
            read_only: false,
        };

        // 1. Pure state-machine classification checks
        assert_eq!(
            Editor::classify_external_change(None, None, Ok(snap_v1)),
            ExternalChangeStatus::NoBackingFile
        );
        assert_eq!(
            Editor::classify_external_change(Some(snap_v1), None, Ok(snap_v1)),
            ExternalChangeStatus::Unchanged
        );
        // Permission-only change (chmod) must NOT be treated as a content modification
        assert_eq!(
            Editor::classify_external_change(Some(snap_v1), None, Ok(snap_v1_ro)),
            ExternalChangeStatus::Unchanged
        );
        // Real external modification
        assert_eq!(
            Editor::classify_external_change(Some(snap_v1), None, Ok(snap_v2)),
            ExternalChangeStatus::Modified(snap_v2)
        );
        // Acknowledged external version suppresses passive focus re-prompt...
        assert_eq!(
            Editor::classify_external_change(Some(snap_v1), Some(snap_v2), Ok(snap_v2)),
            ExternalChangeStatus::Unchanged
        );
        // ...until a newer external edit arrives...
        assert_eq!(
            Editor::classify_external_change(Some(snap_v1), Some(snap_v2), Ok(snap_v3)),
            ExternalChangeStatus::Modified(snap_v3)
        );
        // ...and pre-save conflict check (acknowledged = None) still detects v2!
        assert_eq!(
            Editor::classify_external_change(Some(snap_v1), None, Ok(snap_v2)),
            ExternalChangeStatus::Modified(snap_v2)
        );
        // Deleted file on disk
        assert_eq!(
            Editor::classify_external_change(Some(snap_v1), None, Err(std::io::ErrorKind::NotFound)),
            ExternalChangeStatus::Deleted
        );

        // 2. Real filesystem roundtrip with ReloadPayload
        let dir = std::env::temp_dir().join(format!("zee_test_extchange_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file_path = dir.join("watched.txt");
        std::fs::write(&file_path, "initial content\n").unwrap();

        let mut editor = Editor::from_file(&file_path).unwrap();
        assert_eq!(editor.detect_external_change(false), ExternalChangeStatus::Unchanged);

        // External process overwrites file with different length
        std::fs::write(&file_path, "externally updated content with more bytes\n").unwrap();
        match editor.detect_external_change(false) {
            ExternalChangeStatus::Modified(disk_snap) => {
                // Acknowledge once -> passive check becomes Unchanged, pre-save check still Modified
                editor.acknowledged_external_snapshot = Some(disk_snap);
                assert_eq!(editor.detect_external_change(false), ExternalChangeStatus::Unchanged);
                assert_eq!(
                    editor.detect_external_change(true),
                    ExternalChangeStatus::Modified(disk_snap)
                );
            }
            other => panic!("Expected ExternalChangeStatus::Modified, got {:?}", other),
        }

        // Background-safe ReloadPayload reload refreshes content, baseline snapshot, and cursor bounds
        editor.cursor = 1000;
        let payload = Editor::read_reload_payload(&file_path).unwrap();
        editor.apply_reload_payload(payload);
        assert_eq!(editor.rope.to_string(), "externally updated content with more bytes\n");
        assert!(editor.cursor <= editor.rope.len_chars());
        assert!(editor.acknowledged_external_snapshot.is_none());
        assert_eq!(editor.detect_external_change(true), ExternalChangeStatus::Unchanged);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_undo_grouping_typing_word_boundaries_timeout_and_transactions() {
        use std::time::{Duration, Instant};

        let mut editor = Editor::new();
        let t0 = Instant::now();

        // 1. Typing "hello " then "world" within 600ms groups into 2 word-level Undo steps
        for (i, ch) in "hello world".chars().enumerate() {
            let pos = editor.cursor;
            editor.insert_typed_at(pos, &ch.to_string(), t0 + Duration::from_millis(i as u64 * 40));
        }
        assert_eq!(editor.rope.to_string(), "hello world");
        assert_eq!(editor.undo_stack.len(), 2, "Expected 2 coalesced word groups: 'hello ' and 'world'");

        editor.undo();
        assert_eq!(editor.rope.to_string(), "hello ");
        editor.undo();
        assert_eq!(editor.rope.to_string(), "");
        editor.redo();
        assert_eq!(editor.rope.to_string(), "hello ");
        editor.redo();
        assert_eq!(editor.rope.to_string(), "hello world");

        // 2. Typing pause > 600ms starts a new undo group
        let t_pause = t0 + Duration::from_secs(2);
        let pos = editor.cursor;
        editor.insert_typed_at(pos, "!", t_pause);
        assert_eq!(editor.rope.to_string(), "hello world!");
        assert_eq!(editor.undo_stack.len(), 3);
        editor.undo();
        assert_eq!(editor.rope.to_string(), "hello world");

        // 3. Saved boundary protection: typing after save must never mutate the saved undo entry
        editor.saved_undo_len = editor.undo_stack.len();
        editor.modified_since_save = false;
        let t_after_save = t_pause + Duration::from_millis(50);
        let pos = editor.cursor;
        editor.insert_typed_at(pos, "x", t_after_save);
        let pos = editor.cursor;
        editor.insert_typed_at(pos, "y", t_after_save + Duration::from_millis(30));
        assert!(editor.is_modified());
        assert_eq!(editor.rope.to_string(), "hello worldxy");
        editor.undo();
        assert_eq!(editor.rope.to_string(), "hello world");
        assert!(!editor.is_modified(), "Undoing post-save typing group must cleanly return to saved state");

        // 4. Contiguous Backspace coalescing
        let t_bs = t_after_save + Duration::from_secs(2);
        for i in 0..5 {
            let c = editor.cursor;
            editor.delete_typed_at(c - 1..c, true, t_bs + Duration::from_millis(i * 50));
        }
        assert_eq!(editor.rope.to_string(), "hello ");
        editor.undo();
        assert_eq!(editor.rope.to_string(), "hello world");

        // 5. Compound transaction (`with_undo_group`) undoes and redoes in a single step
        editor.set_clean_and_test_group();
    }

    #[test]
    fn test_tab_indent_unindent_selection_and_line_operations() {
        let mut editor = Editor::new();
        editor.insert(0, "alpha\nbeta\ngamma\ndelta");

        // 1. Multi-line Tab indent & Shift+Tab unindent preserving selection + 1-step Undo
        let line1_start = editor.rope.line_to_char(1);
        let line2_end = editor.rope.line_to_char(3); // ends at col 0 of line 3 -> selects lines 1..=2
        editor.selection = Some(line1_start..line2_end);
        editor.cursor = line2_end;
        assert!(editor.has_multiline_selection());
        assert_eq!(editor.selected_line_bounds(), (1, 2));

        assert!(editor.indent_selection_or_line(true, 4));
        assert_eq!(editor.rope.to_string(), "alpha\n    beta\n    gamma\ndelta");
        // Selection starting at col 0 stays anchored at col 0 so line 1's new indent is
        // included symmetrically with line 2's new indent.
        assert_eq!(
            editor.selection,
            Some(editor.rope.line_to_char(1)..editor.rope.line_to_char(3))
        );

        // Single undo reverts BOTH indented lines at once
        editor.undo();
        assert_eq!(editor.rope.to_string(), "alpha\nbeta\ngamma\ndelta");
        editor.redo();
        assert_eq!(editor.rope.to_string(), "alpha\n    beta\n    gamma\ndelta");

        // Mid-line selection shifts start along with the first line's inserted indent
        let mid_start = editor.rope.line_to_char(1) + 4; // starts at 'b' of "    beta"
        let mid_end = editor.rope.line_to_char(2) + 6; // "    ga"
        editor.selection = Some(mid_start..mid_end);
        editor.cursor = mid_end;
        assert!(editor.indent_selection_or_line(true, 2));
        assert_eq!(editor.selection, Some((mid_start + 2)..(mid_end + 4)));
        editor.undo();
        assert_eq!(editor.rope.to_string(), "alpha\n    beta\n    gamma\ndelta");

        // Shift+Tab unindents both lines in 1 undoable step
        editor.selection = Some(editor.rope.line_to_char(1)..editor.rope.line_to_char(3));
        assert!(editor.unindent_selection_or_line(4));
        assert_eq!(editor.rope.to_string(), "alpha\nbeta\ngamma\ndelta");
        editor.undo();
        assert_eq!(editor.rope.to_string(), "alpha\n    beta\n    gamma\ndelta");
        editor.redo();

        // 2. Move line up & down (including final line without trailing newline)
        editor.selection = None;
        editor.cursor = editor.rope.line_to_char(3) + 2; // "de|lta"
        assert!(editor.move_lines_up());
        assert_eq!(editor.rope.to_string(), "alpha\nbeta\ndelta\ngamma");
        assert_eq!(editor.char_to_line_col(editor.cursor), (2, 2));
        // Move back down
        assert!(editor.move_lines_down());
        assert_eq!(editor.rope.to_string(), "alpha\nbeta\ngamma\ndelta");
        // Cannot move past bottom or top
        assert!(!editor.move_lines_down());
        editor.cursor = 0;
        assert!(!editor.move_lines_up());

        // Multi-line move up/down with Japanese text
        let mut jp = Editor::new();
        jp.insert(0, "一行目\n二行目\n三行目\n");
        jp.selection = Some(jp.rope.line_to_char(1)..jp.rope.line_to_char(3));
        jp.cursor = jp.rope.line_to_char(3);
        assert!(jp.move_lines_up());
        assert_eq!(jp.rope.to_string(), "二行目\n三行目\n一行目\n");
        jp.undo();
        assert_eq!(jp.rope.to_string(), "一行目\n二行目\n三行目\n");

        // 3. Duplicate line & duplicate selection
        editor.selection = None;
        editor.cursor = editor.rope.line_to_char(1) + 2; // "be|ta"
        assert!(editor.duplicate_line_or_selection());
        assert_eq!(editor.rope.to_string(), "alpha\nbeta\nbeta\ngamma\ndelta");
        assert_eq!(editor.char_to_line_col(editor.cursor), (2, 2));
        editor.undo();
        assert_eq!(editor.rope.to_string(), "alpha\nbeta\ngamma\ndelta");

        // Inline selection duplicate
        editor.selection = Some(0..5); // "alpha"
        editor.cursor = 5;
        assert!(editor.duplicate_line_or_selection());
        assert_eq!(editor.rope.to_string(), "alphaalpha\nbeta\ngamma\ndelta");
        editor.undo();
        assert_eq!(editor.rope.to_string(), "alpha\nbeta\ngamma\ndelta");

        // 4. Delete line (middle and final line without trailing newline)
        editor.selection = None;
        editor.cursor = editor.rope.line_to_char(1);
        assert!(editor.delete_lines());
        assert_eq!(editor.rope.to_string(), "alpha\ngamma\ndelta");
        editor.cursor = editor.rope.line_to_char(2);
        assert!(editor.delete_lines());
        assert_eq!(editor.rope.to_string(), "alpha\ngamma");
        editor.undo();
        assert_eq!(editor.rope.to_string(), "alpha\ngamma\ndelta");
    }

    #[test]
    fn test_matching_bracket_pair_and_auto_close_brackets() {
        // 1. Matching bracket pair detection (on opener, on closer, right after closer, nested, non-bracket)
        let mut editor = Editor::new();
        editor.insert(0, "fn f(a: [usize; 2]) { (1 + 2) }");
        // Cursor directly on '(' at index 4 -> matches ')' at index 18
        editor.cursor = 4;
        assert_eq!(editor.matching_bracket_pair(), Some((4, 18)));
        // Cursor directly on ']' at index 17 -> matches '[' at index 8
        editor.cursor = 17;
        assert_eq!(editor.matching_bracket_pair(), Some((8, 17)));
        // Cursor immediately after ')' at index 19 -> still highlights (4, 18)
        editor.cursor = 19;
        assert_eq!(editor.matching_bracket_pair(), Some((4, 18)));
        // Cursor in middle of word -> None
        editor.cursor = 1;
        assert_eq!(editor.matching_bracket_pair(), None);

        // Unmatched bracket -> None
        let mut unmatched = Editor::new();
        unmatched.insert(0, "(((abc)");
        unmatched.cursor = 0;
        assert_eq!(unmatched.matching_bracket_pair(), None);

        // 2. Auto-close brackets & quotes, skip-over, contraction guard, selection wrap, and pair backspace
        let mut ed = Editor::new();
        ed.insert_with_auto_close("(", true);
        assert_eq!(ed.rope.to_string(), "()");
        assert_eq!(ed.cursor, 1);

        // Typing inside the pair and then typing ')' skips over existing ')'
        ed.insert_with_auto_close("x", true);
        assert_eq!(ed.rope.to_string(), "(x)");
        ed.insert_with_auto_close(")", true);
        assert_eq!(ed.rope.to_string(), "(x)");
        assert_eq!(ed.cursor, 3);

        // Empty-pair backspace deletes both brackets in 1 Undo step
        ed.insert_with_auto_close("[", true);
        assert_eq!(ed.rope.to_string(), "(x)[]");
        ed.backspace_with_auto_close(true);
        assert_eq!(ed.rope.to_string(), "(x)");
        ed.undo();
        assert_eq!(ed.rope.to_string(), "(x)[]");
        ed.redo();
        assert_eq!(ed.rope.to_string(), "(x)");

        // Selection wrap keeps inner text selected and undoes in 1 step
        ed.selection = Some(1..2); // "x"
        ed.cursor = 2;
        ed.insert_with_auto_close("\"", true);
        assert_eq!(ed.rope.to_string(), "(\"x\")");
        assert_eq!(ed.selection, Some(2..3));
        ed.undo();
        assert_eq!(ed.rope.to_string(), "(x)");

        // Apostrophe inside English contraction ("don't") must NOT auto-insert a second quote
        let mut prose = Editor::new();
        prose.insert(0, "don");
        prose.cursor = 3;
        prose.insert_with_auto_close("'", true);
        assert_eq!(prose.rope.to_string(), "don'");
        assert_eq!(prose.cursor, 4);

        // Disabled auto_close inserts only the typed opener
        let mut disabled = Editor::new();
        disabled.insert_with_auto_close("(", false);
        assert_eq!(disabled.rope.to_string(), "(");
    }

    #[test]
    fn test_substitute_range_and_case_ops_read_only_and_atomic_undo() {
        // 1. Multi-line substitute_range is a single atomic Undo transaction
        let mut ed = Editor::new();
        ed.insert(0, "foo 1\nfoo 2\nfoo 3\n");
        let count = ed.substitute_range(1, 3, "foo", "bar", true, false).unwrap();
        assert_eq!(count, 3);
        assert_eq!(ed.rope.to_string(), "bar 1\nbar 2\nbar 3\n");
        ed.undo();
        assert_eq!(ed.rope.to_string(), "foo 1\nfoo 2\nfoo 3\n", "Multi-line :s///g must revert in 1 Undo step");

        // 2. substitute_range rejects read-only buffers without modifying content or cursor
        ed.read_only = true;
        ed.cursor = 2;
        assert!(ed.substitute_range(1, 3, "foo", "bar", true, false).is_err());
        assert_eq!(ed.rope.to_string(), "foo 1\nfoo 2\nfoo 3\n");
        assert_eq!(ed.cursor, 2);

        // 3. toggle_case_at_cursor: read-only no-op, contiguous `3~` behavior, and 1-step Undo
        let mut c = Editor::new();
        c.insert(0, "Hello");
        c.cursor = 0;
        c.read_only = true;
        c.toggle_case_at_cursor();
        assert_eq!(c.rope.to_string(), "Hello");
        assert_eq!(c.cursor, 0, "toggle_case_at_cursor must not move cursor on read-only buffer");

        c.read_only = false;
        c.toggle_case_at_cursor();
        c.toggle_case_at_cursor();
        c.toggle_case_at_cursor();
        assert_eq!(c.rope.to_string(), "hELlo", "Sequential `~` must toggle consecutive characters without skipping");
        assert_eq!(c.cursor, 3);
        c.undo();
        assert_eq!(c.rope.to_string(), "hEllo", "Each `~` must undo in a single step");

        // 4. change_case_range: clamps out-of-bounds end, respects read-only, and undoes in 1 step
        c.read_only = true;
        c.cursor = 2;
        c.change_case_range(0..999, Some(true));
        assert_eq!(c.rope.to_string(), "hEllo");
        assert_eq!(c.cursor, 2);

        c.read_only = false;
        c.change_case_range(0..999, Some(true));
        assert_eq!(c.rope.to_string(), "HELLO");
        c.undo();
        assert_eq!(c.rope.to_string(), "hEllo", "change_case_range must undo in a single step");
    }

    #[test]
    fn test_loop1_cleanup_undo_utf16_save_global_delete_and_word_selection() {
        // 1. cleanup_on_save followed by Undo must NEVER panic and cleanly reverts cleanup + prior edits
        let mut ed = Editor::new();
        ed.path = Some(PathBuf::from("test.rs"));
        ed.insert(0, "let x = 1;   ");
        assert!(ed.cleanup_on_save(true, true));
        assert_eq!(ed.rope.to_string(), "let x = 1;\n");
        assert_eq!(ed.line_states.len(), ed.rope.len_lines());
        // First undo reverts cleanup as 1 atomic step (no out-of-bounds panic!)
        ed.undo();
        assert_eq!(ed.rope.to_string(), "let x = 1;   ");
        // Second undo reverts the initial insert cleanly
        ed.undo();
        assert_eq!(ed.rope.to_string(), "");

        // 2. UTF-16LE and UTF-16BE save -> reload roundtrip preserves valid UTF-16 bytes (never UTF-8)
        let temp = std::env::temp_dir().join("zee_test_utf16_roundtrip");
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).unwrap();

        for (name, enc, expected_bom) in [
            ("le.txt", Encoding::Utf16Le, [0xFFu8, 0xFEu8]),
            ("be.txt", Encoding::Utf16Be, [0xFEu8, 0xFFu8]),
        ] {
            let p = temp.join(name);
            let mut u = Editor::new();
            u.encoding = enc;
            u.line_ending = LineEnding::Lf;
            u.insert(0, "Hello 日本語 🚀\n");
            u.save_as(&p).unwrap();

            let raw = std::fs::read(&p).unwrap();
            assert_eq!(&raw[..2], &expected_bom);
            assert_eq!((raw.len() - 2) % 2, 0, "UTF-16 payload must have even byte length");

            let reloaded = Editor::from_file(&p).unwrap();
            assert_eq!(reloaded.encoding, enc);
            assert_eq!(reloaded.rope.to_string(), "Hello 日本語 🚀\n");
        }

        // 3. read_reload_payload rejects binary content just like Editor::from_file
        let bin_path = temp.join("replaced.txt");
        std::fs::write(&bin_path, b"\x7fELF\x00\x01\x02\x00binary").unwrap();
        let reload_err = Editor::read_reload_payload(&bin_path)
            .expect_err("read_reload_payload must reject binary files");
        assert!(reload_err.downcast_ref::<BinaryFileError>().is_some());

        let _ = std::fs::remove_dir_all(&temp);

        // 4. global_delete respects read_only and undoes in 1 atomic step
        let mut gd = Editor::new();
        gd.insert(0, "keep 1\ndrop me\nkeep 2\ndrop too\n");
        gd.read_only = true;
        assert_eq!(gd.global_delete("drop", false).unwrap(), 0);
        assert_eq!(gd.rope.to_string(), "keep 1\ndrop me\nkeep 2\ndrop too\n");

        gd.read_only = false;
        assert_eq!(gd.global_delete("drop", false).unwrap(), 2);
        assert_eq!(gd.rope.to_string(), "keep 1\nkeep 2\n");
        gd.undo();
        assert_eq!(gd.rope.to_string(), "keep 1\ndrop me\nkeep 2\ndrop too\n", "global_delete must undo in 1 step");

        // 5. move_word_backward / move_word_end / move_bigword_end update selection when hitting BOF/EOF whitespace
        let mut mw = Editor::new();
        mw.insert(0, "   word   ");
        mw.cursor = 3;
        mw.move_word_backward(true);
        assert_eq!(mw.cursor, 0);
        assert_eq!(mw.selection, Some(0..3), "move_word_backward to BOF whitespace must update selection");

        mw.selection = None;
        mw.selection_anchor = None;
        mw.cursor = 6; // on 'd' before trailing spaces
        mw.move_word_end(true);
        assert_eq!(mw.cursor, 9);
        assert_eq!(mw.selection, Some(6..9), "move_word_end into trailing spaces must update selection");

        mw.selection = None;
        mw.selection_anchor = None;
        mw.cursor = 6;
        mw.move_bigword_end(true);
        assert_eq!(mw.cursor, 9);
        assert_eq!(mw.selection, Some(6..9), "move_bigword_end into trailing spaces must clamp and update selection");

        // 6. toggle_comment on overlapping block comment token ("/*/" in CSS) must NOT panic
        let css_def = crate::syntax::SyntaxDefinition::find_by_name("CSS").expect("CSS syntax builtin");
        let mut css = Editor::new();
        css.update_syntax(Some(crate::syntax::SyntaxHighlighter::new(css_def).unwrap()));
        css.insert(0, "/*/");
        css.cursor = 0;
        assert!(css.toggle_comment(), "toggle_comment on '/*/' must comment instead of panicking");
        assert_eq!(css.rope.to_string(), "/* /*/ */");
        assert!(css.toggle_comment(), "toggling again must restore original '/*/'");
        assert_eq!(css.rope.to_string(), "/*/");

        // 7. toggle_comment uncommenting the final line with cursor at EOL must keep cursor at EOL (not col 0)
        let rs_def = crate::syntax::SyntaxDefinition::find_by_name("Rust").expect("Rust syntax builtin");
        let mut rs = Editor::new();
        rs.update_syntax(Some(crate::syntax::SyntaxHighlighter::new(rs_def).unwrap()));
        rs.insert(0, "// abc");
        rs.cursor = 6; // EOL of "// abc"
        assert!(rs.toggle_comment());
        assert_eq!(rs.rope.to_string(), "abc");
        assert_eq!(rs.cursor, 3, "Uncommenting at EOL must land at new EOL (col 3), not col 0");
    }

    #[test]
    fn test_read_reload_payload_with_encoding_decodes_explicit_encodings() {
        let dir = std::env::temp_dir().join(format!(
            "zee_test_reload_explicit_enc_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Shift-JIS bytes that might be ambiguous or need explicit re-decoding
        let sjis_path = dir.join("sjis.txt");
        let (sjis_bytes, _, _) = SHIFT_JIS.encode("こんにちは\r\n世界");
        std::fs::write(&sjis_path, sjis_bytes.as_ref()).unwrap();

        let payload = Editor::read_reload_payload_with_encoding(&sjis_path, Encoding::ShiftJis)
            .expect("Shift-JIS reload must succeed");
        assert_eq!(payload.encoding, Encoding::ShiftJis);
        assert_eq!(payload.line_ending, LineEnding::Crlf);
        assert_eq!(payload.content, "こんにちは\r\n世界");

        // Re-decoding the exact same file explicitly as Latin-1 must produce different characters
        let latin1_payload = Editor::read_reload_payload_with_encoding(&sjis_path, Encoding::Latin1)
            .expect("Latin-1 reload must succeed");
        assert_eq!(latin1_payload.encoding, Encoding::Latin1);
        assert_ne!(latin1_payload.content, "こんにちは\r\n世界");

        // 2. BOM-less UTF-16 LE contains NUL bytes for ASCII but must succeed when UTF-16 LE is requested
        let utf16_path = dir.join("utf16le_nobom.txt");
        let utf16_bytes: Vec<u8> = "Hello"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        std::fs::write(&utf16_path, &utf16_bytes).unwrap();
        let utf16_payload = Editor::read_reload_payload_with_encoding(&utf16_path, Encoding::Utf16Le)
            .expect("BOM-less UTF-16 LE explicit reload must bypass NUL binary rejection");
        assert_eq!(utf16_payload.content, "Hello");
        assert_eq!(utf16_payload.encoding, Encoding::Utf16Le);

        // Opening that same BOM-less NUL file as UTF-8 must still reject binary content
        assert!(Editor::read_reload_payload_with_encoding(&utf16_path, Encoding::Utf8).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_pass3_buffer_undo_branch_crlf_large_group_substitute_unindent_and_wrap_scroll() {
        // 1. Save -> Undo -> New Edit must stay modified (never silently lose dirty flag)
        let mut ed = Editor::new();
        ed.insert(0, "saved");
        ed.saved_undo_len = ed.undo_stack.len();
        ed.modified_since_save = false;
        assert!(!ed.is_modified());
        ed.undo();
        assert!(ed.is_modified());
        ed.insert(0, "diverged");
        assert!(
            ed.is_modified(),
            "Branching edit after undoing past saved_undo_len must stay dirty"
        );

        // 2. Large compound undo group (>1000 deltas) must NOT be truncated mid-group
        let mut big = Editor::new();
        let lines: String = (0..1200).map(|_| "a\n").collect();
        big.insert(0, &lines);
        big.saved_undo_len = big.undo_stack.len();
        big.modified_since_save = false;
        let subs = big.substitute_range(1, 1200, "a", "b", true, false).unwrap();
        assert_eq!(subs, 1200);
        big.undo();
        assert_eq!(
            big.rope.to_string(),
            lines,
            "Undoing a >1000-line substitute_range must revert every single line"
        );

        // 3. CRLF atomic navigation & Backspace/Delete
        let mut crlf = Editor::new();
        crlf.insert(0, "a\r\nb");
        crlf.cursor = 1; // right before \r\n
        crlf.move_cursor_right(false);
        assert_eq!(crlf.cursor, 3, "move_cursor_right must jump atomically over \\r\\n");
        crlf.move_cursor_left(false);
        assert_eq!(crlf.cursor, 1, "move_cursor_left must jump atomically over \\r\\n");
        crlf.cursor = 3; // before 'b'
        crlf.backspace_typed();
        assert_eq!(crlf.rope.to_string(), "ab", "Backspace at start of line after CRLF must join lines");
        crlf.undo();
        crlf.cursor = 1;
        crlf.delete_forward_typed();
        assert_eq!(crlf.rope.to_string(), "ab", "Delete at end of line before CRLF must join lines");

        // 4. tab_size == 0 must never panic or produce NaN in wrap/visual helpers
        let mut tab_ed = Editor::new();
        tab_ed.insert(0, "\thello");
        assert!(!tab_ed.wrap_line(0, 10, 0).is_empty());
        assert!(tab_ed.get_visual_col(0, 1, &(0..6), 0) >= 1);
        let _ = tab_ed.get_char_at_vcol(0, 0..6, 2, 0);
        assert!(!tab_ed.wrap_line_px(0, 100.0, 8.0, 16.0, 0).is_empty());
        assert!(tab_ed.get_visual_px(0, 1, &(0..6), 8.0, 16.0, 0).is_finite());
        let _ = tab_ed.get_char_at_v_px(0, 0..6, 12.0, 8.0, 16.0, 0);

        // 5. Bare CR preserved in toggle_comment & global_delete
        let css_def = crate::syntax::SyntaxDefinition::find_by_name("CSS").unwrap();
        let mut cr_ed = Editor::new();
        cr_ed.update_syntax(Some(crate::syntax::SyntaxHighlighter::new(css_def).unwrap()));
        cr_ed.insert(0, "a\rb\rc");
        cr_ed.selection = Some(0..5);
        assert!(cr_ed.toggle_comment());
        assert_eq!(cr_ed.rope.to_string(), "/* a */\r/* b */\r/* c */");
        assert_eq!(cr_ed.global_delete("b", false).unwrap(), 1);
        assert_eq!(cr_ed.rope.to_string(), "/* a */\r/* c */");

        // 6. substitute_range preserves \B context and lands cursor on updated last-match line
        let mut sub_ed = Editor::new();
        sub_ed.insert(0, "xfooy\na\na\n");
        assert_eq!(sub_ed.substitute_range(1, 1, r"\Bfoo\B", "BAR", true, false).unwrap(), 1);
        assert!(sub_ed.rope.to_string().starts_with("xBARy\n"));
        assert_eq!(sub_ed.substitute_range(2, 3, "a", "longtext", true, false).unwrap(), 2);
        assert_eq!(sub_ed.char_to_line_col(sub_ed.cursor).0, 2);

        // 7. unindent_selection_or_line clamps final-line removal to sel_end_col
        let mut ui = Editor::new();
        ui.insert(0, "    a\n    b");
        ui.selection = Some(0..7); // "    a\n "
        ui.selection_anchor = Some(0);
        ui.cursor = 7;
        assert!(ui.unindent_selection_or_line(4));
        assert_eq!(ui.rope.to_string(), "a\nb");
        assert_eq!(ui.selection, Some(0..2));

        // 8. ensure_cursor_visible_with_metrics preserves scroll_vrow on tall wrapped single line
        let mut wrap_ed = Editor::new();
        wrap_ed.insert(0, &"x".repeat(400));
        wrap_ed.cursor = 350;
        wrap_ed.ensure_cursor_visible_with_metrics(10, 10, true, 4, 8.0, 16.0, 80.0, None, false);
        assert_eq!(wrap_ed.scroll_row, 0);
        assert!(
            wrap_ed.scroll_vrow > 0,
            "Tall wrapped line must advance scroll_vrow instead of resetting to 0"
        );

        // 9. Stale find_results clamped safely in find_next_match / find_prev_match
        let mut fe = Editor::new();
        fe.insert(0, "hello world");
        fe.find_results = vec![crate::search::Match {
            char_range: 500..505,
        }];
        fe.current_match_idx = Some(99);
        fe.find_prev_match();
        assert!(fe.cursor <= fe.rope.len_chars());
        fe.find_next_match();
        assert!(fe.cursor <= fe.rope.len_chars());

        // 10. Markdown numbered list at usize::MAX does not overflow
        let md_def = crate::syntax::SyntaxDefinition::find_by_name("Markdown").unwrap();
        let mut md = Editor::new();
        md.update_syntax(Some(crate::syntax::SyntaxHighlighter::new(md_def).unwrap()));
        let max_line = format!("{}. item", usize::MAX);
        md.insert(0, &max_line);
        md.cursor = md.rope.len_chars();
        md.insert_newline_with_auto_indent(4, true);
        assert!(md.rope.to_string().contains(&format!("\n{}. ", usize::MAX)));

        // 11. delete_visual_block restores top-left cursor even when top line is shorter than min_col
        let mut vb = Editor::new();
        vb.insert(0, "a\n12345\n12345");
        vb.vi_mode = crate::ViMode::VisualBlock;
        // Anchor at line 0 col 0 ('a'), cursor at line 2 col 3 ('4') -> min_col = 0
        // Better: anchor at line 2 col 3 ('4') -> cursor at line 0 col 0? Wait: test anchor at line 1 col 3, cursor at line 2 col 4, and also shorter top line
        vb.selection_anchor = Some(vb.line_col_to_char(2, 3));
        vb.cursor = vb.line_col_to_char(0, 1);
        // min_line=0, min_col=1; line 0 has only 1 char ("a"), line 1 & 2 delete cols 1..=3
        vb.delete_visual_block();
        assert_eq!(vb.char_to_line_col(vb.cursor), (0, 1), "delete_visual_block must land at top-left (clamped to top line)");
        assert_eq!(vb.selection_anchor, None);

        // 12. Non-extending cursor movements must always clear selection_anchor
        let mut nav = Editor::new();
        nav.insert(0, "hello world foo\nsecond line");
        let reset_with_anchor = |e: &mut Editor| {
            e.cursor = 6;
            e.selection_anchor = Some(2);
            e.selection = Some(2..6);
        };
        reset_with_anchor(&mut nav); nav.move_cursor_home(false); assert_eq!(nav.selection_anchor, None);
        reset_with_anchor(&mut nav); nav.move_cursor_end(false); assert_eq!(nav.selection_anchor, None);
        reset_with_anchor(&mut nav); nav.move_word_forward(false); assert_eq!(nav.selection_anchor, None);
        reset_with_anchor(&mut nav); nav.move_word_backward(false); assert_eq!(nav.selection_anchor, None);
        reset_with_anchor(&mut nav); nav.move_word_end(false); assert_eq!(nav.selection_anchor, None);
        reset_with_anchor(&mut nav); nav.move_bigword_forward(false); assert_eq!(nav.selection_anchor, None);
        reset_with_anchor(&mut nav); nav.move_bigword_backward(false); assert_eq!(nav.selection_anchor, None);
        reset_with_anchor(&mut nav); nav.move_bigword_end(false); assert_eq!(nav.selection_anchor, None);
        reset_with_anchor(&mut nav); nav.move_cursor_vup_px(80.0, 8.0, 16.0, 4, false); assert_eq!(nav.selection_anchor, None);
        reset_with_anchor(&mut nav); nav.move_cursor_vdown_px(80.0, 8.0, 16.0, 4, false); assert_eq!(nav.selection_anchor, None);

        // 13. from_file sizes line_states/line_tokens to rope.len_lines() (trailing \n and bare \r)
        //     and apply_reload_payload clears stale find_results/current_match_idx
        let tmp = std::env::temp_dir().join(format!("zee_buf_cov_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let trailing_nl_path = tmp.join("plain.txt");
        std::fs::write(&trailing_nl_path, "line1\nline2\n").unwrap();
        let mut from_f = Editor::from_file(&trailing_nl_path).unwrap();
        assert_eq!(from_f.line_states.len(), from_f.rope.len_lines());
        assert_eq!(from_f.line_tokens.len(), from_f.rope.len_lines());
        // Highlighting the final empty line after trailing \n must not panic even if syntax is attached later
        let rs_def = crate::syntax::SyntaxDefinition::find_by_name("Rust").unwrap();
        from_f.syntax_highlighter = Some(crate::syntax::SyntaxHighlighter::new(rs_def).unwrap());
        let last_line_idx = from_f.rope.len_lines() - 1;
        let _ = from_f.highlight_line(last_line_idx);

        // Stale find_results cleared on apply_reload_payload
        from_f.find_results = vec![crate::search::Match { char_range: 0..5 }];
        from_f.current_match_idx = Some(0);
        let payload = Editor::read_reload_payload(&trailing_nl_path).unwrap();
        from_f.apply_reload_payload(payload);
        assert!(from_f.find_results.is_empty());
        assert_eq!(from_f.current_match_idx, None);

        let cr_only_path = tmp.join("cr_only.txt");
        std::fs::write(&cr_only_path, "a\rb\rc").unwrap();
        let cr_f = Editor::from_file(&cr_only_path).unwrap();
        assert_eq!(cr_f.line_states.len(), cr_f.rope.len_lines());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
impl Editor {
    fn set_clean_and_test_group(&mut self) {
        let mut e = Editor::new();
        e.insert(0, "a\nb\nc");
        e.saved_undo_len = e.undo_stack.len();
        e.modified_since_save = false;
        e.indent_range(0, 2, true, 2);
        assert_eq!(e.rope.to_string(), "  a\n  b\n  c");
        assert!(e.is_modified());
        e.undo();
        assert_eq!(e.rope.to_string(), "a\nb\nc");
        assert!(!e.is_modified(), "Undoing a grouped indent_range must restore clean saved state");
        e.redo();
        assert_eq!(e.rope.to_string(), "  a\n  b\n  c");
    }
}



