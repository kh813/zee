//! Plugin management and embedded Lua 5.4 runtime.
//!
//! # Architecture Design
//! - Executable plugins are unified on embedded Lua 5.4 (`mlua`),
//!   while declarative static extensions (`Theme`, `Syntax`, `Locale`) are TOML files.
//! - WebAssembly runtimes (`wasmtime` / `wasmi`) were intentionally removed to keep release
//!   binaries compact and eliminate dual-engine maintenance overhead.
//! - External plugin registries (e.g. older `index.json` snapshots) may still contain legacy
//!   `"type": "wasm"` entries. [`PluginType::Unsupported`] (`#[serde(other)]`) ensures JSON
//!   deserialization never fails, while [`PluginManager::filter_supported_registry_plugins`]
//!   filters unsupported entries out before displaying or installing them.

use std::fs;
use std::path::{Path, PathBuf};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use crate::outline::OutlineNode;
use crate::vcs::{VcsActionContext, VcsActionItem, VcsActionResult, VcsCommitItem, VcsStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginType {
    Lua,
    Theme,
    Syntax,
    Locale,
    /// Legacy or unrecognized plugin type (e.g. deprecated `"wasm"` entries in external
    /// registries). Deserializes safely without breaking `index.json` parsing and is
    /// filtered out from supported registry results.
    #[serde(other)]
    Unsupported,
}

impl Default for PluginType {
    fn default() -> Self {
        PluginType::Lua
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    #[serde(rename = "type", default)]
    pub plugin_type: PluginType,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub capabilities: PluginCapabilities,
    #[serde(default)]
    pub experimental: bool,
}

impl PluginManifest {
    pub fn is_experimental(&self) -> bool {
        self.experimental
            || self.name.to_lowercase().contains("experimental")
            || self.description.as_ref().map(|d| d.to_lowercase().contains("experimental")).unwrap_or(false)
    }

    /// Returns true if this plugin supplies VCS integration (`capabilities.vcs_provider = true`),
    /// such as the sidebar `History` tab and `Files` context-menu actions.
    pub fn is_vcs_provider(&self) -> bool {
        self.capabilities.vcs_provider
    }

    /// Returns the commands to display in the generic GUI `Plugins` menu submenu.
    ///
    /// Returns an empty slice for `vcs_provider` plugins because the GUI integrates their
    /// actions into the sidebar `Files` context menu and `History` tab; the `Plugins` menu
    /// instead shows a single `✓ <Name>` entry that opens the sidebar `History` tab directly.
    pub fn gui_plugins_menu_commands(&self) -> &[String] {
        if self.is_vcs_provider() {
            &[]
        } else {
            &self.capabilities.commands
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginCapabilities {
    #[serde(default)]
    pub outline_provider: bool,
    #[serde(default)]
    pub vcs_provider: bool,
    #[serde(default)]
    pub commands: Vec<String>,
}

/// `Send + Sync + Clone` snapshot of a Lua VCS provider plugin's manifest and script source,
/// allowing frontends to execute VCS queries/actions on background worker threads without
/// sharing `!Send` `mlua::Lua` instances across threads.
#[derive(Debug, Clone)]
pub struct VcsPluginSource {
    pub manifest: PluginManifest,
    pub script: String,
}

impl VcsPluginSource {
    pub fn vcs_status(&self, root: &Path, max_commits: usize) -> Result<VcsStatus> {
        let plugin = LuaPlugin::load_from_str(self.manifest.clone(), &self.script)?;
        plugin.vcs_status(root, max_commits)
    }

    pub fn vcs_commit_details(&self, root: &Path, hash: &str) -> Result<String> {
        let plugin = LuaPlugin::load_from_str(self.manifest.clone(), &self.script)?;
        plugin.vcs_commit_details(root, hash)
    }

    pub fn vcs_actions(&self, ctx: &VcsActionContext) -> Result<Vec<VcsActionItem>> {
        let plugin = LuaPlugin::load_from_str(self.manifest.clone(), &self.script)?;
        plugin.vcs_actions(ctx)
    }

    pub fn vcs_run(&self, action_id: &str, ctx: &VcsActionContext) -> Result<VcsActionResult> {
        let plugin = LuaPlugin::load_from_str(self.manifest.clone(), &self.script)?;
        plugin.vcs_run(action_id, ctx)
    }
}

pub struct LuaPlugin {
    pub manifest: PluginManifest,
    pub script: String,
    lua: mlua::Lua,
}

impl LuaPlugin {
    pub fn load_from_str(manifest: PluginManifest, script: &str) -> Result<Self> {
        let lua = mlua::Lua::new();

        // Host environment exposed to Lua (`zee.*` safe cross-platform helpers)
        let zee_table = lua.create_table()?;
        zee_table.set("version", env!("CARGO_PKG_VERSION"))?;
        let log_fn = lua.create_function(|_, msg: String| {
            eprintln!("[Lua Plugin Log]: {}", msg);
            Ok(())
        })?;
        zee_table.set("log", log_fn)?;
        let format_json_fn = lua.create_function(|_, input: String| {
            let formatted = match serde_json::from_str::<serde_json::Value>(&input) {
                Ok(val) => serde_json::to_string_pretty(&val).unwrap_or(input),
                Err(_) => input,
            };
            Ok(formatted)
        })?;
        zee_table.set("format_json", format_json_fn)?;
        let minify_json_fn = lua.create_function(|_, input: String| {
            let minified = match serde_json::from_str::<serde_json::Value>(&input) {
                Ok(val) => serde_json::to_string(&val).unwrap_or(input),
                Err(_) => input,
            };
            Ok(minified)
        })?;
        zee_table.set("minify_json", minify_json_fn)?;

        // Safe subprocess runner (no shell interpolation, CREATE_NO_WINDOW on Windows)
        let exec_fn = lua.create_function(
            |lua_ctx, (program, args, cwd): (String, Vec<String>, Option<String>)| {
                let mut cmd = std::process::Command::new(&program);
                cmd.args(&args);
                if let Some(dir) = cwd.filter(|d| !d.is_empty()) {
                    cmd.current_dir(dir);
                }
                cmd.stdin(std::process::Stdio::null());
                #[cfg(target_os = "windows")]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x08000000;
                    cmd.creation_flags(CREATE_NO_WINDOW);
                }
                let tbl = lua_ctx.create_table()?;
                match cmd.output() {
                    Ok(output) => {
                        tbl.set("ok", output.status.success())?;
                        tbl.set("code", output.status.code().unwrap_or(-1))?;
                        tbl.set("stdout", String::from_utf8_lossy(&output.stdout).into_owned())?;
                        tbl.set("stderr", String::from_utf8_lossy(&output.stderr).into_owned())?;
                    }
                    Err(e) => {
                        tbl.set("ok", false)?;
                        tbl.set("code", -1)?;
                        tbl.set("stdout", "")?;
                        tbl.set("stderr", e.to_string())?;
                    }
                }
                Ok(tbl)
            },
        )?;
        zee_table.set("exec", exec_fn)?;

        let read_file_fn = lua.create_function(|_, path: String| {
            Ok(fs::read_to_string(path).ok())
        })?;
        zee_table.set("read_file", read_file_fn)?;

        let write_file_fn = lua.create_function(|_, (path, content): (String, String)| {
            match fs::write(&path, content) {
                Ok(()) => Ok((true, None::<String>)),
                Err(e) => Ok((false, Some(e.to_string()))),
            }
        })?;
        zee_table.set("write_file", write_file_fn)?;

        let path_exists_fn = lua.create_function(|_, path: String| {
            Ok(Path::new(&path).exists())
        })?;
        zee_table.set("path_exists", path_exists_fn)?;

        let join_path_fn = lua.create_function(|_, (base, child): (String, String)| {
            Ok(Path::new(&base).join(child).to_string_lossy().into_owned())
        })?;
        zee_table.set("join_path", join_path_fn)?;

        let rel_path_fn = lua.create_function(|_, (root, target): (String, String)| {
            let root_p = Path::new(&root);
            let target_p = Path::new(&target);
            let rel_buf = if let Ok(r) = target_p.strip_prefix(root_p) {
                r.to_path_buf()
            } else if let (Ok(cr), Ok(ct)) = (root_p.canonicalize(), target_p.canonicalize()) {
                ct.strip_prefix(&cr).unwrap_or(target_p).to_path_buf()
            } else {
                target_p.to_path_buf()
            };
            Ok(rel_buf.to_string_lossy().replace('\\', "/"))
        })?;
        zee_table.set("rel_path", rel_path_fn)?;

        let basename_fn = lua.create_function(|_, path: String| {
            let name = Path::new(&path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(path);
            Ok(name)
        })?;
        zee_table.set("basename", basename_fn)?;

        let list_dir_fn = lua.create_function(|lua_ctx, path: String| {
            let tbl = lua_ctx.create_table()?;
            if let Ok(entries) = fs::read_dir(&path) {
                let mut idx = 1usize;
                for entry in entries.flatten() {
                    let entry_path = entry.path();
                    let name = entry
                        .file_name()
                        .to_string_lossy()
                        .into_owned();
                    let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
                    let item = lua_ctx.create_table()?;
                    item.set("name", name)?;
                    item.set("path", entry_path.to_string_lossy().into_owned())?;
                    item.set("is_dir", is_dir)?;
                    tbl.set(idx, item)?;
                    idx += 1;
                }
            }
            Ok(tbl)
        })?;
        zee_table.set("list_dir", list_dir_fn)?;

        let now_fn = lua.create_function(|_, ()| {
            Ok(chrono::Local::now().format("%Y-%m-%d %H:%M").to_string())
        })?;
        zee_table.set("now_formatted", now_fn)?;

        lua.globals().set("zee", zee_table)?;

        // Execute plugin script
        {
            let val: mlua::Value = lua.load(script).eval().context("Failed to evaluate Lua plugin script")?;
            if let mlua::Value::Table(tbl) = val {
                lua.globals().set("__plugin_table", tbl)?;
            }
        }

        Ok(Self {
            manifest,
            script: script.to_string(),
            lua,
        })
    }

    fn resolve_plugin_fn(&self, name: &str) -> Result<mlua::Function<'_>> {
        let globals = self.lua.globals();
        if let Ok(tbl) = globals.get::<_, mlua::Table>("__plugin_table") {
            if let Ok(func) = tbl.get::<_, mlua::Function>(name) {
                return Ok(func);
            }
        }
        if let Ok(func) = globals.get::<_, mlua::Function>(name) {
            return Ok(func);
        }
        anyhow::bail!("Function '{}' not defined in Lua plugin '{}'", name, self.manifest.id)
    }

    fn build_vcs_ctx_table(&self, ctx: &VcsActionContext) -> Result<mlua::Table<'_>> {
        let tbl = self.lua.create_table()?;
        tbl.set("root", ctx.root.as_str())?;
        tbl.set("target_path", ctx.target_path.as_str())?;
        tbl.set("is_root", ctx.is_root)?;
        tbl.set("is_dir", ctx.is_dir)?;
        tbl.set("has_custom_root", ctx.has_custom_root)?;
        tbl.set("is_repo", ctx.is_repo)?;
        tbl.set("lang", ctx.lang.as_str())?;
        Ok(tbl)
    }

    pub fn vcs_status(&self, root: &Path, max_commits: usize) -> Result<VcsStatus> {
        let func = self.resolve_plugin_fn("vcs_status")?;
        let root_str = root.to_string_lossy().into_owned();
        let res: mlua::Table = func.call((root_str, max_commits))?;
        let is_repo: bool = res.get("is_repo").unwrap_or(false);
        let repo_root: String = res.get("repo_root").unwrap_or_default();
        let has_nested_repos: bool = res.get("has_nested_repos").unwrap_or(false);
        let branch: String = res.get("branch").unwrap_or_default();
        let mut commits = Vec::new();
        if let Ok(commits_tbl) = res.get::<_, mlua::Table>("commits") {
            for pair in commits_tbl.sequence_values::<mlua::Table>() {
                if let Ok(item) = pair {
                    commits.push(VcsCommitItem {
                        hash: item.get("hash").unwrap_or_default(),
                        author: item.get("author").unwrap_or_default(),
                        time_ago: item.get("time_ago").unwrap_or_default(),
                        message: item.get("message").unwrap_or_default(),
                    });
                }
            }
        }
        Ok(VcsStatus {
            is_repo,
            repo_root,
            has_nested_repos,
            branch,
            commits,
        })
    }

    pub fn vcs_commit_details(&self, root: &Path, hash: &str) -> Result<String> {
        let func = self.resolve_plugin_fn("vcs_commit_details")?;
        let root_str = root.to_string_lossy().into_owned();
        let (details, err): (Option<String>, Option<String>) = func.call((root_str, hash))?;
        if let Some(e) = err {
            anyhow::bail!("{}", e);
        }
        Ok(details.unwrap_or_default())
    }

    pub fn vcs_actions(&self, ctx: &VcsActionContext) -> Result<Vec<VcsActionItem>> {
        let func = self.resolve_plugin_fn("vcs_actions")?;
        let ctx_tbl = self.build_vcs_ctx_table(ctx)?;
        let res: mlua::Table = func.call(ctx_tbl)?;
        let mut items = Vec::new();
        for pair in res.sequence_values::<mlua::Table>() {
            if let Ok(item) = pair {
                let id: String = item.get("id").unwrap_or_default();
                let label: String = item.get("label").unwrap_or_default();
                if !id.is_empty() && !label.is_empty() {
                    items.push(VcsActionItem { id, label });
                }
            }
        }
        Ok(items)
    }

    pub fn vcs_run(&self, action_id: &str, ctx: &VcsActionContext) -> Result<VcsActionResult> {
        let func = self.resolve_plugin_fn("vcs_run")?;
        let ctx_tbl = self.build_vcs_ctx_table(ctx)?;
        let res: mlua::Table = func.call((action_id, ctx_tbl))?;
        if let Ok(Some(err)) = res.get::<_, Option<String>>("error") {
            anyhow::bail!("{}", err);
        }
        Ok(VcsActionResult {
            title: res.get("title").unwrap_or_default(),
            message: res.get("message").unwrap_or_default(),
            refresh_tree: res.get("refresh_tree").unwrap_or(false),
            reload_buffers: res.get("reload_buffers").unwrap_or(false),
            open_history: res.get("open_history").unwrap_or(false),
        })
    }

    pub fn execute_command(&mut self, command: &str, args: &str) -> Result<String> {
        let globals = self.lua.globals();

        if let Ok(tbl) = globals.get::<_, mlua::Table>("__plugin_table") {
            if let Ok(func) = tbl.get::<_, mlua::Function>("execute_command") {
                let res: mlua::Value = func.call((command, args))?;
                return Self::value_to_string(res);
            }
            if let Ok(func) = tbl.get::<_, mlua::Function>(command) {
                let res: mlua::Value = func.call(args)?;
                return Self::value_to_string(res);
            }
        }

        if let Ok(func) = globals.get::<_, mlua::Function>("execute_command") {
            let res: mlua::Value = func.call((command, args))?;
            return Self::value_to_string(res);
        }

        if let Ok(func) = globals.get::<_, mlua::Function>(command) {
            let res: mlua::Value = func.call(args)?;
            return Self::value_to_string(res);
        }

        anyhow::bail!("Command '{}' not defined in Lua plugin '{}'", command, self.manifest.id)
    }

    pub fn transform_text(&mut self, command: &str, text: &str) -> Result<String> {
        let custom_res = {
            let globals = self.lua.globals();

            let mut out = None;
            if let Ok(tbl) = globals.get::<_, mlua::Table>("__plugin_table") {
                if let Ok(func) = tbl.get::<_, mlua::Function>("transform_text") {
                    let res = func
                        .call::<_, mlua::Value>((command, text))
                        .map_err(|e| anyhow::anyhow!("Lua plugin '{}' error in transform_text: {}", self.manifest.id, e))?;
                    out = Some(Self::value_to_string(res));
                }
            }

            if out.is_none() {
                if let Ok(func) = globals.get::<_, mlua::Function>("transform_text") {
                    let res = func
                        .call::<_, mlua::Value>((command, text))
                        .map_err(|e| anyhow::anyhow!("Lua plugin '{}' error in transform_text: {}", self.manifest.id, e))?;
                    out = Some(Self::value_to_string(res));
                }
            }
            out
        };

        if let Some(res) = custom_res {
            return res;
        }

        self.execute_command(command, text)
    }

    pub fn parse_outline(&mut self, content: &str) -> Result<Vec<OutlineNode>> {
        let globals = self.lua.globals();
        let func = if let Ok(tbl) = globals.get::<_, mlua::Table>("__plugin_table") {
            tbl.get::<_, mlua::Function>("parse_outline")
                .or_else(|_| globals.get::<_, mlua::Function>("parse_outline"))
        } else {
            globals.get::<_, mlua::Function>("parse_outline")
        };

        if let Ok(func) = func {
            let val: mlua::Value = func.call(content)?;
            match val {
                mlua::Value::String(s) => {
                    let json_str = s.to_str()?;
                    let nodes: Vec<OutlineNode> = serde_json::from_str(json_str)?;
                    Ok(nodes)
                }
                _ => Ok(Vec::new()),
            }
        } else {
            Ok(Vec::new())
        }
    }

    fn value_to_string(val: mlua::Value) -> Result<String> {
        match val {
            mlua::Value::String(s) => Ok(s.to_str()?.to_string()),
            mlua::Value::Nil => Ok(String::new()),
            mlua::Value::Integer(i) => Ok(i.to_string()),
            mlua::Value::Number(n) => Ok(n.to_string()),
            mlua::Value::Boolean(b) => Ok(b.to_string()),
            _ => Ok(String::new()),
        }
    }
}

pub const DEFAULT_REGISTRY_URL: &str = "https://raw.githubusercontent.com/kh813/zee-plugins/main/index.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RegistryPlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(rename = "type", default)]
    pub plugin_type: PluginType,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub capabilities: PluginCapabilities,
    #[serde(default)]
    pub experimental: bool,
}

impl RegistryPlugin {
    pub fn is_experimental(&self) -> bool {
        self.experimental
            || self.name.to_lowercase().contains("experimental")
            || self.description.as_ref().map(|d| d.to_lowercase().contains("experimental")).unwrap_or(false)
    }

    /// Returns true if this plugin supplies VCS integration (`capabilities.vcs_provider = true`).
    pub fn is_vcs_provider(&self) -> bool {
        self.capabilities.vcs_provider
    }

    /// Returns the commands to display in the generic GUI `Plugins` menu submenu.
    pub fn gui_plugins_menu_commands(&self) -> &[String] {
        if self.is_vcs_provider() {
            &[]
        } else {
            &self.capabilities.commands
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginRegistryIndex {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub updated_at: Option<String>,
    pub plugins: Vec<RegistryPlugin>,
}

pub struct PluginManager {
    pub lua_plugins: Vec<LuaPlugin>,
}

impl Default for PluginManager {
    fn default() -> Self {
        Self::empty()
    }
}

impl PluginManager {
    pub fn empty() -> Self {
        Self {
            lua_plugins: Vec::new(),
        }
    }

    pub fn new() -> Self {
        let mut manager = Self::empty();
        manager.load_installed_plugins();
        manager
    }

    pub fn plugins_dir() -> Option<PathBuf> {
        crate::config::Config::config_dir().map(|d| d.join("plugins"))
    }

    pub fn all_manifests(&self) -> Vec<PluginManifest> {
        let mut list: Vec<PluginManifest> = self
            .lua_plugins
            .iter()
            .map(|p| p.manifest.clone())
            .collect();

        // Custom Themes
        if let Some(themes_dir) = crate::config::Config::themes_dir() {
            if themes_dir.exists() {
                if let Ok(entries) = fs::read_dir(themes_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml") {
                            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("theme");
                            let (name, author) = if let Ok(content) = fs::read_to_string(&path) {
                                #[derive(Deserialize)]
                                struct SimpleMeta {
                                    #[serde(default)]
                                    name: String,
                                    author: Option<String>,
                                }
                                #[derive(Deserialize)]
                                struct SimpleThemeDoc {
                                    meta: Option<SimpleMeta>,
                                }
                                if let Ok(t) = toml::from_str::<SimpleThemeDoc>(&content) {
                                    if let Some(m) = t.meta {
                                        (
                                            if m.name.is_empty() { stem.to_string() } else { m.name },
                                            m.author,
                                        )
                                    } else {
                                        (stem.to_string(), None)
                                    }
                                } else {
                                    (stem.to_string(), None)
                                }
                            } else {
                                (stem.to_string(), None)
                            };
                            list.push(PluginManifest {
                                id: stem.to_string(),
                                name,
                                version: "1.0.0".to_string(),
                                description: Some("Color scheme theme".to_string()),
                                plugin_type: PluginType::Theme,
                                entry: path.file_name().map(|f| f.to_string_lossy().to_string()),
                                author,
                                homepage: None,
                                languages: Vec::new(),
                                capabilities: PluginCapabilities::default(),
                                ..Default::default()
                            });
                        }
                    }
                }
            }
        }

        // Custom Syntax definitions
        if let Some(syntax_dir) = crate::config::Config::syntax_dir() {
            if syntax_dir.exists() {
                if let Ok(entries) = fs::read_dir(syntax_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml") {
                            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("syntax");
                            let (name, exts) = if let Ok(content) = fs::read_to_string(&path) {
                                #[derive(Deserialize)]
                                struct SimpleSyntaxMeta {
                                    #[serde(default)]
                                    name: String,
                                    #[serde(default)]
                                    extensions: Vec<String>,
                                }
                                #[derive(Deserialize)]
                                struct SimpleSyntaxDoc {
                                    meta: Option<SimpleSyntaxMeta>,
                                }
                                if let Ok(s) = toml::from_str::<SimpleSyntaxDoc>(&content) {
                                    if let Some(m) = s.meta {
                                        (
                                            if m.name.is_empty() { stem.to_string() } else { m.name },
                                            m.extensions,
                                        )
                                    } else {
                                        (stem.to_string(), Vec::new())
                                    }
                                } else {
                                    (stem.to_string(), Vec::new())
                                }
                            } else {
                                (stem.to_string(), Vec::new())
                            };
                            let desc = if exts.is_empty() {
                                "Syntax definition".to_string()
                            } else {
                                format!("Syntax definition for {}", exts.join(", "))
                            };
                            list.push(PluginManifest {
                                id: stem.to_string(),
                                name,
                                version: "1.0.0".to_string(),
                                description: Some(desc),
                                plugin_type: PluginType::Syntax,
                                entry: path.file_name().map(|f| f.to_string_lossy().to_string()),
                                author: None,
                                homepage: None,
                                languages: exts,
                                capabilities: PluginCapabilities::default(),
                                ..Default::default()
                            });
                        }
                    }
                }
            }
        }

        // Custom Locales
        if let Some(locales_dir) = crate::config::Config::locales_dir() {
            if locales_dir.exists() {
                if let Ok(entries) = fs::read_dir(locales_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml") {
                            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("locale");
                            let name = if let Ok(content) = fs::read_to_string(&path) {
                                if let Ok(map) = crate::i18n::I18n::parse_locale_toml(&content) {
                                    map.get("meta.name")
                                        .or_else(|| map.get("language.name"))
                                        .cloned()
                                        .unwrap_or_else(|| format!("Language ({})", stem))
                                } else {
                                    format!("Language ({})", stem)
                                }
                            } else {
                                format!("Language ({})", stem)
                            };
                            list.push(PluginManifest {
                                id: stem.to_string(),
                                name,
                                version: "1.0.0".to_string(),
                                description: Some("UI and menu localization pack".to_string()),
                                plugin_type: PluginType::Locale,
                                entry: path.file_name().map(|f| f.to_string_lossy().to_string()),
                                author: None,
                                homepage: None,
                                languages: vec![stem.to_string()],
                                capabilities: PluginCapabilities::default(),
                                ..Default::default()
                            });
                        }
                    }
                }
            }
        }

        list
    }

    /// Returns true if any installed Lua plugin provides VCS integration (`vcs_provider = true`).
    pub fn has_vcs_provider(&self) -> bool {
        self.lua_plugins.iter().any(|p| p.manifest.is_vcs_provider())
    }

    /// Returns a `Send + Sync` clone of the first active VCS provider plugin's source so
    /// frontends can run VCS queries/actions on background worker threads.
    pub fn vcs_plugin_source(&self) -> Option<VcsPluginSource> {
        self.lua_plugins
            .iter()
            .find(|p| p.manifest.is_vcs_provider())
            .map(|p| VcsPluginSource {
                manifest: p.manifest.clone(),
                script: p.script.clone(),
            })
    }

    pub fn is_empty(&self) -> bool {
        self.lua_plugins.is_empty()
    }

    pub fn load_installed_plugins(&mut self) {
        if let Some(plugins_dir) = Self::plugins_dir() {
            if plugins_dir.exists() {
                if let Ok(entries) = fs::read_dir(plugins_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_dir() {
                            let _ = self.load_plugin_dir(&path);
                        } else if path.extension().and_then(|e| e.to_str()) == Some("lua") {
                            let _ = self.load_standalone_lua(&path);
                        }
                    }
                }
            }
        }
    }

    pub fn load_plugin_dir(&mut self, dir: &Path) -> Result<()> {
        let manifest_path = dir.join("plugin.toml");

        let manifest: PluginManifest = if manifest_path.exists() {
            let manifest_str = fs::read_to_string(&manifest_path)?;
            toml::from_str(&manifest_str)?
        } else {
            let id = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "unnamed_plugin".to_string());
            PluginManifest {
                id: id.clone(),
                name: id,
                version: "0.1.0".to_string(),
                description: None,
                plugin_type: PluginType::Lua,
                entry: None,
                author: None,
                homepage: None,
                languages: Vec::new(),
                capabilities: PluginCapabilities {
                    outline_provider: true,
                    vcs_provider: false,
                    commands: Vec::new(),
                },
                ..Default::default()
            }
        };

        // Ignore legacy/unsupported plugin directories (e.g. leftover `.wasm`-only folders)
        if manifest.plugin_type != PluginType::Lua {
            return Ok(());
        }

        let entry_file = manifest.entry.as_deref().unwrap_or("init.lua");
        Self::validate_safe_plugin_name(entry_file, "plugin entry")?;
        let target_lua = dir.join(entry_file);
        if !target_lua.exists() {
            return Ok(());
        }

        let script = fs::read_to_string(&target_lua)?;
        let plugin = LuaPlugin::load_from_str(manifest, &script)?;
        self.lua_plugins.push(plugin);

        Ok(())
    }

    pub fn load_standalone_lua(&mut self, path: &Path) -> Result<()> {
        let id = path
            .file_stem()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "unnamed".to_string());

        let script = fs::read_to_string(path)?;
        let manifest = PluginManifest {
            id: id.clone(),
            name: id,
            version: "0.1.0".to_string(),
            description: None,
            plugin_type: PluginType::Lua,
            entry: None,
            author: None,
            homepage: None,
            languages: Vec::new(),
            capabilities: PluginCapabilities {
                outline_provider: false,
                vcs_provider: false,
                commands: Vec::new(),
            },
            ..Default::default()
        };

        let plugin = LuaPlugin::load_from_str(manifest, &script)?;
        self.lua_plugins.push(plugin);
        Ok(())
    }

    pub fn parse_outline(&mut self, lang_or_ext: &str, content: &str) -> Option<Vec<OutlineNode>> {
        let lang = lang_or_ext.to_lowercase();
        for plugin in &mut self.lua_plugins {
            if plugin.manifest.capabilities.outline_provider
                && (plugin.manifest.languages.is_empty()
                    || plugin
                        .manifest
                        .languages
                        .iter()
                        .any(|l| l.to_lowercase() == lang))
            {
                if let Ok(nodes) = plugin.parse_outline(content) {
                    if !nodes.is_empty() {
                        return Some(nodes);
                    }
                }
            }
        }

        None
    }

    pub fn execute_command(&mut self, command: &str, args: &str) -> Option<String> {
        for plugin in &mut self.lua_plugins {
            if plugin.manifest.capabilities.commands.is_empty()
                || plugin.manifest.capabilities.commands.iter().any(|c| c == command)
            {
                if let Ok(res) = plugin.execute_command(command, args) {
                    return Some(res);
                }
            }
        }

        None
    }

    pub fn transform_text(&mut self, command: &str, text: &str) -> Option<String> {
        for plugin in &mut self.lua_plugins {
            if plugin.manifest.capabilities.commands.is_empty()
                || plugin.manifest.capabilities.commands.iter().any(|c| c == command)
            {
                if let Ok(res) = plugin.transform_text(command, text) {
                    return Some(res);
                }
            }
        }

        // Built-in fallback transforms when no plugin handled the command
        match command {
            "sort_lines" => {
                let mut lines: Vec<&str> = text.lines().collect();
                lines.sort();
                Some(lines.join("\n"))
            }
            "reverse_lines" => {
                let mut lines: Vec<&str> = text.lines().collect();
                lines.reverse();
                Some(lines.join("\n"))
            }
            "format_json" => {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
                    Some(serde_json::to_string_pretty(&val).unwrap_or_else(|_| text.to_string()))
                } else {
                    Some(text.to_string())
                }
            }
            "minify_json" => {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
                    Some(serde_json::to_string(&val).unwrap_or_else(|_| text.to_string()))
                } else {
                    Some(text.to_string())
                }
            }
            "to_uppercase" => Some(text.to_uppercase()),
            "to_lowercase" => Some(text.to_lowercase()),
            _ => None,
        }
    }

    pub fn install_plugin_from_path(src: &Path) -> Result<String> {
        let plugins_dir = Self::plugins_dir().context("Could not determine plugins directory")?;
        fs::create_dir_all(&plugins_dir)?;

        let filename = src.file_name().context("Invalid source filename")?;
        let filename_str = filename.to_string_lossy().to_string();

        if src.is_file() {
            if src
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("wasm"))
            {
                anyhow::bail!(
                    "WebAssembly (.wasm) plugins are no longer supported; please use Lua (.lua) plugins."
                );
            }
            if src.extension().and_then(|e| e.to_str()) == Some("toml") {
                if let Ok(content) = fs::read_to_string(src) {
                    let is_syntax = toml::from_str::<crate::syntax::SyntaxDefinition>(&content).is_ok()
                        || content.contains("[[rule]]")
                        || (content.contains("[meta]") && content.contains("extensions"));
                    let is_theme = toml::from_str::<crate::theme::Theme>(&content).is_ok()
                        || content.contains("[editor]")
                        || content.contains("[ui]")
                        || (content.contains("[meta]") && (content.contains("background") || content.contains("foreground") || content.contains("bg = ")));
                    let is_locale = content.contains("menu.") || content.contains("[menu") || content.contains("[dialog");

                    if is_theme {
                        let themes_dir = crate::config::Config::themes_dir().context("Could not determine themes directory")?;
                        fs::create_dir_all(&themes_dir)?;
                        let dest = themes_dir.join(filename);
                        fs::copy(src, &dest)?;
                        return Ok(filename_str);
                    } else if is_syntax {
                        let syntax_dir = crate::config::Config::syntax_dir().context("Could not determine syntax directory")?;
                        fs::create_dir_all(&syntax_dir)?;
                        let dest = syntax_dir.join(filename);
                        fs::copy(src, &dest)?;
                        return Ok(filename_str);
                    } else if is_locale {
                        let locales_dir = crate::config::Config::locales_dir().context("Could not determine locales directory")?;
                        fs::create_dir_all(&locales_dir)?;
                        let dest = locales_dir.join(filename);
                        fs::copy(src, &dest)?;
                        return Ok(filename_str);
                    }
                }
            }
            let dest = plugins_dir.join(filename);
            fs::copy(src, &dest)?;
            Ok(filename_str)
        } else if src.is_dir() {
            let dest_dir = plugins_dir.join(filename);
            Self::copy_dir_recursive(src, &dest_dir)?;
            Ok(filename_str)
        } else {
            Err(anyhow::anyhow!("Source path is neither a file nor a directory"))
        }
    }

    fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let src_path = entry.path();
            let dst_path = dst.join(entry.file_name());
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                Self::copy_dir_recursive(&src_path, &dst_path)?;
            } else if file_type.is_file() {
                fs::copy(&src_path, &dst_path)?;
            }
        }
        Ok(())
    }

    /// Normalize a repository URL (e.g. GitHub URL or raw JSON URL) to an index.json URL
    pub fn normalize_registry_index_url(repo_or_url: &str) -> String {
        let trimmed = repo_or_url.trim().trim_end_matches('/');
        if trimmed.ends_with(".json") {
            return trimmed.to_string();
        }
        // Handle https://github.com/owner/repo
        if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
            let clean = rest.trim_end_matches(".git").trim_matches('/');
            let parts: Vec<&str> = clean.split('/').collect();
            if parts.len() >= 2 {
                return format!("https://raw.githubusercontent.com/{}/{}/main/index.json", parts[0], parts[1]);
            }
        }
        // Handle http://github.com/owner/repo
        if let Some(rest) = trimmed.strip_prefix("http://github.com/") {
            let clean = rest.trim_end_matches(".git").trim_matches('/');
            let parts: Vec<&str> = clean.split('/').collect();
            if parts.len() >= 2 {
                return format!("https://raw.githubusercontent.com/{}/{}/main/index.json", parts[0], parts[1]);
            }
        }
        // Handle git@github.com:owner/repo
        if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
            let clean = rest.trim_end_matches(".git").trim_matches('/');
            let parts: Vec<&str> = clean.split('/').collect();
            if parts.len() >= 2 {
                return format!("https://raw.githubusercontent.com/{}/{}/main/index.json", parts[0], parts[1]);
            }
        }
        // Handle owner/repo shorthand (e.g. "kh813/zee-plugins")
        if !trimmed.contains("://") && !trimmed.contains(' ') {
            let parts: Vec<&str> = trimmed.split('/').collect();
            if parts.len() == 2 {
                return format!("https://raw.githubusercontent.com/{}/{}/main/index.json", parts[0], parts[1]);
            }
        }
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return format!("{}/index.json", trimmed);
        }
        trimmed.to_string()
    }

    /// Derive short repository display name (e.g. "kh813/zee-plugins" or domain/path)
    pub fn repo_display_name(url: &str) -> String {
        let trimmed = url.trim().trim_end_matches('/');
        if let Some(rest) = trimmed.strip_prefix("https://raw.githubusercontent.com/") {
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() >= 2 {
                return format!("{}/{}", parts[0], parts[1]);
            }
        }
        if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
            let clean = rest.trim_end_matches(".git").trim_matches('/');
            return clean.to_string();
        }
        if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
            let clean = rest.trim_end_matches(".git").trim_matches('/');
            return clean.to_string();
        }
        if let Some(rest) = trimmed.strip_prefix("https://") {
            return rest.to_string();
        }
        if let Some(rest) = trimmed.strip_prefix("http://") {
            return rest.to_string();
        }
        trimmed.to_string()
    }

    /// Derive plugin download base URL from index URL and plugin ID (defaults to Lua plugin path).
    pub fn derive_plugin_base_url(index_url: &str, plugin_id: &str) -> String {
        Self::derive_plugin_base_url_for_type(index_url, plugin_id, &PluginType::Lua)
    }

    /// Derive plugin download base URL from index URL, plugin ID, and plugin type so
    /// Theme/Syntax/Locale entries resolve to `themes/`, `syntax/`, `locales/` rather than `plugins/{id}`.
    pub fn derive_plugin_base_url_for_type(
        index_url: &str,
        plugin_id: &str,
        plugin_type: &PluginType,
    ) -> String {
        let repo_base = if let Some(base) = index_url.strip_suffix("/index.json") {
            base
        } else if let Some(idx) = index_url.rfind('/') {
            &index_url[..idx]
        } else {
            "https://raw.githubusercontent.com/kh813/zee-plugins/main"
        };
        match plugin_type {
            PluginType::Theme => format!("{}/themes", repo_base),
            PluginType::Syntax => format!("{}/syntax", repo_base),
            PluginType::Locale => format!("{}/locales", repo_base),
            PluginType::Lua | PluginType::Unsupported => {
                format!("{}/plugins/{}", repo_base, plugin_id)
            }
        }
    }

    /// Filters out deprecated or unrecognized plugin types (e.g. legacy `"wasm"` entries in
    /// external `index.json` catalogs) so they do not appear as broken items in the UI.
    pub fn filter_supported_registry_plugins(plugins: Vec<RegistryPlugin>) -> Vec<RegistryPlugin> {
        plugins
            .into_iter()
            .filter(|p| p.plugin_type != PluginType::Unsupported)
            .collect()
    }

    /// Fetch the plugin catalog from a single registry URL
    pub fn fetch_registry(registry_url: Option<&str>) -> Result<PluginRegistryIndex> {
        let raw_url = registry_url.unwrap_or(DEFAULT_REGISTRY_URL);
        let normalized = Self::normalize_registry_index_url(raw_url);
        let resp = ureq::get(&normalized)
            .set("User-Agent", "zee-editor")
            .timeout(std::time::Duration::from_secs(10))
            .call()
            .context(format!("Failed to fetch plugin registry from {}", normalized))?;

        let mut index: PluginRegistryIndex = resp.into_json()
            .context("Failed to parse registry index JSON")?;
        index.plugins = Self::filter_supported_registry_plugins(index.plugins);
        Ok(index)
    }

    /// Fetch registry indices from multiple URLs and combine the results.
    pub fn fetch_registries(registry_sources: &[String]) -> Result<Vec<RegistryPlugin>> {
        let mut all_plugins = Vec::new();
        let mut errors = Vec::new();
        let mut seen_ids = std::collections::HashSet::new();

        let sources: Vec<String> = if registry_sources.is_empty() {
            vec![DEFAULT_REGISTRY_URL.to_string()]
        } else {
            registry_sources.to_vec()
        };

        for source in &sources {
            let index_url = Self::normalize_registry_index_url(source);
            let display_repo = Self::repo_display_name(source);
            match Self::fetch_registry(Some(&index_url)) {
                Ok(index) => {
                    for mut plugin in index.plugins {
                        plugin.repository = Some(display_repo.clone());
                        if plugin.download_url.is_none() {
                            plugin.download_url = Some(Self::derive_plugin_base_url_for_type(
                                &index_url,
                                &plugin.id,
                                &plugin.plugin_type,
                            ));
                        }
                        if seen_ids.insert(plugin.id.clone()) {
                            all_plugins.push(plugin);
                        }
                    }
                }
                Err(e) => {
                    errors.push(format!("{}: {}", display_repo, e));
                }
            }
        }

        if all_plugins.is_empty() && !errors.is_empty() {
            return Err(anyhow::anyhow!("Failed to fetch plugins:\n{}", errors.join("\n")));
        }

        Ok(all_plugins)
    }

    /// Compare two version strings. Returns true if `candidate` is strictly newer than `installed`.
    /// Supports SemVer (including `-prerelease` precedence & `+build` metadata) and CalVer / Date-based versions.
    pub fn is_newer_version(installed: &str, candidate: &str) -> bool {
        fn clean(s: &str) -> &str {
            let trimmed = s.trim().trim_start_matches(|c| c == 'v' || c == 'V');
            trimmed.split('+').next().unwrap_or(trimmed)
        }
        fn split_core_and_pre(s: &str) -> (Vec<u64>, Option<&str>) {
            let s = clean(s);
            let (core_str, pre) = match s.split_once('-') {
                Some((c, p)) if !p.is_empty() => (c, Some(p)),
                _ => (s, None),
            };
            let nums: Vec<u64> = core_str
                .split(|c: char| c == '.' || c == '_')
                .filter(|p| !p.is_empty())
                .filter_map(|p| p.parse::<u64>().ok())
                .collect();
            (nums, pre)
        }
        fn cmp_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
            let a_parts: Vec<&str> = a.split('.').collect();
            let b_parts: Vec<&str> = b.split('.').collect();
            for (ap, bp) in a_parts.iter().zip(b_parts.iter()) {
                let ord = match (ap.parse::<u64>(), bp.parse::<u64>()) {
                    (Ok(an), Ok(bn)) => an.cmp(&bn),
                    (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                    (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                    (Err(_), Err(_)) => ap.cmp(bp),
                };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            a_parts.len().cmp(&b_parts.len())
        }

        let (inst_parts, inst_pre) = split_core_and_pre(installed);
        let (cand_parts, cand_pre) = split_core_and_pre(candidate);

        if !inst_parts.is_empty() && !cand_parts.is_empty() {
            let max_len = inst_parts.len().max(cand_parts.len());
            for i in 0..max_len {
                let inst = inst_parts.get(i).copied().unwrap_or(0);
                let cand = cand_parts.get(i).copied().unwrap_or(0);
                if cand > inst {
                    return true;
                } else if cand < inst {
                    return false;
                }
            }
            match (inst_pre, cand_pre) {
                (None, None) => false,
                (None, Some(_)) => false, // pre-release is older than stable
                (Some(_), None) => true,  // stable is newer than pre-release
                (Some(ip), Some(cp)) => cmp_prerelease(cp, ip) == std::cmp::Ordering::Greater,
            }
        } else {
            // Fallback to lexicographical comparison
            clean(candidate) > clean(installed)
        }
    }

    /// Install a plugin by ID from online registries
    pub fn install_from_registry(
        plugin_id: &str,
        registry_url: Option<&str>,
        configured_sources: Option<&[String]>,
    ) -> Result<()> {
        Self::validate_safe_plugin_name(plugin_id, "plugin id")?;
        let target_plugin = if let Some(url) = registry_url {
            let index_url = Self::normalize_registry_index_url(url);
            let registry = Self::fetch_registry(Some(&index_url))?;
            let mut found = registry.plugins.into_iter().find(|p| p.id == plugin_id)
                .ok_or_else(|| anyhow::anyhow!("Plugin '{}' not found in registry", plugin_id))?;
            if found.download_url.is_none() {
                found.download_url = Some(Self::derive_plugin_base_url_for_type(
                    &index_url,
                    &found.id,
                    &found.plugin_type,
                ));
            }
            found
        } else {
            let default_sources = crate::config::default_plugin_registries();
            let sources = configured_sources.unwrap_or(&default_sources);
            let plugins = Self::fetch_registries(sources)?;
            plugins.into_iter().find(|p| p.id == plugin_id)
                .ok_or_else(|| anyhow::anyhow!("Plugin '{}' not found in configured registries", plugin_id))?
        };

        Self::validate_safe_plugin_name(&target_plugin.id, "plugin id")?;
        if let Some(ref entry_name) = target_plugin.entry {
            Self::validate_safe_plugin_name(entry_name, "plugin entry filename")?;
        }

        match target_plugin.plugin_type {
            PluginType::Theme => {
                let themes_dir = crate::config::Config::themes_dir()
                    .context("Could not determine themes directory")?;
                fs::create_dir_all(&themes_dir)?;

                let filename = target_plugin.entry.clone().unwrap_or_else(|| format!("{}.toml", target_plugin.id));
                let dest = themes_dir.join(&filename);

                let file_url = if let Some(ref dl) = target_plugin.download_url {
                    if dl.ends_with(".toml") {
                        dl.clone()
                    } else {
                        format!("{}/{}", dl.trim_end_matches('/'), filename)
                    }
                } else {
                    format!("https://raw.githubusercontent.com/kh813/zee-plugins/main/themes/{}", filename)
                };

                let resp = ureq::get(&file_url)
                    .set("User-Agent", "zee-editor")
                    .timeout(std::time::Duration::from_secs(15))
                    .call()
                    .context(format!("Failed to download theme file from '{}'", file_url))?;
                let mut reader = resp.into_reader();
                let mut file = fs::File::create(&dest)?;
                std::io::copy(&mut reader, &mut file)?;
                Ok(())
            }
            PluginType::Syntax => {
                let syntax_dir = crate::config::Config::syntax_dir()
                    .context("Could not determine syntax directory")?;
                fs::create_dir_all(&syntax_dir)?;

                let filename = target_plugin.entry.clone().unwrap_or_else(|| format!("{}.toml", target_plugin.id));
                let dest = syntax_dir.join(&filename);

                let file_url = if let Some(ref dl) = target_plugin.download_url {
                    if dl.ends_with(".toml") {
                        dl.clone()
                    } else {
                        format!("{}/{}", dl.trim_end_matches('/'), filename)
                    }
                } else {
                    format!("https://raw.githubusercontent.com/kh813/zee-plugins/main/syntax/{}", filename)
                };

                let resp = ureq::get(&file_url)
                    .set("User-Agent", "zee-editor")
                    .timeout(std::time::Duration::from_secs(15))
                    .call()
                    .context(format!("Failed to download syntax file from '{}'", file_url))?;
                let mut reader = resp.into_reader();
                let mut file = fs::File::create(&dest)?;
                std::io::copy(&mut reader, &mut file)?;
                Ok(())
            }
            PluginType::Locale => {
                let locales_dir = crate::config::Config::locales_dir()
                    .context("Could not determine locales directory")?;
                fs::create_dir_all(&locales_dir)?;

                let filename = target_plugin.entry.clone().unwrap_or_else(|| format!("{}.toml", target_plugin.id));
                let dest = locales_dir.join(&filename);

                let file_url = if let Some(ref dl) = target_plugin.download_url {
                    if dl.ends_with(".toml") {
                        dl.clone()
                    } else {
                        format!("{}/{}", dl.trim_end_matches('/'), filename)
                    }
                } else {
                    format!("https://raw.githubusercontent.com/kh813/zee-plugins/main/locales/{}", filename)
                };

                let resp = ureq::get(&file_url)
                    .set("User-Agent", "zee-editor")
                    .timeout(std::time::Duration::from_secs(15))
                    .call()
                    .context(format!("Failed to download locale file from '{}'", file_url))?;
                let mut reader = resp.into_reader();
                let mut file = fs::File::create(&dest)?;
                std::io::copy(&mut reader, &mut file)?;
                Ok(())
            }
            PluginType::Lua => {
                let plugins_dir = Self::plugins_dir().context("Could not determine plugins directory")?;
                let target_dir = plugins_dir.join(&target_plugin.id);
                fs::create_dir_all(&target_dir)?;

                let base_download_url = target_plugin.download_url
                    .unwrap_or_else(|| format!("https://raw.githubusercontent.com/kh813/zee-plugins/main/plugins/{}", target_plugin.id));

                // 1. Download plugin.toml
                let toml_url = format!("{}/plugin.toml", base_download_url.trim_end_matches('/'));
                if let Ok(resp) = ureq::get(&toml_url).set("User-Agent", "zee-editor").timeout(std::time::Duration::from_secs(10)).call() {
                    let mut reader = resp.into_reader();
                    let mut file = fs::File::create(target_dir.join("plugin.toml"))?;
                    std::io::copy(&mut reader, &mut file)?;
                }

                // 2. Download Lua entry script
                let entry_filename = target_plugin
                    .entry
                    .clone()
                    .unwrap_or_else(|| "init.lua".to_string());

                let entry_url = format!("{}/{}", base_download_url.trim_end_matches('/'), entry_filename);
                let resp = ureq::get(&entry_url)
                    .set("User-Agent", "zee-editor")
                    .timeout(std::time::Duration::from_secs(15))
                    .call()
                    .context(format!("Failed to download plugin entry file '{}'", entry_filename))?;
                let mut reader = resp.into_reader();
                let mut file = fs::File::create(target_dir.join(&entry_filename))?;
                std::io::copy(&mut reader, &mut file)?;

                Ok(())
            }
            PluginType::Unsupported => {
                anyhow::bail!(
                    "Plugin '{}' uses an unsupported legacy plugin type (only Lua, Theme, Syntax, and Locale plugins are supported)",
                    target_plugin.id
                )
            }
        }
    }

    fn validate_safe_plugin_name(name: &str, label: &str) -> Result<()> {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed == "."
            || trimmed == ".."
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains('\0')
            || trimmed.contains(':')
        {
            anyhow::bail!("Invalid {} '{}': path separators or traversal segments are not allowed", label, name);
        }
        Ok(())
    }

    pub fn uninstall_plugin_by_id(id: &str) -> Result<bool> {
        Self::validate_safe_plugin_name(id, "plugin id")?;
        let mut removed = false;

        // 1. Check plugins_dir
        if let Some(plugins_dir) = Self::plugins_dir() {
            if plugins_dir.exists() {
                let wasm_file = plugins_dir.join(format!("{}.wasm", id));
                if wasm_file.exists() {
                    let _ = fs::remove_file(&wasm_file);
                    removed = true;
                }

                let lua_file = plugins_dir.join(format!("{}.lua", id));
                if lua_file.exists() {
                    let _ = fs::remove_file(&lua_file);
                    removed = true;
                }

                let plugin_dir = plugins_dir.join(id);
                if plugin_dir.exists() {
                    let _ = fs::remove_dir_all(&plugin_dir);
                    removed = true;
                }

                if let Ok(entries) = fs::read_dir(&plugins_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_dir() {
                            let toml_path = path.join("plugin.toml");
                            if toml_path.exists() {
                                if let Ok(content) = fs::read_to_string(&toml_path) {
                                    if let Ok(manifest) = toml::from_str::<PluginManifest>(&content) {
                                        if manifest.id == id {
                                            let _ = fs::remove_dir_all(&path);
                                            removed = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Check themes_dir
        if let Some(themes_dir) = crate::config::Config::themes_dir() {
            if themes_dir.exists() {
                let direct_file = themes_dir.join(format!("{}.toml", id));
                if direct_file.exists() {
                    let _ = fs::remove_file(&direct_file);
                    removed = true;
                }
                if let Ok(entries) = fs::read_dir(&themes_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml") {
                            if let Ok(content) = fs::read_to_string(&path) {
                                if let Ok(theme) = toml::from_str::<crate::theme::Theme>(&content) {
                                    if theme.meta.name.eq_ignore_ascii_case(id) || theme.meta.name.replace(' ', "-").eq_ignore_ascii_case(id) {
                                        let _ = fs::remove_file(&path);
                                        removed = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 3. Check syntax_dir
        if let Some(syntax_dir) = crate::config::Config::syntax_dir() {
            if syntax_dir.exists() {
                let direct_file = syntax_dir.join(format!("{}.toml", id));
                if direct_file.exists() {
                    let _ = fs::remove_file(&direct_file);
                    removed = true;
                }
                if let Ok(entries) = fs::read_dir(&syntax_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml") {
                            if let Ok(content) = fs::read_to_string(&path) {
                                if let Ok(syntax) = toml::from_str::<crate::syntax::SyntaxDefinition>(&content) {
                                    if syntax.meta.name.eq_ignore_ascii_case(id) {
                                        let _ = fs::remove_file(&path);
                                        removed = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 4. Check locales_dir
        if let Some(locales_dir) = crate::config::Config::locales_dir() {
            if locales_dir.exists() {
                let direct_file = locales_dir.join(format!("{}.toml", id));
                if direct_file.exists() {
                    let _ = fs::remove_file(&direct_file);
                    removed = true;
                }
            }
        }

        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_plugin_manager_creation() {
        let manager = PluginManager::empty();
        assert!(manager.is_empty());
    }

    #[test]
    fn test_plugin_manifest_deserialization() {
        let toml_str = r#"
id = "markdown-outline"
name = "Markdown Outline"
version = "0.1.0"
description = "Extracts headings from markdown"
languages = ["markdown", "md"]

[capabilities]
outline_provider = true
commands = ["outline.refresh"]
"#;
        let manifest: PluginManifest = toml::from_str(toml_str).unwrap();
        assert_eq!(manifest.id, "markdown-outline");
        assert_eq!(manifest.languages, vec!["markdown", "md"]);
        assert!(manifest.capabilities.outline_provider);
        assert_eq!(manifest.capabilities.commands, vec!["outline.refresh"]);
    }

    #[test]
    fn test_load_and_run_text_tools_lua_plugin() {
        // 1. Self-contained test exercising Lua host JSON helpers (`zee.format_json`,
        //    `zee.minify_json`), text transforms, and `parse_outline`.
        let temp_dir = std::env::temp_dir().join(format!("zee_test_text_tools_lua_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        fs::write(
            temp_dir.join("plugin.toml"),
            r#"
id = "text-tools"
name = "Standard Text Tools"
version = "0.2.0"
type = "lua"
entry = "init.lua"
languages = ["markdown", "md", "json", "txt"]

[capabilities]
outline_provider = true
commands = ["format_json", "minify_json", "sort_lines", "reverse_lines", "to_uppercase", "to_lowercase"]
"#,
        )
        .unwrap();

        fs::write(
            temp_dir.join("init.lua"),
            r#"
local M = {}
function M.parse_outline(content)
    return '[{"title":"Chapter 1","level":1,"line":0,"children":[{"title":"Sub 1.1","level":2,"line":5,"children":[],"is_expanded":true}],"is_expanded":true},{"title":"Chapter 2","level":1,"line":7,"children":[],"is_expanded":true}]'
end
function M.transform_text(cmd, text)
    if cmd == "format_json" then
        return zee.format_json(text)
    elseif cmd == "minify_json" then
        return zee.minify_json(text)
    elseif cmd == "to_uppercase" then
        return string.upper(text)
    elseif cmd == "to_lowercase" then
        return string.lower(text)
    end
    return text
end
return M
"#,
        )
        .unwrap();

        let mut manager = PluginManager::default();
        manager.load_plugin_dir(&temp_dir).unwrap();
        assert_eq!(manager.lua_plugins.len(), 1);

        let outline = manager.parse_outline("markdown", "# Chapter 1\n").unwrap();
        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].title, "Chapter 1");
        assert_eq!(outline[0].children[0].title, "Sub 1.1");

        let formatted = manager.transform_text("format_json", r#"{"name":"zee","fast":true}"#).unwrap();
        assert!(formatted.contains("\n  \"name\": \"zee\""));
        assert_eq!(manager.transform_text("minify_json", "{ \"a\" : 1 }").unwrap(), "{\"a\":1}");
        assert_eq!(manager.transform_text("format_json", "not json").unwrap(), "not json");
        assert_eq!(manager.transform_text("to_uppercase", "hello").unwrap(), "HELLO");
        assert_eq!(manager.transform_text("to_lowercase", "HELLO").unwrap(), "hello");

        let _ = fs::remove_dir_all(&temp_dir);

        // 2. When the sibling `zee-plugins` repo checkout is available locally, also validate
        //    the real `plugins/text-tools` Lua plugin end-to-end.
        let real_plugin_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../zee-plugins/plugins/text-tools");
        if real_plugin_dir.join("init.lua").exists() {
            let mut real_mgr = PluginManager::default();
            real_mgr.load_plugin_dir(&real_plugin_dir).unwrap();
            assert_eq!(real_mgr.lua_plugins.len(), 1);

            let md_content = "# Chapter 1\nContent 1\n```\n# Ignored Inside Fence\n```\n## Sub 1.1\nContent 1.1\n# Chapter 2\n";
            let real_outline = real_mgr.parse_outline("markdown", md_content).unwrap();
            assert_eq!(real_outline.len(), 2);
            assert_eq!(real_outline[0].title, "Chapter 1");
            assert_eq!(real_outline[0].children.len(), 1);
            assert_eq!(real_outline[0].children[0].title, "Sub 1.1");
            assert_eq!(real_outline[1].title, "Chapter 2");

            assert_eq!(real_mgr.transform_text("sort_lines", "zebra\napple\ncat\nbanana").unwrap(), "apple\nbanana\ncat\nzebra");
            assert_eq!(real_mgr.transform_text("reverse_lines", "1\n2\n3").unwrap(), "3\n2\n1");
            assert_eq!(real_mgr.transform_text("to_camel_case", "hello_world_text").unwrap(), "helloWorldText");
            assert_eq!(real_mgr.transform_text("to_snake_case", "HelloWorldText").unwrap(), "hello_world_text");
        }
    }

    #[test]
    fn test_legacy_wasm_registry_entries_are_filtered_and_wasm_install_rejected() {
        // 1. External registry JSON containing legacy "type": "wasm" must parse without error
        //    and be filtered out by filter_supported_registry_plugins().
        let legacy_index_json = r#"{
            "version": 1,
            "plugins": [
                {
                    "id": "git-easy",
                    "name": "Git Easy",
                    "version": "1.0.0",
                    "type": "lua"
                },
                {
                    "id": "legacy-wasm-plugin",
                    "name": "Legacy WASM",
                    "version": "0.1.9",
                    "type": "wasm"
                },
                {
                    "id": "nord-theme",
                    "name": "Nord",
                    "version": "1.0.0",
                    "type": "theme"
                }
            ]
        }"#;

        let index: PluginRegistryIndex = serde_json::from_str(legacy_index_json)
            .expect("Registry JSON with legacy wasm entry must deserialize cleanly");
        assert_eq!(index.plugins.len(), 3);
        assert_eq!(index.plugins[1].plugin_type, PluginType::Unsupported);

        let supported = PluginManager::filter_supported_registry_plugins(index.plugins);
        assert_eq!(supported.len(), 2);
        assert!(supported.iter().all(|p| p.id != "legacy-wasm-plugin"));

        // 2. Legacy plugin directory containing only plugin.wasm is safely ignored on load
        let temp_dir = std::env::temp_dir().join(format!("zee_test_legacy_wasm_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        let legacy_wasm_file = temp_dir.join("plugin.wasm");
        fs::write(&legacy_wasm_file, b"\0asm\x01\x00\x00\x00").unwrap();
        fs::write(
            temp_dir.join("plugin.toml"),
            "id = \"legacy\"\nname = \"Legacy\"\nversion = \"0.1.0\"\ntype = \"wasm\"\n",
        )
        .unwrap();

        let mut manager = PluginManager::empty();
        assert!(manager.load_plugin_dir(&temp_dir).is_ok());
        assert!(manager.is_empty());

        // 3. Attempting to install a standalone .wasm file returns a clear error
        let install_err = PluginManager::install_plugin_from_path(&legacy_wasm_file);
        assert!(install_err.is_err(), "Installing a .wasm file must be rejected");
        assert!(
            install_err.unwrap_err().to_string().contains("no longer supported"),
            "Error message must explain that .wasm plugins are no longer supported"
        );

        let _ = fs::remove_dir_all(&temp_dir);

        // 4. Structural guard: workspace and zee-core Cargo.toml must not reintroduce wasmtime/wasmi
        let workspace_toml = include_str!("../../../Cargo.toml");
        let core_toml = include_str!("../Cargo.toml");
        assert!(
            !workspace_toml.contains("wasmtime") && !workspace_toml.contains("wasmi"),
            "Workspace Cargo.toml must not depend on wasmtime/wasmi"
        );
        assert!(
            !core_toml.contains("dep:wasmtime") && !core_toml.contains("dep:wasmi"),
            "zee-core Cargo.toml must not depend on wasmtime/wasmi"
        );
    }

    #[test]
    fn test_load_and_run_lua_plugin() {
        let manifest = PluginManifest {
            id: "test-lua".to_string(),
            name: "Test Lua Plugin".to_string(),
            version: "0.1.0".to_string(),
            description: Some("Lua test plugin".to_string()),
            plugin_type: PluginType::Lua,
            entry: Some("init.lua".to_string()),
            author: Some("kh813".to_string()),
            homepage: None,
            languages: vec!["*".to_string()],
            capabilities: PluginCapabilities {
                outline_provider: false,
                vcs_provider: false,
                commands: vec!["custom_reverse".to_string(), "custom_shout".to_string()],
            },
            ..Default::default()
        };

        let lua_script = r#"
            local M = {}
            function M.execute_command(cmd, text)
                if cmd == "custom_reverse" then
                    return string.reverse(text)
                elseif cmd == "custom_shout" then
                    return string.upper(text) .. "!!!"
                end
                return text
            end
            return M
        "#;

        let mut plugin = LuaPlugin::load_from_str(manifest, lua_script).unwrap();
        let res1 = plugin.execute_command("custom_reverse", "hello world").unwrap();
        assert_eq!(res1, "dlrow olleh");

        let res2 = plugin.transform_text("custom_shout", "zee editor").unwrap();
        assert_eq!(res2, "ZEE EDITOR!!!");
    }

    #[test]
    fn test_lua_plugin_directory_workflow() {
        let _lock = crate::config::TEST_MUTEX.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_lua_dir_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let toml_content = r#"
id = "sample-lorem"
name = "Sample Lorem"
version = "0.1.0"
type = "lua"
entry = "init.lua"

[capabilities]
commands = ["lorem"]
"#;
        fs::write(temp_dir.join("plugin.toml"), toml_content).unwrap();

        let lua_content = r#"
            local M = {}
            function M.execute_command(cmd, text)
                if cmd == "lorem" then
                    return "Lorem ipsum dolor sit amet."
                end
                return text
            end
            return M
        "#;
        fs::write(temp_dir.join("init.lua"), lua_content).unwrap();

        let mut manager = PluginManager::default();
        manager.load_plugin_dir(&temp_dir).unwrap();
        assert_eq!(manager.lua_plugins.len(), 1);
        assert!(manager.all_manifests().iter().any(|m| m.id == "sample-lorem"));

        let res = manager.execute_command("lorem", "").unwrap();
        assert_eq!(res, "Lorem ipsum dolor sit amet.");

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_registry_index_deserialization() {
        let index_json = r#"{
            "version": 1,
            "plugins": [
                {
                    "id": "case-converter",
                    "name": "Case Converter",
                    "version": "0.1.0",
                    "type": "lua",
                    "author": "kh813",
                    "description": "Convert words and text selections.",
                    "languages": ["*"],
                    "capabilities": {
                        "outline_provider": false,
                        "commands": ["to_camel_case", "to_snake_case"]
                    }
                }
            ]
        }"#;

        let index: PluginRegistryIndex = serde_json::from_str(index_json).unwrap();
        assert_eq!(index.plugins.len(), 1);
        let p = &index.plugins[0];
        assert_eq!(p.id, "case-converter");
        assert_eq!(p.plugin_type, PluginType::Lua);
        assert_eq!(p.capabilities.commands.len(), 2);
    }

    #[test]
    fn test_multi_registry_url_helpers() {
        // Normalize GitHub URLs
        assert_eq!(
            PluginManager::normalize_registry_index_url("https://github.com/kh813/zee-plugins"),
            "https://raw.githubusercontent.com/kh813/zee-plugins/main/index.json"
        );
        assert_eq!(
            PluginManager::normalize_registry_index_url("https://github.com/user/custom-repo.git/"),
            "https://raw.githubusercontent.com/user/custom-repo/main/index.json"
        );
        assert_eq!(
            PluginManager::normalize_registry_index_url("git@github.com:team/plugins.git"),
            "https://raw.githubusercontent.com/team/plugins/main/index.json"
        );
        assert_eq!(
            PluginManager::normalize_registry_index_url("community/zee-plugins"),
            "https://raw.githubusercontent.com/community/zee-plugins/main/index.json"
        );
        assert_eq!(
            PluginManager::normalize_registry_index_url("https://raw.githubusercontent.com/kh813/zee-plugins/main/index.json"),
            "https://raw.githubusercontent.com/kh813/zee-plugins/main/index.json"
        );
        assert_eq!(
            PluginManager::normalize_registry_index_url("https://example.com/custom/registry.json"),
            "https://example.com/custom/registry.json"
        );

        // Repo display name
        assert_eq!(
            PluginManager::repo_display_name("https://github.com/kh813/zee-plugins"),
            "kh813/zee-plugins"
        );
        assert_eq!(
            PluginManager::repo_display_name("https://raw.githubusercontent.com/kh813/zee-plugins/main/index.json"),
            "kh813/zee-plugins"
        );

        // Derive plugin download base URL
        assert_eq!(
            PluginManager::derive_plugin_base_url("https://raw.githubusercontent.com/user/repo/main/index.json", "my-plugin"),
            "https://raw.githubusercontent.com/user/repo/main/plugins/my-plugin"
        );
    }

    #[test]
    fn test_theme_syntax_locale_plugin_types_deserialization() {
        let index_json = r#"{
            "version": 1,
            "plugins": [
                {
                    "id": "my-theme",
                    "name": "My Theme",
                    "version": "1.0.0",
                    "type": "theme"
                },
                {
                    "id": "my-syntax",
                    "name": "My Syntax",
                    "version": "1.0.0",
                    "type": "syntax"
                },
                {
                    "id": "my-locale",
                    "name": "My Locale",
                    "version": "1.0.0",
                    "type": "locale"
                }
            ]
        }"#;

        let index: PluginRegistryIndex = serde_json::from_str(index_json).unwrap();
        assert_eq!(index.plugins.len(), 3);
        assert_eq!(index.plugins[0].plugin_type, PluginType::Theme);
        assert_eq!(index.plugins[1].plugin_type, PluginType::Syntax);
        assert_eq!(index.plugins[2].plugin_type, PluginType::Locale);
    }

    #[test]
    fn test_install_and_uninstall_theme_syntax_locale() {
        let _lock = crate::config::TEST_MUTEX.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee_test_plugin_types_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        crate::config::Config::set_custom_config_dir(Some(temp_dir.clone()));

        // 1. Create a dummy theme toml
        let theme_file = temp_dir.join("test_custom_theme.toml");
        fs::write(&theme_file, r##"
[meta]
name = "Test Custom Theme"
author = "Tester"

[editor]
background = "#112233"
foreground = "#ffffff"
"##).unwrap();

        // 2. Install theme from path
        let res = PluginManager::install_plugin_from_path(&theme_file);
        assert!(res.is_ok());

        let themes_dir = crate::config::Config::themes_dir().unwrap();
        assert!(themes_dir.join("test_custom_theme.toml").exists());

        // 3. Create dummy syntax toml
        let syntax_file = temp_dir.join("test_custom_syntax.toml");
        fs::write(&syntax_file, r#"
[meta]
name = "MyLang"
extensions = ["mylang"]

[[rule]]
token = "keyword"
pattern = "def|fn"
"#).unwrap();

        let s_res = PluginManager::install_plugin_from_path(&syntax_file);
        assert!(s_res.is_ok());

        let syntax_dir = crate::config::Config::syntax_dir().unwrap();
        assert!(syntax_dir.join("test_custom_syntax.toml").exists());

        // 4. Create dummy locale toml
        let locale_file = temp_dir.join("eo.toml");
        fs::write(&locale_file, r#"
[meta]
name = "Esperanto"

[menu.file]
new = "Nova"
"#).unwrap();

        let l_res = PluginManager::install_plugin_from_path(&locale_file);
        assert!(l_res.is_ok());

        let locales_dir = crate::config::Config::locales_dir().unwrap();
        assert!(locales_dir.join("eo.toml").exists());

        // 5. Check all_manifests
        let pm = PluginManager::empty();
        let manifests = pm.all_manifests();
        assert!(manifests.iter().any(|m| m.id == "test_custom_theme" && m.plugin_type == PluginType::Theme));
        assert!(manifests.iter().any(|m| m.id == "test_custom_syntax" && m.plugin_type == PluginType::Syntax));
        assert!(manifests.iter().any(|m| m.id == "eo" && m.plugin_type == PluginType::Locale));

        // 6. Test SyntaxDefinition::load_all includes custom syntax
        let all_syntaxes = crate::syntax::SyntaxDefinition::load_all();
        assert!(all_syntaxes.iter().any(|s| s.meta.name == "MyLang"));

        // 7. Test I18n::all_available_languages includes Esperanto
        let all_langs = crate::i18n::I18n::all_available_languages();
        assert!(all_langs.iter().any(|l| l.id == "eo" && l.name == "Esperanto"));

        // 8. Uninstall
        assert!(PluginManager::uninstall_plugin_by_id("test_custom_theme").unwrap());
        assert!(!themes_dir.join("test_custom_theme.toml").exists());

        assert!(PluginManager::uninstall_plugin_by_id("test_custom_syntax").unwrap());
        assert!(!syntax_dir.join("test_custom_syntax.toml").exists());

        assert!(PluginManager::uninstall_plugin_by_id("eo").unwrap());
        assert!(!locales_dir.join("eo.toml").exists());

        crate::config::Config::set_custom_config_dir(None);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_is_newer_version() {
        // SemVer comparisons
        assert!(PluginManager::is_newer_version("0.1.0", "0.2.0"));
        assert!(PluginManager::is_newer_version("0.1.9", "0.2.0"));
        assert!(PluginManager::is_newer_version("0.2.0", "0.2.1"));
        assert!(!PluginManager::is_newer_version("0.2.0", "0.2.0"));
        assert!(!PluginManager::is_newer_version("0.2.0", "0.1.9"));

        // CalVer / Date-based comparisons
        assert!(PluginManager::is_newer_version("20261024.1", "20261025.1"));
        assert!(PluginManager::is_newer_version("20261025.1", "20261025.2"));
        assert!(PluginManager::is_newer_version("20261025.99", "20261026.1"));
        assert!(!PluginManager::is_newer_version("20261025.2", "20261025.1"));

        // SemVer to CalVer transition
        assert!(PluginManager::is_newer_version("0.2.0", "20261025.1"));
        assert!(!PluginManager::is_newer_version("20261025.1", "0.2.0"));

        // Prefixed with 'v'
        assert!(PluginManager::is_newer_version("v0.1.0", "v0.2.0"));
        assert!(PluginManager::is_newer_version("v20261025.1", "20261025.2"));
    }

    #[test]
    fn test_vcs_provider_plugin_contract_and_host_helpers() {
        let mut pm = PluginManager::empty();
        let manifest = PluginManifest {
            id: "mock-vcs".to_string(),
            name: "Mock VCS".to_string(),
            version: "1.0.0".to_string(),
            description: Some("Generic VCS provider test".to_string()),
            plugin_type: PluginType::Lua,
            entry: Some("init.lua".to_string()),
            author: None,
            homepage: None,
            languages: vec!["*".to_string()],
            capabilities: PluginCapabilities {
                outline_provider: false,
                vcs_provider: true,
                commands: vec!["vcs_snapshot".to_string()],
            },
            experimental: false,
        };
        let script = r#"
            local M = {}
            function M.vcs_status(root, max_commits)
                return {
                    is_repo = zee.path_exists(zee.join_path(root, ".mockvcs")),
                    branch = "main",
                    commits = {
                        { hash = "deadbeef", author = "Dev", time_ago = "now", message = "First (" .. tostring(max_commits) .. ")" }
                    }
                }
            end
            function M.vcs_commit_details(root, hash)
                if not hash:match("^[0-9a-fA-F]+$") then
                    return nil, "invalid hash"
                end
                return "Commit " .. hash .. " in " .. zee.basename(root), nil
            end
            function M.vcs_actions(ctx)
                if ctx.is_root and ctx.has_custom_root and not ctx.is_repo then
                    return { { id = "init", label = "Init Repo" } }
                end
                if ctx.is_repo then
                    return { { id = "snapshot", label = "Snapshot" } }
                end
                return {}
            end
            function M.vcs_run(action_id, ctx)
                if action_id == "init" then
                    zee.write_file(zee.join_path(ctx.root, ".mockvcs"), "ok")
                    return { title = "Init", message = "Initialized " .. zee.basename(ctx.root), refresh_tree = true }
                end
                return { error = "unknown action: " .. tostring(action_id) }
            end
            return M
        "#;

        pm.lua_plugins.push(LuaPlugin::load_from_str(manifest, script).unwrap());
        assert!(pm.has_vcs_provider());
        let vcs = pm.vcs_plugin_source().expect("vcs source available");

        let temp_dir = std::env::temp_dir().join(format!("zee_test_vcs_contract_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        // Initially not a repo
        let status_before = vcs.vcs_status(&temp_dir, 10).unwrap();
        assert!(!status_before.is_repo);

        // Actions: root + custom + uninit -> init offered; subfolder -> empty
        let root_ctx = VcsActionContext {
            root: temp_dir.to_string_lossy().into_owned(),
            target_path: temp_dir.to_string_lossy().into_owned(),
            is_root: true,
            is_dir: true,
            has_custom_root: true,
            is_repo: false,
            lang: "en".to_string(),
        };
        let actions = vcs.vcs_actions(&root_ctx).unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].id, "init");

        let sub_ctx = VcsActionContext { is_root: false, ..root_ctx.clone() };
        assert!(vcs.vcs_actions(&sub_ctx).unwrap().is_empty());

        // Run init action -> creates .mockvcs marker and reports refresh_tree = true
        let res = vcs.vcs_run("init", &root_ctx).unwrap();
        assert!(res.refresh_tree);
        assert!(res.message.contains("Initialized"));

        let status_after = vcs.vcs_status(&temp_dir, 10).unwrap();
        assert!(status_after.is_repo);
        assert_eq!(status_after.branch, "main");
        assert_eq!(status_after.commits.len(), 1);
        assert_eq!(status_after.commits[0].hash, "deadbeef");

        // Commit details validation
        assert!(vcs.vcs_commit_details(&temp_dir, "--bad").is_err());
        let details = vcs.vcs_commit_details(&temp_dir, "deadbeef").unwrap();
        assert!(details.contains("deadbeef"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_vcs_provider_omits_gui_plugins_submenu_while_other_plugins_keep_commands() {
        let vcs_plugin = PluginManifest {
            id: "any-vcs".to_string(),
            name: "Any VCS".to_string(),
            version: "1.0.0".to_string(),
            description: None,
            plugin_type: PluginType::Lua,
            entry: Some("init.lua".to_string()),
            author: None,
            homepage: None,
            languages: vec!["*".to_string()],
            capabilities: PluginCapabilities {
                outline_provider: false,
                vcs_provider: true,
                commands: vec!["vcs_snapshot".to_string(), "vcs_status".to_string()],
            },
            experimental: false,
        };
        assert!(vcs_plugin.is_vcs_provider());
        assert!(
            vcs_plugin.gui_plugins_menu_commands().is_empty(),
            "VCS provider plugins should render as a single entry in GUI Plugins menu that opens History"
        );

        let text_tools = PluginManifest {
            id: "text-tools".to_string(),
            name: "Text Tools".to_string(),
            version: "1.0.0".to_string(),
            description: None,
            plugin_type: PluginType::Lua,
            entry: Some("init.lua".to_string()),
            author: None,
            homepage: None,
            languages: vec!["*".to_string()],
            capabilities: PluginCapabilities {
                outline_provider: false,
                vcs_provider: false,
                commands: vec!["to_uppercase".to_string(), "format_json".to_string()],
            },
            experimental: false,
        };
        assert!(!text_tools.is_vcs_provider());
        assert_eq!(
            text_tools.gui_plugins_menu_commands(),
            &["to_uppercase".to_string(), "format_json".to_string()]
        );
    }

    #[test]
    fn test_real_git_easy_plugin_end_to_end_when_sibling_repo_present() {
        let plugin_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../zee-plugins/plugins/git-easy");
        if !plugin_dir.join("plugin.toml").is_file() || !plugin_dir.join("init.lua").is_file() {
            // Skip in standalone CI environments without sibling `zee-plugins` checkout
            return;
        }
        // Ensure `git` binary is available on PATH
        let git_ok = std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !git_ok {
            return;
        }

        let mut pm = PluginManager::empty();
        pm.load_plugin_dir(&plugin_dir)
            .expect("load real git-easy plugin dir");
        assert!(pm.has_vcs_provider());
        let vcs = pm.vcs_plugin_source().expect("vcs_plugin_source present");

        let temp_dir = std::env::temp_dir().join(format!(
            "zee_test_real_git_easy_e2e_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(temp_dir.join("sub")).unwrap();
        let note_path = temp_dir.join("sub").join("note.md");
        fs::write(&note_path, "# Hello\n").unwrap();

        let root_str = temp_dir.to_string_lossy().into_owned();
        let sub_str = temp_dir.join("sub").to_string_lossy().into_owned();
        let note_str = note_path.to_string_lossy().into_owned();

        // 1. Uninitialized folder status
        let st0 = vcs.vcs_status(&temp_dir, 20).unwrap();
        assert!(!st0.is_repo);
        assert!(st0.commits.is_empty());

        // 2. Context menu & execution safety rules before init
        let root_uninit_custom = VcsActionContext {
            root: root_str.clone(),
            target_path: root_str.clone(),
            is_root: true,
            is_dir: true,
            has_custom_root: true,
            is_repo: false,
            lang: "ja".to_string(),
        };
        let a_root = vcs.vcs_actions(&root_uninit_custom).unwrap();
        assert_eq!(a_root.len(), 1);
        assert_eq!(a_root[0].id, "init_snapshot");

        let root_uninit_home = VcsActionContext {
            has_custom_root: false,
            ..root_uninit_custom.clone()
        };
        assert!(
            vcs.vcs_actions(&root_uninit_home).unwrap().is_empty(),
            "Default home directory must never be offered init_snapshot"
        );
        let refused_home = vcs.vcs_run("init_snapshot", &root_uninit_home).unwrap();
        assert!(!refused_home.refresh_tree);
        assert!(!temp_dir.join(".git").exists(), "init_snapshot must NOT create .git when has_custom_root is false");

        let sub_uninit = VcsActionContext {
            target_path: sub_str.clone(),
            is_root: false,
            ..root_uninit_custom.clone()
        };
        assert!(
            vcs.vcs_actions(&sub_uninit).unwrap().is_empty(),
            "Subfolder must never be offered init_snapshot"
        );
        let refused_sub = vcs.vcs_run("init_snapshot", &sub_uninit).unwrap();
        assert!(!refused_sub.refresh_tree);
        assert!(!temp_dir.join("sub").join(".git").exists(), "init_snapshot must NOT create nested .git in subfolder");

        // 3. Running init_snapshot on uninitialized custom root succeeds & creates .gitignore + initial commit
        let init_res = vcs.vcs_run("init_snapshot", &root_uninit_custom).unwrap();
        assert!(init_res.refresh_tree);
        assert!(init_res.open_history);
        assert!(temp_dir.join(".gitignore").is_file());

        let st1 = vcs.vcs_status(&temp_dir, 20).unwrap();
        assert!(st1.is_repo);
        assert_eq!(st1.branch, "main");
        assert_eq!(st1.commits.len(), 1);

        // 3b. Re-running init_snapshot inside an already-initialized repo must be refused
        let root_repo = VcsActionContext {
            is_repo: true,
            ..root_uninit_custom.clone()
        };
        let refused_nested = vcs.vcs_run("init_snapshot", &root_repo).unwrap();
        assert!(!refused_nested.refresh_tree);

        // 4. Commit details work for real hash and reject malicious non-hex input
        let details = vcs.vcs_commit_details(&temp_dir, &st1.commits[0].hash).unwrap();
        assert!(details.contains("Initial snapshot:"));
        let bad_details = vcs.vcs_commit_details(&temp_dir, "--exec=echo").unwrap();
        assert!(bad_details.contains("Invalid commit hash"));

        // 5. After init: root menu has repo actions & NO init_snapshot; file menu toggles ignore/unignore
        // Regression guard: even if caller passes stale `is_repo: false`, `git-easy` MUST inspect
        // live `.git` presence and NEVER return `init_snapshot` for an already-initialized folder!
        let stale_root_ctx = VcsActionContext {
            is_repo: false,
            ..root_uninit_custom.clone()
        };
        let a_stale_root = vcs.vcs_actions(&stale_root_ctx).unwrap();
        assert!(
            !a_stale_root.iter().any(|a| a.id == "init_snapshot"),
            "Already-initialized .git folder must NEVER offer init_snapshot even with stale ctx.is_repo=false"
        );
        assert!(a_stale_root.iter().any(|a| a.id == "snapshot"));

        let stale_file_ctx = VcsActionContext {
            root: root_str.clone(),
            target_path: note_str.clone(),
            is_root: false,
            is_dir: false,
            has_custom_root: true,
            is_repo: false,
            lang: "ja".to_string(),
        };
        let a_stale_file = vcs.vcs_actions(&stale_file_ctx).unwrap();
        assert!(!a_stale_file.iter().any(|a| a.id == "init_snapshot"));
        assert!(a_stale_file.iter().any(|a| a.id == "add_file"));
        assert!(a_stale_file.iter().any(|a| a.id == "ignore_file"));

        let a_repo_root = vcs.vcs_actions(&root_repo).unwrap();
        assert!(!a_repo_root.iter().any(|a| a.id == "init_snapshot"));
        assert!(a_repo_root.iter().any(|a| a.id == "snapshot"));
        assert!(a_repo_root.iter().any(|a| a.id == "new_draft"));
        assert!(a_repo_root.iter().any(|a| a.id == "switch_draft"));
        assert!(a_repo_root.iter().any(|a| a.id == "merge_draft"));
        assert!(a_repo_root.iter().any(|a| a.id == "restore_latest"));
        assert!(a_repo_root.iter().any(|a| a.id == "status"));
        assert!(a_repo_root.iter().any(|a| a.id == "history"));

        let file_repo = VcsActionContext {
            root: root_str.clone(),
            target_path: note_str.clone(),
            is_root: false,
            is_dir: false,
            has_custom_root: true,
            is_repo: true,
            lang: "ja".to_string(),
        };
        let a_file_before = vcs.vcs_actions(&file_repo).unwrap();
        assert!(!a_file_before.iter().any(|a| a.id == "init_snapshot"));
        assert!(a_file_before.iter().any(|a| a.id == "add_file"));
        assert!(a_file_before.iter().any(|a| a.id == "ignore_file"));

        let ign_res = vcs.vcs_run("ignore_file", &file_repo).unwrap();
        assert!(ign_res.refresh_tree);
        let a_file_ignored = vcs.vcs_actions(&file_repo).unwrap();
        assert!(a_file_ignored.iter().any(|a| a.id == "unignore_file"));

        let unign_res = vcs.vcs_run("unignore_file", &file_repo).unwrap();
        assert!(unign_res.refresh_tree);
        let a_file_after = vcs.vcs_actions(&file_repo).unwrap();
        assert!(a_file_after.iter().any(|a| a.id == "ignore_file"));

        // 5b. add_file, snapshot, status, history, and restore_latest
        let add_res = vcs.vcs_run("add_file", &file_repo).unwrap();
        assert!(add_res.refresh_tree);
        fs::write(&note_path, "# Hello v2\n").unwrap();
        let snap_res = vcs.vcs_run("snapshot", &root_repo).unwrap();
        assert!(snap_res.refresh_tree);
        let st_after_snap = vcs.vcs_status(&temp_dir, 20).unwrap();
        assert_eq!(st_after_snap.commits.len(), 2);

        // Dirty edit -> restore_latest reverts file on disk
        fs::write(&note_path, "# Unsaved mistake\n").unwrap();
        let restore_res = vcs.vcs_run("restore_latest", &file_repo).unwrap();
        assert!(restore_res.reload_buffers);
        assert_eq!(fs::read_to_string(&note_path).unwrap(), "# Hello v2\n");

        let status_res = vcs.vcs_run("status", &root_repo).unwrap();
        assert!(status_res.message.contains("main"));
        let hist_res = vcs.vcs_run("history", &root_repo).unwrap();
        assert!(hist_res.open_history);

        // 6. Draft workflow: new_draft -> switch_draft (to main) -> switch_draft (back to draft) -> merge_draft
        let draft_res = vcs.vcs_run("new_draft", &root_repo).unwrap();
        assert!(draft_res.refresh_tree);
        let st_draft = vcs.vcs_status(&temp_dir, 20).unwrap();
        assert!(st_draft.branch.starts_with("draft/"));
        let draft_branch_name = st_draft.branch.clone();

        let sw_main = vcs.vcs_run("switch_draft", &root_repo).unwrap();
        assert!(sw_main.reload_buffers);
        assert_eq!(vcs.vcs_status(&temp_dir, 20).unwrap().branch, "main");

        let sw_back = vcs.vcs_run("switch_draft", &root_repo).unwrap();
        assert!(sw_back.reload_buffers);
        assert_eq!(vcs.vcs_status(&temp_dir, 20).unwrap().branch, draft_branch_name);

        fs::write(&note_path, "# Hello Draft\n").unwrap();
        let merge_res = vcs.vcs_run("merge_draft", &root_repo).unwrap();
        assert!(merge_res.refresh_tree);
        assert!(merge_res.reload_buffers);
        let st_merged = vcs.vcs_status(&temp_dir, 20).unwrap();
        assert_eq!(st_merged.branch, "main");
        assert!(st_merged.commits.len() >= 3);
        assert_eq!(fs::read_to_string(&note_path).unwrap(), "# Hello Draft\n");

        // 7. Multi-repo parent folder scenario (`Documents/` containing `blog-drafts/.git`,
        //    `notes/.git`, and uninitialized `scratch/`):
        let docs_dir = std::env::temp_dir().join(format!(
            "zee_test_multi_repo_e2e_{}",
            std::process::id()
        ));
        let blog_dir = docs_dir.join("blog-drafts");
        let blog_sub = blog_dir.join("posts");
        let notes_dir = docs_dir.join("notes");
        let scratch_dir = docs_dir.join("scratch");
        let _ = fs::remove_dir_all(&docs_dir);
        fs::create_dir_all(&blog_sub).unwrap();
        fs::create_dir_all(&notes_dir).unwrap();
        fs::create_dir_all(&scratch_dir).unwrap();
        let blog_post = blog_sub.join("hello.md");
        let notes_file = notes_dir.join("todo.md");
        fs::write(&blog_post, "# Blog\n").unwrap();
        fs::write(&notes_file, "# Notes\n").unwrap();

        // Initialize `blog-drafts` and `notes` as separate Git repos
        let init_blog = VcsActionContext {
            root: blog_dir.to_string_lossy().into_owned(),
            target_path: blog_dir.to_string_lossy().into_owned(),
            is_root: true,
            is_dir: true,
            has_custom_root: true,
            is_repo: false,
            lang: "ja".to_string(),
        };
        assert!(vcs.vcs_run("init_snapshot", &init_blog).unwrap().refresh_tree);
        let init_notes = VcsActionContext {
            root: notes_dir.to_string_lossy().into_owned(),
            target_path: notes_dir.to_string_lossy().into_owned(),
            is_root: true,
            is_dir: true,
            has_custom_root: true,
            is_repo: false,
            lang: "ja".to_string(),
        };
        assert!(vcs.vcs_run("init_snapshot", &init_notes).unwrap().refresh_tree);

        // Parent `Documents/` itself is NOT a repo, reports `has_nested_repos == true`, and refuses `init_snapshot`
        let docs_st = vcs.vcs_status(&docs_dir, 20).unwrap();
        assert!(!docs_st.is_repo);
        assert!(docs_st.has_nested_repos, "Parent folder with child .git repos must report has_nested_repos=true");
        let docs_ctx = VcsActionContext {
            root: docs_dir.to_string_lossy().into_owned(),
            target_path: docs_dir.to_string_lossy().into_owned(),
            is_root: true,
            is_dir: true,
            has_custom_root: true,
            is_repo: false,
            lang: "ja".to_string(),
        };
        assert!(
            vcs.vcs_actions(&docs_ctx).unwrap().is_empty(),
            "Parent folder containing child .git repos must NOT offer outer git init"
        );
        let docs_init_refused = vcs.vcs_run("init_snapshot", &docs_ctx).unwrap();
        assert!(!docs_init_refused.refresh_tree);
        assert!(!docs_dir.join(".git").exists(), "Outer .git must NOT be created in Documents/");

        // Probing nested subdir `Documents/blog-drafts/posts` resolves `repo_root` up to `blog-drafts`
        let blog_sub_st = vcs.vcs_status(&blog_sub, 20).unwrap();
        assert!(blog_sub_st.is_repo);
        assert!(crate::vcs::paths_refer_to_same_dir(
            Path::new(&blog_sub_st.repo_root),
            &blog_dir
        ));
        let notes_st = vcs.vcs_status(&notes_dir, 20).unwrap();
        assert!(notes_st.is_repo);
        assert!(crate::vcs::paths_refer_to_same_dir(
            Path::new(&notes_st.repo_root),
            &notes_dir
        ));

        // Snapshot on `blog-drafts` tags title with `[blog-drafts]` and leaves `notes` untouched
        fs::write(&blog_post, "# Blog v2\n").unwrap();
        let blog_snap = vcs.vcs_run("snapshot", &VcsActionContext { is_repo: true, ..init_blog }).unwrap();
        assert!(blog_snap.refresh_tree);
        assert!(blog_snap.title.contains("[blog-drafts]"));
        assert_eq!(vcs.vcs_status(&blog_dir, 20).unwrap().commits.len(), 2);
        assert_eq!(vcs.vcs_status(&notes_dir, 20).unwrap().commits.len(), 1);

        let _ = fs::remove_dir_all(&docs_dir);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_vcs_host_helpers_thread_safety_and_core_git_removal_guard() {
        // 1. Structural guard: zee-core must never reintroduce a hardcoded `git.rs` module
        let core_src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        assert!(
            !core_src_dir.join("git.rs").exists(),
            "crates/zee-core/src/git.rs must remain deleted; VCS logic belongs in Lua vcs_provider plugins"
        );
        let lib_src = fs::read_to_string(core_src_dir.join("lib.rs")).unwrap();
        assert!(
            !lib_src.contains("mod git;") && lib_src.contains("pub mod vcs;"),
            "zee-core lib.rs must expose generic `pub mod vcs;` and never `mod git;`"
        );

        // 2. RegistryPlugin JSON deserialization supports `vcs_provider: true` and defaults to false
        let json = r#"{
            "version": 1,
            "plugins": [
                {
                    "id": "any-vcs",
                    "name": "Any VCS",
                    "version": "1.0.0",
                    "type": "lua",
                    "capabilities": { "outline_provider": false, "vcs_provider": true, "commands": [] }
                },
                {
                    "id": "legacy-plugin",
                    "name": "Legacy",
                    "version": "1.0.0",
                    "type": "lua",
                    "capabilities": { "outline_provider": false, "commands": ["fmt"] }
                }
            ]
        }"#;
        let index: PluginRegistryIndex = serde_json::from_str(json).unwrap();
        assert!(index.plugins[0].is_vcs_provider());
        assert!(!index.plugins[1].is_vcs_provider());

        // 3. Loading a `vcs_provider = true` plugin from disk (`plugin.toml` + `init.lua`) and
        //    exercising all `zee.*` host helpers from a worker thread (`Send + Sync` proof).
        let temp_dir = std::env::temp_dir().join(format!(
            "zee_test_vcs_host_helpers_{}",
            std::process::id()
        ));
        let plugin_dir = temp_dir.join("plugin");
        let work_dir = temp_dir.join("work");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::create_dir_all(work_dir.join("nested")).unwrap();

        fs::write(
            plugin_dir.join("plugin.toml"),
            r#"
id = "helper-vcs"
name = "Helper VCS"
version = "1.0.0"
type = "lua"
entry = "init.lua"
[capabilities]
vcs_provider = true
commands = []
"#,
        )
        .unwrap();

        fs::write(
            plugin_dir.join("init.lua"),
            r#"
local M = {}
function M.vcs_status(root, max_commits)
    local missing = zee.read_file(zee.join_path(root, "does-not-exist.txt"))
    local bad_exec = zee.exec("__zee_nonexistent_binary_12345__", { "arg" }, root)
    local ts = zee.now_formatted()
    local nested_file = zee.join_path(zee.join_path(root, "nested"), "hello.txt")
    zee.write_file(nested_file, "hello")
    local content = zee.read_file(nested_file)
    local rel = zee.rel_path(root, nested_file):gsub("\\", "/")
    local base = zee.basename(nested_file)
    local entries = zee.list_dir(root)
    local has_nested_entry = false
    for _, e in ipairs(entries) do
        if e.name == "nested" and e.is_dir then
            has_nested_entry = true
        end
    end
    local ok_all = (missing == nil)
        and (not bad_exec.ok)
        and (ts:match("^%d%d%d%d%-%d%d%-%d%d %d%d:%d%d$") ~= nil)
        and (content == "hello")
        and (rel == "nested/hello.txt")
        and (base == "hello.txt")
        and zee.path_exists(nested_file)
        and has_nested_entry
    return {
        is_repo = ok_all,
        branch = ok_all and "verified" or "failed",
        commits = {},
    }
end
return M
"#,
        )
        .unwrap();

        let mut pm = PluginManager::empty();
        pm.load_plugin_dir(&plugin_dir).unwrap();
        assert!(pm.has_vcs_provider());
        let vcs = pm.vcs_plugin_source().unwrap();

        let work_dir_bg = work_dir.clone();
        let status = std::thread::spawn(move || vcs.vcs_status(&work_dir_bg, 5))
            .join()
            .expect("worker thread must not panic")
            .expect("vcs_status must succeed");
        assert!(status.is_repo, "All zee.* host helpers must succeed inside worker thread");
        assert_eq!(status.branch, "verified");

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_plugin_install_and_uninstall_reject_path_traversal() {
        for bad in ["..", ".", "../escape", "/tmp/evil", "sub/dir", "foo\\bar", "C:evil", ""] {
            assert!(
                PluginManager::uninstall_plugin_by_id(bad).is_err(),
                "uninstall_plugin_by_id must reject unsafe id {:?}",
                bad
            );
            assert!(
                PluginManager::install_from_registry(bad, None, None).is_err(),
                "install_from_registry must reject unsafe id {:?}",
                bad
            );
            assert!(
                PluginManager::validate_safe_plugin_name(bad, "entry").is_err(),
                "validate_safe_plugin_name must reject {:?}",
                bad
            );
        }
        assert!(PluginManager::validate_safe_plugin_name("git-easy", "plugin id").is_ok());
        assert!(PluginManager::validate_safe_plugin_name("init.lua", "entry").is_ok());
    }

    #[test]
    fn test_pass3_plugin_urls_semver_entry_traversal_transform_errors_and_subdir_copy() {
        // 1. derive_plugin_base_url_for_type maps Theme/Syntax/Locale to type-specific folders
        let idx = "https://raw.githubusercontent.com/user/repo/main/index.json";
        assert_eq!(
            PluginManager::derive_plugin_base_url_for_type(idx, "nord", &PluginType::Theme),
            "https://raw.githubusercontent.com/user/repo/main/themes"
        );
        assert_eq!(
            PluginManager::derive_plugin_base_url_for_type(idx, "zig", &PluginType::Syntax),
            "https://raw.githubusercontent.com/user/repo/main/syntax"
        );
        assert_eq!(
            PluginManager::derive_plugin_base_url_for_type(idx, "fr", &PluginType::Locale),
            "https://raw.githubusercontent.com/user/repo/main/locales"
        );
        assert_eq!(
            PluginManager::derive_plugin_base_url_for_type(idx, "git-easy", &PluginType::Lua),
            "https://raw.githubusercontent.com/user/repo/main/plugins/git-easy"
        );

        // 2. is_newer_version SemVer pre-release ordering
        assert!(!PluginManager::is_newer_version("1.0.0", "1.0.0-beta.1"));
        assert!(PluginManager::is_newer_version("1.0.0-beta.1", "1.0.0"));
        assert!(PluginManager::is_newer_version("1.0.0-beta.2", "1.0.0-beta.10"));
        assert!(!PluginManager::is_newer_version("1.0.0", "1.0.0+20261207"));

        // 3. load_plugin_dir rejects path traversal in manifest.entry
        let temp = std::env::temp_dir().join(format!("zee_plugin_pass3_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        let pdir = temp.join("evil");
        fs::create_dir_all(&pdir).unwrap();
        fs::write(
            pdir.join("plugin.toml"),
            "id = \"evil\"\nname = \"Evil\"\nversion = \"0.1.0\"\nplugin_type = \"lua\"\nentry = \"../escape.lua\"\n",
        ).unwrap();
        let mut pm = PluginManager::empty();
        assert!(pm.load_plugin_dir(&pdir).is_err(), "load_plugin_dir must reject ../ entry");

        // 4. transform_text propagates Lua runtime errors instead of falling through
        let manifest = PluginManifest {
            id: "err-test".to_string(),
            name: "Err Test".to_string(),
            version: "0.1.0".to_string(),
            description: None,
            plugin_type: PluginType::Lua,
            entry: None,
            author: None,
            homepage: None,
            languages: vec![],
            capabilities: PluginCapabilities::default(),
            experimental: false,
        };
        let mut lua_plugin = LuaPlugin::load_from_str(
            manifest,
            "function transform_text(cmd, text) error('boom_runtime_err') end",
        ).unwrap();
        let err = lua_plugin.transform_text("anything", "abc").unwrap_err();
        assert!(
            err.to_string().contains("boom_runtime_err"),
            "transform_text must propagate Lua runtime errors, got: {}",
            err
        );

        // 5. copy_dir_recursive preserves nested subdirectories
        let src_dir = temp.join("src_plugin");
        let dst_dir = temp.join("dst_plugin");
        fs::create_dir_all(src_dir.join("lib")).unwrap();
        fs::write(src_dir.join("init.lua"), "return {}").unwrap();
        fs::write(src_dir.join("lib").join("helper.lua"), "return 42").unwrap();
        PluginManager::copy_dir_recursive(&src_dir, &dst_dir).unwrap();
        assert!(dst_dir.join("lib").join("helper.lua").is_file());

        let _ = fs::remove_dir_all(&temp);
    }
}

