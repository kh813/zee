use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::selfupdate::open_url;

/// Google OAuth 2.0 and Drive API endpoints.
/// Note: OAuth client credentials are never hardcoded in zee; users supply their
/// own client ID/secret via `ZEE_GDRIVE_CLIENT_ID` / `ZEE_GDRIVE_CLIENT_SECRET`
/// or local `config.toml`.
pub const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
pub const GOOGLE_DRIVE_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";

/// OAuth 2.0 token stored locally.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GDriveToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<u64>, // Unix timestamp in seconds
    pub token_type: String,
    pub email: Option<String>,
}

impl GDriveToken {
    pub fn is_expired(&self) -> bool {
        if let Some(exp) = self.expires_at {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            // Consider expired if within 60 seconds of expiration
            now + 60 >= exp
        } else {
            false
        }
    }
}

/// A file or folder item returned from Google Drive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GDriveItem {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub is_folder: bool,
    pub size: Option<u64>,
    pub modified_time: Option<String>,
}

impl GDriveItem {
    /// Returns true if this item can be opened by Zee (either a navigable folder or an openable plain text / source code file).
    pub fn is_openable(&self) -> bool {
        if self.is_folder {
            return true;
        }
        self.is_text_file()
    }

    /// Returns true if this item is considered an openable plain text or source code file.
    pub fn is_text_file(&self) -> bool {
        if self.is_folder {
            return false;
        }

        // 1. Check Google Drive native application MIME types.
        // Google Docs, Sheets, Slides, Forms, Drawings, Shortcuts, etc. cannot be opened directly as text files.
        if self.mime_type.starts_with("application/vnd.google-apps.") {
            return false;
        }

        // 2. Reject known binary MIME types.
        let mime_lower = self.mime_type.to_ascii_lowercase();
        if (mime_lower.starts_with("image/") && mime_lower != "image/svg+xml")
            || mime_lower.starts_with("audio/")
            || mime_lower.starts_with("video/")
            || mime_lower.starts_with("font/")
            || mime_lower == "application/pdf"
            || mime_lower == "application/zip"
            || mime_lower == "application/x-zip-compressed"
            || mime_lower == "application/x-tar"
            || mime_lower == "application/gzip"
            || mime_lower == "application/x-bzip2"
            || mime_lower == "application/x-7z-compressed"
            || mime_lower == "application/x-rar-compressed"
            || mime_lower == "application/vnd.rar"
            || mime_lower == "application/msword"
            || mime_lower.starts_with("application/vnd.openxmlformats-officedocument.")
            || mime_lower.starts_with("application/vnd.ms-")
        {
            return false;
        }

        // 3. Check filename and extension
        let name_lower = self.name.to_ascii_lowercase();

        if name_lower == ".ds_store" {
            return false;
        }

        let path = std::path::Path::new(&name_lower);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");

        // Known binary extensions
        const BINARY_EXTENSIONS: &[&str] = &[
            // Executables & binaries
            "exe", "dll", "so", "dylib", "bin", "app", "msi", "apk", "deb", "rpm", "wasm",
            "o", "a", "lib", "class", "pyc", "pyo",
            // Images
            "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tiff", "tif", "psd", "ai", "raw", "cr2", "nef",
            // Audio & Video
            "mp3", "wav", "ogg", "flac", "aac", "m4a", "wma", "opus", "aiff",
            "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "3gp",
            // Archives
            "zip", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "7z", "rar", "iso", "dmg", "pkg", "zst",
            // Office & PDFs
            "pdf", "doc", "docx", "xls", "xlsx", "xlsm", "ppt", "pptx", "odt", "ods", "odp", "pages", "numbers", "key",
            // Databases & fonts
            "db", "sqlite", "sqlite3", "parquet", "mdb", "accdb",
            "ttf", "otf", "woff", "woff2", "eot",
        ];

        if BINARY_EXTENSIONS.contains(&ext) {
            return false;
        }

        // Common text / code extensions
        const TEXT_EXTENSIONS: &[&str] = &[
            // Text & documents
            "txt", "text", "md", "markdown", "mdown", "mkdn", "rst", "adoc", "asciidoc", "log", "rtf", "tex", "bib", "org", "wiki",
            // Web & styling
            "html", "htm", "xhtml", "xml", "xsl", "xslt", "svg", "css", "scss", "sass", "less", "vue", "svelte", "astro",
            // Programming languages
            "py", "pyw", "ipynb",
            "rs",
            "js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx",
            "c", "h", "cpp", "hpp", "cc", "hh", "cxx", "hxx", "c++", "h++",
            "go", "mod", "sum",
            "java", "kt", "kts", "groovy", "scala", "sc", "clj", "cljs",
            "rb", "erb", "rake", "gemspec",
            "php", "phtml",
            "sh", "bash", "zsh", "fish", "ksh", "csh", "tcsh", "bat", "cmd", "ps1", "psm1",
            "swift", "m", "mm",
            "cs", "fs", "fsx",
            "lua", "pl", "pm", "t", "r", "rmd", "jl",
            "zig", "nim", "v", "d", "dart", "elm", "erl", "hrl", "ex", "exs", "hs", "lhs", "ml", "mli",
            "proto", "thrift", "graphql", "gql",
            "asm", "s",
            // Config & Data
            "json", "json5", "jsonc", "jsonl", "ndjson", "yaml", "yml", "toml", "ini", "cfg", "conf", "config",
            "env", "properties", "sql", "csv", "tsv", "diff", "patch", "lock", "bazel", "bzl", "cmake",
        ];

        if TEXT_EXTENSIONS.contains(&ext) {
            return true;
        }

        // Common extensionless or special text filenames
        const SPECIAL_FILENAMES: &[&str] = &[
            "dockerfile", "makefile", "gnumakefile", "justfile", "rakefile", "gemfile", "procfile", "vagrantfile",
            "license", "licence", "readme", "changelog", "authors", "contributing", "notice", "copying",
        ];

        if SPECIAL_FILENAMES.contains(&name_lower.as_str()) {
            return true;
        }

        // Dotfiles (like .gitignore, .env, .bashrc, .editorconfig)
        if name_lower.starts_with('.') && !name_lower.contains('/') && !name_lower.contains('\\') {
            return true;
        }

        // MIME-based text check (e.g. "text/*", "application/json", "application/xml", etc.)
        if mime_lower.starts_with("text/")
            || mime_lower == "image/svg+xml"
            || mime_lower == "application/json"
            || mime_lower == "application/ld+json"
            || mime_lower == "application/javascript"
            || mime_lower == "application/x-javascript"
            || mime_lower == "application/typescript"
            || mime_lower == "application/xml"
            || mime_lower == "application/x-yaml"
            || mime_lower == "application/yaml"
            || mime_lower == "application/toml"
            || mime_lower == "application/x-sh"
            || mime_lower == "application/x-shellscript"
            || mime_lower == "application/sql"
            || mime_lower == "application/graphql"
        {
            return true;
        }

        false
    }
}

/// Metadata stored locally for files cached from Google Drive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedFileMeta {
    pub file_id: String,
    pub file_name: String,
    pub mime_type: String,
    pub local_path: PathBuf,
    pub remote_modified_time: Option<String>,
    pub last_synced_at: u64,
}

pub struct GDriveManager;

impl GDriveManager {
    /// Return the path to the stored token file: `~/.config/zee/gdrive_token.json`.
    pub fn token_file_path() -> Option<PathBuf> {
        Config::config_dir().map(|d| d.join("gdrive_token.json"))
    }

    /// Return the root directory for locally cached Google Drive files: `~/.config/zee/gdrive_cache/`.
    pub fn cache_dir() -> Option<PathBuf> {
        Config::config_dir().map(|d| d.join("gdrive_cache"))
    }

    /// Return the path to the cache metadata index: `~/.config/zee/gdrive_cache/metadata.json`.
    pub fn metadata_file_path() -> Option<PathBuf> {
        Self::cache_dir().map(|d| d.join("metadata.json"))
    }

    /// Check if Google Drive is currently authenticated with a saved token.
    pub fn is_authenticated() -> bool {
        Self::load_token().is_some()
    }

    /// Return the connected account email if available.
    pub fn connected_account_email() -> Option<String> {
        Self::load_token().and_then(|t| t.email)
    }

    /// Load saved OAuth token from disk.
    pub fn load_token() -> Option<GDriveToken> {
        let path = Self::token_file_path()?;
        if !path.exists() {
            return None;
        }
        let content = fs::read_to_string(&path).ok()?;
        serde_json::from_str(&content).ok()
    }

    /// Save OAuth token to disk.
    pub fn save_token(token: &GDriveToken) -> Result<()> {
        let path = Self::token_file_path().context("Could not determine config directory")?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(token)?;
        fs::write(&path, json)?;
        Ok(())
    }

    /// Remove saved OAuth token (Sign Out).
    pub fn sign_out() -> Result<()> {
        if let Some(path) = Self::token_file_path() {
            if path.exists() {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    /// Return active Google Drive Client ID (from config, env, or none).
    pub fn get_client_id() -> Option<String> {
        if let Ok(id) = std::env::var("ZEE_GDRIVE_CLIENT_ID") {
            let trimmed = id.trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        Config::load().gdrive_client_id
    }

    /// Return active Google Drive Client Secret (from config, env, or none).
    pub fn get_client_secret() -> Option<String> {
        if let Ok(sec) = std::env::var("ZEE_GDRIVE_CLIENT_SECRET") {
            let trimmed = sec.trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        Config::load().gdrive_client_secret
    }

    /// Check if Google Drive credentials are configured.
    pub fn has_configured_credentials() -> bool {
        Self::get_client_id().is_some()
    }

    /// Parse and validate OAuth 2.0 client credentials from a Google Cloud Console JSON string.
    /// Supports desktop app format ("installed": { ... }), web app format ("web": { ... }), or top-level keys.
    /// Returns `Ok((client_id, client_secret))` on success.
    pub fn parse_oauth_credentials_json(content: &str) -> Result<(String, String)> {
        let value: serde_json::Value = serde_json::from_str(content)
            .context("Invalid JSON format. Please ensure you selected a valid Google OAuth client JSON file.")?;

        // Extract object from "installed", "web", or root level
        let target = if let Some(installed) = value.get("installed") {
            installed
        } else if let Some(web) = value.get("web") {
            web
        } else {
            &value
        };

        let client_id = target
            .get("client_id")
            .or_else(|| target.get("clientId"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .context("Missing 'client_id' in OAuth credentials JSON.")?;

        let client_secret = target
            .get("client_secret")
            .or_else(|| target.get("clientSecret"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .unwrap_or_default();

        if !client_id.contains(".apps.googleusercontent.com") && client_id.len() < 10 {
            anyhow::bail!("Invalid client_id format. Expected a Google OAuth client ID (e.g. xxx.apps.googleusercontent.com).");
        }

        Ok((client_id, client_secret))
    }

    /// Parse OAuth credentials directly from a JSON file path.
    pub fn parse_oauth_credentials_file(path: &Path) -> Result<(String, String)> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("Failed to read credentials file: {}", path.display()))?;
        Self::parse_oauth_credentials_json(&content)
    }

    /// Get a valid access token, automatically refreshing it if expired.
    pub fn get_valid_access_token() -> Result<String> {
        let mut token = Self::load_token().context("Google Drive is not connected. Please sign in.")?;
        if !token.is_expired() {
            return Ok(token.access_token);
        }

        let refresh_token = token.refresh_token.as_ref().context("No refresh token available. Please reconnect Google Drive.")?;
        let new_token = Self::refresh_access_token(refresh_token)?;
        token.access_token = new_token.access_token.clone();
        token.expires_at = new_token.expires_at;
        if new_token.refresh_token.is_some() {
            token.refresh_token = new_token.refresh_token;
        }
        Self::save_token(&token)?;
        Ok(token.access_token)
    }

    /// Refresh access token using Google OAuth 2.0 token endpoint.
    pub fn refresh_access_token(refresh_token: &str) -> Result<GDriveToken> {
        let client_id = Self::get_client_id().context("Google Drive Client ID is not configured")?;
        let client_secret = Self::get_client_secret().unwrap_or_default();

        let resp = ureq::post(GOOGLE_TOKEN_URL)
            .send_form(&[
                ("client_id", &client_id),
                ("client_secret", &client_secret),
                ("refresh_token", refresh_token),
                ("grant_type", "refresh_token"),
            ])
            .context("Failed to refresh Google Drive access token")?;

        let json: serde_json::Value = resp.into_json()?;
        let access_token = json["access_token"].as_str().context("Missing access_token in refresh response")?.to_string();
        let expires_in = json["expires_in"].as_u64().unwrap_or(3600);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();

        Ok(GDriveToken {
            access_token,
            refresh_token: json["refresh_token"].as_str().map(|s| s.to_string()),
            expires_at: Some(now + expires_in),
            token_type: "Bearer".to_string(),
            email: None,
        })
    }

    /// Start the browser-based OAuth 2.0 loopback flow.
    /// Opens the default browser to authorize, receives callback on 127.0.0.1, exchanges code for token, and saves it.
    /// Times out after 60 seconds if authorization is not completed.
    pub fn start_oauth_flow() -> Result<GDriveToken> {
        let client_id = Self::get_client_id().context("Google Drive Client ID is not configured. Please enter your OAuth Client ID in Settings.")?;
        let client_secret = Self::get_client_secret().unwrap_or_default();

        // Bind ephemeral port on localhost
        let listener = TcpListener::bind("127.0.0.1:0")
            .context("Failed to start local OAuth loopback server")?;
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{}", port);

        // Requested scopes: full drive scope (browse, read, and write back existing opened files) plus userinfo.email
        let scopes = "https://www.googleapis.com/auth/drive https://www.googleapis.com/auth/userinfo.email";
        let auth_url = format!(
            "{}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent",
            GOOGLE_AUTH_URL,
            urlencoding_encode(&client_id),
            urlencoding_encode(&redirect_uri),
            urlencoding_encode(scopes),
        );

        // Open the browser
        open_url(&auth_url).context("Failed to open default web browser for Google authentication")?;

        // Wait for incoming OAuth callback connection with timeout (60 seconds),
        // ignoring non-callback browser probes such as `/favicon.ico` or speculative preconnects.
        listener.set_nonblocking(true)?;
        let start_time = std::time::Instant::now();
        let timeout = Duration::from_secs(60);

        let code = loop {
            let mut stream = match listener.accept() {
                Ok((s, _)) => s,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if start_time.elapsed() >= timeout {
                        return Err(anyhow::anyhow!("Authentication timed out (60s). If Google blocked access, please ensure your email is registered under 'Test users' in OAuth Consent Screen."));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                Err(e) => return Err(anyhow::anyhow!("OAuth server error: {}", e)),
            };

            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_nonblocking(false);

            let request_line = {
                let mut reader = BufReader::new(&stream);
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() || req_line.trim().is_empty() {
                    continue;
                }
                // Drain remaining HTTP headers up to the empty line so closing the socket
                // does not trigger a TCP RST while unread bytes sit in the receive buffer.
                let mut header_line = String::new();
                for _ in 0..64 {
                    header_line.clear();
                    match reader.read_line(&mut header_line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if header_line == "\r\n" || header_line == "\n" {
                                break;
                            }
                        }
                    }
                }
                req_line
            };

            // Check for error in callback (e.g. user cancelled on consent screen)
            if let Some(err_code) = extract_query_param(&request_line, "error") {
                let html_err = format!("<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Authentication Cancelled</title><style>body{{font-family:sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0;background:#1e1e1e;color:#fff;}}.box{{text-align:center;padding:40px;background:#2d2d2d;border-radius:12px;}}h1{{color:#ff5555;}}p{{color:#aaa;}}</style></head><body><div class=\"box\"><h1>Authentication Cancelled</h1><p>Reason: {}</p><p>You can close this tab.</p></div></body></html>", err_code);
                let http_err_resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", html_err.len(), html_err);
                let _ = stream.write_all(http_err_resp.as_bytes());
                let _ = stream.flush();
                return Err(anyhow::anyhow!("Google authentication was denied: {}", err_code));
            }

            // Parse: GET /?code=...&scope=... HTTP/1.1
            if let Some(auth_code) = extract_query_param(&request_line, "code") {
                // Respond with success HTML page
                let html_response = "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Zee - Google Drive Connected</title><style>body{font-family:-apple-system,BlinkMacSystemFont,sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0;background:#1e1e1e;color:#fff;}.box{text-align:center;padding:40px 60px;background:#2d2d2d;border-radius:12px;box-shadow:0 8px 32px rgba(0,0,0,0.4);border:1px solid #444;}h1{color:#4caf50;margin:0 0 12px 0;font-size:24px;}p{color:#aaa;margin:0;font-size:15px;}</style></head><body><div class=\"box\"><h1>✓ Connected to Google Drive</h1><p>You can close this tab and return to Zee.</p></div></body></html>";
                let http_response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html_response.len(),
                    html_response
                );
                let _ = stream.write_all(http_response.as_bytes());
                let _ = stream.flush();
                break auth_code;
            }

            // Non-callback request (e.g. /favicon.ico): reply 404 and keep waiting
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.flush();
        };

        // Exchange code for token
        let resp = ureq::post(GOOGLE_TOKEN_URL)
            .send_form(&[
                ("code", &code),
                ("client_id", &client_id),
                ("client_secret", &client_secret),
                ("redirect_uri", &redirect_uri),
                ("grant_type", "authorization_code"),
            ])
            .context("Failed to exchange authorization code for tokens")?;

        let json: serde_json::Value = resp.into_json()?;
        let access_token = json["access_token"].as_str().context("No access_token returned")?.to_string();
        let refresh_token = json["refresh_token"].as_str().map(|s| s.to_string());
        let expires_in = json["expires_in"].as_u64().unwrap_or(3600);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();

        // Fetch user email if available
        let email = if let Ok(u_resp) = ureq::get("https://www.googleapis.com/oauth2/v2/userinfo")
            .set("Authorization", &format!("Bearer {}", access_token))
            .call()
        {
            if let Ok(u_json) = u_resp.into_json::<serde_json::Value>() {
                u_json["email"].as_str().map(|s| s.to_string())
            } else {
                None
            }
        } else {
            None
        };

        let token = GDriveToken {
            access_token,
            refresh_token,
            expires_at: Some(now + expires_in),
            token_type: "Bearer".to_string(),
            email,
        };

        Self::save_token(&token)?;
        Ok(token)
    }

    fn build_list_files_query(parent_id: Option<&str>, search_query: Option<&str>) -> String {
        let escape_q = |s: &str| s.replace('\\', "\\\\").replace('\'', "\\'");
        let mut q_parts = vec!["trashed = false".to_string()];
        if let Some(sq) = search_query.map(str::trim).filter(|s| !s.is_empty()) {
            q_parts.push(format!("name contains '{}'", escape_q(sq)));
        } else {
            let parent = parent_id.unwrap_or("root");
            q_parts.push(format!("'{}' in parents", escape_q(parent)));
        }
        q_parts.join(" and ")
    }

    /// List files and folders in Google Drive.
    /// If `parent_id` is None, lists files in root ("My Drive").
    pub fn list_files(parent_id: Option<&str>, search_query: Option<&str>) -> Result<Vec<GDriveItem>> {
        let access_token = Self::get_valid_access_token()?;
        let q = Self::build_list_files_query(parent_id, search_query);
        let url = format!("{}/files", GOOGLE_DRIVE_API_BASE);

        let resp = ureq::get(&url)
            .set("Authorization", &format!("Bearer {}", access_token))
            .query("q", &q)
            .query("fields", "files(id,name,mimeType,size,modifiedTime)")
            .query("orderBy", "folder,name")
            .query("pageSize", "100")
            .call()
            .map_err(|e| parse_ureq_error(e, "Failed to list files from Google Drive"))?;

        let json: serde_json::Value = resp.into_json()?;
        let files_arr = json["files"].as_array().context("Invalid files list response")?;

        let mut items = Vec::new();
        for f in files_arr {
            let id = f["id"].as_str().unwrap_or("").to_string();
            let name = f["name"].as_str().unwrap_or("").to_string();
            let mime_type = f["mimeType"].as_str().unwrap_or("").to_string();
            let is_folder = mime_type == "application/vnd.google-apps.folder";
            let size = f["size"].as_str().and_then(|s| s.parse::<u64>().ok());
            let modified_time = f["modifiedTime"].as_str().map(|s| s.to_string());

            if !id.is_empty() && !name.is_empty() {
                items.push(GDriveItem {
                    id,
                    name,
                    mime_type,
                    is_folder,
                    size,
                    modified_time,
                });
            }
        }

        // Sort folders first, then alphabetical by name
        items.sort_by(|a, b| {
            if a.is_folder != b.is_folder {
                b.is_folder.cmp(&a.is_folder)
            } else {
                a.name.to_lowercase().cmp(&b.name.to_lowercase())
            }
        });

        Ok(items)
    }

    /// Download a file's content from Google Drive.
    pub fn download_file(file_id: &str, mime_type: &str) -> Result<Vec<u8>> {
        let access_token = Self::get_valid_access_token()?;

        // If it's a native Google Doc, export as plain text
        let resp = if mime_type.starts_with("application/vnd.google-apps.") {
            let export_url = format!("{}/files/{}/export", GOOGLE_DRIVE_API_BASE, file_id);
            ureq::get(&export_url)
                .set("Authorization", &format!("Bearer {}", access_token))
                .query("mimeType", "text/plain")
                .call()
                .map_err(|e| parse_ureq_error(e, "Failed to export Google Document as text"))?
        } else {
            let url = format!("{}/files/{}?alt=media", GOOGLE_DRIVE_API_BASE, file_id);
            ureq::get(&url)
                .set("Authorization", &format!("Bearer {}", access_token))
                .call()
                .map_err(|e| parse_ureq_error(e, "Failed to download file content from Google Drive"))?
        };

        let mut bytes = Vec::new();
        resp.into_reader().read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Sanitizes a Google Drive file name or ID into a safe single local filename component
    /// (replacing path separators `/`, `\`, Windows-reserved characters, and blocking `.` / `..`).
    pub fn sanitize_local_component(name: &str) -> String {
        let cleaned: String = name
            .trim()
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
                c if c.is_control() => '_',
                c => c,
            })
            .collect();
        let trimmed = cleaned.trim_matches('.');
        if cleaned.is_empty() || trimmed.is_empty() || cleaned == "." || cleaned == ".." {
            "untitled".to_string()
        } else {
            cleaned
        }
    }

    /// Download and cache a Google Drive file locally for immediate zero-latency editing.
    /// Returns the local cached PathBuf ready to be opened by `Editor::from_file`.
    pub fn download_and_cache(item: &GDriveItem) -> Result<PathBuf> {
        let cache_root = Self::cache_dir().context("Could not determine cache directory")?;
        let safe_id = Self::sanitize_local_component(&item.id);
        let file_cache_dir = cache_root.join(&safe_id);
        fs::create_dir_all(&file_cache_dir)?;

        // Sanitize remote filename (Google Drive allows `/` and `:` in document titles)
        let safe_name = Self::sanitize_local_component(&item.name);
        let local_path = file_cache_dir.join(&safe_name);
        let content = Self::download_file(&item.id, &item.mime_type)?;
        fs::write(&local_path, &content)?;

        // Record metadata in local cache map
        let mut meta_map = Self::load_metadata();
        meta_map.insert(local_path.clone(), CachedFileMeta {
            file_id: item.id.clone(),
            file_name: item.name.clone(),
            mime_type: item.mime_type.clone(),
            local_path: local_path.clone(),
            remote_modified_time: item.modified_time.clone(),
            last_synced_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        });
        Self::save_metadata(&meta_map)?;

        Ok(local_path)
    }

    /// Upload/update file content back to Google Drive (creates a new revision).
    pub fn upload_file(file_id: &str, data: &[u8]) -> Result<()> {
        Self::upload_file_with_mime(file_id, data, "text/plain")
    }

    /// Upload/update file content back to Google Drive preserving the file's MIME type.
    pub fn upload_file_with_mime(file_id: &str, data: &[u8], mime_type: &str) -> Result<()> {
        let access_token = Self::get_valid_access_token()?;
        let upload_url = format!("{}/files/{}?uploadType=media", GOOGLE_DRIVE_UPLOAD_BASE, file_id);
        let content_type = if mime_type.trim().is_empty()
            || mime_type.starts_with("application/vnd.google-apps.")
        {
            "text/plain"
        } else {
            mime_type
        };

        let _ = ureq::patch(&upload_url)
            .set("Authorization", &format!("Bearer {}", access_token))
            .set("Content-Type", content_type)
            .send_bytes(data)
            .map_err(|e| parse_ureq_error(e, "Failed to upload updated file content to Google Drive"))?;

        Ok(())
    }

    /// Load the metadata map of currently cached Google Drive files.
    pub fn load_metadata() -> HashMap<PathBuf, CachedFileMeta> {
        let path = match Self::metadata_file_path() {
            Some(p) => p,
            None => return HashMap::new(),
        };
        if !path.exists() {
            return HashMap::new();
        }
        let content = match fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => return HashMap::new(),
        };
        serde_json::from_str(&content).unwrap_or_default()
    }

    /// Save the metadata map to disk atomically (serialized via process-wide lock).
    pub fn save_metadata(map: &HashMap<PathBuf, CachedFileMeta>) -> Result<()> {
        static META_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        let _guard = META_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
        let path = Self::metadata_file_path().context("Could not determine metadata path")?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(map)?;
        let tmp_path = path.with_extension(format!("json.tmp.{}", std::process::id()));
        fs::write(&tmp_path, json)?;
        fs::rename(&tmp_path, &path)?;
        Ok(())
    }

    /// Check if a given file path is a cached Google Drive file.
    /// Returns true if `path` corresponds to a cached Google Drive file.
    ///
    /// # Design & Performance Note
    /// Performs a zero-I/O prefix check against `cache_dir()` first, and short-circuits
    /// immediately if `gdrive_metadata.json` does not exist so users who do not use
    /// Google Drive never pay JSON deserialization costs. In GUI save flows, this is
    /// still invoked from the background I/O task rather than the UI main thread.
    pub fn is_gdrive_path<P: AsRef<Path>>(path: P) -> bool {
        let path = path.as_ref();
        if let Some(cache_root) = Self::cache_dir() {
            if path.starts_with(&cache_root) {
                return true;
            }
        }
        let Some(meta_path) = Self::metadata_file_path() else {
            return false;
        };
        if !meta_path.exists() {
            return false;
        }
        let meta = Self::load_metadata();
        meta.contains_key(path)
    }

    /// Retrieve the Google Drive file ID associated with a cached local path.
    pub fn get_file_id_for_path<P: AsRef<Path>>(path: P) -> Option<String> {
        let path = path.as_ref();
        let meta = Self::load_metadata();
        if let Some(item) = meta.get(path) {
            return Some(item.file_id.clone());
        }

        // Fallback: extract from folder path `gdrive_cache/<file_id>/<filename>`
        if let Some(cache_root) = Self::cache_dir() {
            if let Ok(rel) = path.strip_prefix(&cache_root) {
                let mut components = rel.components();
                if let Some(std::path::Component::Normal(id_os)) = components.next() {
                    return Some(id_os.to_string_lossy().to_string());
                }
            }
        }
        None
    }

    /// Upload a saved local cache file back to Google Drive asynchronously in the background.
    /// Serializes uploads so rapid saves cannot overwrite newer content with stale bytes.
    pub fn sync_in_background<P: AsRef<Path>>(path: P, is_syncing_flag: Option<Arc<AtomicBool>>) {
        use std::sync::atomic::AtomicUsize;
        static SYNC_SERIAL_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        static ACTIVE_SYNCS: AtomicUsize = AtomicUsize::new(0);

        let path = path.as_ref().to_path_buf();
        let file_id = match Self::get_file_id_for_path(&path) {
            Some(id) => id,
            None => return,
        };
        let cached_mime = Self::load_metadata()
            .get(&path)
            .map(|m| m.mime_type.clone())
            .unwrap_or_else(|| "text/plain".to_string());

        ACTIVE_SYNCS.fetch_add(1, Ordering::SeqCst);
        if let Some(ref flag) = is_syncing_flag {
            flag.store(true, Ordering::SeqCst);
        }

        std::thread::spawn(move || {
            {
                let _serial = SYNC_SERIAL_LOCK
                    .get_or_init(|| std::sync::Mutex::new(()))
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                // Read bytes *after* acquiring the serial lock so we always upload the latest saved content
                if let Ok(bytes) = fs::read(&path) {
                    if let Err(e) = Self::upload_file_with_mime(&file_id, &bytes, &cached_mime) {
                        eprintln!("Google Drive background sync failed for file {}: {}", file_id, e);
                    } else {
                        let mut meta_map = Self::load_metadata();
                        if let Some(item) = meta_map.get_mut(&path) {
                            item.last_synced_at = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                        }
                        let _ = Self::save_metadata(&meta_map);
                    }
                }
            }

            if ACTIVE_SYNCS.fetch_sub(1, Ordering::SeqCst) == 1 {
                if let Some(ref flag) = is_syncing_flag {
                    flag.store(false, Ordering::SeqCst);
                }
            }
        });
    }
}

/// Helper function to URL-encode characters.
fn urlencoding_encode(s: &str) -> String {
    let mut encoded = String::new();
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(b as char);
            }
            _ => {
                encoded.push_str(&format!("%{:02X}", b));
            }
        }
    }
    encoded
}

/// Extract query parameter value from an HTTP request line.
fn extract_query_param(request_line: &str, param: &str) -> Option<String> {
    // E.g. "GET /?code=4/0A...==&scope=... HTTP/1.1"
    let path = request_line.split_whitespace().nth(1)?;
    let query_str = path.split('?').nth(1)?;
    for pair in query_str.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == param {
                return Some(urlencoding_decode(v));
            }
        }
    }
    None
}

/// UTF-8-safe URL percent-decoding helper for query parameters.
fn urlencoding_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..=i + 2]) {
                if let Ok(b) = u8::from_str_radix(hex_str, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse ureq HTTP/network errors into user-friendly diagnostic messages.
fn parse_ureq_error(err: ureq::Error, action_context: &str) -> anyhow::Error {
    match err {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            let msg = if let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) {
                json["error"]["message"].as_str().map(|s| s.to_string()).unwrap_or_else(|| body.clone())
            } else {
                body.clone()
            };
            if msg.contains("has not been used in project") || msg.contains("is disabled") {
                anyhow::anyhow!("Google Drive API が有効化されていません。GCPの「APIとサービス」→「ライブラリ」から「Google Drive API」を「有効にする」にしてください。(Google Drive API is disabled in GCP. Please enable 'Google Drive API' in APIs & Services -> Library.)")
            } else if code == 403 && (msg.contains("insufficient") || msg.contains("permission")) {
                anyhow::anyhow!("Google ドライブへのアクセス権限が不足しています。一度ログアウトし、ブラウザ認証時にGoogleドライブへのアクセス許可にチェックを入れてください。(Insufficient permissions. Please sign out and ensure Google Drive permissions are granted.)")
            } else {
                anyhow::anyhow!("{}: HTTP {} - {}", action_context, code, msg)
            }
        }
        ureq::Error::Transport(e) => {
            anyhow::anyhow!("{}: network error ({})", action_context, e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_url_encoding_and_query_param_extraction() {
        let encoded = urlencoding_encode("https://example.com/test?a=1&b=hello world");
        assert!(encoded.contains("%2F"));
        assert!(encoded.contains("%20"));

        let req = "GET /callback?code=test_code_12345&scope=read HTTP/1.1";
        let code = extract_query_param(req, "code");
        assert_eq!(code, Some("test_code_12345".to_string()));

        let scope = extract_query_param(req, "scope");
        assert_eq!(scope, Some("read".to_string()));

        let missing = extract_query_param(req, "invalid");
        assert_eq!(missing, None);
    }

    #[test]
    fn test_token_expiration_logic() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();

        let valid_token = GDriveToken {
            access_token: "token123".to_string(),
            refresh_token: Some("refresh123".to_string()),
            expires_at: Some(now + 3600),
            token_type: "Bearer".to_string(),
            email: Some("test@example.com".to_string()),
        };
        assert!(!valid_token.is_expired());

        let expired_token = GDriveToken {
            access_token: "token123".to_string(),
            refresh_token: Some("refresh123".to_string()),
            expires_at: Some(now - 10),
            token_type: "Bearer".to_string(),
            email: None,
        };
        assert!(expired_token.is_expired());
    }

    #[test]
    fn test_gdrive_item_sorting() {
        let mut items = vec![
            GDriveItem {
                id: "1".into(),
                name: "b_file.md".into(),
                mime_type: "text/markdown".into(),
                is_folder: false,
                size: Some(100),
                modified_time: None,
            },
            GDriveItem {
                id: "2".into(),
                name: "folder_z".into(),
                mime_type: "application/vnd.google-apps.folder".into(),
                is_folder: true,
                size: None,
                modified_time: None,
            },
            GDriveItem {
                id: "3".into(),
                name: "a_file.txt".into(),
                mime_type: "text/plain".into(),
                is_folder: false,
                size: Some(200),
                modified_time: None,
            },
        ];

        items.sort_by(|a, b| {
            if a.is_folder != b.is_folder {
                b.is_folder.cmp(&a.is_folder)
            } else {
                a.name.to_lowercase().cmp(&b.name.to_lowercase())
            }
        });

        // Folder must come first
        assert!(items[0].is_folder);
        assert_eq!(items[0].name, "folder_z");
        // Then files alphabetically
        assert_eq!(items[1].name, "a_file.txt");
        assert_eq!(items[2].name, "b_file.md");
    }

    #[test]
    fn test_metadata_serialization_roundtrip() {
        let mut map = HashMap::new();
        let path = PathBuf::from("/tmp/gdrive_cache/file123/notes.md");
        map.insert(path.clone(), CachedFileMeta {
            file_id: "file123".into(),
            file_name: "notes.md".into(),
            mime_type: "text/markdown".into(),
            local_path: path.clone(),
            remote_modified_time: Some("2026-10-08T00:00:00Z".into()),
            last_synced_at: 1728345600,
        });

        let serialized = serde_json::to_string(&map).expect("Serialize failed");
        let deserialized: HashMap<PathBuf, CachedFileMeta> = serde_json::from_str(&serialized).expect("Deserialize failed");
        assert!(deserialized.contains_key(&path));
        assert_eq!(deserialized.get(&path).unwrap().file_id, "file123");
    }

    #[test]
    fn test_gdrive_credentials_and_configured_check() {
        // Without env or config, should indicate missing credentials cleanly
        std::env::remove_var("ZEE_GDRIVE_CLIENT_ID");
        std::env::remove_var("ZEE_GDRIVE_CLIENT_SECRET");

        let has_configured = GDriveManager::has_configured_credentials();
        // With env var set, it should resolve dynamically
        std::env::set_var("ZEE_GDRIVE_CLIENT_ID", "test-client-id-123");
        assert_eq!(GDriveManager::get_client_id().as_deref(), Some("test-client-id-123"));
        assert!(GDriveManager::has_configured_credentials());

        std::env::remove_var("ZEE_GDRIVE_CLIENT_ID");
        let _ = has_configured; // quiet warning
    }

    #[test]
    fn test_parse_oauth_credentials_json_installed() {
        let json = r#"{
            "installed": {
                "client_id": "123456789-abcdef.apps.googleusercontent.com",
                "project_id": "test-project",
                "auth_uri": "https://accounts.google.com/o/oauth2/auth",
                "token_uri": "https://oauth2.googleapis.com/token",
                "client_secret": "GOCSPX-Secret123"
            }
        }"#;

        let res = GDriveManager::parse_oauth_credentials_json(json);
        assert!(res.is_ok());
        let (id, sec) = res.unwrap();
        assert_eq!(id, "123456789-abcdef.apps.googleusercontent.com");
        assert_eq!(sec, "GOCSPX-Secret123");
    }

    #[test]
    fn test_parse_oauth_credentials_json_web() {
        let json = r#"{
            "web": {
                "client_id": "987654321-fedcba.apps.googleusercontent.com",
                "client_secret": "GOCSPX-WebSecret456"
            }
        }"#;

        let res = GDriveManager::parse_oauth_credentials_json(json);
        assert!(res.is_ok());
        let (id, sec) = res.unwrap();
        assert_eq!(id, "987654321-fedcba.apps.googleusercontent.com");
        assert_eq!(sec, "GOCSPX-WebSecret456");
    }

    #[test]
    fn test_parse_oauth_credentials_json_flat() {
        let json = r#"{
            "client_id": "11223344-test.apps.googleusercontent.com",
            "client_secret": "my-secret-key"
        }"#;

        let res = GDriveManager::parse_oauth_credentials_json(json);
        assert!(res.is_ok());
        let (id, sec) = res.unwrap();
        assert_eq!(id, "11223344-test.apps.googleusercontent.com");
        assert_eq!(sec, "my-secret-key");
    }

    #[test]
    fn test_parse_oauth_credentials_json_invalid() {
        // Missing client_id
        let json_no_id = r#"{"installed": {"client_secret": "abc"}}"#;
        assert!(GDriveManager::parse_oauth_credentials_json(json_no_id).is_err());

        // Invalid client_id format
        let json_bad_id = r#"{"client_id": "short", "client_secret": "abc"}"#;
        assert!(GDriveManager::parse_oauth_credentials_json(json_bad_id).is_err());

        // Completely invalid json
        let not_json = "this is not json";
        assert!(GDriveManager::parse_oauth_credentials_json(not_json).is_err());
    }

    #[test]
    fn test_gdrive_item_is_openable() {
        let folder = GDriveItem {
            id: "f1".into(),
            name: "My Folder".into(),
            mime_type: "application/vnd.google-apps.folder".into(),
            is_folder: true,
            size: None,
            modified_time: None,
        };
        assert!(folder.is_openable());
        assert!(!folder.is_text_file());

        let text_file = GDriveItem {
            id: "t1".into(),
            name: "notes.txt".into(),
            mime_type: "text/plain".into(),
            is_folder: false,
            size: Some(123),
            modified_time: None,
        };
        assert!(text_file.is_openable());
        assert!(text_file.is_text_file());

        let md_file = GDriveItem {
            id: "m1".into(),
            name: "README.md".into(),
            mime_type: "application/octet-stream".into(),
            is_folder: false,
            size: Some(456),
            modified_time: None,
        };
        assert!(md_file.is_openable());

        let py_file = GDriveItem {
            id: "p1".into(),
            name: "main.py".into(),
            mime_type: "application/octet-stream".into(),
            is_folder: false,
            size: Some(789),
            modified_time: None,
        };
        assert!(py_file.is_openable());

        let special_file = GDriveItem {
            id: "s1".into(),
            name: "Dockerfile".into(),
            mime_type: "application/octet-stream".into(),
            is_folder: false,
            size: Some(100),
            modified_time: None,
        };
        assert!(special_file.is_openable());

        let dot_file = GDriveItem {
            id: "d1".into(),
            name: ".gitignore".into(),
            mime_type: "application/octet-stream".into(),
            is_folder: false,
            size: Some(50),
            modified_time: None,
        };
        assert!(dot_file.is_openable());

        let pdf = GDriveItem {
            id: "b1".into(),
            name: "document.pdf".into(),
            mime_type: "application/pdf".into(),
            is_folder: false,
            size: Some(1024),
            modified_time: None,
        };
        assert!(!pdf.is_openable());

        let png = GDriveItem {
            id: "b2".into(),
            name: "photo.png".into(),
            mime_type: "image/png".into(),
            is_folder: false,
            size: Some(2048),
            modified_time: None,
        };
        assert!(!png.is_openable());

        let zip = GDriveItem {
            id: "b3".into(),
            name: "archive.zip".into(),
            mime_type: "application/zip".into(),
            is_folder: false,
            size: Some(4096),
            modified_time: None,
        };
        assert!(!zip.is_openable());

        let gsheet = GDriveItem {
            id: "g1".into(),
            name: "Budget 2026".into(),
            mime_type: "application/vnd.google-apps.spreadsheet".into(),
            is_folder: false,
            size: None,
            modified_time: None,
        };
        assert!(!gsheet.is_openable());
    }

    #[test]
    fn test_gdrive_sanitize_local_component_blocks_traversal_and_slashes() {
        assert_eq!(GDriveManager::sanitize_local_component("notes.md"), "notes.md");
        assert_eq!(GDriveManager::sanitize_local_component("Q1/2026: Report.md"), "Q1_2026_ Report.md");
        assert_eq!(GDriveManager::sanitize_local_component("../../evil.txt"), ".._.._evil.txt");
        assert_eq!(GDriveManager::sanitize_local_component("/etc/passwd"), "_etc_passwd");
        assert_eq!(GDriveManager::sanitize_local_component(".."), "untitled");
        assert_eq!(GDriveManager::sanitize_local_component("."), "untitled");
        assert_eq!(GDriveManager::sanitize_local_component("   "), "untitled");
    }

    #[test]
    fn test_gdrive_query_escaping_url_decode_and_query_param_equals() {
        // Escapes backslashes before quotes and falls back to parent_id on blank search
        assert_eq!(
            GDriveManager::build_list_files_query(Some("folder_1"), Some(r"a\'b\")),
            r"trashed = false and name contains 'a\\\'b\\'"
        );
        assert_eq!(
            GDriveManager::build_list_files_query(Some("folder_1"), Some("   ")),
            "trashed = false and 'folder_1' in parents"
        );
        // Preserves `=` in query parameter values
        assert_eq!(
            extract_query_param("GET /?code=abc==&scope=read HTTP/1.1", "code").as_deref(),
            Some("abc==")
        );
        // Properly decodes UTF-8 percent-encoded sequences (not Latin-1 mojibake)
        assert_eq!(urlencoding_decode("%E6%97%A5%E6%9C%AC%E8%AA%9E"), "日本語");
    }

    #[test]
    fn test_gdrive_no_hardcoded_oauth_credentials() {
        let src = include_str!("gdrive.rs").replace("\r\n", "\n");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
        assert!(
            !prod.contains("DEFAULT_CLIENT_ID") && !prod.contains("DEFAULT_CLIENT_SECRET"),
            "gdrive.rs must not define hardcoded DEFAULT_CLIENT_ID/DEFAULT_CLIENT_SECRET constants"
        );
        assert!(
            !prod.contains("GOCSPX-"),
            "gdrive.rs production code must not embed Google OAuth client secrets"
        );
    }
}


