use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTarget {
    pub path: PathBuf,
    pub line: Option<usize>,
    pub col: Option<usize>,
}

/// Parse command-line file arguments into `FileTarget` structures.
///
/// Supports:
/// - Plain paths: `file.rs`
/// - Colon line numbers: `file.rs:42`
/// - Colon line and column: `file.rs:42:15`
/// - Plus line syntax: `+42 file.rs` or `file.rs +42`
pub fn parse_file_targets(args: &[String]) -> Vec<FileTarget> {
    let mut targets: Vec<FileTarget> = Vec::new();
    let mut pending_line = None;
    let mut parse_options = true;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];

        if parse_options && arg == "--" {
            parse_options = false;
            i += 1;
            continue;
        }

        // Skip command-line options/flags like --gui, -g, -v, --help, etc.
        if parse_options && arg.starts_with('-') && arg != "-" {
            i += 1;
            continue;
        }

        // Format: +<line> (e.g. +42)
        if parse_options && arg.starts_with('+') && arg.len() > 1 && arg[1..].chars().all(|c| c.is_ascii_digit()) {
            if let Ok(line) = arg[1..].parse::<usize>() {
                if let Some(last) = targets.last_mut() {
                    if last.line.is_none() {
                        last.line = Some(line);
                        i += 1;
                        continue;
                    }
                }
                pending_line = Some(line);
                i += 1;
                continue;
            }
        }

        // If path exists on disk as-is, keep it intact (could contain unusual chars)
        let path_obj = PathBuf::from(arg);
        if path_obj.exists() {
            // Ignore macOS .app bundles accidentally passed as arguments
            if path_obj.extension().and_then(|e| e.to_str()) == Some("app") {
                i += 1;
                continue;
            }
            targets.push(FileTarget {
                path: path_obj,
                line: pending_line.take(),
                col: None,
            });
            i += 1;
            continue;
        }

        // Try parsing path:line:col or path:line using sequential `rsplit_once(':')`
        // so Windows drive prefixes (`C:\foo.rs:42`) and Unix colons (`/12:30/a.log:42`) stay intact.
        if let Some((prefix, last)) = arg.rsplit_once(':') {
            if let Ok(n1) = last.parse::<usize>() {
                if let Some((path_str, line_str)) = prefix.rsplit_once(':') {
                    if let Ok(line) = line_str.parse::<usize>() {
                        if !path_str.is_empty() {
                            targets.push(FileTarget {
                                path: PathBuf::from(path_str),
                                line: Some(line),
                                col: Some(n1),
                            });
                            pending_line = None;
                            i += 1;
                            continue;
                        }
                    }
                }
                if !prefix.is_empty() {
                    targets.push(FileTarget {
                        path: PathBuf::from(prefix),
                        line: Some(n1),
                        col: None,
                    });
                    pending_line = None;
                    i += 1;
                    continue;
                }
            }
        }

        targets.push(FileTarget {
            path: path_obj,
            line: pending_line.take(),
            col: None,
        });
        i += 1;
    }

    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_file_targets() {
        let args = vec!["src/main.rs".to_string()];
        let targets = parse_file_targets(&args);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].path, PathBuf::from("src/main.rs"));
        assert_eq!(targets[0].line, None);
        assert_eq!(targets[0].col, None);

        let args = vec!["src/main.rs:42".to_string()];
        let targets = parse_file_targets(&args);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].path, PathBuf::from("src/main.rs"));
        assert_eq!(targets[0].line, Some(42));
        assert_eq!(targets[0].col, None);

        let args = vec!["src/main.rs:42:15".to_string()];
        let targets = parse_file_targets(&args);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].path, PathBuf::from("src/main.rs"));
        assert_eq!(targets[0].line, Some(42));
        assert_eq!(targets[0].col, Some(15));

        let args = vec!["+100".to_string(), "foo.rs".to_string()];
        let targets = parse_file_targets(&args);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].path, PathBuf::from("foo.rs"));
        assert_eq!(targets[0].line, Some(100));

        let args = vec!["bar.rs".to_string(), "+200".to_string()];
        let targets = parse_file_targets(&args);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].path, PathBuf::from("bar.rs"));
        assert_eq!(targets[0].line, Some(200));

        let args = vec!["--gui".to_string(), "main.rs:10".to_string(), "-g".to_string()];
        let targets = parse_file_targets(&args);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].path, PathBuf::from("main.rs"));
        assert_eq!(targets[0].line, Some(10));

        // macOS .app bundle path should be ignored even if passed
        let app_dir = std::env::temp_dir().join("FakeApp.app");
        std::fs::create_dir_all(&app_dir).unwrap();
        let args = vec![app_dir.to_str().unwrap().to_string(), "valid.rs".to_string()];
        let targets = parse_file_targets(&args);
        let _ = std::fs::remove_dir_all(&app_dir);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].path, PathBuf::from("valid.rs"));

        // Windows drive-letter paths and Unix paths containing colons must preserve prefixes
        let win_args = vec![r"C:\Users\alice\main.rs:42".to_string()];
        let win_targets = parse_file_targets(&win_args);
        assert_eq!(win_targets.len(), 1);
        assert_eq!(win_targets[0].path, PathBuf::from(r"C:\Users\alice\main.rs"));
        assert_eq!(win_targets[0].line, Some(42));
        assert_eq!(win_targets[0].col, None);

        let win_col_args = vec![r"C:\Users\alice\main.rs:42:7".to_string()];
        let win_col_targets = parse_file_targets(&win_col_args);
        assert_eq!(win_col_targets[0].path, PathBuf::from(r"C:\Users\alice\main.rs"));
        assert_eq!(win_col_targets[0].line, Some(42));
        assert_eq!(win_col_targets[0].col, Some(7));

        let colon_dir = vec!["/var/log/12:30/app.log:99".to_string()];
        let colon_targets = parse_file_targets(&colon_dir);
        assert_eq!(colon_targets[0].path, PathBuf::from("/var/log/12:30/app.log"));
        assert_eq!(colon_targets[0].line, Some(99));

        // Leading colon `:42` must not produce an empty path
        let leading_colon = vec![":42".to_string()];
        let lc_targets = parse_file_targets(&leading_colon);
        assert_eq!(lc_targets[0].path, PathBuf::from(":42"));
        assert_eq!(lc_targets[0].line, None);

        // `--` stops option parsing so dash-prefixed filenames can be opened
        let dash_args = vec!["--".to_string(), "-notes.md".to_string()];
        let dash_targets = parse_file_targets(&dash_args);
        assert_eq!(dash_targets.len(), 1);
        assert_eq!(dash_targets[0].path, PathBuf::from("-notes.md"));
    }
}
