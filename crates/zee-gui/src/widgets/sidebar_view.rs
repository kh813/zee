use std::cell::RefCell;
use std::rc::Rc;
use gpui::*;
use gpui::prelude::FluentBuilder;
use crate::workspace::{Workspace, SidebarTab};
use crate::widgets::{led_color_to_gpui, ui_font_family, with_alpha};
use zee_core::outline::{self, FlatOutlineItem, OutlineNode};
use zee_core::file_tree::FlatFileItem;
use zee_core::i18n::I18n;

#[derive(Clone)]
struct ActiveFileProps {
    #[allow(dead_code)]
    file_name: String,
    size_str: String,
    lines: usize,
    chars: usize,
    encoding: &'static str,
    line_ending: &'static str,
}

fn format_file_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SidebarContextVcsCapabilities {
    /// True only when right-clicking an uninitialized custom workspace root folder
    /// (never on subfolders, never inside an existing repository, never on default home dir).
    pub can_init: bool,
    /// True when the workspace is an initialized repository.
    pub can_repo_actions: bool,
    /// True when right-clicking a non-root file or subfolder inside an initialized repository.
    pub can_path_actions: bool,
}

/// Determines which VCS actions are legal for a sidebar context menu target.
/// Prevents nested initialization inside an existing repository, disallows initialization on
/// subfolders, and protects the default home directory from accidental initialization.
pub fn resolve_sidebar_context_vcs_capabilities(
    is_root: bool,
    has_custom_root: bool,
    is_repo: bool,
) -> SidebarContextVcsCapabilities {
    SidebarContextVcsCapabilities {
        can_init: is_root && has_custom_root && !is_repo,
        can_repo_actions: is_repo,
        can_path_actions: !is_root && is_repo,
    }
}

pub enum SidebarEvent {
    NewFile(std::path::PathBuf),
    NewFolder(std::path::PathBuf),
    OpenAsRoot(std::path::PathBuf),
    Rename(std::path::PathBuf),
    Delete(std::path::PathBuf),
    Refresh,
    ToggleShowHidden,
    VcsAction {
        action_id: String,
        repo_root: std::path::PathBuf,
        path: std::path::PathBuf,
        is_root: bool,
        is_dir: bool,
        is_repo: bool,
    },
    VcsCommitClick { hash: String },
}

impl EventEmitter<SidebarEvent> for SidebarView {}

pub struct SidebarContextMenu {
    pub path: std::path::PathBuf,
    pub is_dir: bool,
    pub is_root: bool,
    pub position: Point<Pixels>,
    pub vcs_repo_root: std::path::PathBuf,
    pub vcs_is_root: bool,
    pub vcs_is_repo: bool,
    pub vcs_actions: Vec<zee_core::vcs::VcsActionItem>,
    pub vcs_loading: bool,
    pub generation: u64,
}

pub struct SidebarView {
    pub workspace: Entity<Workspace>,
    pub i18n: I18n,
    pub focus_handle: FocusHandle,
    pub show_properties: bool,
    pub is_hidden_hovered: bool,
    pub context_menu: Option<SidebarContextMenu>,
    context_menu_generation: u64,
    sidebar_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
}

impl SidebarView {
    pub fn new(workspace: Entity<Workspace>, i18n: I18n, cx: &mut Context<Self>) -> Self {
        cx.observe(&workspace, |_, _, cx| {
            cx.notify();
        }).detach();

        Self {
            workspace,
            i18n,
            focus_handle: cx.focus_handle(),
            show_properties: true,
            is_hidden_hovered: false,
            context_menu: None,
            context_menu_generation: 0,
            sidebar_bounds: Rc::new(RefCell::new(None)),
        }
    }

    fn open_context_menu(
        &mut self,
        path: std::path::PathBuf,
        is_dir: bool,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.context_menu_generation = self.context_menu_generation.wrapping_add(1);
        let gen = self.context_menu_generation;

        let (root_path, has_custom_root, is_repo, vcs_source, lang) = {
            let ws = self.workspace.read(cx);
            (
                ws.file_tree.root_path.clone(),
                ws.has_custom_root,
                ws.vcs_is_repo,
                ws.plugin_manager.vcs_plugin_source(),
                I18n::resolve_lang(&ws.config.language),
            )
        };
        let is_root = zee_core::vcs::paths_refer_to_same_dir(&path, &root_path);
        let should_query_vcs = vcs_source.is_some();

        self.context_menu = Some(SidebarContextMenu {
            path: path.clone(),
            is_dir,
            is_root,
            position,
            vcs_repo_root: root_path.clone(),
            vcs_is_root: is_root,
            vcs_is_repo: is_repo,
            vcs_actions: Vec::new(),
            vcs_loading: should_query_vcs,
            generation: gen,
        });
        cx.notify();

        if let Some(vcs) = vcs_source {
            let root_for_bg = root_path.clone();
            let path_for_bg = path.clone();
            let probe_dir = if is_dir {
                path
            } else {
                path.parent().unwrap_or(&root_path).to_path_buf()
            };
            let bg_executor = cx.background_executor().clone();
            cx.spawn(move |this_weak: WeakEntity<Self>, cx: &mut AsyncApp| {
                let mut cx = cx.clone();
                async move {
                    let (live_status, effective_root, effective_is_root, live_is_repo, filtered) = bg_executor
                        .spawn(async move {
                            // Always probe live VCS repo state starting from `probe_dir` off the UI
                            // thread so both single-repo workspaces AND multi-repo parent folders
                            // (e.g. `Documents/` containing `blog-drafts/.git`) resolve the nearest
                            // enclosing repository accurately and never show stale `git init`.
                            let live_status = vcs.vcs_status(&probe_dir, 50).ok();
                            let live_is_repo = live_status
                                .as_ref()
                                .map(|s| s.is_repo)
                                .unwrap_or(false);
                            let has_nested_repos = live_status
                                .as_ref()
                                .map(|s| s.has_nested_repos)
                                .unwrap_or(false);
                            let effective_root = if live_is_repo {
                                live_status
                                    .as_ref()
                                    .filter(|s| !s.repo_root.is_empty())
                                    .map(|s| std::path::PathBuf::from(&s.repo_root))
                                    .unwrap_or_else(|| probe_dir.clone())
                            } else {
                                root_for_bg.clone()
                            };
                            let effective_is_root = if live_is_repo {
                                zee_core::vcs::paths_refer_to_same_dir(&path_for_bg, &effective_root)
                            } else {
                                is_root
                            };
                            let live_caps = resolve_sidebar_context_vcs_capabilities(
                                effective_is_root,
                                has_custom_root && !has_nested_repos,
                                live_is_repo,
                            );
                            if !live_caps.can_init && !live_caps.can_repo_actions {
                                return (live_status, effective_root, effective_is_root, live_is_repo, Vec::new());
                            }
                            let action_ctx = zee_core::vcs::VcsActionContext {
                                root: effective_root.to_string_lossy().into_owned(),
                                target_path: path_for_bg.to_string_lossy().into_owned(),
                                is_root: effective_is_root,
                                is_dir,
                                has_custom_root: has_custom_root && !has_nested_repos,
                                is_repo: live_is_repo,
                                lang,
                            };
                            let actions = vcs.vcs_actions(&action_ctx).unwrap_or_default();
                            // Host-side safety guard: never expose `init_snapshot` outside an
                            // uninitialized custom workspace root without nested repos.
                            let allow_init = live_caps.can_init;
                            let filtered: Vec<_> = actions
                                .into_iter()
                                .filter(|item| allow_init || item.id != "init_snapshot")
                                .collect();
                            (live_status, effective_root, effective_is_root, live_is_repo, filtered)
                        })
                        .await;

                    let _ = this_weak.update(&mut cx, |view, cx| {
                        // Sync Workspace VCS status if the probed target matches the active probe dir
                        if let Some(status) = live_status {
                            let should_sync = {
                                let ws = view.workspace.read(cx);
                                let active_probe = ws.active_vcs_probe_dir();
                                zee_core::vcs::paths_refer_to_same_dir(&active_probe, &root_path)
                                    && is_root
                                    && (ws.vcs_is_repo != status.is_repo
                                        || ws.vcs_has_nested_repos != status.has_nested_repos
                                        || ws.vcs_branch != status.branch
                                        || ws.vcs_commits != status.commits)
                            };
                            if should_sync {
                                view.workspace.update(cx, |w, cx| {
                                    w.set_vcs_status(status);
                                    cx.notify();
                                });
                            }
                        }
                        if let Some(menu) = view.context_menu.as_mut() {
                            if menu.generation == gen {
                                menu.vcs_repo_root = effective_root;
                                menu.vcs_is_root = effective_is_root;
                                menu.vcs_is_repo = live_is_repo;
                                menu.vcs_actions = filtered;
                                menu.vcs_loading = false;
                                cx.notify();
                            }
                        }
                    });
                }
            })
            .detach();
        }
    }

    fn toggle_outline_node(nodes: &mut [OutlineNode], line: usize) -> bool {
        for node in nodes.iter_mut() {
            if node.line == line {
                node.is_expanded = !node.is_expanded;
                return true;
            }
            if Self::toggle_outline_node(&mut node.children, line) {
                return true;
            }
        }
        false
    }
}

impl Render for SidebarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (active_tab, show_vcs, vcs_is_repo, vcs_repo_root, vcs_has_nested_repos, has_custom_root, vcs_branch, vcs_commits, is_right_sidebar, show_hidden, bg_color, text_color, active_fg, muted_fg, border_color, hover_bg, sel_bg, file_items, active_path, outline_nodes, active_props, root_path) = {
            let workspace = self.workspace.read(cx);
            let theme = &workspace.theme;

            let bg_color = led_color_to_gpui(theme.ui.panel_bg);
            let text_color = led_color_to_gpui(theme.ui.panel_fg);
            let active_fg = led_color_to_gpui(theme.syntax.keyword.unwrap_or(theme.ui.menu_item_active_fg));
            let muted_fg = with_alpha(text_color, 0.55);
            let border_color = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.35);
            let hover_bg = with_alpha(led_color_to_gpui(theme.editor.selection), 0.5);
            let sel_bg = with_alpha(led_color_to_gpui(theme.editor.selection), 0.85);

            let show_vcs = workspace.should_show_vcs_history_tab();
            let vcs_is_repo = workspace.vcs_is_repo;
            let vcs_repo_root = workspace.vcs_repo_root.clone();
            let vcs_has_nested_repos = workspace.vcs_has_nested_repos;
            let has_custom_root = workspace.has_custom_root;
            let vcs_branch = workspace.vcs_branch.clone();
            let vcs_commits = workspace.vcs_commits.clone();
            let active_tab = if workspace.sidebar_tab == SidebarTab::History && !show_vcs {
                SidebarTab::Files
            } else {
                workspace.sidebar_tab
            };
            let is_right_sidebar = workspace.config.sidebar_position != "left";
            let show_hidden = workspace.file_tree.show_hidden;
            let file_items = workspace.file_tree.flatten();
            let active_path = workspace.active_editor().and_then(|e| e.path.clone());
            let outline_nodes = workspace.outline_nodes.clone();

            let active_props = workspace.active_editor().map(|editor| {
                let file_name = editor.path.as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| self.i18n.get("status.no_name").to_string());

                // Avoid synchronous `std::fs::metadata` on every UI render frame: use the cached
                // on-disk byte size when clean, and the live in-memory byte length when modified.
                let bytes = if !editor.is_modified() {
                    editor
                        .disk_snapshot
                        .map(|s| s.len as usize)
                        .unwrap_or_else(|| editor.rope.len_bytes())
                } else {
                    editor.rope.len_bytes()
                };

                ActiveFileProps {
                    file_name,
                    size_str: format_file_size(bytes),
                    lines: editor.rope.len_lines(),
                    chars: editor.rope.len_chars(),
                    encoding: editor.encoding.name(),
                    line_ending: editor.line_ending.name(),
                }
            });

            let root_path = workspace.file_tree.root_path.clone();

            (active_tab, show_vcs, vcs_is_repo, vcs_repo_root, vcs_has_nested_repos, has_custom_root, vcs_branch, vcs_commits, is_right_sidebar, show_hidden, bg_color, text_color, active_fg, muted_fg, border_color, hover_bg, sel_bg, file_items, active_path, outline_nodes, active_props, root_path)
        };

        // Render header tabs
        let header = div()
            .h(px(32.0))
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .px_2()
            .border_b_1()
            .border_color(border_color)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(if active_tab == SidebarTab::Files { active_fg } else { muted_fg })
                            .font_weight(if active_tab == SidebarTab::Files { FontWeight::BOLD } else { FontWeight::NORMAL })
                            .bg(if active_tab == SidebarTab::Files { with_alpha(active_fg, 0.12) } else { Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 } })
                            .hover(move |s| s.bg(with_alpha(active_fg, 0.18)))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                this.workspace.update(cx, |w, cx| {
                                    w.sidebar_tab = SidebarTab::Files;
                                    cx.notify();
                                });
                            }))
                            .child("Files")
                    )
                    .when(show_vcs, |el| {
                        el.child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .text_color(if active_tab == SidebarTab::History { active_fg } else { muted_fg })
                                .font_weight(if active_tab == SidebarTab::History { FontWeight::BOLD } else { FontWeight::NORMAL })
                                .bg(if active_tab == SidebarTab::History { with_alpha(active_fg, 0.12) } else { Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 } })
                                .hover(move |s| s.bg(with_alpha(active_fg, 0.18)))
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                    this.workspace.update(cx, |w, cx| {
                                        w.sidebar_tab = SidebarTab::History;
                                        cx.notify();
                                    });
                                }))
                                .child(self.i18n.get("sidebar.history_tab").to_string())
                        )
                    })
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(if active_tab == SidebarTab::Outline { active_fg } else { muted_fg })
                            .font_weight(if active_tab == SidebarTab::Outline { FontWeight::BOLD } else { FontWeight::NORMAL })
                            .bg(if active_tab == SidebarTab::Outline { with_alpha(active_fg, 0.12) } else { Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 } })
                            .hover(move |s| s.bg(with_alpha(active_fg, 0.18)))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                this.workspace.update(cx, |w, cx| {
                                    w.sidebar_tab = SidebarTab::Outline;
                                    w.update_outline();
                                    cx.notify();
                                });
                            }))
                            .child("Outline")
                    )
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(active_tab == SidebarTab::Files, |h| {
                        h.child(
                            div()
                                .id("sidebar-hidden-toggle")
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(if show_hidden { with_alpha(active_fg, 0.15) } else { Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 } })
                                .hover(move |s| s.bg(with_alpha(active_fg, 0.22)))
                                .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                                    cx.emit(SidebarEvent::ToggleShowHidden);
                                }))
                                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                    if this.is_hidden_hovered != *hovered {
                                        this.is_hidden_hovered = *hovered;
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(if show_hidden { active_fg } else { muted_fg })
                                        .child(".*")
                                )
                        )
                    })
                    .child(
                        div()
                            .px_1()
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(muted_fg)
                            .hover(move |s| s.text_color(active_fg))
                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                                cx.emit(SidebarEvent::Refresh);
                            }))
                            .child("↻")
                    )
            );

        let root_is_repo = vcs_is_repo && self.workspace.read(cx).vcs_root_is_workspace_root;
        let content = match active_tab {
            SidebarTab::Files => self.render_files(&root_path, root_is_repo, &vcs_branch, file_items, active_path.as_ref(), text_color, active_fg, muted_fg, border_color, hover_bg, sel_bg, cx).into_any_element(),
            SidebarTab::Outline => self.render_outline(&outline_nodes, text_color, active_fg, muted_fg, hover_bg, cx).into_any_element(),
            SidebarTab::History => self.render_vcs_history_panel(&root_path, vcs_repo_root.as_deref(), vcs_is_repo, vcs_has_nested_repos, has_custom_root, &vcs_branch, &vcs_commits, text_color, active_fg, muted_fg, border_color, hover_bg, cx).into_any_element(),
        };

        let sidebar_bounds_cell = self.sidebar_bounds.clone();
        let mut container = div()
            .relative()
            .w(px(240.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(bg_color)
            .border_color(border_color)
            .font_family(ui_font_family())
            .track_focus(&self.focus_handle)
            .child(
                canvas(
                    move |bounds, _, _| {
                        *sidebar_bounds_cell.borrow_mut() = Some(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        if is_right_sidebar {
            container = container.border_l_1();
        } else {
            container = container.border_r_1();
        }

        let properties_panel = self.render_file_properties(
            active_props,
            text_color,
            muted_fg,
            border_color,
            hover_bg,
            cx,
        );

        let mut res = container
            .child(header)
            .child(
                div()
                    .id("sidebar-content-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .overflow_x_scroll()
                    .py_1()
                    .child(content)
            )
            .child(properties_panel);

        if let Some(ctx_menu) = &self.context_menu {
            let ctx_path = ctx_menu.path.clone();
            let p_open_root = ctx_path.clone();
            let p_new_file = ctx_path.clone();
            let p_new_folder = ctx_path.clone();
            let p_rename = ctx_path.clone();
            let p_delete = ctx_path.clone();
            let is_dir = ctx_menu.is_dir;
            let is_root = ctx_menu.is_root;
            let click_pos = ctx_menu.position;
            let vcs_repo_root = ctx_menu.vcs_repo_root.clone();
            let vcs_is_root = ctx_menu.vcs_is_root;
            let vcs_is_repo = ctx_menu.vcs_is_repo;
            let vcs_actions = ctx_menu.vcs_actions.clone();
            let vcs_loading = ctx_menu.vcs_loading;

            // Convert window-space click position into sidebar-local coordinates and clamp
            // within the rendered sidebar bounds so lower items are never clipped off-screen.
            let menu_width = px(220.0);
            let bounds_opt = *self.sidebar_bounds.borrow();
            let (local_x, local_y, sidebar_width, sidebar_height) = if let Some(b) = bounds_opt {
                (
                    click_pos.x - b.origin.x,
                    click_pos.y - b.origin.y,
                    b.size.width.max(px(240.0)),
                    b.size.height,
                )
            } else {
                (click_pos.x, click_pos.y, px(240.0), px(600.0))
            };
            let has_vcs_section = show_vcs && (vcs_loading || !vcs_actions.is_empty());
            let mut item_count = 0usize;
            if is_dir && !is_root { item_count += 1; }
            if is_dir { item_count += 2; }
            if !is_root { item_count += 2; }
            if has_vcs_section {
                item_count += if vcs_loading { 1 } else { vcs_actions.len() };
            }
            let est_menu_height = px((item_count as f32 * 28.0) + if has_vcs_section { 20.0 } else { 12.0 });
            let pos_x = local_x.clamp(px(4.0), (sidebar_width - menu_width - px(4.0)).max(px(4.0)));
            let max_y = (sidebar_height - est_menu_height - px(4.0)).max(px(32.0));
            let pos_y = local_y.clamp(px(32.0), max_y);

            let menu = div()
                .absolute()
                .top(pos_y)
                .left(pos_x)
                .w(menu_width)
                .occlude()
                .bg(bg_color)
                .border_1()
                .border_color(border_color)
                .rounded_md()
                .shadow_md()
                .p_1()
                .flex()
                .flex_col()
                .gap_0p5()
                .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.context_menu = None;
                    if event.button == MouseButton::Left {
                        cx.stop_propagation();
                    }
                    cx.notify();
                }))
                .when(is_dir && !is_root, |m| {
                    m.child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.context_menu = None;
                                cx.emit(SidebarEvent::OpenAsRoot(p_open_root.clone()));
                            }))
                            .child(format!("📂 {}", self.i18n.get("sidebar.open_as_root")))
                    )
                })
                .when(is_dir, |m| {
                    m.child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.context_menu = None;
                                cx.emit(SidebarEvent::NewFile(p_new_file.clone()));
                            }))
                            .child(format!("📄 {}", self.i18n.get("sidebar.new_file")))
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.context_menu = None;
                                cx.emit(SidebarEvent::NewFolder(p_new_folder.clone()));
                            }))
                            .child(format!("📁 {}", self.i18n.get("sidebar.new_folder")))
                    )
                })
                .when(!is_root, |m| {
                    m.child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.context_menu = None;
                                cx.emit(SidebarEvent::Rename(p_rename.clone()));
                            }))
                            .child(format!("✏️ {}", self.i18n.get("sidebar.rename")))
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.context_menu = None;
                                cx.emit(SidebarEvent::Delete(p_delete.clone()));
                            }))
                            .child(format!("🗑️ {}", self.i18n.get("sidebar.delete")))
                    )
                })
                .when(has_vcs_section, |m| {
                    let mut m = m.child(div().h(px(1.0)).my_1().bg(border_color));
                    if vcs_loading {
                        m = m.child(
                            div()
                                .px_2()
                                .py_1()
                                .text_size(px(11.0))
                                .text_color(muted_fg)
                                .child(self.i18n.get("sidebar.vcs_loading").to_string())
                        );
                    } else {
                        for item in vcs_actions {
                            let action_id = item.id;
                            let p = ctx_path.clone();
                            let r = vcs_repo_root.clone();
                            m = m.child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .text_size(px(12.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.context_menu = None;
                                        cx.emit(SidebarEvent::VcsAction {
                                            action_id: action_id.clone(),
                                            repo_root: r.clone(),
                                            path: p.clone(),
                                            is_root: vcs_is_root,
                                            is_dir,
                                            is_repo: vcs_is_repo,
                                        });
                                    }))
                                    .child(item.label)
                            );
                        }
                    }
                    m
                });

            res = res.child(menu);
        }

        if self.is_hidden_hovered && active_tab == SidebarTab::Files {
            let tooltip_text = if show_hidden {
                self.i18n.get("sidebar.hide_hidden").to_string()
            } else {
                self.i18n.get("sidebar.show_hidden").to_string()
            };

            let tooltip = div()
                .absolute()
                .top(px(34.0))
                .right(px(12.0))
                .px_2()
                .py_1()
                .bg(bg_color)
                .border_1()
                .border_color(border_color)
                .rounded_md()
                .shadow_md()
                .text_size(px(11.0))
                .text_color(text_color)
                .child(tooltip_text);

            res = res.child(tooltip);
        }

        res
    }
}

impl SidebarView {
    #[allow(clippy::too_many_arguments)]
    fn render_files(
        &self,
        root_path: &std::path::Path,
        vcs_is_repo: bool,
        vcs_branch: &str,
        items: Vec<FlatFileItem>,
        active_path: Option<&std::path::PathBuf>,
        text_color: Rgba,
        active_fg: Rgba,
        muted_fg: Rgba,
        border_color: Rgba,
        hover_bg: Rgba,
        sel_bg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let root_name = root_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root_path.to_string_lossy().into_owned());
        let root_for_right_click = root_path.to_path_buf();
        let branch_badge = if vcs_is_repo && !vcs_branch.is_empty() {
            Some(format!("🌿 {}", vcs_branch))
        } else {
            None
        };

        let root_row = div()
            .h(px(26.0))
            .min_w_full()
            .px_2()
            .mb_0p5()
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .border_b_1()
            .border_color(with_alpha(border_color, 0.6))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.open_context_menu(root_for_right_click.clone(), true, event.position, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().text_size(px(11.0)).child("📁"))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(text_color)
                            .truncate()
                            .child(root_name)
                    )
            )
            .children(branch_badge.map(|badge| {
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(with_alpha(active_fg, 0.12))
                    .text_size(px(10.0))
                    .text_color(active_fg)
                    .whitespace_nowrap()
                    .child(badge)
            }));

        // Exclude the root_node itself from the flattened list since `root_row` renders it at top.
        let child_items: Vec<FlatFileItem> = items
            .into_iter()
            .filter(|item| item.path != root_path)
            .collect();

        if child_items.is_empty() {
            return div()
                .min_w_full()
                .flex()
                .flex_col()
                .child(root_row)
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .text_size(px(12.0))
                        .text_color(muted_fg)
                        .child(self.i18n.get("sidebar.no_files").to_string())
                )
                .into_any_element();
        }

        div()
            .min_w_full()
            .flex()
            .flex_col()
            .child(root_row)
            .children(
                child_items.into_iter().map(|item| {
                    let path = item.path.clone();
                    let is_dir = item.is_dir;
                    let is_current = active_path.is_some_and(|p| *p == item.path);
                    let depth_px = px((item.depth.saturating_sub(1) as f32) * 14.0 + 8.0);

                    let item_fg = if is_current {
                        active_fg
                    } else if is_dir {
                        text_color
                    } else {
                        with_alpha(text_color, 0.85)
                    };

                    let icon = if is_dir {
                        if item.is_expanded { "▼" } else { "▶" }
                    } else {
                        "•"
                    };

                    let path_for_click = path.clone();
                    let path_for_right_click = path.clone();

                    div()
                        .h(px(24.0))
                        .min_w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .pl(depth_px)
                        .pr_2()
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(item_fg)
                        .font_weight(if is_current || is_dir { FontWeight::BOLD } else { FontWeight::NORMAL })
                        .bg(if is_current { sel_bg } else { Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 } })
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            if this.context_menu.is_some() {
                                this.context_menu = None;
                                cx.notify();
                                return;
                            }
                            let p = path_for_click.clone();
                            if is_dir {
                                this.workspace.update(cx, |w, cx| {
                                    w.file_tree.toggle_expand(&p);
                                    cx.notify();
                                });
                            } else {
                                let i18n = this.i18n.clone();
                                this.workspace.update(cx, |w, cx| {
                                    w.open_file_or_alert(&p, &i18n);
                                    cx.notify();
                                });
                            }
                        }))
                        .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.open_context_menu(path_for_right_click.clone(), is_dir, event.position, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(14.0))
                                        .flex_shrink_0()
                                        .text_size(px(10.0))
                                        .text_color(if is_dir { muted_fg } else { with_alpha(muted_fg, 0.4) })
                                        .child(icon)
                                )
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(item.name)
                                )
                        )
                })
            )
            .into_any_element()
    }

    fn render_outline(
        &self,
        outline_nodes: &[OutlineNode],
        text_color: Rgba,
        active_fg: Rgba,
        muted_fg: Rgba,
        hover_bg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut flat: Vec<FlatOutlineItem> = Vec::new();
        outline::flatten_outline(outline_nodes, 0, &mut flat);

        if flat.is_empty() {
            return div()
                .px_3()
                .py_2()
                .text_size(px(12.0))
                .text_color(muted_fg)
                .child(self.i18n.get("sidebar.no_headings").to_string())
                .into_any_element();
        }

        div()
            .min_w_full()
            .flex()
            .flex_col()
            .children(
                flat.into_iter().map(|item| {
                    let depth_px = px((item.depth as f32) * 14.0 + 8.0);
                    let target_line = item.line;
                    let has_children = item.has_children;

                    let prefix = if has_children {
                        if item.is_expanded { "▼" } else { "▶" }
                    } else {
                        "•"
                    };

                    let h_badge = format!("H{}", item.level);

                    div()
                        .h(px(24.0))
                        .min_w_full()
                        .flex()
                        .items_center()
                        .pl(depth_px)
                        .pr_2()
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(if item.level == 1 { active_fg } else { text_color })
                        .font_weight(if item.level <= 2 { FontWeight::BOLD } else { FontWeight::NORMAL })
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            this.workspace.update(cx, |w, cx| {
                                w.jump_to_line(target_line);
                                w.ensure_active_editor_cursor_visible(true);
                                cx.notify();
                            });
                        }))
                        .child(
                            div()
                                .w(px(14.0))
                                .flex_shrink_0()
                                .text_size(px(10.0))
                                .text_color(muted_fg)
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    if has_children {
                                        this.workspace.update(cx, |w, cx| {
                                            Self::toggle_outline_node(&mut w.outline_nodes, target_line);
                                            cx.notify();
                                        });
                                        cx.stop_propagation();
                                    }
                                }))
                                .child(prefix)
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.0))
                                .text_color(muted_fg)
                                .mr_1()
                                .child(h_badge)
                        )
                        .child(
                            div()
                                .whitespace_nowrap()
                                .child(item.title)
                        )
                })
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_vcs_history_panel(
        &self,
        root_path: &std::path::Path,
        vcs_repo_root: Option<&std::path::Path>,
        vcs_is_repo: bool,
        vcs_has_nested_repos: bool,
        has_custom_root: bool,
        cached_branch: &str,
        commits: &[zee_core::vcs::VcsCommitItem],
        text_color: Rgba,
        active_fg: Rgba,
        muted_fg: Rgba,
        border_color: Rgba,
        hover_bg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let display_root = vcs_repo_root.unwrap_or(root_path);
        let root_name = display_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| display_root.to_string_lossy().into_owned());
        let folder_bar = div()
            .w_full()
            .px_2p5()
            .py_1()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(with_alpha(border_color, 0.6))
            .child(div().text_size(px(10.5)).text_color(muted_fg).child("📁"))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted_fg)
                    .truncate()
                    .child(root_name.clone())
            );

        if !vcs_is_repo {
            let p_init = root_path.to_path_buf();
            let can_show_init = has_custom_root && !vcs_has_nested_repos;
            return div()
                .w_full()
                .flex()
                .flex_col()
                .child(folder_bar)
                .child(
                    div()
                        .w_full()
                        .px_3()
                        .py_6()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_color)
                                .child(self.i18n.get("sidebar.vcs_not_repo").to_string())
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(muted_fg)
                                .text_center()
                                .child(if vcs_has_nested_repos {
                                    self.i18n.get("sidebar.vcs_nested_repos_hint").to_string()
                                } else if has_custom_root {
                                    self.i18n.get("sidebar.vcs_init_hint").to_string()
                                } else {
                                    self.i18n.get("sidebar.vcs_open_folder_first").to_string()
                                })
                        )
                        .when(can_show_init, |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .bg(with_alpha(active_fg, 0.16))
                                    .border_1()
                                    .border_color(with_alpha(active_fg, 0.4))
                                    .cursor_pointer()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(active_fg)
                                    .hover(move |s| s.bg(with_alpha(active_fg, 0.26)))
                                    .on_mouse_down(MouseButton::Left, cx.listener(move |_this, _, _, cx| {
                                        cx.emit(SidebarEvent::VcsAction {
                                            action_id: "init_snapshot".to_string(),
                                            repo_root: p_init.clone(),
                                            path: p_init.clone(),
                                            is_root: true,
                                            is_dir: true,
                                            is_repo: false,
                                        });
                                    }))
                                    .child(format!("📸 {}", self.i18n.get("sidebar.vcs_init_btn")))
                            )
                        })
                )
                .into_any_element();
        }

        let branch = if cached_branch.is_empty() {
            "main".to_string()
        } else {
            cached_branch.to_string()
        };

        let p_snap = display_root.to_path_buf();
        let branch_bar = div()
            .w_full()
            .px_2p5()
            .py_1p5()
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(border_color)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(muted_fg)
                            .child("🌿")
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(text_color)
                            .truncate()
                            .max_w(px(100.0))
                            .child(branch)
                    )
            )
            .child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(with_alpha(active_fg, 0.14))
                    .border_1()
                    .border_color(with_alpha(active_fg, 0.35))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(active_fg)
                    .font_weight(FontWeight::MEDIUM)
                    .hover(move |s| s.bg(with_alpha(active_fg, 0.24)))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |_this, _, _, cx| {
                        cx.emit(SidebarEvent::VcsAction {
                            action_id: "snapshot".to_string(),
                            repo_root: p_snap.clone(),
                            path: p_snap.clone(),
                            is_root: true,
                            is_dir: true,
                            is_repo: true,
                        });
                    }))
                    .child(self.i18n.get("sidebar.history_take_snapshot").to_string())
            );

        if commits.is_empty() {
            return div()
                .w_full()
                .flex()
                .flex_col()
                .child(folder_bar)
                .child(branch_bar)
                .child(
                    div()
                        .px_3()
                        .py_3()
                        .text_size(px(11.5))
                        .text_color(muted_fg)
                        .child(self.i18n.get("sidebar.history_empty").to_string())
                )
                .into_any_element();
        }

        let commit_list = div()
            .w_full()
            .flex()
            .flex_col()
            .py_1()
            .children(
                commits.iter().cloned().map(|item| {
                    let has_hash = !item.hash.is_empty();
                    let hash_for_click = item.hash.clone();
                    div()
                        .w_full()
                        .px_2p5()
                        .py_1p5()
                        .border_b_1()
                        .border_color(with_alpha(border_color, 0.4))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .when(has_hash, |d| {
                            d.on_mouse_down(MouseButton::Left, cx.listener(move |_this, _, _, cx| {
                                cx.stop_propagation();
                                cx.emit(SidebarEvent::VcsCommitClick {
                                    hash: hash_for_click.clone(),
                                });
                            }))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .when(has_hash, |d| {
                                    d.child(
                                        div()
                                            .px_1()
                                            .py_0p5()
                                            .rounded_xs()
                                            .bg(with_alpha(active_fg, 0.12))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(active_fg)
                                            .child(item.hash)
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(muted_fg)
                                        .whitespace_nowrap()
                                        .child(item.time_ago)
                                )
                        )
                        .child(
                            div()
                                .pt_0p5()
                                .text_size(px(11.5))
                                .text_color(text_color)
                                .truncate()
                                .child(item.message)
                        )
                        .when(!item.author.is_empty(), |d| {
                            d.child(
                                div()
                                    .pt_0p5()
                                    .text_size(px(10.0))
                                    .text_color(muted_fg)
                                    .truncate()
                                    .child(format!("👤 {}", item.author))
                            )
                        })
                })
            );

        div()
            .w_full()
            .flex()
            .flex_col()
            .child(folder_bar)
            .child(branch_bar)
            .child(commit_list)
            .into_any_element()
    }

    fn render_file_properties(
        &self,
        props: Option<ActiveFileProps>,
        text_color: Rgba,
        muted_fg: Rgba,
        border_color: Rgba,
        hover_bg: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_expanded = self.show_properties;
        let title = self.i18n.get("sidebar.properties").to_string();

        let header = div()
            .h(px(26.0))
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .px_2()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.show_properties = !this.show_properties;
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(muted_fg)
                            .child(if is_expanded { "▼" } else { "▶" })
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(muted_fg)
                            .child(title)
                    )
            );

        let mut panel = div()
            .w_full()
            .flex_shrink_0()
            .border_t_1()
            .border_color(border_color)
            .child(header);

        if is_expanded {
            let body = if let Some(p) = props {
                let add_row = |label: String, val: String| {
                    div()
                        .h(px(20.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.0))
                        .child(
                            div()
                                .text_color(muted_fg)
                                .child(label)
                        )
                        .child(
                            div()
                                .text_color(text_color)
                                .font_weight(FontWeight::MEDIUM)
                                .truncate()
                                .max_w(px(135.0))
                                .child(val)
                        )
                };

                div()
                    .px_2p5()
                    .pb_2()
                    .pt_1()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(add_row(self.i18n.get("sidebar.prop_size").to_string(), p.size_str))
                    .child(add_row(self.i18n.get("sidebar.prop_lines").to_string(), format!("{}", p.lines)))
                    .child(add_row(self.i18n.get("sidebar.prop_chars").to_string(), format!("{}", p.chars)))
                    .child(add_row(self.i18n.get("sidebar.prop_encoding").to_string(), p.encoding.to_string()))
                    .child(add_row(self.i18n.get("sidebar.prop_line_ending").to_string(), p.line_ending.to_string()))
            } else {
                div()
                    .px_2p5()
                    .py_2()
                    .text_size(px(11.0))
                    .text_color(muted_fg)
                    .child(self.i18n.get("sidebar.no_file").to_string())
            };

            panel = panel.child(body);
        }

        panel
    }
}
