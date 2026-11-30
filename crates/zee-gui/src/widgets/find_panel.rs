use gpui::*;
use crate::workspace::Workspace;
use zee_core::search::{SearchQuery, SearchFlags};
use crate::widgets::{led_color_to_gpui, ui_font_family, with_alpha};

#[derive(Clone, Debug)]
pub enum FindPanelEvent {
    Close,
}

pub struct FindPanel {
    workspace: Entity<Workspace>,
    find_text: String,
    replace_text: String,
    find_focus: FocusHandle,
    replace_focus: FocusHandle,
    is_replace_mode: bool,
    match_case: bool,
    whole_word: bool,
    use_regex: bool,
    is_visible: bool,
    replace_status: Option<String>,
    cursor_blink_visible: bool,
}

impl EventEmitter<FindPanelEvent> for FindPanel {}

impl FindPanel {
    pub fn is_visible(&self) -> bool {
        self.is_visible
    }

    /// Determines whether the caret slot should be rendered and whether it is currently
    /// opaque (visible phase of the blink cycle).
    pub fn caret_state(is_focused: bool, blink_visible: bool) -> (bool, bool) {
        if !is_focused {
            (false, false)
        } else {
            (true, blink_visible)
        }
    }

    /// Determines whether `show(replace: true)` should focus the Replace input immediately
    /// (when a search query already exists) or focus the Find input first (when empty).
    pub fn initial_focus_is_replace(replace_mode: bool, find_text: &str) -> bool {
        replace_mode && !find_text.is_empty()
    }

    pub fn new(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let panel_handle = cx.entity().downgrade();
        cx.spawn(move |_, cx: &mut AsyncApp| {
            let cx = cx.clone();
            async move {
                loop {
                    smol::Timer::after(std::time::Duration::from_millis(530)).await;
                    let Ok(cont) = panel_handle.update(&mut cx.clone(), |this, cx| {
                        if this.is_visible {
                            this.cursor_blink_visible = !this.cursor_blink_visible;
                            cx.notify();
                        }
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

        Self {
            workspace,
            find_text: String::new(),
            replace_text: String::new(),
            find_focus: cx.focus_handle(),
            replace_focus: cx.focus_handle(),
            is_replace_mode: false,
            match_case: false,
            whole_word: false,
            use_regex: false,
            is_visible: false,
            replace_status: None,
            cursor_blink_visible: true,
        }
    }

    pub fn show(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_visible = true;
        self.is_replace_mode = replace;
        self.replace_status = None;
        self.cursor_blink_visible = true;
        if Self::initial_focus_is_replace(replace, &self.find_text) {
            self.replace_focus.focus(window, cx);
        } else {
            self.find_focus.focus(window, cx);
        }
        let vp = window.viewport_size();
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = true;
            w.find_panel_replace_mode = replace;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            cx.notify();
        });
        if !self.find_text.is_empty() {
            self.run_search(window, cx);
        }
        cx.notify();
    }

    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.is_visible = false;
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = false;
            w.find_panel_replace_mode = false;
            cx.notify();
        });
        cx.emit(FindPanelEvent::Close);
        cx.notify();
    }

    fn current_query(&self) -> SearchQuery {
        SearchQuery {
            pattern: self.find_text.clone(),
            flags: SearchFlags {
                match_case: self.match_case,
                whole_word: self.whole_word,
                use_regex: self.use_regex,
            },
        }
    }

    fn run_search(&self, window: &Window, cx: &mut Context<Self>) {
        let query = self.current_query();
        let vp = window.viewport_size();
        let is_visible = self.is_visible;
        let is_replace_mode = self.is_replace_mode;
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = is_visible;
            w.find_panel_replace_mode = is_replace_mode;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            w.run_search(&query);
            cx.notify();
        });
    }

    fn handle_search_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vp = window.viewport_size();
        let is_visible = self.is_visible;
        let is_replace_mode = self.is_replace_mode;
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = is_visible;
            w.find_panel_replace_mode = is_replace_mode;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            w.search_next();
            cx.notify();
        });
        cx.notify();
    }

    fn handle_search_prev(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vp = window.viewport_size();
        let is_visible = self.is_visible;
        let is_replace_mode = self.is_replace_mode;
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = is_visible;
            w.find_panel_replace_mode = is_replace_mode;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            w.search_prev();
            cx.notify();
        });
        cx.notify();
    }

    fn handle_search_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.current_query();
        let replace_text = self.replace_text.clone();
        let vp = window.viewport_size();
        let is_visible = self.is_visible;
        let is_replace_mode = self.is_replace_mode;
        let mut replaced = false;
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = is_visible;
            w.find_panel_replace_mode = is_replace_mode;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            replaced = w.replace_current(&query, &replace_text);
            cx.notify();
        });
        if replaced {
            self.replace_status = Some("Replaced 1 occurrence".to_string());
        } else {
            self.replace_status = Some("No match to replace".to_string());
        }
        cx.notify();
    }

    fn handle_search_replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.current_query();
        let replace_text = self.replace_text.clone();
        let vp = window.viewport_size();
        let is_visible = self.is_visible;
        let is_replace_mode = self.is_replace_mode;
        let mut count = 0;
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = is_visible;
            w.find_panel_replace_mode = is_replace_mode;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            count = w.replace_all(&query, &replace_text);
            cx.notify();
        });
        if count == 0 {
            self.replace_status = Some("No matches found".to_string());
        } else if count == 1 {
            self.replace_status = Some("Replaced 1 occurrence".to_string());
        } else {
            self.replace_status = Some(format!("Replaced {} occurrences", count));
        }
        cx.notify();
    }

    fn handle_find_keydown(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.platform || event.keystroke.modifiers.control {
            return;
        }
        self.cursor_blink_visible = true;
        match event.keystroke.key.as_str() {
            "enter" => {
                if event.keystroke.modifiers.shift {
                    self.handle_search_prev(window, cx);
                } else {
                    self.handle_search_next(window, cx);
                }
            }
            "tab"
                if self.is_replace_mode => {
                    self.replace_focus.focus(window, cx);
                }
            "escape" => self.hide(cx),
            "backspace" => {
                self.find_text.pop();
                self.run_search(window, cx);
            }
            k if k.len() == 1 => {
                self.find_text.push_str(k);
                self.run_search(window, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn handle_replace_keydown(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.platform || event.keystroke.modifiers.control {
            return;
        }
        self.cursor_blink_visible = true;
        match event.keystroke.key.as_str() {
            "enter" => {
                self.handle_search_replace(window, cx);
            }
            "tab" => {
                self.find_focus.focus(window, cx);
            }
            "escape" => self.hide(cx),
            "backspace" => {
                self.replace_text.pop();
            }
            k if k.len() == 1 => {
                self.replace_text.push_str(k);
            }
            _ => {}
        }
        cx.notify();
    }

    fn render_input_field_content(
        text: &str,
        placeholder: &str,
        is_focused: bool,
        blink_visible: bool,
        fg: Rgba,
        caret_color: Rgba,
    ) -> Div {
        let (show_caret, caret_opaque) = Self::caret_state(is_focused, blink_visible);
        let active_caret_bg = if caret_opaque {
            caret_color
        } else {
            gpui::rgba(0x00000000)
        };
        let make_caret = || {
            div()
                .flex_none()
                .w(px(2.0))
                .h(px(14.0))
                .rounded_xs()
                .bg(active_caret_bg)
        };

        if text.is_empty() {
            div()
                .flex()
                .items_center()
                .gap(px(1.0))
                .children(if show_caret { Some(make_caret()) } else { None })
                .child(
                    div()
                        .text_color(with_alpha(fg, 0.45))
                        .text_size(px(12.0))
                        .child(placeholder.to_string()),
                )
        } else {
            div()
                .flex()
                .items_center()
                .child(div().text_size(px(12.0)).text_color(fg).child(text.to_string()))
                .children(if show_caret { Some(make_caret()) } else { None })
        }
    }
}

impl Render for FindPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_visible {
            return div().h_0();
        }

        let workspace = self.workspace.read(cx);
        let theme = &workspace.theme;
        let bg = led_color_to_gpui(theme.ui.panel_bg);
        let fg = led_color_to_gpui(theme.ui.panel_fg);
        let border = with_alpha(led_color_to_gpui(theme.editor.line_number), 0.35);
        let input_bg = led_color_to_gpui(theme.editor.background);
        let accent = led_color_to_gpui(theme.syntax.keyword.unwrap_or(theme.editor.cursor));
        let caret_color = led_color_to_gpui(theme.editor.cursor);
        let button_bg = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.08);
        let button_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.18);

        let (match_count, current_idx) = if let Some(editor) = workspace.active_editor() {
            (editor.find_results.len(), editor.current_match_idx)
        } else {
            (0, None)
        };
        let match_badge = if self.find_text.is_empty() {
            "".to_string()
        } else if match_count == 0 {
            "No results".to_string()
        } else if let Some(idx) = current_idx {
            format!("{} of {}", idx + 1, match_count)
        } else {
            format!("{} results", match_count)
        };

        let match_case = self.match_case;
        let whole_word = self.whole_word;
        let use_regex = self.use_regex;

        let is_find_focused = self.find_focus.is_focused(window);
        let is_replace_focused = self.replace_focus.is_focused(window);

        div()
            .w_full()
            .flex()
            .flex_col()
            .bg(bg)
            .text_color(fg)
            .border_b_1()
            .border_color(border)
            .font_family(ui_font_family())
            .px_3()
            .py_2()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_grow()
                            .h(px(28.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .bg(input_bg)
                            .border_1()
                            .border_color(if is_find_focused { accent } else { border })
                            .rounded_md()
                            .px_2p5()
                            .cursor_text()
                            .track_focus(&self.find_focus)
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                this.find_focus.focus(window, cx);
                                this.cursor_blink_visible = true;
                                cx.notify();
                            }))
                            .on_key_down(cx.listener(Self::handle_find_keydown))
                            .child(Self::render_input_field_content(
                                &self.find_text,
                                "Find...",
                                is_find_focused,
                                self.cursor_blink_visible,
                                fg,
                                caret_color,
                            ))
                            .children(if !match_badge.is_empty() {
                                Some(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(if match_count == 0 { gpui::rgb(0xe53935) } else { with_alpha(fg, 0.65) })
                                        .child(match_badge)
                                )
                            } else {
                                None
                            })
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .h(px(26.0))
                                    .px_2()
                                    .rounded_md()
                                    .text_size(px(11.0))
                                    .cursor_pointer()
                                    .bg(if match_case { accent } else { button_bg })
                                    .text_color(if match_case { gpui::rgb(0xffffff) } else { fg })
                                    .hover(move |s| if !match_case { s.bg(button_hover) } else { s })
                                    .child("Aa")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                        this.match_case = !this.match_case;
                                        this.run_search(window, cx);
                                        cx.notify();
                                    }))
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .h(px(26.0))
                                    .px_2()
                                    .rounded_md()
                                    .text_size(px(11.0))
                                    .cursor_pointer()
                                    .bg(if whole_word { accent } else { button_bg })
                                    .text_color(if whole_word { gpui::rgb(0xffffff) } else { fg })
                                    .hover(move |s| if !whole_word { s.bg(button_hover) } else { s })
                                    .child("\\b")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                        this.whole_word = !this.whole_word;
                                        this.run_search(window, cx);
                                        cx.notify();
                                    }))
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .h(px(26.0))
                                    .px_2()
                                    .rounded_md()
                                    .text_size(px(11.0))
                                    .cursor_pointer()
                                    .bg(if use_regex { accent } else { button_bg })
                                    .text_color(if use_regex { gpui::rgb(0xffffff) } else { fg })
                                    .hover(move |s| if !use_regex { s.bg(button_hover) } else { s })
                                    .child(".*")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                        this.use_regex = !this.use_regex;
                                        this.run_search(window, cx);
                                        cx.notify();
                                    }))
                            )
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(12.0))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(button_hover))
                                    .child("▲")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.handle_search_prev(window, cx)))
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(12.0))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(button_hover))
                                    .child("▼")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.handle_search_next(window, cx)))
                            )
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded_md()
                            .text_size(px(14.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgba(0xffffff22)))
                            .child("×")
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.hide(cx)))
                    )
            )
            .child(if self.is_replace_mode {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_grow()
                            .h(px(28.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .bg(input_bg)
                            .border_1()
                            .border_color(if is_replace_focused { accent } else { border })
                            .rounded_md()
                            .px_2p5()
                            .cursor_text()
                            .track_focus(&self.replace_focus)
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                this.replace_focus.focus(window, cx);
                                this.cursor_blink_visible = true;
                                cx.notify();
                            }))
                            .on_key_down(cx.listener(Self::handle_replace_keydown))
                            .child(Self::render_input_field_content(
                                &self.replace_text,
                                "Replace with...",
                                is_replace_focused,
                                self.cursor_blink_visible,
                                fg,
                                caret_color,
                            ))
                            .children(self.replace_status.as_ref().map(|status| div()
                                        .text_size(px(10.5))
                                        .text_color(with_alpha(fg, 0.7))
                                        .child(status.clone())))
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .h(px(26.0))
                                    .px_2p5()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(11.5))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(button_hover))
                                    .child("Replace")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.handle_search_replace(window, cx)))
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .h(px(26.0))
                                    .px_2p5()
                                    .rounded_md()
                                    .bg(button_bg)
                                    .text_size(px(11.5))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(button_hover))
                                    .child("Replace All")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.handle_search_replace_all(window, cx)))
                            )
                    )
                    .child(
                        // Spacer to align with top close button
                        div().w(px(24.0))
                    )
            } else {
                div()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::FindPanel;

    #[test]
    fn test_find_panel_caret_state_and_initial_focus() {
        // Unfocused input must never show a caret
        assert_eq!(FindPanel::caret_state(false, true), (false, false));
        assert_eq!(FindPanel::caret_state(false, false), (false, false));

        // Focused input keeps caret slot stable across blink phases
        assert_eq!(FindPanel::caret_state(true, true), (true, true));
        assert_eq!(FindPanel::caret_state(true, false), (true, false));

        // Initial focus rules for Find vs Replace mode
        assert!(!FindPanel::initial_focus_is_replace(false, ""));
        assert!(!FindPanel::initial_focus_is_replace(false, "needle"));
        assert!(!FindPanel::initial_focus_is_replace(true, ""));
        assert!(FindPanel::initial_focus_is_replace(true, "needle"));
    }

    #[test]
    fn test_find_panel_renders_caret_and_click_focus_in_find_and_replace_inputs() {
        let src = include_str!("find_panel.rs").replace("\r\n", "\n");
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(&src);

        // Both Find and Replace input fields must render via render_input_field_content with focus + blink state
        assert_eq!(
            prod_src.matches("Self::render_input_field_content(").count(),
            2,
            "Both Find and Replace inputs must render a visible focused caret via render_input_field_content"
        );
        assert!(
            prod_src.contains("is_find_focused,\n                                self.cursor_blink_visible,"),
            "Find input must pass is_find_focused and cursor_blink_visible to caret renderer"
        );
        assert!(
            prod_src.contains("is_replace_focused,\n                                self.cursor_blink_visible,"),
            "Replace input must pass is_replace_focused and cursor_blink_visible to caret renderer"
        );

        // Clicking either input box must focus it and immediately show the caret
        assert!(
            prod_src.contains("this.find_focus.focus(window, cx);\n                                this.cursor_blink_visible = true;"),
            "Clicking the Find input box must focus it and show the caret immediately"
        );
        assert!(
            prod_src.contains("this.replace_focus.focus(window, cx);\n                                this.cursor_blink_visible = true;"),
            "Clicking the Replace input box must focus it and show the caret immediately"
        );

        // Caret blink loop must toggle visibility while the panel is open
        assert!(
            prod_src.contains("this.cursor_blink_visible = !this.cursor_blink_visible;"),
            "FindPanel must run a blink timer for the input caret"
        );
    }
}

