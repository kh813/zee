# zee User Manual / ユーザーマニュアル

**zee** is a lightweight, modern GUI and CLI text editor built for plain text, Markdown, code, and configuration files.  
It provides a native hardware-accelerated desktop application (`Zee.app` / `Zee.exe` / `Zee`) alongside a high-performance terminal interface (`zee`) running across macOS, Linux, and Windows — including seamlessly over SSH.

**zee** は、プレーンテキスト、Markdown、ソースコード、設定ファイル編集のための軽量・モダンなGUI & CLIテキストエディタです。  
macOS、Linux、Windows上で動作し、ハードウェアアクセラレーションによるデスクトップGUI（`Zee.app` / `Zee.exe` / `Zee`）と、ターミナルやSSH経由で軽快に動くCLI（`zee`）の両方をフルサポートしています。

---

## Table of Contents / 目次

1. [Installation / インストール](#1-installation--インストール)
2. [Basic Usage & CLI Modes / 基本的な使い方と起動モード](#2-basic-usage--cli-modes--基本的な使い方と起動モード)
3. [Keyboard Shortcuts / キーボードショートカット](#3-keyboard-shortcuts--キーボードショートカット)
4. [Configuration / 設定 (`config.toml`)](#4-configuration--設定-configtoml)
5. [Custom Themes & Syntaxes / テーマとシンタックスのカスタマイズ](#5-custom-themes--syntaxes--テーマとシンタックスのカスタマイズ)
6. [Google Drive Integration / Google ドライブ連携](#6-google-drive-integration--google-ドライブ連携)
7. [Internationalization (i18n) / 多言語設定](#7-internationalization-i18n--多言語設定)
8. [SSH & Remote Usage / SSHリモート接続での使用](#8-ssh--remote-usage--sshリモート接続での使用)
9. [Troubleshooting / トラブルシューティング](#9-troubleshooting--トラブルシューティング)

---

## 1. Installation / インストール

### Package Managers / パッケージマネージャー（推奨）

#### WinGet (Windows 10 / 11)
```powershell
winget install kh813.zee
```

#### Homebrew (macOS / Linux)
```bash
# Desktop GUI Edition (macOS: installs Zee.app and `zeeg` command)
# デスクトップ GUI 版（Zee.app と zeeg コマンドをインストール）
brew install kh813/tap/zee

# Terminal CLI Edition (macOS & Linux: installs `zee` and `zee-cli` commands)
# ターミナル CLI 版（zee および zee-cli コマンドをインストール）
brew install kh813/tap/zee-cli
```

### Pre-built Binaries / ビルド済みバイナリ

Download the pre-compiled archive for your OS from the [GitHub Releases page](https://github.com/kh813/zee/releases).  
[GitHub Releases ページ](https://github.com/kh813/zee/releases) からお使いのOSに合ったアーカイブをダウンロードしてください。

| Platform / プラットフォーム | Package / パッケージ | Contents / 収録バイナリ | Notes / 備考 |
| :--- | :--- | :--- | :--- |
| **macOS Apple Silicon (GUI)** | `zee-v0.x.x-macos-arm64.zip` | `Zee.app` | Drag & drop to `/Applications` (M1/M2/M3/M4対応) |
| **macOS Apple Silicon (CLI)** | `zee-cli-v0.x.x-macos-arm64.zip` | `zee` | Standalone terminal CLI binary (ターミナル向け) |
| **Windows x86-64 (GUI)** | `zee-v0.x.x-windows-x64.zip` | `Zee.exe` | Standalone native GUI executable (Windows 64bit GUI) |
| **Linux x86-64 (GUI)** | `zee-v0.x.x-linux-x64.zip` | `Zee`, `Zee.desktop`, `zee.svg` | Hardware-accelerated desktop GUI with launcher & icon (LinuxデスクトップGUI版) |
| **Linux x86-64 (CLI)** | `zee-cli-v0.x.x-linux-x64.zip` | `zee` | Ultra-fast, zero-dependency terminal CLI binary (サーバー・SSH向け) |

### Linux: Desktop GUI (`Zee`) vs Pure CLI (`zee`) / LinuxのGUI版とCLI版について
- **`Zee` (Desktop GUI Binary / デスクトップGUI版)**:
  - Hardware-accelerated native GUI (Vulkan / Wayland / X11) packaged with `Zee.desktop` and icon.
  - *デスクトップ環境向けのネイティブGUIバイナリ（`Zee.desktop` から起動可能）。*
- **`zee` (Pure Zero-Dependency CLI / 超軽量CLI専用版)**:
  - Completely stripped of all graphical and display server dependencies (X11, Wayland, Vulkan).
  - Guaranteed to work on headless Linux servers, Docker containers, and minimal distributions without library errors.
  - *GUIライブラリ（Vulkan/Wayland等）を一切リンクしないゼロ依存バイナリ。ヘッドレスサーバーやコンテナ環境でも確実に動作します。*

### macOS Gatekeeper Note / macOS初回起動時の注意
On macOS, right-click `Zee.app` in Finder, select **Open**, and click **Open** in the dialog prompt.  
Alternatively, clear the quarantine attribute via Terminal:
```bash
xattr -cr /Applications/Zee.app
```

---

## 2. Basic Usage & CLI Modes / 基本的な使い方と起動モード

```bash
# Open an empty buffer / 空のバッファで起動
zee

# Open a specific file / ファイルを開く
zee myfile.txt

# Open multiple files in tabs / 複数ファイルをタブで開く
zee file1.txt file2.txt

# Launch hardware-accelerated GUI on Linux / LinuxでGUI版を起動
Zee myfile.txt
```

### Command-Line Arguments & Direct Line Jump / コマンドライン引数と行ジャンプ

| Invocation / コマンド | Result / 動作 |
| :--- | :--- |
| `zee` | Opens with an empty `[No Name]` buffer (side panel file tree defaults to the current working directory) / 空の新規バッファを開く（サイドパネルのファイルツリーは実行時のカレントディレクトリを自動設定） |
| `zee ./dir` | Opens with `./dir` set as the side panel file tree root / 指定ディレクトリをサイドパネルのファイルツリーのルートに設定して起動 |
| `zee file.txt` | Opens `file.txt` (creates a named memory buffer if not found) / ファイルを開く |
| `zee file.txt:42` | Opens `file.txt` and jumps cursor directly to line 42 / 42行目に直接ジャンプ |
| `zee +42 file.txt` | Alternative syntax to jump directly to line 42 / 42行目に直接ジャンプ（Vim互換構文） |
| `zee file.txt:42:15` | Jumps to line 42, column 15 / 42行目15列目にジャンプ |
| `Zee file.txt` | Launches hardware-accelerated Linux desktop GUI / LinuxデスクトップGUI版を起動 |
| `zee a.txt b.txt` | Opens both files in separate tabs / 複数ファイルを別タブで開く |

### Advanced File Operations / 高度なファイル操作

- **Reload File (`⌘Shift+R` / `Ctrl+Shift+R`)**:
  Reloads the active buffer from disk. Prompts for confirmation if you have unsaved edits.  
  *ディスクからファイルを再読み込みします。未保存の変更がある場合は確認ダイアログが表示されます。*
- **Open Recent / 最近使ったファイル**:
  Access recent files via `File > Open Recent`. History is saved in `~/.config/zee/recent_files.json`.  
  *`File > Open Recent` から最近開いたファイル履歴にアクセスできます。*
- **New from Template / テンプレートから新規作成**:
  Create new files pre-populated with standard skeletons via `File > New from Template`.  
  Built-in templates include Rust (bin/lib), Python, Go, HTML5, Markdown, and Shell.  
  Custom templates can be placed in `~/.config/zee/templates/`.  
  *標準テンプレート（Rust, Python, Go, HTML5, Markdown, Shell）から雛形ファイルを即座に作成できます。*
- **Binary File Guard / バイナリファイル保護**:
  Because Zee is a text editor, attempting to open binary files—whether via `File > Open`, drag-and-drop, Sidebar, Fuzzy Finder, CLI arguments, or Vi `:e`—is blocked and displays an alert dialog instead of loading garbled bytes.  
  Known binary extensions (`.exe`, `.dll`, `.so`, `.so.*`, `.dylib`, `.wasm`, images, audio/video, archives, PDF/Office binaries, databases, fonts, `.DS_Store`) are rejected immediately before reading from disk, and extensionless binaries (ELF, Mach-O, NUL-byte files) are detected by inspecting the leading 8 KiB. UTF-16 LE/BE BOM text files remain supported.  
  *`.exe`・`.dll`・`.so`・`.dylib`・画像・アーカイブ・PDF 等のバイナリ拡張子はディスク読み込み前に即拒否し、拡張子なしの実行ファイル（ELF / Mach-O や NUL バイトを含むファイル）も先頭 8 KiB のヘッダ判定でブロックしてアラートを表示します（UTF-16 BOM 付きテキストファイルはそのまま開けます）。*

### Side Panel: File Tree, Outline & Git / サイドパネル

Configure the side panel as **Hidden / Left / Right** in `Preferences` (`⌘,` / `Ctrl+,`), or toggle it anytime via `View > [x] Sidebar` or `Ctrl+B` / `⌘B`:  
*設定画面（`⌘,` / `Ctrl+,`）の「サイドパネル」から「非表示 / 左側 / 右側」を選択できるほか、`View > [x] Sidebar` や `Ctrl+B` / `⌘B` でもいつでも開閉できます:*

- **Files Tab / ファイルツリー**:
  - Interactive file explorer with directory expansion and smooth scrolling.
  - **CLI Initial Folder / CLI版の初期フォルダ**: When launching the CLI edition (`zee`), the file tree automatically opens at your **current working directory** (unless a directory path is explicitly passed as an argument such as `zee ./path/to/dir`).  
    *CLI版（`zee`）を起動した場合、ディレクトリ引数が未指定なら実行時の**カレントディレクトリ**がファイルツリーに自動設定されます（`zee ./dir` のように明示指定も可能です）。*
  - **Context Menu / コンテキストメニュー**: Right-click on any file/folder (or press `m` / `F10` in CLI) to access:
    - `📄 New File`: Create a new file / 新規ファイル作成
    - `📁 New Folder`: Create a new folder / 新規フォルダ作成
    - `✏️ Rename`: Rename item / 名前変更
    - `🗑️ Delete`: Delete item / 削除（確認付き）
    - `↻ Refresh`: Rescan file tree / ツリー再読み込み
    - `👁 Show/Hide Hidden Files`: Toggle dotfiles (`.gitignore`, `.env`, etc.) / 隠しファイル表示切り替え
  - **Show Hidden Files**: Click `👁` in header, toggle via context menu, or press `h` in CLI. State is saved to `config.toml`.  
    *ヘッダーの `👁` ボタン、右クリック、またはCLIで `h` キーを押して隠しファイルを切り替えます。*
- **Outline Tab / アウトライン**:
  - Code symbol navigator extracting headings, functions, classes, and structs:
    - **Markdown**: Heading hierarchy (`#`, `##`, etc.) / 見出しツリー
    - **Rust**: Modules, structs, enums, impls, and functions (`fn`) / 構造体・関数
    - **Python**: Classes and functions/methods (`def`) / クラス・メソッド
    - **Go**: Structs, interfaces, and functions (`func`) / 型・関数
    - **JSON**: Key hierarchy and nested structures / キー階層
    - **HTML / CSS**: Heading tags, titles, media rules, and selectors / 見出しやセレクタ
- **Git Tab (`git-easy` plugin) / Git タブ**:
  - Automatically appears in the side panel when the `git-easy` plugin is installed (no restart required; also accessible from `Plugins > ✓ Git Easy` even when the side panel is hidden).
  - Uninitialized folders display a one-click **Initialize Git (`git init`)** button to initialize the repository and capture the first snapshot.
  - Initialized repositories display the current branch, quick actions (Snapshot, New Draft, Switch Draft, Merge Draft, Restore Latest, Status, Add File), and an asynchronously cached commit history where clicking any commit shows its details and changed files.
  - *`git-easy` プラグインをインストールするとサイドパネルに `Git` タブが即時表示されます（アプリ再起動不要、サイドパネル非表示時も `プラグイン > ✓ Git Easy` から開けます）。未初期化フォルダではワンクリックで `git init`＆初回スナップショット作成ができ、初期化済みフォルダでは各種 Git 操作と非同期キャッシュされた履歴一覧（クリックでコミット詳細・変更ファイル表示）を利用できます。*
- **Untitled File Defaults / 新規ファイルの保存デフォルト**:
  - New untitled buffers default to **UTF-8** and the **OS standard line ending** (`CRLF` on Windows, `LF` on macOS/Linux).
  - On the first Save As, if no extension is entered, Zee automatically appends `.txt` (or the extension matching the active syntax highlighter).
  - *新規ファイルは UTF-8＋OS標準改行コード（Windows は CRLF、macOS/Linux は LF）で作成され、初回保存時に拡張子が未入力なら `.txt`（シンタックス指定済みなら対応拡張子）を自動補完します。*

### Mouse Block (Rectangular) Selection / マウス矩形選択

In the desktop GUI, hold the `Alt` key (`Option` on macOS) while dragging the mouse:  
*デスクトップGUIで `Alt` キー（macOSは `Option`）を押しながらマウスドラッグ:*
- Initiates **Visual Block** rectangular selection across multiple lines and columns. (複数行・列の矩形選択を開始)
- Copy (`⌘C` / `Ctrl+C`), Cut (`⌘X` / `Ctrl+X`), and Paste (`⌘V` / `Ctrl+V`). (ブロックコピー/カット/ペースト)
- Typing replaces all selected lines in the column simultaneously. (文字入力で全選択行を一括同時編集)

---

## 3. Keyboard Shortcuts / キーボードショートカット

### File Menu / ファイル操作

| Action / 操作 | Shortcut (macOS) | Shortcut (Win / Linux) |
| :--- | :--- | :--- |
| New Tab / 新規タブ | `⌘T` | `Ctrl+T` |
| New Window / 新規ウィンドウ (GUI) | `⌘N` | `Ctrl+N` |
| Open File / ファイルを開く | `⌘O` | `Ctrl+O` |
| Quick Open (Fuzzy Finder) / クイックオープン | `⌘P` | `Ctrl+P` |
| Open Recent / 最近開いたファイル | `File > Open Recent` | `File > Open Recent` |
| Reload File / ファイル再読み込み | `⌘Shift+R` | `Ctrl+Shift+R` |
| Save / 保存 | `⌘S` | `Ctrl+S` |
| Save As / 名前を付けて保存 | `⌘Shift+S` | `Ctrl+Shift+S` |
| Close Tab / タブを閉じる (最後のタブを閉じてもウィンドウは維持；空ウィンドウで再実行するとウィンドウを閉じる) | `⌘W` | `Ctrl+W` |
| Quit / 終了 | `⌘Q` | `Ctrl+Q` |

### Edit Menu / 編集操作

| Action / 操作 | Shortcut (macOS) | Shortcut (Win / Linux) |
| :--- | :--- | :--- |
| Undo / 元に戻す | `⌘Z` | `Ctrl+Z` |
| Redo / やり直し | `⌘Shift+Z` / `⌘Y` | `Ctrl+Y` |
| Cut / 切り取り | `⌘X` | `Ctrl+X` |
| Copy / コピー | `⌘C` | `Ctrl+C` |
| Paste / 貼り付け | `⌘V` | `Ctrl+V` |
| Select All / すべて選択 | `⌘A` | `Ctrl+A` |
| Toggle Comment / コメント切り替え | `⌘/` | `Ctrl+/` |
| Find / 検索 | `⌘F` | `Ctrl+F` |
| Replace / 置換 | `⌘R` | `Ctrl+R` |
| Find in Files (Project Search) / プロジェクト全体検索 | `⌘Shift+F` | `Ctrl+Shift+F` |
| Convert Tabs to Spaces / タブをスペースに変換 | `Edit > Convert Tabs to Spaces` | `Edit > Convert Tabs to Spaces` |
| Convert Spaces to Tabs / スペースをタブに変換 | `Edit > Convert Spaces to Tabs` | `Edit > Convert Spaces to Tabs` |

### View & Window Navigation / 表示・ナビゲーション

| Action / 操作 | Shortcut (macOS) | Shortcut (Win / Linux) |
| :--- | :--- | :--- |
| Toggle Sidebar / サイドバー切り替え | `⌘B` | `Ctrl+B` |
| Toggle Vi Mode / Viモード切り替え | `⌘E` / `F4` | `Ctrl+E` / `F4` |
| Preferences / 設定ダイアログ | `⌘,` | `Ctrl+,` |
| Go to Line / 指定行へジャンプ | `⌘G` | `Ctrl+G` |
| Next Tab / 次のタブ | `Ctrl+Tab` | `Ctrl+Tab` |
| Previous Tab / 前のタブ | `Ctrl+Shift+Tab` | `Ctrl+Shift+Tab` |
| Zoom In / 拡大 (GUI) | `⌘=` / `⌘+` | `Ctrl+=` / `Ctrl++` |
| Zoom Out / 縮小 (GUI) | `⌘-` | `Ctrl+-` |
| Reset Zoom / 拡大リセット (GUI) | `⌘0` | `Ctrl+0` |
| Refresh File Tree / ツリー再読み込み | `⌘⌥R` / `F5` | `Ctrl+Alt+R` / `F5` |

### Vi / Vim Mode Commands / Viモードコマンド

Toggle with `Ctrl+E` / `⌘E` / `F4`. A Vim-standard 2-row bottom bar appears for Ex commands and mode indicators.  
*`Ctrl+E` / `⌘E` / `F4` で切り替えます。下部にVim標準のステータスおよびExコマンドラインが表示されます。*

#### Ex Commands (`:`) / コマンドライン
- `:w` / `:w [path]`: Save buffer / 保存
- `:q` / `:q!`: Quit active tab / タブを閉じる（`!`で未保存強制破棄）
- `:wq` / `:x`: Save and quit / 保存して閉じる
- `:qa` / `:qa!`: Quit all tabs / 全タブを閉じる
- `:wqa`: Save all modified tabs and quit / 全保存して終了
- `:e [path]`: Open or reload file / ファイルを開くまたは再読み込み
- `:<line>` (e.g. `:42`): Jump to line / 指定行へジャンプ
- `:noh`: Clear search highlights / 検索ハイライト消去
- `:bn` / `:bp`: Next / previous tab / 次・前のタブ
- `:[range]s/pattern/replacement/[flags]`: Regex pattern substitution / 置換（例: `:%s/foo/bar/g`）
- `:set nu` / `:set nonu`: Toggle line numbers / 行番号の表示・非表示

#### Normal Mode Motions / 移動コマンド
- `h` / `j` / `k` / `l`: Left, down, up, right / 左・下・上・右
- `w` / `b` / `e`: Word motions / 単語送り・戻し・末尾
- `0` / `^` / `$`: Line start, first non-blank, line end / 行頭・非空白行頭・行末
- `gg` / `G`: File start / end (or `[count]G` jump) / ファイル先頭・末尾・指定行
- `Ctrl+D` / `Ctrl+U`: Half-page scroll down / up / 半画面スクロール
- `f<char>` / `F<char>`: Find char inline / 行内文字検索
- `i` / `I` / `a` / `A` / `o` / `O`: Enter Insert mode / 挿入モードへ移行
- `x` / `dd` / `D`: Delete char, line, to line end / 文字削除・行削除
- `u`: Undo / 元に戻す
- **IME Transparency**: Japanese IME keystrokes are automatically normalized in Normal mode (e.g. `っ` triggers `dd`, `い` triggers `i`).  
  *日本語IMEがONでも自動で英数キーに正規化されるため、モード切り替えに失敗しません。*

---

## 4. Configuration / 設定 (`config.toml`)

Configuration is saved in `~/.config/zee/config.toml` (or `%APPDATA%\zee\config.toml` on Windows).  
*設定ファイルは `~/.config/zee/config.toml`（Windowsは `%APPDATA%\zee\config.toml`）に保存され、GUI版とCLI版で同期されます。*

```toml
# UI language ("auto" for system locale, "ja" for 日本語, "en" for English)
language = "auto"

# Active theme / 配色テーマ
# ("tokyo-night", "catppuccin-latte", "catppuccin-mocha", "dracula", "nord", "solarized-dark", etc.)
theme = "tokyo-night"

# Display line numbers in gutter / 行番号表示
line_numbers = true

# Wrap long lines in editor / 右端での折り返し
word_wrap = true

# Enable Vi/Vim keybindings by default / Viモードの有効化
vi_mode = false

# Tab stop width / タブ幅 (1-16)
tab_size = 4

# Expand tabs to spaces / タブをスペースに展開
expand_tab = false

# Save-time cleanup (automatically skipped for Markdown files) / 保存時クリーンアップ（Markdown は自動スキップ）
trim_trailing_whitespace = false
ensure_final_newline = false

# Open sidebar by default / 起動時にサイドバーを開く
sidebar = false

# Sidebar dock position ("right" or "left") / サイドバー位置
sidebar_position = "right"

# Startup window & folder behavior (GUI) / 起動時のウィンドウ・フォルダ設定（GUI）
# startup_window: "new" (New File, default) or "previous" (Restore all previously open windows & tabs / 前回の複数ウィンドウ・全タブを復元)
# startup_folder: "previous" (Previous Folder, default) or "home" (Home Directory)
# Note: Auto-update restarts always restore all open windows (including minimized / other-Space windows) regardless of startup_window.
startup_window = "new"
startup_folder = "previous"

# Automatic update checks / 自動アップデート確認
# Set check_for_updates = false for fully offline operation (no background GitHub checks)
# check_for_updates = false にするとバックグラウンドのアップデート確認を完全に停止できます
check_for_updates = true
include_prerelease = false

# Font size and line height for GUI editor / GUIフォントサイズ・行の高さ・UIフォントサイズ
font_size = 12.0
line_height = 19.0
ui_font_size = 13.0

# Keybinding Overrides / キーバインドの自由カスタマイズ
[keybindings]
# "ctrl-p" = "fuzzy_finder"
# "ctrl-shift-f" = "project_search"
# "ctrl-s" = "save"
# "alt-d" = "toggle_sidebar"
```

> **Privacy & Network Activity / プライバシーと外部通信について**:  
> For full details on external network connections, credential handling, local storage, deletion, and offline controls, see [PRIVACY.md](PRIVACY.md).  
> 外部通信・認証情報の取り扱い・ローカル保存データの削除手順やオフライン設定の詳細は [PRIVACY.md](PRIVACY.md) をご覧ください。

---

## 5. Custom Themes, Syntaxes & Locales / テーマ・シンタックス・言語パックのカスタマイズ

### Built-in Syntax Highlighting / 内蔵シンタックスハイライト対応言語一覧

Zee includes built-in syntax highlighting for **34 languages / file formats** out of the box (available in both GUI and CLI without requiring network access):  
*Zee は以下の **34種類の言語・ファイル形式** のシンタックスハイライトを標準内蔵しています（GUI版・CLI版のすべてでオフラインのまま利用できます）。*

| Language / 言語 | Extensions & Filenames / 対応拡張子・ファイル名 | Comment / コメント記法 |
| :--- | :--- | :--- |
| **Batch** | `.bat`, `.cmd` | `REM ` |
| **C** | `.c`, `.h` | `//`, `/* ... */` |
| **C++** | `.cpp`, `.hpp`, `.cc`, `.cxx`, `.c++`, `.hh`, `.hxx` | `//`, `/* ... */` |
| **C#** | `.cs` | `//`, `/* ... */` |
| **CSS** | `.css`, `.scss`, `.less` | `/* ... */` |
| **Diff** | `.diff`, `.patch` | — |
| **Dockerfile** | `Dockerfile`, `.dockerfile` | `#` |
| **Elixir** | `.ex`, `.exs`, `.heex`, `.leex`, `.eex` (and `#!/usr/bin/env elixir`) | `#` |
| **Go** | `.go` | `//`, `/* ... */` |
| **HTML** | `.html`, `.htm` | `<!-- ... -->` |
| **INI** | `.ini`, `.cfg`, `.conf`, `.env`, `.properties`, `.editorconfig`, `.gitconfig`, `.service`, `.desktop` | `#` / `;` |
| **Java** | `.java` | `//`, `/* ... */` |
| **JavaScript** | `.js`, `.mjs`, `.cjs`, `.jsx` (and `node`/`deno`/`bun` shebang) | `//`, `/* ... */` |
| **JSON** | `.json`, `.jsonc`, `.jsonl` | — |
| **LaTeX** | `.tex`, `.latex`, `.sty`, `.cls`, `.bib`, `.dtx` | `%` |
| **Log** | `.log` | — |
| **Lua** | `.lua` (and `lua` shebang) | `--`, `--[[ ... ]]` |
| **Makefile** | `Makefile`, `makefile`, `GNUmakefile`, `.mk`, `.mak` | `#` |
| **Markdown** | `.md`, `.markdown` | `<!-- ... -->` |
| **Perl** | `.pl`, `.pm`, `.t`, `.pod` (and `perl` shebang) | `#` |
| **PHP** | `.php`, `.phtml` (and `php` shebang) | `//`, `/* ... */` |
| **Plain Text** | `.txt` | — |
| **PostScript** | `.ps`, `.eps` | `%` |
| **PowerShell** | `.ps1`, `.psm1`, `.psd1` | `#`, `<# ... #>` |
| **Python** | `.py`, `.pyw`, `.pyi` (and `python` shebang) | `#` |
| **Ruby** | `.rb`, `.rake`, `.gemspec`, `.ru`, `Gemfile`, `Rakefile`, `Podfile`, `Vagrantfile` (and `ruby` shebang) | `#` |
| **Rust** | `.rs` | `//`, `/* ... */` |
| **Shell** | `.sh`, `.bash`, `.zsh`, `.ksh`, `.csh`, `.tcsh`, `.command`, `.bashrc`, `.zshrc`, `.bash_profile`, `.profile`, `.zprofile` (and `sh`/`bash`/`zsh` shebang) | `#` |
| **SQL** | `.sql` | `--` |
| **Swift** | `.swift` | `//`, `/* ... */` |
| **TOML** | `.toml` | `#` |
| **TypeScript** | `.ts`, `.tsx`, `.mts`, `.cts` | `//`, `/* ... */` |
| **XML** | `.xml`, `.svg`, `.plist`, `.xhtml`, `.xsd`, `.xsl`, `.csproj` | `<!-- ... -->` |
| **YAML** | `.yaml`, `.yml` | `#` |

- **Manual Switching (`View > Syntax`) / 手動でのシンタックス切替**:
  You can switch the active tab's syntax highlighting at any time from `View > Syntax` (`Plain Text` is pinned at the top, followed by all 34 built-in and custom user-installed syntaxes in alphabetical order). Explicitly selecting `Plain Text` is preserved across saves.  
  *`表示 > シンタックス`（`View > Syntax`）メニューから、全 34 言語およびユーザー追加シンタックスへいつでも手動切替できます（`Plain Text` を明示選択した場合は保存時も上書きされません）。*
- **Log Highlighting (`Log` / `.log`) / ログファイルのハイライト**:
  Highlights diverse timestamp formats (ISO 8601 / RFC 3339, slash dates, compact `YYYYMMDD` / `YYYYMMDD HH:MM:SS`, Apache/Nginx CLF, Syslog, standalone times), case-insensitive severity levels (`FATAL`/`CRITICAL`/`ERROR` in red, `WARN`/`WARNING` in amber, `INFO`/`NOTICE`/`OK` in blue/teal, `DEBUG`/`TRACE` in muted gray), exception names, URLs, IPv4:port, UUIDs, HTTP methods, and durations—both in plain-text logs and JSON-formatted log lines.  
  *ISO 8601・スラッシュ表記・`YYYYMMDD` 形式・Syslog などの各種日時と、`ERROR`/`WARN`/`INFO`/`DEBUG` などの深刻度、例外名・URL・IPv4・UUID・HTTP メソッド・経過時間（`ms` 等）をプレーンログ・JSON ログの両方で色分け表示します。*

---

Zee allows you to customize and extend color schemes (themes), syntax definitions, and menu language translations simply by placing TOML files in your configuration folder or installing them via the in-app **Plugin Manager**.  
*Zee では、設定フォルダに TOML ファイルを配置するか、アプリ内の「プラグイン管理（Plugin Manager）」からインストールすることで、テーマ、シンタックス定義、言語パックを自由にカスタマイズ・追加できます。*

### Configuration Paths / 配置フォルダ
- **macOS / Linux**: `~/.config/zee/`
- **Windows**: `%APPDATA%\zee\`

| Resource / 種別 | Directory / 配置先 | Auto-Override Rule / 上書き・優先順位ルール |
| :--- | :--- | :--- |
| **Themes / テーマ** | `themes/<id>.toml` | Matching `name` overrides built-in themes. New themes appear in Settings dropdown. |
| **Syntaxes / シンタックス** | `syntax/<id>.toml` | Placing e.g. `syntax/python.toml` (or matching `name = "Python"`) **automatically overrides the built-in syntax definition**. Custom definitions automatically apply to matching file extensions. |
| **Locales / 言語パック** | `locales/<id>.toml` | Matching code (e.g. `ja.toml`) overrides built-in UI text. New locale files (e.g. `eo.toml`, `custom-ja.toml`) appear directly in the **Language** menu. |

### Automatic Overrides / デフォルトの上書き仕様
- **Syntax Highlighting (e.g. Python)**:  
  If you place `~/.config/zee/syntax/python.toml` (with `[meta] name = "Python"`), Zee **automatically replaces the default built-in Python highlighting** with your custom rules upon launch. All `.py` files immediately use your customized highlighting without changing any settings.
  *`~/.config/zee/syntax/python.toml` を配置すると、内蔵の Python ハイライト定義が自動的に上書きされ、次回以降開く `.py` ファイルに即座に反映されます。*
- **Themes**:  
  Placing a theme with a new name (e.g. `name = "Nord Custom"`) allows you to select it from **Theme** in the menu or Settings (`⌘,` / `Ctrl+,`). Once selected, it is saved to `config.toml` and remains your default theme.
  *新しいテーマを作成し設定画面から選択すると、`config.toml` に保存され次回以降もデフォルトとして適用されます。*

For complete TOML schemas, token lists, color keys, and copy-pasteable examples, please refer to the [Plugin Development & Customization Guide](docs/plugin_development_guide.md#10-静的リソース拡張テーマシンタックス言語パック).  
*詳細なTOML定義スキーマ、利用可能なトークン一覧、カラー定義項目、設定例については [プラグイン・カスタマイズ開発ガイド (docs/plugin_development_guide.md)](docs/plugin_development_guide.md#10-静的リソース拡張テーマシンタックス言語パック) をご覧ください。*

---

## 6. Google Drive Integration / Google ドライブ連携

Zee allows you to browse, edit, and save Google Drive files seamlessly:  
*Google ドライブ上のファイルを直接開いて編集・保存できます:*

1. Open `File > Open from Google Drive…` (`Google ドライブから開く…`) or press `⌘G` / `Ctrl+G`.
2. **Initial Setup in Google Cloud Console / 初回設定手順 (Google Cloud Console)**:
   - **Step 1: Create Project / プロジェクト作成**:  
     Go to [Google Cloud Console](https://console.cloud.google.com/) and create a project (e.g. `zee-GoogleDrive`).  
     *Google Cloud Console を開き、新規プロジェクトを作成します。*
   - **Step 2: Enable Google Drive API / Google Drive APIの有効化【必須】**:  
     Go to `APIs & Services > Library` ([Direct Link](https://console.cloud.google.com/apis/library/drive.googleapis.com)), search for **Google Drive API**, and click **Enable (有効にする)**.  
     *※これを有効化しないと、認証後に「No files found (Failed to list files)」エラーになります。必ず有効化してください。*
   - **Step 3: OAuth Consent Screen & Test Users / OAuth同意画面とテストユーザー追加【最重要】**:  
     Go to `APIs & Services > OAuth consent screen` ([Direct Link](https://console.cloud.google.com/apis/credentials/consent)).  
     - Select User Type: **External (外部)** and click Create.  
     - Enter App Name (`zee`) and your email address in user support & developer contact, then save.  
     - **Add Test User / テストユーザーの追加**: Under **Test users (テストユーザー)**, click **`+ ADD USERS` (`+ ユーザーを追加`)**, enter your own Google account email (Gmail), and click **Save (保存)**.  
       *※テストユーザーに追加しないと、ブラウザで「アクセスをブロック: zee は Google の審査プロセスを完了していません」と表示され認証が拒否されます。*
   - **Step 4: Create Credentials / 認証情報の作成**:  
     Go to `APIs & Services > Credentials` ([Direct Link](https://console.cloud.google.com/apis/credentials)) -> `Create Credentials (認証情報を作成)` -> **OAuth client ID (OAuth クライアント ID)**.  
     - Application type: **Desktop app (デスクトップ アプリ)**.  
     - Name: `zee Desktop` -> Click **Create (作成)**.  
     - Download the credentials JSON (`client_secret_...json`) using the download icon.
   - **Step 5: Connect in Zee / Zeeでの接続**:  
     In Zee's Google Drive dialog, click **`Load from JSON file 📂` (`JSONファイルから読み込む 📂`)** and select your downloaded JSON file (or paste Client ID / Client Secret manually).  
     Click **`Save & Connect` (`保存して接続する`)**.
3. **Browser Authorization / ブラウザでの初回認証**:  
   - A browser tab opens. Sign in with the Google Account registered in Step 3.  
   - If Google shows a warning screen *"Google hasn't verified this app" (Google ではこのアプリを確認していません)*:  
     Click **Advanced (詳細)** at the bottom left -> Click **Go to zee (unsafe) / zee（安全ではないページ）に移動** -> Click **Continue (続行)** to grant permissions.  
   - The browser will display `✓ Connected to Google Drive`. Return to Zee.
4. **Browsing & Editing / ファイルの閲覧と編集**:  
   - Your Google Drive folders and files will appear immediately.  
   - Double-click or select and press Enter to open files into Zee editor tabs.  
   - Saving changes (`⌘S` / `Ctrl+S`) directly syncs back to Google Drive!

---

## 7. Internationalization (i18n) / 多言語設定

Zee natively supports **English** and **Japanese (日本語)** across all menus, dialogs, status messages, and context menus.  
Switch languages anytime via `Preferences` (`⌘,` / `Ctrl+,`) or by setting `language = "ja"` in `config.toml`.  
*すべてのメニュー、ダイアログ、通知メッセージが英語と日本語に対応しています。設定ダイアログからいつでも切り替え可能です。*

---

## 8. SSH & Remote Usage / SSHリモート接続での使用

When editing files over remote SSH terminal connections, add the following line to your remote `~/.bashrc` or `~/.zshrc` to prevent `Ctrl+S` from freezing terminal transmission:  
*SSH接続先で `Ctrl+S` による端末フリーズを防ぐため、リモートのシェル設定に以下を追加してください:*

```bash
stty -ixon
```

Zee fully supports the **OSC 52** clipboard protocol: text copied inside a remote CLI terminal session synchronizes directly to your local workstation's clipboard.  
*OSC 52 クリップボード転送に対応しており、SSHリモート先でコピーしたテキストが手元のマシンのクリップボードにそのまま同期されます。*

---

## 9. Troubleshooting / トラブルシューティング

- **Linux GUI fails to launch on headless servers / ヘッドレス環境でGUIが起動しない**:  
  Use the zero-dependency CLI binary `zee` on headless servers. The GPU-accelerated GUI (`Zee`) requires an active X11 or Wayland display server.  
  *GUI版（`Zee`）はX11またはWaylandが必要です。サーバー環境では依存関係ゼロのCLI版 `zee` をご利用ください。*
- **Terminal characters misplaced / ターミナル表示のズレ**:  
  Ensure your terminal supports UTF-8 and 24-bit TrueColor (`export COLORTERM=truecolor`).  
  *端末エミュレータがTrueColorとUTF-8に対応していることを確認してください。*
- **Reset Configuration / 設定のリセット**:  
  Delete `~/.config/zee/config.toml` to restore all default factory settings.  
  *`~/.config/zee/config.toml` を削除すると初期設定に戻ります。*
