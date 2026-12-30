# Privacy Policy for zee

**Effective Date:** December 31, 2026  
**Publisher:** kh813  
**Repository:** https://github.com/kh813/zee  
**Support / Privacy Inquiries:** https://github.com/kh813/zee/issues

This Privacy Policy explains how **zee** (both the Desktop GUI editions `Zee` / `Zee.exe` / `Zee.app` and the CLI/TUI edition `zee`) handles data, external network communications, credentials, local storage, retention, deletion, and user controls.

---

## Summary

- **No developer telemetry or analytics:** zee does **not** collect or transmit telemetry, usage analytics, crash reports, advertising identifiers, or editor file contents to any server operated by the publisher (`kh813`).
- **Local-first design:** Text editing, search, syntax highlighting, and file management happen locally on your device.
- **Optional external processing:** External network requests occur only for (1) optional Google Drive integration when explicitly configured and authorized by you, (2) update checks and user-approved self-updates against GitHub Releases (enabled by default, configurable), and (3) on-demand plugin/theme/syntax/locale registry lookups initiated by you.

---

## 1. External Processing, Data Transmitted, and Applicable Processors

zee does not operate any backend infrastructure of its own. All external processing occurs directly between your device and the third-party service providers ("processors") listed below.

### 1.1 Google Drive Integration (Optional / Opt-In)

- **When it runs:** Only if you explicitly configure Google Cloud OAuth 2.0 credentials and sign in via the Google Drive dialog. If you do not connect Google Drive, zee makes **zero** requests to Google.
- **Applicable Processor:** **Google LLC** (`accounts.google.com`, `oauth2.googleapis.com`, `www.googleapis.com`). Processing by Google is governed by the [Google Privacy Policy](https://policies.google.com/privacy).
- **Data Transmitted and Received:**
  - **Authentication (OAuth 2.0 loopback on `127.0.0.1`):** Your configured OAuth client ID and client secret, authorization code, and OAuth access/refresh tokens exchanged with `https://oauth2.googleapis.com/token`.
  - **Account Identifier:** Your Google account email address retrieved from `https://www.googleapis.com/oauth2/v2/userinfo` (`userinfo.email` scope) solely to display which account is connected in the UI.
  - **Drive Files & Metadata (`https://www.googleapis.com/auth/drive` scope):** Folder/file listing requests and search queries, file metadata (file ID, name, MIME type, size, modified timestamp), file contents downloaded when you open a file from Google Drive, and updated file contents uploaded when you save a cached Google Drive file.

### 1.2 Update Checks and Self-Update (Enabled by Default; Configurable)

- **When it runs:**
  - **Background check:** When `check_for_updates = true` (the default), zee checks for a newer release 3 minutes after launch and periodically thereafter (every 4 hours while running, subject to local cache throttling).
  - **Manual check:** When you select `Help > Check for Updates...`.
  - **Download:** Release archives are downloaded only when you explicitly confirm an update.
- **Applicable Processor:** **GitHub, Inc.** (`api.github.com`, `github.com`, and GitHub release download/CDN hosts). Processing by GitHub is governed by the [GitHub Privacy Statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement).
- **Data Transmitted:**
  - Standard HTTPS connection metadata (such as your IP address) and the HTTP header `User-Agent: zee-updater/<version>` containing the installed zee version.
  - If you have set the `GITHUB_TOKEN` or `GH_TOKEN` environment variable in your shell/OS, zee includes it in the `Authorization: Bearer <token>` header when calling `api.github.com` to avoid GitHub API rate limits. zee never stores, logs, or sends this token anywhere else.
  - No editor contents, file paths, or personal account data are transmitted.

### 1.3 Plugin, Theme, Syntax, and Locale Registries (On-Demand / User-Initiated)

- **When it runs:** Only when you explicitly open the Plugin Manager to browse or install extensions/themes/syntax definitions/locales from remote registries. zee does not contact registries automatically on startup.
- **Applicable Processors:**
  - **GitHub, Inc.** (`raw.githubusercontent.com` / `github.com`) for the default registry (`https://github.com/kh813/zee-plugins`).
  - Any custom third-party registry hosts that you explicitly configure in `plugin_registries` inside `config.toml`.
- **Data Transmitted:** Standard HTTPS GET connection metadata (such as IP address) and the HTTP header `User-Agent: zee-editor`. No credentials or local files are sent.
- **Third-Party Plugins:** Plugins installed by you execute locally within zee's embedded Lua runtime. Review any third-party plugins or custom registries before installing them.

### 1.4 External Links Opened in Your Default Browser (User-Initiated)

When you click links inside zee (such as Google OAuth sign-in, Google Cloud Console setup links, or GitHub release pages), zee asks your operating system to open that URL in your default web browser.

---

## 2. Credential Handling

- **Google Cloud OAuth Client Credentials (`client_id` / `client_secret`):**
  - Can be supplied via environment variables (`ZEE_GDRIVE_CLIENT_ID`, `ZEE_GDRIVE_CLIENT_SECRET`) without writing them to disk, or saved via the in-app Google Drive settings into your local `config.toml` file.
  - Stored locally only; transmitted exclusively to Google's OAuth endpoints during token exchange/refresh.
- **Google Drive OAuth Tokens (`gdrive_token.json`):**
  - Access token, refresh token, token expiration timestamp, and connected email address are stored locally in `gdrive_token.json` inside the zee configuration directory.
  - Tokens are never sent to the publisher or any party other than Google APIs (`oauth2.googleapis.com` / `www.googleapis.com`).
- **GitHub Environment Tokens (`GITHUB_TOKEN` / `GH_TOKEN`):**
  - Read strictly from process environment variables in memory for GitHub Releases API requests; never persisted to disk by zee.
- **Configuration Backup Export Notice:**
  - `gdrive_token.json` and `gdrive_cache/` are **excluded** from configuration backup exports (`zee-config.zip` / `zee-backup.zip`).
  - However, `config.toml` **is** included in backup exports; if you saved Google OAuth client credentials in `config.toml`, treat exported backup archives as sensitive files.

---

## 3. Local Storage, Retention, and Deletion

### 3.1 Publisher Retention

The publisher (`kh813`) does not collect, receive, or retain any user data on external servers.

### 3.2 Third-Party Processor Retention

Data processed by **Google LLC** (Google Drive files, OAuth grants) or **GitHub, Inc.** (HTTP access logs for release/registry requests) is retained and deleted according to each provider's respective privacy policy and your account settings with them.

### 3.3 Local Files Stored on Your Device

zee stores local configuration and state inside its configuration directory:

- **Windows:** `%APPDATA%\zee\`
- **macOS / Linux:** `~/.config/zee/`
- **Custom override:** The directory set by the `ZEE_CONFIG_DIR` environment variable

Files stored locally may include:

| File / Directory | Purpose | Retention |
| :--- | :--- | :--- |
| `config.toml` | Editor preferences, keybindings, optional Google OAuth client ID/secret | Retained until edited or deleted by you |
| `gdrive_token.json` | Google Drive OAuth tokens and connected email address | Retained until you click **Sign Out** or delete the file |
| `gdrive_cache/` (`metadata.json` and cached files) | Local working copies of opened Google Drive files for low-latency editing and background sync | Retained until deleted by you |
| `recent_files.json` | List of recently opened local file paths | Retained until cleared or deleted by you |
| `gui_session.json` | Window/tab restoration state (may include open file paths and unsaved scratch content when `startup_window = "previous"`) | Overwritten on exit; automatically cleared when `startup_window = "new"` and `startup_folder = "home"` |
| `update_session.json` | Temporary buffer/UI state preserved across an in-app self-update restart | Automatically deleted immediately after restart |
| `last_update_check.json` | Timestamp and latest version string from the last update check | Overwritten on subsequent update checks |
| `plugins/`, `themes/`, `syntax/`, `locales/` | User-installed or custom extensions and resources | Retained until uninstalled or deleted by you |

### 3.4 How to Delete Your Data

- **Disconnect Google Drive and delete tokens:** Open the Google Drive dialog in zee and click **Sign Out** (this deletes `gdrive_token.json` immediately). You can also revoke zee's OAuth access at any time in your Google Account settings: https://myaccount.google.com/permissions.
- **Delete cached Google Drive files:** Remove the `gdrive_cache` subfolder inside the zee configuration directory.
- **Remove all local zee data:** Delete the entire configuration directory:
  - **Windows (PowerShell):** `Remove-Item -Recurse -Force "$env:APPDATA\zee"`
  - **macOS / Linux:** `rm -rf ~/.config/zee`

---

## 4. Available User Controls

You have full control over external network activity and local data storage:

- **Disable Automatic Update Checks (Fully Offline Operation):**
  Set the following in `config.toml` to prevent zee from contacting GitHub in the background:
  ```toml
  check_for_updates = false
  ```
  With `check_for_updates = false`, and without using Google Drive or remote plugin installation, zee makes **no outbound network connections**.
- **Control Pre-Release Channel:** Keep `include_prerelease = false` (default) to check only stable releases.
- **Disable Session Persistence:** Set `startup_window = "new"` and `startup_folder = "home"` in Settings (`Ctrl+,` / `Cmd+,`) or `config.toml` so zee does not persist open file paths or unsaved scratch buffers in `gui_session.json` across restarts.
- **Control Google Drive Integration:** Google Drive is strictly opt-in. You bring your own OAuth credentials (optionally via environment variables rather than `config.toml`), can sign out at any time, can revoke access from Google Account permissions, and can delete `gdrive_cache/` locally.
- **Control Plugin Registries:** Edit or clear `plugin_registries` in `config.toml`, or install plugins manually offline into the local `plugins/` folder.
- **Isolate Local Storage:** Set `ZEE_CONFIG_DIR` to store all local configuration, caches, and tokens in a custom directory.

---

## 5. Changes to This Policy and Contact

This privacy policy may be updated as zee evolves. All changes are publicly tracked in the Git history of `PRIVACY.md` in the [zee repository](https://github.com/kh813/zee).

If you have questions or privacy concerns regarding zee, please open an issue at https://github.com/kh813/zee/issues.

---

## 日本語サマリー (Japanese Summary)

- **テレメトリ・解析なし:** `zee` は開発者（`kh813`）が運営するサーバーへ利用統計・クラッシュレポート・編集内容などのデータを一切送信しません。
- **外部通信が発生する機能（すべて処理者・データ・制御方法を明記）:**
  1. **Google Drive 連携（任意・オプトイン）:** ユーザーが明示的に OAuth 2.0 認証を行った場合のみ **Google LLC** と通信します（認証情報・接続メールアドレス・Drive ファイルの一覧/内容の読み書き）。アプリ内のサインアウトまたは Google アカウント設定からいつでも連携解除・トークン削除が可能です。
  2. **アップデート確認・セルフアップデート（既定で有効・無効化可能）:** **GitHub, Inc.**（GitHub Releases）へバージョン確認とユーザー承認時のダウンロードを行います。`config.toml` に `check_for_updates = false` を設定することで完全に無効化できます。
  3. **プラグイン・テーマ・シンタックス・言語パックの取得（ユーザー操作時のみ）:** プラグインマネージャーから取得した場合のみ **GitHub, Inc.**（既定レジストリ）または `plugin_registries` に指定した任意のホストへ接続します。
- **ローカルデータの削除:** 設定フォルダ（Windows: `%APPDATA%\zee\`、macOS/Linux: `~/.config/zee/`）を削除することで、トークン・キャッシュ・履歴・設定を端末から完全に削除できます。
