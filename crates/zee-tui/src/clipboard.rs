//! Terminal clipboard integration.
//!
//! # Design Note
//! Always emits an OSC 52 escape sequence so yanking/copying works over SSH and on headless
//! Linux terminals without X11/Wayland.
//! - On macOS and Windows: mirrors to/reads from the local OS clipboard via text-only `arboard`.
//! - On Linux: invokes native Wayland/X11 clipboard CLI helpers (`wl-copy`/`wl-paste`,
//!   `xclip`, `xsel`) when a display session is active so the Linux CLI binary avoids linking
//!   the `x11rb` X11 protocol crate.

use std::io::{self, Write};
use base64::{Engine as _, engine::general_purpose};
#[cfg(not(target_os = "linux"))]
use arboard::Clipboard;

pub fn set_clipboard(text: &str) -> io::Result<()> {
    // 1. OSC 52 (for remote environments like SSH and headless Linux)
    let b64 = general_purpose::STANDARD.encode(text);
    let osc52 = format!("\x1b]52;c;{}\x07", b64);
    io::stdout().write_all(osc52.as_bytes())?;
    io::stdout().flush()?;

    // 2. Platform clipboard (local desktop environments)
    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(mut clipboard) = Clipboard::new() {
            let _ = clipboard.set_text(text.to_string());
        }
    }
    #[cfg(target_os = "linux")]
    {
        set_clipboard_linux(text);
    }

    Ok(())
}

pub fn get_clipboard() -> Option<String> {
    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(mut clipboard) = Clipboard::new() {
            return clipboard.get_text().ok();
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        get_clipboard_linux()
    }
}

#[cfg(target_os = "linux")]
fn pipe_to_command(program: &str, args: &[&str], text: &str) -> bool {
    use std::process::{Command, Stdio};
    // Redirect stdout/stderr to null so X11 clipboard helpers (e.g. xclip) that fork a
    // background selection holder never block waiting on inherited pipes.
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn read_from_command(program: &str, args: &[&str]) -> Option<String> {
    use std::process::{Command, Stdio};
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if output.status.success() {
        String::from_utf8(output.stdout).ok()
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn set_clipboard_linux(text: &str) {
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let has_x11 = std::env::var_os("DISPLAY")
        .map(|v| !v.is_empty())
        .unwrap_or(false);

    if has_wayland && pipe_to_command("wl-copy", &[], text) {
        return;
    }
    if has_x11 {
        if pipe_to_command("xclip", &["-selection", "clipboard"], text) {
            return;
        }
        let _ = pipe_to_command("xsel", &["--clipboard", "--input"], text);
    }
}

#[cfg(target_os = "linux")]
fn get_clipboard_linux() -> Option<String> {
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let has_x11 = std::env::var_os("DISPLAY")
        .map(|v| !v.is_empty())
        .unwrap_or(false);

    if has_wayland {
        if let Some(text) = read_from_command("wl-paste", &["--no-newline"]) {
            return Some(text);
        }
    }
    if has_x11 {
        if let Some(text) = read_from_command("xclip", &["-selection", "clipboard", "-o"]) {
            return Some(text);
        }
        if let Some(text) = read_from_command("xsel", &["--clipboard", "--output"]) {
            return Some(text);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_set_clipboard_does_not_fail_in_headless_env() {
        // Must succeed even without a display server (OSC 52 path).
        assert!(set_clipboard("hello zee").is_ok());
    }
}
