use gpui::*;
use gpui::prelude::FluentBuilder;
use crate::workspace::Workspace;
use zee_core::syntax::TokenType;
use zee_core::theme::Theme;
use crate::widgets::{led_color_to_gpui, mono_font_family, with_alpha};

const TEXT_AREA_LEFT_PADDING: Pixels = px(6.0);

#[derive(Clone, Copy, Debug)]
struct ScrollbarDrag {
    thumb_grab_offset: Pixels,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DragSelectionMode {
    Char,
    Word(std::ops::Range<usize>),
    Line(std::ops::Range<usize>),
}

pub struct EditorView {
    pub workspace: Entity<Workspace>,
    pub focus_handle: FocusHandle,
    last_click_at: Option<std::time::Instant>,
    click_count: usize,
    drag_selection_mode: DragSelectionMode,
    preedit_text: Option<String>,
    preedit_range: Option<std::ops::Range<usize>>,
    pending_d: bool,
    pending_y: bool,
    pending_c: bool,
    pending_g: bool,
    pending_r: bool,
    pending_f: bool,
    pending_capital_f: bool,
    pending_t: bool,
    pending_capital_t: bool,
    pending_indent: bool,
    pending_unindent: bool,
    pending_m: bool,
    pending_single_quote: bool,
    pending_backtick: bool,
    ignore_next_text_input: bool,
    pub last_wrap_cols: usize,
    pub last_wrap_width_px: f32,
    pub font_family: SharedString,
    pub ascii_width_px: f32,
    pub cjk_width_px: f32,
    last_font_config: (Option<String>, f32),
    pub is_mouse_down: bool,
    scrollbar_drag: Option<ScrollbarDrag>,
    pub last_bounds: Option<Bounds<Pixels>>,
    count: usize,
    pending_op_count: usize,
    pub is_ime_active: bool,
}

impl EditorView {
    pub fn new(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        cx.observe(&workspace, |_, _, cx| {
            cx.notify();
        }).detach();

        let editor_view_weak = cx.entity().downgrade();
        let bg_executor = cx.background_executor().clone();
        cx.spawn(move |_, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let mut prev = false;
                let mut first = true;
                loop {
                    if !first {
                        smol::Timer::after(std::time::Duration::from_millis(200)).await;
                    }
                    first = false;
                    if editor_view_weak.upgrade().is_none() {
                        break;
                    }
                    let current = bg_executor.spawn(async { zee_core::is_cjk_ime_active() }).await;
                    if current != prev {
                        prev = current;
                        if editor_view_weak
                            .update(&mut cx.clone(), |this, cx| {
                                this.is_ime_active = current;
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        }).detach();
        
        let config = workspace.read(cx).config.clone();
        let font_size = config.font_size;
        let (font_family, ascii_width, cjk_width) = Self::measure_editor_font_metrics(
            config.font_family.as_deref(),
            font_size,
            cx,
        );
        workspace.update(cx, |w, _| {
            w.sync_font_metrics(ascii_width, cjk_width);
        });

        Self {
            workspace,
            font_family,
            focus_handle: cx.focus_handle(),
            last_click_at: None,
            click_count: 0,
            drag_selection_mode: DragSelectionMode::Char,
            preedit_text: None,
            preedit_range: None,
            pending_d: false,
            pending_y: false,
            pending_c: false,
            pending_g: false,
            pending_r: false,
            pending_f: false,
            pending_capital_f: false,
            pending_t: false,
            pending_capital_t: false,
            pending_indent: false,
            pending_unindent: false,
            pending_m: false,
            pending_single_quote: false,
            pending_backtick: false,
            ignore_next_text_input: false,
            last_wrap_cols: 80,
            last_wrap_width_px: 800.0,
            ascii_width_px: ascii_width,
            cjk_width_px: cjk_width,
            last_font_config: (config.font_family.clone(), font_size),
            is_mouse_down: false,
            is_ime_active: false,
            scrollbar_drag: None,
            last_bounds: None,
            count: 0,
            pending_op_count: 0,
        }
    }

    fn measure_editor_font_metrics(
        configured_family: Option<&str>,
        font_size_val: f32,
        cx: &App,
    ) -> (SharedString, f32, f32) {
        let font_size = px(font_size_val);

        #[cfg(target_os = "windows")]
        let font_family = {
            let all_fonts = cx.text_system().all_font_names();
            resolve_editor_font_family(configured_family, &all_fonts)
        };

        #[cfg(not(target_os = "windows"))]
        let font_family: SharedString = match configured_family {
            Some(f) if !f.is_empty() => SharedString::from(f.to_string()),
            _ => SharedString::from(mono_font_family()),
        };

        let font = gpui::font(font_family.clone());
        let font_id = cx.text_system().resolve_font(&font);
        let ascii_width = {
            let w = cx.text_system().layout_width(font_id, font_size, 'x') / px(1.0);
            if w > 1.0 {
                w
            } else {
                cx.text_system()
                    .advance(font_id, font_size, 'x')
                    .ok()
                    .map(|s| s.width / px(1.0))
                    .unwrap_or_else(|| {
                        if cfg!(target_os = "macos") {
                            font_size_val * 0.602
                        } else {
                            font_size_val * 0.6
                        }
                    })
            }
        };
        let measured_cjk = {
            let w = cx.text_system().layout_width(font_id, font_size, 'あ') / px(1.0);
            if w > 1.0 {
                Some(w)
            } else {
                cx.text_system()
                    .advance(font_id, font_size, 'あ')
                    .ok()
                    .map(|s| s.width / px(1.0))
            }
        };
        let cjk_width = resolve_cjk_width(measured_cjk, ascii_width);
        (font_family, ascii_width, cjk_width)
    }

    pub(crate) fn token_color_for_theme(token_type: TokenType, theme: &Theme) -> Rgba {
        let color = match token_type {
            TokenType::Keyword => theme.syntax.keyword,
            TokenType::TypeName => theme.syntax.type_name,
            TokenType::Function => theme.syntax.function,
            TokenType::String => theme.syntax.string,
            TokenType::Number => theme.syntax.number,
            TokenType::Comment => theme.syntax.comment,
            TokenType::Operator => theme.syntax.operator,
            TokenType::Punctuation => theme.syntax.punctuation,
            TokenType::Constant => theme.syntax.constant,
            TokenType::Attribute => theme.syntax.attribute,
            TokenType::Error => theme.syntax.error,
            TokenType::Heading1 => theme.syntax.heading1.or(theme.syntax.type_name).or(theme.syntax.keyword),
            TokenType::Heading2 => theme.syntax.heading2.or(theme.syntax.keyword),
            TokenType::Heading3 => theme.syntax.heading3.or(theme.syntax.operator),
            TokenType::Heading4 => theme.syntax.heading4.or(theme.syntax.constant),
            TokenType::Heading5 => theme.syntax.heading5.or(theme.syntax.string),
            TokenType::Heading6 => theme.syntax.heading6.or(theme.syntax.comment),
            TokenType::InlineCode => theme.syntax.inline_code.or(theme.syntax.string),
            TokenType::CodeBlock => theme.syntax.code_block.or(theme.syntax.keyword),
            TokenType::Bold => theme.syntax.bold,
            TokenType::Link => theme.syntax.link.or(theme.syntax.function),
            TokenType::ListMarker => theme.syntax.list_marker.or(theme.syntax.comment),
        };
        led_color_to_gpui(color.unwrap_or(theme.editor.foreground))
    }

    fn execute_ex_command(cmd_raw: &str, workspace: &Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) {
        let vp = window.viewport_size();
        workspace.update(cx, |w, _| {
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
        });
        let ex_cmd = zee_core::parse_ex_command(cmd_raw);
        match ex_cmd {
            zee_core::ExCommand::Write { path, force } => {
                workspace.update(cx, |w, cx| {
                    let res = if let Some(ref p) = path {
                        w.save_as_active_editor(p)
                    } else {
                        if let Some(ed) = w.active_editor() {
                            if ed.path.is_none() {
                                w.vi_message = Some(("E32: No file name".into(), true));
                                cx.notify();
                                return;
                            }
                            if ed.read_only && !force {
                                w.vi_message = Some(("E45: 'readonly' option is set (add ! to override)".into(), true));
                                cx.notify();
                                return;
                            }
                        }
                        w.save_active_editor()
                    };
                    match res {
                        Ok(()) => {
                            let name = path.as_deref().unwrap_or_else(|| {
                                w.active_editor()
                                    .and_then(|e| e.path.as_ref())
                                    .and_then(|p| p.file_name())
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("file")
                            });
                            w.vi_message = Some((format!("\"{}\" written", name), false));
                        }
                        Err(e) => {
                            w.vi_message = Some((format!("E212: Can't open file for writing: {}", e), true));
                        }
                    }
                    cx.notify();
                });
            }
            zee_core::ExCommand::Quit { force } => {
                let is_modified = workspace.read(cx).active_editor().map(|e| e.is_modified()).unwrap_or(false);
                if is_modified && !force {
                    workspace.update(cx, |w, cx| {
                        w.vi_message = Some(("E37: No write since last change (add ! to override)".into(), true));
                        cx.notify();
                    });
                } else if force {
                    workspace.update(cx, |w, cx| {
                        w.close_active_editor();
                        w.update_outline();
                        cx.notify();
                    });
                } else {
                    window.dispatch_action(Box::new(crate::app::CloseTab {}), cx);
                }
            }
            zee_core::ExCommand::WriteQuit { path, force } => {
                let mut write_ok = false;
                workspace.update(cx, |w, cx| {
                    let res = if let Some(ref p) = path {
                        w.save_as_active_editor(p)
                    } else {
                        if let Some(ed) = w.active_editor() {
                            if ed.path.is_none() {
                                w.vi_message = Some(("E32: No file name".into(), true));
                                cx.notify();
                                return;
                            }
                            if ed.read_only && !force {
                                w.vi_message = Some(("E45: 'readonly' option is set (add ! to override)".into(), true));
                                cx.notify();
                                return;
                            }
                        }
                        w.save_active_editor()
                    };
                    match res {
                        Ok(()) => {
                            write_ok = true;
                        }
                        Err(e) => {
                            w.vi_message = Some((format!("E212: Can't open file for writing: {}", e), true));
                        }
                    }
                    cx.notify();
                });
                if write_ok {
                    window.dispatch_action(Box::new(crate::app::CloseTab {}), cx);
                }
            }
            zee_core::ExCommand::QuitAll { force } => {
                let any_modified = workspace.read(cx).has_modified_buffers();
                if any_modified && !force {
                    workspace.update(cx, |w, cx| {
                        w.vi_message = Some(("E37: No write since last change (add ! to override)".into(), true));
                        cx.notify();
                    });
                } else if force {
                    workspace.update(cx, |w, cx| {
                        w.editors.clear();
                        w.active_editor_index = 0;
                        cx.notify();
                    });
                    window.dispatch_action(Box::new(crate::app::Quit {}), cx);
                } else {
                    window.dispatch_action(Box::new(crate::app::Quit {}), cx);
                }
            }
            zee_core::ExCommand::WriteQuitAll { force } => {
                let mut all_ok = true;
                workspace.update(cx, |w, cx| {
                    for ed in &mut w.editors {
                        if ed.is_modified() {
                            if ed.read_only && !force {
                                w.vi_message = Some(("E45: 'readonly' option is set (add ! to override)".into(), true));
                                all_ok = false;
                                break;
                            }
                            let trim = w.config.trim_trailing_whitespace;
                            let ensure_nl = w.config.ensure_final_newline;
                            ed.cleanup_on_save(trim, ensure_nl);
                            if let Err(e) = ed.save() {
                                w.vi_message = Some((format!("Error saving: {}", e), true));
                                all_ok = false;
                                break;
                            }
                        }
                    }
                    cx.notify();
                });
                if all_ok {
                    window.dispatch_action(Box::new(crate::app::Quit {}), cx);
                }
            }
            zee_core::ExCommand::Edit { path, force } => {
                if let Some(p) = path {
                    match zee_core::buffer::Editor::from_file(&p) {
                        Ok(ed) => {
                            workspace.update(cx, |w, cx| {
                                w.add_editor(ed);
                                w.update_outline();
                                w.vi_message = Some((format!("\"{}\" opened", p), false));
                                cx.notify();
                            });
                        }
                        Err(e) => {
                            let path_buf = std::path::PathBuf::from(&p);
                            workspace.update(cx, |w, cx| {
                                let i18n = zee_core::i18n::I18n::load(&w.config.language);
                                let (title, message) = zee_core::buffer::format_open_file_error(&e, &path_buf, &i18n);
                                if e.downcast_ref::<zee_core::buffer::BinaryFileError>().is_some() {
                                    w.set_alert(title, message.clone());
                                }
                                w.vi_message = Some((message, true));
                                cx.notify();
                            });
                        }
                    }
                } else if force {
                    workspace.update(cx, |w, cx| {
                        let reloaded = if let Some(ed) = w.active_editor_mut() {
                            match ed.reload_from_disk() {
                                Ok(()) => {
                                    w.vi_message = Some(("Reloaded from disk".into(), false));
                                    true
                                }
                                Err(e) => {
                                    w.vi_message = Some((format!("Failed to reload: {}", e), true));
                                    false
                                }
                            }
                        } else {
                            false
                        };
                        if reloaded {
                            w.update_outline();
                        }
                        cx.notify();
                    });
                }
            }
            zee_core::ExCommand::GoToLine(line_num) => {
                workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let max_line = editor.line_count().saturating_sub(1);
                        let target_line = line_num.saturating_sub(1).min(max_line);
                        editor.cursor = editor.line_col_to_char(target_line, 0);
                        editor.selection = None;
                        editor.selection_anchor = None;
                    }
                    w.ensure_active_editor_cursor_visible(true);
                    w.vi_message = None;
                    cx.notify();
                });
            }
            zee_core::ExCommand::NoHighlight => {
                workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.find_results.clear();
                        editor.current_match_idx = None;
                        editor.search_status = None;
                    }
                    w.vi_message = None;
                    cx.notify();
                });
            }
            zee_core::ExCommand::BufferNext => {
                workspace.update(cx, |w, cx| {
                    w.next_tab();
                    w.vi_message = None;
                    cx.notify();
                });
            }
            zee_core::ExCommand::BufferPrev => {
                workspace.update(cx, |w, cx| {
                    w.prev_tab();
                    w.vi_message = None;
                    cx.notify();
                });
            }
            zee_core::ExCommand::Set { option, value: _ } => {
                workspace.update(cx, |w, cx| {
                    match option.as_str() {
                        "nu" | "number" => {
                            w.config.line_numbers = true;
                            w.vi_message = Some(("number enabled".into(), false));
                        }
                        "nonu" | "nonumber" => {
                            w.config.line_numbers = false;
                            w.vi_message = Some(("number disabled".into(), false));
                        }
                        "wrap" => {
                            w.config.word_wrap = true;
                            w.vi_message = Some(("wrap enabled".into(), false));
                        }
                        "nowrap" => {
                            w.config.word_wrap = false;
                            w.vi_message = Some(("wrap disabled".into(), false));
                        }
                        _ => {
                            w.vi_message = Some((format!("Unknown option: {}", option), true));
                        }
                    }
                    cx.notify();
                });
            }
            zee_core::ExCommand::Substitute { range, pattern, replacement, global, ignore_case } => {
                workspace.update(cx, |w, cx| {
                    match w.vi_substitute_range(range, &pattern, &replacement, global, ignore_case) {
                        Ok(count) => {
                            w.vi_message = Some((format!("{} substitution(s) made", count), false));
                        }
                        Err(e) => {
                            w.vi_message = Some((format!("E486: {}", e), true));
                        }
                    }
                    cx.notify();
                });
            }
            zee_core::ExCommand::Plugin { subcmd, arg, extra } => {
                let mut plugins_changed = false;
                workspace.update(cx, |w, cx| {
                    match subcmd.as_str() {
                        "list" => {
                            let mut names = Vec::new();
                            for p in &w.plugin_manager.lua_plugins {
                                names.push(format!("{} (lua)", p.manifest.name));
                            }
                            if names.is_empty() {
                                w.vi_message = Some(("No plugins installed".to_string(), false));
                            } else {
                                w.vi_message = Some((format!("Installed plugins: {}", names.join(", ")), false));
                            }
                        }
                        "repo" => {
                            let action = arg.as_deref().unwrap_or("list");
                            match action {
                                "list" => {
                                    if w.config.plugin_registries.is_empty() {
                                        w.vi_message = Some(("No repositories configured".to_string(), false));
                                    } else {
                                        w.vi_message = Some((format!("Configured repositories: {}", w.config.plugin_registries.join(", ")), false));
                                    }
                                }
                                "add" => {
                                    if let Some(url) = extra {
                                        let _ = w.config.add_plugin_registry(&url);
                                        w.vi_message = Some((format!("Added plugin repository: {}", url), false));
                                    } else {
                                        w.vi_message = Some(("Usage: :plugin repo add <url>".to_string(), true));
                                    }
                                }
                                "remove" | "rm" => {
                                    if let Some(url) = extra {
                                        match w.config.remove_plugin_registry(&url) {
                                            Ok(true) => {
                                                w.vi_message = Some((format!("Removed plugin repository: {}", url), false));
                                            }
                                            Ok(false) => {
                                                w.vi_message = Some((format!("Repository '{}' not found", url), true));
                                            }
                                            Err(e) => {
                                                w.vi_message = Some((format!("Failed to remove repository: {}", e), true));
                                            }
                                        }
                                    } else {
                                        w.vi_message = Some(("Usage: :plugin repo remove <url>".to_string(), true));
                                    }
                                }
                                _ => {
                                    w.vi_message = Some((format!("Unknown repo command: {}. Available: list, add <url>, remove <url>", action), true));
                                }
                            }
                        }
                        "install" => {
                            if let Some(id) = arg {
                                let registries = w.config.plugin_registries.clone();
                                w.vi_message = Some((format!("Installing plugin '{}'...", id), false));
                                let ws_weak = workspace.downgrade();
                                let bg = cx.background_executor().clone();
                                cx.spawn(move |_, cx: &mut AsyncApp| {
                                    let cx = cx.clone();
                                    async move {
                                        let id_bg = id.clone();
                                        let res = bg
                                            .spawn(async move {
                                                zee_core::plugin::PluginManager::install_from_registry(
                                                    &id_bg,
                                                    None,
                                                    Some(&registries),
                                                )
                                                .map_err(|e| e.to_string())
                                            })
                                            .await;
                                        let _ = cx.update(|cx| {
                                            let mut installed_ok = false;
                                            let _ = ws_weak.update(cx, |w, cx| {
                                                match &res {
                                                    Ok(_) => {
                                                        w.reload_plugins();
                                                        installed_ok = true;
                                                        w.vi_message = Some((format!("Plugin '{}' installed successfully", id), false));
                                                    }
                                                    Err(e) => {
                                                        w.vi_message = Some((format!("Failed to install '{}': {}", id, e), true));
                                                    }
                                                }
                                                cx.notify();
                                            });
                                            if installed_ok {
                                                crate::app::reload_plugins_all_windows(cx);
                                            }
                                        });
                                    }
                                })
                                .detach();
                            } else {
                                w.vi_message = Some(("Usage: :plugin install <id>".to_string(), true));
                            }
                        }
                        "uninstall" => {
                            if let Some(id) = arg {
                                match zee_core::plugin::PluginManager::uninstall_plugin_by_id(&id) {
                                    Ok(true) => {
                                        w.reload_plugins();
                                        plugins_changed = true;
                                        w.vi_message = Some((format!("Plugin '{}' uninstalled successfully", id), false));
                                    }
                                    Ok(false) => {
                                        w.vi_message = Some((format!("Plugin '{}' not found", id), true));
                                    }
                                    Err(e) => {
                                        w.vi_message = Some((format!("Failed to uninstall '{}': {}", id, e), true));
                                    }
                                }
                            } else {
                                w.vi_message = Some(("Usage: :plugin uninstall <id>".to_string(), true));
                            }
                        }
                        "reload" => {
                            w.reload_plugins();
                            plugins_changed = true;
                            w.vi_message = Some(("Plugins reloaded successfully".to_string(), false));
                        }
                        _ => {
                            w.vi_message = Some((format!("Unknown plugin command: {}. Available: list, repo [list|add|remove], install <id>, uninstall <id>, reload", subcmd), true));
                        }
                    }
                    cx.notify();
                });
                if plugins_changed {
                    crate::app::reload_plugins_all_windows(cx);
                }
            }
            zee_core::ExCommand::ReadFile(path_str) => {
                workspace.update(cx, |w, cx| {
                    if w.active_editor().map(|e| e.read_only).unwrap_or(false) {
                        w.vi_message = Some(("E21: Cannot make changes, 'readonly' is set".into(), true));
                        cx.notify();
                        return;
                    }
                    let path = std::path::Path::new(&path_str);
                    match std::fs::read_to_string(path) {
                        Ok(content) => {
                            let did_insert = if let Some(editor) = w.active_editor_mut() {
                                let (line, _) = editor.char_to_line_col(editor.cursor);
                                let insert_pos = if line + 1 < editor.line_count() {
                                    editor.rope.line_to_char(line + 1)
                                } else {
                                    editor.rope.len_chars()
                                };
                                let formatted_content = if !content.ends_with('\n') {
                                    format!("{}\n", content)
                                } else {
                                    content.clone()
                                };
                                editor.insert(insert_pos, &formatted_content);
                                let lines = content.lines().count();
                                let bytes = content.len();
                                w.vi_message = Some((format!("\"{}\" {}L, {}B", path_str, lines, bytes), false));
                                true
                            } else {
                                false
                            };
                            if did_insert {
                                w.ensure_active_editor_cursor_visible(false);
                                w.update_outline();
                            }
                        }
                        Err(e) => {
                            w.vi_message = Some((format!("E484: Can't open file: {}", e), true));
                        }
                    }
                    cx.notify();
                });
            }
            zee_core::ExCommand::ReadCommand(shell_cmd) => {
                let target_editor_id = {
                    let ws = workspace.read(cx);
                    if ws.active_editor().map(|e| e.read_only).unwrap_or(false) {
                        workspace.update(cx, |w, cx| {
                            w.vi_message = Some(("E21: Cannot make changes, 'readonly' is set".into(), true));
                            cx.notify();
                        });
                        return;
                    }
                    match ws.active_editor().map(|e| e.id) {
                        Some(id) => id,
                        None => return,
                    }
                };
                let ws_weak = workspace.downgrade();
                let bg = cx.background_executor().clone();
                let cmd_display = shell_cmd.clone();
                cx.spawn(move |_, cx: &mut AsyncApp| {
                    let cx = cx.clone();
                    async move {
                        let output = bg
                            .spawn(async move {
                                #[cfg(target_os = "windows")]
                                {
                                    use std::os::windows::process::CommandExt;
                                    let mut c = std::process::Command::new("cmd");
                                    c.args(["/C", &shell_cmd]).creation_flags(0x08000000);
                                    c.output().map_err(|e| e.to_string())
                                }
                                #[cfg(not(target_os = "windows"))]
                                {
                                    std::process::Command::new("sh")
                                        .args(["-c", &shell_cmd])
                                        .output()
                                        .map_err(|e| e.to_string())
                                }
                            })
                            .await;
                        let _ = ws_weak.update(&mut cx.clone(), |w, cx| {
                            match output {
                                Ok(out) => {
                                    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                                    let did_insert = if let Some(editor) = w.editors.iter_mut().find(|e| e.id == target_editor_id) {
                                        if editor.read_only {
                                            w.vi_message = Some(("E21: Cannot make changes, 'readonly' is set".into(), true));
                                            false
                                        } else {
                                            let (line, _) = editor.char_to_line_col(editor.cursor);
                                            let insert_pos = if line + 1 < editor.line_count() {
                                                editor.rope.line_to_char(line + 1)
                                            } else {
                                                editor.rope.len_chars()
                                            };
                                            let formatted = if !stdout.ends_with('\n') && !stdout.is_empty() {
                                                format!("{}\n", stdout)
                                            } else {
                                                stdout.clone()
                                            };
                                            let lines = formatted.lines().count();
                                            editor.insert(insert_pos, &formatted);
                                            w.vi_message = Some((format!("!{} ({} lines)", cmd_display, lines), false));
                                            true
                                        }
                                    } else {
                                        false
                                    };
                                    if did_insert {
                                        w.ensure_active_editor_cursor_visible(false);
                                        w.update_outline();
                                    }
                                }
                                Err(e) => {
                                    w.vi_message = Some((format!("E485: Command error: {}", e), true));
                                }
                            }
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            zee_core::ExCommand::Shell(shell_cmd) => {
                let ws_weak = workspace.downgrade();
                let bg = cx.background_executor().clone();
                let cmd_display = shell_cmd.clone();
                cx.spawn(move |_, cx: &mut AsyncApp| {
                    let cx = cx.clone();
                    async move {
                        let output = bg
                            .spawn(async move {
                                #[cfg(target_os = "windows")]
                                {
                                    use std::os::windows::process::CommandExt;
                                    let mut c = std::process::Command::new("cmd");
                                    c.args(["/C", &shell_cmd]).creation_flags(0x08000000);
                                    c.output().map_err(|e| e.to_string())
                                }
                                #[cfg(not(target_os = "windows"))]
                                {
                                    std::process::Command::new("sh")
                                        .args(["-c", &shell_cmd])
                                        .output()
                                        .map_err(|e| e.to_string())
                                }
                            })
                            .await;
                        let _ = ws_weak.update(&mut cx.clone(), |w, cx| {
                            match output {
                                Ok(out) => {
                                    let stdout = String::from_utf8_lossy(&out.stdout);
                                    let stderr = String::from_utf8_lossy(&out.stderr);
                                    let first_line = stdout.lines().next().or_else(|| stderr.lines().next()).unwrap_or("done");
                                    let is_err = !out.status.success();
                                    w.vi_message = Some((format!("!{}: {}", cmd_display, first_line), is_err));
                                }
                                Err(e) => {
                                    w.vi_message = Some((format!("E485: Command execution failed: {}", e), true));
                                }
                            }
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            zee_core::ExCommand::Global { pattern, invert, action } => {
                workspace.update(cx, |w, cx| {
                    if action == "d" {
                        let mut deleted = false;
                        if let Some(editor) = w.active_editor_mut() {
                            match editor.global_delete(&pattern, invert) {
                                Ok(deleted_count) => {
                                    w.vi_message = Some((format!("{} fewer lines", deleted_count), false));
                                    deleted = true;
                                }
                                Err(e) => {
                                    w.vi_message = Some((format!("E486: Pattern error: {}", e), true));
                                }
                            }
                        }
                        if deleted {
                            w.ensure_active_editor_cursor_visible(true);
                        }
                    } else {
                        w.vi_message = Some((format!("E476: Invalid command: {}", action), true));
                    }
                    cx.notify();
                });
            }
            zee_core::ExCommand::Empty => {
                workspace.update(cx, |w, cx| {
                    w.vi_message = None;
                    cx.notify();
                });
            }
            zee_core::ExCommand::Unknown(cmd) => {
                workspace.update(cx, |w, cx| {
                    w.vi_message = Some((format!("E492: Not an editor command: :{}", cmd), true));
                    cx.notify();
                });
            }
        }
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.read(cx).modal_open {
            return;
        }
        let vp = window.viewport_size();
        let ascii_w = self.ascii_width_px;
        let cjk_w = self.cjk_width_px;
        self.workspace.update(cx, |w, _| {
            w.sync_font_metrics(ascii_w, cjk_w);
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
        });
        let raw_key = &event.keystroke.key;
        let shift = event.keystroke.modifiers.shift;
        let control = event.keystroke.modifiers.control;
        let cmd = event.keystroke.modifiers.platform;
        let _alt = event.keystroke.modifiers.alt;

        self.ignore_next_text_input = false;

        let vi_mode_enabled = self.workspace.read(cx).config.vi_mode;
        let current_vi_mode = self.workspace.read(cx).active_editor().map(|e| e.vi_mode);

        let in_vi_cmd = vi_mode_enabled && self.workspace.read(cx).vi_cmd.is_some();
        let effective_vi_mode = if vi_mode_enabled { current_vi_mode } else { None };
        let normalized_key = zee_core::resolve_key_stroke(raw_key, shift, effective_vi_mode, in_vi_cmd);
        let key = &normalized_key;

        // In vi mode (Normal or Visual), detect colon to enter command line
        // unless a character-argument operator (`r`, `f`, `F`, `t`, `T`, `m`, `'`, `` ` ``) is waiting for `:` as its char argument.
        let expecting_char_arg = self.pending_r
            || self.pending_f
            || self.pending_capital_f
            || self.pending_t
            || self.pending_capital_t
            || self.pending_m
            || self.pending_single_quote
            || self.pending_backtick;
        let is_colon_trigger = key == ":" || (raw_key == ";" && shift) || raw_key == ":" || key == "：";
        if vi_mode_enabled
            && !expecting_char_arg
            && current_vi_mode != Some(zee_core::ViMode::Insert)
            && self.workspace.read(cx).vi_cmd.is_none()
            && is_colon_trigger
            && !control
            && !cmd
        {
            self.ignore_next_text_input = true;
            self.workspace.update(cx, |w, cx| {
                w.vi_cmd = Some(":".into());
                w.vi_message = None;
                cx.notify();
            });
            return;
        }

        if vi_mode_enabled {
            if self.workspace.read(cx).vi_cmd.is_some() {
                match key.as_str() {
                    "escape" => {
                        self.preedit_text = None;
                        self.preedit_range = None;
                        self.workspace.update(cx, |w, cx| {
                            w.vi_cmd = None;
                            w.vi_cmd_preedit = None;
                            cx.notify();
                        });
                        return;
                    }
                    "enter" => {
                        self.preedit_text = None;
                        self.preedit_range = None;
                        let cmd_opt = self.workspace.read(cx).vi_cmd.clone();
                        self.workspace.update(cx, |w, cx| {
                            w.vi_cmd = None;
                            w.vi_cmd_preedit = None;
                            cx.notify();
                        });
                        if let Some(cmd_raw) = cmd_opt {
                            Self::execute_ex_command(&cmd_raw, &self.workspace, window, cx);
                        }
                        return;
                    }
                    "backspace" => {
                        self.preedit_text = None;
                        self.preedit_range = None;
                        self.workspace.update(cx, |w, cx| {
                            w.vi_cmd_preedit = None;
                            if let Some(cmd) = &mut w.vi_cmd {
                                if cmd.chars().count() > 1 {
                                    cmd.pop();
                                } else {
                                    w.vi_cmd = None;
                                }
                            }
                            cx.notify();
                        });
                        return;
                    }
                    _ => {
                        if !control && !cmd {
                            let char_to_add = if key.as_str() == "space" {
                                " ".to_string()
                            } else if key.chars().count() == 1 {
                                let norm = zee_core::normalize_vi_char(key.chars().next().unwrap());
                                if shift && norm.is_ascii_lowercase() {
                                    norm.to_ascii_uppercase().to_string()
                                } else {
                                    norm.to_string()
                                }
                            } else {
                                "".to_string()
                            };
                            if !char_to_add.is_empty() {
                                self.ignore_next_text_input = true;
                                self.workspace.update(cx, |w, cx| {
                                    w.vi_cmd_preedit = None;
                                    if let Some(cmd) = &mut w.vi_cmd {
                                        cmd.push_str(&char_to_add);
                                    }
                                    cx.notify();
                                });
                                return;
                            }
                        }
                        return;
                    }
                }
            }


            // Handle Ctrl+V / Cmd+V in Normal/Visual mode for Visual Block
            if (control || cmd) && key.as_str() == "v" {
                if let Some(vi_mode) = current_vi_mode {
                    if vi_mode != zee_core::ViMode::Insert {
                        self.workspace.update(cx, |w, cx| {
                            if let Some(editor) = w.active_editor_mut() {
                                if editor.vi_mode == zee_core::ViMode::VisualBlock {
                                    editor.vi_mode = zee_core::ViMode::Normal;
                                    editor.selection = None;
                                    editor.selection_anchor = None;
                                } else {
                                    editor.vi_mode = zee_core::ViMode::VisualBlock;
                                    editor.ensure_selection();
                                }
                            }
                            cx.notify();
                        });
                        return;
                    }
                }
            }

            // Vi mode Ctrl shortcuts: Ctrl+r (Redo), Ctrl+d, Ctrl+u, Ctrl+f, Ctrl+b
            if control && !cmd {
                if let Some(vi_mode) = current_vi_mode {
                    if vi_mode != zee_core::ViMode::Insert {
                        let is_visual = vi_mode != zee_core::ViMode::Normal;
                        match key.as_str() {
                            "r" => {
                                self.workspace.update(cx, |w, cx| {
                                    let did_redo = if let Some(editor) = w.active_editor_mut() {
                                        editor.redo().is_some()
                                    } else {
                                        false
                                    };
                                    if did_redo {
                                        w.ensure_active_editor_cursor_visible(false);
                                        w.update_outline();
                                    }
                                    cx.notify();
                                });
                                return;
                            }
                            "d" => {
                                let max_w = self.last_wrap_width_px;
                                let ascii_w = self.ascii_width_px;
                                let cjk_w = self.cjk_width_px;
                                self.workspace.update(cx, |w, cx| {
                                    let word_wrap = w.config.word_wrap;
                                    let tab_size = w.config.tab_size;
                                    if let Some(editor) = w.active_editor_mut() {
                                        for _ in 0..10 {
                                            if word_wrap {
                                                editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, is_visual);
                                            } else {
                                                editor.move_cursor_down(is_visual);
                                            }
                                        }
                                    }
                                    w.ensure_active_editor_cursor_visible(false);
                                    cx.notify();
                                });
                                return;
                            }
                            "u" => {
                                let max_w = self.last_wrap_width_px;
                                let ascii_w = self.ascii_width_px;
                                let cjk_w = self.cjk_width_px;
                                self.workspace.update(cx, |w, cx| {
                                    let word_wrap = w.config.word_wrap;
                                    let tab_size = w.config.tab_size;
                                    if let Some(editor) = w.active_editor_mut() {
                                        for _ in 0..10 {
                                            if word_wrap {
                                                editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, is_visual);
                                            } else {
                                                editor.move_cursor_up(is_visual);
                                            }
                                        }
                                    }
                                    w.ensure_active_editor_cursor_visible(false);
                                    cx.notify();
                                });
                                return;
                            }
                            "f" => {
                                let max_w = self.last_wrap_width_px;
                                let ascii_w = self.ascii_width_px;
                                let cjk_w = self.cjk_width_px;
                                self.workspace.update(cx, |w, cx| {
                                    let word_wrap = w.config.word_wrap;
                                    let tab_size = w.config.tab_size;
                                    if let Some(editor) = w.active_editor_mut() {
                                        for _ in 0..20 {
                                            if word_wrap {
                                                editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, is_visual);
                                            } else {
                                                editor.move_cursor_down(is_visual);
                                            }
                                        }
                                    }
                                    w.ensure_active_editor_cursor_visible(false);
                                    cx.notify();
                                });
                                return;
                            }
                            "b" => {
                                let max_w = self.last_wrap_width_px;
                                let ascii_w = self.ascii_width_px;
                                let cjk_w = self.cjk_width_px;
                                self.workspace.update(cx, |w, cx| {
                                    let word_wrap = w.config.word_wrap;
                                    let tab_size = w.config.tab_size;
                                    if let Some(editor) = w.active_editor_mut() {
                                        for _ in 0..20 {
                                            if word_wrap {
                                                editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, is_visual);
                                            } else {
                                                editor.move_cursor_up(is_visual);
                                            }
                                        }
                                    }
                                    w.ensure_active_editor_cursor_visible(false);
                                    cx.notify();
                                });
                                return;
                            }
                            "e" => {
                                let max_w = self.last_wrap_width_px;
                                let ascii_w = self.ascii_width_px;
                                let cjk_w = self.cjk_width_px;
                                self.workspace.update(cx, |w, cx| {
                                    let word_wrap = w.config.word_wrap;
                                    let tab_size = w.config.tab_size;
                                    if let Some(editor) = w.active_editor_mut() {
                                        let max_scroll = editor.line_count().saturating_sub(1);
                                        if editor.scroll_row < max_scroll {
                                            editor.scroll_row += 1;
                                            let (line, _) = editor.char_to_line_col(editor.cursor);
                                            if line < editor.scroll_row {
                                                if word_wrap {
                                                    editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, is_visual);
                                                } else {
                                                    editor.move_cursor_down(is_visual);
                                                }
                                            }
                                        }
                                    }
                                    w.ensure_active_editor_cursor_visible(false);
                                    cx.notify();
                                });
                                return;
                            }
                            "y" => {
                                let max_w = self.last_wrap_width_px;
                                let ascii_w = self.ascii_width_px;
                                let cjk_w = self.cjk_width_px;
                                self.workspace.update(cx, |w, cx| {
                                    let word_wrap = w.config.word_wrap;
                                    let tab_size = w.config.tab_size;
                                    let visible_lines = w.viewport_metrics.visible_lines;
                                    if let Some(editor) = w.active_editor_mut() {
                                        if editor.scroll_row > 0 {
                                            editor.scroll_row -= 1;
                                            let (line, _) = editor.char_to_line_col(editor.cursor);
                                            if line >= editor.scroll_row + visible_lines {
                                                if word_wrap {
                                                    editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, is_visual);
                                                } else {
                                                    editor.move_cursor_up(is_visual);
                                                }
                                            }
                                        }
                                    }
                                    w.ensure_active_editor_cursor_visible(false);
                                    cx.notify();
                                });
                                return;
                            }
                            _ => {}
                        }
                    }
                }
            }

            // Vi Insert mode: handle Ctrl+[ (Escape alias) before the general Ctrl/Cmd early return.
            if control
                && !cmd
                && key.as_str() == "["
                && current_vi_mode == Some(zee_core::ViMode::Insert)
            {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.vi_mode = zee_core::ViMode::Normal;
                        editor.selection = None;
                        editor.selection_anchor = None;
                    }
                    cx.notify();
                });
                self.preedit_text = None;
                self.preedit_range = None;
                return;
            }

            // If other Cmd/Ctrl is pressed, key combinations are handled as shortcuts/actions
            if control || cmd {
                return;
            }

            if let Some(vi_mode) = current_vi_mode {
                match vi_mode {
                    zee_core::ViMode::Normal => {
                        self.handle_vi_normal_key(key, shift, window, cx);
                        self.workspace.update(cx, |w, cx| {
                            w.ensure_active_editor_cursor_visible(false);
                            cx.notify();
                        });
                        return;
                    }
                    zee_core::ViMode::Visual | zee_core::ViMode::VisualLine | zee_core::ViMode::VisualBlock => {
                        self.handle_vi_visual_key(key, cx);
                        self.workspace.update(cx, |w, cx| {
                            w.ensure_active_editor_cursor_visible(false);
                            cx.notify();
                        });
                        return;
                    }
                    zee_core::ViMode::Insert => {
                        if (control && !cmd && key.as_str() == "[") || key.as_str() == "escape" {
                            self.workspace.update(cx, |w, cx| {
                                if let Some(editor) = w.active_editor_mut() {
                                    editor.vi_mode = zee_core::ViMode::Normal;
                                    editor.selection = None;
                                    editor.selection_anchor = None;
                                }
                                cx.notify();
                            });
                            self.preedit_text = None;
                            self.preedit_range = None;
                            return;
                        }
                    }
                }
            }
        } else {
            // If Cmd/Ctrl is pressed, key combinations are handled as shortcuts/actions
            if control || cmd {
                return;
            }
        }

        self.workspace.update(cx, |w, cx| {
            let expand_tab = w.config.expand_tab;
            let tab_size = w.config.tab_size;
            let word_wrap = w.config.word_wrap;
            let max_w = self.last_wrap_width_px;
            let ascii_w = self.ascii_width_px;
            let cjk_w = self.cjk_width_px;
            let vi_mode_enabled = w.config.vi_mode;
            let auto_close = w.config.auto_close_brackets;
            let editor = match w.active_editor_mut() {
                Some(e) => e,
                None => return,
            };
            match key.as_str() {
                "up" => {
                    if word_wrap {
                        editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, shift);
                    } else {
                        editor.move_cursor_up(shift);
                    }
                }
                "down" => {
                    if word_wrap {
                        editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, shift);
                    } else {
                        editor.move_cursor_down(shift);
                    }
                }
                "left" => editor.move_cursor_left(shift),
                "right" => editor.move_cursor_right(shift),
                "home" => editor.move_cursor_home(shift),
                "end" => editor.move_cursor_end(shift),
                "pageup" | "page_up" | "page-up" => {
                    for _ in 0..20 {
                        if word_wrap {
                            editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, shift);
                        } else {
                            editor.move_cursor_up(shift);
                        }
                    }
                }
                "pagedown" | "page_down" | "page-down" => {
                    for _ in 0..20 {
                        if word_wrap {
                            editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, shift);
                        } else {
                            editor.move_cursor_down(shift);
                        }
                    }
                }
                "tab" => {
                    if shift {
                        editor.unindent_selection_or_line(tab_size);
                    } else if editor.has_multiline_selection() {
                        editor.indent_selection_or_line(expand_tab, tab_size);
                    } else {
                        let text = if expand_tab {
                            " ".repeat(tab_size)
                        } else {
                            "\t".to_string()
                        };
                        if let Some(range) = editor.selection.clone() {
                            editor.with_undo_group(|ed| {
                                ed.delete(range);
                                ed.insert(ed.cursor, &text);
                            });
                        } else {
                            editor.insert_typed(editor.cursor, &text);
                        }
                    }
                }
                "backspace" => {
                    if editor.vi_mode == zee_core::ViMode::VisualBlock {
                        editor.delete_visual_block();
                        editor.vi_mode = if vi_mode_enabled { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                    } else {
                        editor.backspace_with_auto_close(auto_close);
                    }
                }
                "delete" => {
                    if editor.vi_mode == zee_core::ViMode::VisualBlock {
                        editor.delete_visual_block();
                        editor.vi_mode = if vi_mode_enabled { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                    } else {
                        editor.delete_forward_typed();
                    }
                }
                "enter" => {
                    editor.insert_newline_with_auto_indent(tab_size, expand_tab);
                }
                "escape" => {
                    editor.selection = None;
                    editor.selection_anchor = None;
                }
                _ => {}
            }
            w.ensure_active_editor_cursor_visible(false);
            cx.notify();
        });

        if key == "escape" {
            self.preedit_text = None;
            self.preedit_range = None;
            window.dispatch_action(Box::new(crate::app::CloseFind {}), cx);
        }
    }

    fn handle_vi_normal_key(&mut self, key: &str, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pending_r && !self.pending_f && !self.pending_capital_f && !self.pending_t && !self.pending_capital_t
            && !self.pending_m && !self.pending_single_quote && !self.pending_backtick && !self.pending_indent && !self.pending_unindent
            && !self.pending_g
        {
            if (self.count == 0 && matches!(key, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
                || (self.count > 0 && matches!(key, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
            {
                if let Ok(digit) = key.parse::<usize>() {
                    self.count = self.count.saturating_mul(10).saturating_add(digit).min(1_000_000);
                    return;
                }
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
        if key != "g" {
            self.pending_g = false;
        }

        if self.pending_r {
            if key != "escape" && key.chars().count() == 1 {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if !editor.read_only && editor.cursor < editor.rope.len_chars() {
                            let (line, col) = editor.char_to_line_col(editor.cursor);
                            let max_col = editor.get_line_max_col(line);
                            if col < max_col {
                                let pos = editor.cursor;
                                editor.with_undo_group(|ed| {
                                    ed.delete(pos..pos + 1);
                                    ed.insert(pos, key);
                                });
                                editor.cursor = pos;
                            }
                        }
                    }
                    cx.notify();
                });
            }
            self.pending_r = false;
            return;
        }

        if self.pending_f || self.pending_capital_f || self.pending_t || self.pending_capital_t {
            let forward = self.pending_f || self.pending_t;
            let till = self.pending_t || self.pending_capital_t;
            self.pending_f = false;
            self.pending_capital_f = false;
            self.pending_t = false;
            self.pending_capital_t = false;

            if key != "escape" && key.chars().count() == 1 {
                let target_ch = key.chars().next().unwrap();
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(pos) = editor.find_and_record_inline_char(target_ch, forward, till) {
                            editor.cursor = pos;
                            editor.selection = None;
                            editor.selection_anchor = None;
                        }
                    }
                    cx.notify();
                });
            }
            return;
        }

        if self.pending_m {
            self.pending_m = false;
            if key != "escape" && key.chars().count() == 1 {
                let m = key.chars().next().unwrap();
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.set_mark(m);
                    }
                    cx.notify();
                });
            }
            return;
        }

        if self.pending_single_quote || self.pending_backtick {
            let line_only = self.pending_single_quote;
            self.pending_single_quote = false;
            self.pending_backtick = false;
            if key != "escape" && key.chars().count() == 1 {
                let m = key.chars().next().unwrap();
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.jump_to_mark(m, line_only, false);
                    }
                    cx.notify();
                });
            }
            return;
        }

        if self.pending_indent {
            self.pending_indent = false;
            if key == ">" {
                self.workspace.update(cx, |w, cx| {
                    let expand_tab = w.config.expand_tab;
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        let (line, _) = editor.char_to_line_col(editor.cursor);
                        editor.indent_line(line, expand_tab, tab_size);
                    }
                    cx.notify();
                });
            }
            return;
        }

        if self.pending_unindent {
            self.pending_unindent = false;
            if key == "<" {
                self.workspace.update(cx, |w, cx| {
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        let (line, _) = editor.char_to_line_col(editor.cursor);
                        editor.unindent_line(line, tab_size);
                    }
                    cx.notify();
                });
            }
            return;
        }

        if self.pending_d {
            let mut text_to_copy = None;
            let mut handled = true;

            self.workspace.update(cx, |w, cx| {
                let mut did_edit = false;
                if let Some(editor) = w.active_editor_mut() {
                    if editor.read_only {
                        cx.notify();
                        return;
                    }
                    let start_pos = editor.cursor;
                    let target_pos = match key {
                        "d" => {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            let line_start = editor.rope.line_to_char(line);
                            let target_end_line = line.saturating_add(repeat).min(editor.rope.len_lines());
                            let next_line_start = if target_end_line < editor.rope.len_lines() {
                                editor.rope.line_to_char(target_end_line)
                            } else {
                                editor.rope.len_chars()
                            };
                            let range = line_start..next_line_start;
                            if !range.is_empty() {
                                text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                                editor.delete(range);
                                did_edit = true;
                                editor.cursor = line_start.min(editor.rope.len_chars());
                                let (new_line, _) = editor.char_to_line_col(editor.cursor);
                                let max_col = editor.get_line_max_col(new_line);
                                let col = editor.cursor - editor.rope.line_to_char(new_line);
                                if col > max_col {
                                    editor.cursor = editor.line_col_to_char(new_line, max_col);
                                }
                                editor.selection = None;
                                editor.selection_anchor = None;
                            }
                            None
                        }
                        "w" => {
                            editor.move_word_forward(false);
                            Some(editor.cursor)
                        }
                        "e" => {
                            editor.move_word_end(false);
                            Some((editor.cursor + 1).min(editor.rope.len_chars()))
                        }
                        "b" => {
                            editor.move_word_backward(false);
                            Some(editor.cursor)
                        }
                        "$" => {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            let line_end = editor.line_col_to_char(line, editor.get_line_max_col(line));
                            Some(line_end)
                        }
                        "W" => {
                            editor.move_bigword_forward(false);
                            Some(editor.cursor)
                        }
                        "E" => {
                            editor.move_bigword_end(false);
                            Some((editor.cursor + 1).min(editor.rope.len_chars()))
                        }
                        "B" => {
                            editor.move_bigword_backward(false);
                            Some(editor.cursor)
                        }
                        "{" => {
                            for _ in 0..repeat { editor.move_to_prev_paragraph(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "}" => {
                            for _ in 0..repeat { editor.move_to_next_paragraph(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "(" => {
                            for _ in 0..repeat { editor.move_to_prev_sentence(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        ")" => {
                            for _ in 0..repeat { editor.move_to_next_sentence(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "0" | "^" | "_" => {
                            let line = editor.rope.char_to_line(editor.cursor);
                            let line_start = if key == "0" {
                                editor.rope.line_to_char(line)
                            } else {
                                let line_str = editor.rope.line(line).to_string();
                                let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                                editor.line_col_to_char(line, indent)
                            };
                            Some(line_start)
                        }
                        "h" => {
                            Some(editor.cursor.saturating_sub(1))
                        }
                        "l" => {
                            Some((editor.cursor + 1).min(editor.rope.len_chars()))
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
                            text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                            editor.delete(range.clone());
                            did_edit = true;
                            editor.cursor = range.start;
                            editor.selection = None;
                            editor.selection_anchor = None;
                        }
                    }
                }
                if did_edit {
                    w.ensure_active_editor_cursor_visible(false);
                    w.update_outline();
                }
                cx.notify();
            });

            if let Some(text) = text_to_copy {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            self.pending_d = false;
            self.pending_op_count = 0;
            let _ = handled;
            return;
        }

        if self.pending_c {
            let mut text_to_copy = None;
            let mut handled = true;

            self.workspace.update(cx, |w, cx| {
                let mut did_edit = false;
                if let Some(editor) = w.active_editor_mut() {
                    if editor.read_only {
                        cx.notify();
                        return;
                    }
                    let start_pos = editor.cursor;
                    let target_pos = match key {
                        "c" => {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            let line_start = editor.rope.line_to_char(line);
                            let line_end = editor.line_col_to_char(line, editor.get_line_max_col(line));
                            let range = line_start..line_end;
                            if !range.is_empty() {
                                text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                                editor.delete(range);
                                did_edit = true;
                                editor.cursor = line_start;
                            }
                            editor.vi_mode = zee_core::ViMode::Insert;
                            None
                        }
                        "w" => {
                            editor.move_word_forward(false);
                            Some(editor.cursor)
                        }
                        "e" => {
                            editor.move_word_end(false);
                            Some((editor.cursor + 1).min(editor.rope.len_chars()))
                        }
                        "b" => {
                            editor.move_word_backward(false);
                            Some(editor.cursor)
                        }
                        "$" => {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            let line_end = editor.line_col_to_char(line, editor.get_line_max_col(line));
                            Some(line_end)
                        }
                        "W" => {
                            editor.move_bigword_forward(false);
                            Some(editor.cursor)
                        }
                        "E" => {
                            editor.move_bigword_end(false);
                            Some((editor.cursor + 1).min(editor.rope.len_chars()))
                        }
                        "B" => {
                            editor.move_bigword_backward(false);
                            Some(editor.cursor)
                        }
                        "{" => {
                            for _ in 0..repeat { editor.move_to_prev_paragraph(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "}" => {
                            for _ in 0..repeat { editor.move_to_next_paragraph(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "(" => {
                            for _ in 0..repeat { editor.move_to_prev_sentence(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        ")" => {
                            for _ in 0..repeat { editor.move_to_next_sentence(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "0" | "^" | "_" => {
                            let line = editor.rope.char_to_line(editor.cursor);
                            let line_start = if key == "0" {
                                editor.rope.line_to_char(line)
                            } else {
                                let line_str = editor.rope.line(line).to_string();
                                let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                                editor.line_col_to_char(line, indent)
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
                            text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                            editor.delete(range.clone());
                            did_edit = true;
                            editor.cursor = range.start;
                            editor.selection = None;
                            editor.selection_anchor = None;
                        }
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                }
                if did_edit {
                    w.ensure_active_editor_cursor_visible(false);
                    w.update_outline();
                }
                cx.notify();
            });

            if let Some(text) = text_to_copy {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            self.pending_c = false;
            self.pending_op_count = 0;
            if handled {
                self.ignore_next_text_input = true;
            }
            return;
        }

        if self.pending_y {
            let mut text_to_copy = None;
            let mut handled = true;

            self.workspace.update(cx, |w, cx| {
                if let Some(editor) = w.active_editor_mut() {
                    let start_pos = editor.cursor;
                    let target_pos = match key {
                        "y" => {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            editor.select_line(line);
                            if let Some(range) = editor.selection.clone() {
                                text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                                editor.selection = None;
                                editor.selection_anchor = None;
                            }
                            None
                        }
                        "w" => {
                            editor.move_word_forward(false);
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "e" => {
                            editor.move_word_end(false);
                            let pos = (editor.cursor + 1).min(editor.rope.len_chars());
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "b" => {
                            editor.move_word_backward(false);
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "$" => {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            let line_end = editor.line_col_to_char(line, editor.get_line_max_col(line));
                            Some(line_end)
                        }
                        "W" => {
                            editor.move_bigword_forward(false);
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "E" => {
                            editor.move_bigword_end(false);
                            let pos = (editor.cursor + 1).min(editor.rope.len_chars());
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "B" => {
                            editor.move_bigword_backward(false);
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "{" => {
                            for _ in 0..repeat { editor.move_to_prev_paragraph(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "}" => {
                            for _ in 0..repeat { editor.move_to_next_paragraph(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "(" => {
                            for _ in 0..repeat { editor.move_to_prev_sentence(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        ")" => {
                            for _ in 0..repeat { editor.move_to_next_sentence(false); }
                            let pos = editor.cursor;
                            editor.cursor = start_pos;
                            Some(pos)
                        }
                        "0" | "^" | "_" => {
                            let line = editor.rope.char_to_line(editor.cursor);
                            let line_start = if key == "0" {
                                editor.rope.line_to_char(line)
                            } else {
                                let line_str = editor.rope.line(line).to_string();
                                let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                                editor.line_col_to_char(line, indent)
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
                            text_to_copy = Some(editor.rope.slice(range).to_string());
                        }
                    }
                }
                cx.notify();
            });

            if let Some(text) = text_to_copy {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            self.pending_y = false;
            self.pending_op_count = 0;
            let _ = handled;
            return;
        }

        match key {
            "i" => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                    cx.notify();
                });
            }
            "I" => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let line = editor.rope.char_to_line(editor.cursor);
                        let line_str = editor.rope.line(line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        editor.cursor = editor.line_col_to_char(line, indent);
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                    cx.notify();
                });
            }
            "a" => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_cursor_right(false);
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                    cx.notify();
                });
            }
            "A" => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let (line, _) = editor.char_to_line_col(editor.cursor);
                        editor.cursor = editor.line_col_to_char(line, editor.get_line_max_col(line));
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                    cx.notify();
                });
            }
            "o" => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_cursor_end(false);
                        editor.insert(editor.cursor, "\n");
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                    cx.notify();
                });
            }
            "O" => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_cursor_home(false);
                        editor.insert(editor.cursor, "\n");
                        editor.move_cursor_up(false);
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                    cx.notify();
                });
            }
            "v" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.vi_mode = zee_core::ViMode::Visual;
                        editor.ensure_selection();
                    }
                    cx.notify();
                });
            }
            "V" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.vi_mode = zee_core::ViMode::VisualLine;
                        editor.ensure_selection();
                        editor.update_selection();
                    }
                    cx.notify();
                });
            }
            "{" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_to_prev_paragraph(false);
                        }
                    }
                    cx.notify();
                });
            }
            "}" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_to_next_paragraph(false);
                        }
                    }
                    cx.notify();
                });
            }
            "(" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_to_prev_sentence(false);
                        }
                    }
                    cx.notify();
                });
            }
            ")" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_to_next_sentence(false);
                        }
                    }
                    cx.notify();
                });
            }
            "H" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let offset = repeat.saturating_sub(1);
                        let target_line = editor.scroll_row.saturating_add(offset).min(editor.line_count().saturating_sub(1));
                        let line_str = editor.rope.line(target_line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        editor.cursor = editor.line_col_to_char(target_line, indent);
                        editor.selection = None;
                        editor.selection_anchor = None;
                    }
                    cx.notify();
                });
            }
            "M" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let half = 15; // 30 lines visible default
                        let target_line = (editor.scroll_row + half).min(editor.line_count().saturating_sub(1));
                        let line_str = editor.rope.line(target_line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        editor.cursor = editor.line_col_to_char(target_line, indent);
                        editor.selection = None;
                        editor.selection_anchor = None;
                    }
                    cx.notify();
                });
            }
            "L" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let offset = repeat.saturating_sub(1);
                        let visible_bottom = editor.scroll_row + 29;
                        let target_line = visible_bottom.saturating_sub(offset).min(editor.line_count().saturating_sub(1));
                        let line_str = editor.rope.line(target_line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        editor.cursor = editor.line_col_to_char(target_line, indent);
                        editor.selection = None;
                        editor.selection_anchor = None;
                    }
                    cx.notify();
                });
            }
            "h" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_cursor_left(false);
                        }
                    }
                    cx.notify();
                });
            }
            "j" => {
                let max_w = self.last_wrap_width_px;
                let ascii_w = self.ascii_width_px;
                let cjk_w = self.cjk_width_px;
                self.workspace.update(cx, |w, cx| {
                    let word_wrap = w.config.word_wrap;
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            if word_wrap {
                                editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, false);
                            } else {
                                editor.move_cursor_down(false);
                            }
                        }
                    }
                    cx.notify();
                });
            }
            "k" => {
                let max_w = self.last_wrap_width_px;
                let ascii_w = self.ascii_width_px;
                let cjk_w = self.cjk_width_px;
                self.workspace.update(cx, |w, cx| {
                    let word_wrap = w.config.word_wrap;
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            if word_wrap {
                                editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, false);
                            } else {
                                editor.move_cursor_up(false);
                            }
                        }
                    }
                    cx.notify();
                });
            }
            "l" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_cursor_right(false);
                        }
                    }
                    cx.notify();
                });
            }
            "w" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_word_forward(false);
                        }
                    }
                    cx.notify();
                });
            }
            "b" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_word_backward(false);
                        }
                    }
                    cx.notify();
                });
            }
            "e" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_word_end(false);
                        }
                    }
                    cx.notify();
                });
            }
            "0" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let line = editor.rope.char_to_line(editor.cursor);
                        editor.cursor = editor.rope.line_to_char(line);
                    }
                    cx.notify();
                });
            }
            "^" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let line = editor.rope.char_to_line(editor.cursor);
                        let line_str = editor.rope.line(line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        editor.cursor = editor.line_col_to_char(line, indent);
                    }
                    cx.notify();
                });
            }
            "$" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if repeat > 1 {
                            for _ in 1..repeat {
                                editor.move_cursor_down(false);
                            }
                        }
                        let (line, _) = editor.char_to_line_col(editor.cursor);
                        editor.cursor = editor.line_col_to_char(line, editor.get_line_max_col(line));
                    }
                    cx.notify();
                });
            }
            "W" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_bigword_forward(false);
                        }
                    }
                    cx.notify();
                });
            }
            "B" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_bigword_backward(false);
                        }
                    }
                    cx.notify();
                });
            }
            "E" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_bigword_end(false);
                        }
                    }
                    cx.notify();
                });
            }
            "_" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if repeat > 1 {
                            for _ in 1..repeat {
                                editor.move_cursor_down(false);
                            }
                        }
                        editor.move_to_first_non_blank(false);
                    }
                    cx.notify();
                });
            }
            "+" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_to_next_line_non_blank(false);
                        }
                    }
                    cx.notify();
                });
            }
            "-" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.move_to_prev_line_non_blank(false);
                        }
                    }
                    cx.notify();
                });
            }
            ";" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            if let Some(pos) = editor.repeat_inline_find(false) {
                                editor.cursor = pos;
                                editor.selection = None;
                                editor.selection_anchor = None;
                            }
                        }
                    }
                    cx.notify();
                });
            }
            "," => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            if let Some(pos) = editor.repeat_inline_find(true) {
                                editor.cursor = pos;
                                editor.selection = None;
                                editor.selection_anchor = None;
                            }
                        }
                    }
                    cx.notify();
                });
            }
            "u" => {
                self.workspace.update(cx, |w, cx| {
                    let mut did_undo = false;
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            if editor.undo().is_some() {
                                did_undo = true;
                            }
                        }
                    }
                    if did_undo {
                        w.ensure_active_editor_cursor_visible(false);
                        w.update_outline();
                    }
                    cx.notify();
                });
            }
            "x" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            if editor.cursor < editor.rope.len_chars() {
                                editor.delete(editor.cursor..editor.cursor + 1);
                            }
                        }
                    }
                    cx.notify();
                });
            }
            "X" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            if editor.cursor > 0 {
                                let (_line, col) = editor.char_to_line_col(editor.cursor);
                                if col > 0 {
                                    editor.delete(editor.cursor - 1..editor.cursor);
                                }
                            }
                        }
                    }
                    cx.notify();
                });
            }
            "~" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..repeat {
                            editor.toggle_case_at_cursor();
                        }
                    }
                    cx.notify();
                });
            }
            "%" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(pos) = editor.find_matching_bracket(editor.cursor) {
                            editor.cursor = pos;
                            editor.selection = None;
                            editor.selection_anchor = None;
                        }
                    }
                    cx.notify();
                });
            }
            "f" => {
                self.pending_f = true;
            }
            "F" => {
                self.pending_capital_f = true;
            }
            "t" => {
                self.pending_t = true;
            }
            "T" => {
                self.pending_capital_t = true;
            }
            "m" => {
                self.pending_m = true;
            }
            "'" => {
                self.pending_single_quote = true;
            }
            "`" => {
                self.pending_backtick = true;
            }
            ">" => {
                self.pending_indent = true;
            }
            "<" => {
                self.pending_unindent = true;
            }
            ":" => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    w.vi_cmd = Some(":".into());
                    cx.notify();
                });
            }
            "/" | "?" => {
                self.ignore_next_text_input = true;
                window.dispatch_action(Box::new(crate::app::Find {}), cx);
            }
            "n" => {
                self.workspace.update(cx, |w, cx| {
                    w.search_next();
                    cx.notify();
                });
            }
            "N" => {
                self.workspace.update(cx, |w, cx| {
                    w.search_prev();
                    cx.notify();
                });
            }
            "*" => {
                self.workspace.update(cx, |w, cx| {
                    w.vi_search_word_at_cursor(true);
                    cx.notify();
                });
            }
            "#" => {
                self.workspace.update(cx, |w, cx| {
                    w.vi_search_word_at_cursor(false);
                    cx.notify();
                });
            }
            "r" => {
                self.pending_r = true;
                self.ignore_next_text_input = true;
            }
            "s" => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if !editor.read_only {
                            if editor.cursor < editor.rope.len_chars() {
                                editor.delete(editor.cursor..editor.cursor + 1);
                            }
                            editor.vi_mode = zee_core::ViMode::Insert;
                        }
                    }
                    cx.notify();
                });
            }
            "S" => {
                self.ignore_next_text_input = true;
                let mut text_to_copy = None;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if !editor.read_only {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            let line_start = editor.rope.line_to_char(line);
                            let line_end = editor.line_col_to_char(line, editor.get_line_max_col(line));
                            let range = line_start..line_end;
                            if !range.is_empty() {
                                text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                                editor.delete(range);
                                editor.cursor = line_start;
                            }
                            editor.vi_mode = zee_core::ViMode::Insert;
                        }
                    }
                    cx.notify();
                });
                if let Some(text) = text_to_copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "C" => {
                self.ignore_next_text_input = true;
                let mut text_to_copy = None;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if !editor.read_only {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            let line_end = editor.line_col_to_char(line, editor.get_line_max_col(line));
                            let range = editor.cursor..line_end;
                            if !range.is_empty() {
                                text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                                editor.delete(range);
                            }
                            editor.vi_mode = zee_core::ViMode::Insert;
                        }
                    }
                    cx.notify();
                });
                if let Some(text) = text_to_copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "D" => {
                let mut text_to_copy = None;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if !editor.read_only {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            let line_end = editor.line_col_to_char(line, editor.get_line_max_col(line));
                            let range = editor.cursor..line_end;
                            if !range.is_empty() {
                                text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                                editor.delete(range);
                            }
                        }
                    }
                    cx.notify();
                });
                if let Some(text) = text_to_copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "Y" => {
                let mut text_to_copy = None;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let (line, _) = editor.char_to_line_col(editor.cursor);
                        editor.select_line(line);
                        if let Some(range) = editor.selection.clone() {
                            text_to_copy = Some(editor.rope.slice(range).to_string());
                            editor.selection = None;
                            editor.selection_anchor = None;
                        }
                    }
                    cx.notify();
                });
                if let Some(text) = text_to_copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "J" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if !editor.read_only {
                            let (line, _) = editor.char_to_line_col(editor.cursor);
                            if line + 1 < editor.line_count() {
                                let line_end = editor.line_col_to_char(line, editor.get_line_max_col(line));
                                let next_line_start = editor.rope.line_to_char(line + 1);
                                let next_line_str = editor.rope.line(line + 1).to_string();
                                let next_indent = next_line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                                let next_text_start = next_line_start + next_indent;
                                editor.with_undo_group(|ed| {
                                    ed.delete(line_end..next_text_start);
                                    ed.insert(line_end, " ");
                                });
                                editor.cursor = line_end;
                            }
                        }
                    }
                    cx.notify();
                });
            }
            "d" => {
                self.pending_d = true;
                self.pending_op_count = repeat;
            }
            "c" => {
                self.pending_c = true;
                self.pending_op_count = repeat;
            }
            "y" => {
                self.pending_y = true;
                self.pending_op_count = repeat;
            }
            "p" => {
                if let Some(item) = cx.read_from_clipboard() {
                    if let Some(text) = item.text() {
                        let text = text.clone();
                        self.workspace.update(cx, |w, cx| {
                            let did_paste = if let Some(editor) = w.active_editor_mut() {
                                if editor.read_only {
                                    false
                                } else {
                                    editor.with_undo_group(|ed| {
                                        if let Some(range) = ed.selection.clone() {
                                            ed.delete(range);
                                        }
                                        if text.ends_with('\n') {
                                            // Line paste below
                                            let (line, _) = ed.char_to_line_col(ed.cursor);
                                            let next_line_start = if line + 1 < ed.line_count() {
                                                ed.rope.line_to_char(line + 1)
                                            } else {
                                                ed.rope.len_chars()
                                            };
                                            ed.insert(next_line_start, &text);
                                            ed.cursor = next_line_start;
                                        } else {
                                            ed.move_cursor_right(false);
                                            ed.insert(ed.cursor, &text);
                                        }
                                        ed.selection = None;
                                        ed.selection_anchor = None;
                                    });
                                    true
                                }
                            } else {
                                false
                            };
                            if did_paste {
                                w.ensure_active_editor_cursor_visible(false);
                                w.update_outline();
                            }
                            cx.notify();
                        });
                    }
                }
            }
            "P" => {
                if let Some(item) = cx.read_from_clipboard() {
                    if let Some(text) = item.text() {
                        let text = text.clone();
                        self.workspace.update(cx, |w, cx| {
                            let did_paste = if let Some(editor) = w.active_editor_mut() {
                                if editor.read_only {
                                    false
                                } else {
                                    editor.with_undo_group(|ed| {
                                        if let Some(range) = ed.selection.clone() {
                                            ed.delete(range);
                                        }
                                        if text.ends_with('\n') {
                                            // Line paste above
                                            let (line, _) = ed.char_to_line_col(ed.cursor);
                                            let line_start = ed.rope.line_to_char(line);
                                            ed.insert(line_start, &text);
                                            ed.cursor = line_start;
                                        } else {
                                            ed.insert(ed.cursor, &text);
                                        }
                                        ed.selection = None;
                                        ed.selection_anchor = None;
                                    });
                                    true
                                }
                            } else {
                                false
                            };
                            if did_paste {
                                w.ensure_active_editor_cursor_visible(false);
                                w.update_outline();
                            }
                            cx.notify();
                        });
                    }
                }
            }
            "g" => {
                if self.pending_g {
                    self.workspace.update(cx, |w, cx| {
                        if let Some(editor) = w.active_editor_mut() {
                            editor.cursor = 0;
                            editor.selection = None;
                            editor.selection_anchor = None;
                        }
                        cx.notify();
                    });
                    self.pending_g = false;
                } else {
                    self.pending_g = true;
                }
            }
            "G" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let line = if has_count {
                            (repeat.saturating_sub(1)).min(editor.line_count().saturating_sub(1))
                        } else {
                            editor.line_count().saturating_sub(1)
                        };
                        let col = editor.get_line_max_col(line);
                        editor.cursor = editor.line_col_to_char(line, col);
                        editor.selection = None;
                        editor.selection_anchor = None;
                    }
                    cx.notify();
                });
            }
            "escape" => {
                let had_pending = self.pending_d || self.pending_y || self.pending_c || self.pending_g
                    || self.pending_r || self.pending_f || self.pending_capital_f || self.pending_t
                    || self.pending_capital_t || self.pending_indent || self.pending_unindent
                    || self.pending_m || self.pending_single_quote || self.pending_backtick
                    || self.count > 0 || self.pending_op_count > 0;
                let had_selection = self.workspace.read(cx).active_editor().map_or(false, |e| e.selection.is_some());

                self.count = 0;
                self.pending_op_count = 0;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.selection = None;
                        editor.selection_anchor = None;
                    }
                    w.vi_cmd = None;
                    cx.notify();
                });
                self.preedit_text = None;
                self.preedit_range = None;
                self.pending_d = false;
                self.pending_y = false;
                self.pending_c = false;
                self.pending_g = false;
                self.pending_r = false;
                self.pending_f = false;
                self.pending_capital_f = false;
                self.pending_t = false;
                self.pending_capital_t = false;
                self.pending_indent = false;
                self.pending_unindent = false;
                self.pending_m = false;
                self.pending_single_quote = false;
                self.pending_backtick = false;

                if !had_pending && !had_selection {
                    window.dispatch_action(Box::new(crate::app::CloseFind {}), cx);
                }
            }
            "enter" => {
                self.preedit_text = None;
                self.preedit_range = None;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let line = editor.rope.char_to_line(editor.cursor);
                        if line + 1 < editor.rope.len_lines() {
                            let next_line = line + 1;
                            let line_str = editor.rope.line(next_line).to_string();
                            let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                            editor.cursor = editor.line_col_to_char(next_line, indent);
                            editor.selection = None;
                            editor.selection_anchor = None;
                        }
                    }
                    w.ensure_active_editor_cursor_visible(false);
                    cx.notify();
                });
            }
            "dd" => {
                let mut text_to_copy = None;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let (line, _) = editor.char_to_line_col(editor.cursor);
                        let line_start = editor.rope.line_to_char(line);
                        let target_end_line = (line + repeat).min(editor.rope.len_lines());
                        let next_line_start = if target_end_line < editor.rope.len_lines() {
                            editor.rope.line_to_char(target_end_line)
                        } else {
                            editor.rope.len_chars()
                        };
                        let range = line_start..next_line_start;
                        if !range.is_empty() {
                            text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                            editor.delete(range);
                            editor.cursor = line_start.min(editor.rope.len_chars());
                            let (new_line, _) = editor.char_to_line_col(editor.cursor);
                            let max_col = editor.get_line_max_col(new_line);
                            let col = editor.cursor - editor.rope.line_to_char(new_line);
                            if col > max_col {
                                editor.cursor = editor.line_col_to_char(new_line, max_col);
                            }
                        }
                    }
                    cx.notify();
                });
                if let Some(text) = text_to_copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "up" | "down" | "left" | "right" | "home" | "end" | "pageup" | "page_up" | "page-up" | "pagedown" | "page_down" | "page-down" => {
                let max_w = self.last_wrap_width_px;
                let ascii_w = self.ascii_width_px;
                let cjk_w = self.cjk_width_px;
                self.workspace.update(cx, |w, cx| {
                    let word_wrap = w.config.word_wrap;
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        match key {
                            "up" => {
                                if word_wrap {
                                    editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, shift);
                                } else {
                                    editor.move_cursor_up(shift);
                                }
                            }
                            "down" => {
                                if word_wrap {
                                    editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, shift);
                                } else {
                                    editor.move_cursor_down(shift);
                                }
                            }
                            "left" => editor.move_cursor_left(shift),
                            "right" => editor.move_cursor_right(shift),
                            "home" => editor.move_cursor_home(shift),
                            "end" => editor.move_cursor_end(shift),
                            "pageup" | "page_up" | "page-up" => {
                                for _ in 0..20 {
                                    if word_wrap {
                                        editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, shift);
                                    } else {
                                        editor.move_cursor_up(shift);
                                    }
                                }
                            }
                            "pagedown" | "page_down" | "page-down" => {
                                for _ in 0..20 {
                                    if word_wrap {
                                        editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, shift);
                                    } else {
                                        editor.move_cursor_down(shift);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    cx.notify();
                });
            }
            _ => {
                self.pending_d = false;
                self.pending_y = false;
                self.pending_c = false;
                self.pending_op_count = 0;
                self.pending_g = false;
                self.pending_r = false;
                self.pending_f = false;
                self.pending_capital_f = false;
                self.pending_t = false;
                self.pending_capital_t = false;
                self.pending_indent = false;
                self.pending_unindent = false;
            }
        }
    }

    fn handle_vi_visual_key(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.pending_single_quote || self.pending_backtick {
            let line_only = self.pending_single_quote;
            self.pending_single_quote = false;
            self.pending_backtick = false;
            if key != "escape" && key.chars().count() == 1 {
                let m = key.chars().next().unwrap();
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.jump_to_mark(m, line_only, true);
                    }
                    cx.notify();
                });
            }
            return;
        }

        let current_mode = self.workspace.read(cx).active_editor().map(|e| e.vi_mode);
        let is_block = current_mode == Some(zee_core::ViMode::VisualBlock);
        if key != "g" {
            self.pending_g = false;
        }

        match key {
            "escape" => {
                self.pending_single_quote = false;
                self.pending_backtick = false;
                self.pending_g = false;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.vi_mode = zee_core::ViMode::Normal;
                        editor.selection = None;
                        editor.selection_anchor = None;
                    }
                    cx.notify();
                });
            }
            "v" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if editor.vi_mode == zee_core::ViMode::Visual {
                            editor.vi_mode = zee_core::ViMode::Normal;
                            editor.selection = None;
                            editor.selection_anchor = None;
                        } else {
                            editor.vi_mode = zee_core::ViMode::Visual;
                            editor.update_selection();
                        }
                    }
                    cx.notify();
                });
            }
            "V" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if editor.vi_mode == zee_core::ViMode::VisualLine {
                            editor.vi_mode = zee_core::ViMode::Normal;
                            editor.selection = None;
                            editor.selection_anchor = None;
                        } else {
                            editor.vi_mode = zee_core::ViMode::VisualLine;
                            editor.update_selection();
                        }
                    }
                    cx.notify();
                });
            }
            "{" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_to_prev_paragraph(true);
                    }
                    cx.notify();
                });
            }
            "}" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_to_next_paragraph(true);
                    }
                    cx.notify();
                });
            }
            "(" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_to_prev_sentence(true);
                    }
                    cx.notify();
                });
            }
            ")" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_to_next_sentence(true);
                    }
                    cx.notify();
                });
            }
            "H" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let target_line = editor.scroll_row.min(editor.line_count().saturating_sub(1));
                        let line_str = editor.rope.line(target_line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        editor.cursor = editor.line_col_to_char(target_line, indent);
                        editor.update_selection();
                    }
                    cx.notify();
                });
            }
            "M" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let half = 15;
                        let target_line = (editor.scroll_row + half).min(editor.line_count().saturating_sub(1));
                        let line_str = editor.rope.line(target_line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        editor.cursor = editor.line_col_to_char(target_line, indent);
                        editor.update_selection();
                    }
                    cx.notify();
                });
            }
            "L" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let visible_bottom = editor.scroll_row + 29;
                        let target_line = visible_bottom.min(editor.line_count().saturating_sub(1));
                        let line_str = editor.rope.line(target_line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        editor.cursor = editor.line_col_to_char(target_line, indent);
                        editor.update_selection();
                    }
                    cx.notify();
                });
            }
            "h" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_cursor_left(true);
                    }
                    cx.notify();
                });
            }
            "j" => {
                let max_w = self.last_wrap_width_px;
                let ascii_w = self.ascii_width_px;
                let cjk_w = self.cjk_width_px;
                self.workspace.update(cx, |w, cx| {
                    let word_wrap = w.config.word_wrap;
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        if word_wrap {
                            editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, true);
                        } else {
                            editor.move_cursor_down(true);
                        }
                    }
                    cx.notify();
                });
            }
            "k" => {
                let max_w = self.last_wrap_width_px;
                let ascii_w = self.ascii_width_px;
                let cjk_w = self.cjk_width_px;
                self.workspace.update(cx, |w, cx| {
                    let word_wrap = w.config.word_wrap;
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        if word_wrap {
                            editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, true);
                        } else {
                            editor.move_cursor_up(true);
                        }
                    }
                    cx.notify();
                });
            }
            "l" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_cursor_right(true);
                    }
                    cx.notify();
                });
            }
            "w" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_word_forward(true);
                    }
                    cx.notify();
                });
            }
            "b" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_word_backward(true);
                    }
                    cx.notify();
                });
            }
            "e" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_word_end(true);
                    }
                    cx.notify();
                });
            }
            "0" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_cursor_home(true);
                    }
                    cx.notify();
                });
            }
            "$" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_cursor_end(true);
                    }
                    cx.notify();
                });
            }
            "W" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_bigword_forward(true);
                    }
                    cx.notify();
                });
            }
            "B" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_bigword_backward(true);
                    }
                    cx.notify();
                });
            }
            "E" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_bigword_end(true);
                    }
                    cx.notify();
                });
            }
            "_" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_to_first_non_blank(true);
                    }
                    cx.notify();
                });
            }
            "+" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_to_next_line_non_blank(true);
                    }
                    cx.notify();
                });
            }
            "-" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_to_prev_line_non_blank(true);
                    }
                    cx.notify();
                });
            }
            ";" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(pos) = editor.repeat_inline_find(false) {
                            editor.cursor = pos;
                            editor.update_selection();
                        }
                    }
                    cx.notify();
                });
            }
            "," => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(pos) = editor.repeat_inline_find(true) {
                            editor.cursor = pos;
                            editor.update_selection();
                        }
                    }
                    cx.notify();
                });
            }
            "'" => {
                self.pending_single_quote = true;
            }
            "`" => {
                self.pending_backtick = true;
            }
            "d" | "x" => {
                let mut text_to_copy = None;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if editor.vi_mode == zee_core::ViMode::VisualBlock {
                            text_to_copy = Some(editor.get_visual_block_text());
                            editor.delete_visual_block();
                        } else {
                            if let Some(range) = editor.selection.clone() {
                                text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                                editor.delete(range);
                                editor.selection = None;
                                editor.selection_anchor = None;
                            }
                        }
                        editor.vi_mode = zee_core::ViMode::Normal;
                    }
                    cx.notify();
                });
                if let Some(text) = text_to_copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "c" | "s" => {
                self.ignore_next_text_input = true;
                let mut text_to_copy = None;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if editor.vi_mode == zee_core::ViMode::VisualBlock {
                            text_to_copy = Some(editor.get_visual_block_text());
                            editor.delete_visual_block();
                        } else {
                            if let Some(range) = editor.selection.clone() {
                                text_to_copy = Some(editor.rope.slice(range.clone()).to_string());
                                editor.delete(range);
                                editor.selection = None;
                                editor.selection_anchor = None;
                            }
                        }
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                    cx.notify();
                });
                if let Some(text) = text_to_copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "y" => {
                let mut text_to_copy = None;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if editor.vi_mode == zee_core::ViMode::VisualBlock {
                            text_to_copy = Some(editor.get_visual_block_text());
                        } else {
                            if let Some(range) = editor.selection.clone() {
                                text_to_copy = Some(editor.rope.slice(range).to_string());
                            }
                        }
                        editor.selection = None;
                        editor.selection_anchor = None;
                        editor.vi_mode = zee_core::ViMode::Normal;
                    }
                    cx.notify();
                });
                if let Some(text) = text_to_copy {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "p" => {
                if let Some(item) = cx.read_from_clipboard() {
                    if let Some(text) = item.text() {
                        let text = text.clone();
                        self.workspace.update(cx, |w, cx| {
                            if let Some(editor) = w.active_editor_mut() {
                                if editor.vi_mode == zee_core::ViMode::VisualBlock {
                                    editor.delete_visual_block();
                                } else if let Some(range) = editor.selection.clone() {
                                    editor.delete(range);
                                }
                                editor.insert(editor.cursor, &text);
                                editor.selection = None;
                                editor.selection_anchor = None;
                                editor.vi_mode = zee_core::ViMode::Normal;
                            }
                            cx.notify();
                        });
                    }
                }
            }
            "I" if is_block => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(anchor) = editor.selection_anchor {
                            let (anchor_line, anchor_col) = editor.char_to_line_col(anchor);
                            let (cursor_line, cursor_col) = editor.char_to_line_col(editor.cursor);
                            let target_line = anchor_line.min(cursor_line);
                            let target_col = anchor_col.min(cursor_col);
                            editor.cursor = editor.line_col_to_char(target_line, target_col);
                        }
                        editor.selection = None;
                        editor.selection_anchor = None;
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                    cx.notify();
                });
            }
            "A" if is_block => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(anchor) = editor.selection_anchor {
                            let (anchor_line, anchor_col) = editor.char_to_line_col(anchor);
                            let (cursor_line, cursor_col) = editor.char_to_line_col(editor.cursor);
                            let target_line = anchor_line.min(cursor_line);
                            let target_col = anchor_col.max(cursor_col) + 1;
                            editor.cursor = editor.line_col_to_char(target_line, target_col);
                        }
                        editor.selection = None;
                        editor.selection_anchor = None;
                        editor.vi_mode = zee_core::ViMode::Insert;
                    }
                    cx.notify();
                });
            }
            ">" => {
                self.workspace.update(cx, |w, cx| {
                    let expand_tab = w.config.expand_tab;
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        let (start_line, end_line) = editor.selected_line_bounds();
                        editor.indent_range(start_line, end_line, expand_tab, tab_size);
                        editor.selection = None;
                        editor.selection_anchor = None;
                        editor.vi_mode = zee_core::ViMode::Normal;
                    }
                    cx.notify();
                });
            }
            "<" => {
                self.workspace.update(cx, |w, cx| {
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        let (start_line, end_line) = editor.selected_line_bounds();
                        editor.unindent_range(start_line, end_line, tab_size);
                        editor.selection = None;
                        editor.selection_anchor = None;
                        editor.vi_mode = zee_core::ViMode::Normal;
                    }
                    cx.notify();
                });
            }
            "~" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(range) = editor.selection.clone() {
                            editor.change_case_range(range, None);
                        }
                        editor.selection = None;
                        editor.selection_anchor = None;
                        editor.vi_mode = zee_core::ViMode::Normal;
                    }
                    cx.notify();
                });
            }
            "u" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(range) = editor.selection.clone() {
                            editor.change_case_range(range, Some(false));
                        }
                        editor.selection = None;
                        editor.selection_anchor = None;
                        editor.vi_mode = zee_core::ViMode::Normal;
                    }
                    cx.notify();
                });
            }
            "U" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(range) = editor.selection.clone() {
                            editor.change_case_range(range, Some(true));
                        }
                        editor.selection = None;
                        editor.selection_anchor = None;
                        editor.vi_mode = zee_core::ViMode::Normal;
                    }
                    cx.notify();
                });
            }
            "%" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        if let Some(pos) = editor.find_matching_bracket(editor.cursor) {
                            editor.cursor = pos;
                            editor.update_selection();
                        }
                    }
                    cx.notify();
                });
            }
            "^" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        let line = editor.rope.char_to_line(editor.cursor);
                        let line_str = editor.rope.line(line).to_string();
                        let indent = line_str.chars().take_while(|c| c.is_whitespace() && *c != '\n' && *c != '\r').count();
                        editor.cursor = editor.line_col_to_char(line, indent);
                        editor.update_selection();
                    }
                    cx.notify();
                });
            }
            "g" => {
                if self.pending_g {
                    self.workspace.update(cx, |w, cx| {
                        if let Some(editor) = w.active_editor_mut() {
                            editor.cursor = 0;
                            editor.update_selection();
                        }
                        cx.notify();
                    });
                    self.pending_g = false;
                } else {
                    self.pending_g = true;
                }
            }
            "G" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.cursor = editor.rope.len_chars();
                        let line = editor.line_count().saturating_sub(1);
                        let col = editor.get_line_max_col(line);
                        editor.cursor = editor.line_col_to_char(line, col);
                        editor.update_selection();
                    }
                    cx.notify();
                });
            }
            ":" => {
                self.ignore_next_text_input = true;
                self.workspace.update(cx, |w, cx| {
                    w.vi_cmd = Some(":".into());
                    cx.notify();
                });
            }
            "home" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_cursor_home(true);
                    }
                    cx.notify();
                });
            }
            "end" => {
                self.workspace.update(cx, |w, cx| {
                    if let Some(editor) = w.active_editor_mut() {
                        editor.move_cursor_end(true);
                    }
                    cx.notify();
                });
            }
            "pageup" | "page_up" | "page-up" => {
                let max_w = self.last_wrap_width_px;
                let ascii_w = self.ascii_width_px;
                let cjk_w = self.cjk_width_px;
                self.workspace.update(cx, |w, cx| {
                    let word_wrap = w.config.word_wrap;
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..20 {
                            if word_wrap {
                                editor.move_cursor_vup_px(max_w, ascii_w, cjk_w, tab_size, true);
                            } else {
                                editor.move_cursor_up(true);
                            }
                        }
                    }
                    cx.notify();
                });
            }
            "pagedown" | "page_down" | "page-down" => {
                let max_w = self.last_wrap_width_px;
                let ascii_w = self.ascii_width_px;
                let cjk_w = self.cjk_width_px;
                self.workspace.update(cx, |w, cx| {
                    let word_wrap = w.config.word_wrap;
                    let tab_size = w.config.tab_size;
                    if let Some(editor) = w.active_editor_mut() {
                        for _ in 0..20 {
                            if word_wrap {
                                editor.move_cursor_vdown_px(max_w, ascii_w, cjk_w, tab_size, true);
                            } else {
                                editor.move_cursor_down(true);
                            }
                        }
                    }
                    cx.notify();
                });
            }
            _ => {}
        }
    }


    pub(crate) fn closest_char_index_for_x(v_text: &str, layout: &LineLayout, target_x: Pixels) -> usize {
        for (char_idx, (byte_offset, ch)) in v_text.char_indices().enumerate() {
            let x0 = layout.x_for_index(byte_offset);
            let x1 = layout.x_for_index(byte_offset + ch.len_utf8());
            let mid = (x0 + x1) * 0.5;
            if target_x < mid {
                return char_idx;
            }
        }
        v_text.chars().count()
    }

    fn mouse_pos_to_char_pos(&self, position: Point<Pixels>, window: &Window, cx: &mut Context<Self>) -> usize {
        let workspace = self.workspace.read(cx);
        let editor = match workspace.active_editor() {
            Some(e) => e,
            None => return 0,
        };
        
        let line_height = px(workspace.config.line_height);
        let gutter_width = if workspace.config.line_numbers { px(52.0) } else { px(0.0) };
        let text_left_padding = if workspace.config.line_numbers { TEXT_AREA_LEFT_PADDING } else { px(0.0) };
        let tab_size = workspace.config.tab_size;
        let word_wrap = workspace.config.word_wrap;

        let (editor_left, editor_top) = if let Some(b) = self.last_bounds {
            (b.origin.x, b.origin.y)
        } else {
            let sidebar_width = if workspace.sidebar_visible && workspace.config.sidebar_position == "left" {
                px(240.0)
            } else {
                px(0.0)
            };
            let tab_bar_height = px(36.0);
            #[cfg(not(target_os = "macos"))]
            let menu_bar_height = px(28.0);
            #[cfg(target_os = "macos")]
            let menu_bar_height = px(0.0);
            (sidebar_width, tab_bar_height + menu_bar_height)
        };

        let relative_y = position.y - editor_top;
        let left_offset = editor_left + gutter_width + text_left_padding;
        let relative_x = (position.x - left_offset).max(px(0.0));

        if !word_wrap {
            let line_idx = (relative_y / line_height).floor() as i32 + editor.scroll_row as i32;
            let line_idx = line_idx.max(0).min(editor.line_count() as i32 - 1) as usize;

            let line_str = Self::strip_line_endings(editor.rope.line(line_idx).to_string());
            let line_len = line_str.chars().count();
            let range = 0..line_len;
            let target_x = relative_x + px(editor.scroll_col as f32 * self.ascii_width_px);
            let (v_text, layout) = self.layout_visual_line(line_idx, &range, &line_str, workspace, editor, window);
            let col_idx = Self::closest_char_index_for_x(&v_text, &layout, target_x);

            editor.line_col_to_char(line_idx, col_idx)
        } else {
            let visual_row = (relative_y / line_height).floor() as i32;
            if visual_row < 0 {
                return editor.line_col_to_char(editor.scroll_row, 0);
            }
            let mut current_vrow = 0;

            for line_idx in editor.scroll_row..editor.line_count() {
                let wraps = editor.wrap_line_px(
                    line_idx,
                    self.last_wrap_width_px,
                    self.ascii_width_px,
                    self.cjk_width_px,
                    tab_size,
                );
                let line_vrows = wraps.len();
                if visual_row < current_vrow + line_vrows as i32 {
                    let v_idx = (visual_row - current_vrow).max(0) as usize;
                    let v_idx = v_idx.min(line_vrows.saturating_sub(1));
                    let range = wraps[v_idx].clone();
                    let line_str = Self::strip_line_endings(editor.rope.line(line_idx).to_string());
                    let (v_text, layout) = self.layout_visual_line(line_idx, &range, &line_str, workspace, editor, window);
                    let char_in_v = Self::closest_char_index_for_x(&v_text, &layout, relative_x);
                    let line_start_char = editor.rope.line_to_char(line_idx);
                    return line_start_char + range.start + char_in_v;
                }
                current_vrow += line_vrows as i32;
            }

            editor.rope.len_chars()
        }
    }

    fn get_track_bounds(&self, window: &Window) -> (Pixels, Pixels) {
        if let Some(b) = self.last_bounds {
            (b.origin.y, b.size.height)
        } else {
            let tab_bar_height = px(36.0);
            #[cfg(not(target_os = "macos"))]
            let menu_bar_height = px(28.0);
            #[cfg(target_os = "macos")]
            let menu_bar_height = px(0.0);
            let top = tab_bar_height + menu_bar_height;
            let h = (window.viewport_size().height - top - px(26.0)).max(px(50.0));
            (top, h)
        }
    }

    fn handle_scrollbar_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        let (track_top, track_height) = self.get_track_bounds(window);

        let workspace = self.workspace.read(cx);
        let editor = match workspace.active_editor() {
            Some(e) => e,
            None => return,
        };
        let line_height_px = px(workspace.config.line_height);
        let line_count = editor.line_count().max(1);
        let visible_lines = (track_height / line_height_px).floor().max(1.0);
        let max_scroll_row = self.max_scroll_row(
            editor,
            workspace.config.line_height,
            workspace.config.word_wrap,
            workspace.config.tab_size,
            window.viewport_size().height,
        );
        if max_scroll_row == 0 {
            return;
        }

        let ratio = (visible_lines / line_count as f32).clamp(0.04, 0.95);
        let thumb_height = (track_height * ratio).max(px(24.0)).min(track_height);
        let scrollable_track = (track_height - thumb_height).max(px(0.0));
        let scroll_ratio = (editor.scroll_row as f32 / max_scroll_row as f32).clamp(0.0, 1.0);
        let thumb_top = scrollable_track * scroll_ratio;

        let click_y = event.position.y - track_top;

        if click_y >= thumb_top && click_y <= (thumb_top + thumb_height) {
            let grab_offset = click_y - thumb_top;
            self.scrollbar_drag = Some(ScrollbarDrag {
                thumb_grab_offset: grab_offset,
            });
        } else {
            let new_thumb_top = (click_y - thumb_height / 2.0).clamp(px(0.0), scrollable_track);
            let new_scroll_ratio = if scrollable_track > px(0.0) {
                (new_thumb_top / scrollable_track).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let target_scroll_row = (new_scroll_ratio * max_scroll_row as f32).round() as usize;

            self.workspace.update(cx, |w, cx| {
                if let Some(editor) = w.active_editor_mut() {
                    editor.scroll_row = target_scroll_row.min(max_scroll_row);
                }
                cx.notify();
            });

            self.scrollbar_drag = Some(ScrollbarDrag {
                thumb_grab_offset: thumb_height / 2.0,
            });
        }

        cx.notify();
    }

    fn handle_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.read(cx).modal_open {
            return;
        }
        if let Some(bounds) = self.last_bounds {
            let scrollbar_left = bounds.origin.x + bounds.size.width - px(14.0);
            if event.position.x >= scrollbar_left && event.position.x <= bounds.origin.x + bounds.size.width {
                let has_scrollbar = {
                    let ws = self.workspace.read(cx);
                    ws.active_editor()
                        .map(|ed| {
                            self.max_scroll_row(
                                ed,
                                ws.config.line_height,
                                ws.config.word_wrap,
                                ws.config.tab_size,
                                window.viewport_size().height,
                            ) > 0
                        })
                        .unwrap_or(false)
                };
                if has_scrollbar {
                    self.handle_scrollbar_mouse_down(event, window, cx);
                    return;
                }
            }
        }

        self.focus_handle.focus(window, cx);
        self.preedit_text = None;
        self.preedit_range = None;
        self.is_mouse_down = true;
        let now = std::time::Instant::now();
        if let Some(last) = self.last_click_at {
            if now.duration_since(last).as_millis() < 300 {
                self.click_count += 1;
            } else {
                self.click_count = 1;
            }
        } else {
            self.click_count = 1;
        }
        self.last_click_at = Some(now);

        let char_pos = self.mouse_pos_to_char_pos(event.position, window, cx);
        let workspace_read = self.workspace.read(cx);
        let gutter_width = if workspace_read.config.line_numbers { px(52.0) } else { px(0.0) };
        let editor_left = self.last_bounds.map(|b| b.origin.x).unwrap_or_else(|| {
            if workspace_read.sidebar_visible && workspace_read.config.sidebar_position == "left" {
                px(240.0)
            } else {
                px(0.0)
            }
        });
        let is_gutter_click = event.position.x >= editor_left && event.position.x < (editor_left + gutter_width);

        let mut new_drag_mode = DragSelectionMode::Char;
        self.workspace.update(cx, |w, cx| {
            let vi_mode_enabled = w.config.vi_mode;
            let editor = match w.active_editor_mut() {
                Some(e) => e,
                None => return,
            };
            if is_gutter_click {
                let (line, _) = editor.char_to_line_col(char_pos);
                editor.select_line(line);
                if let Some(range) = editor.selection.clone() {
                    new_drag_mode = DragSelectionMode::Line(range);
                }
            } else if event.modifiers.alt {
                // Alt + Drag: Visual Block (Rectangular) selection
                editor.vi_mode = zee_core::ViMode::VisualBlock;
                editor.cursor = char_pos;
                editor.selection_anchor = Some(char_pos);
                editor.selection = Some(char_pos..char_pos);
            } else {
                if editor.vi_mode == zee_core::ViMode::VisualBlock {
                    editor.vi_mode = if vi_mode_enabled { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                }
                match self.click_count {
                    1 => {
                        if event.modifiers.shift {
                            // Anchor at the previous cursor position before moving to the click target.
                            editor.ensure_selection();
                            editor.cursor = char_pos;
                            editor.update_selection();
                        } else {
                            editor.cursor = char_pos;
                            editor.selection = None;
                            editor.selection_anchor = Some(char_pos);
                        }
                    }
                    2 => {
                        editor.select_word(char_pos);
                        if let Some(range) = editor.selection.clone() {
                            new_drag_mode = DragSelectionMode::Word(range);
                        }
                    }
                    3 => {
                        let (line, _) = editor.char_to_line_col(char_pos);
                        editor.select_line(line);
                        if let Some(range) = editor.selection.clone() {
                            new_drag_mode = DragSelectionMode::Line(range);
                        }
                    }
                    _ => {
                        editor.cursor = char_pos;
                        editor.selection = None;
                        editor.selection_anchor = Some(char_pos);
                    }
                }
            }
            cx.notify();
        });
        self.drag_selection_mode = new_drag_mode;
    }

    fn handle_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.scrollbar_drag = None;
            self.is_mouse_down = false;
            self.drag_selection_mode = DragSelectionMode::Char;
            return;
        }
        if self.workspace.read(cx).modal_open {
            return;
        }
        if let Some(drag) = self.scrollbar_drag {
            let (track_top, track_height) = self.get_track_bounds(window);
            let workspace = self.workspace.read(cx);
            let editor = match workspace.active_editor() {
                Some(e) => e,
                None => return,
            };
            let line_height_px = px(workspace.config.line_height);
            let line_count = editor.line_count().max(1);
            let visible_lines = (track_height / line_height_px).floor().max(1.0);
            let max_scroll_row = self.max_scroll_row(
                editor,
                workspace.config.line_height,
                workspace.config.word_wrap,
                workspace.config.tab_size,
                window.viewport_size().height,
            );
            if max_scroll_row == 0 {
                return;
            }

            let ratio = (visible_lines / line_count as f32).clamp(0.04, 0.95);
            let thumb_height = (track_height * ratio).max(px(24.0)).min(track_height);
            let scrollable_track = (track_height - thumb_height).max(px(0.0));

            let current_y = event.position.y - track_top;
            let new_thumb_top = (current_y - drag.thumb_grab_offset).clamp(px(0.0), scrollable_track);
            let new_scroll_ratio = if scrollable_track > px(0.0) {
                (new_thumb_top / scrollable_track).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let target_scroll_row = (new_scroll_ratio * max_scroll_row as f32).round() as usize;

            self.workspace.update(cx, |w, cx| {
                if let Some(editor) = w.active_editor_mut() {
                    editor.scroll_row = target_scroll_row.min(max_scroll_row);
                }
                cx.notify();
            });
            return;
        }

        if self.is_mouse_down && event.pressed_button == Some(MouseButton::Left) {
            let tab_bar_height = px(36.0);
            #[cfg(not(target_os = "macos"))]
            let menu_bar_height = px(28.0);
            #[cfg(target_os = "macos")]
            let menu_bar_height = px(0.0);
            let top_offset = tab_bar_height + menu_bar_height;
            let viewport_height = window.viewport_size().height;

            let char_pos = self.mouse_pos_to_char_pos(event.position, window, cx);
            let drag_mode = self.drag_selection_mode.clone();
            self.workspace.update(cx, |w, cx| {
                let line_height = w.config.line_height;
                let word_wrap = w.config.word_wrap;
                let tab_size = w.config.tab_size;

                let editor = match w.active_editor_mut() {
                    Some(e) => e,
                    None => return,
                };

                // Auto-scroll when dragging near top or bottom
                let max_scroll_row = self.max_scroll_row(editor, line_height, word_wrap, tab_size, viewport_height);
                if event.position.y < top_offset + px(24.0) && editor.scroll_row > 0 {
                    editor.scroll_row = editor.scroll_row.saturating_sub(1);
                } else if event.position.y > viewport_height - px(24.0) && editor.scroll_row < max_scroll_row {
                    editor.scroll_row += 1;
                }

                match drag_mode {
                    DragSelectionMode::Char => {
                        if editor.selection_anchor.is_none() {
                            editor.selection_anchor = Some(editor.cursor);
                        }
                        editor.cursor = char_pos;
                        editor.update_selection();
                    }
                    DragSelectionMode::Word(anchor_range) => {
                        editor.select_word(char_pos);
                        let cur_range = editor.selection.clone().unwrap_or(char_pos..char_pos);
                        let start = anchor_range.start.min(cur_range.start);
                        let end = anchor_range.end.max(cur_range.end);
                        if cur_range.start < anchor_range.start {
                            editor.selection_anchor = Some(end);
                            editor.cursor = start;
                        } else {
                            editor.selection_anchor = Some(start);
                            editor.cursor = end;
                        }
                        editor.selection = if start < end { Some(start..end) } else { None };
                    }
                    DragSelectionMode::Line(anchor_range) => {
                        let (line, _) = editor.char_to_line_col(char_pos);
                        let line_start = editor.rope.line_to_char(line);
                        let line_end = if line + 1 < editor.line_count() {
                            editor.rope.line_to_char(line + 1)
                        } else {
                            editor.rope.len_chars()
                        };
                        let start = anchor_range.start.min(line_start);
                        let end = anchor_range.end.max(line_end);
                        if line_start < anchor_range.start {
                            editor.selection_anchor = Some(end);
                            editor.cursor = start;
                        } else {
                            editor.selection_anchor = Some(start);
                            editor.cursor = end;
                        }
                        editor.selection = if start < end { Some(start..end) } else { None };
                    }
                }
                cx.notify();
            });
        }
    }

    fn handle_mouse_up(&mut self, _event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let was_scrollbar_drag = self.scrollbar_drag.take().is_some();
        self.is_mouse_down = false;
        self.drag_selection_mode = DragSelectionMode::Char;
        if self.workspace.read(cx).modal_open {
            cx.notify();
            return;
        }
        if was_scrollbar_drag {
            cx.notify();
            return;
        }
        self.workspace.update(cx, |w, cx| {
            let vi_mode_enabled = w.config.vi_mode;
            if let Some(editor) = w.active_editor_mut() {
                if editor.vi_mode == zee_core::ViMode::VisualBlock {
                    if let Some(anchor) = editor.selection_anchor {
                        if anchor == editor.cursor {
                            // Clicked without dragging: clear block selection
                            editor.selection = None;
                            editor.selection_anchor = None;
                            editor.vi_mode = if vi_mode_enabled { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                        }
                    } else {
                        editor.vi_mode = if vi_mode_enabled { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                    }
                } else if editor.selection.is_none() {
                    editor.selection_anchor = None;
                }
            }
            cx.notify();
        });
    }

    pub fn max_scroll_row(
        &self,
        editor: &zee_core::buffer::Editor,
        line_height: f32,
        word_wrap: bool,
        tab_size: usize,
        viewport_height: Pixels,
    ) -> usize {
        let line_height_px = px(line_height);
        let tab_bar_height = px(36.0);
        #[cfg(not(target_os = "macos"))]
        let menu_bar_height = px(28.0);
        #[cfg(target_os = "macos")]
        let menu_bar_height = px(0.0);

        let chrome_height = tab_bar_height + menu_bar_height + px(26.0);
        let editor_height = (viewport_height - chrome_height).max(line_height_px);
        let visible_lines = (editor_height / line_height_px).floor().max(1.0) as usize;

        let line_count = editor.line_count();
        if !word_wrap {
            line_count.saturating_sub(visible_lines)
        } else {
            let mut total_vrows = 0;
            let mut target_line = 0;
            for l in (0..line_count).rev() {
                let vrows = editor.wrap_line_px(
                    l,
                    self.last_wrap_width_px,
                    self.ascii_width_px,
                    self.cjk_width_px,
                    tab_size,
                ).len().max(1);
                total_vrows += vrows;
                if total_vrows >= visible_lines {
                    // If adding line `l` overshoots `visible_lines`, start at `l + 1` so
                    // the bottom visual rows of the final wrapped line remain reachable.
                    target_line = if total_vrows > visible_lines && l + 1 < line_count {
                        l + 1
                    } else {
                        l
                    };
                    break;
                }
            }
            target_line
        }
    }

    fn handle_scroll(&mut self, event: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.read(cx).modal_open {
            return;
        }
        let line_height_px = px(self.workspace.read(cx).config.line_height);
        let char_width_px = px(self.ascii_width_px.max(1.0));
        let viewport_height = window.viewport_size().height;

        self.workspace.update(cx, |w, cx| {
            let line_height = w.config.line_height;
            let word_wrap = w.config.word_wrap;
            let tab_size = w.config.tab_size;

            let editor = match w.active_editor_mut() {
                Some(e) => e,
                None => return,
            };
            let max_scroll_row = self.max_scroll_row(editor, line_height, word_wrap, tab_size, viewport_height);
            let delta = event.delta.pixel_delta(line_height_px);
            
            // Vertical scroll
            if delta.y != px(0.0) {
                let rows = (delta.y / line_height_px).floor() as i32;
                if rows > 0 {
                    editor.scroll_row = editor.scroll_row.saturating_sub(rows as usize);
                } else {
                    editor.scroll_row = (editor.scroll_row + (-rows) as usize).min(max_scroll_row);
                }
            }

            // Horizontal scroll - only when word_wrap is false
            if !word_wrap && delta.x != px(0.0) {
                let cols = (delta.x / char_width_px).floor() as i32;
                if cols > 0 {
                    editor.scroll_col = editor.scroll_col.saturating_sub(cols as usize);
                } else {
                    editor.scroll_col += (-cols) as usize;
                }
            }
            cx.notify();
        });
    }
    /// Converts a UTF-16 code-unit range (used by GPUI's `EntityInputHandler`) into a clamped,
    /// valid Unicode scalar (`char`) range on `editor.rope`.
    pub(crate) fn editor_utf16_range_to_char_range(
        editor: &zee_core::buffer::Editor,
        range_utf16: std::ops::Range<usize>,
    ) -> std::ops::Range<usize> {
        let total_u16 = editor.rope.len_utf16_cu();
        let s = editor.rope.utf16_cu_to_char(range_utf16.start.min(total_u16));
        let e = editor.rope.utf16_cu_to_char(range_utf16.end.min(total_u16));
        s.min(e)..s.max(e)
    }

    /// Converts a Unicode scalar (`char`) range on `editor.rope` into a UTF-16 code-unit range.
    pub(crate) fn editor_char_range_to_utf16_range(
        editor: &zee_core::buffer::Editor,
        range_char: std::ops::Range<usize>,
    ) -> std::ops::Range<usize> {
        let total_chars = editor.rope.len_chars();
        let s = editor.rope.char_to_utf16_cu(range_char.start.min(total_chars));
        let e = editor.rope.char_to_utf16_cu(range_char.end.min(total_chars));
        s.min(e)..s.max(e)
    }

    /// Resolves an incoming GPUI `replacement_range` (UTF-16) into the actual document `char` range
    /// to delete before inserting committed text.
    ///
    /// Because `EditorView` renders IME preedit text as a virtual overlay without inserting it
    /// into `editor.rope`, any portion of `replacement_range` that lies inside `preedit_range_utf16`
    /// does NOT exist in `rope` and must NOT be deleted (otherwise committing IME at EOF panics
    /// and committing mid-document deletes real text after the cursor).
    pub(crate) fn resolve_ime_replacement_char_range(
        editor: &zee_core::buffer::Editor,
        replacement_range_utf16: Option<std::ops::Range<usize>>,
        preedit_range_utf16: Option<&std::ops::Range<usize>>,
    ) -> Option<std::ops::Range<usize>> {
        let r = replacement_range_utf16?;
        let real_u16 = if let Some(pr) = preedit_range_utf16 {
            if r.start >= pr.start && r.end <= pr.end {
                // Entire replacement range is virtual preedit text -> nothing in `rope` to delete.
                return None;
            } else if r.start < pr.start && r.end > pr.start {
                // Replacement spans real text before preedit plus virtual preedit -> only delete
                // the real prefix before `pr.start`.
                r.start..pr.start
            } else {
                r
            }
        } else {
            r
        };
        let char_range = Self::editor_utf16_range_to_char_range(editor, real_u16);
        if char_range.start < char_range.end {
            Some(char_range)
        } else {
            None
        }
    }
}

impl EntityInputHandler for EditorView {
    fn text_for_range(&mut self, range: std::ops::Range<usize>, actual_range: &mut Option<std::ops::Range<usize>>, _window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let workspace = self.workspace.read(cx);
        if let Some(cmd) = &workspace.vi_cmd {
            let u16_chars: Vec<u16> = cmd.encode_utf16().collect();
            if range.start > range.end || range.end > u16_chars.len() {
                return None;
            }
            *actual_range = Some(range.clone());
            return String::from_utf16(&u16_chars[range.start..range.end]).ok();
        }
        if let (Some(pr), Some(preedit)) = (&self.preedit_range, &self.preedit_text) {
            if range == *pr {
                *actual_range = Some(pr.clone());
                return Some(preedit.clone());
            }
        }
        let editor = workspace.active_editor()?;
        let total_u16 = editor.rope.len_utf16_cu();
        if range.start > range.end || range.start > total_u16 {
            return None;
        }
        let clamped_u16 = range.start..range.end.min(total_u16);
        let char_range = Self::editor_utf16_range_to_char_range(editor, clamped_u16);
        let actual_u16 = Self::editor_char_range_to_utf16_range(editor, char_range.clone());
        *actual_range = Some(actual_u16);
        Some(editor.rope.slice(char_range).to_string())
    }

    fn selected_text_range(&mut self, ignore_disabled_input: bool, _window: &mut Window, cx: &mut Context<Self>) -> Option<UTF16Selection> {
        let workspace = self.workspace.read(cx);
        let vi_mode_enabled = workspace.config.vi_mode;
        let in_vi_cmd = vi_mode_enabled && workspace.vi_cmd.is_some();
        if in_vi_cmd {
            let cmd_len = workspace.vi_cmd.as_ref().map(|s| s.encode_utf16().count()).unwrap_or(0);
            return Some(UTF16Selection {
                range: cmd_len..cmd_len,
                reversed: false,
            });
        }

        let editor = workspace.active_editor()?;
        let is_insert = editor.vi_mode == zee_core::ViMode::Insert;
        let input_enabled = !vi_mode_enabled || is_insert || self.pending_r;

        if !ignore_disabled_input && !input_enabled {
            return None;
        }

        if let Some(ref pr) = self.preedit_range {
            return Some(UTF16Selection {
                range: pr.end..pr.end,
                reversed: false,
            });
        }
        
        let char_range = editor.selection.clone().unwrap_or(editor.cursor..editor.cursor);
        let range = Self::editor_char_range_to_utf16_range(editor, char_range);
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<std::ops::Range<usize>> {
        self.preedit_range.clone()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.preedit_text = None;
        self.preedit_range = None;
        self.workspace.update(cx, |w, cx| {
            w.vi_cmd_preedit = None;
            cx.notify();
        });
        cx.notify();
    }

    fn accepts_text_input(&self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        let workspace = self.workspace.read(cx);
        if workspace.modal_open {
            return false;
        }
        if workspace.config.vi_mode && workspace.vi_cmd.is_some() {
            return true;
        }
        if workspace.active_editor().map(|e| e.read_only).unwrap_or(false) {
            return false;
        }
        if !workspace.config.vi_mode {
            return true;
        }
        let is_insert = workspace.active_editor().map(|e| e.vi_mode == zee_core::ViMode::Insert).unwrap_or(true);
        is_insert || self.pending_r
    }

    fn replace_text_in_range(&mut self, replacement_range: Option<std::ops::Range<usize>>, text: &str, _window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.read(cx).modal_open {
            return;
        }
        if self.ignore_next_text_input {
            self.ignore_next_text_input = false;
            return;
        }

        let vi_mode_enabled = self.workspace.read(cx).config.vi_mode;
        let in_vi_cmd = vi_mode_enabled && self.workspace.read(cx).vi_cmd.is_some();
        let is_normal_or_visual = self.workspace.read(cx).active_editor().map(|e| e.vi_mode != zee_core::ViMode::Insert).unwrap_or(false);

        if in_vi_cmd {
            self.workspace.update(cx, |w, cx| {
                if let Some(cmd) = &mut w.vi_cmd {
                    cmd.push_str(text);
                }
                w.vi_cmd_preedit = None;
                cx.notify();
            });
            self.preedit_text = None;
            self.preedit_range = None;
            cx.notify();
            return;
        }

        if vi_mode_enabled && is_normal_or_visual && self.pending_r {
            self.pending_r = false;
            self.preedit_range = None;
            self.preedit_text = None;
            if !text.is_empty() {
                self.workspace.update(cx, |w, cx| {
                    let did_edit = if let Some(editor) = w.active_editor_mut() {
                        if !editor.read_only && editor.cursor < editor.rope.len_chars() {
                            let (line, col) = editor.char_to_line_col(editor.cursor);
                            let max_col = editor.get_line_max_col(line);
                            if col < max_col {
                                let pos = editor.cursor;
                                editor.with_undo_group(|ed| {
                                    ed.delete(pos..pos + 1);
                                    ed.insert(pos, text);
                                });
                                editor.cursor = pos;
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
            }
            return;
        }

        if vi_mode_enabled && is_normal_or_visual && !self.pending_r {
            self.preedit_text = None;
            self.preedit_range = None;
            cx.notify();
            return;
        }

        let prev_preedit_range = self.preedit_range.take();
        self.preedit_text = None;

        self.workspace.update(cx, |w, cx| {
            let vi_mode_enabled = w.config.vi_mode;
            let auto_close = w.config.auto_close_brackets;
            let did_edit = if let Some(editor) = w.active_editor_mut() {
                if editor.read_only {
                    false
                } else {
                    let real_replace_range = Self::resolve_ime_replacement_char_range(
                        editor,
                        replacement_range,
                        prev_preedit_range.as_ref(),
                    );
                    if editor.vi_mode == zee_core::ViMode::VisualBlock {
                        editor.with_undo_group(|ed| {
                            ed.delete_visual_block();
                            ed.vi_mode = if vi_mode_enabled { zee_core::ViMode::Normal } else { zee_core::ViMode::Insert };
                            ed.insert(ed.cursor, text);
                        });
                    } else if let Some(range) = real_replace_range {
                        editor.with_undo_group(|ed| {
                            ed.delete(range);
                            ed.insert(ed.cursor, text);
                        });
                    } else {
                        editor.insert_with_auto_close(text, auto_close && !self.pending_r);
                    }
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

    fn replace_and_mark_text_in_range(&mut self, range_to_replace: Option<std::ops::Range<usize>>, text: &str, _marked_range: Option<std::ops::Range<usize>>, _window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.read(cx).modal_open {
            return;
        }
        if self.ignore_next_text_input {
            self.ignore_next_text_input = false;
            return;
        }

        let vi_mode_enabled = self.workspace.read(cx).config.vi_mode;
        let in_vi_cmd = vi_mode_enabled && self.workspace.read(cx).vi_cmd.is_some();
        let is_normal_or_visual = self.workspace.read(cx).active_editor().map(|e| e.vi_mode != zee_core::ViMode::Insert).unwrap_or(false);

        if in_vi_cmd {
            if text.is_empty() {
                self.unmark_text(_window, cx);
                return;
            }
            let cmd_len = self.workspace.read(cx).vi_cmd.as_ref().map(|s| s.encode_utf16().count()).unwrap_or(0);
            let text_u16_len = text.encode_utf16().count();
            self.preedit_text = Some(text.to_string());
            self.preedit_range = Some(cmd_len..cmd_len + text_u16_len);
            self.workspace.update(cx, |w, cx| {
                w.vi_cmd_preedit = Some(text.to_string());
                cx.notify();
            });
            cx.notify();
            return;
        }

        if vi_mode_enabled && is_normal_or_visual {
            self.preedit_text = None;
            self.preedit_range = None;
            cx.notify();
            return;
        }

        if text.is_empty() {
            self.unmark_text(_window, cx);
            return;
        }
        
        let workspace = self.workspace.read(cx);
        let editor = match workspace.active_editor() {
            Some(e) => e,
            None => return,
        };
        let cursor_u16 = editor
            .rope
            .char_to_utf16_cu(editor.cursor.min(editor.rope.len_chars()));
        let start_u16 = range_to_replace
            .map(|r| r.start.min(editor.rope.len_utf16_cu()))
            .unwrap_or(cursor_u16);
        let text_u16_len = text.encode_utf16().count();
        
        self.preedit_text = Some(text.to_string());
        self.preedit_range = Some(start_u16..start_u16 + text_u16_len);
        cx.notify();
    }

    fn bounds_for_range(&mut self, range_utf16: std::ops::Range<usize>, bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let workspace = self.workspace.read(cx);
        let vi_mode_enabled = workspace.config.vi_mode;
        let in_vi_cmd = vi_mode_enabled && workspace.vi_cmd.is_some();

        if in_vi_cmd {
            use unicode_width::UnicodeWidthChar;
            let window_left = if workspace.sidebar_visible && workspace.config.sidebar_position == "left" {
                bounds.origin.x - px(240.0)
            } else {
                bounds.origin.x
            };
            let cmd_text = workspace.vi_cmd.as_deref().unwrap_or("");
            let mono_char_width = 12.0 * 0.6; // approx 7.2px per ASCII char at text_size 12.0
            let mut visual_cols = 0.0;
            for c in cmd_text.chars() {
                let w = UnicodeWidthChar::width(c).unwrap_or(1);
                visual_cols += w as f32;
            }
            let cmd_x = window_left + px(12.0) + px(visual_cols * mono_char_width);
            let cmd_y = bounds.bottom() + px(24.0);
            let preedit_w = (range_utf16.end.saturating_sub(range_utf16.start)).max(1) as f32 * mono_char_width;

            return Some(Bounds {
                origin: Point::new(cmd_x, cmd_y),
                size: Size::new(px(preedit_w), px(22.0)),
            });
        }

        let editor = workspace.active_editor()?;
        
        let line_height = px(workspace.config.line_height);
        let gutter_width = if workspace.config.line_numbers { px(52.0) } else { px(0.0) };
        let text_left_padding = if workspace.config.line_numbers { TEXT_AREA_LEFT_PADDING } else { px(0.0) };
        let char_width = px(self.ascii_width_px.max(1.0));

        let start_char = editor
            .rope
            .utf16_cu_to_char(range_utf16.start.min(editor.rope.len_utf16_cu()));
        let (line, col) = editor.char_to_line_col(start_char);
        
        if line < editor.scroll_row {
            return None;
        }

        let word_wrap = workspace.config.word_wrap;
        let tab_size = workspace.config.tab_size;

        let (visual_row, visual_x) = {
            let line_str = Self::strip_line_endings(editor.rope.line(line).to_string());
            if !word_wrap {
                let vr = line - editor.scroll_row;
                if col < editor.scroll_col {
                    return None;
                }
                let line_len = line_str.chars().count();
                let (cursor_x, _) = self.measure_cursor_in_visual_line(
                    line,
                    col,
                    &(0..line_len),
                    &line_str,
                    workspace,
                    editor,
                    _window,
                );
                let scroll_offset_px = editor.scroll_col as f32 * self.ascii_width_px;
                (vr, px((cursor_x - scroll_offset_px).max(0.0)))
            } else {
                let mut vrow = 0;
                for l in editor.scroll_row..line {
                    let wraps = editor.wrap_line_px(
                        l,
                        self.last_wrap_width_px,
                        self.ascii_width_px,
                        self.cjk_width_px,
                        tab_size,
                    );
                    vrow += wraps.len();
                }
                let wraps = editor.wrap_line_px(
                    line,
                    self.last_wrap_width_px,
                    self.ascii_width_px,
                    self.cjk_width_px,
                    tab_size,
                );
                let wraps_len = wraps.len();
                let mut found = false;
                let mut target_vx = 0.0;
                for (v_idx, r) in wraps.into_iter().enumerate() {
                    if col >= r.start && (col < r.end || v_idx == wraps_len.saturating_sub(1)) {
                        vrow += v_idx;
                        let (cx_px, _) = self.measure_cursor_in_visual_line(
                            line,
                            col,
                            &r,
                            &line_str,
                            workspace,
                            editor,
                            _window,
                        );
                        target_vx = cx_px;
                        found = true;
                        break;
                    }
                }
                if !found { (vrow, px(0.0)) } else { (vrow, px(target_vx)) }
            }
        };

        let origin_x = bounds.origin.x + gutter_width + text_left_padding + visual_x;
        let origin_y = bounds.origin.y + (line_height * visual_row as f32);

        Some(Bounds {
            origin: Point::new(origin_x, origin_y),
            size: Size::new(char_width * (range_utf16.end.saturating_sub(range_utf16.start)).max(1) as f32, line_height),
        })
    }

    fn character_index_for_point(&mut self, _point: Point<Pixels>, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        None
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        let theme = &workspace.theme;

        if workspace.editors.is_empty() {
            let (new_tab_hint, new_win_hint, open_hint) =
                Self::empty_state_shortcuts(cfg!(target_os = "macos"));
            return div()
                .track_focus(&self.focus_handle)
                .key_context("Editor")
                .w_full()
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .bg(led_color_to_gpui(theme.editor.background))
                .text_color(with_alpha(led_color_to_gpui(theme.editor.foreground), 0.4))
                .font_family(crate::widgets::ui_font_family())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(with_alpha(led_color_to_gpui(theme.editor.foreground), 0.6))
                                .child("zee")
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(new_tab_hint)
                                .child("•")
                                .child(new_win_hint)
                                .child("•")
                                .child(open_hint)
                        )
                )
                .into_any_element();
        }

        let editor = workspace.active_editor().unwrap();
        let font_size_val = workspace.config.font_size;
        let font_size = px(font_size_val);
        let line_height = px(workspace.config.line_height);

        let gutter_width = if workspace.config.line_numbers { px(52.0) } else { px(0.0) };
        let text_left_padding = if workspace.config.line_numbers { TEXT_AREA_LEFT_PADDING } else { px(0.0) };
        let sidebar_width = if workspace.sidebar_visible { px(240.0) } else { px(0.0) };

        if self.last_font_config.0 != workspace.config.font_family
            || (self.last_font_config.1 - font_size_val).abs() > f32::EPSILON
        {
            let (font_family, ascii_width, cjk_width) = Self::measure_editor_font_metrics(
                workspace.config.font_family.as_deref(),
                font_size_val,
                cx,
            );
            self.font_family = font_family;
            self.ascii_width_px = ascii_width;
            self.cjk_width_px = cjk_width;
            self.last_font_config = (workspace.config.font_family.clone(), font_size_val);
        }
        let font_family = self.font_family.clone();
        let ascii_width = self.ascii_width_px;
        let viewport_width = window.viewport_size().width;
        let available_width_px = (viewport_width - sidebar_width - gutter_width - text_left_padding - px(16.0)).max(px(100.0));
        let available_width_val: f32 = available_width_px / px(1.0);
        self.last_wrap_width_px = available_width_val;
        let wrap_cols = ((available_width_px / px(ascii_width)).floor() as usize).max(20);
        self.last_wrap_cols = wrap_cols;

        let focus_handle = self.focus_handle.clone();
        let entity = cx.entity().clone();

        div()
            .track_focus(&self.focus_handle)
            .key_context("Editor")
            .on_key_down(cx.listener(|this, event, window, cx| {
                this.handle_key_down(event, window, cx);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event, window, cx| {
                this.handle_mouse_down(event, window, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, event, window, cx| {
                this.handle_mouse_up(event, window, cx);
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, event, window, cx| {
                this.handle_mouse_up(event, window, cx);
            }))
            .on_mouse_move(cx.listener(|this, event, window, cx| {
                this.handle_mouse_move(event, window, cx);
            }))
            .on_scroll_wheel(cx.listener(|this, event, window, cx| {
                this.handle_scroll(event, window, cx);
            }))
            .w_full()
            .h_full()
            .relative()
            .bg(led_color_to_gpui(theme.editor.background))
            .text_color(led_color_to_gpui(theme.editor.foreground))
            .text_size(font_size)
            .line_height(line_height)
            .font_family(font_family.clone())
            .child(
                canvas(
                    move |_bounds, _window, _cx| {
                        
                    },
                    move |bounds, (), window, cx| {
                        entity.update(cx, |this, _| {
                            this.last_bounds = Some(bounds);
                        });
                        if focus_handle.is_focused(window) {
                            window.handle_input(&focus_handle, ElementInputHandler::new(bounds, entity.clone()), cx);
                        }
                    }
                )
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h_full()
            )
            .child(
                div()
                    .w_full()
                    .h_full()
                    .font_family(font_family)
                    .child(self.render_lines(workspace, editor, window))
            )
            .child(self.render_scrollbar(workspace, editor, window, cx))
            .into_any_element()
    }
}

impl EditorView {
    pub(crate) fn empty_state_shortcuts(is_macos: bool) -> (&'static str, &'static str, &'static str) {
        if is_macos {
            ("⌘T : New Tab", "⌘N : New Window", "⌘O : Open File")
        } else {
            ("Ctrl+T : New Tab", "Ctrl+N : New Window", "Ctrl+O : Open File")
        }
    }

    /// Resolves the underline cursor width when IME is active in insert mode:
    /// - Over an existing character: matches that character's measured width (half-width for ASCII, full-width for CJK).
    /// - At end-of-line / empty line (`None`): uses full-width CJK advance (`cjk_width_px`), since Japanese input is expected.
    pub(crate) fn resolve_ime_underline_width(
        measured_char_w: Option<f32>,
        cjk_width_px: f32,
        ascii_width_px: f32,
    ) -> f32 {
        measured_char_w.unwrap_or_else(|| {
            if cjk_width_px > 0.0 {
                cjk_width_px
            } else {
                ascii_width_px.max(8.0) * 2.0
            }
        })
    }

    fn strip_line_endings(mut line_str: String) -> String {
        if line_str.ends_with('\n') {
            line_str.pop();
            if line_str.ends_with('\r') {
                line_str.pop();
            }
        } else if line_str.ends_with('\r') {
            line_str.pop();
        }
        line_str
    }

    pub(crate) fn slice_visual_line<'a>(line_str: &'a str, range: &std::ops::Range<usize>) -> (usize, usize, &'a str) {
        let char_offsets: Vec<usize> = line_str.char_indices().map(|(b, _)| b).collect();
        let total_chars = char_offsets.len();
        let byte_start = if range.start >= total_chars {
            line_str.len()
        } else {
            char_offsets[range.start]
        };
        let byte_end = if range.end >= total_chars {
            line_str.len()
        } else {
            char_offsets[range.end]
        };
        let byte_end = byte_end.max(byte_start);
        (byte_start, byte_end, &line_str[byte_start..byte_end])
    }

    fn build_visual_line_runs(
        &self,
        line_idx: usize,
        range: &std::ops::Range<usize>,
        byte_start: usize,
        v_text: &str,
        workspace: &Workspace,
        editor: &zee_core::buffer::Editor,
    ) -> Vec<TextRun> {
        Self::build_visual_line_runs_for_font(
            &self.font_family,
            line_idx,
            range,
            byte_start,
            v_text,
            &workspace.theme,
            editor,
        )
    }

    pub(crate) fn build_visual_line_runs_for_font(
        font_family: &SharedString,
        line_idx: usize,
        range: &std::ops::Range<usize>,
        byte_start: usize,
        v_text: &str,
        theme: &Theme,
        editor: &zee_core::buffer::Editor,
    ) -> Vec<TextRun> {
        if v_text.is_empty() {
            return Vec::new();
        }

        let default_fg = led_color_to_gpui(theme.editor.foreground);
        let sel_bg = with_alpha(led_color_to_gpui(theme.editor.selection), 0.75);

        let v_len_chars = v_text.chars().count();
        let line_start_char = editor.rope.line_to_char(line_idx);
        let v_start_char = line_start_char + range.start;
        let v_end_char = line_start_char + range.end;

        let global_selection = if editor.vi_mode == zee_core::ViMode::VisualBlock {
            let ranges = editor.get_visual_block_ranges();
            ranges.into_iter().find(|r| {
                (r.start < v_end_char && r.end > v_start_char)
                    || (r.start >= v_start_char && r.start <= v_end_char)
            })
        } else {
            editor.selection.clone()
        };

        let v_selection: Option<std::ops::Range<usize>> = if let Some(ref sel) = global_selection {
            let sel_min = sel.start.min(sel.end);
            let sel_max = sel.start.max(sel.end);
            if sel_min < v_end_char && sel_max > v_start_char {
                let s = sel_min.saturating_sub(v_start_char).min(v_len_chars);
                let e = sel_max.saturating_sub(v_start_char).min(v_len_chars);
                if s < e { Some(s..e) } else { None }
            } else {
                None
            }
        } else {
            None
        };

        let tokens = editor.line_tokens.get(line_idx).and_then(|t| t.as_ref());
        let font = gpui::font(font_family.clone());
        let mut runs: Vec<TextRun> = Vec::new();
        let mut tok_idx = 0;

        for (char_idx, (rel_byte, ch)) in v_text.char_indices().enumerate() {
            let abs_byte = byte_start + rel_byte;
            let (is_bold, fg_color) = if let Some(toks) = tokens {
                while tok_idx < toks.len() && toks[tok_idx].byte_range.end <= abs_byte {
                    tok_idx += 1;
                }
                if tok_idx < toks.len() && toks[tok_idx].byte_range.start <= abs_byte {
                    if toks[tok_idx].token == TokenType::Bold {
                        let t_start = toks[tok_idx].byte_range.start;
                        let t_end = toks[tok_idx].byte_range.end;
                        let is_marker = (t_end >= t_start + 4) && (abs_byte < t_start + 2 || abs_byte >= t_end - 2);
                        if is_marker {
                            (false, Self::token_color_for_theme(TokenType::Comment, theme))
                        } else {
                            (true, Self::token_color_for_theme(TokenType::Bold, theme))
                        }
                    } else {
                        (false, Self::token_color_for_theme(toks[tok_idx].token, theme))
                    }
                } else {
                    (false, default_fg)
                }
            } else {
                (false, default_fg)
            };

            let mut char_font = font.clone();
            if is_bold {
                char_font.weight = gpui::FontWeight::BOLD;
            }

            let is_selected = v_selection
                .as_ref()
                .map(|sel| char_idx >= sel.start && char_idx < sel.end)
                .unwrap_or(false);
            let bg_color = if is_selected {
                Some(Hsla::from(sel_bg))
            } else {
                None
            };
            let fg_hsla = Hsla::from(fg_color);
            let ch_len = ch.len_utf8();

            if let Some(last) = runs.last_mut() {
                if last.color == fg_hsla && last.background_color == bg_color && last.font == char_font {
                    last.len += ch_len;
                    continue;
                }
            }
            runs.push(TextRun {
                len: ch_len,
                font: char_font,
                color: fg_hsla,
                background_color: bg_color,
                underline: None,
                strikethrough: None,
            });
        }

        runs
    }

    fn layout_visual_line(
        &self,
        line_idx: usize,
        range: &std::ops::Range<usize>,
        line_str: &str,
        workspace: &Workspace,
        editor: &zee_core::buffer::Editor,
        window: &Window,
    ) -> (String, std::sync::Arc<LineLayout>) {
        let (byte_start, _byte_end, v_text) = Self::slice_visual_line(line_str, range);
        let runs = self.build_visual_line_runs(line_idx, range, byte_start, v_text, workspace, editor);
        let font_size = px(workspace.config.font_size);
        let layout = window.text_system().layout_line(v_text, font_size, &runs, None);
        (v_text.to_string(), layout)
    }

    fn measure_cursor_in_visual_line(
        &self,
        line_idx: usize,
        cursor_col: usize,
        range: &std::ops::Range<usize>,
        line_str: &str,
        workspace: &Workspace,
        editor: &zee_core::buffer::Editor,
        window: &Window,
    ) -> (f32, Option<f32>) {
        let (v_text, layout) = self.layout_visual_line(line_idx, range, line_str, workspace, editor, window);
        let v_cursor_char = cursor_col.saturating_sub(range.start);
        Self::cursor_metrics_from_layout(&v_text, &layout, v_cursor_char)
    }

    pub(crate) fn cursor_metrics_from_layout(
        v_text: &str,
        layout: &LineLayout,
        v_cursor_char: usize,
    ) -> (f32, Option<f32>) {
        let mut chars = v_text.char_indices().skip(v_cursor_char);
        match chars.next() {
            Some((byte_offset, ch)) => {
                let x0 = layout.x_for_index(byte_offset) / px(1.0);
                let x1 = layout.x_for_index(byte_offset + ch.len_utf8()) / px(1.0);
                let w = (x1 - x0).max(0.0);
                (x0, if w > 0.0 { Some(w) } else { None })
            }
            None => {
                let x0 = layout.x_for_index(v_text.len()) / px(1.0);
                (x0, None)
            }
        }
    }

    fn render_scrollbar(
        &self,
        workspace: &Workspace,
        editor: &zee_core::buffer::Editor,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let (_track_top, track_height) = self.get_track_bounds(window);
        let line_count = editor.line_count().max(1);
        let line_height_px = px(workspace.config.line_height);
        let visible_lines = (track_height / line_height_px).floor().max(1.0);

        let max_scroll_row = self.max_scroll_row(
            editor,
            workspace.config.line_height,
            workspace.config.word_wrap,
            workspace.config.tab_size,
            window.viewport_size().height,
        );

        if max_scroll_row == 0 {
            return div().w_0().h_0().into_any_element();
        }

        let ratio = (visible_lines / line_count as f32).clamp(0.04, 0.95);
        let thumb_height = (track_height * ratio).max(px(24.0)).min(track_height);
        let scrollable_track = (track_height - thumb_height).max(px(0.0));
        let scroll_ratio = (editor.scroll_row as f32 / max_scroll_row as f32).clamp(0.0, 1.0);
        let thumb_top = scrollable_track * scroll_ratio;

        let theme = &workspace.theme;
        let is_dragging = self.scrollbar_drag.is_some();
        let thumb_color = with_alpha(
            led_color_to_gpui(theme.ui.status_bar_fg),
            if is_dragging { 0.55 } else { 0.28 },
        );
        let thumb_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.55);
        let track_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.08);

        div()
            .id("editor-scrollbar")
            .absolute()
            .top_0()
            .right_0()
            .w(px(14.0))
            .h_full()
            .cursor_default()
            .hover(move |s| s.bg(track_hover))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.handle_scrollbar_mouse_down(event, window, cx);
            }))
            .child(
                div()
                    .absolute()
                    .right(px(3.0))
                    .w(px(8.0))
                    .top(thumb_top)
                    .h(thumb_height)
                    .rounded_full()
                    .bg(thumb_color)
                    .hover(move |s| s.bg(thumb_hover))
            )
            .into_any_element()
    }

    fn render_lines(&self, workspace: &Workspace, editor: &zee_core::buffer::Editor, window: &Window) -> impl IntoElement {
        let line_count = editor.line_count();
        let scroll_row = editor.scroll_row;
        let word_wrap = workspace.config.word_wrap;
        let tab_size = workspace.config.tab_size;
        let matching_brackets: Option<((usize, usize), (usize, usize))> = editor
            .matching_bracket_pair()
            .map(|(a, b)| (editor.char_to_line_col(a), editor.char_to_line_col(b)));

        let mut rows = Vec::new();
        let max_visual_rows = 100;

        for line_idx in scroll_row..line_count {
            if rows.len() >= max_visual_rows {
                break;
            }
            if word_wrap {
                let wraps = editor.wrap_line_px(
                    line_idx,
                    self.last_wrap_width_px,
                    self.ascii_width_px,
                    self.cjk_width_px,
                    tab_size,
                );
                let wraps_len = wraps.len();
                for (v_idx, range) in wraps.into_iter().enumerate() {
                    rows.push(self.render_visual_line(line_idx, v_idx, wraps_len, range, matching_brackets, workspace, editor, window).into_any_element());
                    if rows.len() >= max_visual_rows {
                        break;
                    }
                }
            } else {
                let len = editor.line(line_idx).len_chars();
                rows.push(self.render_visual_line(line_idx, 0, 1, 0..len, matching_brackets, workspace, editor, window).into_any_element());
            }
        }

        div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .children(rows)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_visual_line(
        &self,
        line_idx: usize,
        v_idx: usize,
        wraps_len: usize,
        range: std::ops::Range<usize>,
        matching_brackets: Option<((usize, usize), (usize, usize))>,
        workspace: &Workspace,
        editor: &zee_core::buffer::Editor,
        window: &Window,
    ) -> impl IntoElement {
        let theme = &workspace.theme;
        let word_wrap = workspace.config.word_wrap;
        let line_height = px(workspace.config.line_height);
        let char_width = self.ascii_width_px;

        let line = editor.rope.line(line_idx);
        let raw_line_str = line.to_string();
        let eol_marker: Option<&'static str> = if raw_line_str.ends_with("\r\n") {
            Some("␍↵")
        } else if raw_line_str.ends_with('\n') {
            Some("↵")
        } else if raw_line_str.ends_with('\r') {
            Some("␍")
        } else {
            None
        };
        let line_str = Self::strip_line_endings(raw_line_str);

        let (cursor_line, _) = editor.char_to_line_col(editor.cursor);
        let is_cursor_line = line_idx == cursor_line;

        let editor_bg = led_color_to_gpui(theme.editor.background);
        let bg: Rgba = if is_cursor_line {
            theme.editor.current_line.map(led_color_to_gpui).unwrap_or(editor_bg)
        } else {
            editor_bg
        };

        let gutter_width = if workspace.config.line_numbers { px(52.0) } else { px(0.0) };
        let text_left_padding = if workspace.config.line_numbers { TEXT_AREA_LEFT_PADDING } else { px(0.0) };
        let gutter_border = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.2);

        div()
            .w_full()
            .h(line_height)
            .flex()
            .flex_row()
            .bg(bg)
            .text_color(led_color_to_gpui(theme.editor.foreground))
            .when(workspace.config.line_numbers, |d| {
                d.child(
                    div()
                        .flex_none()
                        .w(gutter_width)
                        .h(line_height)
                        .flex()
                        .items_center()
                        .justify_end()
                        .px_2p5()
                        .border_r_1()
                        .border_color(gutter_border)
                        .text_color(led_color_to_gpui(theme.editor.line_number))
                        .font_family(self.font_family.clone())
                        .child(
                            if v_idx == 0 {
                                (line_idx + 1).to_string()
                            } else {
                                "".to_string()
                            }
                        )
                )
            })
            .child(
                div()
                    .flex_grow()
                    .h(line_height)
                    .relative()
                    .overflow_hidden()
                    .child({
                        let bracket_overlays = self.render_matching_bracket_highlights(
                            line_idx,
                            &range,
                            &line_str,
                            matching_brackets,
                            workspace,
                            editor,
                            window,
                        );
                        let whitespace_overlays = if workspace.config.show_whitespace {
                            self.render_whitespace_overlays(
                                line_idx,
                                v_idx == wraps_len - 1,
                                &range,
                                &line_str,
                                eol_marker,
                                workspace,
                                editor,
                                window,
                            )
                        } else {
                            Vec::new()
                        };
                        let cursor_overlay = self.render_cursor_overlay(
                            line_idx,
                            v_idx,
                            wraps_len,
                            &range,
                            &line_str,
                            workspace,
                            editor,
                            is_cursor_line,
                            window,
                        );

                        let mut line_container = div()
                            .when(!word_wrap, |d| {
                                d.absolute()
                                    .top_0()
                                    .left(text_left_padding - px(editor.scroll_col as f32 * char_width))
                                    .h_full()
                            })
                            .when(word_wrap, |d| {
                                d.absolute()
                                    .top_0()
                                    .left(text_left_padding)
                                    .h_full()
                            })
                            .children(bracket_overlays)
                            .child(
                                div()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .children(self.render_visual_line_content(
                                        line_idx,
                                        range.clone(),
                                        &line_str,
                                        workspace,
                                        editor,
                                    ))
                            )
                            .children(whitespace_overlays);

                        if let Some(cursor) = cursor_overlay {
                            line_container = line_container.child(cursor);
                        }

                        line_container
                    })
            )
    }

    fn render_visual_line_content(
        &self,
        line_idx: usize,
        range: std::ops::Range<usize>,
        line_str: &str,
        workspace: &Workspace,
        editor: &zee_core::buffer::Editor,
    ) -> Vec<AnyElement> {
        let line_height = px(workspace.config.line_height);
        let (byte_start, _byte_end, v_text) = Self::slice_visual_line(line_str, &range);
        if v_text.is_empty() {
            return Vec::new();
        }
        let runs = self.build_visual_line_runs(line_idx, &range, byte_start, v_text, workspace, editor);
        vec![
            div()
                .h(line_height)
                .flex()
                .items_center()
                .whitespace_nowrap()
                .font_family(self.font_family.clone())
                .child(StyledText::new(v_text.to_string()).with_runs(runs))
                .into_any_element(),
        ]
    }

    /// Renders subtle rounded highlight boxes behind matching bracket pairs (`()`, `[]`, `{}`)
    /// measured via a single [`Self::layout_visual_line`] call per visible row so alignment stays
    /// pixel-exact across ASCII, CJK, and wrapped visual lines without redundant text shaping.
    #[allow(clippy::too_many_arguments)]
    fn render_matching_bracket_highlights(
        &self,
        line_idx: usize,
        range: &std::ops::Range<usize>,
        line_str: &str,
        matching_brackets: Option<((usize, usize), (usize, usize))>,
        workspace: &Workspace,
        editor: &zee_core::buffer::Editor,
        window: &Window,
    ) -> Vec<AnyElement> {
        let Some((pos_a, pos_b)) = matching_brackets else {
            return Vec::new();
        };
        let mut cols_on_row = Vec::new();
        for (b_line, b_col) in [pos_a, pos_b] {
            if b_line == line_idx && b_col >= range.start && b_col < range.end {
                cols_on_row.push(b_col);
            }
        }
        if cols_on_row.is_empty() {
            return Vec::new();
        }

        let (v_text, layout) = self.layout_visual_line(line_idx, range, line_str, workspace, editor, window);
        let theme = &workspace.theme;
        let line_height = px(workspace.config.line_height);
        let accent = led_color_to_gpui(theme.syntax.keyword.unwrap_or(theme.editor.cursor));
        let bg = with_alpha(accent, 0.20);
        let border = with_alpha(accent, 0.72);

        let mut elements = Vec::with_capacity(cols_on_row.len());
        for b_col in cols_on_row {
            let v_char_idx = b_col.saturating_sub(range.start);
            let (bx, bw) = Self::cursor_metrics_from_layout(&v_text, &layout, v_char_idx);
            let w = bw.unwrap_or(self.ascii_width_px).max(4.0);
            elements.push(
                div()
                    .absolute()
                    .top(px(1.0))
                    .left(px(bx))
                    .w(px(w))
                    .h(line_height - px(2.0))
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .rounded_xs()
                    .into_any_element(),
            );
        }
        elements
    }

    /// Renders geometric overlay indicators for invisible whitespace characters when
    /// `config.show_whitespace` is enabled:
    /// - ASCII space (` `): subtle centered dot
    /// - Full-width Japanese space (`　`, U+3000): subtle hollow square
    /// - Tab (`\t`): subtle right-pointing indicator (`→`)
    /// - End-of-line (`\n` / `\r\n` / `\r`): subtle `↵` / `␍↵` glyph after the line end
    ///
    /// Lays out the visual line at most ONCE per row and reuses `cursor_metrics_from_layout`
    /// for every whitespace marker so rendering stays fast and cursor alignment never drifts.
    #[allow(clippy::too_many_arguments)]
    fn render_whitespace_overlays(
        &self,
        line_idx: usize,
        is_last_vrow: bool,
        range: &std::ops::Range<usize>,
        line_str: &str,
        eol_marker: Option<&'static str>,
        workspace: &Workspace,
        editor: &zee_core::buffer::Editor,
        window: &Window,
    ) -> Vec<AnyElement> {
        let (_, _, v_text_slice) = Self::slice_visual_line(line_str, range);
        let has_ws_chars = v_text_slice
            .chars()
            .any(|c| c == ' ' || c == '\t' || c == '\u{3000}');
        let has_eol = is_last_vrow && eol_marker.is_some();
        if !has_ws_chars && !has_eol {
            return Vec::new();
        }

        let (v_text, layout) = self.layout_visual_line(line_idx, range, line_str, workspace, editor, window);
        let theme = &workspace.theme;
        let line_height_val = workspace.config.line_height;
        let line_height = px(line_height_val);
        let fg = led_color_to_gpui(theme.editor.foreground);
        let marker_color = with_alpha(fg, 0.36);
        let fullwidth_color = with_alpha(fg, 0.44);

        let mut elements = Vec::new();
        let mut v_char_idx = 0usize;

        for ch in v_text.chars() {
            match ch {
                ' ' => {
                    let (cx_px, cw_opt) = Self::cursor_metrics_from_layout(&v_text, &layout, v_char_idx);
                    let cell_w = cw_opt.unwrap_or(self.ascii_width_px).max(4.0);
                    let dot = 2.5_f32;
                    elements.push(
                        div()
                            .absolute()
                            .top(px((line_height_val - dot) * 0.5))
                            .left(px(cx_px + (cell_w - dot) * 0.5))
                            .w(px(dot))
                            .h(px(dot))
                            .rounded_full()
                            .bg(marker_color)
                            .into_any_element(),
                    );
                }
                '\u{3000}' => {
                    let (cx_px, cw_opt) = Self::cursor_metrics_from_layout(&v_text, &layout, v_char_idx);
                    let cell_w = cw_opt.unwrap_or(self.cjk_width_px).max(8.0);
                    let box_h = (workspace.config.font_size * 0.78).max(8.0);
                    let pad = 2.0_f32;
                    elements.push(
                        div()
                            .absolute()
                            .top(px((line_height_val - box_h) * 0.5))
                            .left(px(cx_px + pad))
                            .w(px((cell_w - pad * 2.0).max(4.0)))
                            .h(px(box_h))
                            .border_1()
                            .border_color(fullwidth_color)
                            .rounded_xs()
                            .into_any_element(),
                    );
                }
                '\t' => {
                    let (cx_px, cw_opt) = Self::cursor_metrics_from_layout(&v_text, &layout, v_char_idx);
                    let cell_w = cw_opt
                        .unwrap_or(self.ascii_width_px * workspace.config.tab_size.max(1) as f32)
                        .max(8.0);
                    elements.push(
                        div()
                            .absolute()
                            .top_0()
                            .left(px(cx_px + 1.0))
                            .w(px((cell_w - 2.0).max(6.0)))
                            .h(line_height)
                            .flex()
                            .items_center()
                            .text_size(px((workspace.config.font_size * 0.85).max(9.0)))
                            .text_color(marker_color)
                            .child("→")
                            .into_any_element(),
                    );
                }
                _ => {}
            }
            v_char_idx += 1;
        }

        if is_last_vrow {
            if let Some(eol) = eol_marker {
                let (eol_x, _) = Self::cursor_metrics_from_layout(&v_text, &layout, v_char_idx);
                elements.push(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(eol_x + 1.0))
                        .h(line_height)
                        .flex()
                        .items_center()
                        .text_size(px((workspace.config.font_size * 0.82).max(9.0)))
                        .text_color(marker_color)
                        .child(eol)
                        .into_any_element(),
                );
            }
        }

        elements
    }

    #[allow(clippy::too_many_arguments)]
    fn render_cursor_overlay(
        &self,
        line_idx: usize,
        v_idx: usize,
        wraps_len: usize,
        range: &std::ops::Range<usize>,
        line_str: &str,
        workspace: &Workspace,
        editor: &zee_core::buffer::Editor,
        is_cursor_line: bool,
        window: &Window,
    ) -> Option<AnyElement> {
        if !is_cursor_line {
            return None;
        }

        let (_cursor_line, cursor_col) = editor.char_to_line_col(editor.cursor);
        let is_last_vrow = v_idx == wraps_len - 1;
        let is_cursor_on_vrow = if is_last_vrow {
            cursor_col >= range.start && cursor_col <= range.end
        } else {
            cursor_col >= range.start && cursor_col < range.end
        };

        if !is_cursor_on_vrow {
            return None;
        }

        let (cursor_x, measured_char_w) = self.measure_cursor_in_visual_line(
            line_idx,
            cursor_col,
            range,
            line_str,
            workspace,
            editor,
            window,
        );

        let theme = &workspace.theme;
        let line_height = px(workspace.config.line_height);

        let is_insert = !workspace.config.vi_mode || editor.vi_mode == zee_core::ViMode::Insert;
        if is_insert {
            if let Some(ref preedit) = self.preedit_text {
                return Some(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(cursor_x))
                        .h(line_height)
                        .flex()
                        .items_center()
                        .text_color(gpui::rgb(0xffffff))
                        .bg(gpui::rgb(0x0000ff))
                        .border_b_1()
                        .border_color(gpui::rgb(0xffffff))
                        .font_family(self.font_family.clone())
                        .child(preedit.clone())
                        .into_any_element(),
                );
            }
        }

        let is_block_cursor = workspace.config.vi_mode && editor.vi_mode != zee_core::ViMode::Insert;
        let cursor_color = if is_block_cursor {
            led_color_to_gpui(theme.editor.vi_command_cursor())
        } else {
            led_color_to_gpui(theme.editor.cursor)
        };

        if is_block_cursor {
            let cursor_w = measured_char_w.unwrap_or(self.ascii_width_px);

            Some(
                div()
                    .absolute()
                    .top_0()
                    .left(px(cursor_x))
                    .w(px(cursor_w))
                    .h(line_height)
                    .bg(with_alpha(cursor_color, 0.5))
                    .border_1()
                    .border_color(cursor_color)
                    .into_any_element(),
            )
        } else {
            let is_ime_active = self.is_ime_active || self.preedit_text.is_some();
            if is_ime_active {
                let cursor_w = Self::resolve_ime_underline_width(
                    measured_char_w,
                    self.cjk_width_px,
                    self.ascii_width_px,
                );
                let (br, bg, bb) = theme.editor.background.to_rgb_tuple();
                let is_light_bg = (br as u32 * 299 + bg as u32 * 587 + bb as u32 * 114) > 140_000;
                let ime_cursor_color = if is_light_bg {
                    gpui::rgb(0xc2410c) // High-contrast burnt orange for Light themes
                } else {
                    gpui::rgb(0xffa726) // Vibrant amber/orange for Dark themes
                };
                let underscore_height = px(3.0);
                let underscore_top = line_height - underscore_height;

                Some(
                    div()
                        .absolute()
                        .top(underscore_top)
                        .left(px(cursor_x))
                        .w(px(cursor_w))
                        .h(underscore_height)
                        .bg(ime_cursor_color)
                        .rounded_xs()
                        .into_any_element(),
                )
            } else {
                let bar_x = (cursor_x - 1.0).max(0.0);
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(bar_x))
                        .w(px(2.0))
                        .h(line_height)
                        .bg(cursor_color)
                        .into_any_element(),
                )
            }
        }
    }
}

/// Resolves the active font family for the editor based on configuration and system availability.
pub fn resolve_editor_font_family(configured: Option<&str>, available_fonts: &[String]) -> SharedString {
    if let Some(f) = configured {
        if !f.is_empty() {
            return SharedString::from(f.to_string());
        }
    }
    #[cfg(target_os = "windows")]
    {
        if available_fonts.iter().any(|f| f == "Cascadia Mono") {
            return SharedString::from("Cascadia Mono");
        } else if available_fonts.iter().any(|f| f == "Cascadia Code") {
            return SharedString::from("Cascadia Code");
        }
    }
    let _ = available_fonts;
    SharedString::from(mono_font_family())
}

/// Resolves the width of full-width CJK characters in text editing.
///
/// On systems like Windows where the primary monospace font (e.g. Consolas, Cascadia Mono)
/// lacks CJK glyphs, font advance queries without shaping return the missing glyph (.notdef) width (1.0 * ascii_width)
/// rather than failing or returning the fallback font's actual advance.
/// This helper detects such degenerate metrics (< 1.2x ASCII) and reliably enforces `ascii_width * 2.0`,
/// while preserving genuine shaped font metrics (e.g. 1.2x to 2.5x ASCII width).
pub fn resolve_cjk_width(measured_cjk: Option<f32>, ascii_width: f32) -> f32 {
    match measured_cjk {
        Some(w) if w >= ascii_width * 1.2 && w <= ascii_width * 2.5 => w,
        _ => ascii_width * 2.0,
    }
}

#[cfg(test)]
mod tests {
    use super::EditorView;
    use gpui::{FontId, GlyphId, Hsla, LineLayout, Point, ShapedGlyph, ShapedRun, SharedString, px};
    use zee_core::syntax::TokenType;
    use zee_core::theme::Theme;

    #[::core::prelude::v1::test]
    fn test_gui_cursor_alignment_uses_line_layout_on_all_platforms() {
        let src = include_str!("editor_view.rs").replace("\r\n", "\n");

        // Regression guard: cursor overlay, hit-testing, and IME bounds MUST NOT be
        // restricted to Windows-only #[cfg(target_os = "windows")] branches.
        assert!(
            !src.contains("#[cfg(target_os = \"windows\")]\n    fn layout_visual_line"),
            "layout_visual_line must be enabled on all platforms (including macOS)"
        );
        assert!(
            !src.contains("#[cfg(target_os = \"windows\")]\n    fn measure_cursor_in_visual_line"),
            "measure_cursor_in_visual_line must be enabled on all platforms (including macOS)"
        );
        assert!(
            !src.contains("#[cfg(target_os = \"windows\")]\n    #[allow(clippy::too_many_arguments)]\n    fn render_cursor_overlay"),
            "render_cursor_overlay must use LineLayout on all platforms (including macOS)"
        );
        assert!(
            !src.contains("#[cfg(not(target_os = \"windows\"))]\n    #[allow(clippy::too_many_arguments)]\n    fn render_cursor_overlay"),
            "Legacy non-Windows get_visual_px render_cursor_overlay must not be reintroduced"
        );
        // StyledText must never wrap differently from layout_line(..., None)
        assert!(
            src.contains(".whitespace_nowrap()\n                .font_family(self.font_family.clone())\n                .child(StyledText::new"),
            "render_visual_line_content must set .whitespace_nowrap() for StyledText alignment"
        );
        // Line numbers gutter must be conditionally rendered so w(0) doesn't expand via padding/border
        assert!(
            src.contains(".when(workspace.config.line_numbers, |d| {"),
            "Gutter div must be omitted when line_numbers is false to prevent horizontal offset"
        );
    }

    #[::core::prelude::v1::test]
    fn test_cursor_metrics_wrapped_empty_emoji_and_hit_testing() {
        // 1. Empty line
        let empty_layout = LineLayout {
            font_size: px(13.0),
            width: px(0.0),
            ascent: px(11.0),
            descent: px(3.0),
            runs: vec![],
            len: 0,
        };
        assert_eq!(EditorView::cursor_metrics_from_layout("", &empty_layout, 0), (0.0, None));
        assert_eq!(EditorView::closest_char_index_for_x("", &empty_layout, px(10.0)), 0);

        // 2. Wrapped visual line continuation with 4-byte emoji, CJK, and trailing space
        let full_line = "prefix:🦀日本語 ";
        let range = 7..full_line.chars().count(); // "🦀日本語 "
        let (_bs, _be, v_text) = EditorView::slice_visual_line(full_line, &range);
        assert_eq!(v_text, "🦀日本語 ");

        let advances: [f32; 5] = [16.5, 13.0, 13.0, 13.0, 7.83];
        let mut glyphs = Vec::new();
        let mut x = 0.0f32;
        let mut expected = Vec::new();
        for ((byte_offset, _ch), &adv) in v_text.char_indices().zip(advances.iter()) {
            expected.push((x, adv));
            glyphs.push(ShapedGlyph {
                id: GlyphId(0),
                position: Point { x: px(x), y: px(0.0) },
                index: byte_offset,
                is_emoji: false,
            });
            x += adv;
        }
        let layout = LineLayout {
            font_size: px(13.0),
            width: px(x),
            ascent: px(11.0),
            descent: px(3.0),
            runs: vec![ShapedRun { font_id: FontId(0), glyphs }],
            len: v_text.len(),
        };

        for (v_idx, &(exp_x, exp_w)) in expected.iter().enumerate() {
            let (cx, cw) = EditorView::cursor_metrics_from_layout(v_text, &layout, v_idx);
            assert!((cx - exp_x).abs() < 0.01);
            assert!((cw.unwrap() - exp_w).abs() < 0.01);
            assert_eq!(
                EditorView::closest_char_index_for_x(v_text, &layout, px(exp_x + exp_w * 0.2)),
                v_idx
            );
            assert_eq!(
                EditorView::closest_char_index_for_x(v_text, &layout, px(exp_x + exp_w * 0.8)),
                v_idx + 1
            );
        }
        // End of line (after trailing space)
        let (eol_x, eol_w) = EditorView::cursor_metrics_from_layout(v_text, &layout, 5);
        assert!((eol_x - x).abs() < 0.01);
        assert_eq!(eol_w, None);
    }

    #[::core::prelude::v1::test]
    fn test_build_visual_line_runs_markdown_bold_h3_inline_code_and_utf8_invariants() {
        let builtins = zee_core::syntax::SyntaxDefinition::builtins();
        let md_def = builtins.into_iter().find(|b| b.meta.name == "Markdown").unwrap();
        let hl = zee_core::syntax::SyntaxHighlighter::new(md_def).unwrap();
        let light = Theme::builtins()
            .into_iter()
            .find(|t| t.meta.name == "Light")
            .expect("Light theme");

        let mut editor = zee_core::buffer::Editor::new();
        editor.update_syntax(Some(hl));
        editor.insert(0, "### 見出し3\n本文 **強調テスト** と `code`\n```rs\nlet x = 1;\n```\n###### 見出し6\n");

        let font_family = SharedString::from("Menlo");

        // Line 0: H3 (#cf6f34)
        let line0 = EditorView::strip_line_endings(editor.rope.line(0).to_string());
        let range0 = 0..line0.chars().count();
        let (bs0, _, v0) = EditorView::slice_visual_line(&line0, &range0);
        let runs0 = EditorView::build_visual_line_runs_for_font(&font_family, 0, &range0, bs0, v0, &light, &editor);
        assert_eq!(runs0.iter().map(|r| r.len).sum::<usize>(), v0.len());
        assert_eq!(runs0.len(), 1);
        assert_eq!(runs0[0].color, Hsla::from(EditorView::token_color_for_theme(TokenType::Heading3, &light)));

        // Line 1: plain + ** (comment gray, normal) + 強調テスト (bold #ea580c) + ** (comment gray) + plain + `code` (#be185d)
        let line1 = EditorView::strip_line_endings(editor.rope.line(1).to_string());
        let range1 = 0..line1.chars().count();
        let (bs1, _, v1) = EditorView::slice_visual_line(&line1, &range1);
        let runs1 = EditorView::build_visual_line_runs_for_font(&font_family, 1, &range1, bs1, v1, &light, &editor);
        assert_eq!(runs1.iter().map(|r| r.len).sum::<usize>(), v1.len());

        let expected_bold_color = Hsla::from(EditorView::token_color_for_theme(TokenType::Bold, &light));
        let expected_comment_color = Hsla::from(EditorView::token_color_for_theme(TokenType::Comment, &light));
        let expected_code_color = Hsla::from(EditorView::token_color_for_theme(TokenType::InlineCode, &light));

        assert!(
            runs1.iter().any(|r| r.font.weight == gpui::FontWeight::BOLD && r.color == expected_bold_color),
            "Inner bold text must render with FontWeight::BOLD and theme syntax.bold color (#ea580c)"
        );
        assert!(
            runs1.iter().any(|r| r.font.weight == gpui::FontWeight::NORMAL && r.color == expected_comment_color && r.len == 2),
            "Bold '**' markers must render with normal weight and muted comment color"
        );
        assert!(
            runs1.iter().any(|r| r.color == expected_code_color),
            "Inline code must render with theme syntax.inline_code color (#be185d)"
        );

        // Wrapped slice starting mid-bold ("調テスト** と `code`") must preserve byte invariant & bold style
        let wrap_range = 6..line1.chars().count();
        let (wbs, _, wv) = EditorView::slice_visual_line(&line1, &wrap_range);
        let wruns = EditorView::build_visual_line_runs_for_font(&font_family, 1, &wrap_range, wbs, wv, &light, &editor);
        assert_eq!(wruns.iter().map(|r| r.len).sum::<usize>(), wv.len());
        assert_eq!(wruns[0].font.weight, gpui::FontWeight::BOLD);
        assert_eq!(wruns[0].color, expected_bold_color);

        // Line 3 inside fenced code block renders with deep navy code_block (#1e40af), distinct from H6 (#738296) and H2 (#1d4ed8)
        let line3 = EditorView::strip_line_endings(editor.rope.line(3).to_string());
        let range3 = 0..line3.chars().count();
        let (bs3, _, v3) = EditorView::slice_visual_line(&line3, &range3);
        let runs3 = EditorView::build_visual_line_runs_for_font(&font_family, 3, &range3, bs3, v3, &light, &editor);
        let expected_code_block_color = Hsla::from(EditorView::token_color_for_theme(TokenType::CodeBlock, &light));
        let expected_h6_color = Hsla::from(EditorView::token_color_for_theme(TokenType::Heading6, &light));
        let expected_h2_color = Hsla::from(EditorView::token_color_for_theme(TokenType::Heading2, &light));
        assert_eq!(runs3[0].color, expected_code_block_color);
        assert_ne!(expected_code_block_color, expected_h6_color, "CodeBlock must be distinct from Heading6");
        assert_ne!(expected_code_block_color, expected_h2_color, "CodeBlock must be distinct from Heading2");
    }

    #[::core::prelude::v1::test]
    fn test_empty_state_shortcuts_per_platform() {
        assert_eq!(
            EditorView::empty_state_shortcuts(true),
            ("⌘T : New Tab", "⌘N : New Window", "⌘O : Open File")
        );
        let non_macos = EditorView::empty_state_shortcuts(false);
        assert_eq!(
            non_macos,
            ("Ctrl+T : New Tab", "Ctrl+N : New Window", "Ctrl+O : Open File")
        );
        assert!(!non_macos.0.contains('⌘'));
        assert!(!non_macos.1.contains('⌘'));
        assert!(!non_macos.2.contains('⌘'));
    }

    #[::core::prelude::v1::test]
    fn test_ime_underline_cursor_width_fullwidth_at_eol_and_char_width_on_text() {
        let ascii_w = 7.83f32;
        let cjk_w = 13.0f32;

        // At EOL / empty line (no character under cursor), IME underline must use full-width CJK advance
        let eol_w = EditorView::resolve_ime_underline_width(None, cjk_w, ascii_w);
        assert!((eol_w - cjk_w).abs() < 0.001, "EOL IME underline should match cjk_width_px");

        // Fallback when cjk_width_px is degenerate (<= 0): 2x ASCII width
        let fallback_w = EditorView::resolve_ime_underline_width(None, 0.0, 8.0);
        assert!((fallback_w - 16.0).abs() < 0.001);

        // Over an existing ASCII character: match that character's measured width (no bleed into next char)
        let on_ascii_w = EditorView::resolve_ime_underline_width(Some(ascii_w), cjk_w, ascii_w);
        assert!((on_ascii_w - ascii_w).abs() < 0.001);

        // Over an existing CJK character: match full-width CJK measured width
        let on_cjk_w = EditorView::resolve_ime_underline_width(Some(cjk_w), cjk_w, ascii_w);
        assert!((on_cjk_w - cjk_w).abs() < 0.001);

        // Guard: render_cursor_overlay must use resolve_ime_underline_width (not ascii_width_px fallback)
        let src = include_str!("editor_view.rs").replace("\r\n", "\n");
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(&src);
        assert!(
            prod_src.contains("Self::resolve_ime_underline_width("),
            "render_cursor_overlay must resolve IME underline width via resolve_ime_underline_width"
        );
    }

    #[::core::prelude::v1::test]
    fn test_ime_utf16_conversion_and_preedit_replacement_safety() {
        // Contains a 4-byte emoji (🚀 = 2 UTF-16 code units, 1 char) + CJK + ASCII
        let mut editor = zee_core::buffer::Editor::new();
        editor.insert(0, "🚀あa");
        // UTF-16 offsets: 🚀 = 0..2, あ = 2..3, a = 3..4
        assert_eq!(editor.rope.len_chars(), 3);
        assert_eq!(editor.rope.len_utf16_cu(), 4);

        assert_eq!(EditorView::editor_char_range_to_utf16_range(&editor, 0..1), 0..2);
        assert_eq!(EditorView::editor_char_range_to_utf16_range(&editor, 1..3), 2..4);
        assert_eq!(EditorView::editor_utf16_range_to_char_range(&editor, 2..4), 1..3);
        // Out-of-bounds UTF-16 range clamps safely without panicking
        assert_eq!(EditorView::editor_utf16_range_to_char_range(&editor, 0..999), 0..3);

        // 1. IME commit at EOF with virtual preedit_range (4..7) must NOT delete anything or panic
        let preedit = 4..7;
        assert_eq!(
            EditorView::resolve_ime_replacement_char_range(&editor, Some(4..7), Some(&preedit)),
            None,
            "Virtual preedit range at EOF must never be deleted from rope"
        );

        // 2. IME commit mid-document (cursor at 'あ' = UTF-16 2) with virtual preedit 2..5
        //    must NOT delete existing text ('あa') after cursor
        let mid_preedit = 2..5;
        assert_eq!(
            EditorView::resolve_ime_replacement_char_range(&editor, Some(2..5), Some(&mid_preedit)),
            None,
            "Virtual preedit range mid-document must never delete existing characters after cursor"
        );

        // 3. Replacement spanning 1 real char before preedit + virtual preedit (0..5 with preedit 2..5)
        //    deletes ONLY the real prefix (🚀 = char 0..1)
        assert_eq!(
            EditorView::resolve_ime_replacement_char_range(&editor, Some(0..5), Some(&mid_preedit)),
            Some(0..1)
        );

        // 4. macOS press-and-hold accent picker (no preedit) replacing trailing 'a' (UTF-16 3..4 -> char 2..3)
        assert_eq!(
            EditorView::resolve_ime_replacement_char_range(&editor, Some(3..4), None),
            Some(2..3)
        );

        // 5. Structural guard: replace_text_in_range must NOT use hardcoded 30x80 viewport metrics
        let src = include_str!("editor_view.rs").replace("\r\n", "\n");
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(&src);
        assert!(
            !prod_src.contains("ensure_cursor_visible(30, 80"),
            "EditorView must use live Workspace viewport metrics instead of hardcoded 30x80"
        );
        assert!(
            prod_src.contains("Self::resolve_ime_replacement_char_range("),
            "EditorView::replace_text_in_range must resolve replacement_range via resolve_ime_replacement_char_range"
        );
        // Loop 2 guards: Shift+Click must anchor BEFORE updating cursor, and Vi Ex :w/:r must check read_only
        assert!(
            prod_src.contains("editor.ensure_selection();\n                            editor.cursor = char_pos;\n                            editor.update_selection();"),
            "Shift+Click must anchor at the previous cursor before setting editor.cursor = char_pos"
        );
        assert!(
            prod_src.contains("E45: 'readonly' option is set (add ! to override)")
                && prod_src.contains("E21: Cannot make changes, 'readonly' is set"),
            "Vi Ex :w/:wq/:wqa/:r must enforce read_only"
        );
    }
}
