use gpui::*;
use crate::workspace::Workspace;
use crate::app::Quit;
use zee_core::i18n::I18n;
use crate::widgets::{led_color_to_gpui, ui_font_family, with_alpha};
use crate::widgets::text_input::SingleLineInput;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsavedChangesIntent {
    Quit,
    CloseTab,
    CloseWindow,
    Reload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalChangeIntent {
    /// Detected on window focus regain / tab switch while the buffer has unsaved edits.
    FocusDetected,
    /// Detected right before saving (`Cmd/Ctrl+S`) so the user can choose Overwrite, Reload, or Cancel.
    SaveConflict,
}

#[derive(Debug, Clone)]
pub enum UpdateStatus {
    Checking,
    UpToDate { version: String },
    Available { latest_version: String, asset_url: Option<String>, html_url: String },
    Downloading,
    Success,
    Failed { error: String, html_url: Option<String> },
}

pub enum DialogType {
    About,
    Update,
    GoToLine,
    FuzzyFinder,
    ProjectSearch,
    #[allow(dead_code)]
    OpenFile,
    #[allow(dead_code)]
    SaveAs,
    UnsavedChanges { filename: String, intent: UnsavedChangesIntent },
    ExternalChange {
        editor_id: u64,
        filename: String,
        intent: ExternalChangeIntent,
        disk_snapshot: zee_core::buffer::DiskMetadataSnapshot,
    },
    #[allow(dead_code)]
    Message { title: String, message: String },
    Settings,
    PluginManager,
    NewFile { parent_dir: std::path::PathBuf },
    NewFolder { parent_dir: std::path::PathBuf },
    Rename { target_path: std::path::PathBuf },
    ConfirmDelete { target_path: std::path::PathBuf },
    GoogleDrive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsDropdown {
    Theme,
    Font,
    Language,
    StartupWindow,
    StartupFolder,
}

pub struct Dialog {
    workspace: Entity<Workspace>,
    i18n: I18n,
    dialog_type: DialogType,
    input: SingleLineInput,
    focus_handle: FocusHandle,
    last_dialog_bounds: Option<Bounds<Pixels>>,
    // File browser state
    current_dir: std::path::PathBuf,
    files: Vec<FileEntry>,
    selected_idx: usize,
    show_hidden: bool,
    // Button focus state for UnsavedChanges
    button_idx: usize,
    // Update dialog state
    update_status: Option<UpdateStatus>,
    // Settings dropdown state
    settings_dropdown: Option<SettingsDropdown>,
    // Plugin Manager state
    plugin_tab: usize,
    plugin_search_query: SingleLineInput,
    plugin_installed_scroll_handle: ScrollHandle,
    plugin_registry_scroll_handle: ScrollHandle,
    registry_plugins: Option<Vec<zee_core::plugin::RegistryPlugin>>,
    registry_loading: bool,
    registry_pending_refresh: bool,
    registry_error: Option<String>,
    plugin_action_error: Option<String>,
    plugin_show_add_repo: bool,
    plugin_new_repo_url: SingleLineInput,
    plugin_installing_id: Option<String>,
    plugin_installing_name: Option<String>,
    plugin_install_anim_tick: usize,
    // Google Drive state
    gdrive_items: Vec<zee_core::gdrive::GDriveItem>,
    gdrive_selected_idx: usize,
    gdrive_loading: bool,
    gdrive_error: Option<String>,
    gdrive_current_folder_id: Option<String>,
    gdrive_folder_stack: Vec<(Option<String>, String)>, // (id, display_name)
    gdrive_search_query: SingleLineInput,
    gdrive_show_setup: bool,
    gdrive_client_id_input: SingleLineInput,
    gdrive_client_secret_input: SingleLineInput,
    gdrive_setup_active_input: usize, // 0 for client_id, 1 for client_secret
    gdrive_info_message: Option<String>,
    gdrive_pending_reload: bool,
    gdrive_generation: u64,
    // FuzzyFinder state
    fuzzy_workspace_files: Vec<std::path::PathBuf>,
    fuzzy_filtered_files: Vec<std::path::PathBuf>,
    fuzzy_selected_idx: usize,
    fuzzy_scroll_handle: ScrollHandle,
    // ProjectSearch state
    project_search_matches: Vec<zee_core::search::ProjectSearchMatch>,
    project_search_selected_idx: usize,
    project_search_scroll_handle: ScrollHandle,
    cursor_blink_visible: bool,
    plugin_status_notice: Option<String>,
}

#[derive(Clone)]
struct FileEntry {
    name: String,
    is_dir: bool,
    size: u64,
    #[allow(dead_code)]
    modified: std::time::SystemTime,
}

impl Dialog {
    pub fn new(workspace: Entity<Workspace>, i18n: I18n, dialog_type: DialogType, cx: &mut Context<Self>) -> Self {
        let current_dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/"));
        let mut input_text = String::new();
        if matches!(dialog_type, DialogType::SaveAs) {
            let ws = workspace.read(cx);
            if let Some(editor) = ws.active_editor() {
                if let Some(path) = &editor.path {
                    if let Some(name) = path.file_name() {
                        input_text = name.to_string_lossy().to_string();
                    }
                } else {
                    let ext = if editor.syntax_highlighter.as_ref().map(|h| h.def.meta.name.to_lowercase()).as_deref() == Some("markdown") {
                        ".md"
                    } else {
                        ".txt"
                    };
                    input_text = format!("untitled{}", ext);
                }
            }
        } else if let DialogType::Rename { target_path } = &dialog_type {
            if let Some(name) = target_path.file_name() {
                input_text = name.to_string_lossy().to_string();
            }
        }

        let is_update = matches!(dialog_type, DialogType::Update);

        let mut fuzzy_workspace_files = Vec::new();
        let mut fuzzy_filtered_files = Vec::new();
        if matches!(dialog_type, DialogType::FuzzyFinder) {
            let root = workspace.read(cx).file_tree.root_path.clone();
            fuzzy_workspace_files = zee_core::fuzzy::index_workspace_files(&root, 5000);
            fuzzy_filtered_files = zee_core::fuzzy::filter_and_rank_files("", &fuzzy_workspace_files)
                .into_iter()
                .take(50)
                .map(|(p, _)| p.clone())
                .collect();
        }

        let mut this = Self {
            workspace,
            i18n,
            dialog_type,
            input: SingleLineInput::from_text(input_text),
            focus_handle: cx.focus_handle(),
            last_dialog_bounds: None,
            current_dir,
            files: Vec::new(),
            selected_idx: 0,
            show_hidden: false,
            button_idx: 0,
            update_status: if is_update { Some(UpdateStatus::Checking) } else { None },
            settings_dropdown: None,
            plugin_tab: 0,
            plugin_search_query: SingleLineInput::new(),
            plugin_installed_scroll_handle: ScrollHandle::new(),
            plugin_registry_scroll_handle: ScrollHandle::new(),
            registry_plugins: None,
            registry_loading: false,
            registry_pending_refresh: false,
            registry_error: None,
            plugin_action_error: None,
            plugin_show_add_repo: false,
            plugin_new_repo_url: SingleLineInput::new(),
            plugin_installing_id: None,
            plugin_installing_name: None,
            plugin_install_anim_tick: 0,
            gdrive_items: Vec::new(),
            gdrive_selected_idx: 0,
            gdrive_loading: false,
            gdrive_error: None,
            gdrive_current_folder_id: None,
            gdrive_folder_stack: vec![(None, "My Drive".to_string())],
            gdrive_search_query: SingleLineInput::new(),
            gdrive_show_setup: false,
            gdrive_client_id_input: SingleLineInput::from_text(
                zee_core::gdrive::GDriveManager::get_client_id().unwrap_or_default(),
            ),
            gdrive_client_secret_input: SingleLineInput::from_text(
                zee_core::gdrive::GDriveManager::get_client_secret().unwrap_or_default(),
            ),
            gdrive_setup_active_input: 0,
            gdrive_info_message: None,
            gdrive_pending_reload: false,
            gdrive_generation: 0,
            fuzzy_workspace_files,
            fuzzy_filtered_files,
            fuzzy_selected_idx: 0,
            fuzzy_scroll_handle: ScrollHandle::new(),
            project_search_matches: Vec::new(),
            project_search_selected_idx: 0,
            project_search_scroll_handle: ScrollHandle::new(),
            cursor_blink_visible: true,
            plugin_status_notice: None,
        };
        this.refresh_files();
        if is_update {
            this.start_update_check(cx);
        }
        if matches!(this.dialog_type, DialogType::GoogleDrive) {
            if zee_core::gdrive::GDriveManager::is_authenticated() {
                this.load_gdrive_files(cx);
            } else if !zee_core::gdrive::GDriveManager::has_configured_credentials() {
                this.gdrive_show_setup = true;
            }
        }

        let dialog_handle = cx.entity().downgrade();
        cx.spawn(move |_, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                loop {
                    smol::Timer::after(std::time::Duration::from_millis(530)).await;
                    let Ok(cont) = dialog_handle.update(&mut cx.clone(), |this, cx| {
                        this.cursor_blink_visible = !this.cursor_blink_visible;
                        cx.notify();
                        true
                    }) else {
                        break;
                    };
                    if !cont {
                        break;
                    }
                }
            }
        }).detach();

        this
    }

    pub fn dialog_dimensions_for_type(dialog_type: &DialogType) -> (f32, f32) {
        match dialog_type {
            DialogType::PluginManager => (720.0, 680.0),
            DialogType::Settings => (620.0, 660.0),
            DialogType::GoogleDrive => (640.0, 660.0),
            DialogType::FuzzyFinder => (650.0, 480.0),
            DialogType::ProjectSearch => (720.0, 520.0),
            _ => (460.0, 580.0),
        }
    }

    pub fn dialog_dimensions(&self) -> (f32, f32) {
        Self::dialog_dimensions_for_type(&self.dialog_type)
    }

    fn start_update_check(&mut self, cx: &mut Context<Self>) {
        self.update_status = Some(UpdateStatus::Checking);
        let include_prerelease = self.workspace.read(cx).config.include_prerelease;
        let bg_executor = cx.background_executor().clone();
        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let res = bg_executor
                    .spawn(async move {
                        zee_core::selfupdate::check_latest_with_options(
                            zee_core::selfupdate::AppType::Gui,
                            include_prerelease,
                        )
                    })
                    .await;

                let _ = this.update(&mut cx.clone(), |this, cx| {
                    match res {
                        Ok(info) => {
                            if zee_core::selfupdate::is_newer(zee_core::selfupdate::CURRENT_VERSION, &info.version) {
                                this.update_status = Some(UpdateStatus::Available {
                                    latest_version: info.version,
                                    asset_url: info.asset_url,
                                    html_url: info.html_url,
                                });
                            } else {
                                this.update_status = Some(UpdateStatus::UpToDate {
                                    version: info.version,
                                });
                            }
                        }
                        Err(err) => {
                            this.update_status = Some(UpdateStatus::Failed {
                                error: err.to_string(),
                                html_url: Some(format!("https://github.com/{}/releases", zee_core::selfupdate::GITHUB_REPO)),
                            });
                        }
                    }
                    cx.notify();
                });
            }
        }).detach();
    }

    fn start_apply_update(&mut self, asset_url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.update_status = Some(UpdateStatus::Downloading);
        cx.notify();

        // Save window state and multi-window session state directly from `window` so that
        // all windows, live bounds, tabs, pinned state, cursor positions, root folder,
        // and sidebar state are preserved after relaunch without re-entering `update_window`.
        let window_state = Some(crate::app::window_bounds_to_state(window.window_bounds()));
        if let Some(ref ws_state) = window_state {
            let _ = ws_state.save();
        }

        let current_ws_ref = Some((window.window_handle(), &self.workspace, window_state));
        let session = crate::app::capture_all_windows_session(current_ws_ref, cx);
        let _ = session.save();

        let bg_executor = cx.background_executor().clone();
        cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let url = asset_url.clone();
                let res = bg_executor
                    .spawn(async move {
                        zee_core::selfupdate::apply_update(&url, zee_core::selfupdate::AppType::Gui)
                    })
                    .await;

                match res {
                    Ok(()) => {
                        // Execute app-level post-update restart side effects unconditionally
                        // even if the Update dialog was closed while downloading.
                        let _ = cx.update(|cx| {
                            crate::app::set_pending_restart(crate::app::PendingRestartKind::AfterUpdate, cx);
                        });
                        let _ = this.update(&mut cx.clone(), |this, cx| {
                            this.update_status = Some(UpdateStatus::Success);
                            cx.notify();
                        });
                        smol::Timer::after(std::time::Duration::from_millis(500)).await;
                        // Dispatch graceful Quit ONLY — never call std::process::exit(0)
                        // so Unsaved Changes / Save As dialogs can finish before exit.
                        let _ = cx.update(|cx| {
                            cx.dispatch_action(&Quit {});
                        });
                    }
                    Err(err) => {
                        // Always clear UpdateSession on failure so a stale session never hijacks next launch.
                        zee_core::session::UpdateSession::clear();
                        let err_msg = err.to_string();
                        let _ = this.update(&mut cx.clone(), |this, cx| {
                            this.update_status = Some(UpdateStatus::Failed {
                                error: err_msg,
                                html_url: Some(format!("https://github.com/{}/releases", zee_core::selfupdate::GITHUB_REPO)),
                            });
                            cx.notify();
                        });
                    }
                }
            }
        }).detach();
    }



    fn fetch_online_plugins(&mut self, cx: &mut Context<Self>) {
        if self.registry_loading {
            self.registry_pending_refresh = true;
            return;
        }
        self.registry_loading = true;
        self.registry_pending_refresh = false;
        self.registry_error = None;
        cx.notify();

        let sources = self.workspace.read(cx).config.plugin_registries.clone();
        let bg_executor = cx.background_executor().clone();
        cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let res = bg_executor
                    .spawn(async move {
                        zee_core::plugin::PluginManager::fetch_registries(&sources)
                    })
                    .await;

                let _ = this.update(&mut cx.clone(), |this, cx| {
                    this.registry_loading = false;
                    let should_refresh = this.registry_pending_refresh;
                    this.registry_pending_refresh = false;
                    match res {
                        Ok(plugins) => {
                            this.registry_plugins = Some(plugins);
                        }
                        Err(e) => {
                            this.registry_error = Some(e.to_string());
                        }
                    }
                    if should_refresh {
                        this.fetch_online_plugins(cx);
                    } else {
                        cx.notify();
                    }
                });
            }
        }).detach();
    }

    /// Computes the spinner glyph and horizontal indicator offset (in px) for the
    /// Plugin Manager's indeterminate installation progress bar.
    pub fn plugin_install_progress_frame(tick: usize) -> (&'static str, f32) {
        const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        const HALF_CYCLE: usize = 16;
        let phase = tick % (HALF_CYCLE * 2);
        let step = if phase <= HALF_CYCLE {
            phase
        } else {
            HALF_CYCLE * 2 - phase
        };
        let ratio = (step as f32) / (HALF_CYCLE as f32);
        // Track is ~650px wide and indicator bar is 140px wide -> travel range 0..=480px.
        (SPINNER[tick % SPINNER.len()], ratio * 480.0)
    }

    fn start_install_from_registry(&mut self, plugin_id: String, plugin_name: String, cx: &mut Context<Self>) {
        // Prevent duplicate concurrent installs if the user clicks again while downloading.
        if self.plugin_installing_id.is_some() {
            return;
        }
        self.plugin_action_error = None;
        self.plugin_status_notice = None;
        self.plugin_installing_id = Some(plugin_id.clone());
        self.plugin_installing_name = Some(plugin_name.clone());
        self.plugin_install_anim_tick = 0;
        cx.notify();

        // Lightweight UI animation ticker that stops automatically once installation finishes.
        cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                loop {
                    smol::Timer::after(std::time::Duration::from_millis(100)).await;
                    let Ok(keep_running) = this.update(&mut cx.clone(), |this, cx| {
                        if this.plugin_installing_id.is_some() {
                            this.plugin_install_anim_tick = this.plugin_install_anim_tick.wrapping_add(1);
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    }) else {
                        break;
                    };
                    if !keep_running {
                        break;
                    }
                }
            }
        }).detach();

        let workspace = self.workspace.clone();
        let sources = self.workspace.read(cx).config.plugin_registries.clone();
        let bg_executor = cx.background_executor().clone();
        cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let id_clone = plugin_id.clone();
                let name_clone = plugin_name.clone();
                let plugin_id_for_install = id_clone.clone();
                let res = bg_executor
                    .spawn(async move {
                        zee_core::plugin::PluginManager::install_from_registry(
                            &plugin_id_for_install,
                            None,
                            Some(&sources),
                        )
                    })
                    .await;

                // Always reload plugins across all windows on success, even if the user closed
                // the Plugin Manager dialog while the install was in flight.
                if res.is_ok() {
                    let _ = cx.update(|cx| {
                        workspace.update(cx, |w, cx| {
                            w.reload_plugins();
                            w.update_outline();
                            cx.notify();
                        });
                        crate::app::reload_plugins_all_windows(cx);
                    });
                }

                let _ = this.update(&mut cx.clone(), |this, cx| {
                    this.plugin_installing_id = None;
                    this.plugin_installing_name = None;
                    match res {
                        Ok(()) => {
                            let notice = this
                                .i18n
                                .get("dialog.plugin.installed_notice")
                                .replace("{name}", &name_clone);
                            this.plugin_action_error = None;
                            this.plugin_status_notice = Some(notice);
                        }
                        Err(e) => {
                            this.plugin_action_error = Some(e.to_string());
                        }
                    }
                    cx.notify();
                });
            }
        }).detach();
    }

    fn render_plugin_scrollbar(
        &self,
        scroll_handle: &ScrollHandle,
        item_count: usize,
        theme: &zee_core::theme::Theme,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let max_y = scroll_handle.max_offset().y;
        let offset_y = scroll_handle.offset().y;
        let bounds = scroll_handle.bounds();
        let track_height = bounds.size.height.max(px(220.0));

        if (max_y <= px(1.0) && item_count <= 3) || track_height <= px(20.0) {
            return div().w_0().h_0().into_any_element();
        }

        let total_content = if max_y > px(1.0) {
            track_height + max_y
        } else {
            (px(68.0) * item_count as f32).max(track_height + px(1.0))
        };

        let ratio = (track_height / total_content).clamp(0.10, 0.95);
        let thumb_height = (track_height * ratio).max(px(24.0)).min(track_height);
        let scrollable_track = (track_height - thumb_height).max(px(0.0));
        let scroll_ratio = if max_y > px(0.0) {
            (-offset_y / max_y).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let thumb_top = scrollable_track * scroll_ratio;

        let thumb_color = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.35);
        let thumb_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.65);
        let track_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.08);

        let handle = scroll_handle.clone();
        div()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(10.0))
            .cursor_default()
            .hover(move |s| s.bg(track_hover))
            .on_mouse_down(MouseButton::Left, cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                if max_y > px(0.0) && track_height > px(0.0) {
                    let click_y = event.position.y - bounds.origin.y;
                    let r = (click_y / track_height).clamp(0.0, 1.0);
                    let target_y = -max_y * r;
                    handle.set_offset(gpui::point(px(0.0), target_y));
                    cx.notify();
                }
            }))
            .child(
                div()
                    .absolute()
                    .right(px(2.0))
                    .w(px(6.0))
                    .top(thumb_top)
                    .h(thumb_height)
                    .rounded_full()
                    .bg(thumb_color)
                    .hover(move |s| s.bg(thumb_hover))
            )
            .into_any_element()
    }

    fn load_gdrive_files(&mut self, cx: &mut Context<Self>) {
        if self.gdrive_loading {
            self.gdrive_pending_reload = true;
            return;
        }
        self.gdrive_loading = true;
        self.gdrive_pending_reload = false;
        self.gdrive_error = None;
        let gen = self.gdrive_generation;
        cx.notify();

        let parent_id = self.gdrive_current_folder_id.clone();
        let search_query = if self.gdrive_search_query.text().trim().is_empty() {
            None
        } else {
            Some(self.gdrive_search_query.text().trim().to_string())
        };

        let bg_executor = cx.background_executor().clone();
        cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let p_id = parent_id.clone();
                let sq = search_query.clone();
                let res = bg_executor
                    .spawn(async move {
                        zee_core::gdrive::GDriveManager::list_files(p_id.as_deref(), sq.as_deref())
                    })
                    .await;

                let _ = this.update(&mut cx.clone(), |this, cx| {
                    // Discard stale results if the user signed out or navigated away while in flight
                    if this.gdrive_generation != gen {
                        return;
                    }
                    this.gdrive_loading = false;
                    let should_reload = this.gdrive_pending_reload;
                    this.gdrive_pending_reload = false;
                    match res {
                        Ok(items) => {
                            this.gdrive_items = items;
                            this.gdrive_selected_idx = 0;
                        }
                        Err(err) => {
                            this.gdrive_error = Some(format!("{:#}", err));
                        }
                    }
                    if should_reload {
                        this.load_gdrive_files(cx);
                    } else {
                        cx.notify();
                    }
                });
            }
        }).detach();
    }

    fn apply_oauth_json_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let trimmed = text.trim();
        if trimmed.starts_with('{') {
            match zee_core::gdrive::GDriveManager::parse_oauth_credentials_json(trimmed) {
                Ok((id, sec)) => {
                    self.gdrive_client_id_input.set_text(id);
                    self.gdrive_client_secret_input.set_text(sec);
                    self.gdrive_error = None;
                    self.gdrive_info_message = Some(self.i18n.get("gdrive.json_loaded_success").to_string());
                    cx.notify();
                    return true;
                }
                Err(err) => {
                    self.gdrive_error = Some(format!("{}: {}", self.i18n.get("gdrive.json_load_failed"), err));
                    self.gdrive_info_message = None;
                    cx.notify();
                    return true;
                }
            }
        }
        false
    }

    fn load_gdrive_json_from_file(&mut self, cx: &mut Context<Self>) {
        let path_receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let bg_executor = cx.background_executor().clone();
        cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let chosen = match path_receiver.await {
                    Ok(Ok(paths)) => paths.and_then(|mut v| v.drain(..).next()),
                    Ok(Err(err)) => {
                        eprintln!("OAuth JSON dialog error: {}", err);
                        None
                    }
                    Err(_) => None,
                };

                if let Some(path) = chosen {
                    let res = bg_executor
                        .spawn(async move {
                            zee_core::gdrive::GDriveManager::parse_oauth_credentials_file(&path)
                        })
                        .await;
                    let _ = this.update(&mut cx.clone(), |this, cx| {
                        match res {
                            Ok((id, sec)) => {
                                this.gdrive_client_id_input.set_text(id);
                                this.gdrive_client_secret_input.set_text(sec);
                                this.gdrive_error = None;
                                this.gdrive_info_message = Some(this.i18n.get("gdrive.json_loaded_success").to_string());
                            }
                            Err(e) => {
                                this.gdrive_error = Some(format!("{}: {}", this.i18n.get("gdrive.json_load_failed"), e));
                                this.gdrive_info_message = None;
                            }
                        }
                        cx.notify();
                    });
                }
            }
        }).detach();
    }

    fn paste_into_active_gdrive_field(&mut self, target_field: Option<usize>, cx: &mut Context<Self>) {
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text() {
                let trimmed = text.trim();
                if self.apply_oauth_json_text(trimmed, cx) {
                    return;
                }
                let field = target_field.unwrap_or(self.gdrive_setup_active_input);
                if field == 0 {
                    self.gdrive_client_id_input.set_text(trimmed);
                } else {
                    self.gdrive_client_secret_input.set_text(trimmed);
                }
                self.gdrive_error = None;
                self.gdrive_info_message = None;
                cx.notify();
            }
        }
    }

    /// Returns `true` when the currently active dialog accepts text / IME input.
    fn accepts_text_input(&self) -> bool {
        matches!(
            self.dialog_type,
            DialogType::GoToLine
                | DialogType::FuzzyFinder
                | DialogType::ProjectSearch
                | DialogType::OpenFile
                | DialogType::SaveAs
                | DialogType::NewFile { .. }
                | DialogType::NewFolder { .. }
                | DialogType::Rename { .. }
                | DialogType::PluginManager
                | DialogType::GoogleDrive
        )
    }

    fn active_input(&self) -> Option<&SingleLineInput> {
        match &self.dialog_type {
            DialogType::PluginManager => Some(if self.plugin_tab == 1 && self.plugin_show_add_repo {
                &self.plugin_new_repo_url
            } else {
                &self.plugin_search_query
            }),
            DialogType::GoogleDrive => {
                if self.gdrive_show_setup {
                    Some(if self.gdrive_setup_active_input == 0 {
                        &self.gdrive_client_id_input
                    } else {
                        &self.gdrive_client_secret_input
                    })
                } else {
                    Some(&self.gdrive_search_query)
                }
            }
            DialogType::GoToLine
            | DialogType::FuzzyFinder
            | DialogType::ProjectSearch
            | DialogType::OpenFile
            | DialogType::SaveAs
            | DialogType::NewFile { .. }
            | DialogType::NewFolder { .. }
            | DialogType::Rename { .. } => Some(&self.input),
            _ => None,
        }
    }

    fn active_input_mut(&mut self) -> Option<&mut SingleLineInput> {
        match &self.dialog_type {
            DialogType::PluginManager => Some(if self.plugin_tab == 1 && self.plugin_show_add_repo {
                &mut self.plugin_new_repo_url
            } else {
                &mut self.plugin_search_query
            }),
            DialogType::GoogleDrive => {
                if self.gdrive_show_setup {
                    Some(if self.gdrive_setup_active_input == 0 {
                        &mut self.gdrive_client_id_input
                    } else {
                        &mut self.gdrive_client_secret_input
                    })
                } else {
                    Some(&mut self.gdrive_search_query)
                }
            }
            DialogType::GoToLine
            | DialogType::FuzzyFinder
            | DialogType::ProjectSearch
            | DialogType::OpenFile
            | DialogType::SaveAs
            | DialogType::NewFile { .. }
            | DialogType::NewFolder { .. }
            | DialogType::Rename { .. } => Some(&mut self.input),
            _ => None,
        }
    }

    fn on_active_input_changed(&mut self, cx: &mut Context<Self>) {
        match &self.dialog_type {
            DialogType::FuzzyFinder => {
                self.fuzzy_filtered_files = zee_core::fuzzy::filter_and_rank_files(
                    self.input.text(),
                    &self.fuzzy_workspace_files,
                )
                .into_iter()
                .take(50)
                .map(|(p, _)| p.clone())
                .collect();
                self.fuzzy_selected_idx = 0;
            }
            DialogType::ProjectSearch => {
                let root = self.workspace.read(cx).file_tree.root_path.clone();
                let q = zee_core::search::SearchQuery {
                    pattern: self.input.text().to_string(),
                    flags: Default::default(),
                };
                self.project_search_matches = zee_core::search::search_project(&root, &q, 100);
                self.project_search_selected_idx = 0;
            }
            DialogType::GoogleDrive if !self.gdrive_show_setup => {
                self.load_gdrive_files(cx);
            }
            _ => {}
        }
    }

    pub fn handle_paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }

        if matches!(self.dialog_type, DialogType::GoogleDrive) && self.gdrive_show_setup {
            if self.apply_oauth_json_text(trimmed, cx) {
                return;
            }
            self.gdrive_error = None;
        }

        if let Some(input) = self.active_input_mut() {
            input.insert_text(trimmed);
            self.cursor_blink_visible = true;
            self.on_active_input_changed(cx);
            cx.notify();
        }
    }

    pub fn handle_copy(&mut self, cx: &mut Context<Self>) {
        if let Some(val) = self.active_input().and_then(|i| i.copy_text()) {
            cx.write_to_clipboard(ClipboardItem::new_string(val));
            if matches!(self.dialog_type, DialogType::GoogleDrive) && self.gdrive_show_setup {
                self.gdrive_info_message = Some(self.i18n.get("gdrive.key_copied").to_string());
                cx.notify();
            }
        }
    }

    pub fn handle_cut(&mut self, cx: &mut Context<Self>) {
        if let Some(val) = self.active_input_mut().and_then(|i| i.cut_text()) {
            cx.write_to_clipboard(ClipboardItem::new_string(val));
            self.cursor_blink_visible = true;
            self.on_active_input_changed(cx);
            cx.notify();
        }
    }

    pub fn handle_select_all(&mut self, cx: &mut Context<Self>) {
        if let Some(input) = self.active_input_mut() {
            input.select_all();
            self.cursor_blink_visible = true;
            cx.notify();
        }
    }

    fn save_gdrive_setup_and_connect(&mut self, cx: &mut Context<Self>) {
        let client_id = self.gdrive_client_id_input.text().trim().to_string();
        let client_secret = self.gdrive_client_secret_input.text().trim().to_string();
        if client_id.is_empty() {
            self.gdrive_error = Some(self.i18n.get("gdrive.credentials_missing").to_string());
            cx.notify();
            return;
        }

        let _ = zee_core::config::Config::save_gdrive_credentials(&client_id, &client_secret);
        self.workspace.update(cx, |w, _| {
            w.config.gdrive_client_id = Some(client_id.clone());
            w.config.gdrive_client_secret = if client_secret.is_empty() { None } else { Some(client_secret.clone()) };
        });

        self.gdrive_show_setup = false;
        self.start_gdrive_auth(cx);
    }

    fn start_gdrive_auth(&mut self, cx: &mut Context<Self>) {
        if !zee_core::gdrive::GDriveManager::has_configured_credentials() {
            self.gdrive_show_setup = true;
            cx.notify();
            return;
        }

        if self.gdrive_loading {
            return;
        }
        self.gdrive_loading = true;
        self.gdrive_error = None;
        cx.notify();

        let bg_executor = cx.background_executor().clone();
        cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let res = bg_executor
                    .spawn(async move { zee_core::gdrive::GDriveManager::start_oauth_flow() })
                    .await;

                let _ = this.update(&mut cx.clone(), |this, cx| {
                    this.gdrive_loading = false;
                    match res {
                        Ok(_) => {
                            this.gdrive_current_folder_id = None;
                            this.gdrive_folder_stack = vec![(None, "My Drive".to_string())];
                            this.gdrive_search_query.clear();
                            this.load_gdrive_files(cx);
                        }
                        Err(err) => {
                            this.gdrive_error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            }
        }).detach();
    }

    fn gdrive_sign_out(&mut self, cx: &mut Context<Self>) {
        let _ = zee_core::gdrive::GDriveManager::sign_out();
        self.gdrive_generation = self.gdrive_generation.wrapping_add(1);
        self.gdrive_loading = false;
        self.gdrive_pending_reload = false;
        self.gdrive_current_folder_id = None;
        self.gdrive_folder_stack = vec![(None, "My Drive".to_string())];
        self.gdrive_search_query.clear();
        self.gdrive_items.clear();
        self.gdrive_selected_idx = 0;
        self.gdrive_error = None;
        cx.notify();
    }

    fn open_selected_gdrive_item(&mut self, cx: &mut Context<Self>) {
        if self.gdrive_loading || self.gdrive_items.is_empty() {
            return;
        }
        let item = match self.gdrive_items.get(self.gdrive_selected_idx) {
            Some(it) => it.clone(),
            None => return,
        };

        if item.is_folder {
            self.gdrive_generation = self.gdrive_generation.wrapping_add(1);
            self.gdrive_current_folder_id = Some(item.id.clone());
            self.gdrive_folder_stack.push((Some(item.id.clone()), item.name));
            self.gdrive_search_query.clear();
            self.load_gdrive_files(cx);
        } else if item.is_openable() {
            self.gdrive_loading = true;
            self.gdrive_error = None;
            let gen = self.gdrive_generation;
            cx.notify();

            let workspace = self.workspace.clone();
            let bg_executor = cx.background_executor().clone();
            cx.spawn(move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let cx = cx.clone();
                async move {
                    let it = item.clone();
                    let res = bg_executor
                        .spawn(async move {
                            zee_core::gdrive::GDriveManager::download_and_cache(&it)
                        })
                        .await;

                    let _ = this.update(&mut cx.clone(), |this, cx| {
                        if this.gdrive_generation != gen {
                            return;
                        }
                        this.gdrive_loading = false;
                        let should_reload = this.gdrive_pending_reload;
                        this.gdrive_pending_reload = false;
                        match res {
                            Ok(path) => {
                                let i18n = this.i18n.clone();
                                workspace.update(cx, |w, cx| {
                                    w.open_file_or_alert(&path, &i18n);
                                    cx.notify();
                                });
                                this.close(cx);
                            }
                            Err(e) => {
                                this.gdrive_error = Some(e.to_string());
                                if should_reload {
                                    this.load_gdrive_files(cx);
                                } else {
                                    cx.notify();
                                }
                            }
                        }
                    });
                }
            }).detach();
        } else {
            self.gdrive_error = Some(self.i18n.get("gdrive.unsupported_file").to_string());
            cx.notify();
        }
    }

    fn refresh_files(&mut self) {
        self.files.clear();
        if let Ok(entries) = std::fs::read_dir(&self.current_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !self.show_hidden && name.starts_with('.') {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    self.files.push(FileEntry {
                        name,
                        is_dir: meta.is_dir(),
                        size: meta.len(),
                        modified: meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                    });
                }
            }
        }
        self.files.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                b.is_dir.cmp(&a.is_dir)
            } else {
                a.name.cmp(&b.name)
            }
        });
        self.selected_idx = 0;
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
    }

    pub fn set_i18n(&mut self, i18n: I18n, cx: &mut Context<Self>) {
        self.i18n = i18n;
        cx.notify();
    }

    fn handle_keydown(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.cursor_blink_visible = true;
        let primary_mod = if cfg!(target_os = "macos") {
            event.keystroke.modifiers.platform
        } else {
            event.keystroke.modifiers.control
        };

        // Clipboard & Select-All shortcuts on both macOS and Windows/Linux.
        // Always stop propagation so macOS global keybindings (Cmd+A/C/X/V -> WindowView)
        // never fire a duplicate action after the dialog already handled the keystroke.
        if primary_mod && self.accepts_text_input() {
            match event.keystroke.key.as_str() {
                "a" => {
                    self.handle_select_all(cx);
                    cx.stop_propagation();
                    return;
                }
                "c" => {
                    self.handle_copy(cx);
                    cx.stop_propagation();
                    return;
                }
                "x" => {
                    self.handle_cut(cx);
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.handle_paste(&text, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // Never intercept Enter/Escape/arrows while an OS IME composition is active
        if self.active_input().map(|i| i.is_composing()).unwrap_or(false) {
            return;
        }

        let shift = event.keystroke.modifiers.shift;
        match event.keystroke.key.as_str() {
            "tab" => {
                if matches!(self.dialog_type, DialogType::UnsavedChanges { .. }) {
                    if shift {
                        self.button_idx = (self.button_idx + 2) % 3; // 0->2, 1->0, 2->1
                    } else {
                        self.button_idx = (self.button_idx + 1) % 3;
                    }
                } else if let DialogType::ExternalChange { intent, .. } = &self.dialog_type {
                    let count = match intent {
                        ExternalChangeIntent::FocusDetected => 2,
                        ExternalChangeIntent::SaveConflict => 3,
                    };
                    if shift {
                        self.button_idx = (self.button_idx + count - 1) % count;
                    } else {
                        self.button_idx = (self.button_idx + 1) % count;
                    }
                } else if matches!(self.dialog_type, DialogType::GoogleDrive) && self.gdrive_show_setup {
                    self.gdrive_setup_active_input = (self.gdrive_setup_active_input + 1) % 2;
                }
            }
            "left" => {
                if matches!(self.dialog_type, DialogType::UnsavedChanges { .. } | DialogType::ExternalChange { .. }) {
                    self.button_idx = self.button_idx.saturating_sub(1);
                } else if let Some(input) = self.active_input_mut() {
                    input.move_left(shift);
                }
            }
            "right" => {
                if matches!(self.dialog_type, DialogType::UnsavedChanges { .. }) {
                    self.button_idx = (self.button_idx + 1).min(2);
                } else if let DialogType::ExternalChange { intent, .. } = &self.dialog_type {
                    let max_idx = match intent {
                        ExternalChangeIntent::FocusDetected => 1,
                        ExternalChangeIntent::SaveConflict => 2,
                    };
                    self.button_idx = (self.button_idx + 1).min(max_idx);
                } else if let Some(input) = self.active_input_mut() {
                    input.move_right(shift);
                }
            }
            "home" => {
                if let Some(input) = self.active_input_mut() {
                    input.move_home(shift);
                }
            }
            "end" => {
                if let Some(input) = self.active_input_mut() {
                    input.move_end(shift);
                }
            }
            "up" => {
                if matches!(self.dialog_type, DialogType::OpenFile | DialogType::SaveAs) {
                    if !self.files.is_empty() {
                        self.selected_idx = self.selected_idx.min(self.files.len() - 1).saturating_sub(1);
                        if let Some(entry) = self.files.get(self.selected_idx) {
                            self.input.set_text(entry.name.clone());
                        }
                    }
                } else if matches!(self.dialog_type, DialogType::GoogleDrive) {
                    if self.gdrive_show_setup {
                        self.gdrive_setup_active_input = 0;
                    } else {
                        self.gdrive_selected_idx = self.gdrive_selected_idx.saturating_sub(1);
                        self.gdrive_error = None;
                    }
                } else if matches!(self.dialog_type, DialogType::FuzzyFinder) {
                    self.fuzzy_selected_idx = self.fuzzy_selected_idx.saturating_sub(1);
                } else if matches!(self.dialog_type, DialogType::ProjectSearch) {
                    self.project_search_selected_idx = self.project_search_selected_idx.saturating_sub(1);
                }
            }
            "down" => {
                if matches!(self.dialog_type, DialogType::OpenFile | DialogType::SaveAs)
                    && !self.files.is_empty() {
                        self.selected_idx = (self.selected_idx + 1).min(self.files.len() - 1);
                        self.input.set_text(self.files[self.selected_idx].name.clone());
                } else if matches!(self.dialog_type, DialogType::GoogleDrive) {
                    if self.gdrive_show_setup {
                        self.gdrive_setup_active_input = 1;
                    } else if !self.gdrive_items.is_empty() {
                        self.gdrive_selected_idx = (self.gdrive_selected_idx + 1).min(self.gdrive_items.len() - 1);
                        self.gdrive_error = None;
                    }
                } else if matches!(self.dialog_type, DialogType::FuzzyFinder) {
                    if !self.fuzzy_filtered_files.is_empty() {
                        self.fuzzy_selected_idx = (self.fuzzy_selected_idx + 1).min(self.fuzzy_filtered_files.len() - 1);
                    }
                } else if matches!(self.dialog_type, DialogType::ProjectSearch) {
                    if !self.project_search_matches.is_empty() {
                        self.project_search_selected_idx = (self.project_search_selected_idx + 1).min(self.project_search_matches.len() - 1);
                    }
                }
            }
            "backspace" => {
                if matches!(self.dialog_type, DialogType::OpenFile | DialogType::SaveAs) && event.keystroke.modifiers.platform {
                    if let Some(parent) = self.current_dir.parent() {
                        self.current_dir = parent.to_path_buf();
                        self.refresh_files();
                    }
                } else if matches!(self.dialog_type, DialogType::GoogleDrive)
                    && !self.gdrive_show_setup
                    && self.gdrive_search_query.is_empty()
                    && self.gdrive_folder_stack.len() > 1
                {
                    self.gdrive_folder_stack.pop();
                    self.gdrive_current_folder_id = self.gdrive_folder_stack.last().and_then(|(id, _)| id.clone());
                    self.load_gdrive_files(cx);
                } else if let Some(input) = self.active_input_mut() {
                    if input.backspace() {
                        self.on_active_input_changed(cx);
                    }
                }
            }
            "delete" => {
                if let Some(input) = self.active_input_mut() {
                    if input.delete_forward() {
                        self.on_active_input_changed(cx);
                    }
                }
            }
            "enter" => {
                if matches!(self.dialog_type, DialogType::Update) {
                    if matches!(
                        self.update_status,
                        Some(UpdateStatus::Checking | UpdateStatus::Available { .. } | UpdateStatus::Downloading)
                    ) {
                        return;
                    }
                    self.close(cx);
                    return;
                }
                if matches!(self.dialog_type, DialogType::PluginManager) {
                    if self.plugin_tab == 1 && self.plugin_show_add_repo {
                        let url = self.plugin_new_repo_url.text().to_string();
                        self.plugin_new_repo_url.clear();
                        self.plugin_show_add_repo = false;
                        if !url.trim().is_empty() {
                            self.workspace.update(cx, |w, _| {
                                let _ = w.config.add_plugin_registry(&url);
                            });
                            self.fetch_online_plugins(cx);
                        }
                    }
                    // For PluginManager, hitting Enter in search query or during Japanese IME conversion
                    // must never close the dialog!
                    cx.notify();
                    return;
                } else if matches!(self.dialog_type, DialogType::GoogleDrive) {
                    if self.gdrive_show_setup {
                        self.save_gdrive_setup_and_connect(cx);
                    } else {
                        self.open_selected_gdrive_item(cx);
                    }
                } else if let DialogType::UnsavedChanges { intent, .. } = &self.dialog_type {
                    match self.button_idx {
                        0 => {
                            cx.emit(DialogEvent::Save(*intent));
                            self.close(cx);
                        }
                        1 => {
                            cx.emit(DialogEvent::DontSave(*intent));
                            self.close(cx);
                        }
                        _ => self.close(cx),
                    }
                } else if let DialogType::ExternalChange { editor_id, intent, disk_snapshot, .. } = &self.dialog_type {
                    let editor_id = *editor_id;
                    let disk_snapshot = *disk_snapshot;
                    match (intent, self.button_idx) {
                        (ExternalChangeIntent::FocusDetected, 0) => {
                            cx.emit(DialogEvent::ExternalReload { editor_id });
                            self.close(cx);
                        }
                        (ExternalChangeIntent::FocusDetected, _) => {
                            cx.emit(DialogEvent::ExternalKeepLocal { editor_id, disk_snapshot });
                            self.close(cx);
                        }
                        (ExternalChangeIntent::SaveConflict, 0) => {
                            cx.emit(DialogEvent::ExternalOverwrite { editor_id });
                            self.close(cx);
                        }
                        (ExternalChangeIntent::SaveConflict, 1) => {
                            cx.emit(DialogEvent::ExternalReload { editor_id });
                            self.close(cx);
                        }
                        (ExternalChangeIntent::SaveConflict, _) => {
                            self.close(cx);
                        }
                    }
                } else {
                    self.confirm(cx);
                }
            }
            "escape" => {
                if matches!(self.dialog_type, DialogType::Update)
                    && matches!(self.update_status, Some(UpdateStatus::Downloading))
                {
                    // Prevent dismissing the Update modal mid-download.
                    return;
                }
                if matches!(self.dialog_type, DialogType::PluginManager) {
                    if self.plugin_tab == 1 && self.plugin_show_add_repo {
                        self.plugin_show_add_repo = false;
                        self.plugin_new_repo_url.clear();
                    } else if !self.plugin_search_query.is_empty() {
                        self.plugin_search_query.clear();
                    } else {
                        self.close(cx);
                    }
                } else if matches!(self.dialog_type, DialogType::GoogleDrive) {
                    if self.gdrive_show_setup {
                        if zee_core::gdrive::GDriveManager::has_configured_credentials() {
                            self.gdrive_show_setup = false;
                        } else {
                            self.close(cx);
                        }
                    } else if !self.gdrive_search_query.is_empty() {
                        self.gdrive_search_query.clear();
                        self.load_gdrive_files(cx);
                    } else {
                        self.close(cx);
                    }
                } else if self.settings_dropdown.is_some() {
                    self.settings_dropdown = None;
                } else {
                    self.close(cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        match &self.dialog_type {
            DialogType::GoToLine => {
                if let Ok(line) = self.input.text().trim().parse::<usize>() {
                    self.workspace.update(cx, |w, cx| {
                        w.jump_to_line(line.saturating_sub(1));
                        w.ensure_active_editor_cursor_visible(true);
                        cx.notify();
                    });
                }
            }
            DialogType::FuzzyFinder => {
                if let Some(path) = self.fuzzy_filtered_files.get(self.fuzzy_selected_idx).cloned() {
                    let i18n = self.i18n.clone();
                    self.workspace.update(cx, |w, cx| {
                        w.open_file_or_alert(&path, &i18n);
                        cx.notify();
                    });
                }
            }
            DialogType::ProjectSearch => {
                if let Some(m) = self.project_search_matches.get(self.project_search_selected_idx).cloned() {
                    let i18n = self.i18n.clone();
                    self.workspace.update(cx, |w, cx| {
                        if w.open_file_or_alert(&m.path, &i18n) {
                            w.jump_to_line_col(m.line_number.saturating_sub(1), m.col);
                            w.ensure_active_editor_cursor_visible(true);
                        }
                        cx.notify();
                    });
                }
            }
            DialogType::OpenFile | DialogType::SaveAs => {
                if let Some(entry) = self.files.get(self.selected_idx) {
                    if entry.is_dir && self.input.text() == entry.name {
                        self.current_dir.push(self.input.text());
                        self.input.clear();
                        self.refresh_files();
                        return;
                    }
                }

                let mut filename = self.input.text().trim().to_string();
                if filename.is_empty() {
                    return;
                }
                if matches!(self.dialog_type, DialogType::SaveAs) && !filename.contains('.') {
                    filename.push_str(".txt");
                }
                let path = self.current_dir.join(&filename);
                if matches!(self.dialog_type, DialogType::OpenFile) {
                    let i18n = self.i18n.clone();
                    self.workspace.update(cx, |w, cx| {
                        w.open_file_or_alert(&path, &i18n);
                        cx.notify();
                    });
                } else {
                    let i18n = self.i18n.clone();
                    self.workspace.update(cx, |w, cx| {
                        if let Err(err) = w.save_as_active_editor(&path) {
                            let title = i18n.get("dialog.save_error_title").to_string();
                            let body = i18n
                                .get("dialog.save_error_body")
                                .replace("{path}", &path.to_string_lossy())
                                .replace("{error}", &err.to_string());
                            w.set_alert(title, body);
                        }
                        cx.notify();
                    });
                }
            }
            DialogType::NewFile { parent_dir } => {
                let filename = self.input.text().trim().to_string();
                if !filename.is_empty() {
                    cx.emit(DialogEvent::CreateFile {
                        parent_dir: parent_dir.clone(),
                        filename,
                    });
                    return;
                }
            }
            DialogType::NewFolder { parent_dir } => {
                let folder_name = self.input.text().trim().to_string();
                if !folder_name.is_empty() {
                    cx.emit(DialogEvent::CreateFolder {
                        parent_dir: parent_dir.clone(),
                        folder_name,
                    });
                    return;
                }
            }
            DialogType::Rename { target_path } => {
                let new_name = self.input.text().trim().to_string();
                if !new_name.is_empty() {
                    cx.emit(DialogEvent::RenameItem {
                        target_path: target_path.clone(),
                        new_name,
                    });
                    return;
                }
            }
            DialogType::ConfirmDelete { target_path } => {
                cx.emit(DialogEvent::DeleteItem {
                    target_path: target_path.clone(),
                });
                return;
            }
            _ => {}
        }
        self.close(cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(DialogEvent::Close);
    }
}

pub enum DialogEvent {
    Close,
    #[allow(dead_code)]
    Confirm,
    Save(UnsavedChangesIntent),
    DontSave(UnsavedChangesIntent),
    ExternalReload { editor_id: u64 },
    ExternalKeepLocal { editor_id: u64, disk_snapshot: zee_core::buffer::DiskMetadataSnapshot },
    ExternalOverwrite { editor_id: u64 },
    ExportConfig,
    ExportAll,
    ImportBackup,
    CreateFile { parent_dir: std::path::PathBuf, filename: String },
    CreateFolder { parent_dir: std::path::PathBuf, folder_name: String },
    RenameItem { target_path: std::path::PathBuf, new_name: String },
    DeleteItem { target_path: std::path::PathBuf },
}

impl EventEmitter<DialogEvent> for Dialog {}

impl EntityInputHandler for Dialog {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        actual_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, adjusted) = self.active_input()?.text_for_range_utf16(range_utf16)?;
        *actual_range = Some(adjusted);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let (range, reversed) = self.active_input()?.selected_range_utf16();
        Some(UTF16Selection { range, reversed })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<std::ops::Range<usize>> {
        self.active_input()?.marked_range_utf16()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.active_input_mut() {
            input.unmark_text();
            self.on_active_input_changed(cx);
            cx.notify();
        }
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        Dialog::accepts_text_input(self)
    }

    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(input) = self.active_input_mut() {
            input.replace_text_in_range_utf16(replacement_range, text);
            self.cursor_blink_visible = true;
            self.on_active_input_changed(cx);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_to_replace: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(input) = self.active_input_mut() {
            input.replace_and_mark_text_in_range_utf16(
                range_to_replace,
                new_text,
                new_selected_range_utf16,
            );
            self.cursor_blink_visible = true;
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let input = self.active_input()?;
        let dialog_bounds = self.last_dialog_bounds.unwrap_or(element_bounds);
        // Position the IME candidate popup cleanly inside the dialog input area
        let anchor_bounds = Bounds {
            origin: Point::new(dialog_bounds.origin.x + px(20.0), dialog_bounds.origin.y + px(56.0)),
            size: Size::new((dialog_bounds.size.width - px(40.0)).max(px(120.0)), px(32.0)),
        };
        Some(input.ime_bounds_for_range(range_utf16, anchor_bounds, 13.0, 12.0))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for Dialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        let theme = &workspace.theme;
        let bg = led_color_to_gpui(theme.ui.dialog_bg);
        let fg = led_color_to_gpui(theme.editor.foreground);
        let border = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.35);

        let (width, height) = self.dialog_dimensions();
        let dialog_width = px(width);
        let dialog_max_h = px(height);
        let entity_for_ime = cx.entity().clone();
        let focus_for_ime = self.focus_handle.clone();
        let wants_ime = self.accepts_text_input();

        div()
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000080)) // Dim backdrop overlay
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                this.focus(window, cx);
                cx.stop_propagation();
                if this.settings_dropdown.is_some() {
                    this.settings_dropdown = None;
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
            }))
            .on_mouse_up(MouseButton::Right, cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
            }))
            .child(
                div()
                    .relative()
                    .occlude()
                    .w(dialog_width)
                    .max_h(dialog_max_h)
                    .bg(bg)
                    .text_color(fg)
                    .font_family(ui_font_family())
                    .border_1()
                    .border_color(border)
                    .rounded_xl()
                    .shadow_2xl()
                    .p_5()
                    .flex()
                    .flex_col()
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(Self::handle_keydown))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                        this.focus(window, cx);
                        cx.stop_propagation();
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                    }))
                    .on_mouse_up(MouseButton::Right, cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                    }))
                    .child(
                        canvas(
                            move |_bounds, _window, _cx| {},
                            move |bounds, (), window, cx| {
                                entity_for_ime.update(cx, |this, _| {
                                    this.last_dialog_bounds = Some(bounds);
                                });
                                if wants_ime && focus_for_ime.is_focused(window) {
                                    window.handle_input(
                                        &focus_for_ime,
                                        ElementInputHandler::new(bounds, entity_for_ime.clone()),
                                        cx,
                                    );
                                }
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h_full(),
                    )
                    .child(self.render_content(cx))
            )
    }
}

impl Dialog {
    fn render_content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        let theme = &workspace.theme;
        let fg = led_color_to_gpui(theme.editor.foreground);
        let accent = led_color_to_gpui(theme.syntax.keyword.unwrap_or(theme.editor.cursor));
        let caret_color = led_color_to_gpui(theme.editor.cursor);
        let selection_bg = with_alpha(led_color_to_gpui(theme.editor.selection), 0.75);
        let button_bg = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.1);
        let button_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.2);
        let border_color = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.35);
        let input_bg = led_color_to_gpui(theme.editor.background);

        match &self.dialog_type {
            DialogType::About => {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .py_2()
                    .child(
                        div()
                            .text_size(px(22.0))
                            .font_weight(FontWeight::BOLD)
                            .child("zee")
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(with_alpha(led_color_to_gpui(theme.editor.foreground), 0.7))
                            .child(format!("{} {}", self.i18n.get("about.version"), env!("CARGO_PKG_VERSION")))
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(with_alpha(led_color_to_gpui(theme.editor.foreground), 0.6))
                            .child("Lightweight & fast text editor — Apache-2.0 License")
                    )
                    .child(
                        div()
                            .mt_4()
                            .h(px(32.0))
                            .px_6()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .bg(accent)
                            .text_color(gpui::rgb(0xffffff))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                            .child(self.i18n.get("dialog.ok").to_string())
                    )
            }
            DialogType::Update => {
                let status = self.update_status.as_ref().unwrap_or(&UpdateStatus::Checking);
                match status {
                    UpdateStatus::Checking => {
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .py_4()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.i18n.get("dialog.update.title").to_string())
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(with_alpha(fg, 0.7))
                                    .child(self.i18n.get("dialog.update.checking").to_string())
                            )
                    }
                    UpdateStatus::UpToDate { version } => {
                        let msg = self.i18n.get("dialog.update.up_to_date").replace("{version}", version);
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .py_3()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.i18n.get("dialog.update.title").to_string())
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(with_alpha(fg, 0.8))
                                    .child(msg)
                            )
                            .child(
                                div()
                                    .mt_4()
                                    .h(px(30.0))
                                    .px_6()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(accent)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.ok").to_string())
                            )
                    }
                    UpdateStatus::Available { latest_version, asset_url, html_url } => {
                        let msg = self.i18n.get("dialog.update.available").replace("{version}", latest_version);
                        let asset_url_clone = asset_url.clone();
                        let html_url_btn = html_url.clone();

                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .py_3()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.i18n.get("dialog.update.title").to_string())
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(with_alpha(fg, 0.8))
                                    .child(msg)
                            )
                            .child(
                                div()
                                    .mt_4()
                                    .flex()
                                    .flex_row()
                                    .gap_3()
                                    .child(
                                        if let Some(url) = asset_url_clone {
                                            div()
                                                .h(px(30.0))
                                                .px_4()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .rounded_md()
                                                .bg(accent)
                                                .text_color(gpui::rgb(0xffffff))
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                                                    this.start_apply_update(url.clone(), window, cx);
                                                }))
                                                .child(self.i18n.get("dialog.update.btn_update").to_string())
                                        } else {
                                            let h_url = html_url.clone();
                                            div()
                                                .h(px(30.0))
                                                .px_4()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .rounded_md()
                                                .bg(accent)
                                                .text_color(gpui::rgb(0xffffff))
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, _| {
                                                    let _ = zee_core::selfupdate::open_url(&h_url);
                                                }))
                                                .child(self.i18n.get("dialog.update.btn_open_url").to_string())
                                        }
                                    )
                                    .child(
                                        div()
                                            .h(px(30.0))
                                            .px_4()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .bg(button_bg)
                                            .text_color(fg)
                                            .text_size(px(13.0))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(button_hover))
                                            .on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, _| {
                                                let _ = zee_core::selfupdate::open_url(&html_url_btn);
                                            }))
                                            .child(self.i18n.get("dialog.update.btn_open_url").to_string())
                                    )
                                    .child(
                                        div()
                                            .h(px(30.0))
                                            .px_4()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .bg(button_bg)
                                            .text_color(fg)
                                            .text_size(px(13.0))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(button_hover))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                            .child(self.i18n.get("dialog.cancel").to_string())
                                    )
                            )
                    }
                    UpdateStatus::Downloading => {
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .py_4()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.i18n.get("dialog.update.title").to_string())
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(with_alpha(fg, 0.8))
                                    .child(self.i18n.get("dialog.update.downloading").to_string())
                            )
                    }
                    UpdateStatus::Success => {
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .py_3()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.i18n.get("dialog.update.title").to_string())
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(gpui::rgb(0x44cc44))
                                    .child(self.i18n.get("dialog.update.success").to_string())
                            )
                    }
                    UpdateStatus::Failed { error, html_url } => {
                        let err_msg = self.i18n.get("dialog.update.failed").replace("{error}", error);
                        let html_url_btn = html_url.clone();
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .py_3()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.i18n.get("dialog.update.title").to_string())
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(gpui::rgb(0xff5555))
                                    .child(err_msg)
                            )
                            .child(
                                div()
                                    .mt_4()
                                    .flex()
                                    .flex_row()
                                    .gap_3()
                                    .child(
                                        if let Some(url) = html_url_btn {
                                            div()
                                                .h(px(30.0))
                                                .px_4()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .rounded_md()
                                                .bg(accent)
                                                .text_color(gpui::rgb(0xffffff))
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, _| {
                                                    let _ = zee_core::selfupdate::open_url(&url);
                                                }))
                                                .child(self.i18n.get("dialog.update.btn_open_url").to_string())
                                        } else {
                                            div()
                                        }
                                    )
                                    .child(
                                        div()
                                            .h(px(30.0))
                                            .px_4()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .bg(button_bg)
                                            .text_color(fg)
                                            .text_size(px(13.0))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(button_hover))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                            .child(self.i18n.get("dialog.ok").to_string())
                                    )
                            )
                    }
                }
            }
            DialogType::GoToLine => {
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.i18n.get("dialog.go_to_line").to_string())
                    )
                    .child(
                        div()
                            .h(px(34.0))
                            .bg(input_bg)
                            .border_1()
                            .border_color(border_color)
                            .rounded_md()
                            .px_3()
                            .flex()
                            .items_center()
                            .child(self.input.render_content(
                                "Enter line number...",
                                true,
                                self.cursor_blink_visible,
                                13.0,
                                fg,
                                caret_color,
                                selection_bg,
                            ))
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .mt_2()
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(12.5))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(button_hover))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.cancel").to_string())
                            )
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(accent)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.confirm(cx)))
                                    .child(self.i18n.get("dialog.ok").to_string())
                            )
                    )
            }
            DialogType::FuzzyFinder => self.render_fuzzy_finder(cx),
            DialogType::ProjectSearch => self.render_project_search(cx),
            DialogType::OpenFile | DialogType::SaveAs => {
                let title = if matches!(self.dialog_type, DialogType::OpenFile) {
                    self.i18n.get("dialog.open_file")
                } else {
                    self.i18n.get("dialog.save_as")
                };

                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_string())
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(with_alpha(led_color_to_gpui(theme.editor.foreground), 0.6))
                            .child(self.current_dir.to_string_lossy().into_owned())
                    )
                    .child(
                        div()
                            .flex_grow()
                            .min_h(px(200.0))
                            .max_h(px(260.0))
                            .overflow_hidden()
                            .bg(input_bg)
                            .border_1()
                            .border_color(border_color)
                            .rounded_md()
                            .children(self.files.iter().enumerate().map(|(idx, entry)| {
                                let is_selected = idx == self.selected_idx;
                                div()
                                    .h(px(24.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px_2()
                                    .text_size(px(12.0))
                                    .rounded_sm()
                                    .bg(if is_selected { led_color_to_gpui(theme.editor.selection) } else { hsla(0.,0.,0.,0.).into() })
                                    .child(div().child(format!("{}{}", entry.name, if entry.is_dir { "/" } else { "" })))
                                    .child(div().text_color(with_alpha(led_color_to_gpui(theme.editor.foreground), 0.5)).child(if entry.is_dir { "--".to_string() } else { self.format_size(entry.size) }))
                            }))
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .mt_1()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .child(self.i18n.get("dialog.file_browser.filename").to_string())
                            )
                            .child(
                                div()
                                    .flex_grow()
                                    .h(px(28.0))
                                    .bg(input_bg)
                                    .border_1()
                                    .border_color(border_color)
                                    .rounded_md()
                                    .px_2()
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.0))
                                    .child(self.input.render_content(
                                        "",
                                        true,
                                        self.cursor_blink_visible,
                                        12.0,
                                        fg,
                                        caret_color,
                                        selection_bg,
                                    ))
                            )
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .mt_2()
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(12.5))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(button_hover))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.cancel").to_string())
                            )
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(accent)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.confirm(cx)))
                                    .child(self.i18n.get("dialog.ok").to_string())
                            )
                    )
            }
            DialogType::UnsavedChanges { filename, intent: _ } => {
                let button_idx = self.button_idx;
                div()
                    .flex()
                    .flex_col()
                    .gap_3p5()
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.i18n.get("dialog.unsaved_changes_title").to_string())
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(with_alpha(led_color_to_gpui(theme.editor.foreground), 0.8))
                            .child(self.i18n.get("dialog.unsaved_changes").replace("{filename}", filename))
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .mt_3()
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_3p5()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(if button_idx == 0 { accent } else { button_bg })
                                    .text_color(if button_idx == 0 { gpui::rgb(0xffffff) } else { fg })
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .border_2()
                                    .border_color(if button_idx == 0 { gpui::rgb(0xffffff) } else { hsla(0.,0.,0.,0.).into() })
                                    .hover(move |s| if button_idx != 0 { s.bg(button_hover) } else { s })
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        if let DialogType::UnsavedChanges { intent, .. } = &this.dialog_type {
                                            cx.emit(DialogEvent::Save(*intent));
                                        }
                                        this.close(cx);
                                    }))
                                    .child(self.i18n.get("dialog.save").to_string())
                            )
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_3p5()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(if button_idx == 1 { gpui::rgb(0xd32f2f) } else { button_bg })
                                    .text_color(if button_idx == 1 { gpui::rgb(0xffffff) } else { fg })
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .border_2()
                                    .border_color(if button_idx == 1 { gpui::rgb(0xffffff) } else { hsla(0.,0.,0.,0.).into() })
                                    .hover(move |s| if button_idx != 1 { s.bg(button_hover) } else { s })
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        if let DialogType::UnsavedChanges { intent, .. } = &this.dialog_type {
                                            cx.emit(DialogEvent::DontSave(*intent));
                                        }
                                        this.close(cx);
                                    }))
                                    .child(self.i18n.get("dialog.dont_save").to_string())
                            )
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_3p5()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_color(fg)
                                    .text_size(px(12.5))
                                    .cursor_pointer()
                                    .border_2()
                                    .border_color(if button_idx == 2 { gpui::rgb(0xffffff) } else { hsla(0.,0.,0.,0.).into() })
                                    .hover(move |s| s.bg(button_hover))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.cancel").to_string())
                            )
                    )
            }
            DialogType::ExternalChange { editor_id, filename, intent, disk_snapshot } => {
                let button_idx = self.button_idx;
                let editor_id = *editor_id;
                let disk_snapshot = *disk_snapshot;
                let intent = *intent;
                let body = match intent {
                    ExternalChangeIntent::FocusDetected => {
                        self.i18n.get("dialog.external_change_message").replace("{filename}", filename)
                    }
                    ExternalChangeIntent::SaveConflict => {
                        self.i18n.get("dialog.external_change_save_conflict").replace("{filename}", filename)
                    }
                };

                let buttons = match intent {
                    ExternalChangeIntent::FocusDetected => div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .mt_3()
                        .child(
                            div()
                                .h(px(30.0))
                                .px_3p5()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .bg(if button_idx == 0 { accent } else { button_bg })
                                .text_color(if button_idx == 0 { gpui::rgb(0xffffff) } else { fg })
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .border_2()
                                .border_color(if button_idx == 0 { gpui::rgb(0xffffff) } else { hsla(0., 0., 0., 0.).into() })
                                .hover(move |s| if button_idx != 0 { s.bg(button_hover) } else { s })
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    cx.emit(DialogEvent::ExternalReload { editor_id });
                                    this.close(cx);
                                }))
                                .child(self.i18n.get("dialog.external_change_reload").to_string()),
                        )
                        .child(
                            div()
                                .h(px(30.0))
                                .px_3p5()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .bg(button_bg)
                                .text_color(fg)
                                .text_size(px(12.5))
                                .cursor_pointer()
                                .border_2()
                                .border_color(if button_idx == 1 { gpui::rgb(0xffffff) } else { hsla(0., 0., 0., 0.).into() })
                                .hover(move |s| s.bg(button_hover))
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    cx.emit(DialogEvent::ExternalKeepLocal { editor_id, disk_snapshot });
                                    this.close(cx);
                                }))
                                .child(self.i18n.get("dialog.external_change_keep").to_string()),
                        ),
                    ExternalChangeIntent::SaveConflict => div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .mt_3()
                        .child(
                            div()
                                .h(px(30.0))
                                .px_3p5()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .bg(if button_idx == 0 { gpui::rgb(0xd32f2f) } else { button_bg })
                                .text_color(if button_idx == 0 { gpui::rgb(0xffffff) } else { fg })
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .border_2()
                                .border_color(if button_idx == 0 { gpui::rgb(0xffffff) } else { hsla(0., 0., 0., 0.).into() })
                                .hover(move |s| if button_idx != 0 { s.bg(button_hover) } else { s })
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    cx.emit(DialogEvent::ExternalOverwrite { editor_id });
                                    this.close(cx);
                                }))
                                .child(self.i18n.get("dialog.external_change_overwrite").to_string()),
                        )
                        .child(
                            div()
                                .h(px(30.0))
                                .px_3p5()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .bg(if button_idx == 1 { accent } else { button_bg })
                                .text_color(if button_idx == 1 { gpui::rgb(0xffffff) } else { fg })
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .border_2()
                                .border_color(if button_idx == 1 { gpui::rgb(0xffffff) } else { hsla(0., 0., 0., 0.).into() })
                                .hover(move |s| if button_idx != 1 { s.bg(button_hover) } else { s })
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    cx.emit(DialogEvent::ExternalReload { editor_id });
                                    this.close(cx);
                                }))
                                .child(self.i18n.get("dialog.external_change_reload").to_string()),
                        )
                        .child(
                            div()
                                .h(px(30.0))
                                .px_3p5()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_md()
                                .bg(button_bg)
                                .text_color(fg)
                                .text_size(px(12.5))
                                .cursor_pointer()
                                .border_2()
                                .border_color(if button_idx == 2 { gpui::rgb(0xffffff) } else { hsla(0., 0., 0., 0.).into() })
                                .hover(move |s| s.bg(button_hover))
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                .child(self.i18n.get("dialog.cancel").to_string()),
                        ),
                };

                div()
                    .flex()
                    .flex_col()
                    .gap_3p5()
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.i18n.get("dialog.external_change_title").to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(with_alpha(led_color_to_gpui(theme.editor.foreground), 0.8))
                            .child(body),
                    )
                    .child(buttons)
            }
            DialogType::Message { title, message } => {
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.clone())
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .child(message.clone())
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .mt_2()
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(accent)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(12.5))
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.ok").to_string())
                            )
                    )
            }
            DialogType::Settings => {
                let themes = zee_core::theme::Theme::load_all();
                let is_default = zee_core::theme::is_default_theme(&workspace.config.theme);
                let current_theme_name = if is_default {
                    "OS Default".to_string()
                } else {
                    workspace.theme.meta.name.clone()
                };
                let is_theme_open = self.settings_dropdown == Some(SettingsDropdown::Theme);
                let is_font_open = self.settings_dropdown == Some(SettingsDropdown::Font);
                let is_language_open = self.settings_dropdown == Some(SettingsDropdown::Language);
                let is_startup_window_open = self.settings_dropdown == Some(SettingsDropdown::StartupWindow);
                let is_startup_folder_open = self.settings_dropdown == Some(SettingsDropdown::StartupFolder);

                let current_lang_id = if workspace.config.language.is_empty() {
                    "auto"
                } else {
                    workspace.config.language.as_str()
                };
                let current_lang_name = if current_lang_id == "auto" {
                    self.i18n.get("dialog.settings.language_auto").to_string()
                } else {
                    zee_core::i18n::I18n::all_available_languages()
                        .into_iter()
                        .find(|l| l.id == current_lang_id)
                        .map(|l| l.name)
                        .unwrap_or_else(|| current_lang_id.to_string())
                };

                let sys_default_font = self.i18n.get("dialog.settings.font_system_default").to_string();
                let current_font_label = match &workspace.config.font_family {
                    Some(f) if !f.is_empty() => f.clone(),
                    _ => sys_default_font.clone(),
                };

                let mut font_options: Vec<(Option<String>, String)> = vec![
                    (None, sys_default_font),
                    (Some("Menlo".to_string()), "Menlo".to_string()),
                    (Some("SF Mono".to_string()), "SF Mono".to_string()),
                    (Some("Monaco".to_string()), "Monaco".to_string()),
                    (Some("Fira Code".to_string()), "Fira Code".to_string()),
                    (Some("JetBrains Mono".to_string()), "JetBrains Mono".to_string()),
                    (Some("Cascadia Code".to_string()), "Cascadia Code".to_string()),
                    (Some("Consolas".to_string()), "Consolas".to_string()),
                    (Some("Courier New".to_string()), "Courier New".to_string()),
                    (Some("Inconsolata".to_string()), "Inconsolata".to_string()),
                    (Some("Source Code Pro".to_string()), "Source Code Pro".to_string()),
                    (Some("Hack".to_string()), "Hack".to_string()),
                    (Some("Ubuntu Mono".to_string()), "Ubuntu Mono".to_string()),
                ];
                if let Some(ref cf) = workspace.config.font_family {
                    if !cf.is_empty() && !font_options.iter().any(|(opt, _)| opt.as_deref() == Some(cf.as_str())) {
                        font_options.push((Some(cf.clone()), format!("Custom ({})", cf)));
                    }
                }

                let font_size = workspace.config.font_size;
                let line_height = workspace.config.line_height;
                let ui_font_size = workspace.config.ui_font_size;
                let tab_size = workspace.config.tab_size;
                let expand_tab = workspace.config.expand_tab;
                let line_numbers = workspace.config.line_numbers;
                let word_wrap = workspace.config.word_wrap;
                let show_whitespace = workspace.config.show_whitespace;
                let auto_close_brackets = workspace.config.auto_close_brackets;
                let trim_trailing_whitespace = workspace.config.trim_trailing_whitespace;
                let ensure_final_newline = workspace.config.ensure_final_newline;
                let sidebar_visible = workspace.sidebar_visible;
                let sidebar_position = workspace.config.sidebar_position.clone();
                let startup_window = zee_core::config::normalize_startup_window(&workspace.config.startup_window);
                let startup_folder = zee_core::config::normalize_startup_folder(&workspace.config.startup_folder);
                let current_startup_window_label = if startup_window == "new" {
                    self.i18n.get("dialog.settings.startup_window_new").to_string()
                } else {
                    self.i18n.get("dialog.settings.startup_window_previous").to_string()
                };
                let current_startup_folder_label = if startup_folder == "home" {
                    self.i18n.get("dialog.settings.startup_folder_home").to_string()
                } else {
                    self.i18n.get("dialog.settings.startup_folder_previous").to_string()
                };
                let startup_window_options: Vec<(&'static str, String)> = vec![
                    ("new", self.i18n.get("dialog.settings.startup_window_new").to_string()),
                    ("previous", self.i18n.get("dialog.settings.startup_window_previous").to_string()),
                ];
                let startup_folder_options: Vec<(&'static str, String)> = vec![
                    ("previous", self.i18n.get("dialog.settings.startup_folder_previous").to_string()),
                    ("home", self.i18n.get("dialog.settings.startup_folder_home").to_string()),
                ];
                let include_prerelease = workspace.config.include_prerelease;

                let chip_bg = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.08);
                let chip_active_bg = with_alpha(accent, 0.25);
                let chip_border = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.35);
                let dropdown_bg = led_color_to_gpui(theme.ui.panel_bg);

                div()
                    .flex()
                    .flex_col()
                    .gap_3p5()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                        if this.settings_dropdown.is_some() {
                            this.settings_dropdown = None;
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.i18n.get("dialog.settings.title").to_string())
                            )
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(with_alpha(fg, 0.6))
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.8))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child("✕")
                            )
                    )
                    // Theme, Language, and Font Family grouped in a single 3-column row
                    // matching the 3-column Steppers row directly below to save vertical space.
                    .child(
                        div()
                            .id("settings-top-dropdowns-row")
                            .flex()
                            .gap_3()
                            // Theme dropdown column
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(with_alpha(fg, 0.75))
                                            .child(self.i18n.get("dialog.settings.theme").to_string())
                                    )
                                    // Anchor container for trigger and floating popup
                                    .child(
                                        div()
                                            .relative()
                                            .w_full()
                                            .child(
                                                // Dropdown trigger button
                                                div()
                                                    .h(px(32.0))
                                                    .w_full()
                                                    .px_2p5()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_1p5()
                                                    .rounded_md()
                                                    .border_1()
                                                    .border_color(if is_theme_open { accent } else { chip_border })
                                                    .bg(input_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.settings_dropdown = if this.settings_dropdown == Some(SettingsDropdown::Theme) {
                                                            None
                                                        } else {
                                                            Some(SettingsDropdown::Theme)
                                                        };
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .child(current_theme_name.clone())
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .text_size(px(11.0))
                                                            .text_color(with_alpha(fg, 0.6))
                                                            .child(if is_theme_open { "▲" } else { "▼" })
                                                    )
                                            )
                                            // Floating dropdown popup
                                            .children(if is_theme_open {
                                                Some(
                                                    deferred(
                                                        div()
                                                            .id("settings-theme-dropdown-list")
                                                            .occlude()
                                                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
                                                            .absolute()
                                                            .top(px(36.0))
                                                            .left_0()
                                                            .right_0()
                                                            .w_full()
                                                            .max_h(px(200.0))
                                                            .overflow_y_scroll()
                                                            .rounded_md()
                                                            .border_1()
                                                            .border_color(accent)
                                                            .bg(dropdown_bg)
                                                            .shadow_2xl()
                                                            .p_1()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_0p5()
                                                            .children(themes.into_iter().map(|t| {
                                                                let display_label = if zee_core::theme::is_default_theme(&t.meta.name) {
                                                                    "OS Default".to_string()
                                                                } else {
                                                                    t.meta.name.clone()
                                                                };
                                                                let is_active = zee_core::theme::is_same_theme(&display_label, &current_theme_name);
                                                                let t_name = display_label;
                                                                let is_default_choice = zee_core::theme::is_default_theme(&t_name);
                                                                let t_slug = if is_default_choice {
                                                                    "os-default".to_string()
                                                                } else {
                                                                    t_name.to_lowercase().replace(' ', "-")
                                                                };

                                                                div()
                                                                    .h(px(28.0))
                                                                    .px_2p5()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .gap_1p5()
                                                                    .rounded_sm()
                                                                    .bg(if is_active { with_alpha(accent, 0.22) } else { hsla(0.,0.,0.,0.).into() })
                                                                    .cursor_pointer()
                                                                    .hover(|s| s.bg(with_alpha(fg, 0.12)))
                                                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                                                                        cx.stop_propagation();
                                                                        let theme_to_apply = if is_default_choice {
                                                                            crate::app::resolve_theme(
                                                                                &zee_core::config::Config { theme: "os-default".to_string(), ..Default::default() },
                                                                                window.appearance(),
                                                                            )
                                                                        } else {
                                                                            zee_core::theme::Theme::find_by_name(&t_slug).unwrap_or_default()
                                                                        };
                                                                        this.workspace.update(cx, |w, cx| {
                                                                            w.theme = theme_to_apply;
                                                                            w.config.theme = t_slug.clone();
                                                                            let _ = zee_core::config::Config::write_key("theme", &t_slug);
                                                                            cx.notify();
                                                                        });
                                                                        this.settings_dropdown = None;
                                                                        cx.notify();
                                                                    }))
                                                                    .child(
                                                                        div()
                                                                            .min_w_0()
                                                                            .overflow_hidden()
                                                                            .whitespace_nowrap()
                                                                            .text_size(px(12.0))
                                                                            .font_weight(if is_active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                                                            .child(t_name)
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .flex_shrink_0()
                                                                            .text_size(px(11.0))
                                                                            .text_color(accent)
                                                                            .child(if is_active { "✓" } else { "" })
                                                                    )
                                                            }))
                                                    ).priority(100)
                                                )
                                            } else {
                                                None
                                            })
                                    )
                            )
                            // Language dropdown column
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(with_alpha(fg, 0.75))
                                            .child(self.i18n.get("dialog.settings.language").to_string())
                                    )
                                    // Anchor container for trigger and floating popup
                                    .child(
                                        div()
                                            .relative()
                                            .w_full()
                                            .child(
                                                // Dropdown trigger button
                                                div()
                                                    .h(px(32.0))
                                                    .w_full()
                                                    .px_2p5()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_1p5()
                                                    .rounded_md()
                                                    .border_1()
                                                    .border_color(if is_language_open { accent } else { chip_border })
                                                    .bg(input_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.settings_dropdown = if this.settings_dropdown == Some(SettingsDropdown::Language) {
                                                            None
                                                        } else {
                                                            Some(SettingsDropdown::Language)
                                                        };
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .child(current_lang_name.clone())
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .text_size(px(11.0))
                                                            .text_color(with_alpha(fg, 0.6))
                                                            .child(if is_language_open { "▲" } else { "▼" })
                                                    )
                                            )
                                            // Floating dropdown popup
                                            .children(if is_language_open {
                                                Some(
                                                    deferred(
                                                        div()
                                                            .id("settings-language-dropdown-list")
                                                            .occlude()
                                                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
                                                            .absolute()
                                                            .top(px(36.0))
                                                            .left_0()
                                                            .right_0()
                                                            .w_full()
                                                            .max_h(px(200.0))
                                                            .overflow_y_scroll()
                                                            .rounded_md()
                                                            .border_1()
                                                            .border_color(accent)
                                                            .bg(dropdown_bg)
                                                            .shadow_2xl()
                                                            .p_1()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_0p5()
                                                            .children(zee_core::i18n::I18n::all_available_languages().into_iter().map(|lang| {
                                                                let is_active = if lang.id == "auto" {
                                                                    current_lang_id == "auto"
                                                                } else {
                                                                    current_lang_id == lang.id
                                                                };
                                                                let label = if lang.id == "auto" {
                                                                    self.i18n.get("dialog.settings.language_auto").to_string()
                                                                } else {
                                                                    lang.name
                                                                };
                                                                let l_id = lang.id;

                                                                div()
                                                                    .h(px(28.0))
                                                                    .px_2p5()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .gap_1p5()
                                                                    .rounded_sm()
                                                                    .bg(if is_active { with_alpha(accent, 0.22) } else { hsla(0.,0.,0.,0.).into() })
                                                                    .cursor_pointer()
                                                                    .hover(|s| s.bg(with_alpha(fg, 0.12)))
                                                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                                        cx.stop_propagation();
                                                                        let l_id_clone = l_id.clone();
                                                                        this.workspace.update(cx, |w, cx| {
                                                                            w.config.language = l_id_clone.clone();
                                                                            let _ = zee_core::config::Config::write_key("language", &l_id_clone);
                                                                            cx.notify();
                                                                        });
                                                                        this.i18n = zee_core::i18n::I18n::load(&l_id);
                                                                        this.settings_dropdown = None;
                                                                        cx.notify();
                                                                    }))
                                                                    .child(
                                                                        div()
                                                                            .min_w_0()
                                                                            .overflow_hidden()
                                                                            .whitespace_nowrap()
                                                                            .text_size(px(12.0))
                                                                            .font_weight(if is_active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                                                            .child(label)
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .flex_shrink_0()
                                                                            .text_size(px(11.0))
                                                                            .text_color(accent)
                                                                            .child(if is_active { "✓" } else { "" })
                                                                    )
                                                            }))
                                                    ).priority(100)
                                                )
                                            } else {
                                                None
                                            })
                                    )
                            )
                            // Font Family dropdown column
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(with_alpha(fg, 0.75))
                                            .child(self.i18n.get("dialog.settings.font_family").to_string())
                                    )
                                    // Anchor container for trigger and floating popup
                                    .child(
                                        div()
                                            .relative()
                                            .w_full()
                                            .child(
                                                // Dropdown trigger button
                                                div()
                                                    .h(px(32.0))
                                                    .w_full()
                                                    .px_2p5()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_1p5()
                                                    .rounded_md()
                                                    .border_1()
                                                    .border_color(if is_font_open { accent } else { chip_border })
                                                    .bg(input_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.settings_dropdown = if this.settings_dropdown == Some(SettingsDropdown::Font) {
                                                            None
                                                        } else {
                                                            Some(SettingsDropdown::Font)
                                                        };
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .child(current_font_label)
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .text_size(px(11.0))
                                                            .text_color(with_alpha(fg, 0.6))
                                                            .child(if is_font_open { "▲" } else { "▼" })
                                                    )
                                            )
                                            // Floating dropdown popup
                                            .children(if is_font_open {
                                                Some(
                                                    deferred(
                                                        div()
                                                            .id("settings-font-dropdown-list")
                                                            .occlude()
                                                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
                                                            .absolute()
                                                            .top(px(36.0))
                                                            .left_0()
                                                            .right_0()
                                                            .w_full()
                                                            .max_h(px(200.0))
                                                            .overflow_y_scroll()
                                                            .rounded_md()
                                                            .border_1()
                                                            .border_color(accent)
                                                            .bg(dropdown_bg)
                                                            .shadow_2xl()
                                                            .p_1()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_0p5()
                                                            .children(font_options.into_iter().map(|(font_opt, label)| {
                                                                let is_active = match (&font_opt, &workspace.config.font_family) {
                                                                    (None, None) => true,
                                                                    (Some(a), Some(b)) => a == b,
                                                                    _ => false,
                                                                };
                                                                let font_val = font_opt.clone();

                                                                div()
                                                                    .h(px(28.0))
                                                                    .px_2p5()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .gap_1p5()
                                                                    .rounded_sm()
                                                                    .bg(if is_active { with_alpha(accent, 0.22) } else { hsla(0.,0.,0.,0.).into() })
                                                                    .cursor_pointer()
                                                                    .hover(|s| s.bg(with_alpha(fg, 0.12)))
                                                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                                        cx.stop_propagation();
                                                                        this.workspace.update(cx, |w, cx| {
                                                                            w.config.font_family = font_val.clone();
                                                                            let _ = zee_core::config::Config::write_key("font_family", font_val.as_deref().unwrap_or(""));
                                                                            cx.notify();
                                                                        });
                                                                        this.settings_dropdown = None;
                                                                        cx.notify();
                                                                    }))
                                                                    .child(
                                                                        div()
                                                                            .min_w_0()
                                                                            .overflow_hidden()
                                                                            .whitespace_nowrap()
                                                                            .text_size(px(12.0))
                                                                            .font_weight(if is_active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                                                            .child(label)
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .flex_shrink_0()
                                                                            .text_size(px(11.0))
                                                                            .text_color(accent)
                                                                            .child(if is_active { "✓" } else { "" })
                                                                    )
                                                            }))
                                                    ).priority(100)
                                                )
                                            } else {
                                                None
                                            })
                                    )
                            )
                    )
                    // Steppers (Font Size, Line Height, UI Size)
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            // Font Size
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(with_alpha(fg, 0.75))
                                            .child(self.i18n.get("dialog.settings.font_size").to_string())
                                    )
                                    .child(
                                        div()
                                            .h(px(30.0))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .rounded_md()
                                            .bg(input_bg)
                                            .border_1()
                                            .border_color(chip_border)
                                            .child(
                                                div()
                                                    .w(px(22.0))
                                                    .h(px(22.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded_sm()
                                                    .bg(chip_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.8))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        this.workspace.update(cx, |w, cx| {
                                                            let size = (w.config.font_size - 1.0).max(8.0);
                                                            w.config.font_size = size;
                                                            w.config.line_height = (size * 1.55).round();
                                                            let _ = zee_core::config::Config::write_key("font_size", &format!("{:.1}", size));
                                                            let _ = zee_core::config::Config::write_key("line_height", &format!("{:.1}", w.config.line_height));
                                                            cx.notify();
                                                        });
                                                        cx.notify();
                                                    }))
                                                    .child("-")
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!("{:.1} px", font_size))
                                            )
                                            .child(
                                                div()
                                                    .w(px(22.0))
                                                    .h(px(22.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded_sm()
                                                    .bg(chip_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.8))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        this.workspace.update(cx, |w, cx| {
                                                            let size = (w.config.font_size + 1.0).min(48.0);
                                                            w.config.font_size = size;
                                                            w.config.line_height = (size * 1.55).round();
                                                            let _ = zee_core::config::Config::write_key("font_size", &format!("{:.1}", size));
                                                            let _ = zee_core::config::Config::write_key("line_height", &format!("{:.1}", w.config.line_height));
                                                            cx.notify();
                                                        });
                                                        cx.notify();
                                                    }))
                                                    .child("+")
                                            )
                                    )
                            )
                            // Line Height
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(with_alpha(fg, 0.75))
                                            .child(self.i18n.get("dialog.settings.line_height").to_string())
                                    )
                                    .child(
                                        div()
                                            .h(px(30.0))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .rounded_md()
                                            .bg(input_bg)
                                            .border_1()
                                            .border_color(chip_border)
                                            .child(
                                                div()
                                                    .w(px(22.0))
                                                    .h(px(22.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded_sm()
                                                    .bg(chip_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.8))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        this.workspace.update(cx, |w, cx| {
                                                            let lh = (w.config.line_height - 1.0).max(12.0);
                                                            w.config.line_height = lh;
                                                            let _ = zee_core::config::Config::write_key("line_height", &format!("{:.1}", lh));
                                                            cx.notify();
                                                        });
                                                        cx.notify();
                                                    }))
                                                    .child("-")
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!("{:.1} px", line_height))
                                            )
                                            .child(
                                                div()
                                                    .w(px(22.0))
                                                    .h(px(22.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded_sm()
                                                    .bg(chip_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.8))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        this.workspace.update(cx, |w, cx| {
                                                            let lh = (w.config.line_height + 1.0).min(72.0);
                                                            w.config.line_height = lh;
                                                            let _ = zee_core::config::Config::write_key("line_height", &format!("{:.1}", lh));
                                                            cx.notify();
                                                        });
                                                        cx.notify();
                                                    }))
                                                    .child("+")
                                            )
                                    )
                            )
                            // UI Size
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(with_alpha(fg, 0.75))
                                            .child(self.i18n.get("dialog.settings.ui_font_size").to_string())
                                    )
                                    .child(
                                        div()
                                            .h(px(30.0))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .rounded_md()
                                            .bg(input_bg)
                                            .border_1()
                                            .border_color(chip_border)
                                            .child(
                                                div()
                                                    .w(px(22.0))
                                                    .h(px(22.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded_sm()
                                                    .bg(chip_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.8))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        this.workspace.update(cx, |w, cx| {
                                                            let size = (w.config.ui_font_size - 1.0).max(10.0);
                                                            w.config.ui_font_size = size;
                                                            let _ = zee_core::config::Config::write_key("ui_font_size", &format!("{:.1}", size));
                                                            cx.notify();
                                                        });
                                                        cx.notify();
                                                    }))
                                                    .child("-")
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!("{:.1} px", ui_font_size))
                                            )
                                            .child(
                                                div()
                                                    .w(px(22.0))
                                                    .h(px(22.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded_sm()
                                                    .bg(chip_bg)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.8))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        this.workspace.update(cx, |w, cx| {
                                                            let size = (w.config.ui_font_size + 1.0).min(24.0);
                                                            w.config.ui_font_size = size;
                                                            let _ = zee_core::config::Config::write_key("ui_font_size", &format!("{:.1}", size));
                                                            cx.notify();
                                                        });
                                                        cx.notify();
                                                    }))
                                                    .child("+")
                                            )
                                    )
                            )
                    )
                    // Tab Width & Toggles Row
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pt_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(with_alpha(fg, 0.75))
                                            .child(format!("{}:", self.i18n.get("dialog.settings.tab_size")))
                                    )
                                    .children(vec![2, 4, 8].into_iter().map(|ts| {
                                        let is_active = tab_size == ts;
                                        let bg_c = if is_active { chip_active_bg } else { chip_bg };
                                        let border_c = if is_active { accent } else { chip_border };
                                        div()
                                            .h(px(24.0))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(border_c)
                                            .bg(bg_c)
                                            .text_size(px(11.5))
                                            .font_weight(if is_active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.85))
                                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                this.workspace.update(cx, |w, cx| {
                                                    w.config.tab_size = ts;
                                                    let _ = zee_core::config::Config::write_key("tab_size", &ts.to_string());
                                                    cx.notify();
                                                });
                                                cx.notify();
                                            }))
                                            .child(ts.to_string())
                                    }))
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    // Expand tab toggle
                                    .child(
                                        div()
                                            .h(px(24.0))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(if expand_tab { accent } else { chip_border })
                                            .bg(if expand_tab { chip_active_bg } else { chip_bg })
                                            .text_size(px(11.0))
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.85))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                this.workspace.update(cx, |w, cx| {
                                                    w.config.expand_tab = !w.config.expand_tab;
                                                    let _ = zee_core::config::Config::write_key("expand_tab", if w.config.expand_tab { "true" } else { "false" });
                                                    cx.notify();
                                                });
                                                cx.notify();
                                            }))
                                            .child(if expand_tab { "✓ Spaces" } else { "Tabs" })
                                    )
                                    // Line Numbers toggle
                                    .child(
                                        div()
                                            .h(px(24.0))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(if line_numbers { accent } else { chip_border })
                                            .bg(if line_numbers { chip_active_bg } else { chip_bg })
                                            .text_size(px(11.0))
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.85))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                this.workspace.update(cx, |w, cx| {
                                                    w.config.line_numbers = !w.config.line_numbers;
                                                    let _ = zee_core::config::Config::write_key("line_numbers", if w.config.line_numbers { "true" } else { "false" });
                                                    cx.notify();
                                                });
                                                cx.notify();
                                            }))
                                            .child(if line_numbers { "✓ Lines" } else { "Lines" })
                                    )
                                     // Word Wrap toggle
                                    .child(
                                        div()
                                            .h(px(24.0))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(if word_wrap { accent } else { chip_border })
                                            .bg(if word_wrap { chip_active_bg } else { chip_bg })
                                            .text_size(px(11.0))
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.85))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                this.workspace.update(cx, |w, cx| {
                                                    w.config.word_wrap = !w.config.word_wrap;
                                                    let _ = zee_core::config::Config::write_key("word_wrap", if w.config.word_wrap { "true" } else { "false" });
                                                    cx.notify();
                                                });
                                                cx.notify();
                                            }))
                                            .child(if word_wrap { "✓ Wrap" } else { "Wrap" })
                                     )
                                     // Show Whitespace toggle
                                     .child(
                                         div()
                                             .h(px(24.0))
                                             .px_2()
                                             .flex()
                                             .items_center()
                                             .rounded_md()
                                             .border_1()
                                             .border_color(if show_whitespace { accent } else { chip_border })
                                             .bg(if show_whitespace { chip_active_bg } else { chip_bg })
                                             .text_size(px(11.0))
                                             .cursor_pointer()
                                             .hover(|s| s.opacity(0.85))
                                             .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                 this.workspace.update(cx, |w, cx| {
                                                     w.config.show_whitespace = !w.config.show_whitespace;
                                                     let _ = zee_core::config::Config::write_key("show_whitespace", if w.config.show_whitespace { "true" } else { "false" });
                                                     cx.notify();
                                                 });
                                                 cx.notify();
                                             }))
                                             .child(if show_whitespace { "✓ WS" } else { "WS" })
                                     )
                                     // Auto-Close Brackets toggle
                                     .child(
                                         div()
                                             .h(px(24.0))
                                             .px_2()
                                             .flex()
                                             .items_center()
                                             .rounded_md()
                                             .border_1()
                                             .border_color(if auto_close_brackets { accent } else { chip_border })
                                             .bg(if auto_close_brackets { chip_active_bg } else { chip_bg })
                                             .text_size(px(11.0))
                                             .cursor_pointer()
                                             .hover(|s| s.opacity(0.85))
                                             .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                 this.workspace.update(cx, |w, cx| {
                                                     w.config.auto_close_brackets = !w.config.auto_close_brackets;
                                                     let _ = zee_core::config::Config::write_key("auto_close_brackets", if w.config.auto_close_brackets { "true" } else { "false" });
                                                     cx.notify();
                                                 });
                                                 cx.notify();
                                             }))
                                             .child(if auto_close_brackets { "✓ ()" } else { "()" })
                                     )
                             )
                     )
                     // Side Panel Row (Hidden / Left / Right)
                     .child(
                         div()
                             .flex()
                             .items_center()
                             .justify_between()
                             .pt_0p5()
                             .child(
                                 div()
                                     .text_size(px(11.5))
                                     .font_weight(FontWeight::MEDIUM)
                                     .text_color(with_alpha(fg, 0.75))
                                     .child(format!("{}:", self.i18n.get("dialog.settings.sidebar_position")))
                             )
                             .child(
                                 div()
                                     .flex()
                                     .items_center()
                                     .gap_1p5()
                                     .child({
                                         let is_hidden = !sidebar_visible;
                                         div()
                                             .h(px(24.0))
                                             .px_3()
                                             .flex()
                                             .items_center()
                                             .justify_center()
                                             .rounded_md()
                                             .border_1()
                                             .border_color(if is_hidden { accent } else { chip_border })
                                             .bg(if is_hidden { chip_active_bg } else { chip_bg })
                                             .text_size(px(11.5))
                                             .font_weight(if is_hidden { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                             .cursor_pointer()
                                             .hover(|s| s.opacity(0.85))
                                             .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                 this.workspace.update(cx, |w, cx| {
                                                     w.sidebar_visible = false;
                                                     w.config.sidebar = false;
                                                     let _ = zee_core::config::Config::write_key("sidebar", "false");
                                                     cx.notify();
                                                 });
                                                 cx.notify();
                                             }))
                                             .child(self.i18n.get("dialog.settings.sidebar_hidden").to_string())
                                     })
                                     .child({
                                         let is_left = sidebar_visible && sidebar_position == "left";
                                         div()
                                             .h(px(24.0))
                                             .px_3()
                                             .flex()
                                             .items_center()
                                             .justify_center()
                                             .rounded_md()
                                             .border_1()
                                             .border_color(if is_left { accent } else { chip_border })
                                             .bg(if is_left { chip_active_bg } else { chip_bg })
                                             .text_size(px(11.5))
                                             .font_weight(if is_left { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                             .cursor_pointer()
                                             .hover(|s| s.opacity(0.85))
                                             .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                 this.workspace.update(cx, |w, cx| {
                                                     w.sidebar_visible = true;
                                                     w.config.sidebar = true;
                                                     w.config.sidebar_position = "left".to_string();
                                                     let _ = zee_core::config::Config::write_key("sidebar", "true");
                                                     let _ = zee_core::config::Config::write_key("sidebar_position", "left");
                                                     cx.notify();
                                                 });
                                                 cx.notify();
                                             }))
                                             .child(self.i18n.get("dialog.settings.sidebar_left").to_string())
                                     })
                                     .child({
                                         let is_right = sidebar_visible && sidebar_position != "left";
                                         div()
                                             .h(px(24.0))
                                             .px_3()
                                             .flex()
                                             .items_center()
                                             .justify_center()
                                             .rounded_md()
                                             .border_1()
                                             .border_color(if is_right { accent } else { chip_border })
                                             .bg(if is_right { chip_active_bg } else { chip_bg })
                                             .text_size(px(11.5))
                                             .font_weight(if is_right { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                             .cursor_pointer()
                                             .hover(|s| s.opacity(0.85))
                                             .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                 this.workspace.update(cx, |w, cx| {
                                                     w.sidebar_visible = true;
                                                     w.config.sidebar = true;
                                                     w.config.sidebar_position = "right".to_string();
                                                     let _ = zee_core::config::Config::write_key("sidebar", "true");
                                                     let _ = zee_core::config::Config::write_key("sidebar_position", "right");
                                                     cx.notify();
                                                 });
                                                 cx.notify();
                                             }))
                                             .child(self.i18n.get("dialog.settings.sidebar_right").to_string())
                                     })
                             )
                     )
                     // Startup Window & Startup Folder grouped in one compact 2-column dropdown row
                     .child(
                         div()
                             .id("settings-startup-dropdowns-row")
                             .flex()
                             .gap_3()
                             // Startup Window dropdown column
                             .child(
                                 div()
                                     .relative()
                                     .flex_1()
                                     .min_w_0()
                                     .flex()
                                     .flex_col()
                                     .gap_1()
                                     .child(
                                         div()
                                             .text_size(px(11.5))
                                             .font_weight(FontWeight::MEDIUM)
                                             .text_color(with_alpha(fg, 0.75))
                                             .child(self.i18n.get("dialog.settings.startup_window").to_string())
                                     )
                                     .child(
                                         div()
                                             .relative()
                                             .w_full()
                                             .child(
                                                 div()
                                                     .h(px(30.0))
                                                     .w_full()
                                                     .px_2p5()
                                                     .flex()
                                                     .items_center()
                                                     .justify_between()
                                                     .gap_1p5()
                                                     .rounded_md()
                                                     .border_1()
                                                     .border_color(if is_startup_window_open { accent } else { chip_border })
                                                     .bg(input_bg)
                                                     .cursor_pointer()
                                                     .hover(|s| s.opacity(0.9))
                                                     .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                         cx.stop_propagation();
                                                         this.settings_dropdown = if this.settings_dropdown == Some(SettingsDropdown::StartupWindow) {
                                                             None
                                                         } else {
                                                             Some(SettingsDropdown::StartupWindow)
                                                         };
                                                         cx.notify();
                                                     }))
                                                     .child(
                                                         div()
                                                             .min_w_0()
                                                             .overflow_hidden()
                                                             .whitespace_nowrap()
                                                             .text_size(px(12.0))
                                                             .font_weight(FontWeight::MEDIUM)
                                                             .child(current_startup_window_label)
                                                     )
                                                     .child(
                                                         div()
                                                             .flex_shrink_0()
                                                             .text_size(px(11.0))
                                                             .text_color(with_alpha(fg, 0.6))
                                                             .child(if is_startup_window_open { "▲" } else { "▼" })
                                                     )
                                             )
                                             .children(if is_startup_window_open {
                                                 Some(
                                                     deferred(
                                                         div()
                                                             .id("settings-startup-window-dropdown-list")
                                                             .occlude()
                                                             .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
                                                             .absolute()
                                                             .top(px(34.0))
                                                             .left_0()
                                                             .right_0()
                                                             .w_full()
                                                             .rounded_md()
                                                             .border_1()
                                                             .border_color(accent)
                                                             .bg(dropdown_bg)
                                                             .shadow_2xl()
                                                             .p_1()
                                                             .flex()
                                                             .flex_col()
                                                             .gap_0p5()
                                                             .children(startup_window_options.into_iter().map(|(opt_val, label)| {
                                                                 let is_active = startup_window == opt_val;
                                                                 div()
                                                                     .h(px(28.0))
                                                                     .px_2p5()
                                                                     .flex()
                                                                     .items_center()
                                                                     .justify_between()
                                                                     .gap_1p5()
                                                                     .rounded_sm()
                                                                     .bg(if is_active { with_alpha(accent, 0.22) } else { hsla(0., 0., 0., 0.).into() })
                                                                     .cursor_pointer()
                                                                     .hover(|s| s.bg(with_alpha(fg, 0.12)))
                                                                     .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                                         cx.stop_propagation();
                                                                         this.workspace.update(cx, |w, cx| {
                                                                             w.config.startup_window = opt_val.to_string();
                                                                             let _ = zee_core::config::Config::write_key("startup_window", opt_val);
                                                                             cx.notify();
                                                                         });
                                                                         this.settings_dropdown = None;
                                                                         cx.notify();
                                                                     }))
                                                                     .child(
                                                                         div()
                                                                             .min_w_0()
                                                                             .overflow_hidden()
                                                                             .whitespace_nowrap()
                                                                             .text_size(px(12.0))
                                                                             .font_weight(if is_active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                                                             .child(label)
                                                                     )
                                                                     .child(
                                                                         div()
                                                                             .flex_shrink_0()
                                                                             .text_size(px(11.0))
                                                                             .text_color(accent)
                                                                             .child(if is_active { "✓" } else { "" })
                                                                     )
                                                             }))
                                                     ).priority(100)
                                                 )
                                             } else {
                                                 None
                                             })
                                     )
                             )
                             // Startup Folder dropdown column
                             .child(
                                 div()
                                     .relative()
                                     .flex_1()
                                     .min_w_0()
                                     .flex()
                                     .flex_col()
                                     .gap_1()
                                     .child(
                                         div()
                                             .text_size(px(11.5))
                                             .font_weight(FontWeight::MEDIUM)
                                             .text_color(with_alpha(fg, 0.75))
                                             .child(self.i18n.get("dialog.settings.startup_folder").to_string())
                                     )
                                     .child(
                                         div()
                                             .relative()
                                             .w_full()
                                             .child(
                                                 div()
                                                     .h(px(30.0))
                                                     .w_full()
                                                     .px_2p5()
                                                     .flex()
                                                     .items_center()
                                                     .justify_between()
                                                     .gap_1p5()
                                                     .rounded_md()
                                                     .border_1()
                                                     .border_color(if is_startup_folder_open { accent } else { chip_border })
                                                     .bg(input_bg)
                                                     .cursor_pointer()
                                                     .hover(|s| s.opacity(0.9))
                                                     .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                         cx.stop_propagation();
                                                         this.settings_dropdown = if this.settings_dropdown == Some(SettingsDropdown::StartupFolder) {
                                                             None
                                                         } else {
                                                             Some(SettingsDropdown::StartupFolder)
                                                         };
                                                         cx.notify();
                                                     }))
                                                     .child(
                                                         div()
                                                             .min_w_0()
                                                             .overflow_hidden()
                                                             .whitespace_nowrap()
                                                             .text_size(px(12.0))
                                                             .font_weight(FontWeight::MEDIUM)
                                                             .child(current_startup_folder_label)
                                                     )
                                                     .child(
                                                         div()
                                                             .flex_shrink_0()
                                                             .text_size(px(11.0))
                                                             .text_color(with_alpha(fg, 0.6))
                                                             .child(if is_startup_folder_open { "▲" } else { "▼" })
                                                     )
                                             )
                                             .children(if is_startup_folder_open {
                                                 Some(
                                                     deferred(
                                                         div()
                                                             .id("settings-startup-folder-dropdown-list")
                                                             .occlude()
                                                             .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
                                                             .absolute()
                                                             .top(px(34.0))
                                                             .left_0()
                                                             .right_0()
                                                             .w_full()
                                                             .rounded_md()
                                                             .border_1()
                                                             .border_color(accent)
                                                             .bg(dropdown_bg)
                                                             .shadow_2xl()
                                                             .p_1()
                                                             .flex()
                                                             .flex_col()
                                                             .gap_0p5()
                                                             .children(startup_folder_options.into_iter().map(|(opt_val, label)| {
                                                                 let is_active = startup_folder == opt_val;
                                                                 div()
                                                                     .h(px(28.0))
                                                                     .px_2p5()
                                                                     .flex()
                                                                     .items_center()
                                                                     .justify_between()
                                                                     .gap_1p5()
                                                                     .rounded_sm()
                                                                     .bg(if is_active { with_alpha(accent, 0.22) } else { hsla(0., 0., 0., 0.).into() })
                                                                     .cursor_pointer()
                                                                     .hover(|s| s.bg(with_alpha(fg, 0.12)))
                                                                     .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                                         cx.stop_propagation();
                                                                         this.workspace.update(cx, |w, cx| {
                                                                             w.config.startup_folder = opt_val.to_string();
                                                                             let _ = zee_core::config::Config::write_key("startup_folder", opt_val);
                                                                             cx.notify();
                                                                         });
                                                                         this.settings_dropdown = None;
                                                                         cx.notify();
                                                                     }))
                                                                     .child(
                                                                         div()
                                                                             .min_w_0()
                                                                             .overflow_hidden()
                                                                             .whitespace_nowrap()
                                                                             .text_size(px(12.0))
                                                                             .font_weight(if is_active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                                                             .child(label)
                                                                     )
                                                                     .child(
                                                                         div()
                                                                             .flex_shrink_0()
                                                                             .text_size(px(11.0))
                                                                             .text_color(accent)
                                                                             .child(if is_active { "✓" } else { "" })
                                                                     )
                                                             }))
                                                     ).priority(100)
                                                 )
                                             } else {
                                                 None
                                             })
                                     )
                             )
                     )
                    // Save Formatting Toggles (opt-in; Markdown always skipped)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .pt_0p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(with_alpha(fg, 0.75))
                                            .child(self.i18n.get("menu.file.trim_trailing_whitespace").to_string())
                                    )
                                    .child(
                                        div()
                                            .h(px(24.0))
                                            .px_3()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(if trim_trailing_whitespace { accent } else { chip_border })
                                            .bg(if trim_trailing_whitespace { chip_active_bg } else { chip_bg })
                                            .text_size(px(11.5))
                                            .font_weight(if trim_trailing_whitespace { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.85))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                this.workspace.update(cx, |w, cx| {
                                                    w.config.trim_trailing_whitespace = !w.config.trim_trailing_whitespace;
                                                    let _ = zee_core::config::Config::write_key(
                                                        "trim_trailing_whitespace",
                                                        if w.config.trim_trailing_whitespace { "true" } else { "false" },
                                                    );
                                                    cx.notify();
                                                });
                                                cx.notify();
                                            }))
                                            .child(if trim_trailing_whitespace { "✓ ON" } else { "OFF" })
                                    )
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(with_alpha(fg, 0.75))
                                            .child(self.i18n.get("menu.file.ensure_final_newline").to_string())
                                    )
                                    .child(
                                        div()
                                            .h(px(24.0))
                                            .px_3()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(if ensure_final_newline { accent } else { chip_border })
                                            .bg(if ensure_final_newline { chip_active_bg } else { chip_bg })
                                            .text_size(px(11.5))
                                            .font_weight(if ensure_final_newline { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.85))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                this.workspace.update(cx, |w, cx| {
                                                    w.config.ensure_final_newline = !w.config.ensure_final_newline;
                                                    let _ = zee_core::config::Config::write_key(
                                                        "ensure_final_newline",
                                                        if w.config.ensure_final_newline { "true" } else { "false" },
                                                    );
                                                    cx.notify();
                                                });
                                                cx.notify();
                                            }))
                                            .child(if ensure_final_newline { "✓ ON" } else { "OFF" })
                                    )
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(with_alpha(fg, 0.55))
                                    .child(self.i18n.get("dialog.settings.save_cleanup_markdown_note").to_string())
                            )
                    )
                    // Update Channel / Pre-release Toggle Row
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pt_0p5()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(with_alpha(fg, 0.75))
                                    .child(self.i18n.get("dialog.settings.include_prerelease").to_string())
                            )
                            .child(
                                div()
                                    .h(px(24.0))
                                    .px_3()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if include_prerelease { accent } else { chip_border })
                                    .bg(if include_prerelease { chip_active_bg } else { chip_bg })
                                    .text_size(px(11.5))
                                    .font_weight(if include_prerelease { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.85))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.workspace.update(cx, |w, cx| {
                                            w.config.include_prerelease = !w.config.include_prerelease;
                                            let _ = zee_core::config::Config::write_key("include_prerelease", if w.config.include_prerelease { "true" } else { "false" });
                                            cx.notify();
                                        });
                                        cx.notify();
                                    }))
                                    .child(if include_prerelease { "✓ ON" } else { "OFF" })
                            )
                    )
                    // Backup & Restore Section
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .pt_1()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(with_alpha(fg, 0.75))
                                    .child(self.i18n.get("dialog.settings.backup_section").to_string())
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .h(px(26.0))
                                            .px_2p5()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(chip_border)
                                            .bg(chip_bg)
                                            .text_size(px(11.5))
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.85))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                                                cx.emit(DialogEvent::ExportConfig);
                                            }))
                                            .child(self.i18n.get("dialog.settings.export_config_only").to_string())
                                    )
                                    .child(
                                        div()
                                            .h(px(26.0))
                                            .px_2p5()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(chip_border)
                                            .bg(chip_bg)
                                            .text_size(px(11.5))
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.85))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                                                cx.emit(DialogEvent::ExportAll);
                                            }))
                                            .child(self.i18n.get("dialog.settings.export_all").to_string())
                                    )
                                    .child(
                                        div()
                                            .h(px(26.0))
                                            .px_2p5()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(accent)
                                            .bg(chip_active_bg)
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.85))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                                                cx.emit(DialogEvent::ImportBackup);
                                            }))
                                            .child(self.i18n.get("dialog.settings.import_backup").to_string())
                                    )
                            )
                    )
                    // Footer Actions
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pt_2()
                            .border_t_1()
                            .border_color(chip_border)
                            .child(
                                div()
                                    .h(px(28.0))
                                    .px_3()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(12.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(button_hover))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.settings_dropdown = None;
                                        this.workspace.update(cx, |w, cx| {
                                            w.config.font_family = None;
                                            w.config.font_size = 12.0;
                                            w.config.line_height = 19.0;
                                            w.config.ui_font_size = 13.0;
                                            w.config.tab_size = 4;
                                            w.config.expand_tab = false;
                                            w.config.trim_trailing_whitespace = false;
                                            w.config.ensure_final_newline = false;
                                            w.sidebar_visible = false;
                                            w.config.sidebar = false;
                                            w.config.sidebar_position = "right".to_string();
                                            w.config.startup_window = zee_core::config::default_startup_window();
                                            w.config.startup_folder = zee_core::config::default_startup_folder();
                                            w.config.language = "auto".to_string();
                                            let _ = zee_core::config::Config::write_key("language", "auto");
                                            let _ = zee_core::config::Config::write_key("font_family", "");
                                            let _ = zee_core::config::Config::write_key("font_size", "12.0");
                                            let _ = zee_core::config::Config::write_key("line_height", "19.0");
                                            let _ = zee_core::config::Config::write_key("ui_font_size", "13.0");
                                            let _ = zee_core::config::Config::write_key("tab_size", "4");
                                            let _ = zee_core::config::Config::write_key("expand_tab", "false");
                                            let _ = zee_core::config::Config::write_key("trim_trailing_whitespace", "false");
                                            let _ = zee_core::config::Config::write_key("ensure_final_newline", "false");
                                            let _ = zee_core::config::Config::write_key("sidebar", "false");
                                            let _ = zee_core::config::Config::write_key("sidebar_position", "right");
                                            let _ = zee_core::config::Config::write_key("startup_window", "new");
                                            let _ = zee_core::config::Config::write_key("startup_folder", "previous");
                                            cx.notify();
                                        });
                                        cx.notify();
                                    }))
                                    .child(self.i18n.get("dialog.settings.reset_defaults").to_string())
                            )
                            .child(
                                div()
                                    .h(px(28.0))
                                    .px_5()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(accent)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.ok").to_string())
                            )
                    )
            }
            DialogType::PluginManager => {
                let plugins = workspace.plugin_manager.all_manifests();
                let configured_repos = workspace.config.plugin_registries.clone();
                let accent = led_color_to_gpui(theme.syntax.keyword.unwrap_or(theme.ui.menu_item_active_fg));
                let chip_bg = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.08);
                let chip_border = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.35);
                let button_bg = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.12);
                let button_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.22);
                let input_bg = with_alpha(led_color_to_gpui(theme.editor.background), 0.7);

                div()
                    .flex()
                    .flex_col()
                    .gap_3p5()
                    .child(
                        // Header
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(self.i18n.get("dialog.plugin.title").to_string())
                            )
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(with_alpha(fg, 0.6))
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.8))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child("✕")
                            )
                    )
                    .child(
                        // Tabs row (Installed vs Online Registry)
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .border_b_1()
                            .border_color(chip_border)
                            .pb_1()
                            .child(
                                div()
                                    .pb_1()
                                    .text_size(px(13.0))
                                    .font_weight(if self.plugin_tab == 0 { FontWeight::BOLD } else { FontWeight::NORMAL })
                                    .text_color(if self.plugin_tab == 0 { accent } else { with_alpha(fg, 0.6) })
                                    .border_b_2()
                                    .border_color(if self.plugin_tab == 0 { accent } else { gpui::rgba(0x00000000) })
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.8))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.plugin_tab = 0;
                                        this.plugin_show_add_repo = false;
                                        this.plugin_new_repo_url.clear();
                                        cx.notify();
                                    }))
                                    .child(self.i18n.get("dialog.plugin.tab_installed").to_string())
                            )
                            .child(
                                div()
                                    .pb_1()
                                    .text_size(px(13.0))
                                    .font_weight(if self.plugin_tab == 1 { FontWeight::BOLD } else { FontWeight::NORMAL })
                                    .text_color(if self.plugin_tab == 1 { accent } else { with_alpha(fg, 0.6) })
                                    .border_b_2()
                                    .border_color(if self.plugin_tab == 1 { accent } else { gpui::rgba(0x00000000) })
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.8))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.plugin_tab = 1;
                                        if this.registry_plugins.is_none() {
                                            this.fetch_online_plugins(cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child(self.i18n.get("dialog.plugin.tab_registry").to_string())
                            )
                    )
                    .children(self.plugin_installing_name.as_ref().map(|p_name| {
                        let (spinner, offset_px) = Self::plugin_install_progress_frame(self.plugin_install_anim_tick);
                        let banner_msg = self
                            .i18n
                            .get("dialog.plugin.installing_banner")
                            .replace("{name}", p_name);
                        div()
                            .id("plugin-install-progress-banner")
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .px_3()
                            .py_2()
                            .bg(with_alpha(accent, 0.10))
                            .border_1()
                            .border_color(with_alpha(accent, 0.35))
                            .rounded_md()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(accent)
                                            .font_weight(FontWeight::BOLD)
                                            .child(spinner)
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(fg)
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(banner_msg)
                                    )
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(4.0))
                                    .rounded_full()
                                    .bg(with_alpha(fg, 0.12))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .child(div().w(px(offset_px)).h_full().flex_shrink_0())
                                    .child(
                                        div()
                                            .w(px(140.0))
                                            .h_full()
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(accent)
                                    )
                            )
                    }))
                    .children(self.plugin_status_notice.as_ref().map(|notice| {
                        let ok_color = gpui::rgb(0x4caf50);
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_2()
                            .bg(with_alpha(ok_color, 0.12))
                            .border_1()
                            .border_color(with_alpha(ok_color, 0.35))
                            .rounded_md()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(ok_color)
                                            .font_weight(FontWeight::BOLD)
                                            .child("✓")
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(fg)
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(notice.clone())
                                    )
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .text_color(with_alpha(fg, 0.65))
                                    .text_size(px(12.0))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(with_alpha(fg, 0.12)))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.plugin_status_notice = None;
                                        cx.notify();
                                    }))
                                    .child("×")
                            )
                    }))
                    .children(self.plugin_action_error.as_ref().map(|err_msg| {
                        let err_color = gpui::rgb(0xe53935);
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_2()
                            .bg(with_alpha(err_color, 0.12))
                            .border_1()
                            .border_color(with_alpha(err_color, 0.35))
                            .rounded_md()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(err_color)
                                            .font_weight(FontWeight::BOLD)
                                            .child("!")
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(fg)
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(err_msg.clone())
                                    )
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .text_color(with_alpha(fg, 0.65))
                                    .text_size(px(12.0))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(with_alpha(fg, 0.12)))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.plugin_action_error = None;
                                        cx.notify();
                                    }))
                                    .child("×")
                            )
                    }))
                    .child(
                        // Search bar
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .h(px(32.0))
                            .bg(input_bg)
                            .border_1()
                            .border_color(chip_border)
                            .rounded_md()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(with_alpha(fg, 0.5))
                                    .child("🔍")
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_grow()
                                    .child(self.plugin_search_query.render_content(
                                        self.i18n.get("dialog.plugin.search_placeholder"),
                                        !(self.plugin_tab == 1 && self.plugin_show_add_repo),
                                        self.cursor_blink_visible,
                                        12.5,
                                        fg,
                                        caret_color,
                                        selection_bg,
                                    ))
                            )
                            .children(if !self.plugin_search_query.is_empty() {
                                Some(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .text_size(px(11.0))
                                        .text_color(with_alpha(fg, 0.6))
                                        .cursor_pointer()
                                        .hover(|s| s.text_color(fg))
                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                            this.plugin_search_query.clear();
                                            cx.notify();
                                        }))
                                        .child("✕")
                                )
                            } else {
                                None
                            })
                    )
                    .child(if self.plugin_tab == 0 {
                        // TAB 0: Installed Plugins
                        let filtered_plugins: Vec<_> = plugins.into_iter().filter(|manifest| {
                            if self.plugin_search_query.text().trim().is_empty() {
                                return true;
                            }
                            let q = self.plugin_search_query.text().trim().to_lowercase();
                            manifest.name.to_lowercase().contains(&q)
                                || manifest.description.as_deref().unwrap_or("").to_lowercase().contains(&q)
                                || manifest.id.to_lowercase().contains(&q)
                        }).collect();
                        let filtered_plugins_count = filtered_plugins.len();

                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                // Action buttons bar
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .h(px(28.0))
                                            .px_3()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .bg(accent)
                                            .text_color(gpui::rgb(0xffffff))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.9))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                let workspace = this.workspace.clone();
                                                let path_receiver = cx.prompt_for_paths(PathPromptOptions {
                                                    files: true,
                                                    directories: false,
                                                    multiple: false,
                                                    prompt: None,
                                                });
                                                let bg_executor = cx.background_executor().clone();
                                                cx.spawn(|this: WeakEntity<Self>, cx: &mut AsyncApp| {
                                                    let cx = cx.clone();
                                                    async move {
                                                        let chosen = match path_receiver.await {
                                                            Ok(Ok(paths)) => paths.and_then(|mut v| v.drain(..).next()),
                                                            Ok(Err(err)) => {
                                                                eprintln!("Local plugin dialog error: {}", err);
                                                                None
                                                            }
                                                            Err(_) => None,
                                                        };

                                                        if let Some(path) = chosen {
                                                            let res = bg_executor
                                                                .spawn(async move {
                                                                    zee_core::plugin::PluginManager::install_plugin_from_path(&path)
                                                                })
                                                                .await;
                                                            if res.is_ok() {
                                                                let _ = cx.update(|cx| {
                                                                    workspace.update(cx, |w, cx| {
                                                                        w.reload_plugins();
                                                                        w.update_outline();
                                                                        cx.notify();
                                                                    });
                                                                    crate::app::reload_plugins_all_windows(cx);
                                                                });
                                                            }
                                                            let _ = this.update(&mut cx.clone(), |this, cx| {
                                                                match res {
                                                                    Ok(_) => {
                                                                        this.plugin_action_error = None;
                                                                        this.plugin_status_notice = Some(
                                                                            this.i18n.get("dialog.plugin.installed_local_notice").to_string()
                                                                        );
                                                                    }
                                                                    Err(e) => {
                                                                        this.plugin_action_error = Some(e.to_string());
                                                                    }
                                                                }
                                                                cx.notify();
                                                            });
                                                        }
                                                    }
                                                }).detach();
                                            }))
                                            .child(self.i18n.get("dialog.plugin.install_local").to_string())
                                    )
                                    .child(
                                        div()
                                            .h(px(28.0))
                                            .px_3()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .bg(button_bg)
                                            .text_size(px(12.0))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(button_hover))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, _| {
                                                if let Some(dir) = zee_core::plugin::PluginManager::plugins_dir() {
                                                    let _ = std::fs::create_dir_all(&dir);
                                                    let _ = zee_core::selfupdate::open_url(&dir.to_string_lossy());
                                                }
                                            }))
                                            .child(self.i18n.get("dialog.plugin.open_dir").to_string())
                                    )
                            )
                            // Plugins list
                            .child(
                                div()
                                    .relative()
                                    .flex_grow()
                                    .min_h(px(220.0))
                                    .max_h(px(360.0))
                                    .child(
                                        div()
                                            .id("installed-plugins-list")
                                            .track_scroll(&self.plugin_installed_scroll_handle)
                                            .w_full()
                                            .h_full()
                                            .min_h(px(220.0))
                                            .max_h(px(360.0))
                                            .overflow_y_scroll()
                                            .p_2()
                                            .pr_4()
                                            .bg(input_bg)
                                            .border_1()
                                            .border_color(chip_border)
                                            .rounded_md()
                                            .child(if filtered_plugins.is_empty() {
                                                if self.plugin_search_query.text().trim().is_empty() {
                                                    div()
                                                        .h_full()
                                                        .w_full()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_size(px(12.5))
                                                        .text_color(with_alpha(fg, 0.5))
                                                        .child(self.i18n.get("dialog.plugin.empty").to_string())
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .h_full()
                                                        .w_full()
                                                        .flex()
                                                        .flex_col()
                                                        .items_center()
                                                        .justify_center()
                                                        .gap_2()
                                                        .child(
                                                            div()
                                                                .text_size(px(12.5))
                                                                .text_color(with_alpha(fg, 0.5))
                                                                .child(self.i18n.get("dialog.plugin.no_search_results").to_string())
                                                        )
                                                        .child(
                                                            div()
                                                                .px_2p5()
                                                                .py_1()
                                                                .rounded_xs()
                                                                .bg(button_bg)
                                                                .text_size(px(11.0))
                                                                .cursor_pointer()
                                                                .hover(move |s| s.bg(button_hover))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                    this.plugin_search_query.clear();
                                                                    cx.notify();
                                                                }))
                                                                .child(self.i18n.get("dialog.plugin.clear_search").to_string())
                                                        )
                                                        .into_any_element()
                                                }
                                            } else {
                                                let uninstall_label = self.i18n.get("dialog.plugin.uninstall").to_string();
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_2()
                                                    .w_full()
                                                    .children(filtered_plugins.into_iter().map(|manifest| {

                                                let plugin_id = manifest.id.clone();
                                                let plugin_display_name = manifest.name.clone();
                                                let has_commands = !manifest.capabilities.commands.is_empty();
                                                let has_outline = manifest.capabilities.outline_provider;
                                                let type_label = match manifest.plugin_type {
                                                    zee_core::plugin::PluginType::Lua => "Lua",
                                                    zee_core::plugin::PluginType::Theme => "Theme",
                                                    zee_core::plugin::PluginType::Syntax => "Syntax",
                                                    zee_core::plugin::PluginType::Locale => "Locale",
                                                    zee_core::plugin::PluginType::Unsupported => "Unsupported",
                                                };
                                                let u_label = uninstall_label.clone();
                                                
                                                div()
                                                    .p_2p5()
                                                    .rounded_md()
                                                    .border_1()
                                                    .border_color(chip_border)
                                                    .bg(chip_bg)
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .items_center()
                                                                    .gap_2()
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(13.0))
                                                                            .font_weight(FontWeight::BOLD)
                                                                            .child(manifest.name.clone())
                                                                    )
                                                                    .children(if manifest.is_experimental() {
                                                                        Some(
                                                                            div()
                                                                                .px_1p5()
                                                                                .py_0p5()
                                                                                .rounded_xs()
                                                                                .bg(with_alpha(gpui::rgb(0xf59e0b), 0.15))
                                                                                .border_1()
                                                                                .border_color(with_alpha(gpui::rgb(0xf59e0b), 0.35))
                                                                                .text_color(gpui::rgb(0xf59e0b))
                                                                                .text_size(px(10.0))
                                                                                .font_weight(FontWeight::BOLD)
                                                                                .child("Experimental")
                                                                        )
                                                                    } else {
                                                                        None
                                                                    })
                                                                    .child(
                                                                        div()
                                                                            .px_1p5()
                                                                            .py_0p5()
                                                                            .rounded_xs()
                                                                            .bg(with_alpha(accent, 0.15))
                                                                            .text_color(accent)
                                                                            .text_size(px(10.0))
                                                                            .font_weight(FontWeight::BOLD)
                                                                            .child(type_label)
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(11.0))
                                                                            .text_color(with_alpha(fg, 0.55))
                                                                            .child(format!("v{}", manifest.version))
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .px_1p5()
                                                                            .py_0p5()
                                                                            .rounded_sm()
                                                                            .bg(with_alpha(gpui::rgb(0x4caf50), 0.2))
                                                                            .text_color(gpui::rgb(0x4caf50))
                                                                            .text_size(px(10.0))
                                                                            .font_weight(FontWeight::MEDIUM)
                                                                            .child("✓ Active")
                                                                    )
                                                            )
                                                            .child(
                                                                div()
                                                                    .px_2()
                                                                    .py_0p5()
                                                                    .rounded_sm()
                                                                    .bg(with_alpha(gpui::rgb(0xe53935), 0.15))
                                                                    .text_color(gpui::rgb(0xe53935))
                                                                    .text_size(px(11.0))
                                                                    .cursor_pointer()
                                                                    .hover(|s| s.opacity(0.8))
                                                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                                        cx.stop_propagation();
                                                                        let id = plugin_id.clone();
                                                                        match zee_core::plugin::PluginManager::uninstall_plugin_by_id(&id) {
                                                                            Ok(true) => {
                                                                                this.plugin_action_error = None;
                                                                                this.plugin_status_notice = Some(
                                                                                    this.i18n
                                                                                        .get("dialog.plugin.uninstalled_notice")
                                                                                        .replace("{name}", &plugin_display_name)
                                                                                );
                                                                                this.workspace.update(cx, |w, cx| {
                                                                                    w.reload_plugins();
                                                                                    w.update_outline();
                                                                                    cx.notify();
                                                                                });
                                                                                crate::app::reload_plugins_all_windows(cx);
                                                                            }
                                                                            Ok(false) => {
                                                                                this.plugin_action_error = Some(format!("Plugin '{}' not found", id));
                                                                            }
                                                                            Err(e) => {
                                                                                this.plugin_action_error = Some(e.to_string());
                                                                            }
                                                                        }
                                                                        cx.notify();
                                                                    }))
                                                                    .child(u_label)
                                                            )
                                                    )
                                                    .children(manifest.description.map(|desc| {
                                                        div()
                                                            .text_size(px(11.5))
                                                            .text_color(with_alpha(fg, 0.75))
                                                            .child(desc)
                                                    }))
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .pt_0p5()
                                                            .children(if has_outline {
                                                                Some(div()
                                                                    .px_1p5()
                                                                    .rounded_sm()
                                                                    .bg(with_alpha(accent, 0.15))
                                                                    .text_color(accent)
                                                                    .text_size(px(10.5))
                                                                    .child("Outline Provider"))
                                                            } else {
                                                                None
                                                            })
                                                            .children(if has_commands {
                                                                Some(div()
                                                                    .px_1p5()
                                                                    .rounded_sm()
                                                                    .bg(with_alpha(fg, 0.12))
                                                                    .text_color(with_alpha(fg, 0.8))
                                                                    .text_size(px(10.5))
                                                                    .child(format!("Commands: {}", manifest.capabilities.commands.join(", "))))
                                                            } else {
                                                                None
                                                            })
                                                    )
                                            }))
                                            .into_any_element()
                                    })
                            )
                            .child(
                                self.render_plugin_scrollbar(&self.plugin_installed_scroll_handle, filtered_plugins_count, theme, cx)
                            )
                    )
                    .into_any_element()
            } else {
                        // TAB 1: Online Registry (from zee-plugins)
                        let registry_plugins = self.registry_plugins.clone();
                        let is_loading = self.registry_loading;
                        let reg_error = self.registry_error.clone();
                        let (filtered_reg_list, filtered_reg_count) = match registry_plugins.as_ref() {
                            Some(list) => {
                                let f: Vec<_> = list.iter().filter(|p| {
                                    if self.plugin_search_query.text().trim().is_empty() {
                                        return true;
                                    }
                                    let q = self.plugin_search_query.text().trim().to_lowercase();
                                    p.name.to_lowercase().contains(&q)
                                        || p.description.as_deref().unwrap_or("").to_lowercase().contains(&q)
                                        || p.id.to_lowercase().contains(&q)
                                        || p.author.as_deref().unwrap_or("").to_lowercase().contains(&q)
                                }).cloned().collect();
                                let count = f.len();
                                (Some(f), count)
                            }
                            None => (None, 0),
                        };

                        div()
                            .flex()
                            .flex_col()
                            .gap_2p5()
                            .child(
                                // Repositories bar
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(with_alpha(fg, 0.75))
                                                    .child(self.i18n.get("dialog.plugin.repositories").to_string())
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .h(px(24.0))
                                                            .px_2()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .rounded_sm()
                                                            .bg(if self.plugin_show_add_repo { accent } else { button_bg })
                                                            .text_color(if self.plugin_show_add_repo { gpui::rgb(0xffffff) } else { fg })
                                                            .text_size(px(11.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .cursor_pointer()
                                                            .hover(move |s| s.opacity(0.85))
                                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                this.plugin_show_add_repo = !this.plugin_show_add_repo;
                                                                if !this.plugin_show_add_repo {
                                                                    this.plugin_new_repo_url.clear();
                                                                }
                                                                cx.notify();
                                                            }))
                                                            .child(self.i18n.get("dialog.plugin.add_repo_btn").to_string())
                                                    )
                                                    .child(
                                                        div()
                                                            .h(px(24.0))
                                                            .px_2()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .rounded_sm()
                                                            .bg(button_bg)
                                                            .text_size(px(11.0))
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(button_hover))
                                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                this.fetch_online_plugins(cx);
                                                            }))
                                                            .child("↻ Refresh")
                                                    )
                                            )
                                    )
                                    .child(
                                        // Repository chips
                                        div()
                                            .flex()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_1p5()
                                            .children(configured_repos.iter().map(|repo_url| {
                                                let url_clone = repo_url.clone();
                                                let display_name = zee_core::plugin::PluginManager::repo_display_name(repo_url);
                                                let can_remove = configured_repos.len() > 1;
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(chip_bg)
                                                    .border_1()
                                                    .border_color(chip_border)
                                                    .text_size(px(11.0))
                                                    .child(display_name)
                                                    .children(if can_remove {
                                                        Some(
                                                            div()
                                                                .text_size(px(10.0))
                                                                .text_color(with_alpha(fg, 0.45))
                                                                .cursor_pointer()
                                                                .hover(|s| s.text_color(gpui::rgb(0xe53935)))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                                    let u = url_clone.clone();
                                                                    this.workspace.update(cx, |w, _| {
                                                                        let _ = w.config.remove_plugin_registry(&u);
                                                                    });
                                                                    this.fetch_online_plugins(cx);
                                                                }))
                                                                .child("✕")
                                                        )
                                                    } else {
                                                        None
                                                    })
                                            }))
                                    )
                                    .children(if self.plugin_show_add_repo {
                                        let placeholder = self.i18n.get("dialog.plugin.repo_placeholder").to_string();
                                        let add_btn_text = self.i18n.get("dialog.plugin.repo_add").to_string();
                                        let cancel_btn_text = self.i18n.get("dialog.plugin.repo_cancel").to_string();
                                        Some(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .p_1p5()
                                                .rounded_sm()
                                                .bg(with_alpha(accent, 0.08))
                                                .border_1()
                                                .border_color(with_alpha(accent, 0.3))
                                                .child(
                                                    div()
                                                        .flex_grow()
                                                        .h(px(26.0))
                                                        .px_2()
                                                        .flex()
                                                        .items_center()
                                                        .rounded_xs()
                                                        .bg(input_bg)
                                                        .border_1()
                                                        .border_color(chip_border)
                                                        .child(self.plugin_new_repo_url.render_content(
                                                            &placeholder,
                                                            true,
                                                            self.cursor_blink_visible,
                                                            11.5,
                                                            fg,
                                                            caret_color,
                                                            selection_bg,
                                                        ))
                                                )
                                                .child(
                                                    div()
                                                        .h(px(26.0))
                                                        .px_2p5()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .rounded_xs()
                                                        .bg(accent)
                                                        .text_color(gpui::rgb(0xffffff))
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .cursor_pointer()
                                                        .hover(|s| s.opacity(0.9))
                                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                            let url = this.plugin_new_repo_url.text().to_string();
                                                            this.plugin_new_repo_url.clear();
                                                            this.plugin_show_add_repo = false;
                                                            if !url.trim().is_empty() {
                                                                this.workspace.update(cx, |w, _| {
                                                                    let _ = w.config.add_plugin_registry(&url);
                                                                });
                                                                this.fetch_online_plugins(cx);
                                                            } else {
                                                                cx.notify();
                                                            }
                                                        }))
                                                        .child(add_btn_text)
                                                )
                                                .child(
                                                    div()
                                                        .h(px(26.0))
                                                        .px_2p5()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .rounded_xs()
                                                        .bg(button_bg)
                                                        .text_size(px(11.0))
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(button_hover))
                                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                            this.plugin_show_add_repo = false;
                                                            this.plugin_new_repo_url.clear();
                                                            cx.notify();
                                                        }))
                                                        .child(cancel_btn_text)
                                                )
                                        )
                                    } else {
                                        None
                                    })
                            )
                            .child(
                                div()
                                    .relative()
                                    .flex_grow()
                                    .min_h(px(220.0))
                                    .max_h(px(360.0))
                                    .child(
                                        div()
                                            .id("online-plugins-list")
                                            .track_scroll(&self.plugin_registry_scroll_handle)
                                            .w_full()
                                            .h_full()
                                            .min_h(px(220.0))
                                            .max_h(px(360.0))
                                            .overflow_y_scroll()
                                            .p_2()
                                            .pr_4()
                                            .bg(input_bg)
                                            .border_1()
                                            .border_color(chip_border)
                                            .rounded_md()
                                            .child(if is_loading && registry_plugins.is_none() {
                                                div()
                                                    .h_full()
                                                    .w_full()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(12.5))
                                                    .text_color(with_alpha(fg, 0.6))
                                                    .child(self.i18n.get("dialog.plugin.loading").to_string())
                                                    .into_any_element()
                                            } else if let Some(ref err) = reg_error {
                                                div()
                                                    .h_full()
                                                    .w_full()
                                                    .flex()
                                                    .flex_col()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .text_color(gpui::rgb(0xe53935))
                                                            .child(format!("Error: {}", err))
                                                    )
                                                    .into_any_element()
                                            } else if let Some(ref reg_list) = filtered_reg_list {
                                                if reg_list.is_empty() {
                                                    if self.plugin_search_query.text().trim().is_empty() {
                                                        div()
                                                            .h_full()
                                                            .w_full()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .text_size(px(12.5))
                                                            .text_color(with_alpha(fg, 0.5))
                                                            .child(self.i18n.get("dialog.plugin.registry_empty").to_string())
                                                            .into_any_element()
                                                    } else {
                                                        div()
                                                            .h_full()
                                                            .w_full()
                                                            .flex()
                                                            .flex_col()
                                                            .items_center()
                                                            .justify_center()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.5))
                                                                    .text_color(with_alpha(fg, 0.5))
                                                                    .child(self.i18n.get("dialog.plugin.no_search_results").to_string())
                                                            )
                                                            .child(
                                                                div()
                                                                    .px_2p5()
                                                                    .py_1()
                                                                    .rounded_xs()
                                                                    .bg(button_bg)
                                                                    .text_size(px(11.0))
                                                                    .cursor_pointer()
                                                                    .hover(move |s| s.bg(button_hover))
                                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                        this.plugin_search_query.clear();
                                                                        cx.notify();
                                                                    }))
                                                                    .child(self.i18n.get("dialog.plugin.clear_search").to_string())
                                                            )
                                                            .into_any_element()
                                                    }
                                                } else {

                                            let installed_ids: std::collections::HashSet<String> = plugins.iter().map(|p| p.id.clone()).collect();
                                            let install_online_label = self.i18n.get("dialog.plugin.install_online").to_string();
                                            let installing_label = self.i18n.get("dialog.plugin.installing").to_string();
                                            let installing_id = self.plugin_installing_id.clone();
                                            let (spinner_glyph, _) = Self::plugin_install_progress_frame(self.plugin_install_anim_tick);
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_2()
                                                .w_full()
                                                .children(reg_list.iter().map(|reg_p| {
                                                    let p_id = reg_p.id.clone();
                                                    let p_name = reg_p.name.clone();
                                                    let is_installed = installed_ids.contains(&p_id);
                                                    let is_this_installing = installing_id.as_deref() == Some(p_id.as_str());
                                                    let any_installing = installing_id.is_some();
                                                    let type_label = match reg_p.plugin_type {
                                                        zee_core::plugin::PluginType::Lua => "Lua",
                                                        zee_core::plugin::PluginType::Theme => "Theme",
                                                        zee_core::plugin::PluginType::Syntax => "Syntax",
                                                        zee_core::plugin::PluginType::Locale => "Locale",
                                                        zee_core::plugin::PluginType::Unsupported => "Unsupported",
                                                    };
                                                    let inst_label = install_online_label.clone();
                                                    let ing_label = format!("{} {}", spinner_glyph, installing_label);
                                                    
                                                    div()
                                                        .p_2p5()
                                                        .rounded_md()
                                                        .border_1()
                                                        .border_color(chip_border)
                                                        .bg(chip_bg)
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(
                                                            div()
                                                                .flex()
                                                                .items_center()
                                                                .justify_between()
                                                                .child(
                                                                    div()
                                                                        .flex()
                                                                        .items_center()
                                                                        .gap_2()
                                                                        .child(
                                                                            div()
                                                                                .text_size(px(13.0))
                                                                                .font_weight(FontWeight::BOLD)
                                                                                .child(reg_p.name.clone())
                                                                        )
                                                                        .children(if reg_p.is_experimental() {
                                                                            Some(
                                                                                div()
                                                                                .px_1p5()
                                                                                .py_0p5()
                                                                                .rounded_xs()
                                                                                .bg(with_alpha(gpui::rgb(0xf59e0b), 0.15))
                                                                                .border_1()
                                                                                .border_color(with_alpha(gpui::rgb(0xf59e0b), 0.35))
                                                                                .text_color(gpui::rgb(0xf59e0b))
                                                                                .text_size(px(10.0))
                                                                                .font_weight(FontWeight::BOLD)
                                                                                .child("Experimental")
                                                                            )
                                                                        } else {
                                                                            None
                                                                        })
                                                                        .child(
                                                                            div()
                                                                                .px_1p5()
                                                                                .py_0p5()
                                                                                .rounded_xs()
                                                                                .bg(with_alpha(accent, 0.15))
                                                                                .text_color(accent)
                                                                                .text_size(px(10.0))
                                                                                .font_weight(FontWeight::BOLD)
                                                                                .child(type_label)
                                                                        )
                                                                        .children(reg_p.repository.as_ref().map(|repo| {
                                                                            div()
                                                                                .px_1p5()
                                                                                .py_0p5()
                                                                                .rounded_xs()
                                                                                .bg(with_alpha(fg, 0.08))
                                                                                .text_color(with_alpha(fg, 0.7))
                                                                                .text_size(px(10.0))
                                                                                .child(repo.clone())
                                                                        }))
                                                                        .child(
                                                                            div()
                                                                                .text_size(px(11.0))
                                                                                .text_color(with_alpha(fg, 0.55))
                                                                                .child(format!("v{}", reg_p.version))
                                                                        )
                                                                        .children(reg_p.author.as_ref().map(|a| {
                                                                            div()
                                                                                .text_size(px(11.0))
                                                                                .text_color(with_alpha(fg, 0.5))
                                                                                .child(format!("by {}", a))
                                                                        }))
                                                                )
                                                                .child(if is_installed {
                                                                    div()
                                                                        .px_2()
                                                                        .py_0p5()
                                                                        .rounded_sm()
                                                                        .bg(with_alpha(gpui::rgb(0x4caf50), 0.2))
                                                                        .text_color(gpui::rgb(0x4caf50))
                                                                        .text_size(px(11.0))
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .child("✓ Installed")
                                                                        .into_any_element()
                                                                } else if is_this_installing {
                                                                    div()
                                                                        .px_2p5()
                                                                        .py_0p5()
                                                                        .rounded_sm()
                                                                        .bg(with_alpha(accent, 0.2))
                                                                        .border_1()
                                                                        .border_color(with_alpha(accent, 0.45))
                                                                        .text_color(accent)
                                                                        .text_size(px(11.0))
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .cursor_default()
                                                                        .child(ing_label)
                                                                        .into_any_element()
                                                                } else if any_installing {
                                                                    div()
                                                                        .px_2p5()
                                                                        .py_0p5()
                                                                        .rounded_sm()
                                                                        .bg(accent)
                                                                        .opacity(0.45)
                                                                        .text_color(gpui::rgb(0xffffff))
                                                                        .text_size(px(11.0))
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .cursor_default()
                                                                        .child(inst_label)
                                                                        .into_any_element()
                                                                } else {
                                                                    div()
                                                                        .px_2p5()
                                                                        .py_0p5()
                                                                        .rounded_sm()
                                                                        .bg(accent)
                                                                        .text_color(gpui::rgb(0xffffff))
                                                                        .text_size(px(11.0))
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .cursor_pointer()
                                                                        .hover(|s| s.opacity(0.85))
                                                                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                                            this.start_install_from_registry(p_id.clone(), p_name.clone(), cx);
                                                                        }))
                                                                        .child(inst_label)
                                                                        .into_any_element()
                                                                })
                                                        )
                                                        .children(reg_p.description.as_ref().map(|desc| {
                                                            div()
                                                                .text_size(px(11.5))
                                                                .text_color(with_alpha(fg, 0.75))
                                                                .child(desc.clone())
                                                        }))
                                                }))
                                                .into_any_element()
                                        }
                                    } else {
                                        div()
                                            .h_full()
                                            .w_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(self.i18n.get("dialog.plugin.loading").to_string())
                                            .into_any_element()
                                    })
                            )
                            .child(
                                self.render_plugin_scrollbar(&self.plugin_registry_scroll_handle, filtered_reg_count, theme, cx)
                            )
                    )
                    .into_any_element()
            })
                    // Footer
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .pt_2()
                            .border_t_1()
                            .border_color(chip_border)
                            .child(
                                div()
                                    .h(px(28.0))
                                    .px_5()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(accent)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.ok").to_string())
                            )
                    )
            }
            DialogType::NewFile { parent_dir } => {
                let title = self.i18n.get("sidebar.new_file");
                let label = self.i18n.get("dialog.file_name");
                let parent_display = parent_dir.file_name().map(|n| n.to_string_lossy()).unwrap_or_else(|| parent_dir.to_string_lossy());
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_string())
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(with_alpha(fg, 0.6))
                            .child(format!("In: {}", parent_display))
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .child(label.to_string())
                    )
                    .child(
                        div()
                            .h(px(34.0))
                            .bg(input_bg)
                            .border_1()
                            .border_color(border_color)
                            .rounded_md()
                            .px_3()
                            .flex()
                            .items_center()
                            .child(self.input.render_content(
                                "example.txt",
                                true,
                                self.cursor_blink_visible,
                                13.0,
                                fg,
                                caret_color,
                                selection_bg,
                            ))
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .mt_2()
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(12.5))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(button_hover))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.cancel").to_string())
                            )
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(accent)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.confirm(cx)))
                                    .child(self.i18n.get("dialog.ok").to_string())
                            )
                    )
            }
            DialogType::NewFolder { parent_dir } => {
                let title = self.i18n.get("sidebar.new_folder");
                let label = self.i18n.get("dialog.folder_name");
                let parent_display = parent_dir.file_name().map(|n| n.to_string_lossy()).unwrap_or_else(|| parent_dir.to_string_lossy());
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_string())
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(with_alpha(fg, 0.6))
                            .child(format!("In: {}", parent_display))
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .child(label.to_string())
                    )
                    .child(
                        div()
                            .h(px(34.0))
                            .bg(input_bg)
                            .border_1()
                            .border_color(border_color)
                            .rounded_md()
                            .px_3()
                            .flex()
                            .items_center()
                            .child(self.input.render_content(
                                "new_folder",
                                true,
                                self.cursor_blink_visible,
                                13.0,
                                fg,
                                caret_color,
                                selection_bg,
                            ))
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .mt_2()
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(12.5))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(button_hover))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.cancel").to_string())
                            )
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(accent)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.confirm(cx)))
                                    .child(self.i18n.get("dialog.ok").to_string())
                            )
                    )
            }
            DialogType::Rename { target_path } => {
                let title = self.i18n.get("sidebar.rename");
                let label = self.i18n.get("dialog.new_name");
                let cur_display = target_path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_string())
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(with_alpha(fg, 0.6))
                            .child(format!("Current: {}", cur_display))
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .child(label.to_string())
                    )
                    .child(
                        div()
                            .h(px(34.0))
                            .bg(input_bg)
                            .border_1()
                            .border_color(border_color)
                            .rounded_md()
                            .px_3()
                            .flex()
                            .items_center()
                            .child(self.input.render_content(
                                "new_name",
                                true,
                                self.cursor_blink_visible,
                                13.0,
                                fg,
                                caret_color,
                                selection_bg,
                            ))
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .mt_2()
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(12.5))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(button_hover))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.cancel").to_string())
                            )
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(accent)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.confirm(cx)))
                                    .child(self.i18n.get("sidebar.rename").to_string())
                            )
                    )
            }
            DialogType::ConfirmDelete { target_path } => {
                let title = self.i18n.get("sidebar.delete");
                let cur_display = target_path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                let confirm_msg = format!("{} '{}'?", self.i18n.get("sidebar.delete_confirm"), cur_display);
                let danger_color = led_color_to_gpui(theme.syntax.keyword.unwrap_or(zee_core::theme::Color::Ansi(1)));
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_string())
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(with_alpha(fg, 0.85))
                            .child(confirm_msg)
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .mt_2()
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(12.5))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(button_hover))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                    .child(self.i18n.get("dialog.cancel").to_string())
                            )
                            .child(
                                div()
                                    .h(px(30.0))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(danger_color)
                                    .text_color(gpui::rgb(0xffffff))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.confirm(cx)))
                                    .child(self.i18n.get("sidebar.delete").to_string())
                            )
                    )
            }
            DialogType::GoogleDrive => {
                let is_auth = zee_core::gdrive::GDriveManager::is_authenticated();
                let email = zee_core::gdrive::GDriveManager::connected_account_email();
                let border_color = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.35);

                let mut content = div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    // Title bar
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(16.0))
                                            .font_weight(FontWeight::BOLD)
                                            .child(self.i18n.get("gdrive.title").to_string())
                                    )
                                    .children(email.map(|em| {
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(with_alpha(fg, 0.6))
                                            .child(format!("({})", em))
                                    }))
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .children(if is_auth {
                                        Some(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(with_alpha(fg, 0.7))
                                                        .cursor_pointer()
                                                        .hover(|s| s.opacity(0.8))
                                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                            this.gdrive_show_setup = true;
                                                            cx.notify();
                                                        }))
                                                        .child(self.i18n.get("gdrive.update_settings").to_string())
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(with_alpha(fg, 0.7))
                                                        .cursor_pointer()
                                                        .hover(|s| s.opacity(0.8))
                                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.gdrive_sign_out(cx)))
                                                        .child(self.i18n.get("gdrive.sign_out").to_string())
                                                )
                                        )
                                    } else {
                                        None
                                    })
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .text_color(with_alpha(fg, 0.6))
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.8))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                                            .child("✕")
                                    )
                            )
                    );

                if self.gdrive_show_setup || !zee_core::gdrive::GDriveManager::has_configured_credentials() {
                    // API Configuration & Step-by-Step Guide View
                    let step_bg = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.08);
                    let input_border_0 = if self.gdrive_setup_active_input == 0 { accent } else { border_color };
                    let input_border_1 = if self.gdrive_setup_active_input == 1 { accent } else { border_color };

                    content = content
                        .child(
                            div()
                                .id("gdrive-setup-body")
                                .max_h(px(470.0))
                                .overflow_y_scroll()
                                .pr_2()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .py_1()
                                .child(
                                    div()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::BOLD)
                                        .child(self.i18n.get("gdrive.setup_title").to_string())
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(with_alpha(fg, 0.8))
                                        .child(self.i18n.get("gdrive.setup_desc").to_string())
                                )
                                // Guide Box
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1p5()
                                        .p_3()
                                        .rounded_md()
                                        .bg(step_bg)
                                        .border_1()
                                        .border_color(border_color)
                                        .child(div().text_size(px(11.5)).text_color(with_alpha(fg, 0.9)).child(self.i18n.get("gdrive.step1").to_string()))
                                        .child(div().text_size(px(11.5)).text_color(with_alpha(fg, 0.9)).child(self.i18n.get("gdrive.step2").to_string()))
                                        .child(div().text_size(px(11.5)).font_weight(FontWeight::BOLD).text_color(with_alpha(fg, 0.95)).child(self.i18n.get("gdrive.step3").to_string()))
                                        .child(div().text_size(px(11.0)).text_color(with_alpha(fg, 0.8)).child(self.i18n.get("gdrive.step3_a").to_string()))
                                        .child(div().text_size(px(11.0)).text_color(with_alpha(fg, 0.8)).child(self.i18n.get("gdrive.step3_b").to_string()))
                                        .child(div().text_size(px(11.0)).text_color(with_alpha(fg, 0.8)).child(self.i18n.get("gdrive.step3_c").to_string()))
                                        .child(div().text_size(px(11.0)).font_weight(FontWeight::BOLD).text_color(accent).child(self.i18n.get("gdrive.step3_d").to_string()))
                                        .child(div().text_size(px(11.5)).font_weight(FontWeight::BOLD).text_color(with_alpha(fg, 0.95)).child(self.i18n.get("gdrive.step4").to_string()))
                                        .child(div().text_size(px(11.0)).text_color(with_alpha(fg, 0.8)).child(self.i18n.get("gdrive.step4_a").to_string()))
                                        .child(div().text_size(px(11.0)).text_color(with_alpha(fg, 0.8)).child(self.i18n.get("gdrive.step4_b").to_string()))
                                        .child(div().text_size(px(11.5)).text_color(with_alpha(fg, 0.9)).child(self.i18n.get("gdrive.step5").to_string()))
                                        .child(
                                            div()
                                                .pt_1p5()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap_3()
                                                // 1. Google Cloud Console (credentials)
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .text_size(px(11.5))
                                                                .text_color(accent)
                                                                .cursor_pointer()
                                                                .hover(|s| s.opacity(0.8))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    let _ = zee_core::selfupdate::open_url("https://console.cloud.google.com/apis/credentials");
                                                                }))
                                                                .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    cx.write_to_clipboard(ClipboardItem::new_string("https://console.cloud.google.com/apis/credentials".to_string()));
                                                                    this.gdrive_info_message = Some(this.i18n.get("gdrive.url_copied").to_string());
                                                                    cx.notify();
                                                                }))
                                                                .child(self.i18n.get("gdrive.open_gcp_btn").to_string())
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(10.5))
                                                                .text_color(with_alpha(fg, 0.7))
                                                                .bg(with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.12))
                                                                .px_1p5()
                                                                .py_0p5()
                                                                .rounded_sm()
                                                                .cursor_pointer()
                                                                .hover(|s| s.opacity(0.8))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    cx.write_to_clipboard(ClipboardItem::new_string("https://console.cloud.google.com/apis/credentials".to_string()));
                                                                    this.gdrive_info_message = Some(this.i18n.get("gdrive.url_copied").to_string());
                                                                    cx.notify();
                                                                }))
                                                                .child(self.i18n.get("gdrive.copy_url_btn").to_string())
                                                        )
                                                )
                                                // 2. OAuth Consent Screen
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .text_size(px(11.5))
                                                                .text_color(accent)
                                                                .cursor_pointer()
                                                                .hover(|s| s.opacity(0.8))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    let _ = zee_core::selfupdate::open_url("https://console.cloud.google.com/apis/credentials/consent");
                                                                }))
                                                                .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    cx.write_to_clipboard(ClipboardItem::new_string("https://console.cloud.google.com/apis/credentials/consent".to_string()));
                                                                    this.gdrive_info_message = Some(this.i18n.get("gdrive.url_copied").to_string());
                                                                    cx.notify();
                                                                }))
                                                                .child(self.i18n.get("gdrive.open_gcp_consent_btn").to_string())
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(10.5))
                                                                .text_color(with_alpha(fg, 0.7))
                                                                .bg(with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.12))
                                                                .px_1p5()
                                                                .py_0p5()
                                                                .rounded_sm()
                                                                .cursor_pointer()
                                                                .hover(|s| s.opacity(0.8))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    cx.write_to_clipboard(ClipboardItem::new_string("https://console.cloud.google.com/apis/credentials/consent".to_string()));
                                                                    this.gdrive_info_message = Some(this.i18n.get("gdrive.url_copied").to_string());
                                                                    cx.notify();
                                                                }))
                                                        .child(self.i18n.get("gdrive.copy_url_btn").to_string())
                                                    )
                                            )
                                            // 3. Google Drive API in Library
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .text_size(px(11.5))
                                                            .text_color(accent)
                                                            .cursor_pointer()
                                                            .hover(|s| s.opacity(0.8))
                                                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                                                                cx.stop_propagation();
                                                                let _ = zee_core::selfupdate::open_url("https://console.cloud.google.com/apis/library/drive.googleapis.com");
                                                            }))
                                                            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                cx.write_to_clipboard(ClipboardItem::new_string("https://console.cloud.google.com/apis/library/drive.googleapis.com".to_string()));
                                                                this.gdrive_info_message = Some(this.i18n.get("gdrive.url_copied").to_string());
                                                                cx.notify();
                                                            }))
                                                            .child(self.i18n.get("gdrive.open_gcp_api_btn").to_string())
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(with_alpha(fg, 0.7))
                                                            .bg(with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.12))
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .cursor_pointer()
                                                            .hover(|s| s.opacity(0.8))
                                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                cx.write_to_clipboard(ClipboardItem::new_string("https://console.cloud.google.com/apis/library/drive.googleapis.com".to_string()));
                                                                this.gdrive_info_message = Some(this.i18n.get("gdrive.url_copied").to_string());
                                                                cx.notify();
                                                            }))
                                                            .child(self.i18n.get("gdrive.copy_url_btn").to_string())
                                                    )
                                            )
                                    )
                            )
                                // Notice Box for Test Users
                                .child(
                                    div()
                                        .p_2p5()
                                        .rounded_md()
                                        .bg(with_alpha(gpui::rgb(0xffaa00), 0.08))
                                        .border_1()
                                        .border_color(with_alpha(gpui::rgb(0xffaa00), 0.3))
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(with_alpha(fg, 0.9))
                                                .child(self.i18n.get("gdrive.test_user_notice").to_string())
                                        )
                                )
                                // JSON File Quick Import Card
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .p_2p5()
                                        .rounded_md()
                                        .bg(with_alpha(accent, 0.08))
                                        .border_1()
                                        .border_color(with_alpha(accent, 0.25))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_0p5()
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .child(self.i18n.get("gdrive.load_json_btn").to_string())
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .text_color(with_alpha(fg, 0.65))
                                                        .child("Google CloudからダウンロードしたJSONを選択して自動入力・更新")
                                                )
                                        )
                                        .child(
                                            div()
                                                .h(px(28.0))
                                                .px_3()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .rounded_md()
                                                .bg(accent)
                                                .text_color(gpui::rgb(0xffffff))
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.85))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                    this.load_gdrive_json_from_file(cx);
                                                }))
                                                .child(self.i18n.get("gdrive.load_json_btn").to_string())
                                        )
                                )
                                // Form inputs
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(div().text_size(px(11.5)).text_color(with_alpha(fg, 0.7)).child(self.i18n.get("gdrive.client_id_label").to_string()))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .flex_grow()
                                                                .h(px(28.0))
                                                                .bg(input_bg)
                                                                .border_1()
                                                                .border_color(input_border_0)
                                                                .rounded_md()
                                                                .px_2()
                                                                .flex()
                                                                .items_center()
                                                                .cursor_pointer()
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                    this.gdrive_setup_active_input = 0;
                                                                    cx.notify();
                                                                }))
                                                                .child(self.gdrive_client_id_input.render_content(
                                                                    "123456789-...apps.googleusercontent.com",
                                                                    self.gdrive_setup_active_input == 0,
                                                                    self.cursor_blink_visible,
                                                                    11.5,
                                                                    fg,
                                                                    caret_color,
                                                                    selection_bg,
                                                                ))
                                                        )
                                                        .child(
                                                            div()
                                                                .h(px(28.0))
                                                                .px_2p5()
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .rounded_md()
                                                                .bg(with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.12))
                                                                .text_size(px(11.0))
                                                                .cursor_pointer()
                                                                .hover(|s| s.opacity(0.8))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.paste_into_active_gdrive_field(Some(0), cx);
                                                                }))
                                                                .child(self.i18n.get("gdrive.paste_btn").to_string())
                                                        )
                                                        .child(
                                                            div()
                                                                .h(px(28.0))
                                                                .px_2p5()
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .rounded_md()
                                                                .bg(with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.12))
                                                                .text_size(px(11.0))
                                                                .cursor_pointer()
                                                                .hover(|s| s.opacity(0.8))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    if !this.gdrive_client_id_input.is_empty() {
                                                                        cx.write_to_clipboard(ClipboardItem::new_string(this.gdrive_client_id_input.text().to_string()));
                                                                        this.gdrive_info_message = Some(this.i18n.get("gdrive.key_copied").to_string());
                                                                        cx.notify();
                                                                    }
                                                                }))
                                                                .child(self.i18n.get("gdrive.copy_btn").to_string())
                                                        )
                                                )
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(div().text_size(px(11.5)).text_color(with_alpha(fg, 0.7)).child(self.i18n.get("gdrive.client_secret_label").to_string()))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .flex_grow()
                                                                .h(px(28.0))
                                                                .bg(input_bg)
                                                                .border_1()
                                                                .border_color(input_border_1)
                                                                .rounded_md()
                                                                .px_2()
                                                                .flex()
                                                                .items_center()
                                                                .cursor_pointer()
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                    this.gdrive_setup_active_input = 1;
                                                                    cx.notify();
                                                                }))
                                                                .child(
                                                                    div()
                                                                        .text_size(px(11.5))
                                                                        .child(if self.gdrive_client_secret_input.is_empty() {
                                                                            div().text_color(with_alpha(fg, 0.4)).child("GOCSPX-...")
                                                                        } else {
                                                                            div().child("•".repeat(self.gdrive_client_secret_input.text().chars().count().min(30)))
                                                                        })
                                                                )
                                                        )
                                                        .child(
                                                            div()
                                                                .h(px(28.0))
                                                                .px_2p5()
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .rounded_md()
                                                                .bg(with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.12))
                                                                .text_size(px(11.0))
                                                                .cursor_pointer()
                                                                .hover(|s| s.opacity(0.8))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.paste_into_active_gdrive_field(Some(1), cx);
                                                                }))
                                                                .child(self.i18n.get("gdrive.paste_btn").to_string())
                                                        )
                                                        .child(
                                                            div()
                                                                .h(px(28.0))
                                                                .px_2p5()
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .rounded_md()
                                                                .bg(with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.12))
                                                                .text_size(px(11.0))
                                                                .cursor_pointer()
                                                                .hover(|s| s.opacity(0.8))
                                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    if !this.gdrive_client_secret_input.is_empty() {
                                                                        cx.write_to_clipboard(ClipboardItem::new_string(this.gdrive_client_secret_input.text().to_string()));
                                                                        this.gdrive_info_message = Some(this.i18n.get("gdrive.key_copied").to_string());
                                                                        cx.notify();
                                                                    }
                                                                }))
                                                                .child(self.i18n.get("gdrive.copy_btn").to_string())
                                                        )
                                                )
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(with_alpha(fg, 0.55))
                                                .child(self.i18n.get("gdrive.paste_hint").to_string())
                                        )
                                )
                                .children(self.gdrive_info_message.as_ref().map(|msg| {
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(gpui::rgb(0x44bb66))
                                        .child(format!("✓ {}", msg))
                                }))
                                .children(self.gdrive_error.as_ref().map(|err| {
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(gpui::rgb(0xff5555))
                                        .child(format!("⚠ {}", err))
                                }))
                        )
                        // Fixed Action buttons footer (always visible at bottom)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .pt_2()
                                .border_t_1()
                                .border_color(border_color)
                                .child(
                                    div()
                                        .h(px(28.0))
                                        .px_3()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded_md()
                                        .bg(with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.12))
                                        .text_size(px(12.0))
                                        .cursor_pointer()
                                        .hover(|s| s.opacity(0.8))
                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                            if zee_core::gdrive::GDriveManager::has_configured_credentials() {
                                                this.gdrive_show_setup = false;
                                            } else {
                                                this.close(cx);
                                            }
                                            cx.notify();
                                        }))
                                        .child(self.i18n.get("dialog.cancel").to_string())
                                )
                                .child(
                                    div()
                                        .h(px(28.0))
                                        .px_4()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded_md()
                                        .bg(accent)
                                        .text_color(gpui::rgb(0xffffff))
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .cursor_pointer()
                                        .hover(|s| s.opacity(0.9))
                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.save_gdrive_setup_and_connect(cx)))
                                        .child(self.i18n.get("gdrive.save_and_connect").to_string())
                                )
                        );
                } else if !is_auth {
                    // Not authenticated view (Credentials are configured, ready to connect)
                    content = content.child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap_4()
                            .py_8()
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(with_alpha(fg, 0.8))
                                    .child("Sign in with your Google account to browse and edit files.")
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .h(px(34.0))
                                            .px_5()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_md()
                                            .bg(accent)
                                            .text_color(gpui::rgb(0xffffff))
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.9))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.start_gdrive_auth(cx)))
                                            .child(if self.gdrive_loading {
                                                self.i18n.get("gdrive.connecting").to_string()
                                            } else {
                                                self.i18n.get("gdrive.connect").to_string()
                                            })
                                    )
                            )
                            .children(self.gdrive_error.as_ref().map(|err| {
                                div()
                                    .text_size(px(12.0))
                                    .text_color(gpui::rgb(0xff5555))
                                    .child(err.clone())
                            }))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(with_alpha(fg, 0.6))
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.8))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.gdrive_show_setup = true;
                                        cx.notify();
                                    }))
                                    .child(self.i18n.get("gdrive.configure_api").to_string())
                            )
                    );
                } else {
                    // Authenticated file browser view
                    // Breadcrumb & Search bar
                    let breadcrumb_text = self.gdrive_folder_stack.iter()
                        .map(|(_, name)| name.as_str())
                        .collect::<Vec<_>>()
                        .join(" / ");

                    content = content
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .children(if self.gdrive_folder_stack.len() > 1 {
                                            Some(
                                                div()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_md()
                                                    .bg(button_bg)
                                                    .text_size(px(11.0))
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(button_hover))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                                        this.focus(window, cx);
                                                        cx.stop_propagation();
                                                        if this.gdrive_folder_stack.len() > 1 {
                                                            this.gdrive_folder_stack.pop();
                                                            this.gdrive_current_folder_id = this.gdrive_folder_stack.last().and_then(|(id, _)| id.clone());
                                                            this.load_gdrive_files(cx);
                                                        }
                                                    }))
                                                    .child("⬆ Back")
                                            )
                                        } else {
                                            None
                                        })
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(with_alpha(fg, 0.7))
                                                .child(breadcrumb_text)
                                        )
                                )
                                .child(
                                    div()
                                        .w(px(220.0))
                                        .h(px(28.0))
                                        .bg(input_bg)
                                        .border_1()
                                        .border_color(if !self.gdrive_search_query.is_empty() { accent } else { border_color })
                                        .rounded_md()
                                        .px_2()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .cursor_text()
                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                            this.focus(window, cx);
                                            cx.stop_propagation();
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(with_alpha(fg, 0.5))
                                                .child("🔍")
                                        )
                                        .child(
                                            div()
                                                .flex_grow()
                                                .child(self.gdrive_search_query.render_content(
                                                    self.i18n.get("gdrive.search_placeholder"),
                                                    !self.gdrive_show_setup,
                                                    self.cursor_blink_visible,
                                                    11.5,
                                                    fg,
                                                    caret_color,
                                                    selection_bg,
                                                ))
                                        )
                                        .children(if !self.gdrive_search_query.is_empty() {
                                            Some(
                                                div()
                                                    .px_1()
                                                    .text_size(px(11.0))
                                                    .text_color(with_alpha(fg, 0.6))
                                                    .cursor_pointer()
                                                    .hover(|s| s.text_color(fg))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                                        this.gdrive_search_query.clear();
                                                        this.load_gdrive_files(cx);
                                                        this.focus(window, cx);
                                                        cx.stop_propagation();
                                                    }))
                                                    .child("✕")
                                            )
                                        } else {
                                            None
                                        })
                                )
                        )
                        // File list container
                        .child(
                            div()
                                .id("gdrive-file-list")
                                .flex_grow()
                                .min_h(px(220.0))
                                .max_h(px(340.0))
                                .overflow_y_scroll()
                                .bg(input_bg)
                                .border_1()
                                .border_color(border_color)
                                .rounded_md()
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                    this.focus(window, cx);
                                    cx.stop_propagation();
                                }))
                                .children(if self.gdrive_loading {
                                    vec![
                                        div()
                                            .p_4()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(13.0))
                                            .text_color(with_alpha(fg, 0.6))
                                            .child("Loading...")
                                    ]
                                } else if self.gdrive_items.is_empty() {
                                    vec![
                                        div()
                                            .p_4()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(13.0))
                                            .text_color(with_alpha(fg, 0.5))
                                            .child("No files found")
                                    ]
                                } else {
                                    self.gdrive_items.iter().enumerate().map(|(idx, item)| {
                                        let is_selected = idx == self.gdrive_selected_idx;
                                        let is_folder = item.is_folder;
                                        let is_openable = item.is_openable();
                                        let icon = if is_folder { "📁 " } else { "📄 " };
                                        let size_str = item.size.map(|s| self.format_size(s)).unwrap_or_else(|| if is_folder { "--".to_string() } else { "".to_string() });

                                        let row_text_color = if !is_openable {
                                            with_alpha(fg, 0.38)
                                        } else {
                                            fg
                                        };

                                        let row_size_color = if !is_openable {
                                            with_alpha(fg, 0.22)
                                        } else {
                                            with_alpha(fg, 0.5)
                                        };

                                        let mut row_el = div()
                                            .h(px(26.0))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .px_2()
                                            .text_size(px(12.0))
                                            .rounded_sm()
                                            .bg(if is_selected { led_color_to_gpui(theme.editor.selection) } else { hsla(0.,0.,0.,0.).into() })
                                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                                                this.focus(window, cx);
                                                cx.stop_propagation();
                                                this.gdrive_selected_idx = idx;
                                                this.open_selected_gdrive_item(cx);
                                            }))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .text_color(row_text_color)
                                                    .child(icon)
                                                    .child(item.name.clone())
                                            )
                                            .child(
                                                div()
                                                    .text_color(row_size_color)
                                                    .text_size(px(11.0))
                                                    .child(size_str)
                                            );

                                        if is_openable {
                                            row_el = row_el.cursor_pointer().hover(|s| s.bg(with_alpha(fg, 0.08)));
                                        } else {
                                            row_el = row_el.hover(|s| s.bg(with_alpha(fg, 0.03)));
                                        }

                                        row_el
                                    }).collect()
                                })
                        )
                        .children(self.gdrive_error.as_ref().map(|err| {
                            div()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .p_2p5()
                                .rounded_md()
                                .bg(with_alpha(gpui::rgb(0xff5555), 0.08))
                                .border_1()
                                .border_color(with_alpha(gpui::rgb(0xff5555), 0.25))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(gpui::rgb(0xff5555))
                                        .child(format!("⚠ {}", err))
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_3()
                                        .pt_1()
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(accent)
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.8))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.load_gdrive_files(cx);
                                                }))
                                                .child(self.i18n.get("gdrive.retry_btn").to_string())
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(accent)
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.8))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                                                    cx.stop_propagation();
                                                    let _ = zee_core::selfupdate::open_url("https://console.cloud.google.com/apis/library/drive.googleapis.com");
                                                }))
                                                .child(self.i18n.get("gdrive.open_gcp_api_btn").to_string())
                                        )
                                )
                        }))
                        // Footer buttons
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .items_center()
                                .mt_1()
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(with_alpha(fg, 0.5))
                                        .child("Press Enter or double-click to open")
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            div()
                                                .h(px(28.0))
                                                .px_3()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .rounded_md()
                                                .bg(button_bg)
                                                .text_size(px(12.0))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(button_hover))
                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.close(cx);
                                                }))
                                                .child(self.i18n.get("dialog.cancel").to_string())
                                        )
                                        .child({
                                            let cur_item_openable = self.gdrive_items.get(self.gdrive_selected_idx).map(|it| it.is_openable()).unwrap_or(false);
                                            if cur_item_openable {
                                                div()
                                                    .h(px(28.0))
                                                    .px_4()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded_md()
                                                    .bg(accent)
                                                    .text_color(gpui::rgb(0xffffff))
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .cursor_pointer()
                                                    .hover(|s| s.opacity(0.9))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.open_selected_gdrive_item(cx);
                                                    }))
                                                    .child(self.i18n.get("gdrive.open").to_string())
                                            } else {
                                                div()
                                                    .h(px(28.0))
                                                    .px_4()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded_md()
                                                    .bg(with_alpha(accent, 0.35))
                                                    .text_color(with_alpha(gpui::rgb(0xffffff), 0.5))
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(self.i18n.get("gdrive.open").to_string())
                                            }
                                        })
                                )
                        );
                }

                content
            }
        }
    }

    fn format_size(&self, size: u64) -> String {
        if size < 1024 {
            format!("{} B", size)
        } else if size < 1024 * 1024 {
            format!("{:.1} KB", size as f32 / 1024.0)
        } else {
            format!("{:.1} MB", size as f32 / (1024.0 * 1024.0))
        }
    }

    fn render_fuzzy_finder(&self, cx: &mut Context<Self>) -> Div {
        let workspace = self.workspace.read(cx);
        let theme = &workspace.theme;
        let fg = led_color_to_gpui(theme.editor.foreground);
        let accent = led_color_to_gpui(theme.syntax.keyword.unwrap_or(theme.editor.cursor));
        let caret_color = led_color_to_gpui(theme.editor.cursor);
        let selection_bg = with_alpha(led_color_to_gpui(theme.editor.selection), 0.75);
        let button_bg = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.1);
        let button_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.2);
        let border_color = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.35);
        let input_bg = led_color_to_gpui(theme.editor.background);
        let root = &workspace.file_tree.root_path;

        let mut list = div()
            .id("fuzzy-list")
            .track_scroll(&self.fuzzy_scroll_handle)
            .w_full()
            .h(px(320.0))
            .overflow_y_scroll()
            .bg(input_bg)
            .border_1()
            .border_color(border_color)
            .rounded_md()
            .p_1()
            .flex()
            .flex_col()
            .gap_0p5();

        if self.fuzzy_filtered_files.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .flex()
                    .justify_center()
                    .text_color(with_alpha(fg, 0.45))
                    .text_size(px(13.0))
                    .child(if self.input.is_empty() { "No files in workspace" } else { "No matching files" })
            );
        } else {
            for (i, path) in self.fuzzy_filtered_files.iter().enumerate() {
                let is_selected = i == self.fuzzy_selected_idx;
                let rel_path = path.strip_prefix(root).unwrap_or(path);
                let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| rel_path.to_string_lossy().to_string());
                let parent_dir = rel_path.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();

                let item_bg = if is_selected {
                    with_alpha(accent, 0.2)
                } else {
                    gpui::rgba(0x00000000)
                };

                let item = div()
                    .id(ElementId::NamedInteger("fuzzy-item".into(), i as u64))
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded_sm()
                    .bg(item_bg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(button_hover))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        this.fuzzy_selected_idx = i;
                        this.confirm(cx);
                    }))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(if is_selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                    .text_color(if is_selected { accent } else { fg })
                                    .child(file_name)
                            )
                            .child(
                                if !parent_dir.is_empty() {
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(with_alpha(fg, 0.45))
                                        .child(parent_dir)
                                } else {
                                    div()
                                }
                            )
                    );
                list = list.child(item);
            }
        }

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.i18n.get("dialog.fuzzy_finder").to_string())
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(with_alpha(fg, 0.5))
                            .child(format!("{} files", self.fuzzy_filtered_files.len()))
                    )
            )
            .child(
                div()
                    .h(px(34.0))
                    .bg(input_bg)
                    .border_1()
                    .border_color(border_color)
                    .rounded_md()
                    .px_3()
                    .flex()
                    .items_center()
                    .child(self.input.render_content(
                        self.i18n.get("dialog.fuzzy_finder_placeholder"),
                        true,
                        self.cursor_blink_visible,
                        13.0,
                        fg,
                        caret_color,
                        selection_bg,
                    ))
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .mt_1()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(with_alpha(fg, 0.45))
                            .child("↑↓ to navigate · Enter to open · Esc to cancel")
                    )
                    .child(
                        div()
                            .h(px(28.0))
                            .px_3()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .bg(button_bg)
                            .text_size(px(12.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(button_hover))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                            .child(self.i18n.get("dialog.cancel").to_string())
                    )
            )
    }

    fn render_project_search(&self, cx: &mut Context<Self>) -> Div {
        let workspace = self.workspace.read(cx);
        let theme = &workspace.theme;
        let fg = led_color_to_gpui(theme.editor.foreground);
        let accent = led_color_to_gpui(theme.syntax.keyword.unwrap_or(theme.editor.cursor));
        let caret_color = led_color_to_gpui(theme.editor.cursor);
        let selection_bg = with_alpha(led_color_to_gpui(theme.editor.selection), 0.75);
        let button_bg = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.1);
        let button_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.2);
        let border_color = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.35);
        let input_bg = led_color_to_gpui(theme.editor.background);

        let mut list = div()
            .id("project-search-list")
            .track_scroll(&self.project_search_scroll_handle)
            .w_full()
            .h(px(350.0))
            .overflow_y_scroll()
            .bg(input_bg)
            .border_1()
            .border_color(border_color)
            .rounded_md()
            .p_1()
            .flex()
            .flex_col()
            .gap_0p5();

        if self.input.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .flex()
                    .justify_center()
                    .text_color(with_alpha(fg, 0.45))
                    .text_size(px(13.0))
                    .child(self.i18n.get("dialog.project_search_placeholder").to_string())
            );
        } else if self.project_search_matches.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .flex()
                    .justify_center()
                    .text_color(with_alpha(fg, 0.45))
                    .text_size(px(13.0))
                    .child("No matches found")
            );
        } else {
            for (i, m) in self.project_search_matches.iter().enumerate() {
                let is_selected = i == self.project_search_selected_idx;
                let loc_str = format!("{}:{}:{}", m.rel_path, m.line_number, m.col + 1);

                let item_bg = if is_selected {
                    with_alpha(accent, 0.2)
                } else {
                    gpui::rgba(0x00000000)
                };

                let item = div()
                    .id(ElementId::NamedInteger("search-item".into(), i as u64))
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded_sm()
                    .bg(item_bg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(button_hover))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        this.project_search_selected_idx = i;
                        this.confirm(cx);
                    }))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(if is_selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if is_selected { accent } else { with_alpha(fg, 0.8) })
                            .child(loc_str)
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(fg)
                            .child(m.line_text.trim().to_string())
                    );
                list = list.child(item);
            }
        }

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.i18n.get("dialog.project_search").to_string())
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(with_alpha(fg, 0.5))
                            .child(format!("{} matches", self.project_search_matches.len()))
                    )
            )
            .child(
                div()
                    .h(px(34.0))
                    .bg(input_bg)
                    .border_1()
                    .border_color(border_color)
                    .rounded_md()
                    .px_3()
                    .flex()
                    .items_center()
                    .child(self.input.render_content(
                        self.i18n.get("dialog.project_search_placeholder"),
                        true,
                        self.cursor_blink_visible,
                        13.0,
                        fg,
                        caret_color,
                        selection_bg,
                    ))
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .mt_1()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(with_alpha(fg, 0.45))
                            .child("↑↓ to navigate · Enter to jump · Esc to cancel")
                    )
                    .child(
                        div()
                            .h(px(28.0))
                            .px_3()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .bg(button_bg)
                            .text_size(px(12.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(button_hover))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close(cx)))
                            .child(self.i18n.get("dialog.cancel").to_string())
                    )
            )
    }
}

