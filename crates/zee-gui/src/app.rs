use gpui::*;
use zee_core::config::Config;
use zee_core::i18n::I18n;
use zee_core::theme::Theme;
use crate::window_view::WindowView;
use crate::workspace::Workspace;
use anyhow::Result;
use futures::StreamExt;
use url::Url;

pub fn setup_app(app: &mut App, rx: futures::channel::mpsc::UnboundedReceiver<Vec<String>>) {
    let mut config = Config::load();
    config.vi_mode = false;
    let i18n = I18n::load(&config.language);

    // Global key bindings - must be bound before setup_menu so NSMenu keyEquivalents are properly set
    app.bind_keys(vec![
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-t", NewTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-t", ReopenClosedTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-n", NewWindow {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-o", Open {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-o", OpenFolder {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-s", Save {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-s", SaveAs {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-r", ReloadFile {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-w", CloseTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-q", Quit {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-z", Undo {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-z", Redo {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-y", Redo {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-x", Cut {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", Copy {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-v", Paste {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", Find {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-r", Replace {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-f", ProjectSearch {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-p", FuzzyFinder {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-h", About {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-e", ToggleViMode {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-a", SelectAll {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-/", ToggleComment {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-d", DuplicateLine {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-k", DeleteLine {}, None),
        KeyBinding::new("alt-up", MoveLineUp {}, None),
        KeyBinding::new("alt-down", MoveLineDown {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-,", OpenSettings {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-=", ZoomIn {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-+", ZoomIn {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd--", ZoomOut {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-0", ResetZoom {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-[", PrevTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-]", NextTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-{", PrevTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-}", NextTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-b", ToggleSidebar {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-1", ToggleFiles {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-2", ToggleOutline {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-tab", NextTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-shift-tab", PrevTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-pageup", PrevTab {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-pagedown", NextTab {}, None),
        KeyBinding::new("f5", RefreshFileTree {}, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-alt-r", RefreshFileTree {}, None),

        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-t", NewTab {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-t", ReopenClosedTab {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-n", NewWindow {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-o", Open {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-o", OpenFolder {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-s", Save {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-s", SaveAs {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-r", ReloadFile {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-w", CloseTab {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-q", Quit {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-z", Undo {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-z", Redo {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-y", Redo {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-x", Cut {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", Copy {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-v", Paste {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", Find {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-r", Replace {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-f", ProjectSearch {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-p", FuzzyFinder {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-h", About {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-e", ToggleViMode {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-a", SelectAll {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-/", ToggleComment {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-d", DuplicateLine {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-k", DeleteLine {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-,", OpenSettings {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-=", ZoomIn {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-+", ZoomIn {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl--", ZoomOut {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-0", ResetZoom {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-tab", NextTab {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-tab", PrevTab {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-pageup", PrevTab {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-pagedown", NextTab {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("alt-left", PrevTab {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("alt-right", NextTab {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-b", ToggleSidebar {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("alt-1", ToggleFiles {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("alt-2", ToggleOutline {}, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-r", RefreshFileTree {}, None),
    ]);

    // Custom keybindings from config.toml [keybindings]
    // Validate every chord via `Keystroke::parse` before calling `KeyBinding::new` so a mistyped
    // user keystroke never panics during startup.
    for (key, action_str) in &config.keybindings {
        if !is_valid_gpui_keystroke_sequence(key) {
            eprintln!("Ignoring invalid custom keybinding '{}' in config.toml", key);
            continue;
        }
        let action_name = action_str.trim().to_lowercase().replace([' ', '-'], "_");
        let binding = match action_name.as_str() {
            "fuzzy_finder" | "quick_open" => Some(KeyBinding::new(key.as_str(), FuzzyFinder {}, None)),
            "project_search" | "find_in_files" => Some(KeyBinding::new(key.as_str(), ProjectSearch {}, None)),
            "convert_tabs_to_spaces" => Some(KeyBinding::new(key.as_str(), ConvertTabsToSpaces {}, None)),
            "convert_spaces_to_tabs" => Some(KeyBinding::new(key.as_str(), ConvertSpacesToTabs {}, None)),
            "new_tab" => Some(KeyBinding::new(key.as_str(), NewTab {}, None)),
            "new_window" => Some(KeyBinding::new(key.as_str(), NewWindow {}, None)),
            "open" => Some(KeyBinding::new(key.as_str(), Open {}, None)),
            "open_folder" => Some(KeyBinding::new(key.as_str(), OpenFolder {}, None)),
            "save" => Some(KeyBinding::new(key.as_str(), Save {}, None)),
            "save_as" => Some(KeyBinding::new(key.as_str(), SaveAs {}, None)),
            "close_tab" => Some(KeyBinding::new(key.as_str(), CloseTab {}, None)),
            "quit" => Some(KeyBinding::new(key.as_str(), Quit {}, None)),
            "undo" => Some(KeyBinding::new(key.as_str(), Undo {}, None)),
            "redo" => Some(KeyBinding::new(key.as_str(), Redo {}, None)),
            "cut" => Some(KeyBinding::new(key.as_str(), Cut {}, None)),
            "copy" => Some(KeyBinding::new(key.as_str(), Copy {}, None)),
            "paste" => Some(KeyBinding::new(key.as_str(), Paste {}, None)),
            "find" => Some(KeyBinding::new(key.as_str(), Find {}, None)),
            "replace" => Some(KeyBinding::new(key.as_str(), Replace {}, None)),
            "select_all" => Some(KeyBinding::new(key.as_str(), SelectAll {}, None)),
            "toggle_comment" => Some(KeyBinding::new(key.as_str(), ToggleComment {}, None)),
            "move_line_up" => Some(KeyBinding::new(key.as_str(), MoveLineUp {}, None)),
            "move_line_down" => Some(KeyBinding::new(key.as_str(), MoveLineDown {}, None)),
            "duplicate_line" => Some(KeyBinding::new(key.as_str(), DuplicateLine {}, None)),
            "delete_line" => Some(KeyBinding::new(key.as_str(), DeleteLine {}, None)),
            "next_tab" => Some(KeyBinding::new(key.as_str(), NextTab {}, None)),
            "prev_tab" => Some(KeyBinding::new(key.as_str(), PrevTab {}, None)),
            "reopen_closed_tab" => Some(KeyBinding::new(key.as_str(), ReopenClosedTab {}, None)),
            "toggle_sidebar" => Some(KeyBinding::new(key.as_str(), ToggleSidebar {}, None)),
            "toggle_files" => Some(KeyBinding::new(key.as_str(), ToggleFiles {}, None)),
            "toggle_outline" => Some(KeyBinding::new(key.as_str(), ToggleOutline {}, None)),
            "refresh_files" => Some(KeyBinding::new(key.as_str(), RefreshFileTree {}, None)),
            "go_to_line" => Some(KeyBinding::new(key.as_str(), GoToLine {}, None)),
            "zoom_in" => Some(KeyBinding::new(key.as_str(), ZoomIn {}, None)),
            "zoom_out" => Some(KeyBinding::new(key.as_str(), ZoomOut {}, None)),
            "reset_zoom" => Some(KeyBinding::new(key.as_str(), ResetZoom {}, None)),
            "toggle_show_whitespace" => Some(KeyBinding::new(key.as_str(), ToggleShowWhitespace {}, None)),
            "toggle_auto_close_brackets" => Some(KeyBinding::new(key.as_str(), ToggleAutoCloseBrackets {}, None)),
            _ => None,
        };
        if let Some(b) = binding {
            app.bind_keys(vec![b]);
        }
    }

    // App-level action handlers to handle actions when no window is open or globally.
    // Reload live Config/I18n whenever opening a new window so runtime preference changes apply.
    app.on_action(move |_: &NewTab, cx| {
        // Defer so active window borrow is released before `update_window` (avoids GPUI re-entrancy).
        cx.defer(move |cx| {
            let mut handled = false;
            if let Some(active_window) = cx.active_window() {
                if let Ok(res) = cx.update_window(active_window, |any_view, window, cx| {
                    if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                        view_handle.update(cx, |view, cx| {
                            view.open_new_tab(window, cx);
                        });
                        true
                    } else {
                        false
                    }
                }) {
                    handled = res;
                }
            }
            if !handled {
                let (cfg, i18n) = load_live_gui_config_and_i18n();
                new_window(cfg, i18n, cx);
            }
        });
    });

    app.on_action(move |_: &NewWindow, cx| {
        let (cfg, i18n) = load_live_gui_config_and_i18n();
        new_window(cfg, i18n, cx);
    });

    app.on_action(move |_: &New, cx| {
        cx.defer(move |cx| {
            let mut handled = false;
            if let Some(active_window) = cx.active_window() {
                if let Ok(res) = cx.update_window(active_window, |any_view, window, cx| {
                    if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                        view_handle.update(cx, |view, cx| {
                            view.open_new_tab(window, cx);
                        });
                        true
                    } else {
                        false
                    }
                }) {
                    handled = res;
                }
            }
            if !handled {
                let (cfg, i18n) = load_live_gui_config_and_i18n();
                new_window(cfg, i18n, cx);
            }
        });
    });

    setup_menu(app, &i18n, &config);

    app.on_action(move |_: &Open, cx| {
        let path_receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(|cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                let chosen = match path_receiver.await {
                    Ok(Ok(paths)) => paths,
                    _ => None,
                };
                if let Some(paths) = chosen {
                    cx.update(|cx| {
                        let (config, i18n) = load_live_gui_config_and_i18n();
                        let mut handled = false;
                        if let Some(active_window) = cx.active_window() {
                            let paths_for_win = paths.clone();
                            let i18n_for_win = i18n.clone();
                            if let Ok(res) = cx.update_window(active_window, |any_view, window, cx| {
                                if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                                    view_handle.update(cx, |view, cx| {
                                        view.workspace.update(cx, |w, cx| {
                                            for path in &paths_for_win {
                                                w.open_file_or_alert(path, &i18n_for_win);
                                            }
                                            w.update_outline();
                                            cx.notify();
                                        });
                                        cx.notify();
                                    });
                                    window.activate_window();
                                    true
                                } else {
                                    false
                                }
                            }) {
                                handled = res;
                            }
                        }
                        if !handled {
                            let theme_to_use = resolve_theme(&config, cx.window_appearance());
                            cx.open_window(default_window_options(cx), move |window, cx| {
                                let workspace = cx.new(|_| {
                                    let mut w = Workspace::new(config.clone());
                                    w.theme = theme_to_use;
                                    for path in paths {
                                        w.open_file_or_alert(&path, &i18n);
                                    }
                                    w.update_outline();
                                    w
                                });
                                cx.new(|cx| WindowView::new(config.clone(), i18n.clone(), workspace, window, cx))
                            }).expect("Failed to open window");
                        }
                    });
                }
            }
        }).detach();
    });

    app.on_action(move |_: &About, cx| {
        cx.defer(move |cx| {
            let mut handled = false;
            if let Some(active_window) = cx.active_window() {
                if let Ok(res) = cx.update_window(active_window, |any_view, window, cx| {
                    if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                        view_handle.update(cx, |view, cx| {
                            view.handle_about(&About {}, window, cx);
                        });
                        true
                    } else {
                        false
                    }
                }) {
                    handled = res;
                }
            }
            if !handled {
                let (config, i18n) = load_live_gui_config_and_i18n();
                let theme_to_use = resolve_theme(&config, cx.window_appearance());
                cx.open_window(default_window_options(cx), move |window, cx| {
                    let workspace = cx.new(|_| {
                        let mut w = Workspace::new(config.clone());
                        w.theme = theme_to_use;
                        w
                    });
                    cx.new(|cx| {
                        let mut view = WindowView::new(config, i18n.clone(), workspace, window, cx);
                        view.handle_about(&About {}, window, cx);
                        view
                    })
                }).expect("Failed to open about window");
            }
        });
    });

    app.on_action(move |_: &CheckForUpdates, cx| {
        // Defer so the active window borrow from action dispatch is released before `update_window`.
        cx.defer(move |cx| {
            let mut handled = false;
            if let Some(window_handle) = cx.active_window() {
                if let Ok(res) = cx.update_window(window_handle, |any_view, window, cx| {
                    if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                        view_handle.update(cx, |view, cx| {
                            view.handle_check_for_updates(&CheckForUpdates {}, window, cx);
                        });
                        true
                    } else {
                        false
                    }
                }) {
                    handled = res;
                }
            }
            if !handled {
                let (config, i18n) = load_live_gui_config_and_i18n();
                let theme_to_use = resolve_theme(&config, cx.window_appearance());
                cx.open_window(default_window_options(cx), move |window, cx| {
                    let workspace = cx.new(|_| {
                        let mut w = Workspace::new(config.clone());
                        w.theme = theme_to_use;
                        w
                    });
                    cx.new(|cx| {
                        let mut view = WindowView::new(config, i18n.clone(), workspace, window, cx);
                        view.handle_check_for_updates(&CheckForUpdates {}, window, cx);
                        view
                    })
                }).expect("Failed to open window for update");
            }
        });
    });

    app.on_action(|_: &Quit, cx| {
        // Defer so the active Window borrow from `dispatch_action_on_node` is released
        // before `handle_app_quit_action` inspects and persists all open windows.
        cx.defer(|cx| {
            handle_app_quit_action(cx);
        });
    });

    app.on_action(|_: &Exit, cx| {
        cx.defer(|cx| {
            handle_app_quit_action(cx);
        });
    });

    // Safety net for OS-level quit paths (macOS Dock -> Quit, Cmd+Tab -> Q, system logout)
    // that bypass the Quit/Exit action: persist all open windows before termination.
    app.on_app_quit(|cx| {
        persist_session_on_exit_or_last_close(None, cx);
        async {}
    })
    .detach();

    #[cfg(not(target_os = "macos"))]
    app.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();

    // Activate the application on launch so its window is brought to the foreground
    app.activate(true);

    // Initial window or CLI argument paths (priority: CLI args > auto-update restart > user startup prefs)
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let cli_targets = zee_core::cli::parse_file_targets(&raw_args);
    if !cli_targets.is_empty() {
        zee_core::session::UpdateSession::clear();
        open_file_targets(cli_targets, config.clone(), i18n.clone(), app);
    } else if let Some(session) = zee_core::session::UpdateSession::load_and_clear() {
        restore_session_windows(session, config.clone(), i18n.clone(), app);
    } else if let Some(session) = zee_core::session::UpdateSession::load_gui_session()
        .and_then(|s| prepare_startup_session(s, &config))
    {
        restore_session_windows(session, config.clone(), i18n.clone(), app);
    } else if app.windows().is_empty() {
        new_window(config.clone(), i18n.clone(), app);
    }

    // Handle files dropped on the Dock icon or opened via Finder
    app.spawn(|cx: &mut AsyncApp| {
        let cx = cx.clone();
        let mut rx = rx;
        async move {
            while let Some(urls) = rx.next().await {
                let config = Config::load();
                let i18n = I18n::load(&config.language);
                let paths: Vec<_> = urls.into_iter()
                    .filter_map(|u| {
                        if let Ok(url) = Url::parse(&u) {
                            url.to_file_path().ok()
                        } else {
                            Some(std::path::PathBuf::from(u))
                        }
                    })
                    .filter(|p| {
                        // Never treat macOS .app bundles as files or folders to edit
                        p.extension().and_then(|e| e.to_str()) != Some("app")
                    })
                    .collect();
                
                if !paths.is_empty() {
                    cx.update(|cx| {
                        if let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) {
                            let _ = cx.update_window(window, |any_view, window, cx| {
                                if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                                    view_handle.update(cx, |view, cx| {
                                        view.workspace.update(cx, |w, cx| {
                                            for path in &paths {
                                                if path.is_file() {
                                                    w.open_file_or_alert(path, &i18n);
                                                } else if path.is_dir() {
                                                    w.set_root_path(path.clone());
                                                }
                                            }
                                            w.update_outline();
                                            cx.notify();
                                        });
                                        window.activate_window();
                                        cx.notify();
                                    });
                                }
                            });
                        } else {
                            open_paths(paths, config, i18n, cx);
                        }
                    });
                }
            }
        }
    }).detach();
}

fn centered_window_options(cx: &App) -> WindowOptions {
    let window_size = size(px(1012.0), px(800.0));
    let mut origin = Point::default();
    if let Some(display) = cx.primary_display() {
        let display_bounds = display.bounds();
        let base_x = display_bounds.origin.x + (display_bounds.size.width - window_size.width) / 2.0;
        let base_y = display_bounds.origin.y + (display_bounds.size.height - window_size.height) / 2.0;

        let num_windows = cx.windows().len();
        if num_windows > 0 {
            // Offset new window diagonally by 28px per existing window, wrapping around if exceeding screen boundaries
            let offset_step = px(28.0);
            let max_offset_x = (display_bounds.size.width - window_size.width).max(px(0.0));
            let max_offset_y = (display_bounds.size.height - window_size.height).max(px(0.0));
            
            let max_steps_x = ((max_offset_x / 2.0) / offset_step).max(1.0) as usize;
            let max_steps_y = ((max_offset_y / 2.0) / offset_step).max(1.0) as usize;
            let max_steps = max_steps_x.min(max_steps_y).max(1);

            let cascade_idx = num_windows % (max_steps + 1);
            let offset = offset_step * (cascade_idx as f32);

            origin.x = base_x + offset;
            origin.y = base_y + offset;
        } else {
            origin.x = base_x;
            origin.y = base_y;
        }
    }

    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin,
            size: window_size,
        })),
        ..Default::default()
    }
}

pub fn window_bounds_to_state(window_bounds: WindowBounds) -> zee_core::window_state::WindowState {
    let bounds = window_bounds.get_bounds();
    let is_maximized = matches!(window_bounds, WindowBounds::Maximized(_));
    zee_core::window_state::WindowState {
        x: bounds.origin.x / px(1.0),
        y: bounds.origin.y / px(1.0),
        width: bounds.size.width / px(1.0),
        height: bounds.size.height / px(1.0),
        is_maximized,
    }
}

pub fn window_state_to_bounds(state: &zee_core::window_state::WindowState) -> WindowBounds {
    let bounds = Bounds {
        origin: Point {
            x: px(state.x),
            y: px(state.y),
        },
        size: Size {
            width: px(state.width.max(400.0)),
            height: px(state.height.max(300.0)),
        },
    };
    if state.is_maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    }
}

pub fn find_display_id_for_bounds(bounds: Bounds<Pixels>, cx: &App) -> Option<DisplayId> {
    let displays = cx.displays();
    let mut best: Option<(DisplayId, f32)> = None;
    for display in displays {
        let db = display.bounds();
        let intersect_x = bounds.origin.x.max(db.origin.x);
        let intersect_y = bounds.origin.y.max(db.origin.y);
        let intersect_w =
            ((bounds.origin.x + bounds.size.width).min(db.origin.x + db.size.width) - intersect_x) / px(1.0);
        let intersect_h =
            ((bounds.origin.y + bounds.size.height).min(db.origin.y + db.size.height) - intersect_y) / px(1.0);
        if intersect_w >= 100.0 && intersect_h >= 100.0 {
            let area = intersect_w * intersect_h;
            if best.map(|(_, a)| area > a).unwrap_or(true) {
                best = Some((display.id(), area));
            }
        }
    }
    best.map(|(id, _)| id)
}

pub fn is_bounds_on_any_display(bounds: Bounds<Pixels>, cx: &App) -> bool {
    if cx.displays().is_empty() {
        return true;
    }
    find_display_id_for_bounds(bounds, cx).is_some()
}

pub fn default_window_options(cx: &App) -> WindowOptions {
    if cx.windows().is_empty() {
        if let Some(state) = zee_core::window_state::WindowState::load() {
            let wb = window_state_to_bounds(&state);
            if is_bounds_on_any_display(wb.get_bounds(), cx) {
                return WindowOptions {
                    window_bounds: Some(wb),
                    ..Default::default()
                };
            }
        }
    }
    centered_window_options(cx)
}

pub fn save_first_window_state(cx: &mut App) {
    if let Some(hw) = cx.active_window().or_else(|| cx.windows().into_iter().next()) {
        let _ = cx.update_window(hw, |_, window, _| {
            let state = window_bounds_to_state(window.window_bounds());
            let _ = state.save();
        });
    }
}

pub fn resolve_theme(config: &Config, appearance: WindowAppearance) -> Theme {
    if zee_core::theme::is_default_theme(&config.theme) {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => {
                Theme::find_by_name("dark").or_else(|| Theme::find_by_name("tokyo-night")).unwrap_or_default()
            }
            WindowAppearance::Light | WindowAppearance::VibrantLight => {
                Theme::find_by_name("light").or_else(|| Theme::find_by_name("catppuccin-latte")).unwrap_or_default()
            }
        }
    } else {
        Theme::find_by_name(&config.theme).unwrap_or_default()
    }
}

pub fn new_window(config: Config, i18n: I18n, cx: &mut App) {
    cx.activate(true);
    let theme_to_use = resolve_theme(&config, cx.window_appearance());

    let options = default_window_options(cx);
    cx.open_window(options, move |window, cx| {
        window.activate_window();
        let workspace = cx.new(|_| {
            let mut w = Workspace::new(config.clone());
            w.theme = theme_to_use;
            w
        });
        cx.new(|cx| WindowView::new(config, i18n, workspace, window, cx))
    }).expect("Failed to open window");
}

pub fn open_file_targets(targets: Vec<zee_core::cli::FileTarget>, config: Config, i18n: I18n, cx: &mut App) {
    cx.activate(true);
    let theme_to_use = resolve_theme(&config, cx.window_appearance());

    let options = default_window_options(cx);
    cx.open_window(options, move |window, cx| {
        window.activate_window();
        let workspace = cx.new(|_| {
            let mut dir_root = None;
            let mut targets_to_open = Vec::new();

            for target in targets {
                if target.path.is_dir() {
                    if dir_root.is_none() {
                        dir_root = Some(target.path);
                    }
                } else {
                    targets_to_open.push(target);
                }
            }

            let mut w = Workspace::new_with_root(config.clone(), dir_root);
            w.theme = theme_to_use;

            let mut opened_any = false;
            for target in targets_to_open {
                if w.open_file_or_alert(&target.path, &i18n) {
                    if let Some(line) = target.line {
                        let col = target.col.unwrap_or(1);
                        w.jump_to_line_col(line.saturating_sub(1), col.saturating_sub(1));
                    }
                    opened_any = true;
                }
            }
            if opened_any {
                w.update_outline();
            }
            w
        });
        cx.new(|cx| WindowView::new(config, i18n, workspace, window, cx))
    }).expect("Failed to open window");
}

pub fn open_paths(paths: Vec<std::path::PathBuf>, config: Config, i18n: I18n, cx: &mut App) {
    let targets = paths.into_iter().map(|p| zee_core::cli::FileTarget { path: p, line: None, col: None }).collect();
    open_file_targets(targets, config, i18n, cx);
}

/// Open a new window containing a single moved `Editor` (used for tab tear-off
/// and "Move Tab to New Window"), preserving full editor state.
pub fn open_window_with_editor(
    mut editor: zee_core::buffer::Editor,
    origin_screen_pos: Option<Point<Pixels>>,
    config: Config,
    i18n: I18n,
    cx: &mut App,
) {
    cx.activate(true);
    let theme_to_use = resolve_theme(&config, cx.window_appearance());

    let mut options = default_window_options(cx);
    if let Some(pos) = origin_screen_pos {
        let win_size = options
            .window_bounds
            .map(|wb| wb.get_bounds().size)
            .unwrap_or_else(|| size(px(1012.0), px(800.0)));
        let target_display_id = crate::widgets::tab_bar::find_display_id_for_global_point(pos, cx);
        let disp_origin = target_display_id
            .and_then(|id| cx.find_display(id))
            .map(|d| crate::widgets::tab_bar::display_global_bounds(&d).origin)
            .unwrap_or_else(|| point(px(0.0), px(0.0)));
        #[cfg(target_os = "macos")]
        let local_origin = point(
            (pos.x - disp_origin.x - px(76.0)).max(px(0.0)),
            (pos.y - disp_origin.y - px(22.0)).max(px(0.0)),
        );
        #[cfg(not(target_os = "macos"))]
        let local_origin = {
            let _ = disp_origin;
            point(pos.x - px(76.0), pos.y - px(22.0))
        };
        let candidate_bounds = Bounds {
            origin: local_origin,
            size: win_size,
        };
        options.display_id = target_display_id;
        options.window_bounds = Some(WindowBounds::Windowed(candidate_bounds));
    }

    cx.open_window(options, move |window, cx| {
        window.activate_window();
        let workspace = cx.new(|_| {
            let mut w = Workspace::new(config.clone());
            w.theme = theme_to_use;
            editor.vi_mode = if config.vi_mode {
                zee_core::ViMode::Normal
            } else {
                zee_core::ViMode::Insert
            };
            w.editors = vec![editor];
            w.active_editor_index = 0;
            w.update_outline();
            w
        });
        cx.new(|cx| WindowView::new(config, i18n, workspace, window, cx))
    })
    .expect("Failed to open torn-off window");
}

/// Merges front-to-back visible window order (`window_stack`) with the complete set of open
/// windows (`all_windows`) so minimized, hidden, or other-Space windows (which macOS
/// `[NSApplication orderedWindows]` omits) are never dropped when capturing multi-window sessions.
pub fn merge_window_handle_order<T: std::marker::Copy + PartialEq>(
    stacked: Option<Vec<T>>,
    all_windows: Vec<T>,
) -> Vec<T> {
    let mut merged = Vec::with_capacity(all_windows.len());
    if let Some(stack) = stacked {
        for h in stack {
            if !merged.contains(&h) {
                merged.push(h);
            }
        }
    }
    for h in all_windows {
        if !merged.contains(&h) {
            merged.push(h);
        }
    }
    merged
}

/// Capture all open Zee windows into per-window session snapshots.
/// Pass `current_window` when called from inside an active window update callback
/// so that window is read directly without re-entering `update_window`.
pub fn capture_all_windows_sessions(
    current_window: Option<(
        AnyWindowHandle,
        &Entity<Workspace>,
        Option<zee_core::window_state::WindowState>,
    )>,
    cx: &mut App,
) -> Vec<zee_core::session::WindowSession> {
    let handles = merge_window_handle_order(cx.window_stack(), cx.windows());
    let mut windows = Vec::with_capacity(handles.len());

    for hw in handles {
        if let Some((cur_hw, cur_ws, ref cur_state)) = current_window {
            if hw == cur_hw {
                windows.push(cur_ws.read(cx).to_window_session(cur_state.clone()));
                continue;
            }
        }
        if let Ok(Some(ws_session)) = cx.update_window(hw, |any_view, win, cx| {
            let Ok(view_handle) = any_view.downcast::<WindowView>() else {
                return None;
            };
            let state = window_bounds_to_state(win.window_bounds());
            Some(view_handle.read(cx).workspace.read(cx).to_window_session(Some(state)))
        }) {
            windows.push(ws_session);
        }
    }

    // Fallback if window_stack missed current_window
    if windows.is_empty() {
        if let Some((_, cur_ws, cur_state)) = current_window {
            windows.push(cur_ws.read(cx).to_window_session(cur_state));
        }
    }

    windows
}

/// Capture all open Zee windows into a single multi-window `UpdateSession`.
/// Pass `current_window` when called from inside an active window update callback
/// so that window is read directly without re-entering `update_window`.
pub fn capture_all_windows_session(
    current_window: Option<(
        AnyWindowHandle,
        &Entity<Workspace>,
        Option<zee_core::window_state::WindowState>,
    )>,
    cx: &mut App,
) -> zee_core::session::UpdateSession {
    zee_core::session::UpdateSession::from_windows(capture_all_windows_sessions(current_window, cx))
}

/// Tracks whether the current quit flow was initiated by an auto-update
/// so session snapshots refresh ONLY after every Unsaved Changes dialog completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PendingRestartKind {
    #[default]
    None,
    AfterUpdate,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PendingRestartState {
    pub kind: PendingRestartKind,
}

impl Global for PendingRestartState {}

pub fn set_pending_restart(kind: PendingRestartKind, cx: &mut App) {
    cx.set_global(PendingRestartState { kind });
    cx.refresh_windows();
}

pub fn pending_restart_kind(cx: &App) -> PendingRestartKind {
    cx.try_global::<PendingRestartState>()
        .map(|s| s.kind)
        .unwrap_or(PendingRestartKind::None)
}

/// Hot-reloads installed plugins across every open window and refreshes
/// native/custom menus without restarting Zee.
///
/// Defers via `cx.defer` so calling this from inside a window input handler
/// (e.g. `on_mouse_down` or `on_key_down`) never hits GPUI window re-entrancy.
pub fn reload_plugins_all_windows(cx: &mut App) {
    cx.defer(|cx| {
        let active = cx.active_window();
        let windows = cx.windows();
        let mut active_updated = false;
        for hw in windows {
            let is_active = Some(hw) == active;
            let _ = cx.update_window(hw, |any_view, _window, cx| {
                if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                    view_handle.update(cx, |view, cx| {
                        view.reload_plugins_and_menus(is_active, cx);
                    });
                    if is_active {
                        active_updated = true;
                    }
                }
            });
        }
        if !active_updated {
            if let Some(hw) = cx.windows().into_iter().next() {
                let _ = cx.update_window(hw, |any_view, _window, cx| {
                    if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                        view_handle.update(cx, |view, cx| {
                            view.update_native_menus(cx);
                        });
                    }
                });
            }
        }
    });
}

fn has_restorable_file(file: &zee_core::session::SessionEditorState) -> bool {
    file.path.as_ref().map(|p| p.is_file()).unwrap_or(false)
        || file
            .unsaved_content
            .as_deref()
            .map(|s| !s.is_empty())
            .unwrap_or(false)
}

/// Filters a previously saved GUI session according to the user's `startup_window`
/// (`"previous"` / `"new"`) and `startup_folder` (`"previous"` / `"home"`) preferences,
/// falling back gracefully if previously opened folders or files no longer exist.
pub fn prepare_startup_session(
    session: zee_core::session::UpdateSession,
    config: &Config,
) -> Option<zee_core::session::UpdateSession> {
    let startup_window = zee_core::config::normalize_startup_window(&config.startup_window);
    let startup_folder = zee_core::config::normalize_startup_folder(&config.startup_folder);

    if startup_window == "new" {
        if startup_folder == "home" {
            return None;
        }
        // Start with a single empty new-file tab while preserving the previous sidebar folder
        // (if that directory still exists on disk).
        let windows = session.all_windows();
        let chosen = windows
            .into_iter()
            .find(|w| w.root_folder.as_ref().map(|p| p.is_dir()).unwrap_or(false))?;
        let valid_root = chosen.root_folder.filter(|p| p.is_dir())?;
        let filtered_expanded: Vec<std::path::PathBuf> = chosen
            .expanded_folders
            .into_iter()
            .filter(|p| p.is_dir())
            .collect();
        return Some(zee_core::session::UpdateSession::from_windows(vec![
            zee_core::session::WindowSession {
                files: vec![],
                active_index: 0,
                root_folder: Some(valid_root),
                expanded_folders: filtered_expanded,
                sidebar_visible: chosen.sidebar_visible,
                sidebar_tab: chosen.sidebar_tab,
                window_state: chosen.window_state,
            },
        ]));
    }

    // startup_window == "previous": keep restorable files across windows and apply startup_folder.
    let windows: Vec<zee_core::session::WindowSession> = session
        .all_windows()
        .into_iter()
        .map(|mut w| {
            if startup_folder == "home" {
                w.root_folder = None;
                w.expanded_folders.clear();
            } else {
                w.root_folder = w.root_folder.filter(|p| p.is_dir());
                if w.root_folder.is_none() {
                    w.expanded_folders.clear();
                } else {
                    w.expanded_folders.retain(|p| p.is_dir());
                }
            }
            w
        })
        .collect();

    let has_restorable = windows.len() > 1
        || windows.iter().any(|w| {
            w.root_folder.is_some() || w.files.iter().any(has_restorable_file)
        });

    if has_restorable {
        Some(zee_core::session::UpdateSession::from_windows(windows))
    } else {
        None
    }
}

/// Strips fields that the user opted not to restore before writing `gui_session.json` on exit
/// so stale file paths are not persisted when `startup_window = "new"` / `startup_folder = "home"`.
pub fn filter_session_for_persistence(
    session: zee_core::session::UpdateSession,
    config: &Config,
) -> Option<zee_core::session::UpdateSession> {
    let startup_window = zee_core::config::normalize_startup_window(&config.startup_window);
    let startup_folder = zee_core::config::normalize_startup_folder(&config.startup_folder);

    if startup_window == "new" && startup_folder == "home" {
        return None;
    }

    if startup_window == "new" {
        let windows = session.all_windows();
        let chosen = windows
            .into_iter()
            .find(|w| w.root_folder.is_some())?;
        return Some(zee_core::session::UpdateSession::from_windows(vec![
            zee_core::session::WindowSession {
                files: vec![],
                active_index: 0,
                root_folder: chosen.root_folder,
                expanded_folders: chosen.expanded_folders,
                sidebar_visible: chosen.sidebar_visible,
                sidebar_tab: chosen.sidebar_tab,
                window_state: chosen.window_state,
            },
        ]));
    }

    if startup_folder == "home" {
        let windows: Vec<zee_core::session::WindowSession> = session
            .all_windows()
            .into_iter()
            .map(|mut w| {
                w.root_folder = None;
                w.expanded_folders.clear();
                w
            })
            .collect();
        return Some(zee_core::session::UpdateSession::from_windows(windows));
    }

    Some(session)
}

/// Saves window bounds and GUI session state respecting current startup preferences.
/// Also refreshes `update_session.json` if an update/plugin restart is pending so buffers
/// that were just saved via Unsaved Changes dialogs restore in their clean saved state.
///
/// Pass `current_window` when called from inside an active window callback (e.g.
/// `on_window_should_close`) so window bounds and workspace state are captured without
/// re-entering `cx.update_window`.
pub fn persist_session_on_exit_or_last_close(
    current_window: Option<(
        AnyWindowHandle,
        &Entity<Workspace>,
        Option<zee_core::window_state::WindowState>,
    )>,
    cx: &mut App,
) {
    if cx.windows().is_empty() && current_window.is_none() {
        return;
    }

    if let Some((_, _, Some(ref state))) = current_window {
        let _ = state.save();
    } else {
        save_first_window_state(cx);
    }

    let captured_windows = capture_all_windows_sessions(current_window, cx);
    // Defensive guard: never overwrite an existing update_session.json or gui_session.json
    // with an empty snapshot if no live windows could be inspected.
    if captured_windows.is_empty() {
        return;
    }
    let full_session = zee_core::session::UpdateSession::from_windows(captured_windows);

    let restart_kind = pending_restart_kind(cx);
    if restart_kind != PendingRestartKind::None || zee_core::session::UpdateSession::exists() {
        let _ = full_session.save();
    }

    let live_config = Config::load();
    match filter_session_for_persistence(full_session, &live_config) {
        Some(filtered) => {
            let _ = filtered.save_gui_session();
        }
        None => {
            zee_core::session::UpdateSession::clear_gui_session();
        }
    }
}

fn handle_app_quit_action(cx: &mut App) {
    for hw in cx.windows() {
        let modified = cx.update_window(hw, |any_view, _window, cx| {
            if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                view_handle.read(cx).has_modified_buffers(cx)
            } else {
                false
            }
        }).unwrap_or(false);

        if modified {
            let _ = cx.update_window(hw, |any_view, window, cx| {
                window.activate_window();
                if let Ok(view_handle) = any_view.downcast::<WindowView>() {
                    view_handle.update(cx, |view, cx| {
                        view.handle_quit(&Quit {}, window, cx);
                    });
                }
            });
            return;
        }
    }

    persist_session_on_exit_or_last_close(None, cx);

    cx.quit();
}

pub fn restore_session_window(session: zee_core::session::UpdateSession, config: Config, i18n: I18n, cx: &mut App) {
    restore_session_windows(session, config, i18n, cx);
}

pub fn restore_session_windows(session: zee_core::session::UpdateSession, config: Config, i18n: I18n, cx: &mut App) {
    cx.activate(true);
    let theme_to_use = resolve_theme(&config, cx.window_appearance());
    let all_windows = session.all_windows();

    // `capture_all_windows_sessions` stores windows front-to-back (index 0 = active frontmost
    // window). Restore in reverse (back-to-front) so the previously frontmost window ends up
    // cleanly focused on top across multi-window restarts.
    for win_session in all_windows.into_iter().rev() {
        let config_clone = config.clone();
        let i18n_clone = i18n.clone();
        let theme_clone = theme_to_use.clone();

        let options = if let Some(ref state) = win_session.window_state {
            let wb = window_state_to_bounds(state);
            if is_bounds_on_any_display(wb.get_bounds(), cx) {
                WindowOptions {
                    window_bounds: Some(wb),
                    display_id: find_display_id_for_bounds(wb.get_bounds(), cx),
                    ..Default::default()
                }
            } else {
                default_window_options(cx)
            }
        } else {
            default_window_options(cx)
        };

        cx.open_window(options, move |window, cx| {
            window.activate_window();
            let workspace = cx.new(|_| {
                let mut w = Workspace::new_with_root(config_clone.clone(), win_session.root_folder.clone());
                w.theme = theme_clone;
                w.restore_from_window_session(&win_session);
                w
            });
            cx.new(|cx| WindowView::new(config_clone, i18n_clone, workspace, window, cx))
        }).expect("Failed to restore session window");
    }
}

#[cfg(target_os = "macos")]
pub fn setup_menu(app: &mut App, i18n: &I18n, config: &Config) {
    app.set_menus(build_native_menus(i18n, config, None, None));
}

#[cfg(not(target_os = "macos"))]
pub fn setup_menu(_app: &mut App, _i18n: &I18n, _config: &Config) {
    // In-window menu bar is handled in window_view.rs
}

#[derive(serde::Deserialize, PartialEq, Eq, Clone, Debug)]
pub struct SetTheme {
    pub name: String,
}

impl Action for SetTheme {
    fn name(&self) -> &'static str { "SetTheme" }
    fn boxed_clone(&self) -> Box<dyn Action> { Box::new(self.clone()) }
    fn build(v: gpui::private::serde_json::Value) -> Result<Box<dyn Action>> { Ok(Box::new(serde_json::from_value::<Self>(v)?)) }
    fn partial_eq(&self, _other: &dyn Action) -> bool { false }
    fn name_for_type() -> &'static str { "SetTheme" }
}

#[derive(serde::Deserialize, PartialEq, Eq, Clone, Debug)]
pub struct ReopenWithEncoding {
    pub encoding: String,
}

impl Action for ReopenWithEncoding {
    fn name(&self) -> &'static str { "ReopenWithEncoding" }
    fn boxed_clone(&self) -> Box<dyn Action> { Box::new(self.clone()) }
    fn build(v: gpui::private::serde_json::Value) -> Result<Box<dyn Action>> { Ok(Box::new(serde_json::from_value::<Self>(v)?)) }
    fn partial_eq(&self, _other: &dyn Action) -> bool { false }
    fn name_for_type() -> &'static str { "ReopenWithEncoding" }
}

#[derive(serde::Deserialize, PartialEq, Eq, Clone, Debug)]
pub struct ConvertToEncoding {
    pub encoding: String,
}

impl Action for ConvertToEncoding {
    fn name(&self) -> &'static str { "ConvertToEncoding" }
    fn boxed_clone(&self) -> Box<dyn Action> { Box::new(self.clone()) }
    fn build(v: gpui::private::serde_json::Value) -> Result<Box<dyn Action>> { Ok(Box::new(serde_json::from_value::<Self>(v)?)) }
    fn partial_eq(&self, _other: &dyn Action) -> bool { false }
    fn name_for_type() -> &'static str { "ConvertToEncoding" }
}

#[derive(serde::Deserialize, PartialEq, Eq, Clone, Debug)]
pub struct SetSyntax {
    pub name: String,
}

impl Action for SetSyntax {
    fn name(&self) -> &'static str { "SetSyntax" }
    fn boxed_clone(&self) -> Box<dyn Action> { Box::new(self.clone()) }
    fn build(v: gpui::private::serde_json::Value) -> Result<Box<dyn Action>> { Ok(Box::new(serde_json::from_value::<Self>(v)?)) }
    fn partial_eq(&self, _other: &dyn Action) -> bool { false }
    fn name_for_type() -> &'static str { "SetSyntax" }
}

#[derive(serde::Deserialize, PartialEq, Eq, Clone, Debug)]
pub struct ExecutePluginCommand {
    pub command: String,
}

impl Action for ExecutePluginCommand {
    fn name(&self) -> &'static str { "ExecutePluginCommand" }
    fn boxed_clone(&self) -> Box<dyn Action> { Box::new(self.clone()) }
    fn build(v: gpui::private::serde_json::Value) -> Result<Box<dyn Action>> { Ok(Box::new(serde_json::from_value::<Self>(v)?)) }
    fn partial_eq(&self, _other: &dyn Action) -> bool { false }
    fn name_for_type() -> &'static str { "ExecutePluginCommand" }
}

#[derive(serde::Deserialize, PartialEq, Eq, Clone, Debug)]
pub struct OpenRecent {
    pub path: String,
}

impl Action for OpenRecent {
    fn name(&self) -> &'static str { "OpenRecent" }
    fn boxed_clone(&self) -> Box<dyn Action> { Box::new(self.clone()) }
    fn build(v: gpui::private::serde_json::Value) -> Result<Box<dyn Action>> { Ok(Box::new(serde_json::from_value::<Self>(v)?)) }
    fn partial_eq(&self, _other: &dyn Action) -> bool { false }
    fn name_for_type() -> &'static str { "OpenRecent" }
}

#[derive(serde::Deserialize, PartialEq, Eq, Clone, Debug)]
pub struct ApplyTemplate {
    pub id: String,
}

impl Action for ApplyTemplate {
    fn name(&self) -> &'static str { "ApplyTemplate" }
    fn boxed_clone(&self) -> Box<dyn Action> { Box::new(self.clone()) }
    fn build(v: gpui::private::serde_json::Value) -> Result<Box<dyn Action>> { Ok(Box::new(serde_json::from_value::<Self>(v)?)) }
    fn partial_eq(&self, _other: &dyn Action) -> bool { false }
    fn name_for_type() -> &'static str { "ApplyTemplate" }
}

#[derive(serde::Deserialize, PartialEq, Eq, Clone, Debug)]
pub struct SetLanguage {
    pub id: String,
}

impl Action for SetLanguage {
    fn name(&self) -> &'static str { "SetLanguage" }
    fn boxed_clone(&self) -> Box<dyn Action> { Box::new(self.clone()) }
    fn build(v: gpui::private::serde_json::Value) -> Result<Box<dyn Action>> { Ok(Box::new(serde_json::from_value::<Self>(v)?)) }
    fn partial_eq(&self, _other: &dyn Action) -> bool { false }
    fn name_for_type() -> &'static str { "SetLanguage" }
}

#[derive(Debug, Clone, Default)]
pub struct MenuContext {
    pub has_active_editor: bool,
    pub has_active_file: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    pub has_selection: bool,
    /// Display name of the active editor's syntax highlighter (e.g. `"C#"`, `"Rust"`),
    /// or `None` when the active buffer uses Plain Text (no highlighter) or no tab is open.
    pub active_syntax: Option<String>,
}

#[cfg(target_os = "macos")]
pub fn build_native_menus(
    i18n: &I18n,
    config: &zee_core::config::Config,
    plugin_manager: Option<&zee_core::plugin::PluginManager>,
    menu_ctx: Option<&MenuContext>,
) -> Vec<Menu> {
    let default_ctx = MenuContext {
        has_active_editor: true,
        has_active_file: true,
        can_undo: true,
        can_redo: true,
        has_selection: true,
        active_syntax: None,
    };
    let ctx = menu_ctx.unwrap_or(&default_ctx);
    let mut theme_items = Vec::new();
    for theme in zee_core::theme::Theme::load_all() {
        let display_label = if zee_core::theme::is_default_theme(&theme.meta.name) {
            "OS Default"
        } else {
            &theme.meta.name
        };
        let is_current = zee_core::theme::is_same_theme(display_label, &config.theme);
        let theme_name = if is_current {
            format!("✓ {}", display_label)
        } else {
            display_label.to_string()
        };
        theme_items.push(MenuItem::action(
            theme_name,
            SetTheme { name: display_label.to_string() },
        ));
    }

    // Dynamically populate the View -> Syntax submenu from all built-in + custom syntax
    // definitions (ordered with "Plain Text" pinned first, then A-Z) so newly added built-in
    // syntaxes and user-installed `~/.config/zee/syntax/*.toml` files always appear without
    // maintaining a hardcoded list.
    let current_syntax = ctx.active_syntax.as_deref().unwrap_or("Plain Text");
    let mut syntax_items = Vec::new();
    for (idx, syntax) in zee_core::syntax::SyntaxDefinition::menu_names().into_iter().enumerate() {
        let is_plain_text = idx == 0 && syntax.eq_ignore_ascii_case("Plain Text");
        let is_current = ctx.has_active_editor && syntax.eq_ignore_ascii_case(current_syntax);
        let label = if is_current {
            format!("✓ {}", syntax)
        } else {
            syntax.clone()
        };
        syntax_items.push(
            MenuItem::action(label, SetSyntax { name: syntax })
                .disabled(!ctx.has_active_editor),
        );
        if is_plain_text {
            syntax_items.push(MenuItem::separator());
        }
    }

    let encodings = ["UTF-8", "UTF-8 with BOM", "UTF-16 LE", "UTF-16 BE", 
        "Shift-JIS", "EUC-JP", "ISO-2022-JP", "Latin-1"];

    let reopen_items = encodings.iter().map(|e| {
        MenuItem::action(e.to_string(), ReopenWithEncoding { encoding: e.to_string() })
    }).collect();

    let convert_items = encodings.iter().map(|e| {
        MenuItem::action(e.to_string(), ConvertToEncoding { encoding: e.to_string() })
    }).collect();

    let line_numbers_label = if config.line_numbers {
        format!("✓ {}", i18n.get("menu.view.line_numbers"))
    } else {
        i18n.get("menu.view.line_numbers").to_string()
    };
    let word_wrap_label = if config.word_wrap {
        format!("✓ {}", i18n.get("menu.view.word_wrap"))
    } else {
        i18n.get("menu.view.word_wrap").to_string()
    };
    let show_whitespace_label = if config.show_whitespace {
        format!("✓ {}", i18n.get("menu.view.show_whitespace"))
    } else {
        i18n.get("menu.view.show_whitespace").to_string()
    };
    let auto_close_label = if config.auto_close_brackets {
        format!("✓ {}", i18n.get("menu.view.auto_close_brackets"))
    } else {
        i18n.get("menu.view.auto_close_brackets").to_string()
    };
    let vi_mode_label = if config.vi_mode {
        format!("✓ {}", i18n.get("menu.view.vi_mode"))
    } else {
        i18n.get("menu.view.vi_mode").to_string()
    };

    let mut plugin_menu_items = Vec::new();
    let manifests = if let Some(pm) = plugin_manager {
        pm.all_manifests()
    } else {
        zee_core::plugin::PluginManager::new().all_manifests()
    };
    if manifests.is_empty() {
        plugin_menu_items.push(MenuItem::action(i18n.get("menu.plugins.no_plugins"), NoOp {}));
    } else {
        for manifest in manifests {
            let menu_commands = manifest.gui_plugins_menu_commands();
            if manifest.is_vcs_provider() {
                // Clicking a VCS provider plugin in Plugins opens the sidebar History tab directly
                // (especially handy when the side panel is currently hidden).
                plugin_menu_items.push(MenuItem::action(
                    format!("✓ {}", manifest.name),
                    OpenVcsHistory {},
                ));
            } else if menu_commands.is_empty() {
                plugin_menu_items.push(MenuItem::action(format!("✓ {}", manifest.name), NoOp {}));
            } else {
                let mut cmd_items = Vec::new();
                for cmd in menu_commands {
                    cmd_items.push(MenuItem::action(
                        cmd.clone(),
                        ExecutePluginCommand { command: cmd.clone() },
                    ));
                }
                plugin_menu_items.push(MenuItem::submenu(Menu {
                    name: manifest.name.clone().into(),
                    items: cmd_items,
                    disabled: false,
                }));
            }
        }
    }
    plugin_menu_items.push(MenuItem::separator());
    plugin_menu_items.push(MenuItem::action(i18n.get("menu.plugins.manage"), ManagePlugins {}));
    plugin_menu_items.push(MenuItem::action(i18n.get("menu.plugins.open_folder"), OpenPluginsFolder {}));

    let mut language_items = Vec::new();
    for lang in zee_core::i18n::I18n::all_available_languages() {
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
        let display_name = if is_current {
            format!("✓ {}", label)
        } else {
            label
        };
        language_items.push(MenuItem::action(
            display_name,
            SetLanguage { id: lang.id },
        ));
    }

    let mut menus = vec![
        Menu {
            name: "zee".into(),
            items: vec![
                MenuItem::action(i18n.get("menu.zee.about"), About {}),
                MenuItem::action(i18n.get("menu.help.check_for_updates"), CheckForUpdates {}),
                MenuItem::separator(),
                MenuItem::action(i18n.get("menu.app.preferences"), OpenSettings {}),
                MenuItem::separator(),
                MenuItem::action(i18n.get("menu.zee.quit"), Quit {}),
            ],
            disabled: false,
        },
        Menu {
            name: i18n.get("menu.file").into(),
            items: {
                let recent = zee_core::recent::RecentFiles::load();
                let mut recent_items = Vec::new();
                if recent.files.is_empty() {
                    recent_items.push(MenuItem::action(i18n.get("menu.file.no_recent"), NoOp {}));
                } else {
                    for p in &recent.files {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned());
                        recent_items.push(MenuItem::action(
                            name,
                            OpenRecent { path: p.to_string_lossy().into_owned() },
                        ));
                    }
                    recent_items.push(MenuItem::separator());
                    recent_items.push(MenuItem::action(i18n.get("menu.file.clear_recent"), ClearRecent {}));
                }

                let templates = zee_core::template::Template::load_all();
                let mut template_items = Vec::new();
                for tpl in &templates {
                    template_items.push(MenuItem::action(
                        tpl.name.clone(),
                        ApplyTemplate { id: tpl.id.clone() },
                    ));
                }
                template_items.push(MenuItem::separator());
                template_items.push(MenuItem::action(
                    i18n.get("menu.file.open_templates_folder"),
                    OpenTemplatesFolder {},
                ));

                vec![
                    MenuItem::action(i18n.get("menu.file.new_tab"), NewTab {}),
                    MenuItem::submenu(Menu {
                        name: i18n.get("menu.file.new_from_template").into(),
                        items: template_items,
                        disabled: false,
                    }),
                    MenuItem::action(i18n.get("menu.file.new_window"), NewWindow {}),
                    MenuItem::action(i18n.get("menu.file.open"), Open {}),
                    MenuItem::action(i18n.get("menu.file.open_folder"), OpenFolder {}),
                    MenuItem::action(i18n.get("menu.file.fuzzy_finder"), FuzzyFinder {}),
                    MenuItem::action(i18n.get("menu.file.open_gdrive"), OpenGoogleDrive {}),
                    MenuItem::submenu(Menu {
                        name: i18n.get("menu.file.open_recent").into(),
                        items: recent_items,
                        disabled: false,
                    }),
                    MenuItem::separator(),
                    MenuItem::action(i18n.get("menu.file.reload"), ReloadFile {}).disabled(!ctx.has_active_file),
                    MenuItem::separator(),
                    MenuItem::action(i18n.get("menu.file.save"), Save {}).disabled(!ctx.has_active_editor),
                    MenuItem::action(i18n.get("menu.file.save_as"), SaveAs {}).disabled(!ctx.has_active_editor),
                    MenuItem::separator(),
                    MenuItem::action(i18n.get("menu.file.close"), CloseTab {}).disabled(!ctx.has_active_editor),
                    MenuItem::separator(),
                    MenuItem::action(i18n.get("menu.file.exit"), Exit {}),
                ]
            },
            disabled: false,
        },
        Menu {
            name: i18n.get("menu.edit").into(),
            items: vec![
                MenuItem::action(i18n.get("menu.edit.undo"), Undo {}).disabled(!ctx.can_undo),
                MenuItem::action(i18n.get("menu.edit.redo"), Redo {}).disabled(!ctx.can_redo),
                MenuItem::separator(),
                MenuItem::action(i18n.get("menu.edit.cut"), Cut {}).disabled(!ctx.has_selection),
                MenuItem::action(i18n.get("menu.edit.copy"), Copy {}).disabled(!ctx.has_selection),
                MenuItem::action(i18n.get("menu.edit.paste"), Paste {}).disabled(!ctx.has_active_editor),
                MenuItem::separator(),
                MenuItem::action(i18n.get("menu.edit.find"), Find {}),
                MenuItem::action(i18n.get("menu.edit.replace"), Replace {}),
                MenuItem::action(i18n.get("menu.edit.project_search"), ProjectSearch {}),
                MenuItem::action(i18n.get("menu.edit.select_all"), SelectAll {}).disabled(!ctx.has_active_editor),
                MenuItem::action(i18n.get("menu.edit.toggle_comment"), ToggleComment {}).disabled(!ctx.has_active_editor),
                MenuItem::separator(),
                MenuItem::action(i18n.get("menu.edit.convert_tabs_to_spaces"), ConvertTabsToSpaces {}).disabled(!ctx.has_active_editor),
                MenuItem::action(i18n.get("menu.edit.convert_spaces_to_tabs"), ConvertSpacesToTabs {}).disabled(!ctx.has_active_editor),
                MenuItem::separator(),
                MenuItem::action(i18n.get("menu.edit.format_document"), FormatDocument {}).disabled(!ctx.has_active_editor),
                MenuItem::action(i18n.get("menu.edit.sort_lines"), SortLines {}).disabled(!ctx.has_active_editor),
            ],
            disabled: false,
        },
        Menu {
            name: i18n.get("menu.view").into(),
            items: vec![
                MenuItem::action(i18n.get("menu.view.sidebar"), ToggleSidebar {}),
                MenuItem::action(i18n.get("menu.view.refresh_files"), RefreshFileTree {}),
                MenuItem::separator(),
                MenuItem::action(i18n.get("menu.view.go_to_line"), GoToLine {}).disabled(!ctx.has_active_editor),
                MenuItem::separator(),
                MenuItem::action(i18n.get("menu.view.zoom_in"), ZoomIn {}),
                MenuItem::action(i18n.get("menu.view.zoom_out"), ZoomOut {}),
                MenuItem::action(i18n.get("menu.view.reset_zoom"), ResetZoom {}),
                MenuItem::separator(),
                MenuItem::action(line_numbers_label, ToggleLineNumbers {}),
                MenuItem::action(word_wrap_label, ToggleWordWrap {}),
                MenuItem::action(show_whitespace_label, ToggleShowWhitespace {}),
                MenuItem::action(auto_close_label, ToggleAutoCloseBrackets {}),
                MenuItem::action(vi_mode_label, ToggleViMode {}),
                MenuItem::separator(),
                MenuItem::submenu(Menu {
                    name: i18n.get("menu.view.encoding").into(),
                    items: vec![
                        MenuItem::submenu(Menu { name: i18n.get("menu.view.reopen_with_encoding").into(), items: reopen_items, disabled: false }),
                        MenuItem::submenu(Menu { name: i18n.get("menu.view.convert_to_encoding").into(), items: convert_items, disabled: false }),
                    ],
                    disabled: false,
                }),
                MenuItem::submenu(Menu {
                    name: i18n.get("menu.view.line_ending").into(),
                    items: vec![
                        MenuItem::action(zee_core::LineEnding::Lf.menu_label(), SetLineEndingLf {}),
                        MenuItem::action(zee_core::LineEnding::Crlf.menu_label(), SetLineEndingCrlf {}),
                        MenuItem::action(zee_core::LineEnding::Cr.menu_label(), SetLineEndingCr {}),
                    ],
                    disabled: false,
                }),
                MenuItem::submenu(Menu {
                    name: i18n.get("menu.view.theme").into(),
                    items: theme_items,
                    disabled: false,
                }),
                MenuItem::submenu(Menu {
                    name: i18n.get("menu.view.syntax").into(),
                    items: syntax_items,
                    disabled: false,
                }),
                MenuItem::submenu(Menu {
                    name: i18n.get("menu.view.language").into(),
                    items: language_items,
                    disabled: false,
                }),
                MenuItem::separator(),
                MenuItem::action(i18n.get("menu.app.preferences"), OpenSettings {}),
            ],
            disabled: false,
        },
    ];

    menus.push(Menu {
        name: i18n.get("menu.tabs").into(),
        items: vec![
            MenuItem::action(i18n.get("menu.tabs.next"), NextTab {}),
            MenuItem::action(i18n.get("menu.tabs.prev"), PrevTab {}),
            MenuItem::separator(),
            MenuItem::action(i18n.get("menu.tabs.reopen_closed"), ReopenClosedTab {}),
        ],
        disabled: false,
    });
    menus.push(Menu {
        name: i18n.get("menu.plugins").into(),
        items: plugin_menu_items,
        disabled: false,
    });
    menus.push(Menu {
        name: i18n.get("menu.help").into(),
        items: vec![
            MenuItem::action(i18n.get("menu.help.about"), About {}),
            MenuItem::action(i18n.get("menu.help.check_for_updates"), CheckForUpdates {}),
        ],
        disabled: false,
    });

    menus
}

fn load_live_gui_config_and_i18n() -> (Config, I18n) {
    let mut cfg = Config::load();
    cfg.vi_mode = false;
    let i18n = I18n::load(&cfg.language);
    (cfg, i18n)
}

pub(crate) fn is_valid_gpui_keystroke_sequence(key: &str) -> bool {
    let mut chords = key.split_whitespace().peekable();
    if chords.peek().is_none() {
        return false;
    }
    chords.all(|chord| Keystroke::parse(chord).is_ok())
}

actions!(zee, [
    // App/File
    About, CheckForUpdates, OpenSettings, Quit, Exit, New, NewTab, NewWindow, Open, OpenFolder, OpenGoogleDrive, FuzzyFinder, Save, SaveAs, CloseTab,
    ReloadFile, ClearRecent,
    ToggleTrimTrailingWhitespace, ToggleEnsureFinalNewline,
    ExportConfig, ExportAll, ImportConfig, ManagePlugins, OpenPluginsFolder, OpenTemplatesFolder,

    // Edit
    Undo, Redo, Cut, Copy, Paste, Find, Replace, ProjectSearch, SelectAll, ToggleComment,
    MoveLineUp, MoveLineDown, DuplicateLine, DeleteLine,
    ConvertTabsToSpaces, ConvertSpacesToTabs,
    FormatDocument, SortLines,
    // Tabs
    NextTab, PrevTab, ReopenClosedTab,
    // View
    ToggleSidebar, ToggleOutline, ToggleFiles, OpenVcsHistory, RefreshFileTree,
    GoToLine, ZoomIn, ZoomOut, ResetZoom, ToggleLineNumbers, ToggleWordWrap,
    ToggleShowWhitespace, ToggleAutoCloseBrackets, ToggleViMode,
    SetEncodingUtf8, SetEncodingUtf8Bom, SetEncodingUtf16Le, SetEncodingUtf16Be,
    SetEncodingShiftJis, SetEncodingEucJp, SetEncodingIso2022Jp, SetEncodingLatin1,
    SetLineEndingLf, SetLineEndingCrlf, SetLineEndingCr,
    // Search
    SearchNext, SearchPrev, SearchReplace, SearchReplaceAll, CloseFind,
    ToggleMatchCase, ToggleWholeWord, ToggleRegex,
    // Other
    NoOp
]);

#[cfg(test)]
mod tests {
    use super::is_valid_gpui_keystroke_sequence;

    #[::core::prelude::v1::test]
    fn test_custom_keystroke_sequence_validation_prevents_startup_panic() {
        assert!(is_valid_gpui_keystroke_sequence("cmd-s"));
        assert!(is_valid_gpui_keystroke_sequence("ctrl-shift-p"));
        assert!(is_valid_gpui_keystroke_sequence("alt-up"));
        assert!(is_valid_gpui_keystroke_sequence("ctrl-k ctrl-s"));

        // Invalid or non-GPUI modifier spellings must be rejected cleanly instead of panicking
        assert!(!is_valid_gpui_keystroke_sequence(""));
        assert!(!is_valid_gpui_keystroke_sequence("   "));
        assert!(!is_valid_gpui_keystroke_sequence("command-s"));
        assert!(!is_valid_gpui_keystroke_sequence("control-p"));
        assert!(!is_valid_gpui_keystroke_sequence("option-f"));
        assert!(!is_valid_gpui_keystroke_sequence("ctrl-foo-bar"));
    }
}

