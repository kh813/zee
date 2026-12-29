use std::io::{self, Stdout, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind},
    execute,
    style::Color,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use anyhow::Result;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use crate::renderer::{Renderer, Cell};
use crate::layout::Layout;
use crate::clipboard;
use crate::widgets::menu::{Menu, MenuItem};
use crate::widgets::find_panel::PanelField;
use crate::widgets::dialog::{self, Dialog, DialogResult};
use zee_core::{Action, Config, I18n, Encoding, LineEnding, buffer::Editor};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Editor,
    Menu,
    Panel,
    Dialog,
    Sidebar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingOp {
    None,
    Open,
    SaveAs,
    SaveAsThenClose,
    SaveAsThenExit,
    Exit,
    Close,
    Reload,
    NewFile,
    NewFolder,
    Rename,
    Delete,
    OpenFolder,
    ImportConfig,
    ExportConfig,
    ExportAll,
}

pub struct App {
    pub focus: Focus,
    pub running: bool,
    pub width: u16,
    pub height: u16,
    pub renderer: Renderer,
    pub layout: Layout,
    pub last_click_time: Instant,
    pub last_click_pos: (u16, u16),
    pub click_count: u8,
    
    pub config: Config,
    pub i18n: I18n,
    pub menus: Vec<Menu>,
    pub active_menu: Option<usize>,
    pub selected_item: usize,
    pub submenu_stack: Vec<(usize, usize)>, // (menu_idx, item_idx)
    pub dropdown_rects: Vec<(u16, u16, u16, u16, usize, usize)>, // x, y, w, h, depth, item_idx
    pub current_dialog: Option<Box<dyn Dialog>>,
    pub pending_op: PendingOp,
    pub target_encoding: Option<Encoding>,
    #[allow(dead_code)]
    pub target_line_ending: Option<LineEnding>,
    pub target_path: Option<PathBuf>,
    #[allow(dead_code)]
    pub drag_start: Option<usize>,
    
    pub buffers: Vec<Editor>,
    pub active_buffer: usize,

    pub theme: zee_core::theme::Theme,
    pub themes: Vec<zee_core::theme::Theme>,
    pub syntax_defs: Vec<zee_core::syntax::SyntaxDefinition>,
    pub templates: Vec<zee_core::template::Template>,
    pub plugin_manifests: Vec<zee_core::plugin::PluginManifest>,

    pub find_panel: crate::widgets::find_panel::FindPanel,
    pub sidebar: crate::widgets::sidebar::Sidebar,
    pub vi_cmd: String,
    pub is_vi_cmd_mode: bool,
    pub vi_message: Option<(String, bool)>,
    pub pending_g: bool,
    pub pending_d: bool,
    pub pending_y: bool,
    pub pending_c: bool,
    pub pending_text_obj: Option<bool>, // Some(true) = inner, Some(false) = around
    pub pending_r: bool,
    pub pending_f: bool,
    pub pending_capital_f: bool,
    pub pending_t: bool,
    pub pending_capital_t: bool,
    pub pending_m: bool,
    pub pending_single_quote: bool,
    pub pending_backtick: bool,
    pub count: usize,
    pub pending_op_count: usize,
    pub adaptive_ime_active: bool,
    pub needs_clear: bool,
    pub cursor_screen_pos: Option<(u16, u16)>,
    pub available_update: Option<String>,
    pub update_rx: std::sync::mpsc::Receiver<String>,
    pub pending_chord: Option<char>,
}

/// Lexically normalize `.` and `..` path components without resolving symlinks
/// or introducing Windows verbatim `\\?\` prefixes (unlike `std::fs::canonicalize`).
fn normalize_path_components(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match normalized.components().last() {
                Some(Component::Normal(_)) => {
                    normalized.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => normalized.push(component.as_os_str()),
            },
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

/// Resolve the initial sidebar file-tree root directory for the CLI/TUI frontend.
///
/// Priority:
/// 1. Explicit directory argument passed on the CLI (`explicit_root`).
///    Relative paths (such as `.` or `./src`) are joined against `current_dir`
///    and lexically normalized so the root node displays the actual folder name
///    instead of `.` while preserving symlinks and non-verbatim Windows paths.
/// 2. The process's current working directory (`current_dir`) at launch, when it
///    is available and points to an existing directory.
/// 3. Fallback to `zee_core::file_tree::user_root_dir()` if the working directory
///    cannot be determined (e.g., deleted cwd).
fn resolve_initial_sidebar_root(
    explicit_root: Option<PathBuf>,
    current_dir: Option<PathBuf>,
) -> PathBuf {
    if let Some(root) = explicit_root {
        let joined = if root.is_relative() {
            match &current_dir {
                Some(cwd) => cwd.join(&root),
                None => root,
            }
        } else {
            root
        };
        return normalize_path_components(&joined);
    }

    current_dir
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(zee_core::file_tree::user_root_dir)
}

impl App {
    #[allow(dead_code)]
    pub fn new(paths: Vec<PathBuf>) -> Result<Self> {
        let targets = paths.into_iter().map(|path| zee_core::cli::FileTarget {
            path,
            line: None,
            col: None,
        }).collect();
        Self::with_targets(targets)
    }

    pub fn with_targets(targets: Vec<zee_core::cli::FileTarget>) -> Result<Self> {
        let (width, height) = terminal::size().unwrap_or((80, 24));
        
        let config = Config::load();
        let i18n = I18n::load(&config.language);

        let themes = zee_core::theme::Theme::load_all();
        let syntax_defs = zee_core::syntax::SyntaxDefinition::load_all();
        let theme = zee_core::theme::Theme::find_by_name(&config.theme)
            .unwrap_or_else(|| themes.first().cloned().unwrap_or_default());

        let mut buffers = Vec::new();
        let mut errors = Vec::new();
        let mut root_dir = None;
        let mut recent = zee_core::recent::RecentFiles::load();

        if targets.is_empty() {
            buffers.push(Editor::new());
        } else {
            for target in targets {
                if target.path.is_dir() {
                    if root_dir.is_none() {
                        root_dir = Some(target.path.clone());
                    }
                    continue;
                }
                match Editor::from_file(&target.path) {
                    Ok(mut editor) => {
                        // Detect syntax
                        let ext = target.path.extension().and_then(|e| e.to_str());
                        if let Some(ext) = ext {
                            if let Some(def) = syntax_defs.iter().find(|s| s.meta.extensions.iter().any(|e| e == ext)) {
                                if let Ok(highlighter) = zee_core::syntax::SyntaxHighlighter::new(def.clone()) {
                                    editor.update_syntax(Some(highlighter));
                                }
                            }
                        }
                        if let Some(line) = target.line {
                            let line_idx = line.saturating_sub(1);
                            let col_idx = target.col.unwrap_or(1).saturating_sub(1);
                            if line_idx < editor.line_count() {
                                let line_start = editor.rope.line_to_char(line_idx);
                                let line_slice = editor.rope.line(line_idx);
                                let col = col_idx.min(line_slice.len_chars().saturating_sub(1));
                                editor.cursor = line_start + col;
                                editor.selection = None;
                                editor.selection_anchor = None;
                            }
                        }
                        recent.add(&target.path);
                        buffers.push(editor);
                    }
                    Err(e) => {
                        let (_title, msg) = zee_core::buffer::format_open_file_error(&e, &target.path, &i18n);
                        errors.push(msg);
                    }
                }
            }
        }

        if buffers.is_empty() {
            buffers.push(Editor::new());
        }

        for b in buffers.iter_mut() {
            b.vi_mode = if config.vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
        }

        let active_buffer = 0;
        let templates = zee_core::template::Template::load_all();
        let plugin_manifests = Vec::new();
        let menus = Self::build_menus(
            &i18n,
            &config,
            buffers.get(active_buffer),
            &themes,
            &syntax_defs,
            &templates,
            &plugin_manifests,
        );

        let mut layout = Layout::new(width, height);
        layout.recompute(&menus, &buffers, active_buffer, config.line_numbers, config.sidebar, &config.sidebar_position, config.vi_mode, i18n.get("status.no_name"));

        let root_dir = resolve_initial_sidebar_root(root_dir, std::env::current_dir().ok());
        let sidebar = crate::widgets::sidebar::Sidebar::new(root_dir, config.sidebar, config.show_hidden);

        let cached_update = zee_core::selfupdate::get_cached_available_update();
        let (update_tx, update_rx) = std::sync::mpsc::channel();
        let include_prerelease = config.include_prerelease;
        if config.check_for_updates {
            let _ = std::thread::Builder::new()
                .name("zee-update-checker".to_string())
                .stack_size(256 * 1024)
                .spawn(move || {
                    // Wait 3 minutes (180s) after launch before first background check
                    std::thread::sleep(std::time::Duration::from_secs(180));
                    loop {
                        if let Some(ver) = zee_core::selfupdate::check_background_update(zee_core::selfupdate::AppType::Cli, include_prerelease) {
                            let _ = update_tx.send(ver);
                        }
                        std::thread::sleep(std::time::Duration::from_secs(4 * 3600));
                    }
                });
        }

        let mut app = App {
            focus: Focus::Editor,
            running: true,
            width,
            height,
            renderer: Renderer::new(width, height),
            layout,
            last_click_time: Instant::now(),
            last_click_pos: (0, 0),
            click_count: 0,
            
            config,
            i18n,
            menus,
            active_menu: None,
            selected_item: 0,
            submenu_stack: Vec::new(),
            dropdown_rects: Vec::new(),
            current_dialog: None,
            pending_op: PendingOp::None,
            target_encoding: None,
            target_line_ending: None,
            target_path: None,
            drag_start: None,
            
            buffers,
            active_buffer,

            theme,
            themes,
            syntax_defs,
            templates,
            plugin_manifests,

            find_panel: crate::widgets::find_panel::FindPanel::new(),
            sidebar,
            vi_cmd: String::new(),
            is_vi_cmd_mode: false,
            vi_message: None,
            pending_g: false,
            pending_d: false,
            pending_y: false,
            pending_c: false,
            pending_text_obj: None,
            pending_r: false,
            pending_f: false,
            pending_capital_f: false,
            pending_t: false,
            pending_capital_t: false,
            pending_m: false,
            pending_single_quote: false,
            pending_backtick: false,
            count: 0,
            pending_op_count: 0,
            adaptive_ime_active: false,
            needs_clear: false,
            cursor_screen_pos: None,
            available_update: cached_update,
            update_rx,
            pending_chord: None,
        };

        app.update_active_outline();
        app.ensure_cursor_visible();

        if !errors.is_empty() {
            let message = errors.join("\n");
            app.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                app.i18n.get("error").to_string(),
                message,
                vec![(app.i18n.get("dialog.ok").to_string(), dialog::Action::Confirm)],
            )));
            app.focus = Focus::Dialog;
        }

        Ok(app)
    }

    pub fn restore_session(&mut self, session: zee_core::session::UpdateSession) {
        if let Some(root) = session.root_folder {
            self.sidebar.set_root(root);
        }
        self.sidebar.set_visible(session.sidebar_visible);
        self.config.sidebar = session.sidebar_visible;
        self.sidebar.file_tree.restore_expanded_paths(&session.expanded_folders);

        let mut restored_buffers = Vec::new();
        for file_state in session.files {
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
                if let Some(path) = &ed.path {
                    let syntax = self.detect_syntax(path);
                    ed.update_syntax(syntax);
                }
                ed.cursor = file_state.cursor.min(ed.rope.len_chars());
                ed.scroll_row = file_state.scroll_row.min(ed.line_count().saturating_sub(1));
                ed.vi_mode = if self.config.vi_mode {
                    zee_core::ViMode::Normal
                } else {
                    zee_core::ViMode::Insert
                };
                restored_buffers.push(ed);
            }
        }

        if !restored_buffers.is_empty() {
            self.buffers = restored_buffers;
            self.active_buffer = session.active_index.min(self.buffers.len().saturating_sub(1));
            self.recompute_layout();
            self.ensure_cursor_visible();
            self.update_active_outline();
        }
    }

    pub fn is_ime_active(&self) -> bool {
        if zee_core::is_ssh_session() {
            self.adaptive_ime_active
        } else {
            let native = zee_core::is_cjk_ime_active();
            #[cfg(target_os = "macos")]
            {
                native
            }
            #[cfg(target_os = "windows")]
            {
                native
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                native || self.adaptive_ime_active
            }
        }
    }

    fn to_ct_color(&self, c: zee_core::theme::Color) -> crossterm::style::Color {
        if self.theme.meta.name == "Terminal Default" {
            match c {
                zee_core::theme::Color::Rgb(0, 0, 0) | zee_core::theme::Color::Rgb(255, 255, 255) => {
                    return crossterm::style::Color::Reset;
                }
                zee_core::theme::Color::Ansi(i) => {
                    return crossterm::style::Color::AnsiValue(i);
                }
                _ => {}
            }
        }

        // Detect if running under Apple_Terminal (which only supports 256 colors, not 24-bit truecolor)
        let is_apple_terminal = std::env::var("TERM_PROGRAM").map(|p| p == "Apple_Terminal").unwrap_or(false);
        if is_apple_terminal {
            return crossterm::style::Color::AnsiValue(c.to_ansi256());
        }

        match c {
            zee_core::theme::Color::Rgb(r, g, b) => crossterm::style::Color::Rgb { r, g, b },
            zee_core::theme::Color::Ansi(i) => crossterm::style::Color::AnsiValue(i),
        }
    }

    fn is_light_color(c: zee_core::theme::Color) -> bool {
        match c {
            zee_core::theme::Color::Rgb(r, g, b) => {
                (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) > 140_000
            }
            zee_core::theme::Color::Ansi(i) => {
                i == 7 || i == 15 || (248..=255).contains(&i) || (180..=231).contains(&i)
            }
        }
    }

    /// Returns true when the active theme uses a light editor background (e.g. Light,
    /// Catppuccin Latte, Solarized Light) rather than the terminal's own background.
    /// On terminals that ignore OSC 12 (such as macOS Terminal.app or tmux), a dark
    /// terminal profile's light hardware cursor becomes nearly invisible on light themes,
    /// so we render a high-contrast software cursor cell using `theme.editor.cursor`
    /// (matching the GUI) and hide the hardware cursor while keeping `MoveTo` for IME.
    fn uses_software_insert_cursor(&self) -> bool {
        self.theme.meta.name != "Terminal Default"
            && Self::is_light_color(self.theme.editor.background)
    }

    fn get_token_color(&self, token: zee_core::syntax::TokenType) -> Color {
        let theme = &self.theme;
        let color = match token {
            zee_core::syntax::TokenType::Keyword => theme.syntax.keyword,
            zee_core::syntax::TokenType::TypeName => theme.syntax.type_name,
            zee_core::syntax::TokenType::Function => theme.syntax.function,
            zee_core::syntax::TokenType::String => theme.syntax.string,
            zee_core::syntax::TokenType::Number => theme.syntax.number,
            zee_core::syntax::TokenType::Comment => theme.syntax.comment,
            zee_core::syntax::TokenType::Operator => theme.syntax.operator,
            zee_core::syntax::TokenType::Punctuation => theme.syntax.punctuation,
            zee_core::syntax::TokenType::Constant => theme.syntax.constant,
            zee_core::syntax::TokenType::Attribute => theme.syntax.attribute,
            zee_core::syntax::TokenType::Error => theme.syntax.error,
            zee_core::syntax::TokenType::Heading1 => theme.syntax.heading1.or(theme.syntax.type_name).or(theme.syntax.keyword),
            zee_core::syntax::TokenType::Heading2 => theme.syntax.heading2.or(theme.syntax.keyword),
            zee_core::syntax::TokenType::Heading3 => theme.syntax.heading3.or(theme.syntax.operator),
            zee_core::syntax::TokenType::Heading4 => theme.syntax.heading4.or(theme.syntax.constant),
            zee_core::syntax::TokenType::Heading5 => theme.syntax.heading5.or(theme.syntax.string),
            zee_core::syntax::TokenType::Heading6 => theme.syntax.heading6.or(theme.syntax.comment),
            zee_core::syntax::TokenType::InlineCode => theme.syntax.inline_code.or(theme.syntax.string),
            zee_core::syntax::TokenType::CodeBlock => theme.syntax.code_block.or(theme.syntax.keyword),
            zee_core::syntax::TokenType::Bold => theme.syntax.bold,
            zee_core::syntax::TokenType::Link => theme.syntax.link.or(theme.syntax.function),
            zee_core::syntax::TokenType::ListMarker => theme.syntax.list_marker.or(theme.syntax.comment),
        };
        self.to_ct_color(color.unwrap_or(theme.editor.foreground))
    }

    fn detect_syntax(&self, path: &std::path::Path) -> Option<zee_core::syntax::SyntaxHighlighter> {
        let first_line = if let Ok(mut f) = std::fs::File::open(path) {
            use std::io::Read;
            let mut buf = [0u8; 256];
            let n = f.read(&mut buf).unwrap_or(0);
            std::str::from_utf8(&buf[..n]).ok().and_then(|s| s.lines().next().map(|l| l.to_string()))
        } else {
            None
        };
        Editor::detect_syntax_with_content(path, first_line.as_deref())
    }

    fn build_menus(
        i18n: &I18n,
        config: &Config,
        buffer: Option<&Editor>,
        themes: &[zee_core::theme::Theme],
        syntax_defs: &[zee_core::syntax::SyntaxDefinition],
        templates: &[zee_core::template::Template],
        manifests: &[zee_core::plugin::PluginManifest],
    ) -> Vec<Menu> {
        let cur_enc = buffer.map(|b| b.encoding).unwrap_or(Encoding::Utf8);
        let cur_le = buffer.map(|b| b.line_ending).unwrap_or_else(LineEnding::os_default);
        let cur_syntax = buffer.and_then(|b| b.syntax_highlighter.as_ref().map(|h| h.def.meta.name.clone())).unwrap_or_else(|| "Plain Text".to_string());

        let encodings = [(Encoding::Utf8, "UTF-8"),
            (Encoding::Utf8Bom, "UTF-8 with BOM"),
            (Encoding::Utf16Le, "UTF-16 LE"),
            (Encoding::Utf16Be, "UTF-16 BE"),
            (Encoding::ShiftJis, "Shift-JIS"),
            (Encoding::EucJp, "EUC-JP"),
            (Encoding::Iso2022Jp, "ISO-2022-JP"),
            (Encoding::Latin1, "Latin-1 (ISO-8859-1)")];

        let reopen_items = encodings.iter().map(|(enc, label)| {
            MenuItem::Action { label: label.to_string(), action: Action::ReopenWithEncoding(*enc), shortcut: None }
        }).collect();

        let convert_items = encodings.iter().map(|(enc, label)| {
            MenuItem::Toggle { label: label.to_string(), action: Action::ConvertToEncoding(*enc), checked: cur_enc == *enc, is_radio: true }
        }).collect();

        let line_ending_items = vec![
            LineEnding::Lf,
            LineEnding::Crlf,
            LineEnding::Cr,
        ].into_iter().map(|le| {
            MenuItem::Toggle { label: le.menu_label().to_string(), action: Action::SetLineEnding(le), checked: cur_le == le, is_radio: true }
        }).collect();

        let theme_items = themes.iter().map(|t| {
            let id = t.meta.name.to_lowercase().replace(" ", "-");
            MenuItem::Toggle {
                label: t.meta.name.clone(),
                action: Action::SetTheme(id.clone()),
                checked: config.theme == id,
                is_radio: true,
            }
        }).collect();

        let syntax_items = zee_core::syntax::SyntaxDefinition::menu_names_from_defs(syntax_defs)
            .into_iter()
            .map(|name| {
                let checked = cur_syntax.eq_ignore_ascii_case(&name);
                MenuItem::Toggle {
                    label: name.clone(),
                    action: Action::SetSyntax(name),
                    checked,
                    is_radio: true,
                }
            })
            .collect();

        let language_items = zee_core::i18n::I18n::all_available_languages().into_iter().map(|lang| {
            let is_current = if lang.id == "auto" {
                config.language == "auto" || config.language.is_empty()
            } else {
                config.language == lang.id
            };
            let label = if lang.id == "auto" {
                i18n.get("dialog.settings.language_auto").to_string()
            } else {
                lang.name
            };
            MenuItem::Toggle {
                label,
                action: Action::SetLanguage(lang.id),
                checked: is_current,
                is_radio: true,
            }
        }).collect();

        let mut template_items = Vec::new();
        for tpl in templates {
            template_items.push(MenuItem::Action {
                label: tpl.name.clone(),
                action: Action::NewFromTemplate(tpl.id.clone()),
                shortcut: None,
            });
        }
        template_items.push(MenuItem::Separator);
        template_items.push(MenuItem::Action {
            label: i18n.get("menu.file.open_templates_folder").to_string(),
            action: Action::OpenTemplatesFolder,
            shortcut: None,
        });

        let recent = zee_core::recent::RecentFiles::load();
        let mut file_items = vec![
            MenuItem::Action { label: i18n.get("menu.file.new").to_string(), action: Action::New, shortcut: Some("Ctrl+T".to_string()) },
            MenuItem::Submenu {
                label: i18n.get("menu.file.new_from_template").to_string(),
                menu: Menu::new("Templates", template_items),
            },
            MenuItem::Action { label: i18n.get("menu.file.open").to_string(), action: Action::Open, shortcut: Some("Ctrl+O".to_string()) },
            MenuItem::Action { label: i18n.get("menu.file.open_folder").to_string(), action: Action::OpenFolder, shortcut: Some("Ctrl+K O".to_string()) },
            MenuItem::Action { label: i18n.get("menu.file.fuzzy_finder").to_string(), action: Action::FuzzyFinder, shortcut: Some("Ctrl+P".to_string()) },
            MenuItem::Action { label: i18n.get("menu.file.open_gdrive").to_string(), action: Action::OpenGoogleDrive, shortcut: None },
            MenuItem::Separator,
            MenuItem::Action { label: i18n.get("menu.file.reload").to_string(), action: Action::ReloadFile, shortcut: Some("Ctrl+K R".to_string()) },
            MenuItem::Separator,
        ];

        let mut recent_items = Vec::new();
        if recent.files.is_empty() {
            recent_items.push(MenuItem::Action { label: i18n.get("menu.file.no_recent").to_string(), action: Action::NoOp, shortcut: None });
        } else {
            for p in &recent.files {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned());
                recent_items.push(MenuItem::Action {
                    label: name,
                    action: Action::OpenRecent(p.clone()),
                    shortcut: None,
                });
            }
            recent_items.push(MenuItem::Separator);
            recent_items.push(MenuItem::Action { label: i18n.get("menu.file.clear_recent").to_string(), action: Action::ClearRecent, shortcut: None });
        }
        file_items.push(MenuItem::Submenu {
            label: i18n.get("menu.file.open_recent").to_string(),
            menu: Menu::new("Recent", recent_items),
        });
        file_items.push(MenuItem::Separator);
        file_items.push(MenuItem::Action { label: i18n.get("menu.file.save").to_string(), action: Action::Save, shortcut: Some("Ctrl+S".to_string()) });
        file_items.push(MenuItem::Action { label: i18n.get("menu.file.save_as").to_string(), action: Action::SaveAs, shortcut: Some("Ctrl+K S".to_string()) });
        file_items.push(MenuItem::Separator);
        file_items.push(MenuItem::Action {
            label: i18n.get("menu.file.export_config").to_string(),
            action: Action::ExportConfig,
            shortcut: None,
        });
        file_items.push(MenuItem::Action {
            label: i18n.get("menu.file.import_config").to_string(),
            action: Action::ImportConfig,
            shortcut: None,
        });
        file_items.push(MenuItem::Separator);
        file_items.push(MenuItem::Action { label: i18n.get("menu.app.preferences").to_string(), action: Action::OpenSettings, shortcut: Some("Ctrl+,".to_string()) });
        file_items.push(MenuItem::Separator);
        file_items.push(MenuItem::Action { label: i18n.get("menu.file.close").to_string(), action: Action::Close, shortcut: Some("Ctrl+W".to_string()) });
        file_items.push(MenuItem::Separator);
        file_items.push(MenuItem::Action { label: i18n.get("menu.file.exit").to_string(), action: Action::Exit, shortcut: Some("Ctrl+Q".to_string()) });

        let mut plugin_items = Vec::new();
        if manifests.is_empty() {
            plugin_items.push(MenuItem::Action {
                label: i18n.get("menu.plugins.no_plugins").to_string(),
                action: Action::NoOp,
                shortcut: None,
            });
        } else {
            for manifest in manifests {
                if manifest.capabilities.commands.is_empty() {
                    plugin_items.push(MenuItem::Action {
                        label: format!("✓ {}", manifest.name),
                        action: Action::NoOp,
                        shortcut: None,
                    });
                } else {
                    let mut cmd_items = Vec::new();
                    for cmd in &manifest.capabilities.commands {
                        cmd_items.push(MenuItem::Action {
                            label: cmd.clone(),
                            action: Action::PluginCommand(cmd.clone()),
                            shortcut: None,
                        });
                    }
                    plugin_items.push(MenuItem::Submenu {
                        label: manifest.name.clone(),
                        menu: Menu::new(&manifest.name, cmd_items),
                    });
                }
            }
        }
        plugin_items.push(MenuItem::Separator);
        plugin_items.push(MenuItem::Action {
            label: i18n.get("menu.plugins.manage").to_string(),
            action: Action::ManagePlugins,
            shortcut: None,
        });
        plugin_items.push(MenuItem::Action {
            label: i18n.get("menu.plugins.open_folder").to_string(),
            action: Action::OpenPluginsFolder,
            shortcut: None,
        });

        vec![
            Menu::new(i18n.get("menu.file"), file_items),
            Menu::new(i18n.get("menu.edit"), vec![
                MenuItem::Action { label: i18n.get("menu.edit.undo").to_string(), action: Action::Undo, shortcut: Some("Ctrl+Z".to_string()) },
                MenuItem::Action { label: i18n.get("menu.edit.redo").to_string(), action: Action::Redo, shortcut: Some("Ctrl+Y".to_string()) },
                MenuItem::Separator,
                MenuItem::Action { label: i18n.get("menu.edit.cut").to_string(), action: Action::Cut, shortcut: Some("Ctrl+X".to_string()) },
                MenuItem::Action { label: i18n.get("menu.edit.copy").to_string(), action: Action::Copy, shortcut: Some("Ctrl+C".to_string()) },
                MenuItem::Action { label: i18n.get("menu.edit.paste").to_string(), action: Action::Paste, shortcut: Some("Ctrl+V".to_string()) },
                MenuItem::Separator,
                MenuItem::Action { label: i18n.get("menu.edit.find").to_string(), action: Action::Find, shortcut: Some("Ctrl+F".to_string()) },
                MenuItem::Action { label: i18n.get("menu.edit.find_next").to_string(), action: Action::FindNext, shortcut: Some("Enter / F3".to_string()) },
                MenuItem::Action { label: i18n.get("menu.edit.find_prev").to_string(), action: Action::FindPrev, shortcut: Some("Shift+Enter / Alt+Enter".to_string()) },
                MenuItem::Action { label: i18n.get("menu.edit.replace").to_string(), action: Action::Replace, shortcut: Some("Ctrl+R".to_string()) },
                MenuItem::Action { label: i18n.get("menu.edit.project_search").to_string(), action: Action::ProjectSearch, shortcut: Some("Ctrl+K F".to_string()) },
                MenuItem::Separator,
                MenuItem::Action { label: i18n.get("menu.edit.select_all").to_string(), action: Action::SelectAll, shortcut: Some("Ctrl+A".to_string()) },
                MenuItem::Action { label: i18n.get("menu.edit.toggle_comment").to_string(), action: Action::ToggleComment, shortcut: Some("Ctrl+/".to_string()) },
                MenuItem::Separator,
                MenuItem::Action { label: i18n.get("menu.edit.format_document").to_string(), action: Action::FormatDocument, shortcut: None },
                MenuItem::Action { label: i18n.get("menu.edit.sort_lines").to_string(), action: Action::SortLines, shortcut: None },
                MenuItem::Separator,
                MenuItem::Action { label: i18n.get("menu.edit.convert_tabs_to_spaces").to_string(), action: Action::ConvertTabsToSpaces, shortcut: None },
                MenuItem::Action { label: i18n.get("menu.edit.convert_spaces_to_tabs").to_string(), action: Action::ConvertSpacesToTabs, shortcut: None },
            ]),
            Menu::new(i18n.get("menu.view"), vec![
                MenuItem::Action { label: i18n.get("menu.view.go_to_line").to_string(), action: Action::GoToLine, shortcut: Some("Ctrl+G".to_string()) },
                MenuItem::Separator,
                MenuItem::Toggle { label: format!("{} (Ctrl+B)", i18n.get("menu.view.sidebar")), action: Action::ToggleSidebar, checked: config.sidebar, is_radio: false },
                MenuItem::Action { label: i18n.get("menu.view.files").to_string(), action: Action::ToggleFiles, shortcut: Some("Alt+1".to_string()) },
                MenuItem::Action { label: i18n.get("menu.view.outline").to_string(), action: Action::ToggleOutline, shortcut: Some("Alt+2".to_string()) },
                MenuItem::Action { label: i18n.get("menu.view.refresh_files").to_string(), action: Action::RefreshFileTree, shortcut: Some("F5".to_string()) },
                MenuItem::Separator,
                MenuItem::Toggle { label: i18n.get("menu.view.line_numbers").to_string(), action: Action::ToggleLineNumbers, checked: config.line_numbers, is_radio: false },
                MenuItem::Toggle { label: i18n.get("menu.view.word_wrap").to_string(), action: Action::ToggleWordWrap, checked: config.word_wrap, is_radio: false },
                MenuItem::Toggle { label: format!("{} (Ctrl+E)", i18n.get("menu.view.vi_mode")), action: Action::ToggleViMode, checked: config.vi_mode, is_radio: false },
                MenuItem::Separator,
                MenuItem::Submenu { label: i18n.get("menu.view.encoding").to_string(), menu: Menu::new(i18n.get("menu.view.encoding"), vec![
                    MenuItem::Submenu { label: i18n.get("menu.view.reopen_with_encoding").to_string(), menu: Menu::new(i18n.get("menu.view.reopen_with_encoding"), reopen_items)},
                    MenuItem::Submenu { label: i18n.get("menu.view.convert_to_encoding").to_string(), menu: Menu::new(i18n.get("menu.view.convert_to_encoding"), convert_items)},
                ])},
                MenuItem::Submenu { label: i18n.get("menu.view.line_ending").to_string(), menu: Menu::new(i18n.get("menu.view.line_ending"), line_ending_items)},
                MenuItem::Separator,
                MenuItem::Submenu { label: i18n.get("menu.view.theme").to_string(), menu: Menu::new(i18n.get("menu.view.theme"), theme_items)},
                MenuItem::Submenu { label: i18n.get("menu.view.syntax").to_string(), menu: Menu::new(i18n.get("menu.view.syntax"), syntax_items)},
                MenuItem::Submenu { label: i18n.get("menu.view.language").to_string(), menu: Menu::new(i18n.get("menu.view.language"), language_items)},
            ]),
            Menu::new(i18n.get("menu.plugins"), plugin_items),
            Menu::new(i18n.get("menu.help"), vec![
                MenuItem::Action { label: i18n.get("menu.help.about").to_string(), action: Action::About, shortcut: Some("Ctrl+H".to_string()) },
                MenuItem::Action { label: i18n.get("menu.help.check_for_updates").to_string(), action: Action::CheckForUpdates, shortcut: None },
            ]),
        ]
    }

    pub fn refresh_menus(&mut self) {
        self.menus = Self::build_menus(
            &self.i18n,
            &self.config,
            self.buffers.get(self.active_buffer),
            &self.themes,
            &self.syntax_defs,
            &self.templates,
            &self.plugin_manifests,
        );
    }

    pub fn reload_plugins(&mut self) {
        self.sidebar.reload_plugins();
        self.plugin_manifests = self.sidebar.plugin_manager.all_manifests();
        self.refresh_menus();
    }

    pub fn recompute_layout(&mut self) {
        self.layout.width = self.width;
        self.layout.height = self.height;
        self.layout.recompute(
            &self.menus,
            &self.buffers,
            self.active_buffer,
            self.config.line_numbers,
            self.sidebar.visible,
            &self.config.sidebar_position,
            self.config.vi_mode,
            self.i18n.get("status.no_name"),
        );
    }


    pub fn update_active_outline(&mut self) {
        if let Some(buffer) = self.buffers.get(self.active_buffer) {
            let content = buffer.rope.to_string();
            let lang = buffer.path.as_ref()
                .and_then(|p| p.extension())
                .and_then(|e| e.to_str())
                .unwrap_or("markdown");
            self.sidebar.update_outline(&content, lang);
        }
    }

    pub fn apply_plugin_transform(&mut self, cmd: &str) {
        self.sidebar.ensure_plugins_loaded();
        let (has_selection, range, text_to_transform) = if let Some(buffer) = self.buffers.get(self.active_buffer) {
            if buffer.read_only {
                return;
            }
            let total_chars = buffer.rope.len_chars();
            if let Some(range) = buffer.selection.clone() {
                let start = range.start.min(range.end).min(total_chars);
                let end = range.start.max(range.end).min(total_chars);
                if start < end {
                    (true, start..end, buffer.rope.slice(start..end).to_string())
                } else {
                    (false, 0..0, buffer.rope.to_string())
                }
            } else {
                (false, 0..0, buffer.rope.to_string())
            }
        } else {
            return;
        };

        let transformed = match self.sidebar.plugin_manager.transform_text(cmd, &text_to_transform) {
            Some(t) => t,
            None => return,
        };

        let is_insertion_cmd = cmd.starts_with("lorem_") || cmd == "generate_toc";
        if !is_insertion_cmd && transformed == text_to_transform {
            return;
        }

        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
            if buffer.read_only {
                return;
            }
            if has_selection {
                let transformed_chars = transformed.chars().count();
                buffer.with_undo_group(|b| {
                    b.delete(range.clone());
                    b.insert(range.start, &transformed);
                });
                buffer.cursor = (range.start + transformed_chars).min(buffer.rope.len_chars());
                buffer.selection = Some(range.start..buffer.cursor);
            } else if is_insertion_cmd {
                if !transformed.is_empty() {
                    let insert_pos = buffer.cursor.min(buffer.rope.len_chars());
                    let transformed_chars = transformed.chars().count();
                    buffer.insert(insert_pos, &transformed);
                    buffer.cursor = (insert_pos + transformed_chars).min(buffer.rope.len_chars());
                    buffer.selection = None;
                }
            } else {
                buffer.with_undo_group(|b| {
                    let len = b.rope.len_chars();
                    b.delete(0..len);
                    b.insert(0, &transformed);
                });
                buffer.cursor = buffer.cursor.min(buffer.rope.len_chars());
            }
        }
        self.ensure_cursor_visible();
        self.update_active_outline();
    }

    fn new_editor(&self) -> Editor {
        let mut editor = Editor::new();
        editor.vi_mode = if self.config.vi_mode {
            zee_core::ViMode::Normal
        } else {
            zee_core::ViMode::Insert
        };
        editor
    }

    fn editor_from_file(&self, path: impl AsRef<Path>) -> Result<Editor> {
        let mut editor = Editor::from_file(path)?;
        editor.vi_mode = if self.config.vi_mode {
            zee_core::ViMode::Normal
        } else {
            zee_core::ViMode::Insert
        };
        Ok(editor)
    }

    pub fn add_buffer(&mut self, mut editor: Editor) {
        editor.vi_mode = if self.config.vi_mode {
            zee_core::ViMode::Normal
        } else {
            zee_core::ViMode::Insert
        };
        if let Some(path) = &editor.path {
            let mut recent = zee_core::recent::RecentFiles::load();
            recent.add(path);

            if let Some(idx) = self.buffers.iter().position(|b| b.path.as_ref() == Some(path)) {
                self.active_buffer = idx;
                return;
            }
        }

        // If there is only 1 buffer and it is an untitled, unmodified empty buffer, replace it with the new/opened file
        if self.buffers.len() == 1 {
            let first = &self.buffers[0];
            if !first.is_modified() && first.path.is_none() && first.rope.len_chars() == 0 {
                self.buffers[0] = editor;
                self.active_buffer = 0;
                return;
            }
        }

        // If the active buffer is an untitled, unmodified empty buffer, replace it
        if self.active_buffer < self.buffers.len() {
            let active = &self.buffers[self.active_buffer];
            if !active.is_modified() && active.path.is_none() && active.rope.len_chars() == 0 {
                self.buffers[self.active_buffer] = editor;
                return;
            }
        }

        self.buffers.push(editor);
        self.active_buffer = self.buffers.len() - 1;
    }

    pub fn open_or_switch_to_file(&mut self, path: PathBuf) {
        if let Some(idx) = self.buffers.iter().position(|b| b.path.as_ref() == Some(&path)) {
            self.active_buffer = idx;
        } else {
            match self.editor_from_file(&path) {
                Ok(mut editor) => {
                    let syntax = self.detect_syntax(&path);
                    editor.update_syntax(syntax);
                    self.add_buffer(editor);
                }
                Err(e) => {
                    let (title, message) = zee_core::buffer::format_open_file_error(&e, &path, &self.i18n);
                    self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                        title,
                        message,
                        vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Confirm)],
                    )));
                    self.focus = Focus::Dialog;
                    return;
                }
            }
        }
        self.update_active_outline();
        self.refresh_menus();
        self.recompute_layout();
    }

    fn handle_sidebar_key(&mut self, key: KeyEvent) {
        let (_sx, _sy, _sw, sh) = self.layout.sidebar_bounds();
        let viewport_h = sh.saturating_sub(1) as usize;

        let norm_code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(zee_core::normalize_vi_char(c)),
            other => other,
        };

        match norm_code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Char('i') => {
                self.focus = Focus::Editor;
            }
            KeyCode::Char(':') if self.config.vi_mode => {
                self.focus = Focus::Editor;
                self.is_vi_cmd_mode = true;
                self.vi_cmd = ":".to_string();
                self.vi_message = None;
            }
            KeyCode::Tab => {
                self.sidebar.active_tab = match self.sidebar.active_tab {
                    crate::widgets::sidebar::SidebarTab::Files => crate::widgets::sidebar::SidebarTab::Outline,
                    crate::widgets::sidebar::SidebarTab::Outline => crate::widgets::sidebar::SidebarTab::Files,
                };
            }
            KeyCode::Char('1') => {
                self.sidebar.active_tab = crate::widgets::sidebar::SidebarTab::Files;
            }
            KeyCode::Char('2') => {
                self.sidebar.active_tab = crate::widgets::sidebar::SidebarTab::Outline;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.sidebar.select_prev(viewport_h);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.sidebar.select_next(viewport_h);
            }
            KeyCode::Left => {
                self.sidebar.handle_left();
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.sidebar.handle_right();
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let action = self.sidebar.activate_current();
                match action {
                    crate::widgets::sidebar::SidebarAction::OpenFile(path) => {
                        self.open_or_switch_to_file(path);
                        if self.current_dialog.is_none() {
                            self.focus = Focus::Editor;
                        }
                    }
                    crate::widgets::sidebar::SidebarAction::JumpToLine(line) => {
                        if let Some(buf) = self.buffers.get_mut(self.active_buffer) {
                            let line_idx = line.min(buf.line_count().saturating_sub(1));
                            buf.cursor = buf.rope.line_to_char(line_idx);
                            buf.scroll_row = line_idx.saturating_sub(5);
                            buf.selection = None;
                            buf.selection_anchor = None;
                        }
                        self.ensure_cursor_visible();
                        self.focus = Focus::Editor;
                    }
                    crate::widgets::sidebar::SidebarAction::ToggleHidden => {
                        let new_val = self.sidebar.toggle_show_hidden();
                        self.config.show_hidden = new_val;
                        let _ = zee_core::Config::save_show_hidden(new_val);
                    }
                    crate::widgets::sidebar::SidebarAction::None => {}
                }
            }
            KeyCode::F(5) | KeyCode::Char('r') | KeyCode::Char('R') => {
                self.sidebar.refresh_files();
            }
            KeyCode::Char('h') | KeyCode::Char('H') => {
                if self.sidebar.active_tab == crate::widgets::sidebar::SidebarTab::Files {
                    let new_val = self.sidebar.toggle_show_hidden();
                    self.config.show_hidden = new_val;
                    let _ = zee_core::Config::save_show_hidden(new_val);
                }
            }
            KeyCode::Char('m') | KeyCode::Char('M') | KeyCode::F(10) => {
                if self.sidebar.active_tab == crate::widgets::sidebar::SidebarTab::Files {
                    let items = self.sidebar.flatten_files();
                    if let Some(item) = items.get(self.sidebar.selected_file_idx) {
                        self.current_dialog = Some(Box::new(dialog::FileContextMenuDialog::new(
                            item.path.clone(),
                            item.is_dir,
                            self.sidebar.file_tree.show_hidden,
                            &self.i18n,
                        )));
                        self.focus = Focus::Dialog;
                    }
                }
            }
            _ => {}
        }
    }

    fn render_sidebar(&mut self) {
        self.sidebar.ensure_initialized();
        let bounds = self.layout.sidebar_bounds();
        let is_focused = self.focus == Focus::Sidebar;
        let active_buf = self.buffers.get(self.active_buffer);
        let active_path = active_buf.and_then(|b| b.path.as_deref());

        let active_props = active_buf.map(|buf| {
            let file_name = buf.path.as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.i18n.get("status.no_name").to_string());

            let bytes = buf.path.as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .map(|m| m.len() as usize)
                .unwrap_or_else(|| buf.rope.len_bytes());

            crate::widgets::sidebar::ActiveFileProps {
                file_name,
                size_str: crate::widgets::sidebar::format_file_size(bytes),
                lines: buf.rope.len_lines(),
                chars: buf.rope.len_chars(),
                encoding: buf.encoding.name().to_string(),
                line_ending: buf.line_ending.name().to_string(),
            }
        });

        self.sidebar.render(
            &mut self.renderer,
            bounds,
            is_focused,
            &self.theme,
            active_path,
            self.layout.is_right_sidebar,
            active_props.as_ref(),
            &self.i18n,
        );
    }

    pub fn run(&mut self) -> Result<()> {
        let mut stdout = io::stdout();
        self.init_terminal(&mut stdout)?;

        while self.running {
            if let Ok(ver) = self.update_rx.try_recv() {
                self.available_update = Some(ver);
            }

            if let Some(dialog_res) = self.current_dialog.as_mut().and_then(|d| d.poll()) {
                self.handle_dialog_result(dialog_res);
            }

            if let Ok((tw, th)) = terminal::size() {
                if tw > 0 && th > 0 && (tw != self.width || th != self.height) {
                    self.width = tw;
                    self.height = th;
                    self.renderer.resize(tw, th);
                    self.layout.width = tw;
                    self.layout.height = th;
                    self.recompute_layout();
                    self.needs_clear = true;
                }
            }

            if self.width < 40 || self.height < 24 {
                self.render_too_small(&mut stdout)?;
            } else {
                self.render(&mut stdout)?;
            }

            if event::poll(std::time::Duration::from_millis(50))? {
                match event::read()? {
                    Event::Key(key) => {
                        if key.kind != KeyEventKind::Release {
                            self.handle_key(key);
                        }
                    }
                    Event::Mouse(mouse) => self.handle_mouse(mouse),
                    Event::Resize(w, h) => {
                        self.width = w;
                        self.height = h;
                        self.renderer.resize(w, h);
                        self.layout.width = w;
                        self.layout.height = h;
                        self.recompute_layout();
                        self.needs_clear = true;
                    }
                    _ => {}
                }
            }
        }

        self.cleanup_terminal(&mut stdout)?;
        Ok(())
    }

    fn init_terminal(&self, stdout: &mut Stdout) -> Result<()> {
        terminal::enable_raw_mode()?;
        execute!(
            stdout,
            EnterAlternateScreen,
            event::EnableMouseCapture,
            event::PushKeyboardEnhancementFlags(
                event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            ),
            cursor::Hide
        )?;
        // Also enable xterm modifyOtherKeys (level 1) so terminals that do not implement Kitty
        // keyboard protocol (e.g. xterm, iTerm2 default, tmux with extended-keys) still distinguish
        // Ctrl+Shift+<letter> shortcuts such as Ctrl+Shift+O.
        let _ = write!(stdout, "\x1b[>4;1m");
        
        let original_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic_info| {
            let mut stdout = io::stdout();
            let _ = write!(stdout, "\x1b[>4;0m");
            let _ = execute!(stdout, event::PopKeyboardEnhancementFlags);
            let _ = terminal::disable_raw_mode();
            let _ = write!(stdout, "\x1b]112\x07");
            let _ = execute!(
                stdout,
                LeaveAlternateScreen,
                event::DisableMouseCapture,
                cursor::Show,
                cursor::SetCursorStyle::DefaultUserShape
            );
            original_hook(panic_info);
        }));

        Ok(())
    }

    fn cleanup_terminal(&self, stdout: &mut Stdout) -> Result<()> {
        let _ = write!(stdout, "\x1b[>4;0m");
        let _ = execute!(stdout, event::PopKeyboardEnhancementFlags);
        terminal::disable_raw_mode()?;
        let _ = write!(stdout, "\x1b]112\x07");
        execute!(
            stdout,
            LeaveAlternateScreen,
            event::DisableMouseCapture,
            cursor::Show,
            cursor::SetCursorStyle::DefaultUserShape
        )?;
        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) {
        // Modal dialog ALWAYS captures all keyboard input!
        if self.current_dialog.is_some() {
            self.focus = Focus::Dialog;
            self.handle_dialog_key(key);
            return;
        }

        // F4 toggles Vi mode globally
        if key.code == KeyCode::F(4) {
            self.perform_action(Action::ToggleViMode);
            return;
        }

        // F5 refreshes file tree
        if key.code == KeyCode::F(5) {
            self.perform_action(Action::RefreshFileTree);
            return;
        }

        let normalized_char = match key.code {
            KeyCode::Char(c) => Some(zee_core::normalize_vi_char(c)),
            _ => None,
        };
        let normalized_lower_char = normalized_char.map(|c| c.to_ascii_lowercase());

        // Resolve pending Ctrl+K chord (works on all terminals including macOS Terminal.app,
        // where Ctrl+Shift+<letter> cannot be distinguished from Ctrl+<letter> or is swallowed).
        if let Some('k') = self.pending_chord.take() {
            if let Some(ch) = normalized_lower_char {
                match ch {
                    'o' => { self.perform_action(Action::OpenFolder); return; }
                    's' => { self.perform_action(Action::SaveAs); return; }
                    'f' => { self.perform_action(Action::ProjectSearch); return; }
                    'r' => { self.perform_action(Action::ReloadFile); return; }
                    _ => return,
                }
            }
            return;
        }

        // Treat SUPER (Cmd on terminals that forward it via Kitty keyboard protocol) as primary
        // shortcut modifier alongside CONTROL, and treat uppercase ASCII char with Ctrl/Super
        // as Shift+letter even if a terminal omits the SHIFT modifier bit.
        let has_ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::SUPER);
        let has_alt = key.modifiers.contains(KeyModifiers::ALT);
        let has_shift = key.modifiers.contains(KeyModifiers::SHIFT)
            || (has_ctrl && matches!(normalized_char, Some(c) if c.is_ascii_uppercase()));

        // Custom keybinding overrides from config.toml [keybindings]
        if self.focus != Focus::Dialog {
            let mut key_str = String::new();
            if has_ctrl {
                key_str.push_str("ctrl-");
            }
            if has_alt {
                key_str.push_str("alt-");
            }
            if has_shift {
                key_str.push_str("shift-");
            }
            let key_code_str = match key.code {
                KeyCode::Char(_) => normalized_lower_char.map(|c| c.to_string()),
                KeyCode::F(n) => Some(format!("f{}", n)),
                KeyCode::Esc => Some("escape".to_string()),
                KeyCode::Enter => Some("enter".to_string()),
                KeyCode::Tab => Some("tab".to_string()),
                KeyCode::Backspace => Some("backspace".to_string()),
                KeyCode::Delete => Some("delete".to_string()),
                KeyCode::Up => Some("up".to_string()),
                KeyCode::Down => Some("down".to_string()),
                KeyCode::Left => Some("left".to_string()),
                KeyCode::Right => Some("right".to_string()),
                KeyCode::PageUp => Some("pageup".to_string()),
                KeyCode::PageDown => Some("pagedown".to_string()),
                KeyCode::Home => Some("home".to_string()),
                KeyCode::End => Some("end".to_string()),
                _ => None,
            };
            if let Some(code_s) = key_code_str {
                key_str.push_str(&code_s);
                if let Some(custom_action) = self.config.get_keybinding_action(&key_str) {
                    self.perform_action(custom_action);
                    return;
                }
            }
        }

        // Global F3 / Shift+F3 for find next / prev (when not in modal dialog)
        if self.focus != Focus::Dialog && key.code == KeyCode::F(3) {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                self.find_prev();
            } else {
                self.find_next();
            }
            return;
        }

        // Global shortcuts (Ctrl+... / Cmd+...) only if not in a dialog
        if self.focus != Focus::Dialog && has_ctrl && !has_alt && !has_shift {
            // When inside Find panel, intercept Ctrl+P and Ctrl+N for search navigation
            if self.focus == Focus::Panel && matches!(normalized_lower_char, Some('p') | Some('n')) {
                self.handle_panel_key(key);
                return;
            }
            if let Some(ch) = normalized_lower_char {
                match ch {
                    'q' => { self.perform_action(Action::Exit); return; }
                    't' | 'n' => { self.perform_action(Action::New); return; }
                    'o' => { self.perform_action(Action::Open); return; }
                    'p' => { self.perform_action(Action::FuzzyFinder); return; }
                    's' => { self.perform_action(Action::Save); return; }
                    'w' => { self.perform_action(Action::Close); return; }
                    'z' => { self.perform_action(Action::Undo); return; }
                    'y' => {
                        if !self.config.vi_mode {
                            self.perform_action(Action::Redo);
                            return;
                        }
                    }
                    'f' => { self.perform_action(Action::Find); return; }
                    'g' => { self.perform_action(Action::GoToLine); return; }
                    'a' if self.focus == Focus::Editor => { self.perform_action(Action::SelectAll); return; }
                    'c' if self.focus == Focus::Editor => { self.perform_action(Action::Copy); return; }
                    'x' if self.focus == Focus::Editor => { self.perform_action(Action::Cut); return; }
                    'v' if self.focus == Focus::Editor => {
                        let vi_non_insert = self.config.vi_mode
                            && self
                                .buffers
                                .get(self.active_buffer)
                                .map(|b| b.vi_mode != zee_core::ViMode::Insert)
                                .unwrap_or(false);
                        if !vi_non_insert {
                            self.perform_action(Action::Paste);
                            return;
                        }
                    }
                    'r' => {
                        let vi_non_insert = self.focus == Focus::Editor
                            && self.config.vi_mode
                            && self
                                .buffers
                                .get(self.active_buffer)
                                .map(|b| b.vi_mode != zee_core::ViMode::Insert)
                                .unwrap_or(false);
                        if !vi_non_insert {
                            self.perform_action(Action::Replace);
                            return;
                        }
                    }
                    'b' => { self.perform_action(Action::ToggleSidebar); return; }
                    'h' => { self.perform_action(Action::About); return; }
                    'e' => { self.perform_action(Action::ToggleViMode); return; }
                    'k' => { self.pending_chord = Some('k'); return; }
                    'l' => { self.needs_clear = true; return; }
                    ',' => { self.perform_action(Action::OpenSettings); return; }
                    '/' | '_' => { self.perform_action(Action::ToggleComment); return; }
                    ']' => {
                        self.active_buffer = (self.active_buffer + 1) % self.buffers.len();
                        self.update_active_outline();
                        self.refresh_menus();
                        self.recompute_layout();
                        if self.layout.panel_height > 0 {
                            self.run_search();
                        }
                        return;
                    }
                    '[' => {
                        self.active_buffer = if self.active_buffer == 0 { self.buffers.len() - 1 } else { self.active_buffer - 1 };
                        self.update_active_outline();
                        self.refresh_menus();
                        self.recompute_layout();
                        if self.layout.panel_height > 0 {
                            self.run_search();
                        }
                        return;
                    }
                    _ => {}
                }
            }
            match key.code {
                KeyCode::Tab | KeyCode::PageDown => {
                    self.active_buffer = (self.active_buffer + 1) % self.buffers.len();
                    self.update_active_outline();
                    self.refresh_menus();
                    self.recompute_layout();
                    if self.layout.panel_height > 0 {
                        self.run_search();
                    }
                    return;
                }
                KeyCode::PageUp => {
                    self.active_buffer = if self.active_buffer == 0 { self.buffers.len() - 1 } else { self.active_buffer - 1 };
                    self.update_active_outline();
                    self.refresh_menus();
                    self.recompute_layout();
                    if self.layout.panel_height > 0 {
                        self.run_search();
                    }
                    return;
                }
                _ => {}
            }
        }
        if self.focus != Focus::Dialog && has_ctrl && has_shift && !has_alt {
            if let Some(ch) = normalized_lower_char {
                match ch {
                    'q' => { self.perform_action(Action::Exit); return; }
                    'o' => { self.perform_action(Action::OpenFolder); return; }
                    'f' => { self.perform_action(Action::ProjectSearch); return; }
                    's' => { self.perform_action(Action::SaveAs); return; }
                    'r' => { self.perform_action(Action::ReloadFile); return; }
                    '[' | '{' => {
                        self.active_buffer = if self.active_buffer == 0 { self.buffers.len() - 1 } else { self.active_buffer - 1 };
                        self.update_active_outline();
                        self.refresh_menus();
                        self.recompute_layout();
                        if self.layout.panel_height > 0 {
                            self.run_search();
                        }
                        return;
                    }
                    ']' | '}' => {
                        self.active_buffer = (self.active_buffer + 1) % self.buffers.len();
                        self.update_active_outline();
                        self.refresh_menus();
                        self.recompute_layout();
                        if self.layout.panel_height > 0 {
                            self.run_search();
                        }
                        return;
                    }
                    _ => {}
                }
            }
            if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
                self.active_buffer = if self.active_buffer == 0 { self.buffers.len() - 1 } else { self.active_buffer - 1 };
                self.update_active_outline();
                self.refresh_menus();
                self.recompute_layout();
                if self.layout.panel_height > 0 {
                    self.run_search();
                }
                return;
            }
        }

        // Handle Alt shortcuts for menus, sidebar, and tabs (only if not in a dialog)
        if self.focus != Focus::Dialog && has_alt && !has_ctrl {
            if let Some(ch) = normalized_lower_char {
                match ch {
                    'f' => { self.open_menu(0); return; }
                    'e' => { self.open_menu(1); return; }
                    'v' => { self.open_menu(2); return; }
                    'p' => { self.open_menu(3); return; }
                    'h' => { self.open_menu(4); return; }
                    '1' => { self.perform_action(Action::ToggleFiles); return; }
                    '2' => { self.perform_action(Action::ToggleOutline); return; }
                    'i' => { self.perform_action(Action::ToggleViMode); return; }
                    'o' => { self.perform_action(Action::OpenFolder); return; }
                    _ => {}
                }
            }
            match key.code {
                KeyCode::Left => {
                    self.active_buffer = if self.active_buffer == 0 { self.buffers.len() - 1 } else { self.active_buffer - 1 };
                    self.update_active_outline();
                    self.refresh_menus();
                    self.recompute_layout();
                    if self.layout.panel_height > 0 {
                        self.run_search();
                    }
                    return;
                }
                KeyCode::Right => {
                    self.active_buffer = (self.active_buffer + 1) % self.buffers.len();
                    self.update_active_outline();
                    self.refresh_menus();
                    self.recompute_layout();
                    if self.layout.panel_height > 0 {
                        self.run_search();
                    }
                    return;
                }
                _ => {}
            }
        }
        
        // Dispatch based on focus
        match self.focus {
            Focus::Menu => self.handle_menu_key(key),
            Focus::Dialog => self.handle_dialog_key(key),
            Focus::Panel => self.handle_panel_key(key),
            Focus::Sidebar => self.handle_sidebar_key(key),
            Focus::Editor => {
                if self.config.vi_mode {
                    self.handle_vi_key(key);
                } else {
                    self.handle_editor_key(key);
                }
            }
        }
    }

    fn handle_vi_key(&mut self, key: KeyEvent) {
        if self.is_vi_cmd_mode {
            self.handle_vi_cmd_key(key);
            return;
        }

        let buffer = if let Some(b) = self.buffers.get_mut(self.active_buffer) {
            b
        } else {
            return;
        };

        // Handle Ctrl+V / KeyCode::Char('v') with CONTROL modifier for Visual Block mode
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('v')
            && buffer.vi_mode != zee_core::ViMode::Insert {
                if buffer.vi_mode == zee_core::ViMode::VisualBlock {
                    buffer.vi_mode = zee_core::ViMode::Normal;
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                } else {
                    buffer.vi_mode = zee_core::ViMode::VisualBlock;
                    buffer.ensure_selection();
                }
                self.ensure_cursor_visible();
                return;
            }

        if key.modifiers.contains(KeyModifiers::CONTROL) && buffer.vi_mode != zee_core::ViMode::Insert {
            match key.code {
                KeyCode::Char('r') => {
                    self.perform_action(Action::Redo);
                    return;
                }
                KeyCode::Char('d') => {
                    let is_visual = buffer.vi_mode != zee_core::ViMode::Normal;
                    for _ in 0..10 {
                        if self.config.word_wrap {
                            self.move_cursor_vdown(is_visual);
                        } else if let Some(b) = self.buffers.get_mut(self.active_buffer) {
                            b.move_cursor_down(is_visual);
                        }
                    }
                    self.ensure_cursor_visible();
                    return;
                }
                KeyCode::Char('u') => {
                    let is_visual = buffer.vi_mode != zee_core::ViMode::Normal;
                    for _ in 0..10 {
                        if self.config.word_wrap {
                            self.move_cursor_vup(is_visual);
                        } else if let Some(b) = self.buffers.get_mut(self.active_buffer) {
                            b.move_cursor_up(is_visual);
                        }
                    }
                    self.ensure_cursor_visible();
                    return;
                }
                KeyCode::Char('f') => {
                    let is_visual = buffer.vi_mode != zee_core::ViMode::Normal;
                    for _ in 0..20 {
                        if self.config.word_wrap {
                            self.move_cursor_vdown(is_visual);
                        } else if let Some(b) = self.buffers.get_mut(self.active_buffer) {
                            b.move_cursor_down(is_visual);
                        }
                    }
                    self.ensure_cursor_visible();
                    return;
                }
                KeyCode::Char('b') => {
                    let is_visual = buffer.vi_mode != zee_core::ViMode::Normal;
                    for _ in 0..20 {
                        if self.config.word_wrap {
                            self.move_cursor_vup(is_visual);
                        } else if let Some(b) = self.buffers.get_mut(self.active_buffer) {
                            b.move_cursor_up(is_visual);
                        }
                    }
                    self.ensure_cursor_visible();
                    return;
                }
                KeyCode::Char('e') => {
                    let (_, _, _, _eh) = self.layout.editor_bounds();
                    let is_visual = buffer.vi_mode != zee_core::ViMode::Normal;
                    let max_scroll = buffer.line_count().saturating_sub(1);
                    if buffer.scroll_row < max_scroll {
                        buffer.scroll_row += 1;
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        if line < buffer.scroll_row {
                            if self.config.word_wrap {
                                self.move_cursor_vdown(is_visual);
                            } else {
                                buffer.move_cursor_down(is_visual);
                            }
                        }
                    }
                    self.ensure_cursor_visible();
                    return;
                }
                KeyCode::Char('y') => {
                    let is_visual = buffer.vi_mode != zee_core::ViMode::Normal;
                    if buffer.scroll_row > 0 {
                        buffer.scroll_row -= 1;
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        let (_, _, _, eh) = self.layout.editor_bounds();
                        if line >= buffer.scroll_row + (eh as usize) {
                            if self.config.word_wrap {
                                self.move_cursor_vup(is_visual);
                            } else {
                                buffer.move_cursor_up(is_visual);
                            }
                        }
                    }
                    self.ensure_cursor_visible();
                    return;
                }
                _ => {}
            }
        }

        match buffer.vi_mode {
            zee_core::ViMode::Normal => self.handle_vi_normal_key(key),
            zee_core::ViMode::Insert => {
                if key.code == KeyCode::Esc {
                    buffer.vi_mode = zee_core::ViMode::Normal;
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                } else {
                    self.handle_editor_key(key);
                }
            }
            zee_core::ViMode::Visual | zee_core::ViMode::VisualLine | zee_core::ViMode::VisualBlock => self.handle_vi_visual_key(key),
        }
    }

    fn handle_vi_normal_key(&mut self, key: KeyEvent) {
        if let KeyCode::Char(raw_c) = key.code {
            if zee_core::is_cjk_char(raw_c) {
                self.adaptive_ime_active = true;
            } else if raw_c.is_ascii() && !raw_c.is_ascii_control() {
                self.adaptive_ime_active = false;
            }
        }

        let code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(zee_core::normalize_vi_char(c)),
            other => other,
        };

        if !self.pending_r && !self.pending_f && !self.pending_capital_f && !self.pending_t && !self.pending_capital_t
            && !self.pending_m && !self.pending_single_quote && !self.pending_backtick
            && !self.pending_g && self.pending_text_obj.is_none()
        {
            if let KeyCode::Char(c) = code {
                if (self.count == 0 && matches!(c, '1'..='9')) || (self.count > 0 && matches!(c, '0'..='9')) {
                    if let Some(digit) = c.to_digit(10) {
                        self.count = self
                            .count
                            .saturating_mul(10)
                            .saturating_add(digit as usize)
                            .min(1_000_000);
                        return;
                    }
                }
            }
        }

        // Handle text object operator (diw, ci", ya(, etc.)
        if let Some(inside) = self.pending_text_obj.take() {
            if let KeyCode::Char(obj_char) = code {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if let Some(range) = buffer.get_text_object_range(obj_char, inside) {
                        let text = buffer.rope.slice(range.clone()).to_string();
                        if self.pending_d {
                            if !buffer.read_only {
                                let _ = clipboard::set_clipboard(&text);
                                buffer.delete(range.clone());
                                buffer.cursor = range.start.min(buffer.rope.len_chars());
                                buffer.selection = None;
                                buffer.selection_anchor = None;
                            }
                        } else if self.pending_c {
                            if !buffer.read_only {
                                let _ = clipboard::set_clipboard(&text);
                                buffer.delete(range.clone());
                                buffer.cursor = range.start.min(buffer.rope.len_chars());
                                buffer.selection = None;
                                buffer.selection_anchor = None;
                                buffer.vi_mode = zee_core::ViMode::Insert;
                            }
                        } else if self.pending_y {
                            let _ = clipboard::set_clipboard(&text);
                            buffer.selection = None;
                            buffer.selection_anchor = None;
                        }
                    }
                }
            }
            self.pending_d = false;
            self.pending_c = false;
            self.pending_y = false;
            self.pending_op_count = 0;
            self.ensure_cursor_visible();
            return;
        }

        if self.pending_d || self.pending_c || self.pending_y {
            if matches!(code, KeyCode::Char('i')) {
                self.pending_text_obj = Some(true);
                return;
            }
            if matches!(code, KeyCode::Char('a')) {
                self.pending_text_obj = Some(false);
                return;
            }
        }

        let has_count = self.count > 0;
        let count_val = if has_count { self.count } else { 1 };
        let repeat = if self.pending_d || self.pending_c || self.pending_y {
            self.pending_op_count.max(1).saturating_mul(count_val).min(1_000_000)
        } else {
            count_val
        };
        self.count = 0;

        if matches!(code, KeyCode::Char('っ') | KeyCode::Char('ッ')) {
            if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                let (line, _) = buffer.char_to_line_col(buffer.cursor);
                buffer.select_line(line);
                if let Some(range) = buffer.selection.clone() {
                    let text = buffer.rope.slice(range.clone()).to_string();
                    let _ = clipboard::set_clipboard(&text);
                    buffer.delete(range);
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                }
            }
            self.ensure_cursor_visible();
            return;
        }

        if self.pending_r {
            if let KeyCode::Char(c) = code {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only && buffer.cursor < buffer.rope.len_chars() {
                        let (line, col) = buffer.char_to_line_col(buffer.cursor);
                        let max_col = buffer.get_line_max_col(line);
                        if col < max_col {
                            let pos = buffer.cursor;
                            let repl = c.to_string();
                            buffer.with_undo_group(|b| {
                                b.delete(pos..pos + 1);
                                b.insert(pos, &repl);
                            });
                            buffer.cursor = pos;
                        }
                    }
                }
            }
            self.pending_r = false;
            self.ensure_cursor_visible();
            return;
        }

        if self.pending_f || self.pending_capital_f || self.pending_t || self.pending_capital_t {
            let forward = self.pending_f || self.pending_t;
            let till = self.pending_t || self.pending_capital_t;
            self.pending_f = false;
            self.pending_capital_f = false;
            self.pending_t = false;
            self.pending_capital_t = false;

            if let KeyCode::Char(c) = code {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if let Some(pos) = buffer.find_and_record_inline_char(c, forward, till) {
                        buffer.cursor = pos;
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    }
                }
            }
            self.ensure_cursor_visible();
            return;
        }

        if self.pending_m {
            self.pending_m = false;
            if let KeyCode::Char(c) = code {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.set_mark(c);
                }
            }
            self.ensure_cursor_visible();
            return;
        }

        if self.pending_single_quote || self.pending_backtick {
            let line_only = self.pending_single_quote;
            self.pending_single_quote = false;
            self.pending_backtick = false;
            if let KeyCode::Char(c) = code {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.jump_to_mark(c, line_only, false);
                }
            }
            self.ensure_cursor_visible();
            return;
        }

        if self.pending_d {
            let mut handled = true;
            if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                if buffer.read_only {
                    self.pending_d = false;
                    self.pending_op_count = 0;
                    return;
                }
                let start_pos = buffer.cursor;
                let target_pos = match code {
                    KeyCode::Char('d') | KeyCode::Char('っ') | KeyCode::Char('ッ') => {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        let line_start = buffer.rope.line_to_char(line);
                        let target_end_line = line.saturating_add(repeat).min(buffer.rope.len_lines());
                        let next_line_start = if target_end_line < buffer.rope.len_lines() {
                            buffer.rope.line_to_char(target_end_line)
                        } else {
                            buffer.rope.len_chars()
                        };
                        let range = line_start..next_line_start;
                        if !range.is_empty() {
                            let text = buffer.rope.slice(range.clone()).to_string();
                            let _ = clipboard::set_clipboard(&text);
                            buffer.delete(range);
                            buffer.cursor = line_start.min(buffer.rope.len_chars());
                            let (new_line, _) = buffer.char_to_line_col(buffer.cursor);
                            let max_col = buffer.get_line_max_col(new_line);
                            let col = buffer.cursor - buffer.rope.line_to_char(new_line);
                            if col > max_col {
                                buffer.cursor = buffer.line_col_to_char(new_line, max_col);
                            }
                            buffer.selection = None;
                            buffer.selection_anchor = None;
                        }
                        None
                    }
                    KeyCode::Char('w') => {
                        buffer.move_word_forward(false);
                        Some(buffer.cursor)
                    }
                    KeyCode::Char('e') => {
                        buffer.move_word_end(false);
                        Some((buffer.cursor + 1).min(buffer.rope.len_chars()))
                    }
                    KeyCode::Char('b') => {
                        buffer.move_word_backward(false);
                        Some(buffer.cursor)
                    }
                    KeyCode::Char('$') => {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        let line_end = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                        Some(line_end)
                    }
                    KeyCode::Char('W') => {
                        buffer.move_bigword_forward(false);
                        Some(buffer.cursor)
                    }
                    KeyCode::Char('E') => {
                        buffer.move_bigword_end(false);
                        Some((buffer.cursor + 1).min(buffer.rope.len_chars()))
                    }
                    KeyCode::Char('B') => {
                        buffer.move_bigword_backward(false);
                        Some(buffer.cursor)
                    }
                    KeyCode::Char('{') => {
                        for _ in 0..repeat { buffer.move_to_prev_paragraph(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('}') => {
                        for _ in 0..repeat { buffer.move_to_next_paragraph(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('(') => {
                        for _ in 0..repeat { buffer.move_to_prev_sentence(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char(')') => {
                        for _ in 0..repeat { buffer.move_to_next_sentence(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('0') | KeyCode::Char('^') | KeyCode::Char('_') => {
                        let line = buffer.rope.char_to_line(buffer.cursor);
                        let line_start = if matches!(code, KeyCode::Char('0')) {
                            buffer.rope.line_to_char(line)
                        } else {
                            let line_str = buffer.rope.line(line).to_string();
                            let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                            buffer.line_col_to_char(line, indent)
                        };
                        Some(line_start)
                    }
                    KeyCode::Char('h') => Some(buffer.cursor.saturating_sub(1)),
                    KeyCode::Char('l') => Some((buffer.cursor + 1).min(buffer.rope.len_chars())),
                    _ => {
                        handled = false;
                        None
                    }
                };

                if let Some(end_pos) = target_pos {
                    let range = if start_pos <= end_pos {
                        start_pos..end_pos
                    } else {
                        end_pos..start_pos
                    };
                    if !range.is_empty() {
                        let text = buffer.rope.slice(range.clone()).to_string();
                        let _ = clipboard::set_clipboard(&text);
                        buffer.delete(range.clone());
                        buffer.cursor = range.start;
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    }
                }
            }
            self.pending_d = false;
            self.pending_op_count = 0;
            if handled {
                self.ensure_cursor_visible();
                return;
            }
        }

        if self.pending_c {
            let mut handled = true;
            if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                if buffer.read_only {
                    self.pending_c = false;
                    self.pending_op_count = 0;
                    return;
                }
                let start_pos = buffer.cursor;
                let target_pos = match code {
                    KeyCode::Char('c') => {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        let line_start = buffer.rope.line_to_char(line);
                        let line_end = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                        let range = line_start..line_end;
                        if !range.is_empty() {
                            let text = buffer.rope.slice(range.clone()).to_string();
                            let _ = clipboard::set_clipboard(&text);
                            buffer.delete(range);
                            buffer.cursor = line_start;
                        }
                        buffer.vi_mode = zee_core::ViMode::Insert;
                        None
                    }
                    KeyCode::Char('w') => {
                        buffer.move_word_forward(false);
                        Some(buffer.cursor)
                    }
                    KeyCode::Char('e') => {
                        buffer.move_word_end(false);
                        Some((buffer.cursor + 1).min(buffer.rope.len_chars()))
                    }
                    KeyCode::Char('b') => {
                        buffer.move_word_backward(false);
                        Some(buffer.cursor)
                    }
                    KeyCode::Char('$') => {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        let line_end = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                        Some(line_end)
                    }
                    KeyCode::Char('W') => {
                        buffer.move_bigword_forward(false);
                        Some(buffer.cursor)
                    }
                    KeyCode::Char('E') => {
                        buffer.move_bigword_end(false);
                        Some((buffer.cursor + 1).min(buffer.rope.len_chars()))
                    }
                    KeyCode::Char('B') => {
                        buffer.move_bigword_backward(false);
                        Some(buffer.cursor)
                    }
                    KeyCode::Char('{') => {
                        for _ in 0..repeat { buffer.move_to_prev_paragraph(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('}') => {
                        for _ in 0..repeat { buffer.move_to_next_paragraph(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('(') => {
                        for _ in 0..repeat { buffer.move_to_prev_sentence(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char(')') => {
                        for _ in 0..repeat { buffer.move_to_next_sentence(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('0') | KeyCode::Char('^') | KeyCode::Char('_') => {
                        let line = buffer.rope.char_to_line(buffer.cursor);
                        let line_start = if matches!(code, KeyCode::Char('0')) {
                            buffer.rope.line_to_char(line)
                        } else {
                            let line_str = buffer.rope.line(line).to_string();
                            let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                            buffer.line_col_to_char(line, indent)
                        };
                        Some(line_start)
                    }
                    _ => {
                        handled = false;
                        None
                    }
                };

                if let Some(end_pos) = target_pos {
                    let range = if start_pos <= end_pos {
                        start_pos..end_pos
                    } else {
                        end_pos..start_pos
                    };
                    if !range.is_empty() {
                        let text = buffer.rope.slice(range.clone()).to_string();
                        let _ = clipboard::set_clipboard(&text);
                        buffer.delete(range.clone());
                        buffer.cursor = range.start;
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    }
                    buffer.vi_mode = zee_core::ViMode::Insert;
                }
            }
            self.pending_c = false;
            self.pending_op_count = 0;
            if handled {
                self.ensure_cursor_visible();
                return;
            }
        }

        if self.pending_y {
            let mut handled = true;
            if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                let start_pos = buffer.cursor;
                let target_pos = match code {
                    KeyCode::Char('y') => {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        buffer.select_line(line);
                        if let Some(range) = buffer.selection.clone() {
                            let text = buffer.rope.slice(range).to_string();
                            let _ = clipboard::set_clipboard(&text);
                            buffer.selection = None;
                            buffer.selection_anchor = None;
                        }
                        None
                    }
                    KeyCode::Char('w') => {
                        buffer.move_word_forward(false);
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('e') => {
                        buffer.move_word_end(false);
                        let pos = (buffer.cursor + 1).min(buffer.rope.len_chars());
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('b') => {
                        buffer.move_word_backward(false);
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('$') => {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        let line_end = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                        Some(line_end)
                    }
                    KeyCode::Char('W') => {
                        buffer.move_bigword_forward(false);
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('E') => {
                        buffer.move_bigword_end(false);
                        let pos = (buffer.cursor + 1).min(buffer.rope.len_chars());
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('B') => {
                        buffer.move_bigword_backward(false);
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('{') => {
                        for _ in 0..repeat { buffer.move_to_prev_paragraph(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('}') => {
                        for _ in 0..repeat { buffer.move_to_next_paragraph(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('(') => {
                        for _ in 0..repeat { buffer.move_to_prev_sentence(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char(')') => {
                        for _ in 0..repeat { buffer.move_to_next_sentence(false); }
                        let pos = buffer.cursor;
                        buffer.cursor = start_pos;
                        Some(pos)
                    }
                    KeyCode::Char('0') | KeyCode::Char('^') | KeyCode::Char('_') => {
                        let line = buffer.rope.char_to_line(buffer.cursor);
                        let line_start = if matches!(code, KeyCode::Char('0')) {
                            buffer.rope.line_to_char(line)
                        } else {
                            let line_str = buffer.rope.line(line).to_string();
                            let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                            buffer.line_col_to_char(line, indent)
                        };
                        Some(line_start)
                    }
                    _ => {
                        handled = false;
                        None
                    }
                };

                if let Some(end_pos) = target_pos {
                    let range = if start_pos <= end_pos {
                        start_pos..end_pos
                    } else {
                        end_pos..start_pos
                    };
                    if !range.is_empty() {
                        let text = buffer.rope.slice(range).to_string();
                        let _ = clipboard::set_clipboard(&text);
                    }
                }
            }
            self.pending_y = false;
            self.pending_op_count = 0;
            if handled {
                self.ensure_cursor_visible();
                return;
            }
        }
        
        match code {
            KeyCode::Char('i') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.vi_mode = zee_core::ViMode::Insert;
                }
            }
            KeyCode::Char('I') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let line = buffer.rope.char_to_line(buffer.cursor);
                    let line_str = buffer.rope.line(line).to_string();
                    let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                    buffer.cursor = buffer.line_col_to_char(line, indent);
                    buffer.vi_mode = zee_core::ViMode::Insert;
                }
            }
            KeyCode::Char('a') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_right(false);
                    buffer.vi_mode = zee_core::ViMode::Insert;
                }
            }
            KeyCode::Char('A') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let (line, _) = buffer.char_to_line_col(buffer.cursor);
                    buffer.cursor = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                    buffer.vi_mode = zee_core::ViMode::Insert;
                }
            }
            KeyCode::Char('o') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only {
                        buffer.move_cursor_end(false);
                        buffer.insert(buffer.cursor, "\n");
                        buffer.vi_mode = zee_core::ViMode::Insert;
                    }
                }
            }
            KeyCode::Char('O') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only {
                        buffer.move_cursor_home(false);
                        buffer.insert(buffer.cursor, "\n");
                        buffer.move_cursor_up(false);
                        buffer.vi_mode = zee_core::ViMode::Insert;
                    }
                }
            }
            KeyCode::Char('v') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.vi_mode = zee_core::ViMode::Visual;
                    buffer.ensure_selection();
                }
            }
            KeyCode::Char('V') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.vi_mode = zee_core::ViMode::VisualLine;
                    buffer.ensure_selection();
                    buffer.update_selection();
                }
            }
            KeyCode::Char('{') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_to_prev_paragraph(false);
                    }
                }
            }
            KeyCode::Char('}') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_to_next_paragraph(false);
                    }
                }
            }
            KeyCode::Char('(') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_to_prev_sentence(false);
                    }
                }
            }
            KeyCode::Char(')') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_to_next_sentence(false);
                    }
                }
            }
            KeyCode::Char('H') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let offset = repeat.saturating_sub(1);
                    let target_line = buffer.scroll_row.saturating_add(offset).min(buffer.line_count().saturating_sub(1));
                    let line_str = buffer.rope.line(target_line).to_string();
                    let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                    buffer.cursor = buffer.line_col_to_char(target_line, indent);
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                }
            }
            KeyCode::Char('M') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let (_, _, _, eh) = self.layout.editor_bounds();
                    let half = (eh as usize) / 2;
                    let target_line = (buffer.scroll_row + half).min(buffer.line_count().saturating_sub(1));
                    let line_str = buffer.rope.line(target_line).to_string();
                    let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                    buffer.cursor = buffer.line_col_to_char(target_line, indent);
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                }
            }
            KeyCode::Char('L') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let (_, _, _, eh) = self.layout.editor_bounds();
                    let offset = repeat.saturating_sub(1);
                    let visible_bottom = buffer.scroll_row + (eh as usize).saturating_sub(1);
                    let target_line = visible_bottom.saturating_sub(offset).min(buffer.line_count().saturating_sub(1));
                    let line_str = buffer.rope.line(target_line).to_string();
                    let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                    buffer.cursor = buffer.line_col_to_char(target_line, indent);
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                }
            }
            KeyCode::Char('h') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_cursor_left(false);
                    }
                }
            }
            KeyCode::Char('j') => {
                for _ in 0..repeat {
                    if self.config.word_wrap {
                        self.move_cursor_vdown(false);
                    } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.move_cursor_down(false);
                    }
                }
            }
            KeyCode::Char('k') => {
                for _ in 0..repeat {
                    if self.config.word_wrap {
                        self.move_cursor_vup(false);
                    } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.move_cursor_up(false);
                    }
                }
            }
            KeyCode::Char('l') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_cursor_right(false);
                    }
                }
            }
            KeyCode::Char('w') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_word_forward(false);
                    }
                }
            }
            KeyCode::Char('b') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_word_backward(false);
                    }
                }
            }
            KeyCode::Char('e') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_word_end(false);
                    }
                }
            }
            KeyCode::Char('0') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let line = buffer.rope.char_to_line(buffer.cursor);
                    buffer.cursor = buffer.rope.line_to_char(line);
                }
            }
            KeyCode::Char('^') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let line = buffer.rope.char_to_line(buffer.cursor);
                    let line_str = buffer.rope.line(line).to_string();
                    let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                    buffer.cursor = buffer.line_col_to_char(line, indent);
                }
            }
            KeyCode::Char('$') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if repeat > 1 {
                        for _ in 1..repeat {
                            buffer.move_cursor_down(false);
                        }
                    }
                    let (line, _) = buffer.char_to_line_col(buffer.cursor);
                    buffer.cursor = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                }
            }
            KeyCode::Char('W') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_bigword_forward(false);
                    }
                }
            }
            KeyCode::Char('B') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_bigword_backward(false);
                    }
                }
            }
            KeyCode::Char('E') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_bigword_end(false);
                    }
                }
            }
            KeyCode::Char('_') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if repeat > 1 {
                        for _ in 1..repeat {
                            buffer.move_cursor_down(false);
                        }
                    }
                    buffer.move_to_first_non_blank(false);
                }
            }
            KeyCode::Char('+') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_to_next_line_non_blank(false);
                    }
                }
            }
            KeyCode::Char('-') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.move_to_prev_line_non_blank(false);
                    }
                }
            }
            KeyCode::Char('f') => {
                self.pending_f = true;
                return;
            }
            KeyCode::Char('F') => {
                self.pending_capital_f = true;
                return;
            }
            KeyCode::Char('t') => {
                self.pending_t = true;
                return;
            }
            KeyCode::Char('T') => {
                self.pending_capital_t = true;
                return;
            }
            KeyCode::Char(';') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        if let Some(pos) = buffer.repeat_inline_find(false) {
                            buffer.cursor = pos;
                            buffer.selection = None;
                            buffer.selection_anchor = None;
                        }
                    }
                }
            }
            KeyCode::Char(',') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        if let Some(pos) = buffer.repeat_inline_find(true) {
                            buffer.cursor = pos;
                            buffer.selection = None;
                            buffer.selection_anchor = None;
                        }
                    }
                }
            }
            KeyCode::Char('m') => {
                self.pending_m = true;
                return;
            }
            KeyCode::Char('\'') => {
                self.pending_single_quote = true;
                return;
            }
            KeyCode::Char('`') => {
                self.pending_backtick = true;
                return;
            }
            KeyCode::Char('u') => {
                for _ in 0..repeat {
                    self.perform_action(Action::Undo);
                }
            }
            KeyCode::Char('x') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        if buffer.cursor < buffer.rope.len_chars() {
                            buffer.delete(buffer.cursor..buffer.cursor+1);
                        }
                    }
                }
            }
            KeyCode::Char('r') => {
                self.pending_r = true;
                return;
            }
            KeyCode::Char('s') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only {
                        if buffer.cursor < buffer.rope.len_chars() {
                            buffer.delete(buffer.cursor..buffer.cursor + 1);
                        }
                        buffer.vi_mode = zee_core::ViMode::Insert;
                    }
                }
            }
            KeyCode::Char('S') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        let line_start = buffer.rope.line_to_char(line);
                        let line_end = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                        let range = line_start..line_end;
                        if !range.is_empty() {
                            let text = buffer.rope.slice(range.clone()).to_string();
                            let _ = clipboard::set_clipboard(&text);
                            buffer.delete(range);
                            buffer.cursor = line_start;
                        }
                        buffer.vi_mode = zee_core::ViMode::Insert;
                    }
                }
            }
            KeyCode::Char('C') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        let line_end = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                        let range = buffer.cursor..line_end;
                        if !range.is_empty() {
                            let text = buffer.rope.slice(range.clone()).to_string();
                            let _ = clipboard::set_clipboard(&text);
                            buffer.delete(range);
                        }
                        buffer.vi_mode = zee_core::ViMode::Insert;
                    }
                }
            }
            KeyCode::Char('D') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        let line_end = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                        let range = buffer.cursor..line_end;
                        if !range.is_empty() {
                            let text = buffer.rope.slice(range.clone()).to_string();
                            let _ = clipboard::set_clipboard(&text);
                            buffer.delete(range);
                        }
                    }
                }
            }
            KeyCode::Char('Y') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let (line, _) = buffer.char_to_line_col(buffer.cursor);
                    buffer.select_line(line);
                    self.perform_action(Action::Copy);
                    if let Some(b) = self.buffers.get_mut(self.active_buffer) {
                        b.selection = None;
                        b.selection_anchor = None;
                    }
                }
            }
            KeyCode::Char('J') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only {
                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                        if line + 1 < buffer.line_count() {
                            let line_end = buffer.line_col_to_char(line, buffer.get_line_max_col(line));
                            let next_line_start = buffer.rope.line_to_char(line + 1);
                            let next_line_str = buffer.rope.line(line + 1).to_string();
                            let next_indent = next_line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                            let next_text_start = next_line_start + next_indent;
                            buffer.with_undo_group(|b| {
                                b.delete(line_end..next_text_start);
                                b.insert(line_end, " ");
                            });
                            buffer.cursor = line_end;
                        }
                    }
                }
            }
            KeyCode::Char('d') => {
                self.pending_d = true;
                self.pending_op_count = repeat;
                return;
            }
            KeyCode::Char('c') => {
                self.pending_c = true;
                self.pending_op_count = repeat;
                return;
            }
            KeyCode::Char('y') => {
                self.pending_y = true;
                self.pending_op_count = repeat;
                return;
            }
            KeyCode::Char('p') => {
                if let Some(text) = clipboard::get_clipboard() {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        if !buffer.read_only {
                            buffer.with_undo_group(|b| {
                                if let Some(range) = b.selection.clone() {
                                    b.delete(range);
                                }
                                if text.ends_with('\n') {
                                    let (line, _) = b.char_to_line_col(b.cursor);
                                    if line + 1 < b.line_count() {
                                        let next_line_start = b.rope.line_to_char(line + 1);
                                        b.insert(next_line_start, &text);
                                        b.cursor = next_line_start;
                                    } else {
                                        let end_pos = b.rope.len_chars();
                                        let needs_leading_nl = end_pos > 0
                                            && !matches!(b.rope.char(end_pos - 1), '\n' | '\r');
                                        if needs_leading_nl {
                                            let body = text.strip_suffix('\n').unwrap_or(&text);
                                            let to_insert = format!("\n{}", body);
                                            b.insert(end_pos, &to_insert);
                                            b.cursor = end_pos + 1;
                                        } else {
                                            b.insert(end_pos, &text);
                                            b.cursor = end_pos;
                                        }
                                    }
                                } else {
                                    b.move_cursor_right(false);
                                    b.insert(b.cursor, &text);
                                }
                                b.selection = None;
                                b.selection_anchor = None;
                            });
                        }
                    }
                }
            }
            KeyCode::Char('P') => {
                if let Some(text) = clipboard::get_clipboard() {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        if !buffer.read_only {
                            buffer.with_undo_group(|b| {
                                if let Some(range) = b.selection.clone() {
                                    b.delete(range);
                                }
                                if text.ends_with('\n') {
                                    let (line, _) = b.char_to_line_col(b.cursor);
                                    let line_start = b.rope.line_to_char(line);
                                    b.insert(line_start, &text);
                                    b.cursor = line_start;
                                } else {
                                    b.insert(b.cursor, &text);
                                }
                                b.selection = None;
                                b.selection_anchor = None;
                            });
                        }
                    }
                }
            }
            KeyCode::Char('/') | KeyCode::Char('?') => self.perform_action(Action::Find),
            KeyCode::Char('n') => self.find_next(),
            KeyCode::Char('N') => self.find_prev(),
            KeyCode::Char('*') => {
                let matched_range = if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.search_word_at_cursor(true);
                    buffer.selection.clone()
                } else {
                    None
                };
                if let Some(range) = matched_range {
                    self.ensure_range_visible(range);
                }
            }
            KeyCode::Char('#') => {
                let matched_range = if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.search_word_at_cursor(false);
                    buffer.selection.clone()
                } else {
                    None
                };
                if let Some(range) = matched_range {
                    self.ensure_range_visible(range);
                }
            }
            KeyCode::Char('%') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if let Some(pos) = buffer.find_matching_bracket(buffer.cursor) {
                        buffer.cursor = pos;
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    }
                }
            }
            KeyCode::Char('~') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        buffer.toggle_case_at_cursor();
                    }
                }
            }
            KeyCode::Char('X') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    for _ in 0..repeat {
                        if buffer.cursor > 0 {
                            let (_line, col) = buffer.char_to_line_col(buffer.cursor);
                            if col > 0 {
                                buffer.delete(buffer.cursor - 1..buffer.cursor);
                            }
                        }
                    }
                }
            }
            KeyCode::Char(':') | KeyCode::Char('：') => {
                self.is_vi_cmd_mode = true;
                self.vi_cmd = ":".to_string();
                self.vi_message = None;
            }

            KeyCode::Char('g') => {
                if self.pending_g {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.cursor = 0;
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    }
                    self.pending_g = false;
                    self.ensure_cursor_visible();
                } else {
                    self.pending_g = true;
                }
                return;
            }
            KeyCode::Char('G') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let line = if has_count {
                        (repeat.saturating_sub(1)).min(buffer.line_count().saturating_sub(1))
                    } else {
                        buffer.line_count().saturating_sub(1)
                    };
                    let col = buffer.get_line_max_col(line);
                    buffer.cursor = buffer.line_col_to_char(line, col);
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                }
            }
            KeyCode::Esc => {
                let had_pending = self.pending_d || self.pending_y || self.pending_c || self.pending_g
                    || self.pending_r || self.pending_f || self.pending_capital_f || self.pending_t
                    || self.pending_capital_t || self.pending_m || self.pending_single_quote
                    || self.pending_backtick || self.count > 0 || self.pending_op_count > 0;
                let had_selection = self.buffers.get(self.active_buffer).map_or(false, |b| b.selection.is_some());

                self.count = 0;
                self.pending_op_count = 0;
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                }
                self.pending_d = false;
                self.pending_y = false;
                self.pending_c = false;
                self.pending_text_obj = None;
                self.pending_g = false;
                self.pending_r = false;
                self.pending_f = false;
                self.pending_capital_f = false;
                self.pending_t = false;
                self.pending_capital_t = false;
                self.pending_m = false;
                self.pending_single_quote = false;
                self.pending_backtick = false;

                if !had_pending && !had_selection && self.layout.panel_height > 0 {
                    self.layout.panel_height = 0;
                    self.recompute_layout();
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.search_status = None;
                    }
                }
            }
            KeyCode::Enter => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let line = buffer.rope.char_to_line(buffer.cursor);
                    if line + 1 < buffer.line_count() {
                        let next_line = line + 1;
                        let line_str = buffer.rope.line(next_line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        buffer.cursor = buffer.line_col_to_char(next_line, indent);
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    }
                }
            }
            _ => {
                self.pending_d = false;
                self.pending_y = false;
                self.pending_c = false;
                self.pending_text_obj = None;
                self.pending_op_count = 0;
                self.pending_g = false;
                self.pending_r = false;
                self.pending_f = false;
                self.pending_capital_f = false;
                self.pending_t = false;
                self.pending_capital_t = false;
                self.pending_m = false;
                self.pending_single_quote = false;
                self.pending_backtick = false;
                // Allow arrows and some other keys even in normal mode
                match code {
                    KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down |
                    KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                        if key.modifiers.contains(KeyModifiers::SHIFT) {
                            if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                buffer.vi_mode = zee_core::ViMode::Visual;
                            }
                        }
                        self.handle_editor_key(key);
                    }
                    _ => {}
                }
            }
        }
        self.ensure_cursor_visible();
    }

    fn handle_vi_visual_key(&mut self, key: KeyEvent) {
        let code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(zee_core::normalize_vi_char(c)),
            other => other,
        };

        if self.pending_single_quote || self.pending_backtick {
            let line_only = self.pending_single_quote;
            self.pending_single_quote = false;
            self.pending_backtick = false;
            if let KeyCode::Char(c) = code {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.jump_to_mark(c, line_only, true);
                }
            }
            self.ensure_cursor_visible();
            return;
        }

        let is_block = self.buffers.get(self.active_buffer).map(|b| b.vi_mode == zee_core::ViMode::VisualBlock).unwrap_or(false);
        
        // Handle visual mode text objects (e.g. viw, va", vi(, etc.)
        if let Some(inside) = self.pending_text_obj.take() {
            if let KeyCode::Char(obj_char) = code {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if let Some(range) = buffer.get_text_object_range(obj_char, inside) {
                        buffer.selection_anchor = Some(range.start);
                        buffer.cursor = range.end.saturating_sub(1);
                        buffer.selection = Some(range.start..range.end);
                    }
                }
            }
            self.ensure_cursor_visible();
            return;
        }

        if matches!(code, KeyCode::Char('i')) {
            self.pending_text_obj = Some(true);
            return;
        }
        if matches!(code, KeyCode::Char('a')) {
            self.pending_text_obj = Some(false);
            return;
        }

        match code {
            KeyCode::Esc => {
                self.pending_single_quote = false;
                self.pending_backtick = false;
                self.pending_text_obj = None;
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.vi_mode = zee_core::ViMode::Normal;
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                }
            }
            KeyCode::Char('v') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if buffer.vi_mode == zee_core::ViMode::Visual {
                        buffer.vi_mode = zee_core::ViMode::Normal;
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    } else {
                        buffer.vi_mode = zee_core::ViMode::Visual;
                        buffer.update_selection();
                    }
                }
            }
            KeyCode::Char('V') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if buffer.vi_mode == zee_core::ViMode::VisualLine {
                        buffer.vi_mode = zee_core::ViMode::Normal;
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    } else {
                        buffer.vi_mode = zee_core::ViMode::VisualLine;
                        buffer.update_selection();
                    }
                }
            }
            KeyCode::Char('{') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_to_prev_paragraph(true);
                }
            }
            KeyCode::Char('}') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_to_next_paragraph(true);
                }
            }
            KeyCode::Char('(') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_to_prev_sentence(true);
                }
            }
            KeyCode::Char(')') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_to_next_sentence(true);
                }
            }
            KeyCode::Char('H') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let target_line = buffer.scroll_row.min(buffer.line_count().saturating_sub(1));
                    let line_str = buffer.rope.line(target_line).to_string();
                    let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                    buffer.cursor = buffer.line_col_to_char(target_line, indent);
                    buffer.update_selection();
                }
            }
            KeyCode::Char('M') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let (_, _, _, eh) = self.layout.editor_bounds();
                    let half = (eh as usize) / 2;
                    let target_line = (buffer.scroll_row + half).min(buffer.line_count().saturating_sub(1));
                    let line_str = buffer.rope.line(target_line).to_string();
                    let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                    buffer.cursor = buffer.line_col_to_char(target_line, indent);
                    buffer.update_selection();
                }
            }
            KeyCode::Char('L') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    let (_, _, _, eh) = self.layout.editor_bounds();
                    let visible_bottom = buffer.scroll_row + (eh as usize).saturating_sub(1);
                    let target_line = visible_bottom.min(buffer.line_count().saturating_sub(1));
                    let line_str = buffer.rope.line(target_line).to_string();
                    let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                    buffer.cursor = buffer.line_col_to_char(target_line, indent);
                    buffer.update_selection();
                }
            }
            KeyCode::Char('h') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_left(true);
                }
            }
            KeyCode::Char('j') => {
                if self.config.word_wrap {
                    self.move_cursor_vdown(true);
                } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_down(true);
                }
            }
            KeyCode::Char('k') => {
                if self.config.word_wrap {
                    self.move_cursor_vup(true);
                } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_up(true);
                }
            }
            KeyCode::Char('l') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_right(true);
                }
            }
            KeyCode::Char('w') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_word_forward(true);
                }
            }
            KeyCode::Char('b') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_word_backward(true);
                }
            }
            KeyCode::Char('e') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_word_end(true);
                }
            }
            KeyCode::Char('0') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_home(true);
                }
            }
            KeyCode::Char('$') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_end(true);
                }
            }
            KeyCode::Char('W') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_bigword_forward(true);
                }
            }
            KeyCode::Char('B') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_bigword_backward(true);
                }
            }
            KeyCode::Char('E') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_bigword_end(true);
                }
            }
            KeyCode::Char('_') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_to_first_non_blank(true);
                }
            }
            KeyCode::Char('+') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_to_next_line_non_blank(true);
                }
            }
            KeyCode::Char('-') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_to_prev_line_non_blank(true);
                }
            }
            KeyCode::Char(';') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if let Some(pos) = buffer.repeat_inline_find(false) {
                        buffer.cursor = pos;
                        buffer.update_selection();
                    }
                }
            }
            KeyCode::Char(',') => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if let Some(pos) = buffer.repeat_inline_find(true) {
                        buffer.cursor = pos;
                        buffer.update_selection();
                    }
                }
            }
            KeyCode::Char('\'') => {
                self.pending_single_quote = true;
                return;
            }
            KeyCode::Char('`') => {
                self.pending_backtick = true;
                return;
            }
            KeyCode::Char('d') | KeyCode::Char('x') => {
                if is_block {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        let text = buffer.get_visual_block_text();
                        let _ = clipboard::set_clipboard(&text);
                        buffer.delete_visual_block();
                    }
                } else {
                    self.perform_action(Action::Cut);
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.vi_mode = zee_core::ViMode::Normal;
                    }
                }
            }
            KeyCode::Char('c') | KeyCode::Char('s') => {
                if is_block {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        if !buffer.read_only {
                            let text = buffer.get_visual_block_text();
                            let _ = clipboard::set_clipboard(&text);
                            buffer.delete_visual_block();
                            buffer.vi_mode = zee_core::ViMode::Insert;
                        }
                    }
                } else {
                    let is_ro = self.buffers.get(self.active_buffer).map(|b| b.read_only).unwrap_or(true);
                    if !is_ro {
                        self.perform_action(Action::Cut);
                        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                            buffer.vi_mode = zee_core::ViMode::Insert;
                        }
                    }
                }
            }
            KeyCode::Char('y') => {
                if is_block {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        let text = buffer.get_visual_block_text();
                        let _ = clipboard::set_clipboard(&text);
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                        buffer.vi_mode = zee_core::ViMode::Normal;
                    }
                } else {
                    self.perform_action(Action::Copy);
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.vi_mode = zee_core::ViMode::Normal;
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    }
                }
            }
            KeyCode::Char('p') => {
                if let Some(text) = clipboard::get_clipboard() {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        if !buffer.read_only {
                            if buffer.vi_mode == zee_core::ViMode::VisualBlock {
                                buffer.delete_visual_block();
                            } else if let Some(range) = buffer.selection.clone() {
                                buffer.delete(range);
                            }
                            buffer.insert(buffer.cursor, &text);
                            buffer.selection = None;
                            buffer.selection_anchor = None;
                            buffer.vi_mode = zee_core::ViMode::Normal;
                        }
                    }
                }
            }
            KeyCode::Char('I') if is_block => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only {
                        if let Some(anchor) = buffer.selection_anchor {
                            let (anchor_line, anchor_col) = buffer.char_to_line_col(anchor);
                            let (cursor_line, cursor_col) = buffer.char_to_line_col(buffer.cursor);
                            let target_line = anchor_line.min(cursor_line);
                            let target_col = anchor_col.min(cursor_col);
                            buffer.cursor = buffer.line_col_to_char(target_line, target_col);
                        }
                        buffer.vi_mode = zee_core::ViMode::Insert;
                    }
                }
            }
            KeyCode::Char('A') if is_block => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if !buffer.read_only {
                        if let Some(anchor) = buffer.selection_anchor {
                            let (anchor_line, anchor_col) = buffer.char_to_line_col(anchor);
                            let (cursor_line, cursor_col) = buffer.char_to_line_col(buffer.cursor);
                            let target_line = anchor_line.min(cursor_line);
                            let target_col = anchor_col.max(cursor_col) + 1;
                            buffer.cursor = buffer.line_col_to_char(target_line, target_col);
                        }
                        buffer.vi_mode = zee_core::ViMode::Insert;
                    }
                }
            }
            KeyCode::Char(':') | KeyCode::Char('：') => {
                self.is_vi_cmd_mode = true;
                self.vi_cmd = ":".to_string();
                self.vi_message = None;
            }
            _ => {

                match code {
                    KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down |
                    KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                        let mut v_key = key;
                        v_key.modifiers.insert(KeyModifiers::SHIFT);
                        self.handle_editor_key(v_key);
                    }
                    _ => {}
                }
            }
        }
        self.ensure_cursor_visible();
    }

    fn handle_vi_cmd_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.is_vi_cmd_mode = false;
                self.vi_cmd.clear();
            }
            KeyCode::Enter => {
                let cmd_raw = self.vi_cmd.clone();
                self.is_vi_cmd_mode = false;
                self.vi_cmd.clear();

                let ex_cmd = zee_core::parse_ex_command(&cmd_raw);
                match ex_cmd {
                    zee_core::ExCommand::Write { path, force } => {
                        if let Some(ref p) = path {
                            if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                let trim = self.config.trim_trailing_whitespace;
                                let ensure_nl = self.config.ensure_final_newline;
                                buffer.cleanup_on_save_for_path(Some(std::path::Path::new(p)), trim, ensure_nl);
                                match buffer.save_as(p) {
                                    Ok(()) => {
                                        self.vi_message = Some((format!("\"{}\" [New] written", p), false));
                                    }
                                    Err(e) => {
                                        self.vi_message = Some((format!("E212: Can't open file for writing: {}", e), true));
                                    }
                                }
                            }
                        } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                            if buffer.path.is_none() {
                                self.vi_message = Some(("E32: No file name".into(), true));
                            } else if buffer.read_only && !force {
                                self.vi_message = Some(("E45: 'readonly' option is set (add ! to override)".into(), true));
                            } else {
                                let trim = self.config.trim_trailing_whitespace;
                                let ensure_nl = self.config.ensure_final_newline;
                                buffer.cleanup_on_save(trim, ensure_nl);
                                match buffer.save() {
                                    Ok(()) => {
                                        let name = buffer.path.as_ref()
                                            .and_then(|p| p.file_name())
                                            .map(|s| s.to_string_lossy().to_string())
                                            .unwrap_or_else(|| "file".to_string());
                                        self.vi_message = Some((format!("\"{}\" written", name), false));
                                    }
                                    Err(e) => {
                                        self.vi_message = Some((format!("E212: Can't open file for writing: {}", e), true));
                                    }
                                }
                            }
                        }
                    }
                    zee_core::ExCommand::Quit { force } => {
                        let is_modified = self.buffers.get(self.active_buffer).map(|b| b.is_modified()).unwrap_or(false);
                        if is_modified && !force {
                            self.vi_message = Some(("E37: No write since last change (add ! to override)".into(), true));
                        } else if self.buffers.len() <= 1 {
                            self.running = false;
                        } else if force {
                            self.force_close_active_buffer();
                        } else {
                            self.perform_action(Action::Close);
                        }
                    }
                    zee_core::ExCommand::WriteQuit { path, force } => {
                        let mut write_ok = false;
                        if let Some(ref p) = path {
                            if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                let trim = self.config.trim_trailing_whitespace;
                                let ensure_nl = self.config.ensure_final_newline;
                                buffer.cleanup_on_save_for_path(Some(std::path::Path::new(p)), trim, ensure_nl);
                                if buffer.save_as(p).is_ok() {
                                    write_ok = true;
                                } else {
                                    self.vi_message = Some((format!("E212: Can't open file for writing: {}", p), true));
                                }
                            }
                        } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                            if buffer.path.is_none() {
                                self.vi_message = Some(("E32: No file name".into(), true));
                            } else if buffer.read_only && !force {
                                self.vi_message = Some(("E45: 'readonly' option is set (add ! to override)".into(), true));
                            } else {
                                let trim = self.config.trim_trailing_whitespace;
                                let ensure_nl = self.config.ensure_final_newline;
                                buffer.cleanup_on_save(trim, ensure_nl);
                                if buffer.save().is_ok() {
                                    write_ok = true;
                                } else {
                                    self.vi_message = Some(("Error saving file".into(), true));
                                }
                            }
                        }
                        if write_ok {
                            if self.buffers.len() <= 1 {
                                self.running = false;
                            } else {
                                self.perform_action(Action::Close);
                            }
                        }
                    }

                    zee_core::ExCommand::QuitAll { force } => {
                        let any_modified = self.buffers.iter().any(|b| b.is_modified());
                        if any_modified && !force {
                            self.vi_message = Some(("E37: No write since last change (add ! to override)".into(), true));
                        } else {
                            self.running = false;
                        }
                    }
                    zee_core::ExCommand::WriteQuitAll { force } => {
                        let mut all_ok = true;
                        for b in &mut self.buffers {
                            if b.is_modified() {
                                if b.read_only && !force {
                                    self.vi_message = Some(("E45: 'readonly' option is set (add ! to override)".into(), true));
                                    all_ok = false;
                                    break;
                                }
                                let trim = self.config.trim_trailing_whitespace;
                                let ensure_nl = self.config.ensure_final_newline;
                                b.cleanup_on_save(trim, ensure_nl);
                                if b.save().is_err() {
                                    self.vi_message = Some(("Error saving buffer".into(), true));
                                    all_ok = false;
                                    break;
                                }
                            }
                        }
                        if all_ok {
                            self.running = false;
                        }
                    }
                    zee_core::ExCommand::Edit { path, force } => {
                        if let Some(p) = path {
                            let path_buf = std::path::PathBuf::from(&p);
                            match zee_core::buffer::Editor::from_file(&path_buf) {
                                Ok(mut editor) => {
                                    let syntax = self.detect_syntax(&path_buf);
                                    editor.update_syntax(syntax);
                                    self.add_buffer(editor);
                                    self.recompute_layout();
                                    self.update_active_outline();
                                    self.vi_message = Some((format!("\"{}\" opened", p), false));
                                }
                                Err(e) => {
                                    let (title, message) = zee_core::buffer::format_open_file_error(&e, &path_buf, &self.i18n);
                                    if e.downcast_ref::<zee_core::buffer::BinaryFileError>().is_some() {
                                        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                                            title,
                                            message.clone(),
                                            vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Confirm)],
                                        )));
                                        self.focus = Focus::Dialog;
                                    }
                                    self.vi_message = Some((message, true));
                                }
                            }
                        } else if force {
                            let reloaded = if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                match buffer.reload_from_disk() {
                                    Ok(()) => {
                                        self.vi_message = Some(("Reloaded from disk".into(), false));
                                        true
                                    }
                                    Err(e) => {
                                        self.vi_message = Some((format!("Failed to reload: {}", e), true));
                                        false
                                    }
                                }
                            } else {
                                false
                            };
                            if reloaded {
                                self.recompute_layout();
                                self.update_active_outline();
                            }
                        }
                    }
                    zee_core::ExCommand::GoToLine(line_num) => {
                        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                            let max_line = buffer.line_count().saturating_sub(1);
                            let target_line = line_num.saturating_sub(1).min(max_line);
                            buffer.cursor = buffer.line_col_to_char(target_line, 0);
                            buffer.selection = None;
                            buffer.selection_anchor = None;
                        }
                        self.ensure_cursor_visible();
                        self.vi_message = None;
                    }
                    zee_core::ExCommand::NoHighlight => {
                        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                            buffer.find_results.clear();
                            buffer.current_match_idx = None;
                            buffer.search_status = None;
                        }
                        self.vi_message = None;
                    }
                    zee_core::ExCommand::BufferNext => {
                        if !self.buffers.is_empty() {
                            self.active_buffer = (self.active_buffer + 1) % self.buffers.len();
                            self.recompute_layout();
                            self.update_active_outline();
                        }
                        self.vi_message = None;
                    }
                    zee_core::ExCommand::BufferPrev => {
                        if !self.buffers.is_empty() {
                            self.active_buffer = if self.active_buffer == 0 { self.buffers.len() - 1 } else { self.active_buffer - 1 };
                            self.recompute_layout();
                            self.update_active_outline();
                        }
                        self.vi_message = None;
                    }

                    zee_core::ExCommand::Set { option, value: _ } => {
                        match option.as_str() {
                            "nu" | "number" => {
                                self.config.line_numbers = true;
                                self.recompute_layout();
                                self.vi_message = Some(("number enabled".into(), false));
                            }
                            "nonu" | "nonumber" => {
                                self.config.line_numbers = false;
                                self.recompute_layout();
                                self.vi_message = Some(("number disabled".into(), false));
                            }
                            "wrap" => {
                                self.config.word_wrap = true;
                                self.vi_message = Some(("wrap enabled".into(), false));
                            }
                            "nowrap" => {
                                self.config.word_wrap = false;
                                self.vi_message = Some(("wrap disabled".into(), false));
                            }
                            _ => {
                                self.vi_message = Some((format!("Unknown option: {}", option), true));
                            }
                        }
                    }
                    zee_core::ExCommand::Substitute { range, pattern, replacement, global, ignore_case } => {
                        let mut substituted = false;
                        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                            let (start_l, end_l) = match range {
                                zee_core::ExRange::CurrentLine => {
                                    let (cur_l, _) = buffer.char_to_line_col(buffer.cursor);
                                    (cur_l + 1, cur_l + 1)
                                }
                                zee_core::ExRange::EntireBuffer => {
                                    (1, buffer.line_count())
                                }
                                zee_core::ExRange::LineRange(s, e) => (s, e),
                            };
                            match buffer.substitute_range(start_l, end_l, &pattern, &replacement, global, ignore_case) {
                                Ok(count) => {
                                    self.vi_message = Some((format!("{} substitution(s) made", count), false));
                                    substituted = count > 0;
                                }
                                Err(e) => {
                                    self.vi_message = Some((format!("E486: {}", e), true));
                                }
                            }
                        }
                        if substituted {
                            self.recompute_layout();
                            self.ensure_cursor_visible();
                        }
                    }
                    zee_core::ExCommand::Plugin { subcmd, arg, extra } => {
                        match subcmd.as_str() {
                            "list" => {
                                let mut names = Vec::new();
                                for m in self.sidebar.plugin_manager.all_manifests() {
                                    if m.plugin_type == zee_core::plugin::PluginType::Lua {
                                        names.push(format!("{} (lua)", m.name));
                                    }
                                }
                                if names.is_empty() {
                                    self.vi_message = Some(("No plugins installed".to_string(), false));
                                } else {
                                    self.vi_message = Some((format!("Installed plugins: {}", names.join(", ")), false));
                                }
                            }
                            "repo" => {
                                let action = arg.as_deref().unwrap_or("list");
                                match action {
                                    "list" => {
                                        if self.config.plugin_registries.is_empty() {
                                            self.vi_message = Some(("No repositories configured".to_string(), false));
                                        } else {
                                            self.vi_message = Some((format!("Configured repositories: {}", self.config.plugin_registries.join(", ")), false));
                                        }
                                    }
                                    "add" => {
                                        if let Some(url) = extra {
                                            let _ = self.config.add_plugin_registry(&url);
                                            self.vi_message = Some((format!("Added plugin repository: {}", url), false));
                                        } else {
                                            self.vi_message = Some(("Usage: :plugin repo add <url>".to_string(), true));
                                        }
                                    }
                                    "remove" | "rm" => {
                                        if let Some(url) = extra {
                                            match self.config.remove_plugin_registry(&url) {
                                                Ok(true) => {
                                                    self.vi_message = Some((format!("Removed plugin repository: {}", url), false));
                                                }
                                                Ok(false) => {
                                                    self.vi_message = Some((format!("Repository '{}' not found", url), true));
                                                }
                                                Err(e) => {
                                                    self.vi_message = Some((format!("Failed to remove repository: {}", e), true));
                                                }
                                            }
                                        } else {
                                            self.vi_message = Some(("Usage: :plugin repo remove <url>".to_string(), true));
                                        }
                                    }
                                    _ => {
                                        self.vi_message = Some((format!("Unknown repo command: {}. Available: list, add <url>, remove <url>", action), true));
                                    }
                                }
                            }
                            "install" => {
                                if let Some(id) = arg {
                                    match zee_core::plugin::PluginManager::install_from_registry(&id, None, Some(&self.config.plugin_registries)) {
                                        Ok(_) => {
                                            self.reload_plugins();
                                            self.vi_message = Some((format!("Plugin '{}' installed successfully", id), false));
                                        }
                                        Err(e) => {
                                            self.vi_message = Some((format!("Failed to install '{}': {}", id, e), true));
                                        }
                                    }
                                } else {
                                    self.vi_message = Some(("Usage: :plugin install <id>".to_string(), true));
                                }
                            }
                            "uninstall" => {
                                if let Some(id) = arg {
                                    match zee_core::plugin::PluginManager::uninstall_plugin_by_id(&id) {
                                        Ok(true) => {
                                            self.reload_plugins();
                                            self.vi_message = Some((format!("Plugin '{}' uninstalled successfully", id), false));
                                        }
                                        Ok(false) => {
                                            self.vi_message = Some((format!("Plugin '{}' not found", id), true));
                                        }
                                        Err(e) => {
                                            self.vi_message = Some((format!("Failed to uninstall '{}': {}", id, e), true));
                                        }
                                    }
                                } else {
                                    self.vi_message = Some(("Usage: :plugin uninstall <id>".to_string(), true));
                                }
                            }
                            "reload" => {
                                self.reload_plugins();
                                self.vi_message = Some(("Plugins reloaded successfully".to_string(), false));
                            }
                            _ => {
                                self.vi_message = Some((format!("Unknown plugin command: {}. Available: list, repo [list|add|remove], install <id>, uninstall <id>, reload", subcmd), true));
                            }
                        }
                    }
                    zee_core::ExCommand::ReadFile(path_str) => {
                        if self.buffers.get(self.active_buffer).map(|b| b.read_only).unwrap_or(false) {
                            self.vi_message = Some(("E21: Cannot make changes, 'readonly' is set".into(), true));
                        } else {
                            let path = std::path::Path::new(&path_str);
                            match std::fs::read_to_string(path) {
                                Ok(content) => {
                                    let mut did_insert = false;
                                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                                        if line + 1 < buffer.line_count() {
                                            let insert_pos = buffer.rope.line_to_char(line + 1);
                                            let formatted_content = if !content.ends_with('\n') {
                                                format!("{}\n", content)
                                            } else {
                                                content.clone()
                                            };
                                            buffer.insert(insert_pos, &formatted_content);
                                        } else {
                                            let end_pos = buffer.rope.len_chars();
                                            let needs_leading_nl = end_pos > 0
                                                && !matches!(buffer.rope.char(end_pos - 1), '\n' | '\r');
                                            let formatted_content = if needs_leading_nl {
                                                format!("\n{}", content.strip_suffix('\n').unwrap_or(&content))
                                            } else if !content.ends_with('\n') {
                                                format!("{}\n", content)
                                            } else {
                                                content.clone()
                                            };
                                            buffer.insert(end_pos, &formatted_content);
                                        }
                                        let lines = content.lines().count();
                                        let bytes = content.len();
                                        self.vi_message = Some((format!("\"{}\" {}L, {}B", path_str, lines, bytes), false));
                                        did_insert = true;
                                    }
                                    if did_insert {
                                        self.recompute_layout();
                                        self.update_active_outline();
                                    }
                                }
                                Err(e) => {
                                    self.vi_message = Some((format!("E484: Can't open file: {}", e), true));
                                }
                            }
                        }
                    }
                    zee_core::ExCommand::ReadCommand(shell_cmd) => {
                        if self.buffers.get(self.active_buffer).map(|b| b.read_only).unwrap_or(false) {
                            self.vi_message = Some(("E21: Cannot make changes, 'readonly' is set".into(), true));
                        } else {
                            #[cfg(target_os = "windows")]
                            let output = std::process::Command::new("cmd").args(["/C", &shell_cmd]).output();
                            #[cfg(not(target_os = "windows"))]
                            let output = std::process::Command::new("sh").args(["-c", &shell_cmd]).output();

                            match output {
                                Ok(out) => {
                                    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                                    let mut did_insert = false;
                                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                        let (line, _) = buffer.char_to_line_col(buffer.cursor);
                                        let lines = stdout.lines().count();
                                        if !stdout.is_empty() {
                                            if line + 1 < buffer.line_count() {
                                                let insert_pos = buffer.rope.line_to_char(line + 1);
                                                let formatted = if !stdout.ends_with('\n') {
                                                    format!("{}\n", stdout)
                                                } else {
                                                    stdout.clone()
                                                };
                                                buffer.insert(insert_pos, &formatted);
                                            } else {
                                                let end_pos = buffer.rope.len_chars();
                                                let needs_leading_nl = end_pos > 0
                                                    && !matches!(buffer.rope.char(end_pos - 1), '\n' | '\r');
                                                let formatted = if needs_leading_nl {
                                                    format!("\n{}", stdout.strip_suffix('\n').unwrap_or(&stdout))
                                                } else if !stdout.ends_with('\n') {
                                                    format!("{}\n", stdout)
                                                } else {
                                                    stdout.clone()
                                                };
                                                buffer.insert(end_pos, &formatted);
                                            }
                                        }
                                        self.vi_message = Some((format!("!{} ({} lines)", shell_cmd, lines), false));
                                        did_insert = true;
                                    }
                                    if did_insert {
                                        self.recompute_layout();
                                        self.update_active_outline();
                                    }
                                }
                                Err(e) => {
                                    self.vi_message = Some((format!("E485: Command error: {}", e), true));
                                }
                            }
                        }
                    }
                    zee_core::ExCommand::Shell(shell_cmd) => {
                        #[cfg(target_os = "windows")]
                        let output = std::process::Command::new("cmd").args(["/C", &shell_cmd]).output();
                        #[cfg(not(target_os = "windows"))]
                        let output = std::process::Command::new("sh").args(["-c", &shell_cmd]).output();

                        match output {
                            Ok(out) => {
                                let stdout = String::from_utf8_lossy(&out.stdout);
                                let stderr = String::from_utf8_lossy(&out.stderr);
                                let first_line = stdout.lines().next().or_else(|| stderr.lines().next()).unwrap_or("done");
                                let is_err = !out.status.success();
                                self.vi_message = Some((format!("!{}: {}", shell_cmd, first_line), is_err));
                            }
                            Err(e) => {
                                self.vi_message = Some((format!("E485: Command execution failed: {}", e), true));
                            }
                        }
                    }
                    zee_core::ExCommand::Global { pattern, invert, action } => {
                        if action == "d" {
                            let mut deleted = false;
                            if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                match buffer.global_delete(&pattern, invert) {
                                    Ok(deleted_count) => {
                                        self.vi_message = Some((format!("{} fewer lines", deleted_count), false));
                                        deleted = deleted_count > 0;
                                    }
                                    Err(e) => {
                                        self.vi_message = Some((format!("E486: Pattern error: {}", e), true));
                                    }
                                }
                            }
                            if deleted {
                                self.recompute_layout();
                                self.ensure_cursor_visible();
                            }
                        } else {
                            self.vi_message = Some((format!("E476: Invalid command: {}", action), true));
                        }
                    }
                    zee_core::ExCommand::Empty => {
                        self.vi_message = None;
                    }
                    zee_core::ExCommand::Unknown(cmd) => {
                        self.vi_message = Some((format!("E492: Not an editor command: :{}", cmd), true));
                    }
                }
            }
            KeyCode::Char(c) => {
                self.vi_cmd.push(zee_core::normalize_vi_char(c));
            }
            KeyCode::Backspace => {
                if self.vi_cmd.chars().count() > 1 {
                    self.vi_cmd.pop();
                } else {
                    self.is_vi_cmd_mode = false;
                    self.vi_cmd.clear();
                }
            }
            _ => {}
        }
    }


    fn handle_editor_key(&mut self, key: KeyEvent) {
        // Toggle IME indicator with Ctrl-\ or Ctrl-Space
        if (key.code == KeyCode::Char('\\') || key.code == KeyCode::Char(' '))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            self.adaptive_ime_active = !self.adaptive_ime_active;
            return;
        }

        let extend_selection = key.modifiers.contains(KeyModifiers::SHIFT);

        match key.code {
            KeyCode::Esc => {
                if self.layout.panel_height > 0 {
                    self.layout.panel_height = 0;
                    self.recompute_layout();
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.search_status = None;
                    }
                } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.selection = None;
                    buffer.selection_anchor = None;
                }
            }
            KeyCode::Left => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_left(extend_selection);
                }
            }
            KeyCode::Right => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_right(extend_selection);
                }
            }
            KeyCode::Up => {
                if key.modifiers.contains(KeyModifiers::ALT) {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.move_lines_up();
                    }
                } else if self.config.word_wrap {
                    self.move_cursor_vup(extend_selection);
                } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_up(extend_selection);
                }
            }
            KeyCode::Down => {
                if key.modifiers.contains(KeyModifiers::ALT) {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.move_lines_down();
                    }
                } else if self.config.word_wrap {
                    self.move_cursor_vdown(extend_selection);
                } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_down(extend_selection);
                }
            }
            KeyCode::Home => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_home(extend_selection);
                }
            }
            KeyCode::End => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.move_cursor_end(extend_selection);
                }
            }
            KeyCode::PageUp => {
                for _ in 0..20 {
                    if self.config.word_wrap {
                        self.move_cursor_vup(extend_selection);
                    } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.move_cursor_up(extend_selection);
                    }
                }
            }
            KeyCode::PageDown => {
                for _ in 0..20 {
                    if self.config.word_wrap {
                        self.move_cursor_vdown(extend_selection);
                    } else if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.move_cursor_down(extend_selection);
                    }
                }
            }
            KeyCode::Char(c)
                if (key.modifiers == KeyModifiers::NONE || key.modifiers == KeyModifiers::SHIFT) => {
                    if zee_core::is_cjk_char(c) {
                        self.adaptive_ime_active = true;
                    } else if c.is_ascii() && !c.is_ascii_control() {
                        self.adaptive_ime_active = false;
                    }

                    let auto_close = self.config.auto_close_brackets;
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        let s = c.to_string();
                        buffer.insert_with_auto_close(&s, auto_close);
                    }
                }
            KeyCode::Backspace => {
                let auto_close = self.config.auto_close_brackets;
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.backspace_with_auto_close(auto_close);
                }
            }
            KeyCode::Delete => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.delete_forward_typed();
                }
            }
            KeyCode::Enter => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.insert_newline_with_auto_indent(self.config.tab_size, self.config.expand_tab);
                }
            }
            KeyCode::Tab => {
                let tab_size = self.config.tab_size.max(1);
                let expand_tab = self.config.expand_tab;
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if buffer.has_multiline_selection() {
                        buffer.indent_selection_or_line(expand_tab, tab_size);
                    } else {
                        let indent = if expand_tab {
                            " ".repeat(tab_size)
                        } else {
                            "\t".to_string()
                        };
                        if let Some(selection) = buffer.selection.take() {
                            buffer.with_undo_group(|b| {
                                b.delete(selection);
                                b.insert(b.cursor, &indent);
                            });
                        } else {
                            buffer.insert_typed(buffer.cursor, &indent);
                        }
                    }
                }
            }
            KeyCode::BackTab => {
                let tab_size = self.config.tab_size.max(1);
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.unindent_selection_or_line(tab_size);
                }
            }
            _ => {}
        }
        self.ensure_cursor_visible();
    }

    fn ensure_cursor_visible(&mut self) {
        let (_ex, _ey, ew, eh) = self.layout.editor_bounds();
        let ew = ew as usize;
        let eh = eh as usize;
        if ew == 0 || eh == 0 {
            return;
        }
        let buffer = if let Some(b) = self.buffers.get_mut(self.active_buffer) {
            b
        } else {
            return;
        };

        let line_count = buffer.line_count();
        if line_count == 0 {
            buffer.scroll_row = 0;
            buffer.scroll_vrow = 0;
            buffer.scroll_col = 0;
            return;
        }

        buffer.cursor = buffer.cursor.min(buffer.rope.len_chars());
        if buffer.scroll_row >= line_count {
            buffer.scroll_row = line_count.saturating_sub(1);
            buffer.scroll_vrow = 0;
        }

        let (line, col) = buffer.char_to_line_col(buffer.cursor);
        let tab_size = self.config.tab_size.max(1);

        if self.config.word_wrap {
            let scroll_wraps_len = buffer.wrap_line(buffer.scroll_row, ew, tab_size).len().max(1);
            if buffer.scroll_vrow >= scroll_wraps_len {
                buffer.scroll_vrow = scroll_wraps_len - 1;
            }

            // Find visual line of cursor
            let wraps = buffer.wrap_line(line, ew, tab_size);
            let mut v_idx = 0;
            for (i, range) in wraps.iter().enumerate() {
                if col >= range.start && (col < range.end || (col == range.end && i == wraps.len() - 1)) {
                    v_idx = i;
                    break;
                }
            }

            // Check if (line, v_idx) is BEFORE current scroll
            if line < buffer.scroll_row || (line == buffer.scroll_row && v_idx < buffer.scroll_vrow) {
                buffer.scroll_row = line;
                buffer.scroll_vrow = v_idx;
            } else {
                // Check if (line, v_idx) is AFTER current scroll
                let mut total_vrows = 0;
                let mut current_l = buffer.scroll_row;
                let mut current_v = buffer.scroll_vrow;

                while current_l < line {
                    let w = buffer.wrap_line(current_l, ew, tab_size);
                    total_vrows += w.len().saturating_sub(current_v);
                    current_l += 1;
                    current_v = 0;
                }
                total_vrows += v_idx.saturating_sub(current_v);

                if total_vrows >= eh {
                    // Scroll down
                    let mut target_vrows = total_vrows - eh + 1;
                    while target_vrows > 0 {
                        let w = buffer.wrap_line(buffer.scroll_row, ew, tab_size);
                        let remaining_in_line = w.len().saturating_sub(buffer.scroll_vrow).max(1);
                        if target_vrows >= remaining_in_line {
                            target_vrows -= remaining_in_line;
                            buffer.scroll_row += 1;
                            buffer.scroll_vrow = 0;
                            if buffer.scroll_row >= line_count {
                                buffer.scroll_row = line_count - 1;
                                buffer.scroll_vrow = 0;
                                break;
                            }
                        } else {
                            buffer.scroll_vrow += target_vrows;
                            target_vrows = 0;
                        }
                    }
                }
            }
            buffer.scroll_col = 0;
        } else {
            // Vertical scroll
            if line < buffer.scroll_row {
                buffer.scroll_row = line;
            } else if line >= buffer.scroll_row + eh {
                buffer.scroll_row = line.saturating_sub(eh - 1);
            }
            buffer.scroll_vrow = 0;

            // Horizontal scroll
            let (_, visual_col) = buffer.char_to_visual_col(buffer.cursor, tab_size);

            if visual_col < buffer.scroll_col {
                buffer.scroll_col = visual_col;
            } else if visual_col >= buffer.scroll_col + ew {
                buffer.scroll_col = visual_col.saturating_sub(ew - 1);
            }
        }
    }

    /// Ensures the cursor and (when word wrap is off and the match fits horizontally)
    /// the entire matched text range are scrolled into the visible editor viewport.
    fn ensure_range_visible(&mut self, range: std::ops::Range<usize>) {
        self.ensure_cursor_visible();
        if self.config.word_wrap {
            return;
        }
        let (_ex, _ey, ew, _eh) = self.layout.editor_bounds();
        let ew = ew as usize;
        if ew == 0 {
            return;
        }
        let tab_size = self.config.tab_size.max(1);
        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
            let max_pos = buffer.rope.len_chars();
            let r_start = range.start.min(range.end).min(max_pos);
            let r_end = range.start.max(range.end).min(max_pos);
            let (start_line, start_vcol) = buffer.char_to_visual_col(r_start, tab_size);
            let (end_line, end_vcol) = buffer.char_to_visual_col(r_end, tab_size);
            let target_end_vcol = if end_line == start_line && r_end > r_start {
                end_vcol.max(start_vcol + 1)
            } else {
                start_vcol + 1
            };
            if target_end_vcol > buffer.scroll_col + ew {
                buffer.scroll_col = target_end_vcol.saturating_sub(ew).min(start_vcol);
            }
            if start_vcol < buffer.scroll_col {
                buffer.scroll_col = start_vcol;
            }
        }
    }

    pub fn save_update_session(&self) -> Result<()> {
        let mut files = Vec::new();
        for buffer in &self.buffers {
            let unsaved_content = if buffer.is_modified() || buffer.path.is_none() {
                Some(buffer.rope.to_string())
            } else {
                None
            };
            files.push(zee_core::session::SessionEditorState {
                path: buffer.path.clone(),
                cursor: buffer.cursor,
                scroll_row: buffer.scroll_row,
                is_modified: buffer.is_modified(),
                unsaved_content,
                pinned: buffer.pinned,
            });
        }
        let session = zee_core::session::UpdateSession {
            files,
            active_index: self.active_buffer,
            root_folder: Some(self.sidebar.file_tree.root_path.clone()),
            expanded_folders: self.sidebar.file_tree.expanded_paths(),
            sidebar_visible: self.sidebar.visible,
            sidebar_tab: "files".to_string(),
            window_state: None,
            extra_windows: vec![],
        };
        session.save()
    }

    fn handle_dialog_key(&mut self, key: KeyEvent) {
        if let Some(ref mut dialog) = self.current_dialog {
            let result = dialog.handle_key(key);
            self.handle_dialog_result(result);
        }
    }

    pub(crate) fn handle_dialog_result(&mut self, result: DialogResult<dialog::Action>) {
        match result {
            DialogResult::Ok(action) => {
                match action {
                    dialog::Action::RestartAndUpdate => {
                        let _ = self.save_update_session();
                        let mut stdout = std::io::stdout();
                        let _ = self.cleanup_terminal(&mut stdout);
                        if let Err(e) = zee_core::selfupdate::restart_cli_process() {
                            eprintln!("Failed to restart zee: {}", e);
                            std::process::exit(1);
                        }
                        return;
                    }
                    dialog::Action::ConfirmPath(path) => {
                        match self.pending_op {
                            PendingOp::Open => {
                                match self.editor_from_file(&path) {
                                    Ok(mut buffer) => {
                                        let syntax = self.detect_syntax(&path);
                                        buffer.update_syntax(syntax);
                                        self.add_buffer(buffer);
                                        self.update_active_outline();
                                        self.refresh_menus();
                                        self.recompute_layout();
                                    }
                                    Err(e) => {
                                        if let Some(ref mut dialog) = self.current_dialog {
                                             dialog.set_error(format!("Error: {}", e));
                                        }
                                        return; // Keep dialog open
                                    }
                                }
                            }
                            PendingOp::SaveAs | PendingOp::SaveAsThenClose | PendingOp::SaveAsThenExit => {
                                let save_op = self.pending_op;
                                let enc = self.current_dialog.as_ref().and_then(|d| d.selected_encoding());
                                if path.exists() {
                                    self.focus = Focus::Dialog;
                                    self.pending_op = save_op; // Keep op
                                    self.target_path = Some(path.clone());
                                    if let Some(enc) = enc {
                                        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                            buffer.encoding = enc;
                                        }
                                    }
                                    self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                                        self.i18n.get("dialog.overwrite_prompt").to_string(),
                                        self.i18n.get("dialog.overwrite_prompt").replace("{filename}", &path.file_name().unwrap_or_default().to_string_lossy()),
                                        vec![
                                            (self.i18n.get("dialog.yes").to_string(), dialog::Action::Save),
                                            (self.i18n.get("dialog.no").to_string(), dialog::Action::Cancel),
                                        ]
                                    )));
                                    return;
                                }
                                if let Some(enc) = enc {
                                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                        buffer.encoding = enc;
                                    }
                                }
                                if let Err(e) = self.save_as_buffer(self.active_buffer, &path) {
                                    if let Some(ref mut dialog) = self.current_dialog {
                                        dialog.set_error(format!("Error: {}", e));
                                    }
                                    return;
                                }
                                self.refresh_menus();
                                self.recompute_layout();
                                if save_op == PendingOp::SaveAsThenClose {
                                    self.force_close_active_buffer();
                                } else if save_op == PendingOp::SaveAsThenExit {
                                    self.current_dialog = None;
                                    self.pending_op = PendingOp::None;
                                    self.focus = Focus::Editor;
                                    self.perform_action(Action::Exit);
                                    return;
                                }
                            }
                            PendingOp::OpenFolder => {
                                self.sidebar.set_root(path);
                                self.sidebar.set_visible(true);
                                self.config.sidebar = true;
                                let _ = Config::write_key("sidebar", "true");
                                self.sidebar.active_tab = crate::widgets::sidebar::SidebarTab::Files;
                                self.current_dialog = None;
                                self.pending_op = PendingOp::None;
                                self.focus = Focus::Sidebar;
                                self.refresh_menus();
                                self.recompute_layout();
                                return;
                            }
                            PendingOp::ExportConfig => {
                                let res = zee_core::export_backup(&path, false);
                                self.pending_op = PendingOp::None;
                                match res {
                                    Ok(report) => {
                                        let title = self.i18n.get("dialog.backup.export_title").to_string();
                                        let msg = self.i18n.get("dialog.backup.export_success")
                                            .replace("{count}", &report.total_files.to_string())
                                            .replace("{path}", &path.to_string_lossy());
                                        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                                            title,
                                            msg,
                                            vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Cancel)],
                                        )));
                                    }
                                    Err(e) => {
                                        let title = self.i18n.get("dialog.backup.error_title").to_string();
                                        let msg = format!("{}", e);
                                        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                                            title,
                                            msg,
                                            vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Cancel)],
                                        )));
                                    }
                                }
                                self.focus = Focus::Dialog;
                                return;
                            }
                            PendingOp::ExportAll => {
                                let res = zee_core::export_backup(&path, true);
                                self.pending_op = PendingOp::None;
                                match res {
                                    Ok(report) => {
                                        let title = self.i18n.get("dialog.backup.export_title").to_string();
                                        let msg = self.i18n.get("dialog.backup.export_success")
                                            .replace("{count}", &report.total_files.to_string())
                                            .replace("{path}", &path.to_string_lossy());
                                        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                                            title,
                                            msg,
                                            vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Cancel)],
                                        )));
                                    }
                                    Err(e) => {
                                        let title = self.i18n.get("dialog.backup.error_title").to_string();
                                        let msg = format!("{}", e);
                                        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                                            title,
                                            msg,
                                            vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Cancel)],
                                        )));
                                    }
                                }
                                self.focus = Focus::Dialog;
                                return;
                            }
                            PendingOp::ImportConfig => {
                                let res = zee_core::import_backup(&path);
                                self.pending_op = PendingOp::None;
                                match res {
                                    Ok(report) => {
                                        self.config = Config::load();
                                        self.i18n = I18n::load(&self.config.language);
                                        self.reload_plugins();
                                        self.refresh_menus();
                                        self.recompute_layout();

                                        let title = self.i18n.get("dialog.backup.import_title").to_string();
                                        let msg = self.i18n.get("dialog.backup.import_success")
                                            .replace("{count}", &report.total_files.to_string())
                                            .replace("{path}", &path.to_string_lossy());
                                        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                                            title,
                                            msg,
                                            vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Cancel)],
                                        )));
                                    }
                                    Err(e) => {
                                        let title = self.i18n.get("dialog.backup.error_title").to_string();
                                        let msg = format!("{}", e);
                                        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                                            title,
                                            msg,
                                            vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Cancel)],
                                        )));
                                    }
                                }
                                self.focus = Focus::Dialog;
                                return;
                            }
                            PendingOp::None => {
                                // Clear the picker dialog BEFORE open_path so any follow-up alert
                                // (e.g. binary file or permission error) is not wiped out.
                                self.current_dialog = None;
                                self.pending_op = PendingOp::None;
                                self.focus = Focus::Editor;
                                self.open_path(&path);
                                return;
                            }
                            _ => {}
                        }
                    }
                    dialog::Action::OpenFileAt { path, line, col } => {
                        self.current_dialog = None;
                        self.pending_op = PendingOp::None;
                        self.focus = Focus::Editor;
                        if self.open_path(&path) {
                            if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                let target_line = line.saturating_sub(1).min(buffer.line_count().saturating_sub(1));
                                let line_start = buffer.rope.line_to_char(target_line);
                                let line_len = buffer.rope.line(target_line).len_chars().saturating_sub(1);
                                buffer.cursor = line_start + col.min(line_len);
                                buffer.selection = None;
                                buffer.selection_anchor = None;
                                self.ensure_cursor_visible();
                            }
                        }
                        return;
                    }
                    dialog::Action::ConfirmLine(line) => {
                        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                            buffer.cursor = buffer.rope.line_to_char(line.saturating_sub(1).min(buffer.line_count().saturating_sub(1)));
                            buffer.selection = None;
                            buffer.selection_anchor = None;
                            self.ensure_cursor_visible();
                        }
                    }
                    dialog::Action::FileContextMenuAction { action, path, is_dir: _ } => {
                        match action {
                            "new_file" => {
                                self.pending_op = PendingOp::NewFile;
                                self.target_path = Some(path);
                                self.current_dialog = Some(Box::new(dialog::InputDialog::new(
                                    self.i18n.get("sidebar.new_file").to_string(),
                                    self.i18n.get("sidebar.prop_file").to_string(),
                                    String::new(),
                                )));
                                self.focus = Focus::Dialog;
                                return;
                            }
                            "new_folder" => {
                                self.pending_op = PendingOp::NewFolder;
                                self.target_path = Some(path);
                                self.current_dialog = Some(Box::new(dialog::InputDialog::new(
                                    self.i18n.get("sidebar.new_folder").to_string(),
                                    self.i18n.get("sidebar.new_folder").to_string(),
                                    String::new(),
                                )));
                                self.focus = Focus::Dialog;
                                return;
                            }
                            "rename" => {
                                self.pending_op = PendingOp::Rename;
                                let curr_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                                self.target_path = Some(path);
                                self.current_dialog = Some(Box::new(dialog::InputDialog::new(
                                    self.i18n.get("sidebar.rename").to_string(),
                                    self.i18n.get("sidebar.rename").to_string(),
                                    curr_name,
                                )));
                                self.focus = Focus::Dialog;
                                return;
                            }
                            "delete" => {
                                self.pending_op = PendingOp::Delete;
                                self.target_path = Some(path);
                                self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                                    self.i18n.get("sidebar.delete").to_string(),
                                    self.i18n.get("sidebar.delete_confirm").to_string(),
                                    vec![
                                        (self.i18n.get("dialog.yes").to_string(), dialog::Action::Confirm),
                                        (self.i18n.get("dialog.no").to_string(), dialog::Action::Cancel),
                                    ],
                                )));
                                self.focus = Focus::Dialog;
                                return;
                            }
                            "refresh" => {
                                self.sidebar.refresh_files();
                                self.current_dialog = None;
                                self.pending_op = PendingOp::None;
                                self.focus = Focus::Sidebar;
                                return;
                            }
                            "toggle_hidden" => {
                                let new_val = self.sidebar.toggle_show_hidden();
                                self.config.show_hidden = new_val;
                                let _ = zee_core::Config::save_show_hidden(new_val);
                                self.current_dialog = None;
                                self.pending_op = PendingOp::None;
                                self.focus = Focus::Sidebar;
                                return;
                            }
                            _ => {}
                        }
                    }
                    dialog::Action::InputName(name) => {
                        let op = self.pending_op;
                        let target = self.target_path.take();
                        self.pending_op = PendingOp::None;
                        // Dismiss the input dialog before running file ops so any follow-up error
                        // dialog (e.g. from `open_or_switch_to_file`) is preserved.
                        self.current_dialog = None;
                        self.focus = Focus::Sidebar;
                        if let Some(target_dir) = target {
                            match op {
                                PendingOp::NewFile => {
                                    if let Ok(new_path) = self.sidebar.file_tree.create_file(&target_dir, &name) {
                                        self.sidebar.refresh_files();
                                        self.sidebar.file_tree.ensure_expanded(&new_path);
                                        self.open_or_switch_to_file(new_path);
                                        if self.current_dialog.is_none() {
                                            self.focus = Focus::Editor;
                                        }
                                    }
                                }
                                PendingOp::NewFolder => {
                                    if let Ok(new_path) = self.sidebar.file_tree.create_folder(&target_dir, &name) {
                                        self.sidebar.refresh_files();
                                        self.sidebar.file_tree.ensure_expanded(&new_path);
                                    }
                                }
                                PendingOp::Rename => {
                                    if let Ok(new_path) = self.sidebar.file_tree.rename_item(&target_dir, &name) {
                                        self.sidebar.refresh_files();
                                        // Update exact file matches and nested buffers inside a renamed folder
                                        for buf in &mut self.buffers {
                                            if let Some(ref p) = buf.path {
                                                if p == &target_dir {
                                                    buf.path = Some(new_path.clone());
                                                } else if let Ok(rel) = p.strip_prefix(&target_dir) {
                                                    buf.path = Some(new_path.join(rel));
                                                }
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        return;
                    }
                    dialog::Action::Confirm => {
                        if self.pending_op == PendingOp::Delete {
                            if let Some(target) = self.target_path.take() {
                                if let Ok(()) = self.sidebar.file_tree.delete_item(&target) {
                                    self.sidebar.refresh_files();
                                    // If deleted file (or folder containing open files) was open, remove buffer(s)
                                    let mut i = 0;
                                    while i < self.buffers.len() {
                                        let matches = self.buffers[i]
                                            .path
                                            .as_ref()
                                            .map(|p| p == &target || p.starts_with(&target))
                                            .unwrap_or(false);
                                        if matches {
                                            self.buffers.remove(i);
                                            if self.buffers.is_empty() {
                                                self.buffers.push(self.new_editor());
                                            }
                                            self.active_buffer = self.active_buffer.min(self.buffers.len() - 1);
                                        } else {
                                            i += 1;
                                        }
                                    }
                                    self.update_active_outline();
                                    self.recompute_layout();
                                }
                            }
                            self.current_dialog = None;
                            self.pending_op = PendingOp::None;
                            self.focus = Focus::Sidebar;
                            return;
                        }
                    }
                    dialog::Action::Save => {
                        let op = self.pending_op;
                        self.pending_op = PendingOp::None;
                        match op {
                            PendingOp::Close | PendingOp::Exit => {
                                let is_untitled = self
                                    .buffers
                                    .get(self.active_buffer)
                                    .map(|b| b.path.is_none())
                                    .unwrap_or(false);
                                if is_untitled {
                                    let next_op = if op == PendingOp::Exit {
                                        PendingOp::SaveAsThenExit
                                    } else {
                                        PendingOp::SaveAsThenClose
                                    };
                                    self.open_save_as_dialog(next_op);
                                    return;
                                }
                                match self.save_buffer(self.active_buffer) {
                                    Ok(()) => {
                                        if op == PendingOp::Exit {
                                            self.current_dialog = None;
                                            self.focus = Focus::Editor;
                                            self.perform_action(Action::Exit);
                                            return;
                                        } else {
                                            self.force_close_active_buffer();
                                        }
                                    }
                                    Err(err) => {
                                        self.show_save_error(&err);
                                        return;
                                    }
                                }
                            }
                            PendingOp::SaveAs | PendingOp::SaveAsThenClose | PendingOp::SaveAsThenExit => {
                                if let Some(path) = self.target_path.take() {
                                    match self.save_as_buffer(self.active_buffer, &path) {
                                        Ok(()) => {
                                            self.refresh_menus();
                                            self.recompute_layout();
                                            if op == PendingOp::SaveAsThenClose {
                                                self.force_close_active_buffer();
                                            } else if op == PendingOp::SaveAsThenExit {
                                                self.current_dialog = None;
                                                self.focus = Focus::Editor;
                                                self.perform_action(Action::Exit);
                                                return;
                                            }
                                        }
                                        Err(err) => {
                                            self.show_save_error(&err);
                                            return;
                                        }
                                    }
                                }
                            }
                            PendingOp::Reload => {
                                match self.save_buffer(self.active_buffer) {
                                    Ok(()) => {
                                        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                            let _ = buffer.reload_from_disk();
                                        }
                                        self.update_active_outline();
                                        self.recompute_layout();
                                    }
                                    Err(err) => {
                                        // Never discard unsaved edits by reloading if save failed
                                        self.show_save_error(&err);
                                        return;
                                    }
                                }
                            }
                            _ => {
                                self.current_dialog = None;
                                self.focus = Focus::Editor;
                                self.perform_action(Action::Save);
                                return;
                            }
                        }
                    }
                    dialog::Action::DontSave | dialog::Action::Discard => {
                        let op = self.pending_op;
                        self.pending_op = PendingOp::None;
                        match op {
                            PendingOp::Reload => {
                                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                                    let _ = buffer.reload_from_disk();
                                    self.update_active_outline();
                                    self.recompute_layout();
                                }
                            }
                            PendingOp::Exit => {
                                self.current_dialog = None;
                                self.focus = Focus::Editor;
                                self.force_close_active_buffer();
                                self.perform_action(Action::Exit);
                                return;
                            }
                            PendingOp::Close => {
                                self.force_close_active_buffer();
                            }
                            PendingOp::None => {
                                // Confirmed ReopenWithEncoding discard
                                if let Some(enc) = self.target_encoding.take() {
                                    self.current_dialog = None;
                                    self.focus = Focus::Editor;
                                    self.reopen_active_buffer_with_encoding(enc);
                                    return;
                                }
                            }
                            _ => {}
                        }
                    }
                    dialog::Action::SaveSettings(new_cfg) => {
                        let old_theme = self.config.theme.clone();
                        let old_lang = self.config.language.clone();
                        let old_show_hidden = self.config.show_hidden;
                        let old_vi_mode = self.config.vi_mode;

                        let _ = Config::write_key("theme", &new_cfg.theme);
                        let _ = Config::write_key("language", &new_cfg.language);
                        let _ = Config::write_key("sidebar", &new_cfg.sidebar.to_string());
                        let _ = Config::write_key("sidebar_position", &new_cfg.sidebar_position);
                        let _ = Config::write_key("tab_size", &new_cfg.tab_size.to_string());
                        let _ = Config::write_key("expand_tab", &new_cfg.expand_tab.to_string());
                        let _ = Config::write_key("line_numbers", &new_cfg.line_numbers.to_string());
                        let _ = Config::write_key("word_wrap", &new_cfg.word_wrap.to_string());
                        let _ = Config::write_key("vi_mode", &new_cfg.vi_mode.to_string());
                        let _ = Config::write_key("trim_trailing_whitespace", &new_cfg.trim_trailing_whitespace.to_string());
                        let _ = Config::write_key("ensure_final_newline", &new_cfg.ensure_final_newline.to_string());
                        let _ = Config::write_key("include_prerelease", &new_cfg.include_prerelease.to_string());
                        let _ = Config::save_show_hidden(new_cfg.show_hidden);

                        self.config = *new_cfg;
                        self.sidebar.set_visible(self.config.sidebar);

                        if self.config.vi_mode != old_vi_mode {
                            let mode = if self.config.vi_mode {
                                zee_core::ViMode::Normal
                            } else {
                                zee_core::ViMode::Insert
                            };
                            for b in &mut self.buffers {
                                b.vi_mode = mode;
                                b.selection = None;
                                b.selection_anchor = None;
                            }
                            self.is_vi_cmd_mode = false;
                            self.vi_cmd.clear();
                            self.vi_message = None;
                        }

                        if self.config.show_hidden != old_show_hidden {
                            self.sidebar.file_tree.set_show_hidden(self.config.show_hidden);
                            self.sidebar.refresh_files();
                        }

                        if self.config.theme != old_theme {
                            if let Some(t) = self.themes.iter().find(|t| t.meta.name.to_lowercase().replace(" ", "-") == self.config.theme) {
                                self.theme = t.clone();
                            }
                        }

                        if self.config.language != old_lang {
                            self.i18n = I18n::load(&self.config.language);
                        }

                        self.refresh_menus();
                        self.recompute_layout();
                    }
                    dialog::Action::Cancel => {}
                }
                if let Some(ref d) = self.current_dialog {
                    if d.title() == self.i18n.get("dialog.plugin.title") {
                        self.reload_plugins();
                        self.refresh_menus();
                    }
                }
                self.current_dialog = None;
                self.pending_op = PendingOp::None;
                self.focus = Focus::Editor;
            }
            DialogResult::Cancel => {
                if let Some(ref d) = self.current_dialog {
                    if d.title() == self.i18n.get("dialog.plugin.title") {
                        self.reload_plugins();
                        self.refresh_menus();
                    }
                }
                self.current_dialog = None;
                self.pending_op = PendingOp::None;
                self.focus = Focus::Editor;
            }
            _ => {}
        }
        if self.current_dialog.is_none() {
            self.needs_clear = true;
        }
    }

    fn handle_panel_key(&mut self, key: KeyEvent) {
        use crate::widgets::find_panel::PanelField;

        match key.code {
            KeyCode::Esc => {
                self.layout.panel_height = 0;
                self.focus = Focus::Editor;
                self.recompute_layout();
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.search_status = None;
                }
            }
            KeyCode::Tab => self.find_panel.next_field(),
            KeyCode::BackTab => self.find_panel.prev_field(),
            KeyCode::Enter | KeyCode::Char('\n') | KeyCode::Char('\r') => {
                match self.find_panel.focused_field {
                    PanelField::FindInput => {
                        if key.modifiers.contains(KeyModifiers::SHIFT) || key.modifiers.contains(KeyModifiers::ALT) {
                            self.find_prev();
                        } else {
                            self.find_next();
                        }
                    }
                    PanelField::ReplaceInput => {
                        self.replace_current();
                    }
                    PanelField::MatchCase => {
                        self.find_panel.flags.match_case = !self.find_panel.flags.match_case;
                        self.run_search();
                    }
                    PanelField::WholeWord => {
                        self.find_panel.flags.whole_word = !self.find_panel.flags.whole_word;
                        self.run_search();
                    }
                    PanelField::Regex => {
                        self.find_panel.flags.use_regex = !self.find_panel.flags.use_regex;
                        self.run_search();
                    }
                    PanelField::Prev => self.find_prev(),
                    PanelField::Next => self.find_next(),
                    PanelField::Close => {
                        self.layout.panel_height = 0;
                        self.focus = Focus::Editor;
                        self.recompute_layout();
                        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                            buffer.search_status = None;
                            if self.config.vi_mode {
                                buffer.vi_mode = zee_core::ViMode::Normal;
                            }
                        }
                    }
                    PanelField::ReplaceBtn => self.replace_current(),
                    PanelField::ReplaceAllBtn => self.replace_all(),
                }
            }
            KeyCode::Left => {
                match self.find_panel.focused_field {
                    PanelField::Next => self.find_panel.focused_field = PanelField::Prev,
                    PanelField::Close => self.find_panel.focused_field = PanelField::Next,
                    PanelField::Prev => self.find_panel.focused_field = PanelField::FindInput,
                    PanelField::ReplaceAllBtn => self.find_panel.focused_field = PanelField::ReplaceBtn,
                    PanelField::ReplaceBtn => self.find_panel.focused_field = PanelField::ReplaceInput,
                    PanelField::Regex => self.find_panel.focused_field = PanelField::WholeWord,
                    PanelField::WholeWord => self.find_panel.focused_field = PanelField::MatchCase,
                    PanelField::MatchCase => {
                        if self.find_panel.is_replace_mode {
                            self.find_panel.focused_field = PanelField::ReplaceInput;
                        } else {
                            self.find_panel.focused_field = PanelField::FindInput;
                        }
                    }
                    _ => {}
                }
            }
            KeyCode::Right => {
                match self.find_panel.focused_field {
                    PanelField::FindInput => self.find_panel.focused_field = PanelField::Prev,
                    PanelField::Prev => self.find_panel.focused_field = PanelField::Next,
                    PanelField::Next => self.find_panel.focused_field = PanelField::Close,
                    PanelField::ReplaceInput => self.find_panel.focused_field = PanelField::ReplaceBtn,
                    PanelField::ReplaceBtn => self.find_panel.focused_field = PanelField::ReplaceAllBtn,
                    PanelField::MatchCase => self.find_panel.focused_field = PanelField::WholeWord,
                    PanelField::WholeWord => self.find_panel.focused_field = PanelField::Regex,
                    _ => {}
                }
            }
            KeyCode::Up => {
                match self.find_panel.focused_field {
                    PanelField::FindInput => self.find_prev(),
                    PanelField::Prev => self.find_prev(),
                    PanelField::Next => self.find_prev(),
                    PanelField::ReplaceInput => {
                        self.find_panel.focused_field = PanelField::FindInput;
                    }
                    PanelField::ReplaceBtn => {
                        self.find_panel.focused_field = PanelField::Prev;
                    }
                    PanelField::ReplaceAllBtn => {
                        self.find_panel.focused_field = PanelField::Next;
                    }
                    PanelField::MatchCase => {
                        if self.find_panel.is_replace_mode {
                            self.find_panel.focused_field = PanelField::ReplaceInput;
                        } else {
                            self.find_panel.focused_field = PanelField::FindInput;
                        }
                    }
                    PanelField::WholeWord => {
                        if self.find_panel.is_replace_mode {
                            self.find_panel.focused_field = PanelField::ReplaceBtn;
                        } else {
                            self.find_panel.focused_field = PanelField::Prev;
                        }
                    }
                    PanelField::Regex => {
                        if self.find_panel.is_replace_mode {
                            self.find_panel.focused_field = PanelField::ReplaceAllBtn;
                        } else {
                            self.find_panel.focused_field = PanelField::Next;
                        }
                    }
                    _ => {}
                }
            }
            KeyCode::Down => {
                match self.find_panel.focused_field {
                    PanelField::FindInput => {
                        if self.find_panel.is_replace_mode {
                            self.find_panel.focused_field = PanelField::ReplaceInput;
                        } else {
                            self.find_next();
                        }
                    }
                    PanelField::Prev => {
                        if self.find_panel.is_replace_mode {
                            self.find_panel.focused_field = PanelField::ReplaceBtn;
                        } else {
                            self.find_panel.focused_field = PanelField::MatchCase;
                        }
                    }
                    PanelField::Next => {
                        if self.find_panel.is_replace_mode {
                            self.find_panel.focused_field = PanelField::ReplaceAllBtn;
                        } else {
                            self.find_panel.focused_field = PanelField::WholeWord;
                        }
                    }
                    PanelField::Close => {
                        if self.find_panel.is_replace_mode {
                            self.find_panel.focused_field = PanelField::ReplaceAllBtn;
                        } else {
                            self.find_panel.focused_field = PanelField::Regex;
                        }
                    }
                    PanelField::ReplaceInput => {
                        self.find_panel.focused_field = PanelField::MatchCase;
                    }
                    PanelField::ReplaceBtn => {
                        self.find_panel.focused_field = PanelField::WholeWord;
                    }
                    PanelField::ReplaceAllBtn => {
                        self.find_panel.focused_field = PanelField::Regex;
                    }
                    _ => {}
                }
            }
            KeyCode::Char('p') | KeyCode::Char('P') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.find_prev();
            }
            KeyCode::Char('n') | KeyCode::Char('N') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.find_next();
            }
            KeyCode::F(3) => {
                if key.modifiers.contains(KeyModifiers::SHIFT) || key.modifiers.contains(KeyModifiers::ALT) {
                    self.find_prev();
                } else {
                    self.find_next();
                }
            }
            KeyCode::Char(c) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
                    return;
                }
                match self.find_panel.focused_field {
                    PanelField::FindInput => {
                        self.find_panel.find_text.push(c);
                        self.run_search();
                    }
                    PanelField::ReplaceInput => {
                        self.find_panel.replace_text.push(c);
                    }
                    _ => {
                        // Handle space for toggles
                        if c == ' ' {
                            match self.find_panel.focused_field {
                                PanelField::MatchCase => {
                                    self.find_panel.flags.match_case = !self.find_panel.flags.match_case;
                                    self.run_search();
                                }
                                PanelField::WholeWord => {
                                    self.find_panel.flags.whole_word = !self.find_panel.flags.whole_word;
                                    self.run_search();
                                }
                                PanelField::Regex => {
                                    self.find_panel.flags.use_regex = !self.find_panel.flags.use_regex;
                                    self.run_search();
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            KeyCode::Backspace => {
                match self.find_panel.focused_field {
                    PanelField::FindInput => {
                        self.find_panel.find_text.pop();
                        self.run_search();
                    }
                    PanelField::ReplaceInput => {
                        self.find_panel.replace_text.pop();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn handle_panel_click(&mut self, x: u16, y: u16) {
        use crate::widgets::find_panel::PanelField;
        self.focus = Focus::Panel;

        let (px, py, _pw, _ph) = self.layout.panel_bounds();
        let find_label = format!("{}: ", self.i18n.get("panel.find"));
        let rep_label = format!("{}: ", self.i18n.get("panel.replace"));
        let find_label_w: u16 = find_label.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let rep_label_w: u16 = rep_label.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let label_w = find_label_w.max(rep_label_w);
        let input_x = px + 1 + label_w;
        let input_w = 30;

        if y == py {
            // Row 1: Find input & buttons
            if x >= input_x && x < input_x + input_w {
                self.find_panel.focused_field = PanelField::FindInput;
                return;
            }

            let mut cur_x = input_x + input_w + 2;
            let prev_w: u16 = format!(" {} ", self.i18n.get("panel.prev")).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            if x >= cur_x && x < cur_x + prev_w {
                self.find_panel.focused_field = PanelField::Prev;
                self.find_prev();
                return;
            }
            cur_x += prev_w + 1;

            let next_w: u16 = format!(" {} ", self.i18n.get("panel.next")).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            if x >= cur_x && x < cur_x + next_w {
                self.find_panel.focused_field = PanelField::Next;
                self.find_next();
                return;
            }
            cur_x += next_w + 1;

            let close_w: u16 = format!(" {} ", self.i18n.get("panel.close")).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            if x >= cur_x && x < cur_x + close_w {
                self.layout.panel_height = 0;
                self.focus = Focus::Editor;
                self.recompute_layout();
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.search_status = None;
                    if self.config.vi_mode {
                        buffer.vi_mode = zee_core::ViMode::Normal;
                    }
                }
                return;
            }
        } else if self.find_panel.is_replace_mode && y == py + 1 {
            // Row 2 in replace mode: Replace input & buttons
            if x >= input_x && x < input_x + input_w {
                self.find_panel.focused_field = PanelField::ReplaceInput;
                return;
            }

            let mut cur_x = input_x + input_w + 2;
            let rep_w: u16 = format!(" {} ", self.i18n.get("panel.replace_one")).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            if x >= cur_x && x < cur_x + rep_w {
                self.find_panel.focused_field = PanelField::ReplaceBtn;
                self.replace_current();
                return;
            }
            cur_x += rep_w + 1;

            let rep_all_w: u16 = format!(" {} ", self.i18n.get("panel.replace_all")).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            if x >= cur_x && x < cur_x + rep_all_w {
                self.find_panel.focused_field = PanelField::ReplaceAllBtn;
                self.replace_all();
                return;
            }
        } else {
            // Toggles Row (Row 3 if replace mode, else Row 2)
            let toggle_y = if self.find_panel.is_replace_mode { py + 2 } else { py + 1 };
            if y == toggle_y {
                let mut cur_x = px + 1;
                let mc_str = format!("[{}] {}", if self.find_panel.flags.match_case { "x" } else { " " }, self.i18n.get("panel.match_case"));
                let mc_w: u16 = mc_str.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
                if x >= cur_x && x < cur_x + mc_w {
                    self.find_panel.focused_field = PanelField::MatchCase;
                    self.find_panel.flags.match_case = !self.find_panel.flags.match_case;
                    self.run_search();
                    return;
                }
                cur_x += mc_w + 2;

                let ww_str = format!("[{}] {}", if self.find_panel.flags.whole_word { "x" } else { " " }, self.i18n.get("panel.whole_word"));
                let ww_w: u16 = ww_str.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
                if x >= cur_x && x < cur_x + ww_w {
                    self.find_panel.focused_field = PanelField::WholeWord;
                    self.find_panel.flags.whole_word = !self.find_panel.flags.whole_word;
                    self.run_search();
                    return;
                }
                cur_x += ww_w + 2;

                let re_str = format!("[{}] {}", if self.find_panel.flags.use_regex { "x" } else { " " }, self.i18n.get("panel.use_regex"));
                let re_w: u16 = re_str.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
                if x >= cur_x && x < cur_x + re_w {
                    self.find_panel.focused_field = PanelField::Regex;
                    self.find_panel.flags.use_regex = !self.find_panel.flags.use_regex;
                    self.run_search();
                    return;
                }
            }
        }
    }

    fn run_search(&mut self) {
        let matched_range = if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
            let query = zee_core::search::SearchQuery {
                pattern: self.find_panel.find_text.clone(),
                flags: self.find_panel.flags.clone(),
            };
            buffer.find_results = buffer.search(&query);
            buffer.search_status = None;

            if !buffer.find_results.is_empty() {
                // Find first match at or after cursor
                let cursor = buffer.cursor;
                buffer.current_match_idx = buffer.find_results.iter().position(|m| m.char_range.start >= cursor);
                if buffer.current_match_idx.is_none() {
                    buffer.current_match_idx = Some(0); // Wrap to top
                }

                // Scroll to current match
                if let Some(idx) = buffer.current_match_idx {
                    let range = buffer.find_results[idx].char_range.clone();
                    buffer.cursor = range.start;
                    Some(range)
                } else {
                    None
                }
            } else {
                buffer.current_match_idx = None;
                if !self.find_panel.find_text.is_empty() {
                    buffer.search_status = Some(self.i18n.get("status.no_matches").to_string());
                }
                None
            }
        } else {
            None
        };

        if let Some(range) = matched_range {
            self.ensure_range_visible(range);
        }
    }

    fn find_next(&mut self) {
        let (next_idx, wrapped) = if let Some(buffer) = self.buffers.get(self.active_buffer) {
            if buffer.find_results.is_empty() { (None, false) }
            else if let Some(idx) = buffer.current_match_idx {
                let next_idx = (idx + 1) % buffer.find_results.len();
                (Some(next_idx), next_idx == 0 && idx != 0)
            } else {
                (Some(0), false)
            }
        } else {
            (None, false)
        };

        if let Some(next_idx) = next_idx {
            let range = {
                let buffer = &mut self.buffers[self.active_buffer];
                buffer.current_match_idx = Some(next_idx);
                let len = buffer.rope.len_chars();
                let raw = &buffer.find_results[next_idx].char_range;
                let start = raw.start.min(len);
                let end = raw.end.min(len).max(start);
                buffer.cursor = start;
                start..end
            };
            self.ensure_range_visible(range);
            if wrapped {
                let msg = self.i18n.get("status.search_wrapped_top").to_string();
                self.buffers[self.active_buffer].search_status = Some(msg);
            } else {
                self.buffers[self.active_buffer].search_status = None;
            }
        }
    }

    fn find_prev(&mut self) {
        let (prev_idx, wrapped) = if let Some(buffer) = self.buffers.get(self.active_buffer) {
            if buffer.find_results.is_empty() { (None, false) }
            else if let Some(idx) = buffer.current_match_idx {
                let prev_idx = if idx == 0 || idx > buffer.find_results.len() {
                    buffer.find_results.len() - 1
                } else {
                    idx - 1
                };
                (Some(prev_idx), prev_idx == buffer.find_results.len() - 1 && idx != buffer.find_results.len() - 1)
            } else {
                (Some(buffer.find_results.len() - 1), false)
            }
        } else {
            (None, false)
        };

        if let Some(prev_idx) = prev_idx {
            let range = {
                let buffer = &mut self.buffers[self.active_buffer];
                buffer.current_match_idx = Some(prev_idx);
                let len = buffer.rope.len_chars();
                let raw = &buffer.find_results[prev_idx].char_range;
                let start = raw.start.min(len);
                let end = raw.end.min(len).max(start);
                buffer.cursor = start;
                start..end
            };
            self.ensure_range_visible(range);
            if wrapped {
                let msg = self.i18n.get("status.search_wrapped_bottom").to_string();
                self.buffers[self.active_buffer].search_status = Some(msg);
            } else {
                self.buffers[self.active_buffer].search_status = None;
            }
        }
    }

    fn replace_current(&mut self) {
        if self.find_panel.find_text.is_empty() {
            return;
        }
        let query = zee_core::search::SearchQuery {
            pattern: self.find_panel.find_text.clone(),
            flags: self.find_panel.flags.clone(),
        };
        let mut replaced = false;
        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
            if !buffer.read_only {
                if let Some(idx) = buffer.current_match_idx {
                    if idx < buffer.find_results.len() {
                        let m = buffer.find_results[idx].clone();
                        // Verify `m.char_range` still matches `query` so prior edits never corrupt unrelated text.
                        let still_valid = m.char_range.end <= buffer.rope.len_chars()
                            && buffer
                                .search(&query)
                                .iter()
                                .any(|fm| fm.char_range == m.char_range);
                        if still_valid {
                            buffer.replace(m.char_range, &self.find_panel.replace_text);
                            replaced = true;
                        }
                    }
                }
            }
        }
        if replaced {
            self.recompute_layout();
            self.update_active_outline();
        }
        self.run_search();
        if replaced {
            if self.buffers.get(self.active_buffer).map_or(false, |b| b.find_results.is_empty()) {
                self.ensure_cursor_visible();
            }
            let msg = self.i18n.get("status.replaced_count").replace("{n}", "1");
            self.buffers[self.active_buffer].search_status = Some(msg);
        }
    }

    fn replace_all(&mut self) {
        let (pattern, flags, replace_text) = (self.find_panel.find_text.clone(), self.find_panel.flags.clone(), self.find_panel.replace_text.clone());
        let mut count = 0;

        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
            if buffer.read_only {
                return;
            }
            let query = zee_core::search::SearchQuery {
                pattern,
                flags,
            };
            let results = buffer.search(&query);
            if results.is_empty() {
                buffer.search_status = Some(self.i18n.get("status.no_matches").to_string());
                return;
            }

            buffer.with_undo_group(|b| {
                for m in results.into_iter().rev() {
                    b.replace(m.char_range, &replace_text);
                    count += 1;
                }
            });
            let msg = self.i18n.get("status.replaced_count").replace("{n}", &count.to_string());
            buffer.search_status = Some(msg);
        }
        if count > 0 {
            self.recompute_layout();
            self.update_active_outline();
        }
        self.run_search();
        if count > 0 {
            if self.buffers.get(self.active_buffer).map_or(false, |b| b.find_results.is_empty()) {
                self.ensure_cursor_visible();
            }
            let msg = self.i18n.get("status.replaced_count").replace("{n}", &count.to_string());
            self.buffers[self.active_buffer].search_status = Some(msg);
        }
    }


    fn force_close_active_buffer(&mut self) {
        if self.active_buffer < self.buffers.len() {
            self.buffers.remove(self.active_buffer);
        }
        if self.buffers.is_empty() {
            self.buffers.push(self.new_editor());
        }
        self.active_buffer = self.active_buffer.min(self.buffers.len() - 1);
        self.update_active_outline();
        self.refresh_menus();
        self.recompute_layout();
    }

    fn show_save_error(&mut self, err: &anyhow::Error) {
        let path_str = self
            .buffers
            .get(self.active_buffer)
            .and_then(|b| b.path.as_ref())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.i18n.get("status.no_name").to_string());
        let title = self.i18n.get("dialog.save_error_title").to_string();
        let body = self
            .i18n
            .get("dialog.save_error_body")
            .replace("{path}", &path_str)
            .replace("{error}", &err.to_string());
        self.focus = Focus::Dialog;
        self.pending_op = PendingOp::None;
        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
            title,
            body,
            vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Confirm)],
        )));
    }

    fn open_save_as_dialog(&mut self, pending_op: PendingOp) {
        self.focus = Focus::Dialog;
        self.pending_op = pending_op;
        let buffer = self.buffers.get(self.active_buffer);
        let current_path = buffer.and_then(|b| b.path.as_ref());
        let current_enc = buffer.map(|b| b.encoding).unwrap_or(Encoding::Utf8);
        let default_ext = buffer
            .and_then(|b| {
                if let Some(h) = &b.syntax_highlighter {
                    if h.def.meta.name.to_lowercase() == "markdown" {
                        return Some(".md");
                    }
                }
                None
            })
            .unwrap_or(".txt");
        self.current_dialog = Some(Box::new(dialog::SaveAsDialog::new(
            current_path,
            Some(default_ext),
            current_enc,
            &self.i18n,
        )));
    }

    fn reopen_active_buffer_with_encoding(&mut self, enc: Encoding) {
        let Some(path) = self
            .buffers
            .get(self.active_buffer)
            .and_then(|b| b.path.clone())
        else {
            return;
        };
        match Editor::read_reload_payload_with_encoding(&path, enc) {
            Ok(payload) => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.apply_reload_payload(payload);
                }
                self.update_active_outline();
                self.refresh_menus();
                self.recompute_layout();
            }
            Err(err) => {
                let (title, body) = zee_core::buffer::format_open_file_error(&err, &path, &self.i18n);
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::None;
                self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                    title,
                    body,
                    vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Confirm)],
                )));
            }
        }
    }

    fn open_menu(&mut self, idx: usize) {
        self.focus = Focus::Menu;
        self.active_menu = Some(idx);
        self.selected_item = 0;
        self.submenu_stack.clear();
    }

    fn close_menu(&mut self) {
        if self.focus == Focus::Menu {
            self.focus = Focus::Editor;
        }
        self.active_menu = None;
        self.submenu_stack.clear();
        self.needs_clear = true;
    }

    fn handle_menu_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if let Some((_, parent_selected)) = self.submenu_stack.pop() {
                    self.selected_item = parent_selected;
                } else {
                    self.close_menu();
                }
            }
            KeyCode::Left => {
                if let Some((_, parent_selected)) = self.submenu_stack.pop() {
                    self.selected_item = parent_selected;
                } else {
                    if let Some(idx) = self.active_menu {
                        let next_idx = if idx == 0 { self.menus.len() - 1 } else { idx - 1 };
                        self.open_menu(next_idx);
                    }
                }
            }
            KeyCode::Right => {
                // Check if current item has a submenu
                let is_submenu = {
                    let menu = self.get_current_active_menu();
                    matches!(menu.items.get(self.selected_item), Some(MenuItem::Submenu { .. }))
                };
                if is_submenu {
                    self.submenu_stack.push((self.active_menu.unwrap(), self.selected_item));
                    self.selected_item = 0;
                } else {
                    if let Some(idx) = self.active_menu {
                        let next_idx = (idx + 1) % self.menus.len();
                        self.open_menu(next_idx);
                    }
                }
            }
            KeyCode::Up => {
                let items_len = self.get_current_active_menu().items.len();
                loop {
                    self.selected_item = if self.selected_item == 0 {
                        items_len - 1
                    } else {
                        self.selected_item - 1
                    };
                    let is_separator = {
                        let menu = self.get_current_active_menu();
                        matches!(menu.items[self.selected_item], MenuItem::Separator)
                    };
                    if !is_separator {
                        break;
                    }
                }
            }
            KeyCode::Down => {
                let items_len = self.get_current_active_menu().items.len();
                loop {
                    self.selected_item = (self.selected_item + 1) % items_len;
                    let is_separator = {
                        let menu = self.get_current_active_menu();
                        matches!(menu.items[self.selected_item], MenuItem::Separator)
                    };
                    if !is_separator {
                        break;
                    }
                }
            }
            KeyCode::Enter => {
                let item = self.get_current_active_menu().items[self.selected_item].clone();
                match item {
                    MenuItem::Action { action, .. } | MenuItem::Toggle { action, .. } => {
                        self.perform_action(action);
                        if self.current_dialog.is_none() && self.focus == Focus::Menu {
                            self.focus = Focus::Editor;
                        }
                        self.active_menu = None;
                        self.submenu_stack.clear();
                        self.needs_clear = true;
                    }
                    MenuItem::Submenu { .. } => {
                        self.submenu_stack.push((self.active_menu.unwrap(), self.selected_item));
                        self.selected_item = 0;
                    }
                    MenuItem::Separator => {}
                }
            }
            _ => {}
        }
    }

    fn get_current_active_menu(&self) -> &Menu {
        let mut menu = &self.menus[self.active_menu.unwrap_or(0)];
        for (_m_idx, i_idx) in &self.submenu_stack {
            if let MenuItem::Submenu { menu: ref sub, .. } = menu.items[*i_idx] {
                menu = sub;
            }
        }
        menu
    }

    fn move_cursor_vup(&mut self, extend_selection: bool) {
        let (_ex, _ey, ew, _eh) = self.layout.editor_bounds();
        let tab_size = self.config.tab_size;
        let buffer = &mut self.buffers[self.active_buffer];
        buffer.move_cursor_vup(ew as usize, tab_size, extend_selection);
    }

    fn move_cursor_vdown(&mut self, extend_selection: bool) {
        let (_ex, _ey, ew, _eh) = self.layout.editor_bounds();
        let tab_size = self.config.tab_size;
        let buffer = &mut self.buffers[self.active_buffer];
        buffer.move_cursor_vdown(ew as usize, tab_size, extend_selection);
    }

    pub fn open_path(&mut self, path: &std::path::Path) -> bool {
        if let Some(idx) = self.buffers.iter().position(|b| b.path.as_deref() == Some(path)) {
            self.active_buffer = idx;
            self.update_active_outline();
            self.refresh_menus();
            self.recompute_layout();
            return true;
        }

        match self.editor_from_file(path) {
            Ok(mut buffer) => {
                let syntax = self.detect_syntax(path);
                buffer.update_syntax(syntax);
                self.add_buffer(buffer);
                self.update_active_outline();
                self.refresh_menus();
                self.recompute_layout();
                true
            }
            Err(e) => {
                let (title, message) = zee_core::buffer::format_open_file_error(&e, path, &self.i18n);
                self.focus = Focus::Dialog;
                self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                    title,
                    message,
                    vec![(self.i18n.get("dialog.ok").to_string(), dialog::Action::Cancel)],
                )));
                false
            }
        }
    }

    pub fn save_buffer(&mut self, idx: usize) -> anyhow::Result<()> {
        if let Some(buffer) = self.buffers.get_mut(idx) {
            buffer.cleanup_on_save(self.config.trim_trailing_whitespace, self.config.ensure_final_newline);
            let res = buffer.save();
            if res.is_ok() {
                if let Some(path) = &buffer.path {
                    if zee_core::gdrive::GDriveManager::is_gdrive_path(path) {
                        zee_core::gdrive::GDriveManager::sync_in_background(path, None);
                    }
                }
            }
            res
        } else {
            anyhow::bail!("Buffer not found")
        }
    }

    pub fn save_as_buffer(&mut self, idx: usize, path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(buffer) = self.buffers.get_mut(idx) {
            buffer.cleanup_on_save_for_path(Some(path), self.config.trim_trailing_whitespace, self.config.ensure_final_newline);
            let res = buffer.save_as(path);
            if res.is_ok() {
                if zee_core::gdrive::GDriveManager::is_gdrive_path(path) {
                    zee_core::gdrive::GDriveManager::sync_in_background(path, None);
                }
            }
            res
        } else {
            anyhow::bail!("Buffer not found")
        }
    }

    fn perform_action(&mut self, action: Action) {
        match action {
            Action::New => {
                // Explicitly creating a new buffer (Ctrl+T / Ctrl+N / File -> New) must always
                // open a new tab rather than reusing an empty untitled buffer.
                let mut editor = self.new_editor();
                editor.vi_mode = if self.config.vi_mode {
                    zee_core::ViMode::Normal
                } else {
                    zee_core::ViMode::Insert
                };
                self.buffers.push(editor);
                self.active_buffer = self.buffers.len() - 1;
                self.update_active_outline();
                self.recompute_layout();
            }
            Action::NewFromTemplate(id) => {
                let templates = zee_core::template::Template::load_all();
                if let Some(tpl) = templates.iter().find(|t| t.id == id) {
                    let (content, cursor_offset) = tpl.expand(None);
                    let mut buffer = self.new_editor();
                    buffer.insert(0, &content);
                    buffer.cursor = cursor_offset.min(buffer.rope.len_chars());
                    buffer.selection = None;
                    buffer.selection_anchor = None;

                    if !tpl.extension.is_empty() {
                        let ext_clean = tpl.extension.trim_start_matches('.');
                        if let Some(def) = self.syntax_defs.iter().find(|s| s.meta.extensions.iter().any(|e| e == ext_clean)) {
                            if let Ok(highlighter) = zee_core::syntax::SyntaxHighlighter::new(def.clone()) {
                                buffer.update_syntax(Some(highlighter));
                            }
                        }
                    }

                    self.add_buffer(buffer);
                    self.update_active_outline();
                    self.refresh_menus();
                    self.recompute_layout();
                }
            }
            Action::OpenTemplatesFolder => {
                if let Some(dir) = zee_core::template::Template::templates_dir() {
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = zee_core::selfupdate::open_url(&dir.to_string_lossy());
                }
            }
            Action::Open => {
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::Open;
                self.current_dialog = Some(Box::new(dialog::OpenDialog::new(Some(&self.sidebar.file_tree.root_path), &self.i18n)));
            }
            Action::OpenGoogleDrive => {
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::Open;
                self.current_dialog = Some(Box::new(dialog::GoogleDriveDialog::new(&self.i18n)));
            }
            Action::ReloadFile => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if buffer.is_modified() {
                        self.focus = Focus::Dialog;
                        self.pending_op = PendingOp::Reload;
                        let filename = buffer.path.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy()).unwrap_or_else(|| std::borrow::Cow::Borrowed(self.i18n.get("status.no_name")));
                        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                            self.i18n.get("dialog.unsaved_changes_title").to_string(),
                            self.i18n.get("dialog.unsaved_changes").replace("{filename}", &filename),
                            vec![
                                (self.i18n.get("dialog.save").to_string(), dialog::Action::Save),
                                (self.i18n.get("dialog.dont_save").to_string(), dialog::Action::DontSave),
                                (self.i18n.get("dialog.cancel").to_string(), dialog::Action::Cancel),
                            ]
                        )));
                        return;
                    } else {
                        let _ = buffer.reload_from_disk();
                        self.update_active_outline();
                        self.recompute_layout();
                    }
                }
            }
            Action::OpenRecent(path) => {
                self.open_path(&path);
            }
            Action::ClearRecent => {
                let mut recent = zee_core::recent::RecentFiles::load();
                recent.clear();
                self.refresh_menus();
            }
            Action::Save => {
                let needs_save_as = if let Some(buffer) = self.buffers.get(self.active_buffer) {
                    buffer.path.is_none()
                } else {
                    false
                };
                if needs_save_as {
                    self.perform_action(Action::SaveAs);
                } else if let Err(err) = self.save_buffer(self.active_buffer) {
                    self.show_save_error(&err);
                }
            }
            Action::SaveAs => {
                self.open_save_as_dialog(PendingOp::SaveAs);
            }
            Action::Close => {
                if let Some(buffer) = self.buffers.get(self.active_buffer) {
                    if buffer.is_modified() {
                        self.focus = Focus::Dialog;
                        self.pending_op = PendingOp::Close;
                        let filename = buffer.path.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy()).unwrap_or_else(|| std::borrow::Cow::Borrowed(self.i18n.get("status.no_name")));
                        self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                            self.i18n.get("dialog.unsaved_changes_title").to_string(),
                            self.i18n.get("dialog.unsaved_changes").replace("{filename}", &filename),
                            vec![
                                (self.i18n.get("dialog.save").to_string(), dialog::Action::Save),
                                (self.i18n.get("dialog.dont_save").to_string(), dialog::Action::DontSave),
                                (self.i18n.get("dialog.cancel").to_string(), dialog::Action::Cancel),
                            ]
                        )));
                        return;
                    }
                }
                self.force_close_active_buffer();
            }
            Action::Find => {
                self.find_panel.is_replace_mode = false;
                self.layout.panel_height = 2;
                self.focus = Focus::Panel;
                self.find_panel.focused_field = crate::widgets::find_panel::PanelField::FindInput;
                self.recompute_layout();
                self.run_search();
            }
            Action::FindNext => {
                if let Some(buffer) = self.buffers.get(self.active_buffer) {
                    if buffer.find_results.is_empty() && self.layout.panel_height == 0 {
                        self.perform_action(Action::Find);
                        return;
                    }
                }
                self.find_next();
            }
            Action::FindPrev => {
                if let Some(buffer) = self.buffers.get(self.active_buffer) {
                    if buffer.find_results.is_empty() && self.layout.panel_height == 0 {
                        self.perform_action(Action::Find);
                        return;
                    }
                }
                self.find_prev();
            }
            Action::Replace => {
                self.find_panel.is_replace_mode = true;
                self.layout.panel_height = 3;
                self.focus = Focus::Panel;
                self.find_panel.focused_field = crate::widgets::find_panel::PanelField::FindInput;
                self.recompute_layout();
                self.run_search();
            }
            Action::GoToLine => {
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::None;
                self.current_dialog = Some(Box::new(dialog::GoToLineDialog::new(&self.i18n)));
            }
            Action::FuzzyFinder => {
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::None;
                self.current_dialog = Some(Box::new(dialog::FuzzyFinderDialog::new(&self.sidebar.file_tree.root_path, &self.i18n)));
            }
            Action::ProjectSearch => {
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::None;
                self.current_dialog = Some(Box::new(dialog::ProjectSearchDialog::new(&self.sidebar.file_tree.root_path, &self.i18n)));
            }
            Action::ConvertTabsToSpaces => {
                let tab_size = self.config.tab_size;
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.convert_tabs_to_spaces(tab_size);
                    self.recompute_layout();
                }
            }
            Action::ConvertSpacesToTabs => {
                let tab_size = self.config.tab_size;
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.convert_spaces_to_tabs(tab_size);
                    self.recompute_layout();
                }
            }
            Action::Exit => {
                if let Some((idx, buffer)) = self.buffers.iter().enumerate().find(|(_, b)| b.is_modified()) {
                    self.active_buffer = idx; // Switch to the modified buffer to show it
                    self.focus = Focus::Dialog;
                    self.pending_op = PendingOp::Exit;
                    let filename = buffer.path.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy()).unwrap_or_else(|| std::borrow::Cow::Borrowed(self.i18n.get("status.no_name")));
                    self.current_dialog = Some(Box::new(dialog::MessageDialog::new(
                        self.i18n.get("dialog.unsaved_changes_title").to_string(),
                        self.i18n.get("dialog.unsaved_changes").replace("{filename}", &filename),
                        vec![
                            (self.i18n.get("dialog.save").to_string(), dialog::Action::Save),
                            (self.i18n.get("dialog.dont_save").to_string(), dialog::Action::DontSave),
                            (self.i18n.get("dialog.cancel").to_string(), dialog::Action::Cancel),
                        ]
                    )));
                    self.recompute_layout();
                    return;
                }
                self.running = false;
            }

            Action::Undo => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.undo();
                }
                self.ensure_cursor_visible();
            }
            Action::Redo => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.redo();
                }
                self.ensure_cursor_visible();
            }
            Action::SelectAll => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.select_all();
                }
            }
            Action::ToggleComment => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.toggle_comment();
                }
                self.ensure_cursor_visible();
            }
            Action::Copy => {
                if let Some(buffer) = self.buffers.get(self.active_buffer) {
                    if let Some(range) = buffer.selection.clone() {
                        let text = buffer.rope.slice(range).to_string();
                        let _ = clipboard::set_clipboard(&text);
                    }
                }
            }
            Action::Cut => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    if let Some(range) = buffer.selection.clone() {
                        let text = buffer.rope.slice(range.clone()).to_string();
                        let _ = clipboard::set_clipboard(&text);
                        buffer.delete(range);
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    }
                }
                self.ensure_cursor_visible();
            }
            Action::Paste => {
                if let Some(text) = clipboard::get_clipboard() {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        if let Some(range) = buffer.selection.clone() {
                            buffer.delete(range);
                        }
                        buffer.insert(buffer.cursor, &text);
                        buffer.selection = None;
                        buffer.selection_anchor = None;
                    }
                }
                self.ensure_cursor_visible();
            }
            Action::FormatDocument => {
                self.apply_plugin_transform("format_json");
            }
            Action::SortLines => {
                self.apply_plugin_transform("sort_lines");
            }
            Action::PluginCommand(ref cmd) => {
                self.apply_plugin_transform(cmd);
            }
            Action::ToggleSidebar => {
                self.sidebar.toggle_visibility();
                self.config.sidebar = self.sidebar.visible;
                let _ = Config::write_key("sidebar", &self.config.sidebar.to_string());
                if !self.sidebar.visible && self.focus == Focus::Sidebar {
                    self.focus = Focus::Editor;
                }
                self.refresh_menus();
                self.recompute_layout();
                self.needs_clear = true;
            }
            Action::ToggleOutline => {
                if !self.sidebar.visible {
                    self.sidebar.set_visible(true);
                    self.config.sidebar = true;
                    let _ = Config::write_key("sidebar", "true");
                }
                self.sidebar.active_tab = crate::widgets::sidebar::SidebarTab::Outline;
                self.focus = Focus::Sidebar;
                self.refresh_menus();
                self.recompute_layout();
            }
            Action::ToggleLineNumbers => {
                self.config.line_numbers = !self.config.line_numbers;
                let _ = Config::write_key("line_numbers", &self.config.line_numbers.to_string());
                self.refresh_menus();
                self.recompute_layout();
            }
            Action::ToggleWordWrap => {
                self.config.word_wrap = !self.config.word_wrap;
                let _ = Config::write_key("word_wrap", &self.config.word_wrap.to_string());
                self.refresh_menus();
            }
            Action::ToggleViMode => {
                if self.layout.panel_height > 0 {
                    self.layout.panel_height = 0;
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.search_status = None;
                    }
                }
                if self.focus != Focus::Dialog {
                    self.active_menu = None;
                    self.submenu_stack.clear();
                    self.focus = Focus::Editor;
                }

                self.config.vi_mode = !self.config.vi_mode;
                self.refresh_menus();
                
                for b in self.buffers.iter_mut() {
                    b.vi_mode = if self.config.vi_mode { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                    b.selection = None;
                    b.selection_anchor = None;
                }
                self.is_vi_cmd_mode = false;
                self.vi_cmd.clear();
                self.vi_message = None;
                self.recompute_layout();
                self.needs_clear = true;
            }

            Action::ToggleTrimTrailingWhitespace => {
                self.config.trim_trailing_whitespace = !self.config.trim_trailing_whitespace;
                let _ = Config::write_key("trim_trailing_whitespace", &self.config.trim_trailing_whitespace.to_string());
                self.refresh_menus();
            }
            Action::ToggleEnsureFinalNewline => {
                self.config.ensure_final_newline = !self.config.ensure_final_newline;
                let _ = Config::write_key("ensure_final_newline", &self.config.ensure_final_newline.to_string());
                self.refresh_menus();
            }
            Action::About => {
                self.focus = Focus::Dialog;
                self.current_dialog = Some(Box::new(dialog::AboutDialog::new(&self.i18n)));
            }
            Action::CheckForUpdates => {
                self.focus = Focus::Dialog;
                self.current_dialog = Some(Box::new(dialog::UpdateDialog::new(&self.i18n, self.config.include_prerelease)));
            }
            Action::ReopenWithEncoding(enc) => {
                if let Some(buffer) = self.buffers.get(self.active_buffer) {
                    if buffer.path.is_none() {
                        return;
                    }
                    if buffer.is_modified() {
                        self.target_encoding = Some(enc);
                        self.focus = Focus::Dialog;
                        self.pending_op = PendingOp::None;
                        self.current_dialog = Some(Box::new(dialog::ReopenConfirmationDialog::new(&self.i18n)));
                    } else {
                        self.target_encoding = None;
                        self.reopen_active_buffer_with_encoding(enc);
                    }
                }
            }
            Action::ConvertToEncoding(enc) => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.encoding = enc;
                    buffer.modified_since_save = true;
                }
                self.refresh_menus();
            }
            Action::SetLineEnding(le) => {
                if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                    buffer.line_ending = le;
                    buffer.modified_since_save = true;
                }
                self.refresh_menus();
            }
            Action::SetTheme(theme_id) => {
                if let Some(theme) = self.themes.iter().find(|t| t.meta.name.to_lowercase().replace(" ", "-") == theme_id) {
                    self.theme = theme.clone();
                    self.config.theme = theme_id;
                    let _ = Config::write_key("theme", &self.config.theme);
                    self.refresh_menus();
                }
            }
            Action::SetSyntax(syntax_name) => {
                if let Some(syntax_def) = self.syntax_defs.iter().find(|s| s.meta.name.eq_ignore_ascii_case(&syntax_name)) {
                    if let Ok(highlighter) = zee_core::syntax::SyntaxHighlighter::new(syntax_def.clone()) {
                        if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                            buffer.update_syntax(Some(highlighter));
                        }
                    }
                } else if syntax_name.eq_ignore_ascii_case("Plain Text") {
                    if let Some(buffer) = self.buffers.get_mut(self.active_buffer) {
                        buffer.update_syntax(None);
                    }
                }
                self.refresh_menus();
            }
            Action::SetLanguage(lang_id) => {
                self.config.language = lang_id.clone();
                let _ = Config::write_key("language", &self.config.language);
                self.i18n = I18n::load(&self.config.language);
                self.refresh_menus();
                self.recompute_layout();
            }
            Action::OpenSettings => {
                self.open_settings_dialog();
            }
            Action::OpenFolder => {
                self.active_menu = None;
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::OpenFolder;
                self.current_dialog = Some(Box::new(dialog::OpenFolderDialog::new(Some(&self.sidebar.file_tree.root_path), &self.i18n)));
            }
            Action::ToggleFiles => {
                if !self.sidebar.visible {
                    self.sidebar.set_visible(true);
                    self.config.sidebar = true;
                    let _ = Config::write_key("sidebar", "true");
                }
                self.sidebar.active_tab = crate::widgets::sidebar::SidebarTab::Files;
                self.focus = Focus::Sidebar;
                self.refresh_menus();
                self.recompute_layout();
            }
            Action::RefreshFileTree => {
                self.sidebar.refresh_files();
            }
            Action::ManagePlugins => {
                self.sidebar.ensure_plugins_loaded();
                self.plugin_manifests = self.sidebar.plugin_manager.all_manifests();
                self.refresh_menus();
                self.focus = Focus::Dialog;
                self.current_dialog = Some(Box::new(dialog::PluginManagerDialog::new(
                    &self.sidebar.plugin_manager,
                    Some(&self.config.plugin_registries),
                    &self.i18n,
                )));
            }
            Action::OpenPluginsFolder => {
                if let Some(dir) = zee_core::plugin::PluginManager::plugins_dir() {
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = zee_core::selfupdate::open_url(&dir.to_string_lossy());
                }
            }
            Action::ExportConfig => {
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::ExportConfig;
                self.current_dialog = Some(Box::new(dialog::SaveAsDialog::new(
                    Some(&std::path::PathBuf::from("zee-config.zip")),
                    Some(".zip"),
                    Encoding::Utf8,
                    &self.i18n,
                )));
            }
            Action::ExportAll => {
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::ExportAll;
                self.current_dialog = Some(Box::new(dialog::SaveAsDialog::new(
                    Some(&std::path::PathBuf::from("zee-backup.zip")),
                    Some(".zip"),
                    Encoding::Utf8,
                    &self.i18n,
                )));
            }
            Action::ImportConfig => {
                self.focus = Focus::Dialog;
                self.pending_op = PendingOp::ImportConfig;
                self.current_dialog = Some(Box::new(dialog::OpenDialog::new(Some(&self.sidebar.file_tree.root_path), &self.i18n)));
            }
            _ => {} // TODO: other actions
        }
    }

    pub fn open_settings_dialog(&mut self) {
        let dialog = crate::widgets::dialog::SettingsDialog::new(
            self.config.clone(),
            &self.themes,
            &self.i18n,
        );
        self.current_dialog = Some(Box::new(dialog));
        self.focus = Focus::Dialog;
    }

    fn mouse_to_buffer_pos(&self, x: u16, y: u16) -> Option<usize> {
        let (ex, ey, ew, eh) = self.layout.editor_bounds();
        if x < ex || x >= ex + ew || y < ey || y >= ey + eh {
            return None;
        }

        let buffer = &self.buffers[self.active_buffer];
        let tab_size = self.config.tab_size;

        if self.config.word_wrap {
            let mut current_row = 0;
            let target_row = (y - ey) as usize;
            let mut logical_line_idx = buffer.scroll_row;
            let mut vrow_offset = buffer.scroll_vrow;

            while logical_line_idx < buffer.line_count() {
                let wraps = buffer.wrap_line(logical_line_idx, ew as usize, tab_size);
                for (_v_idx, range) in wraps.iter().enumerate().skip(vrow_offset) {
                    if current_row == target_row {
                        // Found the visual line!
                        let target_vcol = (x - ex) as usize;
                        return Some(buffer.get_char_at_vcol(logical_line_idx, range.clone(), target_vcol, tab_size));
                    }
                    current_row += 1;
                    if current_row > target_row { break; }
                }
                if current_row > target_row { break; }
                logical_line_idx += 1;
                vrow_offset = 0;
            }
            Some(buffer.rope.len_chars())
        } else {
            let line_idx = buffer.scroll_row + (y - ey) as usize;
            if line_idx >= buffer.line_count() {
                return Some(buffer.rope.len_chars());
            }

            let line = buffer.line(line_idx);
            let mut visual_x = 0;
            let mut char_idx = buffer.rope.line_to_char(line_idx);
            let target_visual_x = buffer.scroll_col + (x - ex) as usize;

            for c in line.chars() {
                let char_w = if c == '\t' {
                    tab_size - (visual_x % tab_size)
                } else {
                    c.width().unwrap_or(0)
                };

                if visual_x + char_w > target_visual_x {
                    return Some(char_idx);
                }
                
                visual_x += char_w;
                char_idx += 1;
                
                if c == '\n' || c == '\r' {
                    return Some(char_idx.saturating_sub(1));
                }
            }
            
            Some(char_idx)
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        let now = Instant::now();
        let (x, y) = (mouse.column, mouse.row);

        // Modal dialog ALWAYS captures all mouse events!
        if self.focus == Focus::Dialog || self.current_dialog.is_some() {
            self.focus = Focus::Dialog;
            if let Some(ref mut dialog) = self.current_dialog {
                let (dx, dy, dw, dh) = self.layout.dialog_bounds(dialog.dimensions());
                let result = dialog.handle_mouse(mouse, dx, dy, dw, dh);
                self.handle_dialog_result(result);
            }
            return;
        }

        match mouse.kind {
            MouseEventKind::Down(event::MouseButton::Left) | MouseEventKind::Down(event::MouseButton::Middle) => {
                if now.duration_since(self.last_click_time) < Duration::from_millis(300)
                    && self.last_click_pos == (x, y)
                {
                    self.click_count = (self.click_count % 3) + 1;
                } else {
                    self.click_count = 1;
                }
                self.last_click_time = now;
                self.last_click_pos = (x, y);

                let is_middle = mouse.kind == MouseEventKind::Down(event::MouseButton::Middle);
                let is_shift = mouse.modifiers.contains(KeyModifiers::SHIFT);

                // Handle Menu interaction (Left click only)
                if !is_middle && self.focus == Focus::Menu {
                    for (rx, ry, rw, rh, depth, item_idx) in self.dropdown_rects.iter().rev() {
                        if x >= *rx && x < *rx + *rw && y >= *ry && y < *ry + *rh {
                            if *depth <= self.submenu_stack.len() {
                                self.submenu_stack.truncate(*depth);
                                self.selected_item = *item_idx;
                                let menu = self.get_current_active_menu();
                                let item = menu.items[self.selected_item].clone();
                                match item {
                                    MenuItem::Action { action, .. } | MenuItem::Toggle { action, .. } => {
                                        self.perform_action(action);
                                        if self.current_dialog.is_none() && self.focus == Focus::Menu {
                                            self.focus = Focus::Editor;
                                        }
                                        self.active_menu = None;
                                        self.submenu_stack.clear();
                                        self.needs_clear = true;
                                    }
                                    MenuItem::Submenu { .. } => {
                                        self.submenu_stack.push((self.active_menu.unwrap(), self.selected_item));
                                        self.selected_item = 0;
                                    }
                                    MenuItem::Separator => {}
                                }
                                return;
                            }
                        }
                    }
                }

                let (mx, my, mw, mh) = self.layout.menu_bounds();
                let (_tx, ty, _tw, th) = self.layout.tab_bounds();
                if y >= my && y < my + mh {
                    // Menu Bar
                    if !is_middle {
                        if let Some(ref ver) = self.available_update {
                            let badge = format!("[⬆ v{}]", ver);
                            let b_len = unicode_width::UnicodeWidthStr::width(badge.as_str()) as u16;
                            if mw > b_len + 2 {
                                let badge_x = mx + mw - b_len - 1;
                                if x >= badge_x && x < badge_x + b_len {
                                    self.perform_action(Action::CheckForUpdates);
                                    return;
                                }
                            }
                        }

                        for (idx, (_label, start, end)) in self.layout.menu_bar_items.iter().enumerate() {
                            if x >= *start && x < *end {
                                self.open_menu(idx);
                                return;
                            }
                        }
                    }
                    if self.focus == Focus::Menu {
                        self.close_menu();
                    }
                } else if y >= ty && y < ty + th {
                    // Tab Bar
                    if self.focus == Focus::Menu {
                        self.close_menu();
                    }
                    for (idx, start, end) in &self.layout.tab_rects {
                        if x >= *start && x < *end {
                            if is_middle {
                                self.active_buffer = *idx;
                                self.perform_action(Action::Close);
                            } else {
                                if x >= *end - 3 && x < *end - 1 {
                                    self.active_buffer = *idx;
                                    self.perform_action(Action::Close);
                                } else {
                                    self.active_buffer = *idx;
                                    self.update_active_outline();
                                    self.refresh_menus();
                                    self.recompute_layout();
                                    if self.layout.panel_height > 0 {
                                        self.run_search();
                                    }
                                }
                            }
                            return;
                        }
                    }
                } else if y >= self.height.saturating_sub(self.layout.status_height) {
                    // Status Bar
                    if self.focus == Focus::Menu {
                        self.close_menu();
                    }
                } else {
                    // Sidebar
                    let (sx, sy, sw, sh) = self.layout.sidebar_bounds();
                    if sw > 0 && x >= sx && x < sx + sw && y >= sy && y < sy + sh {
                        if self.focus == Focus::Menu {
                            self.close_menu();
                        }
                        let rel_x = x - sx;
                        let rel_y = y - sy;
                        self.focus = Focus::Sidebar;
                        let action = self.sidebar.handle_click(rel_x, rel_y, self.layout.is_right_sidebar, sw, sh as usize);
                        match action {
                            crate::widgets::sidebar::SidebarAction::OpenFile(path) => {
                                self.open_or_switch_to_file(path);
                                if self.current_dialog.is_none() {
                                    self.focus = Focus::Editor;
                                }
                            }
                            crate::widgets::sidebar::SidebarAction::JumpToLine(line) => {
                                if let Some(buf) = self.buffers.get_mut(self.active_buffer) {
                                    let line_idx = line.min(buf.line_count().saturating_sub(1));
                                    buf.cursor = buf.rope.line_to_char(line_idx);
                                    buf.scroll_row = line_idx.saturating_sub(5);
                                    buf.selection = None;
                                    buf.selection_anchor = None;
                                }
                                self.ensure_cursor_visible();
                                self.focus = Focus::Editor;
                            }
                            crate::widgets::sidebar::SidebarAction::ToggleHidden => {
                                let new_val = self.sidebar.toggle_show_hidden();
                                self.config.show_hidden = new_val;
                                let _ = zee_core::Config::save_show_hidden(new_val);
                            }
                            crate::widgets::sidebar::SidebarAction::None => {}
                        }
                        return;
                    }

                    // Find / Replace Panel
                    let (px, py, pw, ph) = self.layout.panel_bounds();
                    if ph > 0 && x >= px && x < px + pw && y >= py && y < py + ph {
                        if self.focus == Focus::Menu {
                            self.close_menu();
                        }
                        self.handle_panel_click(x, y);
                        return;
                    }

                    // Editor or Panel
                    if self.focus == Focus::Menu {
                        self.close_menu();
                    } else {
                        let (gx, gy, gw, gh) = self.layout.gutter_bounds();
                        if x >= gx && x < gx + gw && y >= gy && y < gy + gh {
                            // Gutter click (account for wrapped visual rows when word_wrap is enabled)
                            let line_idx = if self.config.word_wrap {
                                let (_ex, ey, ew, _eh) = self.layout.editor_bounds();
                                let click_row = y.saturating_sub(ey) as usize;
                                let tab_size = self.config.tab_size.max(1);
                                let buffer = &self.buffers[self.active_buffer];
                                let mut vrow_acc = 0usize;
                                let mut found = buffer.line_count().saturating_sub(1);
                                for l in buffer.scroll_row..buffer.line_count() {
                                    let wraps = buffer.wrap_line(l, (ew as usize).max(1), tab_size);
                                    let skip = if l == buffer.scroll_row { buffer.scroll_vrow } else { 0 };
                                    let count = wraps.len().saturating_sub(skip);
                                    if click_row < vrow_acc + count {
                                        found = l;
                                        break;
                                    }
                                    vrow_acc += count;
                                }
                                found
                            } else {
                                self.buffers[self.active_buffer].scroll_row + (y - gy) as usize
                            };
                            let buffer = &mut self.buffers[self.active_buffer];
                            buffer.select_line(line_idx);
                            self.focus = Focus::Editor;
                            return;
                        }

                        if let Some(pos) = self.mouse_to_buffer_pos(x, y) {
                            self.focus = Focus::Editor;
                            let buffer = &mut self.buffers[self.active_buffer];
                            if is_shift {
                                buffer.ensure_selection();
                                buffer.cursor = pos;
                                buffer.update_selection();
                            } else {
                                match self.click_count {
                                    1 => {
                                        buffer.cursor = pos;
                                        buffer.selection = None;
                                        buffer.selection_anchor = Some(pos);
                                    }
                                    2 => buffer.select_word(pos),
                                    3 => {
                                        let line = buffer.rope.char_to_line(pos);
                                        buffer.select_line(line);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            MouseEventKind::Drag(event::MouseButton::Left) => {
                let (ex, ey, ew, eh) = self.layout.editor_bounds();
                if ew > 0 && eh > 0 {
                    let buffer = &mut self.buffers[self.active_buffer];
                    if y < ey && buffer.scroll_row > 0 {
                        buffer.scroll_row = buffer.scroll_row.saturating_sub(1);
                    } else if y >= ey + eh && buffer.scroll_row + (eh as usize) < buffer.line_count() {
                        buffer.scroll_row += 1;
                    }

                    let clamped_x = x.clamp(ex, ex + ew - 1);
                    let clamped_y = y.clamp(ey, ey + eh - 1);
                    if let Some(pos) = self.mouse_to_buffer_pos(clamped_x, clamped_y) {
                        let buffer = &mut self.buffers[self.active_buffer];
                        if buffer.selection_anchor.is_none() {
                            buffer.selection_anchor = Some(buffer.cursor);
                        }
                        buffer.cursor = pos;
                        buffer.update_selection();
                    }
                }
            }
            MouseEventKind::Down(event::MouseButton::Right) => {
                let (sx, sy, sw, sh) = self.layout.sidebar_bounds();
                if sw > 0 && x >= sx && x < sx + sw && y >= sy && y < sy + sh {
                    let rel_x = x - sx;
                    let rel_y = y - sy;
                    self.focus = Focus::Sidebar;
                    if let Some((path, is_dir)) = self.sidebar.item_at_click(rel_x, rel_y, sh as usize) {
                        self.current_dialog = Some(Box::new(dialog::FileContextMenuDialog::new(
                            path,
                            is_dir,
                            self.sidebar.file_tree.show_hidden,
                            &self.i18n,
                        )));
                        self.focus = Focus::Dialog;
                    }
                    return;
                }
            }
            MouseEventKind::Up(event::MouseButton::Left) => {
                let buffer = &mut self.buffers[self.active_buffer];
                if buffer.selection.is_none() {
                    buffer.selection_anchor = None;
                }
            }
            MouseEventKind::ScrollUp => {
                let (sx, sy, sw, sh) = self.layout.sidebar_bounds();
                if sw > 0 && x >= sx && x < sx + sw && y >= sy && y < sy + sh {
                    self.sidebar.select_prev(sh.saturating_sub(1) as usize);
                    return;
                }
                let is_shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
                let (_ex, _ey, ew, _eh) = self.layout.editor_bounds();
                let tab_size = self.config.tab_size.max(1);
                let buffer = &mut self.buffers[self.active_buffer];
                if is_shift {
                    if !self.config.word_wrap && buffer.scroll_col > 0 {
                        buffer.scroll_col = buffer.scroll_col.saturating_sub(4);
                    }
                } else if self.config.word_wrap {
                    if buffer.scroll_vrow > 0 {
                        buffer.scroll_vrow -= 1;
                    } else if buffer.scroll_row > 0 {
                        buffer.scroll_row -= 1;
                        let wraps = buffer.wrap_line(buffer.scroll_row, (ew as usize).max(1), tab_size);
                        buffer.scroll_vrow = wraps.len().saturating_sub(1);
                    }
                } else if buffer.scroll_row > 0 {
                    buffer.scroll_row -= 1;
                    buffer.scroll_vrow = 0;
                }
            }
            MouseEventKind::ScrollDown => {
                let (sx, sy, sw, sh) = self.layout.sidebar_bounds();
                if sw > 0 && x >= sx && x < sx + sw && y >= sy && y < sy + sh {
                    self.sidebar.select_next(sh.saturating_sub(1) as usize);
                    return;
                }
                let is_shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
                let (_ex, _ey, ew, eh) = self.layout.editor_bounds();
                let tab_size = self.config.tab_size.max(1);
                let buffer = &mut self.buffers[self.active_buffer];
                if is_shift {
                    if !self.config.word_wrap {
                        buffer.scroll_col += 4;
                    }
                } else if self.config.word_wrap {
                    let mut remaining_vrows = 0usize;
                    for l in buffer.scroll_row..buffer.line_count() {
                        let wraps = buffer.wrap_line(l, (ew as usize).max(1), tab_size);
                        let skip = if l == buffer.scroll_row { buffer.scroll_vrow } else { 0 };
                        remaining_vrows += wraps.len().saturating_sub(skip);
                        if remaining_vrows > eh as usize {
                            break;
                        }
                    }
                    if remaining_vrows > eh as usize {
                        let cur_wraps = buffer.wrap_line(buffer.scroll_row, (ew as usize).max(1), tab_size);
                        if buffer.scroll_vrow + 1 < cur_wraps.len() {
                            buffer.scroll_vrow += 1;
                        } else if buffer.scroll_row + 1 < buffer.line_count() {
                            buffer.scroll_row += 1;
                            buffer.scroll_vrow = 0;
                        }
                    }
                } else if buffer.scroll_row + (eh as usize) < buffer.line_count() {
                    buffer.scroll_row += 1;
                    buffer.scroll_vrow = 0;
                }
            }
            _ => {}
        }
    }

    pub fn render_to_writer<W: std::io::Write>(&mut self, writer: &mut W) -> Result<()> {
        // Keep gutter_width in sync if editing grew/shrank the buffer's line count digit width
        if let Some(buf) = self.buffers.get(self.active_buffer) {
            let expected_gw = if self.config.line_numbers {
                (buf.line_count().to_string().len() as u16).max(2) + 2
            } else {
                0
            };
            if self.layout.gutter_width != expected_gw {
                self.recompute_layout();
            }
        }
        if self.needs_clear {
            let _ = execute!(
                writer,
                crossterm::style::SetAttribute(crossterm::style::Attribute::Reset),
                crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
                crossterm::cursor::MoveTo(0, 0)
            );
            self.renderer.invalidate();
            self.needs_clear = false;
        }
        self.renderer.clear();
        
        // Render regions
        self.render_menu();
        self.render_tabs();
        if self.layout.panel_height > 0 {
            self.render_panel();
        }
        if self.sidebar.visible && self.layout.sidebar_width > 0 {
            self.render_sidebar();
        }
        self.render_editor();
        self.render_status();
        if self.config.vi_mode {
            self.render_command_line();
        }


        // Render open dropdowns
        self.dropdown_rects.clear();
        if let Some(idx) = self.active_menu {
            let start_x = self.layout.menu_bar_items[idx].1;
            let menu = self.menus[idx].clone();
            self.render_dropdown(start_x, 1, &menu, 0);
        }

        // Render dialog if active
        if let Some(ref dialog) = self.current_dialog {
            let (x, y, dw, dh) = self.layout.dialog_bounds(dialog.dimensions());
            dialog.render(&mut self.renderer, &self.theme, x, y, dw, dh);
        }

        // Pre-compute panel/dialog text-input cursor position so light themes can paint a
        // high-contrast software cursor cell before presenting the frame.
        let panel_cursor_pos = if self.active_menu.is_none()
            && !self.is_vi_cmd_mode
            && self.focus == Focus::Panel
            && self.current_dialog.is_none()
        {
            let (px, py, _pw, _ph) = self.layout.panel_bounds();
            let find_label = format!("{}: ", self.i18n.get("panel.find"));
            let rep_label = format!("{}: ", self.i18n.get("panel.replace"));
            let find_label_w: u16 = find_label.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let rep_label_w: u16 = rep_label.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
            let label_w = find_label_w.max(rep_label_w);
            let input_x = px + 1 + label_w;
            let cursor_x = match self.find_panel.focused_field {
                PanelField::FindInput => {
                    let text_w: u16 = self.find_panel.find_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
                    input_x + text_w.min(30)
                }
                PanelField::ReplaceInput => {
                    let text_w: u16 = self.find_panel.replace_text.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
                    input_x + text_w.min(30)
                }
                _ => 0,
            };
            let cursor_y = match self.find_panel.focused_field {
                PanelField::ReplaceInput => py + 1,
                _ => py,
            };
            if cursor_x > 0 && cursor_x < self.width && cursor_y < self.height {
                Some((cursor_x, cursor_y))
            } else {
                None
            }
        } else {
            None
        };

        let dialog_cursor_pos = if self.active_menu.is_none()
            && !self.is_vi_cmd_mode
            && (self.focus == Focus::Dialog || self.current_dialog.is_some())
        {
            self.current_dialog.as_ref().and_then(|dialog| {
                dialog.cursor_pos().map(|(dx, dy)| {
                    let (x, y, dw, dh) = self.layout.dialog_bounds(dialog.dimensions());
                    let cx = x.saturating_add(dx)
                        .min(x.saturating_add(dw.saturating_sub(2)))
                        .min(self.width.saturating_sub(1));
                    let cy = y.saturating_add(dy)
                        .min(y.saturating_add(dh.saturating_sub(1)))
                        .min(self.height.saturating_sub(1));
                    (cx, cy)
                })
            })
        } else {
            None
        };

        let use_light_panel_cursor = self.theme.meta.name != "Terminal Default"
            && Self::is_light_color(self.theme.ui.panel_bg);
        if let Some((cx, cy)) = panel_cursor_pos {
            if use_light_panel_cursor && cx < self.width && cy < self.height {
                let existing = self.renderer.get_cell(cx, cy).clone();
                self.renderer.set_cell(
                    cx,
                    cy,
                    Cell {
                        ch: existing.ch,
                        bg: self.to_ct_color(self.theme.editor.cursor),
                        fg: self.to_ct_color(self.theme.ui.panel_bg),
                        width: existing.width.max(1),
                        ..Default::default()
                    },
                );
            }
        }

        let use_light_dialog_cursor = self.theme.meta.name != "Terminal Default"
            && Self::is_light_color(self.theme.ui.dialog_bg);
        if let Some((cx, cy)) = dialog_cursor_pos {
            if use_light_dialog_cursor && cx < self.width && cy < self.height {
                let existing = self.renderer.get_cell(cx, cy).clone();
                self.renderer.set_cell(
                    cx,
                    cy,
                    Cell {
                        ch: existing.ch,
                        bg: self.to_ct_color(self.theme.editor.cursor),
                        fg: self.to_ct_color(self.theme.ui.dialog_bg),
                        width: existing.width.max(1),
                        ..Default::default()
                    },
                );
            }
        }

        self.renderer.present(writer)?;

        // Move terminal cursor to the logical cursor position for IME
        if self.active_menu.is_none() {
            // Software block cursor is already drawn in render_command_line for vi command mode
            if self.is_vi_cmd_mode {
                let (cx, cy, cw, ch) = self.layout.cmdline_bounds();
                if ch > 0 {
                    let mut cur_x = cx;
                    for c in self.vi_cmd.chars() {
                        if cur_x >= cx + cw { break; }
                        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
                        cur_x += w as u16;
                    }
                    if cur_x < cx + cw {
                        execute!(writer, cursor::Hide, cursor::MoveTo(cur_x, cy))?;
                    } else {
                        execute!(writer, cursor::Hide, cursor::MoveTo(0, 0))?;
                    }
                } else {
                    execute!(writer, cursor::Hide, cursor::MoveTo(0, 0))?;
                }
            } else if self.focus == Focus::Editor && self.current_dialog.is_none() {
                let buffer = &self.buffers[self.active_buffer];
                let is_insert_mode = if self.config.vi_mode {
                    buffer.vi_mode == zee_core::ViMode::Insert
                } else {
                    true
                };
                if let Some((rx, ry)) = self.cursor_screen_pos {
                    if is_insert_mode {
                        let (cr, cg, cb) = self.theme.editor.cursor.to_rgb_tuple();
                        write!(writer, "\x1b]12;#{:02x}{:02x}{:02x}\x07", cr, cg, cb)?;
                        if self.uses_software_insert_cursor() {
                            // Light theme software cursor is already rendered into the cell buffer
                            // using theme.editor.cursor (or ime_cursor_fg when IME is active); hide
                            // the terminal's hardware cursor so dark terminal profiles (e.g. macOS
                            // Terminal.app ignoring OSC 12) cannot wash it out, while keeping MoveTo
                            // positioned for IME candidate windows.
                            execute!(writer, cursor::Hide, cursor::MoveTo(rx, ry))?;
                        } else {
                            let style = if self.is_ime_active() {
                                crossterm::cursor::SetCursorStyle::BlinkingUnderScore
                            } else {
                                crossterm::cursor::SetCursorStyle::BlinkingBar
                            };
                            execute!(writer, style)?;
                            execute!(writer, cursor::Show, cursor::MoveTo(rx, ry))?;
                        }
                    } else {
                        // In Vi Normal/Visual mode, a high-contrast software block cursor is already
                        // rendered into the cell buffer using theme.editor.vi_command_cursor(); hide the terminal's
                        // hardware block cursor so the terminal profile's cursor color does not override it.
                        let (cr, cg, cb) = self.theme.editor.vi_command_cursor().to_rgb_tuple();
                        write!(writer, "\x1b]12;#{:02x}{:02x}{:02x}\x07", cr, cg, cb)?;
                        execute!(writer, cursor::Hide, cursor::MoveTo(rx, ry))?;
                    }
                } else {
                    execute!(writer, cursor::Hide, cursor::MoveTo(0, 0))?;
                }
            } else if self.focus == Focus::Panel && self.current_dialog.is_none() {
                if let Some((cursor_x, cursor_y)) = panel_cursor_pos {
                    let (cr, cg, cb) = self.theme.editor.cursor.to_rgb_tuple();
                    write!(writer, "\x1b]12;#{:02x}{:02x}{:02x}\x07", cr, cg, cb)?;
                    if use_light_panel_cursor {
                        execute!(writer, cursor::Hide, cursor::MoveTo(cursor_x, cursor_y))?;
                    } else {
                        execute!(writer, cursor::Show, cursor::MoveTo(cursor_x, cursor_y))?;
                    }
                } else {
                    execute!(writer, cursor::Hide, cursor::MoveTo(0, 0))?;
                }
            } else if self.focus == Focus::Dialog || self.current_dialog.is_some() {
                if let Some((cx, cy)) = dialog_cursor_pos {
                    let (cr, cg, cb) = self.theme.editor.cursor.to_rgb_tuple();
                    write!(writer, "\x1b]12;#{:02x}{:02x}{:02x}\x07", cr, cg, cb)?;
                    if use_light_dialog_cursor {
                        execute!(writer, cursor::Hide, cursor::MoveTo(cx, cy))?;
                    } else {
                        execute!(writer, cursor::Show, cursor::MoveTo(cx, cy))?;
                    }
                } else {
                    execute!(writer, cursor::Hide, cursor::MoveTo(0, 0))?;
                }
            } else {
                execute!(writer, cursor::Hide, cursor::MoveTo(0, 0))?;
            }
        } else {
            execute!(writer, cursor::Hide, cursor::MoveTo(0, 0))?;
        }
        writer.flush()?;
        Ok(())
    }

    fn render(&mut self, stdout: &mut Stdout) -> Result<()> {
        self.render_to_writer(stdout)
    }

    fn render_menu(&mut self) {
        let (x, y, w, _h) = self.layout.menu_bounds();
        let bg = self.to_ct_color(self.theme.ui.menu_bar_bg);
        let fg = self.to_ct_color(self.theme.ui.menu_bar_fg);
        let active_bg = self.to_ct_color(self.theme.ui.menu_item_active_bg);
        let active_fg = self.to_ct_color(self.theme.ui.menu_item_active_fg);
        
        // Background
        for dx in 0..w {
            self.renderer.set_cell(x + dx, y, Cell {
                ch: ' ',
                bg,
                ..Default::default()
            });
        }

        // Menu items
        for (idx, (label, start, end)) in self.layout.menu_bar_items.iter().enumerate() {
            let is_active = self.active_menu == Some(idx);
            let item_bg = if is_active { active_bg } else { bg };
            let item_fg = if is_active { active_fg } else { fg };

            let mut cur_l_x = start + 1;
            for c in label.chars() {
                let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                self.renderer.set_cell(cur_l_x, y, Cell {
                    ch: c,
                    width: cw as u8,
                    bg: item_bg,
                    fg: item_fg,
                    bold: is_active,
                    ..Default::default()
                });
                cur_l_x += cw as u16;
            }
            // Fill padding
            self.renderer.set_cell(*start, y, Cell { ch: ' ', bg: item_bg, ..Default::default() });
            self.renderer.set_cell(*end - 1, y, Cell { ch: ' ', bg: item_bg, ..Default::default() });
        }

        // Available update indicator on the right side of the menu bar
        if let Some(ref ver) = self.available_update {
            let badge = format!("[⬆ v{}]", ver);
            let b_len = unicode_width::UnicodeWidthStr::width(badge.as_str()) as u16;
            if w > b_len + 2 {
                let badge_x = x + w - b_len - 1;
                let badge_bg = bg;
                let badge_fg = if Self::is_light_color(self.theme.ui.menu_bar_bg) {
                    self.to_ct_color(zee_core::theme::Color::Rgb(14, 116, 144))
                } else {
                    self.to_ct_color(zee_core::theme::Color::Rgb(34, 211, 238))
                };
                let mut cur_x = badge_x;
                for c in badge.chars() {
                    let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1) as u16;
                    self.renderer.set_cell(cur_x, y, Cell {
                        ch: c,
                        width: cw as u8,
                        bg: badge_bg,
                        fg: badge_fg,
                        bold: true,
                        ..Default::default()
                    });
                    cur_x += cw;
                }
            }
        }
    }

    fn calculate_dropdown_width(menu: &Menu) -> u16 {
        let max_content = menu.items.iter().map(|item| match item {
            MenuItem::Action { label, shortcut, .. } => {
                let lw: usize = label.chars().map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)).sum();
                let sw: usize = shortcut.as_ref().map(|s| s.chars().map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)).sum::<usize>() + 3).unwrap_or(0);
                lw + sw
            }
            MenuItem::Toggle { label, .. } => {
                let lw: usize = label.chars().map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)).sum();
                lw + 5
            }
            MenuItem::Submenu { label, .. } => {
                let lw: usize = label.chars().map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)).sum();
                lw + 5
            }
            MenuItem::Separator => 10,
        }).max().unwrap_or(12) as u16;
        let inner_w = max_content.max(18) + 3;
        inner_w + 2 // box_w = inner_w + 2 (borders)
    }

    fn render_dropdown(&mut self, mut x: u16, mut y: u16, menu: &Menu, depth: usize) {
        let items = &menu.items;
        let box_w = Self::calculate_dropdown_width(menu);
        let inner_w = box_w.saturating_sub(2);
        let total_h = items.len() as u16 + 2;

        // Clamp dropdown within screen bounds
        if x + box_w > self.width {
            x = self.width.saturating_sub(box_w);
        }
        if y + total_h > self.height {
            y = self.height.saturating_sub(total_h);
        }

        let mut bg = self.to_ct_color(self.theme.ui.dialog_bg);
        if bg == crossterm::style::Color::Reset || matches!(bg, crossterm::style::Color::Rgb { r: 0, g: 0, b: 0 }) {
            bg = crossterm::style::Color::AnsiValue(236);
        }

        let fg = self.to_ct_color(self.theme.ui.panel_fg);
        let mut active_bg = self.to_ct_color(self.theme.ui.button_active_bg);
        if active_bg == bg || active_bg == crossterm::style::Color::Reset {
            active_bg = crossterm::style::Color::AnsiValue(24);
        }
        let mut active_fg = self.to_ct_color(self.theme.ui.button_active_fg);
        if active_fg == active_bg {
            active_fg = crossterm::style::Color::AnsiValue(231);
        }

        let mut border_fg = self.to_ct_color(self.theme.ui.dialog_border);
        if border_fg == crossterm::style::Color::Reset || border_fg == bg {
            border_fg = crossterm::style::Color::AnsiValue(245);
        }
        let sc_fg = self.to_ct_color(self.theme.editor.line_number);

        let top_y = y;
        let bot_y = y + 1 + items.len() as u16;
        let right_x = x + inner_w + 1;

        // Render top border
        self.renderer.set_cell(x, top_y, Cell { ch: '┌', fg: border_fg, bg, ..Default::default() });
        for dx in 1..=inner_w {
            self.renderer.set_cell(x + dx, top_y, Cell { ch: '─', fg: border_fg, bg, ..Default::default() });
        }
        self.renderer.set_cell(right_x, top_y, Cell { ch: '┐', fg: border_fg, bg, ..Default::default() });

        // Render bottom border
        self.renderer.set_cell(x, bot_y, Cell { ch: '└', fg: border_fg, bg, ..Default::default() });
        for dx in 1..=inner_w {
            self.renderer.set_cell(x + dx, bot_y, Cell { ch: '─', fg: border_fg, bg, ..Default::default() });
        }
        self.renderer.set_cell(right_x, bot_y, Cell { ch: '┘', fg: border_fg, bg, ..Default::default() });

        let is_current_level = depth == self.submenu_stack.len();
        let selected_at_this_level = if depth < self.submenu_stack.len() {
            Some(self.submenu_stack[depth].1)
        } else if is_current_level {
            Some(self.selected_item)
        } else {
            None
        };

        for (i, item) in items.iter().enumerate() {
            let iy = y + 1 + i as u16;
            let is_selected = selected_at_this_level == Some(i);
            let item_bg = if is_selected { active_bg } else { bg };
            let item_fg = if is_selected { active_fg } else { fg };

            self.dropdown_rects.push((x, iy, box_w, 1, depth, i));

            match item {
                MenuItem::Separator => {
                    self.renderer.set_cell(x, iy, Cell { ch: '├', fg: border_fg, bg, ..Default::default() });
                    for dx in 1..=inner_w {
                        self.renderer.set_cell(x + dx, iy, Cell {
                            ch: '─',
                            bg,
                            fg: border_fg,
                            ..Default::default()
                        });
                    }
                    self.renderer.set_cell(right_x, iy, Cell { ch: '┤', fg: border_fg, bg, ..Default::default() });
                }
                MenuItem::Action { label, shortcut, .. } => {
                    // Left and right borders
                    self.renderer.set_cell(x, iy, Cell { ch: '│', fg: border_fg, bg, ..Default::default() });
                    self.renderer.set_cell(right_x, iy, Cell { ch: '│', fg: border_fg, bg, ..Default::default() });

                    // Background fill (inside border only)
                    for dx in 1..=inner_w {
                        self.renderer.set_cell(x + dx, iy, Cell { ch: ' ', bg: item_bg, ..Default::default() });
                    }

                    let sw: u16 = shortcut.as_ref().map(|s| {
                        s.chars().map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16).sum()
                    }).unwrap_or(0);

                    let max_label_x = if sw > 0 {
                        right_x.saturating_sub(sw + 2)
                    } else {
                        right_x.saturating_sub(2)
                    };

                    let mut cur_ix = x + 2;
                    for c in label.chars() {
                        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16;
                        if cur_ix + cw <= max_label_x {
                            self.renderer.set_cell(cur_ix, iy, Cell { ch: c, width: cw as u8, bg: item_bg, fg: item_fg, bold: is_selected, ..Default::default() });
                            cur_ix += cw;
                        }
                    }

                    if let Some(s) = shortcut {
                        if sw > 0 {
                            let mut sx = right_x.saturating_sub(sw + 1);
                            for c in s.chars() {
                                let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16;
                                self.renderer.set_cell(sx, iy, Cell { ch: c, width: cw as u8, bg: item_bg, fg: if is_selected { active_fg } else { sc_fg }, ..Default::default() });
                                sx += cw;
                            }
                        }
                    }
                }
                MenuItem::Toggle { label, checked, is_radio, .. } => {
                    // Left and right borders
                    self.renderer.set_cell(x, iy, Cell { ch: '│', fg: border_fg, bg, ..Default::default() });
                    self.renderer.set_cell(right_x, iy, Cell { ch: '│', fg: border_fg, bg, ..Default::default() });

                    // Background fill (inside border only)
                    for dx in 1..=inner_w {
                        self.renderer.set_cell(x + dx, iy, Cell { ch: ' ', bg: item_bg, ..Default::default() });
                    }

                    let prefix = if *is_radio {
                        if *checked { "● " } else { "○ " }
                    } else {
                        if *checked { "[✓] " } else { "[ ] " }
                    };
                    let max_label_x = right_x.saturating_sub(2);
                    let mut cur_ix = x + 2;
                    for c in prefix.chars().chain(label.chars()) {
                        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16;
                        if cur_ix + cw <= max_label_x {
                            self.renderer.set_cell(cur_ix, iy, Cell { ch: c, width: cw as u8, bg: item_bg, fg: item_fg, bold: is_selected, ..Default::default() });
                            cur_ix += cw;
                        }
                    }
                }
                MenuItem::Submenu { label, menu: sub } => {
                    // Left and right borders
                    self.renderer.set_cell(x, iy, Cell { ch: '│', fg: border_fg, bg, ..Default::default() });
                    self.renderer.set_cell(right_x, iy, Cell { ch: '│', fg: border_fg, bg, ..Default::default() });

                    // Background fill (inside border only)
                    for dx in 1..=inner_w {
                        self.renderer.set_cell(x + dx, iy, Cell { ch: ' ', bg: item_bg, ..Default::default() });
                    }

                    self.renderer.set_cell(right_x.saturating_sub(2), iy, Cell { ch: '▶', bg: item_bg, fg: item_fg, ..Default::default() });

                    let max_label_x = right_x.saturating_sub(4);
                    let mut cur_ix = x + 2;
                    for c in label.chars() {
                        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16;
                        if cur_ix + cw <= max_label_x {
                            self.renderer.set_cell(cur_ix, iy, Cell { ch: c, width: cw as u8, bg: item_bg, fg: item_fg, bold: is_selected, ..Default::default() });
                            cur_ix += cw;
                        }
                    }

                    if selected_at_this_level == Some(i) && depth < self.submenu_stack.len() {
                        let sub_clone = sub.clone();
                        let sub_w = Self::calculate_dropdown_width(&sub_clone);
                        let sub_x = if x + box_w - 1 + sub_w <= self.width {
                            x + box_w - 1
                        } else {
                            x.saturating_sub(sub_w).max(1)
                        };
                        self.render_dropdown(sub_x, iy.saturating_sub(1), &sub_clone, depth + 1);
                    }
                }
            }
        }
    }

    fn render_tabs(&mut self) {
        let (x, y, w, h) = self.layout.tab_bounds();
        let bg = self.to_ct_color(self.theme.ui.tab_bar_bg);
        let active_bg = self.to_ct_color(self.theme.ui.tab_active_bg);
        let active_fg = self.to_ct_color(self.theme.ui.tab_active_fg);
        let inactive_bg = self.to_ct_color(self.theme.ui.tab_inactive_bg);
        let inactive_fg = self.to_ct_color(self.theme.ui.tab_inactive_fg);
        
        // Background for entire tab bar area (including top/bottom margins)
        for dy in 0..h {
            for dx in 0..w {
                self.renderer.set_cell(x + dx, y + dy, Cell {
                    ch: ' ',
                    bg,
                    ..Default::default()
                });
            }
        }

        let no_name = self.i18n.get("status.no_name").to_string();
        let tab_entries: Vec<(String, String, String, u16)> = self
            .buffers
            .iter()
            .map(|buffer| {
                let name = buffer
                    .path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| no_name.clone());
                let modified = if buffer.is_modified() { "[+] " } else { "" }.to_string();
                let ro = if buffer.read_only { "[RO] " } else { "" }.to_string();
                let label = format!(" {}{}{} × ", ro, modified, name);
                let tab_width: u16 = label
                    .chars()
                    .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16)
                    .sum();
                (name, modified, ro, tab_width)
            })
            .collect();

        let total_tabs_width: u16 = tab_entries
            .iter()
            .enumerate()
            .fold(0u16, |acc, (i, (_, _, _, tw))| {
                acc.saturating_add(*tw).saturating_add(if i > 0 { 1 } else { 0 })
            });
        let needs_scroll = total_tabs_width > w;

        let display_w = if needs_scroll { w.saturating_sub(4) } else { w };
        let offset_x = if needs_scroll { 2 } else { 0 };

        let tab_y = y;

        if needs_scroll && w >= 4 {
            // Render arrows
            self.renderer.set_cell(x, tab_y, Cell { ch: '<', bg: inactive_bg, fg: inactive_fg, ..Default::default() });
            self.renderer.set_cell(x + 1, tab_y, Cell { ch: ' ', bg: inactive_bg, ..Default::default() });
            self.renderer.set_cell(x + w - 2, tab_y, Cell { ch: ' ', bg: inactive_bg, ..Default::default() });
            self.renderer.set_cell(x + w - 1, tab_y, Cell { ch: '>', bg: inactive_bg, fg: inactive_fg, ..Default::default() });
        }

        // Sync tab hit-test rects directly with rendered positions (accounting for offset_x,
        // live `[+] `/`[RO] ` badges, and display_w clipping).
        self.layout.tab_rects.clear();
        let mut current_tab_x = x + offset_x;
        for (i, buffer) in self.buffers.iter().enumerate() {
            let is_active = i == self.active_buffer;
            let tab_bg = if is_active { active_bg } else { inactive_bg };
            let tab_fg = if is_active { active_fg } else { inactive_fg };
            let (ref name, _, _, tab_width) = tab_entries[i];

            // Basic scrolling: just hide tabs that don't fit for now
            if current_tab_x + tab_width > x + offset_x + display_w {
                break;
            }
            self.layout
                .tab_rects
                .push((i, current_tab_x, current_tab_x + tab_width));

            let mut cur_tx = current_tab_x;

            // Space prefix
            self.renderer.set_cell(cur_tx, tab_y, Cell { ch: ' ', bg: tab_bg, ..Default::default() });
            cur_tx += 1;

            let tab_theme_bg = if is_active { self.theme.ui.tab_active_bg } else { self.theme.ui.tab_inactive_bg };
            let is_light_tab = Self::is_light_color(tab_theme_bg);

            if buffer.read_only {
                let ro_fg = if is_light_tab {
                    self.to_ct_color(zee_core::theme::Color::Rgb(14, 116, 144))
                } else if is_active {
                    self.to_ct_color(zee_core::theme::Color::Rgb(34, 211, 238))
                } else {
                    inactive_fg
                };
                for c in "[RO] ".chars() {
                    let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                    self.renderer.set_cell(cur_tx, tab_y, Cell { ch: c, width: cw as u8, bg: tab_bg, fg: ro_fg, bold: is_active, ..Default::default() });
                    cur_tx += cw as u16;
                }
            }

            if buffer.is_modified() {
                let mod_fg = if is_light_tab {
                    self.to_ct_color(zee_core::theme::Color::Rgb(180, 83, 9))
                } else {
                    self.to_ct_color(zee_core::theme::Color::Rgb(250, 204, 21))
                };
                for c in "[+] ".chars() {
                    let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                    self.renderer.set_cell(cur_tx, tab_y, Cell { ch: c, width: cw as u8, bg: tab_bg, fg: mod_fg, bold: true, ..Default::default() });
                    cur_tx += cw as u16;
                }
            }

            for c in name.chars() {
                let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                self.renderer.set_cell(cur_tx, tab_y, Cell {
                    ch: c,
                    width: cw as u8,
                    bg: tab_bg,
                    fg: tab_fg,
                    bold: is_active,
                    ..Default::default()
                });
                cur_tx += cw as u16;
            }

            // Close button
            self.renderer.set_cell(cur_tx, tab_y, Cell { ch: ' ', bg: tab_bg, ..Default::default() });
            cur_tx += 1;
            self.renderer.set_cell(cur_tx, tab_y, Cell { ch: '×', bg: tab_bg, fg: tab_fg, bold: is_active, ..Default::default() });
            cur_tx += 1;
            self.renderer.set_cell(cur_tx, tab_y, Cell { ch: ' ', bg: tab_bg, ..Default::default() });

            current_tab_x += tab_width;

            // Space between tabs
            if current_tab_x < x + offset_x + display_w {
                self.renderer.set_cell(current_tab_x, tab_y, Cell {
                    ch: ' ',
                    bg,
                    ..Default::default()
                });
                current_tab_x += 1;
            }
        }
    }

    fn render_panel(&mut self) {
        let (x, y, w, h) = self.layout.panel_bounds();
        if h == 0 { return; }

        use crate::widgets::find_panel::PanelField;

        let normal_bg = self.to_ct_color(self.theme.ui.panel_bg);
        let normal_fg = self.to_ct_color(self.theme.ui.panel_fg);
        let focused_bg = self.to_ct_color(self.theme.ui.button_active_bg);
        let focused_fg = self.to_ct_color(self.theme.ui.button_active_fg);
        let error_fg = self.to_ct_color(self.theme.ui.panel_error_fg);

        // Background
        for dy in 0..h {
            for dx in 0..w {
                self.renderer.set_cell(x + dx, y + dy, Cell { ch: ' ', bg: normal_bg, ..Default::default() });
            }
        }

        let find_label = format!("{}: ", self.i18n.get("panel.find"));
        let rep_label = format!("{}: ", self.i18n.get("panel.replace"));
        let find_label_w: u16 = find_label.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let rep_label_w: u16 = rep_label.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let label_w = find_label_w.max(rep_label_w);
        let input_x = x + 1 + label_w;
        let input_w = 30;

        // Row 1: Find label
        let mut cur_l_x = x + 1;
        for c in find_label.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            self.renderer.set_cell(cur_l_x, y, Cell { ch: c, bg: normal_bg, fg: normal_fg, width: cw as u8, ..Default::default() });
            cur_l_x += cw;
        }

        let is_find_focused = self.find_panel.focused_field == PanelField::FindInput;
        let buffer = &self.buffers[self.active_buffer];
        let has_no_match = !self.find_panel.find_text.is_empty() && buffer.find_results.is_empty();
        let (input_bg, input_fg) = if has_no_match {
            if is_find_focused {
                // High-contrast crimson bg + white fg avoids red-on-blue clashing on Dark/Tokyo Night/Terminal Default
                (
                    self.to_ct_color(zee_core::theme::Color::Rgb(185, 28, 28)),
                    self.to_ct_color(zee_core::theme::Color::Rgb(255, 255, 255)),
                )
            } else {
                (normal_bg, error_fg)
            }
        } else if is_find_focused {
            (focused_bg, focused_fg)
        } else {
            (normal_bg, normal_fg)
        };

        for dx in 0..input_w {
            self.renderer.set_cell(input_x + dx, y, Cell { ch: ' ', bg: input_bg, ..Default::default() });
        }
        let mut cur_text_x = input_x;
        for c in self.find_panel.find_text.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            if cur_text_x + cw <= input_x + input_w {
                self.renderer.set_cell(cur_text_x, y, Cell { ch: c, bg: input_bg, fg: input_fg, width: cw as u8, ..Default::default() });
                cur_text_x += cw;
            } else {
                break;
            }
        }

        // Buttons
        let mut cur_x = input_x + input_w + 2;

        let prev_btn = format!(" {} ", self.i18n.get("panel.prev"));
        let is_prev_focused = self.find_panel.focused_field == PanelField::Prev;
        for c in prev_btn.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            self.renderer.set_cell(cur_x, y, Cell {
                ch: c,
                bg: if is_prev_focused { focused_bg } else { normal_bg },
                fg: if is_prev_focused { focused_fg } else { normal_fg },
                width: cw as u8,
                ..Default::default()
            });
            cur_x += cw;
        }
        cur_x += 1;

        let next_btn = format!(" {} ", self.i18n.get("panel.next"));
        let is_next_focused = self.find_panel.focused_field == PanelField::Next;
        for c in next_btn.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            self.renderer.set_cell(cur_x, y, Cell {
                ch: c,
                bg: if is_next_focused { focused_bg } else { normal_bg },
                fg: if is_next_focused { focused_fg } else { normal_fg },
                width: cw as u8,
                ..Default::default()
            });
            cur_x += cw;
        }
        cur_x += 1;

        let close_btn = format!(" {} ", self.i18n.get("panel.close"));
        let is_close_focused = self.find_panel.focused_field == PanelField::Close;
        for c in close_btn.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            self.renderer.set_cell(cur_x, y, Cell {
                ch: c,
                bg: if is_close_focused { focused_bg } else { normal_bg },
                fg: if is_close_focused { focused_fg } else { normal_fg },
                width: cw as u8,
                ..Default::default()
            });
            cur_x += cw;
        }
        cur_x += 2;

        // Match count badge on row 1
        let match_badge = if self.find_panel.find_text.is_empty() {
            "".to_string()
        } else if buffer.find_results.is_empty() {
            self.i18n.get("status.no_matches").to_string()
        } else if let Some(idx) = buffer.current_match_idx {
            self.i18n.get("status.matches")
                .replace("{current}", &(idx + 1).to_string())
                .replace("{total}", &buffer.find_results.len().to_string())
        } else {
            format!("{} matches", buffer.find_results.len())
        };

        if !match_badge.is_empty() {
            let badge_fg = if buffer.find_results.is_empty() { error_fg } else { normal_fg };
            for c in match_badge.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_x + cw < x + w {
                    self.renderer.set_cell(cur_x, y, Cell { ch: c, bg: normal_bg, fg: badge_fg, width: cw as u8, ..Default::default() });
                    cur_x += cw;
                }
            }
        }

        // Row 2: Replace or Toggles
        if self.find_panel.is_replace_mode {
            // Row 2: Replace input
            let mut cur_rep_l_x = x + 1;
            for c in rep_label.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                self.renderer.set_cell(cur_rep_l_x, y + 1, Cell { ch: c, bg: normal_bg, fg: normal_fg, width: cw as u8, ..Default::default() });
                cur_rep_l_x += cw;
            }

            let is_replace_focused = self.find_panel.focused_field == PanelField::ReplaceInput;
            let replace_bg = if is_replace_focused { focused_bg } else { normal_bg };
            let replace_fg = if is_replace_focused { focused_fg } else { normal_fg };

            for dx in 0..input_w {
                self.renderer.set_cell(input_x + dx, y + 1, Cell { ch: ' ', bg: replace_bg, ..Default::default() });
            }
            let mut cur_rep_text_x = input_x;
            for c in self.find_panel.replace_text.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                if cur_rep_text_x + cw <= input_x + input_w {
                    self.renderer.set_cell(cur_rep_text_x, y + 1, Cell { ch: c, bg: replace_bg, fg: replace_fg, width: cw as u8, ..Default::default() });
                    cur_rep_text_x += cw;
                } else {
                    break;
                }
            }

            let mut btn_x = input_x + input_w + 2;
            let replace_btn = format!(" {} ", self.i18n.get("panel.replace_one"));
            let is_rep_focused = self.find_panel.focused_field == PanelField::ReplaceBtn;
            for c in replace_btn.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                self.renderer.set_cell(btn_x, y + 1, Cell {
                    ch: c,
                    bg: if is_rep_focused { focused_bg } else { normal_bg },
                    fg: if is_rep_focused { focused_fg } else { normal_fg },
                    width: cw as u8,
                    ..Default::default()
                });
                btn_x += cw;
            }
            btn_x += 1;

            let replace_all_btn = format!(" {} ", self.i18n.get("panel.replace_all"));
            let is_rep_all_focused = self.find_panel.focused_field == PanelField::ReplaceAllBtn;
            for c in replace_all_btn.chars() {
                let cw = c.width().unwrap_or(0) as u16;
                self.renderer.set_cell(btn_x, y + 1, Cell {
                    ch: c,
                    bg: if is_rep_all_focused { focused_bg } else { normal_bg },
                    fg: if is_rep_all_focused { focused_fg } else { normal_fg },
                    width: cw as u8,
                    ..Default::default()
                });
                btn_x += cw;
            }
            btn_x += 2;

            // Show replace status message (e.g. "Replaced N occurrences" / "1 replacement made") next to Replace All button
            if let Some(ref status) = buffer.search_status {
                for c in status.chars() {
                    let cw = c.width().unwrap_or(0) as u16;
                    if btn_x + cw < x + w {
                        self.renderer.set_cell(btn_x, y + 1, Cell { ch: c, bg: normal_bg, fg: normal_fg, width: cw as u8, ..Default::default() });
                        btn_x += cw;
                    }
                }
            }

            // Row 3: Toggles
            self.render_toggles(x, y + 2);
        } else {
            // Row 2: Toggles
            self.render_toggles(x, y + 1);
        }
    }

    fn render_toggles(&mut self, x: u16, y: u16) {
        use crate::widgets::find_panel::PanelField;
        let normal_bg = self.to_ct_color(self.theme.ui.panel_bg);
        let normal_fg = self.to_ct_color(self.theme.ui.panel_fg);
        let focused_bg = self.to_ct_color(self.theme.ui.button_active_bg);
        let focused_fg = self.to_ct_color(self.theme.ui.button_active_fg);

        let mut cur_x = x + 1;
        
        let match_case = format!("[{}] {}", if self.find_panel.flags.match_case { "x" } else { " " }, self.i18n.get("panel.match_case"));
        let is_mc_focused = self.find_panel.focused_field == PanelField::MatchCase;
        for c in match_case.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            self.renderer.set_cell(cur_x, y, Cell {
                ch: c,
                bg: if is_mc_focused { focused_bg } else { normal_bg },
                fg: if is_mc_focused { focused_fg } else { normal_fg },
                width: cw as u8,
                ..Default::default()
            });
            cur_x += cw;
        }
        cur_x += 2;

        let whole_word = format!("[{}] {}", if self.find_panel.flags.whole_word { "x" } else { " " }, self.i18n.get("panel.whole_word"));
        let is_ww_focused = self.find_panel.focused_field == PanelField::WholeWord;
        for c in whole_word.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            self.renderer.set_cell(cur_x, y, Cell {
                ch: c,
                bg: if is_ww_focused { focused_bg } else { normal_bg },
                fg: if is_ww_focused { focused_fg } else { normal_fg },
                width: cw as u8,
                ..Default::default()
            });
            cur_x += cw;
        }
        cur_x += 2;

        let use_regex = format!("[{}] {}", if self.find_panel.flags.use_regex { "x" } else { " " }, self.i18n.get("panel.use_regex"));
        let is_re_focused = self.find_panel.focused_field == PanelField::Regex;
        for c in use_regex.chars() {
            let cw = c.width().unwrap_or(0) as u16;
            self.renderer.set_cell(cur_x, y, Cell {
                ch: c,
                bg: if is_re_focused { focused_bg } else { normal_bg },
                fg: if is_re_focused { focused_fg } else { normal_fg },
                width: cw as u8,
                ..Default::default()
            });
            cur_x += cw;
        }
    }

    fn render_editor(&mut self) {
        let (ex, ey, ew, eh) = self.layout.editor_bounds();
        let (_gx, _gy, gw, gh) = self.layout.gutter_bounds();
        let active_buffer_idx = self.active_buffer;
        let word_wrap = self.config.word_wrap;
        let tab_size = self.config.tab_size;

        let editor_bg = self.to_ct_color(self.theme.editor.background);
        let editor_fg = self.to_ct_color(self.theme.editor.foreground);
        let gutter_bg = editor_bg;
        let gutter_fg = self.to_ct_color(self.theme.editor.line_number);
        let selection_bg = self.to_ct_color(self.theme.editor.selection);
        let selection_fg = editor_fg;
        let insert_cursor_bg = self.to_ct_color(self.theme.editor.cursor);
        let cursor_bg = self.to_ct_color(self.theme.editor.vi_command_cursor());
        let cursor_fg = if editor_bg == Color::Reset {
            Color::AnsiValue(234)
        } else {
            editor_bg
        };
        let use_software_insert_cursor = self.uses_software_insert_cursor();
        let ime_cursor_fg = if Self::is_light_color(self.theme.editor.background) {
            self.to_ct_color(zee_core::theme::Color::Rgb(194, 65, 12))
        } else {
            self.to_ct_color(zee_core::theme::Color::Rgb(255, 167, 38))
        };

        let current_line_bg = self.theme.editor.current_line.map(|c| self.to_ct_color(c)).unwrap_or(editor_bg);

        let mut token_colors = std::collections::HashMap::new();
        use zee_core::syntax::TokenType::*;
        for &t in &[Keyword, TypeName, Function, String, Number, Comment, Operator, Punctuation, Constant, Attribute, Error, Heading1, Heading2, Heading3, Heading4, Heading5, Heading6, InlineCode, CodeBlock, Bold, Link, ListMarker] {
            token_colors.insert(t, self.get_token_color(t));
        }

        let focus = self.focus;
        let is_ime_active = self.is_ime_active();
        self.cursor_screen_pos = None;
        let App { ref mut renderer, ref mut buffers, ref mut cursor_screen_pos, .. } = *self;
        let buffer = &mut buffers[active_buffer_idx];

        if word_wrap {
            // Word Wrap rendering
            let mut rendered_rows = 0;
            let mut logical_line_idx = buffer.scroll_row;
            let mut vrow_offset = buffer.scroll_vrow;

            let cursor_line = buffer.rope.char_to_line(buffer.cursor);

            while rendered_rows < eh && logical_line_idx < buffer.line_count() {
                let wraps = buffer.wrap_line(logical_line_idx, ew as usize, tab_size);
                let line_start_char = buffer.rope.line_to_char(logical_line_idx);
                let tokens = buffer.highlight_line(logical_line_idx);

                let is_current_line = logical_line_idx == cursor_line && focus == Focus::Editor;

                for (v_idx, range) in wraps.iter().enumerate().skip(vrow_offset) {
                    if rendered_rows >= eh { break; }
                    let ry = ey + rendered_rows;

                    let line_bg = if is_current_line { current_line_bg } else { editor_bg };

                    // Render gutter for the FIRST visual line of each logical line
                    if gw > 0 {
                        for dx in 0..gw {
                            renderer.set_cell(_gx + dx, ry, Cell { ch: ' ', bg: gutter_bg, ..Default::default() });
                        }
                        if v_idx == 0 {
                            let line_num = (logical_line_idx + 1).to_string();
                            let num_x = (_gx + gw).saturating_sub(line_num.len() as u16 + 1).max(_gx);
                            for (i, c) in line_num.chars().enumerate() {
                                if num_x + (i as u16) < _gx + gw {
                                    renderer.set_cell(num_x + i as u16, ry, Cell { ch: c, bg: gutter_bg, fg: gutter_fg, ..Default::default() });
                                }
                            }
                        }
                    }

                    // Render visual line content
                    let mut visual_x = 0;
                    let line_slice = buffer.rope.line(logical_line_idx);
                    let mut byte_offset = 0;
                    let mut current_token_idx = 0;
                    
                    for (i, c) in line_slice.chars().enumerate() {
                        let char_len = c.len_utf8();
                        if i < range.start { 
                            byte_offset += char_len;
                            continue; 
                        }
                        if i >= range.end { break; }

                        let char_idx = line_start_char + i;
                        let char_w = if c == '\t' {
                            tab_size as u16 - (visual_x % tab_size as u16)
                        } else {
                            c.width().unwrap_or(0) as u16
                        };

                        let rx = ex + visual_x;
                        let mut bg = line_bg;
                        let mut fg = editor_fg;
                        let mut cell_bold = false;

                        // Syntax highlighting
                        while current_token_idx < tokens.len() && tokens[current_token_idx].byte_range.end <= byte_offset {
                            current_token_idx += 1;
                        }
                        if current_token_idx < tokens.len() && tokens[current_token_idx].byte_range.start <= byte_offset {
                            let tok = tokens[current_token_idx].token;
                            if tok == zee_core::syntax::TokenType::Bold {
                                let t_start = tokens[current_token_idx].byte_range.start;
                                let t_end = tokens[current_token_idx].byte_range.end;
                                let is_marker = (t_end >= t_start + 4) && (byte_offset < t_start + 2 || byte_offset >= t_end - 2);
                                if is_marker {
                                    fg = *token_colors.get(&zee_core::syntax::TokenType::Comment).unwrap_or(&editor_fg);
                                } else {
                                    cell_bold = true;
                                    fg = *token_colors.get(&zee_core::syntax::TokenType::Bold).unwrap_or(&editor_fg);
                                }
                            } else {
                                fg = *token_colors.get(&tok).unwrap_or(&editor_fg);
                            }
                        }

                        let in_selection = if buffer.vi_mode == zee_core::ViMode::VisualBlock {
                            buffer.get_visual_block_ranges().into_iter().any(|r| char_idx >= r.start && char_idx < r.end)
                        } else if let Some(ref r) = buffer.selection {
                            char_idx >= r.start && char_idx < r.end
                        } else {
                            false
                        };

                        if in_selection {
                            bg = selection_bg;
                            fg = selection_fg;
                        }
                        
                        // Search matches
                        for (idx, m) in buffer.find_results.iter().enumerate() {
                            if char_idx >= m.char_range.start && char_idx < m.char_range.end {
                                if Some(idx) == buffer.current_match_idx {
                                    bg = Color::Green;
                                    fg = Color::Black;
                                } else {
                                    bg = Color::Yellow;
                                    fg = Color::Black;
                                }
                                break;
                            }
                        }

                        let is_insert_mode = if self.config.vi_mode {
                            buffer.vi_mode == zee_core::ViMode::Insert
                        } else {
                            true
                        };
                        let is_cursor_cell = char_idx == buffer.cursor && focus == Focus::Editor;
                        let is_software_block = !is_insert_mode || use_software_insert_cursor;

                        let mut cell_underline = false;
                        if is_cursor_cell {
                            *cursor_screen_pos = Some((rx, ry));
                            if !is_insert_mode {
                                bg = cursor_bg;
                                fg = cursor_fg;
                            } else if is_ime_active {
                                cell_underline = true;
                                if use_software_insert_cursor {
                                    bg = ime_cursor_fg;
                                    fg = cursor_fg;
                                }
                            } else if use_software_insert_cursor {
                                bg = insert_cursor_bg;
                                fg = cursor_fg;
                                if self.config.vi_mode {
                                    cell_underline = true;
                                }
                            }
                        }

                        if c == '\t' {
                            for dx in 0..char_w {
                                if visual_x + dx < ew {
                                    let cell_bg = if is_cursor_cell && is_software_block && dx > 0 { line_bg } else { bg };
                                    let cell_ul = if is_cursor_cell && is_software_block && dx > 0 { false } else { cell_underline };
                                    renderer.set_cell(ex + visual_x + dx, ry, Cell { ch: ' ', bg: cell_bg, fg, width: 1, underline: cell_ul, bold: cell_bold, ..Default::default() });
                                }
                            }
                        } else if c != '\n' && c != '\r' {
                            renderer.set_cell(rx, ry, Cell { ch: c, bg, fg, width: char_w as u8, underline: cell_underline, bold: cell_bold, ..Default::default() });
                        } else {
                            // End of logical line, might show cursor/selection
                            if is_cursor_cell {
                                if !is_insert_mode {
                                    renderer.set_cell(rx, ry, Cell { ch: ' ', bg: cursor_bg, fg: cursor_fg, width: 1, ..Default::default() });
                                    visual_x += 1;
                                } else if is_ime_active {
                                    renderer.set_cell(rx, ry, Cell { ch: '_', bg: line_bg, fg: ime_cursor_fg, width: 1, underline: true, ..Default::default() });
                                    visual_x += 1;
                                    if visual_x < ew {
                                        renderer.set_cell(ex + visual_x, ry, Cell { ch: '_', bg: line_bg, fg: ime_cursor_fg, width: 1, underline: true, ..Default::default() });
                                        visual_x += 1;
                                    }
                                } else if use_software_insert_cursor {
                                    renderer.set_cell(rx, ry, Cell { ch: ' ', bg: insert_cursor_bg, fg: cursor_fg, width: 1, underline: self.config.vi_mode, ..Default::default() });
                                    visual_x += 1;
                                } else if bg != line_bg {
                                    renderer.set_cell(rx, ry, Cell { ch: ' ', bg, fg, width: 1, ..Default::default() });
                                    visual_x += 1;
                                } else if is_current_line {
                                    renderer.set_cell(rx, ry, Cell { ch: ' ', bg: line_bg, fg: editor_fg, width: 1, ..Default::default() });
                                    visual_x += 1;
                                }
                            } else if bg != line_bg {
                                renderer.set_cell(rx, ry, Cell { ch: ' ', bg, fg, width: 1, ..Default::default() });
                                visual_x += 1;
                            } else if is_current_line {
                                renderer.set_cell(rx, ry, Cell { ch: ' ', bg: line_bg, fg: editor_fg, width: 1, ..Default::default() });
                            }
                        }
                        visual_x += char_w;
                        byte_offset += char_len;
                    }

                    // Handle cursor at the end of a logical line (either on trailing \n/\r stripped by wrap_line, or at EOF without trailing newline)
                    if v_idx == wraps.len().saturating_sub(1) {
                        let has_newline_at_end = range.end < line_slice.len_chars()
                            && (line_slice.char(range.end) == '\n' || line_slice.char(range.end) == '\r');
                        let is_eof_without_newline = logical_line_idx == buffer.line_count() - 1
                            && range.end == line_slice.len_chars();
                        if (has_newline_at_end || is_eof_without_newline) && visual_x < ew {
                            let eol_char_idx = line_start_char + range.end;
                            if buffer.cursor == eol_char_idx && focus == Focus::Editor {
                                *cursor_screen_pos = Some((ex + visual_x, ry));
                                let is_insert_mode = if self.config.vi_mode {
                                    buffer.vi_mode == zee_core::ViMode::Insert
                                } else {
                                    true
                                };
                                if !is_insert_mode {
                                    renderer.set_cell(ex + visual_x, ry, Cell { ch: ' ', bg: cursor_bg, fg: cursor_fg, width: 1, ..Default::default() });
                                    visual_x += 1;
                                } else if is_ime_active {
                                    renderer.set_cell(ex + visual_x, ry, Cell { ch: '_', bg: line_bg, fg: ime_cursor_fg, width: 1, underline: true, ..Default::default() });
                                    visual_x += 1;
                                    if visual_x < ew {
                                        renderer.set_cell(ex + visual_x, ry, Cell { ch: '_', bg: line_bg, fg: ime_cursor_fg, width: 1, underline: true, ..Default::default() });
                                        visual_x += 1;
                                    }
                                } else if use_software_insert_cursor {
                                    renderer.set_cell(ex + visual_x, ry, Cell { ch: ' ', bg: insert_cursor_bg, fg: cursor_fg, width: 1, underline: self.config.vi_mode, ..Default::default() });
                                    visual_x += 1;
                                }
                            } else if has_newline_at_end {
                                let in_sel = if buffer.vi_mode == zee_core::ViMode::VisualBlock {
                                    buffer.get_visual_block_ranges().into_iter().any(|r| eol_char_idx >= r.start && eol_char_idx < r.end)
                                } else if let Some(ref r) = buffer.selection {
                                    eol_char_idx >= r.start && eol_char_idx < r.end
                                } else {
                                    false
                                };
                                if in_sel {
                                    renderer.set_cell(ex + visual_x, ry, Cell { ch: ' ', bg: selection_bg, fg: selection_fg, width: 1, ..Default::default() });
                                    visual_x += 1;
                                }
                            }
                        }
                    }

                    // Clear rest of row
                    for dx in visual_x..ew {
                        renderer.set_cell(ex + dx, ry, Cell { ch: ' ', bg: line_bg, fg: editor_fg, ..Default::default() });
                    }

                    rendered_rows += 1;
                }
                logical_line_idx += 1;
                vrow_offset = 0;
            }

            // Clear remaining rows
            for dy in rendered_rows..eh {
                if gw > 0 {
                    for dx in 0..gw {
                        renderer.set_cell(_gx + dx, ey + dy, Cell { ch: ' ', bg: gutter_bg, ..Default::default() });
                    }
                }
                for dx in 0..ew {
                    renderer.set_cell(ex + dx, ey + dy, Cell { ch: ' ', bg: editor_bg, ..Default::default() });
                }
            }
        } else {
            // Existing No Wrap rendering
            // Render gutter
            if gw > 0 {
                for dy in 0..gh {
                    let line_idx = buffer.scroll_row + dy as usize;
                    for dx in 0..gw {
                        renderer.set_cell(_gx + dx, _gy + dy, Cell { ch: ' ', bg: gutter_bg, ..Default::default() });
                    }
                    if line_idx < buffer.line_count() {
                        let line_num = (line_idx + 1).to_string();
                        let num_x = (_gx + gw).saturating_sub(line_num.len() as u16 + 1).max(_gx);
                        for (i, c) in line_num.chars().enumerate() {
                            if num_x + (i as u16) < _gx + gw {
                                renderer.set_cell(num_x + i as u16, _gy + dy, Cell { ch: c, bg: gutter_bg, fg: gutter_fg, ..Default::default() });
                            }
                        }
                    }
                }
            }

            // Render editor area
            let cursor_line = buffer.rope.char_to_line(buffer.cursor);
            for dy in 0..eh {
                let line_idx = buffer.scroll_row + dy as usize;
                if line_idx >= buffer.line_count() {
                    for dx in 0..ew {
                        renderer.set_cell(ex + dx, ey + dy, Cell { ch: ' ', bg: editor_bg, ..Default::default() });
                    }
                    continue;
                }

                let is_current_line = line_idx == cursor_line && focus == Focus::Editor;
                let line_bg = if is_current_line { current_line_bg } else { editor_bg };

                let tokens = buffer.highlight_line(line_idx);
                let line = buffer.line(line_idx);
                let scroll_col = buffer.scroll_col;
                let ew_usize = ew as usize;
                let mut visual_x: usize = 0;
                let mut current_token_idx = 0;
                let mut byte_offset = 0;
                
                for (char_idx, c) in (buffer.rope.line_to_char(line_idx)..).zip(line.chars()) {
                    let char_len = c.len_utf8();
                    let char_w: usize = if c == '\t' {
                        tab_size - (visual_x % tab_size)
                    } else {
                        c.width().unwrap_or(0)
                    };

                    if visual_x + char_w > scroll_col + ew_usize {
                        break;
                    }

                    if visual_x + char_w > scroll_col
                        || ((c == '\n' || c == '\r') && visual_x >= scroll_col)
                    {
                        let rx = ex + visual_x.saturating_sub(scroll_col) as u16;
                        let ry = ey + dy;
                        let mut bg = line_bg;
                        let mut fg = editor_fg;
                        let mut cell_bold = false;

                        // Syntax highlighting
                        while current_token_idx < tokens.len() && tokens[current_token_idx].byte_range.end <= byte_offset {
                            current_token_idx += 1;
                        }
                        if current_token_idx < tokens.len() && tokens[current_token_idx].byte_range.start <= byte_offset {
                            let tok = tokens[current_token_idx].token;
                            if tok == zee_core::syntax::TokenType::Bold {
                                let t_start = tokens[current_token_idx].byte_range.start;
                                let t_end = tokens[current_token_idx].byte_range.end;
                                let is_marker = (t_end >= t_start + 4) && (byte_offset < t_start + 2 || byte_offset >= t_end - 2);
                                if is_marker {
                                    fg = *token_colors.get(&zee_core::syntax::TokenType::Comment).unwrap_or(&editor_fg);
                                } else {
                                    cell_bold = true;
                                    fg = *token_colors.get(&zee_core::syntax::TokenType::Bold).unwrap_or(&editor_fg);
                                }
                            } else {
                                fg = *token_colors.get(&tok).unwrap_or(&editor_fg);
                            }
                        }

                        let in_selection = if buffer.vi_mode == zee_core::ViMode::VisualBlock {
                            buffer.get_visual_block_ranges().into_iter().any(|r| char_idx >= r.start && char_idx < r.end)
                        } else if let Some(ref range) = buffer.selection {
                            char_idx >= range.start && char_idx < range.end
                        } else {
                            false
                        };

                        if in_selection {
                            bg = selection_bg;
                            fg = selection_fg;
                        }

                        // Search matches
                        for (idx, m) in buffer.find_results.iter().enumerate() {
                            if char_idx >= m.char_range.start && char_idx < m.char_range.end {
                                if Some(idx) == buffer.current_match_idx {
                                    bg = Color::Green;
                                    fg = Color::Black;
                                } else {
                                    bg = Color::Yellow;
                                    fg = Color::Black;
                                }
                                break;
                            }
                        }

                        let is_insert_mode = if self.config.vi_mode {
                            buffer.vi_mode == zee_core::ViMode::Insert
                        } else {
                            true
                        };
                        let is_cursor_cell = char_idx == buffer.cursor && focus == Focus::Editor;
                        let is_software_block = !is_insert_mode || use_software_insert_cursor;

                        let mut cell_underline = false;
                        if is_cursor_cell {
                            *cursor_screen_pos = Some((rx, ry));
                            if !is_insert_mode {
                                bg = cursor_bg;
                                fg = cursor_fg;
                            } else if is_ime_active {
                                cell_underline = true;
                                if use_software_insert_cursor {
                                    bg = ime_cursor_fg;
                                    fg = cursor_fg;
                                }
                            } else if use_software_insert_cursor {
                                bg = insert_cursor_bg;
                                fg = cursor_fg;
                                if self.config.vi_mode {
                                    cell_underline = true;
                                }
                            }
                        }

                        if c == '\t' {
                            for dx in 0..char_w {
                                let vx = visual_x + dx;
                                if vx >= scroll_col && vx < scroll_col + ew_usize {
                                    let cell_bg = if is_cursor_cell && is_software_block && dx > 0 { line_bg } else { bg };
                                    let cell_ul = if is_cursor_cell && is_software_block && dx > 0 { false } else { cell_underline };
                                    renderer.set_cell(ex + (vx - scroll_col) as u16, ry, Cell { ch: ' ', bg: cell_bg, fg, width: 1, underline: cell_ul, bold: cell_bold, ..Default::default() });
                                }
                            }
                        } else if c != '\n' && c != '\r' {
                            let rx = ex + visual_x.saturating_sub(scroll_col) as u16;
                            let ry = ey + dy;
                            renderer.set_cell(rx, ry, Cell { ch: c, bg, fg, width: char_w as u8, underline: cell_underline, bold: cell_bold, ..Default::default() });
                        } else {
                            if is_cursor_cell {
                                if !is_insert_mode {
                                    renderer.set_cell(rx, ry, Cell { ch: ' ', bg: cursor_bg, fg: cursor_fg, ..Default::default() });
                                    visual_x += 1;
                                } else if is_ime_active {
                                    renderer.set_cell(rx, ry, Cell { ch: '_', bg: line_bg, fg: ime_cursor_fg, underline: true, ..Default::default() });
                                    visual_x += 1;
                                    if rx + 1 < ex + ew {
                                        renderer.set_cell(rx + 1, ry, Cell { ch: '_', bg: line_bg, fg: ime_cursor_fg, underline: true, ..Default::default() });
                                        visual_x += 1;
                                    }
                                } else if use_software_insert_cursor {
                                    renderer.set_cell(rx, ry, Cell { ch: ' ', bg: insert_cursor_bg, fg: cursor_fg, underline: self.config.vi_mode, ..Default::default() });
                                    visual_x += 1;
                                } else if bg != line_bg {
                                    renderer.set_cell(rx, ry, Cell { ch: ' ', bg, fg, ..Default::default() });
                                    visual_x += 1;
                                } else if is_current_line {
                                    renderer.set_cell(rx, ry, Cell { ch: ' ', bg: line_bg, fg: editor_fg, ..Default::default() });
                                    visual_x += 1;
                                }
                            } else if bg != line_bg {
                                renderer.set_cell(rx, ry, Cell { ch: ' ', bg, fg, ..Default::default() });
                                visual_x += 1;
                            } else if is_current_line {
                                renderer.set_cell(rx, ry, Cell { ch: ' ', bg: line_bg, fg: editor_fg, ..Default::default() });
                            }
                        }
                    }
                    visual_x += char_w;
                    byte_offset += char_len;
                }
                // Last line end cursor
                if line_idx == buffer.line_count() - 1 {
                     let last_char_idx = buffer.rope.line_to_char(line_idx) + line.len_chars();
                     let ends_with_newline = line.len_chars() > 0 && (line.char(line.len_chars()-1) == '\n' || line.char(line.len_chars()-1) == '\r');
                     if !ends_with_newline && buffer.cursor == last_char_idx && focus == Focus::Editor
                         && visual_x >= scroll_col && visual_x < scroll_col + ew_usize {
                             let rx = ex + (visual_x - scroll_col) as u16;
                             let ry = ey + dy;
                             *cursor_screen_pos = Some((rx, ry));
                             let is_insert_mode = if self.config.vi_mode {
                                 buffer.vi_mode == zee_core::ViMode::Insert
                             } else {
                                 true
                             };
                             if !is_insert_mode {
                                 renderer.set_cell(rx, ry, Cell { ch: ' ', bg: cursor_bg, fg: cursor_fg, ..Default::default() });
                                 visual_x += 1;
                             } else if is_ime_active {
                                 renderer.set_cell(rx, ry, Cell { ch: '_', bg: line_bg, fg: ime_cursor_fg, underline: true, ..Default::default() });
                                 visual_x += 1;
                                 if rx + 1 < ex + ew {
                                     renderer.set_cell(rx + 1, ry, Cell { ch: '_', bg: line_bg, fg: ime_cursor_fg, underline: true, ..Default::default() });
                                     visual_x += 1;
                                 }
                             } else if use_software_insert_cursor {
                                 renderer.set_cell(rx, ry, Cell { ch: ' ', bg: insert_cursor_bg, fg: cursor_fg, underline: self.config.vi_mode, ..Default::default() });
                                 visual_x += 1;
                             } else {
                                 visual_x += 1;
                             }
                         }
                }
                let fill_start = visual_x.saturating_sub(scroll_col).min(ew_usize) as u16;
                for dx in fill_start..ew {
                    renderer.set_cell(ex + dx, ey + dy, Cell { ch: ' ', bg: line_bg, fg: editor_fg, ..Default::default() });
                }

            }
        }
    }

    fn render_status(&mut self) {
        let (x, y, w, _h) = self.layout.status_bounds();
        let buffer = &self.buffers[self.active_buffer];
        let bg = self.to_ct_color(self.theme.ui.status_bar_bg);
        let fg = self.to_ct_color(self.theme.ui.status_bar_fg);

        // Background
        for dx in 0..w {
            self.renderer.set_cell(x + dx, y, Cell { ch: ' ', bg, ..Default::default() });
        }

        // Left segment: Chord hint or File status and path
        let left_text = if self.pending_chord == Some('k') {
            " [Ctrl+K] O:Folder  S:SaveAs  F:Search  R:Reload  (Esc)".to_string()
        } else {
            let modified = if buffer.is_modified() { "[+] " } else { "" };
            let filename = buffer.path.as_ref()
                .and_then(|p| p.file_name())
                .map(|f| f.to_string_lossy())
                .unwrap_or_else(|| std::borrow::Cow::Borrowed(self.i18n.get("status.no_name")));
            format!(" {}{}", modified, filename)
        };

        // Right segment components
        let (line, col) = buffer.char_to_line_col(buffer.cursor);
        let cursor_info = self.i18n.get("status.cursor")
            .replace("{line}", &(line + 1).to_string())
            .replace("{col}", &(col + 1).to_string());
        
        let selection_info = if let Some(ref range) = buffer.selection {
            format!(" {} ", self.i18n.get("status.selection").replace("{n}", &(range.end - range.start).to_string()))
        } else {
            "".to_string()
        };

        let search_info = if let Some(ref status) = buffer.search_status {
            format!(" {} ", status)
        } else if !buffer.find_results.is_empty() {
            let current = buffer.current_match_idx.map(|i| i + 1).unwrap_or(0);
            let total = buffer.find_results.len();
            format!(" {} ", self.i18n.get("status.matches")
                .replace("{current}", &current.to_string())
                .replace("{total}", &total.to_string()))
        } else {
            "".to_string()
        };

        let encoding = match buffer.encoding {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 BOM",
            Encoding::Utf16Le => "UTF-16LE",
            Encoding::Utf16Be => "UTF-16BE",
            Encoding::ShiftJis => "Shift-JIS",
            Encoding::EucJp => "EUC-JP",
            Encoding::Iso2022Jp => "ISO-2022-JP",
            Encoding::Latin1 => "Latin-1",
        };

        let line_ending = match buffer.line_ending {
            LineEnding::Lf => "LF",
            LineEnding::Crlf => "CRLF",
            LineEnding::Cr => "CR",
        };

        let syntax = buffer.syntax_highlighter.as_ref()
            .map(|h| h.def.meta.name.as_str())
            .unwrap_or_else(|| self.i18n.get("menu.view.syntax_plain"));

        let right_text = format!("{}{} | {} | {} | {} | {} ", 
            search_info, selection_info, cursor_info, encoding, line_ending, syntax);

        // Render left
        let mut cur_x = x;
        for c in left_text.chars() {
            let width = c.width().unwrap_or(0) as u16;
            if cur_x + width <= x + w {
                self.renderer.set_cell(cur_x, y, Cell { ch: c, bg, fg, width: width as u8, ..Default::default() });
                cur_x += width;
            }
        }

        // Render right (right-aligned)
        let mut right_visual_width = 0;
        for c in right_text.chars() {
            right_visual_width += c.width().unwrap_or(0) as u16;
        }

        let mut cur_rx = x + w.saturating_sub(right_visual_width);
        for c in right_text.chars() {
            let width = c.width().unwrap_or(0) as u16;
            if cur_rx >= x && cur_rx + width <= x + w {
                self.renderer.set_cell(cur_rx, y, Cell { ch: c, bg, fg, width: width as u8, ..Default::default() });
            }
            cur_rx += width;
        }
    }

    fn render_command_line(&mut self) {
        let (x, y, w, h) = self.layout.cmdline_bounds();
        if h == 0 {
            return;
        }

        let bg = self.to_ct_color(self.theme.ui.status_bar_bg);
        let fg = self.to_ct_color(self.theme.ui.status_bar_fg);
        let is_light_bar = Self::is_light_color(self.theme.ui.status_bar_bg);
        let err_color = if is_light_bar {
            self.to_ct_color(zee_core::theme::Color::Rgb(185, 28, 28))
        } else {
            self.to_ct_color(zee_core::theme::Color::Rgb(248, 113, 113))
        };
        let insert_color = if is_light_bar {
            self.to_ct_color(zee_core::theme::Color::Rgb(21, 128, 61))
        } else {
            self.to_ct_color(zee_core::theme::Color::Rgb(74, 222, 128))
        };

        // Fill background
        for dx in 0..w {
            self.renderer.set_cell(x + dx, y, Cell { ch: ' ', bg, ..Default::default() });
        }

        if self.is_vi_cmd_mode {
            let mut cur_x = x;
            for c in self.vi_cmd.chars() {
                if cur_x >= x + w { break; }
                let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
                self.renderer.set_cell(cur_x, y, Cell { ch: c, bg, fg, width: cw as u8, ..Default::default() });
                cur_x += cw as u16;
            }
            // Draw block cursor
            if cur_x < x + w {
                self.renderer.set_cell(cur_x, y, Cell { ch: ' ', bg: fg, fg: bg, ..Default::default() });
            }
        } else if let Some((ref msg, is_err)) = self.vi_message {
            let msg_fg = if is_err {
                err_color
            } else {
                fg
            };
            let mut cur_x = x;
            for c in msg.chars() {
                if cur_x >= x + w { break; }
                let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
                self.renderer.set_cell(cur_x, y, Cell { ch: c, bg, fg: msg_fg, width: cw as u8, ..Default::default() });
                cur_x += cw as u16;
            }
        } else if let Some(buf) = self.buffers.get(self.active_buffer) {
            let (hint, hint_fg) = match buf.vi_mode {
                zee_core::ViMode::Insert => {
                    if self.is_ime_active() {
                        ("-- INSERT [あ] --", err_color)
                    } else {
                        ("-- INSERT --", insert_color)
                    }
                }
                zee_core::ViMode::Visual => ("-- VISUAL --", fg),
                zee_core::ViMode::VisualLine => ("-- VISUAL LINE --", fg),
                zee_core::ViMode::VisualBlock => ("-- VISUAL BLOCK --", fg),
                zee_core::ViMode::Normal => ("", fg),
            };
            let mut cur_x = x;
            for c in hint.chars() {
                if cur_x >= x + w { break; }
                let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
                self.renderer.set_cell(cur_x, y, Cell { ch: c, bg, fg: hint_fg, width: cw as u8, ..Default::default() });
                cur_x += cw as u16;
            }
        }
    }


    fn render_too_small(&self, stdout: &mut Stdout) -> Result<()> {
        execute!(
            stdout,
            terminal::Clear(terminal::ClearType::All),
            cursor::MoveTo(0, 0)
        )?;
        let msg = self.i18n.get("status.terminal_too_small")
            .replace("{cols}", &self.width.to_string())
            .replace("{rows}", &self.height.to_string());
        let msg_w = msg.width() as u16;
        let x = (self.width.saturating_sub(msg_w)) / 2;
        let y = self.height / 2;
        execute!(stdout, cursor::MoveTo(x, y))?;
        write!(stdout, "{}", msg)?;
        stdout.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn make_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn make_ctrl_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    #[test]
    fn test_app_new_buffer_and_close() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        assert_eq!(app.buffers.len(), 1);
        assert_eq!(app.focus, Focus::Editor);

        // Perform New Buffer on clean buffer MUST add a new tab (Ctrl+T / Ctrl+N)
        app.perform_action(Action::New);
        assert_eq!(app.buffers.len(), 2);
        assert_eq!(app.active_buffer, 1);

        // Modify buffer and perform New Buffer adds a third buffer
        app.buffers[1].insert(0, "edited");
        app.perform_action(Action::New);
        assert_eq!(app.buffers.len(), 3);
        assert_eq!(app.active_buffer, 2);

        // Close Buffer
        app.perform_action(Action::Close);
        assert_eq!(app.buffers.len(), 2);
        assert_eq!(app.active_buffer, 1);
    }

    #[test]
    fn test_file_open_dialog_workflow() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        
        // Trigger Open File action
        app.perform_action(Action::Open);
        assert_eq!(app.focus, Focus::Dialog);
        assert_eq!(app.pending_op, PendingOp::Open);
        assert!(app.current_dialog.is_some());

        // Cancel dialog
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Editor);
        assert!(app.current_dialog.is_none());
    }

    #[test]
    fn test_file_save_and_unsaved_changes_dialog() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        
        // Modify buffer
        if let Some(buffer) = app.buffers.get_mut(app.active_buffer) {
            buffer.insert(0, "Hello World");
            assert!(buffer.is_modified());
        }

        // Try to exit -> Should trigger unsaved changes MessageDialog
        app.perform_action(Action::Exit);
        assert_eq!(app.focus, Focus::Dialog);
        assert_eq!(app.pending_op, PendingOp::Exit);
        assert!(app.current_dialog.is_some());

        // Select "DontSave" -> Discard changes & exit
        app.handle_dialog_result(DialogResult::Ok(dialog::Action::DontSave));
        assert!(!app.running);
    }

    #[test]
    fn test_i18n_language_switch_and_config() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        
        // Verify default language (ja or en)
        let initial_lang = app.config.language.clone();
        
        // Change language config & reload i18n
        app.config.language = if initial_lang == "ja" { "en".to_string() } else { "ja".to_string() };
        app.i18n = I18n::load(&app.config.language);
        app.refresh_menus();
        
        // Check menu title updated
        let file_menu_label = app.menus[0].label.clone();
        if app.config.language == "ja" {
            assert_eq!(file_menu_label, "ファイル");
        } else {
            assert_eq!(file_menu_label, "File");
        }
    }

    #[test]
    fn test_find_navigation_shortcuts() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        
        if let Some(buffer) = app.buffers.get_mut(app.active_buffer) {
            buffer.insert(0, "alpha beta alpha gamma alpha");
        }

        // Open Find panel (Ctrl+F)
        app.handle_key(make_ctrl_key(KeyCode::Char('f')));
        assert_eq!(app.focus, Focus::Panel);

        // Search for 'alpha'
        for c in "alpha".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        assert_eq!(app.find_panel.find_text, "alpha");
        let buffer = &app.buffers[app.active_buffer];
        assert_eq!(buffer.find_results.len(), 3);
        assert_eq!(buffer.current_match_idx, Some(0));

        // 1. Enter moves to next match (index 1)
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(1));

        // 2. Enter moves to next match (index 2)
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(2));

        // 3. Shift+Enter moves to previous match (index 1)
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(1));

        // 4. Alt+Enter also moves to previous match (for terminals where Shift+Enter sends CR)
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(0));

        // 5. Up arrow moves to previous match (wraps to index 2)
        app.handle_key(make_key(KeyCode::Up));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(2));

        // 6. Down arrow moves to next match (wraps to index 0)
        app.handle_key(make_key(KeyCode::Down));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(0));

        // 7. Ctrl+N moves to next match (index 1)
        app.handle_key(make_ctrl_key(KeyCode::Char('n')));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(1));

        // 8. Ctrl+P moves to previous match (index 0)
        app.handle_key(make_ctrl_key(KeyCode::Char('p')));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(0));

        // 9. Close panel with Esc
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Editor);

        // 10. Global F3 moves to next match (index 1) while focused on Editor
        app.handle_key(make_key(KeyCode::F(3)));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(1));

        // 11. Global Shift+F3 moves to previous match (index 0) while focused on Editor
        app.handle_key(KeyEvent::new(KeyCode::F(3), KeyModifiers::SHIFT));
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(0));
    }

    #[test]
    fn test_markdown_bold_and_heading1_rendering() {
        let _env_guard = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp_dir = std::env::temp_dir();
        let md_path = temp_dir.join("test_md_rendering.md");
        std::fs::write(&md_path, "# Header 1\n**bold text**\n[link text](#url)\n* bullet item\n").unwrap();

        let mut app = App::new(vec![md_path.clone()]).expect("Failed to init App");
        assert_eq!(app.buffers.len(), 1);

        // Switch to Light theme to verify theme heading1 and link colors
        app.perform_action(Action::SetTheme("light".to_string()));
        // Move cursor to EOF so the Light-theme software cursor does not sit on '# Header 1'
        app.buffers[0].cursor = app.buffers[0].rope.len_chars();
        app.recompute_layout();
        app.render_editor();

        let (ex, ey, _ew, _eh) = app.layout.editor_bounds();

        // 1. Line 0: '# Header 1' should have heading1 color (bright green #16a34a)
        let header_cell = app.renderer.get_cell(ex, ey);
        assert_eq!(header_cell.ch, '#');
        let expected_heading1_fg = app.to_ct_color(app.theme.syntax.heading1.expect("heading1 color should be set"));
        assert_eq!(header_cell.fg, expected_heading1_fg);

        // 2. Line 1: leading '**' marker should have bold=false and fg should match comment color (muted gray)
        let marker_cell = app.renderer.get_cell(ex, ey + 1);
        assert_eq!(marker_cell.ch, '*');
        assert!(!marker_cell.bold, "Marker '*' must have bold: false");
        let comment_fg = app.to_ct_color(app.theme.syntax.comment.expect("comment color should be set"));
        assert_eq!(marker_cell.fg, comment_fg, "Marker '*' must have comment color");

        // 3. Line 1: inner character 'b' in '**bold text**' should have bold=true and theme bold color (or editor_fg fallback)
        let inner_bold_cell = app.renderer.get_cell(ex + 2, ey + 1);
        assert_eq!(inner_bold_cell.ch, 'b');
        assert!(inner_bold_cell.bold, "Inner 'b' must have bold: true");
        let expected_bold_fg = app.to_ct_color(app.theme.syntax.bold.unwrap_or(app.theme.editor.foreground));
        assert_eq!(inner_bold_cell.fg, expected_bold_fg, "Inner 'b' should use theme bold color");

        // 4. Line 2: '[link text](#url)' should have link color (deep forest green)
        let link_cell = app.renderer.get_cell(ex, ey + 2);
        assert_eq!(link_cell.ch, '[');
        let expected_link_fg = app.to_ct_color(app.theme.syntax.link.expect("link color should be set"));
        assert_eq!(link_cell.fg, expected_link_fg, "Link should have theme link color");

        // 5. Line 3: '* bullet item' -> '*' should have list_marker color (muted gray #94a3b8)
        let bullet_cell = app.renderer.get_cell(ex, ey + 3);
        assert_eq!(bullet_cell.ch, '*');
        let expected_bullet_fg = app.to_ct_color(app.theme.syntax.list_marker.expect("list_marker color should be set"));
        assert_eq!(bullet_cell.fg, expected_bullet_fg, "Bullet marker '*' should have list_marker color");

        let _ = std::fs::remove_file(&md_path);
    }

    #[test]
    fn test_find_and_replace_panel_workflow() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        
        if let Some(buffer) = app.buffers.get_mut(app.active_buffer) {
            buffer.insert(0, "foo bar foo");
        }

        // Open Find panel (Ctrl+F)
        app.handle_key(make_ctrl_key(KeyCode::Char('f')));
        assert_eq!(app.focus, Focus::Panel);

        // Input search query 'foo'
        app.handle_key(make_key(KeyCode::Char('f')));
        app.handle_key(make_key(KeyCode::Char('o')));
        app.handle_key(make_key(KeyCode::Char('o')));
        assert_eq!(app.find_panel.find_text, "foo");

        let buffer = &app.buffers[app.active_buffer];
        assert_eq!(buffer.find_results.len(), 2);

        // Close panel with Esc
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Editor);

        // Open Project Search dialog with Ctrl+Shift+F
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL | KeyModifiers::SHIFT));
        assert_eq!(app.focus, Focus::Dialog);
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Editor);

        // Open Replace panel with Ctrl+R
        app.handle_key(make_ctrl_key(KeyCode::Char('r')));
        assert_eq!(app.focus, Focus::Panel);
        assert!(app.find_panel.is_replace_mode);

        // Close panel with Esc
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Editor);

        // Open About/Help with Ctrl+H
        app.handle_key(make_ctrl_key(KeyCode::Char('h')));
        assert_eq!(app.focus, Focus::Dialog);
        assert!(app.current_dialog.is_some());
    }

    #[test]
    fn test_find_panel_auto_closes_on_vi_mode_toggle() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        assert!(!app.config.vi_mode);

        // Open Find panel with Ctrl+F
        app.handle_key(make_ctrl_key(KeyCode::Char('f')));
        assert_eq!(app.focus, Focus::Panel);
        assert!(app.layout.panel_height > 0);

        // Toggle Vi mode ON with Ctrl+E -> search panel automatically closes!
        app.handle_key(make_ctrl_key(KeyCode::Char('e')));
        assert!(app.config.vi_mode);
        assert_eq!(app.layout.panel_height, 0);
        assert_eq!(app.focus, Focus::Editor);

        // Toggle Vi mode back to standard mode with Ctrl+E
        app.handle_key(make_ctrl_key(KeyCode::Char('e')));
        assert!(!app.config.vi_mode);
        assert_eq!(app.layout.panel_height, 0);
        assert_eq!(app.focus, Focus::Editor);
    }

    #[test]
    fn test_find_panel_esc_closes_from_editor_focus() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.handle_key(make_ctrl_key(KeyCode::Char('f')));
        assert!(app.layout.panel_height > 0);

        // Switch focus to Editor (simulating clicking editor)
        app.focus = Focus::Editor;
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.layout.panel_height, 0);
    }

    #[test]
    fn test_find_panel_mouse_and_key_navigation() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        use crate::widgets::find_panel::PanelField;

        let mut app = App::new(vec![]).expect("Failed to init App");
        if let Some(buffer) = app.buffers.get_mut(app.active_buffer) {
            buffer.insert(0, "apple banana apple cherry apple");
        }

        // Open Find panel (Ctrl+F)
        app.handle_key(make_ctrl_key(KeyCode::Char('f')));
        assert_eq!(app.focus, Focus::Panel);
        assert_eq!(app.find_panel.focused_field, PanelField::FindInput);

        // Type search text
        for c in "apple".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(0));

        // 1. Tab and BackTab navigation
        app.handle_key(make_key(KeyCode::Tab));
        assert_eq!(app.find_panel.focused_field, PanelField::MatchCase);
        app.handle_key(make_key(KeyCode::Tab));
        assert_eq!(app.find_panel.focused_field, PanelField::WholeWord);
        app.handle_key(make_key(KeyCode::Tab));
        assert_eq!(app.find_panel.focused_field, PanelField::Regex);
        app.handle_key(make_key(KeyCode::Tab));
        assert_eq!(app.find_panel.focused_field, PanelField::Prev);
        app.handle_key(make_key(KeyCode::Tab));
        assert_eq!(app.find_panel.focused_field, PanelField::Next);
        app.handle_key(make_key(KeyCode::Tab));
        assert_eq!(app.find_panel.focused_field, PanelField::Close);
        app.handle_key(make_key(KeyCode::Tab));
        assert_eq!(app.find_panel.focused_field, PanelField::FindInput);

        app.handle_key(make_key(KeyCode::BackTab));
        assert_eq!(app.find_panel.focused_field, PanelField::Close);

        // 2. Arrow key navigation
        app.find_panel.focused_field = PanelField::FindInput;
        app.handle_key(make_key(KeyCode::Right));
        assert_eq!(app.find_panel.focused_field, PanelField::Prev);
        app.handle_key(make_key(KeyCode::Right));
        assert_eq!(app.find_panel.focused_field, PanelField::Next);
        app.handle_key(make_key(KeyCode::Right));
        assert_eq!(app.find_panel.focused_field, PanelField::Close);
        app.handle_key(make_key(KeyCode::Left));
        assert_eq!(app.find_panel.focused_field, PanelField::Next);
        app.handle_key(make_key(KeyCode::Left));
        assert_eq!(app.find_panel.focused_field, PanelField::Prev);
        app.handle_key(make_key(KeyCode::Left));
        assert_eq!(app.find_panel.focused_field, PanelField::FindInput);

        // Arrow down from Prev navigates to MatchCase
        app.find_panel.focused_field = PanelField::Prev;
        app.handle_key(make_key(KeyCode::Down));
        assert_eq!(app.find_panel.focused_field, PanelField::MatchCase);
        app.handle_key(make_key(KeyCode::Right));
        assert_eq!(app.find_panel.focused_field, PanelField::WholeWord);
        app.handle_key(make_key(KeyCode::Right));
        assert_eq!(app.find_panel.focused_field, PanelField::Regex);
        app.handle_key(make_key(KeyCode::Up));
        assert_eq!(app.find_panel.focused_field, PanelField::Next);

        // 3. Mouse click navigation
        let (px, py, _pw, _ph) = app.layout.panel_bounds();
        let find_label = format!("{}: ", app.i18n.get("panel.find"));
        let rep_label = format!("{}: ", app.i18n.get("panel.replace"));
        let find_label_w: u16 = find_label.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let rep_label_w: u16 = rep_label.chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let label_w = find_label_w.max(rep_label_w);
        let input_x = px + 1 + label_w;
        let input_w = 30;

        // Click on Next button
        let prev_w: u16 = format!(" {} ", app.i18n.get("panel.prev")).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let next_btn_x = input_x + input_w + 2 + prev_w + 1 + 1;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: next_btn_x,
            row: py,
            modifiers: KeyModifiers::empty(),
        });
        assert_eq!(app.find_panel.focused_field, PanelField::Next);
        assert_eq!(app.buffers[app.active_buffer].current_match_idx, Some(1));

        // Click on MatchCase toggle on row py + 1
        let mc_btn_x = px + 2;
        let old_mc = app.find_panel.flags.match_case;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: mc_btn_x,
            row: py + 1,
            modifiers: KeyModifiers::empty(),
        });
        assert_eq!(app.find_panel.focused_field, PanelField::MatchCase);
        assert_eq!(app.find_panel.flags.match_case, !old_mc);

        // Click on Close button
        let next_w: u16 = format!(" {} ", app.i18n.get("panel.next")).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
        let close_btn_x = input_x + input_w + 2 + prev_w + 1 + next_w + 1 + 1;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: close_btn_x,
            row: py,
            modifiers: KeyModifiers::empty(),
        });
        assert_eq!(app.layout.panel_height, 0);
        assert_eq!(app.focus, Focus::Editor);
    }

    #[test]
    fn test_menu_submenu_navigation() {
        let mut app = App::new(vec![]).expect("Failed to init App");

        // Open View menu (menu index 2: File=0, Edit=1, View=2, Help=3)
        app.open_menu(2);
        assert_eq!(app.focus, Focus::Menu);
        assert_eq!(app.active_menu, Some(2));
        assert_eq!(app.submenu_stack.len(), 0);

        let encoding_label = app.i18n.get("menu.view.encoding").to_string();
        let reopen_label = app.i18n.get("menu.view.reopen_with_encoding").to_string();

        // Find index of Encoding submenu item in View menu
        let encoding_idx = app.menus[2]
            .items
            .iter()
            .position(|item| matches!(item, MenuItem::Submenu { label, .. } if label == &encoding_label))
            .expect("Encoding submenu not found");

        app.selected_item = encoding_idx;

        // Press Right arrow on Encoding submenu -> Should open Encoding submenu
        app.handle_key(make_key(KeyCode::Right));
        assert_eq!(app.active_menu, Some(2));
        assert_eq!(app.submenu_stack.len(), 1);
        assert_eq!(app.submenu_stack[0], (2, encoding_idx));
        assert_eq!(app.selected_item, 0);

        // Current menu is now Encoding (items: Reopen with Encoding, Convert to Encoding)
        let cur_menu = app.get_current_active_menu();
        assert_eq!(cur_menu.label, encoding_label);

        // Press Right arrow on "Reopen with Encoding" submenu
        app.handle_key(make_key(KeyCode::Right));
        assert_eq!(app.submenu_stack.len(), 2);
        let cur_menu2 = app.get_current_active_menu();
        assert_eq!(cur_menu2.label, reopen_label);

        // Press Left arrow -> Should return to Encoding submenu and restore selected_item to 0
        app.handle_key(make_key(KeyCode::Left));
        assert_eq!(app.submenu_stack.len(), 1);
        assert_eq!(app.selected_item, 0);
        assert_eq!(app.get_current_active_menu().label, encoding_label);

        // Press Left arrow -> Should return to View menu and restore selected_item to encoding_idx
        app.handle_key(make_key(KeyCode::Left));
        assert_eq!(app.submenu_stack.len(), 0);
        assert_eq!(app.selected_item, encoding_idx);
        assert_eq!(app.get_current_active_menu().label, app.menus[2].label);

        // Press Left arrow again on top level menu -> Should move to Edit menu (index 1)
        app.handle_key(make_key(KeyCode::Left));
        assert_eq!(app.active_menu, Some(1));
    }

    #[test]
    fn test_mouse_drag_selection_workflow_tui() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.buffers[0].insert(0, "Hello World from Zee editor!\n");
        app.width = 80;
        app.height = 24;
        app.recompute_layout();

        let (ex, ey, _ew, _eh) = app.layout.editor_bounds();

        // 1. Mouse down at 'W' (column 6 in line 0)
        let mouse_down = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: ex + 6,
            row: ey,
            modifiers: KeyModifiers::empty(),
        };
        app.handle_mouse(mouse_down);
        assert_eq!(app.buffers[0].cursor, 6);
        assert_eq!(app.buffers[0].selection_anchor, Some(6));
        assert_eq!(app.buffers[0].selection, None);

        // 2. Mouse drag to 'd' (column 11)
        let mouse_drag1 = MouseEvent {
            kind: MouseEventKind::Drag(crossterm::event::MouseButton::Left),
            column: ex + 11,
            row: ey,
            modifiers: KeyModifiers::empty(),
        };
        app.handle_mouse(mouse_drag1);
        assert_eq!(app.buffers[0].cursor, 11);
        assert_eq!(app.buffers[0].selection_anchor, Some(6));
        assert_eq!(app.buffers[0].selection, Some(6..11));

        // 3. Mouse drag back to anchor (column 6)
        let mouse_drag_back = MouseEvent {
            kind: MouseEventKind::Drag(crossterm::event::MouseButton::Left),
            column: ex + 6,
            row: ey,
            modifiers: KeyModifiers::empty(),
        };
        app.handle_mouse(mouse_drag_back);
        assert_eq!(app.buffers[0].cursor, 6);
        assert_eq!(app.buffers[0].selection_anchor, Some(6));
        assert_eq!(app.buffers[0].selection, None);

        // 4. Mouse drag backward to 'H' (column 0)
        let mouse_drag_rev = MouseEvent {
            kind: MouseEventKind::Drag(crossterm::event::MouseButton::Left),
            column: ex,
            row: ey,
            modifiers: KeyModifiers::empty(),
        };
        app.handle_mouse(mouse_drag_rev);
        assert_eq!(app.buffers[0].cursor, 0);
        assert_eq!(app.buffers[0].selection_anchor, Some(6));
        assert_eq!(app.buffers[0].selection, Some(0..6));

        // 5. Mouse up
        let mouse_up = MouseEvent {
            kind: MouseEventKind::Up(crossterm::event::MouseButton::Left),
            column: ex,
            row: ey,
            modifiers: KeyModifiers::empty(),
        };
        app.handle_mouse(mouse_up);
        assert_eq!(app.buffers[0].selection, Some(0..6));
    }

    #[test]
    fn test_vi_mode_ime_normalization_normal_mode() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.vi_mode = true;
        app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        app.buffers[0].insert(0, "line1\nline2\nline3\n");
        app.buffers[0].cursor = 0;

        // 1. Full-width 'ｊ' moves cursor down
        app.handle_key(make_key(KeyCode::Char('ｊ')));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 1);

        // 2. Full-width 'ｋ' moves cursor up
        app.handle_key(make_key(KeyCode::Char('ｋ')));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 0);

        // 3. Enter moves cursor down to next line
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 1);

        // 4. Kana 'い' enters insert mode
        app.handle_key(make_key(KeyCode::Char('い')));
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Insert);

        // Return to normal mode
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Normal);

        // 5. Kana 'あ' moves cursor right and enters insert mode
        let cur_before = app.buffers[0].cursor;
        app.handle_key(make_key(KeyCode::Char('あ')));
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Insert);
        assert_eq!(app.buffers[0].cursor, cur_before + 1);

        // Return to normal mode
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Normal);

        // 6. Japanese sokuon 'っ' deletes line (vi 'dd')
        let lines_before = app.buffers[0].line_count();
        app.handle_key(make_key(KeyCode::Char('っ')));
        assert_eq!(app.buffers[0].line_count(), lines_before - 1);

        // 7. Full-width colon '：' enters vi cmd mode
        app.handle_key(make_key(KeyCode::Char('：')));
        assert!(app.is_vi_cmd_mode);
        assert_eq!(app.vi_cmd, ":");

        // Type full-width 'ｗ' into cmd mode
        app.handle_key(make_key(KeyCode::Char('ｗ')));
        assert_eq!(app.vi_cmd, ":w");

        // Cancel cmd mode with Esc
        app.handle_key(make_key(KeyCode::Esc));
        assert!(!app.is_vi_cmd_mode);
    }

    #[test]
    fn test_app_vi_mode_defaults_off_at_startup() {
        let app = App::new(vec![]).expect("Failed to init App");
        assert!(!app.config.vi_mode, "Vi mode config should default to false");
        assert_eq!(app.buffers.len(), 1);
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Insert, "Initial buffer should be in Insert mode");
    }

    #[test]
    fn test_vi_mode_ex_commands() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.vi_mode = true;
        app.recompute_layout();
        app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        app.buffers[0].insert(0, "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\n");

        // 1. Jump to line via :3
        app.handle_key(make_key(KeyCode::Char(':')));
        assert!(app.is_vi_cmd_mode);
        app.handle_key(make_key(KeyCode::Char('3')));
        app.handle_key(make_key(KeyCode::Enter));
        assert!(!app.is_vi_cmd_mode);
        let (line, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line, 2); // 0-based index for line 3

        // 2. Set number option via :set nu
        app.handle_key(make_key(KeyCode::Char(':')));
        for c in "set nu".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.handle_key(make_key(KeyCode::Enter));
        assert!(app.config.line_numbers);
        assert_eq!(app.vi_message, Some(("number enabled".into(), false)));

        // 3. Unknown command feedback
        app.handle_key(make_key(KeyCode::Char(':')));
        for c in "foo".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.handle_key(make_key(KeyCode::Enter));
        // 4. Substitute command via :%s/Line/Item/g
        app.handle_key(make_key(KeyCode::Char(':')));
        for c in "%s/Line/Item/g".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.vi_message, Some(("5 substitution(s) made".into(), false)));
        assert_eq!(app.buffers[0].rope.to_string(), "Item 1\nItem 2\nItem 3\nItem 4\nItem 5\n");

        // 5. Substitute with uppercase characters like %s/English/english/g
        let len = app.buffers[0].rope.len_chars();
        app.buffers[0].delete(0..len);
        app.buffers[0].insert(0, "English language and English text\n");
        app.handle_key(make_key(KeyCode::Char(':')));
        for c in "%s/English/english/g".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.vi_message, Some(("2 substitution(s) made".into(), false)));
        assert_eq!(app.buffers[0].rope.to_string(), "english language and english text\n");

        // 6. Substitute with Japanese characters :%s/日本語/Japanese/g
        let len = app.buffers[0].rope.len_chars();
        app.buffers[0].delete(0..len);
        app.buffers[0].insert(0, "日本語のテストと日本語のテキスト\n");
        app.handle_key(make_key(KeyCode::Char(':')));
        for c in "%s/日本語/Japanese/g".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.vi_message, Some(("2 substitution(s) made".into(), false)));
        assert_eq!(app.buffers[0].rope.to_string(), "JapaneseのテストとJapaneseのテキスト\n");

        // 7. Vi command mode backspace on Japanese multi-byte characters
        app.handle_key(make_key(KeyCode::Char(':')));
        for c in "%s/日本語".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        assert_eq!(app.vi_cmd, ":%s/日本語");
        app.handle_key(make_key(KeyCode::Backspace));
        assert_eq!(app.vi_cmd, ":%s/日本");
        app.handle_key(make_key(KeyCode::Backspace));
        assert_eq!(app.vi_cmd, ":%s/日");
        app.handle_key(make_key(KeyCode::Backspace));
        assert_eq!(app.vi_cmd, ":%s/");
        app.handle_key(make_key(KeyCode::Esc));
        assert!(!app.is_vi_cmd_mode);
        assert_eq!(app.vi_cmd, "");

        // 8. Global delete command via :g/pattern/d
        let len = app.buffers[0].rope.len_chars();
        app.buffers[0].delete(0..len);
        app.buffers[0].insert(0, "# Comment 1\nserver {\n  listen 80;\n}\n# Comment 2\n");
        app.handle_key(make_key(KeyCode::Char(':')));
        for c in "g/^#/d".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[0].rope.to_string(), "server {\n  listen 80;\n}\n");

        // 9. Read file command via :r
        let temp_dir = std::env::temp_dir();
        let snippet_path = temp_dir.join(format!("zee_snippet_{}.conf", std::process::id()));
        std::fs::write(&snippet_path, "  server_name example.com;\n").unwrap();
        app.buffers[0].cursor = 0; // line 1 (server {)
        app.handle_key(make_key(KeyCode::Char(':')));
        let cmd_str = format!("r {}", snippet_path.to_string_lossy());
        for c in cmd_str.chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.handle_key(make_key(KeyCode::Enter));
        assert!(app.buffers[0].rope.to_string().contains("server_name example.com;"));
        let _ = std::fs::remove_file(snippet_path);
    }

    #[test]
    fn test_vi_mode_text_objects_workflow() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.vi_mode = true;
        app.recompute_layout();
        app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        app.buffers[0].insert(0, "let name = \"alice\";\nlet sum = add(10, 20);\n");

        // 1. ci" on "alice" -> should delete inside quotes and enter Insert mode
        app.buffers[0].cursor = 13; // on 'l' in "alice"
        app.handle_key(make_key(KeyCode::Char('c')));
        app.handle_key(make_key(KeyCode::Char('i')));
        app.handle_key(make_key(KeyCode::Char('"')));
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Insert);
        assert_eq!(app.buffers[0].rope.to_string(), "let name = \"\";\nlet sum = add(10, 20);\n");

        // Return to Normal mode
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Normal);

        // 2. di( on (10, 20) -> should delete inside parens
        let paren_pos = app.buffers[0].rope.to_string().find("10").unwrap();
        app.buffers[0].cursor = paren_pos;
        app.handle_key(make_key(KeyCode::Char('d')));
        app.handle_key(make_key(KeyCode::Char('i')));
        app.handle_key(make_key(KeyCode::Char('(')));
        assert_eq!(app.buffers[0].rope.to_string(), "let name = \"\";\nlet sum = add();\n");

        // 3. diw on word 'sum'
        let sum_pos = app.buffers[0].rope.to_string().find("sum").unwrap();
        app.buffers[0].cursor = sum_pos;
        app.handle_key(make_key(KeyCode::Char('d')));
        app.handle_key(make_key(KeyCode::Char('i')));
        app.handle_key(make_key(KeyCode::Char('w')));
        assert_eq!(app.buffers[0].rope.to_string(), "let name = \"\";\nlet  = add();\n");

        // 4. Visual selection via vi(
        let add_pos = app.buffers[0].rope.to_string().find("add").unwrap();
        app.buffers[0].cursor = add_pos;
        app.buffers[0].insert(add_pos + 4, "foo, bar"); // let  = add(foo, bar);
        app.buffers[0].cursor = add_pos + 5; // inside (foo, bar)
        app.buffers[0].vi_mode = zee_core::ViMode::Visual;
        app.handle_key(make_key(KeyCode::Char('i')));
        app.handle_key(make_key(KeyCode::Char('(')));
        assert!(app.buffers[0].selection.is_some());
        let sel = app.buffers[0].selection.as_ref().unwrap();
        assert_eq!(&app.buffers[0].rope.slice(sel.clone()).to_string(), "foo, bar");
    }

    #[test]
    fn test_vi_mode_count_motions() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.vi_mode = true;
        app.recompute_layout();
        app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        app.buffers[0].insert(0, "aaa bbb ccc ddd eee\nfff ggg hhh\niii jjj kkk\n");
        app.buffers[0].cursor = 0;

        // 3w -> jump forward 3 words
        app.handle_key(make_key(KeyCode::Char('3')));
        app.handle_key(make_key(KeyCode::Char('w')));
        assert_eq!(app.buffers[0].cursor, 12); // starts of "ddd"

        // 2j -> move down 2 lines
        app.handle_key(make_key(KeyCode::Char('2')));
        app.handle_key(make_key(KeyCode::Char('j')));
        let (line, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line, 2);

        // 1G -> jump to first line
        app.handle_key(make_key(KeyCode::Char('1')));
        app.handle_key(make_key(KeyCode::Char('G')));
        let (line, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line, 0);

        // 2dd -> delete 2 lines
        app.handle_key(make_key(KeyCode::Char('2')));
        app.handle_key(make_key(KeyCode::Char('d')));
        app.handle_key(make_key(KeyCode::Char('d')));
        assert_eq!(app.buffers[0].rope.to_string(), "iii jjj kkk\n");
    }

    #[test]
    fn test_vi_mode_screen_and_sentence_motions() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.vi_mode = true;
        app.width = 80;
        app.height = 24;
        app.renderer.resize(80, 24);
        app.recompute_layout();
        app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        
        let text = (0..100).map(|i| format!("Line {}. Another sentence! Yet another?", i)).collect::<Vec<_>>().join("\n");
        app.buffers[0].insert(0, &text);
        app.buffers[0].cursor = 0;

        // Sentence motions: ')' moves to next sentence
        app.handle_key(make_key(KeyCode::Char(')')));
        assert!(app.buffers[0].cursor > 0);

        // Sentence motions: '(' moves back to first sentence
        app.handle_key(make_key(KeyCode::Char('(')));
        assert_eq!(app.buffers[0].cursor, 0);

        // H moves to top line of viewport
        app.buffers[0].scroll_row = 10;
        app.handle_key(make_key(KeyCode::Char('H')));
        let (line_h, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line_h, 10);

        // M moves to middle of viewport
        let (_, _, _, eh) = app.layout.editor_bounds();
        app.handle_key(make_key(KeyCode::Char('M')));
        let (line_m, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line_m, 10 + (eh as usize) / 2);

        // L moves to bottom of viewport
        app.handle_key(make_key(KeyCode::Char('L')));
        let (line_l, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line_l, 10 + (eh as usize).saturating_sub(1));

        // Ctrl-Y scrolls up 1 line
        let old_scroll = app.buffers[0].scroll_row;
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert_eq!(app.buffers[0].scroll_row, old_scroll.saturating_sub(1));
    }

    #[test]
    fn test_standard_editor_typing_and_navigation() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.tab_size = 4;
        assert!(!app.config.vi_mode);
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Insert);

        // Type "Hello World"
        for c in "Hello World".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        assert_eq!(app.buffers[0].rope.to_string(), "Hello World");
        assert_eq!(app.buffers[0].cursor, 11);

        // Move Left 5 times (to space between Hello and World)
        for _ in 0..5 {
            app.handle_key(make_key(KeyCode::Left));
        }
        assert_eq!(app.buffers[0].cursor, 6);

        // Backspace to delete the space
        app.handle_key(make_key(KeyCode::Backspace));
        assert_eq!(app.buffers[0].rope.to_string(), "HelloWorld");
        assert_eq!(app.buffers[0].cursor, 5);

        // Delete key deletes character under cursor ('W')
        app.handle_key(make_key(KeyCode::Delete));
        assert_eq!(app.buffers[0].rope.to_string(), "Helloorld");

        // Enter key inserts newline
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[0].rope.to_string(), "Hello\norld");
        assert_eq!(app.buffers[0].line_count(), 2);

        // Home key moves to start of line
        app.handle_key(make_key(KeyCode::Home));
        let (_, col) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(col, 0);

        // End key moves to end of line
        app.handle_key(make_key(KeyCode::End));
        let (_, col_end) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(col_end, 4);

        // Tab key inserts 4 spaces when expand_tab is enabled
        app.config.expand_tab = true;
        app.handle_key(make_key(KeyCode::Tab));
        assert_eq!(app.buffers[0].rope.to_string(), "Hello\norld    ");

        // Add 30 lines to test PageUp and PageDown
        for i in 0..30 {
            let line = format!("\nLine {}", i);
            let len = app.buffers[0].rope.len_chars();
            app.buffers[0].insert(len, &line);
        }
        let last_line = app.buffers[0].line_count() - 1;
        let last_col = app.buffers[0].get_line_max_col(last_line);
        app.buffers[0].cursor = app.buffers[0].line_col_to_char(last_line, last_col);
        let (cur_line_before, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(cur_line_before, 31);

        // PageUp moves up 20 lines
        app.handle_key(make_key(KeyCode::PageUp));
        let (cur_line_up, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(cur_line_up, 11);

        // PageDown moves down 20 lines
        app.handle_key(make_key(KeyCode::PageDown));
        let (cur_line_down, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(cur_line_down, 31);
    }

    #[test]
    fn test_clipboard_and_selection_operations() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.buffers[0].insert(0, "The quick brown fox");

        // Select "quick " (chars 4..10)
        app.buffers[0].selection = Some(4..10);
        app.buffers[0].selection_anchor = Some(4);
        app.buffers[0].cursor = 10;

        // Cut operation removes selection
        app.perform_action(Action::Cut);
        assert_eq!(app.buffers[0].rope.to_string(), "The brown fox");
        assert_eq!(app.buffers[0].selection, None);

        // Select All (via Action::SelectAll)
        app.perform_action(Action::SelectAll);
        assert_eq!(app.buffers[0].selection, Some(0..app.buffers[0].rope.len_chars()));

        // Backspace replaces entire selection
        app.handle_key(make_key(KeyCode::Backspace));
        assert_eq!(app.buffers[0].rope.to_string(), "");
        assert_eq!(app.buffers[0].cursor, 0);
    }

    static CONFIG_DIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn test_ui_menu_and_view_toggles() {
        let _config_lock = CONFIG_DIR_LOCK.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_ui_toggles_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        zee_core::Config::set_custom_config_dir(Some(temp_dir.clone()));

        let mut app = App::new(vec![]).expect("Failed to init App");

        // 1. Toggle Sidebar
        let initial_sidebar = app.sidebar.visible;
        app.perform_action(Action::ToggleSidebar);
        assert_eq!(app.sidebar.visible, !initial_sidebar);
        app.perform_action(Action::ToggleSidebar);
        assert_eq!(app.sidebar.visible, initial_sidebar);

        // 2. Toggle Line Numbers
        let initial_ln = app.config.line_numbers;
        app.perform_action(Action::ToggleLineNumbers);
        assert_eq!(app.config.line_numbers, !initial_ln);
        app.perform_action(Action::ToggleLineNumbers);
        assert_eq!(app.config.line_numbers, initial_ln);

        // 3. Toggle Word Wrap
        let initial_wrap = app.config.word_wrap;
        app.perform_action(Action::ToggleWordWrap);
        assert_eq!(app.config.word_wrap, !initial_wrap);
        app.perform_action(Action::ToggleWordWrap);
        assert_eq!(app.config.word_wrap, initial_wrap);

        // 4. Toggle Vi Mode
        assert!(!app.config.vi_mode);
        app.perform_action(Action::ToggleViMode);
        assert!(app.config.vi_mode);
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Normal);
        app.perform_action(Action::ToggleViMode);
        assert!(!app.config.vi_mode);
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Insert);

        zee_core::Config::set_custom_config_dir(None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_multi_buffer_tab_navigation() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        assert_eq!(app.buffers.len(), 1);

        // Add 2 more buffers
        app.buffers[0].insert(0, "buf1");
        app.perform_action(Action::New);
        app.buffers[1].insert(0, "buf2");
        app.perform_action(Action::New);
        assert_eq!(app.buffers.len(), 3);
        assert_eq!(app.active_buffer, 2);

        // Ctrl+Tab moves forward and wraps around
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL));
        assert_eq!(app.active_buffer, 0);
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL));
        assert_eq!(app.active_buffer, 1);

        // Ctrl+PageUp moves backward
        app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL));
        assert_eq!(app.active_buffer, 0);
        app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL));
        assert_eq!(app.active_buffer, 2);

        // Close active buffer
        app.perform_action(Action::Close);
        assert_eq!(app.buffers.len(), 2);
    }

    #[test]
    fn test_settings_dialog_open_from_menu_and_keyboard_navigation() {
        let _config_lock = CONFIG_DIR_LOCK.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_settings_nav_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        zee_core::Config::set_custom_config_dir(Some(temp_dir.clone()));

        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.sidebar = true;
        app.sidebar.visible = true;
        app.config.sidebar_position = "left".to_string();

        // Open File menu (index 0)
        app.open_menu(0);
        assert_eq!(app.focus, Focus::Menu);

        // Find Preferences menu item index
        let pref_idx = app.menus[0].items.iter().position(|item| match item {
            MenuItem::Action { action, .. } => *action == Action::OpenSettings,
            _ => false,
        }).expect("Preferences menu item not found in File menu");

        // Navigate to Preferences in menu
        app.selected_item = pref_idx;
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // Dialog must be open and focus MUST be Focus::Dialog
        assert!(app.current_dialog.is_some());
        assert_eq!(app.focus, Focus::Dialog);

        // Navigate down to row 2 (Sidebar Position)
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));

        // Toggle sidebar position using Right arrow
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));

        // Save & Apply using 's' key
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));

        // Dialog should be closed and setting applied
        assert!(app.current_dialog.is_none());
        assert_eq!(app.focus, Focus::Editor);
        assert_eq!(app.config.sidebar_position, "right");
        assert!(app.layout.is_right_sidebar);

        zee_core::Config::set_custom_config_dir(None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_settings_dialog_open_and_mouse_click_navigation() {
        let _config_lock = CONFIG_DIR_LOCK.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_settings_mouse_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        zee_core::Config::set_custom_config_dir(Some(temp_dir.clone()));

        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.sidebar = true;
        app.sidebar.visible = true;
        app.config.sidebar_position = "left".to_string();

        // Open settings via Ctrl+, shortcut
        app.handle_key(KeyEvent::new(KeyCode::Char(','), KeyModifiers::CONTROL));
        assert!(app.current_dialog.is_some());
        assert_eq!(app.focus, Focus::Dialog);

        let (dx, dy, dw, _dh) = {
            let d = app.current_dialog.as_ref().unwrap();
            app.layout.dialog_bounds(d.dimensions())
        };

        // Simulate click on row 2 (Sidebar Position: dy + 2 + 2 = dy + 4)
        // Click on right half to cycle to next value ("right")
        let click_x = dx + dw - 5;
        let click_y = dy + 4;
        let mouse_down = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: click_x,
            row: click_y,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(mouse_down);

        // Simulate click on Save & Apply button (BUTTON_ROW: dy + 2 + BUTTON_ROW)
        // Click left half of buttons row (Save button is on left half)
        let save_click_x = dx + 10;
        let save_click_y = dy + 2 + crate::widgets::dialog::SettingsDialog::BUTTON_ROW as u16;
        let mouse_save = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: save_click_x,
            row: save_click_y,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(mouse_save);

        // Dialog should be closed and settings saved
        assert!(app.current_dialog.is_none());
        assert_eq!(app.config.sidebar_position, "right");
        assert!(app.layout.is_right_sidebar);

        zee_core::Config::set_custom_config_dir(None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_context_menu_no_refresh_item() {
        let i18n = zee_core::I18n::load("en");
        let path = std::path::PathBuf::from("/test/sample.rs");
        let dialog = crate::widgets::dialog::FileContextMenuDialog::new(path, false, false, &i18n);

        // Ensure "refresh" is NOT present in context menu options
        assert!(!dialog.options.iter().any(|(action, _)| *action == "refresh"));
    }

    #[test]
    fn test_settings_dialog_dropdown_language_selection_in_app() {
        let _config_lock = CONFIG_DIR_LOCK.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_settings_lang_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        zee_core::Config::set_custom_config_dir(Some(temp_dir.clone()));

        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.language = "auto".to_string();

        // Open settings via Ctrl+, shortcut
        app.handle_key(KeyEvent::new(KeyCode::Char(','), KeyModifiers::CONTROL));
        assert!(app.current_dialog.is_some());
        assert_eq!(app.focus, Focus::Dialog);

        // Move Down to Language row (row 1)
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));

        // Press Enter to open dropdown menu
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // Move Down inside dropdown to select next language (e.g. "en")
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));

        // Press Enter to confirm and select from dropdown
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // Press 's' to Save & Apply
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));

        // Dialog should be closed and setting applied
        assert!(app.current_dialog.is_none());
        assert_eq!(app.focus, Focus::Editor);
        assert_eq!(app.config.language, "en");

        zee_core::Config::set_custom_config_dir(None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sidebar_context_menu_new_file_and_open_workflow() {
        let temp_dir = std::env::temp_dir().join("zee_test_tui_sidebar_new_file");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let mut app = App::new(vec![]).expect("Failed to init App");
        app.sidebar.file_tree.set_root(&temp_dir);

        // 1. Simulate selecting "new_file" action from context menu on root directory
        let action = dialog::Action::FileContextMenuAction {
            action: "new_file",
            path: temp_dir.clone(),
            is_dir: true,
        };
        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Ok(action));

        // Input dialog must now be open
        assert!(app.current_dialog.is_some());
        assert_eq!(app.focus, Focus::Dialog);

        // 2. Type "sample.txt" in InputDialog
        for c in "sample.txt".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }

        // 3. Confirm with Enter
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // Dialog should be closed, and file should be created on disk and opened in buffer
        assert!(app.current_dialog.is_none());
        let expected_file = temp_dir.join("sample.txt");
        assert!(expected_file.exists());
        assert_eq!(app.buffers[app.active_buffer].path.as_deref(), Some(expected_file.as_path()));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sidebar_context_menu_rename_and_delete_workflow() {
        let temp_dir = std::env::temp_dir().join("zee_test_tui_sidebar_rename_delete");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let initial_file = temp_dir.join("origin.txt");
        std::fs::write(&initial_file, "hello world").unwrap();

        let mut app = App::new(vec![initial_file.clone()]).expect("Failed to init App");
        app.sidebar.file_tree.set_root(&temp_dir);
        assert_eq!(app.buffers[app.active_buffer].path.as_deref(), Some(initial_file.as_path()));

        // 1. Rename file: trigger "rename" from context menu
        let action = dialog::Action::FileContextMenuAction {
            action: "rename",
            path: initial_file.clone(),
            is_dir: false,
        };
        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Ok(action));
        assert!(app.current_dialog.is_some());

        // Backspace to clear "origin.txt" and type "renamed.txt"
        for _ in 0.."origin.txt".len() {
            app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
        for c in "renamed.txt".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // File on disk must be renamed and buffer path updated
        let renamed_file = temp_dir.join("renamed.txt");
        assert!(!initial_file.exists());
        assert!(renamed_file.exists());
        assert_eq!(app.buffers[app.active_buffer].path.as_deref(), Some(renamed_file.as_path()));

        // 2. Delete file: trigger "delete" from context menu
        let action_delete = dialog::Action::FileContextMenuAction {
            action: "delete",
            path: renamed_file.clone(),
            is_dir: false,
        };
        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Ok(action_delete));
        assert!(app.current_dialog.is_some());

        // Confirm deletion with Enter (Yes button)
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // File should be deleted on disk and removed from buffers
        assert!(!renamed_file.exists());
        assert!(app.current_dialog.is_none());
        assert_ne!(app.buffers[app.active_buffer].path.as_deref(), Some(renamed_file.as_path()));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_menu_and_submenu_mouse_click_interaction() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.width = 80;
        app.height = 24;
        app.recompute_layout();

        // 1. Click on "View" menu in menu bar (index 2)
        let view_start = app.layout.menu_bar_items[2].1;
        let menu_bar_click = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: view_start,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(menu_bar_click);

        assert_eq!(app.focus, Focus::Menu);
        assert_eq!(app.active_menu, Some(2));
        assert_eq!(app.submenu_stack.len(), 0);

        // Render to populate dropdown_rects
        let mut sink = std::io::sink();
        let _ = app.renderer.present(&mut sink);
        app.dropdown_rects.clear();
        let menu = app.menus[2].clone();
        app.render_dropdown(view_start, 1, &menu, 0);

        // Find Encoding submenu item in View menu
        let encoding_label = app.i18n.get("menu.view.encoding").to_string();
        let (enc_rx, enc_ry, enc_rw, _enc_rh, enc_depth, enc_idx) = app.dropdown_rects
            .iter()
            .find(|(_rx, _ry, _rw, _rh, depth, idx)| {
                *depth == 0 && matches!(&menu.items[*idx], MenuItem::Submenu { label, .. } if label == &encoding_label)
            })
            .copied()
            .expect("Encoding submenu item not found in dropdown_rects");

        assert_eq!(enc_depth, 0);

        // 2. Click on the Encoding submenu item using mouse
        let click_encoding = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: enc_rx + enc_rw / 2,
            row: enc_ry,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(click_encoding);

        // Submenu should be open!
        assert_eq!(app.focus, Focus::Menu);
        assert_eq!(app.active_menu, Some(2));
        assert_eq!(app.submenu_stack.len(), 1);
        assert_eq!(app.submenu_stack[0], (2, enc_idx));

        // Re-render dropdowns including opened submenu
        app.dropdown_rects.clear();
        app.render_dropdown(view_start, 1, &menu, 0);

        // Both parent menu items (depth 0) and submenu items (depth 1) must be in dropdown_rects!
        let has_depth_0 = app.dropdown_rects.iter().any(|(_, _, _, _, depth, _)| *depth == 0);
        let has_depth_1 = app.dropdown_rects.iter().any(|(_, _, _, _, depth, _)| *depth == 1);
        assert!(has_depth_0, "Parent menu rects should still be registered in dropdown_rects");
        assert!(has_depth_1, "Submenu rects should be registered in dropdown_rects");

        // 3. Click on a submenu item: "Reopen with Encoding"
        let reopen_label = app.i18n.get("menu.view.reopen_with_encoding").to_string();
        let sub_menu = app.get_current_active_menu().clone();
        let (reopen_rx, reopen_ry, reopen_rw, _reopen_rh, reopen_depth, reopen_idx) = app.dropdown_rects
            .iter()
            .find(|(_rx, _ry, _rw, _rh, depth, idx)| {
                *depth == 1 && matches!(&sub_menu.items[*idx], MenuItem::Submenu { label, .. } if label == &reopen_label)
            })
            .copied()
            .expect("Reopen with Encoding submenu not found in dropdown_rects");

        assert_eq!(reopen_depth, 1);

        let click_reopen = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: reopen_rx + reopen_rw / 2,
            row: reopen_ry,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(click_reopen);

        // Should now be at submenu depth 2
        assert_eq!(app.submenu_stack.len(), 2);
        assert_eq!(app.submenu_stack[1], (2, reopen_idx));

        // 4. Click back on the parent menu item at depth 0 (e.g. Word Wrap toggle)
        app.dropdown_rects.clear();
        app.render_dropdown(view_start, 1, &menu, 0);

        let word_wrap_label = app.i18n.get("menu.view.word_wrap").to_string();
        let (ww_rx, ww_ry, ww_rw, _ww_rh, _ww_depth, _ww_idx) = app.dropdown_rects
            .iter()
            .find(|(_rx, _ry, _rw, _rh, depth, idx)| {
                *depth == 0 && matches!(&menu.items[*idx], MenuItem::Toggle { label, .. } if label == &word_wrap_label)
            })
            .copied()
            .expect("Word Wrap toggle not found in dropdown_rects");

        let initial_wrap = app.config.word_wrap;
        let click_word_wrap = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: ww_rx + ww_rw / 2,
            row: ww_ry,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(click_word_wrap);

        // Clicking an action/toggle in parent menu should execute it, close the menu, and clear submenu_stack!
        assert_eq!(app.active_menu, None);
        assert_eq!(app.focus, Focus::Editor);
        assert_eq!(app.submenu_stack.len(), 0);
        assert_eq!(app.config.word_wrap, !initial_wrap);
    }

    #[test]
    fn test_submenu_edge_screen_bounds_clamping() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        // Narrow terminal to test right-edge clamping
        app.width = 50;
        app.height = 20;
        app.recompute_layout();

        // Open View menu
        app.open_menu(2);
        let encoding_label = app.i18n.get("menu.view.encoding").to_string();
        let encoding_idx = app.menus[2]
            .items
            .iter()
            .position(|item| matches!(item, MenuItem::Submenu { label, .. } if label == &encoding_label))
            .expect("Encoding submenu not found");

        app.selected_item = encoding_idx;
        app.submenu_stack.push((2, encoding_idx));

        // Render dropdown near the right edge
        app.dropdown_rects.clear();
        let menu = app.menus[2].clone();
        app.render_dropdown(35, 1, &menu, 0);

        // Every registered dropdown rectangle must be completely within [0, app.width) horizontally
        // and [0, app.height) vertically!
        for (rx, ry, rw, rh, depth, idx) in &app.dropdown_rects {
            assert!(
                *rx + *rw <= app.width,
                "Rect for depth {} item {} exceeds screen width: rx={}, rw={}, width={}",
                depth, idx, rx, rw, app.width
            );
            assert!(
                *ry + *rh <= app.height,
                "Rect for depth {} item {} exceeds screen height: ry={}, rh={}, height={}",
                depth, idx, ry, rh, app.height
            );
        }
    }

    #[test]
    fn test_sidebar_context_menu_toggle_hidden_workflow() {
        let _config_lock = CONFIG_DIR_LOCK.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_sb_toggle_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        zee_core::Config::set_custom_config_dir(Some(temp_dir.clone()));

        let mut app = App::new(vec![]).expect("Failed to init App");
        let initial_hidden = app.config.show_hidden;

        // Trigger toggle_hidden from context menu action
        let action = dialog::Action::FileContextMenuAction {
            action: "toggle_hidden",
            path: std::path::PathBuf::from("/dummy"),
            is_dir: false,
        };
        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Ok(action));

        assert_eq!(app.config.show_hidden, !initial_hidden);
        assert_eq!(app.sidebar.file_tree.show_hidden, !initial_hidden);

        zee_core::Config::set_custom_config_dir(None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_tui_tab_key_inserts_spaces_matching_tab_size() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.focus = Focus::Editor;
        app.config.expand_tab = true;
        app.config.tab_size = 2;

        // Press Tab in standard editor
        app.handle_key(make_key(KeyCode::Tab));
        let buffer = app.buffers.get(app.active_buffer).unwrap();
        assert_eq!(buffer.rope.to_string(), "  ");

        // Change tab_size to 4 and press Tab again
        app.config.tab_size = 4;
        app.handle_key(make_key(KeyCode::Tab));
        let buffer = app.buffers.get(app.active_buffer).unwrap();
        assert_eq!(buffer.rope.to_string(), "      ");
    }

    #[test]
    fn test_tui_ctrl_e_toggles_vi_mode() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.focus = Focus::Editor;
        assert!(!app.config.vi_mode);
        assert_eq!(app.buffers[app.active_buffer].vi_mode, zee_core::ViMode::Insert);

        // Press Ctrl+E to turn Vi mode ON
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.config.vi_mode);
        assert_eq!(app.buffers[app.active_buffer].vi_mode, zee_core::ViMode::Normal);

        // Press Ctrl+E again to turn Vi mode OFF
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(!app.config.vi_mode);
        assert_eq!(app.buffers[app.active_buffer].vi_mode, zee_core::ViMode::Insert);

        // Also test F4 toggle
        app.handle_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
        assert!(app.config.vi_mode);
        assert_eq!(app.buffers[app.active_buffer].vi_mode, zee_core::ViMode::Normal);

        app.handle_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
        assert!(!app.config.vi_mode);
        assert_eq!(app.buffers[app.active_buffer].vi_mode, zee_core::ViMode::Insert);
    }

    #[test]
    fn test_tui_page_up_down_home_end_navigation() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.focus = Focus::Editor;

        // Populate multi-line content
        for i in 0..50 {
            let line = format!("Line {:02} test content\n", i);
            let len = app.buffers[0].rope.len_chars();
            app.buffers[0].insert(len, &line);
        }

        // 1. Standard mode: Home and End
        app.buffers[0].cursor = 5; // Middle of Line 0
        app.handle_key(make_key(KeyCode::Home));
        assert_eq!(app.buffers[0].cursor, 0);

        app.handle_key(make_key(KeyCode::End));
        let (_, col_end) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(col_end, 20); // Length of "Line 00 test content"

        // Standard mode: PageDown and PageUp
        app.handle_key(make_key(KeyCode::PageDown));
        let (line_pd, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line_pd, 20);

        app.handle_key(make_key(KeyCode::PageUp));
        let (line_pu, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line_pu, 0);

        // 2. Vi Normal Mode: Home, End, PageDown, PageUp
        app.perform_action(Action::ToggleViMode);
        assert!(app.config.vi_mode);
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Normal);

        app.buffers[0].cursor = 8;
        app.handle_key(make_key(KeyCode::Home));
        assert_eq!(app.buffers[0].cursor, 0);

        app.handle_key(make_key(KeyCode::End));
        let (_, col_vi_end) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(col_vi_end, 20);

        app.handle_key(make_key(KeyCode::PageDown));
        let (line_vi_pd, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line_vi_pd, 20);

        app.handle_key(make_key(KeyCode::PageUp));
        let (line_vi_pu, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line_vi_pu, 0);

        // 3. Vi Visual Mode: Home, End, PageDown, PageUp with selection expansion
        app.handle_key(make_key(KeyCode::Char('v')));
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Visual);

        app.handle_key(make_key(KeyCode::End));
        assert!(app.buffers[0].selection.is_some());

        app.handle_key(make_key(KeyCode::PageDown));
        let (line_v_pd, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line_v_pd, 20);
        assert!(app.buffers[0].selection.is_some());

        app.handle_key(make_key(KeyCode::PageUp));
        let (line_v_pu, _) = app.buffers[0].char_to_line_col(app.buffers[0].cursor);
        assert_eq!(line_v_pu, 0);
        assert!(app.buffers[0].selection.is_some());
    }

    #[test]
    fn test_open_folder_action_workflow() {
        let expected_cwd = std::env::current_dir()
            .ok()
            .filter(|d| d.is_dir())
            .unwrap_or_else(zee_core::file_tree::user_root_dir);
        let mut app = App::new(vec![]).expect("Failed to init App");
        assert_eq!(app.sidebar.file_tree.root_path, expected_cwd);

        let temp_dir = std::env::temp_dir().join(format!("zee_test_open_folder_{}", std::process::id()));
        let temp_file = temp_dir.join("test.txt");
        let _ = std::fs::create_dir_all(&temp_dir);
        let _ = std::fs::write(&temp_file, "hello");

        // Verify that opening a file also keeps sidebar root at the launch current directory
        let file_app = App::new(vec![temp_file.clone()]).expect("Failed to init App with file");
        assert_eq!(file_app.sidebar.file_tree.root_path, expected_cwd);

        // 1. Trigger OpenFolder action
        app.perform_action(Action::OpenFolder);
        assert_eq!(app.focus, Focus::Dialog);
        assert_eq!(app.pending_op, PendingOp::OpenFolder);
        assert!(app.current_dialog.is_some());

        // 2. Confirm path from dialog
        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Ok(
            crate::widgets::dialog::Action::ConfirmPath(temp_dir.clone())
        ));

        assert!(app.sidebar.visible);
        assert!(app.sidebar.file_tree.is_populated);
        assert_eq!(app.sidebar.active_tab, crate::widgets::sidebar::SidebarTab::Files);
        assert_eq!(app.sidebar.file_tree.root_path, temp_dir);
        assert_eq!(app.focus, Focus::Sidebar);
        assert_eq!(app.pending_op, PendingOp::None);
        assert!(app.current_dialog.is_none());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_toggle_files_and_refresh_file_tree_action() {
        let _config_lock = CONFIG_DIR_LOCK.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_toggle_files_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        zee_core::Config::set_custom_config_dir(Some(temp_dir.clone()));

        let mut app = App::new(vec![]).expect("Failed to init App");
        app.sidebar.visible = false;
        app.sidebar.active_tab = crate::widgets::sidebar::SidebarTab::Outline;

        app.perform_action(Action::ToggleFiles);
        assert!(app.sidebar.visible);
        assert_eq!(app.sidebar.active_tab, crate::widgets::sidebar::SidebarTab::Files);
        assert_eq!(app.focus, Focus::Sidebar);

        // Refresh file tree should run cleanly
        app.perform_action(Action::RefreshFileTree);

        zee_core::Config::set_custom_config_dir(None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_plugin_manager_action_and_plugins_menu() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        
        // Check that Plugins menu exists in top-level menus
        let plugins_menu_label = app.i18n.get("menu.plugins").to_string();
        let has_plugins_menu = app.menus.iter().any(|m| m.label == plugins_menu_label);
        assert!(has_plugins_menu, "App menus must contain Plugins menu");

        // Trigger ManagePlugins action
        app.perform_action(Action::ManagePlugins);
        assert_eq!(app.focus, Focus::Dialog);
        assert!(app.current_dialog.is_some());

        // Close dialog
        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Cancel);
        assert_eq!(app.focus, Focus::Editor);
        assert!(app.current_dialog.is_none());
    }

    #[test]
    fn test_export_and_import_config_actions() {
        let mut app = App::new(vec![]).expect("Failed to init App");

        // 1. Export Config
        app.perform_action(Action::ExportConfig);
        assert_eq!(app.focus, Focus::Dialog);
        assert_eq!(app.pending_op, PendingOp::ExportConfig);
        assert!(app.current_dialog.is_some());

        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Cancel);
        assert_eq!(app.focus, Focus::Editor);

        // 2. Export All
        app.perform_action(Action::ExportAll);
        assert_eq!(app.focus, Focus::Dialog);
        assert_eq!(app.pending_op, PendingOp::ExportAll);
        assert!(app.current_dialog.is_some());

        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Cancel);
        assert_eq!(app.focus, Focus::Editor);

        // 3. Import Config
        app.perform_action(Action::ImportConfig);
        assert_eq!(app.focus, Focus::Dialog);
        assert_eq!(app.pending_op, PendingOp::ImportConfig);
        assert!(app.current_dialog.is_some());

        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Cancel);
        assert_eq!(app.focus, Focus::Editor);
    }

    fn ct_color_to_rgb(c: crossterm::style::Color) -> (u8, u8, u8) {
        match c {
            crossterm::style::Color::Rgb { r, g, b } => (r, g, b),
            crossterm::style::Color::AnsiValue(i) => ansi256_to_rgb(i),
            crossterm::style::Color::Reset => (255, 255, 255),
            crossterm::style::Color::Black => (0, 0, 0),
            crossterm::style::Color::DarkGrey => (128, 128, 128),
            crossterm::style::Color::Red => (255, 0, 0),
            crossterm::style::Color::DarkRed => (128, 0, 0),
            crossterm::style::Color::Green => (0, 255, 0),
            crossterm::style::Color::DarkGreen => (0, 128, 0),
            crossterm::style::Color::Yellow => (255, 255, 0),
            crossterm::style::Color::DarkYellow => (128, 128, 0),
            crossterm::style::Color::Blue => (0, 0, 255),
            crossterm::style::Color::DarkBlue => (0, 0, 128),
            crossterm::style::Color::Magenta => (255, 0, 255),
            crossterm::style::Color::DarkMagenta => (128, 0, 128),
            crossterm::style::Color::Cyan => (0, 255, 255),
            crossterm::style::Color::DarkCyan => (0, 128, 128),
            crossterm::style::Color::White => (255, 255, 255),
            crossterm::style::Color::Grey => (192, 192, 192),
        }
    }

    fn ansi256_to_rgb(i: u8) -> (u8, u8, u8) {
        if i < 16 {
            match i {
                0 => (0, 0, 0),
                1 => (128, 0, 0),
                2 => (0, 128, 0),
                3 => (128, 128, 0),
                4 => (0, 0, 128),
                5 => (128, 0, 128),
                6 => (0, 128, 128),
                7 => (192, 192, 192),
                8 => (128, 128, 128),
                9 => (255, 0, 0),
                10 => (0, 255, 0),
                11 => (255, 255, 0),
                12 => (0, 0, 255),
                13 => (255, 0, 255),
                14 => (0, 255, 255),
                15 => (255, 255, 255),
                _ => (0, 0, 0),
            }
        } else if i < 232 {
            let idx = i - 16;
            let cube = [0, 95, 135, 175, 215, 255];
            let r = cube[(idx / 36) as usize];
            let g = cube[((idx / 6) % 6) as usize];
            let b = cube[(idx % 6) as usize];
            (r, g, b)
        } else {
            let v = 8 + (i - 232) * 10;
            (v, v, v)
        }
    }

    fn srgb_to_linear(c: u8) -> f64 {
        let cf = c as f64 / 255.0;
        if cf <= 0.04045 {
            cf / 12.92
        } else {
            ((cf + 0.055) / 1.055).powf(2.4)
        }
    }

    fn relative_luminance(rgb: (u8, u8, u8)) -> f64 {
        0.2126 * srgb_to_linear(rgb.0) + 0.7152 * srgb_to_linear(rgb.1) + 0.0722 * srgb_to_linear(rgb.2)
    }

    fn contrast_ratio(c1: (u8, u8, u8), c2: (u8, u8, u8)) -> f64 {
        let l1 = relative_luminance(c1);
        let l2 = relative_luminance(c2);
        let (bright, dark) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (bright + 0.05) / (dark + 0.05)
    }

    #[test]
    fn test_menu_dropdown_rendering_contrast_all_themes() {
        let _env_guard = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct TermProgramReset(Option<String>);
        impl Drop for TermProgramReset {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => unsafe { std::env::set_var("TERM_PROGRAM", v); },
                    None => unsafe { std::env::remove_var("TERM_PROGRAM"); },
                }
            }
        }
        let _term_reset = TermProgramReset(std::env::var("TERM_PROGRAM").ok());
        let mut app = App::new(vec![]).expect("Failed to init App");
        let themes = zee_core::theme::Theme::builtins();
        assert!(!themes.is_empty());

        // Test in both TrueColor mode and simulated Apple_Terminal (256-color) mode
        for is_apple_term in [false, true] {
            if is_apple_term {
                std::env::set_var("TERM_PROGRAM", "Apple_Terminal");
            } else {
                std::env::remove_var("TERM_PROGRAM");
            }

            for theme in &themes {
                app.theme = theme.clone();
                app.active_menu = Some(0);
                app.selected_item = 0;
                app.dropdown_rects.clear();
                app.renderer.clear();

                // 1. Verify Menu Bar items contrast
                app.render_menu();
                for (_idx, (label, start, end)) in app.layout.menu_bar_items.iter().enumerate() {
                    for x in *start..*end {
                        let cell = app.renderer.get_cell(x, 0);
                        if cell.ch != ' ' {
                            let fg_rgb = ct_color_to_rgb(cell.fg);
                            let bg_rgb = ct_color_to_rgb(cell.bg);
                            let ratio = contrast_ratio(fg_rgb, bg_rgb);
                            assert!(
                                ratio >= 2.5,
                                "Menu bar item '{}' in theme '{}' (256-col: {}) has low contrast ratio {:.2}:1 (fg: {:?}, bg: {:?})",
                                label, theme.meta.name, is_apple_term, ratio, cell.fg, cell.bg
                            );
                        }
                    }
                }

                // 2. Verify Dropdown items contrast
                if let Some(menu) = app.menus.get(0).cloned() {
                    app.render_dropdown(0, 1, &menu, 0);
                }

                for &(x, y, w, h, _, item_idx) in &app.dropdown_rects {
                    for dy in 0..h {
                        for dx in 1..(w.saturating_sub(1)) {
                            let cell = app.renderer.get_cell(x + dx, y + dy);
                            if cell.ch != ' ' && cell.ch != '│' && cell.ch != '─' {
                                let fg_rgb = ct_color_to_rgb(cell.fg);
                                let bg_rgb = ct_color_to_rgb(cell.bg);
                                let ratio = contrast_ratio(fg_rgb, bg_rgb);
                                assert!(
                                    ratio >= 2.5,
                                    "Dropdown item {} char '{}' in theme '{}' (256-col: {}) has low contrast ratio {:.2}:1 (fg: {:?}, bg: {:?})",
                                    item_idx, cell.ch, theme.meta.name, is_apple_term, ratio, cell.fg, cell.bg
                                );
                            }
                        }
                    }
                }

                // 3. Verify Sidebar (Files tree folders/files + File Info) contrast
                app.sidebar.visible = true;
                app.sidebar.show_properties = true;
                app.layout.sidebar_width = 26;
                app.renderer.clear();
                app.render_sidebar();
                let (sx, sy, sw, sh) = app.layout.sidebar_bounds();
                if sw > 0 && sh >= 12 {
                    for py in sy..(sy + sh) {
                        for px in sx..(sx + sw) {
                            let cell = app.renderer.get_cell(px, py);
                            if cell.ch != ' ' && cell.ch != '│' && cell.ch != '─' && cell.ch != '\0' {
                                let fg_rgb = ct_color_to_rgb(cell.fg);
                                let bg_rgb = ct_color_to_rgb(cell.bg);
                                let ratio = contrast_ratio(fg_rgb, bg_rgb);
                                assert!(
                                    ratio >= 2.5,
                                    "Sidebar char '{}' at ({},{}) in theme '{}' (256-col: {}) has low contrast ratio {:.2}:1 (fg: {:?}, bg: {:?})",
                                    cell.ch, px, py, theme.meta.name, is_apple_term, ratio, cell.fg, cell.bg
                                );
                            }
                        }
                        // Verify right-most content column before border (sx + sw - 2) on property rows has at least 1 trailing space
                        if py >= sy + sh.saturating_sub(5) {
                            let right_pad_cell = app.renderer.get_cell(sx + sw - 2, py);
                            assert_eq!(
                                right_pad_cell.ch, ' ',
                                "Sidebar property row y={} in theme '{}' should leave at least 1 space column before right border, found '{}'",
                                py, theme.meta.name, right_pad_cell.ch
                            );
                        }
                    }
                }

                // 4. Verify Tab Bar (active tab, inactive tab, [+] modified, [RO] read-only) contrast
                while app.buffers.len() < 2 {
                    app.buffers.push(Editor::new());
                }
                app.buffers[0].insert(0, "modified");
                app.buffers[0].read_only = true;
                app.buffers[1].read_only = true;
                app.active_buffer = 0;
                app.recompute_layout();
                app.renderer.clear();
                app.render_tabs();
                let (tx, ty, tw, th) = app.layout.tab_bounds();
                for py in ty..(ty + th) {
                    for px in tx..(tx + tw) {
                        let cell = app.renderer.get_cell(px, py);
                        if cell.ch != ' ' && cell.ch != '\0' {
                            let fg_rgb = ct_color_to_rgb(cell.fg);
                            let bg_rgb = ct_color_to_rgb(cell.bg);
                            let ratio = contrast_ratio(fg_rgb, bg_rgb);
                            assert!(
                                ratio >= 2.5,
                                "Tab bar char '{}' at ({},{}) in theme '{}' (256-col: {}) has low contrast ratio {:.2}:1 (fg: {:?}, bg: {:?})",
                                cell.ch, px, py, theme.meta.name, is_apple_term, ratio, cell.fg, cell.bg
                            );
                        }
                    }
                }
                app.buffers[0].read_only = false;

                // 5. Verify Editor (Vi Normal mode block cursor on char, empty line, EOL, EOF + syntax tokens) contrast
                app.config.vi_mode = true;
                app.focus = Focus::Editor;
                app.active_menu = None;
                app.recompute_layout();
                app.buffers[0] = Editor::new();
                app.buffers[0].insert(0, "fn main() {\n\n    let x = 42; // comment\n}");
                app.buffers[0].vi_mode = zee_core::ViMode::Normal;
                if let Some(hl) = Editor::detect_syntax_with_content(std::path::Path::new("test.rs"), None) {
                    app.buffers[0].syntax_highlighter = Some(hl);
                }

                let (ex, ey, ew, eh) = app.layout.editor_bounds();
                let (gx, gy, gw, gh) = app.layout.gutter_bounds();

                // Test cursor at (0) 'f', (11) EOL '\n' on line 0, (12) empty line '\n' on line 1, and EOF
                let eof_pos = app.buffers[0].rope.len_chars();
                for &(cursor_pos, expected_rx, expected_ry, desc) in &[
                    (0usize, ex, ey, "char 'f'"),
                    (11usize, ex + 11, ey, "EOL newline"),
                    (12usize, ex, ey + 1, "empty line newline"),
                    (eof_pos, ex + 1, ey + 3, "EOF"),
                ] {
                    app.buffers[0].cursor = cursor_pos;
                    app.renderer.clear();
                    app.render_editor();

                    let cur_cell = app.renderer.get_cell(expected_rx, expected_ry);
                    let line_bg_cell = app.renderer.get_cell(expected_rx + 5, expected_ry);
                    let cur_bg_rgb = ct_color_to_rgb(cur_cell.bg);
                    let cur_fg_rgb = ct_color_to_rgb(cur_cell.fg);
                    let line_bg_rgb = if line_bg_cell.bg == crossterm::style::Color::Reset {
                        (0, 0, 0)
                    } else {
                        ct_color_to_rgb(line_bg_cell.bg)
                    };

                    let block_vs_line_ratio = contrast_ratio(cur_bg_rgb, line_bg_rgb);
                    assert!(
                        block_vs_line_ratio >= 4.5,
                        "Vi Normal block cursor at {} in theme '{}' (256-col: {}) has low contrast {:.2}:1 against line bg (cursor_bg: {:?}, line_bg: {:?})",
                        desc, theme.meta.name, is_apple_term, block_vs_line_ratio, cur_cell.bg, line_bg_cell.bg
                    );
                    let text_vs_block_ratio = contrast_ratio(cur_fg_rgb, cur_bg_rgb);
                    assert!(
                        text_vs_block_ratio >= 4.5,
                        "Vi Normal block cursor text at {} in theme '{}' (256-col: {}) has low contrast {:.2}:1 against cursor bg (cursor_fg: {:?}, cursor_bg: {:?})",
                        desc, theme.meta.name, is_apple_term, text_vs_block_ratio, cur_cell.fg, cur_cell.bg
                    );
                }

                // Verify all rendered editor & gutter characters have readable contrast
                for py in gy..(gy + gh) {
                    for px in gx..(gx + gw) {
                        let cell = app.renderer.get_cell(px, py);
                        if cell.ch != ' ' && cell.ch != '\0' {
                            let fg_rgb = ct_color_to_rgb(cell.fg);
                            let bg_rgb = if cell.bg == crossterm::style::Color::Reset { (0, 0, 0) } else { ct_color_to_rgb(cell.bg) };
                            let ratio = contrast_ratio(fg_rgb, bg_rgb);
                            assert!(
                                ratio >= 2.5,
                                "Gutter char '{}' in theme '{}' (256-col: {}) has low contrast {:.2}:1",
                                cell.ch, theme.meta.name, is_apple_term, ratio
                            );
                        }
                    }
                }
                for py in ey..(ey + eh) {
                    for px in ex..(ex + ew) {
                        let cell = app.renderer.get_cell(px, py);
                        if cell.ch != ' ' && cell.ch != '\0' {
                            let fg_rgb = ct_color_to_rgb(cell.fg);
                            let bg_rgb = if cell.bg == crossterm::style::Color::Reset { (0, 0, 0) } else { ct_color_to_rgb(cell.bg) };
                            let ratio = contrast_ratio(fg_rgb, bg_rgb);
                            assert!(
                                ratio >= 2.5,
                                "Editor syntax char '{}' at ({},{}) in theme '{}' (256-col: {}) has low contrast {:.2}:1 (fg: {:?}, bg: {:?})",
                                cell.ch, px, py, theme.meta.name, is_apple_term, ratio, cell.fg, cell.bg
                            );
                        }
                    }
                }

                // 6. Verify Status Bar & Vi Command Line (:ex cursor, -- INSERT --, -- INSERT [あ] --, error msg) contrast
                let (stx, sty, stw, _) = app.layout.status_bounds();
                app.render_status();
                for px in stx..(stx + stw) {
                    let cell = app.renderer.get_cell(px, sty);
                    if cell.ch != ' ' && cell.ch != '\0' {
                        let ratio = contrast_ratio(ct_color_to_rgb(cell.fg), ct_color_to_rgb(cell.bg));
                        assert!(
                            ratio >= 3.5,
                            "Status bar char '{}' in theme '{}' (256-col: {}) has low contrast {:.2}:1",
                            cell.ch, theme.meta.name, is_apple_term, ratio
                        );
                    }
                }

                let (cx, cy, cw, ch) = app.layout.cmdline_bounds();
                if ch > 0 {
                    // 6a. Vi :ex command mode cursor
                    app.is_vi_cmd_mode = true;
                    app.vi_cmd = ":wq".to_string();
                    app.render_command_line();
                    let cmd_cursor_cell = app.renderer.get_cell(cx + 3, cy);
                    let cmd_bg_cell = app.renderer.get_cell(cx + 5, cy);
                    let cmd_cursor_ratio = contrast_ratio(ct_color_to_rgb(cmd_cursor_cell.bg), ct_color_to_rgb(cmd_bg_cell.bg));
                    assert!(
                        cmd_cursor_ratio >= 3.5,
                        "Vi :ex command line block cursor in theme '{}' (256-col: {}) has low contrast {:.2}:1",
                        theme.meta.name, is_apple_term, cmd_cursor_ratio
                    );
                    app.is_vi_cmd_mode = false;

                    // 6b. -- INSERT -- and -- INSERT [あ] -- and error message
                    for state in 0..3 {
                        app.vi_message = if state == 2 { Some(("Error message".to_string(), true)) } else { None };
                        app.buffers[0].vi_mode = zee_core::ViMode::Insert;
                        app.adaptive_ime_active = state == 1;
                        app.render_command_line();
                        for px in cx..(cx + cw) {
                            let cell = app.renderer.get_cell(px, cy);
                            if cell.ch != ' ' && cell.ch != '\0' {
                                let ratio = contrast_ratio(ct_color_to_rgb(cell.fg), ct_color_to_rgb(cell.bg));
                                assert!(
                                    ratio >= 3.0,
                                    "Vi command line char '{}' (state {}) in theme '{}' (256-col: {}) has low contrast {:.2}:1 (fg: {:?}, bg: {:?})",
                                    cell.ch, state, theme.meta.name, is_apple_term, ratio, cell.fg, cell.bg
                                );
                            }
                        }
                    }
                    app.vi_message = None;
                }
            }
        }
        std::env::remove_var("TERM_PROGRAM");
    }

    #[test]
    fn test_vi_mode_cursor_rendering_modes() {
        struct SshGuard(Option<String>);
        impl Drop for SshGuard {
            fn drop(&mut self) {
                if let Some(ref v) = self.0 {
                    unsafe { std::env::set_var("SSH_CONNECTION", v); }
                } else {
                    unsafe { std::env::remove_var("SSH_CONNECTION"); }
                }
            }
        }
        let _ssh_guard = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ssh_env = SshGuard(std::env::var("SSH_CONNECTION").ok());
        unsafe { std::env::set_var("SSH_CONNECTION", "127.0.0.1 50000 127.0.0.1 22"); }
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.adaptive_ime_active = false;
        app.width = 100;
        app.height = 30;
        app.renderer.resize(100, 30);
        app.config.vi_mode = true;
        app.recompute_layout();
        app.buffers[app.active_buffer].insert(0, "Hello World\n\nLast");
        app.focus = Focus::Editor;
        app.active_menu = None;

        for theme in zee_core::theme::Theme::builtins() {
            app.theme = theme.clone();
            let insert_cursor_color = app.to_ct_color(app.theme.editor.cursor);
            let normal_cursor_color = app.to_ct_color(app.theme.editor.vi_command_cursor());
            let editor_bg = app.to_ct_color(app.theme.editor.background);
            let expected_cursor_fg = if editor_bg == crossterm::style::Color::Reset {
                crossterm::style::Color::AnsiValue(234)
            } else {
                editor_bg
            };
            assert_ne!(normal_cursor_color, editor_bg, "Vi Command cursor color must differ from editor bg in theme '{}'", theme.meta.name);
            assert_ne!(insert_cursor_color, editor_bg, "Vi Insert cursor color must differ from editor bg in theme '{}'", theme.meta.name);
            assert_ne!(
                normal_cursor_color, insert_cursor_color,
                "Vi Command mode cursor color ({:?}) must differ from Insert mode cursor color ({:?}) in theme '{}'",
                normal_cursor_color, insert_cursor_color, theme.meta.name
            );

            let (nr, ng, nb) = app.theme.editor.vi_command_cursor().to_rgb_tuple();
            let normal_osc12 = format!("\x1b]12;#{:02x}{:02x}{:02x}\x07", nr, ng, nb);
            let (ir, ig, ib) = app.theme.editor.cursor.to_rgb_tuple();
            let insert_osc12 = format!("\x1b]12;#{:02x}{:02x}{:02x}\x07", ir, ig, ib);
            assert_ne!(normal_osc12, insert_osc12);

            let (ex, ey, _, _) = app.layout.editor_bounds();

            // 1. Normal Mode on regular char, EOL '\n', empty line '\n', and EOF:
            // cursor should be block inverted in cell buffer using vi_command_cursor() AND hardware cursor hidden in output stream
            app.buffers[app.active_buffer].vi_mode = zee_core::ViMode::Normal;
            for &(pos, rx, ry) in &[(0usize, ex, ey), (11usize, ex + 11, ey), (12usize, ex, ey + 1), (17usize, ex + 4, ey + 2)] {
                app.buffers[app.active_buffer].cursor = pos;
                let mut out = Vec::new();
                app.render_to_writer(&mut out).expect("render_to_writer failed");
                let normal_cell = app.renderer.get_cell(rx, ry);
                assert_eq!(normal_cell.bg, normal_cursor_color, "Normal mode at pos {} in theme '{}' should invert background as block with vi_command_cursor", pos, theme.meta.name);
                assert_eq!(normal_cell.fg, expected_cursor_fg, "Normal mode at pos {} in theme '{}' should invert foreground", pos, theme.meta.name);
                let out_str = String::from_utf8_lossy(&out);
                assert!(
                    out_str.contains(&normal_osc12),
                    "Normal mode in theme '{}' should emit OSC 12 for vi_command_cursor",
                    theme.meta.name
                );
                assert!(
                    out_str.ends_with("\x1b[?25l") || out_str.contains("\x1b[?25l\x1b["),
                    "Normal mode in theme '{}' should hide hardware cursor so terminal profile cursor color does not override software block cursor",
                    theme.meta.name
                );
            }

            // 2. Insert Mode:
            // - On light themes, a high-contrast software cursor cell using theme.editor.cursor
            //   (distinct from vi_command_cursor()) + underline is rendered and hardware cursor is hidden
            //   so dark terminal profiles ignoring OSC 12 (e.g. macOS Terminal.app) never wash it out.
            // - On dark themes / Terminal Default, hardware bar/underscore cursor is shown with OSC 12.
            app.buffers[app.active_buffer].cursor = 0;
            app.buffers[app.active_buffer].vi_mode = zee_core::ViMode::Insert;
            let mut out = Vec::new();
            app.render_to_writer(&mut out).expect("render_to_writer failed");
            let insert_cell = app.renderer.get_cell(ex, ey);
            let out_str = String::from_utf8_lossy(&out);
            assert!(out_str.contains(&insert_osc12), "Insert mode in theme '{}' should emit OSC 12 for insert cursor color", theme.meta.name);
            assert_ne!(insert_cell.bg, normal_cursor_color, "Insert mode in theme '{}' must stay visually distinct from Vi Normal block color", theme.meta.name);
            if app.uses_software_insert_cursor() {
                assert_eq!(insert_cell.bg, insert_cursor_color, "Insert mode in light theme '{}' should render software cursor with theme.editor.cursor", theme.meta.name);
                assert_eq!(insert_cell.fg, expected_cursor_fg, "Insert mode in light theme '{}' should invert foreground against theme.editor.cursor", theme.meta.name);
                assert!(insert_cell.underline, "Vi Insert mode in light theme '{}' should underline cursor cell to further distinguish from Normal mode", theme.meta.name);
                assert!(
                    out_str.ends_with("\x1b[?25l") || out_str.contains("\x1b[?25l\x1b["),
                    "Insert mode in light theme '{}' should hide hardware cursor so dark terminal profiles cannot obscure software cursor",
                    theme.meta.name
                );
            } else {
                assert_ne!(insert_cell.fg, expected_cursor_fg, "Insert mode in dark theme '{}' should keep regular text foreground", theme.meta.name);
                assert!(out_str.contains("\x1b[?25h"), "Insert mode in dark theme '{}' should show hardware bar/underscore cursor", theme.meta.name);
            }
        }
    }

    #[test]
    fn test_light_themes_software_cursor_in_editor_panel_and_dialogs() {
        struct SshGuard(Option<String>);
        impl Drop for SshGuard {
            fn drop(&mut self) {
                if let Some(ref v) = self.0 {
                    unsafe { std::env::set_var("SSH_CONNECTION", v); }
                } else {
                    unsafe { std::env::remove_var("SSH_CONNECTION"); }
                }
            }
        }
        let _ssh_guard = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ssh_env = SshGuard(std::env::var("SSH_CONNECTION").ok());
        unsafe { std::env::set_var("SSH_CONNECTION", "127.0.0.1 50000 127.0.0.1 22"); }
        let light_themes: Vec<_> = zee_core::theme::Theme::builtins()
            .into_iter()
            .filter(|t| t.meta.name != "Terminal Default" && App::is_light_color(t.editor.background))
            .collect();
        assert!(
            light_themes.len() >= 3,
            "Expected at least 3 built-in light themes (Light, Catppuccin Latte, Solarized Light)"
        );

        for word_wrap in [false, true] {
            for theme in &light_themes {
                let mut app = App::new(vec![]).expect("Failed to init App");
                app.width = 100;
                app.height = 30;
                app.renderer.resize(100, 30);
                app.config.word_wrap = word_wrap;
                app.config.vi_mode = false;
                app.theme = theme.clone();
                app.recompute_layout();
                app.focus = Focus::Editor;
                app.active_menu = None;
                app.adaptive_ime_active = false;
                // Line 0: "\tAあ\n", Line 1: "\n", Line 2: "end"
                app.buffers[0].insert(0, "\tAあ\n\nend");

                let insert_cursor_bg = app.to_ct_color(theme.editor.cursor);
                let editor_bg = app.to_ct_color(theme.editor.background);
                let (ex, ey, _, _) = app.layout.editor_bounds();

                // 1. Standard mode cursor on tab, ASCII, CJK, EOL, empty line, and EOF:
                //    all must paint high-contrast software cursor using theme.editor.cursor + hide HW cursor.
                let tab_w = app.config.tab_size as u16;
                let cases = [
                    (0usize, ex, ey, "tab"),
                    (1usize, ex + tab_w, ey, "ASCII"),
                    (2usize, ex + tab_w + 1, ey, "CJK"),
                    (3usize, ex + tab_w + 3, ey, "EOL"),
                    (4usize, ex, ey + 1, "empty line"),
                    (8usize, ex + 3, ey + 2, "EOF"),
                ];
                for &(pos, rx, ry, label) in &cases {
                    app.buffers[0].cursor = pos;
                    let mut out = Vec::new();
                    app.render_to_writer(&mut out).expect("render editor");
                    let cell = app.renderer.get_cell(rx, ry);
                    assert_eq!(
                        cell.bg, insert_cursor_bg,
                        "Light theme '{}' (wrap={}) standard cursor at {} must use theme.editor.cursor bg",
                        theme.meta.name, word_wrap, label
                    );
                    assert_eq!(
                        cell.fg, editor_bg,
                        "Light theme '{}' (wrap={}) standard cursor at {} must invert fg to editor_bg",
                        theme.meta.name, word_wrap, label
                    );
                    assert!(
                        !cell.underline,
                        "Standard mode (non-Vi, IME off) at {} in '{}' should not underline cursor cell",
                        label, theme.meta.name
                    );
                    if label == "tab" && tab_w > 1 {
                        assert_ne!(
                            app.renderer.get_cell(rx + 1, ry).bg,
                            insert_cursor_bg,
                            "Tab software cursor must highlight only the first cell of the tab"
                        );
                    }
                    let out_str = String::from_utf8_lossy(&out);
                    assert!(
                        out_str.ends_with("\x1b[?25l") || out_str.contains("\x1b[?25l\x1b["),
                        "Light theme '{}' standard cursor must hide terminal hardware cursor",
                        theme.meta.name
                    );
                }

                // 1b. IME-active cursor over text on Light theme uses burnt-orange highlight + underline + hidden HW cursor
                app.adaptive_ime_active = true;
                app.buffers[0].cursor = 1; // 'A'
                let mut out = Vec::new();
                app.render_to_writer(&mut out).expect("render editor IME active");
                let ime_cell = app.renderer.get_cell(ex + tab_w, ey);
                let expected_ime_bg = app.to_ct_color(zee_core::theme::Color::Rgb(194, 65, 12));
                assert_eq!(ime_cell.ch, 'A');
                assert_eq!(ime_cell.bg, expected_ime_bg, "IME-active cursor on Light theme '{}' must highlight with burnt orange", theme.meta.name);
                assert_eq!(ime_cell.fg, editor_bg, "IME-active cursor on Light theme '{}' must invert fg to editor_bg", theme.meta.name);
                assert!(ime_cell.underline, "IME-active cursor on Light theme '{}' must set underline", theme.meta.name);
                app.adaptive_ime_active = false;

                // 2. Find panel input on Light theme renders software cursor cell and hides HW cursor
                app.layout.panel_height = 2;
                app.focus = Focus::Panel;
                app.find_panel.focused_field = crate::widgets::find_panel::PanelField::FindInput;
                app.find_panel.find_text = "abc".to_string();
                app.recompute_layout();
                let mut out = Vec::new();
                app.render_to_writer(&mut out).expect("render panel");
                let (px, py, _, _) = app.layout.panel_bounds();
                let find_label_w: u16 = format!("{}: ", app.i18n.get("panel.find")).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
                let rep_label_w: u16 = format!("{}: ", app.i18n.get("panel.replace")).chars().map(|c| c.width().unwrap_or(0) as u16).sum();
                let panel_cx = px + 1 + find_label_w.max(rep_label_w) + 3;
                assert_eq!(
                    app.renderer.get_cell(panel_cx, py).bg,
                    insert_cursor_bg,
                    "Light theme '{}' Find panel input must render software cursor with theme.editor.cursor",
                    theme.meta.name
                );
                let out_str = String::from_utf8_lossy(&out);
                assert!(
                    out_str.ends_with("\x1b[?25l") || out_str.contains("\x1b[?25l\x1b["),
                    "Light theme '{}' Find panel must hide terminal hardware cursor",
                    theme.meta.name
                );

                // 3. Dialog text input (GoToLineDialog) on Light theme renders software cursor cell and hides HW cursor
                app.layout.panel_height = 0;
                let dlg = crate::widgets::dialog::GoToLineDialog::new(&app.i18n);
                let dlg_dims = dlg.dimensions();
                let (dx, dy) = dlg.cursor_pos().expect("GoToLineDialog cursor_pos");
                app.current_dialog = Some(Box::new(dlg));
                app.focus = Focus::Dialog;
                app.recompute_layout();
                let mut out = Vec::new();
                app.render_to_writer(&mut out).expect("render dialog");
                let (bx, by, _, _) = app.layout.dialog_bounds(dlg_dims);
                assert_eq!(
                    app.renderer.get_cell(bx + dx, by + dy).bg,
                    insert_cursor_bg,
                    "Light theme '{}' Dialog input must render software cursor with theme.editor.cursor",
                    theme.meta.name
                );
                let out_str = String::from_utf8_lossy(&out);
                assert!(
                    out_str.ends_with("\x1b[?25l") || out_str.contains("\x1b[?25l\x1b["),
                    "Light theme '{}' Dialog input must hide terminal hardware cursor",
                    theme.meta.name
                );
            }
        }
    }

    #[test]
    fn test_all_themes_full_ui_rendered_contrast_and_cursor_visibility_audit() {
        struct EnvGuard {
            ssh: Option<String>,
            term_program: Option<String>,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match &self.ssh {
                    Some(v) => unsafe { std::env::set_var("SSH_CONNECTION", v); },
                    None => unsafe { std::env::remove_var("SSH_CONNECTION"); },
                }
                match &self.term_program {
                    Some(v) => unsafe { std::env::set_var("TERM_PROGRAM", v); },
                    None => unsafe { std::env::remove_var("TERM_PROGRAM"); },
                }
            }
        }
        let _lock = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = EnvGuard {
            ssh: std::env::var("SSH_CONNECTION").ok(),
            term_program: std::env::var("TERM_PROGRAM").ok(),
        };
        unsafe { std::env::set_var("SSH_CONNECTION", "127.0.0.1 50000 127.0.0.1 22"); }

        let mut violations: Vec<String> = Vec::new();
        let mut check_region_contrast = |app: &App,
                                         label: &str,
                                         theme_name: &str,
                                         is_256: bool,
                                         rx: u16,
                                         ry: u16,
                                         rw: u16,
                                         rh: u16,
                                         min_ratio: f64| {
            let max_x = (rx + rw).min(app.width);
            let max_y = (ry + rh).min(app.height);
            let mut reported_for_region = false;
            for y in ry..max_y {
                for x in rx..max_x {
                    let cell = app.renderer.get_cell(x, y);
                    if cell.ch == ' '
                        || cell.ch == '\0'
                        || matches!(cell.ch, '─' | '│' | '┌' | '┐' | '└' | '┘' | '├' | '┤' | '┬' | '┴' | '┼' | '╭' | '╮' | '╰' | '╯')
                    {
                        continue;
                    }
                    let fg_rgb = ct_color_to_rgb(cell.fg);
                    let bg_rgb = if cell.bg == crossterm::style::Color::Reset {
                        (0, 0, 0)
                    } else {
                        ct_color_to_rgb(cell.bg)
                    };
                    let ratio = contrast_ratio(fg_rgb, bg_rgb);
                    if ratio < min_ratio && !reported_for_region {
                        violations.push(format!(
                            "[Visual Audit] {} char '{}' at ({},{}) in theme '{}' (256-col: {}) has low contrast {:.2}:1 < {:.2}:1 (fg: {:?}, bg: {:?})",
                            label, cell.ch, x, y, theme_name, is_256, ratio, min_ratio, cell.fg, cell.bg
                        ));
                        reported_for_region = true;
                    }
                }
            }
        };

        let themes = zee_core::theme::Theme::builtins();
        for is_apple_term in [false, true] {
            if is_apple_term {
                unsafe { std::env::set_var("TERM_PROGRAM", "Apple_Terminal"); }
            } else {
                unsafe { std::env::remove_var("TERM_PROGRAM"); }
            }

            for theme in &themes {
                let mut app = App::new(vec![]).expect("init app");
                app.width = 100;
                app.height = 30;
                app.renderer.resize(100, 30);
                app.theme = theme.clone();
                app.adaptive_ime_active = false;
                app.config.vi_mode = false;
                app.active_menu = None;
                app.buffers[0].insert(0, "# Heading One\nalpha beta alpha\n## Heading Two\nselected line\n");
                if let Some(hl) = Editor::detect_syntax_with_content(std::path::Path::new("doc.md"), None) {
                    app.buffers[0].syntax_highlighter = Some(hl);
                }
                app.recompute_layout();

                // 1. Editor Selection + Search Matches + Standard/IME Cursor contrast
                app.focus = Focus::Editor;
                app.buffers[0].selection = Some(46..54); // "selected"
                app.find_panel.find_text = "alpha".to_string();
                app.run_search();
                assert_eq!(app.buffers[0].find_results.len(), 2);
                app.buffers[0].current_match_idx = Some(0);
                app.buffers[0].cursor = 0;

                let (ex, ey, ew, eh) = app.layout.editor_bounds();
                let mut out = Vec::new();
                app.render_to_writer(&mut out).expect("render editor");
                check_region_contrast(&app, "Editor (selection/search/syntax)", &theme.meta.name, is_apple_term, ex, ey, ew, eh, 2.5);

                // Verify actual rendered software cursor contrast on every Light theme (both IME OFF & ON)
                if app.uses_software_insert_cursor() {
                    let line_bg_rgb = ct_color_to_rgb(app.renderer.get_cell(ex + 2, ey).bg);
                    let cur_cell = app.renderer.get_cell(ex, ey);
                    let cur_bg_rgb = ct_color_to_rgb(cur_cell.bg);
                    let cur_fg_rgb = ct_color_to_rgb(cur_cell.fg);
                    assert!(
                        contrast_ratio(cur_bg_rgb, line_bg_rgb) >= 4.5,
                        "[Visual Audit] Light theme '{}' (256-col: {}) standard cursor bg contrast {:.2}:1 < 4.5:1",
                        theme.meta.name, is_apple_term, contrast_ratio(cur_bg_rgb, line_bg_rgb)
                    );
                    assert!(
                        contrast_ratio(cur_fg_rgb, cur_bg_rgb) >= 4.5,
                        "[Visual Audit] Light theme '{}' (256-col: {}) standard cursor fg contrast {:.2}:1 < 4.5:1",
                        theme.meta.name, is_apple_term, contrast_ratio(cur_fg_rgb, cur_bg_rgb)
                    );

                    // IME ON contrast check on Light theme
                    app.adaptive_ime_active = true;
                    out.clear();
                    app.render_to_writer(&mut out).expect("render editor IME");
                    let ime_cell = app.renderer.get_cell(ex, ey);
                    let ime_bg_rgb = ct_color_to_rgb(ime_cell.bg);
                    let ime_fg_rgb = ct_color_to_rgb(ime_cell.fg);
                    assert!(
                        contrast_ratio(ime_bg_rgb, line_bg_rgb) >= 4.0,
                        "[Visual Audit] Light theme '{}' (256-col: {}) IME cursor bg contrast {:.2}:1 < 4.0:1",
                        theme.meta.name, is_apple_term, contrast_ratio(ime_bg_rgb, line_bg_rgb)
                    );
                    assert!(
                        contrast_ratio(ime_fg_rgb, ime_bg_rgb) >= 4.0,
                        "[Visual Audit] Light theme '{}' (256-col: {}) IME cursor fg contrast {:.2}:1 < 4.0:1",
                        theme.meta.name, is_apple_term, contrast_ratio(ime_fg_rgb, ime_bg_rgb)
                    );
                    app.adaptive_ime_active = false;
                }

                // 2. Find & Replace Panel contrast (both with matches and with no-match error text)
                app.layout.panel_height = 2;
                app.find_panel.is_replace_mode = true;
                app.find_panel.focused_field = crate::widgets::find_panel::PanelField::FindInput;
                app.find_panel.find_text = "alpha".to_string();
                app.find_panel.replace_text = "omega".to_string();
                app.focus = Focus::Panel;
                app.recompute_layout();
                let (px, py, pw, ph) = app.layout.panel_bounds();
                out.clear();
                app.render_to_writer(&mut out).expect("render find/replace panel");
                check_region_contrast(&app, "Find/Replace Panel (matched)", &theme.meta.name, is_apple_term, px, py, pw, ph, 2.5);

                app.buffers[0].find_results.clear();
                app.find_panel.find_text = "nomatch".to_string();
                out.clear();
                app.render_to_writer(&mut out).expect("render find/replace no-match");
                check_region_contrast(&app, "Find/Replace Panel (error)", &theme.meta.name, is_apple_term, px, py, pw, ph, 2.5);
                app.layout.panel_height = 0;

                // 3. Sidebar Outline Tab contrast
                app.sidebar.visible = true;
                app.sidebar.active_tab = crate::widgets::sidebar::SidebarTab::Outline;
                app.layout.sidebar_width = 28;
                app.recompute_layout();
                app.update_active_outline();
                app.renderer.clear();
                app.render_sidebar();
                let (sx, sy, sw, sh) = app.layout.sidebar_bounds();
                check_region_contrast(&app, "Sidebar Outline", &theme.meta.name, is_apple_term, sx, sy, sw, sh, 2.5);
                app.sidebar.visible = false;

                // 4. All major TUI dialogs contrast + Light-theme cursor contrast
                let mut dialogs: Vec<(&str, Box<dyn crate::widgets::dialog::Dialog>)> = vec![
                    ("AboutDialog", Box::new(crate::widgets::dialog::AboutDialog::new(&app.i18n))),
                    (
                        "MessageDialog",
                        Box::new(crate::widgets::dialog::MessageDialog::new(
                            "Notice".to_string(),
                            "Sample message".to_string(),
                            vec![("OK".to_string(), crate::widgets::dialog::Action::Confirm)],
                        )),
                    ),
                    ("GoToLineDialog", Box::new(crate::widgets::dialog::GoToLineDialog::new(&app.i18n))),
                    ("SettingsDialog", Box::new(crate::widgets::dialog::SettingsDialog::new(app.config.clone(), &themes, &app.i18n))),
                    ("OpenDialog", Box::new(crate::widgets::dialog::OpenDialog::new(None, &app.i18n))),
                    ("SaveAsDialog", Box::new(crate::widgets::dialog::SaveAsDialog::new(None, Some("txt"), zee_core::Encoding::Utf8, &app.i18n))),
                    ("UpdateDialog", Box::new(crate::widgets::dialog::UpdateDialog::new(&app.i18n, false))),
                ];
                let pm = zee_core::plugin::PluginManager::empty();
                dialogs.push((
                    "PluginManagerDialog",
                    Box::new(crate::widgets::dialog::PluginManagerDialog::new(&pm, None, &app.i18n)),
                ));

                for (dlg_name, dlg) in dialogs {
                    let dims = dlg.dimensions();
                    let cur_rel = dlg.cursor_pos();
                    app.current_dialog = Some(dlg);
                    app.focus = Focus::Dialog;
                    app.recompute_layout();
                    out.clear();
                    app.render_to_writer(&mut out).expect("render dialog");
                    let (dx, dy, dw, dh) = app.layout.dialog_bounds(dims);
                    check_region_contrast(&app, dlg_name, &theme.meta.name, is_apple_term, dx, dy, dw, dh, 2.5);

                    if let Some((rx, ry)) = cur_rel {
                        if theme.meta.name != "Terminal Default" && App::is_light_color(theme.ui.dialog_bg) {
                            let cx = dx.saturating_add(rx).min(dx.saturating_add(dw.saturating_sub(2))).min(app.width.saturating_sub(1));
                            let cy = dy.saturating_add(ry).min(dy.saturating_add(dh.saturating_sub(1))).min(app.height.saturating_sub(1));
                            let dcur = app.renderer.get_cell(cx, cy);
                            let dlg_bg_rgb = ct_color_to_rgb(app.to_ct_color(theme.ui.dialog_bg));
                            let dcur_bg_rgb = ct_color_to_rgb(dcur.bg);
                            assert!(
                                contrast_ratio(dcur_bg_rgb, dlg_bg_rgb) >= 4.5,
                                "[Visual Audit] {} cursor in Light theme '{}' (256-col: {}) has low contrast {:.2}:1 < 4.5:1",
                                dlg_name, theme.meta.name, is_apple_term, contrast_ratio(dcur_bg_rgb, dlg_bg_rgb)
                            );
                        }
                    }
                    app.current_dialog = None;
                }
            }
        }
        assert!(
            violations.is_empty(),
            "Visual contrast audit found {} violation(s):\n{}",
            violations.len(),
            violations.join("\n")
        );
    }

    static SSH_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn test_adaptive_ime_and_manual_toggle_ssh_session() {
        let _guard = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::set_var("SSH_CONNECTION", "127.0.0.1 50000 127.0.0.1 22"); }
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.vi_mode = true;
        app.focus = Focus::Editor;

        // 1. Initially Inactive
        assert!(!app.is_ime_active(), "Should default to false in SSH session");

        // 2. Manual toggle with Ctrl-\ in Insert mode
        app.buffers[app.active_buffer].vi_mode = zee_core::ViMode::Insert;
        app.handle_key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL));
        assert!(app.is_ime_active(), "Ctrl-\\ should toggle IME active");

        app.handle_key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL));
        assert!(!app.is_ime_active(), "Ctrl-\\ should toggle IME inactive");

        // Manual toggle with Ctrl-Space
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert!(app.is_ime_active(), "Ctrl-Space should toggle IME active");

        // 3. Adaptive tracking on character typing in Insert mode
        // Typing ASCII should switch to inactive
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(!app.is_ime_active(), "Typing ASCII char 'x' should switch IME to inactive");

        // Typing CJK character should switch to active
        app.handle_key(KeyEvent::new(KeyCode::Char('あ'), KeyModifiers::NONE));
        assert!(app.is_ime_active(), "Typing CJK char 'あ' should switch IME to active");

        // 4. In Normal mode, typing CJK character (e.g. 'っ' for dd) preserves/sets active
        app.buffers[app.active_buffer].vi_mode = zee_core::ViMode::Normal;
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert!(!app.is_ime_active(), "Typing ASCII 'j' in normal mode should sync IME to inactive");

        app.handle_key(KeyEvent::new(KeyCode::Char('っ'), KeyModifiers::NONE));
        assert!(app.is_ime_active(), "Typing full-width 'っ' in normal mode should sync IME to active");

        unsafe { std::env::remove_var("SSH_CONNECTION"); }
    }

    #[test]
    fn test_vi_mode_status_bar_and_cmdline_rendering() {
        let _guard = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = App::new(vec![]).unwrap();
        app.width = 100;
        app.height = 30;
        app.renderer.resize(100, 30);
        app.recompute_layout();

        // Enable vi mode
        app.config.vi_mode = true;
        app.recompute_layout();

        let (sx, sy, sw, _sh) = app.layout.status_bounds();
        let (cx, cy, cw, ch) = app.layout.cmdline_bounds();
        assert_eq!(ch, 1);
        assert_eq!(cy, sy + 1);

        // Put active buffer into Insert mode with IME active
        unsafe { std::env::set_var("SSH_CONNECTION", "1"); }
        app.adaptive_ime_active = true;
        app.buffers[app.active_buffer].vi_mode = zee_core::ViMode::Insert;

        app.render_status();
        app.render_command_line();

        // Status bar line (下から2行目) should NOT contain "INSERT"
        let status_text: String = (0..sw)
            .map(|x| app.renderer.get_cell(sx + x, sy).ch)
            .collect();
        assert!(!status_text.contains("INSERT"), "Status bar must not contain redundant INSERT badge: '{}'", status_text);

        // Command line (一番下の行) MUST contain "-- INSERT [あ] --"
        let cmdline_text: String = (0..cw)
            .map(|x| app.renderer.get_cell(cx + x, cy))
            .filter(|c| c.width > 0)
            .map(|c| c.ch)
            .collect();
        assert!(cmdline_text.contains("-- INSERT [あ] --"), "Command line must contain '-- INSERT [あ] --', got: '{}'", cmdline_text);
        unsafe { std::env::remove_var("SSH_CONNECTION"); }
    }

    #[test]
    fn test_update_session_save_and_restore_cli() {
        let _config_lock = CONFIG_DIR_LOCK.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_update_session_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        zee_core::Config::set_custom_config_dir(Some(temp_dir.clone()));

        let mut app = App::new(vec![]).unwrap();
        app.buffers[0].insert(0, "Unsaved buffer content\nLine 2");
        app.buffers[0].cursor = 25;
        app.buffers[0].scroll_row = 1;
        
        // Save update session
        app.save_update_session().expect("Failed to save update session");

        // Verify session was written to disk and can be loaded
        let session = zee_core::session::UpdateSession::load_and_clear().expect("Failed to load session");
        assert_eq!(session.files.len(), 1);

        // Now simulate restoring into new App
        let mut restored_app = App::new(vec![]).expect("Failed to create app");
        restored_app.restore_session(session);
        assert_eq!(restored_app.buffers.len(), 1);
        assert_eq!(restored_app.buffers[0].rope.to_string(), "Unsaved buffer content\nLine 2");
        assert_eq!(restored_app.buffers[0].cursor, 25);
        assert_eq!(restored_app.buffers[0].scroll_row, 1);
        assert!(restored_app.buffers[0].is_modified());

        zee_core::Config::set_custom_config_dir(None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_recompute_layout_synchronizes_dimensions() {
        let mut app = App::new(vec![]).unwrap();
        app.width = 120;
        app.height = 40;
        app.recompute_layout();

        assert_eq!(app.layout.width, 120);
        assert_eq!(app.layout.height, 40);

        let (_sx, sy, sw, sh) = app.layout.status_bounds();
        assert_eq!(sw, 120);
        assert_eq!(sh, 1);
        assert_eq!(sy, 39);

        // Enable Vi mode -> cmdline is added
        app.config.vi_mode = true;
        app.recompute_layout();

        let (_sx, sy, sw, sh) = app.layout.status_bounds();
        assert_eq!(sw, 120);
        assert_eq!(sh, 1);
        assert_eq!(sy, 38);

        let (_cx, cy, cw, ch) = app.layout.cmdline_bounds();
        assert_eq!(cw, 120);
        assert_eq!(ch, 1);
        assert_eq!(cy, 39);

        // Resize down to 80x24
        app.width = 80;
        app.height = 24;
        app.recompute_layout();

        assert_eq!(app.layout.width, 80);
        assert_eq!(app.layout.height, 24);
        let (_, cy, cw, ch) = app.layout.cmdline_bounds();
        assert_eq!(cw, 80);
        assert_eq!(ch, 1);
        assert_eq!(cy, 23);
    }

    #[test]
    fn test_dialog_and_menu_close_sets_needs_clear() {
        let mut app = App::new(vec![]).unwrap();
        app.needs_clear = false;

        // Open about dialog
        app.perform_action(Action::About);
        assert!(app.current_dialog.is_some());
        
        // Close with Esc
        app.handle_dialog_result(crate::widgets::dialog::DialogResult::Cancel);
        assert!(app.current_dialog.is_none());
        assert!(app.needs_clear, "Closing dialog must set needs_clear to true to prevent ghost afterimages");

        // Open menu
        app.open_menu(0);
        assert!(app.active_menu.is_some());
        app.needs_clear = false;

        // Close menu
        app.close_menu();
        assert!(app.active_menu.is_none());
        assert!(app.needs_clear, "Closing menu must set needs_clear to true to prevent ghost afterimages");
    }

    #[test]
    fn test_render_clears_terminal_when_needs_clear_is_set() {
        let mut app = App::new(vec![]).unwrap();
        app.needs_clear = true;

        let mut out = Vec::new();
        app.render_to_writer(&mut out).unwrap();
        assert!(!app.needs_clear, "render_to_writer must reset needs_clear to false");

        let out_str = String::from_utf8_lossy(&out);
        assert!(out_str.contains("\x1b[2J"), "Output must contain full-screen clear command when needs_clear is true");

        // Subsequent render when needs_clear is false should NOT clear full screen
        let mut out2 = Vec::new();
        app.render_to_writer(&mut out2).unwrap();
        let out_str2 = String::from_utf8_lossy(&out2);
        assert!(!out_str2.contains("\x1b[2J"), "Subsequent render should not clear screen if needs_clear is false");
    }

    #[test]
    fn test_dialog_dismiss_esc_then_quit_navigation() {
        let mut app = App::new(vec![]).unwrap();
        // Modify buffer so quit prompts for unsaved changes
        app.buffers[0].insert(0, "Important unsaved draft");
        assert!(app.buffers[0].is_modified());

        // 1. Open an UpdateDialog
        let update_dialog = crate::widgets::dialog::UpdateDialog::new(&app.i18n, false);
        app.current_dialog = Some(Box::new(update_dialog));
        app.focus = Focus::Dialog;

        // 2. Dismiss with Esc
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.current_dialog.is_none(), "Esc must close update dialog");
        assert_eq!(app.focus, Focus::Editor, "Focus must return to editor");
        assert!(app.needs_clear, "Dismissing dialog must trigger needs_clear");

        // 3. Trigger Exit via Ctrl+Q
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
        assert!(app.current_dialog.is_some(), "Unsaved changes dialog must open on Ctrl+Q");
        assert_eq!(app.focus, Focus::Dialog);

        // 4. Navigate between buttons: default is Save (0)
        // Press Tab to move to Don't Save (1)
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        
        // 5. Press Enter to confirm Don't Save
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.running, "Confirming Don't Save must quit app cleanly without hanging");
    }

    #[test]
    fn test_update_session_multi_buffer_full_roundtrip() {
        let _config_lock = CONFIG_DIR_LOCK.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_multi_buf_update_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        zee_core::Config::set_custom_config_dir(Some(temp_dir.clone()));

        let file1 = temp_dir.join("file1.rs");
        let file2 = temp_dir.join("file2.md");
        std::fs::write(&file1, "fn main() {}\n").unwrap();
        std::fs::write(&file2, "# Title\nOriginal line\n").unwrap();

        let mut app = App::new(vec![]).unwrap();
        // Buffer 0: file1 (clean)
        app.buffers[0] = Editor::from_file(&file1).unwrap();
        app.buffers[0].cursor = 5;
        app.buffers[0].scroll_row = 0;

        // Buffer 1: file2 (dirty / modified)
        let mut buf2 = Editor::from_file(&file2).unwrap();
        buf2.insert(0, "Modified header\n");
        buf2.cursor = 16;
        buf2.scroll_row = 1;
        app.buffers.push(buf2);

        // Buffer 2: untitled (dirty scratchpad)
        let mut buf3 = Editor::new();
        buf3.insert(0, "Scratchpad content\nLine 2");
        buf3.cursor = 19;
        buf3.scroll_row = 1;
        app.buffers.push(buf3);

        app.active_buffer = 2; // Active is untitled buffer
        app.sidebar.visible = true;
        app.sidebar.file_tree.root_path = temp_dir.clone();

        // Save session
        app.save_update_session().expect("Failed to save multi-buffer session");

        // Load session
        let session = zee_core::session::UpdateSession::load_and_clear().expect("Should load session");
        assert_eq!(session.files.len(), 3);
        assert_eq!(session.active_index, 2);
        assert!(session.sidebar_visible);

        // Restore into new app
        let mut restored = App::new(vec![]).expect("Failed to init app");
        restored.restore_session(session);

        assert_eq!(restored.buffers.len(), 3);
        assert_eq!(restored.active_buffer, 2);
        assert!(restored.sidebar.visible);

        // Check buffer 0
        assert_eq!(restored.buffers[0].path.as_ref(), Some(&file1));
        assert_eq!(restored.buffers[0].cursor, 5);
        assert!(!restored.buffers[0].is_modified());

        // Check buffer 1
        assert_eq!(restored.buffers[1].path.as_ref(), Some(&file2));
        assert!(restored.buffers[1].is_modified());
        assert!(restored.buffers[1].rope.to_string().starts_with("Modified header\n"));

        // Check buffer 2
        assert_eq!(restored.buffers[2].path, None);
        assert!(restored.buffers[2].is_modified());
        assert_eq!(restored.buffers[2].rope.to_string(), "Scratchpad content\nLine 2");

        zee_core::Config::set_custom_config_dir(None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_dropdown_border_and_margin_integrity() {
        let mut app = App::new(vec![]).unwrap();
        app.width = 120;
        app.height = 60;
        app.renderer.resize(120, 60);
        app.recompute_layout();

        // Test every top-level menu dropdown in default English UI
        for menu in app.menus.clone() {
            app.renderer.clear();
            app.dropdown_rects.clear();
            let start_x = 5;
            app.render_dropdown(start_x, 1, &menu, 0);

            // Verify depth 0 rects from dropdown_rects
            let rects: Vec<(u16, u16, u16, u16, usize, usize)> = app.dropdown_rects
                .iter()
                .filter(|(_, _, _, _, depth, _)| *depth == 0)
                .cloned()
                .collect();
            assert_eq!(rects.len(), menu.items.len());

            let (box_x, first_y, box_w, _, _, _) = rects[0];
            let right_x = box_x + box_w - 1;
            let top_y = first_y - 1;
            let bot_y = rects.last().unwrap().1 + 1;

                // 1. Top border
                let top_left = app.renderer.get_cell(box_x, top_y);
                let top_right = app.renderer.get_cell(right_x, top_y);
                assert_eq!(top_left.ch, '┌');
                assert_eq!(top_right.ch, '┐');

                // 2. Each menu item row
                for &(item_x, row_y, item_w, _, _, item_idx) in &rects {
                    let item = &menu.items[item_idx];
                    let item_right = item_x + item_w - 1;

                    match item {
                        MenuItem::Separator => {
                            let left_sep = app.renderer.get_cell(item_x, row_y);
                            let right_sep = app.renderer.get_cell(item_right, row_y);
                            assert_eq!(left_sep.ch, '├');
                            assert_eq!(right_sep.ch, '┤');
                            assert_eq!(left_sep.bg, top_left.bg);
                            assert_eq!(right_sep.bg, top_left.bg);
                        }
                        _ => {
                            let left_cell = app.renderer.get_cell(item_x, row_y);
                            let right_cell = app.renderer.get_cell(item_right, row_y);
                            let inner_left_cell = app.renderer.get_cell(item_x + 1, row_y);
                            let margin_cell = app.renderer.get_cell(item_right - 1, row_y);

                            assert_eq!(
                                left_cell.ch,
                                '│',
                                "Menu '{}' item {} row {} left border must be '│', got '{}'",
                                menu.label, item_idx, row_y, left_cell.ch
                            );
                            assert_eq!(
                                right_cell.ch,
                                '│',
                                "Menu '{}' item {} row {} right border must be '│', got '{}'",
                                menu.label, item_idx, row_y, right_cell.ch
                            );
                            // Left and right borders must retain the normal border background and foreground
                            // even when the menu item is selected (only the interior is highlighted).
                            assert_eq!(
                                left_cell.bg, top_left.bg,
                                "Menu '{}' item {} row {} left border bg must remain normal dropdown bg",
                                menu.label, item_idx, row_y
                            );
                            assert_eq!(
                                right_cell.bg, top_left.bg,
                                "Menu '{}' item {} row {} right border bg must remain normal dropdown bg",
                                menu.label, item_idx, row_y
                            );
                            assert_eq!(left_cell.fg, top_left.fg);
                            assert_eq!(right_cell.fg, top_left.fg);

                            if item_idx == app.selected_item {
                                assert_ne!(
                                    inner_left_cell.bg, left_cell.bg,
                                    "Selected menu item interior must have active highlight bg distinct from border bg"
                                );
                            }

                            assert_eq!(
                                margin_cell.ch,
                                ' ',
                                "Menu '{}' item {} row {} must have at least one blank space before border ('menu item |'), got '{}'",
                                menu.label, item_idx, row_y, margin_cell.ch
                            );
                        }
                    }
                }

                // 3. Bottom border
                assert_eq!(app.renderer.get_cell(box_x, bot_y).ch, '└');
                assert_eq!(app.renderer.get_cell(right_x, bot_y).ch, '┘');
            }
        }

    #[test]
    fn test_dialog_border_and_margin_integrity() {
        let app = App::new(vec![]).unwrap();
        let theme = app.theme.clone();

        // List of dialogs to verify
        let dialogs: Vec<Box<dyn crate::widgets::dialog::Dialog>> = vec![
            Box::new(crate::widgets::dialog::AboutDialog::new(&app.i18n)),
            Box::new(crate::widgets::dialog::UpdateDialog::new(&app.i18n, false)),
            Box::new(crate::widgets::dialog::SettingsDialog::new(app.config.clone(), &app.themes, &app.i18n)),
            Box::new(crate::widgets::dialog::GoToLineDialog::new(&app.i18n)),
            Box::new(crate::widgets::dialog::InputDialog::new("Rename File".to_string(), "New name".to_string(), "test.rs".to_string())),
            Box::new(crate::widgets::dialog::ReopenConfirmationDialog::new(&app.i18n)),
            Box::new(crate::widgets::dialog::MessageDialog::new("Warning".to_string(), "Line 1\nVery long warning message that should fit nicely".to_string(), vec![("OK".to_string(), crate::widgets::dialog::Action::Confirm)])),
        ];

        for d in dialogs {
            let (w, h) = d.dimensions();
            let mut renderer = crate::renderer::Renderer::new(120, 40);
            let (x, y) = (10, 5);
            d.render(&mut renderer, &theme, x, y, w, h);

            // Verify corners
            assert_eq!(renderer.get_cell(x, y).ch, '┌', "Dialog '{}' top-left corner", d.title());
            assert_eq!(renderer.get_cell(x + w - 1, y).ch, '┐', "Dialog '{}' top-right corner", d.title());
            assert_eq!(renderer.get_cell(x, y + h - 1).ch, '└', "Dialog '{}' bot-left corner", d.title());
            assert_eq!(renderer.get_cell(x + w - 1, y + h - 1).ch, '┘', "Dialog '{}' bot-right corner", d.title());

            // Verify all side borders are strictly '│' and not overwritten by text
            for dy in 1..h - 1 {
                let left_ch = renderer.get_cell(x, y + dy).ch;
                let right_ch = renderer.get_cell(x + w - 1, y + dy).ch;
                assert_eq!(left_ch, '│', "Dialog '{}' row {} left border overwritten by '{}'", d.title(), dy, left_ch);
                assert_eq!(right_ch, '│', "Dialog '{}' row {} right border overwritten by '{}'", d.title(), dy, right_ch);
            }
        }
    }

    #[test]
    fn test_shift_arrow_selection_tui() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.buffers[0].rope = zee_core::Rope::from_str("Hello World\nSecond line\nThird line");
        app.buffers[0].cursor = 0;
        app.config.vi_mode = false;

        // 1. Shift+Down with word_wrap = true (default)
        app.config.word_wrap = true;
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        assert!(app.buffers[0].selection.is_some(), "Selection should be active after Shift+Down");
        let sel = app.buffers[0].selection.clone().unwrap();
        assert_eq!(sel.start, 0);
        assert!(sel.end > 0, "Selection should extend downward");

        // Further Shift+Down extends selection
        let first_end = sel.end;
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        let sel2 = app.buffers[0].selection.clone().unwrap();
        assert_eq!(sel2.start, 0);
        assert!(sel2.end > first_end, "Selection should extend further downward");

        // Shift+Up shrinks selection back
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        let sel3 = app.buffers[0].selection.clone().unwrap();
        assert_eq!(sel3.end, first_end);

        // Arrow Down without Shift clears selection
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.buffers[0].selection, None);
        assert_eq!(app.buffers[0].selection_anchor, None);

        // 2. Shift+Right and Shift+Left
        app.buffers[0].cursor = 0;
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!(app.buffers[0].selection, Some(0..1));
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!(app.buffers[0].selection, Some(0..2));
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        assert_eq!(app.buffers[0].selection, Some(0..1));

        // Arrow Left without Shift clears selection
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.buffers[0].selection, None);
        assert_eq!(app.buffers[0].selection_anchor, None);

        // 3. Vi Normal mode Shift+Down transitions to Visual mode and selects
        app.config.vi_mode = true;
        app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        app.buffers[0].cursor = 0;
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Visual);
        assert!(app.buffers[0].selection.is_some(), "Selection should be active in Visual mode");
    }

    #[test]
    fn test_update_badge_rendered_and_clickable_in_menu_bar() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.width = 80;
        app.height = 24;
        app.recompute_layout();

        // 1. Without available update, badge is not rendered
        app.available_update = None;
        app.render_menu();
        assert!(app.current_dialog.is_none());

        // 2. Set available update
        app.available_update = Some("0.2.23".to_string());
        app.render_menu();

        // Calculate expected position of badge
        let badge = "[⬆ v0.2.23]";
        let b_len = unicode_width::UnicodeWidthStr::width(badge) as u16;
        let (mx, my, mw, _mh) = app.layout.menu_bounds();
        let badge_x = mx + mw - b_len - 1;

        // Verify cell character at badge_x is '['
        let cell = app.renderer.get_cell(badge_x, my);
        assert_eq!(cell.ch, '[');

        // Click on the update badge
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: badge_x + 2,
            row: my,
            modifiers: KeyModifiers::NONE,
        });

        // Verify UpdateDialog is now open
        assert!(app.current_dialog.is_some(), "Clicking update badge must open UpdateDialog");
        assert_eq!(app.focus, Focus::Dialog);
    }

    #[test]
    fn test_fuzzy_finder_and_project_search_workflows() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        let temp_dir = std::env::temp_dir().join(format!("zee_tui_search_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let _ = std::fs::write(temp_dir.join("main.rs"), "fn main() {}\n");
        app.sidebar.file_tree.root_path = temp_dir.clone();
        assert_eq!(app.focus, Focus::Editor);

        // 1. Ctrl+P opens Fuzzy Finder dialog
        app.handle_key(make_ctrl_key(KeyCode::Char('p')));
        assert_eq!(app.focus, Focus::Dialog);
        assert!(app.current_dialog.is_some());

        // Cancel with Esc
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Editor);
        assert!(app.current_dialog.is_none());

        // 2. Action::ProjectSearch opens Project Search dialog
        app.perform_action(Action::ProjectSearch);
        assert_eq!(app.focus, Focus::Dialog);
        assert!(app.current_dialog.is_some());

        // Type search query
        app.handle_key(make_key(KeyCode::Char('m')));
        app.handle_key(make_key(KeyCode::Char('a')));
        app.handle_key(make_key(KeyCode::Char('i')));
        app.handle_key(make_key(KeyCode::Char('n')));

        // Cancel with Esc
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Editor);
        assert!(app.current_dialog.is_none());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_custom_keybinding_overrides() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        let temp_dir = std::env::temp_dir().join(format!("zee_tui_keybind_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        app.sidebar.file_tree.root_path = temp_dir.clone();
        // Add a custom keybinding override
        app.config.keybindings.insert("ctrl-k".to_string(), "fuzzy_finder".to_string());

        // Ctrl+K should now trigger fuzzy_finder and open dialog
        app.handle_key(make_ctrl_key(KeyCode::Char('k')));
        assert_eq!(app.focus, Focus::Dialog);
        assert!(app.current_dialog.is_some());

        // Cancel
        app.handle_key(make_key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Editor);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_auto_indent_on_enter_in_tui() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.tab_size = 4;
        app.config.expand_tab = true;

        // Type "    fn test() {"
        let input = "    fn test() {";
        for c in input.chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }

        // Press Enter
        app.handle_key(make_key(KeyCode::Enter));

        // The auto-indent should add continuation indent + 1 level (4 spaces + 4 spaces = 8 spaces)
        let buffer = &app.buffers[app.active_buffer];
        let text = buffer.rope.to_string();
        assert!(text.contains("    fn test() {\n        "), "Auto-indent should indent block opener: {:?}", text);
    }

    #[test]
    fn test_auto_bullet_on_enter_in_tui() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        let input = "* first item";
        for c in input.chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }

        // Press Enter
        app.handle_key(make_key(KeyCode::Enter));

        let buffer = &app.buffers[app.active_buffer];
        let text = buffer.rope.to_string();
        assert_eq!(text, "* first item\n* ");

        // Press Enter again on the empty bullet -> bullet should be canceled
        app.handle_key(make_key(KeyCode::Enter));
        let buffer = &app.buffers[app.active_buffer];
        let text_after = buffer.rope.to_string();
        assert_eq!(text_after, "* first item\n");
    }

    #[test]
    fn test_tab_spaces_conversion_actions_in_tui() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.tab_size = 4;

        if let Some(buf) = app.buffers.get_mut(app.active_buffer) {
            buf.insert(0, "\t\thello\n\tworld");
        }

        // Convert tabs to spaces
        app.perform_action(Action::ConvertTabsToSpaces);
        let text = app.buffers[app.active_buffer].rope.to_string();
        assert_eq!(text, "        hello\n    world");

        // Convert spaces to tabs
        app.perform_action(Action::ConvertSpacesToTabs);
        let text2 = app.buffers[app.active_buffer].rope.to_string();
        assert_eq!(text2, "\t\thello\n\tworld");
    }

    #[test]
    fn test_toggle_vi_mode_from_sidebar_focus_and_ime_ctrl_shortcuts() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.focus = Focus::Sidebar;
        app.needs_clear = false;

        // Pressing Ctrl+E while focus is on Sidebar should toggle Vi mode, move focus to Editor, and set needs_clear
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.config.vi_mode);
        assert_eq!(app.focus, Focus::Editor);
        assert!(app.needs_clear);

        // Render and verify needs_clear is consumed and menu bar at y=0 is intact
        let mut buf = Vec::new();
        app.render_to_writer(&mut buf).expect("render failed");
        assert!(!app.needs_clear);

        // Full-width / Kana Ctrl+E ('え' / 'Ｅ' -> 'e') should also toggle Vi mode back off
        app.handle_key(KeyEvent::new(KeyCode::Char('え'), KeyModifiers::CONTROL));
        assert!(!app.config.vi_mode);
        assert!(app.needs_clear);

        // Full-width Ctrl+Q ('ｑ' -> 'q') should exit cleanly
        assert!(app.running);
        app.handle_key(KeyEvent::new(KeyCode::Char('ｑ'), KeyModifiers::CONTROL));
        assert!(!app.running);
    }

    #[test]
    fn test_open_file_replaces_clean_initial_buffer_and_keeps_modified() {
        let temp_dir = std::env::temp_dir().join("zee_test_tui_replace_clean_buf");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let file1 = temp_dir.join("file1.txt");
        let file2 = temp_dir.join("file2.txt");
        std::fs::write(&file1, "content of file 1").unwrap();
        std::fs::write(&file2, "content of file 2").unwrap();

        // 1. Fresh app launch: single clean untitled buffer
        let mut app = App::new(vec![]).expect("Failed to init App");
        assert_eq!(app.buffers.len(), 1);
        assert!(app.buffers[0].path.is_none());
        assert!(!app.buffers[0].is_modified());
        assert_eq!(app.buffers[0].rope.len_chars(), 0);

        // 2. Open file1 -> should REPLACE the clean untitled buffer
        assert!(app.open_path(&file1));
        assert_eq!(app.buffers.len(), 1);
        assert_eq!(app.active_buffer, 0);
        assert_eq!(app.buffers[0].path.as_deref(), Some(file1.as_path()));
        assert_eq!(app.buffers[0].rope.to_string(), "content of file 1");

        // 3. Open file2 -> file1 has a path, so file2 should be appended as tab 2
        assert!(app.open_path(&file2));
        assert_eq!(app.buffers.len(), 2);
        assert_eq!(app.active_buffer, 1);
        assert_eq!(app.buffers[1].path.as_deref(), Some(file2.as_path()));

        // 4. Create new clean buffer (Action::New)
        app.perform_action(Action::New);
        assert_eq!(app.buffers.len(), 3);
        assert_eq!(app.active_buffer, 2);
        assert!(app.buffers[2].path.is_none());
        assert_eq!(app.buffers[2].rope.len_chars(), 0);

        // 5. Open file1 again while on clean buffer -> switches to existing tab 0
        assert!(app.open_path(&file1));
        assert_eq!(app.active_buffer, 0);

        // 6. Test PendingOp::Open replacing clean buffer
        let mut app2 = App::new(vec![]).expect("Failed to init App");
        assert_eq!(app2.buffers.len(), 1);
        app2.pending_op = PendingOp::Open;
        app2.handle_dialog_result(crate::widgets::dialog::DialogResult::Ok(
            crate::widgets::dialog::Action::ConfirmPath(file1.clone())
        ));
        assert_eq!(app2.buffers.len(), 1);
        assert_eq!(app2.buffers[0].path.as_deref(), Some(file1.as_path()));

        // 7. Test modified buffer is kept when opening a file
        let mut app3 = App::new(vec![]).expect("Failed to init App");
        app3.buffers[0].insert(0, "unsaved user edits");
        assert!(app3.buffers[0].is_modified());
        assert!(app3.open_path(&file1));
        assert_eq!(app3.buffers.len(), 2);
        assert_eq!(app3.buffers[0].rope.to_string(), "unsaved user edits");
        assert_eq!(app3.buffers[1].path.as_deref(), Some(file1.as_path()));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_tui_cursor_screen_pos_ascii_cjk_tab_wrap_and_line_numbers() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.word_wrap = false;
        app.config.line_numbers = true;
        app.config.tab_size = 4;
        app.recompute_layout();

        let (ex, ey, _ew, _eh) = app.layout.editor_bounds();
        // "a日本語b" -> visual cols: 'a'=0(w1), '日'=1(w2), '本'=3(w2), '語'=5(w2), 'b'=7(w1), EOL=8
        app.buffers[0].insert(0, "a日本語b\n\tab");

        let expected_vcols: [(usize, u16); 6] = [(0, 0), (1, 1), (2, 3), (3, 5), (4, 7), (5, 8)];
        for (char_pos, expected_vcol) in expected_vcols {
            app.buffers[0].cursor = char_pos;
            app.render_editor();
            assert_eq!(
                app.cursor_screen_pos,
                Some((ex + expected_vcol, ey)),
                "TUI cursor_screen_pos mismatch at char {char_pos} (line_numbers=true, wrap=false)"
            );
        }

        // Tab on line 1: '\t' expands to 4 cells, so 'a' is at visual col 4
        let line1_start = app.buffers[0].rope.line_to_char(1);
        app.buffers[0].cursor = line1_start + 1;
        app.render_editor();
        assert_eq!(
            app.cursor_screen_pos,
            Some((ex + 4, ey + 1)),
            "TUI cursor after leading tab must align to tab_size column"
        );

        // Toggle line_numbers off -> cursor X must align to new editor_bounds left edge (no stale gutter offset)
        app.config.line_numbers = false;
        app.recompute_layout();
        let (ex_no_ln, ey_no_ln, _ew2, _eh2) = app.layout.editor_bounds();
        assert!(ex_no_ln < ex, "Disabling line_numbers should shrink gutter");
        app.buffers[0].cursor = 3; // '語' at visual col 5
        app.render_editor();
        assert_eq!(
            app.cursor_screen_pos,
            Some((ex_no_ln + 5, ey_no_ln)),
            "TUI cursor must align cleanly when line_numbers=false"
        );

        // Word wrap ON: cursor on wrapped continuation moves to next screen row
        app.config.word_wrap = true;
        app.recompute_layout();
        let (ex_w, ey_w, ew_w, _eh_w) = app.layout.editor_bounds();
        let long_cjk = "あ".repeat((ew_w as usize / 2) + 3);
        let cur_len = app.buffers[0].rope.len_chars();
        app.buffers[0].replace(0..cur_len, &long_cjk);
        app.buffers[0].cursor = app.buffers[0].rope.len_chars();
        app.render_editor();
        let (cx, cy) = app.cursor_screen_pos.expect("wrapped cursor_screen_pos should be Some");
        assert!(cy > ey_w, "Wrapped CJK line cursor must advance to next visual row");
        assert!(cx >= ex_w && cx < ex_w + ew_w, "Wrapped cursor X must remain within editor bounds");
    }

    #[test]
    fn test_tui_markdown_highlighting_survives_edits_quad_backticks_and_all_headings() {
        let _ssh_guard = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp_dir = std::env::temp_dir().join(format!("zee_tui_md_reg_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let md_path = temp_dir.join("regression.md");
        std::fs::write(
            &md_path,
            "intro\n# H1\n## H2\n### H3\n#### H4\n##### H5\n###### H6\n**強調** `code`\n",
        )
        .unwrap();

        let mut app = App::new(vec![md_path.clone()]).expect("Failed to init App");
        app.perform_action(Action::SetTheme("light".to_string()));
        app.config.word_wrap = false;
        app.recompute_layout();
        app.render_editor();

        let (ex, ey, _ew, _eh) = app.layout.editor_bounds();
        let h1_fg = app.to_ct_color(app.theme.syntax.heading1.unwrap());
        let h2_fg = app.to_ct_color(app.theme.syntax.heading2.unwrap());
        let h3_fg = app.to_ct_color(app.theme.syntax.heading3.unwrap());
        let h4_fg = app.to_ct_color(app.theme.syntax.heading4.unwrap());
        let h5_fg = app.to_ct_color(app.theme.syntax.heading5.unwrap());
        let h6_fg = app.to_ct_color(app.theme.syntax.heading6.unwrap());
        let bold_fg = app.to_ct_color(app.theme.syntax.bold.unwrap());
        let code_fg = app.to_ct_color(app.theme.syntax.inline_code.unwrap());

        // 1. All 6 heading colors + bold + inline_code render distinctly on initial load
        assert_eq!(app.renderer.get_cell(ex, ey + 1).fg, h1_fg);
        assert_eq!(app.renderer.get_cell(ex, ey + 2).fg, h2_fg);
        assert_eq!(app.renderer.get_cell(ex, ey + 3).fg, h3_fg);
        assert_eq!(app.renderer.get_cell(ex, ey + 4).fg, h4_fg);
        assert_eq!(app.renderer.get_cell(ex, ey + 5).fg, h5_fg);
        assert_eq!(app.renderer.get_cell(ex, ey + 6).fg, h6_fg);
        let bold_cell = app.renderer.get_cell(ex + 2, ey + 7);
        assert!(bold_cell.bold);
        assert_eq!(bold_cell.fg, bold_fg);
        // `code` starts after "**強調** " -> visual cols: **(2) + 強(2) + 調(2) + **(2) + ' '(1) = 9
        assert_eq!(app.renderer.get_cell(ex + 9, ey + 7).fg, code_fg);
        assert_ne!(h3_fg, code_fg, "H3 must be distinct from inline_code");
        assert_ne!(h3_fg, bold_fg, "H3 must be distinct from bold");
        assert_ne!(h5_fg, h6_fg, "H5 must be distinct from H6");

        // 2. Inserting inline ```` ```` and blank lines above # H1 must keep H1 colored (never black)
        app.buffers[0].insert(0, "```` ```` インライン\n\n");
        app.render_editor();
        assert_eq!(
            app.renderer.get_cell(ex, ey + 3).fg,
            h1_fg,
            "TUI: # H1 must stay Heading1 color after inserting lines & ```` ```` above"
        );

        // 3. Deleting lines above # H1 must keep H1 colored (never inherit stale plain tokens)
        let line2_start = app.buffers[0].rope.line_to_char(2);
        app.buffers[0].delete(0..line2_start);
        app.render_editor();
        assert_eq!(
            app.renderer.get_cell(ex, ey + 1).fg,
            h1_fg,
            "TUI: # H1 must stay Heading1 color after deleting lines above"
        );

        // 4. Nested 4-backtick fence wrapping a 3-backtick fence above # H1
        app.buffers[0].insert(0, "````md\n```rs\nfn x(){}\n```\n````\n");
        app.render_editor();
        let code_block_fg = app.to_ct_color(app.theme.syntax.code_block.unwrap());
        assert_eq!(
            app.renderer.get_cell(ex, ey + 2).fg,
            code_block_fg,
            "TUI: fenced code block line must render with theme syntax.code_block color (#1e40af)"
        );
        assert_ne!(code_block_fg, h6_fg, "TUI: code_block must be distinct from H6");
        assert_ne!(code_block_fg, h2_fg, "TUI: code_block must be distinct from H2");
        assert_eq!(
            app.renderer.get_cell(ex, ey + 6).fg,
            h1_fg,
            "TUI: # H1 after closed nested 4-backtick fence must remain Heading1"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_tui_multilang_highlighting_python_go_rust_no_color_leak() {
        let _ssh_guard = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp_dir = std::env::temp_dir().join(format!("zee_tui_lang_reg_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);

        let cases = [
            (
                "sample.py",
                "\"\"\"\ndoc\n\"\"\"\ns = \"a \\\"#\\\" b\"\ndef ok():\n    pass\n",
                4usize,
            ),
            (
                "sample.go",
                "s := `\n/* raw */\n`\nm := \"a \\\"/*\\\" b\"\nfunc main() {}\n",
                4usize,
            ),
            (
                "sample.rs",
                "let r = r#\"\n/* raw */\n\"#;\nlet s = \"a \\\"/*\\\" b\";\nfn main() {}\n",
                4usize,
            ),
        ];

        for (filename, content, kw_line) in cases {
            let path = temp_dir.join(filename);
            std::fs::write(&path, content).unwrap();
            let mut app = App::new(vec![path.clone()]).expect("Failed to init App");
            app.perform_action(Action::SetTheme("light".to_string()));
            app.config.word_wrap = false;
            app.recompute_layout();
            app.render_editor();

            let (ex, ey, _ew, _eh) = app.layout.editor_bounds();
            let expected_kw_fg = app.to_ct_color(app.theme.syntax.keyword.unwrap());
            assert_eq!(
                app.renderer.get_cell(ex, ey + kw_line as u16).fg,
                expected_kw_fg,
                "TUI ({filename}): keyword on line {kw_line} must not be broken by preceding multiline/escaped strings"
            );
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_tui_search_and_navigation_auto_scrolls_vertical_horizontal_and_wrap() {
        // Helper to check whether `needle` appears highlighted as current match (Green bg) on screen
        let screen_contains_green_match = |app: &App, needle: &str| -> bool {
            let (ex, ey, ew, eh) = app.layout.editor_bounds();
            let chars: Vec<char> = needle.chars().collect();
            for dy in 0..eh {
                let mut row_green = Vec::new();
                let mut x = 0u16;
                while x < ew {
                    let cell = app.renderer.get_cell(ex + x, ey + dy);
                    if cell.bg == Color::Green {
                        row_green.push(cell.ch);
                    }
                    x += (cell.width as u16).max(1);
                }
                if !row_green.is_empty() && row_green.windows(chars.len()).any(|w| w == chars.as_slice()) {
                    return true;
                }
            }
            false
        };

        // 1. Vertical search + Next + Prev + Wrap-around in 200-line document (word_wrap = false)
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.word_wrap = false;
        let mut lines: Vec<String> = (0..200).map(|i| format!("Line {:03}: body", i)).collect();
        lines[10] = "Line 010: TARGET_ONE".to_string();
        lines[100] = "Line 100: TARGET_TWO".to_string();
        lines[180] = "Line 180: TARGET_THREE".to_string();
        {
            let buf = &mut app.buffers[app.active_buffer];
            buf.insert(0, &lines.join("\n"));
            buf.cursor = 0;
            buf.scroll_row = 0;
        }
        app.recompute_layout();

        // Open Find panel and search "TARGET"
        app.handle_key(make_ctrl_key(KeyCode::Char('f')));
        for c in "TARGET".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        let (_, _, _ew, eh) = app.layout.editor_bounds();
        let eh = eh as usize;

        // First match at line 10
        assert_eq!(app.buffers[0].current_match_idx, Some(0));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 10);
        assert!(app.buffers[0].scroll_row <= 10 && 10 < app.buffers[0].scroll_row + eh);
        app.render_editor();
        assert!(screen_contains_green_match(&app, "TARGET"), "Line 10 match must render visibly in Green");

        // Enter -> line 100 (offscreen -> must auto-scroll down)
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[0].current_match_idx, Some(1));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 100);
        assert!(app.buffers[0].scroll_row <= 100 && 100 < app.buffers[0].scroll_row + eh);
        app.render_editor();
        assert!(screen_contains_green_match(&app, "TARGET"), "Line 100 match must render visibly in Green");

        // Enter -> line 180 (offscreen -> must auto-scroll down)
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[0].current_match_idx, Some(2));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 180);
        assert!(app.buffers[0].scroll_row <= 180 && 180 < app.buffers[0].scroll_row + eh);
        app.render_editor();
        assert!(screen_contains_green_match(&app, "TARGET"), "Line 180 match must render visibly in Green");

        // Enter wraps back to line 10 -> must auto-scroll back up
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[0].current_match_idx, Some(0));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 10);
        assert!(app.buffers[0].scroll_row <= 10 && 10 < app.buffers[0].scroll_row + eh);
        app.render_editor();
        assert!(screen_contains_green_match(&app, "TARGET"), "Wrapped line 10 match must render visibly in Green");

        // Shift+Enter wraps back to line 180 -> must auto-scroll down
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert_eq!(app.buffers[0].current_match_idx, Some(2));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 180);
        assert!(app.buffers[0].scroll_row <= 180 && 180 < app.buffers[0].scroll_row + eh);
        app.render_editor();
        assert!(screen_contains_green_match(&app, "TARGET"), "Shift+Enter line 180 match must render visibly in Green");

        // 2. Horizontal scroll: entire match string (including match straddling right edge & CJK prefix) renders visibly
        app.handle_key(make_key(KeyCode::Esc));
        let (_, _, ew_u16, _) = app.layout.editor_bounds();
        let ew = ew_u16 as usize;
        {
            let buf = &mut app.buffers[0];
            let len = buf.rope.len_chars();
            buf.delete(0..len);
            let edge_line = format!("{}NEEDLE_WORD_END", "a".repeat(ew.saturating_sub(3)));
            let cjk_line = format!("{}日本語一致", "あ".repeat(ew));
            buf.insert(0, &format!("{}\n{}\n", edge_line, cjk_line));
            buf.cursor = 0;
            buf.scroll_row = 0;
            buf.scroll_col = 0;
        }
        app.find_panel.find_text.clear();
        app.handle_key(make_ctrl_key(KeyCode::Char('f')));
        for c in "NEEDLE_WORD_END".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.render_editor();
        assert!(
            screen_contains_green_match(&app, "NEEDLE_WORD_END"),
            "Match straddling right viewport edge must scroll horizontally so the ENTIRE match is visible"
        );

        // CJK horizontal search
        app.find_panel.find_text = "日本語一致".to_string();
        app.run_search();
        app.render_editor();
        assert!(
            screen_contains_green_match(&app, "日本語一致"),
            "Match after wide CJK prefix must scroll horizontally into view"
        );

        // 3. Word wrap enabled: match pushed below viewport by wrapped lines must auto-scroll into view
        app.config.word_wrap = true;
        {
            let buf = &mut app.buffers[0];
            let len = buf.rope.len_chars();
            buf.delete(0..len);
            let mut wrapped = Vec::new();
            for i in 0..15 {
                wrapped.push(format!("W{:02} {}", i, "m".repeat(ew * 3)));
            }
            wrapped.push("WRAP_MATCH".to_string());
            buf.insert(0, &wrapped.join("\n"));
            buf.cursor = 0;
            buf.scroll_row = 0;
            buf.scroll_vrow = 0;
        }
        app.find_panel.find_text = "WRAP_MATCH".to_string();
        app.run_search();
        app.render_editor();
        assert!(app.buffers[0].scroll_row > 0, "Word-wrap search must scroll down past wrapped rows");
        assert!(
            screen_contains_green_match(&app, "WRAP_MATCH"),
            "Word-wrapped match must render visibly in Green"
        );
    }

    #[test]
    fn test_tui_replace_replace_all_and_vi_search_substitute_auto_scroll() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.word_wrap = false;
        let mut lines: Vec<String> = (0..200).map(|i| format!("Row {:03}: text", i)).collect();
        lines[10] = "Row 010: OLD_VAL one".to_string();
        lines[90] = "Row 090: OLD_VAL two".to_string();
        lines[170] = "Row 170: OLD_VAL three".to_string();
        {
            let buf = &mut app.buffers[0];
            buf.insert(0, &lines.join("\n"));
            buf.cursor = buf.line_col_to_char(85, 0);
            buf.scroll_row = 80;
        }
        app.recompute_layout();

        // Open Replace panel (Ctrl+R)
        app.handle_key(make_ctrl_key(KeyCode::Char('r')));
        assert!(app.find_panel.is_replace_mode);
        let (_, _, _, eh) = app.layout.editor_bounds();
        let eh = eh as usize;

        app.find_panel.find_text = "OLD_VAL".to_string();
        app.find_panel.replace_text = "NEW_VAL".to_string();
        app.run_search();
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 90);
        assert!(app.buffers[0].scroll_row <= 90 && 90 < app.buffers[0].scroll_row + eh);

        // 1. Replace current (line 90) -> advances to line 170 and auto-scrolls down
        app.replace_current();
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 170);
        assert!(app.buffers[0].scroll_row <= 170 && 170 < app.buffers[0].scroll_row + eh);

        // 2. Replace current (line 170) -> wraps to line 10 and auto-scrolls up
        app.replace_current();
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 10);
        assert!(app.buffers[0].scroll_row <= 10 && 10 < app.buffers[0].scroll_row + eh);

        // 3. Replace last match (line 10) while viewport scrolled away -> scrolls back to line 10
        app.buffers[0].scroll_row = 160;
        app.replace_current();
        assert!(app.buffers[0].find_results.is_empty());
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 10);
        assert!(app.buffers[0].scroll_row <= 10 && 10 < app.buffers[0].scroll_row + eh,
            "Last replacement must scroll cursor into view even when 0 matches remain");

        // 4. Replace All offscreen match -> must scroll replaced line into view
        {
            let buf = &mut app.buffers[0];
            let len = buf.rope.len_chars();
            buf.delete(0..len);
            let mut l: Vec<String> = (0..180).map(|i| format!("Line {:03}", i)).collect();
            l[165] = "Line 165: BULK_OLD".to_string();
            buf.insert(0, &l.join("\n"));
            buf.cursor = 0;
            buf.scroll_row = 0;
        }
        app.find_panel.find_text = "BULK_OLD".to_string();
        app.find_panel.replace_text = "BULK_NEW".to_string();
        app.replace_all();
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 165);
        assert!(app.buffers[0].scroll_row <= 165 && 165 < app.buffers[0].scroll_row + eh,
            "Replace All must scroll to replaced position on line 165");

        // 5. Replace All shrinking lines drastically must clamp scroll_row safely
        app.buffers[0].scroll_row = 150;
        app.find_panel.flags.use_regex = true;
        app.find_panel.find_text = r"Line \d+.*\n?".to_string();
        app.find_panel.replace_text = String::new();
        app.replace_all();
        assert!(app.buffers[0].scroll_row < app.buffers[0].line_count());
        app.render_editor(); // must not panic

        // 6. Vi mode `:s///`, `:150` GoToLine, `*`, `#`, `n`, `N` auto-scroll
        app.handle_key(make_key(KeyCode::Esc));
        app.config.vi_mode = true;
        app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        app.recompute_layout();
        let (_, _, _, vi_eh) = app.layout.editor_bounds();
        let vi_eh = vi_eh as usize;
        {
            let buf = &mut app.buffers[0];
            let len = buf.rope.len_chars();
            buf.delete(0..len);
            let mut l: Vec<String> = (0..180).map(|i| format!("row_{:03} plain", i)).collect();
            l[3] = "row_003 token_xyz".to_string();
            l[155] = "row_155 token_xyz".to_string();
            buf.insert(0, &l.join("\n"));
            buf.cursor = buf.line_col_to_char(3, 8);
            buf.scroll_row = 0;
        }

        // `*` jumps to line 155 and scrolls it into view
        app.handle_key(make_key(KeyCode::Char('*')));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 155);
        assert!(app.buffers[0].scroll_row <= 155 && 155 < app.buffers[0].scroll_row + vi_eh);

        // `#` jumps back to line 3 and scrolls it into view
        app.handle_key(make_key(KeyCode::Char('#')));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 3);
        assert!(app.buffers[0].scroll_row <= 3 && 3 < app.buffers[0].scroll_row + vi_eh);

        // `:156,156s/token_xyz/token_replaced/` (1-based line 156 = 0-based line 155) -> scrolls to line 155
        app.handle_key(make_key(KeyCode::Char(':')));
        for c in "156,156s/token_xyz/token_replaced/".chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 155);
        assert!(app.buffers[0].scroll_row <= 155 && 155 < app.buffers[0].scroll_row + vi_eh,
            "Vi :s/// must auto-scroll substituted line into viewport");
        assert!(app.buffers[0].rope.line(155).to_string().contains("token_replaced"));

        // `:5` GoToLine while viewing line 155 -> scrolls back to line 4
        app.handle_key(make_key(KeyCode::Char(':')));
        app.handle_key(make_key(KeyCode::Char('5')));
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(app.buffers[0].char_to_line_col(app.buffers[0].cursor).0, 4);
        assert!(app.buffers[0].scroll_row <= 4 && 4 < app.buffers[0].scroll_row + vi_eh,
            "Vi :5 GoToLine must auto-scroll target line into viewport");
    }

    #[test]
    fn test_tui_ime_underline_cursor_fullwidth_at_eol_and_char_width_on_text() {
        struct SshGuard(Option<String>);
        impl Drop for SshGuard {
            fn drop(&mut self) {
                if let Some(ref v) = self.0 {
                    unsafe { std::env::set_var("SSH_CONNECTION", v); }
                } else {
                    unsafe { std::env::remove_var("SSH_CONNECTION"); }
                }
            }
        }
        let _lock = SSH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ssh_guard = SshGuard(std::env::var("SSH_CONNECTION").ok());
        unsafe { std::env::set_var("SSH_CONNECTION", "127.0.0.1 50000 127.0.0.1 22"); }

        for word_wrap in [false, true] {
            let mut app = App::new(vec![]).expect("Failed to init App");
            app.config.word_wrap = word_wrap;
            app.config.vi_mode = false;
            app.focus = Focus::Editor;
            app.buffers[0].insert(0, "abあ\n\nend");
            app.recompute_layout();
            let (ex, ey, _ew, _eh) = app.layout.editor_bounds();

            // Enable IME
            app.adaptive_ime_active = true;
            assert!(app.is_ime_active());

            // 1. At EOL of line 0 ("abあ\n", cursor at '\n' -> visual col 4): 2 cells of '_' (full-width)
            app.buffers[0].cursor = 3;
            app.render_editor();
            assert_eq!(app.cursor_screen_pos, Some((ex + 4, ey)));
            assert_eq!(app.renderer.get_cell(ex + 4, ey).ch, '_');
            assert!(app.renderer.get_cell(ex + 4, ey).underline);
            assert_eq!(app.renderer.get_cell(ex + 5, ey).ch, '_');
            assert!(app.renderer.get_cell(ex + 5, ey).underline);
            assert_eq!(app.renderer.get_cell(ex + 6, ey).ch, ' ');

            // 2. On empty line 1: 2 cells of '_' (full-width)
            app.buffers[0].cursor = 4;
            app.render_editor();
            assert_eq!(app.cursor_screen_pos, Some((ex, ey + 1)));
            assert_eq!(app.renderer.get_cell(ex, ey + 1).ch, '_');
            assert_eq!(app.renderer.get_cell(ex + 1, ey + 1).ch, '_');
            assert_eq!(app.renderer.get_cell(ex + 2, ey + 1).ch, ' ');

            // 3. At EOF without trailing newline ("end", cursor at col 3): 2 cells of '_' (full-width)
            app.buffers[0].cursor = app.buffers[0].rope.len_chars();
            app.render_editor();
            assert_eq!(app.cursor_screen_pos, Some((ex + 3, ey + 2)));
            assert_eq!(app.renderer.get_cell(ex + 3, ey + 2).ch, '_');
            assert_eq!(app.renderer.get_cell(ex + 4, ey + 2).ch, '_');
            assert_eq!(app.renderer.get_cell(ex + 5, ey + 2).ch, ' ');

            // 4. Over existing ASCII char 'a' (cursor = 0): underlines only 'a', does not bleed to 'b'
            app.buffers[0].cursor = 0;
            app.render_editor();
            assert_eq!(app.renderer.get_cell(ex, ey).ch, 'a');
            assert!(app.renderer.get_cell(ex, ey).underline);
            assert_eq!(app.renderer.get_cell(ex + 1, ey).ch, 'b');
            assert!(!app.renderer.get_cell(ex + 1, ey).underline);

            // 5. Over existing full-width CJK char 'あ' (cursor = 2): underlines full-width cell
            app.buffers[0].cursor = 2;
            app.render_editor();
            let cjk_cell = app.renderer.get_cell(ex + 2, ey);
            assert_eq!(cjk_cell.ch, 'あ');
            assert_eq!(cjk_cell.width, 2);
            assert!(cjk_cell.underline);

            // 6. With IME off at EOF: no '_' rendered
            app.adaptive_ime_active = false;
            app.buffers[0].cursor = app.buffers[0].rope.len_chars();
            app.render_editor();
            assert_eq!(app.renderer.get_cell(ex + 3, ey + 2).ch, ' ');
            assert_eq!(app.renderer.get_cell(ex + 4, ey + 2).ch, ' ');
        }
    }

    #[test]
    fn test_tui_save_cleanup_defaults_off_markdown_skipped_and_go_formatted() {
        let temp_dir = std::env::temp_dir().join(format!("zee_tui_save_cleanup_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let md_path = temp_dir.join("notes.md");
        let go_path = temp_dir.join("main.go");
        std::fs::write(&md_path, "").unwrap();
        std::fs::write(&go_path, "").unwrap();

        let mut app = App::new(vec![go_path.clone(), md_path.clone()]).expect("Failed to init App");
        app.config.trim_trailing_whitespace = false;
        app.config.ensure_final_newline = false;

        // 1. Default OFF: saving .go keeps trailing spaces and no extra newline
        app.active_buffer = 0;
        app.buffers[0].insert(0, "package main   \nfunc main() {} ");
        app.perform_action(Action::Save);
        assert_eq!(std::fs::read_to_string(&go_path).unwrap(), "package main   \nfunc main() {} ");

        // 2. Opt-in ON via config/Settings: saving .go trims whitespace & appends final newline without jumping cursor line
        app.config.trim_trailing_whitespace = true;
        app.config.ensure_final_newline = true;
        let line_before = app.buffers[0].char_to_line_col(app.buffers[0].cursor).0;
        app.perform_action(Action::Save);
        assert_eq!(std::fs::read_to_string(&go_path).unwrap(), "package main\nfunc main() {}\n");
        let line_after = app.buffers[0].char_to_line_col(app.buffers[0].cursor).0;
        assert_eq!(line_after, line_before);

        // 3. Even with both options ON, saving Markdown keeps "- aaaa\n- bbbb \n- " untouched
        app.active_buffer = 1;
        let md_content = "- aaaa\n- bbbb \n- ";
        app.buffers[1].insert(0, md_content);
        let md_cursor_before = app.buffers[1].cursor;
        app.perform_action(Action::Save);
        assert_eq!(std::fs::read_to_string(&md_path).unwrap(), md_content);
        assert_eq!(app.buffers[1].cursor, md_cursor_before);

        // 4. Untitled plain-text buffer saved via Save As to `untitled_memo.md` for the first time
        //    must skip auto-formatting even when both options are ON
        let untitled_md_path = temp_dir.join("untitled_memo.md");
        app.perform_action(Action::New);
        let new_idx = app.active_buffer;
        assert!(app.buffers[new_idx].path.is_none());
        assert!(app.buffers[new_idx].syntax_highlighter.is_none());
        app.buffers[new_idx].insert(0, md_content);
        let untitled_cursor_before = app.buffers[new_idx].cursor;
        app.save_as_buffer(new_idx, &untitled_md_path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&untitled_md_path).unwrap().replace("\r\n", "\n"),
            md_content,
            "TUI Save As from untitled plain text to .md must preserve '- ' and trailing spaces"
        );
        assert_eq!(app.buffers[new_idx].rope.to_string(), md_content);
        assert_eq!(app.buffers[new_idx].cursor, untitled_cursor_before);

        // 5. Vi `:w <path.md>` from untitled plain-text buffer must also skip auto-formatting
        let vi_md_path = temp_dir.join("vi_memo.md");
        app.perform_action(Action::New);
        let vi_idx = app.active_buffer;
        app.config.vi_mode = true;
        app.buffers[vi_idx].vi_mode = zee_core::ViMode::Normal;
        app.buffers[vi_idx].insert(0, md_content);
        app.handle_key(make_key(KeyCode::Char(':')));
        for c in format!("w {}", vi_md_path.display()).chars() {
            app.handle_key(make_key(KeyCode::Char(c)));
        }
        app.handle_key(make_key(KeyCode::Enter));
        assert_eq!(
            std::fs::read_to_string(&vi_md_path).unwrap().replace("\r\n", "\n"),
            md_content,
            "TUI Vi :w memo.md from untitled plain text must preserve '- ' and trailing spaces"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_tui_syntax_menu_lists_all_builtins_and_switches_highlighter() {
        let mut app = App::new(vec![]).expect("App::new should succeed");
        let syntax_label = app.i18n.get("menu.view.syntax").to_string();
        let view_label = app.i18n.get("menu.view").to_string();

        let get_syntax_items = |app: &App| -> Vec<(String, bool)> {
            let view_menu = app
                .menus
                .iter()
                .find(|m| m.label == view_label)
                .expect("View menu must exist");
            let syntax_menu = view_menu
                .items
                .iter()
                .find_map(|item| match item {
                    MenuItem::Submenu { label, menu } if *label == syntax_label => Some(menu),
                    _ => None,
                })
                .expect("View -> Syntax submenu must exist");
            syntax_menu
                .items
                .iter()
                .filter_map(|item| match item {
                    MenuItem::Toggle { label, checked, .. } => Some((label.clone(), *checked)),
                    _ => None,
                })
                .collect()
        };

        // 1. All 33 built-in syntaxes must be present with Plain Text pinned first
        let items = get_syntax_items(&app);
        assert_eq!(items.first().map(|(l, _)| l.as_str()), Some("Plain Text"));
        assert!(items[0].1, "Plain Text should initially be checked");
        for def in zee_core::syntax::SyntaxDefinition::builtins_cached() {
            assert!(
                items.iter().any(|(l, _)| l == &def.meta.name),
                "TUI View -> Syntax menu is missing built-in syntax '{}'",
                def.meta.name
            );
        }

        // 2. Selecting C# switches active buffer's highlighter and updates radio checkmark
        app.buffers[0].insert(0, "public class Demo {}\n");
        app.perform_action(Action::SetSyntax("C#".to_string()));
        assert_eq!(
            app.buffers[0]
                .syntax_highlighter
                .as_ref()
                .map(|h| h.def.meta.name.as_str()),
            Some("C#")
        );
        let tokens = app.buffers[0].highlight_line(0);
        assert!(
            tokens.iter().any(|t| t.token == zee_core::syntax::TokenType::Keyword),
            "C# highlighter must highlight keywords after Action::SetSyntax"
        );

        let updated_items = get_syntax_items(&app);
        assert!(
            updated_items.iter().any(|(l, checked)| l == "C#" && *checked),
            "C# must be checked in TUI View -> Syntax menu after switching"
        );
        assert!(
            !updated_items[0].1,
            "Plain Text must be unchecked after switching to C#"
        );

        // 3. Round-trip every single built-in menu item to verify all 33 compile, attach,
        //    and move the radio checkmark cleanly.
        for (label, _) in &items {
            app.perform_action(Action::SetSyntax(label.clone()));
            assert_eq!(
                app.buffers[0]
                    .syntax_highlighter
                    .as_ref()
                    .map(|h| h.def.meta.name.as_str()),
                Some(label.as_str()),
                "TUI Action::SetSyntax('{}') must activate that highlighter",
                label
            );
            let current_items = get_syntax_items(&app);
            assert!(
                current_items.iter().any(|(l, checked)| l == label && *checked),
                "TUI View -> Syntax menu must check '{}' after selecting it",
                label
            );
            assert_eq!(
                current_items.iter().filter(|(_, checked)| *checked).count(),
                1,
                "Exactly one TUI syntax menu item must be checked for '{}'",
                label
            );
        }
    }

    #[test]
    fn test_tui_binary_file_refused_with_alert_dialog_and_log_opens_with_syntax() {
        let tmp_dir = std::env::temp_dir().join(format!("zee_tui_binary_alert_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let dll_path = tmp_dir.join("plugin.dll");
        std::fs::write(&dll_path, b"MZ\x90\x00").unwrap();
        let so_path = tmp_dir.join("libz.so");
        std::fs::write(&so_path, b"\x7FELF\x02\x01\x01\x00").unwrap();
        let log_path = tmp_dir.join("server.log");
        std::fs::write(&log_path, "2026-12-04 19:18:22 WARN slow query\n").unwrap();

        // 1. open_path refuses .dll and presents MessageDialog
        let mut app = App::new(vec![]).expect("App::new should succeed");
        assert!(!app.open_path(&dll_path));
        assert_eq!(app.buffers.len(), 1);
        assert!(app.buffers[0].path.is_none());
        assert_eq!(app.focus, Focus::Dialog);
        assert!(app.current_dialog.is_some());

        // 2. open_or_switch_to_file refuses .so and presents MessageDialog
        app.focus = Focus::Editor;
        app.current_dialog = None;
        app.open_or_switch_to_file(so_path.clone());
        assert_eq!(app.buffers.len(), 1);
        assert!(app.buffers[0].path.is_none());
        assert_eq!(app.focus, Focus::Dialog);
        assert!(app.current_dialog.is_some());

        // 3. Startup target with binary file refuses to open it and shows alert dialog
        let startup_app = App::with_targets(vec![zee_core::cli::FileTarget {
            path: dll_path.clone(),
            line: None,
            col: None,
        }])
        .expect("App::with_targets should succeed with alert dialog");
        assert_eq!(startup_app.buffers.len(), 1);
        assert!(startup_app.buffers[0].path.is_none());
        assert_eq!(startup_app.focus, Focus::Dialog);
        assert!(startup_app.current_dialog.is_some());

        // 4. .log file opens cleanly with Log syntax highlighter
        app.focus = Focus::Editor;
        app.current_dialog = None;
        assert!(app.open_path(&log_path));
        assert_eq!(
            app.buffers[app.active_buffer]
                .syntax_highlighter
                .as_ref()
                .map(|h| h.def.meta.name.as_str()),
            Some("Log")
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_tui_file_menu_omits_save_cleanup_toggles() {
        let app = App::new(vec![]).expect("Failed to init App");
        let file_menu = &app.menus[0];
        let has_save_cleanup = file_menu.items.iter().any(|item| match item {
            MenuItem::Toggle { action, .. } | MenuItem::Action { action, .. } => matches!(
                action,
                Action::ToggleTrimTrailingWhitespace | Action::ToggleEnsureFinalNewline
            ),
            _ => false,
        });
        assert!(
            !has_save_cleanup,
            "Save-time cleanup toggles belong in Settings dialog, not the File menu"
        );
    }

    #[test]
    fn test_tui_tab_shift_tab_indent_and_alt_move_lines() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.config.tab_size = 4;
        app.config.expand_tab = true;
        {
            let b = &mut app.buffers[0];
            b.insert(0, "one\ntwo\nthree\n");
            b.selection = Some(b.rope.line_to_char(0)..b.rope.line_to_char(2));
            b.cursor = b.rope.line_to_char(2);
        }

        // Tab with multi-line selection indents lines 0..=1
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.buffers[0].rope.to_string(), "    one\n    two\nthree\n");

        // Shift+Tab (BackTab) unindents lines 0..=1
        app.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert_eq!(app.buffers[0].rope.to_string(), "one\ntwo\nthree\n");

        // Alt+Down moves selected lines 0..=1 down below line 2
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
        assert_eq!(app.buffers[0].rope.to_string(), "three\none\ntwo\n");

        // Alt+Up moves them back up
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(app.buffers[0].rope.to_string(), "one\ntwo\nthree\n");
    }

    #[test]
    fn test_tui_loop5_replace_all_undo_plugin_transform_and_read_only_guards() {
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.buffers[0].insert(0, "foo 1\nfoo 2\nfoo 3\n");

        // 1. replace_all groups all replacements into a single Undo step
        app.find_panel.find_text = "foo".to_string();
        app.find_panel.replace_text = "bar".to_string();
        app.replace_all();
        assert_eq!(app.buffers[0].rope.to_string(), "bar 1\nbar 2\nbar 3\n");
        app.buffers[0].undo();
        assert_eq!(
            app.buffers[0].rope.to_string(),
            "foo 1\nfoo 2\nfoo 3\n",
            "TUI replace_all must revert in 1 atomic Undo step"
        );

        // 2. replace_all and replace_current respect read_only
        app.buffers[0].read_only = true;
        app.run_search();
        app.replace_current();
        app.replace_all();
        assert_eq!(app.buffers[0].rope.to_string(), "foo 1\nfoo 2\nfoo 3\n");

        // 3. apply_plugin_transform respects read_only and undoes in 1 step
        app.apply_plugin_transform("to_uppercase");
        assert_eq!(app.buffers[0].rope.to_string(), "foo 1\nfoo 2\nfoo 3\n");
        app.buffers[0].read_only = false;
        app.apply_plugin_transform("to_uppercase");
        assert_eq!(app.buffers[0].rope.to_string(), "FOO 1\nFOO 2\nFOO 3\n");
        app.buffers[0].undo();
        assert_eq!(app.buffers[0].rope.to_string(), "foo 1\nfoo 2\nfoo 3\n");

        // 4. Vi `r` (pending_r) undoes in 1 step and respects read_only (as do `dd` / `cc`)
        app.config.vi_mode = true;
        app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        app.buffers[0].cursor = 0;
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(app.buffers[0].rope.to_string(), "Xoo 1\nfoo 2\nfoo 3\n");
        app.buffers[0].undo();
        assert_eq!(app.buffers[0].rope.to_string(), "foo 1\nfoo 2\nfoo 3\n");

        app.buffers[0].read_only = true;
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert_eq!(app.buffers[0].vi_mode, zee_core::ViMode::Normal, "cc on read_only must not enter Insert mode");
        assert_eq!(app.buffers[0].rope.to_string(), "foo 1\nfoo 2\nfoo 3\n");
    }

    #[test]
    fn test_tui_pass3_gutter_overflow_vi_redo_gg_qbang_tab_replace_and_exit_dialogs() {
        // 1. Growing a buffer to >=1000 lines and rendering must NOT underflow u16 gutter
        let mut app = App::new(vec![]).expect("Failed to init App");
        app.sidebar.visible = false;
        app.recompute_layout();
        let many_lines: String = (0..1050).map(|i| format!("line {}\n", i)).collect();
        app.buffers[0].insert(0, &many_lines);
        app.buffers[0].scroll_row = 1000;
        let mut out = Vec::new();
        app.render_to_writer(&mut out).expect("render >=1000 lines must not panic");
        assert!(app.layout.gutter_width >= 6);

        // 2. Rendering a >65,535-col line scrolled past 65,536 must NOT overflow u16
        let mut long_app = App::new(vec![]).expect("Failed to init App");
        long_app.config.word_wrap = false;
        long_app.buffers[0].insert(0, &"a".repeat(66_000));
        long_app.buffers[0].scroll_col = 65_900;
        long_app.buffers[0].cursor = 65_950;
        let mut out2 = Vec::new();
        long_app.render_to_writer(&mut out2).expect("render >65K line must not overflow");

        // 3. Tab key respects config.expand_tab = false
        let mut tab_app = App::new(vec![]).expect("Failed to init App");
        tab_app.config.expand_tab = false;
        tab_app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(tab_app.buffers[0].rope.to_string(), "\t");

        // 4. Vi Ctrl+R redoes, gg scrolls to top, :q! force-closes modified multi-tab
        let mut vi_app = App::new(vec![]).expect("Failed to init App");
        vi_app.config.vi_mode = true;
        vi_app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        vi_app.buffers[0].insert(0, &(0..80).map(|i| format!("l{}\n", i)).collect::<String>());
        vi_app.buffers[0].cursor = 0;
        vi_app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        assert!(vi_app.buffers[0].scroll_row > 0);
        vi_app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        vi_app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        assert_eq!(vi_app.buffers[0].cursor, 0);
        assert_eq!(vi_app.buffers[0].scroll_row, 0, "gg must scroll viewport back to top");

        // Undo + Ctrl+R Redo in Vi Normal mode
        let before_undo = vi_app.buffers[0].rope.to_string();
        vi_app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_ne!(vi_app.buffers[0].rope.to_string(), before_undo);
        vi_app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(
            vi_app.buffers[0].rope.to_string(),
            before_undo,
            "Ctrl+R in Vi Normal mode must redo instead of opening Replace panel"
        );

        // :q! with 2 tabs must force-close active modified tab without prompting
        vi_app.perform_action(Action::New);
        vi_app.buffers[1].insert(0, "unsaved tab 2");
        assert_eq!(vi_app.buffers.len(), 2);
        vi_app.is_vi_cmd_mode = true;
        vi_app.vi_cmd = ":q!".to_string();
        vi_app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(vi_app.buffers.len(), 1, ":q! must force-close modified tab");
        assert!(vi_app.current_dialog.is_none());

        // 5. replace_current refuses to overwrite stale shifted ranges
        let mut rep_app = App::new(vec![]).expect("Failed to init App");
        rep_app.buffers[0].insert(0, "hello world");
        rep_app.find_panel.find_text = "hello".to_string();
        rep_app.find_panel.replace_text = "XYZ".to_string();
        rep_app.run_search();
        rep_app.buffers[0].insert(0, "12345");
        rep_app.replace_current();
        assert_eq!(
            rep_app.buffers[0].rope.to_string(),
            "12345hello world",
            "Stale replace_current must not overwrite shifted '12345' prefix"
        );

        // 6. Multi-buffer Exit: dismissing buffer 1 with DontSave must keep buffer 2's dialog alive
        let mut exit_app = App::new(vec![]).expect("Failed to init App");
        exit_app.buffers[0].insert(0, "dirty 1");
        exit_app.perform_action(Action::New);
        exit_app.buffers[1].insert(0, "dirty 2");
        exit_app.perform_action(Action::Exit);
        assert!(exit_app.current_dialog.is_some());
        exit_app.handle_dialog_result(dialog::DialogResult::Ok(dialog::Action::DontSave));
        assert!(
            exit_app.current_dialog.is_some(),
            "DontSave on buffer 1 during Exit must keep buffer 2's confirmation dialog open"
        );

        // 7. ReopenWithEncoding decodes with requested encoding (Shift-JIS vs Latin-1)
        let dir = std::env::temp_dir().join(format!("zee_tui_reopen_enc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sjis_path = dir.join("sjis.txt");
        // Shift-JIS bytes for "日本語"
        let sjis_bytes: &[u8] = &[0x93, 0xFA, 0x96, 0x7B, 0x8C, 0xEA];
        std::fs::write(&sjis_path, sjis_bytes).unwrap();
        let mut enc_app = App::new(vec![sjis_path.clone()]).expect("open sjis");
        enc_app.perform_action(Action::ReopenWithEncoding(Encoding::Latin1));
        assert_eq!(enc_app.buffers[0].encoding, Encoding::Latin1);
        assert_ne!(enc_app.buffers[0].rope.to_string(), "日本語");
        enc_app.perform_action(Action::ReopenWithEncoding(Encoding::ShiftJis));
        assert_eq!(enc_app.buffers[0].encoding, Encoding::ShiftJis);
        assert_eq!(enc_app.buffers[0].rope.to_string(), "日本語");
        let _ = std::fs::remove_dir_all(&dir);

        // 8. Pass 4: Ctrl+A (SelectAll), Ctrl+G (GoToLine), huge Vi count no-overflow, stale find_next/find_prev clamp
        let mut s_app = App::new(vec![]).expect("Failed to init App");
        s_app.buffers[0].insert(0, "alpha beta");
        s_app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(s_app.buffers[0].selection, Some(0..10), "Ctrl+A must select all");
        s_app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(s_app.current_dialog.is_some(), "Ctrl+G must open GoToLine dialog");
        s_app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(s_app.current_dialog.is_none());

        // Huge Vi count (e.g. 99999999999999999999d2d) must not overflow
        s_app.config.vi_mode = true;
        s_app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        for c in "99999999999999999999d2d".chars() {
            s_app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(s_app.buffers[0].rope.to_string(), "");

        // Stale find_results & OOB current_match_idx in find_next / find_prev must clamp safely
        s_app.buffers[0].insert(0, "short");
        s_app.buffers[0].find_results = vec![zee_core::search::Match { char_range: 500..510 }];
        s_app.buffers[0].current_match_idx = Some(99);
        s_app.find_prev();
        assert!(s_app.buffers[0].cursor <= s_app.buffers[0].rope.len_chars());
        s_app.find_next();
        assert!(s_app.buffers[0].cursor <= s_app.buffers[0].rope.len_chars());
    }

    #[test]
    fn test_tui_recent_bugfixes_save_error_focus_tabs_wrap_mouse_settings_and_vi_parity() {
        let tmp = std::env::temp_dir().join(format!("zee_tui_cov_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // 1. ReloadFile Save failure must NOT discard unsaved edits and must keep error dialog open
        let ro_file = tmp.join("readonly_reload.txt");
        std::fs::write(&ro_file, "disk content").unwrap();
        let mut rel_app = App::new(vec![ro_file.clone()]).expect("open file");
        rel_app.buffers[0].insert(0, "UNSAVED_");
        // Point buffer path to a directory so save_buffer fails reliably even as root
        rel_app.buffers[0].path = Some(tmp.clone());
        rel_app.pending_op = PendingOp::Reload;
        rel_app.current_dialog = Some(Box::new(dialog::MessageDialog::new(
            "Reload".into(),
            "Save?".into(),
            vec![("Save".into(), dialog::Action::Save)],
        )));
        rel_app.handle_dialog_result(dialog::DialogResult::Ok(dialog::Action::Save));
        assert!(
            rel_app.buffers[0].rope.to_string().starts_with("UNSAVED_"),
            "Reload Save failure must NEVER discard unsaved buffer edits"
        );
        assert!(
            rel_app.current_dialog.is_some() && rel_app.focus == Focus::Dialog,
            "Reload Save failure must display a save error dialog"
        );

        // 2. Untitled Close -> Save opens SaveAsDialog with PendingOp::SaveAsThenClose
        let mut unt_app = App::new(vec![]).expect("init untitled");
        unt_app.buffers[0].insert(0, "unsaved draft");
        unt_app.perform_action(Action::Close);
        assert_eq!(unt_app.pending_op, PendingOp::Close);
        unt_app.handle_dialog_result(dialog::DialogResult::Ok(dialog::Action::Save));
        assert_eq!(unt_app.pending_op, PendingOp::SaveAsThenClose);
        assert!(unt_app.current_dialog.is_some());
        assert_eq!(unt_app.focus, Focus::Dialog);

        // 3. FuzzyFinder ConfirmPath (PendingOp::None) on binary file must preserve error dialog
        let bin_file = tmp.join("app.png");
        std::fs::write(&bin_file, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
        let mut fz_app = App::new(vec![]).expect("init fuzzy");
        fz_app.pending_op = PendingOp::None;
        fz_app.handle_dialog_result(dialog::DialogResult::Ok(dialog::Action::ConfirmPath(bin_file.clone())));
        assert!(
            fz_app.current_dialog.is_some() && fz_app.focus == Focus::Dialog,
            "Opening binary file via FuzzyFinder must keep error dialog visible"
        );

        // 4. Sidebar OpenFile on binary file must keep Focus::Dialog (not clobber with Focus::Editor)
        let mut sb_app = App::new(vec![]).expect("init sidebar");
        sb_app.sidebar.set_root(tmp.clone());
        sb_app.sidebar.visible = true;
        sb_app.sidebar.active_tab = crate::widgets::sidebar::SidebarTab::Files;
        sb_app.sidebar.refresh_files();
        let flat = sb_app.sidebar.flatten_files();
        if let Some(bin_idx) = flat.iter().position(|it| it.path == bin_file) {
            sb_app.sidebar.selected_file_idx = bin_idx;
            sb_app.focus = Focus::Sidebar;
            sb_app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert!(sb_app.current_dialog.is_some());
            assert_eq!(
                sb_app.focus,
                Focus::Dialog,
                "Sidebar OpenFile failure must preserve Focus::Dialog"
            );
        }

        // 5. View -> Files / Outline from menu must preserve Focus::Sidebar
        let mut menu_app = App::new(vec![]).expect("init menu");
        menu_app.open_menu(2); // View menu
        menu_app.perform_action(Action::ToggleOutline);
        if menu_app.current_dialog.is_none() && menu_app.focus == Focus::Menu {
            menu_app.focus = Focus::Editor;
        }
        assert_eq!(menu_app.focus, Focus::Sidebar, "ToggleOutline must keep Focus::Sidebar");

        // 6. SettingsDialog vi_mode toggle synchronizes all open buffers & clears VisualBlock/cmd mode
        let mut set_app = App::new(vec![]).expect("init settings");
        set_app.perform_action(Action::New);
        let mut cfg_on = set_app.config.clone();
        cfg_on.vi_mode = true;
        set_app.handle_dialog_result(dialog::DialogResult::Ok(dialog::Action::SaveSettings(Box::new(cfg_on))));
        assert!(set_app.buffers.iter().all(|b| b.vi_mode == zee_core::ViMode::Normal));
        set_app.buffers[0].vi_mode = zee_core::ViMode::VisualBlock;
        set_app.is_vi_cmd_mode = true;
        let mut cfg_off = set_app.config.clone();
        cfg_off.vi_mode = false;
        set_app.handle_dialog_result(dialog::DialogResult::Ok(dialog::Action::SaveSettings(Box::new(cfg_off))));
        assert!(set_app.buffers.iter().all(|b| b.vi_mode == zee_core::ViMode::Insert));
        assert!(!set_app.is_vi_cmd_mode);

        // 7. CLI with_targets file:line:col scrolls viewport to target line; restore_session keeps clean untitled clean
        let big_file = tmp.join("many.rs");
        let many: String = (1..=200).map(|i| format!("let x{} = {};\n", i, i)).collect();
        std::fs::write(&big_file, &many).unwrap();
        let target = zee_core::cli::FileTarget {
            path: big_file,
            line: Some(150),
            col: Some(1),
        };
        let cli_app = App::with_targets(vec![target]).expect("with_targets");
        assert!(
            cli_app.buffers[0].scroll_row > 0,
            "App::with_targets(file:150:1) must scroll viewport to line 150"
        );

        let mut sess_app = App::new(vec![]).expect("init session");
        let empty_sess = zee_core::session::UpdateSession {
            root_folder: None,
            sidebar_visible: false,
            expanded_folders: vec![],
            files: vec![zee_core::session::SessionEditorState {
                path: None,
                cursor: 0,
                scroll_row: 500,
                is_modified: false,
                unsaved_content: Some(String::new()),
                pinned: false,
            }],
            active_index: 0,
            sidebar_tab: String::new(),
            window_state: None,
            extra_windows: vec![],
        };
        sess_app.restore_session(empty_sess);
        assert!(
            !sess_app.buffers[0].is_modified(),
            "restore_session must keep clean empty untitled tab unmodified"
        );
        assert_eq!(sess_app.buffers[0].scroll_row, 0);

        // 8. render_tabs syncs tab_rects for both modified `[+] ` shift and overflow offset_x = 2
        let mut tab_app = App::new(vec![]).expect("init tabs");
        tab_app.width = 40;
        tab_app.renderer.resize(40, 24);
        tab_app.layout.width = 40;
        tab_app.recompute_layout();
        for _ in 0..5 {
            tab_app.perform_action(Action::New);
        }
        tab_app.buffers[0].insert(0, "dirty");
        let mut out = Vec::new();
        tab_app.render_to_writer(&mut out).unwrap();
        assert!(
            !tab_app.layout.tab_rects.is_empty() && tab_app.layout.tab_rects[0].1 == 2,
            "Overflowing tab bar must shift tab_rects start by offset_x=2"
        );
        assert!(
            tab_app.layout.tab_rects.last().unwrap().2 <= 38,
            "Clipped tabs beyond display_w must not remain in tab_rects"
        );

        // 9. Word-wrap mouse wheel scrolling on a single long wrapped line + gutter click
        let mut wrap_app = App::new(vec![]).expect("init wrap");
        wrap_app.width = 40;
        wrap_app.height = 12;
        wrap_app.renderer.resize(40, 12);
        wrap_app.layout.width = 40;
        wrap_app.layout.height = 12;
        wrap_app.config.word_wrap = true;
        wrap_app.sidebar.visible = false;
        wrap_app.recompute_layout();
        wrap_app.buffers[0].insert(0, &format!("{}\nsecond line", "w".repeat(2000)));
        assert_eq!(wrap_app.buffers[0].scroll_vrow, 0);
        let (_, ey, _, _) = wrap_app.layout.editor_bounds();
        wrap_app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: ey + 1,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(
            wrap_app.buffers[0].scroll_vrow, 1,
            "Word-wrap ScrollDown must advance scroll_vrow on a tall single wrapped line"
        );
        wrap_app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: ey + 1,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(wrap_app.buffers[0].scroll_vrow, 0);

        // 10. Vi read_only guards (diw, ciw, o, O, VisualBlock I/A) & Ctrl+V enters VisualBlock in Vi Normal
        let mut vi_ro = App::new(vec![]).expect("init vi_ro");
        vi_ro.config.vi_mode = true;
        vi_ro.buffers[0].insert(0, "hello world");
        vi_ro.buffers[0].cursor = 0;
        vi_ro.buffers[0].vi_mode = zee_core::ViMode::Normal;
        vi_ro.buffers[0].read_only = true;
        for seq in ["diw", "ciw", "o", "O"] {
            for c in seq.chars() {
                vi_ro.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
            }
            assert_eq!(vi_ro.buffers[0].rope.to_string(), "hello world");
            assert_eq!(vi_ro.buffers[0].vi_mode, zee_core::ViMode::Normal);
        }
        // Ctrl+V in Vi Normal must enter VisualBlock (not Paste)
        vi_ro.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
        assert_eq!(vi_ro.buffers[0].vi_mode, zee_core::ViMode::VisualBlock);
        vi_ro.handle_key(KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT));
        assert_eq!(
            vi_ro.buffers[0].vi_mode,
            zee_core::ViMode::VisualBlock,
            "VisualBlock I on read_only buffer must not switch to Insert mode"
        );

        // 11. Vi `:r <file>` on EOF without trailing newline inserts on a new line below
        let read_src = tmp.join("snippet.txt");
        std::fs::write(&read_src, "inserted line").unwrap();
        let mut r_app = App::new(vec![]).expect("init r_app");
        r_app.config.vi_mode = true;
        r_app.buffers[0].vi_mode = zee_core::ViMode::Normal;
        r_app.buffers[0].insert(0, "last line without nl");
        r_app.buffers[0].cursor = 0;
        r_app.is_vi_cmd_mode = true;
        r_app.vi_cmd = format!(":r {}", read_src.display());
        r_app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            r_app.buffers[0].rope.to_string(),
            "last line without nl\ninserted line",
            ":r at EOF without trailing newline must start on a new line"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_open_folder_shortcuts_ctrl_shift_uppercase_super_alt_and_ctrl_k_chord() {
        let trigger_and_assert = |events: &[KeyEvent], expected: PendingOp, label: &str| {
            let mut app = App::new(vec![]).expect("init app");
            app.focus = Focus::Editor;
            app.current_dialog = None;
            app.pending_op = PendingOp::None;
            for &ev in events {
                app.handle_key(ev);
            }
            assert!(
                app.current_dialog.is_some(),
                "{} must open a dialog",
                label
            );
            assert_eq!(
                app.pending_op, expected,
                "{} must set pending_op to {:?}",
                label, expected
            );
        };

        // 1. Lowercase Ctrl+o opens File dialog (not OpenFolder)
        trigger_and_assert(
            &[KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)],
            PendingOp::Open,
            "Ctrl+o",
        );

        // 2. Ctrl+Shift+o (explicit SHIFT modifier) opens Folder dialog
        trigger_and_assert(
            &[KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)],
            PendingOp::OpenFolder,
            "Ctrl+Shift+o",
        );

        // 3. Ctrl+'O' (uppercase char without SHIFT flag, as sent by some terminals) opens Folder dialog
        trigger_and_assert(
            &[KeyEvent::new(KeyCode::Char('O'), KeyModifiers::CONTROL)],
            PendingOp::OpenFolder,
            "Ctrl+O (uppercase without SHIFT flag)",
        );

        // 4. Cmd+Shift+o and Cmd+'O' (SUPER modifier from Kitty/Ghostty/WezTerm) open Folder dialog
        trigger_and_assert(
            &[KeyEvent::new(KeyCode::Char('o'), KeyModifiers::SUPER | KeyModifiers::SHIFT)],
            PendingOp::OpenFolder,
            "Cmd+Shift+o",
        );
        trigger_and_assert(
            &[KeyEvent::new(KeyCode::Char('O'), KeyModifiers::SUPER)],
            PendingOp::OpenFolder,
            "Cmd+O (uppercase)",
        );

        // 5. Alt+o opens Folder dialog
        trigger_and_assert(
            &[KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT)],
            PendingOp::OpenFolder,
            "Alt+o",
        );

        // 6. Universal Ctrl+K chord (works on macOS Terminal.app / SSH / tmux):
        //    Ctrl+K -> o, Ctrl+K -> Ctrl+O, Ctrl+K -> 'お' (IME), Ctrl+K -> s (SaveAs)
        trigger_and_assert(
            &[
                KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE),
            ],
            PendingOp::OpenFolder,
            "Ctrl+K -> o",
        );
        trigger_and_assert(
            &[
                KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            ],
            PendingOp::OpenFolder,
            "Ctrl+K -> Ctrl+O",
        );
        trigger_and_assert(
            &[
                KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
                KeyEvent::new(KeyCode::Char('お'), KeyModifiers::NONE),
            ],
            PendingOp::OpenFolder,
            "Ctrl+K -> お (IME)",
        );
        trigger_and_assert(
            &[
                KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
                KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
            ],
            PendingOp::SaveAs,
            "Ctrl+K -> s",
        );

        // 7. Ctrl+K followed by Esc cancels chord without opening dialog or mutating buffer
        let mut app = App::new(vec![]).expect("init app");
        app.focus = Focus::Editor;
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert_eq!(app.pending_chord, Some('k'));
        app.render_status();
        let (_, sy, sw, _) = app.layout.status_bounds();
        let status_row: String = (0..sw).map(|x| app.renderer.get_cell(x, sy).ch).collect();
        assert!(
            status_row.contains("[Ctrl+K]"),
            "Status bar should display [Ctrl+K] chord hint while waiting for second key, got: {:?}",
            status_row
        );
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.pending_chord, None);
        assert!(app.current_dialog.is_none());
    }

    #[test]
    fn test_cli_sidebar_defaults_to_current_working_directory() {
        let _config_lock = CONFIG_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp_base = std::env::temp_dir().join(format!(
            "zee_test_cli_sidebar_cwd_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_base);
        let project_dir = temp_base.join("my_project");
        let sub_dir = project_dir.join("src");
        let other_dir = temp_base.join("other_project");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let cfg_dir = temp_base.join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();

        struct Cleanup {
            dir: PathBuf,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                zee_core::Config::set_custom_config_dir(None);
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }
        let _cleanup = Cleanup { dir: temp_base.clone() };
        zee_core::Config::set_custom_config_dir(Some(cfg_dir));

        // 1. No explicit directory arg -> automatically uses launch current_dir
        assert_eq!(
            resolve_initial_sidebar_root(None, Some(project_dir.clone())),
            project_dir
        );

        // 2. Fallback to user_root_dir when current_dir is unavailable or non-existent
        assert_eq!(
            resolve_initial_sidebar_root(None, None),
            zee_core::file_tree::user_root_dir()
        );
        assert_eq!(
            resolve_initial_sidebar_root(None, Some(temp_base.join("does_not_exist"))),
            zee_core::file_tree::user_root_dir()
        );

        // 3. Explicit relative directory args (`.`, `./src`, `..`) resolve cleanly against current_dir
        assert_eq!(
            resolve_initial_sidebar_root(Some(PathBuf::from(".")), Some(project_dir.clone())),
            project_dir
        );
        assert_eq!(
            resolve_initial_sidebar_root(Some(PathBuf::from("./src")), Some(project_dir.clone())),
            sub_dir
        );
        assert_eq!(
            resolve_initial_sidebar_root(Some(PathBuf::from("..")), Some(sub_dir.clone())),
            project_dir
        );

        // 4. Explicit absolute directory arg takes priority over current_dir
        assert_eq!(
            resolve_initial_sidebar_root(Some(other_dir.clone()), Some(project_dir.clone())),
            other_dir
        );

        // 5. End-to-end App startup with no args, `.` arg, and explicit dir arg
        let cwd = std::env::current_dir().expect("current_dir must be available");
        let mut app = App::new(vec![]).expect("Failed to init App");
        assert_eq!(app.sidebar.file_tree.root_path, cwd);
        assert_eq!(
            app.sidebar.file_tree.root_node.name,
            cwd.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| cwd.to_string_lossy().to_string())
        );

        // Revealing the hidden-at-startup sidebar via ToggleFiles must populate the cwd tree
        assert!(!app.sidebar.visible);
        app.perform_action(Action::ToggleFiles);
        assert!(app.sidebar.visible);
        assert!(
            app.sidebar.file_tree.is_populated,
            "ToggleFiles must populate lazy FileTree when revealing sidebar"
        );
        assert!(
            app.sidebar.flatten_files().len() > 1,
            "Populated cwd tree must include children of the current working directory"
        );

        let dot_app = App::new(vec![PathBuf::from(".")]).expect("Failed to init App with '.'");
        assert_eq!(dot_app.sidebar.file_tree.root_path, cwd);
        assert_ne!(dot_app.sidebar.file_tree.root_node.name, ".");

        let dir_app = App::new(vec![other_dir.clone()]).expect("Failed to init App with explicit dir");
        assert_eq!(dir_app.sidebar.file_tree.root_path, other_dir);
    }
}




