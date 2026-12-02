//! Terminal clipboard integration.
//!
//! # Design Note
//! Always emits an OSC 52 escape sequence so yanking/copying works over SSH and on headless
//! embedded Linux terminals without X11/Wayland. When the `clipboard` feature is enabled
//! (default builds), also mirrors to/reads from the local OS clipboard via `arboard`.

use std::io::{self, Write};
use base64::{Engine as _, engine::general_purpose};
#[cfg(feature = "clipboard")]
use arboard::Clipboard;

pub fn set_clipboard(text: &str) -> io::Result<()> {
    // 1. OSC 52 (for remote environments like SSH and headless embedded Linux)
    let b64 = general_purpose::STANDARD.encode(text);
    let osc52 = format!("\x1b]52;c;{}\x07", b64);
    io::stdout().write_all(osc52.as_bytes())?;
    io::stdout().flush()?;

    // 2. Platform clipboard (local desktop environments when `clipboard` feature is enabled)
    #[cfg(feature = "clipboard")]
    if let Ok(mut clipboard) = Clipboard::new() {
        let _ = clipboard.set_text(text.to_string());
    }
    
    Ok(())
}

pub fn get_clipboard() -> Option<String> {
    #[cfg(feature = "clipboard")]
    {
        if let Ok(mut clipboard) = Clipboard::new() {
            return clipboard.get_text().ok();
        }
    }
    None
}
