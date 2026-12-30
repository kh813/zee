# zee (ZEpto Editor)

[![CI](https://github.com/kh813/zee/actions/workflows/ci.yml/badge.svg)](https://github.com/kh813/zee/actions/workflows/ci.yml)
[![Release](https://github.com/kh813/zee/actions/workflows/release.yml/badge.svg)](https://github.com/kh813/zee/releases)
[![Website](https://img.shields.io/badge/Website-kh813.github.io%2Fzee--web-7aa2f7.svg)](https://kh813.github.io/zee-web/)
[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/OS-macOS%20%7C%20Windows%20%7C%20Linux-brightgreen.svg)](https://github.com/kh813/zee/releases)

**zee** is a lightweight, modern, and lightning-fast text editor built in Rust.  
**zee** は、Rust で構築された軽量・現代的で超高速なテキストエディタです。

🌐 **Project Website / 紹介ページ**: [https://kh813.github.io/zee-web/](https://kh813.github.io/zee-web/)

---

## 💻 Supported Operating Systems / サポートOS

| Operating System / OS | GUI Edition / デスクトップ版 | CLI Edition / ターミナル版 | Architectures / アーキテクチャ | Status / 状態 |
| :--- | :--- | :--- | :--- | :--- |
| **macOS** | **Zee.app** (Metal GPU) | **zee** | Apple Silicon (M1/M2/M3/M4) | ✅ Fully Supported |
| **Windows** | **Zee.exe** (DirectX GPU) | **zee.exe** *(On-demand / Self-build)* | 64-bit (x86-64) & ARM64 | ✅ Fully Supported |
| **Linux** | **Zee** (Vulkan GPU) | **zee** (Zero-dep) | x86-64 & ARM64 (aarch64) | ✅ Fully Supported |

---

## 🌐 Multi-OS & Dual GUI / CLI Architecture / マルチOS・GUI/CLI両対応

**zee** is engineered from the ground up to deliver a unified, seamless editing experience across **macOS, Windows, and Linux**, fully supporting both native desktop GUIs and terminal CLIs.

**zee** は、**macOS / Windows / Linux** のマルチOSに対応し、**GUI（デスクトップアプリ）とCLI（ターミナル）の双方をフルサポート**したテキストエディタです。

### 🎯 Unified Experience / 一貫したユーザー体験
Whether launching the GUI app on a Mac/Windows workstation or editing over SSH on a headless Linux server, you get the **exact same menus, keyboard shortcuts, dialogs, themes, and intuitive editing feel**—eliminating the need to switch muscle memory between environments.

「WindowsやMacでのリッチなGUI版」と「主にLinux環境やSSHリモート接続で活躍するCLI版」の間で、ショートカット、メニュー構成、ダイアログ、操作感に至るまで**全く同じユーザー体験**を提供することを目指して設計されています。

### 🐧 Linux: Separate Desktop GUI (`Zee`) & Zero-Dependency CLI (`zee`) / Linux向けGUI・CLI分離設計
- **`Zee` (Desktop GUI Binary / デスクトップGUI版)**:
  - Hardware-accelerated native GUI (Vulkan / Wayland / X11) packaged with `Zee.desktop` and icon.
  - *Vulkan / Wayland / X11対応のネイティブデスクトップGUIバイナリ（`Zee.desktop`・アイコン同梱）。*
- **`zee` (Pure Zero-Dependency CLI / 超軽量CLI専用バイナリ)**:
  - Stripped of all GPU and graphical library dependencies (Wayland/X11/Vulkan).
  - Guaranteed to run instantly on minimal Linux servers, headless cloud VPS instances, and Docker containers without any shared library errors.
  - *GUIライブラリ（Vulkan/Wayland等）を一切リンクしない超軽量バイナリ。グラフィック環境のない最小構成LinuxサーバーやDockerでも確実に動作します。*

---

## ✨ Highlights & Features / 主な機能と特徴

- **Dual GUI & CLI Parity / GUIとCLIの完全同期**:
  - Native hardware-accelerated desktop GUI (`Zee.app` / `Zee.exe` / `Zee`) and terminal CLI (`zee`) share 100% feature and shortcut parity.
  - *GUI版とターミナルCLI版でショートカットや操作体系が100%一致。*
- **Side Panel: Files, Outline & Git / サイドパネル（ファイルツリー・アウトライン・Git）**:
  - Configurable as **Hidden / Left / Right** in Preferences (`⌘,` / `Ctrl+,`) or toggled anytime with `⌘B` / `Ctrl+B`.
  - Collapsible file explorer and code symbol outline navigation (Markdown, Rust, Python, Go, JSON, YAML, Shell, HTML, CSS) with full file management and dotfiles toggle (`👁` / `h`).
  - Installing the `git-easy` plugin adds an integrated **Git** tab to the side panel (one-click `git init` for uninitialized folders, snapshot/draft/merge/restore/status controls, and asynchronous commit history with click-to-view commit details).
  - *設定画面で「非表示 / 左側 / 右側」を選択可能。ファイル管理・多言語アウトラインに加え、`git-easy` 導入時はサイドパネルに `Git` タブが統合され、`git init`・スナップショット・ドラフト操作・非同期コミット履歴＆詳細表示を完結できます。*
- **Fuzzy Finder & Project Search / クイックオープン & プロジェクト全体検索**:
  - `Ctrl+P` / `Cmd+P`: Fast workspace fuzzy file finder.
  - `Ctrl+Shift+F` / `Cmd+Shift+F`: Instant workspace-wide search (grep) across all project files with direct jump to matching line and column.
  - *`Ctrl+P` によるワークスペース全ファイルの高速あいまい検索と、`Ctrl+Shift+F` によるプロジェクト全域のキーワード一括検索・該当行ジャンプ。*
- **Smart Auto-Indentation & Tab ⇄ Space Conversion / 自動インデント & タブスペース相互変換**:
  - Automatically maintains indentation on Enter, including smart block expansion for `{`, `(`, `[`, and `:`.
  - Convert indentation between tabs and spaces with a single click (`Edit > Convert Tabs to Spaces / Convert Spaces to Tabs`).
  - *Enter時の自動インデント継続および波括弧などの展開。タブとスペースの相互変換コマンドを標準搭載。*
- **Keybinding Customization / キーバインドの自由カスタマイズ**:
  - Customize and override any keyboard shortcuts via `[keybindings]` in `config.toml` (e.g. `"ctrl-p" = "fuzzy_finder"`).
  - *`config.toml` の `[keybindings]` セクションから、好みのショートカットキーへ自由にカスタマイズ・上書き可能。*
- **Starter File Templates / 新規作成テンプレート**:
  - Scaffold new files via `File > New from Template` (Rust, Python, Go, HTML5, Markdown, Shell).
  - Macro interpolation (`{filename}`, `{date}`, `{year}`, `{author}`, `{cursor}`).
  - *テンプレートから一瞬で雛形ファイルを作成。*
- **Mouse Rectangular / Column Selection / 矩形選択 & 列編集**:
  - Hold `Alt` (`Option` on macOS) + drag to select rectangular code blocks for simultaneous column editing.
  - *Alt/Optionキーを押しながらドラッグで矩形選択・一括編集が可能。*
- **Safe Binary File Guard / バイナリファイル保護**:
  - Automatically refuses to open binary files (`.exe`, `.dll`, `.so`, `.dylib`, `.wasm`, images, archives, PDFs, Office binaries, and extensionless ELF/Mach-O executables) and displays an alert instead of garbled bytes, while preserving UTF-16 text files.
  - *`.exe`・`.dll`・`.so`・`.dylib` などの既知バイナリや拡張子なしの実行ファイル（ELF/Mach-O等）は読み込まずにアラートを表示します（UTF-16 テキストは正常に開けます）。*
- **Direct CLI Line Jumps / コマンドラインからの行指定起動**:
  - Open files directly at specific line numbers: `zee file.rs:42` or `zee +42 file.rs`.
  - *ファイル名に行番号を添えて即座に対象行を開く。*
- **Extensible Plugins & Built-in Syntax Highlighting (34 Languages) / プラグイン・内蔵シンタックスハイライト（34言語対応）**:
  - Built-in syntax highlighting for **34 languages**: Batch (`.bat`/`.cmd`), C, C++, C#, CSS/SCSS/Less, Diff/Patch, Dockerfile, Elixir, Go, HTML, INI/Config (`.ini`/`.cfg`/`.conf`/`.env`), Java, JavaScript, JSON, LaTeX, Log (`.log` — timestamps including `YYYYMMDD` & severity levels `ERROR`/`WARN`/`INFO`/`DEBUG`), Lua, Makefile, Markdown, Perl, PHP, Plain Text, PostScript, PowerShell, Python, Ruby, Rust, Shell, SQL, Swift, TOML, TypeScript, XML, YAML. (See [MANUAL.md](MANUAL.md#built-in-syntax-highlighting--内蔵シンタックスハイライト対応言語一覧) for full extension list.)
  - Embedded Lua 5.4 runtime for custom text transformers and outlines with an in-app Plugin Manager that **hot-reloads plugins and menus across all windows without restarting Zee**.
  - Fully customizable color schemes (themes), syntax highlighting (regex-based), and translations (locales) via simple TOML files.
  - Built-in syntax highlighting (e.g. Python, Rust) can be automatically overridden simply by dropping a custom `python.toml` into `~/.config/zee/syntax/`.
  - *34言語のシンタックスハイライトを標準内蔵（オフライン環境でも即利用可能）。Luaプラグインによる拡張はアプリ再起動なしで全ウィンドウ・メニューに即時反映され、テーマ・シンタックス・UI言語パックもTOMLファイルで自由にカスタマイズ・追加・上書き可能（[開発・カスタマイズガイド](docs/plugin_development_guide.md#10-静的リソース拡張テーマシンタックス言語パック)）。*
- **Optional Vi Mode / Viモード (Vim互換)**:
  - Modal editing (`Normal`, `Insert`, `Visual`, `VisualBlock`) with Ex command line (`:w`, `:q`, `:wq`, `:%s`).
  - Full Japanese IME transparency: automatically normalizes full-width keys (`っ` for `dd`, `い` for `i`).
  - *モーダル編集対応。日本語IMEがONのままでも入力が壊れない自動正規化を完備。*
- **Google Drive Integration / Google ドライブ連携**:
  - Browse, open, edit, and save Google Drive files seamlessly with OAuth 2.0 integration and credentials JSON import.
  - *Googleドライブ上のファイルを直接開いて同期・保存可能。認証JSONのインポートに対応。*
- **In-App Self-Update / セルフアップデート**:
  - One-click update check (`Help` → `Check for Updates...`) with automatic open tabs and session restoration, graceful Unsaved Changes / Save As handling, and a persistent "Restart Now" banner if you defer restarting.
  - New untitled files default to UTF-8 and the OS standard line ending (CRLF on Windows, LF on macOS/Linux), with automatic default extension completion (`.txt` or active syntax extension) on first Save As.
  - *ワンクリックで更新チェック・自動適用し、未保存確認や保存キャンセル時も安全に復帰しつつ作業中のタブやカーソル位置を自動復元。新規ファイルの初回保存時は拡張子（`.txt` 等）を自動補完します。*

---

## 📦 Installation & Download / インストールとダウンロード

### 🍺 Homebrew (macOS / Linux)
Install the macOS Desktop GUI app (`Zee.app` & `zeeg`) or Terminal CLI (`zee` & `zee-cli`) via Homebrew:  
Homebrew を使用して、macOS デスクトップ GUI 版（`Zee.app` / `zeeg`）とターミナル CLI 版（`zee` / `zee-cli`）をそれぞれ（または両方同時に）インストールできます:

```bash
# Desktop GUI Edition (macOS: installs /Applications/Zee.app and `zeeg` command)
# デスクトップ GUI 版（Zee.app と zeeg コマンドをインストール）
brew install kh813/tap/zee

# Terminal CLI Edition (macOS & Linux: installs `zee` and `zee-cli` commands)
# ターミナル CLI 版（zee および zee-cli コマンドをインストール）
brew install kh813/tap/zee-cli
```

### 🪟 WinGet (Windows 10 / 11)
Install the standalone Windows app with a single command via Windows Package Manager:  
Windows 10 / 11 の標準パッケージマネージャー (winget) でワンライナーインストールできます:

```powershell
winget install kh813.zee
```

---

### 📥 Standalone Binaries / ビルド済みバイナリ
Pre-compiled standalone packages and installers are also available on the [Releases page](https://github.com/kh813/zee/releases).  
ビルド済みバイナリは [GitHub Releases](https://github.com/kh813/zee/releases) からも直接ダウンロードできます。

| Package / パッケージ | Platform / OS | Edition / 内容 | Description / 説明 |
| :--- | :--- | :--- | :--- |
| `zee-<ver>-macos-arm64.zip` | macOS (Apple Silicon) | Native GUI (`Zee.app`) | Drag & drop to `/Applications` (Finder / Spotlight対応) |
| `zee-cli-<ver>-macos-arm64.zip` | macOS (Apple Silicon) | Terminal CLI (`zee`) | Standalone terminal binary (ターミナルCLI単体) |
| `zee-<ver>-windows-x64.zip` | Windows (x86-64) | Native GUI (`Zee.exe`) | Standalone desktop executable (デスクトップアプリ単体) |
| `zee-<ver>-linux-x64.zip` | Linux (x86-64) | Native GUI (`Zee`) | Hardware-accelerated GUI with `Zee.desktop` & icon (デスクトップGUI版) |
| `zee-cli-<ver>-linux-x64.zip` | Linux (x86-64) | Full CLI (`zee`) | Compact full-featured zero-dependency terminal binary (サーバー・SSH向けCLI版) |

### macOS Gatekeeper Note / macOSでの初回起動時の注意
On macOS, downloaded apps outside the App Store may show a warning: *"Zee.app cannot be opened because the developer cannot be verified"*.  
macOSで「開発元を確認できないため開けません」と表示される場合は、以下のいずれかで許可してください:
1. Right-click `Zee.app` in Finder → Select **Open** → Click **Open** in the prompt. (Finderで右クリックして「開く」を選択)
2. Run in Terminal:  
   ```bash
   xattr -cr /Applications/Zee.app
   ```

---

## 🚀 Basic Usage / 基本的な使い方

### 1. Launching GUI / GUI版の起動
- **macOS**: Launch `Zee.app` from Applications or Spotlight.
- **Windows**: Launch `Zee.exe` or open from Start menu.
- **Linux**: Launch `Zee` from your application launcher (`Zee.desktop`) or terminal:
  ```bash
  # Launch hardware-accelerated GUI (Vulkan GPU)
  Zee file.txt
  ```

### 2. Launching Terminal CLI / CLI（ターミナル）版の起動
```bash
# Open file in terminal (CLI)
zee file.txt

# Open directly at specific line/column:
zee src/main.rs:42
zee +100 src/main.rs
```

---

## 🛠️ Build from Source / ソースからのビルド

**Prerequisites / 必要環境**: Rust toolchain (1.80+), C build tools (`make` / `gcc` / `clang`).

### macOS & Linux (Make)
```bash
git clone https://github.com/kh813/zee.git
cd zee

# Build both GUI and CLI binaries into dist/ (現在のOS向けにすべてビルド)
make

# Or build individually / 個別ビルド:
make cli      # CLI binary: dist/zee
make gui      # GUI: dist/Zee.app (macOS) or dist/Zee (Linux)

# Install to ~/.local/bin and ~/Applications (macOS)
make install
```

### Windows (PowerShell)
```powershell
git clone https://github.com/kh813/zee.git
cd zee

.\make.ps1         # Builds Windows GUI into dist/Zee.exe
.\make.ps1 cli     # Builds Windows CLI into dist/cli/zee.exe
.\make.ps1 test    # Runs workspace tests
```

---

## ⚙️ Configuration / 設定

Settings are saved in `~/.config/zee/config.toml` (or `%APPDATA%\zee\config.toml` on Windows) and automatically shared between GUI and CLI:  
設定ファイルは GUI版 と CLI版 で自動的に共有されます:

```toml
language = "auto"             # "auto" (default), "ja", "en", etc. (言語: 自動検出、日本語、英語など)
theme = "tokyo-night"         # "tokyo-night", "catppuccin-latte", "dracula", "nord", etc.
line_numbers = true           # 行番号表示
word_wrap = true              # 右端折り返し
vi_mode = false               # Vi/Vim モード
tab_size = 4                  # タブ幅
expand_tab = false            # タブをスペースに展開
trim_trailing_whitespace = false  # 保存時に行末空白を削除（Markdown は自動スキップ）
ensure_final_newline = false      # 保存時に末尾改行を付与（Markdown は自動スキップ）
sidebar = false               # 起動時にサイドバーを開く
sidebar_position = "right"    # サイドバー位置 ("right" または "left")
startup_window = "new"        # 起動時のウィンドウ ("new" = 新規ファイル / "previous" = 前回のファイル)
startup_folder = "previous"   # 起動時のフォルダ ("previous" = 前回のフォルダ / "home" = ホームディレクトリ)
font_size = 12.0              # GUI フォントサイズ
line_height = 19.0            # GUI 行の高さ
ui_font_size = 13.0           # GUI UIフォントサイズ

[keybindings]
# "ctrl-p" = "fuzzy_finder"
# "ctrl-shift-f" = "project_search"
# "ctrl-s" = "save"
```

---

## 📖 User Manual & Documentation / ユーザーマニュアル

For a complete reference of keyboard shortcuts, Vi commands, menus, and configuration options, please refer to the [User Manual](MANUAL.md).  
キーボードショートカット一覧、Viコマンド、詳細な設定については [User Manual (MANUAL.md)](MANUAL.md) をご覧ください。

For details on external network connections, credentials, local storage, and user controls, see the [Privacy Policy](PRIVACY.md).  
外部通信・認証情報の取り扱い・ローカル保存データおよびユーザーによる制御については [Privacy Policy (PRIVACY.md)](PRIVACY.md) をご覧ください。

---

## 📄 License / ライセンス

- **Source Code / ソースコード**: Licensed under the [Apache License, Version 2.0](LICENSE).
- **Logos & Brand Assets / ロゴ・ブランド資産**: Copyright © 2026 kh813. All rights reserved. (Not covered by Apache 2.0 without explicit permission).
- **Third-Party Acknowledgements**: Built with the [GPUI](https://github.com/zed-industries/zed) framework (Apache-2.0).
