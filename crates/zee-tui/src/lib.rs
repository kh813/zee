pub mod app;
pub mod renderer;
pub mod layout;
pub mod clipboard;
pub mod widgets;

use anyhow::Result;

/// Returns the formatted version banner for the CLI binary, distinguishing full `zee`
/// builds from lightweight `zee-lite` (`--no-default-features`) builds.
pub fn cli_version_string() -> String {
    if zee_core::is_lite_build() {
        format!("zee-lite v{} (lite)", env!("CARGO_PKG_VERSION"))
    } else {
        format!("zee v{}", env!("CARGO_PKG_VERSION"))
    }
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
mod lite_build_tests {
    use super::*;

    #[test]
    fn test_cli_version_string_and_lite_feature_flags() {
        let ver = cli_version_string();
        if zee_core::is_lite_build() {
            assert!(ver.starts_with("zee-lite v"), "Lite build version must start with 'zee-lite v', got: {}", ver);
            assert!(ver.contains("(lite)"));
            assert!(!zee_core::HAS_WASM_PLUGINS);
            assert!(!zee_core::HAS_LUA_PLUGINS);
            assert!(!zee_core::HAS_NETWORK);
            assert!(zee_core::selfupdate::check_latest(zee_core::selfupdate::AppType::Cli).is_err());
            assert!(zee_core::gdrive::GDriveManager::list_files(None, None).is_err());
            assert!(zee_core::plugin::PluginManager::fetch_registry(None).is_err());
        } else {
            assert!(ver.starts_with("zee v"), "Full build version must start with 'zee v', got: {}", ver);
            assert!(zee_core::HAS_WASM_PLUGINS);
            assert!(zee_core::HAS_LUA_PLUGINS);
            assert!(zee_core::HAS_NETWORK);
        }
    }
}
