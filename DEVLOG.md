# zee Devlog

## 2026-12-07

### Deep 5-Pass Full-Codebase Bugfix & Hardening Sweep (v0.4.17)
- **Core Editor, Buffer, Undo & Encoding Integrity (`zee-core`)**:
  - Fixed silent dirty-flag loss (`is_modified() == false`) after Save → Undo → new branching edit by invalidating `saved_undo_len` in `Editor::push_undo`, and changed the 1,000-entry undo limit to evict whole logical `group_id` transactions rather than truncating large (>1,000-line) compound edits mid-group.
  - Added atomic CRLF (`\r\n`) stepping and deletion in `move_cursor_left`/`right` and `backspace_typed`/`delete_forward_typed`, preserved bare CR (`\r`) line endings in `toggle_comment` and `global_delete`, clamped `tab_size >= 1` across all wrap/visual-column helpers, fixed `ensure_cursor_visible_with_metrics` zeroing `scroll_vrow` on tall wrapped lines, fixed `substitute_range` capture expansion (`\B` context) & landing line, fixed `unindent_selection_or_line` final-line selection clamping & `delete_visual_block` cursor restoration, and added `Editor::read_reload_payload_with_encoding` for true explicit-encoding reloads.
  - Fixed `syntax.rs` `\b(?:...)\b` word-boundary grouping and escaped multi-char end delimiters, `outline.rs` Unicode HTML tag case-folding panic & CommonMark fenced-code/Rust `/*/` handling, `config.rs` TOML section-aware `write_key` & `tab_size` validation, `theme.rs` non-ASCII `Color::from_hex` panic, `cli.rs` Windows drive-letter `:line:col` parsing & `--`, `search.rs` `\b(?:...)\b` + CRLF + multi-line denylist, `fuzzy.rs` Unicode case-insensitive exact-match ranking, `vi_cmd.rs` full-width payload preservation & escaped `:g`, `i18n.rs` `AppleLanguages` + exact subtag matching, `template.rs` `Config::config_dir()` alignment, and `ime.rs` initial-call throttle & macOS `CFString` type/FFI safety.
- **Security, FileTree, Plugins, Google Drive & Self-Updater (`zee-core`)**:
  - Hardened `selfupdate.rs`: replaced Windows `cmd /c start` with Win32 `ShellExecuteW` (fixing query-string `&` truncation and command injection), passed `$1`/`$2` positional args to macOS/Linux relaunch scripts, added UTF-8 `chcp 65001` + `%` escaping + staging cleanup to Windows `.bat` scripts, checked `fs::copy` errors in Unix CLI in-place replacement, prioritized `zeeg.exe` for Windows GUI updates, skipped `__MACOSX/*.app` AppleDouble metadata in ZIP extraction, handled SemVer `+build`/`V` prefixes, and tracked `include_prerelease` in `UpdateCheckCache`.
  - Hardened `plugin.rs` (type-specific registry URL derivation for Theme/Syntax/Locale, SemVer pre-release ordering, `manifest.entry` path-traversal validation, Lua `transform_text` error propagation, recursive directory install), `file_tree.rs` (`:` validation, `create_new(true)`, Unicode case-only renames, Windows `FileTypeExt::is_symlink_dir()` symlink deletion), and `gdrive.rs` (write-capable OAuth scope, loopback probe filtering, query escaping, MIME-preserving uploads, serialized sync/atomic metadata).
- **GUI Stability, Async Safety, Dialogs & Cross-Platform Shortcuts (`zee-gui`)**:
  - Added missing Windows/Linux default keybindings (`ctrl-shift-z`, `ctrl-x`, `ctrl-c`, `ctrl-v`) in `app.rs` and validated custom `[keybindings]` sequences via `Keystroke::parse` to prevent startup panics.
  - Fixed `WindowView` async Save/Save As by-ID targeting (`prepare_editor_save_payload_by_id` / `close_editor_by_id`), stale `VcsStatusCache::apply_result` overwrite (`Option<bool>`), `schedule_external_change_check` closed-tab & baseline guards, off-thread `ReopenWithEncoding` with unsaved guard, non-blocking VCS buffer reload, multi-window focus restoration (`self.window_handle`), and `WeakEntity` in `trigger_export`/`trigger_import`.
  - Hardened `Dialog` (unconditional post-update restart / `UpdateSession::clear` and plugin reload even if dismissed mid-task, `Update` mid-download dismiss guard, `GoogleDrive` unconfigured-Escape / concurrent download / sign-out generation guards, `PluginManager` tab-gated Add-Repo & separate `plugin_action_error` banner), `Workspace` (stale `replace_current_in_range` validation, clean-untitled & read-only session restore, pinned-left `add_editor` invariant, `reload_config_with_appearance`, outline refresh on tab switch, duplicate prevention in `reopen_closed_tab`), `EditorView` (double/triple/gutter drag selection preservation, scrollbar/Vi fixes, off-thread `:!cmd`/`:r !cmd`/`:plugin install`), `FindPanel`, `SidebarView`, `TabBar`, `MenuBar`, `StatusBar`, and `SingleLineInput`.
- **TUI Stability, Rendering, Dialogs & Vi Parity (`zee-tui`)**:
  - Fixed `render_editor` gutter `u16` underflow on ≥1,000-line buffers and no-wrap `u16` overflow on >65,535-column lines, synced `tab_rects` directly from `render_tabs`, implemented word-wrap mouse wheel scrolling & gutter clicks, fixed `renderer.rs` zero-width cell ghosting & trailing SGR reset, and clamped hardware cursor & dialog bounds.
  - Added `Dialog::poll()` wired into `App::run()` so `GoogleDriveDialog` background auth/list/download results update live without waiting for input; preserved custom `plugin_registries` in `PluginManagerDialog`; fixed `FileBrowser` quick-nav buttons on Windows (`user_root_dir`); fixed `ReopenWithEncoding`, `ReloadFile` save-failure data loss, untitled `Close`/`Exit` Save As continuation, multi-buffer `Exit` / `FuzzyFinder` / `Sidebar` follow-up dialog preservation, `expand_tab = false` on `Tab`, Settings `vi_mode` sync, `Ctrl+C/X/V/A/G` default bindings, stale `find_next`/`find_prev` clamping, and Vi `:q!`, `Ctrl+R` Redo, `gg` scroll, count overflow, `read_only`, and EOF linewise paste/`:r`.

### Final Reliability, Lifecycle, Responsiveness & TUI Parity Sweep (v0.4.16)
- **Entity Leak & UI Responsiveness Fixes (`zee-gui`)**:
  - Replaced strong `Entity` captures with `WeakEntity` (`downgrade()` / `upgrade()`) in the detached infinite background loops in `EditorView::new`, `StatusBar::new`, and `WindowView::new` so closing a window stops its IME/update polling loops and frees `Workspace`, `EditorView`, and `StatusBar`.
  - Eliminated all 7 UI-thread-blocking `std::thread::spawn(...).join()` calls inside `cx.spawn(...)` in `Dialog` (`start_update_check`, `start_apply_update`, `fetch_online_plugins`, `start_install_from_registry`, `load_gdrive_files`, `start_gdrive_oauth`, `open_selected_gdrive_item`), offloading them to `cx.background_executor()` so update checks, plugin installs (including their progress spinner), and Google Drive OAuth/listing never freeze the UI.
- **Core, Tab, Outline & Recent-Files UX Fixes (`zee-core`, `zee-gui`)**:
  - Fixed `Editor::toggle_comment` computing `orig_col` after `self.replace(...)` shrank the rope, which caused uncommenting the last line at EOL to jump the cursor to column 0 instead of the new EOL.
  - Fixed `SidebarView` outline clicks to scroll the target heading into view (`ensure_active_editor_cursor_visible(true)`) and added `cx.stop_propagation()` on the expand/collapse chevron so toggling a heading no longer jumps the cursor.
  - Hardened `Workspace::reopen_closed_tab` (clamp `scroll_row`, wrap unsaved buffer restoration in `with_undo_group` while preserving `read_only`, and refresh outline), added modal dialog guard to `WindowView::handle_reopen_closed_tab`, and surfaced a localized error alert when clicking a missing file in Recent Files (`handle_open_recent`).
- **TUI Vi Read-Only & Undo Parity (`zee-tui`)**:
  - Added `!buffer.read_only` guards to Vi `s`, `S`, `C`, `D`, `J`, `p`, `P`, and Ex `:r` / `:r !`, wrapped `J`, `p`, `P` in `with_undo_group` for 1-step atomic Undo, and refreshed layout + outline after `:r` / `:r !` insertion.

### Comprehensive Multi-Round Reliability, IME, Security & UX Bugfix Sweep (v0.4.15)
- **Crash & Data-Integrity Fixes (`zee-core`, `zee-gui`)**:
  - Fixed `Editor::cleanup_on_save_for_path` mutating `self.rope` directly without recording undo deltas or resizing syntax caches, which caused an out-of-bounds panic when pressing `Undo` right after saving with `trim_trailing_whitespace` or `ensure_final_newline` enabled.
  - Fixed `Editor::prepare_save_payload` silently corrupting `UTF-16LE` and `UTF-16BE` files on save (`encoding_rs` follows WHATWG and falls back to UTF-8 for UTF-16 encoders); now encodes UTF-16 directly via `str::encode_utf16` with exact BOM + roundtrip verification.
  - Fixed `EditorView` GPUI `EntityInputHandler` (`replace_text_in_range`, `replace_and_mark_text_in_range`, `text_for_range`, `selected_text_range`, `bounds_for_range`) UTF-16 <-> `char` conversion and virtual `preedit_range` handling (`resolve_ime_replacement_char_range`), preventing EOF panics, mid-document text deletion on IME commit, and emoji surrogate-pair offset drift.
  - Fixed GUI `DialogType::GoToLine` panicking on out-of-bounds line numbers and failing to scroll the viewport (`w.jump_to_line` + `ensure_active_editor_cursor_visible(true)` + `cx.notify()`).
  - Fixed `Editor::toggle_comment` panicking on overlapping block-comment tokens such as `/*/` in CSS/HTML (`rest.len() >= start_tag.len() + end_tag.len()`).
  - Fixed `Editor::read_reload_payload` to reject binary content consistently with `Editor::from_file`.
- **Security & Path Safety (`zee-core`)**:
  - Hardened `config::import_backup_to_dir` (`sanitize_archive_rel_path`) and `selfupdate::extract_zip_app_bundle` (`file.enclosed_name()`) against Zip Slip / path traversal (parent segments, absolute paths, Windows drive prefixes, embedded backslashes).
  - Hardened `PluginManager::install_from_registry` and `uninstall_plugin_by_id` (`validate_safe_plugin_name`) against path traversal / arbitrary directory removal.
  - Hardened `FileTree::create_file`, `create_folder`, and `rename_item` against path separators and traversal segments, while allowing case-only renames (`readme.md` → `README.md`) on case-insensitive filesystems (macOS APFS / Windows NTFS) without risking overwrites on case-sensitive Linux filesystems.
  - Sanitized remote Google Drive IDs and filenames in `GDriveManager::download_and_cache` (`sanitize_local_component`) so Drive titles containing `/` or `:` never fail or escape the cache directory.
- **Editor UX, Focus Guards, Read-Only & Undo Atomicity (`zee-core`, `zee-gui`, `zee-tui`)**:
  - Fixed `EditorView::handle_mouse_down` Shift+Click selection (anchor at previous cursor before moving cursor) and cleared stale IME preedit on click.
  - Replaced the last remaining hardcoded `ensure_cursor_visible(30, 80, ...)` in `EditorView::replace_text_in_range` with live viewport metrics (`ensure_active_editor_cursor_visible`) + `update_outline()`, and wired the same scroll + outline refresh into `handle_undo`, `handle_redo`, `handle_cut`, `handle_paste`, and Vi `u`/`Ctrl+R`/`p`/`P`/`dd`/`cc`.
  - Added modal dialog and `FindPanel` focus guards to `handle_undo`, `handle_redo`, `handle_find`, `handle_replace`, `handle_toggle_comment`, `handle_format_document`, `handle_sort_lines`, `handle_convert_tabs_to_spaces`, `handle_convert_spaces_to_tabs`, `handle_save`, `handle_save_as`, `handle_close_tab`, and `handle_reload_file`.
  - Bound `FindPanel`'s In-Selection scope to `scope_editor_id` so switching tabs never applies one tab's character offsets to another tab.
  - Migrated all remaining manual reload paths in `WindowView` to off-thread `spawn_async_reload_by_id` with localized error alerts, fixed `DialogEvent::Close` stale-entity dismissal that could swallow follow-up error alerts, and updated open editor paths across nested folders on rename/delete in both GUI and TUI (`update_editor_paths_for_rename`).
  - Fixed `parse_ex_command` corrupting Hiragana/Katakana (`あいうえお`) in Japanese `:s///` patterns and file paths, preserved spaces in `:w`/`:e` paths, and fixed `:5,$s/...` line ranges.
  - Enforced `read_only` guards and 1-step atomic Undo (`with_undo_group`) across `substitute_range`, `global_delete`, `toggle_case_at_cursor` (also fixing consecutive `3~` skipping every second char), `change_case_range`, `apply_plugin_transform` (GUI + TUI), TUI `replace_all`, and Vi `r`/`J`/`d`/`c`/`s`/`S`/`C`/`D`/`p`/`P`/`:w`/`:wq`/`:wqa`/`:r`.
  - Fixed `indent_selection_or_line` col-0 selection symmetry, `search_in_range_checked` isolated blank-line scope, `move_word_backward`/`move_word_end`/`move_bigword_end` boundary selection updates, and `fuzzy_match` CJK directory byte-vs-char index scoring.

## 2026-12-06

### Visual Aids, Auto-Close Brackets & Performance Polish (GUI, TUI & Core — v0.4.16 prep)
- **Matching Bracket Highlight (`zee-core`, `zee-gui`)**:
  - Added bounded `Editor::matching_bracket_pair()` (max 20,000-char scan window) detecting pairs (`()`, `[]`, `{}`) when the cursor sits on or immediately after a bracket.
  - Added `EditorView::render_matching_bracket_highlights()` rendering crisp rounded accent boxes behind both matching brackets aligned via `measure_cursor_in_visual_line`.
- **Auto-Close Brackets & Quotes (`zee-core`, `zee-gui`, `zee-tui`)**:
  - Added `config.auto_close_brackets` (default: `true`) with runtime toggles in the View menu (`ToggleAutoCloseBrackets`) and Preferences dialog (`()` chip).
  - Implemented `Editor::insert_with_auto_close` and `Editor::backspace_with_auto_close`: automatic closing delimiter insertion (avoiding apostrophe misfires in contractions like `don't`), closing delimiter skip-over, selection wrapping (preserving inner selection), and empty-pair Backspace deletion (`(|)` → `|`) as a single Undo transaction.
- **Invisible Whitespace Rendering (`zee-core`, `zee-gui`)**:
  - Added `config.show_whitespace` (default: `false`) with runtime toggles in the View menu (`ToggleShowWhitespace`) and Preferences dialog (`WS` chip).
  - Added `EditorView::render_whitespace_overlays()` rendering subtle geometric overlay markers for ASCII spaces (`·`), full-width Japanese spaces (`　`, hollow box), tabs (`→`), and line endings (`↵` / `␍↵`) without altering `StyledText` glyph shaping or cursor alignment.
- **Performance & Tooling Polish**:
  - Removed per-frame synchronous `std::fs::metadata` I/O from `SidebarView::render`, reading cached `Editor::disk_snapshot` when clean and live `rope.len_bytes()` when modified.
  - Optimized `Editor::search_in_range_checked` with zero-copy line-by-line `RopeSlice` scanning for single-line queries (`SearchQuery::can_scan_line_by_line`), eliminating full-document `String` heap allocations on every search keystroke while retaining full multi-line regex fallback.
  - Updated `scripts/install-local-app.sh` to automatically synchronize `CFBundleShortVersionString` and `CFBundleVersion` in `Zee.app/Contents/Info.plist` from `crates/zee-gui/Cargo.toml` before code signing.
- **Pre-Release Audit Bugfixes**:
  - Fixed a macOS double-paste / double-cut bug in `FindPanel` and `Dialog` where `on_key_down` handled `Cmd+A/C/X/V` without `cx.stop_propagation()`, allowing `WindowView` global actions to fire a second time.
  - Suppressed auto-close brackets during Vi `r` (`pending_r`) single-character replacement in `EditorView`.
  - Guarded `WindowView::handle_save`'s background external-change callback with an `editor_id` active-tab check so switching tabs during slow disk probes never saves the wrong buffer.
  - Optimized `render_whitespace_overlays` and `render_matching_bracket_highlights` to lay out each visible row once (`layout_visual_line` + `cursor_metrics_from_layout`) instead of re-shaping per whitespace character (~40x faster when `show_whitespace = true`).
- **Automated Regression Tests**:
  - Added unit and structural regression tests in `buffer.rs`, `search.rs`, and `workspace.rs` covering matching bracket pairs, auto-close/skip-over/wrap/contraction/pair-backspace, line-by-line vs multi-line regex equivalence, zero `std::fs::metadata` in `SidebarView::render`, View menu parity, and `Info.plist` version sync.

### Core Editing Experience Polish (GUI, TUI & Core — v0.4.15 prep)
- **Word-Level Undo Grouping & Compound Undo Transactions (`zee-core`, `zee-gui`, `zee-tui`)**:
  - Added `group_id` to `EditDelta` and `Editor::with_undo_group` so multi-step edits (`indent_range`, `unindent_range`, `indent_selection_or_line`, `unindent_selection_or_line`, `delete_visual_block`, `insert_visual_block`, `insert_newline_with_auto_indent`, `move_lines_up/down`, `duplicate_line_or_selection`, `delete_lines`, selection-replace typing/pasting, and `replace_all`) undo and redo atomically in a single `Cmd/Ctrl+Z` / `Redo`.
  - Added interactive typing coalescing (`insert_typed_at`, `delete_typed_at`, `backspace_typed`, `delete_forward_typed`, `break_undo_group`) that merges contiguous single-line characters into word-level Undo chunks (breaking on whitespace-to-word transitions, newlines, cursor jumps, saves, or 600ms pauses) without ever mutating saved undo boundaries.
- **Multi-Line `Tab` / `Shift+Tab` Indent & Unindent (`zee-core`, `zee-gui`, `zee-tui`)**:
  - Pressing `Tab` with a multi-line selection now indents all selected lines while preserving and adjusting the selection (`indent_selection_or_line`).
  - Pressing `Shift+Tab` (GUI) / `BackTab` (TUI) unindents the current line or all selected lines (`unindent_selection_or_line`) as a single Undo step.
- **Standard Line Manipulation Shortcuts**:
  - Implemented `MoveLineUp` (`Alt+Up`), `MoveLineDown` (`Alt+Down`), `DuplicateLine` (`Cmd/Ctrl+Shift+D`), and `DeleteLine` (`Cmd/Ctrl+Shift+K`) in `zee-core` and wired them across `zee-gui` (including `[keybindings]` customization) and `zee-tui` (`Alt+Up`/`Alt+Down`), handling missing trailing newlines, CRLF preservation, and multi-byte Japanese lines cleanly.
- **Find & Replace Usability (`zee-core`, `zee-gui`)**:
  - Added `SearchQuery::compile_regex` and `Editor::search_in_range_checked` / `search_checked` so invalid regex patterns surface an inline red error badge (`Regex error: ...`) and error border in `FindPanel` instead of silently showing `No results`.
  - Added **In Selection (`Sel`)** search & replace scoping in `FindPanel` and `Workspace` (`run_search_in_range`, `replace_current_in_range`, `replace_all_in_range`), auto-enabling when opening Replace over a multi-line selection and updating the scope end offset dynamically during replacements.
- **Automated Regression Tests**:
  - Added unit and regression tests in `buffer.rs`, `search.rs`, `workspace.rs`, and `zee-tui/src/app.rs` covering word/timeout/saved-boundary Undo grouping, compound transactions, multi-line `Tab`/`Shift+Tab`, line move/duplicate/delete, regex syntax error reporting, In-Selection replace, and atomic `replace_all` Undo.

### Text Editor Reliability & Japanese Input Polish (GUI & Core — v0.4.14 prep)
- **Full Japanese IME, Cursor Navigation, Selection & Clipboard in Find/Replace & Modal Dialogs**:
  - Introduced reusable, headless-testable `SingleLineInput` (`crates/zee-gui/src/widgets/text_input.rs`) with proper UTF-16 ↔ UTF-8 conversion (supporting ASCII, CJK, and emoji surrogate pairs), live IME preedit underline, selection highlight, cursor movement (`Left`/`Right`/`Home`/`End`/`Shift+Arrow`), forward `Delete`/`Backspace`, and single-line newline sanitization.
  - Implemented `gpui::EntityInputHandler` and `window.handle_input` on both `FindPanel` (Find & Replace inputs) and `Dialog` (Project Search, Fuzzy Finder, Go to Line, New File, New Folder, Rename, Plugin Manager search/registry URL, Google Drive search/OAuth setup), completely eliminating ASCII-only `k.len() == 1` key traps.
  - Routed `Cmd/Ctrl+A`, `Cmd/Ctrl+C`, `Cmd/Ctrl+X`, and `Cmd/Ctrl+V` in `WindowView` to `FindPanel` whenever a Find/Replace input is focused so clipboard shortcuts never bleed into the background editor.
  - Opening `FindPanel` (`Cmd/Ctrl+F`) now prefills the Find field with the active editor's single-line selection when present.
- **Explicit Save Error Dialogs & Full Removal of `rfd`**:
  - Fixed silent save failures in `WindowView` (`DialogEvent::Save` and `spawn_async_save`): disk write errors now display a localized modal error dialog (`dialog.save_error_title` / `dialog.save_error_body`) and abort follow-up `CloseTab` / `CloseWindow` / `Quit` actions so unsaved edits are never lost.
  - Migrated the last 4 `rfd::AsyncFileDialog` call sites (Backup Export/Import in `window_view.rs`, Google OAuth JSON picker and local plugin installer in `dialog.rs`) to GPUI's native `cx.prompt_for_paths` / `cx.prompt_for_new_path` with background-executor I/O, and removed the `rfd` crate dependency from `crates/zee-gui/Cargo.toml`.
- **OS Read-Only Permission Integration & Edit Guards (`zee-core` & `zee-gui`)**:
  - `Editor::from_file` and `Editor::reload_from_disk` now capture `DiskMetadataSnapshot` (`modified`, `len`, `read_only`) from OS file metadata and synchronize `Editor::read_only` automatically (surfacing `[RO]` in TabBar/TUI).
  - Enforced `read_only` guards across mutating `Editor` methods (`insert`, `delete`, `replace`, `undo`, `redo`, visual-block edits, auto-indent newline, `toggle_comment`, `transform_selection_or_buffer`) and `EditorView::accepts_text_input`. Attempting `Cmd/Ctrl+S` on a read-only file shows a localized notice directing the user to `Save As`, and saving to a writable copy clears `read_only`.
- **External File Modification Detection (Auto-Reload & Save Conflict Warning)**:
  - Added non-blocking background metadata probing on window activation (`cx.observe_window_activation`) and tab switch (`TabBarEvent::Select`): unmodified buffers auto-reload cleanly via `ReloadPayload` off the UI thread, while modified buffers prompt with `DialogType::ExternalChange` (`Reload from Disk` vs `Keep Local Changes`, remembering the acknowledged disk version to prevent prompt spam).
  - Added pre-save conflict detection in `WindowView::handle_save` (ignoring acknowledged passive dismissals) so `Cmd/Ctrl+S` always prompts (`Overwrite` / `Reload from Disk` / `Cancel`) before overwriting an externally changed file.
- **Automated Regression Tests**:
  - Added unit and regression tests in `text_input.rs`, `find_panel.rs`, `buffer.rs`, and `workspace.rs` covering Japanese IME UTF-16 composition/surrogates, cursor/selection/clipboard editing, OS read-only detection & edit guards, external change classification/reload/acknowledgement, localized save error formatting, zero `rfd::` usage, and GPUI `EntityInputHandler` / `observe_window_activation` wiring.

## 2026-10-06

### Vi Command Mode Japanese IME Inline Input & Robust Test Suite (GUI & CLI / TUI)
- **Inline Japanese IME Support in Vi Command Line (`: %s/...`)**:
  - Fixed an issue where Japanese text could not be typed inline in the vi command line (Ex commands like `:%s/日本語/Japanese/g`) and conversion candidate windows popped up outside the window on macOS and Windows.
  - Enabled `accepts_text_input` in `EditorView::EntityInputHandler` during vi command mode (`workspace.vi_cmd.is_some()`), allowing macOS Cocoa and Windows IMM32/TSF to recognize active text input.
  - Updated `replace_and_mark_text_in_range` and `replace_text_in_range` to route preedit text into `workspace.vi_cmd_preedit` and committed characters directly into `workspace.vi_cmd`.
  - Added bottom status bar command row bounds calculation in `EditorView::bounds_for_range` so IME candidate popup windows anchor precisely beneath the command line cursor.
  - Rendered inline preedit composition with underline highlight in `StatusBar` vi command bar.
  - Added hardware cursor positioning in `zee-tui` when `is_vi_cmd_mode` is active so terminal IMEs position conversion popups at the command line.
  - Fixed Backspace handling for multi-byte UTF-8 Japanese characters in both GUI and TUI vi command line.
- **Comprehensive Vi Mode & Non-Vi Mode Editor Test Suite**:
  - Added unit and integration tests covering Japanese substitution (`:%s/日本語/Japanese/g`) and full-width IME syntax tokens (`：％ｓ／日本語／Japanese／ｇ`).
  - Added test coverage for `vi_cmd` and `vi_cmd_preedit` state transitions, multi-byte backspace, and terminal hardware cursor positioning.
  - Added extensive tests for standard text editing (typing, navigation, deletion, clipboard, selection, menu toggles, and multi-tab cycling) with vi mode disabled to ensure zero regressions across all platforms.

## 2026-09-14

### GUI Font/Spacing Customization, Syntax Highlighting & Theme System Enhancement (GUI & CLI)
- **Natural Browser-style New Tab / New Window Shortcuts & Window Cascading**:
  - Implemented cascading offset (28px diagonal step) for new windows so overlapping windows are easily recognizable when opening multiple windows.
  - Updated keyboard shortcuts to browser-standard conventions: `Cmd+T` / `Ctrl+T` for **New Tab**, and `Cmd+N` / `Ctrl+N` for **New Window** (in GUI).
  - Implemented window close on `Cmd+W` / `Ctrl+W` when no tabs remain open in the workspace (`workspace.editors.is_empty()`), closing the window immediately without confirmation dialogs.
  - Implemented global action handlers for `NewTab` (Cmd+T), `NewWindow` (Cmd+N), and `New` so pressing shortcuts when no windows are open reliably opens a new window with a new tab.
  - Fixed an issue where `Cmd+T` failed to open a new tab due to empty scratch buffer replacement logic overwriting the existing buffer instead of adding a new tab. Added dedicated `Workspace::new_tab()`.
  - Added unit tests (`test_new_tab_always_adds_new_tab`, `test_add_editor_untitled_always_adds_tab`, `test_close_active_editor_until_empty`) ensuring `new_tab()` and tab management remain fully robust.
  - Updated File menu items (`New Tab` / `新規タブ`, `New Window` / `新規ウィンドウ`), empty workspace keyboard hints (`⌘T: New Tab`, `⌘N: New Window`, `⌘O: Open File`), TUI shortcuts (`Ctrl+T` / `Ctrl+N`), and documentation (`MANUAL.md`, `app_specs.md`).
- **macOS App Bundle Launch & Reopen Fix**:
  - Removed explicit `NSPrincipalClass` from `Info.plist` to allow GPUI's runtime `GPUIApplication` subclass to properly bind and handle window lifecycle events.
  - Implemented `app.on_reopen` in `led-gui` to automatically spawn a new window when `open dist/led.app` or dock activation occurs with no open windows.
- **Automatic Syntax Highlighting on File Open & Drag-and-Drop**:
  - Automatically detect language syntax definitions (Markdown, Rust, Python, JavaScript, CSS, HTML, Go, TOML, Swift, XML) on file open in `Editor::from_file` and on Save As (`save_as`).
  - Pre-tokenizes lines on load so syntax colors (headings, bold, inline/fenced code blocks, links in Markdown, keywords, types, strings, comments in code) are immediately rendered in both GUI and TUI without manual syntax selection.
  - Fixed a string slice panic in `EditorView::render_line_content` and `render_wrapped_line` by clamping token byte ranges to stripped line lengths and ensuring safe UTF-8 character boundary alignment.
- **GUI Preferences / Settings Dialog (`Cmd+,`)**:
  - Implemented interactive floating modal settings card in `led-gui`.
  - Supports live switching and instant preview of Themes (built-in and custom), Font Family presets (`System Default`, `Menlo`, `SF Mono`, `Fira Code`, `JetBrains Mono`, `Courier New`), Font Size stepper, Line Height stepper, UI Font Size stepper, Tab Width (`2`, `4`, `8`), and toggles for `Line Numbers`, `Word Wrap`, and `Spaces/Tabs`.
  - Added "Reset to Defaults" button to restore stock editor preferences.
  - Changes instantly persist to `~/.config/led/config.toml`.
- **Zoom In / Zoom Out / Reset Zoom (`Cmd+=`, `Cmd+-`, `Cmd+0`)**:
  - Added native menu items and keyboard shortcuts to quickly adjust editor text size and line spacing.
- **Unsaved Changes Dialog Fix on Cmd+Q**:
  - Fixed standard ASCII keystroke dispatch in `EditorView::handle_key_down` so direct character typing marks buffers as modified and records undo history properly.
  - Ensures Cmd+Q (`Quit`) and window close actions consistently prompt the Unsaved Changes confirmation dialog.
- **Theme System & Human-Readable CSS Colors**:
  - Expanded `Color` in `led-core` to parse CSS hex (`#rgb`, `#rrggbb`, `#rrggbbaa`), `rgb(...)`, `rgba(...)`, `ansi(...)` (numeric or named colors), and standard named colors (`black`, `white`, etc.).
  - Added dynamic theme discovery via `Theme::load_all()` and `Theme::find_by_name()` from `~/.config/led/themes/*.toml`.
  - Dynamically populated native menus in `led-gui` and TUI theme submenus in `led-tui`.
- **TabBar Close (`×`) & Empty State Support**:
  - Fixed an issue where the last remaining unmodified tab could not be closed. Closing the last tab now properly removes it from `TabBar` while keeping the window open.
  - Implemented an elegant empty workspace view in `EditorView` and `StatusBar` with keyboard shortcut hints (`⌘N: New Tab`, `⌘O: Open File`).
  - Added clean empty buffer replacement logic: when opening a new file while the workspace contains an unmodified/untitled scratch buffer, the unmodified tab is automatically replaced by the opened file instead of leaving an unused empty tab.
- **Local Build & GitHub Actions CI/CD Workflows**:
  - Unified `Makefile` to automatically detect host OS (macOS, Linux, Windows) with targets for `make` (build all for host OS), `make tui`, `make gui` (bundles `led.app` on macOS), `make test`, `make check`, `make install`, `make package`, and `make clean`.
  - Added `.github/workflows/ci.yml` for multi-OS CI testing and checks on PRs and pushes to `main`.
  - Added `.github/workflows/release.yml` for multi-platform binary compilation (macOS ARM64/Intel, Linux x64, Windows x64), checksum generation, and automated GitHub Release publishing on version tags (`v*`).
- **Config & Documentation**:
  - Created `assets/config.toml.default` and refreshed root `config.toml.default` documenting all keys.
  - Updated `app_specs.md`, `MANUAL.md`, and `app_todo.md`.

## 2026-05-14

### GUI Modernization & Visual Polish (GUI)
- **Typography & Font Separation**: Separated UI proportional font (`.AppleSystemUIFont` on macOS, sans-serif on others) from editor monospace font (`Menlo` / `monospace`). Tab labels, status bar indicators, search toolbar, and modal dialogs now render with crisp native system UI typography.
- **Modern TabBar**: Redesigned tabs with rounded pill shapes, subtle hover highlights, clean active tab borders, uncommitted dirty dot indicator (`●`), hover-responsive close button (`×`), and a New Tab (`+`) button.
- **Modern StatusBar**: Segmented pill layout with hover feedback, vi mode badge pill, and interactive click handlers (clicking Line/Col opens Go to Line).
- **Find/Replace Toolbar**: Modernized input boxes with focus rings, placeholder text, search match counters (`3 of 12`), and compact pill toggle buttons for Match Case (`Aa`), Whole Word (`\b`), and Regex (`.*`).
- **Modal Dialog Cards**: Updated About, Go to Line, and Unsaved Changes dialogs to modern floating card modals with rounded corners (`rounded-xl`), elevated drop shadows, and primary/secondary button states.
- **Editor Overlay Scrollbar**: Added smooth semi-transparent overlay scrollbar with hover states for viewport navigation.

## 2026-05-11

### GUI Stability & UX (GUI)
- **GUI Crash Fix (SIGABRT)**: Resolved a crash caused by recursive action dispatch and re-entrant window updates in the `Quit` and `Exit` handlers.
- **Centralized Quit Logic**: Refactored the multi-window quit coordination to the application level in `app.rs`. `WindowView` no longer listens for `Quit` or `Exit` actions directly; instead, the global handler coordinates checking each window for modified buffers and prompting the user sequentially.
- **Focus Restoration**: Fixed a bug where focus was not properly restored to the editor after closing a dialog. Now explicitly focusing the editor's `FocusHandle` in all dialog close paths.
- **Window Centering & Theme Detection**: Implemented automatic window centering on the primary display and added OS light/dark mode detection for the default theme.

## 2026-05-10

### GUI Rendering & Documentation (GUI)
- **GUI Visibility**: Applied robust rendering fixes to `EditorView`. Text chunks now use `h_full` and `items_center` within a fixed-height flex-row to ensure vertical visibility. Explicitly set `font_family("Menlo")` for consistent monospace rendering.
- **Horizontal Scrolling**: Refactored `render_line` to use an absolute positioned wrapper for the content area, fixing horizontal scroll offset application.
- **Documentation**: Updated `app_specs.md` with detailed GUI rendering implementation requirements and refreshed `app_todo.md`.
    - **GUI**: Updated `bounds_for_range` and `render_line` to use visual column calculations (via `unicode-width`) instead of raw character indices. This ensures the IME candidate window appears at the correct cursor position for CJK text.
    - **TUI**: Added hardware cursor movement to the logical cursor position after each render pass, allowing terminal emulators to properly position the IME candidate window.

### GUI Bug Fixes & UX Improvements
- **GUI Re-entrancy Crash Fix**: Fixed a `panic_already_borrowed` crash caused by synchronous file dialogs blocking the GPUI event loop. Replaced `rfd` synchronous calls with `AsyncFileDialog` and `cx.spawn` in both `app.rs` and `window_view.rs`.
- **Japanese Inline IME Support**: Implemented `marked_text_range` in `EditorView` and refined composition handling to support native inline input on macOS.
- **Color Consistency**: Unified `led_color_to_gpui` across all widgets to ensure alpha is explicitly set to 1.0, avoiding accidental transparency issues. Replaced hardcoded colors in `FindPanel` with theme-aware colors.
- **Standard Shortcuts**: Added missing macOS shortcuts (`Cmd+C`, `Cmd+V`, `Cmd+X`, `Cmd+Shift+Z`) to ensure full platform parity and resolve non-functional shortcut reports.
- **App Lifecycle & Menu State**: Moved action handlers for `New`, `Open`, `About`, and `Quit` to the application level. This ensures the menu remains enabled even when all windows are closed, and allows reopening the app via the menu.
- **Improved Dialogs**: Updated `WindowView` to ensure `About` dialog can be triggered globally and improved background dimming for modal dialogs.

## 2026-05-08
...
### Completed Phase 13: led-gui — gpui Setup & Window Skeleton
- Pinned `gpui` to commit `6766514`.
- Implemented `led-gui` entry point and main application loop.
- Set up platform-conditional menu system: native NSMenu for macOS, placeholder in-window menu bar for others.
- Created `WindowView` root component that composes child views based on platform.
- Implemented stubs for `EditorView`, `TabBar`, `StatusBar`, `FindPanel`, and `MenuBar`.
- Resolved macOS build issues by implementing an `xcrun` shim that redirects Metal tool calls to the correct toolchain path.
- Updated `Makefile` to integrate shims and ensure stable builds for both TUI and GUI targets.

### Completed Phase 12: i18n & Final Polish
- Implemented full i18n framework in `led-core`.
- Added built-in Japanese (`ja`) locale and support for external TOML locales.
- Localized all UI elements in `led-tui`, including menus, dialogs, and status messages.
- Added `README.md` with installation and SSH usage instructions.
- Verified build and localization across all targets.

### Completed Phase 11: Syntax Highlighting & Themes
- Implemented regex-based syntax highlighting engine in `led-core` with `rayon` parallelization.
- Added 11 built-in syntax definitions (Rust, Python, Go, etc.) and 6 built-in themes (Tokyo Night, Solarized, etc.).
- Wired theme and syntax selection in `led-tui`, with live application and persistence.
- Verified highlighting performance and correctness for all supported languages.

## 2026-05-06
### Completed Phase 10: Vi Mode
- Implemented `Normal`, `Insert`, and `Visual` modes.
- Added support for mode switching via `i`, `a`, `o`, `v`, and `Esc`.
- Implemented core Vi navigation: `h`, `j`, `k`, `l`, `w`, `b`, `e`, `gg`, and `G`.
- Added editing commands: `dd` (delete line), `yy` (yank line), `p` (paste), `u` (undo), and `x` (delete char).
- Implemented basic command-line mode for `:w`, `:q`, and `:wq`.
- Integrated search (`/`) into Vi mode, opening the Find panel.
- Added a Vi mode indicator to the status bar and wired the `View > Vi Mode` toggle.
- Refactored TUI handlers to resolve borrow checker issues while calling editor actions.
- Verified build and basic functionality across all modes.

### Completed Phase 9: Find/Replace Panel
- Implemented inline Find/Replace panel with support for incremental search.
- Added support for `Match Case`, `Whole Word`, and `Use Regex` flags.
- Implemented `Next`/`Prev` navigation with wrap-around messages in the status bar.
- Added `Replace` and `Replace All` functionality, with occurrence count reporting.
- Made search results and status per-buffer, ensuring correct behavior when switching tabs.
- Integrated search highlighting into both word-wrapped and non-wrapped rendering modes.
- Wired `Edit > Find` and `Edit > Replace` menu items and keyboard shortcuts (`Ctrl+F`, `Ctrl+H`).

### Completed Phase 8: Encoding & Line Ending Support
- Improved encoding auto-detection in `led-core` to support UTF-8 (with/without BOM), UTF-16 LE/BE, Shift-JIS, EUC-JP, ISO-2022-JP, and Latin-1.
- Expanded TUI menu system to include all supported encoding and line ending options.
- Implemented `Reopen with Encoding` (disk reload) and `Convert to Encoding` (session change) actions.
- Added radio-style menu checkmarks (`✓`) for mutually exclusive options like Encoding, Line Ending, and Theme.
- Ensured the menu system and status bar stay synchronized with buffer state changes (tab switching, encoding/line ending updates).
- Verified core encoding detection logic in `led-core`.

### Completed Phase 7: Word Wrap
- Implemented logical vs. visual line splitting for display.
- Added visual line wrapping based on terminal width and `unicode-width`.
- Implemented visual navigation (`↑/↓`) when word wrap is enabled, moving by visual line rather than logical line.
- Updated the status bar to show visual column relative to the current visual line.
- Wired the `View > Word Wrap` toggle and ensured it persists to the config.
- Automatically disabled horizontal scrolling when word wrap is active.
- Verified wrapping and navigation logic with unit tests in `led-core`.

### Completed Phase 6: Buffer Management, Editing & Undo/Redo
- Implemented `Editor` core logic using `ropey` for efficient large file support.
- Implemented robust undo/redo stack with a 1000-entry limit.
- Added support for character-level text selection via mouse (drag, double/triple click, Shift+click) and keyboard.
- Implemented real-time buffer rendering in TUI, handling CJK width, tabs, and scrolling.
- Integrated selection and cursor info into the status bar.
- Verified core logic with unit tests for insertion, deletion, and undo/redo behavior.

### Completed Phase 4: Dialogs & File I/O
...

- Refined `FileBrowser` with `Detect Encoding` toggle, sorting, and relative modification times.
- Implemented robust `Buffer` loading and saving with `encoding_rs` (auto-detection and conversion).
- Enhanced `OpenDialog` and `SaveAsDialog` with inline error messages.
- Implemented `ReopenConfirmationDialog` for safe encoding changes.
- Added overwrite confirmation logic to `SaveAs` operation.
- Integrated `chrono` and `humantime` for UI time formatting.

### Completed Phase 3: Menu Bar
- Implemented top-level menu bar (`File`, `Edit`, `View`, `Help`) with localization support.
- Implemented borderless dropdown rendering for a modern TUI look.
- Added support for separators and toggle indicators.
- Implemented nested submenus with recursive rendering.
- Added mouse hit-testing for dropdowns via `dropdown_rects`.
- Implemented `Alt+F/E/V/H` keyboard shortcuts and arrow key navigation.
- Shared `Action` enum in `led-core` for cross-frontend consistency.
- Resolved borrow checker issues related to nested state access in `App`.
