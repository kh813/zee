use std::path::{Path, PathBuf};
use crossterm::style::Color;
use unicode_width::UnicodeWidthChar;
use zee_core::file_tree::{FileTree, FlatFileItem};
use zee_core::outline::{self, FlatOutlineItem, OutlineNode};
use zee_core::theme::{self, Theme};
use crate::renderer::{Cell, Renderer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    Files,
    Outline,
}

pub enum SidebarAction {
    None,
    OpenFile(PathBuf),
    JumpToLine(usize),
    ToggleHidden,
}

pub struct Sidebar {
    pub visible: bool,
    pub active_tab: SidebarTab,
    #[allow(dead_code)]
    pub width: u16,

    // Plugin Manager
    pub plugin_manager: zee_core::plugin::PluginManager,

    // File Tree State
    pub file_tree: FileTree,
    pub selected_file_idx: usize,
    pub file_scroll_top: usize,

    // Outline State
    pub outline_nodes: Vec<OutlineNode>,
    pub selected_outline_idx: usize,
    pub outline_scroll_top: usize,

    // File Properties Panel State
    pub show_properties: bool,
}

#[derive(Debug, Clone)]
pub struct ActiveFileProps {
    pub file_name: String,
    pub size_str: String,
    pub lines: usize,
    pub chars: usize,
    pub encoding: String,
    pub line_ending: String,
}

pub fn format_file_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

impl Sidebar {
    pub fn new(root_path: PathBuf, visible: bool, show_hidden: bool) -> Self {
        let file_tree = if visible {
            FileTree::new(root_path, show_hidden)
        } else {
            FileTree::new_lazy(root_path, show_hidden)
        };
        let mut plugin_manager = zee_core::plugin::PluginManager::empty();
        if visible {
            plugin_manager.load_installed_plugins();
        }
        Self {
            visible,
            active_tab: SidebarTab::Files,
            width: 26,
            plugin_manager,
            file_tree,
            selected_file_idx: 0,
            file_scroll_top: 0,
            outline_nodes: Vec::new(),
            selected_outline_idx: 0,
            outline_scroll_top: 0,
            show_properties: true,
        }
    }

    pub fn ensure_initialized(&mut self) {
        if !self.file_tree.is_populated {
            self.file_tree.ensure_populated();
        }
    }

    pub fn ensure_plugins_loaded(&mut self) {
        if self.plugin_manager.is_empty() {
            self.reload_plugins();
        }
    }

    /// Update sidebar visibility and ensure the lazy `FileTree` is populated
    /// whenever the sidebar becomes visible. All code paths that reveal the
    /// sidebar should go through this method so hidden-at-startup trees are
    /// never rendered with an empty root node.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if self.visible {
            self.ensure_initialized();
        }
    }

    pub fn toggle_visibility(&mut self) {
        self.set_visible(!self.visible);
    }

    pub fn reload_plugins(&mut self) {
        self.plugin_manager = zee_core::plugin::PluginManager::new();
    }

    #[allow(dead_code)]
    pub fn set_root(&mut self, root_path: PathBuf) {
        self.file_tree = if self.visible {
            FileTree::new(root_path, self.file_tree.show_hidden)
        } else {
            FileTree::new_lazy(root_path, self.file_tree.show_hidden)
        };
        self.selected_file_idx = 0;
        self.file_scroll_top = 0;
    }

    fn clamp_file_selection(&mut self) {
        let len = self.flatten_files().len();
        if len == 0 {
            self.selected_file_idx = 0;
            self.file_scroll_top = 0;
        } else {
            self.selected_file_idx = self.selected_file_idx.min(len - 1);
            self.file_scroll_top = self.file_scroll_top.min(self.selected_file_idx);
        }
    }

    #[allow(dead_code)]
    pub fn refresh_files(&mut self) {
        self.file_tree.refresh();
        self.clamp_file_selection();
    }

    pub fn toggle_show_hidden(&mut self) -> bool {
        let res = self.file_tree.toggle_show_hidden();
        self.clamp_file_selection();
        res
    }

    pub fn update_outline(&mut self, text: &str, lang_or_ext: &str) {
        let nodes = outline::extract_outline(Some(&mut self.plugin_manager), lang_or_ext, text);
        self.outline_nodes = nodes;
        let flat = self.flatten_outline();
        if flat.is_empty() {
            self.selected_outline_idx = 0;
            self.outline_scroll_top = 0;
        } else {
            self.selected_outline_idx = self.selected_outline_idx.min(flat.len() - 1);
            self.outline_scroll_top = self.outline_scroll_top.min(self.selected_outline_idx);
        }
    }

    pub fn flatten_files(&self) -> Vec<FlatFileItem> {
        self.file_tree.flatten()
    }

    pub fn flatten_outline(&self) -> Vec<FlatOutlineItem> {
        let mut flat = Vec::new();
        outline::flatten_outline(&self.outline_nodes, 0, &mut flat);
        flat
    }

    pub fn select_prev(&mut self, _viewport_height: usize) {
        match self.active_tab {
            SidebarTab::Files => {
                let items = self.flatten_files();
                if !items.is_empty() && self.selected_file_idx > 0 {
                    self.selected_file_idx -= 1;
                    if self.selected_file_idx < self.file_scroll_top {
                        self.file_scroll_top = self.selected_file_idx;
                    }
                }
            }
            SidebarTab::Outline => {
                let items = self.flatten_outline();
                if !items.is_empty() && self.selected_outline_idx > 0 {
                    self.selected_outline_idx -= 1;
                    if self.selected_outline_idx < self.outline_scroll_top {
                        self.outline_scroll_top = self.selected_outline_idx;
                    }
                }
            }
        }
    }

    pub fn select_next(&mut self, viewport_height: usize) {
        match self.active_tab {
            SidebarTab::Files => {
                let items = self.flatten_files();
                if !items.is_empty() && self.selected_file_idx + 1 < items.len() {
                    self.selected_file_idx += 1;
                    if viewport_height > 0 && self.selected_file_idx >= self.file_scroll_top + viewport_height {
                        self.file_scroll_top = self.selected_file_idx - viewport_height + 1;
                    }
                }
            }
            SidebarTab::Outline => {
                let items = self.flatten_outline();
                if !items.is_empty() && self.selected_outline_idx + 1 < items.len() {
                    self.selected_outline_idx += 1;
                    if viewport_height > 0 && self.selected_outline_idx >= self.outline_scroll_top + viewport_height {
                        self.outline_scroll_top = self.selected_outline_idx - viewport_height + 1;
                    }
                }
            }
        }
    }

    pub fn handle_left(&mut self) {
        match self.active_tab {
            SidebarTab::Files => {
                let items = self.flatten_files();
                if let Some(item) = items.get(self.selected_file_idx) {
                    if item.is_dir && item.is_expanded {
                        let path = item.path.clone();
                        self.file_tree.toggle_expand(&path);
                    } else if item.depth > 0 {
                        // Jump to parent directory
                        let cur_depth = item.depth;
                        for i in (0..self.selected_file_idx).rev() {
                            if items[i].depth < cur_depth {
                                self.selected_file_idx = i;
                                if self.selected_file_idx < self.file_scroll_top {
                                    self.file_scroll_top = self.selected_file_idx;
                                }
                                break;
                            }
                        }
                    }
                }
            }
            SidebarTab::Outline => {
                let flat = self.flatten_outline();
                if let Some(item) = flat.get(self.selected_outline_idx) {
                    if item.has_children && item.is_expanded {
                        let target_line = item.line;
                        Self::toggle_outline_node(&mut self.outline_nodes, target_line);
                    } else if item.depth > 0 {
                        let cur_depth = item.depth;
                        for i in (0..self.selected_outline_idx).rev() {
                            if flat[i].depth < cur_depth {
                                self.selected_outline_idx = i;
                                if self.selected_outline_idx < self.outline_scroll_top {
                                    self.outline_scroll_top = self.selected_outline_idx;
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn handle_right(&mut self) {
        match self.active_tab {
            SidebarTab::Files => {
                let items = self.flatten_files();
                if let Some(item) = items.get(self.selected_file_idx) {
                    if item.is_dir && !item.is_expanded {
                        let path = item.path.clone();
                        self.file_tree.toggle_expand(&path);
                    }
                }
            }
            SidebarTab::Outline => {
                let flat = self.flatten_outline();
                if let Some(item) = flat.get(self.selected_outline_idx) {
                    if item.has_children && !item.is_expanded {
                        let target_line = item.line;
                        Self::toggle_outline_node(&mut self.outline_nodes, target_line);
                    }
                }
            }
        }
    }

    fn toggle_outline_node(nodes: &mut [OutlineNode], line: usize) -> bool {
        for node in nodes {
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

    pub fn activate_current(&mut self) -> SidebarAction {
        match self.active_tab {
            SidebarTab::Files => {
                let items = self.flatten_files();
                if let Some(item) = items.get(self.selected_file_idx) {
                    if item.is_dir {
                        let path = item.path.clone();
                        self.file_tree.toggle_expand(&path);
                        SidebarAction::None
                    } else {
                        SidebarAction::OpenFile(item.path.clone())
                    }
                } else {
                    SidebarAction::None
                }
            }
            SidebarTab::Outline => {
                let items = self.flatten_outline();
                if let Some(item) = items.get(self.selected_outline_idx) {
                    SidebarAction::JumpToLine(item.line)
                } else {
                    SidebarAction::None
                }
            }
        }
    }

    pub fn handle_click(&mut self, rel_x: u16, rel_y: u16, is_right: bool, bw: u16, total_height: usize) -> SidebarAction {
        let content_x = if is_right {
            if rel_x == 0 {
                return SidebarAction::None;
            }
            rel_x.saturating_sub(1)
        } else {
            if rel_x >= bw.saturating_sub(1) {
                return SidebarAction::None;
            }
            rel_x
        };

        if rel_y == 0 {
            let content_w = bw.saturating_sub(1);
            if content_w >= 16 && content_x >= content_w.saturating_sub(4) {
                return SidebarAction::ToggleHidden;
            }
            // Tab header row
            if content_x < 10 {
                self.active_tab = SidebarTab::Files;
            } else if content_x < 22 {
                self.active_tab = SidebarTab::Outline;
            }
            return SidebarAction::None;
        }

        let prop_h = if total_height >= 11 && self.show_properties {
            6
        } else if total_height >= 5 {
            1
        } else {
            0
        };

        let prop_start_y = total_height.saturating_sub(prop_h);
        let click_y = rel_y as usize;

        if prop_h > 0 && click_y >= prop_start_y && click_y < total_height {
            if click_y == prop_start_y {
                // Header row clicked -> toggle properties
                self.show_properties = !self.show_properties;
            }
            return SidebarAction::None;
        }

        let item_idx = (rel_y.saturating_sub(1) as usize) + match self.active_tab {
            SidebarTab::Files => self.file_scroll_top,
            SidebarTab::Outline => self.outline_scroll_top,
        };

        match self.active_tab {
            SidebarTab::Files => {
                let items = self.flatten_files();
                if item_idx < items.len() {
                    self.selected_file_idx = item_idx;
                    return self.activate_current();
                }
            }
            SidebarTab::Outline => {
                let items = self.flatten_outline();
                if item_idx < items.len() {
                    self.selected_outline_idx = item_idx;
                    return self.activate_current();
                }
            }
        }
        SidebarAction::None
    }

    pub fn item_at_click(&mut self, _rel_x: u16, rel_y: u16, total_height: usize) -> Option<(PathBuf, bool)> {
        if rel_y == 0 {
            return None;
        }
        let prop_h = if total_height >= 11 && self.show_properties {
            6
        } else if total_height >= 5 {
            1
        } else {
            0
        };
        let prop_start_y = total_height.saturating_sub(prop_h);
        let click_y = rel_y as usize;
        if prop_h > 0 && click_y >= prop_start_y {
            return None;
        }

        let item_idx = (rel_y.saturating_sub(1) as usize) + match self.active_tab {
            SidebarTab::Files => self.file_scroll_top,
            SidebarTab::Outline => self.outline_scroll_top,
        };
        match self.active_tab {
            SidebarTab::Files => {
                let items = self.flatten_files();
                if item_idx < items.len() {
                    self.selected_file_idx = item_idx;
                    return Some((items[item_idx].path.clone(), items[item_idx].is_dir));
                }
            }
            SidebarTab::Outline => {}
        }
        None
    }

    fn to_crossterm_color(c: theme::Color, is_terminal_default: bool) -> Color {
        if is_terminal_default {
            match c {
                theme::Color::Rgb(0, 0, 0) | theme::Color::Rgb(255, 255, 255) => {
                    return Color::Reset;
                }
                theme::Color::Ansi(i) => {
                    return Color::AnsiValue(i);
                }
                _ => {}
            }
        }

        let is_apple_terminal = std::env::var("TERM_PROGRAM").map(|p| p == "Apple_Terminal").unwrap_or(false);
        if is_apple_terminal {
            return Color::AnsiValue(c.to_ansi256());
        }

        match c {
            theme::Color::Rgb(r, g, b) => Color::Rgb { r, g, b },
            theme::Color::Ansi(i) => Color::AnsiValue(i),
        }
    }

    pub fn render(
        &self,
        renderer: &mut Renderer,
        bounds: (u16, u16, u16, u16),
        is_focused: bool,
        theme: &Theme,
        active_buffer_path: Option<&Path>,
        is_right: bool,
        active_props: Option<&ActiveFileProps>,
        i18n: &zee_core::I18n,
    ) {
        let (bx, by, bw, bh) = bounds;
        if bw == 0 || bh == 0 {
            return;
        }

        let is_td = theme.meta.name == "Terminal Default";
        let bg = Self::to_crossterm_color(theme.ui.status_bar_bg, is_td);
        let fg = Self::to_crossterm_color(theme.ui.status_bar_fg, is_td);
        let accent = Self::to_crossterm_color(theme.ui.tab_active_fg, is_td);
        let border_color = Self::to_crossterm_color(theme.ui.dialog_border, is_td);
        let muted_fg = Self::to_crossterm_color(theme.editor.line_number, is_td);
        let sel_bg = if is_focused {
            Self::to_crossterm_color(theme.editor.selection, is_td)
        } else {
            Self::to_crossterm_color(theme.ui.panel_bg, is_td)
        };

        let content_start_x = if is_right { bx + 1 } else { bx };
        let content_w = (bw as usize).saturating_sub(1);
        let div_x = if is_right { bx } else { bx + bw - 1 };

        // 1. Fill sidebar background
        for y in 0..bh {
            for x in 0..bw {
                renderer.set_cell(
                    bx + x,
                    by + y,
                    Cell {
                        ch: ' ',
                        fg,
                        bg,
                        bold: false,
                        underline: false,
                        width: 1,
                    },
                );
            }
            // Draw vertical divider between sidebar and main editor
            if bw > 1 {
                renderer.set_cell(
                    div_x,
                    by + y,
                    Cell {
                        ch: '│',
                        fg: border_color,
                        bg,
                        bold: false,
                        underline: false,
                        width: 1,
                    },
                );
            }
        }

        // 2. Render Header tabs (Files / Outline)
        let files_tab_label = " [Files] ";
        let outline_tab_label = " [Outline] ";

        let files_active = self.active_tab == SidebarTab::Files;
        let outline_active = self.active_tab == SidebarTab::Outline;

        let mut header_x = content_start_x;
        for c in files_tab_label.chars() {
            if header_x >= content_start_x + content_w as u16 {
                break;
            }
            renderer.set_cell(
                header_x,
                by,
                Cell {
                    ch: c,
                    fg: if files_active { accent } else { fg },
                    bg,
                    bold: files_active,
                    underline: false,
                    width: 1,
                },
            );
            header_x += 1;
        }

        for c in outline_tab_label.chars() {
            if header_x >= content_start_x + content_w as u16 {
                break;
            }
            renderer.set_cell(
                header_x,
                by,
                Cell {
                    ch: c,
                    fg: if outline_active { accent } else { fg },
                    bg,
                    bold: outline_active,
                    underline: false,
                    width: 1,
                },
            );
            header_x += 1;
        }

        // Render hidden file indicator '.*' on the right of header
        if files_active && content_w >= 16 {
            let dot_fg = if self.file_tree.show_hidden { accent } else { muted_fg };
            let dot_x = content_start_x + content_w as u16 - 3;
            renderer.set_cell(dot_x, by, Cell { ch: '.', fg: dot_fg, bg, bold: self.file_tree.show_hidden, underline: false, width: 1 });
            renderer.set_cell(dot_x + 1, by, Cell { ch: '*', fg: dot_fg, bg, bold: self.file_tree.show_hidden, underline: false, width: 1 });
        }

        // Calculate heights for content vs properties panel
        let total_bh = bh as usize;
        let prop_h = if total_bh >= 11 && self.show_properties {
            6
        } else if total_bh >= 5 {
            1
        } else {
            0
        };

        // 3. Render content (Files or Outline)
        let content_h = total_bh.saturating_sub(1 + prop_h);

        match self.active_tab {
            SidebarTab::Files => {
                let items = self.flatten_files();
                for row_idx in 0..content_h {
                    let item_idx = self.file_scroll_top + row_idx;
                    if item_idx >= items.len() {
                        break;
                    }
                    let item = &items[item_idx];
                    let is_selected = item_idx == self.selected_file_idx;
                    let is_current_file = active_buffer_path.is_some_and(|p| p == item.path);

                    let is_light_bg = matches!(
                        theme.ui.status_bar_bg,
                        theme::Color::Rgb(r, g, b) if (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) > 128_000
                    );
                    let dir_fg = if is_light_bg {
                        Self::to_crossterm_color(theme::Color::Rgb(11, 92, 115), is_td)
                    } else {
                        Color::Cyan
                    };

                    let item_bg = if is_selected { sel_bg } else { bg };
                    let item_fg = if is_current_file {
                        accent
                    } else if item.is_dir {
                        dir_fg
                    } else {
                        fg
                    };

                    let indent = "  ".repeat(item.depth);
                    let prefix = if item.is_dir {
                        if item.is_expanded { "▼ " } else { "► " }
                    } else {
                        "  "
                    };
                    let full_line = format!("{}{}{}", indent, prefix, item.name);

                    let y = by + 1 + row_idx as u16;
                    let mut cur_x = content_start_x;
                    let mut col_used = 0;

                    for ch in full_line.chars() {
                        let w = ch.width().unwrap_or(1);
                        if col_used + w > content_w {
                            break;
                        }
                        renderer.set_cell(
                            cur_x,
                            y,
                            Cell {
                                ch,
                                fg: item_fg,
                                bg: item_bg,
                                bold: is_selected || is_current_file || item.is_dir,
                                underline: false,
                                width: w as u8,
                            },
                        );
                        cur_x += w as u16;
                        col_used += w;
                    }

                    // Fill remainder of row with selection background if selected
                    while col_used < content_w {
                        renderer.set_cell(
                            cur_x,
                            y,
                            Cell {
                                ch: ' ',
                                fg: item_fg,
                                bg: item_bg,
                                bold: false,
                                underline: false,
                                width: 1,
                            },
                        );
                        cur_x += 1;
                        col_used += 1;
                    }
                }
            }
            SidebarTab::Outline => {
                let items = self.flatten_outline();
                if items.is_empty() {
                    if content_h > 0 {
                        let empty_msg = format!(" {}", i18n.get("sidebar.no_headings"));
                        let y = by + 1;
                        let mut cur_x = content_start_x;
                        let mut col_used = 0usize;
                        for ch in empty_msg.chars() {
                            let w = ch.width().unwrap_or(0);
                            if w == 0 {
                                continue;
                            }
                            if col_used + w > content_w {
                                break;
                            }
                            renderer.set_cell(
                                cur_x,
                                y,
                                Cell {
                                    ch,
                                    fg: muted_fg,
                                    bg,
                                    bold: false,
                                    underline: false,
                                    width: w as u8,
                                },
                            );
                            cur_x += w as u16;
                            col_used += w;
                        }
                    }
                } else {
                    for row_idx in 0..content_h {
                        let item_idx = self.outline_scroll_top + row_idx;
                        if item_idx >= items.len() {
                            break;
                        }
                        let item = &items[item_idx];
                        let is_selected = item_idx == self.selected_outline_idx;
                        let item_bg = if is_selected { sel_bg } else { bg };
                        let item_fg = if is_selected { accent } else { fg };

                        let indent = "  ".repeat(item.depth);
                        let prefix = if item.has_children {
                            if item.is_expanded { "▼ " } else { "► " }
                        } else {
                            "• "
                        };
                        let h_tag = format!("H{}: ", item.level);
                        let full_line = format!("{}{}{}{}", indent, prefix, h_tag, item.title);

                        let y = by + 1 + row_idx as u16;
                        let mut cur_x = content_start_x;
                        let mut col_used = 0;

                        for ch in full_line.chars() {
                            let w = ch.width().unwrap_or(1);
                            if col_used + w > content_w {
                                break;
                            }
                            renderer.set_cell(
                                cur_x,
                                y,
                                Cell {
                                    ch,
                                    fg: item_fg,
                                    bg: item_bg,
                                    bold: is_selected || item.level == 1,
                                    underline: false,
                                    width: w as u8,
                                },
                            );
                            cur_x += w as u16;
                            col_used += w;
                        }

                        while col_used < content_w {
                            renderer.set_cell(
                                cur_x,
                                y,
                                Cell {
                                    ch: ' ',
                                    fg: item_fg,
                                    bg: item_bg,
                                    bold: false,
                                    underline: false,
                                    width: 1,
                                },
                            );
                            cur_x += 1;
                            col_used += 1;
                        }
                    }
                }
            }
        }

        // 4. Render Properties Panel (at bottom of sidebar)
        if prop_h > 0 {
            let prop_y_start = by + (total_bh - prop_h) as u16;

            // Horizontal border & header line
            let arrow = if self.show_properties { "▼" } else { "▶" };
            let prop_title = i18n.get("sidebar.properties");
            let header_str = format!(" {} {}", arrow, prop_title);

            let mut cur_x = content_start_x;
            let mut col_used = 0;
            for ch in header_str.chars() {
                let w = ch.width().unwrap_or(1);
                if col_used + w > content_w {
                    break;
                }
                renderer.set_cell(
                    cur_x,
                    prop_y_start,
                    Cell {
                        ch,
                        fg: accent,
                        bg,
                        bold: true,
                        underline: false,
                        width: w as u8,
                    },
                );
                cur_x += w as u16;
                col_used += w;
            }
            while col_used < content_w {
                renderer.set_cell(
                    cur_x,
                    prop_y_start,
                    Cell {
                        ch: '─',
                        fg: border_color,
                        bg,
                        bold: false,
                        underline: false,
                        width: 1,
                    },
                );
                cur_x += 1;
                col_used += 1;
            }

            // Properties details (if expanded)
            if self.show_properties && prop_h >= 6 {
                let rows: Vec<(String, String)> = if let Some(p) = active_props {
                    vec![
                        (i18n.get("sidebar.prop_size").to_string(), p.size_str.clone()),
                        (i18n.get("sidebar.prop_lines").to_string(), p.lines.to_string()),
                        (i18n.get("sidebar.prop_chars").to_string(), p.chars.to_string()),
                        (i18n.get("sidebar.prop_encoding").to_string(), p.encoding.clone()),
                        (i18n.get("sidebar.prop_line_ending").to_string(), p.line_ending.clone()),
                    ]
                } else {
                    vec![
                        (i18n.get("sidebar.prop_size").to_string(), "-".to_string()),
                        (i18n.get("sidebar.prop_lines").to_string(), "-".to_string()),
                        (i18n.get("sidebar.prop_chars").to_string(), "-".to_string()),
                        (i18n.get("sidebar.prop_encoding").to_string(), "-".to_string()),
                        (i18n.get("sidebar.prop_line_ending").to_string(), "-".to_string()),
                    ]
                };

                for (idx, (label, val)) in rows.into_iter().enumerate() {
                    let y = prop_y_start + 1 + idx as u16;
                    let label_str = format!("  {}: ", label);
                    let label_len = label_str.chars().map(|c| c.width().unwrap_or(1)).sum::<usize>();

                    let mut cur_x = content_start_x;
                    let mut col_used = 0;

                    // Draw label
                    for ch in label_str.chars() {
                        let w = ch.width().unwrap_or(1);
                        if col_used + w > content_w {
                            break;
                        }
                        renderer.set_cell(
                            cur_x,
                            y,
                            Cell {
                                ch,
                                fg,
                                bg,
                                bold: false,
                                underline: false,
                                width: w as u8,
                            },
                        );
                        cur_x += w as u16;
                        col_used += w;
                    }

                    // Remaining width for value (reserve 1 column of right padding before border)
                    let val_available = content_w.saturating_sub(label_len + 1);
                    let mut val_col = 0;
                    for ch in val.chars() {
                        let w = ch.width().unwrap_or(1);
                        if val_col + w > val_available {
                            break;
                        }
                        renderer.set_cell(
                            cur_x,
                            y,
                            Cell {
                                ch,
                                fg,
                                bg,
                                bold: false,
                                underline: false,
                                width: w as u8,
                            },
                        );
                        cur_x += w as u16;
                        val_col += w;
                        col_used += w;
                    }

                    while col_used < content_w {
                        renderer.set_cell(
                            cur_x,
                            y,
                            Cell {
                                ch: ' ',
                                fg,
                                bg,
                                bold: false,
                                underline: false,
                                width: 1,
                            },
                        );
                        cur_x += 1;
                        col_used += 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sidebar_click_and_toggle_hidden() {
        let temp_dir = std::env::temp_dir().join(format!("zee_test_sb_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let mut sidebar = Sidebar::new(temp_dir.clone(), true, false);

        // Click on Files tab (rel_y = 0, content_x = 2)
        let action = sidebar.handle_click(2, 0, false, 26, 20);
        assert!(matches!(action, SidebarAction::None));
        assert_eq!(sidebar.active_tab, SidebarTab::Files);

        // Click on Outline tab (rel_y = 0, content_x = 12)
        let action = sidebar.handle_click(12, 0, false, 26, 20);
        assert!(matches!(action, SidebarAction::None));
        assert_eq!(sidebar.active_tab, SidebarTab::Outline);

        // Click on .* (rel_y = 0, rel_x = 23 on width 26)
        let action = sidebar.handle_click(23, 0, false, 26, 20);
        assert!(matches!(action, SidebarAction::ToggleHidden));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sidebar_properties_toggle() {
        let temp_dir = std::env::temp_dir().join(format!("zee_test_sb_prop_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let mut sidebar = Sidebar::new(temp_dir.clone(), true, false);

        assert!(sidebar.show_properties);

        // When total_height is 20, properties header is at y = 20 - 6 = 14
        let action = sidebar.handle_click(2, 14, false, 26, 20);
        assert!(matches!(action, SidebarAction::None));
        assert!(!sidebar.show_properties);

        // Now collapsed, properties header is at y = 20 - 1 = 19
        let action = sidebar.handle_click(2, 19, false, 26, 20);
        assert!(matches!(action, SidebarAction::None));
        assert!(sidebar.show_properties);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sidebar_properties_no_redundant_filename() {
        let temp_dir = std::env::temp_dir().join(format!("zee_test_sb_no_file_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let sidebar = Sidebar::new(temp_dir.clone(), true, false);
        let i18n = zee_core::i18n::I18n::load("ja");

        // Verify active file properties rows contain the 5 expected properties and omit prop_file
        let active_props = Some(crate::widgets::sidebar::ActiveFileProps {
            file_name: "very_long_markdown_document_name_exceeding_sidebar_width.md".to_string(),
            size_str: "1.2 KB".to_string(),
            lines: 42,
            chars: 1200,
            encoding: "UTF-8".to_string(),
            line_ending: "LF".to_string(),
        });

        let mut renderer = crate::renderer::Renderer::new(30, 20);
        let theme = zee_core::theme::Theme::default();
        sidebar.render(&mut renderer, (0, 0, 30, 20), false, &theme, None, false, active_props.as_ref(), &i18n);

        // Verify all 5 property rows are rendered on rows 15..20 (since prop_h = 6: row 14 is header)
        let mut rendered_text = String::new();
        for y in 14..20 {
            for x in 0..30 {
                let cell = renderer.get_cell(x, y);
                if cell.width > 0 {
                    rendered_text.push(cell.ch);
                }
            }
            rendered_text.push('\n');
        }

        let prop_file_label = format!("{}:", i18n.get("sidebar.prop_file"));
        assert!(!rendered_text.contains(&prop_file_label), "Sidebar must not display redundant property row '{}'", prop_file_label);
        assert!(!rendered_text.contains("very_long_markdown_document_name_exceeding_sidebar_width.md"), "Sidebar properties must not display file name");
        assert!(rendered_text.contains(i18n.get("sidebar.prop_size")));
        assert!(rendered_text.contains(i18n.get("sidebar.prop_lines")));
        assert!(rendered_text.contains(i18n.get("sidebar.prop_chars")));
        assert!(rendered_text.contains(i18n.get("sidebar.prop_encoding")));
        assert!(rendered_text.contains(i18n.get("sidebar.prop_line_ending")));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_format_file_size() {
        assert_eq!(format_file_size(500), "500 B");
        assert_eq!(format_file_size(2048), "2.0 KB");
        assert_eq!(format_file_size(5 * 1024 * 1024), "5.00 MB");
    }

    #[test]
    fn test_sidebar_lazy_initialization() {
        let temp_dir = std::env::temp_dir().join(format!("zee_test_sb_lazy_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let _ = std::fs::write(temp_dir.join("file1.txt"), "hello");

        let mut sidebar = Sidebar::new(temp_dir.clone(), false, false);
        assert!(!sidebar.visible);
        assert!(!sidebar.file_tree.is_populated, "Hidden sidebar should not populate file tree on init");

        sidebar.toggle_visibility();
        assert!(sidebar.visible);
        assert!(sidebar.file_tree.is_populated, "Toggling sidebar to visible should populate file tree");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sidebar_outline_scroll_clamp_and_directional_left_right() {
        let temp_dir = std::env::temp_dir().join(format!("zee_test_sb_pass1_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let mut sb = Sidebar::new(temp_dir.clone(), true, false);
        sb.active_tab = SidebarTab::Outline;

        // Large outline -> scroll deep, then switch to 1-heading doc -> scroll must clamp to 0
        let mut big_md = String::new();
        for i in 0..40 {
            big_md.push_str(&format!("# Heading {}\n", i));
        }
        sb.update_outline(&big_md, "md");
        sb.selected_outline_idx = 35;
        sb.outline_scroll_top = 30;
        sb.update_outline("# OnlyOne\n## Child\n", "md");
        assert_eq!(sb.selected_outline_idx, 1);
        assert_eq!(sb.outline_scroll_top, 1);

        // Directional Left/Right on outline: Right must not collapse expanded node; Left collapses it
        sb.selected_outline_idx = 0;
        sb.outline_scroll_top = 0;
        assert_eq!(sb.flatten_outline().len(), 2);
        sb.handle_right(); // already expanded -> no-op
        assert_eq!(sb.flatten_outline().len(), 2);
        sb.handle_left(); // collapses parent
        assert_eq!(sb.flatten_outline().len(), 1);
        sb.handle_left(); // already collapsed at depth 0 -> stays collapsed
        assert_eq!(sb.flatten_outline().len(), 1);
        sb.handle_right(); // expands again
        assert_eq!(sb.flatten_outline().len(), 2);

        // Empty outline in Japanese locale renders safely even at bh == 1
        sb.update_outline("plain text no headings", "md");
        assert_eq!(sb.selected_outline_idx, 0);
        assert_eq!(sb.outline_scroll_top, 0);
        let mut renderer = crate::renderer::Renderer::new(24, 5);
        let theme = zee_core::theme::Theme::default();
        let i18n_ja = zee_core::I18n::load("ja");
        sb.render(&mut renderer, (0, 0, 24, 1), false, &theme, None, false, None, &i18n_ja);
        sb.render(&mut renderer, (0, 0, 24, 5), false, &theme, None, false, None, &i18n_ja);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
