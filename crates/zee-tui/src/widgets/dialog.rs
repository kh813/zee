use crate::renderer::{Renderer, Cell};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind, MouseButton};
use crossterm::style::Color;
use std::path::{Path, PathBuf};
use std::fs;
use std::time::SystemTime;
use chrono::{DateTime, Local};
use unicode_width::UnicodeWidthChar;

pub enum DialogResult<T> {
    Ok(T),
    Cancel,
    Pending,
}

pub trait Dialog {
    fn title(&self) -> &str;
    fn dimensions(&self) -> (u16, u16); // width, height
    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16);
    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action>;
    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action>;
    fn set_error(&mut self, _msg: String) {}
    fn cursor_pos(&self) -> Option<(u16, u16)> { None }
    fn selected_encoding(&self) -> Option<zee_core::Encoding> { None }
    /// Polls any asynchronous background worker messages owned by this dialog.
    /// Returns `Some(result)` if a background task completed with a dialog action.
    fn poll(&mut self) -> Option<DialogResult<Action>> { None }
}

#[derive(Debug, Clone)]
pub enum Action {
    ConfirmPath(PathBuf),
    OpenFileAt { path: PathBuf, line: usize, col: usize },
    ConfirmLine(usize),
    Confirm,
    Save,
    DontSave,
    Discard,
    Cancel,
    FileContextMenuAction { action: &'static str, path: PathBuf, #[allow(dead_code)] is_dir: bool },
    InputName(String),
    SaveSettings(Box<zee_core::Config>),
    RestartAndUpdate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    Name,
    Size,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    Ascending,
    Descending,
}

pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

pub struct FileBrowser {
    pub current_dir: PathBuf,
    pub entries: Vec<FileEntry>,
    pub selected_idx: usize,
    pub show_hidden: bool,
    pub detect_encoding: bool,
    pub is_save_mode: bool,
    pub default_ext: &'static str,
    pub encoding: zee_core::Encoding,
    pub sort_by: SortBy,
    pub sort_order: SortOrder,
    pub input_text: String,
    pub input_focused: bool,

    // i18n labels
    pub i18n_hidden: String,
    pub i18n_encoding: String,
    pub i18n_name: String,
    pub i18n_size: String,
    pub i18n_modified: String,
    pub i18n_filename: String,
}

impl FileBrowser {
    pub fn new(path: PathBuf) -> Self {
        let resolved_dir = if path.as_os_str().is_empty() {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
        } else if path.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(&path))
                .unwrap_or(path)
        } else {
            path
        };
        let mut browser = Self {
            current_dir: resolved_dir,
            entries: Vec::new(),
            selected_idx: 0,
            show_hidden: false,
            detect_encoding: true,
            is_save_mode: false,
            default_ext: ".txt",
            encoding: zee_core::Encoding::Utf8,
            sort_by: SortBy::Name,
            sort_order: SortOrder::Ascending,
            input_text: String::new(),
            input_focused: false,

            i18n_hidden: "Show Hidden (Alt+H)".to_string(),
            i18n_encoding: "Detect Encoding (Alt+E)".to_string(),
            i18n_name: "Name".to_string(),
            i18n_size: "Size".to_string(),
            i18n_modified: "Modified".to_string(),
            i18n_filename: "File name: ".to_string(),
        };
        browser.refresh();
        browser
    }

    pub fn toggle_ext(&mut self) {
        if self.default_ext == ".txt" {
            self.default_ext = ".md";
            if self.input_text.ends_with(".txt") {
                self.input_text.truncate(self.input_text.len() - 4);
                self.input_text.push_str(".md");
            }
        } else {
            self.default_ext = ".txt";
            if self.input_text.ends_with(".md") {
                self.input_text.truncate(self.input_text.len() - 3);
                self.input_text.push_str(".txt");
            }
        }
    }

    pub fn localize(&mut self, i18n: &zee_core::I18n) {
        self.i18n_hidden = format!("{} (Alt+H)", i18n.get("dialog.show_hidden"));
        self.i18n_encoding = format!("{} (Alt+E)", i18n.get("dialog.detect_encoding"));
        self.i18n_name = i18n.get("dialog.file_browser.name").to_string();
        if self.i18n_name == "dialog.file_browser.name" { self.i18n_name = "Name".to_string(); }
        self.i18n_size = i18n.get("dialog.file_browser.size").to_string();
        if self.i18n_size == "dialog.file_browser.size" { self.i18n_size = "Size".to_string(); }
        self.i18n_modified = i18n.get("dialog.file_browser.modified").to_string();
        if self.i18n_modified == "dialog.file_browser.modified" { self.i18n_modified = "Modified".to_string(); }
        self.i18n_filename = format!("{}: ", i18n.get("dialog.file_browser.filename"));
        if self.i18n_filename == "dialog.file_browser.filename: " { self.i18n_filename = "File name: ".to_string(); }
    }

    pub fn refresh(&mut self) {
        self.entries.clear();
        
        // Add parent dir if not at root
        if self.current_dir.parent().is_some() {
            self.entries.push(FileEntry {
                name: "..".to_string(),
                is_dir: true,
                size: 0,
                modified: None,
            });
        }

        if let Ok(read_dir) = fs::read_dir(&self.current_dir) {
            for entry in read_dir.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !self.show_hidden && name.starts_with('.') {
                    continue;
                }
                let metadata = entry.metadata().ok();
                self.entries.push(FileEntry {
                    name,
                    is_dir: entry.file_type().map(|t| t.is_dir()).unwrap_or(false),
                    size: metadata.as_ref().map(|m| m.len()).unwrap_or(0),
                    modified: metadata.and_then(|m| m.modified().ok()),
                });
            }
        }

        self.sort();
        self.selected_idx = self.selected_idx.min(self.entries.len().saturating_sub(1));
    }

    pub fn sort(&mut self) {
        self.entries.sort_by(|a, b| {
            // Dirs always before files
            if a.name == ".." { return std::cmp::Ordering::Less; }
            if b.name == ".." { return std::cmp::Ordering::Greater; }
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }

            let res = match self.sort_by {
                SortBy::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortBy::Size => a.size.cmp(&b.size),
                SortBy::Modified => a.modified.cmp(&b.modified),
            };

            if self.sort_order == SortOrder::Descending {
                res.reverse()
            } else {
                res
            }
        });
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Option<PathBuf> {
        if key.modifiers == KeyModifiers::ALT {
            match key.code {
                KeyCode::Char('h') => {
                    self.show_hidden = !self.show_hidden;
                    self.refresh();
                    return None;
                }
                KeyCode::Char('e') => {
                    if self.is_save_mode {
                        self.encoding = self.encoding.next();
                    } else {
                        self.detect_encoding = !self.detect_encoding;
                    }
                    return None;
                }
                KeyCode::Char('x') => {
                    if self.is_save_mode {
                        self.toggle_ext();
                    }
                    return None;
                }
                _ => {}
            }
        }

        if self.input_focused {
            match key.code {
                KeyCode::Char(c)
                    if !key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL)
                        && !key.modifiers.contains(crossterm::event::KeyModifiers::ALT) =>
                {
                    self.input_text.push(c);
                    return None;
                }
                KeyCode::Backspace => {
                    self.input_text.pop();
                    return None;
                }
                KeyCode::Enter => {
                    let mut text = self.input_text.trim().to_string();
                    if !text.is_empty() {
                        if self.is_save_mode && !text.contains('.') {
                            text.push_str(self.default_ext);
                        }
                        return Some(self.current_dir.join(&text));
                    }
                    return None;
                }
                KeyCode::Tab => {
                    self.input_focused = false;
                    return None;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Up => {
                if self.selected_idx > 0 {
                    self.selected_idx -= 1;
                    if let Some(entry) = self.entries.get(self.selected_idx) {
                        if !entry.is_dir {
                            self.input_text = entry.name.clone();
                        }
                    }
                }
                None
            }
            KeyCode::Down => {
                if self.selected_idx + 1 < self.entries.len() {
                    self.selected_idx += 1;
                    if let Some(entry) = self.entries.get(self.selected_idx) {
                        if !entry.is_dir {
                            self.input_text = entry.name.clone();
                        }
                    }
                }
                None
            }
            KeyCode::Enter => {
                if let Some(entry) = self.entries.get(self.selected_idx) {
                    let path = self.current_dir.join(&entry.name);
                    if entry.is_dir {
                        if entry.name == ".." {
                            if let Some(parent) = self.current_dir.parent() {
                                if !parent.as_os_str().is_empty() {
                                    self.current_dir = parent.to_path_buf();
                                }
                            }
                        } else {
                            self.current_dir = path;
                        }
                        self.refresh();
                        self.selected_idx = 0;
                        None
                    } else {
                        let mut name = entry.name.clone();
                        if self.is_save_mode && !name.contains('.') {
                            name.push_str(self.default_ext);
                        }
                        Some(self.current_dir.join(&name))
                    }
                } else {
                    None
                }
            }
            KeyCode::Backspace => {
                if let Some(parent) = self.current_dir.parent() {
                    if !parent.as_os_str().is_empty() {
                        self.current_dir = parent.to_path_buf();
                        self.refresh();
                        self.selected_idx = 0;
                    }
                }
                None
            }
            KeyCode::Tab => {
                self.input_focused = true;
                None
            }
            KeyCode::Char(c) if c.is_alphanumeric() => {
                // Typeahead
                let search = c.to_lowercase().to_string();
                if let Some(idx) = self.entries.iter().position(|e| e.name.to_lowercase().starts_with(&search)) {
                    self.selected_idx = idx;
                    if !self.entries[idx].is_dir {
                        self.input_text = self.entries[idx].name.clone();
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> Option<PathBuf> {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return None;
        }

        let (mx, my) = (mouse.column, mouse.row);

        // Options bar (Show Hidden / Detect Encoding or Encoding/Ext)
        if my == y + 2 {
            let hidden_x = x + 2;
            let hidden_w = 24;
            if mx >= hidden_x && mx < hidden_x + hidden_w {
                self.show_hidden = !self.show_hidden;
                self.refresh();
                return None;
            }
            if self.is_save_mode {
                let enc_x = x + 26;
                let enc_w = 26;
                if mx >= enc_x && mx < enc_x + enc_w {
                    self.encoding = self.encoding.next();
                    return None;
                }
                let ext_x = x + 53;
                let ext_w = 20;
                if mx >= ext_x && mx < ext_x + ext_w {
                    self.toggle_ext();
                    return None;
                }
            } else {
                let enc_x = x + 28;
                let enc_w = 26;
                if mx >= enc_x && mx < enc_x + enc_w {
                    self.detect_encoding = !self.detect_encoding;
                    return None;
                }
            }
        }

        // Quick-nav bar
        if my == y + 3 {
            let navs = ["..", "/", "~", "Docs", "Downloads"];
            let mut nx = x + 2;
            for nav in navs {
                let nav_len = nav.len() as u16 + 2;
                if mx >= nx && mx < nx + nav_len {
                    match nav {
                        ".." => {
                            if let Some(parent) = self.current_dir.parent() {
                                self.current_dir = parent.to_path_buf();
                            }
                        }
                        "/" => self.current_dir = PathBuf::from("/"),
                        "~" => {
                            self.current_dir = zee_core::file_tree::user_root_dir();
                        }
                        "Docs" => {
                            self.current_dir = zee_core::file_tree::user_root_dir().join("Documents");
                        }
                        "Downloads" => {
                            self.current_dir = zee_core::file_tree::user_root_dir().join("Downloads");
                        }
                        _ => {}
                    }
                    self.refresh();
                    self.selected_idx = 0;
                    return None;
                }
                nx += nav_len + 1;
            }
        }

        // Header click sorting
        if w < 30 || h < 8 {
            return None;
        }
        if my == y + 4 {
            let name_x = x + 2;
            let size_x = x + w.saturating_sub(25);
            let mod_x = x + w.saturating_sub(14);
            
            if mx >= name_x && mx < size_x {
                if self.sort_by == SortBy::Name {
                    self.sort_order = if self.sort_order == SortOrder::Ascending { SortOrder::Descending } else { SortOrder::Ascending };
                } else {
                    self.sort_by = SortBy::Name;
                    self.sort_order = SortOrder::Ascending;
                }
                self.sort();
            } else if mx >= size_x && mx < mod_x {
                if self.sort_by == SortBy::Size {
                    self.sort_order = if self.sort_order == SortOrder::Ascending { SortOrder::Descending } else { SortOrder::Ascending };
                } else {
                    self.sort_by = SortBy::Size;
                    self.sort_order = SortOrder::Ascending;
                }
                self.sort();
            } else if mx >= mod_x && mx < x + w - 2 {
                if self.sort_by == SortBy::Modified {
                    self.sort_order = if self.sort_order == SortOrder::Ascending { SortOrder::Descending } else { SortOrder::Ascending };
                } else {
                    self.sort_by = SortBy::Modified;
                    self.sort_order = SortOrder::Ascending;
                }
                self.sort();
            }
            return None;
        }

        // Entries
        let visible_count = h.saturating_sub(9) as usize;
        if my >= y + 5 && my < y + 5 + visible_count as u16 {
            let click_idx = (my - (y + 5)) as usize;
            let start_idx = if self.selected_idx >= visible_count {
                self.selected_idx - visible_count + 1
            } else {
                0
            };
            let idx = start_idx + click_idx;
            if idx < self.entries.len() {
                self.selected_idx = idx;
                self.input_focused = false;
                if let Some(entry) = self.entries.get(idx) {
                    if !entry.is_dir {
                        self.input_text = entry.name.clone();
                    }
                }
            }
        }

        // Input field
        if my == y + h - 2 {
            self.input_focused = true;
        }

        None
    }

    pub fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        if w < 30 || h < 10 {
            return;
        }
        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);
        let active_bg = to_ct_color(theme.ui.button_active_bg, theme);
        let active_fg = to_ct_color(theme.ui.button_active_fg, theme);

        // Render current dir
        let dir_str = self.current_dir.to_string_lossy();
        let mut cur_dir_x = x + 2;
        for c in dir_str.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_dir_x + cw < x + w - 2 {
                renderer.set_cell(cur_dir_x, y + 1, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                cur_dir_x += cw;
            } else {
                break;
            }
        }

        // Options bar
        let hidden_text = format!("[{}] {}", if self.show_hidden { "x" } else { " " }, self.i18n_hidden);
        let mut cur_opt_x = x + 2;
        for c in hidden_text.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_opt_x + cw < x + 26 {
                renderer.set_cell(cur_opt_x, y + 2, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                cur_opt_x += cw;
            }
        }

        if self.is_save_mode {
            let enc_text = format!("Enc: [{}] (Alt+E)", self.encoding.name());
            let mut cur_enc_x = x + 26;
            for c in enc_text.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_enc_x + cw < x + 52 {
                    renderer.set_cell(cur_enc_x, y + 2, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                    cur_enc_x += cw;
                }
            }

            let ext_text = format!("Ext: [{}] (Alt+X)", self.default_ext);
            let mut cur_ext_x = x + 53;
            for c in ext_text.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_ext_x + cw < x + w - 2 {
                    renderer.set_cell(cur_ext_x, y + 2, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                    cur_ext_x += cw;
                }
            }
        } else {
            let enc_text = format!("[{}] {}", if self.detect_encoding { "x" } else { " " }, self.i18n_encoding);
            let mut cur_enc_x = x + 28;
            for c in enc_text.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_enc_x + cw < x + w - 2 {
                    renderer.set_cell(cur_enc_x, y + 2, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                    cur_enc_x += cw;
                }
            }
        }

        // Quick-nav bar
        let navs = ["..", "/", "~", "Docs", "Downloads"];
        let mut nx = x + 2;
        let ny = y + 3;
        for nav in navs {
            let nav_str = format!(" {} ", nav);
            for c in nav_str.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                renderer.set_cell(nx, ny, Cell { ch: c, bg: to_ct_color(theme.ui.status_bar_bg, theme), fg: to_ct_color(theme.ui.status_bar_fg, theme), width: cw as u8, ..Default::default() });
                nx += cw;
            }
            nx += 1;
        }

        // Header
        let name_indicator = if self.sort_by == SortBy::Name { if self.sort_order == SortOrder::Ascending { " ▲" } else { " ▼" } } else { "" };
        let size_indicator = if self.sort_by == SortBy::Size { if self.sort_order == SortOrder::Ascending { " ▲" } else { " ▼" } } else { "" };
        let mod_indicator = if self.sort_by == SortBy::Modified { if self.sort_order == SortOrder::Ascending { " ▲" } else { " ▼" } } else { "" };

        let name_head = format!("{}{}", self.i18n_name, name_indicator);
        let size_head = format!("{}{}", self.i18n_size, size_indicator);
        let mod_head = format!("{}{}", self.i18n_modified, mod_indicator);

        let mut cur_h_x = x + 2;
        for c in name_head.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_h_x + cw < x + w - 25 {
                renderer.set_cell(cur_h_x, y + 4, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, bold: true, width: cw as u8, ..Default::default() });
                cur_h_x += cw;
            }
        }
        let mut cur_s_x = x + w - 25;
        for c in size_head.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_s_x + cw < x + w - 14 {
                renderer.set_cell(cur_s_x, y + 4, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, bold: true, width: cw as u8, ..Default::default() });
                cur_s_x += cw;
            }
        }
        let mut cur_m_x = x + w - 14;
        for c in mod_head.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_m_x + cw < x + w - 2 {
                renderer.set_cell(cur_m_x, y + 4, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, bold: true, width: cw as u8, ..Default::default() });
                cur_m_x += cw;
            }
        }

        // Entries
        let visible_count = h.saturating_sub(9) as usize;
        let start_idx = if self.selected_idx >= visible_count {
            self.selected_idx - visible_count + 1
        } else {
            0
        };

        for i in 0..visible_count {
            let idx = start_idx + i;
            if let Some(entry) = self.entries.get(idx) {
                let iy = y + 5 + i as u16;
                let is_selected = idx == self.selected_idx;
                let bg = if is_selected { 
                    if self.input_focused {
                        // Inactive but selected
                        to_ct_color(theme.ui.tab_inactive_bg, theme)
                    } else {
                        active_bg 
                    }
                } else { 
                    dialog_bg 
                };
                let fg = if is_selected { 
                    if self.input_focused {
                        to_ct_color(theme.ui.tab_inactive_fg, theme)
                    } else {
                        active_fg
                    }
                } else { 
                    dialog_fg 
                };

                for dx in 1..w - 1 {
                    renderer.set_cell(x + dx, iy, Cell { ch: ' ', bg, ..Default::default() });
                }

                let name = if entry.is_dir && entry.name != ".." {
                    format!("{}/", entry.name)
                } else {
                    entry.name.clone()
                };

                let mut cur_name_x = x + 2;
                for c in name.chars() {
                    let cw = c.width().unwrap_or(0) as u16;
                    if (cur_name_x + cw) < x + w - 25 {
                        renderer.set_cell(cur_name_x, iy, Cell { ch: c, bg, fg, width: cw as u8, ..Default::default() });
                        cur_name_x += cw;
                    } else {
                        break;
                    }
                }

                if !entry.is_dir {
                    let size_str = if entry.size < 1024 {
                        format!("{} B", entry.size)
                    } else if entry.size < 1024 * 1024 {
                        format!("{:.1} KB", entry.size as f64 / 1024.0)
                    } else {
                        format!("{:.1} MB", entry.size as f64 / (1024.0 * 1024.0))
                    };
                    for (j, c) in size_str.chars().enumerate() {
                        if (j as u16) < 10 {
                            renderer.set_cell(x + w - 25 + j as u16, iy, Cell { ch: c, bg, fg, ..Default::default() });
                        }
                    }

                    if let Some(m) = entry.modified {
                        let now = SystemTime::now();
                        let duration = now.duration_since(m).unwrap_or(std::time::Duration::from_secs(0));
                        let mod_str = if duration.as_secs() < 24 * 3600 {
                            if duration.as_secs() < 60 {
                                "just now".to_string()
                            } else if duration.as_secs() < 3600 {
                                format!("{}m ago", duration.as_secs() / 60)
                            } else {
                                format!("{}h ago", duration.as_secs() / 3600)
                            }
                        } else {
                            let datetime: DateTime<Local> = m.into();
                            datetime.format("%Y-%m-%d").to_string()
                        };
                        for (j, c) in mod_str.chars().enumerate() {
                            if (j as u16) < 12 {
                                renderer.set_cell(x + w - 14 + j as u16, iy, Cell { ch: c, bg, fg, ..Default::default() });
                            }
                        }
                    }
                }
            }
        }

        // Input field
        let iy = y + h - 2;
        let input_bg = if self.input_focused { active_bg } else { to_ct_color(theme.ui.panel_bg, theme) };
        let input_fg = if self.input_focused { active_fg } else { to_ct_color(theme.ui.panel_fg, theme) };
        
        let mut cur_label_x = x + 2;
        for c in self.i18n_filename.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_label_x + cw < x + w - 2 {
                renderer.set_cell(cur_label_x, iy, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                cur_label_x += cw;
            }
        }
        
        let input_x = cur_label_x;
        let input_w = (x + w - 2).saturating_sub(input_x);
        for dx in 0..input_w {
            renderer.set_cell(input_x + dx, iy, Cell { ch: ' ', bg: input_bg, ..Default::default() });
        }
        let mut cur_text_x = input_x;
        for c in self.input_text.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_text_x + cw <= input_x + input_w {
                renderer.set_cell(cur_text_x, iy, Cell { ch: c, bg: input_bg, fg: input_fg, width: cw as u8, ..Default::default() });
                cur_text_x += cw;
            } else {
                break;
            }
        }
    }
}

fn to_ct_color(c: zee_core::theme::Color, theme: &zee_core::theme::Theme) -> Color {
    if theme.meta.name == "Terminal Default" {
        match c {
            zee_core::theme::Color::Rgb(0, 0, 0) | zee_core::theme::Color::Rgb(255, 255, 255) => {
                return Color::Reset;
            }
            zee_core::theme::Color::Ansi(i) => {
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
        zee_core::theme::Color::Rgb(r, g, b) => Color::Rgb { r, g, b },
        zee_core::theme::Color::Ansi(i) => Color::AnsiValue(i),
    }
}

pub fn render_base_dialog(renderer: &mut Renderer, theme: &zee_core::theme::Theme, title: &str, x: u16, y: u16, w: u16, h: u16) {
    let bg = to_ct_color(theme.ui.dialog_bg, theme);
    let border_fg = to_ct_color(theme.ui.dialog_border, theme);

    // Fill background
    for dy in 0..h {
        for dx in 0..w {
            renderer.set_cell(x + dx, y + dy, Cell {
                ch: ' ',
                bg,
                ..Default::default()
            });
        }
    }

    // Draw borders (Unicode box-drawing)
    if w < 4 || h < 4 {
        return;
    }
    renderer.set_cell(x, y, Cell { ch: '┌', fg: border_fg, bg, ..Default::default() });
    renderer.set_cell(x + w - 1, y, Cell { ch: '┐', fg: border_fg, bg, ..Default::default() });
    renderer.set_cell(x, y + h - 1, Cell { ch: '└', fg: border_fg, bg, ..Default::default() });
    renderer.set_cell(x + w - 1, y + h - 1, Cell { ch: '┘', fg: border_fg, bg, ..Default::default() });

    for dx in 1..w - 1 {
        renderer.set_cell(x + dx, y, Cell { ch: '─', fg: border_fg, bg, ..Default::default() });
        renderer.set_cell(x + dx, y + h - 1, Cell { ch: '─', fg: border_fg, bg, ..Default::default() });
    }

    for dy in 1..h - 1 {
        renderer.set_cell(x, y + dy, Cell { ch: '│', fg: border_fg, bg, ..Default::default() });
        renderer.set_cell(x + w - 1, y + dy, Cell { ch: '│', fg: border_fg, bg, ..Default::default() });
    }

    let title_str = format!(" {} ", title);
    let mut cur_tx = x + 2;
    for c in title_str.chars() {
        let cw = c.width().unwrap_or(0) as u16;
        if cur_tx + cw < x + w - 2 {
            renderer.set_cell(cur_tx, y, Cell { ch: c, fg: border_fg, bg, width: cw as u8, ..Default::default() });
            cur_tx += cw;
        } else {
            break;
        }
    }
}

pub struct OpenDialog {
    pub browser: FileBrowser,
    pub error_message: Option<String>,
    pub i18n_title: String,
}

impl OpenDialog {
    pub fn new(initial_path: Option<&PathBuf>, i18n: &zee_core::I18n) -> Self {
        let root = initial_path.cloned().unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));
        let mut browser = FileBrowser::new(root);
        browser.localize(i18n);
        Self {
            browser,
            error_message: None,
            i18n_title: i18n.get("dialog.open_file").to_string(),
        }
    }
}

impl Dialog for OpenDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        (80, 22)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);
        self.browser.render(renderer, theme, x, y, w, h);

        if let Some(ref msg) = self.error_message {
            let mut cur_msg_x = x + 2;
            let msg_y = y + h - 3;
            for c in msg.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_msg_x + cw < x + w - 2 {
                    renderer.set_cell(cur_msg_x, msg_y, Cell { ch: c, bg: to_ct_color(theme.ui.dialog_bg, theme), fg: Color::Red, width: cw as u8, ..Default::default() });
                    cur_msg_x += cw;
                } else {
                    break;
                }
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        if let Some(path) = self.browser.handle_key(key) {
            return DialogResult::Ok(Action::ConfirmPath(path));
        }
        match key.code {
            KeyCode::Esc => DialogResult::Cancel,
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        if let Some(path) = self.browser.handle_mouse(mouse, x, y, w, h) {
            return DialogResult::Ok(Action::ConfirmPath(path));
        }
        DialogResult::Pending
    }

    fn set_error(&mut self, msg: String) {
        self.error_message = Some(msg);
    }

    fn cursor_pos(&self) -> Option<(u16, u16)> {
        if self.browser.input_focused {
            let label_len: u16 = self.browser.i18n_filename.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let text_len: u16 = self.browser.input_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let max_x = self.dimensions().0.saturating_sub(3);
            Some(((2 + label_len + text_len).min(max_x), self.dimensions().1.saturating_sub(2)))
        } else {
            None
        }
    }
}

pub struct OpenFolderDialog {
    pub browser: FileBrowser,
    pub error_message: Option<String>,
    pub i18n_title: String,
    pub i18n_open_btn: String,
    pub selected_open_btn: bool,
}

impl OpenFolderDialog {
    pub fn new(initial_path: Option<&PathBuf>, i18n: &zee_core::I18n) -> Self {
        let root = initial_path.cloned().unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));
        let mut browser = FileBrowser::new(root);
        browser.localize(i18n);
        browser.i18n_filename = format!("{}: ", i18n.get("dialog.folder_name"));
        Self {
            browser,
            error_message: None,
            i18n_title: i18n.get("menu.file.open_folder").to_string(),
            i18n_open_btn: i18n.get("menu.file.open_folder").to_string(),
            selected_open_btn: false,
        }
    }
}

impl Dialog for OpenFolderDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        (80, 22)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);
        if w < 30 || h < 10 {
            return;
        }
        self.browser.render(renderer, theme, x, y, w, h);

        // Draw [ Open This Folder ] button next to bottom input line
        let btn_text = format!("[ {} ]", self.i18n_open_btn);
        let btn_w = btn_text.chars().map(|c| c.width().unwrap_or(1) as u16).sum::<u16>();
        let bx = x + w.saturating_sub(btn_w + 3);
        let by = y + h.saturating_sub(2);

        let active_bg = to_ct_color(theme.ui.button_active_bg, theme);
        let active_fg = to_ct_color(theme.ui.button_active_fg, theme);
        let btn_bg = if self.selected_open_btn { active_bg } else { to_ct_color(theme.ui.status_bar_bg, theme) };
        let btn_fg = if self.selected_open_btn { active_fg } else { to_ct_color(theme.ui.status_bar_fg, theme) };

        let mut cur_bx = bx;
        for c in btn_text.chars() {
            let cw = c.width().unwrap_or(1) as u16;
            renderer.set_cell(cur_bx, by, Cell { ch: c, bg: btn_bg, fg: btn_fg, bold: self.selected_open_btn, width: cw as u8, ..Default::default() });
            cur_bx += cw;
        }

        if let Some(ref msg) = self.error_message {
            let mut cur_msg_x = x + 2;
            let msg_y = y + h - 3;
            for c in msg.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_msg_x + cw < x + w - 2 {
                    renderer.set_cell(cur_msg_x, msg_y, Cell { ch: c, bg: to_ct_color(theme.ui.dialog_bg, theme), fg: Color::Red, width: cw as u8, ..Default::default() });
                    cur_msg_x += cw;
                } else {
                    break;
                }
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.browser.input_focused = false;
                self.selected_open_btn = !self.selected_open_btn;
                return DialogResult::Pending;
            }
            KeyCode::Enter => {
                if self.selected_open_btn {
                    // Open currently viewed folder
                    return DialogResult::Ok(Action::ConfirmPath(self.browser.current_dir.clone()));
                }
                // Check if currently selected entry is dir
                if let Some(entry) = self.browser.entries.get(self.browser.selected_idx) {
                    if entry.is_dir && entry.name != ".." {
                        // User can navigate or enter
                    }
                }
            }
            KeyCode::Char('o') if key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL) || key.modifiers.contains(crossterm::event::KeyModifiers::ALT) => {
                return DialogResult::Ok(Action::ConfirmPath(self.browser.current_dir.clone()));
            }
            KeyCode::Esc => return DialogResult::Cancel,
            _ => {}
        }

        if let Some(path) = self.browser.handle_key(key) {
            if path.is_dir() {
                return DialogResult::Ok(Action::ConfirmPath(path));
            } else if let Some(parent) = path.parent() {
                return DialogResult::Ok(Action::ConfirmPath(parent.to_path_buf()));
            }
        }
        DialogResult::Pending
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        if w < 10 || h < 6 {
            return DialogResult::Pending;
        }
        let (mx, my) = (mouse.column, mouse.row);
        let btn_text = format!("[ {} ]", self.i18n_open_btn);
        let btn_w = btn_text.chars().map(|c| c.width().unwrap_or(1) as u16).sum::<u16>();
        let bx = x + w.saturating_sub(btn_w + 3);
        let by = y + h.saturating_sub(2);

        if mouse.kind == MouseEventKind::Down(MouseButton::Left) && my == by && mx >= bx && mx < bx + btn_w {
            return DialogResult::Ok(Action::ConfirmPath(self.browser.current_dir.clone()));
        }

        if let Some(path) = self.browser.handle_mouse(mouse, x, y, w, h) {
            if path.is_dir() {
                return DialogResult::Ok(Action::ConfirmPath(path));
            }
        }
        DialogResult::Pending
    }

    fn set_error(&mut self, msg: String) {
        self.error_message = Some(msg);
    }
}

pub struct PluginManagerDialog {
    pub manifests: Vec<zee_core::plugin::PluginManifest>,
    pub registry_plugins: Vec<zee_core::plugin::RegistryPlugin>,
    pub registries: Vec<String>,
    pub selected_idx: usize,
    pub active_tab: usize, // 0 = Installed, 1 = Registry
    pub search_query: String,
    pub input_focused: bool,
    pub i18n_title: String,
    pub i18n_installed_tab: String,
    pub i18n_registry_tab: String,
    pub i18n_install: String,
    pub i18n_uninstall: String,
    pub i18n_empty: String,
    pub i18n_search: String,
    pub message: Option<(String, bool)>,
}

impl PluginManagerDialog {
    pub fn new(pm: &zee_core::plugin::PluginManager, registries: Option<&[String]>, i18n: &zee_core::I18n) -> Self {
        let manifests = pm.all_manifests();
        let registries_vec: Vec<String> = registries.map(|r| r.to_vec()).unwrap_or_default();
        let registry_plugins = zee_core::plugin::PluginManager::fetch_registries(&registries_vec).unwrap_or_default();
        Self {
            manifests,
            registry_plugins,
            registries: registries_vec,
            selected_idx: 0,
            active_tab: 0,
            search_query: String::new(),
            input_focused: false,
            i18n_title: i18n.get("dialog.plugin.title").to_string(),
            i18n_installed_tab: i18n.get("dialog.plugin.tab_installed").to_string(),
            i18n_registry_tab: i18n.get("dialog.plugin.tab_registry").to_string(),
            i18n_install: i18n.get("dialog.plugin.btn_install").to_string(),
            i18n_uninstall: i18n.get("dialog.plugin.btn_uninstall").to_string(),
            i18n_empty: i18n.get("dialog.plugin.empty").to_string(),
            i18n_search: i18n.get("dialog.plugin.search_placeholder").to_string(),
            message: None,
        }
    }

    pub fn filtered_installed(&self) -> Vec<&zee_core::plugin::PluginManifest> {
        let q = self.search_query.trim().to_lowercase();
        self.manifests.iter().filter(|m| {
            if q.is_empty() { return true; }
            m.name.to_lowercase().contains(&q) || m.id.to_lowercase().contains(&q) || m.description.as_deref().unwrap_or("").to_lowercase().contains(&q)
        }).collect()
    }

    pub fn filtered_registry(&self) -> Vec<&zee_core::plugin::RegistryPlugin> {
        let q = self.search_query.trim().to_lowercase();
        self.registry_plugins.iter().filter(|p| {
            if q.is_empty() { return true; }
            p.name.to_lowercase().contains(&q) || p.id.to_lowercase().contains(&q) || p.description.as_deref().unwrap_or("").to_lowercase().contains(&q)
        }).collect()
    }
}

impl Dialog for PluginManagerDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        (80, 22)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);
        let active_bg = to_ct_color(theme.ui.button_active_bg, theme);
        let active_fg = to_ct_color(theme.ui.button_active_fg, theme);
        let accent = to_ct_color(theme.ui.tab_active_fg, theme);

        // Header Tab bar: [ Installed (0) ]  [ Online Registry (1) ]
        let tab0_str = format!(" [ {} ] ", self.i18n_installed_tab);
        let tab1_str = format!(" [ {} ] ", self.i18n_registry_tab);

        let mut tx = x + 2;
        let ty = y + 1;
        for c in tab0_str.chars() {
            let cw = c.width().unwrap_or(1) as u16;
            let (bg, fg) = if self.active_tab == 0 { (active_bg, active_fg) } else { (dialog_bg, dialog_fg) };
            renderer.set_cell(tx, ty, Cell { ch: c, bg, fg, bold: self.active_tab == 0, width: cw as u8, ..Default::default() });
            tx += cw;
        }
        tx += 2;
        for c in tab1_str.chars() {
            let cw = c.width().unwrap_or(1) as u16;
            let (bg, fg) = if self.active_tab == 1 { (active_bg, active_fg) } else { (dialog_bg, dialog_fg) };
            renderer.set_cell(tx, ty, Cell { ch: c, bg, fg, bold: self.active_tab == 1, width: cw as u8, ..Default::default() });
            tx += cw;
        }

        // Search bar on y + 2
        let sy = y + 2;
        let search_label = "Search: ";
        let mut sx = x + 2;
        for c in search_label.chars() {
            let cw = c.width().unwrap_or(1) as u16;
            renderer.set_cell(sx, sy, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
            sx += cw;
        }
        let input_box_w = (w.saturating_sub(14)).min(40);
        let input_bg = if self.input_focused { active_bg } else { to_ct_color(theme.ui.panel_bg, theme) };
        let input_fg = if self.input_focused { active_fg } else { dialog_fg };
        for dx in 0..input_box_w {
            renderer.set_cell(sx + dx, sy, Cell { ch: ' ', bg: input_bg, ..Default::default() });
        }
        let display_search = if self.search_query.is_empty() && !self.input_focused {
            &self.i18n_search
        } else {
            &self.search_query
        };
        let mut stx = sx;
        for c in display_search.chars() {
            let cw = c.width().unwrap_or(1) as u16;
            if stx + cw < sx + input_box_w {
                renderer.set_cell(stx, sy, Cell { ch: c, bg: input_bg, fg: input_fg, width: cw as u8, ..Default::default() });
                stx += cw;
            }
        }

        // List Area: y + 4 .. y + h - 3
        if w < 24 || h < 10 {
            return;
        }
        let list_top = y + 4;
        let list_h = (h.saturating_sub(7)) as usize;

        if self.active_tab == 0 {
            let installed = self.filtered_installed();
            if installed.is_empty() {
                let mut cur_mx = x + 4;
                let msg_y = y + 6;
                for c in self.i18n_empty.chars() {
                    let cw = c.width().unwrap_or(0) as u16;
                    if cw == 0 { continue; }
                    if cur_mx + cw < x + w.saturating_sub(2) {
                        renderer.set_cell(cur_mx, msg_y, Cell { ch: c, bg: dialog_bg, fg: to_ct_color(theme.editor.line_number, theme), width: cw as u8, ..Default::default() });
                        cur_mx += cw;
                    } else {
                        break;
                    }
                }
            } else {
                let start_idx = if self.selected_idx >= list_h { self.selected_idx - list_h + 1 } else { 0 };
                for row in 0..list_h {
                    let idx = start_idx + row;
                    if idx >= installed.len() { break; }
                    let item = installed[idx];
                    let is_sel = idx == self.selected_idx;
                    let (bg, fg) = if is_sel { (to_ct_color(theme.editor.selection, theme), accent) } else { (dialog_bg, dialog_fg) };

                    let iy = list_top + row as u16;
                    for dx in 1..w - 1 {
                        renderer.set_cell(x + dx, iy, Cell { ch: ' ', bg, ..Default::default() });
                    }

                    let type_str = match item.plugin_type {
                        zee_core::plugin::PluginType::Lua => "Lua",
                        zee_core::plugin::PluginType::Theme => "Theme",
                        zee_core::plugin::PluginType::Syntax => "Syntax",
                        zee_core::plugin::PluginType::Locale => "Locale",
                        zee_core::plugin::PluginType::Unsupported => "Unsupported",
                    };
                    let exp_str = if item.is_experimental() { " [Exp]" } else { "" };
                    let name_str = format!("{}{exp_str} [{}] v{}", item.name, type_str, item.version);
                    let mut cur_x = x + 3;
                    for c in name_str.chars() {
                        let cw = c.width().unwrap_or(1) as u16;
                        if cur_x + cw < x + 30 {
                            renderer.set_cell(cur_x, iy, Cell { ch: c, bg, fg, bold: is_sel, width: cw as u8, ..Default::default() });
                            cur_x += cw;
                        }
                    }

                    // Description
                    if let Some(ref desc) = item.description {
                        let mut desc_x = x + 32;
                        for c in desc.chars() {
                            let cw = c.width().unwrap_or(1) as u16;
                            if desc_x + cw < x + w - 16 {
                                renderer.set_cell(desc_x, iy, Cell { ch: c, bg, fg: to_ct_color(theme.editor.line_number, theme), width: cw as u8, ..Default::default() });
                                desc_x += cw;
                            }
                        }
                    }

                    // Uninstall action hint
                    if is_sel {
                        let act_str = format!("[ {} ]", self.i18n_uninstall);
                        let act_w: u16 = act_str.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
                        let mut ax = x + w.saturating_sub(act_w + 3);
                        for c in act_str.chars() {
                            let cw = c.width().unwrap_or(0) as u16;
                            if cw == 0 { continue; }
                            if ax + cw < x + w.saturating_sub(1) {
                                renderer.set_cell(ax, iy, Cell { ch: c, bg: active_bg, fg: active_fg, bold: true, width: cw as u8, ..Default::default() });
                                ax += cw;
                            }
                        }
                    }
                }
            }
        } else {
            let registry = self.filtered_registry();
            if registry.is_empty() {
                let msg_x = x + 4;
                let msg_y = y + 6;
                let empty_txt = "No plugins found in registry";
                for (i, c) in empty_txt.chars().enumerate() {
                    renderer.set_cell(msg_x + i as u16, msg_y, Cell { ch: c, bg: dialog_bg, fg: to_ct_color(theme.editor.line_number, theme), ..Default::default() });
                }
            } else {
                let start_idx = if self.selected_idx >= list_h { self.selected_idx - list_h + 1 } else { 0 };
                for row in 0..list_h {
                    let idx = start_idx + row;
                    if idx >= registry.len() { break; }
                    let item = registry[idx];
                    let installed_opt = self.manifests.iter().find(|m| m.id == item.id);
                    let is_installed = installed_opt.is_some();
                    let has_update = installed_opt.map_or(false, |m| {
                        zee_core::plugin::PluginManager::is_newer_version(&m.version, &item.version)
                    });
                    let is_sel = idx == self.selected_idx;
                    let (bg, fg) = if is_sel { (to_ct_color(theme.editor.selection, theme), accent) } else { (dialog_bg, dialog_fg) };

                    let iy = list_top + row as u16;
                    for dx in 1..w - 1 {
                        renderer.set_cell(x + dx, iy, Cell { ch: ' ', bg, ..Default::default() });
                    }

                    let type_str = match item.plugin_type {
                        zee_core::plugin::PluginType::Lua => "Lua",
                        zee_core::plugin::PluginType::Theme => "Theme",
                        zee_core::plugin::PluginType::Syntax => "Syntax",
                        zee_core::plugin::PluginType::Locale => "Locale",
                        zee_core::plugin::PluginType::Unsupported => "Unsupported",
                    };
                    let exp_str = if item.is_experimental() { " [Exp]" } else { "" };
                    let name_str = if has_update {
                        format!("{}{exp_str} [{}] v{} ➔ v{}", item.name, type_str, installed_opt.unwrap().version, item.version)
                    } else {
                        format!("{}{exp_str} [{}] v{}", item.name, type_str, item.version)
                    };
                    let mut cur_x = x + 3;
                    for c in name_str.chars() {
                        let cw = c.width().unwrap_or(1) as u16;
                        if cur_x + cw < x + 35 {
                            renderer.set_cell(cur_x, iy, Cell { ch: c, bg, fg, bold: is_sel, width: cw as u8, ..Default::default() });
                            cur_x += cw;
                        }
                    }

                    // Description
                    if let Some(ref desc) = item.description {
                        let mut desc_x = x + 36;
                        for c in desc.chars() {
                            let cw = c.width().unwrap_or(1) as u16;
                            if desc_x + cw < x + w - 18 {
                                renderer.set_cell(desc_x, iy, Cell { ch: c, bg, fg: to_ct_color(theme.editor.line_number, theme), width: cw as u8, ..Default::default() });
                                desc_x += cw;
                            }
                        }
                    }

                    // Install / Update / Installed badge
                    let (badge, is_actionable) = if has_update {
                        ("⬆ Update", true)
                    } else if is_installed {
                        ("✓ Installed", false)
                    } else {
                        (self.i18n_install.as_str(), true)
                    };
                    let act_str = format!("[ {} ]", badge);
                    let act_w: u16 = act_str.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
                    let mut ax = x + w.saturating_sub(act_w + 3);
                    let (b_bg, b_fg) = if is_sel && is_actionable {
                        (active_bg, active_fg)
                    } else if has_update {
                        (Color::Yellow, Color::Black)
                    } else {
                        (to_ct_color(theme.ui.status_bar_bg, theme), to_ct_color(theme.ui.status_bar_fg, theme))
                    };
                    for c in act_str.chars() {
                        let cw = c.width().unwrap_or(0) as u16;
                        if cw == 0 { continue; }
                        if ax + cw < x + w.saturating_sub(1) {
                            renderer.set_cell(ax, iy, Cell { ch: c, bg: b_bg, fg: b_fg, bold: is_sel || has_update, width: cw as u8, ..Default::default() });
                            ax += cw;
                        }
                    }
                }
            }
        }

        // Bottom status message or hints
        let by = y + h - 2;
        if let Some((ref msg, is_err)) = self.message {
            let msg_fg = if is_err { Color::Red } else { Color::Green };
            let mut cur_x = x + 2;
            for c in msg.chars() {
                let cw = c.width().unwrap_or(1) as u16;
                if cur_x + cw < x + w - 2 {
                    renderer.set_cell(cur_x, by, Cell { ch: c, bg: dialog_bg, fg: msg_fg, width: cw as u8, ..Default::default() });
                    cur_x += cw;
                }
            }
        } else {
            let hint = "Tab: Switch Tab | ↑↓: Select | Enter: Install/Uninstall | /: Search | Esc: Close";
            let mut cur_x = x + 2;
            for c in hint.chars() {
                let cw = c.width().unwrap_or(1) as u16;
                if cur_x + cw < x + w - 2 {
                    renderer.set_cell(cur_x, by, Cell { ch: c, bg: dialog_bg, fg: to_ct_color(theme.editor.line_number, theme), width: cw as u8, ..Default::default() });
                    cur_x += cw;
                }
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        if self.input_focused {
            match key.code {
                KeyCode::Esc => {
                    self.input_focused = false;
                    return DialogResult::Pending;
                }
                KeyCode::Enter => {
                    self.input_focused = false;
                    return DialogResult::Pending;
                }
                KeyCode::Backspace => {
                    self.search_query.pop();
                    self.selected_idx = 0;
                    return DialogResult::Pending;
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL)
                        && !key.modifiers.contains(crossterm::event::KeyModifiers::ALT) =>
                {
                    self.search_query.push(c);
                    self.selected_idx = 0;
                    return DialogResult::Pending;
                }
                _ => return DialogResult::Pending,
            }
        }

        match key.code {
            KeyCode::Esc => DialogResult::Cancel,
            KeyCode::Tab => {
                self.active_tab = (self.active_tab + 1) % 2;
                self.selected_idx = 0;
                DialogResult::Pending
            }
            KeyCode::BackTab => {
                self.active_tab = if self.active_tab == 0 { 1 } else { 0 };
                self.selected_idx = 0;
                DialogResult::Pending
            }
            KeyCode::Char('/') => {
                self.input_focused = true;
                DialogResult::Pending
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.selected_idx > 0 {
                    self.selected_idx -= 1;
                }
                DialogResult::Pending
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let count = if self.active_tab == 0 {
                    self.filtered_installed().len()
                } else {
                    self.filtered_registry().len()
                };
                if count > 0 && self.selected_idx + 1 < count {
                    self.selected_idx += 1;
                }
                DialogResult::Pending
            }
            KeyCode::Enter => {
                if self.active_tab == 0 {
                    let installed = self.filtered_installed();
                    if let Some(item) = installed.get(self.selected_idx) {
                        let id = item.id.clone();
                        match zee_core::plugin::PluginManager::uninstall_plugin_by_id(&id) {
                            Ok(true) => {
                                self.message = Some((format!("Plugin '{}' uninstalled successfully", id), false));
                                let pm = zee_core::plugin::PluginManager::new();
                                self.manifests = pm.all_manifests();
                                if self.selected_idx >= self.filtered_installed().len() && self.selected_idx > 0 {
                                    self.selected_idx -= 1;
                                }
                            }
                            Ok(false) => {
                                self.message = Some((format!("Plugin '{}' not found", id), true));
                            }
                            Err(e) => {
                                self.message = Some((format!("Failed to uninstall: {}", e), true));
                            }
                        }
                    }
                } else {
                    let registry = self.filtered_registry();
                    if let Some(item) = registry.get(self.selected_idx) {
                        let id = item.id.clone();
                        let installed_opt = self.manifests.iter().find(|m| m.id == id);
                        let is_installed = installed_opt.is_some();
                        let has_update = installed_opt.map_or(false, |m| {
                            zee_core::plugin::PluginManager::is_newer_version(&m.version, &item.version)
                        });

                        if !is_installed || has_update {
                            let action_label = if has_update { "updated" } else { "installed" };
                            let configured = if self.registries.is_empty() {
                                None
                            } else {
                                Some(self.registries.as_slice())
                            };
                            match zee_core::plugin::PluginManager::install_from_registry(&id, None, configured) {
                                Ok(()) => {
                                    self.message = Some((format!("Plugin '{}' {} successfully (v{})", id, action_label, item.version), false));
                                    let pm = zee_core::plugin::PluginManager::new();
                                    self.manifests = pm.all_manifests();
                                }
                                Err(e) => {
                                    self.message = Some((format!("Failed to {}: {}", if has_update { "update" } else { "install" }, e), true));
                                }
                            }
                        }
                    }
                }
                DialogResult::Pending
            }
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        let (mx, my) = (mouse.column, mouse.row);
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            // Check tab header click
            if my == y + 1 {
                if mx >= x + 2 && mx < x + 16 {
                    self.active_tab = 0;
                    self.selected_idx = 0;
                } else if mx >= x + 18 && mx < x + 36 {
                    self.active_tab = 1;
                    self.selected_idx = 0;
                }
                return DialogResult::Pending;
            }
            // Check search bar click
            if my == y + 2 && mx >= x + 10 && mx < x + 50 {
                self.input_focused = true;
                return DialogResult::Pending;
            }
            // Check list row click
            let list_top = y + 4;
            let list_h = (h.saturating_sub(7)) as usize;
            if list_h > 0 && my >= list_top && my < list_top + list_h as u16 {
                let start_idx = if self.selected_idx >= list_h {
                    self.selected_idx - list_h + 1
                } else {
                    0
                };
                let clicked_idx = start_idx + (my - list_top) as usize;
                let count = if self.active_tab == 0 { self.filtered_installed().len() } else { self.filtered_registry().len() };
                if clicked_idx < count {
                    self.selected_idx = clicked_idx;
                    self.input_focused = false;
                    // Trigger enter on click if near action button
                    if mx >= x + w.saturating_sub(16) {
                        return self.handle_key(KeyEvent::new(KeyCode::Enter, crossterm::event::KeyModifiers::NONE));
                    }
                }
            }
        }
        DialogResult::Pending
    }

    fn cursor_pos(&self) -> Option<(u16, u16)> {
        if self.input_focused {
            let label_len = 8u16; // "Search: "
            let text_len: u16 = self.search_query.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let max_x = self.dimensions().0.saturating_sub(3);
            Some(((2 + label_len + text_len).min(max_x), 2))
        } else {
            None
        }
    }
}

pub struct SaveAsDialog {
    pub browser: FileBrowser,
    pub error_message: Option<String>,
    pub i18n_title: String,
}

impl SaveAsDialog {
    pub fn new(current_path: Option<&PathBuf>, default_ext: Option<&str>, encoding: zee_core::Encoding, i18n: &zee_core::I18n) -> Self {
        let mut browser = FileBrowser::new(
            current_path
                .and_then(|p| p.parent())
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))),
        );
        
        browser.is_save_mode = true;
        browser.encoding = encoding;
        let ext = default_ext.unwrap_or(".txt");
        browser.default_ext = if ext == ".md" { ".md" } else { ".txt" };

        if let Some(path) = current_path {
            if let Some(name) = path.file_name() {
                browser.input_text = name.to_string_lossy().to_string();
            }
        } else {
            browser.input_text = format!("untitled{}", browser.default_ext);
        }
        
        browser.input_focused = true;
        browser.localize(i18n);
        
        Self { 
            browser,
            error_message: None,
            i18n_title: i18n.get("dialog.save_as").to_string(),
        }
    }
}

impl Dialog for SaveAsDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        (80, 22)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);
        self.browser.render(renderer, theme, x, y, w, h);

        if let Some(ref msg) = self.error_message {
            let mut cur_msg_x = x + 2;
            let msg_y = y + h - 3;
            for c in msg.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_msg_x + cw < x + w - 2 {
                    renderer.set_cell(cur_msg_x, msg_y, Cell { ch: c, bg: to_ct_color(theme.ui.dialog_bg, theme), fg: Color::Red, width: cw as u8, ..Default::default() });
                    cur_msg_x += cw;
                } else {
                    break;
                }
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        if let Some(path) = self.browser.handle_key(key) {
            return DialogResult::Ok(Action::ConfirmPath(path));
        }
        match key.code {
            KeyCode::Esc => DialogResult::Cancel,
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        if let Some(path) = self.browser.handle_mouse(mouse, x, y, w, h) {
            return DialogResult::Ok(Action::ConfirmPath(path));
        }
        DialogResult::Pending
    }

    fn set_error(&mut self, msg: String) {
        self.error_message = Some(msg);
    }

    fn cursor_pos(&self) -> Option<(u16, u16)> {
        if self.browser.input_focused {
            let label_len: u16 = self.browser.i18n_filename.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let text_len: u16 = self.browser.input_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let max_x = self.dimensions().0.saturating_sub(3);
            Some(((2 + label_len + text_len).min(max_x), self.dimensions().1.saturating_sub(2)))
        } else {
            None
        }
    }

    fn selected_encoding(&self) -> Option<zee_core::Encoding> {
        Some(self.browser.encoding)
    }
}

pub struct MessageDialog {
    pub title: String,
    pub message: String,
    pub buttons: Vec<(String, Action)>,
    pub selected_btn: usize,
}

impl MessageDialog {
    pub fn new(title: String, message: String, buttons: Vec<(String, Action)>) -> Self {
        Self {
            title,
            message,
            buttons,
            selected_btn: 0,
        }
    }
}

impl Dialog for MessageDialog {
    fn title(&self) -> &str {
        &self.title
    }

    fn dimensions(&self) -> (u16, u16) {
        let title_w: u16 = self.title.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let max_line_w: u16 = self.message.lines().map(|line| {
            line.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>()
        }).max().unwrap_or(0);
        let spacer = 2u16;
        let btns_w: u16 = self.buttons.iter().map(|(s, _)| {
            s.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4
        }).sum::<u16>() + (self.buttons.len().saturating_sub(1) as u16 * spacer);

        let content_w = title_w.max(max_line_w).max(btns_w);
        // Ensure generous dialog width with padding, minimum 58
        let w = ((content_w + 12).max(58)).min(74);
        let line_count = self.message.lines().count().max(1) as u16;
        let h = (line_count + 6).max(8);
        (w, h)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);

        let lines: Vec<&str> = self.message.lines().collect();
        let start_y = y + 2;
        for (i, line) in lines.iter().enumerate() {
            let line_w: u16 = line.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let lx = (x + (w.saturating_sub(line_w)) / 2).max(x + 2);
            let ly = start_y + i as u16;
            let mut cur_lx = lx;
            for c in line.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_lx + cw <= x + w - 3 {
                    renderer.set_cell(cur_lx, ly, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                }
                cur_lx += cw;
            }
        }

        // Buttons
        let spacer = 2u16;
        let total_btns_width: u16 = self.buttons.iter().map(|(s, _)| s.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4).sum::<u16>() + (self.buttons.len().saturating_sub(1) as u16 * spacer);
        let mut bx = x + (w.saturating_sub(total_btns_width)) / 2;
        let by = y + h - 2;

        for (i, (s, _)) in self.buttons.iter().enumerate() {
            let btn_text = format!("[ {} ]", s);
            let is_selected = i == self.selected_btn;
            let bg = if is_selected { to_ct_color(theme.ui.button_active_bg, theme) } else { to_ct_color(theme.ui.panel_bg, theme) };
            let fg = if is_selected { to_ct_color(theme.ui.button_active_fg, theme) } else { to_ct_color(theme.ui.panel_fg, theme) };

            for c in btn_text.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                renderer.set_cell(bx, by, Cell { ch: c, bg, fg, width: cw as u8, ..Default::default() });
                bx += cw;
            }
            bx += spacer;
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        match key.code {
            KeyCode::Left | KeyCode::BackTab | KeyCode::Up => {
                if self.selected_btn > 0 {
                    self.selected_btn -= 1;
                } else {
                    self.selected_btn = self.buttons.len().saturating_sub(1);
                }
                DialogResult::Pending
            }
            KeyCode::Right | KeyCode::Tab | KeyCode::Down => {
                if self.selected_btn + 1 < self.buttons.len() {
                    self.selected_btn += 1;
                } else {
                    self.selected_btn = 0;
                }
                DialogResult::Pending
            }
            KeyCode::Enter => {
                if let Some((_, action)) = self.buttons.get(self.selected_btn) {
                    DialogResult::Ok(action.clone())
                } else {
                    DialogResult::Cancel
                }
            }
            KeyCode::Esc => DialogResult::Cancel,
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return DialogResult::Pending;
        }

        let (mx, my) = (mouse.column, mouse.row);
        if my == y + h - 2 {
            let spacer = 2u16;
            let total_btns_width: u16 = self.buttons.iter().map(|(s, _)| s.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4).sum::<u16>() + (self.buttons.len().saturating_sub(1) as u16 * spacer);
            let mut bx = x + (w.saturating_sub(total_btns_width)) / 2;
            for (i, (s, _)) in self.buttons.iter().enumerate() {
                let btn_len = s.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4;
                if mx >= bx && mx < bx + btn_len {
                    return DialogResult::Ok(self.buttons[i].1.clone());
                }
                bx += btn_len + spacer;
            }
        }
        DialogResult::Pending
    }
}

pub struct AboutDialog {
    pub i18n_about: String,
    pub i18n_ok: String,
    pub i18n_version: String,
    pub i18n_license: String,
}

impl AboutDialog {
    pub fn new(i18n: &zee_core::I18n) -> Self {
        Self {
            i18n_about: i18n.get("dialog.about").to_string(),
            i18n_ok: i18n.get("dialog.ok").to_string(),
            i18n_version: i18n.get("about.version").to_string(),
            i18n_license: i18n.get("about.license").to_string(),
        }
    }
}

impl Dialog for AboutDialog {
    fn title(&self) -> &str {
        &self.i18n_about
    }

    fn dimensions(&self) -> (u16, u16) {
        (60, 10)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);

        let content = [
            "zee".to_string(),
            format!("{}: v{}", self.i18n_version, env!("CARGO_PKG_VERSION")),
            "A lightweight, modern CLI editor.".to_string(),
            "".to_string(),
            format!("{}: Apache-2.0", self.i18n_license),
        ];

        for (i, line) in content.iter().enumerate() {
            let line_w: u16 = line.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let lx = (x + (w.saturating_sub(line_w)) / 2).max(x + 2);
            let ly = y + 2 + i as u16;
            let mut cur_lx = lx;
            for c in line.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_lx + cw <= x + w - 3 {
                    renderer.set_cell(cur_lx, ly, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                }
                cur_lx += cw;
            }
        }

        let btn_text = format!("[ {} ]", self.i18n_ok);
        let btn_w: u16 = btn_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let mut bx = x + (w.saturating_sub(btn_w)) / 2;
        let by = y + h - 2;
        for c in btn_text.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            renderer.set_cell(bx, by, Cell {
                ch: c,
                bg: to_ct_color(theme.ui.button_active_bg, theme),
                fg: to_ct_color(theme.ui.button_active_fg, theme),
                width: cw as u8,
                ..Default::default()
            });
            bx += cw;
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        match key.code {
            KeyCode::Enter | KeyCode::Esc => DialogResult::Ok(Action::Confirm),
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return DialogResult::Pending;
        }
        let (mx, my) = (mouse.column, mouse.row);
        let btn_text = format!("[ {} ]", self.i18n_ok);
        let btn_w: u16 = btn_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let bx = x + (w.saturating_sub(btn_w)) / 2;
        let by = y + h - 2;
        if my == by && mx >= bx && mx < bx + btn_w {
            return DialogResult::Ok(Action::Confirm);
        }
        DialogResult::Pending
    }
}

#[derive(Debug, Clone)]
pub enum UpdateState {
    Checking,
    UpToDate { version: String },
    Available { latest_version: String, asset_url: Option<String>, html_url: String },
    Downloading,
    Success,
    Failed { error: String, html_url: Option<String> },
}

enum UpdateMsg {
    CheckDone(Result<zee_core::selfupdate::ReleaseInfo, String>),
    ApplyDone(Result<(), String>),
}

pub struct UpdateDialog {
    pub state: std::sync::Mutex<UpdateState>,
    pub selected_btn: std::sync::Mutex<usize>,
    rx: std::sync::mpsc::Receiver<UpdateMsg>,
    tx: std::sync::mpsc::Sender<UpdateMsg>,
    pub i18n_title: String,
    pub i18n_ok: String,
    pub i18n_cancel: String,
    pub i18n_update_now: String,
    pub i18n_open_url: String,
    pub i18n_checking: String,
    pub i18n_up_to_date: String,
    pub i18n_available: String,
    pub i18n_downloading: String,
    pub i18n_success: String,
    pub i18n_failed: String,
    pub i18n_no_direct_package: String,
    pub i18n_restart: String,
}

impl UpdateDialog {
    pub fn new(i18n: &zee_core::I18n, include_prerelease: bool) -> Self {
        let dialog = Self::new_without_check(i18n);
        let tx_check = dialog.tx.clone();
        std::thread::spawn(move || {
            let res = zee_core::selfupdate::check_latest_with_options(zee_core::selfupdate::AppType::Cli, include_prerelease)
                .map_err(|e| e.to_string());
            let _ = tx_check.send(UpdateMsg::CheckDone(res));
        });
        dialog
    }

    /// Constructs an `UpdateDialog` without spawning the background network check thread.
    /// Used by `Self::new` (which attaches the background check) and by deterministic unit
    /// tests so test assertions never race against an asynchronous `UpdateMsg::CheckDone`.
    fn new_without_check(i18n: &zee_core::I18n) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            state: std::sync::Mutex::new(UpdateState::Checking),
            selected_btn: std::sync::Mutex::new(0),
            rx,
            tx,
            i18n_title: i18n.get("dialog.update.title").to_string(),
            i18n_ok: i18n.get("dialog.ok").to_string(),
            i18n_cancel: i18n.get("dialog.cancel").to_string(),
            i18n_update_now: i18n.get("dialog.update.btn_update").to_string(),
            i18n_open_url: i18n.get("dialog.update.btn_open_url").to_string(),
            i18n_checking: i18n.get("dialog.update.checking").to_string(),
            i18n_up_to_date: i18n.get("dialog.update.up_to_date").to_string(),
            i18n_available: i18n.get("dialog.update.available").to_string(),
            i18n_downloading: i18n.get("dialog.update.downloading").to_string(),
            i18n_success: {
                let s = i18n.get("dialog.update.success_cli");
                if s == "dialog.update.success_cli" {
                    i18n.get("dialog.update.success").to_string()
                } else {
                    s.to_string()
                }
            },
            i18n_failed: i18n.get("dialog.update.failed").to_string(),
            i18n_no_direct_package: i18n.get("dialog.update.no_direct_package").to_string(),
            i18n_restart: {
                let s = i18n.get("dialog.update.btn_restart");
                if s == "dialog.update.btn_restart" {
                    "Restart".to_string()
                } else {
                    s.to_string()
                }
            },
        }
    }

    pub fn get_buttons<'a>(&'a self, state: &'a UpdateState) -> Vec<&'a str> {
        match state {
            UpdateState::Checking | UpdateState::Downloading => vec![],
            UpdateState::UpToDate { .. } => vec![&self.i18n_ok],
            UpdateState::Success => vec![&self.i18n_restart],
            UpdateState::Available { asset_url, .. } => {
                if asset_url.is_some() {
                    vec![&self.i18n_update_now, &self.i18n_cancel, &self.i18n_open_url]
                } else {
                    vec![&self.i18n_open_url, &self.i18n_cancel]
                }
            }
            UpdateState::Failed { .. } => vec![&self.i18n_ok, &self.i18n_open_url],
        }
    }

    fn poll_messages(&self) {
        while let Ok(msg) = self.rx.try_recv() {
            let mut state = self.state.lock().unwrap();
            let mut selected = self.selected_btn.lock().unwrap();
            match msg {
                UpdateMsg::CheckDone(res) => {
                    match res {
                        Ok(info) => {
                            if zee_core::selfupdate::is_newer(zee_core::selfupdate::CURRENT_VERSION, &info.version) {
                                *state = UpdateState::Available {
                                    latest_version: info.version,
                                    asset_url: info.asset_url,
                                    html_url: info.html_url,
                                };
                                *selected = 0;
                            } else {
                                *state = UpdateState::UpToDate {
                                    version: info.version,
                                };
                                *selected = 0;
                            }
                        }
                        Err(err) => {
                            *state = UpdateState::Failed {
                                error: err,
                                html_url: Some(format!("https://github.com/{}/releases", zee_core::selfupdate::GITHUB_REPO)),
                            };
                            *selected = 0;
                        }
                    }
                }
                UpdateMsg::ApplyDone(res) => {
                    match res {
                        Ok(()) => {
                            *state = UpdateState::Success;
                            *selected = 0;
                        }
                        Err(err) => {
                            *state = UpdateState::Failed {
                                error: err,
                                html_url: Some(format!("https://github.com/{}/releases", zee_core::selfupdate::GITHUB_REPO)),
                            };
                            *selected = 0;
                        }
                    }
                }
            }
        }
    }

    fn trigger_update(&self, asset_url: Option<String>, _html_url: String) {
        if let Some(url) = asset_url {
            let mut state = self.state.lock().unwrap();
            *state = UpdateState::Downloading;
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let res = zee_core::selfupdate::apply_update(&url, zee_core::selfupdate::AppType::Cli)
                    .map_err(|e| e.to_string());
                let _ = tx.send(UpdateMsg::ApplyDone(res));
            });
        }
    }
}

impl Dialog for UpdateDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        (70, 11)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        self.poll_messages();

        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);

        let mut raw_lines = Vec::new();

        let state = self.state.lock().unwrap().clone();
        match &state {
            UpdateState::Checking => {
                raw_lines.push(self.i18n_checking.clone());
            }
            UpdateState::UpToDate { version } => {
                raw_lines.push(self.i18n_up_to_date.replace("{version}", version));
            }
            UpdateState::Available { latest_version, asset_url, .. } => {
                raw_lines.push(self.i18n_available.replace("{version}", latest_version));
                if asset_url.is_none() {
                    raw_lines.push(self.i18n_no_direct_package.clone());
                }
            }
            UpdateState::Downloading => {
                raw_lines.push(self.i18n_downloading.clone());
            }
            UpdateState::Success => {
                raw_lines.push(self.i18n_success.clone());
            }
            UpdateState::Failed { error, .. } => {
                raw_lines.push(self.i18n_failed.replace("{error}", error));
            }
        }

        let mut display_lines = Vec::new();
        let max_content_w = (w.saturating_sub(6)) as usize;
        for raw_line in raw_lines {
            let line_w: usize = raw_line.chars().map(|c| c.width().unwrap_or(0)).sum();
            if line_w <= max_content_w {
                display_lines.push(raw_line);
            } else {
                let mut cur_line = String::new();
                let mut cur_w = 0;
                for word in raw_line.split(' ') {
                    let word_w: usize = word.chars().map(|c| c.width().unwrap_or(0)).sum();
                    if cur_w == 0 {
                        cur_line.push_str(word);
                        cur_w += word_w;
                    } else if cur_w + 1 + word_w <= max_content_w {
                        cur_line.push(' ');
                        cur_line.push_str(word);
                        cur_w += 1 + word_w;
                    } else {
                        display_lines.push(cur_line);
                        cur_line = word.to_string();
                        cur_w = word_w;
                    }
                }
                if !cur_line.is_empty() {
                    display_lines.push(cur_line);
                }
            }
        }

        for (i, line) in display_lines.iter().enumerate() {
            let line_w: u16 = line.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let lx = (x + (w.saturating_sub(line_w)) / 2).max(x + 2);
            let ly = y + 2 + i as u16;
            let mut cur_lx = lx;
            for c in line.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_lx + cw <= x + w - 3 {
                    renderer.set_cell(cur_lx, ly, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                }
                cur_lx += cw;
            }
        }

        // Render buttons
        let buttons = self.get_buttons(&state);

        if !buttons.is_empty() {
            let total_btn_len: usize = buttons
                .iter()
                .map(|b| b.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>() + 4)
                .sum::<usize>()
                + (buttons.len().saturating_sub(1) * 2);
            let mut bx = x + (w.saturating_sub(total_btn_len as u16)) / 2;
            let by = y + h.saturating_sub(2);

            let selected_idx = *self.selected_btn.lock().unwrap();

            for (idx, btn) in buttons.iter().enumerate() {
                let is_sel = idx == selected_idx;
                let (btn_bg, btn_fg) = if is_sel {
                    (to_ct_color(theme.ui.button_active_bg, theme), to_ct_color(theme.ui.button_active_fg, theme))
                } else {
                    (to_ct_color(theme.ui.status_bar_bg, theme), to_ct_color(theme.ui.status_bar_fg, theme))
                };

                let text = format!("[ {} ]", btn);
                for c in text.chars() {
                    let cw = c.width().unwrap_or(0) as u16;
                    renderer.set_cell(bx, by, Cell {
                        ch: c,
                        bg: btn_bg,
                        fg: btn_fg,
                        width: cw as u8,
                        ..Default::default()
                    });
                    bx += cw;
                }
                bx += 2;
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        self.poll_messages();

        let state = self.state.lock().unwrap().clone();
        let buttons = self.get_buttons(&state);
        let num_buttons = buttons.len();

        match key.code {
            KeyCode::Esc => DialogResult::Cancel,
            KeyCode::Left | KeyCode::BackTab => {
                if num_buttons > 0 {
                    let mut sel = self.selected_btn.lock().unwrap();
                    *sel = (*sel + num_buttons - 1) % num_buttons;
                }
                DialogResult::Pending
            }
            KeyCode::Right | KeyCode::Tab => {
                if num_buttons > 0 {
                    let mut sel = self.selected_btn.lock().unwrap();
                    *sel = (*sel + 1) % num_buttons;
                }
                DialogResult::Pending
            }
            KeyCode::Enter => {
                let sel = *self.selected_btn.lock().unwrap();
                match &state {
                    UpdateState::Checking | UpdateState::Downloading => DialogResult::Pending,
                    UpdateState::UpToDate { .. } => DialogResult::Ok(Action::Confirm),
                    UpdateState::Success => DialogResult::Ok(Action::RestartAndUpdate),
                    UpdateState::Available { asset_url, html_url, .. } => {
                        let html_url = html_url.clone();
                        if asset_url.is_some() {
                            match sel {
                                0 => {
                                    self.trigger_update(asset_url.clone(), html_url);
                                    DialogResult::Pending
                                }
                                1 => DialogResult::Cancel,
                                2 => {
                                    let _ = zee_core::selfupdate::open_url(&html_url);
                                    DialogResult::Pending
                                }
                                _ => DialogResult::Pending,
                            }
                        } else {
                            match sel {
                                0 => {
                                    let _ = zee_core::selfupdate::open_url(&html_url);
                                    DialogResult::Pending
                                }
                                1 => DialogResult::Cancel,
                                _ => DialogResult::Pending,
                            }
                        }
                    }
                    UpdateState::Failed { html_url, .. } => {
                        let html_url = html_url.clone();
                        match sel {
                            0 => DialogResult::Ok(Action::Confirm),
                            1 => {
                                if let Some(url) = html_url {
                                    let _ = zee_core::selfupdate::open_url(&url);
                                }
                                DialogResult::Pending
                            }
                            _ => DialogResult::Pending,
                        }
                    }
                }
            }
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        self.poll_messages();
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return DialogResult::Pending;
        }

        let (mx, my) = (mouse.column, mouse.row);
        let by = y + h - 2;
        if my != by {
            return DialogResult::Pending;
        }

        let state = self.state.lock().unwrap().clone();
        let buttons = self.get_buttons(&state);

        if buttons.is_empty() {
            return DialogResult::Pending;
        }

        let total_btn_len: usize = buttons
            .iter()
            .map(|b| b.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>() + 4)
            .sum::<usize>()
            + (buttons.len().saturating_sub(1) * 2);
        let mut bx = x + (w.saturating_sub(total_btn_len as u16)) / 2;

        for (idx, btn) in buttons.iter().enumerate() {
            let btn_w = (btn.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>() + 4) as u16;
            if mx >= bx && mx < bx + btn_w {
                *self.selected_btn.lock().unwrap() = idx;
                return self.handle_key(KeyEvent::from(KeyCode::Enter));
            }
            bx += btn_w + 2;
        }

        DialogResult::Pending
    }
}

pub struct ReopenConfirmationDialog {
    pub i18n_title: String,
    pub i18n_message: String,
    pub i18n_discard: String,
    pub i18n_cancel: String,
    pub selected_btn: usize,
}


impl ReopenConfirmationDialog {
    pub fn new(i18n: &zee_core::I18n) -> Self {
        Self {
            i18n_title: i18n.get("dialog.reopen_file").to_string(),
            i18n_message: i18n.get("dialog.discard_reopen_prompt").to_string(),
            i18n_discard: i18n.get("dialog.discard_reopen").to_string(),
            i18n_cancel: i18n.get("dialog.cancel").to_string(),
            selected_btn: 0,
        }
    }
}

impl Dialog for ReopenConfirmationDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        let title_w: u16 = self.i18n_title.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let msg_w: u16 = self.i18n_message.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let buttons = [&self.i18n_discard, &self.i18n_cancel];
        let spacer = 2u16;
        let btns_w: u16 = buttons.iter().map(|s| s.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4).sum::<u16>() + spacer;
        let content_w = title_w.max(msg_w).max(btns_w);
        let w = ((content_w + 14).max(64)).min(76);
        (w, 8)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);

        let msg_w: u16 = self.i18n_message.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let lx = (x + (w.saturating_sub(msg_w)) / 2).max(x + 2);
        let ly = y + 2;
        let mut cur_lx = lx;
        for c in self.i18n_message.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_lx + cw <= x + w - 3 {
                renderer.set_cell(cur_lx, ly, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
            }
            cur_lx += cw;
        }

        let buttons = [&self.i18n_discard, &self.i18n_cancel];
        let spacer = 2u16;
        let total_btns_width: u16 = buttons.iter().map(|s| s.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4).sum::<u16>() + spacer;
        let mut bx = x + (w.saturating_sub(total_btns_width)) / 2;
        let by = y + h - 2;

        for (i, s) in buttons.iter().enumerate() {
            let btn_text = format!("[ {} ]", s);
            let is_selected = i == self.selected_btn;
            let bg = if is_selected { to_ct_color(theme.ui.button_active_bg, theme) } else { to_ct_color(theme.ui.panel_bg, theme) };
            let fg = if is_selected { to_ct_color(theme.ui.button_active_fg, theme) } else { to_ct_color(theme.ui.panel_fg, theme) };

            for c in btn_text.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                renderer.set_cell(bx, by, Cell { ch: c, bg, fg, width: cw as u8, ..Default::default() });
                bx += cw;
            }
            bx += spacer;
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        match key.code {
            KeyCode::Left | KeyCode::BackTab | KeyCode::Right | KeyCode::Tab => {
                self.selected_btn = 1 - self.selected_btn;
                DialogResult::Pending
            }
            KeyCode::Enter => {
                if self.selected_btn == 0 {
                    DialogResult::Ok(Action::Discard)
                } else {
                    DialogResult::Cancel
                }
            }
            KeyCode::Esc => DialogResult::Cancel,
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return DialogResult::Pending;
        }
        let (mx, my) = (mouse.column, mouse.row);
        if my == y + h - 2 {
            let buttons = [&self.i18n_discard, &self.i18n_cancel];
            let spacer = 2u16;
            let total_btns_width: u16 = buttons.iter().map(|s| s.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4).sum::<u16>() + spacer;
            let mut bx = x + (w.saturating_sub(total_btns_width)) / 2;
            for (i, s) in buttons.iter().enumerate() {
                let btn_len = s.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4;
                if mx >= bx && mx < bx + btn_len {
                    if i == 0 { return DialogResult::Ok(Action::Discard); }
                    else { return DialogResult::Cancel; }
                }
                bx += btn_len + spacer;
            }
        }
        DialogResult::Pending
    }
}

pub struct GoToLineDialog {
    pub input_text: String,
    pub i18n_title: String,
    pub i18n_goto: String,
}

impl GoToLineDialog {
    pub fn new(i18n: &zee_core::I18n) -> Self {
        Self {
            input_text: String::new(),
            i18n_title: i18n.get("dialog.go_to_line").to_string(),
            i18n_goto: i18n.get("dialog.go_to_line").to_string(),
        }
    }
}

impl Dialog for GoToLineDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        (40, 6)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);
        let input_bg = to_ct_color(theme.ui.panel_bg, theme);
        let input_fg = to_ct_color(theme.ui.panel_fg, theme);

        let label = format!("{}: ", self.i18n_goto);
        let mut cur_lx = x + 2;
        let ly = y + 2;
        for c in label.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_lx + cw <= x + w - 3 {
                renderer.set_cell(cur_lx, ly, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                cur_lx += cw;
            }
        }

        let input_x = cur_lx;
        let input_w = (x + w - 3).saturating_sub(input_x);
        for dx in 0..input_w {
            renderer.set_cell(input_x + dx, ly, Cell { ch: ' ', bg: input_bg, ..Default::default() });
        }
        let mut cur_tx = input_x;
        for c in self.input_text.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_tx + cw <= input_x + input_w {
                renderer.set_cell(cur_tx, ly, Cell { ch: c, bg: input_bg, fg: input_fg, width: cw as u8, ..Default::default() });
                cur_tx += cw;
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        match key.code {
            KeyCode::Char(c) if c.is_ascii_digit() => {
                self.input_text.push(c);
                DialogResult::Pending
            }
            KeyCode::Backspace => {
                self.input_text.pop();
                DialogResult::Pending
            }
            KeyCode::Enter => {
                if let Ok(line) = self.input_text.parse::<usize>() {
                    DialogResult::Ok(Action::ConfirmLine(line))
                } else {
                    DialogResult::Cancel
                }
            }
            KeyCode::Esc => DialogResult::Cancel,
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, _mouse: MouseEvent, _x: u16, _y: u16, _w: u16, _h: u16) -> DialogResult<Action> {
        DialogResult::Pending
    }

    fn cursor_pos(&self) -> Option<(u16, u16)> {
        let label_len: u16 = format!("{}: ", self.i18n_goto).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let text_len: u16 = self.input_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let max_x = self.dimensions().0.saturating_sub(3);
        Some(((2 + label_len + text_len).min(max_x), 2))
    }
}

pub struct FuzzyFinderDialog {
    pub root_path: PathBuf,
    pub input_text: String,
    pub all_files: Vec<PathBuf>,
    pub filtered_files: Vec<PathBuf>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub i18n_title: String,
    pub i18n_placeholder: String,
}

impl FuzzyFinderDialog {
    pub fn new(root: &Path, i18n: &zee_core::I18n) -> Self {
        let all_files = zee_core::fuzzy::index_workspace_files(root, 5000);
        let filtered_files = zee_core::fuzzy::filter_and_rank_files("", &all_files)
            .into_iter()
            .take(50)
            .map(|(p, _)| p.clone())
            .collect();

        Self {
            root_path: root.to_path_buf(),
            input_text: String::new(),
            all_files,
            filtered_files,
            selected_index: 0,
            scroll_offset: 0,
            i18n_title: i18n.get("dialog.fuzzy_finder").to_string(),
            i18n_placeholder: i18n.get("dialog.fuzzy_finder_placeholder").to_string(),
        }
    }

    fn update_search(&mut self) {
        self.filtered_files = zee_core::fuzzy::filter_and_rank_files(&self.input_text, &self.all_files)
            .into_iter()
            .take(50)
            .map(|(p, _)| p.clone())
            .collect();
        self.selected_index = 0;
        self.scroll_offset = 0;
    }
}

impl Dialog for FuzzyFinderDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        (70, 18)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);
        let input_bg = to_ct_color(theme.ui.panel_bg, theme);
        let input_fg = to_ct_color(theme.ui.panel_fg, theme);
        let muted_fg = to_ct_color(theme.editor.line_number, theme);
        let border_fg = to_ct_color(theme.ui.status_bar_bg, theme);
        let sel_bg = to_ct_color(theme.editor.selection, theme);
        let accent_fg = to_ct_color(theme.syntax.keyword.unwrap_or(theme.editor.cursor), theme);

        // Input line at y + 2
        let prefix = " > ";
        let mut cur_x = x + 2;
        let ly = y + 2;
        for c in prefix.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            renderer.set_cell(cur_x, ly, Cell { ch: c, bg: dialog_bg, fg: accent_fg, width: cw as u8, ..Default::default() });
            cur_x += cw;
        }

        let input_x = cur_x;
        let input_w = (x + w - 3).saturating_sub(input_x);
        for dx in 0..input_w {
            renderer.set_cell(input_x + dx, ly, Cell { ch: ' ', bg: input_bg, ..Default::default() });
        }

        if self.input_text.is_empty() {
            let mut cur_tx = input_x;
            for c in self.i18n_placeholder.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_tx + cw <= input_x + input_w {
                    renderer.set_cell(cur_tx, ly, Cell { ch: c, bg: input_bg, fg: muted_fg, width: cw as u8, ..Default::default() });
                    cur_tx += cw;
                }
            }
        } else {
            let mut cur_tx = input_x;
            for c in self.input_text.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_tx + cw <= input_x + input_w {
                    renderer.set_cell(cur_tx, ly, Cell { ch: c, bg: input_bg, fg: input_fg, width: cw as u8, ..Default::default() });
                    cur_tx += cw;
                }
            }
        }

        // Separator at y + 3
        for dx in 1..w - 1 {
            renderer.set_cell(x + dx, y + 3, Cell { ch: '─', fg: border_fg, bg: dialog_bg, ..Default::default() });
        }

        // List items from y + 4 to y + h - 2
        let list_y = y + 4;
        let max_rows = (h.saturating_sub(6)) as usize;

        let visible_files = if self.filtered_files.is_empty() {
            let empty_msg = if self.input_text.is_empty() { "No files found" } else { "No matches found" };
            let mut cur_mx = x + 3;
            for c in empty_msg.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_mx + cw < x + w - 2 {
                    renderer.set_cell(cur_mx, list_y + 1, Cell { ch: c, bg: dialog_bg, fg: muted_fg, width: cw as u8, ..Default::default() });
                    cur_mx += cw;
                }
            }
            &[][..]
        } else {
            let start = self.scroll_offset.min(self.filtered_files.len().saturating_sub(1));
            let end = (start + max_rows).min(self.filtered_files.len());
            &self.filtered_files[start..end]
        };

        for (idx, path) in visible_files.iter().enumerate() {
            let item_idx = self.scroll_offset + idx;
            let is_sel = item_idx == self.selected_index;
            let row_y = list_y + idx as u16;
            let row_bg = if is_sel { sel_bg } else { dialog_bg };

            for dx in 1..w - 1 {
                renderer.set_cell(x + dx, row_y, Cell { ch: ' ', bg: row_bg, ..Default::default() });
            }

            let rel_path = path.strip_prefix(&self.root_path).unwrap_or(path);
            let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| rel_path.to_string_lossy().to_string());
            let parent = rel_path.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();

            let mut cur_rx = x + 2;
            let name_fg = if is_sel { accent_fg } else { dialog_fg };
            for c in file_name.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_rx + cw < x + w - 2 {
                    renderer.set_cell(cur_rx, row_y, Cell { ch: c, bg: row_bg, fg: name_fg, width: cw as u8, ..Default::default() });
                    cur_rx += cw;
                }
            }

            if !parent.is_empty() {
                cur_rx += 1;
                for c in format!("({})", parent).chars() {
                    let cw = c.width().unwrap_or(0) as u16;
                    if cur_rx + cw < x + w - 2 {
                        renderer.set_cell(cur_rx, row_y, Cell { ch: c, bg: row_bg, fg: muted_fg, width: cw as u8, ..Default::default() });
                        cur_rx += cw;
                    }
                }
            }
        }

        // Footer at y + h - 1
        let count_str = format!(" {} files ", self.filtered_files.len());
        let count_x = x + w.saturating_sub(count_str.len() as u16 + 2);
        let mut cur_cx = count_x;
        for c in count_str.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_cx + cw < x + w - 1 {
                renderer.set_cell(cur_cx, y + h - 1, Cell { ch: c, bg: dialog_bg, fg: muted_fg, width: cw as u8, ..Default::default() });
                cur_cx += cw;
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        let max_rows = 12usize;
        match key.code {
            KeyCode::Esc => DialogResult::Cancel,
            KeyCode::Up | KeyCode::Char('p') if key.code == KeyCode::Up || key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.selected_index = self.selected_index.saturating_sub(1);
                if self.selected_index < self.scroll_offset {
                    self.scroll_offset = self.selected_index;
                }
                DialogResult::Pending
            }
            KeyCode::Down | KeyCode::Char('n') if key.code == KeyCode::Down || key.modifiers.contains(KeyModifiers::CONTROL) => {
                if !self.filtered_files.is_empty() {
                    self.selected_index = (self.selected_index + 1).min(self.filtered_files.len() - 1);
                    if self.selected_index >= self.scroll_offset + max_rows {
                        self.scroll_offset = self.selected_index.saturating_sub(max_rows - 1);
                    }
                }
                DialogResult::Pending
            }
            KeyCode::Enter => {
                if let Some(path) = self.filtered_files.get(self.selected_index).cloned() {
                    DialogResult::Ok(Action::ConfirmPath(path))
                } else {
                    DialogResult::Cancel
                }
            }
            KeyCode::Backspace => {
                self.input_text.pop();
                self.update_search();
                DialogResult::Pending
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.input_text.push(c);
                self.update_search();
                DialogResult::Pending
            }
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, _mouse: MouseEvent, _x: u16, _y: u16, _w: u16, _h: u16) -> DialogResult<Action> {
        DialogResult::Pending
    }

    fn cursor_pos(&self) -> Option<(u16, u16)> {
        let prefix_len = 3u16; // " > "
        let text_len: u16 = self.input_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let max_x = self.dimensions().0.saturating_sub(3);
        Some(((2 + prefix_len + text_len).min(max_x), 2))
    }
}

pub struct ProjectSearchDialog {
    pub root_path: PathBuf,
    pub input_text: String,
    pub matches: Vec<zee_core::search::ProjectSearchMatch>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub i18n_title: String,
    pub i18n_placeholder: String,
}

impl ProjectSearchDialog {
    pub fn new(root: &Path, i18n: &zee_core::I18n) -> Self {
        Self {
            root_path: root.to_path_buf(),
            input_text: String::new(),
            matches: Vec::new(),
            selected_index: 0,
            scroll_offset: 0,
            i18n_title: i18n.get("dialog.project_search").to_string(),
            i18n_placeholder: i18n.get("dialog.project_search_placeholder").to_string(),
        }
    }

    fn update_search(&mut self) {
        if self.input_text.is_empty() {
            self.matches.clear();
        } else {
            let q = zee_core::search::SearchQuery {
                pattern: self.input_text.clone(),
                flags: Default::default(),
            };
            self.matches = zee_core::search::search_project(&self.root_path, &q, 100);
        }
        self.selected_index = 0;
        self.scroll_offset = 0;
    }
}

impl Dialog for ProjectSearchDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        (76, 20)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);
        let input_bg = to_ct_color(theme.ui.panel_bg, theme);
        let input_fg = to_ct_color(theme.ui.panel_fg, theme);
        let muted_fg = to_ct_color(theme.editor.line_number, theme);
        let border_fg = to_ct_color(theme.ui.status_bar_bg, theme);
        let sel_bg = to_ct_color(theme.editor.selection, theme);
        let accent_fg = to_ct_color(theme.syntax.keyword.unwrap_or(theme.editor.cursor), theme);

        // Input line at y + 2
        let prefix = " > ";
        let mut cur_x = x + 2;
        let ly = y + 2;
        for c in prefix.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            renderer.set_cell(cur_x, ly, Cell { ch: c, bg: dialog_bg, fg: accent_fg, width: cw as u8, ..Default::default() });
            cur_x += cw;
        }

        let input_x = cur_x;
        let input_w = (x + w - 3).saturating_sub(input_x);
        for dx in 0..input_w {
            renderer.set_cell(input_x + dx, ly, Cell { ch: ' ', bg: input_bg, ..Default::default() });
        }

        if self.input_text.is_empty() {
            let mut cur_tx = input_x;
            for c in self.i18n_placeholder.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_tx + cw <= input_x + input_w {
                    renderer.set_cell(cur_tx, ly, Cell { ch: c, bg: input_bg, fg: muted_fg, width: cw as u8, ..Default::default() });
                    cur_tx += cw;
                }
            }
        } else {
            let mut cur_tx = input_x;
            for c in self.input_text.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_tx + cw <= input_x + input_w {
                    renderer.set_cell(cur_tx, ly, Cell { ch: c, bg: input_bg, fg: input_fg, width: cw as u8, ..Default::default() });
                    cur_tx += cw;
                }
            }
        }

        // Separator at y + 3
        for dx in 1..w - 1 {
            renderer.set_cell(x + dx, y + 3, Cell { ch: '─', fg: border_fg, bg: dialog_bg, ..Default::default() });
        }

        // List items from y + 4 to y + h - 2
        let list_y = y + 4;
        let max_rows = (h.saturating_sub(6)) as usize;

        let visible_matches = if self.matches.is_empty() {
            let empty_msg = if self.input_text.is_empty() { "Type query to search" } else { "No matches found" };
            let mut cur_mx = x + 3;
            for c in empty_msg.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_mx + cw < x + w - 2 {
                    renderer.set_cell(cur_mx, list_y + 1, Cell { ch: c, bg: dialog_bg, fg: muted_fg, width: cw as u8, ..Default::default() });
                    cur_mx += cw;
                }
            }
            &[][..]
        } else {
            let start = self.scroll_offset.min(self.matches.len().saturating_sub(1));
            let end = (start + max_rows).min(self.matches.len());
            &self.matches[start..end]
        };

        for (idx, m) in visible_matches.iter().enumerate() {
            let item_idx = self.scroll_offset + idx;
            let is_sel = item_idx == self.selected_index;
            let row_y = list_y + idx as u16;
            let row_bg = if is_sel { sel_bg } else { dialog_bg };

            for dx in 1..w - 1 {
                renderer.set_cell(x + dx, row_y, Cell { ch: ' ', bg: row_bg, ..Default::default() });
            }

            let loc_str = format!("{}:{}: ", m.rel_path, m.line_number);
            let mut cur_rx = x + 2;
            let loc_fg = if is_sel { accent_fg } else { to_ct_color(theme.syntax.type_name.unwrap_or(theme.editor.foreground), theme) };
            for c in loc_str.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_rx + cw < x + w - 2 {
                    renderer.set_cell(cur_rx, row_y, Cell { ch: c, bg: row_bg, fg: loc_fg, width: cw as u8, ..Default::default() });
                    cur_rx += cw;
                }
            }

            for c in m.line_text.trim().chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_rx + cw < x + w - 2 {
                    renderer.set_cell(cur_rx, row_y, Cell { ch: c, bg: row_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                    cur_rx += cw;
                }
            }
        }

        // Footer at y + h - 1
        let count_str = format!(" {} matches ", self.matches.len());
        let count_x = x + w.saturating_sub(count_str.len() as u16 + 2);
        let mut cur_cx = count_x;
        for c in count_str.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_cx + cw < x + w - 1 {
                renderer.set_cell(cur_cx, y + h - 1, Cell { ch: c, bg: dialog_bg, fg: muted_fg, width: cw as u8, ..Default::default() });
                cur_cx += cw;
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        let max_rows = 14usize;
        match key.code {
            KeyCode::Esc => DialogResult::Cancel,
            KeyCode::Up | KeyCode::Char('p') if key.code == KeyCode::Up || key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.selected_index = self.selected_index.saturating_sub(1);
                if self.selected_index < self.scroll_offset {
                    self.scroll_offset = self.selected_index;
                }
                DialogResult::Pending
            }
            KeyCode::Down | KeyCode::Char('n') if key.code == KeyCode::Down || key.modifiers.contains(KeyModifiers::CONTROL) => {
                if !self.matches.is_empty() {
                    self.selected_index = (self.selected_index + 1).min(self.matches.len() - 1);
                    if self.selected_index >= self.scroll_offset + max_rows {
                        self.scroll_offset = self.selected_index.saturating_sub(max_rows - 1);
                    }
                }
                DialogResult::Pending
            }
            KeyCode::Enter => {
                if let Some(m) = self.matches.get(self.selected_index).cloned() {
                    DialogResult::Ok(Action::OpenFileAt {
                        path: m.path,
                        line: m.line_number,
                        col: m.col,
                    })
                } else {
                    DialogResult::Cancel
                }
            }
            KeyCode::Backspace => {
                self.input_text.pop();
                self.update_search();
                DialogResult::Pending
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.input_text.push(c);
                self.update_search();
                DialogResult::Pending
            }
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, _mouse: MouseEvent, _x: u16, _y: u16, _w: u16, _h: u16) -> DialogResult<Action> {
        DialogResult::Pending
    }

    fn cursor_pos(&self) -> Option<(u16, u16)> {
        let prefix_len = 3u16; // " > "
        let text_len: u16 = self.input_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let max_x = self.dimensions().0.saturating_sub(3);
        Some(((2 + prefix_len + text_len).min(max_x), 2))
    }
}

pub struct FileContextMenuDialog {
    pub target_path: PathBuf,
    pub is_dir: bool,
    pub title: String,
    pub options: Vec<(&'static str, String)>,
    pub selected_idx: usize,
}

impl FileContextMenuDialog {
    pub fn new(path: PathBuf, is_dir: bool, show_hidden: bool, i18n: &zee_core::I18n) -> Self {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Workspace".to_string());
        let mut options = Vec::new();
        if is_dir {
            options.push(("new_file", format!("📄 {}", i18n.get("sidebar.new_file"))));
            options.push(("new_folder", format!("📁 {}", i18n.get("sidebar.new_folder"))));
        }
        options.push(("rename", format!("✏️ {}", i18n.get("sidebar.rename"))));
        options.push(("delete", format!("🗑️ {}", i18n.get("sidebar.delete"))));
        if show_hidden {
            options.push(("toggle_hidden", format!(".* {}", i18n.get("sidebar.hide_hidden"))));
        } else {
            options.push(("toggle_hidden", format!(".* {}", i18n.get("sidebar.show_hidden"))));
        }

        Self {
            target_path: path,
            is_dir,
            title: name,
            options,
            selected_idx: 0,
        }
    }
}

impl Dialog for FileContextMenuDialog {
    fn title(&self) -> &str {
        &self.title
    }

    fn dimensions(&self) -> (u16, u16) {
        let max_len = self.options.iter().map(|(_, l)| l.chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>()).max().unwrap_or(16);
        let w = (max_len + 10).max(30);
        let h = self.options.len() as u16 + 4;
        (w, h)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let normal_fg = to_ct_color(theme.ui.panel_fg, theme);
        let sel_bg = to_ct_color(theme.ui.button_active_bg, theme);
        let sel_fg = to_ct_color(theme.ui.button_active_fg, theme);

        for (i, (_, label)) in self.options.iter().enumerate() {
            let row_y = y + 2 + i as u16;
            let is_selected = i == self.selected_idx;
            let bg = if is_selected { sel_bg } else { dialog_bg };
            let fg = if is_selected { sel_fg } else { normal_fg };

            // Fill row bg
            for col in 1..w - 1 {
                renderer.set_cell(x + col, row_y, Cell { ch: ' ', bg, fg, ..Default::default() });
            }

            let mut cur_x = x + 3;
            for c in label.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_x + cw <= x + w - 3 {
                    renderer.set_cell(cur_x, row_y, Cell { ch: c, bg, fg, width: cw as u8, ..Default::default() });
                }
                cur_x += cw;
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        match key.code {
            KeyCode::Up => {
                if self.selected_idx > 0 {
                    self.selected_idx -= 1;
                } else {
                    self.selected_idx = self.options.len().saturating_sub(1);
                }
                DialogResult::Pending
            }
            KeyCode::Down => {
                if self.selected_idx + 1 < self.options.len() {
                    self.selected_idx += 1;
                } else {
                    self.selected_idx = 0;
                }
                DialogResult::Pending
            }
            KeyCode::Enter => {
                if let Some((action_key, _)) = self.options.get(self.selected_idx) {
                    DialogResult::Ok(Action::FileContextMenuAction {
                        action: action_key,
                        path: self.target_path.clone(),
                        is_dir: self.is_dir,
                    })
                } else {
                    DialogResult::Cancel
                }
            }
            KeyCode::Esc => DialogResult::Cancel,
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, _h: u16) -> DialogResult<Action> {
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            let (mx, my) = (mouse.column, mouse.row);
            if mx > x && mx < x + w - 1 {
                for i in 0..self.options.len() {
                    let row_y = y + 2 + i as u16;
                    if my == row_y {
                        self.selected_idx = i;
                        let (action_key, _) = &self.options[i];
                        return DialogResult::Ok(Action::FileContextMenuAction {
                            action: action_key,
                            path: self.target_path.clone(),
                            is_dir: self.is_dir,
                        });
                    }
                }
            }
        }
        DialogResult::Pending
    }
}

pub struct InputDialog {
    pub title: String,
    pub prompt: String,
    pub input_text: String,
}

impl InputDialog {
    pub fn new(title: String, prompt: String, initial_value: String) -> Self {
        Self {
            title,
            prompt,
            input_text: initial_value,
        }
    }
}

impl Dialog for InputDialog {
    fn title(&self) -> &str {
        &self.title
    }

    fn dimensions(&self) -> (u16, u16) {
        let title_w: u16 = self.title.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let prompt_w: u16 = self.prompt.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let input_w: u16 = self.input_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let w = ((prompt_w + input_w + 16).max(title_w + 14).max(60)).min(76);
        (w, 6)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);
        let input_bg = to_ct_color(theme.ui.panel_bg, theme);
        let input_fg = to_ct_color(theme.ui.panel_fg, theme);

        let label = format!("{}: ", self.prompt);
        let mut cur_lx = x + 2;
        let ly = y + 2;
        for c in label.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_lx + cw <= x + w - 3 {
                renderer.set_cell(cur_lx, ly, Cell { ch: c, bg: dialog_bg, fg: dialog_fg, width: cw as u8, ..Default::default() });
                cur_lx += cw;
            }
        }

        let input_x = cur_lx;
        let input_w = (x + w - 3).saturating_sub(input_x);
        for dx in 0..input_w {
            renderer.set_cell(input_x + dx, ly, Cell { ch: ' ', bg: input_bg, ..Default::default() });
        }
        let mut cur_tx = input_x;
        for c in self.input_text.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_tx + cw <= input_x + input_w {
                renderer.set_cell(cur_tx, ly, Cell { ch: c, bg: input_bg, fg: input_fg, width: cw as u8, ..Default::default() });
                cur_tx += cw;
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        match key.code {
            KeyCode::Char(c)
                if !key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL)
                    && !key.modifiers.contains(crossterm::event::KeyModifiers::ALT) =>
            {
                self.input_text.push(c);
                DialogResult::Pending
            }
            KeyCode::Backspace => {
                self.input_text.pop();
                DialogResult::Pending
            }
            KeyCode::Enter => {
                let trimmed = self.input_text.trim().to_string();
                if !trimmed.is_empty() {
                    DialogResult::Ok(Action::InputName(trimmed))
                } else {
                    DialogResult::Cancel
                }
            }
            KeyCode::Esc => DialogResult::Cancel,
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, _mouse: MouseEvent, _x: u16, _y: u16, _w: u16, _h: u16) -> DialogResult<Action> {
        DialogResult::Pending
    }

    fn cursor_pos(&self) -> Option<(u16, u16)> {
        let label_len: u16 = format!("{}: ", self.prompt).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let text_len: u16 = self.input_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let max_x = self.dimensions().0.saturating_sub(3);
        Some(((2 + label_len + text_len).min(max_x), 2))
    }
}

#[derive(Debug, Clone)]
pub struct DropdownState {
    pub row: usize,
    pub items: Vec<(String, String)>, // (id, display_label)
    pub selected_idx: usize,
    pub scroll_offset: usize,
}

pub struct SettingsDialog {
    pub config: zee_core::Config,
    pub themes: Vec<(String, String)>,
    pub languages: Vec<(String, String)>,
    pub selected_row: usize,
    pub selected_btn: usize,
    pub active_dropdown: Option<DropdownState>,
    pub i18n_title: String,
    pub i18n_theme: String,
    pub i18n_lang: String,
    pub i18n_sidebar_pos: String,
    pub i18n_hidden: String,
    pub i18n_left: String,
    pub i18n_right: String,
    pub i18n_tab_size: String,
    pub i18n_expand_tab: String,
    pub i18n_line_numbers: String,
    pub i18n_word_wrap: String,
    pub i18n_vi_mode: String,
    pub i18n_show_hidden: String,
    pub i18n_trim_trailing_whitespace: String,
    pub i18n_ensure_final_newline: String,
    pub i18n_include_prerelease: String,
    pub i18n_save: String,
    pub i18n_cancel: String,
}

impl SettingsDialog {
    pub const SETTINGS_ROW_COUNT: usize = 12;
    pub const BUTTON_ROW: usize = Self::SETTINGS_ROW_COUNT;

    pub fn new(config: zee_core::Config, themes: &[zee_core::theme::Theme], i18n: &zee_core::I18n) -> Self {
        let theme_list: Vec<(String, String)> = themes.iter().map(|t| {
            let id = t.meta.name.to_lowercase().replace(" ", "-");
            (id, t.meta.name.clone())
        }).collect();

        let lang_list: Vec<(String, String)> = zee_core::i18n::I18n::all_available_languages().into_iter().map(|l| {
            let name = if l.id == "auto" {
                i18n.get("dialog.settings.language_auto").to_string()
            } else {
                l.name
            };
            (l.id, name)
        }).collect();

        Self {
            config,
            themes: theme_list,
            languages: lang_list,
            selected_row: 0,
            selected_btn: 0,
            active_dropdown: None,
            i18n_title: i18n.get("dialog.settings.title").to_string(),
            i18n_theme: i18n.get("dialog.settings.theme").to_string(),
            i18n_lang: i18n.get("dialog.settings.language").to_string(),
            i18n_sidebar_pos: i18n.get("dialog.settings.sidebar_position").to_string(),
            i18n_hidden: i18n.get("dialog.settings.sidebar_hidden").to_string(),
            i18n_left: i18n.get("dialog.settings.sidebar_left").to_string(),
            i18n_right: i18n.get("dialog.settings.sidebar_right").to_string(),
            i18n_tab_size: i18n.get("dialog.settings.tab_size").to_string(),
            i18n_expand_tab: "Expand Tab (Spaces)".to_string(),
            i18n_line_numbers: i18n.get("menu.view.line_numbers").to_string(),
            i18n_word_wrap: i18n.get("menu.view.word_wrap").to_string(),
            i18n_vi_mode: i18n.get("menu.view.vi_mode").to_string(),
            i18n_show_hidden: i18n.get("sidebar.show_hidden").to_string(),
            i18n_trim_trailing_whitespace: i18n.get("menu.file.trim_trailing_whitespace").to_string(),
            i18n_ensure_final_newline: i18n.get("menu.file.ensure_final_newline").to_string(),
            i18n_include_prerelease: i18n.get("dialog.settings.include_prerelease").to_string(),
            i18n_save: i18n.get("dialog.save").to_string(),
            i18n_cancel: i18n.get("dialog.cancel").to_string(),
        }
    }

    pub fn open_dropdown(&mut self, row: usize) {
        match row {
            0 => {
                let cur_idx = self.themes.iter().position(|(id, _)| id == &self.config.theme).unwrap_or(0);
                let scroll_offset = if cur_idx >= 6 { cur_idx - 5 } else { 0 };
                self.active_dropdown = Some(DropdownState {
                    row: 0,
                    items: self.themes.clone(),
                    selected_idx: cur_idx,
                    scroll_offset,
                });
            }
            1 => {
                let cur_idx = self.languages.iter().position(|(id, _)| id == &self.config.language).unwrap_or(0);
                let scroll_offset = if cur_idx >= 6 { cur_idx - 5 } else { 0 };
                self.active_dropdown = Some(DropdownState {
                    row: 1,
                    items: self.languages.clone(),
                    selected_idx: cur_idx,
                    scroll_offset,
                });
            }
            2 => {
                let cur_idx = if !self.config.sidebar {
                    0
                } else if self.config.sidebar_position == "left" {
                    1
                } else {
                    2
                };
                self.active_dropdown = Some(DropdownState {
                    row: 2,
                    items: vec![
                        ("hidden".to_string(), self.i18n_hidden.clone()),
                        ("left".to_string(), self.i18n_left.clone()),
                        ("right".to_string(), self.i18n_right.clone()),
                    ],
                    selected_idx: cur_idx,
                    scroll_offset: 0,
                });
            }
            3 => {
                let cur_idx = match self.config.tab_size {
                    2 => 0,
                    8 => 2,
                    _ => 1,
                };
                self.active_dropdown = Some(DropdownState {
                    row: 3,
                    items: vec![
                        ("2".to_string(), "2 spaces".to_string()),
                        ("4".to_string(), "4 spaces".to_string()),
                        ("8".to_string(), "8 spaces".to_string()),
                    ],
                    selected_idx: cur_idx,
                    scroll_offset: 0,
                });
            }
            _ => {}
        }
    }

    pub fn apply_dropdown_selection(&mut self) {
        if let Some(drop) = self.active_dropdown.take() {
            if let Some((id, _)) = drop.items.get(drop.selected_idx) {
                match drop.row {
                    0 => self.config.theme = id.clone(),
                    1 => self.config.language = id.clone(),
                    2 => {
                        if id == "hidden" {
                            self.config.sidebar = false;
                        } else {
                            self.config.sidebar = true;
                            self.config.sidebar_position = id.clone();
                        }
                    }
                    3 => {
                        if let Ok(sz) = id.parse::<usize>() {
                            self.config.tab_size = sz;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn dropdown_bounds(&self, x: u16, y: u16, w: u16, h: u16) -> Option<(u16, u16, u16, u16, usize)> {
        let drop = self.active_dropdown.as_ref()?;
        let row_y = y + 2 + drop.row as u16;
        let visible_count = 6.min(drop.items.len());
        let drop_h = (visible_count as u16) + 2;
        let drop_w = 28.min(w.saturating_sub(4));
        let drop_x = (x + 25).min(x + w - drop_w - 1);
        let mut drop_y = row_y + 1;
        if drop_y + drop_h > y + h - 1 {
            drop_y = (y + h - 1).saturating_sub(drop_h);
        }
        Some((drop_x, drop_y, drop_w, drop_h, visible_count))
    }

    fn cycle_theme(&mut self, next: bool) {
        if self.themes.is_empty() { return; }
        let cur_idx = self.themes.iter().position(|(id, _)| id == &self.config.theme).unwrap_or(0);
        let next_idx = if next {
            (cur_idx + 1) % self.themes.len()
        } else {
            (cur_idx + self.themes.len() - 1) % self.themes.len()
        };
        self.config.theme = self.themes[next_idx].0.clone();
    }

    fn cycle_lang(&mut self, next: bool) {
        if self.languages.is_empty() { return; }
        let cur_idx = self.languages.iter().position(|(id, _)| id == &self.config.language).unwrap_or(0);
        let next_idx = if next {
            (cur_idx + 1) % self.languages.len()
        } else {
            (cur_idx + self.languages.len() - 1) % self.languages.len()
        };
        self.config.language = self.languages[next_idx].0.clone();
    }

    fn cycle_sidebar_pos(&mut self, next: bool) {
        let cur_idx: usize = if !self.config.sidebar {
            0
        } else if self.config.sidebar_position == "left" {
            1
        } else {
            2
        };
        let next_idx = if next { (cur_idx + 1) % 3 } else { (cur_idx + 2) % 3 };
        match next_idx {
            0 => self.config.sidebar = false,
            1 => {
                self.config.sidebar = true;
                self.config.sidebar_position = "left".to_string();
            }
            _ => {
                self.config.sidebar = true;
                self.config.sidebar_position = "right".to_string();
            }
        }
    }

    fn cycle_tab_size(&mut self, next: bool) {
        let sizes = [2, 4, 8];
        let cur_idx = sizes.iter().position(|&s| s == self.config.tab_size).unwrap_or(1);
        let next_idx = if next {
            (cur_idx + 1) % sizes.len()
        } else {
            (cur_idx + sizes.len() - 1) % sizes.len()
        };
        self.config.tab_size = sizes[next_idx];
    }

    fn cycle_row(&mut self, row: usize, next: bool) {
        match row {
            0 => self.cycle_theme(next),
            1 => self.cycle_lang(next),
            2 => self.cycle_sidebar_pos(next),
            3 => self.cycle_tab_size(next),
            4 => self.config.expand_tab = !self.config.expand_tab,
            5 => self.config.line_numbers = !self.config.line_numbers,
            6 => self.config.word_wrap = !self.config.word_wrap,
            7 => self.config.vi_mode = !self.config.vi_mode,
            8 => self.config.show_hidden = !self.config.show_hidden,
            9 => self.config.trim_trailing_whitespace = !self.config.trim_trailing_whitespace,
            10 => self.config.ensure_final_newline = !self.config.ensure_final_newline,
            11 => self.config.include_prerelease = !self.config.include_prerelease,
            _ => {}
        }
    }
}

impl Dialog for SettingsDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn dimensions(&self) -> (u16, u16) {
        (68, 17)
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);
        let accent = to_ct_color(theme.ui.tab_active_fg, theme);
        let sel_bg = to_ct_color(theme.editor.selection, theme);
        let border_fg = to_ct_color(theme.ui.dialog_border, theme);

        let cur_theme_name = self.themes.iter().find(|(id, _)| id == &self.config.theme).map(|(_, n)| n.as_str()).unwrap_or(&self.config.theme);
        let cur_lang_name = self.languages.iter().find(|(id, _)| id == &self.config.language).map(|(_, n)| n.as_str()).unwrap_or(&self.config.language);
        let cur_sidebar_pos = if !self.config.sidebar {
            &self.i18n_hidden
        } else if self.config.sidebar_position == "left" {
            &self.i18n_left
        } else {
            &self.i18n_right
        };

        let format_dropdown_box = |val: &str, max_inner_w: usize| -> String {
            let mut truncated = String::new();
            let mut cur_w = 0;
            for c in val.chars() {
                let cw = c.width().unwrap_or(1);
                if cur_w + cw > max_inner_w {
                    break;
                }
                truncated.push(c);
                cur_w += cw;
            }
            let pad = max_inner_w.saturating_sub(cur_w);
            format!("[ {}{} ▼ ]", truncated, " ".repeat(pad))
        };

        let rows: [(&str, String); Self::SETTINGS_ROW_COUNT] = [
            (&self.i18n_theme, format_dropdown_box(cur_theme_name, 16)),
            (&self.i18n_lang, format_dropdown_box(cur_lang_name, 16)),
            (&self.i18n_sidebar_pos, format_dropdown_box(cur_sidebar_pos, 16)),
            (&self.i18n_tab_size, format_dropdown_box(&format!("{} spaces", self.config.tab_size), 16)),
            (&self.i18n_expand_tab, if self.config.expand_tab { "[ ON ]".to_string() } else { "[ OFF ]".to_string() }),
            (&self.i18n_line_numbers, if self.config.line_numbers { "[ ON ]".to_string() } else { "[ OFF ]".to_string() }),
            (&self.i18n_word_wrap, if self.config.word_wrap { "[ ON ]".to_string() } else { "[ OFF ]".to_string() }),
            (&self.i18n_vi_mode, if self.config.vi_mode { "[ ON ]".to_string() } else { "[ OFF ]".to_string() }),
            (&self.i18n_show_hidden, if self.config.show_hidden { "[ ON ]".to_string() } else { "[ OFF ]".to_string() }),
            (&self.i18n_trim_trailing_whitespace, if self.config.trim_trailing_whitespace { "[ ON ]".to_string() } else { "[ OFF ]".to_string() }),
            (&self.i18n_ensure_final_newline, if self.config.ensure_final_newline { "[ ON ]".to_string() } else { "[ OFF ]".to_string() }),
            (&self.i18n_include_prerelease, if self.config.include_prerelease { "[ ON ]".to_string() } else { "[ OFF ]".to_string() }),
        ];

        for (i, (label, val)) in rows.iter().enumerate() {
            let row_y = y + 2 + i as u16;
            let is_sel = self.selected_row == i;
            let row_bg = if is_sel { sel_bg } else { dialog_bg };
            let row_fg = if is_sel { accent } else { dialog_fg };

            // Fill row background
            for dx in 1..w - 1 {
                renderer.set_cell(x + dx, row_y, Cell { ch: ' ', bg: row_bg, fg: row_fg, ..Default::default() });
            }

            // Draw label
            let mut cur_x = x + 3;
            for c in label.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_x + cw < x + 36 {
                    renderer.set_cell(cur_x, row_y, Cell { ch: c, bg: row_bg, fg: row_fg, bold: is_sel, width: cw as u8, ..Default::default() });
                    cur_x += cw;
                }
            }

            // Draw value
            let mut val_x = x + 37;
            for c in val.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if val_x + cw <= x + w - 3 {
                    renderer.set_cell(val_x, row_y, Cell { ch: c, bg: row_bg, fg: row_fg, bold: is_sel, width: cw as u8, ..Default::default() });
                    val_x += cw;
                }
            }
        }

        // Button row
        let btn_y = y + 2 + Self::BUTTON_ROW as u16;
        let is_btn_row = self.selected_row == Self::BUTTON_ROW;

        // Button 1: Save
        let save_str = format!(" [ {} ] ", self.i18n_save);
        let save_x = x + 10;
        let save_sel = is_btn_row && self.selected_btn == 0;
        let mut bx = save_x;
        for c in save_str.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            renderer.set_cell(bx, btn_y, Cell {
                ch: c,
                bg: if save_sel { sel_bg } else { dialog_bg },
                fg: if save_sel { accent } else { border_fg },
                bold: save_sel,
                width: cw as u8,
                ..Default::default()
            });
            bx += cw;
        }

        // Button 2: Cancel
        let cancel_str = format!(" [ {} ] ", self.i18n_cancel);
        let cancel_x = x + 38;
        let cancel_sel = is_btn_row && self.selected_btn == 1;
        let mut cx_btn = cancel_x;
        for c in cancel_str.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            renderer.set_cell(cx_btn, btn_y, Cell {
                ch: c,
                bg: if cancel_sel { sel_bg } else { dialog_bg },
                fg: if cancel_sel { accent } else { border_fg },
                bold: cancel_sel,
                width: cw as u8,
                ..Default::default()
            });
            cx_btn += cw;
        }

        // Render pseudo pull-down popup overlay if open
        if let Some((drop_x, drop_y, drop_w, drop_h, visible_count)) = self.dropdown_bounds(x, y, w, h) {
            if let Some(ref drop) = self.active_dropdown {
                let popup_bg = Color::AnsiValue(236);
                let popup_border_fg = Color::AnsiValue(248);
                let active_row_bg = Color::AnsiValue(24);
                let active_row_fg = Color::White;
                let normal_item_fg = Color::AnsiValue(252);
                let checkmark_fg = Color::AnsiValue(114);

                // Clear popup background
                for dy in 0..drop_h {
                    for dx in 0..drop_w {
                        renderer.set_cell(drop_x + dx, drop_y + dy, Cell {
                            ch: ' ',
                            bg: popup_bg,
                            fg: normal_item_fg,
                            ..Default::default()
                        });
                    }
                }

                // Top border: ┌──────────── ▲ ────────────┐
                renderer.set_cell(drop_x, drop_y, Cell { ch: '┌', fg: popup_border_fg, bg: popup_bg, ..Default::default() });
                for dx in 1..drop_w - 1 {
                    let ch = if drop.scroll_offset > 0 && dx == drop_w / 2 { '▲' } else { '─' };
                    renderer.set_cell(drop_x + dx, drop_y, Cell { ch, fg: popup_border_fg, bg: popup_bg, ..Default::default() });
                }
                renderer.set_cell(drop_x + drop_w - 1, drop_y, Cell { ch: '┐', fg: popup_border_fg, bg: popup_bg, ..Default::default() });

                // Items
                let cur_config_val = match drop.row {
                    0 => self.config.theme.as_str(),
                    1 => self.config.language.as_str(),
                    2 => {
                        if !self.config.sidebar {
                            "hidden"
                        } else if self.config.sidebar_position == "left" {
                            "left"
                        } else {
                            "right"
                        }
                    }
                    _ => "",
                };

                for vi in 0..visible_count {
                    let item_idx = drop.scroll_offset + vi;
                    if item_idx >= drop.items.len() { break; }
                    let (id, label) = &drop.items[item_idx];
                    let item_y = drop_y + 1 + vi as u16;
                    let is_sel = item_idx == drop.selected_idx;
                    let is_current = if drop.row == 3 {
                        id.parse::<usize>().ok() == Some(self.config.tab_size)
                    } else {
                        id == cur_config_val
                    };

                    let row_bg = if is_sel { active_row_bg } else { popup_bg };
                    let row_fg = if is_sel { active_row_fg } else { normal_item_fg };

                    for dx in 1..drop_w - 1 {
                        renderer.set_cell(drop_x + dx, item_y, Cell {
                            ch: ' ',
                            bg: row_bg,
                            fg: row_fg,
                            ..Default::default()
                        });
                    }

                    // Selection cursor prefix
                    let prefix = if is_sel { "▶ " } else { "  " };
                    let mut cur_ix = drop_x + 1;
                    for c in prefix.chars() {
                        let cw = c.width().unwrap_or(1) as u16;
                        renderer.set_cell(cur_ix, item_y, Cell { ch: c, bg: row_bg, fg: row_fg, bold: is_sel, width: cw as u8, ..Default::default() });
                        cur_ix += cw;
                    }

                    // Label
                    let max_label_w = drop_w.saturating_sub(6);
                    let mut label_w = 0;
                    for c in label.chars() {
                        let cw = c.width().unwrap_or(1) as u16;
                        if label_w + cw > max_label_w { break; }
                        renderer.set_cell(cur_ix, item_y, Cell { ch: c, bg: row_bg, fg: row_fg, bold: is_sel, width: cw as u8, ..Default::default() });
                        cur_ix += cw;
                        label_w += cw;
                    }

                    // Checkmark if current config value
                    if is_current {
                        renderer.set_cell(drop_x + drop_w - 3, item_y, Cell {
                            ch: '✓',
                            bg: row_bg,
                            fg: if is_sel { active_row_fg } else { checkmark_fg },
                            bold: true,
                            width: 1,
                            ..Default::default()
                        });
                    }

                    // Side borders
                    renderer.set_cell(drop_x, item_y, Cell { ch: '│', fg: popup_border_fg, bg: popup_bg, ..Default::default() });
                    renderer.set_cell(drop_x + drop_w - 1, item_y, Cell { ch: '│', fg: popup_border_fg, bg: popup_bg, ..Default::default() });
                }

                // Bottom border: └──────────── ▼ ────────────┘
                let bot_y = drop_y + drop_h - 1;
                let has_more_below = drop.scroll_offset + visible_count < drop.items.len();
                renderer.set_cell(drop_x, bot_y, Cell { ch: '└', fg: popup_border_fg, bg: popup_bg, ..Default::default() });
                for dx in 1..drop_w - 1 {
                    let ch = if has_more_below && dx == drop_w / 2 { '▼' } else { '─' };
                    renderer.set_cell(drop_x + dx, bot_y, Cell { ch, fg: popup_border_fg, bg: popup_bg, ..Default::default() });
                }
                renderer.set_cell(drop_x + drop_w - 1, bot_y, Cell { ch: '┘', fg: popup_border_fg, bg: popup_bg, ..Default::default() });
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        // If dropdown is open, process dropdown keyboard interaction
        if let Some(ref mut drop) = self.active_dropdown {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('K') => {
                    if drop.selected_idx > 0 {
                        drop.selected_idx -= 1;
                        if drop.selected_idx < drop.scroll_offset {
                            drop.scroll_offset = drop.selected_idx;
                        }
                    }
                    return DialogResult::Pending;
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('J') => {
                    if drop.selected_idx + 1 < drop.items.len() {
                        drop.selected_idx += 1;
                        let visible_count = 6.min(drop.items.len());
                        if drop.selected_idx >= drop.scroll_offset + visible_count {
                            drop.scroll_offset = drop.selected_idx + 1 - visible_count;
                        }
                    }
                    return DialogResult::Pending;
                }
                KeyCode::Enter => {
                    self.apply_dropdown_selection();
                    return DialogResult::Pending;
                }
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => {
                    self.active_dropdown = None;
                    return DialogResult::Pending;
                }
                _ => return DialogResult::Pending,
            }
        }

        // When dropdown is closed: normal settings dialog navigation
        match key.code {
            KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('K') => {
                if self.selected_row > 0 {
                    self.selected_row -= 1;
                } else {
                    self.selected_row = Self::BUTTON_ROW;
                }
                DialogResult::Pending
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('J') => {
                if self.selected_row < Self::BUTTON_ROW {
                    self.selected_row += 1;
                } else {
                    self.selected_row = 0;
                }
                DialogResult::Pending
            }
            KeyCode::Tab => {
                if self.selected_row < Self::BUTTON_ROW {
                    self.selected_row += 1;
                } else {
                    self.selected_row = 0;
                }
                DialogResult::Pending
            }
            KeyCode::BackTab => {
                if self.selected_row > 0 {
                    self.selected_row -= 1;
                } else {
                    self.selected_row = Self::BUTTON_ROW;
                }
                DialogResult::Pending
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('H') => {
                if self.selected_row == Self::BUTTON_ROW {
                    self.selected_btn = 0;
                } else {
                    self.cycle_row(self.selected_row, false);
                }
                DialogResult::Pending
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char('L') => {
                if self.selected_row == Self::BUTTON_ROW {
                    self.selected_btn = 1;
                } else {
                    self.cycle_row(self.selected_row, true);
                }
                DialogResult::Pending
            }
            KeyCode::Enter => {
                if self.selected_row < 4 {
                    // Open pseudo pull-down menu for multi-choice settings
                    self.open_dropdown(self.selected_row);
                    DialogResult::Pending
                } else if self.selected_row < Self::SETTINGS_ROW_COUNT {
                    // Toggle boolean settings
                    self.cycle_row(self.selected_row, true);
                    DialogResult::Pending
                } else {
                    // Button row
                    if self.selected_btn == 0 {
                        DialogResult::Ok(Action::SaveSettings(Box::new(self.config.clone())))
                    } else {
                        DialogResult::Cancel
                    }
                }
            }
            KeyCode::Char(' ') => {
                if self.selected_row < 4 {
                    self.open_dropdown(self.selected_row);
                    DialogResult::Pending
                } else if self.selected_row < Self::SETTINGS_ROW_COUNT {
                    self.cycle_row(self.selected_row, true);
                    DialogResult::Pending
                } else {
                    if self.selected_btn == 0 {
                        DialogResult::Ok(Action::SaveSettings(Box::new(self.config.clone())))
                    } else {
                        DialogResult::Cancel
                    }
                }
            }
            KeyCode::Char('s') | KeyCode::Char('S') => {
                DialogResult::Ok(Action::SaveSettings(Box::new(self.config.clone())))
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => DialogResult::Cancel,
            _ => DialogResult::Pending,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        let (mx, my) = (mouse.column, mouse.row);

        // If dropdown is open, process dropdown mouse events
        if let Some((drop_x, drop_y, drop_w, drop_h, visible_count)) = self.dropdown_bounds(x, y, w, h) {
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if mx >= drop_x && mx < drop_x + drop_w && my >= drop_y && my < drop_y + drop_h {
                        if my > drop_y && my < drop_y + drop_h - 1 {
                            let clicked_visible = (my - (drop_y + 1)) as usize;
                            if let Some(ref mut drop) = self.active_dropdown {
                                let clicked_idx = drop.scroll_offset + clicked_visible;
                                if clicked_idx < drop.items.len() {
                                    drop.selected_idx = clicked_idx;
                                    self.apply_dropdown_selection();
                                    return DialogResult::Pending;
                                }
                            }
                        } else if my == drop_y {
                            if let Some(ref mut drop) = self.active_dropdown {
                                if drop.scroll_offset > 0 {
                                    drop.scroll_offset -= 1;
                                    drop.selected_idx = drop.selected_idx.min(drop.scroll_offset + visible_count - 1);
                                }
                            }
                            return DialogResult::Pending;
                        } else if my == drop_y + drop_h - 1 {
                            if let Some(ref mut drop) = self.active_dropdown {
                                if drop.scroll_offset + visible_count < drop.items.len() {
                                    drop.scroll_offset += 1;
                                    drop.selected_idx = drop.selected_idx.max(drop.scroll_offset);
                                }
                            }
                            return DialogResult::Pending;
                        }
                    } else {
                        // Click outside closes dropdown
                        self.active_dropdown = None;
                        return DialogResult::Pending;
                    }
                }
                MouseEventKind::ScrollUp => {
                    if let Some(ref mut drop) = self.active_dropdown {
                        if drop.selected_idx > 0 {
                            drop.selected_idx -= 1;
                            if drop.selected_idx < drop.scroll_offset {
                                drop.scroll_offset = drop.selected_idx;
                            }
                        }
                    }
                    return DialogResult::Pending;
                }
                MouseEventKind::ScrollDown => {
                    if let Some(ref mut drop) = self.active_dropdown {
                        if drop.selected_idx + 1 < drop.items.len() {
                            drop.selected_idx += 1;
                            if drop.selected_idx >= drop.scroll_offset + visible_count {
                                drop.scroll_offset = drop.selected_idx + 1 - visible_count;
                            }
                        }
                    }
                    return DialogResult::Pending;
                }
                _ => return DialogResult::Pending,
            }
        }

        // When dropdown is closed: normal settings dialog mouse interaction
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if mx >= x && mx < x + w && my >= y && my < y + h {
                    let rel_y = my.saturating_sub(y);
                    let rel_x = mx.saturating_sub(x);
                    let last_setting_rel_y = 2 + (Self::SETTINGS_ROW_COUNT as u16) - 1;
                    let btn_rel_y = 2 + Self::BUTTON_ROW as u16;
                    if (2..=last_setting_rel_y).contains(&rel_y) {
                        let row = (rel_y - 2) as usize;
                        self.selected_row = row;
                        if row < 2 {
                            // Theme or Language: open dropdown
                            self.open_dropdown(row);
                        } else if row < 4 {
                            let mid_x = w / 2;
                            if rel_x < mid_x {
                                self.cycle_row(row, false);
                            } else {
                                self.cycle_row(row, true);
                            }
                        } else {
                            self.cycle_row(row, true);
                        }
                        return DialogResult::Pending;
                    } else if rel_y == btn_rel_y {
                        self.selected_row = Self::BUTTON_ROW;
                        let mid_x = w / 2;
                        if rel_x < mid_x {
                            self.selected_btn = 0;
                            return DialogResult::Ok(Action::SaveSettings(Box::new(self.config.clone())));
                        } else {
                            self.selected_btn = 1;
                            return DialogResult::Cancel;
                        }
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                if self.selected_row > 0 {
                    self.selected_row -= 1;
                } else {
                    self.selected_row = Self::BUTTON_ROW;
                }
                return DialogResult::Pending;
            }
            MouseEventKind::ScrollDown => {
                if self.selected_row < Self::BUTTON_ROW {
                    self.selected_row += 1;
                } else {
                    self.selected_row = 0;
                }
                return DialogResult::Pending;
            }
            _ => {}
        }
        DialogResult::Pending
    }
}

pub enum GDriveMsg {
    ListDone(Result<Vec<zee_core::gdrive::GDriveItem>, String>),
    AuthDone(Result<(), String>),
    DownloadDone(Result<PathBuf, String>),
}

pub struct GoogleDriveDialog {
    pub items: Vec<zee_core::gdrive::GDriveItem>,
    pub selected_idx: usize,
    pub is_loading: bool,
    pub pending_refetch: bool,
    pub error_message: Option<String>,
    pub current_folder_id: Option<String>,
    pub folder_stack: Vec<(Option<String>, String)>,
    pub search_query: String,
    pub selected_btn: usize, // 0: Open, 1: Cancel, 2: Sign Out
    pub rx: std::sync::mpsc::Receiver<GDriveMsg>,
    pub tx: std::sync::mpsc::Sender<GDriveMsg>,

    // Setup state
    pub show_setup: bool,
    pub client_id_input: String,
    pub client_secret_input: String,
    pub setup_active_field: usize, // 0 for client_id, 1 for client_secret
    pub info_message: Option<String>,

    // i18n
    pub i18n_title: String,
    pub i18n_connect: String,
    pub i18n_connecting: String,
    pub i18n_sign_out: String,
    pub i18n_open: String,
    pub i18n_cancel: String,
    pub i18n_search_placeholder: String,
    pub i18n_unsupported_file: String,
    pub i18n_json_loaded_success: String,
    pub i18n_json_load_failed: String,
}

impl GoogleDriveDialog {
    pub fn new(i18n: &zee_core::I18n) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut dialog = Self {
            items: Vec::new(),
            selected_idx: 0,
            is_loading: false,
            pending_refetch: false,
            error_message: None,
            info_message: None,
            current_folder_id: None,
            folder_stack: vec![(None, "My Drive".to_string())],
            search_query: String::new(),
            selected_btn: 0,
            rx,
            tx,
            show_setup: !zee_core::gdrive::GDriveManager::has_configured_credentials(),
            client_id_input: zee_core::gdrive::GDriveManager::get_client_id().unwrap_or_default(),
            client_secret_input: zee_core::gdrive::GDriveManager::get_client_secret().unwrap_or_default(),
            setup_active_field: 0,
            i18n_title: i18n.get("gdrive.title").to_string(),
            i18n_connect: i18n.get("gdrive.connect").to_string(),
            i18n_connecting: i18n.get("gdrive.connecting").to_string(),
            i18n_sign_out: i18n.get("gdrive.sign_out").to_string(),
            i18n_open: i18n.get("gdrive.open").to_string(),
            i18n_cancel: i18n.get("gdrive.cancel").to_string(),
            i18n_search_placeholder: i18n.get("gdrive.search_placeholder").to_string(),
            i18n_unsupported_file: i18n.get("gdrive.unsupported_file").to_string(),
            i18n_json_loaded_success: i18n.get("gdrive.json_loaded_success").to_string(),
            i18n_json_load_failed: i18n.get("gdrive.json_load_failed").to_string(),
        };

        if zee_core::gdrive::GDriveManager::is_authenticated() {
            dialog.fetch_files();
        }
        dialog
    }

    pub fn paste_from_clipboard(&mut self) {
        if let Some(text) = crate::clipboard::get_clipboard() {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return;
            }

            // Check if text is raw JSON credentials
            if trimmed.starts_with('{') {
                match zee_core::gdrive::GDriveManager::parse_oauth_credentials_json(trimmed) {
                    Ok((id, sec)) => {
                        self.client_id_input = id;
                        self.client_secret_input = sec;
                        self.info_message = Some(self.i18n_json_loaded_success.clone());
                        self.error_message = None;
                        return;
                    }
                    Err(e) => {
                        self.error_message = Some(format!("{}: {}", self.i18n_json_load_failed, e));
                        self.info_message = None;
                        return;
                    }
                }
            }

            // Check if text is a file path to credentials JSON
            let path = std::path::Path::new(trimmed);
            if path.exists() && path.is_file() {
                match zee_core::gdrive::GDriveManager::parse_oauth_credentials_file(path) {
                    Ok((id, sec)) => {
                        self.client_id_input = id;
                        self.client_secret_input = sec;
                        self.info_message = Some(self.i18n_json_loaded_success.clone());
                        self.error_message = None;
                        return;
                    }
                    Err(e) => {
                        self.error_message = Some(format!("{}: {}", self.i18n_json_load_failed, e));
                        self.info_message = None;
                        return;
                    }
                }
            }

            // Plain string paste into active input
            if self.setup_active_field == 0 {
                self.client_id_input.push_str(trimmed);
            } else {
                self.client_secret_input.push_str(trimmed);
            }
            self.error_message = None;
            self.info_message = None;
        }
    }

    pub fn poll_messages(&mut self) -> Option<PathBuf> {
        let mut downloaded_path = None;
        let mut list_finished = false;
        while let Ok(msg) = self.rx.try_recv() {
            self.is_loading = false;
            match msg {
                GDriveMsg::ListDone(res) => {
                    list_finished = true;
                    match res {
                        Ok(items) => {
                            self.items = items;
                            self.selected_idx = 0;
                            self.error_message = None;
                        }
                        Err(e) => {
                            self.error_message = Some(e);
                        }
                    }
                }
                GDriveMsg::AuthDone(res) => match res {
                    Ok(()) => {
                        self.current_folder_id = None;
                        self.folder_stack = vec![(None, "My Drive".to_string())];
                        self.search_query.clear();
                        self.fetch_files();
                    }
                    Err(e) => {
                        self.error_message = Some(e);
                    }
                },
                GDriveMsg::DownloadDone(res) => match res {
                    Ok(path) => {
                        downloaded_path = Some(path);
                    }
                    Err(e) => {
                        self.error_message = Some(e);
                    }
                },
            }
        }
        if list_finished && self.pending_refetch && !self.is_loading {
            self.pending_refetch = false;
            self.fetch_files();
        }
        downloaded_path
    }

    pub fn fetch_files(&mut self) {
        if self.is_loading {
            self.pending_refetch = true;
            return;
        }
        self.pending_refetch = false;
        self.is_loading = true;
        self.error_message = None;

        let tx = self.tx.clone();
        let parent_id = self.current_folder_id.clone();
        let search = if self.search_query.trim().is_empty() {
            None
        } else {
            Some(self.search_query.trim().to_string())
        };

        std::thread::spawn(move || {
            let res = zee_core::gdrive::GDriveManager::list_files(parent_id.as_deref(), search.as_deref())
                .map_err(|e| e.to_string());
            let _ = tx.send(GDriveMsg::ListDone(res));
        });
    }

    pub fn start_auth(&mut self) {
        if self.is_loading {
            return;
        }
        self.is_loading = true;
        self.error_message = None;

        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = zee_core::gdrive::GDriveManager::start_oauth_flow()
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = tx.send(GDriveMsg::AuthDone(res));
        });
    }

    pub fn sign_out(&mut self) {
        let _ = zee_core::gdrive::GDriveManager::sign_out();
        self.items.clear();
        self.selected_idx = 0;
        self.error_message = None;
    }

    pub fn open_selected(&mut self) {
        if self.is_loading || self.items.is_empty() {
            return;
        }
        let item = match self.items.get(self.selected_idx) {
            Some(it) => it.clone(),
            None => return,
        };

        if item.is_folder {
            self.current_folder_id = Some(item.id.clone());
            self.folder_stack.push((Some(item.id), item.name));
            self.search_query.clear();
            self.fetch_files();
        } else if item.is_openable() {
            self.is_loading = true;
            self.error_message = None;
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let res = zee_core::gdrive::GDriveManager::download_and_cache(&item)
                    .map_err(|e| e.to_string());
                let _ = tx.send(GDriveMsg::DownloadDone(res));
            });
        } else {
            self.error_message = Some(self.i18n_unsupported_file.clone());
        }
    }
}

impl Dialog for GoogleDriveDialog {
    fn title(&self) -> &str {
        &self.i18n_title
    }

    fn poll(&mut self) -> Option<DialogResult<Action>> {
        self.poll_messages()
            .map(|path| DialogResult::Ok(Action::ConfirmPath(path)))
    }

    fn dimensions(&self) -> (u16, u16) {
        if self.show_setup {
            (78, 25)
        } else {
            (76, 22)
        }
    }

    fn render(&self, renderer: &mut Renderer, theme: &zee_core::theme::Theme, x: u16, y: u16, w: u16, h: u16) {
        render_base_dialog(renderer, theme, self.title(), x, y, w, h);
        if w < 24 || h < 12 {
            return;
        }

        let draw_str_clipped = |renderer: &mut Renderer, start_x: u16, row_y: u16, max_end_x: u16, text: &str, fg: Color, bg: Color| {
            let mut cx = start_x;
            for c in text.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cw == 0 {
                    continue;
                }
                if cx + cw <= max_end_x {
                    renderer.set_cell(cx, row_y, Cell { ch: c, bg, fg, width: cw as u8, ..Default::default() });
                    cx += cw;
                } else {
                    break;
                }
            }
        };
        let display_w = |s: &str| -> u16 {
            s.chars().map(|c| c.width().unwrap_or(0) as u16).sum()
        };

        let dialog_bg = to_ct_color(theme.ui.dialog_bg, theme);
        let dialog_fg = to_ct_color(theme.ui.panel_fg, theme);
        let active_bg = to_ct_color(theme.ui.button_active_bg, theme);
        let active_fg = to_ct_color(theme.ui.button_active_fg, theme);

        let is_auth = zee_core::gdrive::GDriveManager::is_authenticated();

        if self.show_setup {
            // Setup & Step-by-Step Guide View in TUI
            let title = "Google Drive API Setup (Required)";
            let tx = x + (w.saturating_sub(display_w(title))) / 2;
            draw_str_clipped(renderer, tx, y + 2, x + w.saturating_sub(2), title, active_fg, dialog_bg);

            let s1 = "1. GCP Console: Create project & enable 'Google Drive API'";
            let s2 = "2. OAuth Consent Screen (Google Auth Platform):";
            let s2_a = "   • Click 'Configure Consent Screen' / 'Get Started'";
            let s2_b = "   • User Type: 'External' (Gmail) or 'Internal' (Workspace)";
            let s2_c = "   • Enter App Name ('zee') & email, add your account to Test Users";
            let s3 = "3. Credentials -> Create Credentials -> OAuth client ID -> Desktop App";
            let s4 = "4. Enter Client ID and Secret below (Tab to switch fields):";

            let steps = [s1, s2, s2_a, s2_b, s2_c, s3, s4];
            for (row_idx, s) in steps.iter().enumerate() {
                let cy = y + 4 + row_idx as u16;
                if cy >= y + h.saturating_sub(1) { break; }
                let fg_step = if row_idx == 1 || row_idx == 5 {
                    active_fg
                } else {
                    to_ct_color(theme.syntax.comment.unwrap_or(theme.editor.line_number), theme)
                };
                draw_str_clipped(renderer, x + 3, cy, x + w.saturating_sub(3), s, fg_step, dialog_bg);
            }

            // Client ID Field
            let id_lbl = "Client ID: ";
            draw_str_clipped(renderer, x + 3, y + 12, x + w.saturating_sub(3), id_lbl, dialog_fg, dialog_bg);
            let id_box_x = x + 3 + display_w(id_lbl);
            let id_box_w = w.saturating_sub(display_w(id_lbl) + 6).max(1);
            let id_bg = if self.setup_active_field == 0 { to_ct_color(theme.editor.selection, theme) } else { to_ct_color(theme.ui.panel_bg, theme) };
            for dx in 0..id_box_w {
                renderer.set_cell(id_box_x + dx, y + 12, Cell { ch: ' ', bg: id_bg, ..Default::default() });
            }
            let display_id = if self.client_id_input.is_empty() { "(paste client id here)" } else { &self.client_id_input };
            draw_str_clipped(renderer, id_box_x, y + 12, id_box_x + id_box_w, display_id, dialog_fg, id_bg);

            // Client Secret Field
            let sec_lbl = "Client Secret: ";
            draw_str_clipped(renderer, x + 3, y + 14, x + w.saturating_sub(3), sec_lbl, dialog_fg, dialog_bg);
            let sec_box_x = x + 3 + display_w(sec_lbl);
            let sec_box_w = w.saturating_sub(display_w(sec_lbl) + 6).max(1);
            let sec_bg = if self.setup_active_field == 1 { to_ct_color(theme.editor.selection, theme) } else { to_ct_color(theme.ui.panel_bg, theme) };
            for dx in 0..sec_box_w {
                renderer.set_cell(sec_box_x + dx, y + 14, Cell { ch: ' ', bg: sec_bg, ..Default::default() });
            }
            let masked_sec = "•".repeat(self.client_secret_input.chars().count().min(sec_box_w as usize));
            let display_sec = if self.client_secret_input.is_empty() { "(paste client secret here)" } else { &masked_sec };
            draw_str_clipped(renderer, sec_box_x, y + 14, sec_box_x + sec_box_w, display_sec, dialog_fg, sec_bg);

            // Save and Connect button
            let btn_str = "[ Save & Connect (Enter) ]";
            let bx = x + (w.saturating_sub(display_w(btn_str))) / 2;
            let by = y + 17;
            if by < y + h.saturating_sub(1) {
                draw_str_clipped(renderer, bx, by, x + w.saturating_sub(2), btn_str, active_fg, active_bg);
            }

            let hint_str = "Tip: Press Ctrl+V to paste JSON or credentials";
            let hx = x + (w.saturating_sub(display_w(hint_str))) / 2;
            let hy = y + 19;
            if hy < y + h.saturating_sub(1) {
                draw_str_clipped(renderer, hx, hy, x + w.saturating_sub(2), hint_str, to_ct_color(theme.syntax.comment.unwrap_or(theme.editor.line_number), theme), dialog_bg);
            }

            if y + 21 < y + h.saturating_sub(1) {
                if let Some(ref info) = self.info_message {
                    let info_text = format!("✓ {}", info);
                    draw_str_clipped(renderer, x + 3, y + 21, x + w.saturating_sub(3), &info_text, Color::Green, dialog_bg);
                } else if let Some(ref err) = self.error_message {
                    let err_text = format!("Error: {}", err);
                    draw_str_clipped(renderer, x + 3, y + 21, x + w.saturating_sub(3), &err_text, Color::Red, dialog_bg);
                }
            }
            return;
        }

        if !is_auth && self.items.is_empty() {
            // Not connected view
            let msg = "Connect Google Drive to edit cloud files";
            let mx = x + (w.saturating_sub(display_w(msg))) / 2;
            let my = y + 6;
            draw_str_clipped(renderer, mx, my, x + w.saturating_sub(2), msg, dialog_fg, dialog_bg);

            let btn_label = if self.is_loading { &self.i18n_connecting } else { &self.i18n_connect };
            let btn_text = format!("[ {} ]", btn_label);
            let bx = x + (w.saturating_sub(display_w(&btn_text))) / 2;
            let by = y + 10;
            let btn_bg = if self.selected_btn == 0 { active_bg } else { to_ct_color(theme.ui.status_bar_bg, theme) };
            let btn_fg = if self.selected_btn == 0 { active_fg } else { to_ct_color(theme.ui.status_bar_fg, theme) };
            draw_str_clipped(renderer, bx, by, x + w.saturating_sub(2), &btn_text, btn_fg, btn_bg);

            let cfg_str = "[ Configure API Keys (c) ]";
            let cx_pos = x + (w.saturating_sub(display_w(cfg_str))) / 2;
            let cy_pos = y + 13;
            if cy_pos < y + h.saturating_sub(1) {
                draw_str_clipped(renderer, cx_pos, cy_pos, x + w.saturating_sub(2), cfg_str, to_ct_color(theme.syntax.comment.unwrap_or(theme.editor.line_number), theme), dialog_bg);
            }

            if let Some(ref err) = self.error_message {
                if y + 15 < y + h.saturating_sub(1) {
                    let err_text = format!("Error: {}", err);
                    draw_str_clipped(renderer, x + 3, y + 15, x + w.saturating_sub(3), &err_text, Color::Red, dialog_bg);
                }
            }
            return;
        }

        // Top info: Breadcrumb on left, Account/Sign Out on right
        let breadcrumb = self.folder_stack.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>().join(" / ");
        draw_str_clipped(
            renderer,
            x + 2,
            y + 2,
            x + w / 2,
            &breadcrumb,
            to_ct_color(theme.syntax.keyword.unwrap_or(theme.editor.cursor), theme),
            dialog_bg,
        );

        if let Some(email) = zee_core::gdrive::GDriveManager::connected_account_email() {
            let email_str = format!("({})", email);
            let email_w = display_w(&email_str);
            let min_ex = x + w / 2 + 1;
            let ex = x + w.saturating_sub(email_w + 2);
            let start_ex = ex.max(min_ex);
            draw_str_clipped(renderer, start_ex, y + 2, x + w.saturating_sub(2), &email_str, dialog_fg, dialog_bg);
        }

        // Search query row
        let search_y = y + 3;
        let search_label = "Search: ";
        draw_str_clipped(renderer, x + 2, search_y, x + w.saturating_sub(2), search_label, dialog_fg, dialog_bg);
        let search_box_x = x + 2 + display_w(search_label);
        let search_box_w = w.saturating_sub(display_w(search_label) + 4).min(40);
        let panel_bg = to_ct_color(theme.ui.panel_bg, theme);
        for dx in 0..search_box_w {
            renderer.set_cell(search_box_x + dx, search_y, Cell { ch: ' ', bg: panel_bg, ..Default::default() });
        }
        let display_search = if self.search_query.is_empty() { &self.i18n_search_placeholder } else { &self.search_query };
        let search_fg = if self.search_query.is_empty() { to_ct_color(theme.editor.line_number, theme) } else { to_ct_color(theme.ui.panel_fg, theme) };
        draw_str_clipped(renderer, search_box_x, search_y, search_box_x + search_box_w, display_search, search_fg, panel_bg);

        // File list area: rows from y+5 to y+h-4
        let list_top = y + 5;
        let list_height = (h.saturating_sub(9)).max(1);

        if self.is_loading {
            let loading_str = "Loading Google Drive...";
            let lx = x + (w.saturating_sub(display_w(loading_str))) / 2;
            let ly = list_top + list_height / 2;
            draw_str_clipped(renderer, lx, ly, x + w.saturating_sub(2), loading_str, dialog_fg, dialog_bg);
        } else if self.items.is_empty() {
            let empty_str = "No files found in folder";
            let ex = x + (w.saturating_sub(display_w(empty_str))) / 2;
            let ey = list_top + list_height / 2;
            draw_str_clipped(renderer, ex, ey, x + w.saturating_sub(2), empty_str, dialog_fg, dialog_bg);
        } else {
            let start_idx = if self.selected_idx >= list_height as usize {
                self.selected_idx - list_height as usize + 1
            } else {
                0
            };

            for row in 0..list_height {
                let item_idx = start_idx + row as usize;
                let iy = list_top + row;
                if let Some(item) = self.items.get(item_idx) {
                    let is_sel = item_idx == self.selected_idx;
                    let is_openable = item.is_openable();
                    let sel_bg = to_ct_color(theme.editor.selection, theme);
                    let muted_fg = to_ct_color(theme.syntax.comment.unwrap_or(theme.editor.line_number), theme);
                    let (bg, fg) = if is_sel {
                        (sel_bg, if is_openable { dialog_fg } else { muted_fg })
                    } else {
                        (dialog_bg, if is_openable { dialog_fg } else { muted_fg })
                    };

                    // Clear line
                    for dx in 2..w.saturating_sub(2) {
                        renderer.set_cell(x + dx, iy, Cell { ch: ' ', bg, ..Default::default() });
                    }

                    // Icon + Name (respecting wide emoji & CJK character widths)
                    let icon = if item.is_folder { "📁 " } else { "📄 " };
                    let mut cur_x = x + 3;
                    let name_limit = x + w.saturating_sub(16);
                    for c in icon.chars().chain(item.name.chars()) {
                        let cw = c.width().unwrap_or(0) as u16;
                        if cw == 0 { continue; }
                        if cur_x + cw < name_limit {
                            renderer.set_cell(cur_x, iy, Cell { ch: c, bg, fg, width: cw as u8, ..Default::default() });
                            cur_x += cw;
                        } else {
                            break;
                        }
                    }

                    // Size
                    if let Some(sz) = item.size {
                        let sz_str = if sz < 1024 {
                            format!("{} B", sz)
                        } else if sz < 1024 * 1024 {
                            format!("{:.1} KB", sz as f64 / 1024.0)
                        } else {
                            format!("{:.1} MB", sz as f64 / (1024.0 * 1024.0))
                        };
                        let sx = x + w.saturating_sub(14);
                        draw_str_clipped(renderer, sx, iy, x + w.saturating_sub(2), &sz_str, fg, bg);
                    }
                }
            }
        }

        // Bottom error / status
        if let Some(ref err) = self.error_message {
            let ey = y + h.saturating_sub(3);
            draw_str_clipped(renderer, x + 3, ey, x + w.saturating_sub(3), err, Color::Red, dialog_bg);
        }

        // Bottom buttons: Open, Cancel, Sign Out (right-aligned using actual display widths)
        let buttons = [&self.i18n_open, &self.i18n_cancel, &self.i18n_sign_out];
        let total_btns_w: u16 = buttons
            .iter()
            .map(|b| display_w(b) + 4)
            .sum::<u16>()
            + (buttons.len().saturating_sub(1) as u16 * 2);
        let by = y + h.saturating_sub(2);
        let mut bx = x + w.saturating_sub(total_btns_w + 3).max(2);
        let cur_item_openable = self.items.get(self.selected_idx).map(|it| it.is_openable()).unwrap_or(false);
        for (idx, btn) in buttons.iter().enumerate() {
            let is_sel = idx == self.selected_btn;
            let is_disabled = idx == 0 && !cur_item_openable;
            let (bbg, bfg) = if is_disabled {
                (dialog_bg, to_ct_color(theme.syntax.comment.unwrap_or(theme.editor.line_number), theme))
            } else if is_sel {
                (active_bg, active_fg)
            } else {
                (to_ct_color(theme.ui.status_bar_bg, theme), to_ct_color(theme.ui.status_bar_fg, theme))
            };
            let text = format!("[ {} ]", btn);
            let bw = display_w(&text);
            draw_str_clipped(renderer, bx, by, x + w.saturating_sub(2), &text, bfg, bbg);
            bx += bw + 2;
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> DialogResult<Action> {
        if let Some(path) = self.poll_messages() {
            return DialogResult::Ok(Action::ConfirmPath(path));
        }

        if self.show_setup {
            if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
                self.paste_from_clipboard();
                return DialogResult::Pending;
            }

            match key.code {
                KeyCode::Esc => {
                    if zee_core::gdrive::GDriveManager::has_configured_credentials() {
                        self.show_setup = false;
                        DialogResult::Pending
                    } else {
                        DialogResult::Cancel
                    }
                }
                KeyCode::Tab | KeyCode::Down | KeyCode::Up => {
                    self.setup_active_field = (self.setup_active_field + 1) % 2;
                    DialogResult::Pending
                }
                KeyCode::Backspace => {
                    if self.setup_active_field == 0 {
                        self.client_id_input.pop();
                    } else {
                        self.client_secret_input.pop();
                    }
                    DialogResult::Pending
                }
                KeyCode::Enter => {
                    let id = self.client_id_input.trim();
                    let sec = self.client_secret_input.trim();
                    if id.is_empty() {
                        self.error_message = Some("Client ID is required".to_string());
                    } else {
                        let _ = zee_core::config::Config::save_gdrive_credentials(id, sec);
                        self.show_setup = false;
                        self.start_auth();
                    }
                    DialogResult::Pending
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    if self.setup_active_field == 0 {
                        self.client_id_input.push(c);
                    } else {
                        self.client_secret_input.push(c);
                    }
                    DialogResult::Pending
                }
                _ => DialogResult::Pending,
            }
        } else if !zee_core::gdrive::GDriveManager::is_authenticated() && self.items.is_empty() {
            match key.code {
                KeyCode::Esc => DialogResult::Cancel,
                KeyCode::Enter => {
                    self.start_auth();
                    DialogResult::Pending
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    self.show_setup = true;
                    DialogResult::Pending
                }
                _ => DialogResult::Pending,
            }
        } else {
            match key.code {
                KeyCode::Esc => DialogResult::Cancel,
                KeyCode::Char('c') | KeyCode::Char('C')
                    if key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.show_setup = true;
                    DialogResult::Pending
                }
                KeyCode::Up => {
                    self.error_message = None;
                    self.selected_idx = self.selected_idx.saturating_sub(1);
                    DialogResult::Pending
                }
                KeyCode::Down => {
                    self.error_message = None;
                    if !self.items.is_empty() {
                        self.selected_idx = (self.selected_idx + 1).min(self.items.len() - 1);
                    }
                    DialogResult::Pending
                }
                KeyCode::Left | KeyCode::BackTab => {
                    self.selected_btn = (self.selected_btn + 2) % 3;
                    DialogResult::Pending
                }
                KeyCode::Right | KeyCode::Tab => {
                    self.selected_btn = (self.selected_btn + 1) % 3;
                    DialogResult::Pending
                }
                KeyCode::Backspace => {
                    self.error_message = None;
                    if !self.search_query.is_empty() {
                        self.search_query.pop();
                        self.fetch_files();
                    } else if self.folder_stack.len() > 1 {
                        self.folder_stack.pop();
                        self.current_folder_id = self.folder_stack.last().and_then(|(id, _)| id.clone());
                        self.fetch_files();
                    }
                    DialogResult::Pending
                }
                KeyCode::Enter => {
                    if self.selected_btn == 0 {
                        self.open_selected();
                    } else if self.selected_btn == 1 {
                        return DialogResult::Cancel;
                    } else if self.selected_btn == 2 {
                        self.sign_out();
                    }
                    DialogResult::Pending
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.error_message = None;
                    self.search_query.push(c);
                    self.fetch_files();
                    DialogResult::Pending
                }
                _ => DialogResult::Pending,
            }
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, x: u16, y: u16, w: u16, h: u16) -> DialogResult<Action> {
        if let Some(path) = self.poll_messages() {
            return DialogResult::Ok(Action::ConfirmPath(path));
        }
        if w < 10 || h < 10 || mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return DialogResult::Pending;
        }
        let (mx, my) = (mouse.column, mouse.row);
        let display_w = |s: &str| -> u16 {
            s.chars().map(|c| c.width().unwrap_or(0) as u16).sum()
        };

        if self.show_setup {
            if my == y + 12 {
                self.setup_active_field = 0;
            } else if my == y + 14 {
                self.setup_active_field = 1;
            } else if my == y + 17 {
                let btn_str = "[ Save & Connect (Enter) ]";
                let bw = display_w(btn_str);
                let bx = x + (w.saturating_sub(bw)) / 2;
                if mx >= bx && mx < bx + bw {
                    return self.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
            }
            return DialogResult::Pending;
        }

        if !zee_core::gdrive::GDriveManager::is_authenticated() && self.items.is_empty() {
            let btn_label = if self.is_loading { &self.i18n_connecting } else { &self.i18n_connect };
            let btn_text = format!("[ {} ]", btn_label);
            let bw = display_w(&btn_text);
            let bx = x + (w.saturating_sub(bw)) / 2;
            if my == y + 10 && mx >= bx && mx < bx + bw {
                self.start_auth();
                return DialogResult::Pending;
            }
            let cfg_str = "[ Configure API Keys (c) ]";
            let cw = display_w(cfg_str);
            let cx_pos = x + (w.saturating_sub(cw)) / 2;
            if my == y + 13 && mx >= cx_pos && mx < cx_pos + cw {
                self.show_setup = true;
            }
            return DialogResult::Pending;
        }

        let list_top = y + 5;
        let list_height = (h.saturating_sub(9)).max(1);
        if my >= list_top && my < list_top + list_height {
            let clicked_row = (my - list_top) as usize;
            let start_idx = if self.selected_idx >= list_height as usize {
                self.selected_idx - list_height as usize + 1
            } else {
                0
            };
            let item_idx = start_idx + clicked_row;
            if item_idx < self.items.len() {
                self.selected_idx = item_idx;
                self.selected_btn = 0;
                self.open_selected();
            }
        }
        // Check bottom buttons row (matching render's display-width alignment)
        let by = y + h.saturating_sub(2);
        if my == by {
            let buttons = [&self.i18n_open, &self.i18n_cancel, &self.i18n_sign_out];
            let total_btns_w: u16 = buttons
                .iter()
                .map(|b| display_w(b) + 4)
                .sum::<u16>()
                + (buttons.len().saturating_sub(1) as u16 * 2);
            let mut bx = x + w.saturating_sub(total_btns_w + 3).max(2);
            for (idx, btn) in buttons.iter().enumerate() {
                let text = format!("[ {} ]", btn);
                let btn_len = display_w(&text);
                if mx >= bx && mx < bx + btn_len {
                    self.selected_btn = idx;
                    if idx == 0 {
                        self.open_selected();
                    } else if idx == 1 {
                        return DialogResult::Cancel;
                    } else if idx == 2 {
                        self.sign_out();
                    }
                    break;
                }
                bx += btn_len + 2;
            }
        }
        DialogResult::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn make_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn test_message_dialog_navigation() {
        let buttons = vec![
            ("Yes".to_string(), Action::Save),
            ("No".to_string(), Action::DontSave),
            ("Cancel".to_string(), Action::Cancel),
        ];
        let mut dialog = MessageDialog::new("Test".to_string(), "Message".to_string(), buttons);

        assert_eq!(dialog.selected_btn, 0);

        // Test Right / Down / Tab
        dialog.handle_key(make_key(KeyCode::Right));
        assert_eq!(dialog.selected_btn, 1);
        dialog.handle_key(make_key(KeyCode::Down));
        assert_eq!(dialog.selected_btn, 2);
        dialog.handle_key(make_key(KeyCode::Tab));
        assert_eq!(dialog.selected_btn, 0); // Wrap around

        // Test Left / Up / BackTab
        dialog.handle_key(make_key(KeyCode::Left));
        assert_eq!(dialog.selected_btn, 2);
        dialog.handle_key(make_key(KeyCode::Up));
        assert_eq!(dialog.selected_btn, 1);
        dialog.handle_key(make_key(KeyCode::BackTab));
        assert_eq!(dialog.selected_btn, 0);

        // Test Enter confirms current button action
        dialog.handle_key(make_key(KeyCode::Right)); // selected: 1 ("No")
        match dialog.handle_key(make_key(KeyCode::Enter)) {
            DialogResult::Ok(Action::DontSave) => {}
            _ => panic!("Expected Action::DontSave on Enter"),
        }
    }

    #[test]
    fn test_unsaved_changes_dialog_dimensions_and_rendering_japanese() {
        let i18n = zee_core::I18n::load("ja");
        let title = i18n.get("dialog.unsaved_changes_title").to_string(); // "保存されていない変更"
        let filename = i18n.get("status.no_name").to_string(); // "[無題]"
        let message = i18n.get("dialog.unsaved_changes").replace("{filename}", &filename); // "\"[無題]\" は変更されています。保存しますか？"
        let buttons = vec![
            (i18n.get("dialog.save").to_string(), Action::Save),            // "保存"
            (i18n.get("dialog.dont_save").to_string(), Action::DontSave),    // "保存しない"
            (i18n.get("dialog.cancel").to_string(), Action::Cancel),        // "キャンセル"
        ];

        let mut dialog = MessageDialog::new(title, message.clone(), buttons);
        let (dw, dh) = dialog.dimensions();

        // Must be wide enough to comfortably contain the 42-cell message and 40-cell buttons with generous margins
        assert!(dw >= 56, "Expected dialog width >= 56 for Japanese UI, got {}", dw);
        assert!(dh >= 8, "Expected dialog height >= 8, got {}", dh);

        // Test rendering with Renderer
        let theme = zee_core::theme::Theme::load_all().into_iter().next().unwrap();
        let mut renderer = Renderer::new(dw, dh);
        dialog.render(&mut renderer, &theme, 0, 0, dw, dh);

        // Test mouse click coordinates on each button at bottom row (dh - 2)
        let click_y = dh - 2;
        // 1. Click Save button on left
        let click_save = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: dw / 2 - 14,
            row: click_y,
            modifiers: KeyModifiers::NONE,
        };
        match dialog.handle_mouse(click_save, 0, 0, dw, dh) {
            DialogResult::Ok(Action::Save) => {}
            _ => panic!("Expected Action::Save when clicking Save button"),
        }

        // 2. Click Don't Save button in center
        let click_dont_save = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: dw / 2,
            row: click_y,
            modifiers: KeyModifiers::NONE,
        };
        match dialog.handle_mouse(click_dont_save, 0, 0, dw, dh) {
            DialogResult::Ok(Action::DontSave) => {}
            _ => panic!("Expected Action::DontSave when clicking Don't Save button"),
        }

        // 3. Click Cancel button on right
        let click_cancel = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: dw / 2 + 14,
            row: click_y,
            modifiers: KeyModifiers::NONE,
        };
        match dialog.handle_mouse(click_cancel, 0, 0, dw, dh) {
            DialogResult::Ok(Action::Cancel) => {}
            _ => panic!("Expected Action::Cancel when clicking Cancel button"),
        }
    }

    #[test]
    fn test_goto_line_dialog() {
        let i18n = zee_core::I18n::load("en");
        let mut dialog = GoToLineDialog::new(&i18n);

        dialog.handle_key(make_key(KeyCode::Char('4')));
        dialog.handle_key(make_key(KeyCode::Char('2')));
        assert_eq!(dialog.input_text, "42");

        match dialog.handle_key(make_key(KeyCode::Enter)) {
            DialogResult::Ok(Action::ConfirmLine(line)) => assert_eq!(line, 42),
            _ => panic!("Expected Action::ConfirmLine(42)"),
        }
    }

    #[test]
    fn test_save_as_dialog_extension_and_encoding() {
        let i18n = zee_core::I18n::load("en");
        let mut dialog = SaveAsDialog::new(None, Some(".txt"), zee_core::Encoding::Utf8, &i18n);

        assert_eq!(dialog.browser.input_text, "untitled.txt");
        assert_eq!(dialog.selected_encoding(), Some(zee_core::Encoding::Utf8));

        // Toggle extension with Alt+X
        let mut alt_x = make_key(KeyCode::Char('x'));
        alt_x.modifiers = KeyModifiers::ALT;
        dialog.handle_key(alt_x);
        assert_eq!(dialog.browser.input_text, "untitled.md");

        // Cycle encoding with Alt+E
        let mut alt_e = make_key(KeyCode::Char('e'));
        alt_e.modifiers = KeyModifiers::ALT;
        dialog.handle_key(alt_e);
        assert_eq!(dialog.selected_encoding(), Some(zee_core::Encoding::Utf8Bom));

        // Type filename without extension, Enter should auto-append default extension
        dialog.browser.input_text = "test_note".to_string();
        match dialog.handle_key(make_key(KeyCode::Enter)) {
            DialogResult::Ok(Action::ConfirmPath(path)) => {
                assert_eq!(path.file_name().unwrap(), "test_note.md");
            }
            _ => panic!("Expected Action::ConfirmPath"),
        }
    }

    #[test]
    fn test_settings_dialog_workflow() {
        let i18n = zee_core::I18n::load("en");
        let themes = zee_core::theme::Theme::load_all();
        let mut config = zee_core::Config::default();
        config.sidebar = true;
        config.sidebar_position = "left".to_string();
        config.tab_size = 4;

        let mut dialog = SettingsDialog::new(config, &themes, &i18n);
        assert_eq!(dialog.selected_row, 0);

        // Navigate Down to Side Panel (row 2)
        dialog.handle_key(make_key(KeyCode::Down));
        assert_eq!(dialog.selected_row, 1);
        dialog.handle_key(make_key(KeyCode::Down));
        assert_eq!(dialog.selected_row, 2);

        // Cycle Side Panel: left -> right -> hidden -> left -> right
        assert!(dialog.config.sidebar);
        assert_eq!(dialog.config.sidebar_position, "left");
        dialog.handle_key(make_key(KeyCode::Right));
        assert!(dialog.config.sidebar);
        assert_eq!(dialog.config.sidebar_position, "right");
        dialog.handle_key(make_key(KeyCode::Right));
        assert!(!dialog.config.sidebar);
        assert_eq!(dialog.config.sidebar_position, "right"); // preserves last side for Cmd+B/Ctrl+B
        dialog.handle_key(make_key(KeyCode::Right));
        assert!(dialog.config.sidebar);
        assert_eq!(dialog.config.sidebar_position, "left");
        dialog.handle_key(make_key(KeyCode::Right));
        assert!(dialog.config.sidebar);
        assert_eq!(dialog.config.sidebar_position, "right");

        // Navigate Down to Tab Size (row 3) and cycle tab size
        dialog.handle_key(make_key(KeyCode::Down));
        assert_eq!(dialog.selected_row, 3);
        dialog.handle_key(make_key(KeyCode::Right));
        assert_eq!(dialog.config.tab_size, 8);

        // Toggle trim_trailing_whitespace (row 9) and ensure_final_newline (row 10) from default false -> true
        assert!(!dialog.config.trim_trailing_whitespace);
        assert!(!dialog.config.ensure_final_newline);
        dialog.selected_row = 9;
        dialog.handle_key(make_key(KeyCode::Enter));
        assert!(dialog.config.trim_trailing_whitespace);
        dialog.selected_row = 10;
        dialog.handle_key(make_key(KeyCode::Enter));
        assert!(dialog.config.ensure_final_newline);

        // Navigate to Buttons row
        dialog.selected_row = SettingsDialog::BUTTON_ROW;
        dialog.selected_btn = 0; // Save & Apply

        match dialog.handle_key(make_key(KeyCode::Enter)) {
            DialogResult::Ok(Action::SaveSettings(new_cfg)) => {
                assert_eq!(new_cfg.sidebar_position, "right");
                assert_eq!(new_cfg.tab_size, 8);
                assert!(new_cfg.trim_trailing_whitespace);
                assert!(new_cfg.ensure_final_newline);
            }
            _ => panic!("Expected Action::SaveSettings"),
        }
    }

    #[test]
    fn test_settings_dialog_dropdown_keyboard_navigation_and_selection() {
        let i18n = zee_core::I18n::load("en");
        let themes = zee_core::theme::Theme::load_all();
        let mut config = zee_core::Config::default();
        config.language = "auto".to_string();

        let mut dialog = SettingsDialog::new(config, &themes, &i18n);
        assert!(dialog.active_dropdown.is_none());

        // Move Down to Language row (row 1)
        dialog.handle_key(make_key(KeyCode::Down));
        assert_eq!(dialog.selected_row, 1);

        // Press Enter to open dropdown menu
        dialog.handle_key(make_key(KeyCode::Enter));
        assert!(dialog.active_dropdown.is_some());
        {
            let drop = dialog.active_dropdown.as_ref().unwrap();
            assert_eq!(drop.row, 1);
            // Current selection should be initial language index
            assert_eq!(drop.selected_idx, 0); // "auto" is at index 0
        }

        // Navigate Down inside dropdown menu
        dialog.handle_key(make_key(KeyCode::Down));
        let selected_id = {
            let drop = dialog.active_dropdown.as_ref().unwrap();
            assert_eq!(drop.selected_idx, 1);
            drop.items[1].0.clone()
        };

        // Press Enter to confirm and select
        dialog.handle_key(make_key(KeyCode::Enter));
        assert!(dialog.active_dropdown.is_none());
        assert_eq!(dialog.config.language, selected_id);

        // Re-open dropdown with Enter
        dialog.handle_key(make_key(KeyCode::Enter));
        assert!(dialog.active_dropdown.is_some());

        // Navigate Down then press Esc to cancel without change
        dialog.handle_key(make_key(KeyCode::Down));
        dialog.handle_key(make_key(KeyCode::Esc));
        assert!(dialog.active_dropdown.is_none());
        assert_eq!(dialog.config.language, selected_id);
    }

    #[test]
    fn test_settings_dialog_dropdown_mouse_click_and_scroll() {
        let i18n = zee_core::I18n::load("en");
        let themes = zee_core::theme::Theme::load_all();
        let mut config = zee_core::Config::default();
        config.language = "auto".to_string();

        let mut dialog = SettingsDialog::new(config, &themes, &i18n);
        let (x, y, w, h) = (10, 5, 56, 14);

        // Mouse click on Language row (y + 2 + 1 = 8) to open dropdown
        let click_row = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x + 15,
            row: y + 3,
            modifiers: KeyModifiers::NONE,
        };
        dialog.handle_mouse(click_row, x, y, w, h);
        assert!(dialog.active_dropdown.is_some());

        let (drop_x, drop_y, _, _, _) = dialog.dropdown_bounds(x, y, w, h).unwrap();

        // Mouse click on item at index 1 (drop_y + 1 + 1 = drop_y + 2)
        let click_item = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: drop_x + 5,
            row: drop_y + 2,
            modifiers: KeyModifiers::NONE,
        };
        dialog.handle_mouse(click_item, x, y, w, h);
        assert!(dialog.active_dropdown.is_none());
        assert_eq!(dialog.config.language, dialog.languages[1].0);
    }

    #[test]
    fn test_settings_dialog_dropdown_theme_and_tab_size() {
        let i18n = zee_core::I18n::load("en");
        let themes = zee_core::theme::Theme::load_all();
        let mut config = zee_core::Config::default();
        config.theme = themes[0].meta.name.to_lowercase().replace(" ", "-");
        config.tab_size = 2;

        let mut dialog = SettingsDialog::new(config, &themes, &i18n);

        // 1. Theme dropdown on row 0
        assert_eq!(dialog.selected_row, 0);
        dialog.handle_key(make_key(KeyCode::Enter));
        assert!(dialog.active_dropdown.is_some());
        assert_eq!(dialog.active_dropdown.as_ref().unwrap().row, 0);

        // Move Down to select second theme
        dialog.handle_key(make_key(KeyCode::Down));
        let expected_theme = dialog.active_dropdown.as_ref().unwrap().items[1].0.clone();
        dialog.handle_key(make_key(KeyCode::Enter));
        assert!(dialog.active_dropdown.is_none());
        assert_eq!(dialog.config.theme, expected_theme);

        // 2. Tab Size dropdown on row 3
        dialog.selected_row = 3;
        dialog.handle_key(make_key(KeyCode::Enter));
        assert!(dialog.active_dropdown.is_some());
        assert_eq!(dialog.active_dropdown.as_ref().unwrap().row, 3);
        assert_eq!(dialog.active_dropdown.as_ref().unwrap().selected_idx, 0); // 2 spaces

        // Move Down to 4 spaces (index 1)
        dialog.handle_key(make_key(KeyCode::Down));
        dialog.handle_key(make_key(KeyCode::Enter));
        assert!(dialog.active_dropdown.is_none());
        assert_eq!(dialog.config.tab_size, 4);

        // Open Tab Size again and move Down to 8 spaces (index 2)
        dialog.handle_key(make_key(KeyCode::Enter));
        dialog.handle_key(make_key(KeyCode::Down));
        dialog.handle_key(make_key(KeyCode::Enter));
        assert_eq!(dialog.config.tab_size, 8);
    }

    #[test]
    fn test_open_dialog_workflow_and_rendering() {
        let i18n = zee_core::I18n::load("ja");
        let mut dialog = OpenDialog::new(None, &i18n);
        let (dw, dh) = dialog.dimensions();
        assert_eq!((dw, dh), (80, 22));
        assert_eq!(dialog.title(), i18n.get("dialog.open_file"));

        // Render check into buffer to ensure no panics or out-of-bounds cells
        let theme = zee_core::theme::Theme::load_all().into_iter().next().unwrap();
        let mut renderer = Renderer::new(dw, dh);
        dialog.render(&mut renderer, &theme, 0, 0, dw, dh);

        // Verify title rendered in header row
        let mut found_title = false;
        let title_str = dialog.title();
        for y in 0..dh {
            let row_text: String = (0..dw)
                .map(|x| renderer.get_cell(x, y))
                .filter(|c| c.width > 0)
                .map(|c| c.ch)
                .collect();
            if row_text.contains(title_str) {
                found_title = true;
                break;
            }
        }
        assert!(found_title, "OpenDialog title '{}' must be rendered in dialog header", title_str);

        // Test keyboard Esc closes dialog
        match dialog.handle_key(make_key(KeyCode::Esc)) {
            DialogResult::Cancel => {}
            _ => panic!("Expected DialogResult::Cancel on Esc"),
        }
    }

    #[test]
    fn test_save_as_dialog_workflow_and_rendering() {
        let i18n = zee_core::I18n::load("ja");
        let mut dialog = SaveAsDialog::new(None, Some(".txt"), zee_core::Encoding::Utf8, &i18n);
        let (dw, dh) = dialog.dimensions();
        assert_eq!((dw, dh), (80, 22));
        assert_eq!(dialog.title(), i18n.get("dialog.save_as"));

        // Render check into buffer
        let theme = zee_core::theme::Theme::load_all().into_iter().next().unwrap();
        let mut renderer = Renderer::new(dw, dh);
        dialog.render(&mut renderer, &theme, 0, 0, dw, dh);

        // Verify title rendered in header row
        let mut found_title = false;
        let title_str = dialog.title();
        for y in 0..dh {
            let row_text: String = (0..dw)
                .map(|x| renderer.get_cell(x, y))
                .filter(|c| c.width > 0)
                .map(|c| c.ch)
                .collect();
            if row_text.contains(title_str) {
                found_title = true;
                break;
            }
        }
        assert!(found_title, "SaveAsDialog title '{}' must be rendered in dialog header", title_str);

        // Input filename and confirm
        dialog.browser.input_text = "report.txt".to_string();
        match dialog.handle_key(make_key(KeyCode::Enter)) {
            DialogResult::Ok(Action::ConfirmPath(p)) => {
                assert_eq!(p.file_name().unwrap(), "report.txt");
            }
            _ => panic!("Expected Action::ConfirmPath on Enter"),
        }
    }

    #[test]
    fn test_googledrive_dialog_setup_and_rendering() {
        let i18n = zee_core::I18n::load("ja");
        let mut dialog = GoogleDriveDialog::new(&i18n);
        dialog.show_setup = true;
        let (dw, dh) = dialog.dimensions();
        assert_eq!((dw, dh), (78, 25));

        let theme = zee_core::theme::Theme::load_all().into_iter().next().unwrap();
        let mut renderer = Renderer::new(dw, dh);
        dialog.render(&mut renderer, &theme, 0, 0, dw, dh);

        // Ensure title is rendered in header
        let mut found_title = false;
        let title_str = dialog.title();
        for y in 0..dh {
            let row_text: String = (0..dw)
                .map(|x| renderer.get_cell(x, y))
                .filter(|c| c.width > 0)
                .map(|c| c.ch)
                .collect();
            if row_text.contains(title_str) {
                found_title = true;
                break;
            }
        }
        assert!(found_title, "GoogleDriveDialog title '{}' must be rendered in header", title_str);

        // Verify Esc key cancels
        let mut res = dialog.handle_key(make_key(KeyCode::Esc));
        if matches!(res, DialogResult::Pending) {
            res = dialog.handle_key(make_key(KeyCode::Esc));
        }
        match res {
            DialogResult::Cancel => {}
            _ => panic!("Expected DialogResult::Cancel on Esc"),
        }
    }

    #[test]
    fn test_googledrive_dialog_unopenable_items_cannot_be_opened() {
        let i18n = zee_core::I18n::load("ja");
        let mut dialog = GoogleDriveDialog::new(&i18n);
        dialog.show_setup = false;

        let pdf_item = zee_core::gdrive::GDriveItem {
            id: "pdf_1".into(),
            name: "manual.pdf".into(),
            mime_type: "application/pdf".into(),
            is_folder: false,
            size: Some(1024),
            modified_time: None,
        };
        let txt_item = zee_core::gdrive::GDriveItem {
            id: "txt_1".into(),
            name: "readme.txt".into(),
            mime_type: "text/plain".into(),
            is_folder: false,
            size: Some(256),
            modified_time: None,
        };
        dialog.items = vec![pdf_item, txt_item];
        dialog.selected_idx = 0; // Point to manual.pdf
        dialog.is_loading = false;

        // Attempting to open unopenable item (selected_btn == 0)
        dialog.open_selected();
        assert!(!dialog.is_loading, "Unopenable PDF item must not trigger download");
        assert!(dialog.error_message.is_some(), "Unopenable item must show error message");

        // Move to txt_item with Down key (should clear error_message)
        dialog.handle_key(make_key(KeyCode::Down));
        assert_eq!(dialog.selected_idx, 1);
        assert!(dialog.error_message.is_none(), "Navigating away should clear error message");

        // Render check with items
        let (dw, dh) = dialog.dimensions();
        let theme = zee_core::theme::Theme::load_all().into_iter().next().unwrap();
        let mut renderer = Renderer::new(dw, dh);
        dialog.render(&mut renderer, &theme, 0, 0, dw, dh);
    }

    #[test]
    fn test_open_folder_dialog_setup_and_navigation() {
        let i18n = zee_core::I18n::load("en");
        let temp_dir = std::env::temp_dir().join(format!("zee_test_dlg_open_dir_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);

        let mut dialog = OpenFolderDialog::new(Some(&temp_dir), &i18n);
        let (dw, dh) = dialog.dimensions();
        assert_eq!((dw, dh), (80, 22));

        let theme = zee_core::theme::Theme::load_all().into_iter().next().unwrap();
        let mut renderer = Renderer::new(dw, dh);
        dialog.render(&mut renderer, &theme, 0, 0, dw, dh);

        // Verify title rendered
        let mut found_title = false;
        let title_str = dialog.title();
        for y in 0..dh {
            let row_text: String = (0..dw)
                .map(|x| renderer.get_cell(x, y))
                .filter(|c| c.width > 0)
                .map(|c| c.ch)
                .collect();
            if row_text.contains(title_str) {
                found_title = true;
                break;
            }
        }
        assert!(found_title, "OpenFolderDialog title must be rendered in header");

        // Focus the confirm button and press Enter
        dialog.selected_open_btn = true; // Confirm button
        match dialog.handle_key(make_key(KeyCode::Enter)) {
            DialogResult::Ok(Action::ConfirmPath(p)) => {
                assert_eq!(p, temp_dir);
            }
            _ => panic!("Expected ConfirmPath when pressing Enter on confirm button"),
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_plugin_manager_dialog_tabs_and_search() {
        let i18n = zee_core::I18n::load("en");
        let pm = zee_core::plugin::PluginManager::new();
        let mut dialog = PluginManagerDialog::new(&pm, None, &i18n);
        let (dw, dh) = dialog.dimensions();
        assert_eq!((dw, dh), (80, 22));

        let theme = zee_core::theme::Theme::load_all().into_iter().next().unwrap();
        let mut renderer = Renderer::new(dw, dh);
        dialog.render(&mut renderer, &theme, 0, 0, dw, dh);

        // Test Tab switches between Installed (0) and Registry (1)
        assert_eq!(dialog.active_tab, 0);
        let _ = dialog.handle_key(make_key(KeyCode::Tab));
        assert_eq!(dialog.active_tab, 1);
        let _ = dialog.handle_key(make_key(KeyCode::Tab));
        assert_eq!(dialog.active_tab, 0);

        // Test '/' enters search mode and typing filters
        let _ = dialog.handle_key(make_key(KeyCode::Char('/')));
        assert!(dialog.input_focused);
        let _ = dialog.handle_key(make_key(KeyCode::Char('t')));
        let _ = dialog.handle_key(make_key(KeyCode::Char('e')));
        let _ = dialog.handle_key(make_key(KeyCode::Char('x')));
        let _ = dialog.handle_key(make_key(KeyCode::Char('t')));
        assert_eq!(dialog.search_query, "text");

        // Press Enter to finish search
        let _ = dialog.handle_key(make_key(KeyCode::Enter));
        assert!(!dialog.input_focused);

        // Esc closes dialog
        match dialog.handle_key(make_key(KeyCode::Esc)) {
            DialogResult::Cancel => {}
            _ => panic!("Expected DialogResult::Cancel on Esc"),
        }
    }

    #[test]
    fn test_plugin_manager_dialog_update_detection() {
        let i18n = zee_core::I18n::load("en");
        let pm = zee_core::plugin::PluginManager::new();
        let mut dialog = PluginManagerDialog::new(&pm, None, &i18n);

        // Inject simulated installed manifest (v0.1.0) and registry plugin (v20261025.1)
        dialog.manifests = vec![zee_core::plugin::PluginManifest {
            id: "git-easy".to_string(),
            name: "Git Easy".to_string(),
            version: "0.1.0".to_string(),
            plugin_type: zee_core::plugin::PluginType::Lua,
            entry: Some("init.lua".to_string()),
            author: Some("hiroshi".to_string()),
            description: Some("Test".to_string()),
            homepage: None,
            languages: vec!["*".to_string()],
            capabilities: Default::default(),
            ..Default::default()
        }];

        dialog.registry_plugins = vec![zee_core::plugin::RegistryPlugin {
            id: "git-easy".to_string(),
            name: "Git Easy".to_string(),
            version: "20261025.1".to_string(),
            plugin_type: zee_core::plugin::PluginType::Lua,
            entry: Some("init.lua".to_string()),
            author: Some("hiroshi".to_string()),
            description: Some("Test".to_string()),
            homepage: None,
            repository: None,
            download_url: Some("https://example.com/git-easy".to_string()),
            languages: vec!["*".to_string()],
            capabilities: Default::default(),
            ..Default::default()
        }];

        dialog.active_tab = 1; // Registry tab
        dialog.selected_idx = 0;

        let theme = zee_core::theme::Theme::load_all().into_iter().next().unwrap();
        let mut renderer = Renderer::new(80, 22);
        dialog.render(&mut renderer, &theme, 0, 0, 80, 22);

        // Render check: row should contain "Update" badge
        let mut found_update_badge = false;
        for y in 0..22 {
            let row_str: String = (0..80).map(|x| renderer.get_cell(x, y).ch).collect();
            if row_str.contains("Update") {
                found_update_badge = true;
                break;
            }
        }
        assert!(found_update_badge, "Registry view must display Update badge for older installed plugin");
    }

    #[test]
    fn test_update_dialog_available_with_and_without_asset() {
        let i18n = zee_core::I18n::load("en");
        let mut dialog = UpdateDialog::new_without_check(&i18n);

        // 1. With downloadable asset_url
        let avail_with_asset = UpdateState::Available {
            latest_version: "0.2.6".to_string(),
            asset_url: Some("https://example.com/zee-cli-v0.2.6-linux-x64.zip".to_string()),
            html_url: "https://example.com/releases/v0.2.6".to_string(),
        };
        *dialog.state.lock().unwrap() = avail_with_asset.clone();
        let btns = dialog.get_buttons(&avail_with_asset);
        assert_eq!(btns.len(), 3);
        assert_eq!(btns[0], dialog.i18n_update_now);
        assert_eq!(btns[1], dialog.i18n_cancel);
        assert_eq!(btns[2], dialog.i18n_open_url);

        // Test button navigation wrapping (Tab and Left)
        *dialog.selected_btn.lock().unwrap() = 0;
        let _ = dialog.handle_key(make_key(KeyCode::Tab));
        assert_eq!(*dialog.selected_btn.lock().unwrap(), 1);
        let _ = dialog.handle_key(make_key(KeyCode::Left));
        assert_eq!(*dialog.selected_btn.lock().unwrap(), 0);

        // Cancel on index 1
        *dialog.selected_btn.lock().unwrap() = 1;
        match dialog.handle_key(make_key(KeyCode::Enter)) {
            DialogResult::Cancel => {}
            _ => panic!("Expected DialogResult::Cancel on Cancel button"),
        }

        // 2. Without downloadable asset_url (manual release page notice)
        let avail_no_asset = UpdateState::Available {
            latest_version: "0.2.6".to_string(),
            asset_url: None,
            html_url: "https://example.com/releases/v0.2.6".to_string(),
        };
        *dialog.state.lock().unwrap() = avail_no_asset.clone();
        let btns_no_asset = dialog.get_buttons(&avail_no_asset);
        assert_eq!(btns_no_asset.len(), 2);
        assert_eq!(btns_no_asset[0], dialog.i18n_open_url);
        assert_eq!(btns_no_asset[1], dialog.i18n_cancel);

        // Index 0 does NOT trigger Downloading state
        *dialog.selected_btn.lock().unwrap() = 0;
        let res = dialog.handle_key(make_key(KeyCode::Enter));
        assert!(matches!(res, DialogResult::Pending));
        let cur_state = dialog.state.lock().unwrap().clone();
        assert!(matches!(cur_state, UpdateState::Available { asset_url: None, .. }));

        // Index 1 cancels
        *dialog.selected_btn.lock().unwrap() = 1;
        let res = dialog.handle_key(make_key(KeyCode::Enter));
        assert!(matches!(res, DialogResult::Cancel));

        // 3. Success state
        let success_state = UpdateState::Success;
        *dialog.state.lock().unwrap() = success_state.clone();
        let btns_success = dialog.get_buttons(&success_state);
        assert_eq!(btns_success.len(), 1);
        assert_eq!(btns_success[0], dialog.i18n_restart);
        *dialog.selected_btn.lock().unwrap() = 0;
        let res = dialog.handle_key(make_key(KeyCode::Enter));
        assert!(matches!(res, DialogResult::Ok(Action::RestartAndUpdate)));
    }

    #[test]
    fn test_about_dialog_content_and_license() {
        let i18n = zee_core::I18n::load("en");
        let d = AboutDialog::new(&i18n);
        let (w, h) = d.dimensions();
        let mut renderer = crate::renderer::Renderer::new(w + 10, h + 10);
        let theme = zee_core::theme::Theme::default();
        d.render(&mut renderer, &theme, 2, 2, w, h);

        let mut rendered_lines = Vec::new();
        for y in 2..2 + h {
            let mut line = String::new();
            for x in 2..2 + w {
                line.push(renderer.get_cell(x, y).ch);
            }
            rendered_lines.push(line);
        }
        let full_text = rendered_lines.join("\n");

        assert!(
            full_text.contains("Apache-2.0"),
            "About dialog must display Apache-2.0 license. Rendered:\n{}",
            full_text
        );
        assert!(
            !full_text.contains("MIT"),
            "About dialog must NOT display MIT license. Rendered:\n{}",
            full_text
        );
        assert!(
            full_text.contains("CLI editor"),
            "About dialog must display 'CLI editor' instead of 'TUI editor'. Rendered:\n{}",
            full_text
        );
        assert!(
            !full_text.contains("TUI editor"),
            "About dialog must NOT display 'TUI editor'. Rendered:\n{}",
            full_text
        );
    }

    #[test]
    fn test_tui_dialogs_pass1_fixes_regression() {
        let i18n_en = zee_core::I18n::load("en");
        let i18n_ja = zee_core::I18n::load("ja");
        let theme = zee_core::theme::Theme::default();

        // 1. SaveAsDialog with bare relative filename must NOT set empty current_dir
        let save_dlg = SaveAsDialog::new(Some(&PathBuf::from("zee-config.zip")), None, zee_core::Encoding::Utf8, &i18n_en);
        assert!(!save_dlg.browser.current_dir.as_os_str().is_empty());
        assert!(save_dlg.browser.current_dir.is_absolute());

        // 2. FileBrowser: Enter on empty input must NOT fall through; Ctrl+A must NOT insert 'a'
        let mut save_dlg = save_dlg;
        save_dlg.browser.input_text.clear();
        save_dlg.browser.input_focused = true;
        assert!(matches!(save_dlg.handle_key(make_key(KeyCode::Enter)), DialogResult::Pending));
        let _ = save_dlg.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert!(save_dlg.browser.input_text.is_empty());

        // 3. MessageDialog with empty buttons must not panic on Enter
        let mut empty_msg = MessageDialog::new("T".to_string(), "M".to_string(), vec![]);
        assert!(matches!(empty_msg.handle_key(make_key(KeyCode::Enter)), DialogResult::Cancel));

        // 4. UpdateDialog Japanese mouse hitbox: clicking Cancel must return Cancel, not trigger download
        let mut upd = UpdateDialog::new_without_check(&i18n_ja);
        *upd.state.lock().unwrap() = UpdateState::Available {
            latest_version: "9.9.9".to_string(),
            asset_url: Some("https://example.com/a.zip".to_string()),
            html_url: "https://example.com".to_string(),
        };
        let (uw, uh) = upd.dimensions();
        let state_snap = upd.state.lock().unwrap().clone();
        let btns = upd.get_buttons(&state_snap);
        let w0: u16 = btns[0].chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4;
        let w1: u16 = btns[1].chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4;
        let w2: u16 = btns[2].chars().map(|c| c.width().unwrap_or(0) as u16).sum::<u16>() + 4;
        let total = w0 + w1 + w2 + 4;
        let cancel_x = (uw.saturating_sub(total)) / 2 + w0 + 2 + 1;
        let click_cancel = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: cancel_x,
            row: uh - 2,
            modifiers: KeyModifiers::NONE,
        };
        assert!(matches!(upd.handle_mouse(click_cancel, 0, 0, uw, uh), DialogResult::Cancel));

        // 5. SettingsDialog scroll wheel wraps at Self::BUTTON_ROW (12), not 10
        let mut settings = SettingsDialog::new(
            zee_core::Config::default(),
            &[theme.clone()],
            &i18n_en,
        );
        settings.selected_row = 0;
        let scroll_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        let _ = settings.handle_mouse(scroll_up, 0, 0, 70, 20);
        assert_eq!(settings.selected_row, SettingsDialog::BUTTON_ROW);

        // 6. GoogleDriveDialog accepts Shift+Char uppercase in setup & allows 'c' in search
        let mut gd = GoogleDriveDialog::new(&i18n_ja);
        gd.show_setup = true;
        gd.setup_active_field = 1;
        gd.client_secret_input.clear();
        let _ = gd.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        let _ = gd.handle_key(KeyEvent::new(KeyCode::Char('_'), KeyModifiers::SHIFT));
        assert_eq!(gd.client_secret_input, "G_");

        // Switch to file list view with a dummy item and type 'c' -> appends to search_query without jumping to setup
        gd.show_setup = false;
        gd.is_loading = true; // avoid spawning real HTTP thread during test
        gd.items.push(zee_core::gdrive::GDriveItem {
            id: "1".to_string(),
            name: "config.toml".to_string(),
            mime_type: "text/plain".to_string(),
            size: Some(42),
            modified_time: None,
            is_folder: false,
        });
        let _ = gd.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let _ = gd.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT));
        assert!(!gd.show_setup);
        assert_eq!(gd.search_query, "cA");
        assert!(gd.pending_refetch);

        // Tiny terminal size rendering must not panic for any dialog
        let mut tiny_r = crate::renderer::Renderer::new(10, 5);
        gd.render(&mut tiny_r, &theme, 0, 0, 10, 5);
        save_dlg.render(&mut tiny_r, &theme, 0, 0, 10, 5);
        upd.render(&mut tiny_r, &theme, 0, 0, 10, 5);
    }

    #[test]
    fn test_tui_dialogs_pass4_poll_registries_openfolder_tab_and_home_nav() {
        let i18n = zee_core::I18n::load("en");

        // 1. GoogleDriveDialog::poll() processes background ListDone and DownloadDone without input
        let mut gd = GoogleDriveDialog::new(&i18n);
        gd.show_setup = false;
        gd.is_loading = true;
        gd.tx
            .send(GDriveMsg::ListDone(Ok(vec![zee_core::gdrive::GDriveItem {
                id: "id1".to_string(),
                name: "notes.md".to_string(),
                mime_type: "text/markdown".to_string(),
                size: Some(128),
                modified_time: None,
                is_folder: false,
            }])))
            .unwrap();
        assert!(matches!(gd.poll(), None));
        assert!(!gd.is_loading);
        assert_eq!(gd.items.len(), 1);
        assert_eq!(gd.items[0].name, "notes.md");

        let dl_path = PathBuf::from("/tmp/gdrive_notes.md");
        gd.tx.send(GDriveMsg::DownloadDone(Ok(dl_path.clone()))).unwrap();
        match gd.poll() {
            Some(DialogResult::Ok(Action::ConfirmPath(p))) => assert_eq!(p, dl_path),
            _ => panic!("Expected ConfirmPath from GoogleDriveDialog::poll()"),
        }

        // 2. PluginManagerDialog preserves custom configured plugin_registries (never drops them to None)
        let custom_regs = vec!["https://example.invalid/custom/index.json".to_string()];
        let pm = zee_core::plugin::PluginManager::empty();
        let pm_dlg = PluginManagerDialog::new(&pm, Some(&custom_regs), &i18n);
        assert_eq!(pm_dlg.registries, custom_regs);

        // 3. OpenFolderDialog Tab cycles cleanly back to browser without getting trapped
        let mut ofd = OpenFolderDialog::new(None, &i18n);
        ofd.browser.input_focused = false;
        let _ = ofd.handle_key(make_key(KeyCode::Tab));
        assert!(ofd.browser.input_focused || ofd.selected_open_btn);
        let mut saw_browser_again = false;
        for _ in 0..4 {
            let _ = ofd.handle_key(make_key(KeyCode::Tab));
            if !ofd.browser.input_focused && !ofd.selected_open_btn {
                saw_browser_again = true;
                break;
            }
        }
        assert!(saw_browser_again, "OpenFolderDialog Tab must cycle cleanly without focus trap");

        // 4. FileBrowser '~' quick-nav button navigates to user_root_dir() (cross-platform)
        let mut fb = FileBrowser::new(PathBuf::from("/"));
        // navs = ["..", "/", "~", "Docs", "Downloads"] at row y + 3
        // nx starts at x+2: ".." (len 4 + 1 = 5), "/" (len 3 + 1 = 4) -> "~" starts at x + 2 + 9 = 11
        let click_tilde = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 3,
            modifiers: KeyModifiers::NONE,
        };
        let _ = fb.handle_mouse(click_tilde, 0, 0, 70, 20);
        assert_eq!(fb.current_dir, zee_core::file_tree::user_root_dir());
    }
}


