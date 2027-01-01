use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPO: &str = "kh813/zee";

/// Open a URL in default browser.
pub fn open_url(url: &str) -> Result<()> {
    // Prevent accidental browser launches during automated tests or for dummy example URLs
    let is_test_runner = std::env::current_exe()
        .map(|p| {
            let s = p.to_string_lossy();
            s.contains("/deps/") || s.contains("\\deps\\")
        })
        .unwrap_or(false);

    if is_test_runner
        || cfg!(test)
        || std::env::var("ZEE_DISABLE_BROWSER").is_ok()
        || url.contains("example.com")
        || url.contains("example.org")
        || url.contains("example.net")
    {
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        // Use ShellExecuteW directly rather than `cmd /c start` so query-string `&`
        // characters (e.g. Google OAuth URLs) are never truncated and shell metacharacters
        // can never trigger cmd.exe command injection.
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: *mut std::ffi::c_void,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> isize;
        }

        let op: Vec<u16> = OsStr::new("open")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let target: Vec<u16> = OsStr::new(url)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        const SW_SHOWNORMAL: i32 = 1;
        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if rc <= 32 {
            return Err(anyhow!("ShellExecuteW failed with code {}", rc));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppType {
    Gui,
    Cli,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GithubReleaseResponse {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub html_url: String,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    pub body: Option<String>,
    pub is_prerelease: bool,
}

/// Extract a release tag name from a GitHub `/releases/tag/<tag>` URL (or redirect Location).
pub(crate) fn parse_tag_from_release_url(url: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let idx = url.find(marker)?;
    let rest = &url[idx + marker.len()..];
    let tag = rest
        .split(['?', '#', '/'])
        .next()
        .unwrap_or("")
        .trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

/// Build `ReleaseAsset` entries from a release's `SHA256SUMS.txt` content without calling `api.github.com`.
pub(crate) fn parse_assets_from_sha256sums(tag: &str, text: &str) -> Vec<ReleaseAsset> {
    let mut assets = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(digest) = parts.next() else { continue };
        let Some(raw_name) = parts.last() else { continue };
        let is_hex64 = digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit());
        if !is_hex64 {
            continue;
        }
        let name = raw_name.trim_start_matches('*').trim();
        if name.is_empty() || name.contains('/') || name.contains('\\') {
            continue;
        }
        assets.push(ReleaseAsset {
            name: name.to_string(),
            browser_download_url: format!(
                "https://github.com/{}/releases/download/{}/{}",
                GITHUB_REPO, tag, name
            ),
            size: 0,
        });
    }
    assets
}

/// Rate-limit-free fallback that discovers the latest stable release via GitHub's web redirect
/// (`github.com/<repo>/releases/latest` -> `/releases/tag/<tag>`) and lists release assets via
/// `SHA256SUMS.txt`. Used automatically whenever `api.github.com` returns HTTP 403/429 or fails.
fn check_latest_via_web_redirect(app_type: AppType, user_agent: &str) -> Result<ReleaseInfo> {
    let latest_web_url = format!("https://github.com/{}/releases/latest", GITHUB_REPO);
    let no_redirect_agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(std::time::Duration::from_secs(10))
        .build();

    let resp = no_redirect_agent
        .get(&latest_web_url)
        .set("User-Agent", user_agent)
        .call()
        .context("Failed to connect to GitHub Releases web endpoint")?;

    let resolved_url = if (300..400).contains(&resp.status()) {
        resp.header("Location")
            .or_else(|| resp.header("location"))
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("GitHub Releases redirect missing Location header"))?
    } else {
        resp.get_url().to_string()
    };

    let tag_name = parse_tag_from_release_url(&resolved_url)
        .ok_or_else(|| anyhow!("Could not determine latest release tag from '{}'", resolved_url))?;
    let version = tag_name.trim_start_matches(|c| c == 'v' || c == 'V').to_string();
    let html_url = format!("https://github.com/{}/releases/tag/{}", GITHUB_REPO, tag_name);

    let sums_url = format!(
        "https://github.com/{}/releases/download/{}/SHA256SUMS.txt",
        GITHUB_REPO, tag_name
    );
    let assets = match ureq::get(&sums_url)
        .set("User-Agent", user_agent)
        .timeout(std::time::Duration::from_secs(10))
        .call()
    {
        Ok(r) if r.status() == 200 => match r.into_string() {
            Ok(text) => parse_assets_from_sha256sums(&tag_name, &text),
            Err(_) => Vec::new(),
        },
        _ => Vec::new(),
    };

    let matching_asset = find_matching_asset(&assets, app_type);
    Ok(ReleaseInfo {
        tag_name,
        version,
        html_url,
        asset_name: matching_asset.map(|a| a.name.clone()),
        asset_url: matching_asset.map(|a| a.browser_download_url.clone()),
        asset_size: matching_asset.and_then(|a| if a.size > 0 { Some(a.size) } else { None }),
        body: None,
        is_prerelease: false,
    })
}

/// Query GitHub Releases for the latest published release, optionally including pre-releases.
pub fn check_latest_with_options(app_type: AppType, include_prerelease: bool) -> Result<ReleaseInfo> {
    let user_agent = format!("zee-updater/{}", CURRENT_VERSION);
    let auth_token = std::env::var("GITHUB_TOKEN")
        .ok()
        .or_else(|| std::env::var("GH_TOKEN").ok())
        .filter(|t| !t.trim().is_empty());

    let api_result: Result<GithubReleaseResponse> = (|| {
        if include_prerelease {
            // Query release list to find the newest release (including prereleases)
            let list_url = format!("https://api.github.com/repos/{}/releases?per_page=10", GITHUB_REPO);
            let mut req = ureq::get(&list_url)
                .set("User-Agent", &user_agent)
                .set("Accept", "application/vnd.github+json")
                .timeout(std::time::Duration::from_secs(10));
            if let Some(ref tok) = auth_token {
                req = req.set("Authorization", &format!("Bearer {}", tok.trim()));
            }
            let resp = req
                .call()
                .context("Failed to connect to GitHub Releases API")?;

            if resp.status() != 200 {
                return Err(anyhow!("GitHub API returned HTTP status {}", resp.status()));
            }

            let releases: Vec<GithubReleaseResponse> = resp.into_json()
                .context("Failed to parse GitHub releases list JSON")?;

            // Filter out drafts and find first/newest valid release
            releases.into_iter()
                .find(|r| !r.draft)
                .ok_or_else(|| anyhow!("No releases found"))
        } else {
            // Default: Stable release only via /releases/latest
            let api_url = format!("https://api.github.com/repos/{}/releases/latest", GITHUB_REPO);
            let mut req = ureq::get(&api_url)
                .set("User-Agent", &user_agent)
                .set("Accept", "application/vnd.github+json")
                .timeout(std::time::Duration::from_secs(10));
            if let Some(ref tok) = auth_token {
                req = req.set("Authorization", &format!("Bearer {}", tok.trim()));
            }
            let resp = req
                .call()
                .context("Failed to connect to GitHub Releases API")?;

            if resp.status() != 200 {
                return Err(anyhow!("GitHub API returned HTTP status {}", resp.status()));
            }

            resp.into_json()
                .context("Failed to parse GitHub release JSON")
        }
    })();

    let release = match api_result {
        Ok(r) => r,
        Err(api_err) => {
            // Automatic rate-limit-free fallback via github.com/releases/latest + SHA256SUMS.txt
            // so shared IPs / NAT / corporate networks hitting GitHub API 403 rate limits still update smoothly.
            if let Ok(web_info) = check_latest_via_web_redirect(app_type, &user_agent) {
                return Ok(web_info);
            }
            return Err(api_err);
        }
    };

    let version = release.tag_name.trim_start_matches('v').to_string();
    let matching_asset = find_matching_asset(&release.assets, app_type);

    Ok(ReleaseInfo {
        tag_name: release.tag_name,
        version,
        html_url: release.html_url,
        asset_name: matching_asset.map(|a| a.name.clone()),
        asset_url: matching_asset.map(|a| a.browser_download_url.clone()),
        asset_size: matching_asset.map(|a| a.size),
        body: release.body,
        is_prerelease: release.prerelease,
    })
}

/// Find matching release asset for the current OS, CPU architecture, and application type.
pub fn find_matching_asset(assets: &[ReleaseAsset], app_type: AppType) -> Option<&ReleaseAsset> {
    find_matching_asset_for_platform(assets, app_type, std::env::consts::OS, std::env::consts::ARCH)
}

/// Find matching release asset for a specific target OS and architecture.
pub fn find_matching_asset_for_platform<'a>(
    assets: &'a [ReleaseAsset],
    app_type: AppType,
    os: &str,
    arch: &str,
) -> Option<&'a ReleaseAsset> {
    let has_cli_prefix = assets
        .iter()
        .any(|a| a.name.to_lowercase().starts_with("zee-cli-"));

    let matches_app_type = |name: &str| match app_type {
        AppType::Gui => {
            name.starts_with("zee-gui-")
                || name.starts_with("zeeg-")
                || (name.starts_with("zee-")
                    && !name.starts_with("zee-cli-")
                    && !name.starts_with("zee-lite-"))
        }
        AppType::Cli => {
            if has_cli_prefix {
                name.starts_with("zee-cli-")
            } else {
                name.starts_with("zee-")
                    && !name.starts_with("zee-gui-")
                    && !name.starts_with("zeeg-")
                    && !name.starts_with("zee-lite-")
            }
        }
    };

    let is_arm64 = arch == "aarch64" || arch == "arm64";
    let matches_arch = |name: &str| {
        if is_arm64 {
            name.contains("arm64") || name.contains("aarch64")
        } else {
            name.contains("x64") || name.contains("x86_64")
        }
    };

    // 1. Search for matching .zip asset (unified archive format)
    for asset in assets {
        let name = asset.name.to_lowercase();
        if !name.ends_with(".zip") || !matches_app_type(&name) || !matches_arch(&name) {
            continue;
        }

        if (os == "macos" && name.contains("macos"))
            || (os == "linux" && name.contains("linux"))
            || (os == "windows" && name.contains("windows"))
        {
            return Some(asset);
        }
    }

    // 2. Fallback to .tar.gz for legacy releases
    for asset in assets {
        let name = asset.name.to_lowercase();
        if !name.ends_with(".tar.gz") || !matches_app_type(&name) || !matches_arch(&name) {
            continue;
        }

        if (os == "macos" && name.contains("macos"))
            || (os == "linux" && name.contains("linux"))
            || (os == "windows" && name.contains("windows"))
        {
            return Some(asset);
        }
    }

    None
}

/// Compare two semantic version strings (e.g. "0.1.0" vs "0.1.1", or "0.2.1" vs "0.2.2-test").
/// Follows SemVer precedence rules:
/// - "0.2.1" < "0.2.2-test" (higher major.minor.patch is newer)
/// - "0.2.2-test" < "0.2.2" (normal release is newer than pre-release with same base)
/// - "0.2.2-test.1" < "0.2.2-test.2" (prerelease ordering)
pub fn is_newer(current: &str, latest: &str) -> bool {
    let (c_nums, c_pre) = parse_semver(current);
    let (l_nums, l_pre) = parse_semver(latest);

    match (c_nums, l_nums) {
        (Some(c), Some(l)) => {
            let max_len = c.len().max(l.len());
            for i in 0..max_len {
                let cv = c.get(i).copied().unwrap_or(0);
                let lv = l.get(i).copied().unwrap_or(0);
                if lv != cv {
                    return lv > cv;
                }
            }

            // Numeric core versions are identical.
            // Under SemVer 2.0:
            // 1. A normal release has higher precedence than a pre-release version:
            //    e.g. 0.2.2 > 0.2.2-test
            // 2. If both are pre-releases, compare their pre-release identifiers.
            match (c_pre, l_pre) {
                (None, Some(_)) => false, // current is normal (0.2.2), latest is pre-release (0.2.2-test) -> latest is NOT newer
                (Some(_), None) => true,  // current is pre-release (0.2.2-test), latest is normal (0.2.2) -> latest IS newer
                (Some(cp), Some(lp)) => compare_prerelease(&cp, &lp) == std::cmp::Ordering::Less,
                (None, None) => false,
            }
        }
        _ => latest != current && !latest.is_empty(),
    }
}

fn parse_semver(v: &str) -> (Option<Vec<u64>>, Option<String>) {
    let cleaned = v.trim().trim_start_matches(|c| c == 'v' || c == 'V');
    // Strip SemVer 2.0 `+build` metadata (ignored for version precedence)
    let without_build = cleaned.split('+').next().unwrap_or(cleaned);
    let mut parts = without_build.splitn(2, '-');
    let num_part = parts.next().unwrap_or("");
    let pre_part = parts.next().filter(|s| !s.is_empty()).map(|s| s.to_string());

    let nums: Result<Vec<u64>, _> = num_part.split('.').map(|s| s.parse::<u64>()).collect();
    (nums.ok(), pre_part)
}

fn compare_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
    // Compare dot-separated identifiers according to SemVer
    let a_parts: Vec<&str> = a.split('.').collect();
    let b_parts: Vec<&str> = b.split('.').collect();
    let min_len = a_parts.len().min(b_parts.len());

    for i in 0..min_len {
        let ap = a_parts[i];
        let bp = b_parts[i];
        let cmp = match (ap.parse::<u64>(), bp.parse::<u64>()) {
            (Ok(an), Ok(bn)) => an.cmp(&bn),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => ap.cmp(bp),
        };
        if cmp != std::cmp::Ordering::Equal {
            return cmp;
        }
    }
    a_parts.len().cmp(&b_parts.len())
}

/// Download a file from URL to memory.
pub fn download_file(url: &str) -> Result<Vec<u8>> {
    let resp = ureq::get(url)
        .set("User-Agent", &format!("zee-updater/{}", CURRENT_VERSION))
        .timeout(std::time::Duration::from_secs(60))
        .call()
        .context("Failed to download update package")?;

    if resp.status() != 200 {
        return Err(anyhow!("Failed to download update: HTTP status {}", resp.status()));
    }

    let mut reader = resp.into_reader();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).context("Failed to read update data")?;
    Ok(bytes)
}

/// Strips verbatim UNC prefix (`\\?\` or `\\?\UNC\`) added by Windows canonicalize(),
/// which breaks cmd.exe, move, copy, and batch script executions.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{}", stripped))
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

/// Apply update from downloaded archive in place.
pub fn apply_update(asset_url: &str, app_type: AppType) -> Result<()> {
    let archive_bytes = download_file(asset_url)?;
    
    let current_exe = std::env::current_exe()
        .context("Could not determine currently running executable path")?;
    let current_exe = current_exe.canonicalize().unwrap_or(current_exe);
    let current_exe = strip_verbatim_prefix(&current_exe);

    #[cfg(target_os = "macos")]
    {
        if app_type == AppType::Gui {
            return apply_macos_gui_bundle(&archive_bytes, &current_exe);
        } else {
            return apply_unix_binary(&archive_bytes, &current_exe, &["zee"], false);
        }
    }

    #[cfg(target_os = "linux")]
    {
        let is_gui = app_type == AppType::Gui;
        let candidates: &[&str] = if is_gui {
            &["Zee", "zeeg"]
        } else {
            &["zee"]
        };
        return apply_unix_binary(&archive_bytes, &current_exe, candidates, is_gui);
    }

    #[cfg(target_os = "windows")]
    {
        let is_gui = app_type == AppType::Gui;
        let candidates: &[&str] = if is_gui {
            &["Zee.exe", "zeeg.exe", "zee.exe"]
        } else {
            &["zee.exe", "Zee.exe", "zeeg.exe"]
        };
        return apply_windows_binary(&archive_bytes, &current_exe, candidates, is_gui);
    }

    #[allow(unreachable_code)]
    Err(anyhow!("Self-update is not supported on this platform"))
}

#[cfg(target_os = "macos")]
pub fn untranslocate_path(path: &Path) -> PathBuf {
    let path_str = path.to_string_lossy();
    if !path_str.contains("AppTranslocation") {
        return path.to_path_buf();
    }

    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let path_bytes = path.as_os_str().as_bytes();
    let Ok(c_path) = CString::new(path_bytes) else {
        return path.to_path_buf();
    };

    type CFTypeRef = *const std::ffi::c_void;
    type CFURLRef = *const std::ffi::c_void;
    type CFErrorRef = *mut std::ffi::c_void;
    type Boolean = libc::c_uchar;
    type CFIndex = libc::c_long;

    type FnCFURLCreateFromFileSystemRepresentation = unsafe extern "C" fn(
        allocator: CFTypeRef,
        buffer: *const u8,
        buf_len: CFIndex,
        is_directory: Boolean,
    ) -> CFURLRef;

    type FnCFURLGetFileSystemRepresentation = unsafe extern "C" fn(
        url: CFURLRef,
        resolve_against_base: Boolean,
        buffer: *mut u8,
        max_buf_len: CFIndex,
    ) -> Boolean;

    type FnCFRelease = unsafe extern "C" fn(cf: CFTypeRef);

    type FnSecTranslocateIsTranslocatedURL = unsafe extern "C" fn(
        url: CFURLRef,
        is_translocated: *mut Boolean,
        error: *mut CFErrorRef,
    ) -> Boolean;

    type FnSecTranslocateCreateOriginalPathForURL = unsafe extern "C" fn(
        translocated_url: CFURLRef,
        error: *mut CFErrorRef,
    ) -> CFURLRef;

    unsafe {
        let sec_lib = libc::dlopen(
            c"/System/Library/Frameworks/Security.framework/Security".as_ptr(),
            libc::RTLD_LAZY,
        );
        let cf_lib = libc::dlopen(
            c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation".as_ptr(),
            libc::RTLD_LAZY,
        );

        if sec_lib.is_null() || cf_lib.is_null() {
            if !sec_lib.is_null() { libc::dlclose(sec_lib); }
            if !cf_lib.is_null() { libc::dlclose(cf_lib); }
            return path.to_path_buf();
        }

        let create_url_sym = libc::dlsym(cf_lib, c"CFURLCreateFromFileSystemRepresentation".as_ptr());
        let get_fs_sym = libc::dlsym(cf_lib, c"CFURLGetFileSystemRepresentation".as_ptr());
        let release_sym = libc::dlsym(cf_lib, c"CFRelease".as_ptr());
        let is_trans_sym = libc::dlsym(sec_lib, c"SecTranslocateIsTranslocatedURL".as_ptr());
        let create_orig_sym = libc::dlsym(sec_lib, c"SecTranslocateCreateOriginalPathForURL".as_ptr());

        if create_url_sym.is_null() || get_fs_sym.is_null() || release_sym.is_null()
            || is_trans_sym.is_null() || create_orig_sym.is_null()
        {
            libc::dlclose(sec_lib);
            libc::dlclose(cf_lib);
            return path.to_path_buf();
        }

        let cf_create_url: FnCFURLCreateFromFileSystemRepresentation = std::mem::transmute(create_url_sym);
        let cf_get_fs: FnCFURLGetFileSystemRepresentation = std::mem::transmute(get_fs_sym);
        let cf_release: FnCFRelease = std::mem::transmute(release_sym);
        let sec_is_trans: FnSecTranslocateIsTranslocatedURL = std::mem::transmute(is_trans_sym);
        let sec_create_orig: FnSecTranslocateCreateOriginalPathForURL = std::mem::transmute(create_orig_sym);

        let url = cf_create_url(
            std::ptr::null(),
            c_path.as_ptr() as *const u8,
            path_bytes.len() as CFIndex,
            1, // isDirectory: true
        );
        if url.is_null() {
            libc::dlclose(sec_lib);
            libc::dlclose(cf_lib);
            return path.to_path_buf();
        }

        let mut is_trans: Boolean = 0;
        let mut err: CFErrorRef = std::ptr::null_mut();
        let _ = sec_is_trans(url, &mut is_trans, &mut err);

        let mut resolved_path = None;
        if is_trans != 0 {
            let orig_url = sec_create_orig(url, &mut err);
            if !orig_url.is_null() {
                let mut buf = vec![0u8; 4096];
                if cf_get_fs(orig_url, 1, buf.as_mut_ptr(), buf.len() as CFIndex) != 0 {
                    if let Some(nul_pos) = buf.iter().position(|&b| b == 0) {
                        buf.truncate(nul_pos);
                        use std::os::unix::ffi::OsStringExt;
                        resolved_path = Some(PathBuf::from(std::ffi::OsString::from_vec(buf)));
                    }
                }
                cf_release(orig_url);
            }
        }

        cf_release(url);
        libc::dlclose(sec_lib);
        libc::dlclose(cf_lib);

        resolved_path.unwrap_or_else(|| path.to_path_buf())
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_gui_bundle(zip_bytes: &[u8], current_exe: &Path) -> Result<()> {
    // Find .app bundle path from executable path
    let exe_str = current_exe.to_string_lossy();
    let marker = ".app/";
    let app_path = if let Some(idx) = exe_str.find(marker) {
        PathBuf::from(&exe_str[..idx + marker.len() - 1])
    } else {
        return Err(anyhow!(
            "Not running from an installed macOS .app bundle ({}) - please update manually from the releases page",
            exe_str
        ));
    };

    // If app is currently translocated by Gatekeeper, resolve its real on-disk location
    let app_path = untranslocate_path(&app_path);

    let staging_dir = tempfile_staging_dir("zee-update")?;
    let new_app_path = extract_zip_app_bundle(zip_bytes, &staging_dir)?;

    // Pre-strip quarantine attributes and ad-hoc sign the staged .app bundle BEFORE
    // triggering graceful exit so the post-exit swap only needs an instant atomic `mv`
    // + `open -a`, minimizing perceived restart latency.
    let _ = Command::new("xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(&new_app_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let _ = Command::new("xattr")
        .arg("-cr")
        .arg(&new_app_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let _ = Command::new("codesign")
        .args(["--force", "--deep", "--sign", "-"])
        .arg(&new_app_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    #[cfg(unix)]
    let pid = std::process::id();

    // Spawn detached helper script to wait for the running app process to exit,
    // swap the pre-signed .app bundle, and relaunch the new app.
    let script = r#"APP="$1"
NEW_APP="$2"
STAGING="$3"
PID="$4"

# Wait for the running app process to exit cleanly before swapping bundles.
# Never force-kill ($PID) so the user can finish responding to Unsaved Changes / Save As dialogs.
while kill -0 "$PID" 2>/dev/null; do
    sleep 0.1
done

# Backup current application bundle in case replacement fails
BACKUP="${APP}.old_backup"
rm -rf "$BACKUP"
SWAPPED=0

if mv "$APP" "$BACKUP"; then
    if mv "$NEW_APP" "$APP"; then
        SWAPPED=1
    else
        # Rollback to original bundle if moving new app failed
        mv "$BACKUP" "$APP" 2>/dev/null || true
    fi
fi

# Clean up backup & staging in the background AFTER launching the new app
open -a "$APP"

if [ "$SWAPPED" -eq 1 ]; then
    rm -rf "$BACKUP"
fi
rm -rf "$STAGING"
"#;

    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .arg("zee-updater")
        .arg(&app_path)
        .arg(&new_app_path)
        .arg(&staging_dir)
        .arg(pid.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("Failed to spawn macOS update helper process")?;

    drop(child);
    Ok(())
}

#[allow(dead_code)]
fn extract_zip_app_bundle(zip_bytes: &[u8], dest_dir: &Path) -> Result<PathBuf> {
    use std::io::Cursor;
    let reader = Cursor::new(zip_bytes);
    let mut zip = zip::ZipArchive::new(reader).context("Failed to read ZIP archive")?;

    let mut app_dir_rel_path: Option<String> = None;

    for i in 0..zip.len() {
        let mut file = zip.by_index(i).context("Failed to access file in ZIP")?;
        // Reject Zip Slip / path traversal entries (absolute paths, `..`, Windows drive prefixes)
        let Some(safe_rel) = file.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let raw_name = safe_rel.to_string_lossy().into_owned();
        let normalized = raw_name.replace('\\', "/");
        let parts: Vec<&str> = normalized.split('/').collect();

        // Skip macOS Finder/ditto AppleDouble metadata entries so `__MACOSX/Zee.app/...`
        // is never mistaken for the real `.app` bundle.
        if parts.first().copied() == Some("__MACOSX") {
            continue;
        }

        // Find the relative path to the .app bundle directory (handles both root and nested paths)
        if app_dir_rel_path.is_none() {
            if let Some(pos) = parts.iter().position(|p| p.ends_with(".app")) {
                let rel = parts[..=pos].join("/");
                app_dir_rel_path = Some(rel);
            }
        }

        let outpath = dest_dir.join(&safe_rel);

        if file.is_dir() {
            fs::create_dir_all(&outpath)?;
        } else {
            if let Some(p) = outpath.parent() {
                fs::create_dir_all(p)?;
            }
            let mut outfile = File::create(&outpath)?;
            io::copy(&mut file, &mut outfile)?;
            
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Some(mode) = file.unix_mode() {
                    let _ = fs::set_permissions(&outpath, fs::Permissions::from_mode(mode));
                }
            }
        }
    }

    let app_path = app_dir_rel_path.ok_or_else(|| anyhow!("ZIP archive did not contain a .app bundle"))?;
    Ok(dest_dir.join(app_path))
}

#[cfg(unix)]
fn apply_unix_binary(archive_bytes: &[u8], current_exe: &Path, target_candidates: &[&str], is_gui: bool) -> Result<()> {
    let staging_dir = tempfile_staging_dir("zee-update")?;

    // Extract binary from zip or tar.gz (trying preferred candidate names in order, e.g. Zee -> zeeg)
    let new_bin_path = if archive_bytes.starts_with(b"PK") {
        let found_name = extract_zip_binary_candidates(archive_bytes, target_candidates, &staging_dir)?;
        staging_dir.join(found_name)
    } else {
        let mut extracted = None;
        for candidate in target_candidates {
            let dest = staging_dir.join(candidate);
            if extract_tar_gz_binary(archive_bytes, candidate, &dest).is_ok() {
                extracted = Some(dest);
                break;
            }
        }
        extracted.ok_or_else(|| {
            anyhow!("None of the binaries {:?} found in update archive", target_candidates)
        })?
    };

    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&new_bin_path, fs::Permissions::from_mode(0o755))
        .context("Failed to set executable permissions on updated binary")?;

    if !is_gui {
        // CLI in-place replacement with backup and rollback:
        let old_backup = current_exe.with_extension("old_backup");
        let _ = fs::remove_file(&old_backup);

        let temp_target = current_exe.with_extension("tmp_new_update");
        let temp_ready = if let Err(err) = fs::copy(&new_bin_path, &temp_target) {
            let _ = fs::remove_file(&temp_target);
            eprintln!("Warning: could not stage temp binary alongside current_exe: {}", err);
            false
        } else {
            let _ = fs::set_permissions(&temp_target, fs::Permissions::from_mode(0o755));
            true
        };

        // Create backup of current executable
        let mut backed_up = false;
        if fs::rename(current_exe, &old_backup).is_ok() || fs::copy(current_exe, &old_backup).is_ok() {
            backed_up = true;
        }

        let mut installed = false;
        if temp_ready && fs::rename(&temp_target, current_exe).is_ok() {
            installed = true;
        } else if fs::copy(&new_bin_path, current_exe).is_ok() {
            let _ = fs::set_permissions(current_exe, fs::Permissions::from_mode(0o755));
            installed = true;
        }

        if !installed {
            // Rollback to original backup if install failed
            if backed_up {
                let _ = fs::rename(&old_backup, current_exe);
            }
            let _ = fs::remove_file(&temp_target);
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(anyhow!("Failed to install new binary; original executable restored"));
        }

        let _ = fs::remove_file(&old_backup);
        let _ = fs::remove_file(&temp_target);
        let _ = fs::remove_dir_all(&staging_dir);
        return Ok(());
    }

    #[cfg(unix)]
    let pid = std::process::id();
    let relaunch_cmd = if is_gui { "open -n \"$EXE\" 2>/dev/null || \"$EXE\" &" } else { "" };

    let script = format!(r#"EXE="$1"
NEW_EXE="$2"
STAGING="$3"
PID="$4"

# Wait for the running app process to exit cleanly without force-killing so
# the user can complete any Unsaved Changes / Save As dialogs first.
while kill -0 "$PID" 2>/dev/null; do
    sleep 0.2
done

BACKUP="${{EXE}}.old_backup"
rm -f "$BACKUP"
SWAPPED=0

if mv "$EXE" "$BACKUP"; then
    if mv "$NEW_EXE" "$EXE"; then
        chmod +x "$EXE"
        xattr -d com.apple.quarantine "$EXE" 2>/dev/null || true
        codesign --force --sign - "$EXE" 2>/dev/null || true
        SWAPPED=1
    else
        # Rollback to backup if moving new binary failed
        mv "$BACKUP" "$EXE" 2>/dev/null || true
    fi
fi

if [ "$SWAPPED" -eq 1 ]; then
    rm -f "$BACKUP"
fi

rm -rf "$STAGING"

{}
"#, relaunch_cmd);

    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .arg("zee-updater")
        .arg(current_exe)
        .arg(&new_bin_path)
        .arg(&staging_dir)
        .arg(pid.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("Failed to spawn update helper script")?;

    drop(child);
    Ok(())
}

#[allow(dead_code)]
fn extract_tar_gz_binary(tar_gz_bytes: &[u8], target_name: &str, dest_file: &Path) -> Result<()> {
    use flate2::read::GzDecoder;
    use std::io::Cursor;
    use tar::Archive;

    let tar_data = GzDecoder::new(Cursor::new(tar_gz_bytes));
    let mut archive = Archive::new(tar_data);

    for entry in archive.entries().context("Failed to read tar archive entries")? {
        let mut entry = entry.context("Failed to read tar archive entry")?;
        if entry.header().entry_type().is_dir() {
            continue;
        }
        let path = entry.path().context("Invalid entry path in tar archive")?;
        
        if let Some(file_name) = path.file_name() {
            if file_name == target_name {
                let mut out = File::create(dest_file)
                    .context("Failed to create destination file for extracted binary")?;
                io::copy(&mut entry, &mut out)?;
                return Ok(());
            }
        }
    }

    Err(anyhow!("Binary '{}' not found in update archive", target_name))
}

/// Generates a robust Windows batch script to swap the running binary upon application exit.
pub fn generate_windows_update_script(
    current_exe: &Path,
    new_bin_path: &Path,
    old_exe: &Path,
    pid: u32,
    is_gui: bool,
) -> String {
    let escape_bat_percent = |s: String| s.replace('%', "%%");
    let exe_str = escape_bat_percent(strip_verbatim_prefix(current_exe).to_string_lossy().replace("/", "\\"));
    let new_exe_str = escape_bat_percent(strip_verbatim_prefix(new_bin_path).to_string_lossy().replace("/", "\\"));
    let old_exe_str = escape_bat_percent(strip_verbatim_prefix(old_exe).to_string_lossy().replace("/", "\\"));
    let staging_dir_str = new_exe_str
        .rsplit_once('\\')
        .map(|(dir, _)| dir.to_string())
        .unwrap_or_default();

    let relaunch_clause = if is_gui {
        format!("ping -n 2 127.0.0.1 >nul 2>&1\r\nstart \"\" \"{}\"", exe_str)
    } else {
        String::new()
    };

    let staging_cleanup = if !staging_dir_str.is_empty() {
        format!("if exist \"{}\" rmdir /s /q \"{}\" >nul 2>&1\r\n", staging_dir_str, staging_dir_str)
    } else {
        String::new()
    };

    format!(
        "@echo off\r\n\
chcp 65001 >nul\r\n\
setlocal\r\n\
\r\n\
set \"EXE={exe}\"\r\n\
set \"NEWEXE={new_exe}\"\r\n\
set \"OLDEXE={old_exe}\"\r\n\
set \"PID={pid}\"\r\n\
\r\n\
:: Wait for the running process to exit cleanly without force-killing so the\r\n\
:: user can complete any Unsaved Changes / Save As dialogs before restart.\r\n\
:wait_exit\r\n\
tasklist /NH /FI \"PID eq %PID%\" 2>nul | find \"%PID%\" >nul\r\n\
if not errorlevel 1 (\r\n\
    ping -n 2 127.0.0.1 >nul 2>&1\r\n\
    goto wait_exit\r\n\
)\r\n\
\r\n\
:: Remove old backup if present\r\n\
if exist \"%OLDEXE%\" del /f /q \"%OLDEXE%\" >nul 2>&1\r\n\
\r\n\
:: Retry loop to replace the executable\r\n\
set SWAPPED=0\r\n\
for /L %%i in (1,1,30) do (\r\n\
    if not exist \"%NEWEXE%\" goto done_swap\r\n\
    if exist \"%EXE%\" (\r\n\
        move /y \"%EXE%\" \"%OLDEXE%\" >nul 2>&1\r\n\
    )\r\n\
    if not exist \"%EXE%\" (\r\n\
        move /y \"%NEWEXE%\" \"%EXE%\" >nul 2>&1\r\n\
        if not exist \"%NEWEXE%\" (\r\n\
            set SWAPPED=1\r\n\
            goto done_swap\r\n\
        )\r\n\
        copy /y \"%NEWEXE%\" \"%EXE%\" >nul 2>&1\r\n\
        if exist \"%EXE%\" (\r\n\
            del /f /q \"%NEWEXE%\" >nul 2>&1\r\n\
            set SWAPPED=1\r\n\
            goto done_swap\r\n\
        )\r\n\
    )\r\n\
    ping -n 2 127.0.0.1 >nul 2>&1\r\n\
)\r\n\
\r\n\
:done_swap\r\n\
if \"%SWAPPED%\"==\"1\" (\r\n\
    if exist \"%OLDEXE%\" del /f /q \"%OLDEXE%\" >nul 2>&1\r\n\
    {relaunch}\r\n\
) else (\r\n\
    if not exist \"%EXE%\" if exist \"%OLDEXE%\" move /y \"%OLDEXE%\" \"%EXE%\" >nul 2>&1\r\n\
    {relaunch}\r\n\
)\r\n\
\r\n\
{staging_cleanup}\
del /f /q \"%~f0\" >nul 2>&1\r\n",
        exe = exe_str,
        new_exe = new_exe_str,
        old_exe = old_exe_str,
        pid = pid,
        relaunch = relaunch_clause,
        staging_cleanup = staging_cleanup,
    )
}

#[cfg(target_os = "windows")]
fn apply_windows_binary(zip_bytes: &[u8], current_exe: &Path, target_candidates: &[&str], is_gui: bool) -> Result<()> {
    let current_exe = strip_verbatim_prefix(current_exe);
    let staging_dir = tempfile_staging_dir("zee-update")?;
    let found_name = extract_zip_binary_candidates(zip_bytes, target_candidates, &staging_dir)?;
    let new_bin_path = strip_verbatim_prefix(&staging_dir.join(found_name));

    let pid = std::process::id();
    let old_exe = strip_verbatim_prefix(&current_exe.with_extension("old"));

    let script = generate_windows_update_script(&current_exe, &new_bin_path, &old_exe, pid, is_gui);
    let script_path = std::env::temp_dir().join(format!("zee-update-{}.bat", pid));
    fs::write(&script_path, script)?;

    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let child = Command::new("cmd")
        .args(["/c", &script_path.to_string_lossy().replace("/", "\\")])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("Failed to spawn Windows update helper process")?;

    drop(child);
    Ok(())
}

#[allow(dead_code)]
fn extract_zip_binary_candidates(zip_bytes: &[u8], target_candidates: &[&str], dest_dir: &Path) -> Result<String> {
    use std::io::Cursor;
    let reader = Cursor::new(zip_bytes);
    let mut zip = zip::ZipArchive::new(reader).context("Failed to read ZIP archive")?;

    for candidate in target_candidates {
        for i in 0..zip.len() {
            let mut file = zip.by_index(i).context("Failed to access file in ZIP")?;
            if file.is_dir() {
                continue;
            }
            let raw_name = file.name();

            let matches = raw_name == *candidate
                || raw_name.ends_with(&format!("/{}", candidate))
                || raw_name.ends_with(&format!(r"\{}", candidate));

            if matches {
                let dest_file = dest_dir.join(candidate);
                let mut out = File::create(&dest_file)
                    .context("Failed to create destination file for extracted binary")?;
                io::copy(&mut file, &mut out)?;
                return Ok(candidate.to_string());
            }
        }
    }

    Err(anyhow!("None of the binaries {:?} found in update ZIP archive", target_candidates))
}

fn tempfile_staging_dir(prefix: &str) -> Result<PathBuf> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("{}-{}-{}", prefix, std::process::id(), timestamp));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Relaunch the GUI application after an update or manual restart.
pub fn relaunch_gui(current_exe: &Path) -> Result<()> {
    let resolved = resolve_current_executable().unwrap_or_else(|_| current_exe.to_path_buf());
    let current_exe = resolved.as_path();
    #[cfg(unix)]
    let pid = std::process::id();

    #[cfg(target_os = "macos")]
    {
        let mut app_bundle = None;
        let mut cur = current_exe.parent();
        while let Some(dir) = cur {
            if dir.extension().and_then(|e| e.to_str()) == Some("app") {
                app_bundle = Some(dir.to_path_buf());
                break;
            }
            cur = dir.parent();
        }

        // Wait for the calling process to exit before relaunching so that
        // SingleInstanceLock and macOS LSMultipleInstancesProhibited do not abort the new process.
        // Pass target path and PID as positional parameters ($1, $2) to prevent shell expansion.
        let (script, target_arg) = if let Some(app_path) = app_bundle {
            (
                "while kill -0 \"$1\" 2>/dev/null; do sleep 0.1; done; sleep 0.1; open \"$2\"",
                app_path.into_os_string(),
            )
        } else {
            (
                "while kill -0 \"$1\" 2>/dev/null; do sleep 0.1; done; sleep 0.1; \"$2\" &",
                current_exe.as_os_str().to_os_string(),
            )
        };

        Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .arg("zee-relaunch")
            .arg(pid.to_string())
            .arg(target_arg)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("Failed to spawn background relaunch script on macOS")?;
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        let pid = std::process::id();
        let exe_str = strip_verbatim_prefix(current_exe)
            .to_string_lossy()
            .replace("/", "\\")
            .replace('%', "%%");
        let script = format!(
            "@echo off\r\n\
chcp 65001 >nul\r\n\
setlocal\r\n\
:wait_exit\r\n\
tasklist /NH /FI \"PID eq {pid}\" 2>nul | find \"{pid}\" >nul\r\n\
if not errorlevel 1 (\r\n\
    ping -n 2 127.0.0.1 >nul 2>&1\r\n\
    goto wait_exit\r\n\
)\r\n\
start \"\" \"{exe}\"\r\n\
del /f /q \"%~f0\" >nul 2>&1\r\n",
            pid = pid,
            exe = exe_str
        );
        let script_path = std::env::temp_dir().join(format!("zee-relaunch-{}.bat", pid));
        fs::write(&script_path, script)?;
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        Command::new("cmd")
            .args(["/C", &script_path.to_string_lossy().replace("/", "\\")])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("Failed to spawn background relaunch script on Windows")?;
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.1; done; sleep 0.1; \"$2\" &";

        Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .arg("zee-relaunch")
            .arg(pid.to_string())
            .arg(current_exe.as_os_str())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("Failed to spawn background relaunch script on Linux")?;
        Ok(())
    }
}

/// Resolve the current executable path, handling cases where the running binary was unlinked/replaced on Linux
/// (where /proc/self/exe has " (deleted)" appended).
pub fn resolve_current_executable() -> Result<PathBuf> {
    let mut exe = std::env::current_exe().context("Could not determine current executable")?;
    let exe_str = exe.to_string_lossy().to_string();
    if exe_str.ends_with(" (deleted)") {
        let trimmed = exe_str.trim_end_matches(" (deleted)");
        let trimmed_path = PathBuf::from(trimmed);
        if trimmed_path.exists() {
            return Ok(trimmed_path);
        }
        exe = trimmed_path;
    }
    if !exe.exists() {
        if let Some(arg0) = std::env::args().next() {
            let p = PathBuf::from(&arg0);
            if p.exists() {
                return Ok(p);
            }
            if let Some(path_var) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&path_var) {
                    let candidate = dir.join(&arg0);
                    if candidate.exists() {
                        return Ok(candidate);
                    }
                }
            }
        }
    }
    Ok(exe)
}

/// Restart the CLI process in the current terminal, replacing it if on Unix or spawning on Windows.
pub fn restart_cli_process() -> Result<()> {
    let current_exe = resolve_current_executable()?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let args: Vec<String> = std::env::args().collect();
        let err = std::process::Command::new(&current_exe)
            .args(&args[1..])
            .exec();
        Err(anyhow!("Failed to exec new process {:?}: {}", current_exe, err))
    }
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        std::process::Command::new(&current_exe)
            .args(&args)
            .spawn()
            .context("Failed to spawn new process")?;
        std::process::exit(0);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateCheckCache {
    pub last_checked_epoch_secs: u64,
    pub latest_version: String,
    #[serde(default)]
    pub include_prerelease: bool,
}

impl UpdateCheckCache {
    pub fn cache_path() -> Option<PathBuf> {
        crate::config::Config::config_dir().map(|d| d.join("last_update_check.json"))
    }

    pub fn load() -> Option<Self> {
        let path = Self::cache_path()?;
        let data = fs::read_to_string(path).ok()?;
        serde_json::from_str(&data).ok()
    }

    pub fn save(&self) -> Result<()> {
        if let Some(path) = Self::cache_path() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let data = serde_json::to_string_pretty(self)?;
            fs::write(path, data)?;
        }
        Ok(())
    }
}

/// Returns the cached available update version if one was previously discovered
/// and is newer than CURRENT_VERSION. This performs zero network calls.
pub fn get_cached_available_update() -> Option<String> {
    if let Some(cache) = UpdateCheckCache::load() {
        if is_newer(CURRENT_VERSION, &cache.latest_version) {
            return Some(cache.latest_version);
        }
    }
    None
}

/// Checks GitHub for updates in the background if at least 24 hours (86,400s) have passed
/// since the last check. Updates the local cache file upon success.
/// Returns `Some(new_version)` if a newer release is found.
pub fn check_background_update(app_type: AppType, include_prerelease: bool) -> Option<String> {
    // Avoid network requests during tests
    let is_test_runner = std::env::current_exe()
        .map(|p| {
            let s = p.to_string_lossy();
            s.contains("/deps/") || s.contains("\\deps\\")
        })
        .unwrap_or(false);
    if is_test_runner || cfg!(test) || std::env::var("ZEE_DISABLE_UPDATE_CHECK").is_ok() {
        return get_cached_available_update();
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let cached = UpdateCheckCache::load();
    if let Some(ref c) = cached {
        // If checked within the last 24 hours with matching prerelease channel, don't hit GitHub API
        if c.include_prerelease == include_prerelease
            && now.saturating_sub(c.last_checked_epoch_secs) < 86400
        {
            if is_newer(CURRENT_VERSION, &c.latest_version) {
                return Some(c.latest_version.clone());
            } else {
                return None;
            }
        }
    }

    match check_latest_with_options(app_type, include_prerelease) {
        Ok(info) => {
            let cache = UpdateCheckCache {
                last_checked_epoch_secs: now,
                latest_version: info.version.clone(),
                include_prerelease,
            };
            let _ = cache.save();
            if is_newer(CURRENT_VERSION, &info.version) {
                Some(info.version)
            } else {
                None
            }
        }
        Err(_) => {
            if let Some(c) = cached {
                if c.include_prerelease == include_prerelease
                    && is_newer(CURRENT_VERSION, &c.latest_version)
                {
                    return Some(c.latest_version);
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_comparison() {
        // Test updating from older (e.g. 2nd newest 0.0.9 / 0.1.0) to latest
        assert!(is_newer("0.0.9", "0.1.0"));
        assert!(is_newer("0.1.0", "0.1.1"));
        assert!(is_newer("0.1.0", "0.2.0"));
        assert!(is_newer("0.1.0", "1.0.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.1", "0.1.0"));
        assert!(!is_newer("1.0.0", "0.9.9"));
        assert!(is_newer("v0.1.0", "v0.1.1"));

        // Pre-release comparison tests
        // 1. Current is 0.2.1, new test release is 0.2.2-test -> should be newer
        assert!(is_newer("0.2.1", "0.2.2-test"));
        assert!(is_newer("0.2.1", "0.2.2-beta.1"));
        // 2. Current is 0.2.2-test, official 0.2.2 is published -> official 0.2.2 is newer
        assert!(is_newer("0.2.2-test", "0.2.2"));
        assert!(is_newer("0.2.2-beta.1", "0.2.2"));
        // 3. Current is official 0.2.2, a 0.2.2-test is not newer than official 0.2.2
        assert!(!is_newer("0.2.2", "0.2.2-test"));
        // 4. Sequential test versions: test.1 < test.2
        assert!(is_newer("0.2.2-test.1", "0.2.2-test.2"));
        assert!(!is_newer("0.2.2-test.2", "0.2.2-test.1"));
    }

    #[test]
    fn test_all_platforms_asset_resolution() {
        let release_assets = vec![
            ReleaseAsset { name: "zeeg-macos-arm64.zip".to_string(), browser_download_url: "https://example.com/zeeg-macos-arm64.zip".to_string(), size: 1000 },
            ReleaseAsset { name: "zee-macos-arm64.tar.gz".to_string(), browser_download_url: "https://example.com/zee-macos-arm64.tar.gz".to_string(), size: 2000 },
            ReleaseAsset { name: "zeeg-linux-x64.tar.gz".to_string(), browser_download_url: "https://example.com/zeeg-linux-x64.tar.gz".to_string(), size: 3000 },
            ReleaseAsset { name: "zee-linux-x64.tar.gz".to_string(), browser_download_url: "https://example.com/zee-linux-x64.tar.gz".to_string(), size: 4000 },
            ReleaseAsset { name: "zeeg-linux-arm64.tar.gz".to_string(), browser_download_url: "https://example.com/zeeg-linux-arm64.tar.gz".to_string(), size: 5000 },
            ReleaseAsset { name: "zee-linux-arm64.tar.gz".to_string(), browser_download_url: "https://example.com/zee-linux-arm64.tar.gz".to_string(), size: 6000 },
            ReleaseAsset { name: "zeeg-windows-x64.zip".to_string(), browser_download_url: "https://example.com/zeeg-windows-x64.zip".to_string(), size: 7000 },
            ReleaseAsset { name: "zee-windows-x64.zip".to_string(), browser_download_url: "https://example.com/zee-windows-x64.zip".to_string(), size: 8000 },
            ReleaseAsset { name: "zeeg-windows-arm64.zip".to_string(), browser_download_url: "https://example.com/zeeg-windows-arm64.zip".to_string(), size: 9000 },
            ReleaseAsset { name: "zee-windows-arm64.zip".to_string(), browser_download_url: "https://example.com/zee-windows-arm64.zip".to_string(), size: 10000 },
        ];

        // macOS arm64
        let mac_gui = find_matching_asset_for_platform(&release_assets, AppType::Gui, "macos", "aarch64").unwrap();
        assert_eq!(mac_gui.name, "zeeg-macos-arm64.zip");
        let mac_cli = find_matching_asset_for_platform(&release_assets, AppType::Cli, "macos", "aarch64").unwrap();
        assert_eq!(mac_cli.name, "zee-macos-arm64.tar.gz");

        // Linux x64
        let lin_gui_x64 = find_matching_asset_for_platform(&release_assets, AppType::Gui, "linux", "x86_64").unwrap();
        assert_eq!(lin_gui_x64.name, "zeeg-linux-x64.tar.gz");
        let lin_cli_x64 = find_matching_asset_for_platform(&release_assets, AppType::Cli, "linux", "x86_64").unwrap();
        assert_eq!(lin_cli_x64.name, "zee-linux-x64.tar.gz");

        // Linux arm64
        let lin_gui_arm64 = find_matching_asset_for_platform(&release_assets, AppType::Gui, "linux", "aarch64").unwrap();
        assert_eq!(lin_gui_arm64.name, "zeeg-linux-arm64.tar.gz");
        let lin_cli_arm64 = find_matching_asset_for_platform(&release_assets, AppType::Cli, "linux", "aarch64").unwrap();
        assert_eq!(lin_cli_arm64.name, "zee-linux-arm64.tar.gz");

        // Windows x64
        let win_gui_x64 = find_matching_asset_for_platform(&release_assets, AppType::Gui, "windows", "x86_64").unwrap();
        assert_eq!(win_gui_x64.name, "zeeg-windows-x64.zip");
        let win_cli_x64 = find_matching_asset_for_platform(&release_assets, AppType::Cli, "windows", "x86_64").unwrap();
        assert_eq!(win_cli_x64.name, "zee-windows-x64.zip");

        // Windows arm64
        let win_gui_arm64 = find_matching_asset_for_platform(&release_assets, AppType::Gui, "windows", "aarch64").unwrap();
        assert_eq!(win_gui_arm64.name, "zeeg-windows-arm64.zip");
        let win_cli_arm64 = find_matching_asset_for_platform(&release_assets, AppType::Cli, "windows", "aarch64").unwrap();
        assert_eq!(win_cli_arm64.name, "zee-windows-arm64.zip");

        // Verify zee- as standard GUI and zee-cli- as CLI
        let standard_gui_assets = vec![
            ReleaseAsset { name: "zee-v0.1.18-macos-arm64.zip".to_string(), browser_download_url: "https://example.com/mac-gui".to_string(), size: 1000 },
            ReleaseAsset { name: "zee-cli-v0.1.18-macos-arm64.zip".to_string(), browser_download_url: "https://example.com/mac-cli".to_string(), size: 500 },
            ReleaseAsset { name: "zee-v0.1.18-windows-x64.zip".to_string(), browser_download_url: "https://example.com/win-gui".to_string(), size: 2000 },
            ReleaseAsset { name: "zee-cli-v0.1.18-windows-x64.zip".to_string(), browser_download_url: "https://example.com/win-cli".to_string(), size: 800 },
            ReleaseAsset { name: "zee-v0.1.18-linux-x64.zip".to_string(), browser_download_url: "https://example.com/lin-gui".to_string(), size: 3000 },
            ReleaseAsset { name: "zee-cli-v0.1.18-linux-x64.zip".to_string(), browser_download_url: "https://example.com/lin-cli".to_string(), size: 900 },
        ];
        let mac_gui_std = find_matching_asset_for_platform(&standard_gui_assets, AppType::Gui, "macos", "aarch64").unwrap();
        assert_eq!(mac_gui_std.name, "zee-v0.1.18-macos-arm64.zip");
        let mac_cli_std = find_matching_asset_for_platform(&standard_gui_assets, AppType::Cli, "macos", "aarch64").unwrap();
        assert_eq!(mac_cli_std.name, "zee-cli-v0.1.18-macos-arm64.zip");

        let win_gui_std = find_matching_asset_for_platform(&standard_gui_assets, AppType::Gui, "windows", "x86_64").unwrap();
        assert_eq!(win_gui_std.name, "zee-v0.1.18-windows-x64.zip");
        let win_cli_std = find_matching_asset_for_platform(&standard_gui_assets, AppType::Cli, "windows", "x86_64").unwrap();
        assert_eq!(win_cli_std.name, "zee-cli-v0.1.18-windows-x64.zip");

        let lin_gui_std = find_matching_asset_for_platform(&standard_gui_assets, AppType::Gui, "linux", "x86_64").unwrap();
        assert_eq!(lin_gui_std.name, "zee-v0.1.18-linux-x64.zip");
        let lin_cli_std = find_matching_asset_for_platform(&standard_gui_assets, AppType::Cli, "linux", "x86_64").unwrap();
        assert_eq!(lin_cli_std.name, "zee-cli-v0.1.18-linux-x64.zip");
    }

    #[test]
    fn test_backwards_compatibility_for_v0_1_13_and_newer() {
        // Modern release assets set generated by GitHub Actions release workflow:
        // - macOS: GUI only (zee-v0.2.0-macos-arm64.zip)
        // - Windows: GUI only (zee-v0.2.0-windows-x64.zip)
        // - Linux: CLI only (zee-cli-v0.2.0-linux-x64.zip)
        let release_assets_v0_2_0 = vec![
            ReleaseAsset { name: "SHA256SUMS.txt".to_string(), browser_download_url: "https://...".into(), size: 281 },
            ReleaseAsset { name: "zee-cli-v0.2.0-linux-x64.zip".to_string(), browser_download_url: "https://...".into(), size: 10000 },
            ReleaseAsset { name: "zee-v0.2.0-macos-arm64.zip".to_string(), browser_download_url: "https://...".into(), size: 12000 },
            ReleaseAsset { name: "zee-v0.2.0-windows-x64.zip".to_string(), browser_download_url: "https://...".into(), size: 13000 },
        ];

        // Verify that modern clients find their assets cleanly
        let modern_mac_gui = find_matching_asset_for_platform(&release_assets_v0_2_0, AppType::Gui, "macos", "aarch64");
        assert!(modern_mac_gui.is_some());
        assert_eq!(modern_mac_gui.unwrap().name, "zee-v0.2.0-macos-arm64.zip");

        let modern_win_gui = find_matching_asset_for_platform(&release_assets_v0_2_0, AppType::Gui, "windows", "x86_64");
        assert!(modern_win_gui.is_some());
        assert_eq!(modern_win_gui.unwrap().name, "zee-v0.2.0-windows-x64.zip");

        let modern_lin_cli = find_matching_asset_for_platform(&release_assets_v0_2_0, AppType::Cli, "linux", "x86_64");
        assert!(modern_lin_cli.is_some());
        assert_eq!(modern_lin_cli.unwrap().name, "zee-cli-v0.2.0-linux-x64.zip");

        // Dual format release assets set (both zip and tar.gz for Linux CLI)
        let release_assets_dual = vec![
            ReleaseAsset { name: "SHA256SUMS.txt".to_string(), browser_download_url: "https://...".into(), size: 281 },
            ReleaseAsset { name: "zee-cli-v0.2.6-linux-x64.zip".to_string(), browser_download_url: "https://...".into(), size: 10000 },
            ReleaseAsset { name: "zee-cli-v0.2.6-linux-x64.tar.gz".to_string(), browser_download_url: "https://...".into(), size: 10000 },
            ReleaseAsset { name: "zee-v0.2.6-macos-arm64.zip".to_string(), browser_download_url: "https://...".into(), size: 12000 },
            ReleaseAsset { name: "zee-v0.2.6-windows-x64.zip".to_string(), browser_download_url: "https://...".into(), size: 13000 },
        ];
        let lin_cli_dual = find_matching_asset_for_platform(&release_assets_dual, AppType::Cli, "linux", "x86_64");
        assert!(lin_cli_dual.is_some());
        assert_eq!(lin_cli_dual.unwrap().name, "zee-cli-v0.2.6-linux-x64.zip");
    }

    #[test]
    fn test_tar_gz_extraction() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use tar::Builder;

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut tar = Builder::new(&mut encoder);
            let test_content = b"fake binary executable content for zee v0.1.1";
            let mut header = tar::Header::new_gnu();
            header.set_path("zee").unwrap();
            header.set_size(test_content.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append(&header, &test_content[..]).unwrap();
            tar.finish().unwrap();
        }
        let tar_gz_bytes = encoder.finish().unwrap();

        let temp_dir = tempfile_staging_dir("test-tar-extract").unwrap();
        let dest_file = temp_dir.join("zee");

        extract_tar_gz_binary(&tar_gz_bytes, "zee", &dest_file).unwrap();
        assert!(dest_file.exists());
        let read_back = fs::read(&dest_file).unwrap();
        assert_eq!(read_back, b"fake binary executable content for zee v0.1.1");
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_zip_app_bundle_extraction() {
        use zip::write::{SimpleFileOptions, ZipWriter};
        use std::io::{Cursor, Write};

        let mut buf = Vec::new();
        {
            let mut zip = ZipWriter::new(Cursor::new(&mut buf));
            let options = SimpleFileOptions::default();
            
            zip.add_directory("zee.app", options).unwrap();
            zip.add_directory("zee.app/Contents", options).unwrap();
            zip.add_directory("zee.app/Contents/MacOS", options).unwrap();
            zip.start_file("zee.app/Contents/MacOS/zeeg", options).unwrap();
            zip.write_all(b"zeeg macos gui binary").unwrap();
            zip.finish().unwrap();
        }

        let temp_dir = tempfile_staging_dir("test-zip-app-extract").unwrap();
        let app_dir = extract_zip_app_bundle(&buf, &temp_dir).unwrap();
        assert!(app_dir.exists());
        assert_eq!(app_dir.file_name().unwrap(), "zee.app");
        assert!(app_dir.join("Contents/MacOS/zeeg").exists());
        let content = fs::read(app_dir.join("Contents/MacOS/zeeg")).unwrap();
        assert_eq!(content, b"zeeg macos gui binary");
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_zip_windows_binary_extraction() {
        use zip::write::{SimpleFileOptions, ZipWriter};
        use std::io::{Cursor, Write};

        let mut buf = Vec::new();
        {
            let mut zip = ZipWriter::new(Cursor::new(&mut buf));
            let options = SimpleFileOptions::default();
            zip.start_file("zee.exe", options).unwrap();
            zip.write_all(b"windows binary data").unwrap();
            zip.finish().unwrap();
        }

        let temp_dir = tempfile_staging_dir("test-zip-win-extract").unwrap();
        let found = extract_zip_binary_candidates(&buf, &["zee.exe"], &temp_dir).unwrap();
        assert_eq!(found, "zee.exe");
        let dest = temp_dir.join("zee.exe");
        assert!(dest.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"windows binary data");
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_untranslocate_path() {
        // Non-translocated path returns itself unchanged
        let normal_path = PathBuf::from("/Applications/Zee.app");
        assert_eq!(untranslocate_path(&normal_path), normal_path);
    }

    #[test]
    fn test_release_workflow_matrix_standard_build_only() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
        let release_yml_path = workspace_root.join(".github/workflows/release.yml");

        assert!(
            release_yml_path.exists(),
            "Release workflow file must exist at {}",
            release_yml_path.display()
        );

        let content = fs::read_to_string(&release_yml_path).expect("Failed to read release.yml");

        // 1. Strictly forbid full-build / non-standard desktop targets in regular release
        assert!(
            !content.contains("linux-desktop-x64"),
            "CRITICAL REGRESSION: .github/workflows/release.yml must NOT contain 'linux-desktop-x64'. Standard release must only build Linux CLI, macOS GUI, and Windows GUI."
        );
        assert!(
            !content.contains("zee-desktop"),
            "CRITICAL REGRESSION: .github/workflows/release.yml must NOT contain 'zee-desktop' archives."
        );
        assert!(
            !content.contains("is_linux_desktop"),
            "CRITICAL REGRESSION: .github/workflows/release.yml must NOT contain 'is_linux_desktop' flags."
        );
        assert!(
            !content.contains(".tar.gz"),
            "CRITICAL REGRESSION: .github/workflows/release.yml must NOT contain '.tar.gz'. Standard releases are strictly unified to .zip archives only."
        );
        assert!(
            !content.contains("tar -"),
            "CRITICAL REGRESSION: .github/workflows/release.yml must NOT contain tar commands. Standard releases must use zip only."
        );

        // 2. Parse matrix.include target names
        let matrix_block = if let Some(start) = content.find("matrix:") {
            if let Some(steps_pos) = content[start..].find("steps:") {
                &content[start..start + steps_pos]
            } else {
                &content[start..]
            }
        } else {
            panic!("matrix section not found in release.yml");
        };

        let target_names: Vec<String> = matrix_block
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                if trimmed.starts_with("- name:") {
                    let name = trimmed.trim_start_matches("- name:").trim();
                    Some(name.to_string())
                } else {
                    None
                }
            })
            .collect();

        // 3. Ensure exact match with standard 3 platform matrix jobs
        assert_eq!(
            target_names,
            vec!["macos-arm64", "linux-x64", "windows-x64"],
            "Standard release matrix must exactly match [macos-arm64, linux-x64, windows-x64]. Found: {:?}",
            target_names
        );
        assert_eq!(
            target_names.len(),
            3,
            "Release workflow must have exactly 3 build targets (macOS GUI+CLI, Linux GUI+CLI, Windows GUI)."
        );

        // 4. Enforce per-OS GUI/CLI binary naming and packaging in release.yml:
        //    macOS   = GUI (Zee.app, Contents/MacOS/Zee) + CLI (zee)
        //    Linux   = GUI (Zee) + CLI (zee)
        //    Windows = GUI only (Zee.exe)
        let content = content.replace("\r\n", "\n");
        let macos_start = content
            .find("# --- macOS:")
            .expect("macOS build section must exist in release.yml");
        let linux_start = content
            .find("# --- Linux:")
            .expect("Linux build section must exist in release.yml");
        let windows_start = content
            .find("# --- Windows:")
            .expect("Windows build section must exist in release.yml");
        let stats_start = content[windows_start..]
            .find("- name: Show sccache stats")
            .map(|o| windows_start + o)
            .expect("sccache stats step must follow Windows build section");

        let macos_section = &content[macos_start..linux_start];
        let linux_section = &content[linux_start..windows_start];
        let windows_section = &content[windows_start..stats_start];

        assert!(
            macos_section.contains("-p zee-gui --bin zeeg")
                && macos_section.contains("dist/Zee.app/Contents/MacOS/Zee")
                && macos_section.contains("<string>Zee</string>"),
            "macOS standard release must build GUI as Zee.app (Contents/MacOS/Zee)"
        );
        assert!(
            macos_section.contains("-p zee-tui --bin zee")
                && macos_section.contains("zee-cli-")
                && macos_section.contains("CLI_ARCHIVE_NAME"),
            "macOS standard release must also build and package CLI (zee-cli-*-macos-arm64.zip) for Homebrew & CLI self-update"
        );

        assert!(
            linux_section.contains("-p zee-gui --bin zeeg")
                && linux_section.contains("libwayland-dev")
                && linux_section.contains("dist/${GUI_ARCHIVE_NAME}/Zee")
                && linux_section.contains(r#"GUI_ARCHIVE_NAME="zee-${TAG_NAME}-${{ matrix.platform }}""#),
            "Linux standard release must build and package GUI (Zee) as zee-*-linux-x64.zip"
        );
        assert!(
            linux_section.contains("-p zee-tui --bin zee")
                && linux_section.contains("dist/${CLI_ARCHIVE_NAME}/zee")
                && linux_section.contains(r#"CLI_ARCHIVE_NAME="zee-cli-${TAG_NAME}-${{ matrix.platform }}""#),
            "Linux standard release must build and package CLI (zee) as zee-cli-*-linux-x64.zip"
        );

        assert!(
            windows_section.contains("-p zee-gui --bin zeeg")
                && windows_section.contains("dist/${GUI_ARCHIVE_NAME}/Zee.exe"),
            "Windows standard release must build GUI as Zee.exe"
        );
        assert!(
            !windows_section.contains("zee-tui")
                && !windows_section.contains("zee-cli-")
                && !windows_section.contains("CLI_ARCHIVE_NAME"),
            "CRITICAL REGRESSION: Windows standard release must be GUI only (no zee-tui / CLI zip)"
        );

        // 5. warm-release-cache.yml must mirror the exact same per-OS build targets
        let warm_yml = fs::read_to_string(workspace_root.join(".github/workflows/warm-release-cache.yml"))
            .expect("warm-release-cache.yml must exist")
            .replace("\r\n", "\n");
        let warm_mac_start = warm_yml
            .find("if: matrix.is_macos")
            .expect("warm-release-cache.yml must have macOS step");
        let warm_linux_start = warm_yml
            .find("if: matrix.is_linux")
            .expect("warm-release-cache.yml must have Linux step");
        let warm_win_start = warm_yml
            .find("if: matrix.is_windows")
            .expect("warm-release-cache.yml must have Windows step");
        // Find the second `if: matrix.is_windows` (build cache step, after Defender optimization)
        let warm_win_build_start = warm_yml[warm_linux_start..]
            .find("if: matrix.is_windows")
            .map(|o| warm_linux_start + o)
            .unwrap_or(warm_win_start);
        assert!(
            warm_yml[warm_mac_start..warm_linux_start].contains("-p zee-gui --bin zeeg")
                && warm_yml[warm_mac_start..warm_linux_start].contains("-p zee-tui --bin zee"),
            "warm-release-cache.yml macOS step must warm both GUI and CLI"
        );
        assert!(
            warm_yml[warm_linux_start..warm_win_build_start].contains("libwayland-dev")
                && warm_yml[warm_linux_start..warm_win_build_start].contains("-p zee-gui --bin zeeg")
                && warm_yml[warm_linux_start..warm_win_build_start].contains("-p zee-tui --bin zee"),
            "warm-release-cache.yml Linux step must install GUI deps and warm both GUI and CLI"
        );
        assert!(
            !warm_yml[warm_win_build_start..].contains("zee-tui"),
            "warm-release-cache.yml Windows step must warm GUI only (no zee-tui)"
        );

        // 6. extended-release.yml must expose opt-in on-demand non-standard targets
        let ext_yml = fs::read_to_string(workspace_root.join(".github/workflows/extended-release.yml"))
            .expect("extended-release.yml must exist")
            .replace("\r\n", "\n");
        for input in ["build_macos_cli:", "build_windows_cli:", "build_linux_gui:"] {
            assert!(
                ext_yml.contains(input),
                "extended-release.yml must expose on-demand input {}",
                input
            );
        }
        assert!(
            !ext_yml.contains("default: true"),
            "extended-release.yml on-demand targets must all default to false so only explicitly requested targets build"
        );
    }

    #[test]
    fn test_release_and_warm_cache_workflows_share_cache_keys() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
        let ci_yml = fs::read_to_string(workspace_root.join(".github/workflows/ci.yml"))
            .expect("ci.yml should exist");
        let release_yml = fs::read_to_string(workspace_root.join(".github/workflows/release.yml"))
            .expect("release.yml should exist");
        let warm_yml = fs::read_to_string(workspace_root.join(".github/workflows/warm-release-cache.yml"))
            .expect("warm-release-cache.yml should exist");
        let toolchain_toml = fs::read_to_string(workspace_root.join("rust-toolchain.toml"))
            .expect("rust-toolchain.toml should exist");

        // Rust toolchain must be pinned to a concrete version to avoid unexpected cache invalidations
        let pinned_channel = toolchain_toml
            .lines()
            .find_map(|line| {
                let t = line.trim();
                t.strip_prefix("channel = \"")
                    .and_then(|rest| rest.strip_suffix('"'))
            })
            .expect("rust-toolchain.toml must define channel = \"1.x.y\"");
        assert!(
            pinned_channel.starts_with("1."),
            "rust-toolchain.toml must pin an explicit Rust release version, got: {pinned_channel}"
        );
        let expected_toolchain_input = format!("toolchain: \"{pinned_channel}\"");

        let ext_yml = fs::read_to_string(workspace_root.join(".github/workflows/extended-release.yml"))
            .expect("extended-release.yml should exist");

        let shared_key = "shared-key: \"release-${{ matrix.name }}\"";
        assert!(release_yml.contains(shared_key), "release.yml must use shared release cache key");
        assert!(warm_yml.contains(shared_key), "warm-release-cache.yml must match release.yml shared cache key");
        assert!(warm_yml.contains("\"rust-toolchain.toml\""), "warm-release-cache.yml must trigger on rust-toolchain.toml changes");
        assert!(
            warm_yml.contains("\".github/workflows/warm-release-cache.yml\""),
            "warm-release-cache.yml must trigger when warm-release-cache.yml itself changes"
        );

        let cache_key_expr = "key: v2-${{ hashFiles('Cargo.toml') }}-${{ steps.cache-env.outputs.key }}";
        for (name, content) in [("ci.yml", &ci_yml), ("release.yml", &release_yml), ("warm-release-cache.yml", &warm_yml)] {
            assert!(content.contains("mozilla-actions/sccache-action@v0.0.11"), "{name} must configure sccache");
            assert!(content.contains("SCCACHE_GHA_ENABLED: \"true\""), "{name} must enable sccache GHA backend");
            assert!(content.contains("dtolnay/rust-toolchain@master"), "{name} must use rust-toolchain@master");
            assert!(content.contains(&expected_toolchain_input), "{name} must pass explicit {expected_toolchain_input} matching rust-toolchain.toml");
            assert!(content.contains("hashFiles('Cargo.toml')"), "{name} must hash root Cargo.toml in rust-cache key");
            assert!(content.contains(cache_key_expr), "{name} must use v2 cache key with cache-env output");
            assert!(content.contains("xcrun --show-sdk-build-version"), "{name} must include macOS SDK build version in cache key to prevent stale bindgen/gpui rebuild loops");
            assert!(content.contains("MACOSX_DEPLOYMENT_TARGET: \"11.0\""), "{name} must pin MACOSX_DEPLOYMENT_TARGET for macos-latest compatibility");
            assert!(!content.contains("macos-15"), "{name} must use macos-latest instead of slow-queue macos-15");
            assert!(content.contains("Add-MpPreference -ExclusionPath"), "{name} must exclude build paths from Windows Defender");
            assert!(content.contains("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER"), "{name} must configure fast lld-link on Windows");
            assert!(content.contains("$lld.Source"), "{name} must extract ApplicationInfo.Source for Get-Command lld-link.exe");
        }

        // extended-release.yml must also stay off slow-queue macos-15 and pin MACOSX_DEPLOYMENT_TARGET
        assert!(!ext_yml.contains("macos-15"), "extended-release.yml must use macos-latest instead of macos-15");
        assert!(ext_yml.contains("MACOSX_DEPLOYMENT_TARGET: \"11.0\""), "extended-release.yml must pin MACOSX_DEPLOYMENT_TARGET");

        // CI must avoid linking 0-test binary harnesses while still type-checking all binaries
        assert!(
            ci_yml.contains("cargo test --workspace --lib --tests && cargo check --workspace --bins"),
            "ci.yml must run --lib --tests plus cargo check --bins instead of linking empty bin test harnesses"
        );
        assert!(
            !ci_yml.contains("--lib --bins --tests"),
            "ci.yml must not pass --bins to cargo test (links GPUI multiple times for 0-test binaries)"
        );
        let gui_toml = fs::read_to_string(workspace_root.join("crates/zee-gui/Cargo.toml"))
            .expect("crates/zee-gui/Cargo.toml should exist");
        let tui_toml = fs::read_to_string(workspace_root.join("crates/zee-tui/Cargo.toml"))
            .expect("crates/zee-tui/Cargo.toml should exist");
        assert_eq!(
            gui_toml.lines().filter(|l| l.trim() == "test = false").count(),
            2,
            "crates/zee-gui/Cargo.toml [[bin]] targets must set test = false so --tests does not link GPUI 3 times"
        );
        assert!(
            !gui_toml.lines().any(|l| l.trim() == r#"name = "zee""#),
            "crates/zee-gui/Cargo.toml must NOT declare a bin named 'zee' (collides with zee-tui in '-p zee-gui --bin zeeg -p zee-tui --bin zee')"
        );
        assert_eq!(
            tui_toml.lines().filter(|l| l.trim() == "test = false").count(),
            2,
            "crates/zee-tui/Cargo.toml [[bin]] targets must set test = false to skip empty bin test harnesses"
        );

        // release.yml Pre-Release Test Gate must reuse CI's Linux cache read-only instead of duplicating 600MB+
        assert!(
            !release_yml.contains("release-test-gate"),
            "release.yml test-release should reuse CI's Linux cache instead of maintaining a duplicate release-test-gate cache"
        );
        assert!(
            release_yml.contains("shared-key: \"ci-x86_64-unknown-linux-gnu\"")
                && release_yml.contains("key: v2-${{ hashFiles('Cargo.toml') }}-linux-gui-cli")
                && release_yml.contains("save-if: false"),
            "release.yml test-release must reuse ci-x86_64-unknown-linux-gnu read-only with matching v2 Linux cache key"
        );
    }

    #[test]
    fn test_resolve_current_executable_resolution() {
        let res = resolve_current_executable();
        assert!(res.is_ok(), "resolve_current_executable should succeed in test environment");
        let exe = res.unwrap();
        assert!(!exe.to_string_lossy().ends_with(" (deleted)"), "Resolved executable should never end with ' (deleted)'");
        assert!(exe.exists(), "Resolved executable path should exist on disk: {:?}", exe);
    }

    #[test]
    fn test_strip_verbatim_prefix_variants() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Users\foo\zee.exe")),
            PathBuf::from(r"C:\Users\foo\zee.exe")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\zee.exe")),
            PathBuf::from(r"\\server\share\zee.exe")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"C:\Program Files\zee\zee.exe")),
            PathBuf::from(r"C:\Program Files\zee\zee.exe")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new("/usr/local/bin/zee")),
            PathBuf::from("/usr/local/bin/zee")
        );
    }

    #[test]
    fn test_generate_windows_update_script_structure_and_contracts() {
        let exe = Path::new(r"\\?\C:\Users\test\zee.exe");
        let new_exe = Path::new(r"\\?\C:\Users\test\AppData\Local\Temp\staging\zee.exe");
        let old_exe = Path::new(r"\\?\C:\Users\test\zee.old");
        let pid = 9876;

        let script = generate_windows_update_script(exe, new_exe, old_exe, pid, true);

        // 1. Must NOT contain verbatim UNC prefixes (\\?\) which break cmd.exe and move/copy/del
        assert!(!script.contains(r"\\?\"), "Generated Windows batch script must NEVER contain \\?\\ prefixes");

        // 2. Must start with @echo off
        assert!(script.starts_with("@echo off"), "Batch script must begin with @echo off");

        // 3. Must embed variables directly rather than relying on cmd.exe /c arg quoting
        assert!(script.contains(r#"set "EXE=C:\Users\test\zee.exe""#));
        assert!(script.contains(r#"set "PID=9876""#));

        // 4. Must contain retry loop and copy fallback
        assert!(script.contains("for /L %%i in (1,1,30) do"));
        assert!(script.contains(r#"copy /y "%NEWEXE%" "%EXE%""#));

        // 5. Must contain self cleanup
        assert!(script.contains(r#"del /f /q "%~f0""#));

        // 6. GUI relaunch must use start "" "%EXE%" after delay
        assert!(script.contains(r#"start "" "C:\Users\test\zee.exe""#));

        // 7. Must wait cleanly for PID exit instead of force-killing with taskkill /F
        //    so Unsaved Changes / Save As dialogs can complete before restart.
        assert!(
            !script.contains("taskkill /F"),
            "Windows update script must not force-kill Zee while unsaved dialogs may be open"
        );
        assert!(script.contains(":wait_exit"));
        assert!(script.contains(r#"tasklist /NH /FI "PID eq %PID%""#));

        // 8. macOS & Unix update scripts must also wait cleanly without kill -9 "$PID"
        let selfupdate_src = include_str!("selfupdate.rs");
        let tests_start = selfupdate_src.find("#[cfg(test)]").expect("tests section must exist");
        let prod_src = &selfupdate_src[..tests_start];
        assert!(
            !prod_src.contains("kill -9 \"$PID\""),
            "Unix/macOS update helper scripts must not force-kill Zee while unsaved dialogs may be open"
        );
    }

    #[test]
    fn test_extract_zip_binary_candidates_nested_folder() {
        use zip::write::{SimpleFileOptions, ZipWriter};
        use std::io::{Cursor, Write};

        let mut buf = Vec::new();
        {
            let mut zip = ZipWriter::new(Cursor::new(&mut buf));
            let options = SimpleFileOptions::default();
            zip.add_directory("zee-v0.2.15-windows-x64", options).unwrap();
            zip.start_file("zee-v0.2.15-windows-x64/zee.exe", options).unwrap();
            zip.write_all(b"windows binary in nested zip folder").unwrap();
            zip.finish().unwrap();
        }

        let temp_dir = tempfile_staging_dir("test-zip-win-nested").unwrap();
        let found = extract_zip_binary_candidates(&buf, &["zee.exe", "zeeg.exe"], &temp_dir).unwrap();
        assert_eq!(found, "zee.exe");
        assert_eq!(fs::read(temp_dir.join("zee.exe")).unwrap(), b"windows binary in nested zip folder");
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_zip_app_bundle_nested_extraction() {
        use zip::write::{SimpleFileOptions, ZipWriter};
        use std::io::{Cursor, Write};

        let mut buf = Vec::new();
        {
            let mut zip = ZipWriter::new(Cursor::new(&mut buf));
            let options = SimpleFileOptions::default();
            
            // Nested inside a release folder like: zee-v0.2.15-macos-arm64/Zee.app/Contents/MacOS/zeeg
            zip.add_directory("zee-v0.2.15-macos-arm64", options).unwrap();
            zip.add_directory("zee-v0.2.15-macos-arm64/Zee.app", options).unwrap();
            zip.add_directory("zee-v0.2.15-macos-arm64/Zee.app/Contents", options).unwrap();
            zip.add_directory("zee-v0.2.15-macos-arm64/Zee.app/Contents/MacOS", options).unwrap();
            zip.start_file("zee-v0.2.15-macos-arm64/Zee.app/Contents/MacOS/zeeg", options).unwrap();
            zip.write_all(b"zeeg macos gui nested binary").unwrap();
            zip.finish().unwrap();
        }

        let temp_dir = tempfile_staging_dir("test-zip-app-nested-extract").unwrap();
        let app_dir = extract_zip_app_bundle(&buf, &temp_dir).unwrap();
        assert!(app_dir.exists(), "Extracted nested .app path must exist: {:?}", app_dir);
        assert_eq!(app_dir.file_name().unwrap(), "Zee.app");
        assert!(app_dir.join("Contents/MacOS/zeeg").exists());
        let content = fs::read(app_dir.join("Contents/MacOS/zeeg")).unwrap();
        assert_eq!(content, b"zeeg macos gui nested binary");
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_extract_zip_binary_strict_name_matching_and_directory_skipping() {
        use zip::write::{SimpleFileOptions, ZipWriter};
        use std::io::{Cursor, Write};

        let mut buf = Vec::new();
        {
            let mut zip = ZipWriter::new(Cursor::new(&mut buf));
            let options = SimpleFileOptions::default();
            
            // 1. Directory named "zee" (should be skipped!)
            zip.add_directory("zee", options).unwrap();
            // 2. File with suffix collision "not_zee" (should NOT match "zee")
            zip.start_file("not_zee", options).unwrap();
            zip.write_all(b"wrong file not_zee").unwrap();
            // 3. File with extension collision "zee.bak" (should NOT match "zee")
            zip.start_file("zee.bak", options).unwrap();
            zip.write_all(b"wrong file zee.bak").unwrap();
            // 4. Genuine binary in nested folder "release-artifacts/zee"
            zip.start_file("release-artifacts/zee", options).unwrap();
            zip.write_all(b"correct linux binary").unwrap();
            zip.finish().unwrap();
        }

        let temp_dir = tempfile_staging_dir("test-zip-binary-strict").unwrap();
        let found = extract_zip_binary_candidates(&buf, &["zee"], &temp_dir).unwrap();
        assert_eq!(found, "zee");
        let dest = temp_dir.join("zee");
        assert!(dest.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"correct linux binary");
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_extract_zip_binary_candidates_strict_and_dir_skip() {
        use zip::write::{SimpleFileOptions, ZipWriter};
        use std::io::{Cursor, Write};

        let mut buf = Vec::new();
        {
            let mut zip = ZipWriter::new(Cursor::new(&mut buf));
            let options = SimpleFileOptions::default();
            
            // 1. Directory named "zee.exe" (must be skipped!)
            zip.add_directory("zee.exe", options).unwrap();
            // 2. Suffix collision "fake_zee.exe"
            zip.start_file("fake_zee.exe", options).unwrap();
            zip.write_all(b"fake binary").unwrap();
            // 3. Nested target binary
            zip.start_file("package/zee.exe", options).unwrap();
            zip.write_all(b"real windows binary").unwrap();
            zip.finish().unwrap();
        }

        let temp_dir = tempfile_staging_dir("test-zip-candidates-strict").unwrap();
        let found = extract_zip_binary_candidates(&buf, &["zee.exe", "zeeg.exe"], &temp_dir).unwrap();
        assert_eq!(found, "zee.exe");
        assert_eq!(fs::read(temp_dir.join("zee.exe")).unwrap(), b"real windows binary");
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_extract_tar_gz_binary_skips_directories_and_nested() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use tar::Builder;

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut tar = Builder::new(&mut encoder);
            
            // Directory named "zee"
            let mut dir_header = tar::Header::new_gnu();
            dir_header.set_path("zee").unwrap();
            dir_header.set_entry_type(tar::EntryType::Directory);
            dir_header.set_size(0);
            dir_header.set_mode(0o755);
            dir_header.set_cksum();
            tar.append(&dir_header, std::io::empty()).unwrap();

            // Real binary in nested path "bin/zee"
            let test_content = b"valid linux cli binary content";
            let mut header = tar::Header::new_gnu();
            header.set_path("bin/zee").unwrap();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(test_content.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append(&header, &test_content[..]).unwrap();
            tar.finish().unwrap();
        }
        let tar_gz_bytes = encoder.finish().unwrap();

        let temp_dir = tempfile_staging_dir("test-tar-dir-skip").unwrap();
        let dest_file = temp_dir.join("zee");

        extract_tar_gz_binary(&tar_gz_bytes, "zee", &dest_file).unwrap();
        assert!(dest_file.exists());
        assert_eq!(fs::read(&dest_file).unwrap(), b"valid linux cli binary content");
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_generate_windows_update_script_with_spaces_and_unicode() {
        // Path containing spaces and Japanese Unicode characters
        let exe = Path::new(r"\\?\C:\Program Files (x86)\Zee テキストエディタ\zee.exe");
        let new_exe = Path::new(r"C:/ユーザー/テスト/AppData/Local/Temp/staging/zee.exe");
        let old_exe = Path::new(r"\\?\C:\Program Files (x86)\Zee テキストエディタ\zee.old");
        let pid = 4321;

        // 1. GUI mode
        let script_gui = generate_windows_update_script(exe, new_exe, old_exe, pid, true);
        assert!(!script_gui.contains(r"\\?\"), "Must strip verbatim prefix completely");
        assert!(script_gui.contains(r#"set "EXE=C:\Program Files (x86)\Zee テキストエディタ\zee.exe""#));
        assert!(script_gui.contains(r#"set "NEWEXE=C:\ユーザー\テスト\AppData\Local\Temp\staging\zee.exe""#));
        assert!(script_gui.contains(r#"set "OLDEXE=C:\Program Files (x86)\Zee テキストエディタ\zee.old""#));
        assert!(script_gui.contains(r#"set "PID=4321""#));
        assert!(script_gui.contains(r#"start "" "C:\Program Files (x86)\Zee テキストエディタ\zee.exe""#));
        assert!(script_gui.contains(r#"move /y "%OLDEXE%" "%EXE%""#), "Must include rollback clause if swap fails");

        // 2. CLI mode (must NOT relaunch a GUI window)
        let script_cli = generate_windows_update_script(exe, new_exe, old_exe, pid, false);
        assert!(!script_cli.contains("start \"\""));
    }

    #[test]
    fn test_real_world_release_assets_contract() {
        for version in &["v0.2.15", "v0.2.16", "v0.2.17", "v0.2.18", "v0.2.19", "v0.2.20", "v0.2.21", "v0.2.22", "v0.2.23", "v0.2.24", "v1.0.0"] {
            let assets = vec![
                ReleaseAsset { name: "SHA256SUMS.txt".to_string(), browser_download_url: "https://...".into(), size: 284 },
                ReleaseAsset { name: format!("zee-cli-{}-linux-x64.zip", version), browser_download_url: "https://...".into(), size: 10_000_000 },
                ReleaseAsset { name: format!("zee-{}-macos-arm64.zip", version), browser_download_url: "https://...".into(), size: 11_000_000 },
                ReleaseAsset { name: format!("zee-{}-windows-x64.zip", version), browser_download_url: "https://...".into(), size: 13_000_000 },
            ];

            let mac = find_matching_asset_for_platform(&assets, AppType::Gui, "macos", "aarch64");
            assert!(mac.is_some(), "macOS GUI asset must match for {}", version);
            assert_eq!(mac.unwrap().name, format!("zee-{}-macos-arm64.zip", version));

            let lin = find_matching_asset_for_platform(&assets, AppType::Cli, "linux", "x86_64");
            assert!(lin.is_some(), "Linux CLI asset must match for {}", version);
            assert_eq!(lin.unwrap().name, format!("zee-cli-{}-linux-x64.zip", version));

            let win = find_matching_asset_for_platform(&assets, AppType::Gui, "windows", "x86_64");
            assert!(win.is_some(), "Windows GUI asset must match for {}", version);
            assert_eq!(win.unwrap().name, format!("zee-v0.2.15-windows-x64.zip").replace("v0.2.15", version));
        }
    }

    #[test]
    fn test_update_check_cache_lifecycle() {
        let _lock = crate::config::TEST_MUTEX.lock().unwrap();
        let temp_dir = std::env::temp_dir().join(format!("zee-test-update-cache-{}", std::process::id()));
        let _ = fs::create_dir_all(&temp_dir);
        crate::config::Config::set_custom_config_dir(Some(temp_dir.clone()));

        // 1. Initially no cache exists
        assert!(UpdateCheckCache::load().is_none());
        assert_eq!(get_cached_available_update(), None);

        // 2. Save cache with older/same version
        let cache_old = UpdateCheckCache {
            last_checked_epoch_secs: 1000,
            latest_version: "0.0.1".to_string(),
            include_prerelease: false,
        };
        cache_old.save().unwrap();
        assert_eq!(UpdateCheckCache::load(), Some(cache_old));
        assert_eq!(get_cached_available_update(), None);

        // 3. Save cache with newer version (e.g. "99.0.0")
        let cache_new = UpdateCheckCache {
            last_checked_epoch_secs: 2000,
            latest_version: "99.0.0".to_string(),
            include_prerelease: false,
        };
        cache_new.save().unwrap();
        assert_eq!(get_cached_available_update(), Some("99.0.0".to_string()));

        crate::config::Config::set_custom_config_dir(None);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_relaunch_gui_execution_does_not_panic() {
        // Point to a harmless path in temp dir
        let temp_bin = std::env::temp_dir().join("test_relaunch_probe");
        let _ = fs::write(&temp_bin, b"#!/bin/sh\nexit 0\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&temp_bin, fs::Permissions::from_mode(0o755));
        }

        // Test non-fatal call (spawns background loop waiting for current PID which won't exit in test)
        let res = relaunch_gui(&temp_bin);
        assert!(res.is_ok(), "relaunch_gui should succeed: {:?}", res);
        let _ = fs::remove_file(&temp_bin);
    }

    #[test]
    fn test_find_matching_asset_excludes_zee_lite_from_gui_and_cli() {
        let assets = vec![
            ReleaseAsset {
                name: "zee-lite-v0.3.18-linux-x64.zip".to_string(),
                browser_download_url: "https://example.com/zee-lite.zip".to_string(),
                size: 2_500_000,
            },
            ReleaseAsset {
                name: "zee-cli-v0.3.18-linux-x64.zip".to_string(),
                browser_download_url: "https://example.com/zee-cli.zip".to_string(),
                size: 20_000_000,
            },
            ReleaseAsset {
                name: "zee-v0.3.18-macos-arm64.zip".to_string(),
                browser_download_url: "https://example.com/zee-macos.zip".to_string(),
                size: 18_000_000,
            },
        ];

        let linux_cli = find_matching_asset_for_platform(&assets, AppType::Cli, "linux", "x86_64");
        assert_eq!(linux_cli.map(|a| a.name.as_str()), Some("zee-cli-v0.3.18-linux-x64.zip"));

        // Linux GUI release is not in assets -> must return None (NOT zee-lite!)
        let linux_gui = find_matching_asset_for_platform(&assets, AppType::Gui, "linux", "x86_64");
        assert!(linux_gui.is_none(), "zee-lite archive must never be mistaken for a GUI asset");

        // Even if only zee-lite exists, neither Gui nor Cli should auto-select it
        let lite_only = vec![assets[0].clone()];
        assert!(find_matching_asset_for_platform(&lite_only, AppType::Gui, "linux", "x86_64").is_none());
        assert!(find_matching_asset_for_platform(&lite_only, AppType::Cli, "linux", "x86_64").is_none());
    }

    #[test]
    fn test_extract_zip_app_bundle_ignores_zip_slip_entries() {
        use std::io::{Cursor, Write};
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("../escaped.txt", opts).unwrap();
            zw.write_all(b"evil").unwrap();
            zw.start_file("Zee.app/Contents/MacOS/zee-gui", opts).unwrap();
            zw.write_all(b"ok").unwrap();
            zw.finish().unwrap();
        }
        let parent = std::env::temp_dir().join("zee_test_zip_slip_app");
        let dest = parent.join("stage");
        let _ = fs::remove_dir_all(&parent);
        fs::create_dir_all(&dest).unwrap();

        let app_path = extract_zip_app_bundle(buf.get_ref(), &dest).unwrap();
        assert_eq!(app_path, dest.join("Zee.app"));
        assert!(!parent.join("escaped.txt").exists(), "Zip Slip entry must NOT escape staging dir");
        assert!(dest.join("Zee.app/Contents/MacOS/zee-gui").exists());

        let _ = fs::remove_dir_all(&parent);
    }

    #[test]
    fn test_pass3_selfupdate_semver_build_macosx_skip_and_utf8_bat() {
        // 1. SemVer +build metadata and uppercase V prefix
        assert!(!is_newer("0.4.16", "0.4.16+20261207"));
        assert!(!is_newer("0.4.16", "V0.4.15"));
        assert!(is_newer("V0.4.15+abc", "V0.4.16+def"));

        // 2. extract_zip_app_bundle skips leading __MACOSX/Zee.app metadata
        use std::io::{Cursor, Write};
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("__MACOSX/Zee.app/._Contents", opts).unwrap();
            zw.write_all(b"appledouble").unwrap();
            zw.start_file("Zee.app/Contents/MacOS/zee-gui", opts).unwrap();
            zw.write_all(b"real-binary").unwrap();
            zw.finish().unwrap();
        }
        let parent = std::env::temp_dir().join(format!("zee_test_macosx_{}", std::process::id()));
        let dest = parent.join("stage");
        let _ = fs::remove_dir_all(&parent);
        fs::create_dir_all(&dest).unwrap();
        let app_path = extract_zip_app_bundle(buf.get_ref(), &dest).unwrap();
        assert_eq!(app_path, dest.join("Zee.app"), "Must skip __MACOSX/Zee.app metadata");
        let _ = fs::remove_dir_all(&parent);

        // 3. Windows update script includes UTF-8 chcp 65001, escapes %, and cleans staging dir
        let script = generate_windows_update_script(
            Path::new(r"C:\Users\太郎\100%dir\zeeg.exe"),
            Path::new(r"C:\Users\太郎\Temp\stage1\zeeg.exe"),
            Path::new(r"C:\Users\太郎\100%dir\zeeg.old"),
            1234,
            true,
        );
        assert!(script.contains("chcp 65001 >nul"));
        assert!(script.contains("100%%dir"));
        assert!(script.contains(r#"rmdir /s /q "C:\Users\太郎\Temp\stage1""#));

        // 4. UpdateCheckCache backward-compatible deserialization (missing include_prerelease defaults to false)
        let legacy_json = r#"{"last_checked_epoch_secs": 12345, "latest_version": "0.5.0"}"#;
        let parsed: UpdateCheckCache = serde_json::from_str(legacy_json).unwrap();
        assert!(!parsed.include_prerelease);
        assert_eq!(parsed.latest_version, "0.5.0");

        // 5. Security & cross-platform safety contracts in selfupdate.rs production code
        let src = include_str!("selfupdate.rs").replace("\r\n", "\n");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
        assert!(
            prod.contains("fn ShellExecuteW(") && !prod.contains(r#".args(["/c", "start""#),
            "Windows open_url must use ShellExecuteW rather than cmd /c start"
        );
        assert!(
            prod.contains(r#"&["Zee.exe", "zeeg.exe", "zee.exe"]"#),
            "Windows GUI self-update must prioritize Zee.exe over legacy zeeg.exe and zee.exe"
        );
        assert!(
            prod.contains(r#"&["Zee", "zeeg"]"#),
            "Linux GUI self-update must prioritize Zee over legacy zeeg"
        );
        assert!(
            prod.contains(r#"open \"$2\""#) && prod.contains(r#".arg("zee-relaunch")"#),
            "Unix relaunch_gui must pass target paths as positional args ($1/$2)"
        );
        assert!(
            !prod.contains("let _ = fs::copy(&new_bin_path, &temp_target);"),
            "Unix CLI in-place update must check fs::copy result instead of discarding errors"
        );
        assert!(
            prod.contains("c.include_prerelease == include_prerelease"),
            "check_background_update must invalidate cache when include_prerelease changes"
        );
    }

    #[test]
    fn test_release_workflow_macos_cli_assets_and_homebrew_tap_sync_contracts() {
        // 1. Verify release.yml builds macOS GUI + macOS CLI + Linux CLI + Windows GUI and triggers Homebrew tap sync
        let release_yml = include_str!("../../../.github/workflows/release.yml").replace("\r\n", "\n");
        assert!(
            release_yml.contains("-p zee-gui --bin zeeg -p zee-tui --bin zee"),
            "macOS release job must build both GUI (zeeg) and CLI (zee) so Homebrew & CLI self-update work on macOS"
        );
        assert!(
            release_yml.contains(r#"CLI_ARCHIVE_NAME="zee-cli-${TAG_NAME}-${{ matrix.platform }}""#)
                && release_yml.contains(r#"zip -r "${CLI_ARCHIVE_NAME}.zip" "${CLI_ARCHIVE_NAME}""#),
            "macOS release job must package zee-cli-<tag>-macos-arm64.zip"
        );
        assert!(
            release_yml.contains("sync-homebrew-tap:")
                && release_yml.contains("kh813/homebrew-tap/dispatches"),
            "release.yml must include sync-homebrew-tap job to keep Homebrew tap synchronized"
        );

        // 2. Verify find_matching_asset_for_platform resolves all 5 release artifacts accurately
        let make_asset = |name: &str| ReleaseAsset {
            name: name.to_string(),
            browser_download_url: format!("https://example.invalid/{}", name),
            size: 1024,
        };
        let assets = vec![
            make_asset("SHA256SUMS.txt"),
            make_asset("zee-v0.4.18-macos-arm64.zip"),
            make_asset("zee-cli-v0.4.18-macos-arm64.zip"),
            make_asset("zee-v0.4.18-linux-x64.zip"),
            make_asset("zee-cli-v0.4.18-linux-x64.zip"),
            make_asset("zee-v0.4.18-windows-x64.zip"),
        ];

        assert_eq!(
            find_matching_asset_for_platform(&assets, AppType::Gui, "macos", "aarch64")
                .map(|a| a.name.as_str()),
            Some("zee-v0.4.18-macos-arm64.zip")
        );
        assert_eq!(
            find_matching_asset_for_platform(&assets, AppType::Cli, "macos", "aarch64")
                .map(|a| a.name.as_str()),
            Some("zee-cli-v0.4.18-macos-arm64.zip"),
            "macOS CLI self-updater must match zee-cli-*-macos-arm64.zip instead of failing with None"
        );
        assert_eq!(
            find_matching_asset_for_platform(&assets, AppType::Gui, "linux", "x86_64")
                .map(|a| a.name.as_str()),
            Some("zee-v0.4.18-linux-x64.zip"),
            "Linux GUI self-updater must match zee-*-linux-x64.zip"
        );
        assert_eq!(
            find_matching_asset_for_platform(&assets, AppType::Cli, "linux", "x86_64")
                .map(|a| a.name.as_str()),
            Some("zee-cli-v0.4.18-linux-x64.zip")
        );
        assert_eq!(
            find_matching_asset_for_platform(&assets, AppType::Gui, "windows", "x86_64")
                .map(|a| a.name.as_str()),
            Some("zee-v0.4.18-windows-x64.zip")
        );
    }

    #[test]
    fn test_extract_capitalized_gui_binaries_zee_and_zee_exe() {
        use std::io::{Cursor, Write};
        use zip::write::{SimpleFileOptions, ZipWriter};

        // 1. Windows GUI archive containing Zee.exe
        let mut win_buf = Vec::new();
        {
            let mut zw = ZipWriter::new(Cursor::new(&mut win_buf));
            let opts = SimpleFileOptions::default();
            zw.start_file("zee-v0.4.21-windows-x64/Zee.exe", opts).unwrap();
            zw.write_all(b"windows gui Zee.exe").unwrap();
            zw.finish().unwrap();
        }
        let win_dir = tempfile_staging_dir("test-win-cap-gui").unwrap();
        let found_win = extract_zip_binary_candidates(&win_buf, &["Zee.exe", "zeeg.exe", "zee.exe"], &win_dir).unwrap();
        assert_eq!(found_win, "Zee.exe");
        assert_eq!(fs::read(win_dir.join("Zee.exe")).unwrap(), b"windows gui Zee.exe");
        let _ = fs::remove_dir_all(&win_dir);

        // 2. Linux GUI archive containing Zee (and legacy fallback to zeeg)
        let mut lin_buf = Vec::new();
        {
            let mut zw = ZipWriter::new(Cursor::new(&mut lin_buf));
            let opts = SimpleFileOptions::default();
            zw.start_file("zee-v0.4.21-linux-x64/Zee", opts).unwrap();
            zw.write_all(b"linux gui Zee").unwrap();
            zw.start_file("zee-v0.4.21-linux-x64/Zee.desktop", opts).unwrap();
            zw.write_all(b"[Desktop Entry]").unwrap();
            zw.finish().unwrap();
        }
        let lin_dir = tempfile_staging_dir("test-lin-cap-gui").unwrap();
        let found_lin = extract_zip_binary_candidates(&lin_buf, &["Zee", "zeeg"], &lin_dir).unwrap();
        assert_eq!(found_lin, "Zee");
        assert_eq!(fs::read(lin_dir.join("Zee")).unwrap(), b"linux gui Zee");
        let _ = fs::remove_dir_all(&lin_dir);
    }

    #[test]
    fn test_web_redirect_fallback_parsers_for_github_api_rate_limit() {
        // 1. parse_tag_from_release_url extracts tag cleanly from full & relative URLs
        assert_eq!(
            parse_tag_from_release_url("https://github.com/kh813/zee/releases/tag/v0.4.18"),
            Some("v0.4.18".to_string())
        );
        assert_eq!(
            parse_tag_from_release_url("/kh813/zee/releases/tag/v0.4.18?foo=1#top"),
            Some("v0.4.18".to_string())
        );
        assert_eq!(parse_tag_from_release_url("https://github.com/kh813/zee/releases"), None);

        // 2. parse_assets_from_sha256sums parses valid checksums, skips invalid/traversal entries,
        //    and feeds directly into find_matching_asset_for_platform
        let sums = "\
5387686e54b405c658ce11edcc9ba7cb9e98b3c54da4cbb842dfc91e61ce3096  zee-cli-v0.4.18-linux-x64.zip
68751cad1e6f38803ea943c9b389d90b10c28e5191ebd7234464a5c0dcc1cc59 *zee-cli-v0.4.18-macos-arm64.zip
5a55cb6b88a5fcfdb194f86c338b7cd31993d2e1040b81e69a3f0197c3c3f8da  zee-v0.4.18-macos-arm64.zip
cf9085e29bd837044426f32cee3aeb6e1dc24e5306bf0cf7953d281529ff9334  zee-v0.4.18-windows-x64.zip
not-a-sha256  ignored.zip
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  ../evil.zip
";
        let assets = parse_assets_from_sha256sums("v0.4.18", sums);
        assert_eq!(assets.len(), 4);
        assert_eq!(
            find_matching_asset_for_platform(&assets, AppType::Cli, "macos", "aarch64")
                .map(|a| (a.name.as_str(), a.browser_download_url.as_str())),
            Some((
                "zee-cli-v0.4.18-macos-arm64.zip",
                "https://github.com/kh813/zee/releases/download/v0.4.18/zee-cli-v0.4.18-macos-arm64.zip"
            ))
        );
        assert_eq!(
            find_matching_asset_for_platform(&assets, AppType::Gui, "macos", "aarch64")
                .map(|a| a.name.as_str()),
            Some("zee-v0.4.18-macos-arm64.zip")
        );
    }
}
