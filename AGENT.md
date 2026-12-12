# AGENT.md - AI Coding Assistant Operating Guidelines

This document outlines mandatory development rules and standards for AI coding assistants working on the `zee` repository.

---

## 1. Mandatory Bugfix Regression Testing & Compile-Time Prevention (バグ修正時の再発防止テストとコンパイル時検出)

Whenever an issue or bug is reported, discovered, and fixed, **proactively perform the following workflow without waiting for the user to ask for tests**:

1. **One Bug Fixed → Add Regression Protection (バグ1件ごとに再発防止テストを追加)**:
   - Analyze the root cause of the bug and add an automated test that reproduces the failure and guards against future regressions.
   - Check existing test coverage across **all relevant layers (`zee-core`, `zee-gui`, `zee-tui`)** — including whether the same class of bug could also happen in the sibling frontend (e.g., if a bug is fixed in GUI, check whether CLI/TUI needs an equivalent regression test, and vice versa).
   - **Pragmatic exception for trivial changes**: Purely trivial edits that are not worth testing (e.g., typo fixes, minor label/copy tweaks, cosmetic spacing/color adjustments, or truly untestable static assets/OS-WM quirks) do **not** require forced boilerplate tests. When skipping tests on a bugfix, briefly state why.
2. **Catch Bugs at Compile Time & Test Time First (コンパイル時・テスト時での早期発見を優先)**:
   - Prefer **compile-time invariants** whenever feasible: narrow types/enums with exhaustive `match`, pass required handles/contexts explicitly (e.g., `window: &mut Window` instead of silently failing re-entrant `cx.active_window()`/`cx.update_window()` lookups), and keep `cargo check --workspace --all-targets` warning-free across macOS and Windows cross-checks so broken wiring fails to compile immediately.
   - **Proactively improve existing code for testability and robustness**:
     - If the buggy logic is embedded inside a monolithic or tightly-coupled function (such as GPUI/TUI rendering), extract pure/testable helper functions (preserving existing behavior) so the exact logic can be unit-tested directly.
     - If existing tests are fragile, incomplete, or lack cross-platform/concurrency safety (e.g., CRLF line endings on Windows, parallel environment-variable races), improve and harden those existing tests as well.
   - Where applicable, mirror or port regression tests across both GUI (`zee-gui`) and CLI/TUI (`zee-tui`) so neither frontend silently regresses.
3. **Workspace-Wide Verification (全体検証)**:
   - Always run `cargo test --workspace` (and `./scripts/verify-all-targets.sh` before pushing) and verify that 100% of the tests pass before finishing a task or initiating a release.

---

## 2. Test Concurrency & Thread-Safety Isolation (テストの並列実行安全性)

Because `cargo test --workspace` executes tests across multiple threads concurrently within each crate test runner:
- **Global Mutex Locks**: Any test that reads or modifies process-wide global state (e.g., `Config::set_custom_config_dir`, `SSH_CONNECTION`, `TERM_PROGRAM`) **must** acquire the dedicated mutex guard (using `.unwrap_or_else(|e| e.into_inner())` and restoring env vars via a `Drop` guard):
  - `CONFIG_DIR_LOCK` for config directory overrides
  - `SSH_ENV_LOCK` for terminal / SSH environment variables (`SSH_CONNECTION`, `TERM_PROGRAM`)
- **Unique Temp Directories**: Always use process-isolated temp directories (e.g., `std::env::temp_dir().join(format!("zee_test_..._{}", std::process::id()))`) and ensure cleanup after test completion.
- **Session Decoupling**: Do not allow `App::new(vec![])` or `App::with_targets(vec![])` to unexpectedly consume global files like `update_session.json` across concurrent test executions.

---

## 3. Strict Release Targets, Binary Naming & Archive Format (通常リリース時のバイナリ命名・同梱対象とZIP統一)

### Binary Naming Contract (GUIは大文字始まり、CLIは小文字)
- **GUI Edition**: Capitalized initial letter — `Zee.app` (`Contents/MacOS/Zee`) on macOS, `Zee.exe` on Windows, `Zee` on Linux.
- **CLI Edition**: Lowercase — `zee` on macOS/Linux, `zee.exe` on Windows.
- Note: Cargo's internal `zee-gui` binary target remains named `zeeg` so `target/release/zeeg` never collides with `target/release/zee` on case-insensitive filesystems (macOS APFS / Windows NTFS) during simultaneous workspace builds; build/release scripts stage and package it as `Zee.app` / `Zee.exe` / `Zee`.

Standard releases (`.github/workflows/release.yml`, triggered by `workflow_dispatch` or git tag `v*`) and release cache warming (`.github/workflows/warm-release-cache.yml`) **MUST build and publish the following targets**:

| OS | Standard Release (`release.yml`) | Build Command | Output Archive (`.zip` only) | Strictly Prohibited in Standard Release |
| :--- | :--- | :--- | :--- | :--- |
| **macOS (arm64)** | **GUI (`Zee.app`) & CLI (`zee`)** | `cargo build --release -p zee-gui --bin zeeg -p zee-tui --bin zee` | `zee-v*-macos-arm64.zip` (`Zee.app`), `zee-cli-v*-macos-arm64.zip` (`zee`) | — |
| **Windows (x64)** | **GUI only (`Zee.exe`)** | `cargo build --release -p zee-gui --bin zeeg` | `zee-v*-windows-x64.zip` (`Zee.exe`) | **NO CLI (`zee-tui` / `zee-cli-*`)** |
| **Linux (x64)** | **GUI (`Zee`, stripped) & CLI (`zee`, stripped)** | `cargo build --release -p zee-gui --bin zeeg -p zee-tui --bin zee` | `zee-v*-linux-x64.zip` (`Zee`, `Zee.desktop`, `zee.svg`), `zee-cli-v*-linux-x64.zip` (`zee`) | **NO legacy `zee-desktop-*` or `.tar.gz`** |

### On-Demand Non-Standard Targets (指示があった時のみビルド)
Additional non-standard targets (**Windows CLI**, **Windows ARM64**, **Linux ARM64**, or single-target rebuilds) are built **only when explicitly requested by the user** via `.github/workflows/extended-release.yml` (all inputs default to `false`):
```bash
# Example: build only the explicitly requested extended targets for tag vX.Y.Z
gh workflow run extended-release.yml -f release_tag=vX.Y.Z -f build_windows_cli=true
gh workflow run extended-release.yml -f release_tag=vX.Y.Z -f build_windows_arm64=true
gh workflow run extended-release.yml -f release_tag=vX.Y.Z -f build_linux_arm64=true
```

### Unified Archive Format (.zip Only)
- **All release packages across all platforms MUST be `.zip` archives only.**
- **Never produce or upload `.tar.gz` packages** for standard releases. Linux CLI releases must be packaged exclusively as `.zip`.
- Automated regression test `test_release_workflow_matrix_standard_build_only` in `crates/zee-core/src/selfupdate.rs` strictly enforces per-OS build commands across `.github/workflows/release.yml`, `.github/workflows/warm-release-cache.yml`, and `.github/workflows/extended-release.yml`.

---

## 4. UI / TUI Standards (UI・キー操作・描画の一貫性)

### Vi Mode Indicators
- Bottom command line (最下行): Displays vi mode and IME status (e.g., `-- INSERT [あ] --`). This indicator must be kept.
- Status bar line (下から2行目): Must **not** display redundant mode badges (e.g., redundant `INSERT [あ]`).

### TUI Ghosting / Afterimage Prevention
- Whenever a modal dialog (Info, About, Settings, File Open, Save) or menu dropdown closes (Esc, Enter, mouse click), `needs_clear` must be set to `true`.
- The renderer must issue SGR Reset (`\x1b[0m`) when cell background transitions to `Color::Reset` to avoid terminal BCE (Background Color Erase) artifacts.
- `Renderer::invalidate()` must be used to force differential repainting on full clear.

### GUI vs CLI Menu Design Contract (メニュー配色の基本原則)
- **GUI (macOS / Windows / Linux)**:
  - Top application menu bars, dropdown menus, and window frames must adhere to the **OS native standard design** (Light or Dark appearance according to the system theme), **NOT** the user-selected editor theme colors.
  - The editor theme applies exclusively to editor buffers, gutter, status bar, and dialog body contents.
  - On Windows/Linux GPUI, `get_os_menu_colors(window)` dynamically resolves OS Light/Dark colors. Themes must not overwrite GUI menu background/foreground colors.
- **CLI / TUI**:
  - Terminal menus and dropdowns are rendered within the terminal grid and must follow the **selected editor theme** (`theme.menu.background`, `theme.menu.foreground`) since terminals do not possess native OS menu bar widgets.

### Self-Update & Session Preservation
- Both CLI and GUI must automatically preserve buffer state (all open files, dirty/unsaved scratch content, cursor positions, scroll rows, active tab, sidebar tree) into `UpdateSession` before self-updating.
- **Multi-Window GUI Session Preservation**: On both auto-update restart and normal application quit (`Quit`/`Exit`, OS `on_app_quit`, or closing the last window), GUI must capture **every open window** (merging `cx.window_stack()` with `cx.windows()` so minimized/other-Space windows are never dropped) and restore all windows back-to-front so the previously frontmost window stays on top (always on update restart; and on normal relaunch when `startup_window = "previous"`).
- **Last-Tab Close Keeps Window Open (GUI)**: Closing the last tab in a window (clean, saved, or discarded via "Don't Save") must close the tab while **keeping the window open**. Only pressing `Cmd+W`/`Ctrl+W` when 0 tabs are open, dragging a window's sole tab into another window, or clicking the OS window close button should close the window.
- Upon relaunch, the application must automatically restore all buffers and UI state.
- CLI must use in-place `exec` (Unix) or spawn (Windows) to automatically restart within the same terminal session.

---

## 5. Multi-Platform Local Verification & Pre-Release Policy (Mac環境での全3ターゲット品質担保)

To prevent broken or regressed releases across all 3 release targets (macOS GUI, Windows GUI, Linux CLI) when developing on macOS:

### 1. Multi-Platform Local Verification Matrix
Every release package must be verified locally on macOS before pushing or tagging:

| Target | Release Asset | Local Verification Command on macOS | What It Guarantees |
| :--- | :--- | :--- | :--- |
| **macOS (arm64)** | `zee-v*-macos-arm64.zip` (`Zee.app`) / `zee-cli-v*-macos-arm64.zip` (`zee`) | `cargo check --workspace --all-targets`<br>`cargo test --workspace`<br>`cargo check --release -p zee-gui --bin zeeg` | Full workspace unit/regression suite (160+ tests) passes, all targets compile cleanly, and GUI release binary compiles cleanly without warnings. |
| **Windows (x64)** | `zee-v*-windows-x64.zip` (`Zee.exe`) | `cargo check --workspace --all-targets --target x86_64-pc-windows-gnu` | 100% of `#[cfg(windows)]`, `#[cfg(not(target_os = "macos"))]`, GPUI Windows integration, and **non-macOS test code compilation errors** (which CI checks via `--all-targets`) are caught locally in ~1-3s. |
| **Linux (x64)** | `zee-v*-linux-x64.zip` (`Zee`) / `zee-cli-v*-linux-x64.zip` (`zee`) | `docker run --rm --platform linux/amd64 -v zee_cargo_registry:/usr/local/cargo/registry -v zee_cargo_git:/usr/local/cargo/git -v zee_target_linux:/workspace/target_docker -v "$PWD":/workspace -w /workspace -e CARGO_TARGET_DIR=/workspace/target_docker rust:slim sh -c "cargo test -p zee-core --lib && cargo test -p zee-tui --lib"` | Runs all CLI and core tests natively inside an `amd64` Linux container with persistent volume caching in ~3-5s. (Linux GUI is additionally compiled & tested natively on `ubuntu-latest` CI.) |

### 2. All-in-One Automated Check Tool
Run the unified verification script before finishing major tasks or pushing releases:
```bash
./scripts/verify-all-targets.sh
```
This script sequentially runs:
1. `[1/3] macOS`: CI-equivalent `cargo check --workspace --all-targets` + full workspace tests + release GUI compilation.
2. `[2/3] Windows`: Cross-target compilation & test code check with `--all-targets` (`x86_64-pc-windows-gnu`).
3. `[3/3] Linux`: Native unit test execution inside cached Docker container.

### 3. Release Gate: No Blind Tagging (見切り発車リリースの禁止)
- **Never push a release tag (`v*`) directly without CI confirmation.**
- **Standard Pre-Release Workflow**:
  1. Run `./scripts/verify-all-targets.sh` locally on macOS and verify all 3 targets pass.
  2. Commit changes and push to `main` (or a feature branch).
  3. Confirm that GitHub Actions CI (`.github/workflows/ci.yml`) completes successfully across all platforms (`windows-latest`, `ubuntu-latest`, `macos-latest`).
  4. Only after CI passes, publish the release using either:
     - **Fast path (recommended, reuses & refreshes `main` release cache directly)**:
       ```bash
       gh workflow run release.yml -f tag=vX.Y.Z
       ```
     - **Tag push path (also falls back to `main`'s warmed release cache)**:
       ```bash
       git tag vX.Y.Z
       git push origin vX.Y.Z
       ```
- This guarantees that release packages are never distributed with undetected cross-platform compilation or test failures.

---

## 6. GitHub Actions Failure Resolution Policy (CIエラー発生時の対応原則)

When any GitHub Actions workflow (CI or Release) fails:

1. **Verify Exact Failure Logs (ログの確認)**:
   - Immediately inspect the failure details using `gh run view <run-id> --log-failed`.
   - Identify the exact root cause, failed OS target (Ubuntu / macOS / Windows), step, and specific test failure. Never re-trigger workflows or guess blindly without reviewing the logs.
2. **Fix & Resolve Locally First (ローカルでの修正と改善)**:
   - Investigate whether the failure stems from platform assumptions (e.g., hardcoded absolute paths, missing CI files, platform-specific line endings or dependencies).
   - Implement the fix and ensure tests are self-contained and hermetic.
3. **Enforce Local Verification Gate (ローカル検証でエラーが出ない状態にする)**:
   - Before pushing or re-triggering CI, **strictly run the multi-platform verification locally**:
     ```bash
     ./scripts/verify-all-targets.sh
     ```
   - Ensure 100% of the tests and checks pass locally across all 3 platforms (macOS, Windows cross-check, Linux container).
4. **Push & Execute GitHub Actions (GitHub Actions の実行)**:
   - Only after local verification has completely succeeded, commit the fixes, push to GitHub, and monitor the workflow to completion.

---

## 7. Local Application Bundle Updates & Code Signing (ローカルアプリ更新時のコード署名)

When updating the local macOS application bundle (`/Users/hiroshi/Applications/Zee.app`):
- **Never simply `cp` a new binary into the app bundle without code signing**: macOS taskgated verifies the executable hash against `_CodeSignature/CodeResources`. If a binary is overwritten without updating the signature, the kernel immediately terminates the process with `EXC_CRASH (SIGKILL (Code Signature Invalid))` / `Taskgated Invalid Signature`.
- **Mandatory Script Usage**: Always use the automated install script:
  ```bash
  ./scripts/install-local-app.sh
  ```
  This script builds the release binary, updates `Zee.app/Contents/MacOS/Zee` (and syncs `Info.plist`), clears extended quarantine attributes (`xattr -cr`), and executes `codesign --force --deep --sign -` followed by verification (`codesign -vvv --deep`).

---

## 8. Linux GUI Implementation Guidelines (Linux GUIサポートの実装原則)

Linux GUI (`Zee`) is officially built and shipped alongside Linux CLI (`zee`) in standard releases. Maintain first-class Linux GUI compatibility at all times:

1. **Never Assume `#[cfg(not(target_os = "macos"))]` Means Windows Only**:
   - Use `#[cfg(not(target_os = "macos"))]` strictly for behavior shared by **both Windows and Linux** (e.g., `Ctrl+...` shortcuts, in-window menu bar, non-AppKit window lifecycle).
   - Put Windows-only APIs, paths, shells (`cmd`, `explorer`), fonts (`Cascadia Mono`), or build dependencies (`winres`) strictly behind `#[cfg(target_os = "windows")]` / `[target.'cfg(windows)'.build-dependencies]` with explicit Linux/Unix fallbacks (`#[cfg(all(unix, not(target_os = "macos")))]` or `else`).
2. **Isolate OS-Native FFI & Stay Wayland-Safe**:
   - Any macOS (`CoreGraphics`, Cocoa) or Windows (`Win32`, registry) FFI must be isolated behind OS-specific `#[cfg]` blocks with safe cross-platform fallbacks.
   - Window placement, multi-monitor, and tab tear-off features must degrade gracefully when global screen coordinates are unavailable (as on Wayland).
3. **Avoid OS-Hardcoded UI Strings & Platform Shortcuts**:
   - Never hardcode macOS symbols (`⌘`) or Windows-only labels in cross-platform GUI views; branch cleanly on `cfg!(target_os = "macos")` and keep displayed shortcut labels in sync with actual keybindings.
4. **Keep Logic in Platform-Independent Layers & Preserve Linux CI**:
   - Keep editing, search, replace, viewport scroll math, and state transitions inside `zee-core` / `Workspace` so they remain uniformly testable across all OSes.
   - Keep `ubuntu-latest` running `cargo test --workspace` (including `zee-gui`) in `.github/workflows/ci.yml` so Linux GUI compilation regressions are caught immediately.

---

## 9. In-Code Implementation & Design Documentation (実装設計コメントの必須化)

Because high-level specifications (`app_specs.md`, `MANUAL.md`) do not capture low-level engineering constraints, **every non-trivial file, struct, and function must include clear comments explaining the implementation design**:

- **Document the "Why" and Threading/State Invariants**:
  - Explain thread boundaries (e.g., what runs on the UI main thread vs. `background_executor` to prevent macOS beachballs / UI freezes), caching and invalidation strategies, race-condition guards (such as editor IDs and `undo_stack` snapshot matching during async saves), and OS-specific constraints (AppKit sheet reentrancy, Wayland coordinate limits, Windows `CREATE_NO_WINDOW`).
  - Document the intended architecture ("how this component is supposed to work") alongside invariants that future edits must not violate.
- **Avoid Trivial Noise**: Focus comments on architectural intent, subtle invariants, and non-obvious edge cases rather than restating obvious line-by-line syntax.

---

## 10. Automated Testing & Compile-Time Guards as Primary Bug Prevention Across All OSes (コンパイル時チェックと自動テストによるバグ予防原則)

Manual QA cannot be performed on every target environment (macOS GUI, Windows GUI, Linux CLI, and future Linux GUI) for every change. Therefore, **strong compile-time guarantees and comprehensive automated tests executed during local verification, CI, and pre-release builds are the primary defense against bugs and regressions**:

- **Shift Bugs Left to Compile Time (コンパイル時で防げるバグは型とコンパイラで潰す)**:
  - Design APIs so invalid states or re-entrant calls cannot compile silently (e.g., passing `window: &mut Window` directly to UI actions instead of calling `cx.dispatch_action`/`cx.update_window` while a window is borrowed, using exhaustive enum `match` instead of stringly-typed branches where practical, and keeping `--all-targets` compilation clean for both macOS and Windows).
- **Continuously Enrich Unit & Regression Tests (バグ修正ごとにテストを充実させる)**:
  - Whenever fixing a bug or implementing core functionality (file I/O, async save state machines, session persistence, caching, search/replace, cursor/IME rendering, dialogs, menu sync), factor state transitions and decision logic into pure/headless-testable structs or functions and write thorough unit tests covering normal paths, edge cases, and concurrency/reentrancy scenarios.
  - Skip tests only for genuinely trivial changes (e.g., typos, minor copy tweaks, purely cosmetic layout adjustments).
- **Structural Regression Guards for UI/Platform Wiring (UI・プラットフォーム結線の構造ガード)**:
  - For behaviors wired inside GPUI/AppKit/Win32 event handlers that cannot be driven in headless unit tests, add structural regression guard tests verifying that prohibited patterns (e.g., synchronous `git` process calls or blocking file I/O on the UI main thread, `cx.dispatch_action` inside window input handlers causing GPUI re-entrancy, unguarded empty-session overwrites, `std::process::exit` bypassing Unsaved Changes dialogs, or missing `cx.notify()`) are never reintroduced.
- **Build-Time / Pre-Release Gate**:
  - Every change must pass `./scripts/verify-all-targets.sh` locally (macOS full test suite + Windows cross-target `--all-targets` check + Linux Docker test suite) and full multi-OS GitHub Actions CI before release.

