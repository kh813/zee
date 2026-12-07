//! Top-level GPUI window view coordinating editor, sidebar, tab bar, menus, dialogs, and actions.
//!
//! # UI Main-Thread Responsiveness Architecture
//! All GPUI `WindowView` callbacks execute on the platform UI main thread (AppKit main thread on
//! macOS, Win32 UI thread on Windows, Wayland/X11 event loop on Linux). Blocking this thread even
//! briefly triggers OS freeze indicators (macOS spinning beachball, Windows "Not Responding").
//!
//! Three design invariants enforce main-thread responsiveness during file save & menu updates:
//! 1. **Native GPUI save picker + reentrancy guard**: Save / Save As dialogs use GPUI's native
//!    `cx.prompt_for_new_path` (which integrates cleanly with GPUI's platform window loop on macOS,
//!    Windows, and Linux) instead of `rfd::AsyncFileDialog`, and are guarded by
//!    `WindowView::save_dialog_in_flight` so rapid repeated `Cmd+S`/`Ctrl+S` cannot attach
//!    conflicting modal sheets to the same `NSWindow`.
//! 2. **Non-blocking two-phase async save**: `spawn_async_save` snapshots and encodes the buffer
//!    in memory on the UI thread (`Workspace::prepare_active_editor_save_payload`), performs all
//!    blocking disk I/O, first-time syntax detection (`Editor::detect_syntax`), and Google Drive
//!    metadata detection (`GDriveManager::is_gdrive_path`) on `cx.background_executor()`, and
//!    acknowledges completion on the UI thread via `Workspace::complete_editor_save` matched by
//!    unique `Editor::id` and `(snapshot_undo_len, snapshot_fingerprint)`.
//! 3. **Background-refreshed VCS status cache**: `update_native_menus` and `SidebarView` never
//!    spawn synchronous VCS subprocesses on the UI thread; instead [`VcsStatusCache`] refreshes
//!    stale entries asynchronously on `cx.background_executor()` through the active `vcs_provider`
//!    Lua plugin.

use std::path::{Path, PathBuf};
use gpui::*;
#[allow(unused_imports)]
use gpui::prelude::FluentBuilder;
use zee_core::config::Config;
use zee_core::i18n::I18n;
use crate::widgets::editor_view::EditorView;
use crate::widgets::tab_bar::{
    DraggedTab, DraggedTabGhost, GlobalTabDragState, TabBar, TabBarEvent, TearOffPreviewView,
    compute_tab_insert_slot, find_display_id_for_global_point, hit_test_window_stack,
    screen_display_origin, window_content_screen_origin, window_outer_screen_bounds,
};
use crate::widgets::status_bar::StatusBar;
use crate::widgets::{ui_font_family, with_alpha};
use crate::widgets::find_panel::{FindPanel, FindPanelEvent};
use crate::widgets::sidebar_view::SidebarView;
use crate::workspace::Workspace;
use crate::app::*;
use zee_core::buffer::Editor;

#[cfg(not(target_os = "macos"))]
use crate::widgets::menu_bar::{MenuBar, SubmenuId};

use crate::widgets::dialog::{Dialog, DialogType, DialogEvent, UnsavedChangesIntent, ExternalChangeIntent};

/// Caches VCS repository status (`is_repo`, branch, recent commits) keyed by
/// `(root_path, plugins_version)` so the UI main thread never blocks on VCS plugin probes.
///
/// # Design & Concurrency Invariants
/// - `cached_key`: `(root_path, plugins_version)` for which `status` was computed.
/// - `in_flight_key`: prevents spawning duplicate concurrent VCS queries while a background
///   query is already running for the same key.
/// - `generation`: incremented by [`Self::invalidate`] (e.g. after VCS actions, plugin reloads,
///   or file-tree refreshes) so older in-flight results are discarded instead of clobbering
///   newer state.
#[derive(Debug, Default, Clone)]
pub(crate) struct VcsStatusCache {
    cached_key: Option<(PathBuf, usize)>,
    status: zee_core::vcs::VcsStatus,
    in_flight_key: Option<(PathBuf, usize)>,
    generation: u64,
}

#[allow(dead_code)]
impl VcsStatusCache {
    /// Returns the cached [`zee_core::vcs::VcsStatus`] if `key` matches, otherwise default.
    pub(crate) fn status_for(&self, key: &(PathBuf, usize)) -> zee_core::vcs::VcsStatus {
        if self.cached_key.as_ref() == Some(key) {
            return self.status.clone();
        }
        zee_core::vcs::VcsStatus::default()
    }

    /// Returns `true` if `key` is neither cached nor currently being refreshed in the background.
    pub(crate) fn needs_refresh(&self, key: &(PathBuf, usize)) -> bool {
        self.cached_key.as_ref() != Some(key) && self.in_flight_key.as_ref() != Some(key)
    }

    /// Marks `key` as in-flight and returns the current cache generation token to pass back to
    /// [`Self::apply_result`].
    pub(crate) fn begin_refresh(&mut self, key: (PathBuf, usize)) -> u64 {
        self.in_flight_key = Some(key);
        self.generation
    }

    /// Applies the result of a background VCS status query if it still matches the latest
    /// in-flight key and generation. Returns `None` when the response is stale and must be
    /// ignored, or `Some(changed)` when accepted into the cache.
    pub(crate) fn apply_result(
        &mut self,
        key: (PathBuf, usize),
        generation: u64,
        status: zee_core::vcs::VcsStatus,
    ) -> Option<bool> {
        if generation != self.generation || self.in_flight_key.as_ref() != Some(&key) {
            return None;
        }
        let prev = self.status_for(&key);
        self.in_flight_key = None;
        self.cached_key = Some(key);
        self.status = status;
        Some(prev != self.status)
    }

    /// Directly stores a known-fresh VCS status (e.g. computed atomically during async folder open)
    /// and bumps generation so any older in-flight probes are discarded.
    pub(crate) fn set_cached(&mut self, key: (PathBuf, usize), status: zee_core::vcs::VcsStatus) {
        self.in_flight_key = None;
        self.cached_key = Some(key);
        self.status = status;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Invalidates cached and in-flight state so the next refresh re-queries VCS status.
    pub(crate) fn invalidate(&mut self) {
        self.cached_key = None;
        self.in_flight_key = None;
        self.generation = self.generation.wrapping_add(1);
    }
}

/// Resolves the initial directory and optional suggested filename passed to GPUI's native
/// `cx.prompt_for_new_path(directory, suggested_name)` dialog.
///
/// Priority for initial directory:
/// 1. Parent directory of `active_path` (when it exists on disk).
/// 2. Workspace `root_path` (when it exists on disk).
/// 3. Fallback to [`zee_core::file_tree::user_root_dir`].
pub(crate) fn resolve_save_prompt_defaults(
    active_path: Option<&Path>,
    active_syntax: Option<&zee_core::syntax::SyntaxHighlighter>,
    root_path: &Path,
    has_custom_root: bool,
) -> (PathBuf, Option<String>) {
    let suggested_name = active_path
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .or_else(|| Some(zee_core::buffer::default_untitled_save_filename(active_syntax)));

    if let Some(parent) = active_path.and_then(|p| p.parent()) {
        if !parent.as_os_str().is_empty() && parent.is_dir() {
            return (parent.to_path_buf(), suggested_name);
        }
    }

    if (has_custom_root || root_path.is_dir()) && root_path.is_dir() {
        return (root_path.to_path_buf(), suggested_name);
    }

    (zee_core::file_tree::user_root_dir(), suggested_name)
}

pub struct WindowView {
    window_handle: AnyWindowHandle,
    config: Config,
    i18n: I18n,
    pub(crate) workspace: Entity<Workspace>,
    editor: Entity<EditorView>,
    sidebar: Entity<SidebarView>,
    tab_bar: Entity<TabBar>,
    status_bar: Entity<StatusBar>,
    find_panel: Entity<FindPanel>,
    #[cfg(not(target_os = "macos"))]
    menu_bar: Entity<MenuBar>,
    dialog: Option<Entity<Dialog>>,
    tab_context_menu: Option<(usize, Point<Pixels>)>,
    tab_list_dropdown: Option<Pixels>,
    last_window_title: String,
    focus_handle: FocusHandle,
    plugins_version: usize,
    last_menu_state: (usize, usize, usize, bool),
    /// Tracks the last observed `workspace.file_tree.root_path` so any root-folder change
    /// automatically invalidates and refreshes VCS status.
    last_root_path: PathBuf,
    /// Asynchronous cache of VCS repository status so the UI thread never blocks on plugin I/O.
    vcs_status_cache: VcsStatusCache,
    /// Reentrancy guard preventing overlapping native Save / Save As dialogs on the same window.
    save_dialog_in_flight: bool,
    /// Reentrancy guard preventing overlapping native Open File / Open Folder dialogs.
    open_dialog_in_flight: bool,
    /// Reentrancy guard preventing overlapping background external-file-change probes.
    external_check_in_flight: bool,
    /// Monotonic counter so stale background folder loads never overwrite a newer selection.
    folder_load_generation: u64,
    /// Optional explicit encoding requested by `ReopenWithEncoding` while an Unsaved Changes
    /// confirmation modal is open for that editor.
    pending_reopen_encoding: Option<(u64, zee_core::Encoding)>,
}

impl WindowView {
    pub fn new(config: Config, i18n: I18n, workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (plugins_version, initial_root_path) = {
            let ws = workspace.read(cx);
            (ws.plugins_version, ws.file_tree.root_path.clone())
        };
        let editor = cx.new(|cx| EditorView::new(workspace.clone(), cx));
        let sidebar = cx.new(|cx| SidebarView::new(workspace.clone(), i18n.clone(), cx));
        let tab_bar = cx.new(|cx| TabBar::new(workspace.clone(), cx));
        let status_bar = cx.new(|cx| StatusBar::new(workspace.clone(), cx));
        let find_panel = cx.new(|cx| FindPanel::new(workspace.clone(), cx));
        #[cfg(not(target_os = "macos"))]
        let menu_bar = cx.new(|cx| MenuBar::new(workspace.clone(), i18n.clone(), cx));
        
        workspace.update(cx, |w, _| w.update_outline());
        
        let focus_handle = cx.focus_handle();
        
        // Focus the editor by default
        editor.update(cx, |editor, cx| {
            editor.focus_handle.focus(window, cx);
        });

        // Periodic background update check (waits 3 minutes after launch, then checks every 24h via cache)
        let workspace_for_update = workspace.downgrade();
        let bg_executor = cx.background_executor().clone();
        let include_prerelease = workspace.read(cx).config.include_prerelease;
        cx.spawn(move |_, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                smol::Timer::after(std::time::Duration::from_secs(180)).await;
                loop {
                    if workspace_for_update.upgrade().is_none() {
                        break;
                    }
                    let update = bg_executor.spawn(async move {
                        zee_core::selfupdate::check_background_update(zee_core::selfupdate::AppType::Gui, include_prerelease)
                    }).await;
                    if let Some(new_ver) = update {
                        if workspace_for_update
                            .update(&mut cx.clone(), |w, cx| {
                                w.available_update = Some(new_ver);
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    smol::Timer::after(std::time::Duration::from_secs(4 * 3600)).await;
                }
            }
        }).detach();

        cx.observe(&workspace, |this, workspace, cx| {
            #[allow(unused_mut)]
            let mut menu_changed = false;
            let (plugins_ver, w_config) = {
                let w = workspace.read(cx);
                (w.plugins_version, w.config.clone())
            };
            if this.plugins_version != plugins_ver {
                this.plugins_version = plugins_ver;
                menu_changed = true;
            }
            if this.config.word_wrap != w_config.word_wrap {
                this.config.word_wrap = w_config.word_wrap;
                menu_changed = true;
            }
            if this.config.show_whitespace != w_config.show_whitespace {
                this.config.show_whitespace = w_config.show_whitespace;
                menu_changed = true;
            }
            if this.config.auto_close_brackets != w_config.auto_close_brackets {
                this.config.auto_close_brackets = w_config.auto_close_brackets;
                menu_changed = true;
            }
            if this.config.line_numbers != w_config.line_numbers {
                this.config.line_numbers = w_config.line_numbers;
                menu_changed = true;
            }
            if this.config.vi_mode != w_config.vi_mode {
                this.config.vi_mode = w_config.vi_mode;
                menu_changed = true;
            }
            if this.config.trim_trailing_whitespace != w_config.trim_trailing_whitespace {
                this.config.trim_trailing_whitespace = w_config.trim_trailing_whitespace;
                menu_changed = true;
            }
            if this.config.ensure_final_newline != w_config.ensure_final_newline {
                this.config.ensure_final_newline = w_config.ensure_final_newline;
                menu_changed = true;
            }
            if this.config.theme != w_config.theme {
                this.config.theme = w_config.theme.clone();
                menu_changed = true;
            }
            if this.config.language != w_config.language {
                this.config.language = w_config.language.clone();
                this.i18n = I18n::load(&this.config.language);
                this.sidebar.update(cx, |sb, cx| {
                    sb.i18n = this.i18n.clone();
                    cx.notify();
                });
                #[cfg(not(target_os = "macos"))]
                this.menu_bar.update(cx, |mb, cx| {
                    mb.set_i18n(this.i18n.clone(), cx);
                });
                if let Some(dialog) = &this.dialog {
                    dialog.update(cx, |d, cx| {
                        d.set_i18n(this.i18n.clone(), cx);
                    });
                }
                menu_changed = true;
            }
            let (current_probe_dir, current_state, active_idx_changed) = {
                let ws_ref = workspace.read(cx);
                let active_editor = ws_ref.active_editor();
                let st = (
                    ws_ref.active_editor_index,
                    active_editor.map(|e| e.undo_stack.len()).unwrap_or(0),
                    active_editor.map(|e| e.redo_stack.len()).unwrap_or(0),
                    active_editor.map(|e| e.selection.is_some()).unwrap_or(false),
                );
                (
                    ws_ref.active_vcs_probe_dir(),
                    st,
                    this.last_menu_state.0 != ws_ref.active_editor_index,
                )
            };
            // Switching active editor tab clears any sidebar-pinned History repo so History
            // automatically follows the active file's enclosing repository in multi-repo folders.
            if active_idx_changed && workspace.read(cx).vcs_selected_dir.is_some() {
                workspace.update(cx, |w, _| {
                    w.vcs_selected_dir = None;
                });
            }
            let effective_probe_dir = workspace.read(cx).active_vcs_probe_dir();
            let probe_changed = this.last_root_path != effective_probe_dir || current_probe_dir != effective_probe_dir;
            if probe_changed {
                this.last_root_path = effective_probe_dir;
                this.vcs_status_cache.invalidate();
            }
            if menu_changed || probe_changed || this.last_menu_state != current_state {
                this.last_menu_state = current_state;
                this.update_native_menus(cx);
            }
            // Drain any queued Workspace alert (e.g. binary file open refusal) when no modal
            // dialog is currently active; if a dialog is open (e.g. FuzzyFinder), it will be
            // drained as soon as DialogEvent::Close dismisses the current dialog.
            if this.dialog.is_none() && workspace.read(cx).pending_alert.is_some() {
                if let Some((title, message)) = workspace.update(cx, |w, _| w.take_pending_alert()) {
                    this.show_dialog(DialogType::Message { title, message }, None, cx);
                }
            }
            cx.notify();
        }).detach();

        #[cfg(not(target_os = "macos"))]
        cx.observe(&menu_bar, |_, _, cx| {
            cx.notify();
        }).detach();

        let view_weak = cx.weak_entity();
        window.observe_window_appearance(move |window, cx| {
            if let Some(view) = view_weak.upgrade() {
                view.update(cx, |this, cx| {
                    if zee_core::theme::is_default_theme(&this.config.theme) {
                        let theme_to_use = crate::app::resolve_theme(&this.config, window.appearance());
                        this.workspace.update(cx, |w, cx| {
                            w.theme = theme_to_use;
                            cx.notify();
                        });
                        this.update_native_menus(cx);
                        cx.notify();
                    }
                });
            }
        }).detach();

        cx.observe_window_bounds(window, move |_, window, _| {
            let state = crate::app::window_bounds_to_state(window.window_bounds());
            let _ = state.save();
        }).detach();

        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.schedule_external_change_check(cx);
            }
        }).detach();

        // Set initial dynamic OS window title
        let initial_window_title = workspace.read(cx).compute_window_title();
        window.set_window_title(&initial_window_title);

        // Guard OS window close button (red X) when unsaved tabs exist
        let view_weak_close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let Some(view) = view_weak_close.upgrade() else {
                return true;
            };
            let dirty_info = view.update(cx, |this, cx| {
                let mut found: Option<(usize, String)> = None;
                this.workspace.update(cx, |w, cx| {
                    for (idx, ed) in w.editors.iter().enumerate() {
                        if ed.is_modified() {
                            let filename = ed
                                .path
                                .as_ref()
                                .map(|p| p.to_string_lossy().into_owned())
                                .unwrap_or_else(|| this.i18n.get("status.no_name").to_string());
                            w.active_editor_index = idx;
                            cx.notify();
                            found = Some((idx, filename));
                            break;
                        }
                    }
                });
                if let Some((_, filename)) = found {
                    this.show_dialog(
                        DialogType::UnsavedChanges {
                            filename,
                            intent: UnsavedChangesIntent::CloseWindow,
                        },
                        Some(window),
                        cx,
                    );
                    true
                } else {
                    false
                }
            });
            if dirty_info {
                window.activate_window();
                false
            } else {
                // Closing the last window via the OS close button (especially on Windows/Linux)
                // bypasses the Quit/Exit action, so persist window bounds and GUI session here
                // while passing the active window handle directly to avoid re-entering update_window.
                if cx.windows().len() <= 1 {
                    let ws_entity = view.read(cx).workspace.clone();
                    let state = crate::app::window_bounds_to_state(window.window_bounds());
                    crate::app::persist_session_on_exit_or_last_close(
                        Some((window.window_handle(), &ws_entity, Some(state))),
                        cx,
                    );
                }
                true
            }
        });

        cx.subscribe(&tab_bar, |this, _tab_bar, event: &TabBarEvent, cx| {
            match event {
                TabBarEvent::Select(idx) => {
                    this.tab_context_menu = None;
                    this.tab_list_dropdown = None;
                    this.workspace.update(cx, |w, cx| {
                        w.active_editor_index = *idx;
                        cx.notify();
                    });
                    this.update_native_menus(cx);
                    this.schedule_external_change_check(cx);
                }
                TabBarEvent::New => {
                    this.tab_context_menu = None;
                    this.tab_list_dropdown = None;
                    this.workspace.update(cx, |w, cx| {
                        w.new_tab();
                        cx.notify();
                    });
                }
                TabBarEvent::Close(idx) => {
                    this.tab_context_menu = None;
                    this.tab_list_dropdown = None;
                    let idx = *idx;
                    let is_modified = this.workspace.read(cx).editors.get(idx).map(|e| e.is_modified()).unwrap_or(false);
                    if is_modified {
                        this.workspace.update(cx, |w, cx| {
                            w.active_editor_index = idx;
                            cx.notify();
                        });
                        let filename = this.workspace.read(cx).editors[idx].path.as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or(this.i18n.get("status.no_name").to_string());
                        this.show_dialog(DialogType::UnsavedChanges { filename, intent: UnsavedChangesIntent::CloseTab }, None, cx);
                    } else {
                        this.workspace.update(cx, |w, cx| {
                            w.close_editor(idx);
                            cx.notify();
                        });
                        // Keep the window open even when closing its last tab (per app_specs.md).
                        this.update_native_menus(cx);
                    }
                }
                TabBarEvent::TogglePin(idx) => {
                    this.tab_context_menu = None;
                    this.tab_list_dropdown = None;
                    let idx = *idx;
                    this.workspace.update(cx, |w, cx| {
                        w.toggle_pin_tab(idx);
                        cx.notify();
                    });
                    this.update_native_menus(cx);
                }
                TabBarEvent::ContextMenu { tab_index, position } => {
                    this.tab_list_dropdown = None;
                    this.tab_context_menu = Some((*tab_index, *position));
                    cx.notify();
                }
                TabBarEvent::ToggleTabListDropdown { anchor_x } => {
                    this.tab_context_menu = None;
                    if this.tab_list_dropdown.is_some() {
                        this.tab_list_dropdown = None;
                    } else {
                        this.tab_list_dropdown = Some(*anchor_x);
                    }
                    cx.notify();
                }
            }
        }).detach();

        cx.subscribe(&sidebar, |this, _sidebar, event: &crate::widgets::sidebar_view::SidebarEvent, cx| {
            match event {
                crate::widgets::sidebar_view::SidebarEvent::NewFile(parent) => {
                    this.show_dialog(DialogType::NewFile { parent_dir: parent.clone() }, None, cx);
                }
                crate::widgets::sidebar_view::SidebarEvent::NewFolder(parent) => {
                    this.show_dialog(DialogType::NewFolder { parent_dir: parent.clone() }, None, cx);
                }
                crate::widgets::sidebar_view::SidebarEvent::OpenAsRoot(dir) => {
                    this.open_folder_async(dir.clone(), cx);
                }
                crate::widgets::sidebar_view::SidebarEvent::Rename(target) => {
                    this.show_dialog(DialogType::Rename { target_path: target.clone() }, None, cx);
                }
                crate::widgets::sidebar_view::SidebarEvent::Delete(target) => {
                    this.show_dialog(DialogType::ConfirmDelete { target_path: target.clone() }, None, cx);
                }
                crate::widgets::sidebar_view::SidebarEvent::Refresh => {
                    this.vcs_status_cache.invalidate();
                    this.workspace.update(cx, |w, cx| {
                        w.file_tree.refresh();
                        w.update_outline();
                        cx.notify();
                    });
                    this.update_native_menus(cx);
                }
                crate::widgets::sidebar_view::SidebarEvent::ToggleShowHidden => {
                    this.workspace.update(cx, |w, cx| {
                        let new_val = w.file_tree.toggle_show_hidden();
                        w.config.show_hidden = new_val;
                        let _ = zee_core::config::Config::save_show_hidden(new_val);
                        cx.notify();
                    });
                }
                crate::widgets::sidebar_view::SidebarEvent::VcsAction { action_id, repo_root, path, is_root, is_dir, is_repo } => {
                    this.execute_vcs_action(action_id.clone(), repo_root.clone(), path.clone(), *is_root, *is_dir, *is_repo, cx);
                }
                crate::widgets::sidebar_view::SidebarEvent::VcsCommitClick { hash } => {
                    let (root_path, vcs_source) = {
                        let ws = this.workspace.read(cx);
                        (
                            ws.vcs_repo_root
                                .clone()
                                .unwrap_or_else(|| ws.file_tree.root_path.clone()),
                            ws.plugin_manager.vcs_plugin_source(),
                        )
                    };
                    let Some(vcs) = vcs_source else {
                        return;
                    };
                    let hash_owned = hash.clone();
                    let bg_executor = cx.background_executor().clone();
                    cx.spawn(move |this_weak: WeakEntity<Self>, cx: &mut AsyncApp| {
                        let mut cx = cx.clone();
                        async move {
                            let hash_bg = hash_owned.clone();
                            let details_res = bg_executor
                                .spawn(async move {
                                    vcs.vcs_commit_details(&root_path, &hash_bg)
                                })
                                .await;
                            let _ = this_weak.update(&mut cx, |view, cx| {
                                match details_res {
                                    Ok(details) => {
                                        view.show_dialog(
                                            DialogType::Message {
                                                title: format!("Commit {}", hash_owned),
                                                message: details,
                                            },
                                            None,
                                            cx,
                                        );
                                    }
                                    Err(err) => {
                                        view.show_dialog(
                                            DialogType::Message {
                                                title: format!("Commit {}", hash_owned),
                                                message: format!("{:#}", err),
                                            },
                                            None,
                                            cx,
                                        );
                                    }
                                }
                            });
                        }
                    })
                    .detach();
                }
            }
        }).detach();

        cx.subscribe(&find_panel, |this, _find_panel, event: &FindPanelEvent, cx| {
            match event {
                FindPanelEvent::Close => {
                    this.restore_editor_focus(cx);
                }
            }
        }).detach();

        let mut view = Self {
            window_handle: window.window_handle(),
            config,
            i18n,
            workspace,
            editor,
            sidebar,
            tab_bar,
            status_bar,
            find_panel,
            #[cfg(not(target_os = "macos"))]
            menu_bar,
            dialog: None,
            tab_context_menu: None,
            tab_list_dropdown: None,
            last_window_title: initial_window_title,
            focus_handle,
            plugins_version,
            last_menu_state: (0, 0, 0, false),
            last_root_path: initial_root_path,
            vcs_status_cache: VcsStatusCache::default(),
            save_dialog_in_flight: false,
            open_dialog_in_flight: false,
            external_check_in_flight: false,
            folder_load_generation: 0,
            pending_reopen_encoding: None,
        };
        // Prime VCS status cache asynchronously on startup without blocking the UI thread.
        view.schedule_vcs_refresh(cx);
        // Surface any alert queued before window creation (e.g. binary file passed via CLI/Finder)
        if view.workspace.read(cx).pending_alert.is_some() {
            if let Some((title, message)) = view.workspace.update(cx, |w, _| w.take_pending_alert()) {
                view.show_dialog(DialogType::Message { title, message }, Some(window), cx);
            }
        }
        view
    }

    fn dismiss_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        self.workspace.update(cx, |w, _| {
            w.modal_open = false;
        });
        cx.notify();
    }

    /// Defers restoring keyboard focus to this specific window's editor view (never targeting an
    /// unrelated `cx.active_window()` in multi-window sessions) to avoid GPUI update re-entrancy.
    fn restore_editor_focus(&self, cx: &mut Context<Self>) {
        let window_handle = self.window_handle;
        let editor = self.editor.clone();
        cx.spawn(move |_, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let _ = cx.update(|cx| {
                    let _ = cx.update_window(window_handle, |_any_view, window, cx| {
                        editor.update(cx, |editor, cx| {
                            editor.focus_handle.focus(window, cx);
                        });
                    });
                });
            }
        })
        .detach();
    }

    fn show_dialog(&mut self, dialog_type: DialogType, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| Dialog::new(self.workspace.clone(), self.i18n.clone(), dialog_type, cx));
        cx.subscribe(&dialog, |this, dialog_entity, event, cx| {
            match event {
                DialogEvent::Close => {
                    // Ignore stale Close events from a dialog that was already replaced (e.g.
                    // when a CreateFile/RenameItem handler opened a follow-up error Alert).
                    if this.dialog.as_ref().map(|d| d.entity_id()) != Some(dialog_entity.entity_id()) {
                        return;
                    }
                    this.pending_reopen_encoding = None;
                    this.dismiss_dialog(cx);
                    if this.workspace.read(cx).pending_alert.is_some() {
                        if let Some((title, message)) = this.workspace.update(cx, |w, _| w.take_pending_alert()) {
                            this.show_dialog(DialogType::Message { title, message }, None, cx);
                            return;
                        }
                    }

                    // Defer focus restoration to this window to avoid re-entrancy
                    this.restore_editor_focus(cx);
                }
                DialogEvent::Save(intent) => {
                    // Use the two-phase async save pipeline so saving from the Unsaved Changes
                    // dialog never blocks the UI main thread, while still waiting for disk I/O
                    // (and a Save As sheet when saving an untitled buffer) to finish before
                    // closing the tab/window, reloading, or quitting.
                    let intent = *intent;
                    let pending_reopen_enc = if intent == UnsavedChangesIntent::Reload {
                        this.pending_reopen_encoding.take()
                    } else {
                        this.pending_reopen_encoding = None;
                        None
                    };
                    let target_editor_id = this.workspace.read(cx).active_editor().map(|e| e.id);
                    let save_job = target_editor_id.and_then(|id| {
                        this.workspace.update(cx, |w, _| {
                            w.prepare_editor_save_payload_by_id(id, None)
                        })
                    });
                    let mut opened_save_sheet = false;
                    let untitled_prompt = if save_job.is_none() && !this.save_dialog_in_flight {
                        let prompt_args = {
                            let ws = this.workspace.read(cx);
                            target_editor_id
                                .and_then(|id| ws.editors.iter().find(|e| e.id == id))
                                .filter(|e| e.path.is_none())
                                .map(|active| {
                                    resolve_save_prompt_defaults(
                                        None,
                                        active.syntax_highlighter.as_ref(),
                                        &ws.file_tree.root_path,
                                        ws.has_custom_root,
                                    )
                                })
                        };
                        if let Some((dir, suggested)) = prompt_args {
                            this.save_dialog_in_flight = true;
                            opened_save_sheet = true;
                            Some(cx.prompt_for_new_path(&dir, suggested.as_deref()))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    this.dismiss_dialog(cx);

                    let window_handle = this.window_handle;
                    let editor_view = this.editor.clone();
                    let bg_executor = cx.background_executor().clone();
                    cx.spawn(move |this_weak: WeakEntity<Self>, cx: &mut AsyncApp| {
                        let mut cx = cx.clone();
                        async move {
                            let save_job = if let Some(job) = save_job {
                                Some(job)
                            } else if let Some(path_receiver) = untitled_prompt {
                                let chosen_path = match path_receiver.await {
                                    Ok(Ok(path)) => path,
                                    _ => None,
                                };
                                if opened_save_sheet {
                                    let _ = this_weak.update(&mut cx, |view, _| {
                                        view.save_dialog_in_flight = false;
                                    });
                                }
                                let Some(path) = chosen_path else {
                                    // User cancelled Save As:
                                    // - If an auto-update restart is waiting on exit, immediately
                                    //   re-open the Unsaved Changes dialog so the user can choose
                                    //   another filename, Don't Save, or explicitly Cancel back to
                                    //   the editor (where the persistent restart banner remains visible).
                                    // - Otherwise, restore keyboard focus to this window's editor cleanly.
                                    let _ = cx.update(|cx| {
                                        let update_pending = crate::app::pending_restart_kind(cx)
                                            == crate::app::PendingRestartKind::AfterUpdate;
                                        if intent == UnsavedChangesIntent::Quit && update_pending {
                                            cx.dispatch_action(&Quit {});
                                        } else {
                                            let _ = cx.update_window(window_handle, |_any_view, window, cx| {
                                                editor_view.update(cx, |editor, cx| {
                                                    editor.focus_handle.focus(window, cx);
                                                });
                                            });
                                        }
                                    });
                                    return;
                                };
                                target_editor_id.and_then(|editor_id| {
                                    this_weak
                                        .update(&mut cx, |view, cx| {
                                            view.workspace.update(cx, |w, _| {
                                                let syntax = w
                                                    .editors
                                                    .iter()
                                                    .find(|e| e.id == editor_id)
                                                    .and_then(|e| e.syntax_highlighter.as_ref());
                                                let completed = zee_core::buffer::ensure_default_extension(
                                                    path,
                                                    syntax,
                                                );
                                                w.prepare_editor_save_payload_by_id(editor_id, Some(completed))
                                            })
                                        })
                                        .ok()
                                        .flatten()
                                })
                            } else {
                                None
                            };

                            let mut saved_editor_id = None;
                            if let Some((editor_id, payload)) = save_job {
                                let target_path = payload.target_path.clone();
                                let snapshot_undo_len = payload.snapshot_undo_len;
                                let snapshot_fingerprint = payload.snapshot_fingerprint;
                                let needs_syntax_detection = payload.needs_syntax_detection;
                                let (write_res, detected_syntax) = bg_executor
                                    .spawn(async move {
                                        let write_res = Editor::write_save_payload_to_disk_with_snapshot(&payload);
                                        let detected_syntax = if write_res.is_ok() && needs_syntax_detection {
                                            Editor::detect_syntax(&payload.target_path)
                                        } else {
                                            None
                                        };
                                        if write_res.is_ok()
                                            && zee_core::gdrive::GDriveManager::is_gdrive_path(&payload.target_path)
                                        {
                                            zee_core::gdrive::GDriveManager::sync_in_background(&payload.target_path, None);
                                        }
                                        (write_res, detected_syntax)
                                    })
                                    .await;

                                match write_res {
                                    Err(err) => {
                                        let err_msg = err.to_string();
                                        eprintln!("Failed to save {:?}: {}", target_path, err_msg);
                                        let _ = this_weak.update(&mut cx, |view, cx| {
                                            view.show_save_error_dialog(&target_path, &err_msg, cx);
                                        });
                                        // Abort follow-up CloseTab / CloseWindow / Quit so unsaved work is never lost
                                        return;
                                    }
                                    Ok(disk_snapshot) => {
                                        saved_editor_id = Some(editor_id);
                                        let _ = this_weak.update(&mut cx, |view, cx| {
                                            view.workspace.update(cx, |w, cx| {
                                                w.complete_editor_save(
                                                    editor_id,
                                                    target_path.clone(),
                                                    snapshot_undo_len,
                                                    snapshot_fingerprint,
                                                    detected_syntax,
                                                );
                                                w.update_editor_disk_snapshot_by_id(editor_id, disk_snapshot);
                                                cx.notify();
                                            });
                                            if intent == UnsavedChangesIntent::Reload {
                                                let enc = pending_reopen_enc
                                                    .filter(|(id, _)| *id == editor_id)
                                                    .map(|(_, enc)| enc);
                                                view.spawn_async_reload_by_id_with_encoding(
                                                    editor_id,
                                                    enc,
                                                    false,
                                                    cx,
                                                );
                                            }
                                            view.update_native_menus(cx);
                                        });
                                    }
                                }
                            } else if intent == UnsavedChangesIntent::Reload {
                                let _ = this_weak.update(&mut cx, |view, cx| {
                                    if let Some(reload_id) = target_editor_id
                                        .or_else(|| view.workspace.read(cx).active_editor().map(|e| e.id))
                                    {
                                        let enc = pending_reopen_enc
                                            .filter(|(id, _)| *id == reload_id)
                                            .map(|(_, enc)| enc);
                                        view.spawn_async_reload_by_id_with_encoding(reload_id, enc, false, cx);
                                    }
                                });
                            }

                            if intent == UnsavedChangesIntent::CloseWindow {
                                let _ = this_weak.update(&mut cx, |view, cx| {
                                    view.continue_close_window(cx);
                                });
                                return;
                            }

                            if intent == UnsavedChangesIntent::CloseTab {
                                if let Some(close_id) = saved_editor_id {
                                    let _ = this_weak.update(&mut cx, |view, cx| {
                                        let closed = view.workspace.update(cx, |w, cx| {
                                            let is_clean = w
                                                .editors
                                                .iter()
                                                .find(|e| e.id == close_id)
                                                .map(|e| !e.is_modified())
                                                .unwrap_or(false);
                                            if is_clean && w.close_editor_by_id(close_id) {
                                                cx.notify();
                                                true
                                            } else {
                                                false
                                            }
                                        });
                                        if closed {
                                            view.update_native_menus(cx);
                                        }
                                    });
                                }
                            }

                            let _ = cx.update(|cx| {
                                // Restore focus to this window's editor
                                let _ = cx.update_window(window_handle, |_any_view, window, cx| {
                                    editor_view.update(cx, |editor, cx| {
                                        editor.focus_handle.focus(window, cx);
                                    });
                                });

                                // Dispatch follow-up action after disk write has completed
                                if intent == UnsavedChangesIntent::Quit {
                                    cx.dispatch_action(&Quit {});
                                }
                            });
                        }
                    }).detach();
                }
                DialogEvent::DontSave(intent) => {
                    let intent = *intent;
                    let pending_reopen_enc = if intent == UnsavedChangesIntent::Reload {
                        this.pending_reopen_encoding.take()
                    } else {
                        this.pending_reopen_encoding = None;
                        None
                    };
                    let reload_editor_id = if intent == UnsavedChangesIntent::Reload {
                        this.workspace.read(cx).active_editor().map(|e| e.id)
                    } else {
                        None
                    };
                    if intent != UnsavedChangesIntent::Reload {
                        this.workspace.update(cx, |w, cx| {
                            w.close_active_editor();
                            cx.notify();
                        });
                    }
                    this.dismiss_dialog(cx);
                    if let Some(editor_id) = reload_editor_id {
                        let enc = pending_reopen_enc
                            .filter(|(id, _)| *id == editor_id)
                            .map(|(_, enc)| enc);
                        this.spawn_async_reload_by_id_with_encoding(editor_id, enc, false, cx);
                    }
                    if intent == UnsavedChangesIntent::CloseWindow {
                        this.continue_close_window(cx);
                        return;
                    }
                    // Keep the window open even when discarding & closing its last tab (CloseTab).
                    this.update_native_menus(cx);

                    let window_handle = this.window_handle;
                    let editor_view = this.editor.clone();
                    cx.spawn(move |_, cx: &mut AsyncApp| {
                        let cx = cx.clone();
                        async move {
                            let _ = cx.update(|cx| {
                                // Restore focus to this window's editor
                                let _ = cx.update_window(window_handle, |_any_view, window, cx| {
                                    editor_view.update(cx, |editor, cx| {
                                        editor.focus_handle.focus(window, cx);
                                    });
                                });

                                // Dispatch follow-up action
                                if intent == UnsavedChangesIntent::Quit {
                                    cx.dispatch_action(&Quit {});
                                }
                            });
                        }
                    }).detach();
                }
                DialogEvent::ExternalReload { editor_id } => {
                    let editor_id = *editor_id;
                    this.dismiss_dialog(cx);
                    this.spawn_async_reload_by_id(editor_id, false, cx);
                    this.restore_editor_focus(cx);
                }
                DialogEvent::ExternalKeepLocal { editor_id, disk_snapshot } => {
                    let editor_id = *editor_id;
                    let disk_snapshot = *disk_snapshot;
                    this.workspace.update(cx, |w, cx| {
                        w.acknowledge_external_change_by_id(editor_id, disk_snapshot);
                        cx.notify();
                    });
                    this.dismiss_dialog(cx);
                    this.restore_editor_focus(cx);
                }
                DialogEvent::ExternalOverwrite { editor_id } => {
                    let editor_id = *editor_id;
                    this.dismiss_dialog(cx);
                    this.spawn_async_save_by_id(editor_id, None, cx);
                    this.restore_editor_focus(cx);
                }
                DialogEvent::ExportConfig => {
                    this.dismiss_dialog(cx);
                    this.trigger_export(false, cx);
                }
                DialogEvent::ExportAll => {
                    this.dismiss_dialog(cx);
                    this.trigger_export(true, cx);
                }
                DialogEvent::ImportBackup => {
                    this.dismiss_dialog(cx);
                    this.trigger_import(cx);
                }
                DialogEvent::CreateFile { parent_dir, filename } => {
                    this.dismiss_dialog(cx);
                    let parent_dir = parent_dir.clone();
                    let filename = filename.clone();
                    let err_title = this.i18n.get("dialog.file_op_error_title").to_string();
                    let had_error = this.workspace.update(cx, |w, cx| {
                        let failed = match w.file_tree.create_file(&parent_dir, &filename) {
                            Ok(path) => {
                                if let Ok(editor) = zee_core::buffer::Editor::from_file(&path) {
                                    w.add_editor(editor);
                                    w.update_outline();
                                }
                                false
                            }
                            Err(e) => {
                                w.set_alert(err_title, e.to_string());
                                true
                            }
                        };
                        cx.notify();
                        failed
                    });
                    if !had_error {
                        this.restore_editor_focus(cx);
                    }
                    cx.notify();
                }
                DialogEvent::CreateFolder { parent_dir, folder_name } => {
                    this.dismiss_dialog(cx);
                    let parent_dir = parent_dir.clone();
                    let folder_name = folder_name.clone();
                    let err_title = this.i18n.get("dialog.file_op_error_title").to_string();
                    let had_error = this.workspace.update(cx, |w, cx| {
                        let failed = if let Err(e) = w.file_tree.create_folder(&parent_dir, &folder_name) {
                            w.set_alert(err_title, e.to_string());
                            true
                        } else {
                            false
                        };
                        cx.notify();
                        failed
                    });
                    if !had_error {
                        this.restore_editor_focus(cx);
                    }
                    cx.notify();
                }
                DialogEvent::RenameItem { target_path, new_name } => {
                    this.dismiss_dialog(cx);
                    let target_path = target_path.clone();
                    let new_name = new_name.clone();
                    let err_title = this.i18n.get("dialog.file_op_error_title").to_string();
                    let had_error = this.workspace.update(cx, |w, cx| {
                        let failed = match w.file_tree.rename_item(&target_path, &new_name) {
                            Ok(new_path) => {
                                w.update_editor_paths_for_rename(&target_path, &new_path);
                                false
                            }
                            Err(e) => {
                                w.set_alert(err_title, e.to_string());
                                true
                            }
                        };
                        cx.notify();
                        failed
                    });
                    if !had_error {
                        this.restore_editor_focus(cx);
                    }
                    cx.notify();
                }
                DialogEvent::DeleteItem { target_path } => {
                    this.dismiss_dialog(cx);
                    let target_path = target_path.clone();
                    let err_title = this.i18n.get("dialog.file_op_error_title").to_string();
                    let had_error = this.workspace.update(cx, |w, cx| {
                        let failed = match w.file_tree.delete_item(&target_path) {
                            Ok(()) => {
                                let to_close: Vec<usize> = w.editors.iter().enumerate()
                                    .filter_map(|(idx, e)| {
                                        if let Some(p) = &e.path {
                                            if p == &target_path || p.starts_with(&target_path) {
                                                return Some(idx);
                                            }
                                        }
                                        None
                                    })
                                    .collect();
                                for idx in to_close.into_iter().rev() {
                                    w.close_editor(idx);
                                }
                                false
                            }
                            Err(e) => {
                                w.set_alert(err_title, e.to_string());
                                true
                            }
                        };
                        cx.notify();
                        failed
                    });
                    if !had_error {
                        this.restore_editor_focus(cx);
                    }
                    cx.notify();
                }
                _ => {}
            }
        }).detach();
        self.dialog = Some(dialog.clone());
        self.workspace.update(cx, |w, _| {
            w.modal_open = true;
        });
        if let Some(window) = window {
            dialog.update(cx, |d, cx| d.focus(window, cx));
        } else {
            let window_handle = self.window_handle;
            cx.spawn(move |_, cx: &mut AsyncApp| {
                let cx = cx.clone();
                async move {
                    let _ = cx.update(|cx| {
                        let _ = cx.update_window(window_handle, |_any_view, window, cx| {
                            dialog.update(cx, |d, cx| {
                                d.focus(window, cx);
                            });
                        });
                    });
                }
            }).detach();
        }
        cx.notify();
    }

    pub(crate) fn open_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.new_tab();
            cx.notify();
        });
        let focus_handle = self.editor.read(cx).focus_handle.clone();
        focus_handle.focus(window, cx);
    }

    fn handle_new(&mut self, _: &New, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_tab(window, cx);
    }

    fn handle_new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_tab(window, cx);
    }

    fn handle_new_window(&mut self, _: &NewWindow, _window: &mut Window, cx: &mut Context<Self>) {
        let config = self.config.clone();
        let i18n = self.i18n.clone();
        cx.spawn(|_, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                cx.update(|cx| {
                    crate::app::new_window(config, i18n, cx);
                });
            }
        }).detach();
    }

    /// Loads a workspace folder tree and probes its live VCS status together on the background
    /// executor so selecting a folder (via `Cmd+Shift+O`, sidebar context menu, or drag-and-drop)
    /// never blocks the UI main thread on `fs::read_dir` and never leaves `vcs_is_repo` stale.
    fn open_folder_async(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.folder_load_generation = self.folder_load_generation.wrapping_add(1);
        let gen = self.folder_load_generation;
        self.vcs_status_cache.invalidate();

        let (show_hidden, plugins_version, vcs_source) = {
            let ws = self.workspace.read(cx);
            (
                ws.file_tree.show_hidden,
                ws.plugins_version,
                ws.plugin_manager.vcs_plugin_source(),
            )
        };
        let bg_executor = cx.background_executor().clone();

        cx.spawn(move |this_weak: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let dir_bg = dir.clone();
                let (tree, vcs_status) = bg_executor
                    .spawn(async move {
                        let tree = zee_core::file_tree::FileTree::new(&dir_bg, show_hidden);
                        let vcs_status = vcs_source
                            .and_then(|vcs| vcs.vcs_status(&dir_bg, 50).ok())
                            .unwrap_or_default();
                        (tree, vcs_status)
                    })
                    .await;

                let _ = this_weak.update(&mut cx, |view, cx| {
                    if view.folder_load_generation != gen {
                        return;
                    }
                    view.last_root_path = dir.clone();
                    view.vcs_status_cache.set_cached((dir, plugins_version), vcs_status.clone());
                    view.workspace.update(cx, |w, cx| {
                        w.apply_loaded_folder(tree, vcs_status);
                        cx.notify();
                    });
                    view.update_native_menus(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Opens GPUI's native file picker (`cx.prompt_for_paths`) and loads selected files on
    /// `cx.background_executor()` instead of `rfd::AsyncFileDialog` (which can deadlock or freeze
    /// macOS AppKit modal sheets) and instead of synchronous main-thread disk reads.
    fn handle_open(&mut self, _: &Open, _window: &mut Window, cx: &mut Context<Self>) {
        if self.open_dialog_in_flight {
            return;
        }
        self.open_dialog_in_flight = true;

        let path_receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        let bg_executor = cx.background_executor().clone();
        let i18n = self.i18n.clone();

        cx.spawn(move |this_weak: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let chosen = match path_receiver.await {
                    Ok(Ok(paths)) => paths,
                    Ok(Err(err)) => {
                        eprintln!("Open file dialog error: {}", err);
                        None
                    }
                    Err(_) => None,
                };

                let loaded = if let Some(paths) = chosen {
                    bg_executor
                        .spawn(async move {
                            paths
                                .into_iter()
                                .map(|path| {
                                    let res = Editor::from_file(&path);
                                    (path, res)
                                })
                                .collect::<Vec<_>>()
                        })
                        .await
                } else {
                    Vec::new()
                };

                let _ = this_weak.update(&mut cx, |view, cx| {
                    view.open_dialog_in_flight = false;
                    if !loaded.is_empty() {
                        view.workspace.update(cx, |w, cx| {
                            for (path, res) in loaded {
                                match res {
                                    Ok(editor) => {
                                        w.add_editor(editor);
                                        w.update_outline();
                                    }
                                    Err(err) => {
                                        let (title, message) = zee_core::buffer::format_open_file_error(&err, &path, &i18n);
                                        w.set_alert(title, message);
                                    }
                                }
                            }
                            cx.notify();
                        });
                        view.update_native_menus(cx);
                    }
                });
            }
        }).detach();
    }

    /// Opens GPUI's native folder picker (`cx.prompt_for_paths`) and loads the chosen folder +
    /// VCS status off the UI thread via [`Self::open_folder_async`].
    ///
    /// # Why GPUI's `prompt_for_paths` instead of `rfd::AsyncFileDialog`
    /// `rfd::AsyncFileDialog::pick_folder` attaches an `NSOpenPanel` sheet at
    /// `CGShieldingWindowLevel` outside GPUI's event loop and drops its `FocusManager` /
    /// `PolicyManager` inside the sheet completion handler, causing macOS freezes after folder
    /// selection. GPUI's native `prompt_for_paths` avoids modal sheet conflicts across macOS,
    /// Windows, and Linux.
    fn handle_open_folder(&mut self, _: &OpenFolder, _window: &mut Window, cx: &mut Context<Self>) {
        if self.open_dialog_in_flight {
            return;
        }
        self.open_dialog_in_flight = true;

        let path_receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });

        cx.spawn(move |this_weak: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let chosen = match path_receiver.await {
                    Ok(Ok(paths)) => paths.and_then(|mut v| v.drain(..).next()),
                    Ok(Err(err)) => {
                        eprintln!("Open folder dialog error: {}", err);
                        None
                    }
                    Err(_) => None,
                };

                let _ = this_weak.update(&mut cx, |view, cx| {
                    view.open_dialog_in_flight = false;
                    if let Some(path) = chosen {
                        view.open_folder_async(path, cx);
                    }
                });
            }
        }).detach();
    }

    fn handle_open_gdrive(&mut self, _: &OpenGoogleDrive, window: &mut Window, cx: &mut Context<Self>) {
        self.show_dialog(DialogType::GoogleDrive, Some(window), cx);
    }

    /// Runs the two-phase asynchronous save pipeline for the active editor.
    ///
    /// - Phase 1 (UI thread, fast in-memory): calls [`Workspace::prepare_active_editor_save_payload`]
    ///   to run save-time cleanup (skipping Markdown), encode bytes, and snapshot undo/content state.
    /// - Phase 2 (background executor, off UI thread): writes the encoded bytes to disk, compiles
    ///   syntax highlighting on first save (`Editor::detect_syntax`), and checks whether the saved
    ///   path belongs to Google Drive (`GDriveManager::is_gdrive_path`) to trigger background sync.
    /// - Phase 3 (UI thread): calls [`Workspace::complete_editor_save`] matched by `editor_id` so
    ///   tab switching/reordering/closing during disk I/O cannot affect another buffer, and
    ///   refreshes native menus asynchronously.
    fn spawn_async_save(&mut self, target_path: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(editor_id) = self.workspace.read(cx).active_editor().map(|e| e.id) else {
            return;
        };
        self.spawn_async_save_by_id(editor_id, target_path, cx);
    }

    fn spawn_async_save_by_id(&mut self, editor_id: u64, target_path: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some((editor_id, payload)) = self.workspace.update(cx, |w, _| {
            w.prepare_editor_save_payload_by_id(editor_id, target_path)
        }) else {
            return;
        };

        let target_path = payload.target_path.clone();
        let snapshot_undo_len = payload.snapshot_undo_len;
        let snapshot_fingerprint = payload.snapshot_fingerprint;
        let needs_syntax_detection = payload.needs_syntax_detection;
        let bg_executor = cx.background_executor().clone();

        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let (write_res, detected_syntax) = bg_executor
                    .spawn(async move {
                        let write_res = Editor::write_save_payload_to_disk_with_snapshot(&payload);
                        let detected_syntax = if write_res.is_ok() && needs_syntax_detection {
                            Editor::detect_syntax(&payload.target_path)
                        } else {
                            None
                        };
                        if write_res.is_ok()
                            && zee_core::gdrive::GDriveManager::is_gdrive_path(&payload.target_path)
                        {
                            zee_core::gdrive::GDriveManager::sync_in_background(&payload.target_path, None);
                        }
                        (write_res, detected_syntax)
                    })
                    .await;

                match write_res {
                    Ok(disk_snapshot) => {
                        let _ = this.update(&mut cx, |view, cx| {
                            view.workspace.update(cx, |w, cx| {
                                w.complete_editor_save(
                                    editor_id,
                                    target_path.clone(),
                                    snapshot_undo_len,
                                    snapshot_fingerprint,
                                    detected_syntax,
                                );
                                w.update_editor_disk_snapshot_by_id(editor_id, disk_snapshot);
                                cx.notify();
                            });
                            view.update_native_menus(cx);
                        });
                    }
                    Err(err) => {
                        let err_msg = err.to_string();
                        eprintln!("Failed to save {:?}: {}", target_path, err_msg);
                        let _ = this.update(&mut cx, |view, cx| {
                            view.show_save_error_dialog(&target_path, &err_msg, cx);
                        });
                    }
                }
            }
        }).detach();
    }

    /// Formats a localized user-facing save error title and message for disk write failures.
    pub(crate) fn format_save_error_dialog(
        i18n: &I18n,
        path: &std::path::Path,
        err_msg: &str,
    ) -> (String, String) {
        let title = i18n.get("dialog.save_error_title").to_string();
        let message = i18n
            .get("dialog.save_error_body")
            .replace("{path}", &path.to_string_lossy())
            .replace("{error}", err_msg);
        (title, message)
    }

    fn show_save_error_dialog(&mut self, path: &std::path::Path, err_msg: &str, cx: &mut Context<Self>) {
        let (title, message) = Self::format_save_error_dialog(&self.i18n, path, err_msg);
        self.show_dialog(DialogType::Message { title, message }, None, cx);
    }

    /// Opens GPUI's native Save As dialog (`cx.prompt_for_new_path`) and saves the active buffer
    /// asynchronously if the user confirms a destination path.
    ///
    /// # Why GPUI's `prompt_for_new_path` instead of `rfd::AsyncFileDialog`
    /// `rfd` creates an `NSSavePanel` modal sheet on macOS directly via `app.mainWindow()` and
    /// `CGShieldingWindowLevel` outside GPUI's own window/event-loop lifecycle, which can cause
    /// modal conflicts or spinning cursors (especially if `Cmd+S` is pressed twice).
    /// GPUI's `prompt_for_new_path` is implemented natively for macOS, Windows, and Linux and
    /// coordinates directly with GPUI's platform dispatcher. `self.save_dialog_in_flight` further
    /// guarantees that at most one save sheet is active per window at a time, and is always reset
    /// on every exit path (confirm, cancel, or platform error).
    fn prompt_and_save_as(&mut self, cx: &mut Context<Self>) {
        if self.save_dialog_in_flight {
            return;
        }
        let (editor_id, dir, suggested, was_untitled) = {
            let ws = self.workspace.read(cx);
            let Some(active) = ws.active_editor() else {
                return;
            };
            let (dir, suggested) = resolve_save_prompt_defaults(
                active.path.as_deref(),
                active.syntax_highlighter.as_ref(),
                &ws.file_tree.root_path,
                ws.has_custom_root,
            );
            (active.id, dir, suggested, active.path.is_none())
        };

        self.save_dialog_in_flight = true;
        let path_receiver = cx.prompt_for_new_path(&dir, suggested.as_deref());

        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let chosen_path = match path_receiver.await {
                    Ok(Ok(path)) => path,
                    Ok(Err(err)) => {
                        eprintln!("Save dialog error: {}", err);
                        None
                    }
                    Err(_) => None,
                };

                let _ = this.update(&mut cx, |view, cx| {
                    view.save_dialog_in_flight = false;
                    if let Some(path) = chosen_path {
                        let final_path = if was_untitled {
                            let ws = view.workspace.read(cx);
                            let syntax = ws
                                .editors
                                .iter()
                                .find(|e| e.id == editor_id)
                                .and_then(|e| e.syntax_highlighter.as_ref());
                            zee_core::buffer::ensure_default_extension(path, syntax)
                        } else {
                            path
                        };
                        view.spawn_async_save_by_id(editor_id, Some(final_path), cx);
                    }
                });
            }
        }).detach();
    }

    /// Reloads the buffer matching `editor_id` off the UI thread so disk reads never stall rendering.
    ///
    /// When `only_if_clean` is `true` (auto-reload on focus regain), aborts silently if the user
    /// modified the buffer while the background read was in flight.
    fn spawn_async_reload_by_id(&mut self, editor_id: u64, only_if_clean: bool, cx: &mut Context<Self>) {
        self.spawn_async_reload_by_id_with_encoding(editor_id, None, only_if_clean, cx);
    }

    /// Reloads the buffer matching `editor_id` off the UI thread, optionally decoding the file
    /// bytes with an explicit [`zee_core::Encoding`] instead of auto-detecting.
    fn spawn_async_reload_by_id_with_encoding(
        &mut self,
        editor_id: u64,
        explicit_encoding: Option<zee_core::Encoding>,
        only_if_clean: bool,
        cx: &mut Context<Self>,
    ) {
        let path = {
            let ws = self.workspace.read(cx);
            ws.editors
                .iter()
                .find(|e| e.id == editor_id)
                .and_then(|e| e.path.clone())
        };
        let Some(path) = path else {
            return;
        };
        let bg_executor = cx.background_executor().clone();
        let i18n = self.i18n.clone();
        let path_for_err = path.clone();
        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let res = bg_executor
                    .spawn(async move {
                        if let Some(enc) = explicit_encoding {
                            Editor::read_reload_payload_with_encoding(&path, enc)
                        } else {
                            Editor::read_reload_payload(&path)
                        }
                    })
                    .await;
                match res {
                    Ok(payload) => {
                        let _ = this.update(&mut cx, |view, cx| {
                            let updated = view.workspace.update(cx, |w, cx| {
                                let applied = w.apply_reloaded_editor_by_id(editor_id, payload, only_if_clean);
                                if applied {
                                    cx.notify();
                                }
                                applied
                            });
                            if updated {
                                view.update_native_menus(cx);
                            }
                        });
                    }
                    Err(err) if !only_if_clean => {
                        let (title, message) =
                            zee_core::buffer::format_open_file_error(&err, &path_for_err, &i18n);
                        let _ = this.update(&mut cx, |view, cx| {
                            view.workspace.update(cx, |w, cx| {
                                w.set_alert(title, message);
                                cx.notify();
                            });
                        });
                    }
                    Err(_) => {}
                }
            }
        }).detach();
    }

    /// Probes the active editor's backing file off the UI thread when the window regains focus
    /// or tabs are switched:
    /// - Clean buffer + external modification -> auto-reload off-thread seamlessly.
    /// - Dirty buffer + external modification -> prompt with [`DialogType::ExternalChange`]
    ///   (unless the user already chose to keep local changes for that exact disk version).
    /// - Permission-only change (`chmod`) -> sync `read_only` badge without prompting.
    fn schedule_external_change_check(&mut self, cx: &mut Context<Self>) {
        if self.external_check_in_flight || self.dialog.is_some() {
            return;
        }
        let probe_info = {
            let ws = self.workspace.read(cx);
            ws.active_editor().and_then(|ed| {
                let path = ed.path.clone()?;
                let baseline = ed.disk_snapshot?;
                Some((
                    ed.id,
                    path,
                    baseline,
                    ed.acknowledged_external_snapshot,
                    ed.is_modified(),
                    ed.read_only,
                ))
            })
        };
        let Some((editor_id, path, baseline, acknowledged, was_modified, prev_read_only)) = probe_info else {
            return;
        };

        self.external_check_in_flight = true;
        let bg_executor = cx.background_executor().clone();
        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let (status, current_read_only, reload_payload) = bg_executor
                    .spawn(async move {
                        let current_meta = zee_core::buffer::DiskMetadataSnapshot::from_path(&path);
                        let current_ro = current_meta.as_ref().ok().map(|m| m.read_only);
                        let status = Editor::classify_external_change(
                            Some(baseline),
                            acknowledged,
                            current_meta.map_err(|e| e.kind()),
                        );
                        // Pre-read on the background thread when the buffer was clean so auto-reload
                        // needs zero main-thread I/O.
                        let reload_payload = if !was_modified
                            && matches!(status, zee_core::buffer::ExternalChangeStatus::Modified(_))
                        {
                            Editor::read_reload_payload(&path).ok()
                        } else {
                            None
                        };
                        (status, current_ro, reload_payload)
                    })
                    .await;

                let _ = this.update(&mut cx, |view, cx| {
                    view.external_check_in_flight = false;

                    // Sync OS read-only permission changes even when content is unchanged
                    if let Some(ro) = current_read_only {
                        if ro != prev_read_only {
                            let changed = view.workspace.update(cx, |w, cx| {
                                let c = w.sync_editor_read_only_by_id(editor_id, ro);
                                if c {
                                    cx.notify();
                                }
                                c
                            });
                            if changed {
                                view.update_native_menus(cx);
                            }
                        }
                    }

                    if let zee_core::buffer::ExternalChangeStatus::Modified(disk_snapshot) = status {
                        // Look up the target editor first so a tab closed while the stat was in
                        // flight never opens a ghost `[No Name]` dialog, and ensure its baseline
                        // snapshot still matches (i.e. the user didn't save/reload in the meantime).
                        let editor_state = view
                            .workspace
                            .read(cx)
                            .editors
                            .iter()
                            .find(|e| e.id == editor_id)
                            .map(|e| {
                                let filename = e
                                    .path
                                    .as_ref()
                                    .map(|p| p.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| view.i18n.get("status.no_name").to_string());
                                (!e.is_modified(), e.disk_snapshot, filename)
                            });
                        let Some((still_clean, current_baseline, filename)) = editor_state else {
                            return;
                        };
                        if current_baseline != Some(baseline) {
                            return;
                        }

                        if still_clean {
                            if let Some(payload) = reload_payload {
                                view.workspace.update(cx, |w, cx| {
                                    w.apply_reloaded_editor_by_id(editor_id, payload, true);
                                    cx.notify();
                                });
                                view.update_native_menus(cx);
                            } else {
                                view.spawn_async_reload_by_id(editor_id, true, cx);
                            }
                        } else if view.dialog.is_none() {
                            view.show_dialog(
                                DialogType::ExternalChange {
                                    editor_id,
                                    filename,
                                    intent: ExternalChangeIntent::FocusDetected,
                                    disk_snapshot,
                                },
                                None,
                                cx,
                            );
                        }
                    }
                });
            }
        }).detach();
    }

    fn handle_save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let save_info = {
            let ws = self.workspace.read(cx);
            ws.active_editor().map(|editor| {
                (
                    editor.id,
                    editor.path.clone(),
                    editor.read_only,
                    editor.disk_snapshot,
                )
            })
        };
        let Some((editor_id, path_opt, is_read_only, baseline)) = save_info else {
            return;
        };

        let Some(path) = path_opt else {
            self.prompt_and_save_as(cx);
            return;
        };

        if is_read_only {
            let filename = path.to_string_lossy().into_owned();
            let title = self.i18n.get("dialog.read_only_title").to_string();
            let message = self
                .i18n
                .get("dialog.read_only_message")
                .replace("{filename}", &filename);
            self.show_dialog(DialogType::Message { title, message }, Some(window), cx);
            return;
        }

        // Pre-save conflict check off the UI thread (ignoring `acknowledged_external_snapshot`
        // so Cmd+S always warns before overwriting an externally modified file).
        if let Some(base) = baseline {
            let path_for_bg = path.clone();
            let bg_executor = cx.background_executor().clone();
            cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let mut cx = cx.clone();
                async move {
                    let status = bg_executor
                        .spawn(async move {
                            Editor::check_external_change_on_disk(&path_for_bg, Some(base), None)
                        })
                        .await;
                    let _ = this.update(&mut cx, |view, cx| {
                        // Guard against tab switches while the background disk stat was in flight.
                        let still_active = view
                            .workspace
                            .read(cx)
                            .active_editor()
                            .map(|e| e.id)
                            == Some(editor_id);
                        if !still_active {
                            return;
                        }
                        if let zee_core::buffer::ExternalChangeStatus::Modified(disk_snapshot) = status {
                            let filename = path.to_string_lossy().into_owned();
                            view.show_dialog(
                                DialogType::ExternalChange {
                                    editor_id,
                                    filename,
                                    intent: ExternalChangeIntent::SaveConflict,
                                    disk_snapshot,
                                },
                                None,
                                cx,
                            );
                        } else {
                            view.spawn_async_save(None, cx);
                        }
                    });
                }
            }).detach();
        } else {
            self.spawn_async_save(None, cx);
        }
    }

    fn handle_save_as(&mut self, _: &SaveAs, _window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.workspace.read(cx).active_editor().is_none() {
            return;
        }
        self.prompt_and_save_as(cx);
    }

    fn handle_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let workspace = self.workspace.read(cx);
        if workspace.editors.is_empty() {
            // Window is already empty (0 tabs): a second Cmd+W / Ctrl+W closes the window.
            if cx.windows().len() <= 1 {
                let ws_entity = self.workspace.clone();
                let state = crate::app::window_bounds_to_state(window.window_bounds());
                crate::app::persist_session_on_exit_or_last_close(
                    Some((window.window_handle(), &ws_entity, Some(state))),
                    cx,
                );
            }
            window.remove_window();
            return;
        }
        let editor = match workspace.active_editor() {
            Some(e) => e,
            None => {
                window.remove_window();
                return;
            }
        };
        let is_modified = editor.is_modified();
        if is_modified {
            let filename = editor.path.as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or(self.i18n.get("status.no_name").to_string());
            self.show_dialog(DialogType::UnsavedChanges { filename, intent: UnsavedChangesIntent::CloseTab }, Some(window), cx);
        } else {
            self.workspace.update(cx, |w, cx| {
                w.close_active_editor();
                cx.notify();
            });
            // Keep the window open even when closing its last tab (per app_specs.md).
            self.update_native_menus(cx);
        }
    }

    fn close_window_if_empty(
        window_handle: AnyWindowHandle,
        workspace: &Entity<Workspace>,
        window: Option<&mut Window>,
        cx: &mut App,
    ) -> bool {
        if workspace.read(cx).editors.is_empty() {
            if let Some(window) = window {
                window.remove_window();
            } else {
                cx.defer(move |cx| {
                    let _ = cx.update_window(window_handle, |_, win, _| {
                        win.remove_window();
                    });
                });
            }
            true
        } else {
            false
        }
    }

    fn handle_tab_drag_move(
        &mut self,
        event: &DragMoveEvent<DraggedTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_window = window.window_handle();
        let prev_state = cx
            .try_global::<GlobalTabDragState>()
            .cloned()
            .unwrap_or_default();
        if prev_state.active.as_ref().map(|d| d.source_window) != Some(current_window) {
            return;
        }

        let src_disp_origin = screen_display_origin(window, cx);
        let src_content_origin =
            window_content_screen_origin(window.bounds(), window.viewport_size(), src_disp_origin);
        let global_pos = src_content_origin + event.event.position;

        struct CandidateGeometry {
            handle: AnyWindowHandle,
            outer_bounds: Bounds<Pixels>,
            content_origin: Point<Pixels>,
            bar_bounds: Option<Bounds<Pixels>>,
            tab_bounds: Vec<Bounds<Pixels>>,
            tab_count: usize,
        }

        let ordered_handles = cx.window_stack().unwrap_or_else(|| cx.windows());
        let mut geometries: Vec<CandidateGeometry> = Vec::with_capacity(ordered_handles.len());

        for handle in ordered_handles {
            if handle == current_window {
                let (bar_bounds, tab_bounds) = self.tab_bar.read(cx).snapshot_geometry();
                let tab_count = self.workspace.read(cx).editors.len();
                geometries.push(CandidateGeometry {
                    handle,
                    outer_bounds: window_outer_screen_bounds(window.bounds(), src_disp_origin),
                    content_origin: src_content_origin,
                    bar_bounds,
                    tab_bounds,
                    tab_count,
                });
            } else if let Ok(Some(geom)) = cx.update_window(handle, |any_view, other_win, cx| {
                let Ok(view_handle) = any_view.downcast::<WindowView>() else {
                    return None;
                };
                let view = view_handle.read(cx);
                let (bar_bounds, tab_bounds) = view.tab_bar.read(cx).snapshot_geometry();
                let tab_count = view.workspace.read(cx).editors.len();
                let disp_origin = screen_display_origin(other_win, cx);
                let win_bounds = other_win.bounds();
                Some(CandidateGeometry {
                    handle,
                    outer_bounds: window_outer_screen_bounds(win_bounds, disp_origin),
                    content_origin: window_content_screen_origin(
                        win_bounds,
                        other_win.viewport_size(),
                        disp_origin,
                    ),
                    bar_bounds,
                    tab_bounds,
                    tab_count,
                })
            }) {
                geometries.push(geom);
            }
        }

        let hit_candidates: Vec<(AnyWindowHandle, Bounds<Pixels>, Point<Pixels>)> = geometries
            .iter()
            .map(|g| (g.handle, g.outer_bounds, g.content_origin))
            .collect();

        let (new_target_window, new_insert_index, new_over_tab_bar, new_target_local_pos) =
            if let Some((hit_handle, local_pos)) = hit_test_window_stack(global_pos, &hit_candidates)
            {
                if let Some(geom) = geometries.iter().find(|g| g.handle == hit_handle) {
                    let bar_bottom = geom.bar_bounds.map(|b| b.bottom()).unwrap_or(px(36.0));
                    if hit_handle == current_window {
                        if local_pos.y <= bar_bottom + px(64.0) {
                            let slot = compute_tab_insert_slot(&geom.tab_bounds, local_pos.x);
                            (Some(hit_handle), Some(slot), true, Some(local_pos))
                        } else {
                            (Some(hit_handle), None, false, Some(local_pos))
                        }
                    } else {
                        let is_over_bar = local_pos.y <= bar_bottom + px(36.0);
                        let slot = if is_over_bar {
                            compute_tab_insert_slot(&geom.tab_bounds, local_pos.x)
                        } else {
                            geom.tab_count
                        };
                        (Some(hit_handle), Some(slot), is_over_bar, Some(local_pos))
                    }
                } else {
                    (None, None, false, None)
                }
            } else {
                (None, None, false, None)
            };

        let prev_target = prev_state.target_window;
        let can_tear_off = prev_state
            .active
            .as_ref()
            .map(|d| d.source_tab_count > 1)
            .unwrap_or(false);
        let should_show_tearoff = new_target_window.is_none() && can_tear_off;
        let mut tearoff_preview_window = prev_state.tearoff_preview_window;
        let mut tearoff_preview_opening = prev_state.tearoff_preview_opening;

        let mut spawn_preview_on_display: Option<Option<DisplayId>> = None;
        if should_show_tearoff {
            let desired_display = find_display_id_for_global_point(global_pos, cx);
            if let Some((preview_hw, existing_disp)) = tearoff_preview_window {
                if existing_disp != desired_display {
                    let _ = cx.update_window(preview_hw, |_, preview_win, _| {
                        preview_win.remove_window();
                    });
                    tearoff_preview_window = None;
                    if !tearoff_preview_opening {
                        tearoff_preview_opening = true;
                        spawn_preview_on_display = Some(desired_display);
                    }
                }
            } else if !tearoff_preview_opening {
                tearoff_preview_opening = true;
                spawn_preview_on_display = Some(desired_display);
            }
        } else {
            if let Some((preview_hw, _)) = tearoff_preview_window.take() {
                let _ = cx.update_window(preview_hw, |_, preview_win, _| {
                    preview_win.remove_window();
                });
            }
            tearoff_preview_opening = false;
        }

        cx.set_global(GlobalTabDragState {
            active: prev_state.active,
            grab_offset: prev_state.grab_offset,
            target_window: new_target_window,
            target_insert_index: new_insert_index,
            over_tab_bar: new_over_tab_bar,
            target_local_pos: new_target_local_pos,
            last_global_pos: Some(global_pos),
            tearoff_preview_window,
            tearoff_preview_opening,
        });

        if let Some(desired_display) = spawn_preview_on_display {
            cx.defer(move |cx| {
                let state_now = cx
                    .try_global::<GlobalTabDragState>()
                    .cloned()
                    .unwrap_or_default();
                let still_outside = state_now
                    .active
                    .as_ref()
                    .map(|d| d.source_tab_count > 1)
                    .unwrap_or(false)
                    && state_now.target_window.is_none();
                if !still_outside || state_now.tearoff_preview_window.is_some() {
                    if cx.has_global::<GlobalTabDragState>() {
                        cx.global_mut::<GlobalTabDragState>().tearoff_preview_opening = false;
                    }
                    return;
                }

                let display_bounds = desired_display
                    .and_then(|id| cx.find_display(id))
                    .or_else(|| cx.primary_display())
                    .map(|d| d.bounds())
                    .unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1440.0), px(900.0))));

                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(display_bounds)),
                    titlebar: None,
                    focus: false,
                    show: true,
                    kind: WindowKind::PopUp,
                    is_movable: false,
                    is_resizable: false,
                    is_minimizable: false,
                    display_id: desired_display,
                    window_background: WindowBackgroundAppearance::Transparent,
                    ..Default::default()
                };

                if let Ok(handle) = cx.open_window(options, |_win, cx| cx.new(|_| TearOffPreviewView)) {
                    let any_handle: AnyWindowHandle = handle.into();
                    let still_valid = cx
                        .try_global::<GlobalTabDragState>()
                        .map(|s| s.active.is_some() && s.target_window.is_none())
                        .unwrap_or(false);
                    if still_valid {
                        if cx.has_global::<GlobalTabDragState>() {
                            let st = cx.global_mut::<GlobalTabDragState>();
                            st.tearoff_preview_window = Some((any_handle, desired_display));
                            st.tearoff_preview_opening = false;
                        }
                    } else {
                        let _ = cx.update_window(any_handle, |_, w, _| w.remove_window());
                    }
                } else if cx.has_global::<GlobalTabDragState>() {
                    cx.global_mut::<GlobalTabDragState>().tearoff_preview_opening = false;
                }
            });
        }

        window.refresh();
        if let Some((preview_hw, _)) = tearoff_preview_window {
            let _ = cx.update_window(preview_hw, |_, preview_win, _| preview_win.refresh());
        }
        if let Some(prev) = prev_target {
            if prev != current_window && Some(prev) != new_target_window {
                let _ = cx.update_window(prev, |_, other_win, _| other_win.refresh());
            }
        }
        if let Some(target) = new_target_window {
            if target != current_window {
                let _ = cx.update_window(target, |_, other_win, _| other_win.refresh());
            }
        }
    }

    fn handle_tab_drag_end(
        &mut self,
        _event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_window = window.window_handle();
        let state = cx
            .try_global::<GlobalTabDragState>()
            .cloned()
            .unwrap_or_default();
        let Some(dragged) = state.active else {
            return;
        };
        if dragged.source_window != current_window {
            return;
        }

        // Dismiss any floating tear-off silhouette overlay immediately.
        if let Some((preview_hw, _)) = state.tearoff_preview_window {
            let _ = cx.update_window(preview_hw, |_, preview_win, _| {
                preview_win.remove_window();
            });
        }

        // Clear drag state immediately so drop executes at most once.
        cx.set_global(GlobalTabDragState::default());

        match state.target_window {
            Some(target_win) if target_win == current_window => {
                if let Some(slot) = state.target_insert_index {
                    let moved = self.workspace.update(cx, |w, cx| {
                        let moved = w.move_tab_to_slot(dragged.tab_index, slot);
                        if moved {
                            cx.notify();
                        }
                        moved
                    });
                    if moved {
                        self.update_native_menus(cx);
                    }
                }
                window.refresh();
            }
            Some(dest_window) => {
                let (taken_editor, source_became_empty) = self.workspace.update(cx, |w, cx| {
                    let ed = w.take_editor(dragged.tab_index);
                    let empty = w.editors.is_empty();
                    cx.notify();
                    (ed, empty)
                });

                if let Some(editor) = taken_editor {
                    let insert_slot = state.target_insert_index.unwrap_or(usize::MAX);
                    let mut editor_slot = Some(editor);
                    let transferred = cx
                        .update_window(dest_window, |any_view, dest_win, cx| {
                            if let Ok(dest_view) = any_view.downcast::<WindowView>() {
                                if let Some(ed) = editor_slot.take() {
                                    dest_view.update(cx, |view, cx| {
                                        view.workspace.update(cx, |w, cx| {
                                            w.insert_editor_at(ed, insert_slot);
                                            cx.notify();
                                        });
                                        view.update_native_menus(cx);
                                        view.editor.update(cx, |ed_view, cx| {
                                            ed_view.focus_handle.focus(dest_win, cx);
                                        });
                                        cx.notify();
                                    });
                                    dest_win.activate_window();
                                    dest_win.refresh();
                                    return true;
                                }
                            }
                            false
                        })
                        .unwrap_or(false);

                    if transferred {
                        if source_became_empty {
                            window.remove_window();
                            return;
                        }
                        self.update_native_menus(cx);
                    } else if let Some(ed) = editor_slot.take() {
                        // Destination window disappeared mid-drag; restore safely
                        self.workspace.update(cx, |w, cx| {
                            w.insert_editor_at(ed, dragged.tab_index);
                            cx.notify();
                        });
                    }
                }
                window.refresh();
            }
            None => {
                // Tear off tab into a new window when dragged outside all Zee windows
                // and the source window has at least 2 tabs.
                if self.workspace.read(cx).editors.len() > 1 {
                    self.handle_move_tab_to_new_window(dragged.tab_index, state.last_global_pos, cx);
                }
                window.refresh();
            }
        }
    }

    fn continue_close_window(&mut self, cx: &mut Context<Self>) {
        let mut next_dirty: Option<String> = None;
        self.workspace.update(cx, |w, cx| {
            for (idx, ed) in w.editors.iter().enumerate() {
                if ed.is_modified() {
                    w.active_editor_index = idx;
                    next_dirty = Some(
                        ed.path
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|| self.i18n.get("status.no_name").to_string()),
                    );
                    cx.notify();
                    break;
                }
            }
        });
        if let Some(filename) = next_dirty {
            self.show_dialog(
                DialogType::UnsavedChanges {
                    filename,
                    intent: UnsavedChangesIntent::CloseWindow,
                },
                None,
                cx,
            );
        } else {
            let handle = self.window_handle;
            cx.defer(move |cx| {
                if cx.windows().len() <= 1 {
                    crate::app::persist_session_on_exit_or_last_close(None, cx);
                }
                let _ = cx.update_window(handle, |_, win, _| {
                    win.remove_window();
                });
            });
        }
    }

    fn handle_reopen_closed_tab(
        &mut self,
        _: &ReopenClosedTab,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog.is_some() {
            return;
        }
        let reopened = self.workspace.update(cx, |w, cx| {
            let ok = w.reopen_closed_tab();
            if ok {
                cx.notify();
            }
            ok
        });
        if reopened {
            self.update_native_menus(cx);
        }
    }

    fn handle_close_other_tabs(&mut self, keep_index: usize, cx: &mut Context<Self>) {
        let targets = self.workspace.read(cx).closable_other_indices(keep_index);
        self.close_tab_batch(&targets, cx);
    }

    fn handle_close_tabs_to_right(&mut self, index: usize, cx: &mut Context<Self>) {
        let targets = self.workspace.read(cx).closable_right_indices(index);
        self.close_tab_batch(&targets, cx);
    }

    fn close_tab_batch(&mut self, indices: &[usize], cx: &mut Context<Self>) {
        if indices.is_empty() {
            return;
        }
        let first_dirty = self.workspace.update(cx, |w, cx| {
            let dirty = w.close_clean_tabs(indices);
            cx.notify();
            dirty
        });
        if let Some(dirty_idx) = first_dirty {
            let filename = self
                .workspace
                .read(cx)
                .editors
                .get(dirty_idx)
                .and_then(|e| e.path.as_ref())
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.i18n.get("status.no_name").to_string());
            self.workspace.update(cx, |w, cx| {
                w.active_editor_index = dirty_idx;
                cx.notify();
            });
            self.show_dialog(
                DialogType::UnsavedChanges {
                    filename,
                    intent: UnsavedChangesIntent::CloseTab,
                },
                None,
                cx,
            );
        }
        self.update_native_menus(cx);
    }

    fn handle_move_tab_to_new_window(
        &mut self,
        tab_index: usize,
        origin_screen_pos: Option<Point<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.read(cx).editors.len() <= 1 {
            return;
        }
        let taken = self.workspace.update(cx, |w, cx| {
            let ed = w.take_editor(tab_index);
            cx.notify();
            ed
        });
        if let Some(editor) = taken {
            crate::app::open_window_with_editor(
                editor,
                origin_screen_pos,
                self.config.clone(),
                self.i18n.clone(),
                cx,
            );
            self.update_native_menus(cx);
            Self::close_window_if_empty(self.window_handle, &self.workspace, None, cx);
        }
    }

    fn handle_copy_tab_path(&mut self, tab_index: usize, cx: &mut Context<Self>) {
        if let Some(path_str) = self
            .workspace
            .read(cx)
            .editors
            .get(tab_index)
            .and_then(|e| e.path.as_ref())
            .map(|p| p.to_string_lossy().into_owned())
        {
            cx.write_to_clipboard(ClipboardItem::new_string(path_str));
        }
    }

    fn handle_reveal_tab_in_file_manager(&mut self, tab_index: usize, cx: &mut Context<Self>) {
        let Some(path) = self
            .workspace
            .read(cx)
            .editors
            .get(tab_index)
            .and_then(|e| e.path.clone())
        else {
            return;
        };
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open")
                .arg("-R")
                .arg(&path)
                .spawn();
        }
        #[cfg(target_os = "windows")]
        {
            let _ = std::process::Command::new("explorer")
                .arg(format!("/select,{}", path.display()))
                .spawn();
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let target = path.parent().unwrap_or(path.as_path());
            let _ = std::process::Command::new("xdg-open").arg(target).spawn();
        }
    }

    fn handle_next_tab(&mut self, _: &NextTab, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.next_tab();
            cx.notify();
        });
    }

    fn handle_prev_tab(&mut self, _: &PrevTab, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.prev_tab();
            cx.notify();
        });
    }

    fn handle_undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        self.workspace.update(cx, |w, cx| {
            let had_editor = if let Some(editor) = w.active_editor_mut() {
                editor.undo();
                true
            } else {
                false
            };
            if had_editor {
                w.ensure_active_editor_cursor_visible(false);
                w.update_outline();
            }
            cx.notify();
        });
    }

    fn handle_redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        self.workspace.update(cx, |w, cx| {
            let had_editor = if let Some(editor) = w.active_editor_mut() {
                editor.redo();
                true
            } else {
                false
            };
            if had_editor {
                w.ensure_active_editor_cursor_visible(false);
                w.update_outline();
            }
            cx.notify();
        });
    }

    fn handle_cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = &self.dialog {
            dialog.update(cx, |d, cx| {
                d.handle_cut(cx);
            });
            return;
        }
        if self.find_panel.read(cx).has_focus(window) {
            self.find_panel.update(cx, |fp, cx| {
                fp.handle_cut(window, cx);
            });
            return;
        }

        let mut text_to_copy = None;
        self.workspace.update(cx, |w, cx| {
            let vi_mode = w.config.vi_mode;
            let did_edit = if let Some(editor) = w.active_editor_mut() {
                if editor.vi_mode == zee_core::ViMode::VisualBlock {
                    text_to_copy = Some(editor.get_visual_block_text());
                    if !editor.read_only {
                        editor.delete_visual_block();
                        editor.vi_mode = if vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                        true
                    } else {
                        false
                    }
                } else if let Some(range) = editor.selection.clone() {
                    text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                    if !editor.read_only {
                        editor.delete(range);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if did_edit {
                w.ensure_active_editor_cursor_visible(false);
                w.update_outline();
            }
            cx.notify();
        });
        if let Some(text) = text_to_copy {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn handle_copy(&mut self, _: &Copy, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = &self.dialog {
            dialog.update(cx, |d, cx| {
                d.handle_copy(cx);
            });
            return;
        }
        if self.find_panel.read(cx).has_focus(window) {
            self.find_panel.update(cx, |fp, cx| {
                fp.handle_copy(window, cx);
            });
            return;
        }

        let workspace = self.workspace.read(cx);
        if let Some(editor) = workspace.active_editor() {
            if editor.vi_mode == zee_core::ViMode::VisualBlock {
                let text = editor.get_visual_block_text();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            } else if let Some(range) = editor.selection.clone() {
                let text = editor.rope.slice(range).to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
    }

    fn handle_paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text() {
                let text = text.clone();
                if let Some(dialog) = &self.dialog {
                    dialog.update(cx, |d, cx| {
                        d.handle_paste(&text, cx);
                    });
                    return;
                }
                if self.find_panel.read(cx).has_focus(window) {
                    self.find_panel.update(cx, |fp, cx| {
                        fp.handle_paste(&text, window, cx);
                    });
                    return;
                }

                self.workspace.update(cx, |w, cx| {
                    let vi_mode = w.config.vi_mode;
                    let did_edit = if let Some(editor) = w.active_editor_mut() {
                        if editor.read_only {
                            false
                        } else {
                            editor.with_undo_group(|ed| {
                                if ed.vi_mode == zee_core::ViMode::VisualBlock {
                                    ed.delete_visual_block();
                                    ed.vi_mode = if vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                                } else if let Some(range) = ed.selection.clone() {
                                    ed.delete(range);
                                }
                                ed.insert(ed.cursor, &text);
                            });
                            true
                        }
                    } else {
                        false
                    };
                    if did_edit {
                        w.ensure_active_editor_cursor_visible(false);
                        w.update_outline();
                    }
                    cx.notify();
                });
            }
        }
    }

    fn handle_select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = &self.dialog {
            dialog.update(cx, |d, cx| {
                d.handle_select_all(cx);
            });
            return;
        }
        if self.find_panel.read(cx).has_focus(window) {
            self.find_panel.update(cx, |fp, cx| {
                fp.handle_select_all(window, cx);
            });
            return;
        }

        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.select_all();
            }
            cx.notify();
        });
    }

    fn handle_toggle_comment(&mut self, _: &crate::app::ToggleComment, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.toggle_comment();
            }
            cx.notify();
        });
    }

    fn handle_move_line_up(&mut self, _: &MoveLineUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                if editor.move_lines_up() {
                    w.ensure_active_editor_cursor_visible(false);
                    w.update_outline();
                }
            }
            cx.notify();
        });
    }

    fn handle_move_line_down(&mut self, _: &MoveLineDown, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                if editor.move_lines_down() {
                    w.ensure_active_editor_cursor_visible(false);
                    w.update_outline();
                }
            }
            cx.notify();
        });
    }

    fn handle_duplicate_line(&mut self, _: &DuplicateLine, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                if editor.duplicate_line_or_selection() {
                    w.ensure_active_editor_cursor_visible(false);
                    w.update_outline();
                }
            }
            cx.notify();
        });
    }

    fn handle_delete_line(&mut self, _: &DeleteLine, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                if editor.delete_lines() {
                    w.ensure_active_editor_cursor_visible(false);
                    w.update_outline();
                }
            }
            cx.notify();
        });
    }

    fn handle_format_document(&mut self, _: &crate::app::FormatDocument, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        self.workspace.update(cx, |w, cx| {
            w.apply_plugin_transform("format_json");
            cx.notify();
        });
    }

    fn handle_sort_lines(&mut self, _: &crate::app::SortLines, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        self.workspace.update(cx, |w, cx| {
            w.apply_plugin_transform("sort_lines");
            cx.notify();
        });
    }

    fn handle_find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        self.find_panel.update(cx, |p, cx| p.show(false, window, cx));
    }

    fn handle_replace(&mut self, _: &Replace, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        self.find_panel.update(cx, |p, cx| p.show(true, window, cx));
    }

    fn handle_close_find(&mut self, _: &CloseFind, _window: &mut Window, cx: &mut Context<Self>) {
        if self.find_panel.read(cx).is_visible() {
            self.find_panel.update(cx, |p, cx| p.hide(cx));
        }
    }

    fn handle_toggle_sidebar(&mut self, _: &ToggleSidebar, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.toggle_sidebar();
            cx.notify();
        });
        cx.notify();
    }

    fn handle_toggle_outline(&mut self, _: &ToggleOutline, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.sidebar_visible = true;
            w.sidebar_tab = crate::workspace::SidebarTab::Outline;
            w.update_outline();
            cx.notify();
        });
        cx.notify();
    }

    fn handle_toggle_files(&mut self, _: &ToggleFiles, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.sidebar_visible = true;
            w.sidebar_tab = crate::workspace::SidebarTab::Files;
            cx.notify();
        });
        cx.notify();
    }

    fn handle_refresh_file_tree(&mut self, _: &RefreshFileTree, _window: &mut Window, cx: &mut Context<Self>) {
        self.vcs_status_cache.invalidate();
        self.workspace.update(cx, |w, cx| {
            w.file_tree.refresh();
            w.update_outline();
            cx.notify();
        });
        self.update_native_menus(cx);
        cx.notify();
    }

    /// Schedules a background refresh of [`Self::vcs_status_cache`] via the active `vcs_provider`
    /// Lua plugin whenever the active VCS probe directory (workspace root, active file's folder, or
    /// sidebar-selected repo) or loaded plugins changed, or when the cache was invalidated.
    fn schedule_vcs_refresh(&mut self, cx: &mut Context<Self>) {
        let (probe_dir, plugins_version, vcs_source) = {
            let ws = self.workspace.read(cx);
            (
                ws.active_vcs_probe_dir(),
                ws.plugins_version,
                ws.plugin_manager.vcs_plugin_source(),
            )
        };
        let Some(vcs) = vcs_source else {
            let needs_clear = {
                let ws = self.workspace.read(cx);
                ws.vcs_is_repo || !ws.vcs_branch.is_empty() || !ws.vcs_commits.is_empty()
            };
            if needs_clear {
                self.workspace.update(cx, |w, cx| {
                    w.set_vcs_status(zee_core::vcs::VcsStatus::default());
                    cx.notify();
                });
            }
            return;
        };

        let cache_key = (probe_dir.clone(), plugins_version);
        if !self.vcs_status_cache.needs_refresh(&cache_key) {
            return;
        }

        let generation = self.vcs_status_cache.begin_refresh(cache_key.clone());
        let bg_executor = cx.background_executor().clone();
        let bg_root = probe_dir;

        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let status = bg_executor
                    .spawn(async move {
                        vcs.vcs_status(&bg_root, 50).unwrap_or_default()
                    })
                    .await;

                let _ = this.update(&mut cx, |view, cx| {
                    let Some(cache_changed) = view
                        .vcs_status_cache
                        .apply_result(cache_key.clone(), generation, status.clone())
                    else {
                        // Stale generation or superseded key: do not overwrite newer Workspace VCS state.
                        return;
                    };
                    let current_probe = view.workspace.read(cx).active_vcs_probe_dir();
                    let mut panel_changed = false;
                    if current_probe == cache_key.0 {
                        let expected_repo_root = if status.is_repo {
                            if !status.repo_root.is_empty() {
                                Some(PathBuf::from(&status.repo_root))
                            } else {
                                Some(view.workspace.read(cx).file_tree.root_path.clone())
                            }
                        } else {
                            None
                        };
                        let needs_update = {
                            let w = view.workspace.read(cx);
                            w.vcs_is_repo != status.is_repo
                                || w.vcs_repo_root != expected_repo_root
                                || w.vcs_has_nested_repos != status.has_nested_repos
                                || w.vcs_branch != status.branch
                                || w.vcs_commits != status.commits
                        };
                        if needs_update {
                            panel_changed = true;
                            view.workspace.update(cx, |w, cx| {
                                w.set_vcs_status(status);
                                cx.notify();
                            });
                        }
                    }
                    if cache_changed || panel_changed {
                        cx.notify();
                    }
                });
            }
        }).detach();
    }

    /// Rebuilds the macOS native menu bar (and schedules a background VCS refresh if stale)
    /// without ever performing synchronous subprocess calls on the UI thread.
    #[allow(unused_variables)]
    pub(crate) fn update_native_menus(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let (has_active_editor, has_active_file, can_undo, can_redo, has_selection, active_syntax) = {
                let ws = self.workspace.read(cx);
                let active_editor = ws.active_editor();
                (
                    active_editor.is_some(),
                    active_editor.and_then(|e| e.path.as_ref()).is_some(),
                    active_editor.map(|e| !e.undo_stack.is_empty()).unwrap_or(false),
                    active_editor.map(|e| !e.redo_stack.is_empty()).unwrap_or(false),
                    active_editor.map(|e| e.selection.is_some()).unwrap_or(false),
                    active_editor
                        .and_then(|e| e.syntax_highlighter.as_ref().map(|h| h.def.meta.name.clone())),
                )
            };

            let ctx = crate::app::MenuContext {
                has_active_editor,
                has_active_file,
                can_undo,
                can_redo,
                has_selection,
                active_syntax,
            };

            {
                let ws = self.workspace.read(cx);
                cx.set_menus(crate::app::build_native_menus(
                    &self.i18n,
                    &self.config,
                    Some(&ws.plugin_manager),
                    Some(&ctx),
                ));
            }
        }

        self.schedule_vcs_refresh(cx);
    }

    /// Hot-reloads plugins and outline for this window and optionally rebuilds the
    /// macOS native menu bar (with full live `MenuContext`) without restarting Zee.
    pub(crate) fn reload_plugins_and_menus(&mut self, refresh_native_menu: bool, cx: &mut Context<Self>) {
        self.vcs_status_cache.invalidate();
        self.workspace.update(cx, |w, cx| {
            w.reload_plugins();
            w.update_outline();
            cx.notify();
        });
        let plugins_ver = self.workspace.read(cx).plugins_version;
        self.plugins_version = plugins_ver;
        if refresh_native_menu {
            self.update_native_menus(cx);
        } else {
            self.schedule_vcs_refresh(cx);
        }
        cx.notify();
    }

    fn handle_toggle_line_numbers(&mut self, _: &ToggleLineNumbers, _window: &mut Window, cx: &mut Context<Self>) {
        self.config.line_numbers = !self.config.line_numbers;
        let line_numbers = self.config.line_numbers;
        let _ = Config::write_key("line_numbers", &line_numbers.to_string());
        self.workspace.update(cx, |w, cx| {
            w.config.line_numbers = line_numbers;
            cx.notify();
        });
        self.update_native_menus(cx);
        cx.notify();
    }

    fn handle_toggle_word_wrap(&mut self, _: &ToggleWordWrap, _window: &mut Window, cx: &mut Context<Self>) {
        self.config.word_wrap = !self.config.word_wrap;
        let word_wrap = self.config.word_wrap;
        let _ = Config::write_key("word_wrap", &word_wrap.to_string());
        self.workspace.update(cx, |w, cx| {
            w.config.word_wrap = word_wrap;
            cx.notify();
        });
        self.update_native_menus(cx);
        cx.notify();
    }

    fn handle_toggle_show_whitespace(&mut self, _: &ToggleShowWhitespace, _window: &mut Window, cx: &mut Context<Self>) {
        self.config.show_whitespace = !self.config.show_whitespace;
        let show_whitespace = self.config.show_whitespace;
        let _ = Config::write_key("show_whitespace", &show_whitespace.to_string());
        self.workspace.update(cx, |w, cx| {
            w.config.show_whitespace = show_whitespace;
            cx.notify();
        });
        self.update_native_menus(cx);
        cx.notify();
    }

    fn handle_toggle_auto_close_brackets(&mut self, _: &ToggleAutoCloseBrackets, _window: &mut Window, cx: &mut Context<Self>) {
        self.config.auto_close_brackets = !self.config.auto_close_brackets;
        let auto_close_brackets = self.config.auto_close_brackets;
        let _ = Config::write_key("auto_close_brackets", &auto_close_brackets.to_string());
        self.workspace.update(cx, |w, cx| {
            w.config.auto_close_brackets = auto_close_brackets;
            cx.notify();
        });
        self.update_native_menus(cx);
        cx.notify();
    }

    fn handle_toggle_vi_mode(&mut self, _: &ToggleViMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_panel.read(cx).is_visible() {
            self.find_panel.update(cx, |p, cx| p.hide(cx));
        }

        self.config.vi_mode = !self.config.vi_mode;
        let vi_mode = self.config.vi_mode;
        let vp = window.viewport_size();
        self.workspace.update(cx, |w, cx| {
            w.config.vi_mode = vi_mode;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            let word_wrap = w.config.word_wrap;
            let tab_size = w.config.tab_size;
            let m = w.viewport_metrics;
            for editor in w.editors.iter_mut() {
                editor.vi_mode = if vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                editor.selection = None;
                editor.selection_anchor = None;
                editor.ensure_cursor_visible_with_metrics(
                    m.visible_lines,
                    m.visible_cols,
                    word_wrap,
                    tab_size,
                    m.wrap_width_px,
                    m.ascii_width_px,
                    m.cjk_width_px,
                    None,
                    false,
                );
            }
            cx.notify();
        });
        self.editor.update(cx, |editor, cx| {
            editor.focus_handle.focus(window, cx);
        });
        self.update_native_menus(cx);
        cx.notify();
    }

    fn handle_toggle_trim_trailing_whitespace(&mut self, _: &ToggleTrimTrailingWhitespace, _window: &mut Window, cx: &mut Context<Self>) {
        self.config.trim_trailing_whitespace = !self.config.trim_trailing_whitespace;
        let val = self.config.trim_trailing_whitespace;
        let _ = Config::write_key("trim_trailing_whitespace", &val.to_string());
        self.workspace.update(cx, |w, cx| {
            w.config.trim_trailing_whitespace = val;
            cx.notify();
        });
        self.update_native_menus(cx);
        cx.notify();
    }

    fn handle_toggle_ensure_final_newline(&mut self, _: &ToggleEnsureFinalNewline, _window: &mut Window, cx: &mut Context<Self>) {
        self.config.ensure_final_newline = !self.config.ensure_final_newline;
        let val = self.config.ensure_final_newline;
        let _ = Config::write_key("ensure_final_newline", &val.to_string());
        self.workspace.update(cx, |w, cx| {
            w.config.ensure_final_newline = val;
            cx.notify();
        });
        self.update_native_menus(cx);
        cx.notify();
    }

    fn handle_set_encoding_utf8(&mut self, _: &SetEncodingUtf8, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.encoding = zee_core::Encoding::Utf8;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_encoding_shift_jis(&mut self, _: &SetEncodingShiftJis, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.encoding = zee_core::Encoding::ShiftJis;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_encoding_euc_jp(&mut self, _: &SetEncodingEucJp, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.encoding = zee_core::Encoding::EucJp;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_encoding_utf8_bom(&mut self, _: &SetEncodingUtf8Bom, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.encoding = zee_core::Encoding::Utf8Bom;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_encoding_utf16_le(&mut self, _: &SetEncodingUtf16Le, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.encoding = zee_core::Encoding::Utf16Le;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_encoding_utf16_be(&mut self, _: &SetEncodingUtf16Be, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.encoding = zee_core::Encoding::Utf16Be;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_encoding_iso_2022_jp(&mut self, _: &SetEncodingIso2022Jp, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.encoding = zee_core::Encoding::Iso2022Jp;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_encoding_latin1(&mut self, _: &SetEncodingLatin1, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.encoding = zee_core::Encoding::Latin1;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_line_ending_lf(&mut self, _: &SetLineEndingLf, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.line_ending = zee_core::LineEnding::Lf;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_line_ending_crlf(&mut self, _: &SetLineEndingCrlf, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.line_ending = zee_core::LineEnding::Crlf;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_line_ending_cr(&mut self, _: &SetLineEndingCr, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.line_ending = zee_core::LineEnding::Cr;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn handle_set_theme(&mut self, action: &SetTheme, _window: &mut Window, cx: &mut Context<Self>) {
        self.set_theme(&action.name, cx);
    }

    fn handle_set_syntax(&mut self, action: &SetSyntax, _window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.workspace.update(cx, |w, cx| {
            let updated = w.set_active_syntax(&action.name);
            if updated {
                cx.notify();
            }
            updated
        });
        if changed {
            self.update_native_menus(cx);
            cx.notify();
        }
    }

    fn handle_set_language(&mut self, action: &crate::app::SetLanguage, _window: &mut Window, cx: &mut Context<Self>) {
        self.set_language(&action.id, cx);
    }

    fn set_language(&mut self, lang_id: &str, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.config.language = lang_id.to_string();
            let _ = Config::write_key("language", lang_id);
            cx.notify();
        });
    }

    fn set_theme(&mut self, name: &str, cx: &mut Context<Self>) {
        let is_default = zee_core::theme::is_default_theme(name);
        let theme = if is_default {
            crate::app::resolve_theme(
                &zee_core::config::Config { theme: "os-default".to_string(), ..Default::default() },
                cx.window_appearance(),
            )
        } else {
            zee_core::theme::Theme::find_by_name(name)
                .unwrap_or_default()
        };
        
        let saved_key = if is_default {
            "os-default".to_string()
        } else {
            theme.meta.name.to_lowercase().replace(' ', "-")
        };

        self.workspace.update(cx, |w, cx| {
            w.theme = theme.clone();
            w.config.theme = saved_key.clone();
            cx.notify();
        });
        
        self.config.theme = saved_key.clone();
        let _ = Config::write_key("theme", &saved_key);
        self.update_native_menus(cx);
        cx.notify();
    }

    fn handle_go_to_line(&mut self, _: &GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        self.show_dialog(DialogType::GoToLine, Some(window), cx);
    }

    fn handle_fuzzy_finder(&mut self, _: &FuzzyFinder, window: &mut Window, cx: &mut Context<Self>) {
        self.show_dialog(DialogType::FuzzyFinder, Some(window), cx);
    }

    fn handle_project_search(&mut self, _: &ProjectSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.show_dialog(DialogType::ProjectSearch, Some(window), cx);
    }

    fn handle_convert_tabs_to_spaces(&mut self, _: &ConvertTabsToSpaces, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        let tab_size = self.workspace.read(cx).config.tab_size;
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.convert_tabs_to_spaces(tab_size);
                cx.notify();
            }
        });
    }

    fn handle_convert_spaces_to_tabs(&mut self, _: &ConvertSpacesToTabs, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.find_panel.read(cx).has_focus(window) {
            return;
        }
        let tab_size = self.workspace.read(cx).config.tab_size;
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.convert_spaces_to_tabs(tab_size);
                cx.notify();
            }
        });
    }

    fn handle_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.show_dialog(DialogType::Settings, Some(window), cx);
    }

    fn handle_zoom_in(&mut self, _: &ZoomIn, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            let size = (w.config.font_size + 1.0).min(48.0);
            w.config.font_size = size;
            w.config.line_height = (size * 1.55).round();
            let _ = Config::write_key("font_size", &format!("{:.1}", size));
            let _ = Config::write_key("line_height", &format!("{:.1}", w.config.line_height));
            cx.notify();
        });
        cx.notify();
    }

    fn handle_zoom_out(&mut self, _: &ZoomOut, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            let size = (w.config.font_size - 1.0).max(8.0);
            w.config.font_size = size;
            w.config.line_height = (size * 1.55).round();
            let _ = Config::write_key("font_size", &format!("{:.1}", size));
            let _ = Config::write_key("line_height", &format!("{:.1}", w.config.line_height));
            cx.notify();
        });
        cx.notify();
    }

    fn handle_reset_zoom(&mut self, _: &ResetZoom, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.config.font_size = 12.0;
            w.config.line_height = 19.0;
            let _ = Config::write_key("font_size", "12.0");
            let _ = Config::write_key("line_height", "19.0");
            cx.notify();
        });
        cx.notify();
    }

    pub fn has_modified_buffers(&self, cx: &App) -> bool {
        self.workspace.read(cx).has_modified_buffers()
    }

    pub fn handle_about(&mut self, _: &About, window: &mut Window, cx: &mut Context<Self>) {
        self.show_dialog(DialogType::About, Some(window), cx);
    }

    pub fn handle_check_for_updates(&mut self, _: &CheckForUpdates, window: &mut Window, cx: &mut Context<Self>) {
        self.show_dialog(DialogType::Update, Some(window), cx);
    }

    pub fn handle_quit(&mut self, _action: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        let mut modified_file = None;
        let mut target_idx = None;
        
        self.workspace.update(cx, |w, _| {
            for (idx, editor) in w.editors.iter().enumerate() {
                if editor.is_modified() {
                    modified_file = Some(editor.path.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or(self.i18n.get("status.no_name").to_string()));
                    target_idx = Some(idx);
                    break;
                }
            }
            if let Some(idx) = target_idx {
                w.active_editor_index = idx;
            }
        });

        if let Some(filename) = modified_file {
            self.show_dialog(DialogType::UnsavedChanges { filename, intent: UnsavedChangesIntent::Quit }, Some(window), cx);
        } else {
            cx.propagate();
        }
    }

    pub fn handle_exit(&mut self, _action: &Exit, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modified_buffers(cx) {
            self.handle_quit(&Quit {}, window, cx);
        } else {
            cx.propagate();
        }
    }

    fn handle_export_config(&mut self, _: &ExportConfig, _window: &mut Window, cx: &mut Context<Self>) {
        self.trigger_export(false, cx);
    }

    fn handle_export_all(&mut self, _: &ExportAll, _window: &mut Window, cx: &mut Context<Self>) {
        self.trigger_export(true, cx);
    }

    fn handle_import_config(&mut self, _: &ImportConfig, _window: &mut Window, cx: &mut Context<Self>) {
        self.trigger_import(cx);
    }

    fn handle_manage_plugins(&mut self, _: &ManagePlugins, window: &mut Window, cx: &mut Context<Self>) {
        self.show_dialog(DialogType::PluginManager, Some(window), cx);
    }

    fn handle_open_plugins_folder(&mut self, _: &OpenPluginsFolder, _window: &mut Window, _cx: &mut Context<Self>) {
        if let Some(dir) = zee_core::plugin::PluginManager::plugins_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = zee_core::selfupdate::open_url(&dir.to_string_lossy());
        }
    }

    fn handle_reload_file(&mut self, _: &ReloadFile, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let info = self.workspace.read(cx).active_editor().and_then(|e| {
            let path = e.path.as_ref()?;
            let file_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            Some((e.id, e.is_modified(), file_name))
        });
        let Some((editor_id, is_modified, file_name)) = info else {
            return;
        };

        if is_modified {
            self.pending_reopen_encoding = None;
            self.show_dialog(
                DialogType::UnsavedChanges {
                    filename: file_name,
                    intent: UnsavedChangesIntent::Reload,
                },
                Some(window),
                cx,
            );
        } else {
            self.spawn_async_reload_by_id(editor_id, false, cx);
        }
    }

    fn handle_open_recent(&mut self, action: &OpenRecent, _window: &mut Window, cx: &mut Context<Self>) {
        let path = std::path::PathBuf::from(&action.path);
        let i18n = self.i18n.clone();
        let opened = self.workspace.update(cx, |w, cx| {
            let ok = w.open_file_or_alert(&path, &i18n);
            cx.notify();
            ok
        });
        if opened {
            self.update_native_menus(cx);
        }
        cx.notify();
    }

    fn handle_clear_recent(&mut self, _: &ClearRecent, _window: &mut Window, cx: &mut Context<Self>) {
        let mut recent = zee_core::recent::RecentFiles::load();
        recent.clear();
        self.update_native_menus(cx);
        cx.notify();
    }

    fn handle_apply_template(&mut self, action: &ApplyTemplate, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.new_from_template(&action.id);
            w.update_outline();
            cx.notify();
        });
        cx.notify();
    }

    fn handle_open_templates_folder(&mut self, _: &OpenTemplatesFolder, _window: &mut Window, _cx: &mut Context<Self>) {
        if let Some(dir) = zee_core::template::Template::templates_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = zee_core::selfupdate::open_url(&dir.to_string_lossy());
        }
    }

    fn trigger_export(&mut self, include_plugins: bool, cx: &mut Context<Self>) {
        if self.save_dialog_in_flight {
            return;
        }
        let default_name = if include_plugins { "zee-backup.zip" } else { "zee-config.zip" };
        let default_dir = zee_core::file_tree::user_root_dir();
        self.save_dialog_in_flight = true;
        let path_receiver = cx.prompt_for_new_path(&default_dir, Some(default_name));
        let bg_executor = cx.background_executor().clone();
        cx.spawn(move |this_weak: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let chosen = match path_receiver.await {
                    Ok(Ok(path)) => path,
                    Ok(Err(err)) => {
                        eprintln!("Export backup dialog error: {}", err);
                        None
                    }
                    Err(_) => None,
                };
                let _ = this_weak.update(&mut cx, |this, _| {
                    this.save_dialog_in_flight = false;
                });

                if let Some(path) = chosen {
                    let path_for_bg = path.clone();
                    let res = bg_executor
                        .spawn(async move { zee_core::export_backup(&path_for_bg, include_plugins) })
                        .await;
                    let _ = this_weak.update(&mut cx, |this, cx| {
                        match res {
                            Ok(report) => {
                                let title = this.i18n.get("dialog.backup.export_title").to_string();
                                let msg = this.i18n.get("dialog.backup.export_success")
                                    .replace("{count}", &report.total_files.to_string())
                                    .replace("{path}", &path.to_string_lossy());
                                this.show_dialog(DialogType::Message { title, message: msg }, None, cx);
                            }
                            Err(e) => {
                                let title = this.i18n.get("dialog.backup.error_title").to_string();
                                let msg = format!("{}", e);
                                this.show_dialog(DialogType::Message { title, message: msg }, None, cx);
                            }
                        }
                    });
                }
            }
        }).detach();
    }

    fn trigger_import(&mut self, cx: &mut Context<Self>) {
        if self.open_dialog_in_flight {
            return;
        }
        self.open_dialog_in_flight = true;
        let path_receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let bg_executor = cx.background_executor().clone();
        cx.spawn(move |this_weak: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let chosen = match path_receiver.await {
                    Ok(Ok(paths)) => paths.and_then(|mut v| v.drain(..).next()),
                    Ok(Err(err)) => {
                        eprintln!("Import backup dialog error: {}", err);
                        None
                    }
                    Err(_) => None,
                };
                let _ = this_weak.update(&mut cx, |this, _| {
                    this.open_dialog_in_flight = false;
                });

                if let Some(path) = chosen {
                    let path_for_bg = path.clone();
                    let res = bg_executor
                        .spawn(async move { zee_core::import_backup(&path_for_bg) })
                        .await;
                    let _ = this_weak.update(&mut cx, |this, cx| {
                        match res {
                            Ok(report) => {
                                let appearance = cx.window_appearance();
                                this.workspace.update(cx, |w, cx| {
                                    w.reload_config_with_appearance(appearance);
                                    w.reload_plugins();
                                    cx.notify();
                                });
                                crate::app::reload_plugins_all_windows(cx);
                                let title = this.i18n.get("dialog.backup.import_title").to_string();
                                let msg = this.i18n.get("dialog.backup.import_success")
                                    .replace("{count}", &report.total_files.to_string());
                                this.show_dialog(DialogType::Message { title, message: msg }, None, cx);
                            }
                            Err(e) => {
                                let title = this.i18n.get("dialog.backup.error_title").to_string();
                                let msg = format!("{}", e);
                                this.show_dialog(DialogType::Message { title, message: msg }, None, cx);
                            }
                        }
                    });
                }
            }
        }).detach();
    }

    fn handle_execute_plugin_command(&mut self, action: &ExecutePluginCommand, _window: &mut Window, cx: &mut Context<Self>) {
        let cmd = action.command.clone();
        self.workspace.update(cx, |w, cx| {
            w.apply_plugin_transform(&cmd);
            cx.notify();
        });
    }

    fn handle_open_vcs_history(&mut self, _: &OpenVcsHistory, _window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |w, cx| {
            w.sidebar_visible = true;
            if w.should_show_vcs_history_tab() {
                w.sidebar_tab = crate::workspace::SidebarTab::History;
            }
            cx.notify();
        });
        self.vcs_status_cache.invalidate();
        self.schedule_vcs_refresh(cx);
    }

    fn execute_vcs_action(
        &mut self,
        action_id: String,
        repo_root: PathBuf,
        target_path: PathBuf,
        is_root: bool,
        is_dir: bool,
        is_repo: bool,
        cx: &mut Context<Self>,
    ) {
        let (workspace_root, has_custom_root, has_nested_repos, vcs_source, lang) = {
            let w = self.workspace.read(cx);
            (
                w.file_tree.root_path.clone(),
                w.has_custom_root,
                w.vcs_has_nested_repos,
                w.plugin_manager.vcs_plugin_source(),
                I18n::resolve_lang(&w.config.language),
            )
        };
        let Some(vcs) = vcs_source else {
            return;
        };

        // Host-side safety guard: never allow initializing version control on a subfolder,
        // inside an existing repository, on a parent containing nested repos, or on default home dir.
        let is_workspace_root = zee_core::vcs::paths_refer_to_same_dir(&repo_root, &workspace_root);
        if action_id == "init_snapshot" && (!is_root || !is_workspace_root || !has_custom_root || is_repo || has_nested_repos) {
            let msg_key = if has_nested_repos {
                "sidebar.vcs_nested_repos_hint"
            } else {
                "sidebar.vcs_open_folder_first"
            };
            self.show_dialog(
                DialogType::Message {
                    title: self.i18n.get("sidebar.vcs_init_btn").to_string(),
                    message: self.i18n.get(msg_key).to_string(),
                },
                None,
                cx,
            );
            return;
        }

        let action_ctx = zee_core::vcs::VcsActionContext {
            root: repo_root.to_string_lossy().into_owned(),
            target_path: target_path.to_string_lossy().into_owned(),
            is_root,
            is_dir,
            has_custom_root,
            is_repo,
            lang,
        };
        let action_id_for_ui = action_id.clone();
        let target_path_for_reload = target_path;
        let repo_root_for_history = repo_root;
        let bg_executor = cx.background_executor().clone();

        cx.spawn(move |this_weak: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut cx = cx.clone();
            async move {
                let run_res = bg_executor
                    .spawn(async move {
                        vcs.vcs_run(&action_id, &action_ctx)
                    })
                    .await;

                let _ = this_weak.update(&mut cx, |view, cx| {
                    match run_res {
                        Ok(res) => {
                            if res.refresh_tree || res.reload_buffers || res.open_history {
                                if res.refresh_tree || res.open_history {
                                    view.vcs_status_cache.invalidate();
                                }
                                let mut reload_targets: Vec<(u64, bool)> = Vec::new();
                                view.workspace.update(cx, |w, cx| {
                                    if res.refresh_tree {
                                        w.file_tree.refresh();
                                    }
                                    if res.reload_buffers {
                                        for editor in &w.editors {
                                            if let Some(path) = editor.path.as_ref() {
                                                let is_explicit_target = *path == target_path_for_reload;
                                                if is_explicit_target || !editor.is_modified() {
                                                    reload_targets.push((editor.id, !is_explicit_target));
                                                }
                                            }
                                        }
                                    }
                                    if res.open_history {
                                        w.vcs_selected_dir = Some(repo_root_for_history.clone());
                                        w.sidebar_visible = true;
                                        if w.should_show_vcs_history_tab() {
                                            w.sidebar_tab = crate::workspace::SidebarTab::History;
                                        }
                                    }
                                    cx.notify();
                                });
                                for (editor_id, only_if_clean) in reload_targets {
                                    view.spawn_async_reload_by_id(editor_id, only_if_clean, cx);
                                }
                                if res.refresh_tree || res.open_history {
                                    view.schedule_vcs_refresh(cx);
                                }
                            }
                            if !res.message.is_empty() {
                                let title = if res.title.is_empty() {
                                    action_id_for_ui
                                } else {
                                    res.title
                                };
                                view.show_dialog(
                                    DialogType::Message {
                                        title,
                                        message: res.message,
                                    },
                                    None,
                                    cx,
                                );
                            }
                        }
                        Err(err) => {
                            view.show_dialog(
                                DialogType::Message {
                                    title: "VCS Error".to_string(),
                                    message: format!("{:#}", err),
                                },
                                None,
                                cx,
                            );
                        }
                    }
                });
            }
        })
        .detach();
    }

    fn handle_reopen_with_encoding(&mut self, action: &ReopenWithEncoding, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let enc = self.parse_encoding(&action.encoding);
        let info = self.workspace.read(cx).active_editor().and_then(|e| {
            let path = e.path.as_ref()?;
            let file_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            Some((e.id, e.is_modified(), file_name))
        });
        let Some((editor_id, is_modified, file_name)) = info else {
            return;
        };

        if is_modified {
            self.pending_reopen_encoding = Some((editor_id, enc));
            self.show_dialog(
                DialogType::UnsavedChanges {
                    filename: file_name,
                    intent: UnsavedChangesIntent::Reload,
                },
                Some(window),
                cx,
            );
        } else {
            self.spawn_async_reload_by_id_with_encoding(editor_id, Some(enc), false, cx);
        }
    }

    fn handle_convert_to_encoding(&mut self, action: &ConvertToEncoding, _window: &mut Window, cx: &mut Context<Self>) {
        let enc = self.parse_encoding(&action.encoding);
        self.workspace.update(cx, |w, cx| {
            if let Some(editor) = w.active_editor_mut() {
                editor.encoding = enc;
            }
            cx.notify();
        });
        cx.notify();
    }

    fn parse_encoding(&self, name: &str) -> zee_core::Encoding {
        match name {
            "UTF-8" => zee_core::Encoding::Utf8,
            "UTF-8 with BOM" => zee_core::Encoding::Utf8Bom,
            "UTF-16 LE" => zee_core::Encoding::Utf16Le,
            "UTF-16 BE" => zee_core::Encoding::Utf16Be,
            "Shift-JIS" => zee_core::Encoding::ShiftJis,
            "EUC-JP" => zee_core::Encoding::EucJp,
            "ISO-2022-JP" => zee_core::Encoding::Iso2022Jp,
            "Latin-1" => zee_core::Encoding::Latin1,
            _ => zee_core::Encoding::Utf8,
        }
    }

    fn led_color_to_gpui(&self, color: zee_core::theme::Color) -> Rgba {
        match color {
            zee_core::theme::Color::Rgb(r, g, b) => {
                Rgba {
                    r: r as f32 / 255.0,
                    g: g as f32 / 255.0,
                    b: b as f32 / 255.0,
                    a: 1.0,
                }
            }
            zee_core::theme::Color::Ansi(i) => {
                let (r, g, b) = match i {
                    0 => (0, 0, 0),
                    1 => (170, 0, 0),
                    2 => (0, 170, 0),
                    3 => (170, 170, 0),
                    4 => (0, 0, 170),
                    5 => (170, 0, 170),
                    6 => (0, 170, 170),
                    7 => (170, 170, 170),
                    8 => (85, 85, 85),
                    9 => (255, 85, 85),
                    10 => (85, 255, 85),
                    11 => (255, 255, 85),
                    12 => (85, 85, 255),
                    13 => (255, 85, 255),
                    14 => (85, 255, 255),
                    15 => (255, 255, 255),
                    _ => (128, 128, 128),
                };
                Rgba {
                    r: r as f32 / 255.0,
                    g: g as f32 / 255.0,
                    b: b as f32 / 255.0,
                    a: 1.0,
                }
            }
        }
    }
}

impl Render for WindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        let theme = &workspace.theme;
        let bg = self.led_color_to_gpui(theme.editor.background);
        let desired_title = workspace.compute_window_title();
        let current_window = window.window_handle();
        let drag_state = cx
            .try_global::<GlobalTabDragState>()
            .cloned()
            .unwrap_or_default();
        let incoming_tab_drag = drag_state
            .active
            .as_ref()
            .filter(|d| d.source_window != current_window)
            .filter(|_| drag_state.target_window == Some(current_window))
            .cloned();

        if desired_title != self.last_window_title {
            self.last_window_title = desired_title.clone();
            window.set_window_title(&desired_title);
        }

        let root = div()
            .w_full()
            .h_full()
            .relative() // So dialog can be absolute
            .bg(bg)
            .track_focus(&self.focus_handle)
            .on_drag_move::<DraggedTab>(cx.listener(Self::handle_tab_drag_move))
            .capture_any_mouse_up(cx.listener(Self::handle_tab_drag_end))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::handle_tab_drag_end))
            .on_action(cx.listener(Self::handle_new))
            .on_action(cx.listener(Self::handle_new_tab))
            .on_action(cx.listener(Self::handle_new_window))
            .on_action(cx.listener(Self::handle_open))
            .on_action(cx.listener(Self::handle_open_folder))
            .on_action(cx.listener(Self::handle_open_gdrive))
            .on_action(cx.listener(Self::handle_save))
            .on_action(cx.listener(Self::handle_save_as))
            .on_action(cx.listener(Self::handle_close_tab))
            .on_action(cx.listener(Self::handle_next_tab))
            .on_action(cx.listener(Self::handle_prev_tab))
            .on_action(cx.listener(Self::handle_reopen_closed_tab))
            .on_action(cx.listener(Self::handle_undo))
            .on_action(cx.listener(Self::handle_redo))
            .on_action(cx.listener(Self::handle_cut))
            .on_action(cx.listener(Self::handle_copy))
            .on_action(cx.listener(Self::handle_paste))
            .on_action(cx.listener(Self::handle_select_all))
            .on_action(cx.listener(Self::handle_toggle_comment))
            .on_action(cx.listener(Self::handle_move_line_up))
            .on_action(cx.listener(Self::handle_move_line_down))
            .on_action(cx.listener(Self::handle_duplicate_line))
            .on_action(cx.listener(Self::handle_delete_line))
            .on_action(cx.listener(Self::handle_format_document))
            .on_action(cx.listener(Self::handle_sort_lines))
            .on_action(cx.listener(Self::handle_find))
            .on_action(cx.listener(Self::handle_replace))
            .on_action(cx.listener(Self::handle_close_find))
            .on_action(cx.listener(Self::handle_toggle_sidebar))
            .on_action(cx.listener(Self::handle_toggle_outline))
            .on_action(cx.listener(Self::handle_toggle_files))
            .on_action(cx.listener(Self::handle_refresh_file_tree))
            .on_action(cx.listener(Self::handle_toggle_line_numbers))
            .on_action(cx.listener(Self::handle_toggle_word_wrap))
            .on_action(cx.listener(Self::handle_toggle_show_whitespace))
            .on_action(cx.listener(Self::handle_toggle_auto_close_brackets))
            .on_action(cx.listener(Self::handle_toggle_vi_mode))
            .on_action(cx.listener(Self::handle_toggle_trim_trailing_whitespace))
            .on_action(cx.listener(Self::handle_toggle_ensure_final_newline))
            .on_action(cx.listener(Self::handle_set_encoding_utf8))
            .on_action(cx.listener(Self::handle_set_encoding_utf8_bom))
            .on_action(cx.listener(Self::handle_set_encoding_utf16_le))
            .on_action(cx.listener(Self::handle_set_encoding_utf16_be))
            .on_action(cx.listener(Self::handle_set_encoding_shift_jis))
            .on_action(cx.listener(Self::handle_set_encoding_euc_jp))
            .on_action(cx.listener(Self::handle_set_encoding_iso_2022_jp))
            .on_action(cx.listener(Self::handle_set_encoding_latin1))
            .on_action(cx.listener(Self::handle_reopen_with_encoding))
            .on_action(cx.listener(Self::handle_convert_to_encoding))
            .on_action(cx.listener(Self::handle_set_line_ending_lf))
            .on_action(cx.listener(Self::handle_set_line_ending_crlf))
            .on_action(cx.listener(Self::handle_set_line_ending_cr))
            .on_action(cx.listener(Self::handle_set_theme))
            .on_action(cx.listener(Self::handle_set_syntax))
            .on_action(cx.listener(Self::handle_set_language))
            .on_action(cx.listener(Self::handle_go_to_line))
            .on_action(cx.listener(Self::handle_fuzzy_finder))
            .on_action(cx.listener(Self::handle_project_search))
            .on_action(cx.listener(Self::handle_convert_tabs_to_spaces))
            .on_action(cx.listener(Self::handle_convert_spaces_to_tabs))
            .on_action(cx.listener(Self::handle_open_settings))
            .on_action(cx.listener(Self::handle_export_config))
            .on_action(cx.listener(Self::handle_export_all))
            .on_action(cx.listener(Self::handle_import_config))
            .on_action(cx.listener(Self::handle_manage_plugins))
            .on_action(cx.listener(Self::handle_open_plugins_folder))
            .on_action(cx.listener(Self::handle_open_vcs_history))
            .on_action(cx.listener(Self::handle_execute_plugin_command))
            .on_action(cx.listener(Self::handle_zoom_in))
            .on_action(cx.listener(Self::handle_zoom_out))
            .on_action(cx.listener(Self::handle_reset_zoom))
            .on_action(cx.listener(Self::handle_about))
            .on_action(cx.listener(Self::handle_check_for_updates))
            .on_action(cx.listener(Self::handle_quit))
            .on_action(cx.listener(Self::handle_exit))
            .on_action(cx.listener(Self::handle_reload_file))
            .on_action(cx.listener(Self::handle_open_recent))
            .on_action(cx.listener(Self::handle_clear_recent))
            .on_action(cx.listener(Self::handle_apply_template))
            .on_action(cx.listener(Self::handle_open_templates_folder))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                let mut opened_any = false;
                let mut dir_to_open = None;
                let i18n = this.i18n.clone();
                for path in paths.paths() {
                    if path.is_dir() {
                        if dir_to_open.is_none() {
                            dir_to_open = Some(path.clone());
                        }
                    } else {
                        let ok = this.workspace.update(cx, |w, cx| {
                            let opened = w.open_file_or_alert(path, &i18n);
                            cx.notify();
                            opened
                        });
                        if ok {
                            opened_any = true;
                        }
                    }
                }
                if let Some(dir) = dir_to_open {
                    this.open_folder_async(dir, cx);
                    opened_any = true;
                }
                if opened_any {
                    cx.notify();
                }
            }))
            .child(self.render_layout(cx));

        #[cfg(not(target_os = "macos"))]
        let root = root.child(self.render_menu_dropdown(window, cx));

        let root = root.children(incoming_tab_drag.map(|dragged| {
            let accent = dragged.accent_color;
            let show_body_outline = !drag_state.over_tab_bar;
            let ghost_pos = drag_state
                .target_local_pos
                .map(|p| p - drag_state.grab_offset);

            div()
                .absolute()
                .inset_0()
                .when(show_body_outline, |d| {
                    d.border_2()
                        .border_color(with_alpha(accent, 0.75))
                        .bg(with_alpha(accent, 0.05))
                })
                .children(ghost_pos.map(|pos| {
                    div()
                        .absolute()
                        .left(pos.x)
                        .top(pos.y)
                        .child(DraggedTabGhost::from_dragged(&dragged).render_pill())
                }))
        }));

        let root = root
            .children(self.render_tab_context_menu(window, cx))
            .children(self.render_tab_list_dropdown(window, cx));

        root.child(if let Some(ref dialog) = self.dialog {
            div()
                .occlude()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h_full()
                .child(dialog.clone())
        } else {
            div()
        })
    }
}

impl WindowView {
    fn render_layout(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let container = div().w_full().h_full().flex().flex_col();

        #[cfg(not(target_os = "macos"))]
        let container = container.child(self.menu_bar.clone());

        let (is_sidebar_visible, is_right_sidebar) = {
            let w = self.workspace.read(cx);
            (w.sidebar_visible, w.config.sidebar_position != "left")
        };

        let main_area = div()
            .flex_grow()
            .flex()
            .flex_row()
            .w_full()
            .h_full()
            .overflow_hidden();

        let editor_wrapper = div().flex_grow().h_full().child(self.editor.clone());

        let main_area = if is_sidebar_visible {
            if is_right_sidebar {
                main_area
                    .child(editor_wrapper)
                    .child(self.sidebar.clone())
            } else {
                main_area
                    .child(self.sidebar.clone())
                    .child(editor_wrapper)
            }
        } else {
            main_area.child(editor_wrapper)
        };

        container
            .child(self.tab_bar.clone())
            .children(self.render_update_pending_banner(cx))
            .child(self.find_panel.clone())
            .child(main_area)
            .child(self.status_bar.clone())
    }

    /// Persistent non-blocking banner shown whenever an auto-update has been staged and is
    /// waiting for Zee to exit (e.g. if the user dismissed an Unsaved Changes dialog to finish
    /// editing before restarting). Clicking "Restart Now" dispatches `Quit` via
    /// `window.dispatch_action` (deferred, avoiding GPUI window re-entrancy).
    fn render_update_pending_banner(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if crate::app::pending_restart_kind(cx) != crate::app::PendingRestartKind::AfterUpdate {
            return None;
        }
        let (fg, accent, border_color) = {
            let theme = &self.workspace.read(cx).theme;
            (
                crate::widgets::led_color_to_gpui(theme.ui.panel_fg),
                crate::widgets::led_color_to_gpui(theme.syntax.keyword.unwrap_or(theme.ui.menu_item_active_fg)),
                with_alpha(crate::widgets::led_color_to_gpui(theme.editor.line_number), 0.35),
            )
        };
        let msg = self.i18n.get("banner.update_pending_restart").to_string();
        let restart_label = self.i18n.get("banner.update_restart_now").to_string();

        Some(
            div()
                .w_full()
                .h(px(30.0))
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .bg(with_alpha(accent, 0.14))
                .border_b_1()
                .border_color(border_color)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(accent)
                                .font_weight(FontWeight::BOLD)
                                .child("⬆")
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(fg)
                                .font_weight(FontWeight::MEDIUM)
                                .child(msg)
                        )
                )
                .child(
                    div()
                        .px_2p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(accent)
                        .text_color(gpui::rgb(0xffffff))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.85))
                        .on_mouse_down(MouseButton::Left, cx.listener(|_, _, window, cx| {
                            cx.stop_propagation();
                            window.dispatch_action(Box::new(Quit {}), cx);
                        }))
                        .child(restart_label)
                )
        )
    }

    fn render_tab_context_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let (tab_index, click_pos) = self.tab_context_menu?;
        let ws = self.workspace.read(cx);
        let editor = ws.editors.get(tab_index)?;
        let is_pinned = editor.pinned;
        let has_path = editor.path.is_some();
        let tab_count = ws.editors.len();
        let can_close_others = !ws.closable_other_indices(tab_index).is_empty();
        let can_close_right = !ws.closable_right_indices(tab_index).is_empty();
        let can_move_new_win = tab_count > 1;
        let theme = &ws.theme;
        let bg = self.led_color_to_gpui(theme.ui.dialog_bg);
        let fg = self.led_color_to_gpui(theme.editor.foreground);
        let muted = with_alpha(fg, 0.42);
        let border = with_alpha(self.led_color_to_gpui(theme.editor.line_number), 0.4);
        let hover_bg = with_alpha(self.led_color_to_gpui(theme.editor.cursor), 0.18);

        let menu_w = px(220.0);
        let vp = window.viewport_size();
        let left = click_pos.x.min((vp.width - menu_w - px(8.0)).max(px(4.0)));
        let top = (click_pos.y + px(4.0)).min((vp.height - px(240.0)).max(px(4.0)));

        let pin_label = if is_pinned {
            self.i18n.get("menu.tabs.unpin").to_string()
        } else {
            self.i18n.get("menu.tabs.pin").to_string()
        };
        let close_label = self.i18n.get("menu.tabs.close").to_string();
        let close_others_label = self.i18n.get("menu.tabs.close_others").to_string();
        let close_right_label = self.i18n.get("menu.tabs.close_right").to_string();
        let move_new_win_label = self.i18n.get("menu.tabs.move_to_new_window").to_string();
        let copy_path_label = self.i18n.get("menu.tabs.copy_path").to_string();
        #[cfg(target_os = "macos")]
        let reveal_label = self.i18n.get("menu.tabs.reveal_in_finder").to_string();
        #[cfg(target_os = "windows")]
        let reveal_label = self.i18n.get("menu.tabs.reveal_in_explorer").to_string();
        #[cfg(all(unix, not(target_os = "macos")))]
        let reveal_label = self.i18n.get("menu.tabs.reveal_in_file_manager").to_string();

        let menu_row = |label: String, enabled: bool| {
            div()
                .w_full()
                .px_3()
                .py_1()
                .rounded_sm()
                .text_size(px(12.0))
                .text_color(if enabled { fg } else { muted })
                .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover_bg)))
                .child(label)
        };

        Some(
            div()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.tab_context_menu = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.tab_context_menu = None;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .left(left)
                        .top(top)
                        .w(menu_w)
                        .py_1()
                        .px_1()
                        .rounded_md()
                        .bg(bg)
                        .border_1()
                        .border_color(border)
                        .shadow_lg()
                        .font_family(ui_font_family())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(menu_row(pin_label, true).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.tab_context_menu = None;
                                this.workspace.update(cx, |w, cx| {
                                    w.toggle_pin_tab(tab_index);
                                    cx.notify();
                                });
                                this.update_native_menus(cx);
                            }),
                        ))
                        .child(div().h(px(1.0)).my_1().mx_2().bg(border))
                        .child(menu_row(close_label, !is_pinned).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if is_pinned {
                                    return;
                                }
                                this.tab_context_menu = None;
                                let is_modified = this
                                    .workspace
                                    .read(cx)
                                    .editors
                                    .get(tab_index)
                                    .map(|e| e.is_modified())
                                    .unwrap_or(false);
                                if is_modified {
                                    this.workspace.update(cx, |w, cx| {
                                        w.active_editor_index = tab_index;
                                        cx.notify();
                                    });
                                    let filename = this
                                        .workspace
                                        .read(cx)
                                        .editors
                                        .get(tab_index)
                                        .and_then(|e| e.path.as_ref())
                                        .map(|p| p.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| this.i18n.get("status.no_name").to_string());
                                    this.show_dialog(
                                        DialogType::UnsavedChanges {
                                            filename,
                                            intent: UnsavedChangesIntent::CloseTab,
                                        },
                                        None,
                                        cx,
                                    );
                                } else {
                                    this.workspace.update(cx, |w, cx| {
                                        w.close_editor(tab_index);
                                        cx.notify();
                                    });
                                    // Keep the window open even when closing its last tab.
                                    this.update_native_menus(cx);
                                }
                            }),
                        ))
                        .child(menu_row(close_others_label, can_close_others).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if !can_close_others {
                                    return;
                                }
                                this.tab_context_menu = None;
                                this.handle_close_other_tabs(tab_index, cx);
                            }),
                        ))
                        .child(menu_row(close_right_label, can_close_right).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if !can_close_right {
                                    return;
                                }
                                this.tab_context_menu = None;
                                this.handle_close_tabs_to_right(tab_index, cx);
                            }),
                        ))
                        .child(div().h(px(1.0)).my_1().mx_2().bg(border))
                        .child(menu_row(move_new_win_label, can_move_new_win).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if !can_move_new_win {
                                    return;
                                }
                                this.tab_context_menu = None;
                                this.handle_move_tab_to_new_window(tab_index, None, cx);
                            }),
                        ))
                        .child(div().h(px(1.0)).my_1().mx_2().bg(border))
                        .child(menu_row(copy_path_label, has_path).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if !has_path {
                                    return;
                                }
                                this.tab_context_menu = None;
                                this.handle_copy_tab_path(tab_index, cx);
                                cx.notify();
                            }),
                        ))
                        .child(menu_row(reveal_label, has_path).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if !has_path {
                                    return;
                                }
                                this.tab_context_menu = None;
                                this.handle_reveal_tab_in_file_manager(tab_index, cx);
                                cx.notify();
                            }),
                        )),
                ),
        )
    }

    fn render_tab_list_dropdown(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let anchor_x = self.tab_list_dropdown?;
        let ws = self.workspace.read(cx);
        let active_idx = ws.active_editor_index;
        let labels = Workspace::compute_tab_display_labels(&ws.editors);
        let theme = &ws.theme;
        let bg = self.led_color_to_gpui(theme.ui.dialog_bg);
        let fg = self.led_color_to_gpui(theme.editor.foreground);
        let muted = with_alpha(fg, 0.55);
        let accent = self.led_color_to_gpui(theme.editor.cursor);
        let border = with_alpha(self.led_color_to_gpui(theme.editor.line_number), 0.4);
        let hover_bg = with_alpha(accent, 0.16);
        let active_bg = with_alpha(accent, 0.22);

        let drop_w = px(280.0);
        let vp = window.viewport_size();
        let left = (anchor_x - drop_w + px(36.0))
            .max(px(8.0))
            .min((vp.width - drop_w - px(8.0)).max(px(8.0)));
        #[cfg(target_os = "macos")]
        let top = px(38.0);
        #[cfg(not(target_os = "macos"))]
        let top = px(66.0);

        let header = format!(
            "{} ({})",
            self.i18n.get("menu.tabs.all_tabs"),
            ws.editors.len()
        );

        let items: Vec<_> = ws
            .editors
            .iter()
            .enumerate()
            .map(|(idx, ed)| {
                let is_active = idx == active_idx;
                let is_modified = ed.is_modified();
                let is_pinned = ed.pinned;
                let lbl = &labels[idx];
                let name = lbl.name.clone();
                let disambig = lbl.disambiguator.clone();
                div()
                    .w_full()
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .cursor_pointer()
                    .bg(if is_active { active_bg } else { rgba(0x00000000) })
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.tab_list_dropdown = None;
                            this.workspace.update(cx, |w, cx| {
                                w.active_editor_index = idx;
                                cx.notify();
                            });
                            this.update_native_menus(cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .overflow_hidden()
                            .children(if is_pinned {
                                Some(div().text_size(px(10.0)).text_color(accent).child("📌"))
                            } else {
                                None
                            })
                            .child(div().text_size(px(12.0)).text_color(fg).child(name))
                            .children(disambig.map(|d| {
                                div().text_size(px(10.5)).text_color(muted).child(d)
                            })),
                    )
                    .children(if is_modified {
                        Some(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(accent))
                    } else {
                        None
                    })
            })
            .collect();

        Some(
            div()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.tab_list_dropdown = None;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .left(left)
                        .top(top)
                        .w(drop_w)
                        .max_h(px(360.0))
                        .overflow_hidden()
                        .py_1()
                        .px_1()
                        .rounded_md()
                        .bg(bg)
                        .border_1()
                        .border_color(border)
                        .shadow_lg()
                        .font_family(ui_font_family())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .px_2p5()
                                .py_1()
                                .text_size(px(11.0))
                                .text_color(muted)
                                .border_b_1()
                                .border_color(border)
                                .mb_1()
                                .child(header),
                        )
                        .children(items),
                ),
        )
    }
}

#[cfg(not(target_os = "macos"))]
impl WindowView {
    fn render_menu_dropdown(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let menu_bar = self.menu_bar.read(cx);
        let open_menu = menu_bar.open_menu;
        let open_submenu = menu_bar.open_submenu;

        if let Some(idx) = open_menu {
            let colors = crate::widgets::menu_bar::get_os_menu_colors(window);
            let bg = colors.dropdown_bg;
            let fg = colors.dropdown_fg;
            let border = colors.dropdown_border;
            let hover_bg = colors.hover_bg;
            let muted_fg = colors.muted_fg;

            let left_pos = match idx {
                0 => px(8.0),
                1 => px(48.0),
                2 => px(90.0),
                3 => px(136.0), // Plugins
                _ => px(196.0), // Help
            };

            let menu_content = match idx {
                0 => self.render_file_menu(fg, hover_bg, muted_fg, border, cx).into_any_element(),
                1 => self.render_edit_menu(fg, hover_bg, muted_fg, border, cx).into_any_element(),
                2 => self.render_view_menu(fg, hover_bg, muted_fg, border, cx).into_any_element(),
                3 => self.render_plugins_menu(fg, hover_bg, muted_fg, border, cx).into_any_element(),
                _ => self.render_help_menu(fg, hover_bg, muted_fg, cx).into_any_element(),
            };

            let mut container = div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h_full()
                .child(
                    div()
                        .absolute()
                        .top(px(28.0))
                        .left_0()
                        .w_full()
                        .h_full()
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                            this.menu_bar.update(cx, |m, cx| m.close_menu(cx));
                        }))
                )
                .child(
                    div()
                        .occlude()
                        .absolute()
                        .top(px(28.0))
                        .left(left_pos)
                        .w(px(230.0))
                        .bg(bg)
                        .text_color(fg)
                        .font_family(ui_font_family())
                        .text_size(px(12.5))
                        .border_1()
                        .border_color(border)
                        .rounded_sm()
                        .shadow_lg()
                        .py_1()
                        .child(menu_content)
                );

            if let Some((sub_id, y_offset)) = open_submenu {
                let sub_left = left_pos + px(228.0);
                // Shift long scrollable submenus (e.g. 33+ Syntax definitions) upward so the
                // list remains visible within standard window heights on Windows and Linux.
                let sub_top = match sub_id {
                    SubmenuId::Syntax => px(28.0 + (y_offset - 220.0).max(0.0)),
                    SubmenuId::Theme
                    | SubmenuId::ReopenWithEncoding
                    | SubmenuId::ConvertToEncoding
                    | SubmenuId::Language => px(28.0 + (y_offset - 120.0).max(0.0)),
                    _ => px(28.0 + (y_offset - 4.0).max(0.0)),
                };
                let sub_content = match sub_id {
                    SubmenuId::NewFromTemplate => self.render_templates_submenu(fg, hover_bg, muted_fg, border, cx).into_any_element(),
                    SubmenuId::OpenRecent => self.render_recent_submenu(fg, hover_bg, muted_fg, border, cx).into_any_element(),
                    SubmenuId::ReopenWithEncoding => self.render_encoding_submenu(false, fg, hover_bg, muted_fg, cx).into_any_element(),
                    SubmenuId::ConvertToEncoding => self.render_encoding_submenu(true, fg, hover_bg, muted_fg, cx).into_any_element(),
                    SubmenuId::LineEnding => self.render_line_ending_submenu(fg, hover_bg, muted_fg, cx).into_any_element(),
                    SubmenuId::Theme => self.render_theme_submenu(fg, hover_bg, muted_fg, cx).into_any_element(),
                    SubmenuId::Syntax => self.render_syntax_submenu(fg, hover_bg, muted_fg, border, cx).into_any_element(),
                    SubmenuId::Language => self.render_language_submenu(fg, hover_bg, muted_fg, border, cx).into_any_element(),
                    SubmenuId::Plugin(plugin_idx) => self.render_plugin_commands_submenu(plugin_idx, fg, hover_bg, muted_fg, cx).into_any_element(),
                };

                container = container.child(
                    div()
                        .occlude()
                        .absolute()
                        .top(sub_top)
                        .left(sub_left)
                        .w(px(220.0))
                        .bg(bg)
                        .text_color(fg)
                        .font_family(ui_font_family())
                        .text_size(px(12.5))
                        .border_1()
                        .border_color(border)
                        .rounded_sm()
                        .shadow_lg()
                        .py_1()
                        .child(sub_content)
                );
            }

            container
        } else {
            div()
        }
    }

    fn render_menu_item<A: Action + Clone + 'static>(
        &self,
        label: String,
        shortcut: Option<&'static str>,
        checked: bool,
        disabled: bool,
        action: A,
        fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let action = action.clone();
        let item_fg = if disabled {
            crate::widgets::with_alpha(muted_fg, 0.45)
        } else {
            fg
        };
        div()
            .h(px(26.0))
            .px_2()
            .mx_1()
            .flex()
            .items_center()
            .justify_between()
            .rounded_sm()
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                        this.menu_bar.update(cx, |m, cx| m.close_menu(cx));
                        window.dispatch_action(Box::new(action.clone()), cx);
                    }))
            })
            .when(disabled, |d| {
                d.cursor_default()
            })
            .on_mouse_move(cx.listener(|this, _, _, cx| {
                this.menu_bar.update(cx, |m, cx| m.close_submenu(cx));
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .w(px(14.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .text_color(item_fg)
                            .child(if checked { "✓" } else { "" })
                    )
                    .child(
                        div()
                            .text_color(item_fg)
                            .child(label)
                    )
            )
            .child(if let Some(sc) = shortcut {
                div().text_size(px(11.0)).text_color(if disabled { crate::widgets::with_alpha(muted_fg, 0.35) } else { muted_fg }).child(sc)
            } else {
                div()
            })
    }

    fn render_submenu_trigger(
        &self,
        id: SubmenuId,
        y_offset: f32,
        label: String,
        _fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .h(px(26.0))
            .px_2()
            .mx_1()
            .flex()
            .items_center()
            .justify_between()
            .rounded_sm()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                this.menu_bar.update(cx, |m, cx| m.open_submenu(id, y_offset, cx));
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.menu_bar.update(cx, |m, cx| m.open_submenu(id, y_offset, cx));
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(div().w(px(14.0)))
                    .child(label)
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(muted_fg)
                    .child("›")
            )
    }

    fn render_submenu_item<A: Action + Clone + 'static>(
        &self,
        label: String,
        shortcut: Option<&'static str>,
        checked: bool,
        action: A,
        _fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let action = action.clone();
        div()
            .h(px(26.0))
            .px_2()
            .mx_1()
            .flex()
            .items_center()
            .justify_between()
            .rounded_sm()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                this.menu_bar.update(cx, |m, cx| m.close_menu(cx));
                window.dispatch_action(Box::new(action.clone()), cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .w(px(14.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .child(if checked { "✓" } else { "" })
                    )
                    .child(div().overflow_hidden().whitespace_nowrap().child(label))
            )
            .child(if let Some(sc) = shortcut {
                div().text_size(px(11.0)).text_color(muted_fg).child(sc)
            } else {
                div()
            })
    }

    /// Renders a disabled row inside a nested submenu.
    ///
    /// Unlike `render_menu_item`, this intentionally does NOT register an `on_mouse_move`
    /// `close_submenu` listener so hovering over a disabled placeholder (such as "No Recent Files")
    /// does not dismiss the submenu itself.
    fn render_disabled_submenu_item(&self, label: String, muted_fg: Rgba) -> impl IntoElement {
        let item_fg = crate::widgets::with_alpha(muted_fg, 0.45);
        div()
            .h(px(26.0))
            .px_2()
            .mx_1()
            .flex()
            .items_center()
            .rounded_sm()
            .cursor_default()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(div().w(px(14.0)).flex_shrink_0())
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(item_fg)
                            .child(label),
                    ),
            )
    }

    fn render_menu_sep(&self, border: Rgba) -> impl IntoElement {
        div().h(px(1.0)).bg(border).my_1().mx_2()
    }

    fn render_templates_submenu(
        &self,
        fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        border: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let templates = zee_core::template::Template::load_all();
        let mut menu = div().flex().flex_col();

        if templates.is_empty() {
            menu = menu.child(self.render_submenu_item(
                self.i18n.get("status.no_name").to_string(),
                None,
                false,
                NoOp {},
                fg,
                hover_bg,
                muted_fg,
                cx,
            ));
        } else {
            for tpl in templates {
                menu = menu.child(self.render_submenu_item(
                    tpl.name.clone(),
                    None,
                    false,
                    ApplyTemplate { id: tpl.id.clone() },
                    fg,
                    hover_bg,
                    muted_fg,
                    cx,
                ));
            }
        }

        menu
            .child(self.render_menu_sep(border))
            .child(self.render_submenu_item(
                self.i18n.get("menu.file.open_templates_folder").to_string(),
                None,
                false,
                OpenTemplatesFolder {},
                fg,
                hover_bg,
                muted_fg,
                cx,
            ))
    }

    fn render_syntax_submenu(
        &self,
        fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        border: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let ws = self.workspace.read(cx);
        let has_editor = ws.active_editor().is_some();
        let current_syntax = ws
            .active_editor()
            .and_then(|e| e.syntax_highlighter.as_ref().map(|h| h.def.meta.name.clone()))
            .unwrap_or_else(|| "Plain Text".to_string());

        // Scrollable container so 33+ built-in and custom syntax entries remain reachable on
        // Windows/Linux in-window menus regardless of viewport height.
        let mut menu = div()
            .id("syntax-submenu-scroll")
            .flex()
            .flex_col()
            .max_h(px(420.0))
            .overflow_y_scroll();

        for (idx, syntax) in zee_core::syntax::SyntaxDefinition::menu_names().into_iter().enumerate() {
            let is_plain_text = idx == 0 && syntax.eq_ignore_ascii_case("Plain Text");
            let is_current = has_editor && syntax.eq_ignore_ascii_case(&current_syntax);
            menu = menu.child(self.render_submenu_item(
                syntax.clone(),
                None,
                is_current,
                SetSyntax { name: syntax },
                fg,
                hover_bg,
                muted_fg,
                cx,
            ));
            if is_plain_text {
                menu = menu.child(self.render_menu_sep(border));
            }
        }
        menu
    }

    fn render_language_submenu(
        &self,
        fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        _border: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut menu = div().flex().flex_col();
        for lang in zee_core::i18n::I18n::all_available_languages() {
            let is_current = if lang.id == "auto" {
                self.config.language == "auto" || self.config.language.is_empty()
            } else {
                self.config.language == lang.id
            };
            let label = if lang.id == "auto" {
                self.i18n.get("dialog.settings.language_auto").to_string()
            } else {
                lang.name
            };
            menu = menu.child(self.render_submenu_item(
                label,
                None,
                is_current,
                crate::app::SetLanguage { id: lang.id },
                fg,
                hover_bg,
                muted_fg,
                cx,
            ));
        }
        menu
    }

    fn render_recent_submenu(
        &self,
        fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        border: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let recent = zee_core::recent::RecentFiles::load();
        let mut menu = div()
            .id("recent-submenu-scroll")
            .flex()
            .flex_col()
            .max_h(px(360.0))
            .overflow_y_scroll();

        if recent.files.is_empty() {
            menu = menu.child(self.render_disabled_submenu_item(
                self.i18n.get("menu.file.no_recent").to_string(),
                muted_fg,
            ));
        } else {
            for p in &recent.files {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.to_string_lossy().into_owned());
                menu = menu.child(self.render_submenu_item(
                    name,
                    None,
                    false,
                    OpenRecent { path: p.to_string_lossy().into_owned() },
                    fg,
                    hover_bg,
                    muted_fg,
                    cx,
                ));
            }
            menu = menu
                .child(self.render_menu_sep(border))
                .child(self.render_submenu_item(
                    self.i18n.get("menu.file.clear_recent").to_string(),
                    None,
                    false,
                    ClearRecent {},
                    fg,
                    hover_bg,
                    muted_fg,
                    cx,
                ));
        }

        menu
    }

    fn render_file_menu(&self, fg: Rgba, hover_bg: Rgba, muted_fg: Rgba, border: Rgba, cx: &mut Context<Self>) -> impl IntoElement {
        let ws = self.workspace.read(cx);
        let has_editor = ws.active_editor().is_some();
        let has_file = ws.active_editor().and_then(|e| e.path.as_ref()).is_some();

        div()
            .flex()
            .flex_col()
            .child(self.render_menu_item(self.i18n.get("menu.file.new_tab").to_string(), Some("Ctrl+T"), false, false, NewTab {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_submenu_trigger(SubmenuId::NewFromTemplate, 30.0, self.i18n.get("menu.file.new_from_template").to_string(), fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.file.new_window").to_string(), Some("Ctrl+N"), false, false, NewWindow {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.file.open").to_string(), Some("Ctrl+O"), false, false, Open {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.file.open_folder").to_string(), Some("Ctrl+Shift+O"), false, false, OpenFolder {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.file.fuzzy_finder").to_string(), Some("Ctrl+P"), false, false, FuzzyFinder {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.file.open_gdrive").to_string(), None, false, false, OpenGoogleDrive {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_submenu_trigger(SubmenuId::OpenRecent, 186.0, self.i18n.get("menu.file.open_recent").to_string(), fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.file.reload").to_string(), Some("Ctrl+Shift+R"), false, !has_file, ReloadFile {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.file.save").to_string(), Some("Ctrl+S"), false, !has_editor, Save {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.file.save_as").to_string(), Some("Ctrl+Shift+S"), false, !has_editor, SaveAs {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.file.close").to_string(), Some("Ctrl+W"), false, !has_editor, CloseTab {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.file.exit").to_string(), Some("Ctrl+Q"), false, false, Exit {}, fg, hover_bg, muted_fg, cx))
    }

    fn render_edit_menu(&self, fg: Rgba, hover_bg: Rgba, muted_fg: Rgba, border: Rgba, cx: &mut Context<Self>) -> impl IntoElement {
        let ws = self.workspace.read(cx);
        let active_editor = ws.active_editor();
        let has_editor = active_editor.is_some();
        let can_undo = active_editor.map(|e| !e.undo_stack.is_empty()).unwrap_or(false);
        let can_redo = active_editor.map(|e| !e.redo_stack.is_empty()).unwrap_or(false);
        let has_selection = active_editor.map(|e| e.selection.is_some()).unwrap_or(false);

        div()
            .flex()
            .flex_col()
            .child(self.render_menu_item(self.i18n.get("menu.edit.undo").to_string(), Some("Ctrl+Z"), false, !can_undo, Undo {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.edit.redo").to_string(), Some("Ctrl+Y"), false, !can_redo, Redo {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.edit.cut").to_string(), Some("Ctrl+X"), false, !has_selection, Cut {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.edit.copy").to_string(), Some("Ctrl+C"), false, !has_selection, Copy {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.edit.paste").to_string(), Some("Ctrl+V"), false, !has_editor, Paste {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.edit.find").to_string(), Some("Ctrl+F"), false, false, Find {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.edit.replace").to_string(), Some("Ctrl+R"), false, false, Replace {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.edit.project_search").to_string(), Some("Ctrl+Shift+F"), false, false, ProjectSearch {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.edit.select_all").to_string(), Some("Ctrl+A"), false, !has_editor, SelectAll {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.edit.toggle_comment").to_string(), Some("Ctrl+/"), false, !has_editor, crate::app::ToggleComment {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.edit.format_document").to_string(), None, false, !has_editor, crate::app::FormatDocument {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.edit.sort_lines").to_string(), None, false, !has_editor, crate::app::SortLines {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.edit.convert_tabs_to_spaces").to_string(), None, false, !has_editor, crate::app::ConvertTabsToSpaces {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.edit.convert_spaces_to_tabs").to_string(), None, false, !has_editor, crate::app::ConvertSpacesToTabs {}, fg, hover_bg, muted_fg, cx))
    }

    fn render_encoding_submenu(
        &self,
        convert: bool,
        fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current_encoding = self.workspace.read(cx).active_editor().map(|e| e.encoding);
        let encodings = [
            "UTF-8",
            "UTF-8 with BOM",
            "UTF-16 LE",
            "UTF-16 BE",
            "Shift-JIS",
            "EUC-JP",
            "ISO-2022-JP",
            "Latin-1",
        ];
        let mut menu = div().flex().flex_col();
        for enc_label in encodings {
            let is_current = current_encoding == Some(self.parse_encoding(enc_label));
            if convert {
                menu = menu.child(self.render_submenu_item(
                    enc_label.to_string(),
                    None,
                    is_current,
                    ConvertToEncoding { encoding: enc_label.to_string() },
                    fg,
                    hover_bg,
                    muted_fg,
                    cx,
                ));
            } else {
                menu = menu.child(self.render_submenu_item(
                    enc_label.to_string(),
                    None,
                    is_current,
                    ReopenWithEncoding { encoding: enc_label.to_string() },
                    fg,
                    hover_bg,
                    muted_fg,
                    cx,
                ));
            }
        }
        menu
    }

    fn render_line_ending_submenu(
        &self,
        fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current_le = self.workspace.read(cx).active_editor().map(|e| e.line_ending);
        div()
            .flex()
            .flex_col()
            .child(self.render_submenu_item(
                zee_core::LineEnding::Lf.menu_label().to_string(),
                None,
                current_le == Some(zee_core::LineEnding::Lf),
                SetLineEndingLf {},
                fg,
                hover_bg,
                muted_fg,
                cx,
            ))
            .child(self.render_submenu_item(
                zee_core::LineEnding::Crlf.menu_label().to_string(),
                None,
                current_le == Some(zee_core::LineEnding::Crlf),
                SetLineEndingCrlf {},
                fg,
                hover_bg,
                muted_fg,
                cx,
            ))
            .child(self.render_submenu_item(
                zee_core::LineEnding::Cr.menu_label().to_string(),
                None,
                current_le == Some(zee_core::LineEnding::Cr),
                SetLineEndingCr {},
                fg,
                hover_bg,
                muted_fg,
                cx,
            ))
    }

    fn render_theme_submenu(
        &self,
        fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut menu = div()
            .id("theme-submenu-scroll")
            .flex()
            .flex_col()
            .max_h(px(360.0))
            .overflow_y_scroll();

        for theme in zee_core::theme::Theme::load_all() {
            let display_label = if zee_core::theme::is_default_theme(&theme.meta.name) {
                "OS Default"
            } else {
                &theme.meta.name
            };
            let is_current = zee_core::theme::is_same_theme(display_label, &self.config.theme);
            menu = menu.child(self.render_submenu_item(
                display_label.to_string(),
                None,
                is_current,
                SetTheme { name: display_label.to_string() },
                fg,
                hover_bg,
                muted_fg,
                cx,
            ));
        }
        menu
    }

    fn render_view_menu(&self, fg: Rgba, hover_bg: Rgba, muted_fg: Rgba, border: Rgba, cx: &mut Context<Self>) -> impl IntoElement {
        let ws = self.workspace.read(cx);
        let has_editor = ws.active_editor().is_some();
        let line_numbers_checked = self.config.line_numbers;
        let word_wrap_checked = self.config.word_wrap;
        let show_whitespace_checked = self.config.show_whitespace;
        let auto_close_checked = self.config.auto_close_brackets;
        let vi_mode_checked = self.config.vi_mode;

        div()
            .flex()
            .flex_col()
            .child(self.render_menu_item(self.i18n.get("menu.view.sidebar").to_string(), Some("Ctrl+B"), false, false, ToggleSidebar {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.view.refresh_files").to_string(), None, false, false, RefreshFileTree {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.view.go_to_line").to_string(), None, false, !has_editor, GoToLine {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.view.zoom_in").to_string(), Some("Ctrl+="), false, false, ZoomIn {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.view.zoom_out").to_string(), Some("Ctrl+-"), false, false, ZoomOut {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.view.reset_zoom").to_string(), Some("Ctrl+0"), false, false, ResetZoom {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.view.line_numbers").to_string(), None, line_numbers_checked, false, ToggleLineNumbers {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.view.word_wrap").to_string(), None, word_wrap_checked, false, ToggleWordWrap {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.view.show_whitespace").to_string(), None, show_whitespace_checked, false, ToggleShowWhitespace {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.view.auto_close_brackets").to_string(), None, auto_close_checked, false, ToggleAutoCloseBrackets {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.view.vi_mode").to_string(), None, vi_mode_checked, false, ToggleViMode {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_submenu_trigger(SubmenuId::ReopenWithEncoding, 326.0, self.i18n.get("menu.view.reopen_with_encoding").to_string(), fg, hover_bg, muted_fg, cx))
            .child(self.render_submenu_trigger(SubmenuId::ConvertToEncoding, 352.0, self.i18n.get("menu.view.convert_to_encoding").to_string(), fg, hover_bg, muted_fg, cx))
            .child(self.render_submenu_trigger(SubmenuId::LineEnding, 378.0, self.i18n.get("menu.view.line_ending").to_string(), fg, hover_bg, muted_fg, cx))
            .child(self.render_submenu_trigger(SubmenuId::Theme, 404.0, self.i18n.get("menu.view.theme").to_string(), fg, hover_bg, muted_fg, cx))
            .child(self.render_submenu_trigger(SubmenuId::Syntax, 430.0, self.i18n.get("menu.view.syntax").to_string(), fg, hover_bg, muted_fg, cx))
            .child(self.render_submenu_trigger(SubmenuId::Language, 456.0, self.i18n.get("menu.view.language").to_string(), fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.app.preferences").to_string(), Some("Ctrl+,"), false, false, OpenSettings {}, fg, hover_bg, muted_fg, cx))
    }

    fn render_plugin_commands_submenu(
        &self,
        plugin_idx: usize,
        fg: Rgba,
        hover_bg: Rgba,
        muted_fg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let plugins = self.workspace.read(cx).plugin_manager.all_manifests();
        let mut menu = div()
            .id("plugin-submenu-scroll")
            .flex()
            .flex_col()
            .max_h(px(360.0))
            .overflow_y_scroll();

        if let Some(manifest) = plugins.get(plugin_idx) {
            for cmd in manifest.gui_plugins_menu_commands() {
                menu = menu.child(self.render_submenu_item(
                    cmd.clone(),
                    None,
                    false,
                    ExecutePluginCommand { command: cmd.clone() },
                    fg,
                    hover_bg,
                    muted_fg,
                    cx,
                ));
            }
        }

        menu
    }

    fn render_plugins_menu(&self, fg: Rgba, hover_bg: Rgba, muted_fg: Rgba, border: Rgba, cx: &mut Context<Self>) -> impl IntoElement {
        let plugins = self.workspace.read(cx).plugin_manager.all_manifests();
        let mut menu = div()
            .flex()
            .flex_col();

        if plugins.is_empty() {
            menu = menu.child(self.render_menu_item(self.i18n.get("menu.plugins.no_plugins").to_string(), None, false, true, NoOp {}, fg, hover_bg, muted_fg, cx));
        } else {
            // Group each plugin's commands under a nested submenu matching macOS native menus;
            // clicking a VCS provider plugin opens the sidebar History tab directly.
            for (idx, manifest) in plugins.into_iter().enumerate() {
                if manifest.is_vcs_provider() {
                    menu = menu.child(self.render_menu_item(
                        format!("✓ {}", manifest.name),
                        None,
                        false,
                        false,
                        OpenVcsHistory {},
                        fg,
                        hover_bg,
                        muted_fg,
                        cx,
                    ));
                } else if manifest.gui_plugins_menu_commands().is_empty() {
                    menu = menu.child(self.render_menu_item(format!("✓ {}", manifest.name), None, false, false, NoOp {}, fg, hover_bg, muted_fg, cx));
                } else {
                    let y_offset = 4.0 + (idx as f32) * 26.0;
                    menu = menu.child(self.render_submenu_trigger(
                        SubmenuId::Plugin(idx),
                        y_offset,
                        manifest.name.clone(),
                        fg,
                        hover_bg,
                        muted_fg,
                        cx,
                    ));
                }
            }
        }

        menu
            .child(self.render_menu_sep(border))
            .child(self.render_menu_item(self.i18n.get("menu.plugins.manage").to_string(), None, false, false, ManagePlugins {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.plugins.open_folder").to_string(), None, false, false, OpenPluginsFolder {}, fg, hover_bg, muted_fg, cx))
    }

    fn render_help_menu(&self, fg: Rgba, hover_bg: Rgba, muted_fg: Rgba, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .child(self.render_menu_item(self.i18n.get("menu.help.about").to_string(), None, false, false, About {}, fg, hover_bg, muted_fg, cx))
            .child(self.render_menu_item(self.i18n.get("menu.help.check_for_updates").to_string(), None, false, false, CheckForUpdates {}, fg, hover_bg, muted_fg, cx))
    }
}
