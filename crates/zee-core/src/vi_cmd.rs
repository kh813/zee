//! Ex command parser and data types for vi/vim mode.

/// Normalizes only full-width ASCII (`！`..`～`) and full-width space (`　`) in Ex commands
/// without corrupting Japanese Hiragana/Katakana text (e.g. `あいうえお` in `:%s/` or file paths).
fn normalize_ex_char(c: char) -> char {
    match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFF01 + 0x21).unwrap_or(c),
        '\u{3000}' => ' ',
        _ => c,
    }
}

/// Range for Ex commands (e.g., `%`, `1,10`, or current line).
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum ExRange {
    /// Current line (default when no range specified)
    CurrentLine,
    /// Entire buffer (`%` or `1,$`)
    EntireBuffer,
    /// Explicit line range (1-based, inclusive, `start,end`)
    LineRange(usize, usize),
}

/// Represents a parsed Ex command (e.g. `:w`, `:q!`, `:42`, `:%s/foo/bar/g`).
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum ExCommand {
    /// `:w[!] [path]` - Write buffer to file.
    Write { path: Option<String>, force: bool },
    /// `:q[!]` - Quit current window / tab.
    Quit { force: bool },
    /// `:wq[!] [path]` or `:x[!] [path]` - Write and quit.
    WriteQuit { path: Option<String>, force: bool },
    /// `:qa[!]` - Quit all tabs.
    QuitAll { force: bool },
    /// `:wqa[!]` - Write and quit all tabs.
    WriteQuitAll { force: bool },
    /// `:e[!] [path]` - Edit / reload file.
    Edit { path: Option<String>, force: bool },
    /// `:<number>` - Jump to line number (1-based).
    GoToLine(usize),
    /// `:noh` or `:nohlsearch` - Clear search highlight.
    NoHighlight,
    /// `:bn` or `:bnext` - Next buffer/tab.
    BufferNext,
    /// `:bp` or `:bprev` - Previous buffer/tab.
    BufferPrev,
    /// `:set [option]` - Set option (e.g., `nu`, `nonu`, `wrap`, `nowrap`).
    Set { option: String, value: Option<String> },
    /// `:[range]s/pattern/replacement/[flags]` - Substitute command.
    Substitute {
        range: ExRange,
        pattern: String,
        replacement: String,
        global: bool,
        ignore_case: bool,
    },
    /// `:plugin [subcmd] [arg] [extra]` - Plugin management (e.g., `:plugin install <id>`, `:plugin repo add <url>`).
    Plugin {
        subcmd: String,
        arg: Option<String>,
        extra: Option<String>,
    },
    /// `:r [path]` - Read file content and insert after current line.
    ReadFile(String),
    /// `:r ![command]` - Run shell command and insert output after current line.
    ReadCommand(String),
    /// `:![command]` - Execute shell command and show output.
    Shell(String),
    /// `:[range]g[!]/{pattern}/[d]` or `:[range]v/{pattern}/[d]` - Global command.
    Global {
        pattern: String,
        invert: bool,
        action: String,
    },
    /// Empty command (e.g. `:` alone).
    Empty,
    /// Unknown or unsupported command string.
    Unknown(String),
}

fn parse_substitute(body: &str) -> Option<ExCommand> {
    // Check if the command starts with an optional range followed by 's'
    let (range, s_rest) = if let Some(rest) = body.strip_prefix('%') {
        let rest = rest.trim_start();
        if rest.starts_with('s') {
            (ExRange::EntireBuffer, &rest[1..])
        } else {
            return None;
        }
    } else if body.starts_with('s') {
        (ExRange::CurrentLine, &body[1..])
    } else {
        // Check for "start,end s..." or "start,end s/..."
        if let Some((range_part, after_comma)) = body.split_once(',') {
            if let Ok(start_l) = range_part.trim().parse::<usize>() {
                let after_trimmed = after_comma.trim_start();
                // Find where the number ends
                let end_digits_len = after_trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
                if end_digits_len > 0 {
                    let end_str = &after_trimmed[..end_digits_len];
                    if let Ok(end_l) = end_str.parse::<usize>() {
                        let rest = after_trimmed[end_digits_len..].trim_start();
                        if rest.starts_with('s') {
                            (ExRange::LineRange(start_l, end_l), &rest[1..])
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                } else if after_trimmed.starts_with('$') {
                    // e.g. 1,$s/foo/bar/ or 5,$s/foo/bar/
                    let rest = after_trimmed[1..].trim_start();
                    if rest.starts_with('s') {
                        let ex_range = if start_l <= 1 {
                            ExRange::EntireBuffer
                        } else {
                            ExRange::LineRange(start_l, usize::MAX)
                        };
                        (ex_range, &rest[1..])
                    } else {
                        return None;
                    }
                } else {
                    return None;
                }
            } else {
                return None;
            }
        } else {
            return None;
        }
    };

    if s_rest.is_empty() {
        return None;
    }

    let mut chars = s_rest.chars();
    let delimiter = chars.next()?;
    if delimiter.is_alphanumeric() || delimiter.is_whitespace() {
        return None;
    }

    // Parse pattern and replacement taking backslash escaping into account
    let rest_str = &s_rest[delimiter.len_utf8()..];
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars_iter = rest_str.chars().peekable();
    let mut escaped = false;

    while let Some(c) = chars_iter.next() {
        if escaped {
            if c == delimiter {
                current.push(c);
            } else {
                current.push('\\');
                current.push(c);
            }
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == delimiter {
            parts.push(std::mem::take(&mut current));
            if parts.len() == 2 {
                break;
            }
        } else {
            current.push(c);
        }
    }
    if escaped {
        current.push('\\');
    }

    if parts.len() < 2 {
        // e.g. s/foo/bar (without trailing delimiter)
        parts.push(current);
    }

    let pattern = parts.get(0).cloned().unwrap_or_default();
    let replacement = parts.get(1).cloned().unwrap_or_default();
    let flags: String = chars_iter.collect();

    let global = flags.contains('g');
    let ignore_case = flags.contains('i');

    Some(ExCommand::Substitute {
        range,
        pattern,
        replacement,
        global,
        ignore_case,
    })
}

fn parse_global(body: &str) -> Option<ExCommand> {
    let s = body.strip_prefix('%').unwrap_or(body).trim();
    let (invert, rest) = if let Some(r) = s.strip_prefix("g!") {
        (true, r)
    } else if let Some(r) = s.strip_prefix('v') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('g') {
        (false, r)
    } else {
        return None;
    };

    let delimiter = rest.chars().next()?;
    if delimiter.is_alphanumeric() || delimiter.is_whitespace() {
        return None;
    }
    let rest_str = &rest[delimiter.len_utf8()..];
    let (pattern, action_str) = if let Some(idx) = rest_str.find(delimiter) {
        let pat = &rest_str[..idx];
        let act = rest_str[idx + delimiter.len_utf8()..].trim();
        (pat.to_string(), act.to_string())
    } else {
        (rest_str.to_string(), "d".to_string())
    };

    let action = if action_str.is_empty() { "d".to_string() } else { action_str };

    Some(ExCommand::Global {
        pattern,
        invert,
        action,
    })
}

/// Parses an Ex command string typed in vi command mode.
///
/// Handles full-width characters (IME input) and leading colons.
pub fn parse_ex_command(input: &str) -> ExCommand {
    // Normalize only full-width ASCII / full-width spaces (never Hiragana/Katakana)
    let normalized: String = input.chars().map(normalize_ex_char).collect();
    let trimmed = normalized.trim();

    // Strip leading colon(s)
    let body = trimmed.trim_start_matches(':').trim();

    if body.is_empty() {
        return ExCommand::Empty;
    }

    // Check for shell command (e.g. :!git status, :!ls)
    if let Some(shell_cmd) = body.strip_prefix('!') {
        return ExCommand::Shell(shell_cmd.trim().to_string());
    }

    // Check if it's purely a line number jump (e.g. ":42", ":100")
    if let Ok(line_num) = body.parse::<usize>() {
        return ExCommand::GoToLine(line_num);
    }

    // Check for substitute command (e.g. :%s/foo/bar/g, :s/a/b/, :1,5s/a/b/)
    if let Some(sub_cmd) = parse_substitute(body) {
        return sub_cmd;
    }

    // Check for global command (e.g. :g/pattern/d, :v/pattern/d)
    if let Some(global_cmd) = parse_global(body) {
        return global_cmd;
    }

    // Split into command name and arguments
    let mut parts = body.split_whitespace();
    let cmd_name = parts.next().unwrap_or("");
    let rest_arg = {
        let r = body[cmd_name.len()..].trim();
        if r.is_empty() { None } else { Some(r.to_string()) }
    };
    let arg = parts.next().map(|s| s.to_string());

    match cmd_name {
        // --- Write / Save ---
        "w" => ExCommand::Write { path: rest_arg, force: false },
        "w!" => ExCommand::Write { path: rest_arg, force: true },

        // --- Quit ---
        "q" => ExCommand::Quit { force: false },
        "q!" => ExCommand::Quit { force: true },

        // --- Write & Quit ---
        "wq" | "x" => ExCommand::WriteQuit { path: rest_arg, force: false },
        "wq!" | "x!" => ExCommand::WriteQuit { path: rest_arg, force: true },

        // --- Quit All ---
        "qa" => ExCommand::QuitAll { force: false },
        "qa!" => ExCommand::QuitAll { force: true },

        // --- Write & Quit All ---
        "wqa" => ExCommand::WriteQuitAll { force: false },
        "wqa!" => ExCommand::WriteQuitAll { force: true },

        // --- Edit / Reload ---
        "e" | "edit" => ExCommand::Edit { path: rest_arg, force: false },
        "e!" | "edit!" => ExCommand::Edit { path: rest_arg, force: true },

        // --- Read file or command (:r <file> or :r !<cmd>) ---
        "r" | "read" => {
            let rest = body[cmd_name.len()..].trim();
            if let Some(cmd) = rest.strip_prefix('!') {
                ExCommand::ReadCommand(cmd.trim().to_string())
            } else if !rest.is_empty() {
                ExCommand::ReadFile(rest.to_string())
            } else {
                ExCommand::Unknown("r requires a file path or !command".to_string())
            }
        }

        // --- Clear search highlight ---
        "noh" | "nohl" | "nohlsearch" => ExCommand::NoHighlight,

        // --- Buffer navigation ---
        "bn" | "bnext" => ExCommand::BufferNext,
        "bp" | "bprev" | "bprevious" => ExCommand::BufferPrev,

        // --- Settings (:set ...) ---
        "set" | "se" => {
            if let Some(opt_str) = arg {
                if let Some((k, v)) = opt_str.split_once('=') {
                    ExCommand::Set {
                        option: k.to_string(),
                        value: Some(v.to_string()),
                    }
                } else {
                    ExCommand::Set {
                        option: opt_str,
                        value: None,
                    }
                }
            } else {
                ExCommand::Set {
                    option: String::new(),
                    value: None,
                }
            }
        }

        // --- Plugins (:plugin install <id>, :plugin list, :plugin repo add <url>) ---
        "plugin" => {
            let subcmd = arg.unwrap_or_else(|| "list".to_string());
            let plugin_target = parts.next().map(|s| s.to_string());
            let plugin_extra = parts.next().map(|s| s.to_string());
            ExCommand::Plugin {
                subcmd,
                arg: plugin_target,
                extra: plugin_extra,
            }
        }

        // Unknown command
        _ => ExCommand::Unknown(body.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_empty() {
        assert_eq!(parse_ex_command(""), ExCommand::Empty);
        assert_eq!(parse_ex_command(":"), ExCommand::Empty);
        assert_eq!(parse_ex_command(":::"), ExCommand::Empty);
        assert_eq!(parse_ex_command("  :   "), ExCommand::Empty);
    }

    #[test]
    fn test_parse_line_number() {
        assert_eq!(parse_ex_command(":42"), ExCommand::GoToLine(42));
        assert_eq!(parse_ex_command("100"), ExCommand::GoToLine(100));
        assert_eq!(parse_ex_command("：１２３"), ExCommand::GoToLine(123));
    }

    #[test]
    fn test_parse_write_and_quit() {
        assert_eq!(parse_ex_command(":w"), ExCommand::Write { path: None, force: false });
        assert_eq!(parse_ex_command(":w!"), ExCommand::Write { path: None, force: true });
        assert_eq!(parse_ex_command(":w foo.txt"), ExCommand::Write { path: Some("foo.txt".into()), force: false });
        assert_eq!(parse_ex_command(":w! bar.txt"), ExCommand::Write { path: Some("bar.txt".into()), force: true });

        assert_eq!(parse_ex_command(":q"), ExCommand::Quit { force: false });
        assert_eq!(parse_ex_command(":q!"), ExCommand::Quit { force: true });

        assert_eq!(parse_ex_command(":wq"), ExCommand::WriteQuit { path: None, force: false });
        assert_eq!(parse_ex_command(":wq!"), ExCommand::WriteQuit { path: None, force: true });
        assert_eq!(parse_ex_command(":x"), ExCommand::WriteQuit { path: None, force: false });

        assert_eq!(parse_ex_command(":qa"), ExCommand::QuitAll { force: false });
        assert_eq!(parse_ex_command(":qa!"), ExCommand::QuitAll { force: true });
        assert_eq!(parse_ex_command(":wqa"), ExCommand::WriteQuitAll { force: false });
        assert_eq!(parse_ex_command(":wqa!"), ExCommand::WriteQuitAll { force: true });
    }

    #[test]
    fn test_parse_edit_and_buffer() {
        assert_eq!(parse_ex_command(":e"), ExCommand::Edit { path: None, force: false });
        assert_eq!(parse_ex_command(":e!"), ExCommand::Edit { path: None, force: true });
        assert_eq!(parse_ex_command(":e main.rs"), ExCommand::Edit { path: Some("main.rs".into()), force: false });

        assert_eq!(parse_ex_command(":noh"), ExCommand::NoHighlight);
        assert_eq!(parse_ex_command(":nohlsearch"), ExCommand::NoHighlight);

        assert_eq!(parse_ex_command(":bn"), ExCommand::BufferNext);
        assert_eq!(parse_ex_command(":bnext"), ExCommand::BufferNext);
        assert_eq!(parse_ex_command(":bp"), ExCommand::BufferPrev);
        assert_eq!(parse_ex_command(":bprev"), ExCommand::BufferPrev);
    }

    #[test]
    fn test_parse_set() {
        assert_eq!(parse_ex_command(":set nu"), ExCommand::Set { option: "nu".into(), value: None });
        assert_eq!(parse_ex_command(":set number"), ExCommand::Set { option: "number".into(), value: None });
        assert_eq!(parse_ex_command(":set nonu"), ExCommand::Set { option: "nonu".into(), value: None });
        assert_eq!(parse_ex_command(":set tabstop=4"), ExCommand::Set { option: "tabstop".into(), value: Some("4".into()) });
    }

    #[test]
    fn test_parse_ime_full_width() {
        assert_eq!(parse_ex_command("：ｗ"), ExCommand::Write { path: None, force: false });
        assert_eq!(parse_ex_command("：ｑ！"), ExCommand::Quit { force: true });
        assert_eq!(parse_ex_command("：ｗｑ"), ExCommand::WriteQuit { path: None, force: false });
    }

    #[test]
    fn test_parse_substitute() {
        assert_eq!(
            parse_ex_command(":%s/foo/bar/g"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "foo".into(),
                replacement: "bar".into(),
                global: true,
                ignore_case: false,
            }
        );
        assert_eq!(
            parse_ex_command(":s/hello/world/gi"),
            ExCommand::Substitute {
                range: ExRange::CurrentLine,
                pattern: "hello".into(),
                replacement: "world".into(),
                global: true,
                ignore_case: true,
            }
        );
        assert_eq!(
            parse_ex_command(":1,10s/abc/xyz/"),
            ExCommand::Substitute {
                range: ExRange::LineRange(1, 10),
                pattern: "abc".into(),
                replacement: "xyz".into(),
                global: false,
                ignore_case: false,
            }
        );
        assert_eq!(
            parse_ex_command(":%s/English/english/g"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "English".into(),
                replacement: "english".into(),
                global: true,
                ignore_case: false,
            }
        );
        // Japanese text substitution in Ex command (Kanji, Hiragana, Katakana must NOT be corrupted)
        assert_eq!(
            parse_ex_command(":%s/日本語/Japanese/g"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "日本語".into(),
                replacement: "Japanese".into(),
                global: true,
                ignore_case: false,
            }
        );
        assert_eq!(
            parse_ex_command(":%s/あいうえお/アイウエオ/g"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "あいうえお".into(),
                replacement: "アイウエオ".into(),
                global: true,
                ignore_case: false,
            }
        );
        assert_eq!(
            parse_ex_command(":5,$s/foo/bar/g"),
            ExCommand::Substitute {
                range: ExRange::LineRange(5, usize::MAX),
                pattern: "foo".into(),
                replacement: "bar".into(),
                global: true,
                ignore_case: false,
            }
        );
        assert_eq!(
            parse_ex_command(":w my notes あいう.txt"),
            ExCommand::Write { path: Some("my notes あいう.txt".into()), force: false }
        );
        // Full-width IME Japanese syntax tokens
        assert_eq!(
            parse_ex_command("：％ｓ／日本語／Japanese／ｇ"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "日本語".into(),
                replacement: "Japanese".into(),
                global: true,
                ignore_case: false,
            }
        );
        assert_eq!(
            parse_ex_command(":1,$s/foo/bar/g"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "foo".into(),
                replacement: "bar".into(),
                global: true,
                ignore_case: false,
            }
        );
        // Empty replacement (deletion via :%s/bad//g)
        assert_eq!(
            parse_ex_command(":%s/bad//g"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "bad".into(),
                replacement: "".into(),
                global: true,
                ignore_case: false,
            }
        );
        // Escaped slashes in pattern and replacement
        assert_eq!(
            parse_ex_command(r":%s/\/usr\/bin/\/usr\/local\/bin/g"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "/usr/bin".into(),
                replacement: "/usr/local/bin".into(),
                global: true,
                ignore_case: false,
            }
        );
    }

    #[test]
    fn test_parse_plugin() {
        assert_eq!(
            parse_ex_command(":plugin"),
            ExCommand::Plugin {
                subcmd: "list".into(),
                arg: None,
                extra: None,
            }
        );
        assert_eq!(
            parse_ex_command(":plugin list"),
            ExCommand::Plugin {
                subcmd: "list".into(),
                arg: None,
                extra: None,
            }
        );
        assert_eq!(
            parse_ex_command(":plugin install case-converter"),
            ExCommand::Plugin {
                subcmd: "install".into(),
                arg: Some("case-converter".into()),
                extra: None,
            }
        );
        assert_eq!(
            parse_ex_command(":plugin uninstall case-converter"),
            ExCommand::Plugin {
                subcmd: "uninstall".into(),
                arg: Some("case-converter".into()),
                extra: None,
            }
        );
        assert_eq!(
            parse_ex_command(":plugin repo add https://github.com/foo/bar"),
            ExCommand::Plugin {
                subcmd: "repo".into(),
                arg: Some("add".into()),
                extra: Some("https://github.com/foo/bar".into()),
            }
        );
        assert_eq!(
            parse_ex_command(":plugin repo remove https://github.com/foo/bar"),
            ExCommand::Plugin {
                subcmd: "repo".into(),
                arg: Some("remove".into()),
                extra: Some("https://github.com/foo/bar".into()),
            }
        );
    }

    #[test]
    fn test_parse_advanced_commands() {
        assert_eq!(
            parse_ex_command(":r /etc/hosts"),
            ExCommand::ReadFile("/etc/hosts".into())
        );
        assert_eq!(
            parse_ex_command(":r !date"),
            ExCommand::ReadCommand("date".into())
        );
        assert_eq!(
            parse_ex_command(":!git status"),
            ExCommand::Shell("git status".into())
        );
        assert_eq!(
            parse_ex_command(":g/pattern/d"),
            ExCommand::Global {
                pattern: "pattern".into(),
                invert: false,
                action: "d".into(),
            }
        );
        assert_eq!(
            parse_ex_command(":v/^#/d"),
            ExCommand::Global {
                pattern: "^#".into(),
                invert: true,
                action: "d".into(),
            }
        );
    }

    #[test]
    fn test_parse_unknown() {
        assert_eq!(parse_ex_command(":foo bar"), ExCommand::Unknown("foo bar".into()));
    }
}
