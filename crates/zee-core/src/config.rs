use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::fs::{self, File};
use std::sync::RwLock;
use anyhow::{Result, Context};

static CUSTOM_CONFIG_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
#[cfg(test)]
pub(crate) static TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Config {
    pub language: String,
    pub theme: String,
    pub line_numbers: bool,
    pub vi_mode: bool,
    pub word_wrap: bool,
    pub sidebar: bool,
    pub sidebar_position: String,
    #[serde(default)]
    pub show_hidden: bool,
    pub tab_size: usize,
    pub expand_tab: bool,
    pub trim_trailing_whitespace: bool,
    pub ensure_final_newline: bool,
    #[serde(default)]
    pub show_whitespace: bool,
    #[serde(default = "default_true")]
    pub auto_close_brackets: bool,
    // Startup behavior (GUI)
    #[serde(default = "default_startup_window")]
    pub startup_window: String,
    #[serde(default = "default_startup_folder")]
    pub startup_folder: String,
    // GUI specific customization (CLI ignores font settings)
    pub font_family: Option<String>,
    pub font_size: f32,
    pub line_height: f32,
    pub ui_font_family: Option<String>,
    pub ui_font_size: f32,
    #[serde(default = "default_plugin_registries")]
    pub plugin_registries: Vec<String>,
    // Google Drive integration
    pub gdrive_client_id: Option<String>,
    pub gdrive_client_secret: Option<String>,
    // Update channel
    #[serde(default)]
    pub include_prerelease: bool,
    #[serde(default = "default_true")]
    pub check_for_updates: bool,
    // Custom user keybindings (shortcut string -> action name)
    #[serde(default)]
    pub keybindings: std::collections::HashMap<String, String>,
}

pub fn default_plugin_registries() -> Vec<String> {
    vec!["https://github.com/kh813/zee-plugins".to_string()]
}

pub fn default_true() -> bool {
    true
}

pub fn default_startup_window() -> String {
    "new".to_string()
}

pub fn default_startup_folder() -> String {
    "previous".to_string()
}

/// Normalize `startup_window` values from `config.toml` to one of `"new"` or `"previous"`.
pub fn normalize_startup_window(value: &str) -> String {
    match value.trim().to_lowercase().as_str() {
        "previous" | "restore" | "last" => "previous".to_string(),
        _ => "new".to_string(),
    }
}

/// Normalize `startup_folder` values from `config.toml` to one of `"home"` or `"previous"`.
pub fn normalize_startup_folder(value: &str) -> String {
    match value.trim().to_lowercase().as_str() {
        "home" | "home_dir" => "home".to_string(),
        _ => "previous".to_string(),
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: "auto".to_string(),
            theme: "terminal-default".to_string(),
            line_numbers: true,
            vi_mode: false,
            word_wrap: true,
            sidebar: false,
            sidebar_position: "right".to_string(),
            show_hidden: false,
            tab_size: 4,
            expand_tab: false,
            trim_trailing_whitespace: false,
            ensure_final_newline: false,
            show_whitespace: false,
            auto_close_brackets: true,
            startup_window: default_startup_window(),
            startup_folder: default_startup_folder(),
            font_family: None,
            font_size: 12.0,
            line_height: 19.0,
            ui_font_family: None,
            ui_font_size: 13.0,
            plugin_registries: default_plugin_registries(),
            gdrive_client_id: None,
            gdrive_client_secret: None,
            include_prerelease: false,
            check_for_updates: true,
            keybindings: std::collections::HashMap::new(),
        }
    }
}

impl Config {
    pub fn get_keybinding_action(&self, key: &str) -> Option<crate::Action> {
        let normalized_key = key.trim().to_lowercase();
        self.keybindings.get(&normalized_key)
            .and_then(|action_name| crate::Action::from_name(action_name))
    }
    pub fn load() -> Self {
        let mut config = Config::default();
        if let Some(path) = Config::config_file_path() {
            if path.exists() {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(raw) = toml::from_str::<toml::Value>(&content) {
                        if let Ok(loaded) = Config::deserialize_from_value(&raw) {
                            config = loaded;
                        }
                    }
                }
            }
        }
        config
    }

    fn deserialize_from_value(value: &toml::Value) -> Result<Self> {
        let mut config = Config::default();
        if let Some(table) = value.as_table() {
            for (k, v) in table {
                let key_str = k.as_str();
                match key_str {
                    "language" => if let Some(s) = v.as_str() { config.language = s.to_string(); },
                    "theme" => if let Some(s) = v.as_str() { config.theme = s.to_string(); },
                    "line_numbers" => if let Some(b) = v.as_bool() { config.line_numbers = b; },
                    "vi_mode" => if let Some(b) = v.as_bool() { config.vi_mode = b; },
                    "word_wrap" => if let Some(b) = v.as_bool() { config.word_wrap = b; },
                    "sidebar" => if let Some(b) = v.as_bool() { config.sidebar = b; },
                    "sidebar_position" => if let Some(s) = v.as_str() {
                        let s = s.trim().to_lowercase();
                        if s == "left" || s == "right" {
                            config.sidebar_position = s;
                        }
                    },
                    "show_hidden" => if let Some(b) = v.as_bool() { config.show_hidden = b; },
                    "tab_size" => if let Some(i) = v.as_integer() {
                        if i >= 1 {
                            config.tab_size = (i as usize).min(32);
                        }
                    },
                    "expand_tab" => if let Some(b) = v.as_bool() { config.expand_tab = b; },
                    "trim_trailing_whitespace" => if let Some(b) = v.as_bool() { config.trim_trailing_whitespace = b; },
                    "ensure_final_newline" => if let Some(b) = v.as_bool() { config.ensure_final_newline = b; },
                    "show_whitespace" => if let Some(b) = v.as_bool() { config.show_whitespace = b; },
                    "auto_close_brackets" => if let Some(b) = v.as_bool() { config.auto_close_brackets = b; },
                    "startup_window" => if let Some(s) = v.as_str() {
                        config.startup_window = normalize_startup_window(s);
                    },
                    "startup_folder" => if let Some(s) = v.as_str() {
                        config.startup_folder = normalize_startup_folder(s);
                    },
                    "font_family" => if let Some(s) = v.as_str() { config.font_family = Some(s.to_string()); },
                    "font_size" => {
                        if let Some(f) = v.as_float() {
                            config.font_size = f as f32;
                        } else if let Some(i) = v.as_integer() {
                            config.font_size = i as f32;
                        }
                    }
                    "line_height" => {
                        if let Some(f) = v.as_float() {
                            config.line_height = f as f32;
                        } else if let Some(i) = v.as_integer() {
                            config.line_height = i as f32;
                        }
                    }
                    "ui_font_family" => if let Some(s) = v.as_str() { config.ui_font_family = Some(s.to_string()); },
                    "ui_font_size" => {
                        if let Some(f) = v.as_float() {
                            config.ui_font_size = f as f32;
                        } else if let Some(i) = v.as_integer() {
                            config.ui_font_size = i as f32;
                        }
                    }
                    "plugin_registries" => {
                        if let Some(arr) = v.as_array() {
                            let mut list = Vec::new();
                            for item in arr {
                                if let Some(s) = item.as_str() {
                                    let s_trim = s.trim().to_string();
                                    if !s_trim.is_empty() {
                                        list.push(s_trim);
                                    }
                                }
                            }
                            if !list.is_empty() {
                                config.plugin_registries = list;
                            }
                        }
                    }
                    "gdrive_client_id" => {
                        if let Some(s) = v.as_str() {
                            let s_trim = s.trim();
                            config.gdrive_client_id = if s_trim.is_empty() { None } else { Some(s_trim.to_string()) };
                        }
                    }
                    "gdrive_client_secret" => {
                        if let Some(s) = v.as_str() {
                            let s_trim = s.trim();
                            config.gdrive_client_secret = if s_trim.is_empty() { None } else { Some(s_trim.to_string()) };
                        }
                    }
                    "include_prerelease" => {
                        if let Some(b) = v.as_bool() {
                            config.include_prerelease = b;
                        }
                    }
                    "check_for_updates" => {
                        if let Some(b) = v.as_bool() {
                            config.check_for_updates = b;
                        }
                    }
                    "keybindings" => {
                        if let Some(kb_table) = v.as_table() {
                            for (kb_key, kb_val) in kb_table {
                                if let Some(action) = kb_val.as_str() {
                                    let norm_key = kb_key.trim().to_lowercase();
                                    let norm_action = action.trim().to_string();
                                    if !norm_key.is_empty() && !norm_action.is_empty() {
                                        config.keybindings.insert(norm_key, norm_action);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(config)
    }

    pub fn set_custom_config_dir(path: Option<PathBuf>) {
        if let Ok(mut lock) = CUSTOM_CONFIG_DIR.write() {
            *lock = path;
        }
    }

    pub fn config_dir() -> Option<PathBuf> {
        if let Ok(lock) = CUSTOM_CONFIG_DIR.read() {
            if let Some(ref p) = *lock {
                return Some(p.clone());
            }
        }

        if let Some(custom) = std::env::var_os("ZEE_CONFIG_DIR") {
            let p = PathBuf::from(custom);
            if !p.as_os_str().is_empty() {
                return Some(p);
            }
        }

        #[cfg(target_os = "windows")]
        {
            std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("zee"))
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config").join("zee"))
        }
    }

    pub fn config_file_path() -> Option<PathBuf> {
        Self::config_dir().map(|dir| dir.join("config.toml"))
    }

    pub fn themes_dir() -> Option<PathBuf> {
        Self::config_dir().map(|dir| dir.join("themes"))
    }

    pub fn syntax_dir() -> Option<PathBuf> {
        Self::config_dir().map(|dir| dir.join("syntax"))
    }

    pub fn locales_dir() -> Option<PathBuf> {
        Self::config_dir().map(|dir| dir.join("locales"))
    }

    pub fn write_key(key: &str, value: &str) -> Result<()> {
        // Ensure string values are properly escaped and quoted for valid TOML
        let formatted_val = match key {
            "language" | "theme" | "font_family" | "ui_font_family" | "sidebar_position"
            | "startup_window" | "startup_folder" => {
                Self::format_toml_string_arg(value)
            }
            _ => value.to_string(),
        };

        Self::write_toml_literal(key, &formatted_val)
    }

    fn write_toml_literal(key: &str, formatted_val: &str) -> Result<()> {
        let path = Self::config_file_path().context("Could not determine config path")?;
        let dir = path.parent().context("Could not determine config directory")?;

        if !dir.exists() {
            fs::create_dir_all(dir).context("Failed to create config directory")?;
        }

        let content = if path.exists() {
            fs::read_to_string(&path).context("Failed to read config file")?
        } else {
            "# zee configuration file\n\n".to_string()
        };

        let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
        let mut first_section_idx: Option<usize> = None;
        let mut found_range: Option<(usize, usize)> = None;

        let mut idx = 0;
        while idx < lines.len() {
            let trimmed = lines[idx].trim();
            if trimmed.starts_with('[') {
                first_section_idx = Some(idx);
                break;
            }
            if !trimmed.starts_with('#') {
                if let Some((lhs, rhs)) = trimmed.split_once('=') {
                    if lhs.trim() == key {
                        // Consume continuation lines if the existing value is a multi-line `[...]` array
                        let mut end_idx = idx;
                        let mut bracket_depth = Self::toml_bracket_delta(rhs);
                        while bracket_depth > 0 && end_idx + 1 < lines.len() {
                            end_idx += 1;
                            bracket_depth += Self::toml_bracket_delta(&lines[end_idx]);
                        }
                        found_range = Some((idx, end_idx));
                        break;
                    }
                }
            }
            idx += 1;
        }

        let new_line = format!("{} = {}", key, formatted_val);
        if let Some((start_idx, end_idx)) = found_range {
            lines.splice(start_idx..=end_idx, std::iter::once(new_line));
        } else if let Some(sec_idx) = first_section_idx {
            lines.insert(sec_idx, new_line);
        } else {
            lines.push(new_line);
        }

        fs::write(&path, lines.join("\n")).context("Failed to write config file")?;
        Ok(())
    }

    fn format_toml_string_arg(value: &str) -> String {
        let trimmed = value.trim();
        if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
            let probe = format!("v = {}", trimmed);
            if let Ok(toml::Value::Table(tbl)) = toml::from_str::<toml::Value>(&probe) {
                if matches!(tbl.get("v"), Some(toml::Value::String(_))) {
                    return trimmed.to_string();
                }
            }
        }
        toml::Value::String(trimmed.to_string()).to_string()
    }

    fn toml_bracket_delta(fragment: &str) -> isize {
        let mut delta = 0isize;
        let mut in_double = false;
        let mut in_single = false;
        let mut escaped = false;
        for ch in fragment.chars() {
            if in_double {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double = false;
                }
            } else if in_single {
                if ch == '\'' {
                    in_single = false;
                }
            } else {
                match ch {
                    '#' => break,
                    '"' => in_double = true,
                    '\'' => in_single = true,
                    '[' => delta += 1,
                    ']' => delta -= 1,
                    _ => {}
                }
            }
        }
        delta
    }

    pub fn save_plugin_registries(registries: &[String]) -> Result<()> {
        let items: Vec<String> = registries
            .iter()
            .map(|s| toml::Value::String(s.clone()).to_string())
            .collect();
        let val = format!("[{}]", items.join(", "));
        Self::write_toml_literal("plugin_registries", &val)
    }

    pub fn save_show_hidden(show_hidden: bool) -> Result<()> {
        Self::write_toml_literal("show_hidden", &show_hidden.to_string())
    }

    pub fn save_gdrive_credentials(client_id: &str, client_secret: &str) -> Result<()> {
        Self::write_toml_literal(
            "gdrive_client_id",
            &toml::Value::String(client_id.trim().to_string()).to_string(),
        )?;
        Self::write_toml_literal(
            "gdrive_client_secret",
            &toml::Value::String(client_secret.trim().to_string()).to_string(),
        )?;
        Ok(())
    }

    pub fn add_plugin_registry(&mut self, url: &str) -> Result<()> {
        let trimmed = url.trim().to_string();
        if !trimmed.is_empty() && !self.plugin_registries.iter().any(|r| r.trim() == trimmed) {
            self.plugin_registries.push(trimmed);
            let _ = Self::save_plugin_registries(&self.plugin_registries);
        }
        Ok(())
    }

    pub fn remove_plugin_registry(&mut self, url: &str) -> Result<bool> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let initial_len = self.plugin_registries.len();
        self.plugin_registries.retain(|r| {
            let r_trim = r.trim();
            r_trim != trimmed && !r_trim.contains(trimmed)
        });
        let removed = self.plugin_registries.len() < initial_len;
        if removed {
            let _ = Self::save_plugin_registries(&self.plugin_registries);
        }
        Ok(removed)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupReport {
    pub config_copied: bool,
    pub themes_count: usize,
    pub syntax_count: usize,
    pub plugins_count: usize,
    pub total_files: usize,
}

fn collect_files_recursive(dir: &Path, base: &Path, files: &mut Vec<(PathBuf, String)>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(&path, base, files)?;
        } else if path.is_file() {
            let rel = path.strip_prefix(base)?;
            let rel_str = rel.iter()
                .map(|p| p.to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            files.push((path, rel_str));
        }
    }
    Ok(())
}

pub fn export_backup_from_dir(config_dir: &Path, dest_path: &Path, include_plugins: bool) -> Result<BackupReport> {
    let mut files_to_pack: Vec<(PathBuf, String)> = Vec::new();
    let mut report = BackupReport::default();

    let config_file = config_dir.join("config.toml");
    if config_file.exists() {
        files_to_pack.push((config_file, "config.toml".to_string()));
        report.config_copied = true;
    }

    let themes_dir = config_dir.join("themes");
    let mut theme_files = Vec::new();
    collect_files_recursive(&themes_dir, config_dir, &mut theme_files)?;
    report.themes_count = theme_files.len();
    files_to_pack.extend(theme_files);

    let syntax_dir = config_dir.join("syntax");
    let mut syntax_files = Vec::new();
    collect_files_recursive(&syntax_dir, config_dir, &mut syntax_files)?;
    report.syntax_count = syntax_files.len();
    files_to_pack.extend(syntax_files);

    let locales_dir = config_dir.join("locales");
    let mut locale_files = Vec::new();
    collect_files_recursive(&locales_dir, config_dir, &mut locale_files)?;
    files_to_pack.extend(locale_files);

    if include_plugins {
        let plugins_dir = config_dir.join("plugins");
        let mut plugin_files = Vec::new();
        collect_files_recursive(&plugins_dir, config_dir, &mut plugin_files)?;
        report.plugins_count = plugin_files.len();
        files_to_pack.extend(plugin_files);
    }

    report.total_files = files_to_pack.len();

    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let dest_name = dest_path.to_string_lossy().to_lowercase();
    if dest_name.ends_with(".tar.gz") || dest_name.ends_with(".tgz") {
        let tar_gz = File::create(dest_path)?;
        let enc = flate2::write::GzEncoder::new(tar_gz, flate2::Compression::default());
        let mut tar = tar::Builder::new(enc);

        for (file_path, archive_name) in files_to_pack {
            let mut f = File::open(&file_path)?;
            tar.append_file(&archive_name, &mut f)?;
        }
        tar.finish()?;
    } else {
        let zip_file = File::create(dest_path)?;
        let mut zip = zip::ZipWriter::new(zip_file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        for (file_path, archive_name) in files_to_pack {
            let mut f = File::open(&file_path)?;
            zip.start_file(&archive_name, options)?;
            std::io::copy(&mut f, &mut zip)?;
        }
        zip.finish()?;
    }

    Ok(report)
}

pub fn export_backup(dest_path: &Path, include_plugins: bool) -> Result<BackupReport> {
    let config_dir = Config::config_dir().context("Could not determine config directory")?;
    export_backup_from_dir(&config_dir, dest_path, include_plugins)
}

/// Validates an archive member path against Zip Slip / path traversal (rejects absolute paths,
/// Windows drive prefixes, `..` parent components, and embedded backslash traversals).
fn sanitize_archive_rel_path(raw: &str) -> Option<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            std::path::Component::Normal(part) => {
                // Reject Windows drive-like segments (e.g. "C:") even when unpacked on Unix
                if part.to_string_lossy().ends_with(':') {
                    return None;
                }
                clean.push(part);
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

pub fn import_backup_to_dir(config_dir: &Path, src_path: &Path) -> Result<BackupReport> {
    if !src_path.exists() {
        return Err(anyhow::anyhow!("Source file does not exist: {:?}", src_path));
    }
    fs::create_dir_all(config_dir)?;

    let mut report = BackupReport::default();
    let src_str = src_path.to_string_lossy().to_lowercase();

    if src_str.ends_with(".toml") {
        let dest = config_dir.join("config.toml");
        fs::copy(src_path, dest)?;
        report.config_copied = true;
        report.total_files = 1;
        return Ok(report);
    }

    if src_str.ends_with(".tar.gz") || src_str.ends_with(".tgz") {
        let file = File::open(src_path)?;
        let dec = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(dec);

        for entry in archive.entries()? {
            let mut entry = entry?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let raw_path = entry.path()?.to_string_lossy().into_owned();
            let Some(path) = sanitize_archive_rel_path(&raw_path) else {
                continue;
            };
            let out_path = config_dir.join(&path);
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p)?;
            }
            let mut out = File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out)?;
            let rel_str = path.to_string_lossy();
            if rel_str == "config.toml" {
                report.config_copied = true;
            } else if rel_str.starts_with("themes") {
                report.themes_count += 1;
            } else if rel_str.starts_with("syntax") {
                report.syntax_count += 1;
            } else if rel_str.starts_with("plugins") {
                report.plugins_count += 1;
            }
            report.total_files += 1;
        }
        return Ok(report);
    }

    let file = File::open(src_path)?;
    let mut zip = zip::ZipArchive::new(file)?;
    for i in 0..zip.len() {
        let mut zfile = zip.by_index(i)?;
        let raw_name = zfile.name().to_string();
        let Some(path) = sanitize_archive_rel_path(&raw_name) else {
            continue;
        };
        let out_path = config_dir.join(&path);
        if zfile.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p)?;
            }
            let mut out = File::create(&out_path)?;
            std::io::copy(&mut zfile, &mut out)?;

            let rel_str = path.to_string_lossy();
            if rel_str == "config.toml" {
                report.config_copied = true;
            } else if rel_str.starts_with("themes") {
                report.themes_count += 1;
            } else if rel_str.starts_with("syntax") {
                report.syntax_count += 1;
            } else if rel_str.starts_with("plugins") {
                report.plugins_count += 1;
            }
            report.total_files += 1;
        }
    }

    Ok(report)
}

pub fn import_backup(src_path: &Path) -> Result<BackupReport> {
    let config_dir = Config::config_dir().context("Could not determine config directory")?;
    import_backup_to_dir(&config_dir, src_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_deserialize_fonts_and_settings() {
        let toml_str = r#"
        language = "ja"
        theme = "catppuccin-mocha"
        line_numbers = false
        sidebar_position = "left"
        tab_size = 2
        expand_tab = false
        font_family = "Fira Code"
        font_size = 16.0
        line_height = 24.0
        ui_font_family = "Inter"
        ui_font_size = 13.5
        "#;
        let value = toml::from_str::<toml::Value>(toml_str).unwrap();
        let config = Config::deserialize_from_value(&value).unwrap();
        assert_eq!(config.language, "ja");
        assert_eq!(config.theme, "catppuccin-mocha");
        assert!(!config.line_numbers);
        assert_eq!(config.sidebar_position, "left");
        assert_eq!(config.tab_size, 2);
        assert!(!config.expand_tab);
        assert_eq!(config.font_family, Some("Fira Code".to_string()));
        assert_eq!(config.font_size, 16.0);
        assert_eq!(config.line_height, 24.0);
        assert_eq!(config.ui_font_family, Some("Inter".to_string()));
        assert_eq!(config.ui_font_size, 13.5);

        assert_eq!(Config::default().sidebar_position, "right");
        assert_eq!(Config::default().language, "auto");
    }

    #[test]
    fn test_export_and_import_backup_zip() {
        let temp_dir = std::env::temp_dir().join(format!("zee_test_backup_zip_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        let src_config_dir = temp_dir.join("src_config");
        let dst_config_dir = temp_dir.join("dst_config");
        let zip_file = temp_dir.join("backup.zip");

        fs::create_dir_all(src_config_dir.join("themes")).unwrap();
        fs::create_dir_all(src_config_dir.join("plugins")).unwrap();
        fs::write(src_config_dir.join("config.toml"), "theme = \"nord\"\n").unwrap();
        fs::write(src_config_dir.join("themes").join("my_theme.toml"), "# theme\n").unwrap();
        fs::write(src_config_dir.join("plugins").join("my_plugin.lua"), b"return {}").unwrap();

        // Export with plugins
        let export_rep = export_backup_from_dir(&src_config_dir, &zip_file, true).unwrap();
        assert!(export_rep.config_copied);
        assert_eq!(export_rep.themes_count, 1);
        assert_eq!(export_rep.plugins_count, 1);
        assert_eq!(export_rep.total_files, 3);
        assert!(zip_file.exists());

        // Import
        let import_rep = import_backup_to_dir(&dst_config_dir, &zip_file).unwrap();
        assert!(import_rep.config_copied);
        assert_eq!(import_rep.themes_count, 1);
        assert_eq!(import_rep.plugins_count, 1);
        assert_eq!(import_rep.total_files, 3);

        assert!(dst_config_dir.join("config.toml").exists());
        assert_eq!(fs::read_to_string(dst_config_dir.join("config.toml")).unwrap(), "theme = \"nord\"\n");
        assert!(dst_config_dir.join("themes").join("my_theme.toml").exists());
        assert!(dst_config_dir.join("plugins").join("my_plugin.lua").exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_export_and_import_backup_tar_gz() {
        let temp_dir = std::env::temp_dir().join(format!("zee_test_backup_tar_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        let src_config_dir = temp_dir.join("src_config");
        let dst_config_dir = temp_dir.join("dst_config");
        let tar_file = temp_dir.join("backup.tar.gz");

        fs::create_dir_all(src_config_dir.join("syntax")).unwrap();
        fs::write(src_config_dir.join("config.toml"), "theme = \"solarized\"\n").unwrap();
        fs::write(src_config_dir.join("syntax").join("custom.syntax"), "syntax rules").unwrap();

        // Export without plugins
        let export_rep = export_backup_from_dir(&src_config_dir, &tar_file, false).unwrap();
        assert!(export_rep.config_copied);
        assert_eq!(export_rep.syntax_count, 1);
        assert_eq!(export_rep.plugins_count, 0);
        assert_eq!(export_rep.total_files, 2);
        assert!(tar_file.exists());

        // Import
        let import_rep = import_backup_to_dir(&dst_config_dir, &tar_file).unwrap();
        assert!(import_rep.config_copied);
        assert_eq!(import_rep.syntax_count, 1);
        assert_eq!(import_rep.total_files, 2);

        assert_eq!(fs::read_to_string(dst_config_dir.join("config.toml")).unwrap(), "theme = \"solarized\"\n");
        assert!(dst_config_dir.join("syntax").join("custom.syntax").exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_config_plugin_registries() {
        let _lock = TEST_MUTEX.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_plugin_reg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        let _ = fs::create_dir_all(&temp_dir);
        Config::set_custom_config_dir(Some(temp_dir.clone()));

        let toml_content = r#"
theme = "nord"
plugin_registries = [
    "https://github.com/kh813/zee-plugins",
    "https://github.com/other-user/zee-plugins"
]
"#;
        let raw = toml::from_str::<toml::Value>(toml_content).unwrap();
        let mut config = Config::deserialize_from_value(&raw).unwrap();
        assert_eq!(config.plugin_registries.len(), 2);
        assert_eq!(config.plugin_registries[0], "https://github.com/kh813/zee-plugins");
        assert_eq!(config.plugin_registries[1], "https://github.com/other-user/zee-plugins");

        // Add registry
        let _ = config.add_plugin_registry("https://github.com/third-user/plugins");
        assert_eq!(config.plugin_registries.len(), 3);
        // Duplicate should not be added
        let _ = config.add_plugin_registry("https://github.com/third-user/plugins");
        assert_eq!(config.plugin_registries.len(), 3);

        // Remove registry
        let removed = config.remove_plugin_registry("third-user").unwrap();
        assert!(removed);
        assert_eq!(config.plugin_registries.len(), 2);

        Config::set_custom_config_dir(None);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_config_defaults_match_template() {
        let default_cfg = Config::default();

        // 1. Verify default values of Config struct
        assert_eq!(default_cfg.language, "auto");
        assert_eq!(default_cfg.sidebar_position, "right");
        assert_eq!(default_cfg.sidebar, false);
        assert_eq!(default_cfg.theme, "terminal-default");
        assert_eq!(default_cfg.line_numbers, true);
        assert_eq!(default_cfg.vi_mode, false);
        assert_eq!(default_cfg.word_wrap, true);
        assert_eq!(default_cfg.tab_size, 4);
        assert_eq!(default_cfg.expand_tab, false);
        assert_eq!(default_cfg.trim_trailing_whitespace, false);
        assert_eq!(default_cfg.ensure_final_newline, false);
        assert_eq!(default_cfg.startup_window, "new");
        assert_eq!(default_cfg.startup_folder, "previous");
        assert_eq!(default_cfg.font_size, 12.0);
        assert_eq!(default_cfg.line_height, 19.0);
        assert_eq!(default_cfg.ui_font_size, 13.0);

        // 2. Parse config.toml.default template and ensure its values match Config::default()
        let template = include_str!("../../../config.toml.default");
        let raw = toml::from_str::<toml::Value>(template).expect("Failed to parse config.toml.default");
        let parsed = Config::deserialize_from_value(&raw).expect("Failed to deserialize template");

        assert_eq!(parsed.language, default_cfg.language, "language mismatch between Config::default and config.toml.default");
        assert_eq!(parsed.sidebar_position, default_cfg.sidebar_position, "sidebar_position mismatch");
        assert_eq!(parsed.sidebar, default_cfg.sidebar, "sidebar mismatch");
        assert_eq!(parsed.line_numbers, default_cfg.line_numbers, "line_numbers mismatch");
        assert_eq!(parsed.vi_mode, default_cfg.vi_mode, "vi_mode mismatch");
        assert_eq!(parsed.word_wrap, default_cfg.word_wrap, "word_wrap mismatch");
        assert_eq!(parsed.tab_size, default_cfg.tab_size, "tab_size mismatch");
        assert_eq!(parsed.expand_tab, default_cfg.expand_tab, "expand_tab mismatch");
        assert_eq!(parsed.trim_trailing_whitespace, default_cfg.trim_trailing_whitespace, "trim_trailing_whitespace mismatch");
        assert_eq!(parsed.ensure_final_newline, default_cfg.ensure_final_newline, "ensure_final_newline mismatch");
        assert_eq!(parsed.startup_window, default_cfg.startup_window, "startup_window mismatch");
        assert_eq!(parsed.startup_folder, default_cfg.startup_folder, "startup_folder mismatch");
        assert_eq!(parsed.font_size, default_cfg.font_size, "font_size mismatch");
        assert_eq!(parsed.line_height, default_cfg.line_height, "line_height mismatch");
        assert_eq!(parsed.ui_font_size, default_cfg.ui_font_size, "ui_font_size mismatch");

        // 3. Verify assets/config.toml.default matches config.toml.default
        let assets_template = include_str!("../../../assets/config.toml.default");
        let raw_assets = toml::from_str::<toml::Value>(assets_template).expect("Failed to parse assets/config.toml.default");
        let parsed_assets = Config::deserialize_from_value(&raw_assets).expect("Failed to deserialize assets template");

        assert_eq!(parsed_assets.language, default_cfg.language);
        assert_eq!(parsed_assets.sidebar_position, default_cfg.sidebar_position);
        assert_eq!(parsed_assets.ui_font_size, default_cfg.ui_font_size);
        assert_eq!(parsed_assets.trim_trailing_whitespace, default_cfg.trim_trailing_whitespace);
        assert_eq!(parsed_assets.ensure_final_newline, default_cfg.ensure_final_newline);
        assert_eq!(parsed_assets.startup_window, default_cfg.startup_window);
        assert_eq!(parsed_assets.startup_folder, default_cfg.startup_folder);
    }

    #[test]
    fn test_custom_config_dir_isolation() {
        let _lock = TEST_MUTEX.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_custom_config_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        Config::set_custom_config_dir(Some(temp_dir.clone()));
        assert_eq!(Config::config_dir(), Some(temp_dir.clone()));

        // Write a test key
        Config::write_key("language", "\"ja\"").unwrap();
        assert!(temp_dir.join("config.toml").exists());
        let content = fs::read_to_string(temp_dir.join("config.toml")).unwrap();
        assert!(content.contains("language = \"ja\""));

        // Reset
        Config::set_custom_config_dir(None);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_startup_config_normalization_and_write_key_roundtrip() {
        let _lock = TEST_MUTEX.lock().unwrap();
        assert_eq!(normalize_startup_window("new"), "new");
        assert_eq!(normalize_startup_window("NEW"), "new");
        assert_eq!(normalize_startup_window("previous"), "previous");
        assert_eq!(normalize_startup_window("PREVIOUS"), "previous");
        assert_eq!(normalize_startup_window("unknown"), "new");

        assert_eq!(normalize_startup_folder("home"), "home");
        assert_eq!(normalize_startup_folder("HOME"), "home");
        assert_eq!(normalize_startup_folder("previous"), "previous");
        assert_eq!(normalize_startup_folder("unknown"), "previous");

        let temp_dir = std::env::temp_dir().join(format!("zee_test_startup_config_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        Config::set_custom_config_dir(Some(temp_dir.clone()));

        // Fresh load without config.toml uses new-file default
        let fresh = Config::load();
        assert_eq!(fresh.startup_window, "new");
        assert_eq!(fresh.startup_folder, "previous");

        // Write non-default values and reload
        Config::write_key("startup_window", "previous").unwrap();
        Config::write_key("startup_folder", "home").unwrap();
        let loaded = Config::load();
        assert_eq!(loaded.startup_window, "previous");
        assert_eq!(loaded.startup_folder, "home");

        // Overwrite existing keys in-place (must not duplicate lines) and reload
        Config::write_key("startup_window", "new").unwrap();
        Config::write_key("startup_folder", "previous").unwrap();
        let raw = fs::read_to_string(temp_dir.join("config.toml")).unwrap();
        assert_eq!(raw.matches("startup_window =").count(), 1);
        assert_eq!(raw.matches("startup_folder =").count(), 1);
        let reloaded = Config::load();
        assert_eq!(reloaded.startup_window, "new");
        assert_eq!(reloaded.startup_folder, "previous");

        Config::set_custom_config_dir(None);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sanitize_archive_rel_path_blocks_zip_slip() {
        assert_eq!(sanitize_archive_rel_path("config.toml"), Some(PathBuf::from("config.toml")));
        assert_eq!(sanitize_archive_rel_path("themes/custom.toml"), Some(PathBuf::from("themes/custom.toml")));
        assert_eq!(sanitize_archive_rel_path("themes\\custom.toml"), Some(PathBuf::from("themes/custom.toml")));
        assert_eq!(sanitize_archive_rel_path("../escape.toml"), None);
        assert_eq!(sanitize_archive_rel_path("themes/../../escape.toml"), None);
        assert_eq!(sanitize_archive_rel_path("themes\\..\\..\\escape.toml"), None);
        assert_eq!(sanitize_archive_rel_path("/etc/passwd"), None);
        assert_eq!(sanitize_archive_rel_path("C:\\Windows\\evil.dll"), None);
        assert_eq!(sanitize_archive_rel_path(""), None);
    }

    #[test]
    fn test_config_deserialize_write_key_registry_and_bare_backup() {
        let _lock = TEST_MUTEX.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_cfg_pass1_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        Config::set_custom_config_dir(Some(temp_dir.clone()));

        // 1. show_hidden, check_for_updates, keybindings, and tab_size <= 0 validation
        let raw_toml = r#"
sidebar_position = "right"
tab_size = 0
show_hidden = true
check_for_updates = false
plugin_registries = [
  "https://example.com/a.json",
  "https://example.com/b.json",
]

[keybindings]
"Ctrl-P" = "fuzzy_finder"
"#;
        fs::write(temp_dir.join("config.toml"), raw_toml).unwrap();
        let mut cfg = Config::load();
        assert!(cfg.show_hidden);
        assert!(!cfg.check_for_updates);
        assert_eq!(cfg.tab_size, 4, "tab_size = 0 must be ignored to prevent div-by-zero");
        assert_eq!(cfg.get_keybinding_action("ctrl-p"), Some(crate::Action::FuzzyFinder));

        // Negative tab_size must also be rejected
        let neg_val: toml::Value = toml::from_str("tab_size = -1").unwrap();
        let neg_cfg = Config::deserialize_from_value(&neg_val).unwrap();
        assert_eq!(neg_cfg.tab_size, 4);

        // 2. write_key must NOT overwrite sidebar_position when writing `sidebar`,
        //    must insert new top-level keys BEFORE `[keybindings]`,
        //    must cleanly replace multi-line arrays, and must escape quotes/backslashes.
        Config::write_key("sidebar", "false").unwrap();
        Config::save_plugin_registries(&["https://example.com/only.json".to_string()]).unwrap();
        Config::save_gdrive_credentials("id\"quote", "sec\\slash").unwrap();
        Config::write_key("font_family", "\"").unwrap();

        let reloaded = Config::load();
        assert_eq!(reloaded.sidebar_position, "right");
        assert!(!reloaded.sidebar);
        assert_eq!(reloaded.plugin_registries, vec!["https://example.com/only.json"]);
        assert_eq!(reloaded.gdrive_client_id.as_deref(), Some("id\"quote"));
        assert_eq!(reloaded.gdrive_client_secret.as_deref(), Some("sec\\slash"));
        assert_eq!(reloaded.font_family.as_deref(), Some("\""));
        assert_eq!(reloaded.get_keybinding_action("ctrl-p"), Some(crate::Action::FuzzyFinder));

        // 3. remove_plugin_registry with empty/whitespace input must not wipe registries
        cfg.plugin_registries = vec!["https://example.com/only.json".to_string()];
        assert!(!cfg.remove_plugin_registry("").unwrap());
        assert!(!cfg.remove_plugin_registry("   ").unwrap());
        assert_eq!(cfg.plugin_registries.len(), 1);

        // 4. export_backup_from_dir must handle bare relative filenames (empty parent)
        let prev_cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(&temp_dir).unwrap();
        let export_res = export_backup_from_dir(&temp_dir, Path::new("bare_backup.zip"), false);
        std::env::set_current_dir(&prev_cwd).unwrap();
        assert!(export_res.is_ok(), "bare relative backup path failed: {:?}", export_res.err());
        assert!(temp_dir.join("bare_backup.zip").exists());

        Config::set_custom_config_dir(None);
        let _ = fs::remove_dir_all(&temp_dir);
    }
}

