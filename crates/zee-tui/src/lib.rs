pub mod app;
pub mod renderer;
pub mod layout;
pub mod clipboard;
pub mod widgets;

use anyhow::Result;

/// Returns the formatted version banner for the CLI binary.
pub fn cli_version_string() -> String {
    format!("zee v{}", env!("CARGO_PKG_VERSION"))
}

/// Run the Zee Terminal User Interface (CLI/TUI) with the provided argument list.
pub fn run_tui(args: Vec<String>) -> Result<()> {
    if args.len() == 1 && (args[0] == "--version" || args[0] == "-V") {
        println!("{}", cli_version_string());
        return Ok(());
    }
    let targets = zee_core::cli::parse_file_targets(&args);
    let mut app = app::App::with_targets(targets.clone())?;
    if targets.is_empty() {
        if let Some(session) = zee_core::session::UpdateSession::load_and_clear() {
            app.restore_session(session);
        }
    } else {
        zee_core::session::UpdateSession::clear();
    }
    app.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_version_string() {
        let ver = cli_version_string();
        assert!(ver.starts_with("zee v"), "CLI version must start with 'zee v', got: {}", ver);
    }
}
