//! VCS-agnostic data models shared between `zee-core`, Lua VCS provider plugins,
//! and frontends (`zee-gui` / `zee-tui`).
//!
//! # Architecture Design
//! Zee itself intentionally contains **no** VCS-specific implementation (no hardcoded Git,
//! Jujutsu, Mercurial, or Pijul commands). Any version control system is supplied by a
//! Lua plugin declaring `capabilities.vcs_provider = true` in `plugin.toml` and implementing:
//! - `vcs_status(root, max_commits)` -> `{ is_repo, repo_root, has_nested_repos, branch, commits }`
//! - `vcs_commit_details(root, hash)` -> `string`
//! - `vcs_actions(ctx)` -> `[{ id, label }, ...]`
//! - `vcs_run(action_id, ctx)` -> `{ title, message, refresh_tree, reload_buffers, open_history }`

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Compares two filesystem paths by identity, resolving symlinks when both exist
/// (e.g. `/var/...` vs `/private/var/...` on macOS).
pub fn paths_refer_to_same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// A single history entry returned by a `vcs_provider` plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VcsCommitItem {
    pub hash: String,
    pub author: String,
    pub time_ago: String,
    pub message: String,
}

/// Cached repository status & recent history returned by `vcs_status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VcsStatus {
    pub is_repo: bool,
    /// Resolved top-level repository root directory when `is_repo == true` (may be a subfolder
    /// of the workspace root when a parent directory containing multiple repositories is opened).
    #[serde(default)]
    pub repo_root: String,
    /// True when `is_repo == false` yet child subdirectories already contain repositories,
    /// indicating outer initialization should be withheld to avoid embedded repositories.
    #[serde(default)]
    pub has_nested_repos: bool,
    pub branch: String,
    pub commits: Vec<VcsCommitItem>,
}

/// Context passed to `vcs_actions` and `vcs_run` so the plugin knows the exact target
/// directory/file, whether it is the workspace root, and the active UI language.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VcsActionContext {
    pub root: String,
    pub target_path: String,
    pub is_root: bool,
    pub is_dir: bool,
    pub has_custom_root: bool,
    pub is_repo: bool,
    pub lang: String,
}

/// One context-menu or panel action returned by `vcs_actions`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VcsActionItem {
    pub id: String,
    pub label: String,
}

/// Result returned by `vcs_run` telling the host UI what to display and refresh.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VcsActionResult {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub refresh_tree: bool,
    #[serde(default)]
    pub reload_buffers: bool,
    #[serde(default)]
    pub open_history: bool,
}
