//! Per-window workspace model holding open editor tabs, file tree, outline, theme, and config.
//!
//! # Async Save Coordination
//! `Workspace` lives inside a GPUI `Entity<Workspace>` owned by the UI main thread. To avoid
//! blocking the UI event loop during file writes (which causes macOS beachballs on slow or
//! cloud-backed filesystems), GUI save handlers use a two-phase protocol via this module:
//! 1. Call [`Workspace::prepare_active_editor_save_payload`] on the UI thread to run save-time
//!    cleanup (skipping Markdown), encode bytes in memory, and receive `(editor_id, SavePayload)`.
//! 2. Execute [`Editor::write_save_payload_to_disk`], [`Editor::detect_syntax`], and any
//!    Google Drive metadata checks on `cx.background_executor()`.
//! 3. Call [`Workspace::complete_editor_save`] back on the UI thread. Matching by `editor_id`
//!    guarantees tab switches/reordering/closes during disk I/O never corrupt another tab,
//!    and matching `(snapshot_undo_len, snapshot_fingerprint)` ensures edits typed during disk
//!    I/O keep the tab marked dirty.

use zee_core::buffer::Editor;
use zee_core::theme::Theme;
use zee_core::config::Config;
use zee_core::file_tree::FileTree;
use zee_core::outline::{self, OutlineNode};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    Files,
    Outline,
    History,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTabEntry {
    pub path: Option<PathBuf>,
    pub unsaved_content: Option<String>,
    pub cursor: usize,
    pub scroll_row: usize,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabDisplayLabel {
    pub name: String,
    pub disambiguator: Option<String>,
    pub full_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EditorViewportMetrics {
    pub visible_lines: usize,
    pub visible_cols: usize,
    pub wrap_width_px: f32,
    pub ascii_width_px: f32,
    pub cjk_width_px: f32,
}

impl Default for EditorViewportMetrics {
    fn default() -> Self {
        Self {
            visible_lines: 30,
            visible_cols: 80,
            wrap_width_px: 800.0,
            ascii_width_px: 8.0,
            cjk_width_px: 16.0,
        }
    }
}

const MAX_CLOSED_TABS_HISTORY: usize = 20;

pub struct Workspace {
    pub editors: Vec<Editor>,
    pub active_editor_index: usize,
    pub closed_tabs: Vec<ClosedTabEntry>,
    pub has_custom_root: bool,
    pub theme: Theme,
    pub config: Config,
    pub sidebar_visible: bool,
    pub sidebar_tab: SidebarTab,
    /// Cached VCS repository state produced asynchronously by the active `vcs_provider` Lua
    /// plugin so the UI thread never spawns blocking VCS subprocesses during render.
    pub vcs_is_repo: bool,
    /// Resolved repository root path for the currently displayed VCS history/branch
    /// (may be a subfolder of `file_tree.root_path` in multi-repo workspaces like `Documents/`).
    pub vcs_repo_root: Option<PathBuf>,
    /// Cached result of comparing `vcs_repo_root` with `file_tree.root_path` so
    /// `SidebarView::render` never calls blocking `std::fs::canonicalize()` per frame.
    pub vcs_root_is_workspace_root: bool,
    /// True when the probed directory is not itself a repository yet contains child repositories,
    /// so outer initialization is withheld to prevent embedded repositories.
    pub vcs_has_nested_repos: bool,
    /// Optional explicit directory pinned for the History tab (set when choosing "History" from
    /// a sidebar context menu on a subfolder repo; cleared when switching tabs or root folder).
    pub vcs_selected_dir: Option<PathBuf>,
    /// Cached current VCS branch/bookmark name for the active repository.
    pub vcs_branch: String,
    /// Cached recent VCS history entries for the active repository.
    pub vcs_commits: Vec<zee_core::vcs::VcsCommitItem>,
    pub file_tree: FileTree,
    pub outline_nodes: Vec<OutlineNode>,
    pub plugin_manager: zee_core::plugin::PluginManager,
    pub vi_cmd: Option<String>,
    pub vi_cmd_preedit: Option<String>,
    pub vi_message: Option<(String, bool)>,
    pub plugins_version: usize,
    pub modal_open: bool,
    pub available_update: Option<String>,
    pub viewport_metrics: EditorViewportMetrics,
    pub find_panel_visible: bool,
    pub find_panel_replace_mode: bool,
    /// Queued `(title, message)` alert dialog to be presented by `WindowView` (e.g. when a user
    /// attempts to open a binary file from the sidebar, file dialog, drag-and-drop, or CLI args).
    pub pending_alert: Option<(String, String)>,
}

impl Workspace {
    pub fn new(config: Config) -> Self {
        Self::new_with_root(config, None)
    }

    pub fn new_with_root(config: Config, root_path: Option<PathBuf>) -> Self {
        // Safely fall back to the user's home directory if a saved folder was deleted or unmounted.
        let valid_root = root_path.filter(|p| p.is_dir());
        let is_custom_root = valid_root.is_some();
        let root = valid_root.unwrap_or_else(zee_core::file_tree::user_root_dir);
        let file_tree = FileTree::new(&root, config.show_hidden);
        let sidebar_visible = if is_custom_root { true } else { config.sidebar };
        let plugin_manager = zee_core::plugin::PluginManager::new();

        let mut initial_editor = Editor::new();
        initial_editor.vi_mode = if config.vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };

        let theme = if config.theme == "terminal-default" || config.theme.is_empty() {
            Theme::default()
        } else {
            Theme::find_by_name(&config.theme).unwrap_or_default()
        };

        Self {
            editors: vec![initial_editor],
            active_editor_index: 0,
            closed_tabs: Vec::new(),
            has_custom_root: is_custom_root,
            theme,
            config,
            sidebar_visible,
            sidebar_tab: SidebarTab::Files,
            vcs_is_repo: false,
            vcs_repo_root: None,
            vcs_root_is_workspace_root: false,
            vcs_has_nested_repos: false,
            vcs_selected_dir: None,
            vcs_branch: String::new(),
            vcs_commits: Vec::new(),
            file_tree,
            outline_nodes: Vec::new(),
            plugin_manager,
            vi_cmd: None,
            vi_cmd_preedit: None,
            vi_message: None,
            plugins_version: 0,
            modal_open: false,
            available_update: zee_core::selfupdate::get_cached_available_update(),
            viewport_metrics: EditorViewportMetrics::default(),
            find_panel_visible: false,
            find_panel_replace_mode: false,
            pending_alert: None,
        }
    }

    /// Queues a modal `(title, message)` alert for `WindowView` to present.
    pub fn set_alert(&mut self, title: String, message: String) {
        self.pending_alert = Some((title, message));
    }

    /// Takes the next queued alert, if any.
    pub fn take_pending_alert(&mut self) -> Option<(String, String)> {
        self.pending_alert.take()
    }

    /// Attempts to open `path` in a new/existing tab. If opening fails (e.g. a binary file
    /// rejected by [`Editor::from_file`]), does not open a tab and queues a localized alert
    /// via [`Self::set_alert`] so `WindowView` displays a modal alert dialog.
    pub fn open_file_or_alert(&mut self, path: &std::path::Path, i18n: &zee_core::i18n::I18n) -> bool {
        match Editor::from_file(path) {
            Ok(editor) => {
                self.add_editor(editor);
                self.update_outline();
                true
            }
            Err(err) => {
                let (title, message) = zee_core::buffer::format_open_file_error(&err, path, i18n);
                self.set_alert(title, message);
                false
            }
        }
    }

    /// Computes accurate editor viewport metrics (visible lines, visible columns, and wrap width)
    /// from the window dimensions and active chrome (tab bar, menu bar, find/replace panel,
    /// status bar, vi command line, sidebar, and line-number gutter).
    #[allow(clippy::too_many_arguments)]
    pub fn compute_editor_viewport_metrics(
        viewport_width_px: f32,
        viewport_height_px: f32,
        line_height_px: f32,
        sidebar_visible: bool,
        line_numbers: bool,
        vi_mode: bool,
        find_panel_visible: bool,
        find_panel_replace_mode: bool,
        ascii_width_px: f32,
        cjk_width_px: f32,
    ) -> EditorViewportMetrics {
        let line_h = line_height_px.max(1.0);
        let ascii_w = if ascii_width_px > 0.0 { ascii_width_px } else { 8.0 };
        let cjk_w = if cjk_width_px > 0.0 { cjk_width_px } else { ascii_w * 2.0 };

        let tab_bar_height = 36.0f32;
        #[cfg(not(target_os = "macos"))]
        let menu_bar_height = 28.0f32;
        #[cfg(target_os = "macos")]
        let menu_bar_height = 0.0f32;
        let status_bar_height = if vi_mode { 46.0f32 } else { 24.0f32 };
        let find_panel_height = if !find_panel_visible {
            0.0f32
        } else if find_panel_replace_mode {
            80.0f32
        } else {
            46.0f32
        };

        let chrome_height = tab_bar_height + menu_bar_height + status_bar_height + find_panel_height;
        let editor_height = (viewport_height_px - chrome_height).max(line_h);
        let visible_lines = (editor_height / line_h).floor().max(1.0) as usize;

        let sidebar_width = if sidebar_visible { 240.0f32 } else { 0.0f32 };
        let gutter_width = if line_numbers { 52.0f32 } else { 0.0f32 };
        let text_left_padding = if line_numbers { 6.0f32 } else { 0.0f32 };
        let wrap_width_px = (viewport_width_px - sidebar_width - gutter_width - text_left_padding - 16.0).max(100.0);
        let visible_cols = (wrap_width_px / ascii_w).floor().max(1.0) as usize;

        EditorViewportMetrics {
            visible_lines,
            visible_cols,
            wrap_width_px,
            ascii_width_px: ascii_w,
            cjk_width_px: cjk_w,
        }
    }

    pub fn sync_font_metrics(&mut self, ascii_width_px: f32, cjk_width_px: f32) {
        if ascii_width_px > 0.0 {
            self.viewport_metrics.ascii_width_px = ascii_width_px;
        }
        if cjk_width_px > 0.0 {
            self.viewport_metrics.cjk_width_px = cjk_width_px;
        }
    }

    pub fn sync_viewport_from_window_size(&mut self, viewport_width_px: f32, viewport_height_px: f32) {
        self.viewport_metrics = Self::compute_editor_viewport_metrics(
            viewport_width_px,
            viewport_height_px,
            self.config.line_height,
            self.sidebar_visible,
            self.config.line_numbers,
            self.config.vi_mode,
            self.find_panel_visible,
            self.find_panel_replace_mode,
            self.viewport_metrics.ascii_width_px,
            self.viewport_metrics.cjk_width_px,
        );
    }

    pub fn ensure_active_editor_cursor_visible(&mut self, center_if_offscreen: bool) {
        self.ensure_active_editor_range_visible(None, center_if_offscreen);
    }

    pub fn ensure_active_editor_range_visible(
        &mut self,
        visible_range: Option<std::ops::Range<usize>>,
        center_if_offscreen: bool,
    ) {
        let word_wrap = self.config.word_wrap;
        let tab_size = self.config.tab_size;
        let m = self.viewport_metrics;
        if let Some(editor) = self.active_editor_mut() {
            editor.ensure_cursor_visible_with_metrics(
                m.visible_lines,
                m.visible_cols,
                word_wrap,
                tab_size,
                m.wrap_width_px,
                m.ascii_width_px,
                m.cjk_width_px,
                visible_range,
                center_if_offscreen,
            );
        }
    }

    /// Runs a search in the active editor (optionally scoped to `scope`), returning either the
    /// number of matches or a regex syntax error string.
    pub fn run_search_in_range(
        &mut self,
        query: &zee_core::search::SearchQuery,
        scope: Option<std::ops::Range<usize>>,
    ) -> Result<usize, String> {
        let matched_range = {
            let editor = match self.active_editor_mut() {
                Some(e) => e,
                None => return Ok(0),
            };
            if query.pattern.is_empty() {
                editor.find_results.clear();
                editor.current_match_idx = None;
                if scope.is_none() {
                    editor.selection = None;
                    editor.selection_anchor = None;
                }
                return Ok(0);
            }
            match editor.search_in_range_checked(query, scope) {
                Ok(results) => {
                    editor.find_results = results;
                }
                Err(err) => {
                    editor.find_results.clear();
                    editor.current_match_idx = None;
                    return Err(err);
                }
            }
            if !editor.find_results.is_empty() {
                let cursor = editor.cursor;
                let idx = editor
                    .find_results
                    .iter()
                    .position(|m| m.char_range.start >= cursor)
                    .unwrap_or(0);
                editor.current_match_idx = Some(idx);
                let range = editor.find_results[idx].char_range.clone();
                editor.cursor = range.start;
                editor.selection = Some(range.clone());
                editor.selection_anchor = None;
                Some((editor.find_results.len(), range))
            } else {
                editor.current_match_idx = None;
                editor.selection = None;
                editor.selection_anchor = None;
                None
            }
        };

        if let Some((count, range)) = matched_range {
            self.ensure_active_editor_range_visible(Some(range), true);
            Ok(count)
        } else {
            Ok(0)
        }
    }

    /// Runs a search in the active editor, selects the first match at or after the current
    /// cursor (wrapping to the top if none), and scrolls the viewport so the match is visible.
    pub fn run_search(&mut self, query: &zee_core::search::SearchQuery) -> usize {
        self.run_search_in_range(query, None).unwrap_or(0)
    }

    /// Jumps to the next search match in the active editor and scrolls it into view.
    pub fn search_next(&mut self) -> Option<usize> {
        let target = {
            let editor = self.active_editor_mut()?;
            if editor.find_results.is_empty() {
                return None;
            }
            let total_chars = editor.rope.len_chars();
            let idx = match editor.current_match_idx {
                Some(i) if i < editor.find_results.len() => (i + 1) % editor.find_results.len(),
                _ => 0,
            };
            let range = editor.find_results[idx].char_range.clone();
            if range.start > range.end || range.end > total_chars {
                // Stale search results after buffer shrink: clear them safely instead of setting OOB selection.
                editor.find_results.clear();
                editor.current_match_idx = None;
                return None;
            }
            editor.current_match_idx = Some(idx);
            editor.cursor = range.start;
            editor.selection = Some(range.clone());
            editor.selection_anchor = None;
            (idx, range)
        };
        self.ensure_active_editor_range_visible(Some(target.1), true);
        Some(target.0)
    }

    /// Jumps to the previous search match in the active editor and scrolls it into view.
    pub fn search_prev(&mut self) -> Option<usize> {
        let target = {
            let editor = self.active_editor_mut()?;
            if editor.find_results.is_empty() {
                return None;
            }
            let total_chars = editor.rope.len_chars();
            let idx = match editor.current_match_idx {
                Some(i) if i > 0 && i < editor.find_results.len() => i - 1,
                _ => editor.find_results.len() - 1,
            };
            let range = editor.find_results[idx].char_range.clone();
            if range.start > range.end || range.end > total_chars {
                editor.find_results.clear();
                editor.current_match_idx = None;
                return None;
            }
            editor.current_match_idx = Some(idx);
            editor.cursor = range.start;
            editor.selection = Some(range.clone());
            editor.selection_anchor = None;
            (idx, range)
        };
        self.ensure_active_editor_range_visible(Some(target.1), true);
        Some(target.0)
    }

    /// Replaces the currently selected match in the active editor (optionally scoped to `scope`,
    /// updating `scope.end` by the character-length delta), re-runs the search, and scrolls into view.
    pub fn replace_current_in_range(
        &mut self,
        query: &zee_core::search::SearchQuery,
        replace_text: &str,
        mut scope: Option<&mut std::ops::Range<usize>>,
    ) -> bool {
        if query.pattern.is_empty() {
            return false;
        }
        let replace_chars = replace_text.chars().count();
        let replaced = {
            let editor = match self.active_editor_mut() {
                Some(e) if !e.read_only => e,
                _ => return false,
            };
            if let Some(idx) = editor.current_match_idx {
                if idx < editor.find_results.len() {
                    let m = editor.find_results[idx].clone();
                    let within_scope = scope
                        .as_ref()
                        .map(|s| m.char_range.start >= s.start && m.char_range.end <= s.end)
                        .unwrap_or(true);
                    // Validate that `m.char_range` still matches `query` so edits or tab switches
                    // since the last search can never silently overwrite unrelated characters.
                    let still_matches = within_scope
                        && m.char_range.end <= editor.rope.len_chars()
                        && editor
                            .search_in_range_checked(query, scope.as_deref().cloned())
                            .map(|fresh| fresh.iter().any(|fm| fm.char_range == m.char_range))
                            .unwrap_or(false);
                    if still_matches {
                        let old_len = m.char_range.end.saturating_sub(m.char_range.start);
                        editor.replace(m.char_range, replace_text);
                        if let Some(s) = scope.as_deref_mut() {
                            s.end = (s.end + replace_chars).saturating_sub(old_len);
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        };

        let next_scope = scope.as_deref().cloned();
        let remaining = self.run_search_in_range(query, next_scope).unwrap_or(0);
        if replaced && remaining == 0 {
            self.ensure_active_editor_cursor_visible(true);
        }
        replaced
    }

    /// Replaces the currently selected match in the active editor, re-runs the search to advance
    /// to the next match, and ensures the next match (or replaced position when no matches remain)
    /// is scrolled into view.
    pub fn replace_current(&mut self, query: &zee_core::search::SearchQuery, replace_text: &str) -> bool {
        self.replace_current_in_range(query, replace_text, None)
    }

    /// Replaces all occurrences matching `query` in the active editor (or inside `scope`) as a
    /// single Undo transaction, updating `scope.end` by the net character delta.
    pub fn replace_all_in_range(
        &mut self,
        query: &zee_core::search::SearchQuery,
        replace_text: &str,
        mut scope: Option<&mut std::ops::Range<usize>>,
    ) -> usize {
        let replace_chars = replace_text.chars().count();
        let count = {
            let editor = match self.active_editor_mut() {
                Some(e) if !e.read_only => e,
                _ => return 0,
            };
            if query.pattern.is_empty() {
                editor.find_results.clear();
                editor.current_match_idx = None;
                editor.selection = None;
                return 0;
            }
            let results = match editor.search_in_range_checked(query, scope.as_deref().cloned()) {
                Ok(r) => r,
                Err(_) => return 0,
            };
            let count = results.len();
            if count > 0 {
                let mut total_old_chars = 0usize;
                editor.with_undo_group(|ed| {
                    for m in results.into_iter().rev() {
                        total_old_chars += m.char_range.end.saturating_sub(m.char_range.start);
                        ed.replace(m.char_range, replace_text);
                    }
                });
                if let Some(s) = scope.as_deref_mut() {
                    s.end = (s.end + count * replace_chars).saturating_sub(total_old_chars);
                }
            }
            count
        };

        let next_scope = scope.as_deref().cloned();
        let remaining = self.run_search_in_range(query, next_scope).unwrap_or(0);
        if count > 0 && remaining == 0 {
            self.ensure_active_editor_cursor_visible(true);
        }
        count
    }

    /// Replaces all occurrences matching `query` in the active editor and scrolls the viewport
    /// so the resulting position (or next remaining match) is visible and scroll bounds are valid.
    pub fn replace_all(&mut self, query: &zee_core::search::SearchQuery, replace_text: &str) -> usize {
        self.replace_all_in_range(query, replace_text, None)
    }

    /// Vi `*` / `#` word search at cursor with automatic scrolling to the matched word.
    pub fn vi_search_word_at_cursor(&mut self, forward: bool) {
        let sel = {
            let editor = match self.active_editor_mut() {
                Some(e) => e,
                None => return,
            };
            editor.search_word_at_cursor(forward);
            editor.selection.clone()
        };
        if sel.is_some() {
            self.ensure_active_editor_range_visible(sel, true);
        } else {
            self.ensure_active_editor_cursor_visible(false);
        }
    }

    /// Vi `:s///` range substitution with automatic scrolling to the substituted line.
    pub fn vi_substitute_range(
        &mut self,
        range: zee_core::ExRange,
        pattern: &str,
        replacement: &str,
        global: bool,
        ignore_case: bool,
    ) -> Result<usize, String> {
        let result = {
            let editor = match self.active_editor_mut() {
                Some(e) => e,
                None => return Ok(0),
            };
            let (start_l, end_l) = match range {
                zee_core::ExRange::CurrentLine => {
                    let (cur_l, _) = editor.char_to_line_col(editor.cursor);
                    (cur_l + 1, cur_l + 1)
                }
                zee_core::ExRange::EntireBuffer => (1, editor.line_count()),
                zee_core::ExRange::LineRange(s, e) => (s, e),
            };
            editor.substitute_range(start_l, end_l, pattern, replacement, global, ignore_case)
        };

        if let Ok(count) = result {
            if count > 0 {
                self.ensure_active_editor_cursor_visible(true);
            }
        }
        result
    }


    pub fn set_root_path(&mut self, path: PathBuf) {
        self.file_tree.set_root(path);
        self.has_custom_root = true;
        self.sidebar_visible = true;
        self.sidebar_tab = SidebarTab::Files;
        self.vcs_is_repo = false;
        self.vcs_repo_root = None;
        self.vcs_has_nested_repos = false;
        self.vcs_selected_dir = None;
        self.vcs_branch.clear();
        self.vcs_commits.clear();
    }

    /// Applies a workspace folder tree and initial VCS status that were loaded off the UI thread
    /// (`cx.background_executor()`), avoiding synchronous `fs::read_dir` / VCS probes on the main
    /// thread and eliminating any stale `vcs_is_repo == false` window after opening a folder.
    pub fn apply_loaded_folder(&mut self, tree: FileTree, vcs_status: zee_core::vcs::VcsStatus) {
        self.file_tree = tree;
        self.has_custom_root = true;
        self.sidebar_visible = true;
        self.sidebar_tab = SidebarTab::Files;
        self.vcs_selected_dir = None;
        self.set_vcs_status(vcs_status);
    }

    /// Resolves which directory the `History` tab should probe for VCS status.
    ///
    /// Priority:
    /// 1. Explicit `vcs_selected_dir` (e.g., user right-clicked a subfolder repo and chose History).
    /// 2. Parent directory of the active editor file when it lies inside `file_tree.root_path`
    ///    (enables automatic multi-repo History tracking when opening a parent folder like `Documents/`).
    /// 3. Fallback to `file_tree.root_path`.
    pub fn active_vcs_probe_dir(&self) -> PathBuf {
        if let Some(dir) = &self.vcs_selected_dir {
            if dir.is_dir() {
                return dir.clone();
            }
        }
        if let Some(parent) = self
            .active_editor()
            .and_then(|e| e.path.as_deref())
            .and_then(|p| p.parent())
        {
            if !parent.as_os_str().is_empty()
                && parent.is_dir()
                && parent.starts_with(&self.file_tree.root_path)
            {
                return parent.to_path_buf();
            }
        }
        self.file_tree.root_path.clone()
    }

    /// Returns `true` whenever a `vcs_provider` Lua plugin is installed so the sidebar `History`
    /// tab is available both before and after initializing version control in a folder.
    pub fn should_show_vcs_history_tab(&self) -> bool {
        self.plugin_manager.has_vcs_provider()
    }

    /// Updates cached VCS side-panel metadata (`is_repo`, `repo_root`, `has_nested_repos`, branch,
    /// commit history) produced on the background executor so `SidebarView` stays non-blocking.
    pub fn set_vcs_status(&mut self, status: zee_core::vcs::VcsStatus) {
        self.vcs_is_repo = status.is_repo;
        self.vcs_has_nested_repos = status.has_nested_repos;
        if status.is_repo {
            let resolved_root = if !status.repo_root.is_empty() {
                PathBuf::from(&status.repo_root)
            } else {
                self.file_tree.root_path.clone()
            };
            self.vcs_root_is_workspace_root =
                zee_core::vcs::paths_refer_to_same_dir(&resolved_root, &self.file_tree.root_path);
            self.vcs_repo_root = Some(resolved_root);
            self.vcs_branch = status.branch;
            self.vcs_commits = status.commits;
        } else {
            self.vcs_repo_root = None;
            self.vcs_root_is_workspace_root = false;
            self.vcs_branch.clear();
            self.vcs_commits.clear();
        }
    }

    pub fn reload_config(&mut self) {
        self.reload_config_with_appearance(gpui::WindowAppearance::Dark);
    }

    pub fn reload_config_with_appearance(&mut self, appearance: gpui::WindowAppearance) {
        let config = Config::load();
        self.theme = crate::app::resolve_theme(&config, appearance);
        self.config = config;
    }

    pub fn reload_plugins(&mut self) {
        self.plugin_manager = zee_core::plugin::PluginManager::new();
        self.plugins_version = self.plugins_version.wrapping_add(1);
        if !self.should_show_vcs_history_tab() {
            self.set_vcs_status(zee_core::vcs::VcsStatus::default());
            if self.sidebar_tab == SidebarTab::History {
                self.sidebar_tab = SidebarTab::Files;
            }
        }
    }

    pub fn update_outline(&mut self) {
        if let Some((ext, text)) = self.active_editor().map(|e| {
            let ext = e.path.as_ref()
                .and_then(|p| p.extension())
                .and_then(|e| e.to_str())
                .unwrap_or("md")
                .to_string();
            let text = e.rope.to_string();
            (ext, text)
        }) {
            self.outline_nodes = outline::extract_outline(Some(&mut self.plugin_manager), &ext, &text);
        } else {
            self.outline_nodes.clear();
        }
    }

    pub fn apply_plugin_transform(&mut self, command: &str) {
        let (has_selection, range, text_to_transform) = if let Some(editor) = self.active_editor() {
            if editor.read_only {
                return;
            }
            let total_chars = editor.rope.len_chars();
            if let Some(range) = editor.selection.clone() {
                let start = range.start.min(range.end).min(total_chars);
                let end = range.start.max(range.end).min(total_chars);
                if start < end {
                    (true, start..end, editor.rope.slice(start..end).to_string())
                } else {
                    (false, 0..0, editor.rope.to_string())
                }
            } else {
                (false, 0..0, editor.rope.to_string())
            }
        } else {
            return;
        };

        let transformed = match self.plugin_manager.transform_text(command, &text_to_transform) {
            Some(t) => t,
            None => return,
        };

        let is_insertion_cmd = command.starts_with("lorem_") || command == "generate_toc";
        if !is_insertion_cmd && transformed == text_to_transform {
            return;
        }

        let did_edit = if let Some(editor) = self.active_editor_mut() {
            if editor.read_only {
                false
            } else if has_selection {
                let transformed_chars = transformed.chars().count();
                editor.with_undo_group(|ed| {
                    ed.delete(range.clone());
                    ed.insert(range.start, &transformed);
                });
                editor.cursor = (range.start + transformed_chars).min(editor.rope.len_chars());
                editor.selection = Some(range.start..editor.cursor);
                true
            } else if is_insertion_cmd {
                if transformed.is_empty() {
                    false
                } else {
                    let insert_pos = editor.cursor.min(editor.rope.len_chars());
                    let transformed_chars = transformed.chars().count();
                    editor.insert(insert_pos, &transformed);
                    editor.cursor = (insert_pos + transformed_chars).min(editor.rope.len_chars());
                    editor.selection = None;
                    true
                }
            } else {
                editor.with_undo_group(|ed| {
                    let len = ed.rope.len_chars();
                    ed.delete(0..len);
                    ed.insert(0, &transformed);
                });
                editor.cursor = editor.cursor.min(editor.rope.len_chars());
                true
            }
        } else {
            false
        };
        if did_edit {
            self.ensure_active_editor_cursor_visible(false);
            self.update_outline();
        }
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_visible = !self.sidebar_visible;
        self.config.sidebar = self.sidebar_visible;
        let _ = Config::write_key("sidebar", &self.sidebar_visible.to_string());
    }

    pub fn jump_to_line(&mut self, line: usize) {
        self.jump_to_line_col(line, 0);
    }

    pub fn jump_to_line_col(&mut self, line: usize, col: usize) {
        if let Some(editor) = self.active_editor_mut() {
            let line_count = editor.line_count();
            let target_line = line.min(line_count.saturating_sub(1));
            let line_start_char = editor.rope.line_to_char(target_line);
            let line_slice = editor.rope.line(target_line);
            let line_str = line_slice.to_string();
            let trim_nl = if line_str.ends_with("\r\n") {
                2
            } else if line_str.ends_with('\n') || line_str.ends_with('\r') {
                1
            } else {
                0
            };
            let line_len = line_slice.len_chars().saturating_sub(trim_nl);
            editor.cursor = line_start_char + col.min(line_len);
            editor.selection = None;
            editor.selection_anchor = None;
            editor.scroll_row = target_line.saturating_sub(5);
        }
    }

    /// Updates open editor paths after renaming a file or directory from `old_path` to `new_path`.
    /// Handles both exact file matches and nested editors inside a renamed directory without
    /// touching sibling paths that merely share a string prefix.
    pub fn update_editor_paths_for_rename(
        &mut self,
        old_path: &std::path::Path,
        new_path: &std::path::Path,
    ) -> usize {
        let mut updated = 0;
        for editor in &mut self.editors {
            if let Some(ref p) = editor.path {
                if p == old_path {
                    editor.path = Some(new_path.to_path_buf());
                    updated += 1;
                } else if let Ok(rel) = p.strip_prefix(old_path) {
                    editor.path = Some(new_path.join(rel));
                    updated += 1;
                }
            }
        }
        updated
    }

    pub fn reload_active_editor(&mut self) -> anyhow::Result<()> {
        if let Some(editor) = self.active_editor_mut() {
            editor.reload_from_disk()?;
        }
        self.update_outline();
        Ok(())
    }

    pub fn active_editor(&self) -> Option<&Editor> {
        self.editors.get(self.active_editor_index)
    }

    pub fn active_editor_mut(&mut self) -> Option<&mut Editor> {
        self.editors.get_mut(self.active_editor_index)
    }

    /// Finds an open editor by its process-unique [`Editor::id`].
    #[allow(dead_code)]
    pub fn editor_by_id(&self, id: u64) -> Option<&Editor> {
        self.editors.iter().find(|e| e.id == id)
    }

    /// Finds a mutable reference to an open editor by its process-unique [`Editor::id`].
    pub fn editor_by_id_mut(&mut self, id: u64) -> Option<&mut Editor> {
        self.editors.iter_mut().find(|e| e.id == id)
    }

    /// Phase 1 of GUI async save: prepares an immutable [`zee_core::buffer::SavePayload`]
    /// for the active editor on the UI thread without performing any disk I/O.
    ///
    /// - When `target_path` is `Some(p)`, saves to `p` (Save As / first-time Save).
    /// - When `target_path` is `None`, saves to the active editor's existing `path` (returns
    ///   `None` if the active editor has no path yet or no editor is active).
    /// - Save-time cleanup (`trim_trailing_whitespace`, `ensure_final_newline`) is applied
    ///   using `target_path` so saving an untitled buffer to `.md` skips formatting on the
    ///   very first save.
    pub fn prepare_active_editor_save_payload(
        &mut self,
        target_path: Option<PathBuf>,
    ) -> Option<(u64, zee_core::buffer::SavePayload)> {
        let editor_id = self.active_editor()?.id;
        self.prepare_editor_save_payload_by_id(editor_id, target_path)
    }

    /// Phase 1 of GUI async save for a specific editor ID so switching tabs while a Save As sheet
    /// is open can never snapshot or overwrite the wrong buffer.
    pub fn prepare_editor_save_payload_by_id(
        &mut self,
        editor_id: u64,
        target_path: Option<PathBuf>,
    ) -> Option<(u64, zee_core::buffer::SavePayload)> {
        let trim = self.config.trim_trailing_whitespace;
        let ensure_nl = self.config.ensure_final_newline;
        let editor = self.editor_by_id_mut(editor_id)?;
        let resolved_path = target_path.or_else(|| editor.path.clone())?;
        let payload = editor.prepare_save_payload(resolved_path, trim, ensure_nl);
        Some((editor_id, payload))
    }

    /// Phase 3 of GUI async save: applies the result of a completed background write back to
    /// the exact editor identified by `editor_id`.
    ///
    /// Returns `true` if the editor is still open and was updated, or `false` if the tab was
    /// closed while disk I/O was in flight (in which case the result is safely ignored).
    /// Also refreshes the outline if the saved editor is currently active.
    pub fn complete_editor_save(
        &mut self,
        editor_id: u64,
        path: PathBuf,
        snapshot_undo_len: usize,
        snapshot_fingerprint: u64,
        detected_syntax: Option<zee_core::syntax::SyntaxHighlighter>,
    ) -> bool {
        let Some(editor) = self.editor_by_id_mut(editor_id) else {
            return false;
        };
        editor.mark_saved(
            path,
            snapshot_undo_len,
            snapshot_fingerprint,
            detected_syntax,
        );
        if self.active_editor().map(|e| e.id) == Some(editor_id) {
            self.update_outline();
        }
        true
    }

    /// Updates the recorded on-disk metadata snapshot for the editor matching `editor_id`
    /// after an async save completes (also refreshes `read_only` from the newly written file).
    pub fn update_editor_disk_snapshot_by_id(
        &mut self,
        editor_id: u64,
        snapshot: Option<zee_core::buffer::DiskMetadataSnapshot>,
    ) -> bool {
        let Some(editor) = self.editor_by_id_mut(editor_id) else {
            return false;
        };
        editor.update_disk_snapshot(snapshot);
        true
    }

    /// Applies a background-decoded [`zee_core::buffer::ReloadPayload`] to the editor matching
    /// `editor_id`. When `only_if_clean` is `true`, refuses to overwrite if the user started
    /// typing while the background reload was in flight.
    pub fn apply_reloaded_editor_by_id(
        &mut self,
        editor_id: u64,
        payload: zee_core::buffer::ReloadPayload,
        only_if_clean: bool,
    ) -> bool {
        let Some(editor) = self.editor_by_id_mut(editor_id) else {
            return false;
        };
        if only_if_clean && editor.is_modified() {
            return false;
        }
        editor.apply_reload_payload(payload);
        if self.active_editor().map(|e| e.id) == Some(editor_id) {
            self.update_outline();
        }
        true
    }

    /// Records that the user intentionally chose to keep local modifications over the
    /// externally changed file version `disk_snapshot` so passive focus checks do not re-prompt.
    pub fn acknowledge_external_change_by_id(
        &mut self,
        editor_id: u64,
        disk_snapshot: zee_core::buffer::DiskMetadataSnapshot,
    ) -> bool {
        let Some(editor) = self.editor_by_id_mut(editor_id) else {
            return false;
        };
        editor.acknowledged_external_snapshot = Some(disk_snapshot);
        true
    }

    /// Synchronizes an editor's `read_only` flag from a fresh on-disk metadata probe.
    pub fn sync_editor_read_only_by_id(&mut self, editor_id: u64, read_only: bool) -> bool {
        let Some(editor) = self.editor_by_id_mut(editor_id) else {
            return false;
        };
        if editor.read_only != read_only {
            editor.read_only = read_only;
            true
        } else {
            false
        }
    }

    /// Synchronously saves the active editor to its existing path.
    ///
    /// Kept for unit tests and non-interactive paths; interactive GUI handlers should use
    /// [`Self::prepare_active_editor_save_payload`] + background disk write +
    /// [`Self::complete_editor_save`] so disk I/O never blocks the UI thread.
    #[allow(dead_code)]
    pub fn save_active_editor(&mut self) -> anyhow::Result<()> {
        let trim = self.config.trim_trailing_whitespace;
        let ensure_nl = self.config.ensure_final_newline;
        if let Some(editor) = self.active_editor_mut() {
            editor.cleanup_on_save(trim, ensure_nl);
            editor.save()
        } else {
            anyhow::bail!("No active editor")
        }
    }

    /// Synchronously saves the active editor to `path`.
    ///
    /// Kept for unit tests and non-interactive paths; interactive GUI handlers should use the
    /// two-phase async save pipeline.
    #[allow(dead_code)]
    pub fn save_as_active_editor<P: AsRef<std::path::Path>>(&mut self, path: P) -> anyhow::Result<()> {
        let trim = self.config.trim_trailing_whitespace;
        let ensure_nl = self.config.ensure_final_newline;
        let path_ref = path.as_ref();
        if let Some(editor) = self.active_editor_mut() {
            editor.cleanup_on_save_for_path(Some(path_ref), trim, ensure_nl);
            editor.save_as(path_ref)
        } else {
            anyhow::bail!("No active editor")
        }
    }

    #[allow(dead_code)]
    pub fn find_editor_by_path(&self, path: &std::path::Path) -> Option<usize> {
        self.editors.iter().position(|e| e.path.as_ref() == Some(&path.to_path_buf()))
    }

    /// Explicitly opens a brand-new untitled tab (Cmd+T / Ctrl+T / File -> New Tab / `+`).
    /// Always appends a new tab rather than silently replacing an existing empty untitled tab,
    /// while opening files via [`Self::add_editor`] still replaces a clean initial empty tab.
    pub fn new_tab(&mut self) {
        let mut editor = Editor::new();
        editor.vi_mode = if self.config.vi_mode {
            zee_core::ViMode::Normal
        } else {
            zee_core::ViMode::Insert
        };
        self.editors.push(editor);
        self.active_editor_index = self.editors.len() - 1;
        self.update_outline();
    }

    /// Switches the active editor's syntax highlighter by display name (case-insensitive,
    /// matching all built-in and user-installed `~/.config/zee/syntax/*.toml` definitions).
    ///
    /// # Design Note
    /// Selecting `"Plain Text"` attaches the ruleless built-in `"Plain Text"` definition
    /// rather than clearing `syntax_highlighter` to `None` whenever the definition is available.
    /// This mirrors `zee-tui`, clears all highlight tokens immediately, reports `"Plain Text"`
    /// in the status bar and menu checkmarks, and keeps `syntax_highlighter.is_some()` so
    /// subsequent saves do not auto-detect and overwrite the user's explicit `"Plain Text"` choice.
    pub fn set_active_syntax(&mut self, syntax_name: &str) -> bool {
        let Some(editor) = self.active_editor_mut() else {
            return false;
        };

        if let Some(def) = zee_core::syntax::SyntaxDefinition::find_by_name(syntax_name) {
            if let Ok(highlighter) = zee_core::syntax::SyntaxHighlighter::new(def) {
                editor.update_syntax(Some(highlighter));
                return true;
            }
        } else if syntax_name.eq_ignore_ascii_case("Plain Text") {
            editor.update_syntax(None);
            return true;
        }

        false
    }

    pub fn new_from_template(&mut self, template_id: &str) {
        let templates = zee_core::template::Template::load_all();
        if let Some(tpl) = templates.iter().find(|t| t.id == template_id) {
            let (content, cursor_offset) = tpl.expand(None);
            let mut editor = Editor::new();
            editor.vi_mode = if self.config.vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
            editor.insert(0, &content);
            editor.cursor = cursor_offset.min(editor.rope.len_chars());
            editor.selection = None;
            editor.selection_anchor = None;

            if !tpl.extension.is_empty() {
                let ext_clean = tpl.extension.trim_start_matches('.');
                let syntax_defs = zee_core::syntax::SyntaxDefinition::load_all();
                if let Some(def) = syntax_defs.iter().find(|s| s.meta.extensions.iter().any(|e| e == ext_clean)) {
                    if let Ok(highlighter) = zee_core::syntax::SyntaxHighlighter::new(def.clone()) {
                        editor.update_syntax(Some(highlighter));
                    }
                }
            }

            self.add_editor(editor);
        } else {
            self.new_tab();
        }
    }

    pub fn add_editor(&mut self, mut editor: Editor) {
        editor.vi_mode = if self.config.vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
        if let Some(path) = &editor.path {
            let mut recent = zee_core::recent::RecentFiles::load();
            recent.add(path);

            if let Some(idx) = self.editors.iter().position(|e| e.path.as_ref() == Some(path)) {
                self.active_editor_index = idx;
                return;
            }
        }

        // If there is only 1 tab and it is an unpinned, untitled, unmodified empty buffer, replace it
        if self.editors.len() == 1 {
            let first = &self.editors[0];
            if !first.pinned && !first.is_modified() && first.path.is_none() && first.rope.len_chars() == 0 {
                self.editors[0] = editor;
                self.active_editor_index = 0;
                return;
            }
        }

        if self.active_editor_index < self.editors.len() {
            let active = &self.editors[self.active_editor_index];
            if !active.pinned && !active.is_modified() && active.path.is_none() && active.rope.len_chars() == 0 {
                if editor.pinned {
                    self.editors.remove(self.active_editor_index);
                    let pos = self.pinned_count();
                    self.editors.insert(pos, editor);
                    self.active_editor_index = pos;
                } else {
                    self.editors[self.active_editor_index] = editor;
                }
                return;
            }
        }

        // Preserve pinned-left tab invariant when adding a pinned editor
        if editor.pinned {
            let pos = self.pinned_count();
            self.editors.insert(pos, editor);
            self.active_editor_index = pos;
        } else {
            self.editors.push(editor);
            self.active_editor_index = self.editors.len() - 1;
        }
    }

    pub fn close_editor(&mut self, index: usize) {
        if index < self.editors.len() {
            let removed = self.editors.remove(index);
            self.record_closed_tab(&removed);
            if self.editors.is_empty() {
                self.active_editor_index = 0;
            } else if self.active_editor_index >= self.editors.len() {
                self.active_editor_index = self.editors.len() - 1;
            } else if self.active_editor_index > index {
                self.active_editor_index -= 1;
            }
            self.update_outline();
        }
    }

    /// Closes the editor matching `editor_id` if it is still open. Returns `true` if closed.
    pub fn close_editor_by_id(&mut self, editor_id: u64) -> bool {
        if let Some(index) = self.editors.iter().position(|e| e.id == editor_id) {
            self.close_editor(index);
            true
        } else {
            false
        }
    }

    fn record_closed_tab(&mut self, editor: &Editor) {
        let has_content = editor.rope.len_chars() > 0;
        if editor.path.is_none() && !has_content {
            return;
        }
        let unsaved_content = if editor.path.is_none() || editor.is_modified() {
            Some(editor.rope.to_string())
        } else {
            None
        };
        self.closed_tabs.push(ClosedTabEntry {
            path: editor.path.clone(),
            unsaved_content,
            cursor: editor.cursor,
            scroll_row: editor.scroll_row,
            pinned: editor.pinned,
        });
        if self.closed_tabs.len() > MAX_CLOSED_TABS_HISTORY {
            let overflow = self.closed_tabs.len() - MAX_CLOSED_TABS_HISTORY;
            self.closed_tabs.drain(0..overflow);
        }
    }

    /// Reopen the most recently closed tab in this workspace (Cmd+Shift+T / Ctrl+Shift+T).
    pub fn reopen_closed_tab(&mut self) -> bool {
        while let Some(entry) = self.closed_tabs.pop() {
            // Avoid opening a duplicate tab when the closed file is already open in this workspace
            if entry.unsaved_content.is_none() {
                if let Some(ref path) = entry.path {
                    if let Some(existing_idx) = self.editors.iter().position(|e| e.path.as_ref() == Some(path)) {
                        self.active_editor_index = existing_idx;
                        self.update_outline();
                        return true;
                    }
                }
            }
            let editor = if let Some(ref path) = entry.path {
                if let Ok(mut ed) = Editor::from_file(path) {
                    if let Some(ref unsaved) = entry.unsaved_content {
                        let was_ro = ed.read_only;
                        ed.read_only = false;
                        ed.with_undo_group(|e| {
                            let len = e.rope.len_chars();
                            e.delete(0..len);
                            e.insert(0, unsaved);
                        });
                        ed.read_only = was_ro;
                        ed.modified_since_save = true;
                    }
                    Some(ed)
                } else if let Some(ref unsaved) = entry.unsaved_content {
                    let mut ed = Editor::new();
                    ed.path = Some(path.clone());
                    ed.insert(0, unsaved);
                    ed.modified_since_save = true;
                    Some(ed)
                } else {
                    None
                }
            } else if let Some(ref unsaved) = entry.unsaved_content {
                let mut ed = Editor::new();
                ed.insert(0, unsaved);
                ed.modified_since_save = !unsaved.is_empty();
                Some(ed)
            } else {
                None
            };

            if let Some(mut ed) = editor {
                ed.cursor = entry.cursor.min(ed.rope.len_chars());
                ed.scroll_row = entry.scroll_row.min(ed.line_count().saturating_sub(1));
                ed.pinned = entry.pinned;
                let insert_slot = if ed.pinned {
                    self.pinned_count()
                } else {
                    self.editors.len()
                };
                self.insert_editor_at(ed, insert_slot);
                self.update_outline();
                return true;
            }
        }
        false
    }

    pub fn close_active_editor(&mut self) {
        if !self.editors.is_empty() {
            self.close_editor(self.active_editor_index);
        }
    }

    /// Number of pinned tabs currently at the left of the tab strip.
    pub fn pinned_count(&self) -> usize {
        self.editors.iter().filter(|e| e.pinned).count()
    }

    /// Toggle pinned state of the tab at `index`, relocating it to the pinned/unpinned boundary
    /// so pinned tabs always remain grouped on the left. Returns the tab's new index.
    pub fn toggle_pin_tab(&mut self, index: usize) -> Option<usize> {
        if index >= self.editors.len() {
            return None;
        }
        let was_pinned = self.editors[index].pinned;
        let current_pinned = self.pinned_count();
        self.editors[index].pinned = !was_pinned;

        let target_index = if !was_pinned {
            // Pinning an unpinned tab -> move to end of pinned group
            current_pinned.min(self.editors.len().saturating_sub(1))
        } else {
            // Unpinning a pinned tab -> move to start of unpinned group
            current_pinned.saturating_sub(1)
        };

        if index != target_index {
            self.move_tab(index, target_index);
        }
        Some(target_index)
    }

    /// Indices of tabs other than `keep_index` that are not pinned.
    pub fn closable_other_indices(&self, keep_index: usize) -> Vec<usize> {
        self.editors
            .iter()
            .enumerate()
            .filter(|&(i, e)| i != keep_index && !e.pinned)
            .map(|(i, _)| i)
            .collect()
    }

    /// Indices of tabs strictly to the right of `index` that are not pinned.
    pub fn closable_right_indices(&self, index: usize) -> Vec<usize> {
        self.editors
            .iter()
            .enumerate()
            .filter(|&(i, e)| i > index && !e.pinned)
            .map(|(i, _)| i)
            .collect()
    }

    /// Close all unmodified tabs among `indices` (in descending order so indices remain valid).
    /// Returns `Some(first_modified_index)` (in the post-close indices) if any target tab has
    /// unsaved changes so the caller can focus it and prompt the user.
    pub fn close_clean_tabs(&mut self, indices: &[usize]) -> Option<usize> {
        let mut sorted: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| i < self.editors.len())
            .collect();
        sorted.sort_unstable();
        sorted.dedup();

        let mut modified_remaining: Vec<usize> = Vec::new();
        for &idx in sorted.iter().rev() {
            if self.editors[idx].is_modified() {
                modified_remaining.push(idx);
            } else {
                self.close_editor(idx);
                // Shift any previously recorded modified indices above idx down by 1
                for m in &mut modified_remaining {
                    if *m > idx {
                        *m -= 1;
                    }
                }
            }
        }
        modified_remaining.sort_unstable();
        modified_remaining.into_iter().next()
    }

    /// Compute display labels for all open tabs, automatically adding the shortest
    /// distinguishing parent path prefix whenever two or more tabs share the same filename.
    pub fn compute_tab_display_labels(editors: &[Editor]) -> Vec<TabDisplayLabel> {
        use std::collections::HashMap;

        let base_names: Vec<String> = editors
            .iter()
            .map(|e| {
                e.path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .unwrap_or("[No Name]")
                    .to_string()
            })
            .collect();

        let mut groups: HashMap<&str, Vec<usize>> = HashMap::new();
        for (idx, name) in base_names.iter().enumerate() {
            if editors[idx].path.is_some() {
                groups.entry(name.as_str()).or_default().push(idx);
            }
        }

        let mut disambiguators: Vec<Option<String>> = vec![None; editors.len()];
        for (_name, indices) in groups {
            if indices.len() <= 1 {
                continue;
            }
            // Extract ancestor directory names (closest parent first) for each duplicate tab
            let ancestors: Vec<Vec<String>> = indices
                .iter()
                .map(|&idx| {
                    let mut parts = Vec::new();
                    if let Some(mut cur) = editors[idx].path.as_deref().and_then(|p| p.parent()) {
                        while let Some(os_name) = cur.file_name() {
                            if let Some(s) = os_name.to_str() {
                                parts.push(s.to_string());
                            }
                            match cur.parent() {
                                Some(p) if p != cur => cur = p,
                                _ => break,
                            }
                        }
                    }
                    parts
                })
                .collect();

            let max_depth = ancestors.iter().map(|a| a.len()).max().unwrap_or(0);
            for (local_i, &tab_idx) in indices.iter().enumerate() {
                let mut chosen: Option<String> = None;
                for depth in 1..=max_depth.max(1) {
                    let candidate = {
                        let slice = &ancestors[local_i][..depth.min(ancestors[local_i].len())];
                        let rev: Vec<&str> = slice.iter().rev().map(|s| s.as_str()).collect();
                        rev.join("/")
                    };
                    if candidate.is_empty() {
                        continue;
                    }
                    let unique = indices.iter().enumerate().all(|(other_i, _)| {
                        if other_i == local_i {
                            return true;
                        }
                        let other_slice =
                            &ancestors[other_i][..depth.min(ancestors[other_i].len())];
                        let other_rev: Vec<&str> =
                            other_slice.iter().rev().map(|s| s.as_str()).collect();
                        other_rev.join("/") != candidate
                    });
                    chosen = Some(candidate);
                    if unique {
                        break;
                    }
                }
                disambiguators[tab_idx] = chosen;
            }
        }

        editors
            .iter()
            .enumerate()
            .map(|(idx, ed)| TabDisplayLabel {
                name: base_names[idx].clone(),
                disambiguator: disambiguators[idx].clone(),
                full_path: ed.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            })
            .collect()
    }

    /// Compute the dynamic OS window title reflecting active tab, modified state, and folder.
    pub fn compute_window_title(&self) -> String {
        let active_part = match self.active_editor() {
            Some(ed) => {
                let name = ed
                    .path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .unwrap_or("[No Name]");
                if ed.is_modified() {
                    format!("● {}", name)
                } else {
                    name.to_string()
                }
            }
            None => return "Zee".to_string(),
        };

        let folder_name = if self.has_custom_root {
            self.file_tree
                .root_path
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
        } else {
            None
        };

        match folder_name {
            Some(folder) => format!("{} — {} — Zee", active_part, folder),
            None => format!("{} — Zee", active_part),
        }
    }

    /// Capture this workspace's complete state into a serializable `WindowSession`.
    pub fn to_window_session(
        &self,
        window_state: Option<zee_core::window_state::WindowState>,
    ) -> zee_core::session::WindowSession {
        let mut files = Vec::with_capacity(self.editors.len());
        for editor in &self.editors {
            let unsaved_content = if editor.is_modified() || editor.path.is_none() {
                Some(editor.rope.to_string())
            } else {
                None
            };
            files.push(zee_core::session::SessionEditorState {
                path: editor.path.clone(),
                cursor: editor.cursor,
                scroll_row: editor.scroll_row,
                is_modified: editor.is_modified(),
                unsaved_content,
                pinned: editor.pinned,
            });
        }
        let sidebar_tab = match self.sidebar_tab {
            SidebarTab::Files => "files".to_string(),
            SidebarTab::Outline => "outline".to_string(),
            SidebarTab::History => "history".to_string(),
        };
        zee_core::session::WindowSession {
            files,
            active_index: self.active_editor_index,
            root_folder: if self.has_custom_root {
                Some(self.file_tree.root_path.clone())
            } else {
                None
            },
            expanded_folders: self.file_tree.expanded_paths(),
            sidebar_visible: self.sidebar_visible,
            sidebar_tab,
            window_state,
        }
    }

    /// Populate this workspace from a `WindowSession` snapshot.
    pub fn restore_from_window_session(&mut self, session: &zee_core::session::WindowSession) {
        self.sidebar_visible = session.sidebar_visible;
        self.sidebar_tab = match session.sidebar_tab.as_str() {
            "outline" => SidebarTab::Outline,
            "history" | "git" => SidebarTab::History,
            _ => SidebarTab::Files,
        };
        if !session.expanded_folders.is_empty() {
            self.file_tree.restore_expanded_paths(&session.expanded_folders);
        }

        let mut opened_any = false;
        for file_state in &session.files {
            let editor = if let Some(path) = &file_state.path {
                if let Ok(mut ed) = Editor::from_file(path) {
                    if let Some(unsaved) = &file_state.unsaved_content {
                        let was_ro = ed.read_only;
                        ed.read_only = false;
                        ed.with_undo_group(|e| {
                            let len = e.rope.len_chars();
                            e.delete(0..len);
                            if !unsaved.is_empty() {
                                e.insert(0, unsaved);
                            }
                        });
                        ed.read_only = was_ro;
                        ed.modified_since_save = file_state.is_modified;
                        if !file_state.is_modified {
                            ed.saved_undo_len = ed.undo_stack.len();
                        }
                    }
                    Some(ed)
                } else if let Some(unsaved) = &file_state.unsaved_content {
                    let mut ed = Editor::new();
                    ed.path = Some(path.clone());
                    if !unsaved.is_empty() {
                        ed.insert(0, unsaved);
                    }
                    ed.modified_since_save = file_state.is_modified;
                    if !file_state.is_modified {
                        ed.saved_undo_len = ed.undo_stack.len();
                    }
                    Some(ed)
                } else {
                    None
                }
            } else if let Some(unsaved) = &file_state.unsaved_content {
                let mut ed = Editor::new();
                if !unsaved.is_empty() {
                    ed.insert(0, unsaved);
                }
                ed.modified_since_save = file_state.is_modified;
                if !file_state.is_modified {
                    ed.saved_undo_len = ed.undo_stack.len();
                }
                Some(ed)
            } else {
                None
            };

            if let Some(mut ed) = editor {
                ed.cursor = file_state.cursor.min(ed.rope.len_chars());
                ed.scroll_row = file_state.scroll_row.min(ed.line_count().saturating_sub(1));
                ed.pinned = file_state.pinned;
                self.add_editor(ed);
                opened_any = true;
            }
        }

        if session.active_index < self.editors.len() {
            self.active_editor_index = session.active_index;
        }
        if opened_any {
            self.update_outline();
        }
    }

    /// Resolve a visual insertion slot (`0..=tab_count`) into a final tab index
    /// when reordering a tab within the same window. Returns `None` if dropping
    /// at `insert_slot` would keep the tab in its current position.
    pub fn resolve_same_window_drop_index(
        from_index: usize,
        insert_slot: usize,
        tab_count: usize,
    ) -> Option<usize> {
        if from_index >= tab_count || tab_count <= 1 {
            return None;
        }
        let slot = insert_slot.min(tab_count);
        if slot == from_index || slot == from_index + 1 {
            return None;
        }
        Some(if slot > from_index { slot - 1 } else { slot })
    }

    /// Reorder a tab from `from_index` to final index `target_index` within this workspace,
    /// preserving which tab is active and updating the outline.
    pub fn move_tab(&mut self, from_index: usize, target_index: usize) -> bool {
        let len = self.editors.len();
        if from_index >= len || target_index >= len || from_index == target_index {
            return false;
        }
        let editor = self.editors.remove(from_index);
        self.editors.insert(target_index, editor);

        if self.active_editor_index == from_index {
            self.active_editor_index = target_index;
        } else if from_index < self.active_editor_index && self.active_editor_index <= target_index {
            self.active_editor_index -= 1;
        } else if target_index <= self.active_editor_index && self.active_editor_index < from_index {
            self.active_editor_index += 1;
        }

        self.update_outline();
        true
    }

    /// Reorder a tab using a visual insertion slot (`0..=editors.len()`),
    /// keeping pinned tabs grouped on the left and unpinned tabs on the right.
    pub fn move_tab_to_slot(&mut self, from_index: usize, insert_slot: usize) -> bool {
        if from_index >= self.editors.len() {
            return false;
        }
        let pinned = self.pinned_count();
        let clamped_slot = if self.editors[from_index].pinned {
            insert_slot.min(pinned)
        } else {
            insert_slot.max(pinned).min(self.editors.len())
        };
        if let Some(target_index) =
            Self::resolve_same_window_drop_index(from_index, clamped_slot, self.editors.len())
        {
            self.move_tab(from_index, target_index)
        } else {
            false
        }
    }

    /// Remove and return the editor at `index`, updating `active_editor_index` and outline.
    pub fn take_editor(&mut self, index: usize) -> Option<Editor> {
        if index >= self.editors.len() {
            return None;
        }
        let editor = self.editors.remove(index);
        if self.editors.is_empty() {
            self.active_editor_index = 0;
        } else if self.active_editor_index >= self.editors.len() {
            self.active_editor_index = self.editors.len() - 1;
        } else if self.active_editor_index > index {
            self.active_editor_index -= 1;
        }
        self.update_outline();
        Some(editor)
    }

    /// Insert an existing editor at `insert_slot` (respecting pinned/unpinned grouping)
    /// without losing unsaved state, undo history, cursor, or scroll position,
    /// and make it the active tab.
    pub fn insert_editor_at(&mut self, mut editor: Editor, insert_slot: usize) -> usize {
        editor.vi_mode = if self.config.vi_mode {
            zee_core::ViMode::Normal
        } else {
            zee_core::ViMode::Insert
        };
        let pinned = self.pinned_count();
        let pos = if editor.pinned {
            insert_slot.min(pinned)
        } else {
            insert_slot.max(pinned).min(self.editors.len())
        };
        self.editors.insert(pos, editor);
        self.active_editor_index = pos;
        self.update_outline();
        pos
    }

    /// Transfer a tab from `source` to `dest` at `insert_slot`.
    /// Returns `Some((inserted_index, source_became_empty))`.
    pub fn transfer_editor_to(
        source: &mut Workspace,
        from_index: usize,
        dest: &mut Workspace,
        insert_slot: usize,
    ) -> Option<(usize, bool)> {
        let editor = source.take_editor(from_index)?;
        let source_empty = source.editors.is_empty();
        let inserted_at = dest.insert_editor_at(editor, insert_slot);
        Some((inserted_at, source_empty))
    }

    pub fn next_tab(&mut self) {
        if !self.editors.is_empty() {
            self.active_editor_index = (self.active_editor_index + 1) % self.editors.len();
            self.update_outline();
        }
    }

    pub fn prev_tab(&mut self) {
        if !self.editors.is_empty() {
            self.active_editor_index = (self.active_editor_index + self.editors.len() - 1) % self.editors.len();
            self.update_outline();
        }
    }

    pub fn has_modified_buffers(&self) -> bool {
        self.editors.iter().any(|e| e.is_modified())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_tab_always_adds_new_tab_even_from_clean_empty_buffer() {
        let mut workspace = Workspace::new(Config::default());
        assert_eq!(workspace.editors.len(), 1);
        assert_eq!(workspace.active_editor_index, 0);

        // Explicitly invoking new_tab (Cmd+T / Ctrl+T) on a clean initial buffer MUST add a second tab
        workspace.new_tab();
        assert_eq!(workspace.editors.len(), 2);
        assert_eq!(workspace.active_editor_index, 1);

        // Calling new_tab again on the newly created empty tab MUST add a third tab
        workspace.new_tab();
        assert_eq!(workspace.editors.len(), 3);
        assert_eq!(workspace.active_editor_index, 2);

        // Opening an actual file via add_editor on a single clean initial buffer still replaces it
        let mut file_ws = Workspace::new(Config::default());
        let mut opened = Editor::new();
        opened.path = Some(PathBuf::from("example.rs"));
        file_ws.add_editor(opened);
        assert_eq!(file_ws.editors.len(), 1);
        assert_eq!(file_ws.active_editor_index, 0);
        assert_eq!(
            file_ws.editors[0].path.as_deref(),
            Some(std::path::Path::new("example.rs"))
        );
    }

    #[test]
    fn test_add_editor_untitled_replaces_clean_initial_buffer() {
        let mut workspace = Workspace::new(Config::default());
        assert_eq!(workspace.editors.len(), 1);

        workspace.add_editor(Editor::new());
        assert_eq!(workspace.editors.len(), 1);
        assert_eq!(workspace.active_editor_index, 0);
    }

    #[test]
    fn test_close_editor_until_empty() {
        let mut workspace = Workspace::new(Config::default());
        assert_eq!(workspace.editors.len(), 1);
        workspace.close_editor(0);
        assert_eq!(workspace.editors.len(), 0);
        assert!(workspace.active_editor().is_none());
    }

    #[test]
    fn test_add_editor_replaces_clean_initial_buffer() {
        let mut workspace = Workspace::new(Config::default());
        assert_eq!(workspace.editors.len(), 1);
        assert!(workspace.editors[0].path.is_none());

        let mut new_editor = Editor::new();
        new_editor.path = Some(std::path::PathBuf::from("/tmp/test.rs"));
        workspace.add_editor(new_editor);
        assert_eq!(workspace.editors.len(), 1);
        assert_eq!(workspace.active_editor().unwrap().path.as_ref().unwrap().to_str().unwrap(), "/tmp/test.rs");
    }

    #[test]
    fn test_add_editor_keeps_modified_buffer() {
        let mut workspace = Workspace::new(Config::default());
        workspace.active_editor_mut().unwrap().insert(0, "modified text");
        assert!(workspace.has_modified_buffers());

        let mut new_editor = Editor::new();
        new_editor.path = Some(std::path::PathBuf::from("/tmp/second.rs"));
        workspace.add_editor(new_editor);
        assert_eq!(workspace.editors.len(), 2);
        assert_eq!(workspace.active_editor_index, 1);
    }

    #[test]
    fn test_close_active_editor_until_empty() {
        let mut workspace = Workspace::new(Config::default());
        workspace.active_editor_mut().unwrap().insert(0, "tab 1");
        workspace.new_tab();
        assert_eq!(workspace.editors.len(), 2);

        workspace.close_active_editor();
        assert_eq!(workspace.editors.len(), 1);

        workspace.close_active_editor();
        assert_eq!(workspace.editors.len(), 0);
        assert!(workspace.active_editor().is_none());

        // Calling close_active_editor on empty workspace should be a safe no-op
        workspace.close_active_editor();
        assert_eq!(workspace.editors.len(), 0);
    }

    #[test]
    fn test_workspace_vi_mode_defaults_off() {
        let config = Config::default();
        assert!(!config.vi_mode);
        let mut workspace = Workspace::new(config);
        assert_eq!(workspace.editors[0].vi_mode, zee_core::ViMode::Insert);

        workspace.active_editor_mut().unwrap().insert(0, "tab 1");
        workspace.new_tab();
        assert_eq!(workspace.editors[1].vi_mode, zee_core::ViMode::Insert);

        workspace.active_editor_mut().unwrap().insert(0, "tab 2");
        workspace.add_editor(Editor::new());
        assert_eq!(workspace.editors[2].vi_mode, zee_core::ViMode::Insert);
        assert_eq!(workspace.vi_cmd, None);
        assert_eq!(workspace.vi_message, None);
    }

    #[test]
    fn test_workspace_vi_substitute_command_with_uppercase() {
        let mut config = Config::default();
        config.vi_mode = true;
        let mut workspace = Workspace::new(config);
        let editor = workspace.active_editor_mut().unwrap();
        editor.vi_mode = zee_core::ViMode::Normal;
        editor.insert(0, "English and English text\n");

        let ex_cmd = zee_core::parse_ex_command(":%s/English/english/g");
        if let zee_core::ExCommand::Substitute { range: _, pattern, replacement, global, ignore_case } = ex_cmd {
            let res = editor.substitute_range(1, editor.line_count(), &pattern, &replacement, global, ignore_case);
            assert_eq!(res, Ok(2));
            assert_eq!(editor.rope.to_string(), "english and english text\n");
        } else {
            panic!("Expected ExCommand::Substitute");
        }
    }

    #[test]
    fn test_workspace_vi_substitute_japanese_text() {
        let mut config = Config::default();
        config.vi_mode = true;
        let mut workspace = Workspace::new(config);
        let editor = workspace.active_editor_mut().unwrap();
        editor.vi_mode = zee_core::ViMode::Normal;
        editor.insert(0, "日本語と英語と日本語の文章\n第二行の日本語\n");

        // Execute :%s/日本語/Japanese/g
        let ex_cmd = zee_core::parse_ex_command(":%s/日本語/Japanese/g");
        if let zee_core::ExCommand::Substitute { range: _, pattern, replacement, global, ignore_case } = ex_cmd {
            let res = editor.substitute_range(1, editor.line_count(), &pattern, &replacement, global, ignore_case);
            assert_eq!(res, Ok(3));
            assert_eq!(editor.rope.to_string(), "Japaneseと英語とJapaneseの文章\n第二行のJapanese\n");
        } else {
            panic!("Expected ExCommand::Substitute");
        }

        // Full-width IME Japanese syntax tokens
        let ime_cmd = zee_core::parse_ex_command("：％ｓ／Japanese／和文／ｇ");
        if let zee_core::ExCommand::Substitute { range: _, pattern, replacement, global, ignore_case } = ime_cmd {
            let res = editor.substitute_range(1, editor.line_count(), &pattern, &replacement, global, ignore_case);
            assert_eq!(res, Ok(3));
            assert_eq!(editor.rope.to_string(), "和文と英語と和文の文章\n第二行の和文\n");
        } else {
            panic!("Expected ExCommand::Substitute");
        }
    }

    #[test]
    fn test_workspace_vi_cmd_and_preedit_lifecycle() {
        let mut config = Config::default();
        config.vi_mode = true;
        let mut workspace = Workspace::new(config);
        assert_eq!(workspace.vi_cmd, None);
        assert_eq!(workspace.vi_cmd_preedit, None);

        // Enter vi cmd mode
        workspace.vi_cmd = Some(":".to_string());
        assert_eq!(workspace.vi_cmd.as_deref(), Some(":"));

        // Type %s/
        workspace.vi_cmd.as_mut().unwrap().push_str("%s/");
        assert_eq!(workspace.vi_cmd.as_deref(), Some(":%s/"));

        // Preedit arrives (e.g. typing "にほんご")
        workspace.vi_cmd_preedit = Some("にほんご".to_string());
        assert_eq!(workspace.vi_cmd_preedit.as_deref(), Some("にほんご"));

        // IME commit (preedit becomes committed "日本語")
        workspace.vi_cmd.as_mut().unwrap().push_str("日本語");
        workspace.vi_cmd_preedit = None;
        assert_eq!(workspace.vi_cmd.as_deref(), Some(":%s/日本語"));
        assert_eq!(workspace.vi_cmd_preedit, None);

        // Cancel command via Escape
        workspace.vi_cmd = None;
        workspace.vi_cmd_preedit = None;
        assert_eq!(workspace.vi_cmd, None);
        assert_eq!(workspace.vi_cmd_preedit, None);
    }


    #[test]
    fn test_open_folder_reveals_sidebar_files_tab() {
        let temp_dir = std::env::temp_dir().join("zee_test_open_folder");
        let _ = std::fs::create_dir_all(&temp_dir);

        let config = Config {
            sidebar: false,
            ..Default::default()
        };

        // Opening with root_path specified
        let workspace = Workspace::new_with_root(config.clone(), Some(temp_dir.clone()));
        assert!(workspace.sidebar_visible);
        assert_eq!(workspace.sidebar_tab, SidebarTab::Files);
        assert_eq!(workspace.file_tree.root_path, temp_dir);

        // Opening without root path (uses user root and respects config.sidebar)
        let mut default_workspace = Workspace::new(config);
        assert!(!default_workspace.sidebar_visible);

        // Calling set_root_path reveals sidebar and switches tab
        default_workspace.set_root_path(temp_dir.clone());
        assert!(default_workspace.sidebar_visible);
        assert_eq!(default_workspace.sidebar_tab, SidebarTab::Files);
        assert_eq!(default_workspace.file_tree.root_path, temp_dir);

        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn test_workspace_session_restoration() {
        let temp_dir = std::env::temp_dir().join("zee_test_session_restore");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(temp_dir.join("subdir")).unwrap();
        let file1 = temp_dir.join("file1.rs");
        let file2 = temp_dir.join("file2.md");
        std::fs::write(&file1, "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
        std::fs::write(&file2, "# Title\n\nContent here\n").unwrap();

        let session = zee_core::session::UpdateSession {
            files: vec![
                zee_core::session::SessionEditorState {
                    path: Some(file1.clone()),
                    cursor: 12,
                    scroll_row: 1,
                    is_modified: false,
                    unsaved_content: None,
                    pinned: false,
                },
                zee_core::session::SessionEditorState {
                    path: Some(file2.clone()),
                    cursor: 4,
                    scroll_row: 0,
                    is_modified: true,
                    unsaved_content: Some("# Title\n\nModified draft\n".to_string()),
                    pinned: false,
                },
                zee_core::session::SessionEditorState {
                    path: None,
                    cursor: 3,
                    scroll_row: 0,
                    is_modified: true,
                    unsaved_content: Some("untitled scratch".to_string()),
                    pinned: false,
                },
            ],
            active_index: 1,
            root_folder: Some(temp_dir.clone()),
            expanded_folders: vec![temp_dir.join("subdir")],
            sidebar_visible: true,
            sidebar_tab: "outline".to_string(),
            window_state: None,
            extra_windows: vec![],
        };

        // Simulate restore logic
        let mut w = Workspace::new_with_root(Config::default(), session.root_folder.clone());
        w.sidebar_visible = session.sidebar_visible;
        w.sidebar_tab = match session.sidebar_tab.as_str() {
            "outline" => SidebarTab::Outline,
            "history" | "git" => SidebarTab::History,
            _ => SidebarTab::Files,
        };
        if !session.expanded_folders.is_empty() {
            w.file_tree.restore_expanded_paths(&session.expanded_folders);
        }

        for file_state in session.files {
            let editor = if let Some(path) = &file_state.path {
                if let Ok(mut ed) = zee_core::buffer::Editor::from_file(path) {
                    if let Some(unsaved) = &file_state.unsaved_content {
                        ed.delete(0..ed.rope.len_chars());
                        ed.insert(0, unsaved);
                        ed.modified_since_save = file_state.is_modified;
                    }
                    Some(ed)
                } else {
                    None
                }
            } else if let Some(unsaved) = &file_state.unsaved_content {
                let mut ed = Editor::new();
                ed.insert(0, unsaved);
                ed.modified_since_save = file_state.is_modified;
                Some(ed)
            } else {
                None
            };

            if let Some(mut ed) = editor {
                ed.cursor = file_state.cursor.min(ed.rope.len_chars());
                ed.scroll_row = file_state.scroll_row;
                w.add_editor(ed);
            }
        }

        if session.active_index < w.editors.len() {
            w.active_editor_index = session.active_index;
        }

        w.update_outline();

        // Verify restoration
        assert_eq!(w.editors.len(), 3);
        assert_eq!(w.active_editor_index, 1);
        assert!(w.sidebar_visible);
        assert_eq!(w.sidebar_tab, SidebarTab::Outline);
        assert_eq!(w.file_tree.root_path, temp_dir);
        assert!(w.file_tree.expanded_paths().contains(&temp_dir.join("subdir")));

        // Tab 0
        assert_eq!(w.editors[0].path, Some(file1));
        assert_eq!(w.editors[0].cursor, 12);
        assert_eq!(w.editors[0].scroll_row, 1);
        assert!(!w.editors[0].is_modified());

        // Tab 1 (active, modified, outline updated)
        assert_eq!(w.editors[1].path, Some(file2));
        assert_eq!(w.editors[1].cursor, 4);
        assert!(w.editors[1].is_modified());
        assert_eq!(w.editors[1].rope.to_string(), "# Title\n\nModified draft\n");
        assert!(!w.outline_nodes.is_empty());
        assert_eq!(w.outline_nodes[0].title, "Title");

        // Tab 2 (untitled scratch)
        assert_eq!(w.editors[2].path, None);
        assert_eq!(w.editors[2].cursor, 3);
        assert!(w.editors[2].is_modified());
        assert_eq!(w.editors[2].rope.to_string(), "untitled scratch");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_workspace_visual_block_selection_and_copy() {
        let mut workspace = Workspace::new(Config::default());
        let mut editor = Editor::new();
        editor.insert(0, "ABCDEF\n123456\nGHIJKL\n");
        workspace.add_editor(editor);

        let editor = workspace.active_editor_mut().unwrap();
        // Simulate Alt+Drag: anchor at (0, 1) 'B', cursor at (2, 3) 'J'
        editor.vi_mode = zee_core::ViMode::VisualBlock;
        let anchor = editor.line_col_to_char(0, 1);
        let cursor = editor.line_col_to_char(2, 3);
        editor.selection_anchor = Some(anchor);
        editor.cursor = cursor;
        editor.selection = Some(anchor..cursor);

        let block_text = editor.get_visual_block_text();
        assert_eq!(block_text, "BCD\n234\nHIJ");

        editor.delete_visual_block();
        assert_eq!(editor.rope.to_string(), "AEF\n156\nAKL\n".replace("AKL", "GKL"));
    }

    #[test]
    fn test_workspace_new_from_template() {
        let mut workspace = Workspace::new(Config::default());
        // Clean initial untitled buffer
        assert_eq!(workspace.editors.len(), 1);

        workspace.new_from_template("rust_bin");
        // Replaces clean initial buffer with rust template
        assert_eq!(workspace.editors.len(), 1);
        let editor = workspace.active_editor().unwrap();
        let content = editor.rope.to_string();
        assert!(content.contains("fn main()"));
        assert!(content.contains("println!(\"Hello, world!\");"));
        assert!(!content.contains("{cursor}"));
        assert_eq!(editor.syntax_highlighter.as_ref().map(|h| h.def.meta.name.as_str()), Some("Rust"));
    }

    #[test]
    fn test_workspace_standard_editing_and_selection() {
        let mut workspace = Workspace::new(Config::default());
        let editor = workspace.active_editor_mut().unwrap();
        assert_eq!(editor.vi_mode, zee_core::ViMode::Insert);

        // Insert and verify content
        editor.insert(0, "First Line\nSecond Line\nThird Line");
        assert_eq!(editor.line_count(), 3);
        assert!(editor.is_modified());

        // Test line/column calculations
        let (l, c) = editor.char_to_line_col(editor.cursor);
        assert_eq!(l, 2);
        assert_eq!(c, 10);

        // Undo & Redo
        editor.undo();
        assert_eq!(editor.rope.to_string(), "");
        editor.redo();
        assert_eq!(editor.rope.to_string(), "First Line\nSecond Line\nThird Line");

        // Selection deletion
        editor.selection = Some(0..5);
        let sel_range = editor.selection.take().unwrap();
        editor.delete(sel_range);
        assert_eq!(editor.rope.to_string(), " Line\nSecond Line\nThird Line");
    }

    #[test]
    fn test_workspace_tab_cycling_and_close() {
        let mut workspace = Workspace::new(Config::default());
        assert_eq!(workspace.editors.len(), 1);
        assert_eq!(workspace.active_editor_index, 0);

        // Add 2 tabs
        workspace.active_editor_mut().unwrap().insert(0, "tab 1");
        workspace.new_tab();
        workspace.active_editor_mut().unwrap().insert(0, "tab 2");
        workspace.new_tab();
        assert_eq!(workspace.editors.len(), 3);
        assert_eq!(workspace.active_editor_index, 2);

        // Next tab wraps around
        workspace.next_tab();
        assert_eq!(workspace.active_editor_index, 0);
        workspace.next_tab();
        assert_eq!(workspace.active_editor_index, 1);

        // Prev tab moves backward
        workspace.prev_tab();
        assert_eq!(workspace.active_editor_index, 0);
        workspace.prev_tab();
        assert_eq!(workspace.active_editor_index, 2);

        // Close middle tab
        workspace.active_editor_index = 1;
        workspace.close_active_editor();
        assert_eq!(workspace.editors.len(), 2);
        assert_eq!(workspace.active_editor_index, 1);
    }

    #[test]
    fn test_workspace_find_and_replace() {
        let mut workspace = Workspace::new(Config::default());
        let editor = workspace.active_editor_mut().unwrap();
        editor.insert(0, "Apple Banana Apple Orange Apple");

        // Search for "Apple"
        let query = zee_core::search::SearchQuery {
            pattern: "Apple".to_string(),
            flags: zee_core::search::SearchFlags {
                match_case: true,
                whole_word: false,
                use_regex: false,
            },
        };
        let matches = editor.search(&query);
        assert_eq!(matches.len(), 3);
        assert_eq!(matches[0].char_range, 0..5);
        assert_eq!(matches[1].char_range, 13..18);
        assert_eq!(matches[2].char_range, 26..31);

        // Replace all in reverse order
        for m in matches.into_iter().rev() {
            editor.delete(m.char_range);
            editor.insert(editor.cursor, "Mango");
        }
        assert_eq!(editor.rope.to_string(), "Mango Banana Mango Orange Mango");
    }

    #[test]
    fn test_native_menus_and_language_localization() {
        #[cfg(target_os = "macos")]
        {
            use zee_core::i18n::I18n;
            let mut config = Config::default();
            config.language = "ja".to_string();
            let i18n_ja = I18n::load("ja");
            let menus_ja = crate::app::build_native_menus(&i18n_ja, &config, None, None);

            let offset_ja = if menus_ja.iter().any(|m| m.name.as_ref().starts_with("Git")) { 1 } else { 0 };
            assert_eq!(menus_ja[0].name.as_ref(), "zee");
            assert_eq!(menus_ja[1].name.as_ref(), "ファイル");
            assert_eq!(menus_ja[2].name.as_ref(), "編集");
            assert_eq!(menus_ja[3].name.as_ref(), "表示");
            if offset_ja == 1 {
                assert!(menus_ja[4].name.as_ref().starts_with("Git"));
            }
            assert_eq!(menus_ja[4 + offset_ja].name.as_ref(), "タブ");

            // English
            config.language = "en".to_string();
            let i18n_en = I18n::load("en");
            let menus_en = crate::app::build_native_menus(&i18n_en, &config, None, None);
            let offset_en = if menus_en.iter().any(|m| m.name.as_ref().starts_with("Git")) { 1 } else { 0 };
            assert_eq!(menus_en[0].name.as_ref(), "zee");
            assert_eq!(menus_en[1].name.as_ref(), "File");
            assert_eq!(menus_en[2].name.as_ref(), "Edit");
            assert_eq!(menus_en[3].name.as_ref(), "View");
            if offset_en == 1 {
                assert!(menus_en[4].name.as_ref().starts_with("Git"));
            }
            assert_eq!(menus_en[4 + offset_en].name.as_ref(), "Tabs");
        }
    }

    #[test]
    fn test_plugins_reload_and_menu_updates() {
        let mut workspace = Workspace::new(Config::default());
        assert_eq!(workspace.plugins_version, 0);

        // Native menus initially
        #[cfg(target_os = "macos")]
        {
            use zee_core::i18n::I18n;
            let i18n = I18n::load("ja");
            let menus = crate::app::build_native_menus(&i18n, &workspace.config, Some(&workspace.plugin_manager), None);
            let plugin_menu = menus.iter().find(|m| m.name.as_ref() == "プラグイン").expect("Plugin menu must exist");
            assert!(!plugin_menu.items.is_empty());

            // If no plugins loaded, the first item must be "インストール済みのプラグインはありません" action
            if workspace.plugin_manager.all_manifests().is_empty() {
                match &plugin_menu.items[0] {
                    gpui::MenuItem::Action { name, .. } => {
                        assert!(name.contains("プラグイン") || name.contains("plugin"));
                    }
                    _ => panic!("Expected Action item for no plugins message"),
                }
            }
        }

        workspace.reload_plugins();
        assert_eq!(workspace.plugins_version, 1);

        workspace.reload_plugins();
        assert_eq!(workspace.plugins_version, 2);
    }

    #[test]
    fn test_dialog_dimensions_and_wide_types() {
        use crate::widgets::dialog::{Dialog, DialogType, UnsavedChangesIntent};

        // Wide dialogs must be at least 600px wide and 660px tall to fit Japanese labels and scroll containers
        let wide_dialogs = vec![
            DialogType::Settings,
            DialogType::PluginManager,
            DialogType::GoogleDrive,
        ];

        for dt in wide_dialogs {
            let (w, h) = Dialog::dialog_dimensions_for_type(&dt);
            assert!(w >= 600.0, "Wide dialog width must be >= 600.0, got {}", w);
            assert!(h >= 660.0, "Wide dialog max height must be >= 660.0, got {}", h);
        }

        // PluginManager must have widened dimensions (720x680) to fit single-line Japanese descriptions and search bar
        let (pm_w, pm_h) = Dialog::dialog_dimensions_for_type(&DialogType::PluginManager);
        assert_eq!((pm_w, pm_h), (720.0, 680.0));

        // Standard dialogs (e.g. UnsavedChanges, About)
        let standard_dialog_type = DialogType::UnsavedChanges {
            filename: "test.txt".to_string(),
            intent: UnsavedChangesIntent::CloseTab,
        };
        let (w, h) = Dialog::dialog_dimensions_for_type(&standard_dialog_type);
        assert_eq!((w, h), (460.0, 580.0));
    }

    #[test]
    fn test_plugin_manager_keyword_search_filtering() {
        use zee_core::plugin::{PluginManifest, PluginType, PluginCapabilities};

        let manifests = vec![
            PluginManifest {
                id: "case-converter".to_string(),
                name: "Case Converter".to_string(),
                version: "1.0.0".to_string(),
                description: Some("大文字と小文字の相互変換を行います".to_string()),
                plugin_type: PluginType::Lua,
                entry: Some("main.lua".to_string()),
                author: None,
                homepage: None,
                languages: Vec::new(),
                capabilities: PluginCapabilities::default(),
                ..Default::default()
            },
            PluginManifest {
                id: "markdown-toc".to_string(),
                name: "Markdown TOC".to_string(),
                version: "0.2.0".to_string(),
                description: Some("見出しから目次を自動生成".to_string()),
                plugin_type: PluginType::Lua,
                entry: Some("init.lua".to_string()),
                author: None,
                homepage: None,
                languages: Vec::new(),
                capabilities: PluginCapabilities::default(),
                ..Default::default()
            },
        ];

        let filter_by = |query: &str| -> Vec<String> {
            manifests.iter().filter(|m| {
                if query.trim().is_empty() {
                    return true;
                }
                let q = query.trim().to_lowercase();
                m.name.to_lowercase().contains(&q)
                    || m.description.as_deref().unwrap_or("").to_lowercase().contains(&q)
                    || m.id.to_lowercase().contains(&q)
            }).map(|m| m.id.clone()).collect()
        };

        // 1. Empty query matches all
        assert_eq!(filter_by("").len(), 2);
        assert_eq!(filter_by("   ").len(), 2);

        // 2. Filter by name (case-insensitive)
        assert_eq!(filter_by("case"), vec!["case-converter"]);
        assert_eq!(filter_by("CASE"), vec!["case-converter"]);
        assert_eq!(filter_by("toc"), vec!["markdown-toc"]);

        // 3. Filter by Japanese description
        assert_eq!(filter_by("目次"), vec!["markdown-toc"]);
        assert_eq!(filter_by("大文字"), vec!["case-converter"]);

        // 4. Filter by ID
        assert_eq!(filter_by("markdown-toc"), vec!["markdown-toc"]);

        // 5. No match returns empty
        assert_eq!(filter_by("nonexistent"), Vec::<String>::new());
    }


    #[test]
    fn test_apply_plugin_transform_selection_and_builtins() {
        let mut workspace = Workspace::new(Config::default());
        let editor = workspace.active_editor_mut().unwrap();
        editor.insert(0, "hello world");
        
        // Test backwards selection normalization (11..6)
        editor.selection = Some(6..11);
        workspace.apply_plugin_transform("to_uppercase");
        assert_eq!(workspace.active_editor().unwrap().rope.to_string(), "hello WORLD");

        // Test forward selection
        let editor = workspace.active_editor_mut().unwrap();
        editor.selection = Some(0..5);
        workspace.apply_plugin_transform("to_uppercase");
        assert_eq!(workspace.active_editor().unwrap().rope.to_string(), "HELLO WORLD");

        // Test whole buffer transform when no selection
        let editor = workspace.active_editor_mut().unwrap();
        editor.selection = None;
        workspace.apply_plugin_transform("to_lowercase");
        assert_eq!(workspace.active_editor().unwrap().rope.to_string(), "hello world");

        // Loop 4: 1-step Undo reverts plugin transform cleanly
        workspace.active_editor_mut().unwrap().undo();
        assert_eq!(workspace.active_editor().unwrap().rope.to_string(), "HELLO WORLD");

        // No-op transform (already uppercase) must not push an extra undo step
        let undo_before = workspace.active_editor().unwrap().undo_stack.len();
        workspace.apply_plugin_transform("to_uppercase");
        assert_eq!(workspace.active_editor().unwrap().undo_stack.len(), undo_before);

        // Read-only buffer must not be modified or have selection/cursor corrupted
        let editor = workspace.active_editor_mut().unwrap();
        editor.read_only = true;
        editor.selection = Some(0..5);
        editor.cursor = 5;
        workspace.apply_plugin_transform("to_lowercase");
        let editor = workspace.active_editor().unwrap();
        assert_eq!(editor.rope.to_string(), "HELLO WORLD");
        assert_eq!(editor.selection, Some(0..5));
        assert_eq!(editor.cursor, 5);
    }

    #[test]
    fn test_scrollbar_proportions_and_drag_calculations() {
        let mut workspace = Workspace::new(Config::default());
        let editor = workspace.active_editor_mut().unwrap();

        // Populate 100 lines
        let content = (0..100).map(|i| format!("Line {i}")).collect::<Vec<_>>().join("\n");
        editor.insert(0, &content);
        assert_eq!(editor.line_count(), 100);

        let track_height = 800.0f32;
        let line_height = 20.0f32;
        let visible_lines = (track_height / line_height).floor(); // 40.0 lines
        let max_scroll_row = 100 - 40; // 60 rows

        let ratio = (visible_lines / 100.0).clamp(0.04, 0.95); // 0.4
        let thumb_height = (track_height * ratio).max(24.0).min(track_height); // 320.0
        let scrollable_track = track_height - thumb_height; // 480.0

        // At scroll_row = 0
        editor.scroll_row = 0;
        let scroll_ratio = (editor.scroll_row as f32 / max_scroll_row as f32).clamp(0.0, 1.0);
        let thumb_top = scrollable_track * scroll_ratio;
        assert_eq!(thumb_top, 0.0);

        // At scroll_row = 30 (middle)
        editor.scroll_row = 30;
        let scroll_ratio = (editor.scroll_row as f32 / max_scroll_row as f32).clamp(0.0, 1.0);
        let thumb_top = scrollable_track * scroll_ratio;
        assert_eq!(thumb_top, 240.0);

        // At scroll_row = max_scroll_row (60)
        editor.scroll_row = 60;
        let scroll_ratio = (editor.scroll_row as f32 / max_scroll_row as f32).clamp(0.0, 1.0);
        let thumb_top = scrollable_track * scroll_ratio;
        assert_eq!(thumb_top, 480.0);
        assert_eq!(thumb_top + thumb_height, 800.0); // Exactly at track bottom

        // Drag thumb down by 120.0 px
        let drag_target_top = 240.0 + 120.0; // 360.0
        let new_ratio = (drag_target_top / scrollable_track).clamp(0.0, 1.0); // 360 / 480 = 0.75
        let target_scroll_row = (new_ratio * max_scroll_row as f32).round() as usize; // 45
        assert_eq!(target_scroll_row, 45);
        editor.scroll_row = target_scroll_row;
        assert_eq!(editor.scroll_row, 45);
        assert!(editor.selection.is_none());
    }

    #[test]
    fn test_settings_dropdown_state_isolation_and_transitions() {
        use crate::widgets::dialog::SettingsDropdown;

        let mut current_dropdown: Option<SettingsDropdown> = None;

        // 1. Initial state is closed
        assert_eq!(current_dropdown, None);

        // 2. Open Theme dropdown
        current_dropdown = if current_dropdown == Some(SettingsDropdown::Theme) {
            None
        } else {
            Some(SettingsDropdown::Theme)
        };
        assert_eq!(current_dropdown, Some(SettingsDropdown::Theme));

        // 3. Toggling Theme dropdown closes it
        current_dropdown = if current_dropdown == Some(SettingsDropdown::Theme) {
            None
        } else {
            Some(SettingsDropdown::Theme)
        };
        assert_eq!(current_dropdown, None);

        // 4. Open Theme, then switch directly to Language dropdown
        current_dropdown = Some(SettingsDropdown::Theme);
        current_dropdown = if current_dropdown == Some(SettingsDropdown::Language) {
            None
        } else {
            Some(SettingsDropdown::Language)
        };
        assert_eq!(current_dropdown, Some(SettingsDropdown::Language));
        assert_ne!(current_dropdown, Some(SettingsDropdown::Theme));

        // 5. Open Language, then switch directly to Font dropdown
        current_dropdown = if current_dropdown == Some(SettingsDropdown::Font) {
            None
        } else {
            Some(SettingsDropdown::Font)
        };
        assert_eq!(current_dropdown, Some(SettingsDropdown::Font));

        // 6. Dismiss dropdown (backdrop click or Escape)
        current_dropdown = None;
        assert_eq!(current_dropdown, None);
    }

    #[test]
    fn test_settings_dropdown_background_opacity_across_all_themes() {
        use crate::widgets::led_color_to_gpui;
        use zee_core::theme::Theme;

        let themes = Theme::load_all();
        assert!(!themes.is_empty(), "Themes should be available");

        for theme in themes {
            // Dropdown popup background must be fully opaque (alpha == 1.0)
            let panel_bg_gpui = led_color_to_gpui(theme.ui.panel_bg);
            assert_eq!(
                panel_bg_gpui.a, 1.0,
                "Theme '{}' panel_bg must have alpha 1.0 to prevent see-through overlapping",
                theme.meta.name
            );

            let editor_bg_gpui = led_color_to_gpui(theme.editor.background);
            assert_eq!(
                editor_bg_gpui.a, 1.0,
                "Theme '{}' editor background must have alpha 1.0",
                theme.meta.name
            );
        }
    }

    #[test]
    fn test_theme_menu_bar_colors_and_appearance_resolution() {
        use zee_core::theme::{Color, Theme};
        use zee_core::config::Config;
        use gpui::WindowAppearance;

        // 1. Verify Light theme has soft gray eye-friendly palette (Qiita inspired)
        let light = Theme::find_by_name("light").expect("Light theme must exist");
        assert_eq!(light.ui.menu_bar_bg, Color::Rgb(228, 232, 236), "Light theme menu_bar_bg must be neutral soft #e4e8ec");
        assert_eq!(light.ui.menu_bar_fg, Color::Rgb(45, 55, 72), "Light theme menu_bar_fg must be slate dark #2d3748");
        assert_eq!(light.ui.menu_item_active_bg, Color::Rgb(208, 225, 253), "Light theme active item must be soft blue #d0e1fd");
        assert_eq!(light.editor.background, Color::Rgb(242, 244, 247), "Light theme editor background must be eye-friendly soft gray #f2f4f7");

        // 2. Verify Dark theme and Tokyo Night theme have neutral dark menu bar
        let dark = Theme::find_by_name("dark").expect("Dark theme must exist");
        assert_eq!(dark.ui.menu_bar_bg, Color::Rgb(22, 22, 30));
        assert_eq!(dark.editor.background, Color::Rgb(26, 27, 38));

        let tokyo_night = Theme::find_by_name("tokyo-night").expect("Tokyo Night theme must exist");
        assert_eq!(tokyo_night.ui.menu_bar_bg, Color::Rgb(22, 22, 30), "Tokyo Night menu_bar_bg must be neutral dark #16161e");
        assert_eq!(tokyo_night.ui.menu_bar_fg, Color::Rgb(192, 202, 245));

        // 3. Verify all built-in themes do not have vibrant blue menu bar background
        let vibrant_blues = [
            Color::Rgb(9, 105, 218),  // #0969da
            Color::Rgb(30, 102, 245), // #1e66f5
            Color::Rgb(122, 162, 247), // #7aa2f7
            Color::Rgb(137, 180, 250), // #89b4fa
        ];
        for theme in Theme::load_all() {
            assert!(
                !vibrant_blues.contains(&theme.ui.menu_bar_bg),
                "Theme '{}' has vibrant blue menu_bar_bg {:?}",
                theme.meta.name,
                theme.ui.menu_bar_bg
            );
        }

        // 4. Verify resolve_theme adapts to system appearance
        let default_config = Config::default();
        let light_resolved = crate::app::resolve_theme(&default_config, WindowAppearance::Light);
        assert_eq!(light_resolved.meta.name, "Light", "WindowAppearance::Light must resolve to Light theme");

        let dark_resolved = crate::app::resolve_theme(&default_config, WindowAppearance::Dark);
        assert_eq!(dark_resolved.meta.name, "Dark", "WindowAppearance::Dark must resolve to Dark theme");

        // 5. Verify explicit theme in config is respected
        let mut custom_config = Config::default();
        custom_config.theme = "solarized-dark".to_string();
        let custom_resolved = crate::app::resolve_theme(&custom_config, WindowAppearance::Light);
        assert_eq!(custom_resolved.meta.name, "Solarized Dark");
    }

    #[test]
    fn test_theme_checkmark_resolution_and_os_default() {
        use zee_core::theme::{is_default_theme, is_same_theme};

        // 1. is_default_theme test
        assert!(is_default_theme("terminal-default"));
        assert!(is_default_theme("os-default"));
        assert!(is_default_theme("OS Default"));
        assert!(is_default_theme("default"));
        assert!(is_default_theme(""));
        assert!(!is_default_theme("tokyo-night"));
        assert!(!is_default_theme("Light"));
        assert!(!is_default_theme("Dark"));

        // 2. is_same_theme equivalence
        assert!(is_same_theme("OS Default", "terminal-default"));
        assert!(is_same_theme("OS Default", "os-default"));
        assert!(is_same_theme("OS Default", ""));
        assert!(is_same_theme("Tokyo Night", "tokyo-night"));
        assert!(is_same_theme("Light", "light"));
        assert!(is_same_theme("Dark", "dark"));
        assert!(!is_same_theme("OS Default", "tokyo-night"));
        assert!(!is_same_theme("Light", "dark"));

        // 3. Menu checkmark verification on macOS
        #[cfg(target_os = "macos")]
        {
            use zee_core::config::Config;
            use zee_core::i18n::I18n;
            let i18n = I18n::load("en");

            // Scenario A: Default config ("terminal-default") -> Exactly one item with "✓ OS Default"
            let mut cfg = Config::default();
            let menus = crate::app::build_native_menus(&i18n, &cfg, None, None);
            let view_menu = menus.iter().find(|m| m.name.as_ref() == "View").expect("View menu exists");
            let theme_submenu = view_menu.items.iter().find_map(|item| {
                // find the Theme submenu
                if let gpui::MenuItem::Submenu(sub) = item {
                    if sub.name.as_ref() == "Theme" {
                        return Some(sub);
                    }
                }
                None
            }).expect("Theme submenu must exist under View");

            let checked_items: Vec<String> = theme_submenu.items.iter().filter_map(|it| {
                if let gpui::MenuItem::Action { name, .. } = it {
                    if name.starts_with("✓") {
                        return Some(name.to_string());
                    }
                }
                None
            }).collect();
            assert_eq!(checked_items.len(), 1, "Exactly one theme item must be checked, got: {:?}", checked_items);
            assert_eq!(checked_items[0], "✓ OS Default", "Default theme must be marked as ✓ OS Default");

            // Scenario B: Switch to "tokyo-night" -> Exactly one item with "✓ Tokyo Night"
            cfg.theme = "tokyo-night".to_string();
            let menus_b = crate::app::build_native_menus(&i18n, &cfg, None, None);
            let view_b = menus_b.iter().find(|m| m.name.as_ref() == "View").unwrap();
            let theme_sub_b = view_b.items.iter().find_map(|it| match it {
                gpui::MenuItem::Submenu(s) if s.name.as_ref() == "Theme" => Some(s),
                _ => None,
            }).unwrap();
            let checked_b: Vec<String> = theme_sub_b.items.iter().filter_map(|it| match it {
                gpui::MenuItem::Action { name, .. } if name.starts_with("✓") => Some(name.to_string()),
                _ => None,
            }).collect();
            assert_eq!(checked_b.len(), 1);
            assert_eq!(checked_b[0], "✓ Tokyo Night");

            // Scenario C: Switch to "Light" -> Exactly one item with "✓ Light"
            cfg.theme = "light".to_string();
            let menus_c = crate::app::build_native_menus(&i18n, &cfg, None, None);
            let view_c = menus_c.iter().find(|m| m.name.as_ref() == "View").unwrap();
            let theme_sub_c = view_c.items.iter().find_map(|it| match it {
                gpui::MenuItem::Submenu(s) if s.name.as_ref() == "Theme" => Some(s),
                _ => None,
            }).unwrap();
            let checked_c: Vec<String> = theme_sub_c.items.iter().filter_map(|it| match it {
                gpui::MenuItem::Action { name, .. } if name.starts_with("✓") => Some(name.to_string()),
                _ => None,
            }).collect();
            assert_eq!(checked_c.len(), 1);
            assert_eq!(checked_c[0], "✓ Light");
        }
    }

    #[test]
    fn test_workspace_file_operations_and_hidden_files() {
        let temp_dir = std::env::temp_dir().join("zee_test_gui_workspace_file_ops");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::write(temp_dir.join(".hidden"), "secret").unwrap();

        let mut workspace = Workspace::new(Config::default());
        workspace.file_tree.set_root(&temp_dir);

        // 1. Initial state without hidden files
        workspace.file_tree.show_hidden = false;
        let items: Vec<String> = workspace.file_tree.flatten().into_iter().map(|i| i.name).collect();
        assert!(!items.contains(&".hidden".to_string()));

        // 2. Toggle show hidden
        let is_shown = workspace.file_tree.toggle_show_hidden();
        assert!(is_shown);
        let items: Vec<String> = workspace.file_tree.flatten().into_iter().map(|i| i.name).collect();
        assert!(items.contains(&".hidden".to_string()));

        // 3. Create file via workspace file tree
        let created = workspace.file_tree.create_file(&temp_dir, "gui_new.rs").unwrap();
        assert!(created.exists());
        let items: Vec<String> = workspace.file_tree.flatten().into_iter().map(|i| i.name).collect();
        assert!(items.contains(&"gui_new.rs".to_string()));

        // 4. Rename file
        let renamed = workspace.file_tree.rename_item(&created, "gui_renamed.rs").unwrap();
        assert!(renamed.exists());
        assert!(!created.exists());
        let items: Vec<String> = workspace.file_tree.flatten().into_iter().map(|i| i.name).collect();
        assert!(items.contains(&"gui_renamed.rs".to_string()));

        // 5. Delete file
        workspace.file_tree.delete_item(&renamed).unwrap();
        assert!(!renamed.exists());
        let items: Vec<String> = workspace.file_tree.flatten().into_iter().map(|i| i.name).collect();
        assert!(!items.contains(&"gui_renamed.rs".to_string()));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_workspace_toggle_vi_mode_preserves_cursor_position() {
        let mut workspace = Workspace::new(Config::default());
        let editor = workspace.active_editor_mut().unwrap();
        editor.insert(0, "Hello, Vi Mode World!\nSecond Line Test");
        // Place cursor at col 7 ("Vi Mode World!")
        editor.cursor = 7;
        let (line_before, col_before) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line_before, 0);
        assert_eq!(col_before, 7);

        // 1. Toggle Vi mode ON (Insert -> Normal)
        workspace.config.vi_mode = true;
        let vi_mode = workspace.config.vi_mode;
        for e in workspace.editors.iter_mut() {
            e.vi_mode = if vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
            e.selection = None;
            e.selection_anchor = None;
            e.ensure_cursor_visible(30, 80, workspace.config.word_wrap);
        }

        let editor = workspace.active_editor().unwrap();
        assert_eq!(editor.vi_mode, zee_core::ViMode::Normal);
        assert_eq!(editor.cursor, 7);
        let (line_vi, col_vi) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line_vi, 0);
        assert_eq!(col_vi, 7);

        // 2. Toggle Vi mode OFF (Normal -> Insert)
        workspace.config.vi_mode = false;
        let vi_mode = workspace.config.vi_mode;
        for e in workspace.editors.iter_mut() {
            e.vi_mode = if vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
            e.selection = None;
            e.selection_anchor = None;
            e.ensure_cursor_visible(30, 80, workspace.config.word_wrap);
        }

        let editor = workspace.active_editor().unwrap();
        assert_eq!(editor.vi_mode, zee_core::ViMode::Insert);
        assert_eq!(editor.cursor, 7);
        let (line_after, col_after) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line_after, 0);
        assert_eq!(col_after, 7);
    }

    #[test]
    fn test_workspace_page_up_down_home_end_motions() {
        let mut workspace = Workspace::new(Config::default());
        let editor = workspace.active_editor_mut().unwrap();

        // Create 50 lines
        let mut content = String::new();
        for i in 0..50 {
            content.push_str(&format!("Line {:02} hello world\n", i));
        }
        editor.insert(0, &content);
        assert_eq!(editor.line_count(), 51);

        // 1. Home and End in standard mode
        editor.cursor = 10;
        editor.move_cursor_home(false);
        assert_eq!(editor.cursor, 0);

        editor.move_cursor_end(false);
        let (line_0, col_end) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line_0, 0);
        assert_eq!(col_end, 19); // Length of "Line 00 hello world"

        // 2. PageDown and PageUp in standard mode
        for _ in 0..20 {
            editor.move_cursor_down(false);
        }
        let (line_down, _) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line_down, 20);

        for _ in 0..20 {
            editor.move_cursor_up(false);
        }
        let (line_up, _) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line_up, 0);

        // 3. Selection with Shift / Visual mode
        editor.cursor = 0;
        editor.selection_anchor = Some(0);
        editor.move_cursor_end(true);
        assert!(editor.selection.is_some());
        assert_eq!(editor.cursor, 19);

        for _ in 0..20 {
            editor.move_cursor_down(true);
        }
        let (line_v_down, _) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line_v_down, 20);
        assert!(editor.selection.is_some());

        for _ in 0..20 {
            editor.move_cursor_up(true);
        }
        let (line_v_up, _) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line_v_up, 0);

        // Moving back to home (offset 0) matches anchor 0, so selection becomes empty
        editor.move_cursor_home(true);
        assert_eq!(editor.cursor, 0);

        // 4. Vi mode toggle and preserve navigation
        workspace.config.vi_mode = true;
        let editor = workspace.active_editor_mut().unwrap();
        editor.vi_mode = zee_core::ViMode::Normal;
        editor.selection = None;
        editor.cursor = 15;

        editor.move_cursor_home(false);
        assert_eq!(editor.cursor, 0);

        editor.move_cursor_end(false);
        assert_eq!(editor.cursor, 19);
    }

    #[test]
    fn test_gdrive_dialog_setup_order_and_copy_keys() {
        let ja = zee_core::I18n::load("ja");
        let en = zee_core::I18n::load("en");

        // Verify that open GCP console and consent screen buttons exist and have distinct labels
        assert_eq!(ja.get("gdrive.open_gcp_btn"), "Google Cloud Console を開く ↗");
        assert_eq!(ja.get("gdrive.open_gcp_consent_btn"), "OAuth 同意画面を開く ↗");
        assert_eq!(en.get("gdrive.open_gcp_btn"), "Open Google Cloud Console ↗");
        assert_eq!(en.get("gdrive.open_gcp_consent_btn"), "Open OAuth Consent Screen ↗");

        // Verify copy buttons and feedback messages exist
        assert_eq!(ja.get("gdrive.copy_url_btn"), "URLをコピー 📋");
        assert_eq!(ja.get("gdrive.copy_btn"), "コピー 📋");
        assert_eq!(ja.get("gdrive.url_copied"), "URLをクリップボードにコピーしました！");
        assert_eq!(ja.get("gdrive.key_copied"), "クリップボードにコピーしました！");

        assert_eq!(en.get("gdrive.copy_url_btn"), "Copy URL 📋");
        assert_eq!(en.get("gdrive.copy_btn"), "Copy 📋");
        assert_eq!(en.get("gdrive.url_copied"), "URL copied to clipboard!");
        assert_eq!(en.get("gdrive.key_copied"), "Copied to clipboard!");
    }

    #[test]
    fn test_release_workflow_and_makefile_have_cfbundle_localizations() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = manifest_dir.parent().unwrap().parent().unwrap();

        let release_yml = std::fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
        assert!(
            release_yml.contains("<key>CFBundleLocalizations</key>"),
            "release.yml must declare CFBundleLocalizations in Info.plist"
        );
        assert!(release_yml.contains("<string>ja</string>"));
        assert!(release_yml.contains("<string>en</string>"));

        let makefile = std::fs::read_to_string(root.join("Makefile")).unwrap();
        assert!(
            makefile.contains("CFBundleLocalizations"),
            "Makefile must declare CFBundleLocalizations in Info.plist"
        );
        assert!(makefile.contains("<string>ja</string>"));
        assert!(makefile.contains("<string>en</string>"));
    }

    #[test]
    fn test_font_family_platform_defaults_and_contracts() {
        let mono = crate::widgets::mono_font_family();
        let ui = crate::widgets::ui_font_family();

        #[cfg(target_os = "macos")]
        {
            assert_eq!(mono, "Menlo");
            assert_eq!(ui, ".AppleSystemUIFont");
        }
        #[cfg(target_os = "windows")]
        {
            assert_eq!(mono, "Consolas");
            assert_eq!(ui, "Segoe UI");
        }
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        {
            assert_eq!(mono, "monospace");
            assert_eq!(ui, "sans-serif");
        }
    }

    #[test]
    fn test_resolve_cjk_width_enforces_double_column_on_degenerate_metrics() {
        use crate::widgets::editor_view::resolve_cjk_width;

        let ascii_width = 8.4;

        // 1. Windows Consolas / Cascadia Mono bug: font has no 'あ' glyph,
        // so DirectWrite queries return .notdef advance which equals ascii_width.
        let degenerate_cjk = Some(8.4);
        assert_eq!(
            resolve_cjk_width(degenerate_cjk, ascii_width),
            ascii_width * 2.0,
            "Degenerate CJK advance matching ASCII width must be corrected to 2x ASCII width"
        );

        // 2. Missing CJK metrics (None)
        assert_eq!(
            resolve_cjk_width(None, ascii_width),
            ascii_width * 2.0,
            "Missing CJK advance must fall back to 2x ASCII width"
        );

        // 3. Shaped Japanese font metric on Windows (e.g. 14.0px vs Cascadia Mono 8.4px -> 1.66x)
        // Must preserve the actual rendered glyph width drawn on screen.
        assert_eq!(
            resolve_cjk_width(Some(14.0), ascii_width),
            14.0,
            "Genuine fallback CJK font width (~1.66x) must be preserved to prevent cursor drift"
        );

        // 4. Genuine CJK monospace font with exact or near 2x advance (e.g. 16.8)
        assert_eq!(
            resolve_cjk_width(Some(16.8), ascii_width),
            16.8,
            "Genuine ~2x CJK advance should be preserved"
        );
    }

    #[test]
    fn test_resolve_editor_font_family_selection() {
        use crate::widgets::editor_view::resolve_editor_font_family;

        // Explicit user config overrides everything
        let fonts = vec!["Cascadia Mono".to_string(), "Consolas".to_string(), "Menlo".to_string()];
        let resolved = resolve_editor_font_family(Some("Fira Code"), &fonts);
        assert_eq!(resolved.as_ref(), "Fira Code");

        // Windows fallback prefers Cascadia Mono over Consolas when installed
        #[cfg(target_os = "windows")]
        {
            let with_cascadia = vec!["Cascadia Mono".to_string(), "Consolas".to_string()];
            assert_eq!(resolve_editor_font_family(None, &with_cascadia).as_ref(), "Cascadia Mono");

            let without_cascadia = vec!["Consolas".to_string()];
            assert_eq!(resolve_editor_font_family(None, &without_cascadia).as_ref(), "Consolas");
        }

        // macOS fallback defaults to Menlo
        #[cfg(target_os = "macos")]
        {
            assert_eq!(resolve_editor_font_family(None, &fonts).as_ref(), "Menlo");
        }
    }

    #[test]
    fn test_mixed_ascii_and_fullwidth_status_bar_column_and_cursor_alignment() {
        let mut editor = zee_core::buffer::Editor::new();
        // 1. User test case: "日本語" (3 characters) -> end of line is Col 4
        editor.insert(0, "日本語");
        let (line_jp, col_jp) = editor.char_to_line_col(editor.cursor);
        assert_eq!(line_jp, 0);
        assert_eq!(col_jp + 1, 4, "At end of '日本語', Col must be 4");

        // 2. User test case: "aaa＠＠＠" (6 characters) -> end of line is Col 7
        let mut editor_mix = zee_core::buffer::Editor::new();
        editor_mix.insert(0, "aaa＠＠＠");
        editor_mix.cursor = 6;
        let (line_mix, col_mix) = editor_mix.char_to_line_col(editor_mix.cursor);
        assert_eq!(line_mix, 0);
        assert_eq!(col_mix + 1, 7, "At end of 'aaa＠＠＠' (3 ascii + 3 fullwidth), Col must be 7");

        // 3. User test case: "@@@@＠＠＠＠＠" (4 ascii + 5 fullwidth = 9 characters) -> end of line is Col 10
        let mut editor_at = zee_core::buffer::Editor::new();
        editor_at.insert(0, "@@@@＠＠＠＠＠");
        for i in 0..=9 {
            editor_at.cursor = i;
            let (_, col_i) = editor_at.char_to_line_col(editor_at.cursor);
            assert_eq!(col_i + 1, i + 1, "At character index {}, Col must be {}", i, i + 1);
        }

        // 4. Verify pixel rendering on screen: cjk_width is 2x ascii_width
        // ensuring the cursor covers the whole glyph and reaches the physical end of line
        let ascii_w = 8.4;
        let cjk_w = crate::widgets::editor_view::resolve_cjk_width(Some(8.4), ascii_w);
        assert_eq!(cjk_w, ascii_w * 2.0);

        let px_end = editor_at.get_visual_px(0, 9, &(0..9), ascii_w, cjk_w, 4);
        let expected_end = 4.0 * ascii_w + 5.0 * cjk_w; // 14 * 8.4 = 117.6
        assert!(
            (px_end - expected_end).abs() < 1e-4,
            "Cursor at line end must reach 14x ascii width ({}), got {}",
            expected_end,
            px_end
        );
    }

    #[test]
    fn test_visual_cursor_position_and_width_calculation_for_mixed_content() {
        let mut editor = zee_core::buffer::Editor::new();
        // Line 0: "a\tあb"
        editor.insert(0, "a\tあb");

        let ascii_w = 8.0;
        let cjk_w = 16.0;
        let tab_size = 4;
        let range = 0..4; // characters 0 to 4

        // Char 0: 'a' at visual px 0.0
        let px_0 = editor.get_visual_px(0, 0, &range, ascii_w, cjk_w, tab_size);
        assert_eq!(px_0, 0.0);

        // Char 1: '\t' starts at 8.0px, tab stop is at 4 * 8.0 = 32.0px
        let px_1 = editor.get_visual_px(0, 1, &range, ascii_w, cjk_w, tab_size);
        assert_eq!(px_1, 8.0);

        // Char 2: 'あ' starts at 32.0px
        let px_2 = editor.get_visual_px(0, 2, &range, ascii_w, cjk_w, tab_size);
        assert_eq!(px_2, 32.0);

        // Char 3: 'b' starts after 'あ' (32.0 + 16.0 = 48.0px)
        let px_3 = editor.get_visual_px(0, 3, &range, ascii_w, cjk_w, tab_size);
        assert_eq!(px_3, 48.0);

        // Line end: starts after 'b' (48.0 + 8.0 = 56.0px)
        let px_end = editor.get_visual_px(0, 4, &range, ascii_w, cjk_w, tab_size);
        assert_eq!(px_end, 56.0);

        // Block cursor width verification
        let line = editor.rope.line(0);
        use unicode_width::UnicodeWidthChar;

        // At 'a' -> ascii_w
        let w_a = match line.chars().nth(0) {
            Some(c) if c.width() == Some(2) => cjk_w,
            _ => ascii_w,
        };
        assert_eq!(w_a, ascii_w);

        // At '\t' -> remaining tab width (32.0 - 8.0 = 24.0px)
        let tab_width_px = tab_size as f32 * ascii_w;
        let col_px = px_1 % tab_width_px;
        let w_tab = tab_width_px - col_px;
        assert_eq!(w_tab, 24.0);

        // At 'あ' -> cjk_w
        let w_cjk = match line.chars().nth(2) {
            Some(c) if c.width() == Some(2) => cjk_w,
            _ => ascii_w,
        };
        assert_eq!(w_cjk, cjk_w);

        // At 'b' -> ascii_w
        let w_b = match line.chars().nth(3) {
            Some(c) if c.width() == Some(2) => cjk_w,
            _ => ascii_w,
        };
        assert_eq!(w_b, ascii_w);
    }

    #[test]
    fn test_windows_cursor_boundary_centering_alignment() {
        // On Windows, the 2px vertical bar cursor is placed at (cursor_x - 1.0).max(0.0)
        // so that the 2px bar is centered directly on the character boundary.
        let cursor_x: f32 = 0.0;
        let bar_x_at_start = (cursor_x - 1.0_f32).max(0.0_f32);
        assert_eq!(bar_x_at_start, 0.0);

        let cursor_x_col1: f32 = 8.4;
        let bar_x_col1 = (cursor_x_col1 - 1.0_f32).max(0.0_f32);
        assert!((bar_x_col1 - 7.4).abs() < 1e-5);

        // Ensure 2px cursor spans [7.4, 9.4], centered at 8.4 boundary
        let bar_width = 2.0_f32;
        let bar_center = bar_x_col1 + (bar_width / 2.0_f32);
        assert!((bar_center - cursor_x_col1).abs() < 1e-5);
    }

    #[test]
    fn test_chunk_selection_splitting_multibyte_safety() {
        // Verify character-based slicing for selection highlights in non-Windows rendering
        let text = "こんにちは世界！Hello 🦀";
        let chunk_chars: Vec<char> = text.chars().collect();
        let chunk_len = chunk_chars.len();
        assert_eq!(chunk_len, 15);

        // Simulate selection [5..7] ("世界")
        let selection = Some(5..7);
        if let Some(ref sel) = selection {
            let sel_start = sel.start;
            let sel_end = sel.end;
            assert!(sel_start < chunk_len && sel_end > 0);

            let before: String = chunk_chars[..sel_start].iter().collect();
            let selected: String = chunk_chars[sel_start..sel_end].iter().collect();
            let after: String = chunk_chars[sel_end..].iter().collect();

            assert_eq!(before, "こんにちは");
            assert_eq!(selected, "世界");
            assert_eq!(after, "！Hello 🦀");
        }

        // Simulate selection at emoji boundary [14..15] ("🦀")
        let emoji_sel = Some(14..15);
        if let Some(ref sel) = emoji_sel {
            let selected: String = chunk_chars[sel.start..sel.end].iter().collect();
            assert_eq!(selected, "🦀");
        }
    }

    #[test]
    fn test_workspace_available_update_and_menu_indicator() {
        let mut workspace = Workspace::new(Config::default());
        workspace.available_update = None;
        assert!(workspace.available_update.is_none());

        workspace.available_update = Some("0.2.23".to_string());
        assert_eq!(workspace.available_update.as_deref(), Some("0.2.23"));

        let i18n_ja = zee_core::i18n::I18n::load("ja");
        let label_ja = format!("⬆ v{} {}", workspace.available_update.as_ref().unwrap(), i18n_ja.get("menu.help.update_available"));
        assert!(label_ja.contains("0.2.23"));
        assert!(label_ja.contains("利用可能"));

        let i18n_en = zee_core::i18n::I18n::load("en");
        let label_en = format!("⬆ v{} {}", workspace.available_update.as_ref().unwrap(), i18n_en.get("menu.help.update_available"));
        assert!(label_en.contains("0.2.23"));
        assert!(label_en.contains("Available"));
    }

    #[test]
    fn test_disabled_menu_items_when_no_editor_and_no_top_level_git_menu() {
        #[cfg(target_os = "macos")]
        {
            let i18n = zee_core::i18n::I18n::load("ja");
            let config = Config::default();

            let ctx = crate::app::MenuContext {
                has_active_editor: false,
                has_active_file: false,
                can_undo: false,
                can_redo: false,
                has_selection: false,
                active_syntax: None,
            };
            let menus = crate::app::build_native_menus(&i18n, &config, None, Some(&ctx));
            assert!(
                !menus.iter().any(|m| m.name.as_ref() == "Git"),
                "Top-level Git menu must not exist now that Git operations live in the sidebar Git panel"
            );
            let edit_menu = menus.iter().find(|m| m.name.as_ref() == "編集").expect("Edit menu exists");
            let undo_item = edit_menu.items.iter().find(|it| match it {
                gpui::MenuItem::Action { name, .. } => name.contains("元に戻す") || name.contains("Undo"),
                _ => false,
            }).expect("Undo item exists");
            if let gpui::MenuItem::Action { disabled, .. } = undo_item {
                assert!(*disabled, "Undo must be disabled when can_undo is false");
            }
        }
    }

    #[test]
    fn test_window_bounds_and_state_conversion() {
        let orig_bounds = gpui::WindowBounds::Windowed(gpui::Bounds {
            origin: gpui::Point { x: gpui::px(250.0), y: gpui::px(180.0) },
            size: gpui::Size { width: gpui::px(1200.0), height: gpui::px(850.0) },
        });

        let state = crate::app::window_bounds_to_state(orig_bounds);
        assert_eq!(state.x, 250.0);
        assert_eq!(state.y, 180.0);
        assert_eq!(state.width, 1200.0);
        assert_eq!(state.height, 850.0);
        assert!(!state.is_maximized);

        let restored_bounds = crate::app::window_state_to_bounds(&state);
        assert_eq!(restored_bounds, orig_bounds);
    }

    #[test]
    fn test_window_bounds_maximized_conversion() {
        let max_bounds = gpui::WindowBounds::Maximized(gpui::Bounds {
            origin: gpui::Point { x: gpui::px(0.0), y: gpui::px(0.0) },
            size: gpui::Size { width: gpui::px(1920.0), height: gpui::px(1080.0) },
        });

        let state = crate::app::window_bounds_to_state(max_bounds);
        assert!(state.is_maximized);

        let restored = crate::app::window_state_to_bounds(&state);
        assert_eq!(restored, max_bounds);
    }

    #[test]
    fn test_window_state_minimum_size_protection() {
        let state = zee_core::window_state::WindowState {
            x: 50.0,
            y: 50.0,
            width: 100.0,  // unusually small
            height: 50.0,  // unusually small
            is_maximized: false,
        };

        let bounds = crate::app::window_state_to_bounds(&state);
        let inner = bounds.get_bounds();
        assert!(inner.size.width >= gpui::px(400.0));
        assert!(inner.size.height >= gpui::px(300.0));
    }

    #[test]
    fn test_slice_visual_line_multibyte_markdown() {
        use crate::widgets::editor_view::EditorView;

        // String from crash report: Japanese text enclosed in markdown bold markers
        let line = "**「作曲フェーズ」**";
        let total_chars = line.chars().count();
        assert_eq!(total_chars, 12); // '*' '*' '「' '作' '曲' 'フ' 'ェ' 'ー' 'ズ' '」' '*' '*'

        // 1. Full line slice [0..12]
        let (bs, be, text) = EditorView::slice_visual_line(line, &(0..12));
        assert_eq!(bs, 0);
        assert_eq!(be, line.len());
        assert_eq!(text, line);

        // 2. Inner text without bold markers [2..10] ("「作曲フェーズ」")
        let (bs, be, text) = EditorView::slice_visual_line(line, &(2..10));
        assert_eq!(bs, 2);
        assert_eq!(text, "「作曲フェーズ」");
        assert_eq!(be, 2 + "「作曲フェーズ」".len());

        // 3. Leading bold markers [0..2] ("**")
        let (bs, be, text) = EditorView::slice_visual_line(line, &(0..2));
        assert_eq!(bs, 0);
        assert_eq!(be, 2);
        assert_eq!(text, "**");

        // 4. Trailing bold markers [10..12] ("**")
        let (bs, be, text) = EditorView::slice_visual_line(line, &(10..12));
        assert_eq!(text, "**");
        assert_eq!(be, line.len());
        assert_eq!(bs, be - 2);

        // 5. Mixed ASCII, emoji, and Japanese text
        let mixed = "🦀 **Rustの魅力** 🚀";
        let m_chars = mixed.chars().count();
        let (bs, be, text) = EditorView::slice_visual_line(mixed, &(0..m_chars));
        assert_eq!(bs, 0);
        assert_eq!(be, mixed.len());
        assert_eq!(text, mixed);

        // Slice only the inner bold portion "Rustの魅力" (4 chars prefix "🦀 **", 7 chars "Rustの魅力" -> 4..11)
        let (bs, be, text) = EditorView::slice_visual_line(mixed, &(4..11));
        assert_eq!(text, "Rustの魅力");
        assert_eq!(be - bs, "Rustの魅力".len());

        // 6. Beyond boundaries should clamp cleanly without panic
        let (bs, be, text) = EditorView::slice_visual_line(line, &(0..999));
        assert_eq!(bs, 0);
        assert_eq!(be, line.len());
        assert_eq!(text, line);

        let (bs, be, text) = EditorView::slice_visual_line(line, &(999..1000));
        assert_eq!(bs, line.len());
        assert_eq!(be, line.len());
        assert_eq!(text, "");
    }

    #[test]
    fn test_cursor_metrics_and_hit_testing_from_line_layout() {
        use crate::widgets::editor_view::EditorView;

        // Mixed ASCII, tab, East Asian Ambiguous ('→'), and CJK ('あ', '漢') with realistic shaped advances
        // that differ from naive ascii_width * col estimation on macOS CoreText.
        let v_text = "a\t→あ漢x";
        let advances: [f32; 6] = [7.83, 28.0, 13.0, 13.0, 13.0, 7.83];
        let mut glyphs = Vec::new();
        let mut x = 0.0f32;
        let mut expected_starts = Vec::new();
        for ((byte_offset, _ch), &adv) in v_text.char_indices().zip(advances.iter()) {
            expected_starts.push((x, adv));
            glyphs.push(gpui::ShapedGlyph {
                id: gpui::GlyphId(0),
                position: gpui::Point { x: gpui::px(x), y: gpui::px(0.0) },
                index: byte_offset,
                is_emoji: false,
            });
            x += adv;
        }
        let total_width = x;
        let layout = gpui::LineLayout {
            font_size: gpui::px(13.0),
            width: gpui::px(total_width),
            ascent: gpui::px(11.0),
            descent: gpui::px(3.0),
            runs: vec![gpui::ShapedRun {
                font_id: gpui::FontId(0),
                glyphs,
            }],
            len: v_text.len(),
        };

        // 1. Every character index reports exact shaped x0 and char width
        for (char_idx, &(exp_x, exp_w)) in expected_starts.iter().enumerate() {
            let (cx, cw) = EditorView::cursor_metrics_from_layout(v_text, &layout, char_idx);
            assert!((cx - exp_x).abs() < 0.01, "char {char_idx}: expected x={exp_x}, got {cx}");
            assert!((cw.unwrap() - exp_w).abs() < 0.01, "char {char_idx}: expected w={exp_w}, got {cw:?}");

            // Clicking just past the left edge of char_idx must hit char_idx
            let hit_left = EditorView::closest_char_index_for_x(v_text, &layout, gpui::px(exp_x + exp_w * 0.25));
            assert_eq!(hit_left, char_idx, "left-half hit test for char {char_idx}");

            // Clicking past the midpoint of char_idx must advance to char_idx + 1
            let hit_right = EditorView::closest_char_index_for_x(v_text, &layout, gpui::px(exp_x + exp_w * 0.75));
            assert_eq!(hit_right, char_idx + 1, "right-half hit test for char {char_idx}");
        }

        // 2. End-of-line cursor position equals total shaped layout width
        let (eol_x, eol_w) = EditorView::cursor_metrics_from_layout(v_text, &layout, v_text.chars().count());
        assert!((eol_x - total_width).abs() < 0.01);
        assert_eq!(eol_w, None);
    }

    #[test]
    fn test_move_tab_reorder_and_active_index_tracking() {
        let mut ws = Workspace::new(Config::default());
        let mut e0 = Editor::new();
        e0.insert(0, "tab-0");
        let mut e1 = Editor::new();
        e1.insert(0, "tab-1");
        let mut e2 = Editor::new();
        e2.insert(0, "tab-2");
        ws.editors = vec![e0, e1, e2];
        ws.active_editor_index = 1; // "tab-1" is active

        // No-op slots for index 0 are slot 0 and slot 1
        assert!(!ws.move_tab_to_slot(0, 0));
        assert!(!ws.move_tab_to_slot(0, 1));
        assert_eq!(ws.active_editor().unwrap().rope.to_string(), "tab-1");

        // Drag tab-0 to slot 2 (between tab-1 and tab-2) -> [tab-1, tab-0, tab-2]
        assert!(ws.move_tab_to_slot(0, 2));
        let texts: Vec<String> = ws.editors.iter().map(|e| e.rope.to_string()).collect();
        assert_eq!(texts, vec!["tab-1", "tab-0", "tab-2"]);
        // Active tab was tab-1, now at index 0
        assert_eq!(ws.active_editor_index, 0);
        assert_eq!(ws.active_editor().unwrap().rope.to_string(), "tab-1");

        // Drag tab-2 (index 2) to slot 0 (before tab-1) -> [tab-2, tab-1, tab-0]
        assert!(ws.move_tab_to_slot(2, 0));
        let texts: Vec<String> = ws.editors.iter().map(|e| e.rope.to_string()).collect();
        assert_eq!(texts, vec!["tab-2", "tab-1", "tab-0"]);
        // Active tab-1 shifted right to index 1
        assert_eq!(ws.active_editor_index, 1);

        // Drag active tab-1 (index 1) to the end (slot 3) -> [tab-2, tab-0, tab-1]
        assert!(ws.move_tab_to_slot(1, 3));
        let texts: Vec<String> = ws.editors.iter().map(|e| e.rope.to_string()).collect();
        assert_eq!(texts, vec!["tab-2", "tab-0", "tab-1"]);
        // Active tab follows moved tab to index 2
        assert_eq!(ws.active_editor_index, 2);
        assert_eq!(ws.active_editor().unwrap().rope.to_string(), "tab-1");
    }

    #[test]
    fn test_transfer_editor_between_workspaces_preserves_state_and_reports_empty() {
        let mut src = Workspace::new(Config::default());
        let mut dst = Workspace::new(Config::default());

        // Set up source with 2 tabs, first tab has unsaved edits, cursor, scroll_row, read_only
        let mut e_a = Editor::new();
        e_a.insert(0, "unsaved-alpha\nsecond-line");
        e_a.cursor = 7;
        e_a.scroll_row = 3;
        e_a.read_only = true;
        let mut e_b = Editor::new();
        e_b.insert(0, "beta");
        src.editors = vec![e_a, e_b];
        src.active_editor_index = 0;

        // Destination has 1 tab
        let mut e_d = Editor::new();
        e_d.insert(0, "dest-0");
        dst.editors = vec![e_d];
        dst.active_editor_index = 0;

        // 1. Move tab 0 ("unsaved-alpha") from src to dst slot 0
        let res = Workspace::transfer_editor_to(&mut src, 0, &mut dst, 0);
        assert_eq!(res, Some((0, false)), "src still has 1 tab left so source_became_empty must be false");
        assert_eq!(src.editors.len(), 1);
        assert_eq!(src.editors[0].rope.to_string(), "beta");
        assert_eq!(dst.editors.len(), 2);
        assert_eq!(dst.active_editor_index, 0);
        assert_eq!(dst.editors[0].rope.to_string(), "unsaved-alpha\nsecond-line");
        assert_eq!(dst.editors[0].cursor, 7);
        assert_eq!(dst.editors[0].scroll_row, 3);
        assert!(dst.editors[0].read_only);
        assert!(dst.editors[0].is_modified());
        assert_eq!(dst.editors[1].rope.to_string(), "dest-0");

        // 2. Move last remaining tab ("beta") from src to dst end (slot 99 -> clamped to 2)
        let res2 = Workspace::transfer_editor_to(&mut src, 0, &mut dst, 99);
        assert_eq!(res2, Some((2, true)), "src has 0 tabs left so source_became_empty must be true");
        assert!(src.editors.is_empty());
        assert_eq!(dst.editors.len(), 3);
        assert_eq!(dst.active_editor_index, 2);
        assert_eq!(dst.editors[2].rope.to_string(), "beta");
    }

    #[test]
    fn test_pin_unpin_tab_grouping_and_drag_boundary() {
        let mut ws = Workspace::new(Config::default());
        let mut e0 = Editor::new(); e0.insert(0, "a");
        let mut e1 = Editor::new(); e1.insert(0, "b");
        let mut e2 = Editor::new(); e2.insert(0, "c");
        ws.editors = vec![e0, e1, e2];
        ws.active_editor_index = 2; // "c" active

        // Pin "c" (index 2) -> moves to index 0 (pinned group), stays active
        assert_eq!(ws.toggle_pin_tab(2), Some(0));
        assert_eq!(ws.pinned_count(), 1);
        assert!(ws.editors[0].pinned);
        assert_eq!(ws.active_editor_index, 0);
        assert_eq!(ws.editors.iter().map(|e| e.rope.to_string()).collect::<Vec<_>>(), vec!["c", "a", "b"]);

        // Pin "b" (index 2) -> moves to index 1 (end of pinned group)
        assert_eq!(ws.toggle_pin_tab(2), Some(1));
        assert_eq!(ws.pinned_count(), 2);
        assert_eq!(ws.editors.iter().map(|e| e.rope.to_string()).collect::<Vec<_>>(), vec!["c", "b", "a"]);

        // Dragging unpinned "a" (index 2) to slot 0 must stay clamped at unpinned zone (no-op)
        assert!(!ws.move_tab_to_slot(2, 0));
        // Dragging pinned "c" (index 0) to slot 3 must clamp within pinned zone -> index 1
        assert!(ws.move_tab_to_slot(0, 3));
        assert_eq!(ws.editors.iter().map(|e| e.rope.to_string()).collect::<Vec<_>>(), vec!["b", "c", "a"]);
        assert!(ws.editors[0].pinned && ws.editors[1].pinned && !ws.editors[2].pinned);

        // Unpin "b" (index 0) -> moves to start of unpinned group (index 1)
        assert_eq!(ws.toggle_pin_tab(0), Some(1));
        assert_eq!(ws.pinned_count(), 1);
        assert_eq!(ws.editors.iter().map(|e| e.rope.to_string()).collect::<Vec<_>>(), vec!["c", "b", "a"]);
    }

    #[test]
    fn test_close_others_and_close_right_respect_pinned_and_unsaved() {
        let mut ws = Workspace::new(Config::default());
        let mut pinned = Editor::new(); pinned.pinned = true;
        let clean1 = Editor::new();
        let mut dirty = Editor::new(); dirty.insert(0, "unsaved");
        let clean2 = Editor::new();
        ws.editors = vec![pinned, clean1, dirty, clean2];
        ws.active_editor_index = 1;

        // Closable others when keeping index 1 must exclude index 0 (pinned) and index 1 (keep)
        assert_eq!(ws.closable_other_indices(1), vec![2, 3]);
        // Closable right of index 0 excludes nothing on the right except pinned (none)
        assert_eq!(ws.closable_right_indices(0), vec![1, 2, 3]);

        // Closing [2, 3] closes clean2 (3) and reports remaining dirty tab (2)
        let first_dirty = ws.close_clean_tabs(&[2, 3]);
        assert_eq!(first_dirty, Some(2));
        assert_eq!(ws.editors.len(), 3);
        assert!(ws.editors[0].pinned);
        assert!(ws.editors[2].is_modified());
    }

    #[test]
    fn test_reopen_closed_tab_restores_file_scratch_cursor_and_pinned() {
        let temp_dir = std::env::temp_dir().join(format!("zee_reopen_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("notes.txt");
        std::fs::write(&file_path, "hello\nworld\nline3\n").unwrap();

        let mut ws = Workspace::new(Config::default());
        let mut ed = Editor::from_file(&file_path).unwrap();
        ed.cursor = 8;
        ed.scroll_row = 1;
        ed.pinned = true;
        ws.add_editor(ed);

        let mut scratch = Editor::new();
        scratch.insert(0, "draft text");
        scratch.cursor = 5;
        ws.add_editor(scratch);
        assert_eq!(ws.editors.len(), 2);

        // Close scratch (index 1) and file (index 0)
        ws.close_editor(1);
        ws.close_editor(0);
        assert!(ws.editors.is_empty());

        // First reopen restores file_path with cursor, scroll_row, and pinned
        assert!(ws.reopen_closed_tab());
        assert_eq!(ws.editors.len(), 1);
        assert_eq!(ws.editors[0].path.as_ref(), Some(&file_path));
        assert_eq!(ws.editors[0].cursor, 8);
        assert_eq!(ws.editors[0].scroll_row, 1);
        assert!(ws.editors[0].pinned);

        // Second reopen restores scratch buffer with content and cursor
        assert!(ws.reopen_closed_tab());
        assert_eq!(ws.editors.len(), 2);
        assert_eq!(ws.editors[1].path, None);
        assert_eq!(ws.editors[1].rope.to_string(), "draft text");
        assert_eq!(ws.editors[1].cursor, 5);

        // No more history
        assert!(!ws.reopen_closed_tab());
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_duplicate_filename_disambiguation_and_dynamic_window_title() {
        let mut e1 = Editor::new();
        e1.path = Some(PathBuf::from("/repo/crates/zee-gui/src/mod.rs"));
        let mut e2 = Editor::new();
        e2.path = Some(PathBuf::from("/repo/crates/zee-tui/src/mod.rs"));
        let mut e3 = Editor::new();
        e3.path = Some(PathBuf::from("/repo/README.md"));
        let e4 = Editor::new(); // untitled

        let labels = Workspace::compute_tab_display_labels(&[e1, e2, e3, e4]);
        assert_eq!(labels[0].name, "mod.rs");
        assert_eq!(labels[0].disambiguator.as_deref(), Some("zee-gui/src"));
        assert_eq!(labels[1].name, "mod.rs");
        assert_eq!(labels[1].disambiguator.as_deref(), Some("zee-tui/src"));
        assert_eq!(labels[2].name, "README.md");
        assert_eq!(labels[2].disambiguator, None);
        assert_eq!(labels[3].name, "[No Name]");
        assert_eq!(labels[3].disambiguator, None);

        // Dynamic OS window title
        let mut ws = Workspace::new(Config::default());
        assert_eq!(ws.compute_window_title(), "[No Name] — Zee");
        ws.active_editor_mut().unwrap().insert(0, "x");
        assert_eq!(ws.compute_window_title(), "● [No Name] — Zee");
        ws.active_editor_mut().unwrap().path = Some(PathBuf::from("/tmp/demo/main.rs"));
        ws.set_root_path(PathBuf::from("/tmp/demo"));
        assert_eq!(ws.compute_window_title(), "● main.rs — demo — Zee");
        ws.active_editor_mut().unwrap().modified_since_save = false;
        ws.active_editor_mut().unwrap().saved_undo_len = ws.active_editor().unwrap().undo_stack.len();
        assert_eq!(ws.compute_window_title(), "main.rs — demo — Zee");
    }

    #[test]
    fn test_window_session_snapshot_and_restore_preserves_pinned_and_multi_window() {
        let temp_dir = std::env::temp_dir().join(format!("zee_multiwin_session_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let f1 = temp_dir.join("one.rs");
        let f2 = temp_dir.join("two.md");
        std::fs::write(&f1, "fn a() {}\n").unwrap();
        std::fs::write(&f2, "# Two\n").unwrap();

        let mut w1 = Workspace::new_with_root(Config::default(), Some(temp_dir.clone()));
        let mut ed1 = Editor::from_file(&f1).unwrap();
        ed1.pinned = true;
        ed1.cursor = 4;
        w1.add_editor(ed1);

        let mut w2 = Workspace::new(Config::default());
        let mut ed2 = Editor::from_file(&f2).unwrap();
        ed2.insert(6, "draft");
        w2.add_editor(ed2);

        let session = zee_core::session::UpdateSession::from_windows(vec![
            w1.to_window_session(None),
            w2.to_window_session(None),
        ]);
        let all = session.all_windows();
        assert_eq!(all.len(), 2);

        let mut restored_1 = Workspace::new_with_root(Config::default(), all[0].root_folder.clone());
        restored_1.restore_from_window_session(&all[0]);
        assert_eq!(restored_1.editors.len(), 1);
        assert!(restored_1.editors[0].pinned);
        assert_eq!(restored_1.editors[0].cursor, 4);

        let mut restored_2 = Workspace::new_with_root(Config::default(), all[1].root_folder.clone());
        restored_2.restore_from_window_session(&all[1]);
        assert_eq!(restored_2.editors.len(), 1);
        assert!(restored_2.editors[0].is_modified());
        assert_eq!(restored_2.editors[0].rope.to_string(), "# Two\ndraft");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_gui_search_and_navigation_auto_scrolls_into_viewport() {
        let mut config = Config::default();
        config.word_wrap = false;
        config.line_height = 20.0;
        let mut ws = Workspace::new(config);
        ws.sidebar_visible = false;
        ws.find_panel_visible = true;
        ws.find_panel_replace_mode = false;
        ws.sync_font_metrics(8.0, 16.0);
        // Window 600x400 with FindPanel open -> visible_lines is well below 20 (strictly < hardcoded 30)
        ws.sync_viewport_from_window_size(600.0, 400.0);
        let vis_lines = ws.viewport_metrics.visible_lines;
        let vis_cols = ws.viewport_metrics.visible_cols;
        assert!(vis_lines < 20, "Small window with FindPanel should have < 20 visible lines, got {}", vis_lines);
        assert!(vis_lines >= 10);

        // Build 200-line document with matches at lines 19 (offscreen in small window!), 100, and 180
        let mut lines: Vec<String> = (0..200).map(|i| format!("Line {:03}: normal content", i)).collect();
        lines[19] = "Line 019: first NEEDLE match".to_string();
        lines[100] = "Line 100: middle NEEDLE match".to_string();
        lines[180] = "Line 180: bottom NEEDLE match".to_string();
        {
            let ed = ws.active_editor_mut().unwrap();
            ed.insert(0, &lines.join("\n"));
            ed.cursor = 0;
            ed.scroll_row = 0;
        }

        let query = zee_core::search::SearchQuery {
            pattern: "NEEDLE".to_string(),
            flags: zee_core::search::SearchFlags::default(),
        };

        // 1. Initial search jumps to line 19 and scrolls it into the actual viewport
        assert_eq!(ws.run_search(&query), 3);
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 19);
            assert_eq!(ed.current_match_idx, Some(0));
            assert!(
                ed.scroll_row <= line && line < ed.scroll_row + vis_lines,
                "Match on line 19 must be visible inside [{}..{}), scroll_row={}",
                ed.scroll_row, ed.scroll_row + vis_lines, ed.scroll_row
            );
        }

        // 2. Next -> line 100, auto-scrolled into viewport
        assert_eq!(ws.search_next(), Some(1));
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 100);
            assert!(ed.scroll_row <= line && line < ed.scroll_row + vis_lines);
        }

        // 3. Next -> line 180, auto-scrolled into viewport
        assert_eq!(ws.search_next(), Some(2));
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 180);
            assert!(ed.scroll_row <= line && line < ed.scroll_row + vis_lines);
        }

        // 4. Next wraps back to line 19 -> scrolls back up into viewport
        assert_eq!(ws.search_next(), Some(0));
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 19);
            assert!(ed.scroll_row <= line && line < ed.scroll_row + vis_lines);
        }

        // 5. Prev wraps to line 180 -> scrolls down into viewport
        assert_eq!(ws.search_prev(), Some(2));
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 180);
            assert!(ed.scroll_row <= line && line < ed.scroll_row + vis_lines);
        }

        // 6. Horizontal scroll on long ASCII & CJK lines (word_wrap = false)
        {
            let ed = ws.active_editor_mut().unwrap();
            let len = ed.rope.len_chars();
            ed.delete(0..len);
            let long_ascii = format!("{}FAR_RIGHT_MATCH", "x".repeat(vis_cols + 40));
            let long_cjk = format!("{}日本語ターゲット", "あ".repeat(vis_cols));
            ed.insert(0, &format!("{}\n{}\n", long_ascii, long_cjk));
            ed.cursor = 0;
            ed.scroll_row = 0;
            ed.scroll_col = 0;
        }
        let q_ascii = zee_core::search::SearchQuery {
            pattern: "FAR_RIGHT_MATCH".to_string(),
            flags: zee_core::search::SearchFlags::default(),
        };
        assert_eq!(ws.run_search(&q_ascii), 1);
        {
            let ed = ws.active_editor().unwrap();
            let start_col = vis_cols + 40;
            let end_col = start_col + "FAR_RIGHT_MATCH".len();
            assert!(ed.scroll_col <= start_col && end_col <= ed.scroll_col + vis_cols,
                "Horizontal match {}..{} must fit inside [{}..{})",
                start_col, end_col, ed.scroll_col, ed.scroll_col + vis_cols);
        }

        let q_cjk = zee_core::search::SearchQuery {
            pattern: "日本語ターゲット".to_string(),
            flags: zee_core::search::SearchFlags::default(),
        };
        assert_eq!(ws.run_search(&q_cjk), 1);
        {
            let ed = ws.active_editor().unwrap();
            let start_vcol = vis_cols * 2;
            let end_vcol = start_vcol + "日本語ターゲット".chars().count() * 2;
            assert!(ed.scroll_col <= start_vcol && end_vcol <= ed.scroll_col + vis_cols,
                "CJK horizontal match visual cols {}..{} must fit inside [{}..{})",
                start_vcol, end_vcol, ed.scroll_col, ed.scroll_col + vis_cols);
        }

        // 7. Word wrap enabled: search match pushed below viewport by wrapped lines must auto-scroll
        ws.config.word_wrap = true;
        {
            let ed = ws.active_editor_mut().unwrap();
            let len = ed.rope.len_chars();
            ed.delete(0..len);
            let mut wrapped = Vec::new();
            for i in 0..8 {
                wrapped.push(format!("W{:02} {}", i, "z".repeat(vis_cols * 4)));
            }
            wrapped.push("WRAPPED_TARGET".to_string());
            ed.insert(0, &wrapped.join("\n"));
            ed.cursor = 0;
            ed.scroll_row = 0;
        }
        let q_wrap = zee_core::search::SearchQuery {
            pattern: "WRAPPED_TARGET".to_string(),
            flags: zee_core::search::SearchFlags::default(),
        };
        assert_eq!(ws.run_search(&q_wrap), 1);
        {
            let ed = ws.active_editor().unwrap();
            let m = ws.viewport_metrics;
            assert_eq!(ed.scroll_col, 0);
            assert!(ed.scroll_row > 0, "Word-wrapped match must advance scroll_row");
            let mut vrows = 0;
            for l in ed.scroll_row..8 {
                vrows += ed.wrap_line_px(l, m.wrap_width_px, m.ascii_width_px, m.cjk_width_px, ws.config.tab_size).len().max(1);
            }
            assert!(vrows < m.visible_lines, "Match at line 8 must appear within visible_lines={}, got vrow={}", m.visible_lines, vrows);
        }
    }

    #[test]
    fn test_gui_replace_replace_all_and_vi_search_substitute_auto_scroll() {
        let mut config = Config::default();
        config.word_wrap = false;
        config.line_height = 20.0;
        let mut ws = Workspace::new(config);
        ws.sidebar_visible = false;
        ws.find_panel_visible = true;
        ws.find_panel_replace_mode = true;
        ws.sync_font_metrics(8.0, 16.0);
        ws.sync_viewport_from_window_size(640.0, 420.0);
        let vis_lines = ws.viewport_metrics.visible_lines;

        let mut lines: Vec<String> = (0..200).map(|i| format!("Row {:03}: filler", i)).collect();
        lines[10] = "Row 010: OLD_TOKEN first".to_string();
        lines[80] = "Row 080: OLD_TOKEN second".to_string();
        lines[160] = "Row 160: OLD_TOKEN third".to_string();
        {
            let ed = ws.active_editor_mut().unwrap();
            ed.insert(0, &lines.join("\n"));
            // Position cursor at line 75 so initial search picks match on line 80 (index 1)
            ed.cursor = ed.line_col_to_char(75, 0);
            ed.scroll_row = 70;
        }

        let query = zee_core::search::SearchQuery {
            pattern: "OLD_TOKEN".to_string(),
            flags: zee_core::search::SearchFlags::default(),
        };

        assert_eq!(ws.run_search(&query), 3);
        assert_eq!(ws.active_editor().unwrap().current_match_idx, Some(1));
        assert_eq!(ws.active_editor().unwrap().char_to_line_col(ws.active_editor().unwrap().cursor).0, 80);

        // 1. Replace current (line 80) -> must advance to line 160 (NOT jump back to line 10) and auto-scroll
        assert!(ws.replace_current(&query, "NEW_TOKEN"));
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 160, "Replace must advance to next match at line 160");
            assert!(ed.scroll_row <= 160 && 160 < ed.scroll_row + vis_lines,
                "Next match on line 160 must be scrolled into viewport");
            assert!(ed.rope.line(80).to_string().contains("NEW_TOKEN"));
        }

        // 2. Replace current (line 160) -> wraps to remaining match on line 10 and scrolls up
        assert!(ws.replace_current(&query, "NEW_TOKEN"));
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 10, "Replace must wrap to remaining match at line 10");
            assert!(ed.scroll_row <= 10 && 10 < ed.scroll_row + vis_lines);
        }

        // 3. Replace final match (line 10) -> 0 matches remain, replaced position stays visible
        ws.active_editor_mut().unwrap().scroll_row = 150; // simulate user scrolled away before clicking Replace
        assert!(ws.replace_current(&query, "NEW_TOKEN"));
        {
            let ed = ws.active_editor().unwrap();
            assert!(ed.find_results.is_empty());
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 10);
            assert!(ed.scroll_row <= 10 && 10 < ed.scroll_row + vis_lines,
                "Final replacement position must be scrolled into viewport even when 0 matches remain");
        }

        // 4. Replacement text containing the search query ("foo" -> "foobar") must advance without looping
        {
            let ed = ws.active_editor_mut().unwrap();
            let len = ed.rope.len_chars();
            ed.delete(0..len);
            let mut l: Vec<String> = (0..120).map(|i| format!("L{:03}", i)).collect();
            l[5] = "L005 foo".to_string();
            l[95] = "L095 foo".to_string();
            ed.insert(0, &l.join("\n"));
            ed.cursor = 0;
            ed.scroll_row = 0;
        }
        let q_foo = zee_core::search::SearchQuery {
            pattern: "foo".to_string(),
            flags: zee_core::search::SearchFlags::default(),
        };
        assert_eq!(ws.run_search(&q_foo), 2);
        assert!(ws.replace_current(&q_foo, "foobar"));
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 95, "Replacing 'foo' with 'foobar' must advance to line 95");
            assert!(ed.scroll_row <= 95 && 95 < ed.scroll_row + vis_lines);
        }

        // 5. Replace All offscreen + shrinking document must keep viewport valid and visible
        {
            let ed = ws.active_editor_mut().unwrap();
            let len = ed.rope.len_chars();
            ed.delete(0..len);
            let mut l: Vec<String> = (0..150).map(|i| format!("Item {:03}", i)).collect();
            l[140] = "Item 140: ZZZ".to_string();
            ed.insert(0, &l.join("\n"));
            ed.cursor = 0;
            ed.scroll_row = 0;
        }
        let q_zzz = zee_core::search::SearchQuery {
            pattern: "ZZZ".to_string(),
            flags: zee_core::search::SearchFlags::default(),
        };
        assert_eq!(ws.replace_all(&q_zzz, "AAA"), 1);
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 140);
            assert!(ed.scroll_row <= 140 && 140 < ed.scroll_row + vis_lines,
                "Replace All must scroll to replaced position on line 140");
        }

        // Replace All that deletes many lines using regex must clamp scroll_row within new line count
        {
            let ed = ws.active_editor_mut().unwrap();
            ed.scroll_row = 130;
        }
        let q_multiline = zee_core::search::SearchQuery {
            pattern: r"Item \d+.*\n?".to_string(),
            flags: zee_core::search::SearchFlags {
                match_case: true,
                whole_word: false,
                use_regex: true,
            },
        };
        assert!(ws.replace_all(&q_multiline, "") > 0);
        {
            let ed = ws.active_editor().unwrap();
            assert!(ed.scroll_row < ed.line_count(),
                "scroll_row={} must be clamped below line_count={}", ed.scroll_row, ed.line_count());
        }

        // 6. Vi `*`, `#`, and `:s///` must auto-scroll to matched / substituted offscreen lines
        {
            let ed = ws.active_editor_mut().unwrap();
            let len = ed.rope.len_chars();
            ed.delete(0..len);
            let mut l: Vec<String> = (0..180).map(|i| format!("line_{:03} plain", i)).collect();
            l[2] = "line_002 alpha_word".to_string();
            l[150] = "line_150 alpha_word".to_string();
            ed.insert(0, &l.join("\n"));
            ed.cursor = ed.line_col_to_char(2, 10); // on "alpha_word"
            ed.scroll_row = 0;
        }
        ws.vi_search_word_at_cursor(true);
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 150);
            assert!(ed.scroll_row <= 150 && 150 < ed.scroll_row + vis_lines,
                "Vi '*' search must auto-scroll to line 150");
        }
        ws.vi_search_word_at_cursor(false);
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 2);
            assert!(ed.scroll_row <= 2 && 2 < ed.scroll_row + vis_lines,
                "Vi '#' search must auto-scroll back to line 2");
        }

        // Vi `:151,151s/alpha_word/beta_word/` (1-based line 151 = 0-based line 150) while viewing line 2 -> scrolls to line 150
        let count = ws
            .vi_substitute_range(zee_core::ExRange::LineRange(151, 151), "alpha_word", "beta_word", true, false)
            .unwrap();
        assert_eq!(count, 1);
        {
            let ed = ws.active_editor().unwrap();
            let (line, _) = ed.char_to_line_col(ed.cursor);
            assert_eq!(line, 150);
            assert!(ed.scroll_row <= line && line < ed.scroll_row + vis_lines);
        }
    }

    #[test]
    fn test_gui_find_panel_and_editor_view_scroll_wiring_guard() {
        let find_panel_src = include_str!("widgets/find_panel.rs").replace("\r\n", "\n");
        assert!(
            !find_panel_src.contains("self.workspace.update(cx, |w, _|"),
            "FindPanel must notify workspace (|w, cx| ... cx.notify()) on every search/replace update so EditorView repaints immediately"
        );
        for required in [
            "w.sync_viewport_from_window_size(",
            "w.run_search_in_range(&query, scope)",
            "w.search_next()",
            "w.search_prev()",
            "w.replace_current_in_range(&query, &replace_text, scope.as_mut())",
            "w.replace_all_in_range(&query, &replace_text, scope.as_mut())",
        ] {
            assert!(
                find_panel_src.contains(required),
                "FindPanel must delegate to `{}` for viewport-aware auto-scroll",
                required
            );
        }

        let editor_view_src = include_str!("widgets/editor_view.rs").replace("\r\n", "\n");
        for required in [
            "w.search_next();",
            "w.search_prev();",
            "w.vi_search_word_at_cursor(true);",
            "w.vi_search_word_at_cursor(false);",
            "w.vi_substitute_range(",
        ] {
            assert!(
                editor_view_src.contains(required),
                "EditorView must delegate Vi search/substitute to `{}` so matches auto-scroll into view",
                required
            );
        }
    }

    #[test]
    fn test_linux_gui_compatibility_guards() {
        let gui_cargo = include_str!("../Cargo.toml").replace("\r\n", "\n");
        assert!(
            gui_cargo.contains("[target.'cfg(windows)'.build-dependencies]"),
            "Windows-only winres build dependency must be scoped to cfg(windows) so Linux/macOS builds stay clean"
        );
        assert!(
            !gui_cargo.contains("[build-dependencies]\nwinres"),
            "winres must not be an unconditional [build-dependencies] entry"
        );

        let window_view_src = include_str!("window_view.rs").replace("\r\n", "\n");
        assert!(
            window_view_src.contains(r#"self.render_menu_item(self.i18n.get("menu.edit.replace").to_string(), Some("Ctrl+R"), false, false, Replace {}"#),
            "Non-macOS Edit menu Replace shortcut label must match the actual ctrl-r keybinding"
        );
    }

    #[test]
    fn test_gui_save_defaults_off_markdown_skipped_and_go_formatted_when_enabled() {
        let temp_dir = std::env::temp_dir().join(format!("zee_gui_save_cleanup_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let md_path = temp_dir.join("memo.md");
        let go_path = temp_dir.join("main.go");
        std::fs::write(&md_path, "").unwrap();
        std::fs::write(&go_path, "").unwrap();

        // 1. Default config has save formatting OFF -> neither .md nor .go is modified on save
        let mut ws = Workspace::new(Config::default());
        assert!(!ws.config.trim_trailing_whitespace);
        assert!(!ws.config.ensure_final_newline);

        let mut go_ed = Editor::from_file(&go_path).unwrap();
        go_ed.insert(0, "package main   \nfunc main() {} ");
        ws.add_editor(go_ed);
        ws.save_active_editor().unwrap();
        assert_eq!(
            std::fs::read_to_string(&go_path).unwrap(),
            "package main   \nfunc main() {} ",
            "Default config must preserve exact bytes on save"
        );

        // 2. Opt-in ON: .go file is trimmed & newline-terminated while keeping cursor on the same line
        ws.config.trim_trailing_whitespace = true;
        ws.config.ensure_final_newline = true;
        let line_before = ws.active_editor().unwrap().char_to_line_col(ws.active_editor().unwrap().cursor).0;
        ws.save_active_editor().unwrap();
        assert_eq!(
            std::fs::read_to_string(&go_path).unwrap(),
            "package main\nfunc main() {}\n"
        );
        let line_after = ws.active_editor().unwrap().char_to_line_col(ws.active_editor().unwrap().cursor).0;
        assert_eq!(line_after, line_before, "Saving .go with cleanup ON must not move cursor to next line");

        // 3. Even with opt-in ON, Markdown files must NEVER be auto-formatted on save
        let mut md_ed = Editor::from_file(&md_path).unwrap();
        let md_content = "- aaaa\n- bbbb \n- ";
        md_ed.insert(0, md_content);
        let md_cursor_before = md_ed.cursor;
        ws.add_editor(md_ed);
        ws.save_active_editor().unwrap();
        assert_eq!(
            std::fs::read_to_string(&md_path).unwrap(),
            md_content,
            "Markdown file must keep '- ' and trailing spaces even when cleanup options are enabled"
        );
        assert_eq!(ws.active_editor().unwrap().cursor, md_cursor_before);

        // 3b. Untitled plain-text buffer saved via Save As to `untitled_memo.md` for the very first time
        //     must ALSO skip auto-formatting even when both options are ON
        let untitled_md_path = temp_dir.join("untitled_memo.md");
        ws.new_tab();
        {
            let ed = ws.active_editor_mut().unwrap();
            assert!(ed.path.is_none());
            assert!(ed.syntax_highlighter.is_none());
            ed.insert(0, md_content);
        }
        let untitled_md_cursor_before = ws.active_editor().unwrap().cursor;
        ws.save_as_active_editor(&untitled_md_path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&untitled_md_path).unwrap().replace("\r\n", "\n"),
            md_content,
            "First Save As from untitled plain text to .md must preserve '- ' and trailing spaces without newline"
        );
        assert_eq!(ws.active_editor().unwrap().rope.to_string(), md_content);
        assert_eq!(ws.active_editor().unwrap().cursor, untitled_md_cursor_before);

        // 3c. Untitled plain-text buffer saved via Save As to `new_main.go` with cleanup ON formats and keeps cursor line
        let untitled_go_path = temp_dir.join("new_main.go");
        ws.new_tab();
        {
            let ed = ws.active_editor_mut().unwrap();
            assert_eq!(ed.line_ending, zee_core::LineEnding::os_default());
            ed.insert(0, "package main   \nfunc main() {} ");
        }
        let go_line_before = ws.active_editor().unwrap().char_to_line_col(ws.active_editor().unwrap().cursor).0;
        ws.save_as_active_editor(&untitled_go_path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&untitled_go_path).unwrap().replace("\r\n", "\n"),
            "package main\nfunc main() {}\n"
        );
        assert_eq!(
            ws.active_editor().unwrap().char_to_line_col(ws.active_editor().unwrap().cursor).0,
            go_line_before
        );

        // 4. UI guard: GUI Settings dialog exposes toggles for both save cleanup options
        let dialog_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");
        assert!(dialog_src.contains("menu.file.trim_trailing_whitespace"));
        assert!(dialog_src.contains("menu.file.ensure_final_newline"));
        assert!(dialog_src.contains("dialog.settings.save_cleanup_markdown_note"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_async_save_pipeline_tab_switch_close_and_concurrent_edit() {
        let temp_dir = std::env::temp_dir().join(format!(
            "zee_test_gui_async_save_races_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let mut config = Config::default();
        config.trim_trailing_whitespace = true;
        config.ensure_final_newline = true;
        let mut ws = Workspace::new(config);

        // 1. Tab A prepared for async save; user switches to Tab B while disk write is in flight.
        //    Completion must mark Tab A clean by editor_id and leave Tab B dirty.
        let path_a = temp_dir.join("tab_a.txt");
        let path_b = temp_dir.join("tab_b.txt");
        std::fs::write(&path_a, "initial a").unwrap();
        std::fs::write(&path_b, "initial b").unwrap();

        ws.add_editor(Editor::from_file(&path_a).unwrap());
        ws.add_editor(Editor::from_file(&path_b).unwrap());
        // Switch back to Tab A and edit it
        let idx_a = ws.find_editor_by_path(&path_a).unwrap();
        ws.active_editor_index = idx_a;
        ws.active_editor_mut().unwrap().insert(0, "edited ");
        // Also edit Tab B so it's dirty
        let idx_b = ws.find_editor_by_path(&path_b).unwrap();
        ws.editors[idx_b].insert(0, "unsaved ");
        assert!(ws.editors[idx_a].is_modified());
        assert!(ws.editors[idx_b].is_modified());

        let (id_a, payload_a) = ws.prepare_active_editor_save_payload(None).unwrap();
        // Switch active tab to B and open a brand new tab before A's write finishes
        ws.active_editor_index = idx_b;
        ws.new_tab();

        Editor::write_save_payload_to_disk(&payload_a).unwrap();
        let applied = ws.complete_editor_save(
            id_a,
            payload_a.target_path.clone(),
            payload_a.snapshot_undo_len,
            payload_a.snapshot_fingerprint,
            None,
        );
        assert!(applied, "complete_editor_save must find Tab A by unique id even after tab switch");
        assert!(!ws.editor_by_id(id_a).unwrap().is_modified(), "Tab A must be marked clean");
        assert!(ws.editors[idx_b].is_modified(), "Tab B must remain dirty");

        // 2. Closing a tab while its background save is in flight must be handled safely without panic
        let path_c = temp_dir.join("tab_c.txt");
        ws.new_tab();
        ws.active_editor_mut().unwrap().insert(0, "closing soon");
        let (id_c, payload_c) = ws.prepare_active_editor_save_payload(Some(path_c.clone())).unwrap();
        ws.close_active_editor();
        Editor::write_save_payload_to_disk(&payload_c).unwrap();
        let applied_closed = ws.complete_editor_save(
            id_c,
            payload_c.target_path,
            payload_c.snapshot_undo_len,
            payload_c.snapshot_fingerprint,
            None,
        );
        assert!(!applied_closed, "Closed tab completion must return false without panicking");

        // 3. Concurrent edit during background write keeps tab dirty
        let path_d = temp_dir.join("tab_d.txt");
        ws.new_tab();
        ws.active_editor_mut().unwrap().insert(0, "before io");
        let (id_d, payload_d) = ws.prepare_active_editor_save_payload(Some(path_d.clone())).unwrap();
        let len_d = ws.editor_by_id(id_d).unwrap().rope.len_chars();
        ws.editor_by_id_mut(id_d).unwrap().insert(len_d, " + typed during io");
        Editor::write_save_payload_to_disk(&payload_d).unwrap();
        assert!(ws.complete_editor_save(
            id_d,
            payload_d.target_path,
            payload_d.snapshot_undo_len,
            payload_d.snapshot_fingerprint,
            None,
        ));
        assert!(
            ws.editor_by_id(id_d).unwrap().is_modified(),
            "Concurrent edit during async write must keep tab dirty"
        );

        // 4. First-time Save As from untitled to memo.md via async pipeline skips Markdown cleanup
        //    AND attaches Markdown syntax highlighter computed on background thread
        let md_path = temp_dir.join("async_memo.md");
        let md_text = "- first\n- second \n- ";
        ws.new_tab();
        ws.active_editor_mut().unwrap().insert(0, md_text);
        let (id_md, payload_md) = ws.prepare_active_editor_save_payload(Some(md_path.clone())).unwrap();
        assert!(payload_md.needs_syntax_detection);
        Editor::write_save_payload_to_disk(&payload_md).unwrap();
        let md_syntax = Editor::detect_syntax(&payload_md.target_path);
        assert!(md_syntax.is_some(), "Background syntax detection must resolve Markdown highlighter");
        assert!(ws.complete_editor_save(
            id_md,
            payload_md.target_path,
            payload_md.snapshot_undo_len,
            payload_md.snapshot_fingerprint,
            md_syntax,
        ));
        assert_eq!(
            std::fs::read_to_string(&md_path).unwrap().replace("\r\n", "\n"),
            md_text
        );
        let md_editor = ws.editor_by_id(id_md).unwrap();
        assert_eq!(md_editor.line_ending, zee_core::LineEnding::os_default());
        assert!(!md_editor.is_modified());
        assert!(md_editor.is_markdown(), "Saved untitled .md must now have Markdown syntax active");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_vcs_status_cache_state_machine() {
        use crate::window_view::VcsStatusCache;
        use zee_core::vcs::{VcsCommitItem, VcsStatus};

        let root1 = PathBuf::from("/tmp/repo1");
        let root2 = PathBuf::from("/tmp/repo2");

        let key1 = (root1.clone(), 0usize);
        let key1_reloaded = (root1.clone(), 1usize);
        let key2 = (root2.clone(), 0usize);

        let mut cache = VcsStatusCache::default();

        // 1. Cold cache: returns default and requests refresh
        assert_eq!(cache.status_for(&key1), VcsStatus::default());
        assert!(cache.needs_refresh(&key1));

        // 2. Deduplication while in-flight
        let gen1 = cache.begin_refresh(key1.clone());
        assert!(!cache.needs_refresh(&key1), "Same key must not spawn duplicate background VCS queries");

        // 3. Applying result updates cache and reports change = true
        let repo_status = VcsStatus {
            is_repo: true,
            branch: "main".to_string(),
            commits: vec![VcsCommitItem {
                hash: "abc1234".to_string(),
                author: "Tester".to_string(),
                time_ago: "1 min ago".to_string(),
                message: "Initial".to_string(),
            }],
            ..Default::default()
        };
        assert_eq!(
            cache.apply_result(key1.clone(), gen1, repo_status.clone()),
            Some(true)
        );
        assert_eq!(cache.status_for(&key1), repo_status);
        assert!(!cache.needs_refresh(&key1));

        // 4. Reloading plugins bumps plugins_version so refresh is triggered
        assert!(cache.needs_refresh(&key1_reloaded));

        // 5. Out-of-order stale response is ignored if a newer key started refreshing
        let gen_old = cache.begin_refresh(key1_reloaded.clone());
        let gen_new = cache.begin_refresh(key2.clone());
        assert_eq!(
            cache.apply_result(key1_reloaded.clone(), gen_old, repo_status.clone()),
            None,
            "Stale result for superseded key must be discarded"
        );
        assert_eq!(
            cache.apply_result(key2.clone(), gen_new, VcsStatus::default()),
            Some(false),
            "Unchanged default status must be accepted without reporting spurious change"
        );
        assert!(!cache.needs_refresh(&key2));

        // 6. Explicit invalidation bumps generation so older in-flight responses are ignored
        let gen_stale = cache.begin_refresh(key1.clone());
        cache.invalidate();
        assert!(cache.needs_refresh(&key1));
        assert_eq!(
            cache.apply_result(key1.clone(), gen_stale, repo_status),
            None,
            "Pre-invalidation result must be rejected after invalidate()"
        );
    }

    #[test]
    fn test_resolve_save_prompt_defaults() {
        use crate::window_view::resolve_save_prompt_defaults;

        let temp_dir = std::env::temp_dir().join(format!(
            "zee_test_save_prompt_defaults_{}",
            std::process::id()
        ));
        let sub_dir = temp_dir.join("nested");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&sub_dir).unwrap();

        let existing_file = sub_dir.join("memo.md");
        std::fs::write(&existing_file, "# hi").unwrap();

        // 1. Existing file uses its parent dir + filename
        let (dir, name) = resolve_save_prompt_defaults(Some(&existing_file), None, &temp_dir, true);
        assert_eq!(dir, sub_dir);
        assert_eq!(name.as_deref(), Some("memo.md"));

        // 2. Untitled buffer uses workspace root + default untitled.txt (or active syntax extension)
        let (dir, name) = resolve_save_prompt_defaults(None, None, &temp_dir, true);
        assert_eq!(dir, temp_dir);
        assert_eq!(name.as_deref(), Some("untitled.txt"));

        let md_def = zee_core::syntax::SyntaxDefinition::find_by_name("Markdown").expect("Markdown syntax");
        let md_hl = zee_core::syntax::SyntaxHighlighter::new(md_def).expect("Markdown highlighter");
        let (dir, name) = resolve_save_prompt_defaults(None, Some(&md_hl), &temp_dir, true);
        assert_eq!(dir, temp_dir);
        assert_eq!(name.as_deref(), Some("untitled.md"));

        // 3. Non-existent parent directory falls back to valid workspace root
        let ghost_file = temp_dir.join("does_not_exist_dir").join("draft.txt");
        let (dir, name) = resolve_save_prompt_defaults(Some(&ghost_file), None, &temp_dir, true);
        assert_eq!(dir, temp_dir);
        assert_eq!(name.as_deref(), Some("draft.txt"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_gui_save_and_menu_main_thread_non_blocking_regression_guard() {
        let src = include_str!("window_view.rs").replace("\r\n", "\n");

        // 1. Save / Save As must use GPUI's native prompt_for_new_path + reentrancy guard,
        //    never rfd::AsyncFileDialog (which risks macOS modal sheet deadlocks/beachballs).
        let prompt_fn_start = src
            .find("fn prompt_and_save_as(")
            .expect("prompt_and_save_as must exist");
        let save_section_end = src
            .find("fn handle_close_tab(")
            .expect("handle_close_tab must exist after handle_save_as");
        let save_section = &src[prompt_fn_start..save_section_end];
        assert!(
            save_section.contains("self.save_dialog_in_flight"),
            "Save dialog must guard against overlapping invocations"
        );
        assert!(
            save_section.contains("cx.prompt_for_new_path("),
            "Save / Save As must use GPUI native cx.prompt_for_new_path"
        );
        assert!(
            !save_section.contains("rfd::AsyncFileDialog"),
            "Save / Save As must NOT use rfd::AsyncFileDialog"
        );
        assert!(
            !save_section.contains("save_active_editor") && !save_section.contains("save_as_active_editor"),
            "GUI save handlers must NOT perform synchronous save_active_editor / save_as_active_editor on the UI thread"
        );

        // 2. DialogEvent::Save must also use two-phase async save rather than synchronous save_active_editor
        let dialog_save_start = src
            .find("DialogEvent::Save(intent)")
            .expect("DialogEvent::Save must exist");
        let dialog_dont_save_start = src
            .find("DialogEvent::DontSave(intent)")
            .expect("DialogEvent::DontSave must exist");
        let dialog_save_section = &src[dialog_save_start..dialog_dont_save_start];
        assert!(
            (dialog_save_section.contains("prepare_active_editor_save_payload")
                || dialog_save_section.contains("prepare_editor_save_payload_by_id"))
                && dialog_save_section.contains("write_save_payload_to_disk"),
            "DialogEvent::Save must use two-phase async save on background_executor"
        );
        assert!(
            !dialog_save_section.contains("save_active_editor"),
            "DialogEvent::Save must NOT call synchronous save_active_editor on UI thread"
        );

        // 3. update_native_menus must NEVER run synchronous VCS subprocesses on the UI thread;
        //    it delegates to schedule_vcs_refresh on cx.background_executor().
        let update_menus_start = src
            .find("fn update_native_menus(")
            .expect("update_native_menus must exist");
        let toggle_ln_start = src
            .find("fn handle_toggle_line_numbers(")
            .expect("handle_toggle_line_numbers must exist");
        let update_menus_section = &src[update_menus_start..toggle_ln_start];
        assert!(
            update_menus_section.contains("self.schedule_vcs_refresh(cx)"),
            "update_native_menus must schedule background VCS refresh via schedule_vcs_refresh"
        );
    }

    #[test]
    fn test_gui_set_active_syntax_switches_highlighter_and_preserves_plain_text() {
        let mut ws = Workspace::new(Config::default());
        {
            let ed = ws.active_editor_mut().unwrap();
            ed.insert(0, "public async Task Run() {}\n");
            ed.path = Some(PathBuf::from("Program.cs"));
        }

        // 1. Switch to C# and verify highlighter attaches and tokenizes C# keywords
        assert!(ws.set_active_syntax("C#"));
        {
            let ed = ws.active_editor_mut().unwrap();
            assert_eq!(
                ed.syntax_highlighter.as_ref().map(|h| h.def.meta.name.as_str()),
                Some("C#")
            );
            let tokens = ed.highlight_line(0);
            assert!(
                tokens.iter().any(|t| t.token == zee_core::syntax::TokenType::Keyword),
                "C# syntax must highlight C# keywords"
            );
        }

        // 2. Case-insensitive switch to another newly added syntax (e.g. PowerShell)
        assert!(ws.set_active_syntax("powershell"));
        assert_eq!(
            ws.active_editor()
                .and_then(|e| e.syntax_highlighter.as_ref())
                .map(|h| h.def.meta.name.as_str()),
            Some("PowerShell")
        );

        // 3. Switch to Plain Text: clears highlight tokens AND preserves explicit choice on save
        assert!(ws.set_active_syntax("Plain Text"));
        {
            let ed = ws.active_editor_mut().unwrap();
            assert_eq!(
                ed.syntax_highlighter.as_ref().map(|h| h.def.meta.name.as_str()),
                Some("Plain Text")
            );
            assert!(
                ed.highlight_line(0).is_empty(),
                "Plain Text must produce zero syntax highlight tokens"
            );
            let payload = ed.prepare_save_payload(PathBuf::from("Program.cs"), false, false);
            assert!(
                !payload.needs_syntax_detection,
                "Explicitly selecting Plain Text must not be overwritten by auto-detection on save"
            );
        }

        // 4. Unknown syntax leaves current highlighter intact and returns false
        assert!(!ws.set_active_syntax("NoSuchLanguageXYZ"));
        assert_eq!(
            ws.active_editor()
                .and_then(|e| e.syntax_highlighter.as_ref())
                .map(|h| h.def.meta.name.as_str()),
            Some("Plain Text")
        );

        // 5. No open editors returns false safely
        ws.editors.clear();
        assert!(!ws.set_active_syntax("C#"));
    }

    #[test]
    fn test_gui_syntax_menu_dynamic_all_builtins_and_wired_across_platforms() {
        // 1. macOS native View -> Syntax submenu must list ALL 33 built-in syntaxes dynamically
        //    (including C# and all other newly added syntaxes), pin Plain Text first with a
        //    separator, show checkmark on active syntax, and disable when no editor is open.
        #[cfg(target_os = "macos")]
        {
            use zee_core::i18n::I18n;
            let i18n = I18n::load("en");
            let config = Config::default();

            let ctx = crate::app::MenuContext {
                has_active_editor: true,
                has_active_file: true,
                can_undo: false,
                can_redo: false,
                has_selection: false,
                active_syntax: Some("C#".to_string()),
            };
            let menus = crate::app::build_native_menus(&i18n, &config, None, Some(&ctx));
            let view_menu = menus
                .iter()
                .find(|m| m.name.as_ref() == "View")
                .expect("View menu must exist");
            let syntax_submenu = view_menu
                .items
                .iter()
                .find_map(|item| match item {
                    gpui::MenuItem::Submenu(sub) if sub.name.as_ref() == "Syntax" => Some(sub),
                    _ => None,
                })
                .expect("View -> Syntax submenu must exist");

            // First entry must be Plain Text followed by a separator
            match &syntax_submenu.items[0] {
                gpui::MenuItem::Action { name, disabled, .. } => {
                    assert_eq!(name.as_ref(), "Plain Text");
                    assert!(!*disabled);
                }
                _ => panic!("Expected Plain Text action first in Syntax submenu"),
            }
            assert!(
                matches!(syntax_submenu.items[1], gpui::MenuItem::Separator),
                "Expected separator after Plain Text in Syntax submenu"
            );

            // Verify every single menu item carries a valid SetSyntax action (never containing
            // the "✓ " display prefix) and round-trips through Workspace::set_active_syntax().
            let mut roundtrip_ws = Workspace::new(Config::default());
            let mut action_labels: Vec<String> = Vec::new();
            for item in &syntax_submenu.items {
                if let gpui::MenuItem::Action { name, action, .. } = item {
                    let label = name.to_string();
                    let expected_syntax_name = label.strip_prefix("✓ ").unwrap_or(&label);
                    let set_syntax = action
                        .as_any()
                        .downcast_ref::<crate::app::SetSyntax>()
                        .unwrap_or_else(|| {
                            panic!(
                                "Syntax menu item '{}' must dispatch SetSyntax, got '{}'",
                                label,
                                action.name()
                            )
                        });
                    assert_eq!(
                        set_syntax.name, expected_syntax_name,
                        "SetSyntax action payload for '{}' must not include checkmark prefix",
                        label
                    );
                    assert!(
                        roundtrip_ws.set_active_syntax(&set_syntax.name),
                        "Workspace::set_active_syntax must succeed for menu item '{}'",
                        set_syntax.name
                    );
                    assert_eq!(
                        roundtrip_ws
                            .active_editor()
                            .and_then(|e| e.syntax_highlighter.as_ref())
                            .map(|h| h.def.meta.name.as_str()),
                        Some(set_syntax.name.as_str()),
                        "Active editor highlighter must match selected menu item '{}'",
                        set_syntax.name
                    );
                    action_labels.push(label);
                }
            }

            // Every built-in syntax must be present (with or without checkmark prefix)
            for def in zee_core::syntax::SyntaxDefinition::builtins_cached() {
                let expected_checked = format!("✓ {}", def.meta.name);
                assert!(
                    action_labels.iter().any(|l| l == &def.meta.name || l == &expected_checked),
                    "macOS View -> Syntax menu is missing built-in syntax '{}'",
                    def.meta.name
                );
            }
            assert!(
                action_labels.contains(&"✓ C#".to_string()),
                "Active syntax 'C#' must display checkmark in View -> Syntax menu"
            );
            assert_eq!(
                action_labels.iter().filter(|l| l.starts_with("✓ ")).count(),
                1,
                "Exactly one syntax item should be checked"
            );

            // When no editor is active, items must be disabled and unchecked
            let no_editor_ctx = crate::app::MenuContext {
                has_active_editor: false,
                active_syntax: Some("C#".to_string()),
                ..ctx
            };
            let menus_disabled = crate::app::build_native_menus(&i18n, &config, None, Some(&no_editor_ctx));
            let view_disabled = menus_disabled.iter().find(|m| m.name.as_ref() == "View").unwrap();
            let syntax_disabled = view_disabled
                .items
                .iter()
                .find_map(|item| match item {
                    gpui::MenuItem::Submenu(sub) if sub.name.as_ref() == "Syntax" => Some(sub),
                    _ => None,
                })
                .unwrap();
            for item in &syntax_disabled.items {
                if let gpui::MenuItem::Action { name, disabled, .. } = item {
                    assert!(*disabled, "Syntax item '{}' must be disabled when no editor is active", name);
                    assert!(!name.starts_with("✓ "), "Syntax item '{}' must not be checked when no editor is active", name);
                }
            }
        }

        // 2. Cross-platform structural regression guards (macOS, Windows, Linux):
        //    - app.rs must load syntax menu entries dynamically via SyntaxDefinition::menu_names()
        //      and never regress to a hardcoded language list.
        //    - window_view.rs must register on_action(handle_set_syntax), wire handle_set_syntax
        //      to Workspace::set_active_syntax + update_native_menus, pass active_syntax into
        //      MenuContext, and expose SubmenuId::Syntax in Windows/Linux render_view_menu.
        let app_src = include_str!("app.rs");
        assert!(
            app_src.contains("SyntaxDefinition::menu_names()"),
            "app.rs must build macOS View -> Syntax menu dynamically via SyntaxDefinition::menu_names()"
        );
        assert!(
            !app_src.contains("for syntax in [\"Plain Text\""),
            "app.rs must not hardcode a partial syntax list"
        );

        let window_view_src = include_str!("window_view.rs");
        assert!(
            window_view_src.contains(".on_action(cx.listener(Self::handle_set_syntax))"),
            "WindowView must register the SetSyntax GPUI action handler"
        );

        let update_menus_start = window_view_src
            .find("fn update_native_menus(")
            .expect("update_native_menus must exist");
        let toggle_ln_start = window_view_src
            .find("fn handle_toggle_line_numbers(")
            .expect("handle_toggle_line_numbers must exist");
        let update_menus_section = &window_view_src[update_menus_start..toggle_ln_start];
        assert!(
            update_menus_section.contains("active_syntax")
                && update_menus_section.contains("syntax_highlighter"),
            "update_native_menus must populate MenuContext.active_syntax from the active editor"
        );

        let set_syntax_start = window_view_src
            .find("fn handle_set_syntax(")
            .expect("handle_set_syntax must exist");
        let set_lang_start = window_view_src
            .find("fn handle_set_language(")
            .expect("handle_set_language must exist");
        let set_syntax_section = &window_view_src[set_syntax_start..set_lang_start];
        assert!(
            set_syntax_section.contains("set_active_syntax"),
            "handle_set_syntax must delegate to Workspace::set_active_syntax"
        );
        assert!(
            set_syntax_section.contains("self.update_native_menus(cx)"),
            "handle_set_syntax must refresh native menus so the checkmark updates immediately"
        );
        assert!(
            !set_syntax_section.contains("println!"),
            "handle_set_syntax must not be a println! stub"
        );

        let view_menu_start = window_view_src
            .find("fn render_view_menu(")
            .expect("render_view_menu must exist");
        let plugin_sub_start = window_view_src
            .find("fn render_plugin_commands_submenu(")
            .expect("render_plugin_commands_submenu must exist");
        let view_menu_section = &window_view_src[view_menu_start..plugin_sub_start];
        assert!(
            view_menu_section.contains("render_submenu_trigger(SubmenuId::Syntax"),
            "Windows/Linux render_view_menu must expose the SubmenuId::Syntax trigger"
        );
        assert!(
            window_view_src.contains("SubmenuId::Syntax => self.render_syntax_submenu(")
                && window_view_src.contains("fn render_syntax_submenu(")
                && window_view_src.contains("SyntaxDefinition::menu_names()"),
            "Windows/Linux dropdown must dispatch SubmenuId::Syntax to a dynamic scrollable render_syntax_submenu"
        );
    }

    #[test]
    fn test_gui_open_file_or_alert_blocks_binary_and_opens_log() {
        let tmp_dir = std::env::temp_dir().join(format!("zee_gui_binary_alert_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let exe_path = tmp_dir.join("installer.exe");
        std::fs::write(&exe_path, b"MZ\x90\x00").unwrap();
        let dylib_path = tmp_dir.join("libcore.dylib");
        std::fs::write(&dylib_path, &[0xCF, 0xFA, 0xED, 0xFE]).unwrap();
        let elf_path = tmp_dir.join("my_binary");
        std::fs::write(&elf_path, b"\x7FELF\x02\x01\x01\x00").unwrap();
        let log_path = tmp_dir.join("runtime.log");
        std::fs::write(&log_path, "20261204 19:18:22 ERROR failed to connect\n").unwrap();

        let mut ws = Workspace::new(Config::default());
        let i18n_ja = zee_core::i18n::I18n::load("ja");
        let i18n_en = zee_core::i18n::I18n::load("en");

        // 1. Opening .exe refuses and queues localized JA alert without opening any tab
        assert!(!ws.open_file_or_alert(&exe_path, &i18n_ja));
        assert_eq!(ws.editors.len(), 1);
        assert!(ws.editors[0].path.is_none());
        let (title, msg) = ws.take_pending_alert().expect("Alert must be queued for .exe");
        assert_eq!(title, "バイナリファイルは開けません");
        assert!(msg.contains("installer.exe"));
        assert!(ws.take_pending_alert().is_none(), "Alert must be drained once taken");

        // 2. Opening .dylib and extensionless ELF refuse with EN alert
        assert!(!ws.open_file_or_alert(&dylib_path, &i18n_en));
        let (title, msg) = ws.take_pending_alert().expect("Alert must be queued for .dylib");
        assert_eq!(title, "Cannot Open Binary File");
        assert!(msg.contains("libcore.dylib"));

        assert!(!ws.open_file_or_alert(&elf_path, &i18n_en));
        let (title, msg) = ws.take_pending_alert().expect("Alert must be queued for ELF");
        assert_eq!(title, "Cannot Open Binary File");
        assert!(msg.contains("my_binary"));

        // 3. Opening .log succeeds with Log syntax active and no alert queued
        assert!(ws.open_file_or_alert(&log_path, &i18n_en));
        assert!(ws.take_pending_alert().is_none());
        assert_eq!(
            ws.active_editor()
                .and_then(|e| e.syntax_highlighter.as_ref())
                .map(|h| h.def.meta.name.as_str()),
            Some("Log")
        );

        // 4. Structural guard: GUI file-open entry points wire alert display via open_file_or_alert / pending_alert
        let window_view_src = include_str!("window_view.rs");
        let sidebar_src = include_str!("widgets/sidebar_view.rs");
        let dialog_src = include_str!("widgets/dialog.rs");
        let app_src = include_str!("app.rs");
        assert!(window_view_src.contains("take_pending_alert()"));
        assert!(window_view_src.contains("open_file_or_alert("));
        assert!(sidebar_src.contains("open_file_or_alert("));
        assert!(dialog_src.contains("open_file_or_alert("));
        assert!(app_src.contains("open_file_or_alert("));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_windows_linux_file_menu_uses_open_recent_submenu() {
        let window_view_src = include_str!("window_view.rs");

        // 1. render_file_menu must trigger SubmenuId::OpenRecent instead of listing recent files inline
        let file_menu_start = window_view_src
            .find("fn render_file_menu(")
            .expect("render_file_menu must exist");
        let edit_menu_start = window_view_src
            .find("fn render_edit_menu(")
            .expect("render_edit_menu must exist");
        let file_menu_section = &window_view_src[file_menu_start..edit_menu_start];
        assert!(
            file_menu_section.contains("render_submenu_trigger(SubmenuId::OpenRecent"),
            "Windows/Linux render_file_menu must expose Open Recent as a nested submenu trigger"
        );
        assert!(
            !file_menu_section.contains("OpenRecent {"),
            "Windows/Linux render_file_menu must not inline recent files directly in the File menu"
        );

        // 2. Dropdown dispatcher must route SubmenuId::OpenRecent to render_recent_submenu
        assert!(
            window_view_src.contains("SubmenuId::OpenRecent => self.render_recent_submenu("),
            "render_menu_dropdown must dispatch SubmenuId::OpenRecent to render_recent_submenu"
        );

        // 3. render_recent_submenu must handle both empty (menu.file.no_recent) and non-empty
        //    (OpenRecent + menu.file.clear_recent) states, matching macOS native menus.
        let recent_sub_start = window_view_src
            .find("fn render_recent_submenu(")
            .expect("render_recent_submenu must exist");
        let recent_sub_section = &window_view_src[recent_sub_start..file_menu_start];
        assert!(recent_sub_section.contains("menu.file.no_recent"));
        assert!(recent_sub_section.contains("OpenRecent {"));
        assert!(recent_sub_section.contains("menu.file.clear_recent"));
        assert!(
            !recent_sub_section.contains("render_menu_item("),
            "render_recent_submenu must not call render_menu_item (whose hover handler closes the active submenu)"
        );
    }

    #[test]
    fn test_settings_dialog_groups_theme_language_font_in_single_row() {
        let dialog_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");

        let row_start = dialog_src
            .find(".id(\"settings-top-dropdowns-row\")")
            .expect("Settings dialog must group top dropdowns inside settings-top-dropdowns-row");
        let steppers_start = dialog_src[row_start..]
            .find("// Steppers (Font Size, Line Height, UI Size)")
            .map(|offset| row_start + offset)
            .expect("Steppers section must follow settings-top-dropdowns-row");
        let row_section = &dialog_src[row_start..steppers_start];

        // Row must be a horizontal flex container with 3 equal flex_1 columns
        assert!(row_section.contains(".flex()\n                            .gap_3()"));
        assert_eq!(
            row_section.matches(".flex_1()").count(),
            3,
            "Theme, Language, and Font Family must be 3 equal-width flex_1 columns in one row"
        );
        assert!(row_section.contains("dialog.settings.theme"));
        assert!(row_section.contains("dialog.settings.language"));
        assert!(row_section.contains("dialog.settings.font_family"));
        assert!(row_section.contains("settings-theme-dropdown-list"));
        assert!(row_section.contains("settings-language-dropdown-list"));
        assert!(row_section.contains("settings-font-dropdown-list"));
    }

    #[test]
    fn test_gui_file_menus_omit_settings_only_items() {
        // Export/Import and save-time cleanup toggles live in the Settings dialog, so the GUI
        // File menus on macOS and Windows/Linux must not duplicate those entries.
        let app_src = include_str!("app.rs");
        for key in [
            "menu.file.export_config",
            "menu.file.import_config",
            "menu.file.trim_trailing_whitespace",
            "menu.file.ensure_final_newline",
        ] {
            assert!(
                !app_src.contains(key),
                "macOS native File menu must not duplicate settings-only item {}",
                key
            );
        }

        let window_view_src = include_str!("window_view.rs");
        for key in [
            "menu.file.export_config",
            "menu.file.import_config",
            "menu.file.trim_trailing_whitespace",
            "menu.file.ensure_final_newline",
        ] {
            assert!(
                !window_view_src.contains(key),
                "Windows/Linux File menu must not duplicate settings-only item {}",
                key
            );
        }

        let dialog_src = include_str!("widgets/dialog.rs");
        assert!(dialog_src.contains("dialog.settings.export_config_only"));
        assert!(dialog_src.contains("dialog.settings.export_all"));
        assert!(dialog_src.contains("dialog.settings.import_backup"));
        assert!(dialog_src.contains("menu.file.trim_trailing_whitespace"));
        assert!(dialog_src.contains("menu.file.ensure_final_newline"));
    }

    #[test]
    fn test_startup_session_preferences_and_missing_path_fallback() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "zee_test_startup_prefs_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let subdir = tmp_dir.join("src");
        std::fs::create_dir_all(&subdir).unwrap();
        let existing_file = tmp_dir.join("notes.txt");
        std::fs::write(&existing_file, "hello").unwrap();

        let make_session = |root: Option<std::path::PathBuf>, file_path: Option<std::path::PathBuf>| {
            zee_core::session::UpdateSession::from_windows(vec![
                zee_core::session::WindowSession {
                    files: file_path
                        .into_iter()
                        .map(|p| zee_core::session::SessionEditorState {
                            path: Some(p),
                            cursor: 2,
                            scroll_row: 0,
                            is_modified: false,
                            unsaved_content: None,
                            pinned: false,
                        })
                        .collect(),
                    active_index: 0,
                    root_folder: root,
                    expanded_folders: vec![subdir.clone()],
                    sidebar_visible: true,
                    sidebar_tab: "files".to_string(),
                    window_state: None,
                },
            ])
        };

        // 1. previous + previous: restores both existing file and existing folder
        let mut cfg = Config::default();
        cfg.startup_window = "previous".to_string();
        cfg.startup_folder = "previous".to_string();
        let restored = crate::app::prepare_startup_session(
            make_session(Some(tmp_dir.clone()), Some(existing_file.clone())),
            &cfg,
        )
        .expect("previous+previous should restore session");
        assert_eq!(restored.files.len(), 1);
        assert_eq!(restored.root_folder, Some(tmp_dir.clone()));

        // 2. previous + home: keeps files, clears folder to fall back to home directory
        cfg.startup_folder = "home".to_string();
        let restored = crate::app::prepare_startup_session(
            make_session(Some(tmp_dir.clone()), Some(existing_file.clone())),
            &cfg,
        )
        .expect("previous+home should keep files");
        assert_eq!(restored.files.len(), 1);
        assert_eq!(restored.root_folder, None);
        assert!(restored.expanded_folders.is_empty());

        // 3. new + previous: clears files, preserves existing sidebar folder
        cfg.startup_window = "new".to_string();
        cfg.startup_folder = "previous".to_string();
        let restored = crate::app::prepare_startup_session(
            make_session(Some(tmp_dir.clone()), Some(existing_file.clone())),
            &cfg,
        )
        .expect("new+previous should preserve folder with empty files");
        assert!(restored.files.is_empty());
        assert_eq!(restored.root_folder, Some(tmp_dir.clone()));

        // 4. new + home: returns None so a clean new window opens; persistence also clears session
        cfg.startup_folder = "home".to_string();
        assert!(crate::app::prepare_startup_session(
            make_session(Some(tmp_dir.clone()), Some(existing_file.clone())),
            &cfg,
        )
        .is_none());
        assert!(crate::app::filter_session_for_persistence(
            make_session(Some(tmp_dir.clone()), Some(existing_file.clone())),
            &cfg,
        )
        .is_none());

        // 5. Missing/deleted folder falls back safely to home directory in both startup prep and Workspace::new_with_root
        let missing_dir = tmp_dir.join("does_not_exist_dir");
        let missing_file = tmp_dir.join("deleted_file.txt");
        cfg.startup_window = "previous".to_string();
        cfg.startup_folder = "previous".to_string();
        let restored_with_file = crate::app::prepare_startup_session(
            make_session(Some(missing_dir.clone()), Some(existing_file.clone())),
            &cfg,
        )
        .expect("existing file should still restore even when saved folder was deleted");
        assert_eq!(restored_with_file.root_folder, None);
        assert!(restored_with_file.expanded_folders.is_empty());

        assert!(
            crate::app::prepare_startup_session(
                make_session(Some(missing_dir.clone()), Some(missing_file)),
                &cfg,
            )
            .is_none(),
            "Session with only deleted files and deleted folder should fall back to fresh window"
        );

        let ws_fallback = Workspace::new_with_root(Config::default(), Some(missing_dir));
        assert_eq!(ws_fallback.file_tree.root_path, zee_core::file_tree::user_root_dir());
        assert!(!ws_fallback.has_custom_root);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_settings_dialog_has_compact_startup_dropdowns_row() {
        let dialog_src = include_str!("widgets/dialog.rs");
        let row_start = dialog_src
            .find(".id(\"settings-startup-dropdowns-row\")")
            .expect("Settings dialog must include settings-startup-dropdowns-row");
        let footer_start = dialog_src[row_start..]
            .find("// Footer Actions")
            .map(|o| row_start + o)
            .expect("Footer Actions must follow settings-startup-dropdowns-row");
        let section = &dialog_src[row_start..footer_start];

        assert!(section.contains("dialog.settings.startup_window"));
        assert!(section.contains("dialog.settings.startup_folder"));
        assert!(section.contains("settings-startup-window-dropdown-list"));
        assert!(section.contains("settings-startup-folder-dropdown-list"));
        assert_eq!(
            section.matches(".flex_1()").count(),
            2,
            "Startup Window and Startup Folder must be 2 equal flex_1 columns in one row"
        );

        // Reset defaults must reset both startup keys to their Config::default() values
        assert!(dialog_src.contains("write_key(\"startup_window\", \"new\")"));
        assert!(dialog_src.contains("write_key(\"startup_folder\", \"previous\")"));
    }

    #[test]
    fn test_startup_preferences_multi_window_persistence_and_restore_roundtrip() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "zee_test_startup_roundtrip_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let proj_a = tmp_dir.join("project_a");
        let sub_a = proj_a.join("src");
        let proj_b = tmp_dir.join("project_b");
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();

        let file_a = sub_a.join("main.rs");
        let file_b = proj_b.join("readme.md");
        std::fs::write(&file_a, "fn main() {}\n").unwrap();
        std::fs::write(&file_b, "# Project B\n").unwrap();

        let mut w1 = Workspace::new_with_root(Config::default(), Some(proj_a.clone()));
        w1.file_tree.restore_expanded_paths(&[sub_a.clone()]);
        let mut ed_a = Editor::from_file(&file_a).unwrap();
        ed_a.pinned = true;
        ed_a.cursor = 5;
        w1.add_editor(ed_a);

        let mut w2 = Workspace::new_with_root(Config::default(), Some(proj_b.clone()));
        let ed_b = Editor::from_file(&file_b).unwrap();
        w2.add_editor(ed_b);

        let raw_session = zee_core::session::UpdateSession::from_windows(vec![
            w1.to_window_session(None),
            w2.to_window_session(None),
        ]);

        // 1. Default config (startup_window="new", startup_folder="previous"):
        //    persists primary folder only (no files, no extra windows); restores 1 new empty tab + project_a sidebar.
        let cfg_default = Config::default();
        assert_eq!(cfg_default.startup_window, "new");
        assert_eq!(cfg_default.startup_folder, "previous");

        let persisted = crate::app::filter_session_for_persistence(raw_session.clone(), &cfg_default)
            .expect("new+previous should persist folder info");
        let json = serde_json::to_string(&persisted).unwrap();
        let reloaded: zee_core::session::UpdateSession = serde_json::from_str(&json).unwrap();
        let startup = crate::app::prepare_startup_session(reloaded, &cfg_default)
            .expect("new+previous should restore folder");
        let windows = startup.all_windows();
        assert_eq!(windows.len(), 1);
        assert!(windows[0].files.is_empty());
        assert_eq!(windows[0].root_folder, Some(proj_a.clone()));

        let mut ws_new_prev = Workspace::new_with_root(cfg_default.clone(), windows[0].root_folder.clone());
        ws_new_prev.restore_from_window_session(&windows[0]);
        assert_eq!(ws_new_prev.editors.len(), 1);
        assert!(ws_new_prev.editors[0].path.is_none());
        assert_eq!(ws_new_prev.file_tree.root_path, proj_a);
        assert!(ws_new_prev.has_custom_root);

        // 2. startup_window="previous", startup_folder="home":
        //    persists all 2 windows & files while stripping folders; restores all tabs with Home Directory sidebar.
        let mut cfg_prev_home = Config::default();
        cfg_prev_home.startup_window = "previous".to_string();
        cfg_prev_home.startup_folder = "home".to_string();

        let persisted = crate::app::filter_session_for_persistence(raw_session.clone(), &cfg_prev_home)
            .expect("previous+home should persist files");
        let json = serde_json::to_string(&persisted).unwrap();
        let reloaded: zee_core::session::UpdateSession = serde_json::from_str(&json).unwrap();
        let startup = crate::app::prepare_startup_session(reloaded, &cfg_prev_home)
            .expect("previous+home should restore files");
        let windows = startup.all_windows();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].root_folder, None);
        assert_eq!(windows[1].root_folder, None);

        let mut ws_prev_home = Workspace::new_with_root(cfg_prev_home.clone(), windows[0].root_folder.clone());
        ws_prev_home.restore_from_window_session(&windows[0]);
        assert_eq!(ws_prev_home.editors.len(), 1);
        assert_eq!(ws_prev_home.editors[0].path.as_ref(), Some(&file_a));
        assert!(ws_prev_home.editors[0].pinned);
        assert_eq!(ws_prev_home.editors[0].cursor, 5);
        assert_eq!(ws_prev_home.file_tree.root_path, zee_core::file_tree::user_root_dir());
        assert!(!ws_prev_home.has_custom_root);

        // 3. startup_window="previous", startup_folder="previous":
        //    persists and restores both windows, files, pinned state, cursor, and project folders.
        let mut cfg_prev_prev = Config::default();
        cfg_prev_prev.startup_window = "previous".to_string();
        cfg_prev_prev.startup_folder = "previous".to_string();

        let persisted = crate::app::filter_session_for_persistence(raw_session.clone(), &cfg_prev_prev)
            .expect("previous+previous should persist full session");
        let json = serde_json::to_string(&persisted).unwrap();
        let reloaded: zee_core::session::UpdateSession = serde_json::from_str(&json).unwrap();
        let startup = crate::app::prepare_startup_session(reloaded, &cfg_prev_prev)
            .expect("previous+previous should restore full session");
        let windows = startup.all_windows();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].root_folder, Some(proj_a.clone()));
        assert_eq!(windows[1].root_folder, Some(proj_b.clone()));

        // 4. startup_window="new", startup_folder="home":
        //    persistence clears gui_session.json (returns None), startup opens clean new window.
        let mut cfg_new_home = Config::default();
        cfg_new_home.startup_window = "new".to_string();
        cfg_new_home.startup_folder = "home".to_string();
        assert!(crate::app::filter_session_for_persistence(raw_session.clone(), &cfg_new_home).is_none());
        assert!(crate::app::prepare_startup_session(raw_session, &cfg_new_home).is_none());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_update_restart_waits_for_unsaved_changes_dialogs() {
        let dialog_src = include_str!("widgets/dialog.rs");
        let dialog_has_exit_call = dialog_src
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .any(|l| l.contains("std::process::exit("));
        assert!(
            !dialog_has_exit_call,
            "dialog.rs must never call std::process::exit after dispatching Quit, so Unsaved Changes dialogs can finish"
        );
        assert!(dialog_src.contains("PendingRestartKind::AfterUpdate"));

        let app_src = include_str!("app.rs");
        // Auto-update session (UpdateSession::load_and_clear) must take precedence over normal GUI startup prefs
        let update_pos = app_src
            .find("UpdateSession::load_and_clear()")
            .expect("app.rs must check UpdateSession::load_and_clear()");
        let gui_session_pos = app_src
            .find("UpdateSession::load_gui_session()")
            .expect("app.rs must check UpdateSession::load_gui_session()");
        assert!(
            update_pos < gui_session_pos,
            "Auto-update session restoration must take priority over startup_window/startup_folder preferences"
        );
        // Quit handler must refresh update_session.json after unsaved dialogs finish
        assert!(app_src.contains("let _ = full_session.save();"));

        let window_view_src = include_str!("window_view.rs");
        assert!(
            window_view_src.contains("persist_session_on_exit_or_last_close"),
            "Closing the last window via OS close button must persist window state and GUI session"
        );
        assert!(
            window_view_src.contains("untitled_prompt"),
            "Clicking Save on an untitled buffer in Unsaved Changes must open Save As before quitting/restarting"
        );
    }

    #[test]
    fn test_windows_linux_plugins_menu_uses_nested_plugin_submenus() {
        let window_view_src = include_str!("window_view.rs").replace("\r\n", "\n");

        // 1. render_plugins_menu must nest plugin commands under SubmenuId::Plugin(idx)
        //    rather than flattening commands inline under Plugins.
        let plugins_menu_start = window_view_src
            .find("fn render_plugins_menu(")
            .expect("render_plugins_menu must exist");
        let help_menu_start = window_view_src
            .find("fn render_help_menu(")
            .expect("render_help_menu must exist");
        let plugins_menu_section = &window_view_src[plugins_menu_start..help_menu_start];
        assert!(
            plugins_menu_section.contains("SubmenuId::Plugin(idx)"),
            "Windows/Linux render_plugins_menu must use SubmenuId::Plugin(idx) submenu triggers"
        );
        assert!(
            !plugins_menu_section.contains("for cmd in"),
            "Windows/Linux render_plugins_menu must not flatten plugin commands inline"
        );
        assert!(
            plugins_menu_section.contains("manifest.is_vcs_provider()")
                && plugins_menu_section.contains("OpenVcsHistory"),
            "Windows/Linux render_plugins_menu must route VCS provider plugins directly to the History side panel"
        );

        // 2. Dropdown dispatcher must route SubmenuId::Plugin to render_plugin_commands_submenu
        assert!(
            window_view_src.contains("SubmenuId::Plugin(plugin_idx) => self.render_plugin_commands_submenu("),
            "render_menu_dropdown must dispatch SubmenuId::Plugin to render_plugin_commands_submenu"
        );

        // 3. render_plugin_commands_submenu must render commands via render_submenu_item
        let sub_start = window_view_src
            .find("fn render_plugin_commands_submenu(")
            .expect("render_plugin_commands_submenu must exist");
        let sub_section = &window_view_src[sub_start..plugins_menu_start];
        assert!(sub_section.contains("render_submenu_item("));
        assert!(sub_section.contains("ExecutePluginCommand"));
        assert!(
            !sub_section.contains("render_menu_item("),
            "render_plugin_commands_submenu must not call render_menu_item (hover would close submenu)"
        );

        // 4. Both macOS and Windows/Linux GUI Plugins menus must filter through
        //    manifest.gui_plugins_menu_commands() so git-easy shows as `✓ Git Easy` only.
        assert!(plugins_menu_section.contains("gui_plugins_menu_commands()"));
        assert!(sub_section.contains("gui_plugins_menu_commands()"));
        let app_src = include_str!("app.rs").replace("\r\n", "\n");
        assert!(
            app_src.contains("manifest.gui_plugins_menu_commands()"),
            "macOS native Plugins menu must filter through gui_plugins_menu_commands()"
        );
    }

    #[test]
    fn test_plugin_install_progress_feedback_and_animation_frame() {
        use crate::widgets::dialog::Dialog;

        // Pure animation frame invariants: valid spinner glyph + bounded ping-pong travel
        let (s0, off0) = Dialog::plugin_install_progress_frame(0);
        let (s16, off16) = Dialog::plugin_install_progress_frame(16);
        let (s32, off32) = Dialog::plugin_install_progress_frame(32);
        assert!(!s0.is_empty() && !s16.is_empty() && !s32.is_empty());
        assert!((off0 - 0.0).abs() < f32::EPSILON);
        assert!((off16 - 480.0).abs() < f32::EPSILON);
        assert!((off32 - 0.0).abs() < f32::EPSILON);
        for tick in 0..=64 {
            let (glyph, offset) = Dialog::plugin_install_progress_frame(tick);
            assert!(!glyph.is_empty());
            assert!((0.0..=480.0).contains(&offset));
        }

        let dialog_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");
        assert!(dialog_src.contains("plugin-install-progress-banner"));
        assert!(dialog_src.contains("dialog.plugin.installing"));
        assert!(dialog_src.contains("dialog.plugin.installing_banner"));
        assert!(dialog_src.contains("if self.plugin_installing_id.is_some()"));
    }

    #[test]
    fn test_windows_linux_view_menu_parity_with_macos() {
        let window_view_src = include_str!("window_view.rs").replace("\r\n", "\n");

        let view_start = window_view_src
            .find("fn render_view_menu(")
            .expect("render_view_menu must exist");
        let plugin_sub_start = window_view_src
            .find("fn render_plugin_commands_submenu(")
            .expect("render_plugin_commands_submenu must exist");
        let view_section = &window_view_src[view_start..plugin_sub_start];

        // View menu on Windows/Linux must include RefreshFileTree and all nested submenus matching macOS
        for expected in [
            "RefreshFileTree {}",
            "SubmenuId::ReopenWithEncoding",
            "SubmenuId::ConvertToEncoding",
            "SubmenuId::LineEnding",
            "SubmenuId::Theme",
            "SubmenuId::Syntax",
            "SubmenuId::Language",
        ] {
            assert!(
                view_section.contains(expected),
                "Windows/Linux render_view_menu missing macOS parity item: {}",
                expected
            );
        }

        // Dispatcher must route every View submenu ID
        for dispatch in [
            "SubmenuId::ReopenWithEncoding => self.render_encoding_submenu(false,",
            "SubmenuId::ConvertToEncoding => self.render_encoding_submenu(true,",
            "SubmenuId::LineEnding => self.render_line_ending_submenu(",
            "SubmenuId::Theme => self.render_theme_submenu(",
        ] {
            assert!(
                window_view_src.contains(dispatch),
                "render_menu_dropdown missing dispatch for {}",
                dispatch
            );
        }

        // None of the new submenu renderers may call render_menu_item (whose hover closes the submenu)
        let enc_start = window_view_src
            .find("fn render_encoding_submenu(")
            .expect("render_encoding_submenu must exist");
        let new_submenus_section = &window_view_src[enc_start..view_start];
        assert!(
            !new_submenus_section.contains("render_menu_item("),
            "View submenu renderers must use render_submenu_item rather than render_menu_item"
        );
    }

    #[test]
    fn test_plugin_hot_reload_and_input_handlers_avoid_gpui_window_reentrancy() {
        let dialog_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");
        assert!(
            !dialog_src.contains("plugin_restart_prompt")
                && !dialog_src.contains("fn restart_zee(")
                && !dialog_src.contains("dialog.plugin.restart_prompt"),
            "Plugin install/uninstall must hot-reload without prompting the user to restart Zee"
        );
        assert!(
            dialog_src.matches("crate::app::reload_plugins_all_windows(cx)").count() >= 3,
            "Registry install, local file install, and uninstall in dialog.rs must all call reload_plugins_all_windows(cx)"
        );

        let app_src = include_str!("app.rs").replace("\r\n", "\n");
        let reload_start = app_src
            .find("pub fn reload_plugins_all_windows(")
            .expect("reload_plugins_all_windows must exist in app.rs");
        let reload_end = app_src[reload_start..]
            .find("fn has_restorable_file(")
            .map(|o| reload_start + o)
            .expect("has_restorable_file must follow reload_plugins_all_windows");
        let reload_fn = &app_src[reload_start..reload_end];
        assert!(
            reload_fn.contains("cx.defer(|cx|") && reload_fn.contains("reload_plugins_and_menus"),
            "reload_plugins_all_windows must defer via cx.defer and refresh every window's plugins & menus"
        );

        let quit_action_start = app_src
            .find("app.on_action(|_: &Quit, cx|")
            .expect("Quit global action handler must exist in app.rs");
        let quit_action_end = app_src[quit_action_start..]
            .find("app.activate(true);")
            .map(|o| quit_action_start + o)
            .expect("app.activate(true) must follow Quit/Exit handlers");
        let quit_handlers = &app_src[quit_action_start..quit_action_end];
        assert!(
            quit_handlers.matches("cx.defer(|cx|").count() >= 2,
            "Global Quit and Exit handlers must defer handle_app_quit_action via cx.defer so the active window borrow is released before session capture"
        );

        let status_bar_src = include_str!("widgets/status_bar.rs").replace("\r\n", "\n");
        assert!(
            !status_bar_src
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .any(|l| l.contains("cx.dispatch_action(")),
            "status_bar.rs input handlers must use window.dispatch_action instead of cx.dispatch_action"
        );

        let editor_view_src = include_str!("widgets/editor_view.rs").replace("\r\n", "\n");
        assert!(
            !editor_view_src
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .any(|l| l.contains("cx.dispatch_action(")),
            "editor_view.rs input handlers must use window.dispatch_action instead of cx.dispatch_action"
        );
    }

    #[test]
    fn test_update_presigning_empty_session_guard_and_side_panel_three_way_setting() {
        // 1. macOS auto-updater pre-signs staged .app before spawning post-exit swap script
        let selfupdate_src = include_str!("../../zee-core/src/selfupdate.rs").replace("\r\n", "\n");
        let mac_fn_start = selfupdate_src
            .find("fn apply_macos_gui_bundle(")
            .expect("apply_macos_gui_bundle must exist");
        let mac_fn_end = selfupdate_src[mac_fn_start..]
            .find("fn extract_zip_app_bundle(")
            .map(|o| mac_fn_start + o)
            .expect("extract_zip_app_bundle must follow apply_macos_gui_bundle");
        let mac_fn = &selfupdate_src[mac_fn_start..mac_fn_end];
        let presign_pos = mac_fn
            .find("Command::new(\"codesign\")")
            .expect("apply_macos_gui_bundle must pre-sign staged .app before spawning swap script");
        let script_pos = mac_fn
            .find("let script = r#\"")
            .expect("apply_macos_gui_bundle must define swap script");
        assert!(
            presign_pos < script_pos,
            "codesign must run on staged .app before spawning the exit-waiting swap script"
        );
        let open_pos = mac_fn
            .find("open -a \"$APP\"")
            .expect("swap script must launch updated app");
        let cleanup_pos = mac_fn
            .find("rm -rf \"$STAGING\"")
            .expect("swap script must clean up staging dir");
        assert!(
            open_pos < cleanup_pos,
            "swap script should launch updated app before cleaning up staging/backup"
        );

        // 2. Empty session capture must never overwrite update_session.json or gui_session.json,
        //    and start_apply_update must take `window: &mut Window` directly.
        let app_src = include_str!("app.rs").replace("\r\n", "\n");
        assert!(
            app_src.contains("if captured_windows.is_empty() {\n        return;\n    }"),
            "persist_session_on_exit_or_last_close must guard against overwriting sessions with 0 captured windows"
        );

        let dialog_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");
        assert!(
            dialog_src.contains("fn start_apply_update(&mut self, asset_url: String, window: &mut Window, cx: &mut Context<Self>)"),
            "start_apply_update must accept `window: &mut Window` to capture live bounds without re-entering update_window"
        );

        // 3. Settings UI exposes 3-way Side Panel (Hidden / Left / Right) in both EN & JA
        assert!(dialog_src.contains("dialog.settings.sidebar_hidden"));
        assert!(dialog_src.contains("dialog.settings.sidebar_left"));
        assert!(dialog_src.contains("dialog.settings.sidebar_right"));

        let i18n_en = zee_core::I18n::load("en");
        assert_eq!(i18n_en.get("dialog.settings.sidebar_position"), "Side Panel");
        assert_eq!(i18n_en.get("dialog.settings.sidebar_hidden"), "Hidden");
        let i18n_ja = zee_core::I18n::load("ja");
        assert_eq!(i18n_ja.get("dialog.settings.sidebar_position"), "サイドパネル");
        assert_eq!(i18n_ja.get("dialog.settings.sidebar_hidden"), "非表示");
    }

    #[test]
    fn test_vcs_provider_side_panel_is_fully_decoupled_from_git() {
        let mut ws = Workspace::new(Config::default());
        // Simulate NO vcs_provider plugin installed -> History tab hidden
        ws.plugin_manager.lua_plugins.retain(|p| !p.manifest.is_vcs_provider());
        ws.set_vcs_status(zee_core::vcs::VcsStatus::default());
        assert!(!ws.should_show_vcs_history_tab());
        ws.set_vcs_status(zee_core::vcs::VcsStatus {
            is_repo: true,
            branch: "main".to_string(),
            commits: Vec::new(),
            ..Default::default()
        });
        assert!(!ws.should_show_vcs_history_tab());

        // Simulate ANY generic vcs_provider plugin installed (e.g. a future `jj-easy` plugin)
        let vcs_manifest = zee_core::plugin::PluginManifest {
            id: "jj-easy".to_string(),
            name: "JJ Easy".to_string(),
            version: "1.0.0".to_string(),
            author: None,
            description: None,
            homepage: None,
            languages: Vec::new(),
            plugin_type: zee_core::plugin::PluginType::Lua,
            capabilities: zee_core::plugin::PluginCapabilities {
                vcs_provider: true,
                ..Default::default()
            },
            entry: None,
            experimental: false,
        };
        ws.plugin_manager.lua_plugins.push(
            zee_core::plugin::LuaPlugin::load_from_str(vcs_manifest, "")
                .expect("load dummy vcs_provider plugin"),
        );

        ws.set_vcs_status(zee_core::vcs::VcsStatus::default());
        assert!(
            ws.should_show_vcs_history_tab(),
            "History tab must be visible in uninitialized folders when a vcs_provider plugin is installed"
        );
        ws.sidebar_tab = SidebarTab::History;
        ws.set_vcs_status(zee_core::vcs::VcsStatus {
            is_repo: true,
            branch: "main".to_string(),
            commits: Vec::new(),
            ..Default::default()
        });
        assert!(ws.should_show_vcs_history_tab());
        assert_eq!(ws.sidebar_tab, SidebarTab::History);

        // Top-level Git menu must not exist; Plugins -> VCS provider opens History via OpenVcsHistory.
        let app_src = include_str!("app.rs").replace("\r\n", "\n");
        let menu_bar_src = include_str!("widgets/menu_bar.rs").replace("\r\n", "\n");
        let window_view_src = include_str!("window_view.rs").replace("\r\n", "\n");
        let sidebar_src = include_str!("widgets/sidebar_view.rs").replace("\r\n", "\n");

        assert!(
            !app_src.contains("fn build_git_menu_items(") && !app_src.contains("i18n.get(\"menu.git\")"),
            "Top-level Git menu must be removed from macOS native menus"
        );
        assert!(
            app_src.contains("manifest.is_vcs_provider()") && app_src.contains("OpenVcsHistory"),
            "macOS Plugins menu must route VCS provider plugins to OpenVcsHistory"
        );
        assert!(
            !menu_bar_src.contains("menu.git"),
            "Windows/Linux MenuBarView must not render a top-level Git menu"
        );
        assert!(
            !window_view_src.contains("fn render_git_menu("),
            "Windows/Linux WindowView must not define render_git_menu"
        );

        // Architectural decoupling guard: zee-gui must have ZERO hardcoded Git/git-easy logic!
        for (name, src) in [
            ("app.rs", app_src.as_str()),
            ("window_view.rs", window_view_src.as_str()),
            ("sidebar_view.rs", sidebar_src.as_str()),
            ("menu_bar.rs", menu_bar_src.as_str()),
        ] {
            assert!(
                !src.contains("zee_core::git")
                    && !src.contains("git_easy_")
                    && !src.contains("\"git-easy\"")
                    && !src.contains("is_git_easy"),
                "{} must remain 100% VCS-agnostic with zero hardcoded Git / git-easy logic",
                name
            );
        }

        // SidebarView must query VCS actions generically via the plugin contract
        assert!(sidebar_src.contains("workspace.should_show_vcs_history_tab()"));
        assert!(sidebar_src.contains("vcs.vcs_actions(&action_ctx)"));
        assert!(sidebar_src.contains("SidebarEvent::VcsAction"));
    }

    #[test]
    fn test_update_save_as_cancel_reprompts_and_shows_pending_restart_banner() {
        let window_view_src = include_str!("window_view.rs").replace("\r\n", "\n");

        // 1. Cancelling Save As from Unsaved Changes must re-prompt Quit when AfterUpdate is
        //    active, and otherwise restore focus to the editor (never silently leave focus lost).
        let cancel_start = window_view_src
            .find("let Some(path) = chosen_path else {")
            .expect("Save As cancellation handler must exist in window_view.rs");
        let cancel_end = window_view_src[cancel_start..]
            .find("return;\n                                };")
            .map(|o| cancel_start + o + 40)
            .expect("Save As cancellation handler must terminate with return");
        let cancel_section = &window_view_src[cancel_start..cancel_end];
        assert!(
            cancel_section.contains("PendingRestartKind::AfterUpdate")
                && cancel_section.contains("cx.dispatch_action(&Quit {})"),
            "Cancelling Save As during PendingRestartKind::AfterUpdate must re-open the Unsaved Changes dialog"
        );
        assert!(
            cancel_section.contains("editor.focus_handle.focus(window, cx)"),
            "Cancelling Save As outside an update must restore keyboard focus to the editor"
        );

        // 2. Persistent non-blocking banner must render while PendingRestartKind::AfterUpdate is
        //    active and dispatch Quit via `window.dispatch_action` (re-entrancy safe).
        let banner_start = window_view_src
            .find("fn render_update_pending_banner(")
            .expect("render_update_pending_banner must exist in window_view.rs");
        let banner_end = window_view_src[banner_start..]
            .find("fn render_tab_context_menu(")
            .map(|o| banner_start + o)
            .expect("render_tab_context_menu must follow render_update_pending_banner");
        let banner_section = &window_view_src[banner_start..banner_end];
        assert!(
            banner_section.contains("PendingRestartKind::AfterUpdate")
                && banner_section.contains("banner.update_pending_restart")
                && banner_section.contains("banner.update_restart_now")
                && banner_section.contains("window.dispatch_action(Box::new(Quit {}), cx)"),
            "Pending update restart banner must render localized text and dispatch Quit safely via window.dispatch_action"
        );

        let i18n_en = zee_core::I18n::load("en");
        assert!(i18n_en.get("banner.update_pending_restart").contains("Restart"));
        assert_eq!(i18n_en.get("banner.update_restart_now"), "Restart Now");
        let i18n_ja = zee_core::I18n::load("ja");
        assert!(i18n_ja.get("banner.update_pending_restart").contains("再起動"));
        assert_eq!(i18n_ja.get("banner.update_restart_now"), "今すぐ再起動");
    }

    #[test]
    fn test_vcs_history_panel_is_async_cached_and_supports_commit_click() {
        let mut ws = Workspace::new(Config::default());
        assert!(ws.vcs_branch.is_empty());
        assert!(ws.vcs_commits.is_empty());

        let sample_commit = zee_core::vcs::VcsCommitItem {
            hash: "abc1234".to_string(),
            author: "Tester".to_string(),
            time_ago: "1 min ago".to_string(),
            message: "Initial snapshot".to_string(),
        };
        ws.set_vcs_status(zee_core::vcs::VcsStatus {
            is_repo: true,
            branch: "main".to_string(),
            commits: vec![sample_commit.clone()],
            ..Default::default()
        });
        assert!(ws.vcs_is_repo);
        assert_eq!(ws.vcs_branch, "main");
        assert_eq!(ws.vcs_commits, vec![sample_commit]);

        // Switching to a non-repo clears cached branch & commits immediately
        ws.set_vcs_status(zee_core::vcs::VcsStatus::default());
        assert!(!ws.vcs_is_repo);
        assert!(ws.vcs_branch.is_empty());
        assert!(ws.vcs_commits.is_empty());

        // SidebarView::render_vcs_history_panel must read cached state and emit VcsCommitClick
        let sidebar_src = include_str!("widgets/sidebar_view.rs").replace("\r\n", "\n");
        let panel_start = sidebar_src
            .find("fn render_vcs_history_panel(")
            .expect("render_vcs_history_panel must exist");
        let panel_end = sidebar_src[panel_start..]
            .find("fn render_file_properties(")
            .map(|o| panel_start + o)
            .expect("render_file_properties must follow render_vcs_history_panel");
        let panel_section = &sidebar_src[panel_start..panel_end];
        assert!(
            panel_section.contains("SidebarEvent::VcsCommitClick"),
            "render_vcs_history_panel must emit SidebarEvent::VcsCommitClick when clicking a commit row"
        );

        // WindowView must fetch commit details on the background executor via VCS plugin
        let window_view_src = include_str!("window_view.rs").replace("\r\n", "\n");
        assert!(
            window_view_src.contains("SidebarEvent::VcsCommitClick")
                && window_view_src.contains("vcs.vcs_commit_details("),
            "WindowView must handle SidebarEvent::VcsCommitClick asynchronously via vcs_commit_details"
        );
    }

    #[test]
    fn test_sidebar_tab_order_and_safe_vcs_init_context_menu_rules() {
        use crate::widgets::sidebar_view::resolve_sidebar_context_vcs_capabilities;

        // 1. Only an uninitialized custom workspace root folder may initialize version control
        let root_uninit_custom = resolve_sidebar_context_vcs_capabilities(true, true, false);
        assert!(root_uninit_custom.can_init);
        assert!(!root_uninit_custom.can_repo_actions);
        assert!(!root_uninit_custom.can_path_actions);

        // 2. Default home directory (!has_custom_root) must NEVER allow accidental init
        let root_uninit_home = resolve_sidebar_context_vcs_capabilities(true, false, false);
        assert!(!root_uninit_home.can_init);
        assert!(!root_uninit_home.can_repo_actions);

        // 3. Already-initialized repo root must NEVER allow nested init, but allows repo actions
        let root_repo = resolve_sidebar_context_vcs_capabilities(true, true, true);
        assert!(!root_repo.can_init);
        assert!(root_repo.can_repo_actions);
        assert!(!root_repo.can_path_actions);

        // 4. Subfolders / files must NEVER allow init (neither uninitialized nor nested!)
        let sub_uninit = resolve_sidebar_context_vcs_capabilities(false, true, false);
        assert!(!sub_uninit.can_init);
        assert!(!sub_uninit.can_repo_actions);
        let sub_repo = resolve_sidebar_context_vcs_capabilities(false, true, true);
        assert!(!sub_repo.can_init);
        assert!(sub_repo.can_repo_actions);
        assert!(sub_repo.can_path_actions);

        // 5. Tab order in SidebarView must be Files -> History -> Outline
        let sidebar_src = include_str!("widgets/sidebar_view.rs").replace("\r\n", "\n");
        let files_pos = sidebar_src.find(".child(\"Files\")").expect("Files tab exists");
        let history_pos = sidebar_src
            .find(".child(self.i18n.get(\"sidebar.history_tab\").to_string())")
            .expect("History tab exists");
        let outline_pos = sidebar_src.find(".child(\"Outline\")").expect("Outline tab exists");
        assert!(
            files_pos < history_pos && history_pos < outline_pos,
            "Sidebar tabs must be ordered Files -> History -> Outline"
        );

        // 6. Host-side belt-and-suspenders safety guards:
        //    - SidebarView::open_context_menu queries vcs_actions on bg_executor & filters `init_snapshot`
        //    - WindowView::execute_vcs_action enforces `!is_root || !has_custom_root || is_repo`
        assert!(
            sidebar_src.contains("bg_executor")
                && sidebar_src.contains("allow_init || item.id != \"init_snapshot\""),
            "SidebarView must query VCS actions asynchronously and strip init_snapshot when !allow_init"
        );
        let window_view_src = include_str!("window_view.rs").replace("\r\n", "\n");
        assert!(
            window_view_src.contains("action_id == \"init_snapshot\" && (!is_root || !is_workspace_root || !has_custom_root || is_repo || has_nested_repos)"),
            "WindowView::execute_vcs_action must guard init_snapshot against subfolder/home/nested repo execution"
        );

        // 7. Switching root via set_root_path resets cached VCS state and marks has_custom_root = true
        let mut ws = Workspace::new(Config::default());
        ws.set_vcs_status(zee_core::vcs::VcsStatus {
            is_repo: true,
            branch: "main".to_string(),
            commits: vec![zee_core::vcs::VcsCommitItem {
                hash: "1234567".to_string(),
                author: "A".to_string(),
                time_ago: "now".to_string(),
                message: "msg".to_string(),
            }],
            ..Default::default()
        });
        ws.sidebar_tab = SidebarTab::History;
        let new_root = std::env::temp_dir();
        ws.set_root_path(new_root.clone());
        assert!(ws.has_custom_root);
        assert_eq!(ws.sidebar_tab, SidebarTab::Files);
        assert!(!ws.vcs_is_repo);
        assert!(ws.vcs_branch.is_empty());
        assert!(ws.vcs_commits.is_empty());

        let i18n_en = zee_core::I18n::load("en");
        let i18n_ja = zee_core::I18n::load("ja");
        assert_eq!(i18n_en.get("sidebar.history_tab"), "History");
        assert_eq!(i18n_ja.get("sidebar.history_tab"), "History");
    }

    #[test]
    fn test_open_and_open_folder_use_native_gpui_prompts_and_async_vcs_sync() {
        use crate::window_view::VcsStatusCache;
        use zee_core::vcs::{VcsCommitItem, VcsStatus};

        // 1. Atomic apply_loaded_folder updates tree + VCS status in one step without stale `is_repo=false`
        let temp_dir = std::env::temp_dir().join(format!(
            "zee_test_apply_loaded_folder_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::write(temp_dir.join("README.md"), "# Test\n").unwrap();

        let tree = zee_core::file_tree::FileTree::new(&temp_dir, false);
        let status = VcsStatus {
            is_repo: true,
            branch: "main".to_string(),
            commits: vec![VcsCommitItem {
                hash: "abc1234".to_string(),
                author: "Dev".to_string(),
                time_ago: "just now".to_string(),
                message: "Initial".to_string(),
            }],
            ..Default::default()
        };
        let mut ws = Workspace::new(Config::default());
        ws.apply_loaded_folder(tree, status.clone());
        assert!(ws.has_custom_root);
        assert!(ws.sidebar_visible);
        assert_eq!(ws.sidebar_tab, SidebarTab::Files);
        assert_eq!(ws.file_tree.root_path, temp_dir);
        assert!(ws.vcs_is_repo);
        assert_eq!(ws.vcs_branch, "main");
        assert_eq!(ws.vcs_commits.len(), 1);

        // 2. VcsStatusCache::set_cached stores fresh status and invalidates older in-flight tokens
        let mut cache = VcsStatusCache::default();
        let key = (temp_dir.clone(), 0usize);
        let old_gen = cache.begin_refresh(key.clone());
        cache.set_cached(key.clone(), status.clone());
        assert!(!cache.needs_refresh(&key));
        assert_eq!(cache.status_for(&key), status);
        assert_eq!(
            cache.apply_result(key.clone(), old_gen, VcsStatus::default()),
            None,
            "Older in-flight probe must not overwrite freshly cached folder VCS status"
        );
        assert_eq!(cache.status_for(&key), status);

        // 3. Structural regression guards: Open & OpenFolder MUST use GPUI native prompt_for_paths
        //    (never rfd::AsyncFileDialog, which caused macOS sheet freezes) and load off UI thread.
        let window_view_src = include_str!("window_view.rs").replace("\r\n", "\n");
        let open_start = window_view_src
            .find("fn handle_open(")
            .expect("handle_open must exist");
        let open_gdrive_start = window_view_src
            .find("fn handle_open_gdrive(")
            .expect("handle_open_gdrive must follow handle_open_folder");
        let open_section = &window_view_src[open_start..open_gdrive_start];
        let open_code_only: String = open_section
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !open_code_only.contains("rfd::AsyncFileDialog"),
            "handle_open and handle_open_folder must NOT use rfd::AsyncFileDialog"
        );
        assert!(
            open_section.contains("cx.prompt_for_paths(")
                && open_section.contains("self.open_dialog_in_flight")
                && open_section.contains("view.open_folder_async("),
            "handle_open / handle_open_folder must use GPUI prompt_for_paths, open_dialog_in_flight guard, and open_folder_async"
        );

        let app_src = include_str!("app.rs").replace("\r\n", "\n");
        assert!(
            !app_src.contains("rfd::AsyncFileDialog"),
            "app.rs global Open handler must use GPUI prompt_for_paths instead of rfd::AsyncFileDialog"
        );

        // 4. SidebarView::open_context_menu must probe live vcs_status off the UI thread so
        //    already-initialized `.git` folders never show stale `git init` on right-click.
        let sidebar_src = include_str!("widgets/sidebar_view.rs").replace("\r\n", "\n");
        let ctx_menu_start = sidebar_src
            .find("fn open_context_menu(")
            .expect("open_context_menu must exist");
        let toggle_outline_start = sidebar_src
            .find("fn toggle_outline_node(")
            .expect("toggle_outline_node must follow open_context_menu");
        let ctx_menu_section = &sidebar_src[ctx_menu_start..toggle_outline_start];
        assert!(
            ctx_menu_section.contains("vcs.vcs_status(&probe_dir")
                && ctx_menu_section.contains("w.set_vcs_status(status)"),
            "SidebarView::open_context_menu must probe live vcs_status from probe_dir asynchronously and sync Workspace"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_multi_repo_parent_folder_history_tracking_and_nested_init_guard() {
        let temp_dir = std::env::temp_dir().join(format!(
            "zee_test_multi_repo_parent_{}",
            std::process::id()
        ));
        let blog_dir = temp_dir.join("blog-drafts");
        let notes_dir = temp_dir.join("notes");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&blog_dir).unwrap();
        std::fs::create_dir_all(&notes_dir).unwrap();
        let blog_file = blog_dir.join("post1.md");
        let notes_file = notes_dir.join("todo.md");
        std::fs::write(&blog_file, "# Post 1\n").unwrap();
        std::fs::write(&notes_file, "# Todo\n").unwrap();

        let mut ws = Workspace::new_with_root(Config::default(), Some(temp_dir.clone()));

        // 1. With no file open, active_vcs_probe_dir falls back to workspace root (`Documents/`)
        assert_eq!(ws.active_vcs_probe_dir(), temp_dir);

        // 2. Opening a file inside `blog-drafts/` shifts active_vcs_probe_dir to `blog-drafts/`
        ws.add_editor(Editor::from_file(&blog_file).unwrap());
        assert_eq!(ws.active_vcs_probe_dir(), blog_dir);

        // 3. Opening a file inside `notes/` shifts active_vcs_probe_dir to `notes/`
        ws.add_editor(Editor::from_file(&notes_file).unwrap());
        assert_eq!(ws.active_vcs_probe_dir(), notes_dir);

        // 4. Explicit sidebar-selected repo (`vcs_selected_dir`) overrides active editor folder
        ws.vcs_selected_dir = Some(blog_dir.clone());
        assert_eq!(ws.active_vcs_probe_dir(), blog_dir);

        // 5. set_vcs_status stores `vcs_repo_root` and `vcs_has_nested_repos` accurately
        ws.set_vcs_status(zee_core::vcs::VcsStatus {
            is_repo: true,
            repo_root: blog_dir.to_string_lossy().into_owned(),
            has_nested_repos: false,
            branch: "main".to_string(),
            commits: Vec::new(),
        });
        assert!(ws.vcs_is_repo);
        assert_eq!(ws.vcs_repo_root, Some(blog_dir.clone()));
        assert!(!ws.vcs_has_nested_repos);

        ws.set_vcs_status(zee_core::vcs::VcsStatus {
            is_repo: false,
            repo_root: String::new(),
            has_nested_repos: true,
            branch: String::new(),
            commits: Vec::new(),
        });
        assert!(!ws.vcs_is_repo);
        assert!(ws.vcs_repo_root.is_none());
        assert!(ws.vcs_has_nested_repos);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_closing_last_tab_keeps_window_open_across_all_close_paths() {
        // 1. Workspace state: closing the sole modified/unmodified tab empties editors cleanly
        let mut ws = Workspace::new(Config::default());
        assert_eq!(ws.editors.len(), 1);
        ws.active_editor_mut().unwrap().insert(0, "unsaved draft");
        assert!(ws.active_editor().unwrap().is_modified());
        ws.close_active_editor();
        assert!(ws.editors.is_empty());

        // 2. Structural regression guards: NO tab-close path in window_view.rs may call
        //    `close_window_if_empty` when closing the last tab (window must stay open).
        let src = include_str!("window_view.rs").replace("\r\n", "\n");

        // 2a. DialogEvent::DontSave(CloseTab) must keep the window open
        let dont_save_start = src
            .find("DialogEvent::DontSave(intent) => {")
            .expect("DialogEvent::DontSave must exist");
        let export_start = src[dont_save_start..]
            .find("DialogEvent::ExportConfig => {")
            .map(|o| dont_save_start + o)
            .expect("DialogEvent::ExportConfig must follow DialogEvent::DontSave");
        assert!(
            !src[dont_save_start..export_start].contains("close_window_if_empty"),
            "DialogEvent::DontSave(CloseTab) must NOT close the window when discarding the last tab"
        );

        // 2b. TabBarEvent::Close must keep the window open
        let tb_close_start = src
            .find("TabBarEvent::Close(idx) => {")
            .expect("TabBarEvent::Close must exist");
        let tb_pin_start = src[tb_close_start..]
            .find("TabBarEvent::TogglePin(idx) => {")
            .map(|o| tb_close_start + o)
            .expect("TabBarEvent::TogglePin must follow TabBarEvent::Close");
        assert!(
            !src[tb_close_start..tb_pin_start].contains("close_window_if_empty"),
            "TabBarEvent::Close must NOT close the window when closing the last tab"
        );

        // 2c. handle_close_tab (Cmd+W / Ctrl+W) must keep the window open when closing a tab
        let close_tab_start = src
            .find("fn handle_close_tab(")
            .expect("handle_close_tab must exist");
        let close_win_helper_start = src[close_tab_start..]
            .find("fn close_window_if_empty(")
            .map(|o| close_tab_start + o)
            .expect("close_window_if_empty must follow handle_close_tab");
        assert!(
            !src[close_tab_start..close_win_helper_start].contains("close_window_if_empty"),
            "handle_close_tab must NOT close the window when closing the last tab"
        );

        // 2d. close_tab_batch must keep the window open
        let batch_start = src
            .find("fn close_tab_batch(")
            .expect("close_tab_batch must exist");
        let move_new_win_start = src[batch_start..]
            .find("fn handle_move_tab_to_new_window(")
            .map(|o| batch_start + o)
            .expect("handle_move_tab_to_new_window must follow close_tab_batch");
        assert!(
            !src[batch_start..move_new_win_start].contains("close_window_if_empty"),
            "close_tab_batch must NOT close the window when closing tabs"
        );
    }

    #[test]
    fn test_multi_window_capture_merge_order_and_restore_guarantees() {
        // 1. merge_window_handle_order keeps visible z-order AND includes minimized/other-Space windows
        assert_eq!(
            crate::app::merge_window_handle_order(Some(vec![2, 1]), vec![1, 2, 3, 4]),
            vec![2, 1, 3, 4]
        );
        assert_eq!(
            crate::app::merge_window_handle_order(None, vec![10, 20]),
            vec![10, 20]
        );
        assert_eq!(
            crate::app::merge_window_handle_order(Some(vec![3, 3, 1]), vec![1, 2, 3]),
            vec![3, 1, 2]
        );

        // 2. prepare_startup_session with startup_window="previous" preserves multi-window layouts
        //    even when windows only hold empty/untitled buffers.
        let mut cfg = Config::default();
        cfg.startup_window = "previous".to_string();
        cfg.startup_folder = "home".to_string();
        let make_empty_win = || zee_core::session::WindowSession {
            files: vec![],
            active_index: 0,
            root_folder: None,
            expanded_folders: vec![],
            sidebar_visible: false,
            sidebar_tab: "files".to_string(),
            window_state: None,
        };
        let two_empty = zee_core::session::UpdateSession::from_windows(vec![
            make_empty_win(),
            make_empty_win(),
        ]);
        let prepared = crate::app::prepare_startup_session(two_empty, &cfg)
            .expect("Two open windows must still restore when startup_window=previous");
        assert_eq!(prepared.all_windows().len(), 2);

        // 3. Structural guards in app.rs:
        //    - on_app_quit persists session on OS-level quit (Dock Quit / Cmd+Tab+Q / logout)
        //    - capture_all_windows_sessions merges window_stack() with cx.windows()
        //    - restore_session_windows opens back-to-front (.rev()) and restores display_id
        let app_src = include_str!("app.rs").replace("\r\n", "\n");
        assert!(
            app_src.contains("app.on_app_quit(")
                && app_src.contains("merge_window_handle_order(cx.window_stack(), cx.windows())")
                && app_src.contains("all_windows.into_iter().rev()")
                && app_src.contains("display_id: find_display_id_for_bounds("),
            "app.rs must persist all windows on OS quit, merge window_stack+windows, and restore back-to-front with display_id"
        );
    }

    #[test]
    fn test_workspace_external_reload_acknowledge_and_read_only_sync_by_id() {
        let mut ws = Workspace::new(Config::default());
        let dir = std::env::temp_dir().join(format!("zee_test_ws_ext_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path_a = dir.join("a.txt");
        std::fs::write(&path_a, "hello\n").unwrap();

        ws.add_editor(Editor::from_file(&path_a).unwrap());
        let editor_a_id = ws.active_editor().unwrap().id;
        ws.new_tab(); // switch away from Tab A to verify ID-based targeting

        // Simulate external update and clean auto-reload (only_if_clean = true)
        std::fs::write(&path_a, "updated from outside\n").unwrap();
        let payload = Editor::read_reload_payload(&path_a).unwrap();
        let disk_snap = payload.disk_snapshot.expect("disk snapshot must be captured");
        assert!(
            ws.apply_reloaded_editor_by_id(editor_a_id, payload.clone(), true),
            "Clean buffer must auto-reload by editor_id even when another tab is active"
        );
        assert_eq!(
            ws.editors.iter().find(|e| e.id == editor_a_id).unwrap().rope.to_string(),
            "updated from outside\n"
        );

        // If user edited the buffer, only_if_clean = true must NOT clobber their work
        ws.editors.iter_mut().find(|e| e.id == editor_a_id).unwrap().insert(0, "LOCAL ");
        assert!(
            !ws.apply_reloaded_editor_by_id(editor_a_id, payload.clone(), true),
            "Auto-reload (only_if_clean=true) must never overwrite unsaved local edits"
        );

        // Acknowledge external change and sync read-only state by ID
        assert!(ws.acknowledge_external_change_by_id(editor_a_id, disk_snap));
        assert_eq!(
            ws.editors.iter().find(|e| e.id == editor_a_id).unwrap().acknowledged_external_snapshot,
            Some(disk_snap)
        );
        assert!(ws.sync_editor_read_only_by_id(editor_a_id, true));
        assert!(ws.editors.iter().find(|e| e.id == editor_a_id).unwrap().read_only);

        // Explicit conflict reload (only_if_clean = false) forces reload and clears acknowledged snapshot
        assert!(ws.apply_reloaded_editor_by_id(editor_a_id, payload, false));
        let ed = ws.editors.iter().find(|e| e.id == editor_a_id).unwrap();
        assert_eq!(ed.rope.to_string(), "updated from outside\n");
        assert!(!ed.is_modified());
        assert!(ed.acknowledged_external_snapshot.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_save_error_dialog_zero_rfd_and_ime_wiring_guards() {
        // 1. Save error dialog formatting in English and Japanese
        let en = zee_core::i18n::I18n::load("en");
        let (title_en, msg_en) = crate::window_view::WindowView::format_save_error_dialog(
            &en,
            std::path::Path::new("/readonly/test.txt"),
            "Permission denied",
        );
        assert_eq!(title_en, "Failed to Save File");
        assert!(msg_en.contains("/readonly/test.txt") && msg_en.contains("Permission denied"));

        let ja = zee_core::i18n::I18n::load("ja");
        let (title_ja, msg_ja) = crate::window_view::WindowView::format_save_error_dialog(
            &ja,
            std::path::Path::new("/readonly/日本語.txt"),
            "Permission denied",
        );
        assert_eq!(title_ja, "ファイルの保存に失敗しました");
        assert!(msg_ja.contains("/readonly/日本語.txt") && msg_ja.contains("Permission denied"));

        // 2. Zero rfd::AsyncFileDialog usage anywhere in GUI production code or Cargo.toml
        let window_view_src = include_str!("window_view.rs").replace("\r\n", "\n");
        let dialog_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");
        let cargo_toml = include_str!("../Cargo.toml").replace("\r\n", "\n");
        for (name, src) in [("window_view.rs", &window_view_src), ("dialog.rs", &dialog_src)] {
            let code_only: String = src
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !code_only.contains("rfd::"),
                "{} must not call rfd:: (all file pickers must use GPUI native prompt_for_paths / prompt_for_new_path)",
                name
            );
        }
        assert!(
            !cargo_toml.contains("\nrfd "),
            "crates/zee-gui/Cargo.toml must not depend on rfd"
        );

        // 3. Save failure must show an error dialog in both async save paths (never silent eprintln!)
        assert!(
            window_view_src.matches("show_save_error_dialog(").count() >= 2,
            "Both DialogEvent::Save and spawn_async_save must display show_save_error_dialog on disk write failure"
        );

        // 4. WindowView must route Cut/Copy/Paste/SelectAll to FindPanel when focused
        assert!(
            window_view_src.matches("self.find_panel.read(cx).has_focus(window)").count() >= 4,
            "WindowView must forward Cut, Copy, Paste, and SelectAll to FindPanel when FindPanel has focus"
        );

        // 5. WindowView must hook window activation for external file change checks & check read_only/conflict on save
        assert!(
            window_view_src.contains("cx.observe_window_activation(window,")
                && window_view_src.contains("schedule_external_change_check(cx)")
                && window_view_src.contains("DialogType::ExternalChange")
                && window_view_src.contains("dialog.read_only_title"),
            "WindowView must check external disk modifications on window activation and guard read-only/conflicts on save"
        );

        // 6. Dialog must implement EntityInputHandler, wire window.handle_input, and never use k.len() == 1
        let dialog_prod = dialog_src.split("#[cfg(test)]").next().unwrap_or(&dialog_src);
        assert!(
            dialog_prod.contains("impl EntityInputHandler for Dialog")
                && dialog_prod.contains("window.handle_input("),
            "Dialog must implement EntityInputHandler and wire GPUI window.handle_input for Japanese IME support"
        );
        assert!(
            !dialog_prod.contains("k.len() == 1"),
            "Dialog must not filter text input to ASCII-only `k.len() == 1`"
        );
    }

    #[test]
    fn test_workspace_regex_error_replace_in_selection_and_grouped_replace_all_undo() {
        let mut ws = Workspace::new(Config::default());
        {
            let ed = ws.active_editor_mut().unwrap();
            ed.insert(0, "foo one\nfoo two foo\nfoo three\n");
        }

        // 1. Invalid regex reports Err instead of silently swallowing it
        let bad_q = zee_core::search::SearchQuery {
            pattern: "(unclosed".to_string(),
            flags: zee_core::search::SearchFlags {
                match_case: false,
                whole_word: false,
                use_regex: true,
            },
        };
        assert!(ws.run_search_in_range(&bad_q, None).is_err());

        // 2. Replace All inside selection scope touches ONLY line 1 and updates scope.end accurately
        let (line1_start, line2_start) = {
            let ed = ws.active_editor().unwrap();
            (ed.rope.line_to_char(1), ed.rope.line_to_char(2))
        };
        let mut scope = line1_start..line2_start;
        let q = zee_core::search::SearchQuery {
            pattern: "foo".to_string(),
            flags: zee_core::search::SearchFlags::default(),
        };
        let count = ws.replace_all_in_range(&q, "BARBAZ", Some(&mut scope));
        assert_eq!(count, 2);
        assert_eq!(
            ws.active_editor().unwrap().rope.to_string(),
            "foo one\nBARBAZ two BARBAZ\nfoo three\n"
        );
        // Scope end expanded by 2 * (6 - 3) = +6 chars
        assert_eq!(scope.end, line2_start + 6);

        // 3. Single Undo reverts ALL replacements from replace_all_in_range atomically!
        ws.active_editor_mut().unwrap().undo();
        assert_eq!(
            ws.active_editor().unwrap().rope.to_string(),
            "foo one\nfoo two foo\nfoo three\n"
        );
    }

    #[test]
    fn test_gui_line_actions_tab_indent_and_find_panel_enhancements_wired() {
        let app_src = include_str!("app.rs").replace("\r\n", "\n");
        let wv_src = include_str!("window_view.rs").replace("\r\n", "\n");
        let ev_src = include_str!("widgets/editor_view.rs").replace("\r\n", "\n");
        let fp_src = include_str!("widgets/find_panel.rs").replace("\r\n", "\n");

        for action in ["MoveLineUp", "MoveLineDown", "DuplicateLine", "DeleteLine"] {
            assert!(app_src.contains(action), "app.rs must define and bind {}", action);
            assert!(wv_src.contains(action), "window_view.rs must handle {}", action);
        }
        assert!(
            ev_src.contains("editor.unindent_selection_or_line(tab_size)")
                && ev_src.contains("editor.indent_selection_or_line(expand_tab, tab_size)")
                && ev_src.contains("editor.insert_typed(")
                && ev_src.contains("editor.backspace_with_auto_close(")
                && ev_src.contains("editor.delete_forward_typed()"),
            "EditorView must wire Shift+Tab unindent, multiline Tab indent, and typing undo grouping"
        );
        assert!(
            fp_src.contains("Regex error:")
                && fp_src.contains("run_search_in_range")
                && fp_src.contains("replace_all_in_range")
                && fp_src.contains(".child(\"Sel\")"),
            "FindPanel must display regex syntax errors and support In-Selection search/replace"
        );
    }

    #[test]
    fn test_v0416_visual_aids_auto_close_and_no_render_metadata_io_guards() {
        let ev_src = include_str!("widgets/editor_view.rs").replace("\r\n", "\n");
        let sb_src = include_str!("widgets/sidebar_view.rs").replace("\r\n", "\n");
        let app_src = include_str!("app.rs").replace("\r\n", "\n");
        let wv_src = include_str!("window_view.rs").replace("\r\n", "\n");
        let install_sh = include_str!("../../../scripts/install-local-app.sh").replace("\r\n", "\n");

        // 1. EditorView wires matching bracket highlights, whitespace overlays, and auto-close
        assert!(
            ev_src.contains("render_matching_bracket_highlights(")
                && ev_src.contains("render_whitespace_overlays(")
                && ev_src.contains("editor.insert_with_auto_close(")
                && ev_src.contains("editor.backspace_with_auto_close("),
            "EditorView must render matching brackets, whitespace overlays, and wire auto-close brackets"
        );

        // 2. SidebarView::render must not call synchronous std::fs::metadata on the UI thread
        let sb_prod = sb_src.split("#[cfg(test)]").next().unwrap_or(&sb_src);
        let sb_code_only: String = sb_prod
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !sb_code_only.contains("std::fs::metadata("),
            "SidebarView must never call synchronous std::fs::metadata during UI rendering"
        );

        // 3. View menu parity for Show Whitespace and Auto-Close Brackets
        for action in ["ToggleShowWhitespace", "ToggleAutoCloseBrackets"] {
            assert!(app_src.contains(action), "app.rs must register {}", action);
            assert!(wv_src.contains(action), "window_view.rs must handle and display {}", action);
        }

        // 4. install-local-app.sh must sync Info.plist version from Cargo.toml
        assert!(
            install_sh.contains("CFBundleShortVersionString") && install_sh.contains("PlistBuddy"),
            "scripts/install-local-app.sh must sync Info.plist version before codesign"
        );

        // 5. Audit regression guards:
        //    - FindPanel & Dialog clipboard shortcuts must call cx.stop_propagation() to prevent
        //      macOS double-paste / double-cut via WindowView global actions.
        //    - EditorView::replace_text_in_range must disable auto-close during Vi `pending_r`.
        //    - render_whitespace_overlays must lay out each line once (using cursor_metrics_from_layout)
        //      rather than re-shaping per space character.
        //    - WindowView::handle_save pre-save check must guard against tab switches via editor_id.
        let fp_src = include_str!("widgets/find_panel.rs").replace("\r\n", "\n");
        let dlg_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");
        assert!(
            fp_src.matches("cx.stop_propagation();").count() >= 4,
            "FindPanel clipboard shortcuts (Cmd/Ctrl+A/C/X/V) must stop propagation to prevent macOS double-paste"
        );
        assert!(
            dlg_src.contains("self.handle_paste(&text, cx);\n                    }\n                    cx.stop_propagation();"),
            "Dialog clipboard shortcuts must stop propagation to prevent macOS double-paste"
        );
        assert!(
            ev_src.contains("editor.insert_with_auto_close(text, auto_close && !self.pending_r)"),
            "EditorView must suppress auto-close brackets during Vi `r` (pending_r) char replace"
        );
        assert!(
            ev_src.contains("Self::cursor_metrics_from_layout(&v_text, &layout, v_char_idx)"),
            "render_whitespace_overlays must reuse a single LineLayout per visual row"
        );
        assert!(
            wv_src.contains("let still_active = view\n                            .workspace\n                            .read(cx)\n                            .active_editor()\n                            .map(|e| e.id)\n                            == Some(editor_id);"),
            "WindowView::handle_save background conflict callback must verify editor_id is still active"
        );
    }

    #[test]
    fn test_audit_round2_goto_line_clamp_folder_rename_and_focus_guards() {
        // 1. GoToLine / jump_to_line clamps out-of-bounds line numbers, handles CRLF & empty buffer,
        //    clears selection + anchor, and scrolls into view without panicking.
        let mut ws = Workspace::new(Config::default());
        {
            let ed = ws.active_editor_mut().unwrap();
            ed.insert(0, "line1\r\nline2\r\nline3");
            ed.selection = Some(0..5);
            ed.selection_anchor = Some(0);
        }
        ws.jump_to_line(99_999);
        {
            let ed = ws.active_editor().unwrap();
            assert_eq!(ed.char_to_line_col(ed.cursor), (2, 0));
            assert!(ed.selection.is_none());
            assert!(ed.selection_anchor.is_none());
        }
        // CRLF column clamp never lands inside '\r\n'
        ws.jump_to_line_col(0, 999);
        {
            let ed = ws.active_editor().unwrap();
            assert_eq!(ed.cursor, 5, "CRLF line 0 max col must stop before \\r\\n");
        }
        // Empty buffer jump does not panic
        let mut empty_ws = Workspace::new(Config::default());
        empty_ws.jump_to_line(500);
        assert_eq!(empty_ws.active_editor().unwrap().cursor, 0);

        // 2. Folder rename updates nested open editor paths without corrupting sibling prefix matches
        let mut ed_nested = Editor::new();
        ed_nested.path = Some(std::path::PathBuf::from("/tmp/proj/src/main.rs"));
        let mut ed_sibling = Editor::new();
        ed_sibling.path = Some(std::path::PathBuf::from("/tmp/proj/src2/lib.rs"));
        let mut ed_exact = Editor::new();
        ed_exact.path = Some(std::path::PathBuf::from("/tmp/proj/notes.md"));
        ws.editors = vec![ed_nested, ed_sibling, ed_exact];

        let count = ws.update_editor_paths_for_rename(
            std::path::Path::new("/tmp/proj/src"),
            std::path::Path::new("/tmp/proj/crates"),
        );
        assert_eq!(count, 1);
        assert_eq!(
            ws.editors[0].path.as_deref(),
            Some(std::path::Path::new("/tmp/proj/crates/main.rs"))
        );
        assert_eq!(
            ws.editors[1].path.as_deref(),
            Some(std::path::Path::new("/tmp/proj/src2/lib.rs")),
            "Sibling directory sharing string prefix must remain untouched"
        );
        assert_eq!(
            ws.editors[2].path.as_deref(),
            Some(std::path::Path::new("/tmp/proj/notes.md"))
        );

        let exact_count = ws.update_editor_paths_for_rename(
            std::path::Path::new("/tmp/proj/notes.md"),
            std::path::Path::new("/tmp/proj/README.md"),
        );
        assert_eq!(exact_count, 1);
        assert_eq!(
            ws.editors[2].path.as_deref(),
            Some(std::path::Path::new("/tmp/proj/README.md"))
        );

        // 3. Structural guards for GUI GoToLine, focus/modal guards, async reload, and sidebar alerts
        let dlg_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");
        let wv_src = include_str!("window_view.rs").replace("\r\n", "\n");

        assert!(
            dlg_src.contains("DialogType::GoToLine => {\n                if let Ok(line) = self.input.text().trim().parse::<usize>() {\n                    self.workspace.update(cx, |w, cx| {\n                        w.jump_to_line(line.saturating_sub(1));\n                        w.ensure_active_editor_cursor_visible(true);\n                        cx.notify();\n                    });"),
            "DialogType::GoToLine must use clamped jump_to_line + ensure_active_editor_cursor_visible + cx.notify"
        );

        for handler in [
            "fn handle_undo(",
            "fn handle_redo(",
            "fn handle_toggle_comment(",
            "fn handle_format_document(",
            "fn handle_sort_lines(",
            "fn handle_convert_tabs_to_spaces(",
            "fn handle_convert_spaces_to_tabs(",
        ] {
            let start = wv_src.find(handler).expect(handler);
            let snippet = &wv_src[start..(start + 260).min(wv_src.len())];
            assert!(
                snippet.contains("self.dialog.is_some() || self.find_panel.read(cx).has_focus(window)"),
                "{} must guard against open modal dialogs and focused FindPanel",
                handler
            );
        }

        for handler in ["fn handle_undo(", "fn handle_redo("] {
            let start = wv_src.find(handler).expect(handler);
            let snippet = &wv_src[start..(start + 700).min(wv_src.len())];
            assert!(
                snippet.contains("w.ensure_active_editor_cursor_visible(false);")
                    && snippet.contains("w.update_outline();"),
                "{} must scroll cursor into view and refresh outline",
                handler
            );
        }

        for handler in ["fn handle_find(", "fn handle_replace(", "fn handle_reload_file("] {
            let start = wv_src.find(handler).expect(handler);
            let snippet = &wv_src[start..(start + 180).min(wv_src.len())];
            assert!(
                snippet.contains("if self.dialog.is_some()"),
                "{} must not fire while a modal dialog is open",
                handler
            );
        }

        // Manual reload uses async off-thread reload (never synchronous reload_active_editor)
        assert!(
            !wv_src.contains("w.reload_active_editor()"),
            "WindowView must use spawn_async_reload_by_id instead of synchronous reload_active_editor()"
        );
        assert!(
            wv_src.contains("w.update_editor_paths_for_rename(&target_path, &new_path);"),
            "DialogEvent::RenameItem must update nested open editor paths via update_editor_paths_for_rename"
        );
        assert!(
            wv_src.matches("w.set_alert(err_title, e.to_string());").count() >= 4,
            "Sidebar CreateFile/CreateFolder/RenameItem/DeleteItem errors must surface user-facing alerts"
        );

        // Round 3 structural guards: handle_cut and handle_paste must scroll cursor & update outline
        for handler in ["fn handle_cut(", "fn handle_paste("] {
            let start = wv_src.find(handler).expect(handler);
            let snippet = &wv_src[start..(start + 2200).min(wv_src.len())];
            assert!(
                snippet.contains("w.ensure_active_editor_cursor_visible(false);")
                    && snippet.contains("w.update_outline();"),
                "{} must scroll cursor into view and update outline after editing",
                handler
            );
        }

        // Loop 3 guard: stale DialogEvent::Close must never dismiss a newly opened follow-up Alert
        assert!(
            wv_src.contains("if this.dialog.as_ref().map(|d| d.entity_id()) != Some(dialog_entity.entity_id())"),
            "DialogEvent::Close must verify entity_id so a dismissed dialog cannot close a follow-up Alert"
        );

        // Weak-handle background loop guards: closed windows must never leak polling loops or Workspaces
        let ev_src = include_str!("widgets/editor_view.rs").replace("\r\n", "\n");
        let sb_bar_src = include_str!("widgets/status_bar.rs").replace("\r\n", "\n");
        assert!(
            ev_src.contains("let editor_view_weak = cx.entity().downgrade();")
                && sb_bar_src.contains("let status_bar_weak = cx.entity().downgrade();")
                && wv_src.contains("let workspace_for_update = workspace.downgrade();"),
            "Long-lived detached background loops must hold WeakEntity handles so closed windows release memory and stop polling"
        );

        // Pass 3 guard: Dialog network tasks must use bg_executor.spawn(...).await (never UI-blocking thread::spawn().join())
        assert!(
            !dlg_src.contains("std::thread::spawn("),
            "Dialog network/update/plugin/GDrive tasks must run on cx.background_executor() instead of blocking the UI thread via thread::spawn().join()"
        );
    }

    #[test]
    fn test_pass2_save_by_id_close_by_id_and_window_view_guards() {
        let mut ws = Workspace::new(Config::default());
        ws.active_editor_mut().unwrap().insert(0, "tab one");
        let id1 = ws.active_editor().unwrap().id;
        ws.new_tab();
        ws.active_editor_mut().unwrap().insert(0, "tab two");
        let id2 = ws.active_editor().unwrap().id;
        assert_eq!(ws.active_editor().unwrap().id, id2);

        // Saving tab 1 by ID while tab 2 is active must snapshot tab 1, never tab 2
        let target = PathBuf::from("/tmp/pass2_tab1.txt");
        let (saved_id, payload) = ws
            .prepare_editor_save_payload_by_id(id1, Some(target.clone()))
            .expect("tab 1 payload");
        assert_eq!(saved_id, id1);
        assert_eq!(payload.target_path, target);
        assert!(String::from_utf8_lossy(&payload.bytes).starts_with("tab one"));

        // Closing tab 1 by ID must leave tab 2 active
        assert!(ws.close_editor_by_id(id1));
        assert!(!ws.close_editor_by_id(id1), "Second close_editor_by_id must return false");
        assert_eq!(ws.editors.len(), 1);
        assert_eq!(ws.active_editor().unwrap().id, id2);

        // Structural regression guards for Pass 2 WindowView & EditorView fixes
        let wv_src = include_str!("window_view.rs").replace("\r\n", "\n");
        let ev_src = include_str!("widgets/editor_view.rs").replace("\r\n", "\n");
        assert!(
            wv_src.contains("let Some(cache_changed) = view")
                && wv_src.contains(".vcs_status_cache")
                && wv_src.contains(".apply_result("),
            "schedule_vcs_refresh must bail out on stale None from VcsStatusCache::apply_result"
        );
        assert!(
            wv_src.contains("Editor::read_reload_payload_with_encoding("),
            "handle_reopen_with_encoding must decode using the requested encoding off-thread"
        );
        assert!(
            !wv_src.contains("let view_handle = cx.entity().clone();"),
            "trigger_export / trigger_import must use WeakEntity instead of cloning a strong Entity handle"
        );
        assert!(
            ev_src.contains("enum DragSelectionMode"),
            "EditorView must preserve double/triple/gutter selection mode during drag"
        );
        assert!(
            !ev_src.contains("std::process::Command::new(\"/bin/sh\")\n")
                || ev_src.contains("bg_executor"),
            "EditorView shell/plugin Ex commands must run off the UI thread"
        );
    }

    #[test]
    fn test_pass3_workspace_replace_session_pinned_outline_reopen_and_dialog_guards() {
        // 1. replace_current_in_range refuses to overwrite stale shifted ranges
        let mut ws = Workspace::new(Config::default());
        ws.active_editor_mut().unwrap().insert(0, "hello world");
        let query = zee_core::search::SearchQuery {
            pattern: "hello".to_string(),
            flags: zee_core::search::SearchFlags::default(),
        };
        assert_eq!(ws.run_search(&query), 1);
        // Edit buffer before the old match without re-running search
        ws.active_editor_mut().unwrap().insert(0, "ABCDE");
        assert!(
            !ws.replace_current(&query, "XYZ"),
            "replace_current must refuse to overwrite stale shifted range 'ABCDE'"
        );
        assert_eq!(
            ws.active_editor().unwrap().rope.to_string(),
            "ABCDEhello world",
            "Stale replace must leave unrelated prefix intact and refresh search results"
        );
        // Now that search results refreshed, Replace must replace 'hello' cleanly
        assert!(ws.replace_current(&query, "XYZ"));
        assert_eq!(ws.active_editor().unwrap().rope.to_string(), "ABCDEXYZ world");

        // 2. restore_from_window_session keeps clean empty untitled tabs clean and clamps scroll_row
        let ws2 = Workspace::new(Config::default());
        let snap = ws2.to_window_session(None);
        let mut ws3 = Workspace::new(Config::default());
        let mut snap_scroll = snap;
        snap_scroll.files[0].scroll_row = 9999;
        ws3.restore_from_window_session(&snap_scroll);
        assert!(
            !ws3.active_editor().unwrap().is_modified(),
            "Restored clean empty untitled tab must NOT be falsely marked dirty"
        );
        assert_eq!(ws3.active_editor().unwrap().scroll_row, 0);

        // 3. add_editor preserves pinned-left invariant and never overwrites a pinned empty tab
        let mut ws4 = Workspace::new(Config::default());
        ws4.toggle_pin_tab(0);
        assert!(ws4.editors[0].pinned);
        let mut ed_a = Editor::new();
        ed_a.path = Some(PathBuf::from("/tmp/pass3_a.rs"));
        ed_a.insert(0, "fn a() {}");
        ws4.add_editor(ed_a);
        assert_eq!(ws4.editors.len(), 2, "Pinned empty tab must NOT be silently overwritten");
        assert!(ws4.editors[0].pinned && !ws4.editors[1].pinned);

        // 4. new_tab / next_tab / prev_tab refresh outline_nodes
        let mut ws5 = Workspace::new(Config::default());
        ws5.active_editor_mut().unwrap().insert(0, "# Heading One\nbody\n");
        ws5.update_outline();
        assert!(!ws5.outline_nodes.is_empty());
        ws5.new_tab();
        assert!(ws5.outline_nodes.is_empty(), "new_tab must clear/refresh outline_nodes");
        ws5.prev_tab();
        assert!(!ws5.outline_nodes.is_empty(), "prev_tab must refresh outline_nodes");
        ws5.next_tab();
        assert!(ws5.outline_nodes.is_empty(), "next_tab must refresh outline_nodes");

        // 5. reopen_closed_tab focuses existing open tab instead of creating duplicate buffers
        let temp_dir = std::env::temp_dir().join(format!("zee_pass3_reopen_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let fpath = temp_dir.join("dup.txt");
        std::fs::write(&fpath, "hello").unwrap();
        let mut ws6 = Workspace::new(Config::default());
        ws6.add_editor(Editor::from_file(&fpath).unwrap());
        ws6.close_active_editor();
        // Reopen file manually, then press Cmd+Shift+T
        ws6.add_editor(Editor::from_file(&fpath).unwrap());
        assert_eq!(ws6.editors.len(), 1);
        assert!(ws6.reopen_closed_tab());
        assert_eq!(
            ws6.editors.len(),
            1,
            "reopen_closed_tab must focus existing tab rather than creating a duplicate buffer"
        );
        let _ = std::fs::remove_dir_all(&temp_dir);

        // 6. Structural guards for Pass 3 Dialog fixes
        let dlg_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");
        assert!(dlg_src.contains("registry_pending_refresh"));
        assert!(dlg_src.contains("plugin_action_error"));
        assert!(dlg_src.contains("gdrive_generation"));
        assert!(dlg_src.contains("self.plugin_tab == 1 && self.plugin_show_add_repo"));

        // 7. Pass 4 guards: Windows/Linux clipboard & redo keybindings exist in app.rs
        let app_src = include_str!("app.rs").replace("\r\n", "\n");
        for chord in ["\"ctrl-shift-z\"", "\"ctrl-x\"", "\"ctrl-c\"", "\"ctrl-v\""] {
            assert!(
                app_src.contains(chord),
                "Windows/Linux keybindings in app.rs must bind {}",
                chord
            );
        }
    }

    #[test]
    fn test_recent_bugfixes_comprehensive_gui_regression_coverage() {
        // 1. restore_from_window_session preserves unsaved edits on a read-only file and groups Undo
        let temp_dir = std::env::temp_dir().join(format!("zee_gui_ro_restore_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let ro_path = temp_dir.join("locked.txt");
        std::fs::write(&ro_path, "disk original").unwrap();
        let mut perms = std::fs::metadata(&ro_path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_path, perms).unwrap();

        let session = zee_core::session::WindowSession {
            window_state: None,
            root_folder: None,
            sidebar_visible: false,
            sidebar_tab: "files".to_string(),
            expanded_folders: vec![],
            files: vec![zee_core::session::SessionEditorState {
                path: Some(ro_path.clone()),
                cursor: 5,
                scroll_row: 999,
                is_modified: true,
                unsaved_content: Some("unsaved edits".to_string()),
                pinned: false,
            }],
            active_index: 0,
        };
        let mut ws_ro = Workspace::new(Config::default());
        ws_ro.restore_from_window_session(&session);
        {
            let ed = ws_ro.active_editor_mut().expect("restored editor");
            assert_eq!(ed.rope.to_string(), "unsaved edits", "Unsaved edits must NOT be dropped on read-only file");
            assert!(ed.read_only, "read_only flag must remain true after restore");
            assert!(ed.is_modified());
            assert_eq!(ed.scroll_row, 0, "scroll_row must be clamped");
            // Single atomic Undo (once writable) reverts cleanly to disk original
            ed.read_only = false;
            ed.undo();
            assert_eq!(ed.rope.to_string(), "disk original", "Restore delete+insert must undo in 1 step");
        }
        let mut restore_perms = std::fs::metadata(&ro_path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        restore_perms.set_readonly(false);
        let _ = std::fs::set_permissions(&ro_path, restore_perms);

        // 2. add_editor with pinned=true inserts at pinned_count() (preserving pinned-left invariant)
        let mut ws_pin = Workspace::new(Config::default());
        ws_pin.active_editor_mut().unwrap().insert(0, "unpinned tab");
        let mut pinned_ed = Editor::new();
        pinned_ed.pinned = true;
        pinned_ed.insert(0, "pinned tab");
        ws_pin.add_editor(pinned_ed);
        assert_eq!(ws_pin.editors.len(), 2);
        assert!(ws_pin.editors[0].pinned, "Pinned editor must be inserted left of unpinned tabs");
        assert!(!ws_pin.editors[1].pinned);
        assert_eq!(ws_pin.active_editor_index, 0);

        // 3. reload_config_with_appearance resolves `os-default` to Light/Dark GUI theme (never Terminal Default)
        {
            static CFG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _lock = CFG_LOCK.lock().unwrap();
            let cfg_dir = temp_dir.join("cfg");
            std::fs::create_dir_all(&cfg_dir).unwrap();
            std::fs::write(cfg_dir.join("config.toml"), "theme = \"os-default\"\n").unwrap();
            zee_core::config::Config::set_custom_config_dir(Some(cfg_dir));

            let mut ws_theme = Workspace::new(Config::default());
            ws_theme.reload_config_with_appearance(gpui::WindowAppearance::Light);
            assert_ne!(
                ws_theme.theme.meta.name, "Terminal Default",
                "GUI reload_config must never apply TUI-only Terminal Default for os-default"
            );
            assert!(
                ws_theme.theme.meta.name.to_lowercase().contains("light"),
                "os-default under Light appearance must resolve to a Light theme, got {}",
                ws_theme.theme.meta.name
            );

            zee_core::config::Config::set_custom_config_dir(None);
        }

        // 4. search_next / search_prev clamp stale OOB find_results without panicking
        let mut ws_search = Workspace::new(Config::default());
        {
            let ed = ws_search.active_editor_mut().unwrap();
            ed.insert(0, "short");
            ed.find_results = vec![zee_core::search::Match { char_range: 500..510 }];
            ed.current_match_idx = Some(42);
        }
        let _ = ws_search.search_prev();
        assert!(ws_search.active_editor().unwrap().cursor <= 5);
        let _ = ws_search.search_next();
        assert!(ws_search.active_editor().unwrap().cursor <= 5);

        // 5. set_vcs_status caches vcs_root_is_workspace_root accurately
        let mut ws_vcs = Workspace::new(Config::default());
        ws_vcs.file_tree.set_root(&temp_dir);
        ws_vcs.set_vcs_status(zee_core::vcs::VcsStatus {
            is_repo: true,
            repo_root: temp_dir.to_string_lossy().into_owned(),
            branch: "main".to_string(),
            ..Default::default()
        });
        assert!(ws_vcs.vcs_root_is_workspace_root);
        let parent_dir = temp_dir.parent().unwrap().to_path_buf();
        ws_vcs.set_vcs_status(zee_core::vcs::VcsStatus {
            is_repo: true,
            repo_root: parent_dir.to_string_lossy().into_owned(),
            branch: "main".to_string(),
            ..Default::default()
        });
        assert!(!ws_vcs.vcs_root_is_workspace_root);
        ws_vcs.set_vcs_status(zee_core::vcs::VcsStatus::default());
        assert!(!ws_vcs.vcs_root_is_workspace_root);

        // 6. Structural guards for Pass 1-4 GUI behavioral fixes
        let ev_src = include_str!("widgets/editor_view.rs").replace("\r\n", "\n");
        let ev_new_start = ev_src.find("pub fn new(").unwrap();
        let ev_new_end = ev_src[ev_new_start..].find("Self {").unwrap() + ev_new_start;
        let ev_new_body = &ev_src[ev_new_start..ev_new_end];
        assert!(
            !ev_new_body.contains("if !vi_enabled"),
            "EditorView::new IME polling must remain active in normal mode (not gated on vi_mode)"
        );

        let dlg_src = include_str!("widgets/dialog.rs").replace("\r\n", "\n");
        assert!(
            dlg_src.contains("Some(UpdateStatus::Downloading)"),
            "Update dialog must block dismissing mid-download"
        );
        assert!(
            dlg_src.contains("if zee_core::gdrive::GDriveManager::has_configured_credentials()"),
            "GoogleDrive Escape in setup view must close dialog when credentials are unconfigured"
        );

        let tab_src = include_str!("widgets/tab_bar.rs").replace("\r\n", "\n");
        assert!(
            tab_src.contains("pending_auto_scroll"),
            "TabBar must defer active-tab auto-scroll until layout metrics refresh"
        );

        let fp_src = include_str!("widgets/find_panel.rs").replace("\r\n", "\n");
        assert!(
            fp_src.contains("ensure_results_fresh_for_active_editor"),
            "FindPanel must refresh stale search results when navigating matches after switching tabs"
        );

        let wv_src = include_str!("window_view.rs").replace("\r\n", "\n");
        assert!(
            wv_src.contains("fn restore_editor_focus(&self"),
            "WindowView must restore focus via self.window_handle (multi-window safe)"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_gui_cursor_and_ime_contrast_all_builtin_themes() {
        fn rel_lum((r, g, b): (u8, u8, u8)) -> f64 {
            let chan = |v: u8| {
                let s = (v as f64) / 255.0;
                if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * chan(r) + 0.7152 * chan(g) + 0.0722 * chan(b)
        }
        fn contrast(c1: (u8, u8, u8), c2: (u8, u8, u8)) -> f64 {
            let (l1, l2) = (rel_lum(c1), rel_lum(c2));
            let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
            (hi + 0.05) / (lo + 0.05)
        }

        // Verify EditorView uses theme-adaptive high-contrast IME cursor colors (burnt orange on Light, amber on Dark)
        let ev_src = include_str!("widgets/editor_view.rs").replace("\r\n", "\n");
        assert!(
            ev_src.contains("gpui::rgb(0xc2410c)") && ev_src.contains("gpui::rgb(0xffa726)"),
            "GUI EditorView must use high-contrast burnt orange (0xc2410c) on Light themes and amber (0xffa726) on Dark themes for IME cursor"
        );

        for theme in zee_core::theme::Theme::builtins() {
            if theme.meta.name == "Terminal Default" {
                continue;
            }
            let bg = theme.editor.background.to_rgb_tuple();
            let cl = theme.editor.current_line.unwrap_or(theme.editor.background).to_rgb_tuple();
            let cur = theme.editor.cursor.to_rgb_tuple();
            let vi_cur = theme.editor.vi_command_cursor().to_rgb_tuple();
            let is_light = (bg.0 as u32 * 299 + bg.1 as u32 * 587 + bg.2 as u32 * 114) > 140_000;
            let ime_cur = if is_light { (0xc2, 0x41, 0x0c) } else { (0xff, 0xa7, 0x26) };

            assert!(
                contrast(cur, bg) >= 5.0 && contrast(cur, cl) >= 5.0,
                "GUI theme '{}' insert cursor contrast too low ({:.2}:1 / {:.2}:1)",
                theme.meta.name, contrast(cur, bg), contrast(cur, cl)
            );
            assert!(
                contrast(vi_cur, bg) >= 5.0 && contrast(vi_cur, cl) >= 5.0,
                "GUI theme '{}' Vi block cursor contrast too low ({:.2}:1 / {:.2}:1)",
                theme.meta.name, contrast(vi_cur, bg), contrast(vi_cur, cl)
            );
            assert!(
                contrast(ime_cur, bg) >= 4.0 && contrast(ime_cur, cl) >= 3.8,
                "GUI theme '{}' IME cursor contrast too low ({:.2}:1 / {:.2}:1)",
                theme.meta.name, contrast(ime_cur, bg), contrast(ime_cur, cl)
            );
            assert!(
                contrast(theme.ui.dialog_border.to_rgb_tuple(), theme.ui.dialog_bg.to_rgb_tuple()) >= 2.5,
                "GUI theme '{}' dialog_border vs dialog_bg contrast too low",
                theme.meta.name
            );
        }
    }
}


