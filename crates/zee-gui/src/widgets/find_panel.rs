//! In-buffer Find & Replace panel with full UTF-16 IME (Japanese/CJK) support,
//! cursor navigation, selection, and clipboard editing (`Cmd/Ctrl+A/C/X/V`).
//!
//! # Input Architecture
//! Both the Find and Replace fields are backed by [`SingleLineInput`] and wired to
//! GPUI's [`EntityInputHandler`] via per-field `canvas` overlays that call
//! `window.handle_input(&focus_handle, ElementInputHandler::new(bounds, entity), cx)`.
//! Printable characters (ASCII, symbols, and Japanese IME composition/commit) flow
//! exclusively through `EntityInputHandler` so there is never double-insertion or
//! ASCII-only `k.len() == 1` filtering.

use gpui::*;
use crate::workspace::Workspace;
use zee_core::search::{SearchQuery, SearchFlags};
use crate::widgets::{led_color_to_gpui, ui_font_family, with_alpha};
use crate::widgets::text_input::SingleLineInput;

#[derive(Clone, Debug)]
pub enum FindPanelEvent {
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveField {
    Find,
    Replace,
}

pub struct FindPanel {
    workspace: Entity<Workspace>,
    find_input: SingleLineInput,
    replace_input: SingleLineInput,
    find_focus: FocusHandle,
    replace_focus: FocusHandle,
    active_field: ActiveField,
    last_find_bounds: Option<Bounds<Pixels>>,
    last_replace_bounds: Option<Bounds<Pixels>>,
    is_replace_mode: bool,
    match_case: bool,
    whole_word: bool,
    use_regex: bool,
    in_selection: bool,
    selection_scope: Option<std::ops::Range<usize>>,
    scope_editor_id: Option<u64>,
    regex_error: Option<String>,
    is_visible: bool,
    replace_status: Option<String>,
    cursor_blink_visible: bool,
}

impl EventEmitter<FindPanelEvent> for FindPanel {}

impl FindPanel {
    pub fn is_visible(&self) -> bool {
        self.is_visible
    }

    /// Returns `true` when the Find panel is visible and either of its input fields holds focus.
    pub fn has_focus(&self, window: &Window) -> bool {
        self.is_visible
            && (self.find_focus.is_focused(window) || self.replace_focus.is_focused(window))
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

    /// Extracts a single-line selection from the active editor suitable for prefilling
    /// the Find box when opening `Cmd/Ctrl+F`. Multi-line selections are ignored.
    pub fn extract_prefill_from_selection(selected_text: Option<&str>) -> Option<String> {
        let sel = selected_text?;
        if sel.is_empty() || sel.contains('\n') || sel.contains('\r') {
            return None;
        }
        Some(sel.to_string())
    }

    /// Resolves the active search/replace selection scope, ensuring a scope captured in one tab
    /// is never applied to a different editor tab after switching tabs.
    pub fn resolve_active_scope(
        in_selection: bool,
        scope: Option<&std::ops::Range<usize>>,
        scope_editor_id: Option<u64>,
        active_editor_id: Option<u64>,
    ) -> Option<std::ops::Range<usize>> {
        if !in_selection {
            return None;
        }
        match (scope_editor_id, active_editor_id) {
            (Some(captured), Some(active)) if captured == active => scope.cloned(),
            _ => None,
        }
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
            find_input: SingleLineInput::new(),
            replace_input: SingleLineInput::new(),
            find_focus: cx.focus_handle(),
            replace_focus: cx.focus_handle(),
            active_field: ActiveField::Find,
            last_find_bounds: None,
            last_replace_bounds: None,
            is_replace_mode: false,
            match_case: false,
            whole_word: false,
            use_regex: false,
            in_selection: false,
            selection_scope: None,
            scope_editor_id: None,
            regex_error: None,
            is_visible: false,
            replace_status: None,
            cursor_blink_visible: true,
        }
    }

    fn resolved_active_field(&self, window: &Window) -> ActiveField {
        if self.replace_focus.is_focused(window) {
            ActiveField::Replace
        } else if self.find_focus.is_focused(window) {
            ActiveField::Find
        } else {
            self.active_field
        }
    }

    fn input_for_field(&self, field: ActiveField) -> &SingleLineInput {
        match field {
            ActiveField::Find => &self.find_input,
            ActiveField::Replace => &self.replace_input,
        }
    }

    fn input_for_field_mut(&mut self, field: ActiveField) -> &mut SingleLineInput {
        match field {
            ActiveField::Find => &mut self.find_input,
            ActiveField::Replace => &mut self.replace_input,
        }
    }

    pub fn show(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Inspect active editor selection:
        // - Single-line selection -> prefill Find box.
        // - Multi-line selection (when opening Replace) -> auto-scope to "In Selection".
        let (selected_prefill, multiline_scope, active_editor_id) = {
            let ws = self.workspace.read(cx);
            let ed_id = ws.active_editor().map(|ed| ed.id);
            let (prefill, scope) = ws
                .active_editor()
                .and_then(|ed| {
                    let range = ed.selection.clone()?;
                    let total_chars = ed.rope.len_chars();
                    let clamped_start = range.start.min(total_chars);
                    let clamped_end = range.end.min(total_chars);
                    if clamped_start >= clamped_end {
                        return None;
                    }
                    let clamped_range = clamped_start..clamped_end;
                    let s = ed.rope.slice(clamped_range.clone()).to_string();
                    if let Some(single) = Self::extract_prefill_from_selection(Some(&s)) {
                        Some((Some(single), None))
                    } else if replace {
                        Some((None, Some(clamped_range)))
                    } else {
                        None
                    }
                })
                .unwrap_or((None, None));
            (prefill, scope, ed_id)
        };
        if let Some(scope) = multiline_scope {
            self.in_selection = true;
            self.selection_scope = Some(scope);
            self.scope_editor_id = active_editor_id;
        } else {
            self.in_selection = false;
            self.selection_scope = None;
            self.scope_editor_id = None;
        }
        self.find_input.unmark_text();
        self.replace_input.unmark_text();
        if let Some(prefill) = selected_prefill {
            self.find_input.set_text(prefill);
            self.find_input.select_all();
        } else if !self.find_input.is_empty() && !replace {
            self.find_input.select_all();
        }

        self.is_visible = true;
        self.is_replace_mode = replace;
        self.replace_status = None;
        self.regex_error = None;
        self.cursor_blink_visible = true;
        if Self::initial_focus_is_replace(replace, self.find_input.text()) {
            self.active_field = ActiveField::Replace;
            self.replace_focus.focus(window, cx);
        } else {
            self.active_field = ActiveField::Find;
            self.find_focus.focus(window, cx);
        }
        let vp = window.viewport_size();
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = true;
            w.find_panel_replace_mode = replace;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            cx.notify();
        });
        if !self.find_input.is_empty() {
            self.run_search(window, cx);
        }
        cx.notify();
    }

    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.is_visible = false;
        self.in_selection = false;
        self.selection_scope = None;
        self.scope_editor_id = None;
        self.regex_error = None;
        self.find_input.unmark_text();
        self.replace_input.unmark_text();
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
            pattern: self.find_input.text().to_string(),
            flags: SearchFlags {
                match_case: self.match_case,
                whole_word: self.whole_word,
                use_regex: self.use_regex,
            },
        }
    }

    fn active_scope(&mut self, cx: &App) -> Option<std::ops::Range<usize>> {
        let active_id = self.workspace.read(cx).active_editor().map(|e| e.id);
        let resolved = Self::resolve_active_scope(
            self.in_selection,
            self.selection_scope.as_ref(),
            self.scope_editor_id,
            active_id,
        );
        if self.in_selection && resolved.is_none() {
            // Active tab changed away from the editor where the selection scope was captured.
            self.in_selection = false;
            self.selection_scope = None;
            self.scope_editor_id = None;
        }
        resolved
    }

    fn run_search(&mut self, window: &Window, cx: &mut Context<Self>) {
        let query = self.current_query();
        let scope = self.active_scope(cx);
        let vp = window.viewport_size();
        let is_visible = self.is_visible;
        let is_replace_mode = self.is_replace_mode;
        let mut search_err: Option<String> = None;
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = is_visible;
            w.find_panel_replace_mode = is_replace_mode;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            if let Err(err) = w.run_search_in_range(&query, scope) {
                search_err = Some(err);
            }
            cx.notify();
        });
        self.regex_error = search_err;
    }

    fn ensure_results_fresh_for_active_editor(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.find_input.is_empty() {
            return false;
        }
        let needs_rerun = {
            let ws = self.workspace.read(cx);
            ws.active_editor()
                .map(|ed| {
                    ed.find_results.is_empty()
                        || ed
                            .find_results
                            .iter()
                            .any(|m| m.char_range.end > ed.rope.len_chars())
                })
                .unwrap_or(false)
        };
        if needs_rerun {
            self.run_search(window, cx);
            true
        } else {
            false
        }
    }

    fn handle_search_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ensure_results_fresh_for_active_editor(window, cx) {
            // `run_search` already jumped to the first match on the active editor
            cx.notify();
            return;
        }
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
        if self.ensure_results_fresh_for_active_editor(window, cx) {
            cx.notify();
            return;
        }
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
        let replace_text = self.replace_input.text().to_string();
        let vp = window.viewport_size();
        let is_visible = self.is_visible;
        let is_replace_mode = self.is_replace_mode;
        let mut scope = self.active_scope(cx);
        let mut replaced = false;
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = is_visible;
            w.find_panel_replace_mode = is_replace_mode;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            replaced = w.replace_current_in_range(&query, &replace_text, scope.as_mut());
            cx.notify();
        });
        if self.in_selection {
            self.selection_scope = scope;
        }
        if replaced {
            self.replace_status = Some("Replaced 1 occurrence".to_string());
        } else {
            self.replace_status = Some("No match to replace".to_string());
        }
        cx.notify();
    }

    fn handle_search_replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.current_query();
        let replace_text = self.replace_input.text().to_string();
        let vp = window.viewport_size();
        let is_visible = self.is_visible;
        let is_replace_mode = self.is_replace_mode;
        let mut scope = self.active_scope(cx);
        let mut count = 0;
        self.workspace.update(cx, |w, cx| {
            w.find_panel_visible = is_visible;
            w.find_panel_replace_mode = is_replace_mode;
            w.sync_viewport_from_window_size(vp.width / px(1.0), vp.height / px(1.0));
            count = w.replace_all_in_range(&query, &replace_text, scope.as_mut());
            cx.notify();
        });
        if self.in_selection {
            self.selection_scope = scope;
        }
        if count == 0 {
            self.replace_status = Some("No matches found".to_string());
        } else if count == 1 {
            self.replace_status = Some("Replaced 1 occurrence".to_string());
        } else {
            self.replace_status = Some(format!("Replaced {} occurrences", count));
        }
        cx.notify();
    }

    pub fn handle_copy(&mut self, window: &Window, cx: &mut Context<Self>) {
        let field = self.resolved_active_field(window);
        if let Some(text) = self.input_for_field(field).copy_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub fn handle_cut(&mut self, window: &Window, cx: &mut Context<Self>) {
        let field = self.resolved_active_field(window);
        if let Some(text) = self.input_for_field_mut(field).cut_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.cursor_blink_visible = true;
            if field == ActiveField::Find {
                self.run_search(window, cx);
            }
            cx.notify();
        }
    }

    pub fn handle_paste(&mut self, text: &str, window: &Window, cx: &mut Context<Self>) {
        let field = self.resolved_active_field(window);
        self.input_for_field_mut(field).insert_text(text);
        self.cursor_blink_visible = true;
        if field == ActiveField::Find {
            self.run_search(window, cx);
        }
        cx.notify();
    }

    pub fn handle_select_all(&mut self, window: &Window, cx: &mut Context<Self>) {
        let field = self.resolved_active_field(window);
        self.input_for_field_mut(field).select_all();
        self.cursor_blink_visible = true;
        cx.notify();
    }

    fn handle_field_shortcuts(
        &mut self,
        field: ActiveField,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let primary_mod = if cfg!(target_os = "macos") {
            event.keystroke.modifiers.platform
        } else {
            event.keystroke.modifiers.control
        };
        if !primary_mod {
            return false;
        }

        match event.keystroke.key.as_str() {
            "a" => {
                self.active_field = field;
                self.input_for_field_mut(field).select_all();
                cx.stop_propagation();
                cx.notify();
                true
            }
            "c" => {
                self.active_field = field;
                if let Some(text) = self.input_for_field(field).copy_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                cx.stop_propagation();
                true
            }
            "x" => {
                self.active_field = field;
                if let Some(text) = self.input_for_field_mut(field).cut_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    if field == ActiveField::Find {
                        self.run_search(window, cx);
                    }
                    cx.notify();
                }
                cx.stop_propagation();
                true
            }
            "v" => {
                self.active_field = field;
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.input_for_field_mut(field).insert_text(&text);
                    if field == ActiveField::Find {
                        self.run_search(window, cx);
                    }
                    cx.notify();
                }
                cx.stop_propagation();
                true
            }
            _ => false,
        }
    }

    fn handle_find_keydown(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.active_field = ActiveField::Find;
        self.cursor_blink_visible = true;

        if self.handle_field_shortcuts(ActiveField::Find, event, window, cx) {
            return;
        }
        if event.keystroke.modifiers.platform
            || event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt
        {
            return;
        }
        // Let the OS IME commit/cancel active composition before Find handles Enter/Escape.
        if self.find_input.is_composing() {
            return;
        }

        let shift = event.keystroke.modifiers.shift;
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                if shift {
                    self.handle_search_prev(window, cx);
                } else {
                    self.handle_search_next(window, cx);
                }
            }
            "tab" if self.is_replace_mode => {
                cx.stop_propagation();
                self.find_input.unmark_text();
                self.active_field = ActiveField::Replace;
                self.replace_focus.focus(window, cx);
            }
            "escape" => {
                cx.stop_propagation();
                self.hide(cx);
            }
            "backspace" => {
                cx.stop_propagation();
                if self.find_input.backspace() {
                    self.run_search(window, cx);
                }
            }
            "delete" => {
                cx.stop_propagation();
                if self.find_input.delete_forward() {
                    self.run_search(window, cx);
                }
            }
            "left" => {
                cx.stop_propagation();
                self.find_input.move_left(shift);
            }
            "right" => {
                cx.stop_propagation();
                self.find_input.move_right(shift);
            }
            "home" => {
                cx.stop_propagation();
                self.find_input.move_home(shift);
            }
            "end" => {
                cx.stop_propagation();
                self.find_input.move_end(shift);
            }
            _ => {}
        }
        cx.notify();
    }

    fn handle_replace_keydown(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.active_field = ActiveField::Replace;
        self.cursor_blink_visible = true;

        if self.handle_field_shortcuts(ActiveField::Replace, event, window, cx) {
            return;
        }
        if event.keystroke.modifiers.platform
            || event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt
        {
            return;
        }
        if self.replace_input.is_composing() {
            return;
        }

        let shift = event.keystroke.modifiers.shift;
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                self.handle_search_replace(window, cx);
            }
            "tab" => {
                cx.stop_propagation();
                self.replace_input.unmark_text();
                self.active_field = ActiveField::Find;
                self.find_focus.focus(window, cx);
            }
            "escape" => {
                cx.stop_propagation();
                self.hide(cx);
            }
            "backspace" => {
                cx.stop_propagation();
                self.replace_input.backspace();
            }
            "delete" => {
                cx.stop_propagation();
                self.replace_input.delete_forward();
            }
            "left" => {
                cx.stop_propagation();
                self.replace_input.move_left(shift);
            }
            "right" => {
                cx.stop_propagation();
                self.replace_input.move_right(shift);
            }
            "home" => {
                cx.stop_propagation();
                self.replace_input.move_home(shift);
            }
            "end" => {
                cx.stop_propagation();
                self.replace_input.move_end(shift);
            }
            _ => {}
        }
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn render_input_field_content(
        input: &SingleLineInput,
        placeholder: &str,
        is_focused: bool,
        blink_visible: bool,
        fg: Rgba,
        caret_color: Rgba,
        selection_bg: Rgba,
    ) -> Div {
        let (_show_caret, caret_opaque) = Self::caret_state(is_focused, blink_visible);
        input.render_content(
            placeholder,
            is_focused,
            caret_opaque,
            12.0,
            fg,
            caret_color,
            selection_bg,
        )
    }
}

impl EntityInputHandler for FindPanel {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        actual_range: &mut Option<std::ops::Range<usize>>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let field = self.resolved_active_field(window);
        let (text, adjusted) = self.input_for_field(field).text_for_range_utf16(range_utf16)?;
        *actual_range = Some(adjusted);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !self.is_visible {
            return None;
        }
        let field = self.resolved_active_field(window);
        let (range, reversed) = self.input_for_field(field).selected_range_utf16();
        Some(UTF16Selection { range, reversed })
    }

    fn marked_text_range(&self, window: &mut Window, _cx: &mut Context<Self>) -> Option<std::ops::Range<usize>> {
        let field = self.resolved_active_field(window);
        self.input_for_field(field).marked_range_utf16()
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Unmark whichever field(s) are currently composing so focus switches never leave
        // the outgoing field stuck in `is_composing() == true`.
        let find_was_composing = self.find_input.is_composing();
        self.find_input.unmark_text();
        self.replace_input.unmark_text();
        if find_was_composing || self.resolved_active_field(window) == ActiveField::Find {
            self.run_search(window, cx);
        }
        cx.notify();
    }

    fn accepts_text_input(&self, window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.has_focus(window)
    }

    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_visible {
            return;
        }
        let field = self.resolved_active_field(window);
        self.active_field = field;
        self.cursor_blink_visible = true;
        self.input_for_field_mut(field).replace_text_in_range_utf16(replacement_range, text);
        if field == ActiveField::Find {
            self.run_search(window, cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_to_replace: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_visible {
            return;
        }
        let field = self.resolved_active_field(window);
        self.active_field = field;
        self.cursor_blink_visible = true;
        self.input_for_field_mut(field).replace_and_mark_text_in_range_utf16(
            range_to_replace,
            new_text,
            new_selected_range_utf16,
        );
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let field = self.resolved_active_field(window);
        let box_bounds = match field {
            ActiveField::Find => self.last_find_bounds.unwrap_or(element_bounds),
            ActiveField::Replace => self.last_replace_bounds.unwrap_or(element_bounds),
        };
        Some(self.input_for_field(field).ime_bounds_for_range(range_utf16, box_bounds, 12.0, 10.0))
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
        let selection_bg = with_alpha(led_color_to_gpui(theme.editor.selection), 0.75);
        let button_bg = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.08);
        let button_hover = with_alpha(led_color_to_gpui(theme.ui.status_bar_fg), 0.18);

        let (match_count, current_idx) = if let Some(editor) = workspace.active_editor() {
            (editor.find_results.len(), editor.current_match_idx)
        } else {
            (0, None)
        };
        let has_regex_error = self.regex_error.is_some();
        let match_badge = if let Some(ref err) = self.regex_error {
            format!("Regex error: {}", err)
        } else if self.find_input.is_empty() {
            "".to_string()
        } else if match_count == 0 {
            "No results".to_string()
        } else if let Some(idx) = current_idx {
            format!("{} of {}", idx + 1, match_count)
        } else {
            format!("{} results", match_count)
        };

        let active_editor_id = workspace.active_editor().map(|e| e.id);
        let match_case = self.match_case;
        let whole_word = self.whole_word;
        let use_regex = self.use_regex;
        let in_selection = Self::resolve_active_scope(
            self.in_selection,
            self.selection_scope.as_ref(),
            self.scope_editor_id,
            active_editor_id,
        )
        .is_some();

        let is_find_focused = self.find_focus.is_focused(window);
        let is_replace_focused = self.replace_focus.is_focused(window);

        let entity_for_find = cx.entity().clone();
        let find_focus_for_ime = self.find_focus.clone();
        let entity_for_replace = cx.entity().clone();
        let replace_focus_for_ime = self.replace_focus.clone();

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
                            .relative()
                            .flex_grow()
                            .h(px(28.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .bg(input_bg)
                            .border_1()
                            .border_color(if has_regex_error {
                                gpui::rgb(0xe53935).into()
                            } else if is_find_focused {
                                accent
                            } else {
                                border
                            })
                            .rounded_md()
                            .px_2p5()
                            .cursor_text()
                            .track_focus(&self.find_focus)
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                this.replace_input.unmark_text();
                                this.active_field = ActiveField::Find;
                                this.find_focus.focus(window, cx);
                                this.cursor_blink_visible = true;
                                cx.notify();
                            }))
                            .on_key_down(cx.listener(Self::handle_find_keydown))
                            .child(
                                canvas(
                                    move |_bounds, _window, _cx| {},
                                    move |bounds, (), window, cx| {
                                        entity_for_find.update(cx, |this, _| {
                                            this.last_find_bounds = Some(bounds);
                                        });
                                        if find_focus_for_ime.is_focused(window) {
                                            window.handle_input(
                                                &find_focus_for_ime,
                                                ElementInputHandler::new(bounds, entity_for_find.clone()),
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
                            .child(Self::render_input_field_content(
                                &self.find_input,
                                "Find...",
                                is_find_focused,
                                self.cursor_blink_visible,
                                fg,
                                caret_color,
                                selection_bg,
                            ))
                            .children(if !match_badge.is_empty() {
                                Some(
                                    div()
                                        .flex_none()
                                        .pl_2()
                                        .text_size(px(10.5))
                                        .text_color(if has_regex_error || match_count == 0 { gpui::rgb(0xe53935) } else { with_alpha(fg, 0.65) })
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
                                    .bg(if in_selection { accent } else { button_bg })
                                    .text_color(if in_selection { gpui::rgb(0xffffff) } else { fg })
                                    .hover(move |s| if !in_selection { s.bg(button_hover) } else { s })
                                    .child("Sel")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                        let active_id = this.workspace.read(cx).active_editor().map(|e| e.id);
                                        let currently_active_scope = Self::resolve_active_scope(
                                            this.in_selection,
                                            this.selection_scope.as_ref(),
                                            this.scope_editor_id,
                                            active_id,
                                        )
                                        .is_some();
                                        if currently_active_scope {
                                            this.in_selection = false;
                                            this.selection_scope = None;
                                            this.scope_editor_id = None;
                                        } else {
                                            let captured = this
                                                .workspace
                                                .read(cx)
                                                .active_editor()
                                                .and_then(|ed| {
                                                    let range = ed.selection.clone()?;
                                                    (range.start < range.end).then_some((ed.id, range))
                                                });
                                            if let Some((ed_id, scope)) = captured {
                                                this.in_selection = true;
                                                this.selection_scope = Some(scope);
                                                this.scope_editor_id = Some(ed_id);
                                            }
                                        }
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
                            .relative()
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
                                if this.find_input.is_composing() {
                                    this.find_input.unmark_text();
                                    this.run_search(window, cx);
                                }
                                this.active_field = ActiveField::Replace;
                                this.replace_focus.focus(window, cx);
                                this.cursor_blink_visible = true;
                                cx.notify();
                            }))
                            .on_key_down(cx.listener(Self::handle_replace_keydown))
                            .child(
                                canvas(
                                    move |_bounds, _window, _cx| {},
                                    move |bounds, (), window, cx| {
                                        entity_for_replace.update(cx, |this, _| {
                                            this.last_replace_bounds = Some(bounds);
                                        });
                                        if replace_focus_for_ime.is_focused(window) {
                                            window.handle_input(
                                                &replace_focus_for_ime,
                                                ElementInputHandler::new(bounds, entity_for_replace.clone()),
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
                            .child(Self::render_input_field_content(
                                &self.replace_input,
                                "Replace with...",
                                is_replace_focused,
                                self.cursor_blink_visible,
                                fg,
                                caret_color,
                                selection_bg,
                            ))
                            .children(self.replace_status.as_ref().map(|status| div()
                                        .flex_none()
                                        .pl_2()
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

        // Prefill extraction from active editor selection
        assert_eq!(FindPanel::extract_prefill_from_selection(None), None);
        assert_eq!(FindPanel::extract_prefill_from_selection(Some("")), None);
        assert_eq!(FindPanel::extract_prefill_from_selection(Some("日本語検索")), Some("日本語検索".to_string()));
        assert_eq!(FindPanel::extract_prefill_from_selection(Some("line1\nline2")), None);
        assert_eq!(FindPanel::extract_prefill_from_selection(Some("line1\r\nline2")), None);
    }

    #[test]
    fn test_find_panel_supports_ime_clipboard_and_caret_rendering() {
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

        let code_only: String = prod_src
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");

        // Must implement EntityInputHandler and wire window.handle_input for both fields (Japanese IME support)
        assert!(
            code_only.contains("impl EntityInputHandler for FindPanel"),
            "FindPanel must implement EntityInputHandler for Japanese/CJK IME input"
        );
        assert_eq!(
            code_only.matches("window.handle_input(").count(),
            2,
            "Both Find and Replace inputs must register GPUI ElementInputHandler via window.handle_input"
        );
        assert!(
            !code_only.contains("k.len() == 1"),
            "FindPanel must never restrict typing to single-byte ASCII (`k.len() == 1`)"
        );

        // Caret blink loop must toggle visibility while the panel is open
        assert!(
            prod_src.contains("this.cursor_blink_visible = !this.cursor_blink_visible;"),
            "FindPanel must run a blink timer for the input caret"
        );
    }

    #[test]
    fn test_find_panel_selection_scope_bound_to_editor_id() {
        let scope = 10..40;
        // Same editor tab -> scope is active
        assert_eq!(
            FindPanel::resolve_active_scope(true, Some(&scope), Some(101), Some(101)),
            Some(10..40)
        );
        // Different editor tab -> scope must NOT leak across tabs
        assert_eq!(
            FindPanel::resolve_active_scope(true, Some(&scope), Some(101), Some(202)),
            None
        );
        // Toggle off -> None
        assert_eq!(
            FindPanel::resolve_active_scope(false, Some(&scope), Some(101), Some(101)),
            None
        );
        // Missing active editor -> None
        assert_eq!(
            FindPanel::resolve_active_scope(true, Some(&scope), Some(101), None),
            None
        );
    }
}
