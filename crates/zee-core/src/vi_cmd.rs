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

fn strip_norm_char(s: &str, expected: char) -> Option<&str> {
    let mut chars = s.chars();
    let ch = chars.next()?;
    if normalize_ex_char(ch) == expected {
        Some(chars.as_str())
    } else {
        None
    }
}

fn parse_substitute(body: &str) -> Option<ExCommand> {
    // Check if the command starts with an optional range followed by 's' (allowing full-width syntax tokens
    // while keeping pattern and replacement payload raw).
    let (range, s_rest) = if let Some(rest) = strip_norm_char(body, '%') {
        let rest = rest.trim_start();
        if let Some(after_s) = strip_norm_char(rest, 's') {
            (ExRange::EntireBuffer, after_s)
        } else {
            return None;
        }
    } else if let Some(after_s) = strip_norm_char(body, 's') {
        (ExRange::CurrentLine, after_s)
    } else {
        // Check for "start,end s..." or "start,$ s..."
        let comma_pos = body.char_indices().find(|&(_, c)| normalize_ex_char(c) == ',').map(|(i, c)| (i, c.len_utf8()));
        if let Some((comma_idx, comma_len)) = comma_pos {
            let range_part: String = body[..comma_idx].trim().chars().map(normalize_ex_char).collect();
            let after_comma = body[comma_idx + comma_len..].trim_start();
            if let Ok(start_l) = range_part.parse::<usize>() {
                let mut end_bytes = 0usize;
                let mut end_digits = String::new();
                for (bi, ch) in after_comma.char_indices() {
                    let nc = normalize_ex_char(ch);
                    if nc.is_ascii_digit() {
                        end_digits.push(nc);
                        end_bytes = bi + ch.len_utf8();
                    } else {
                        break;
                    }
                }
                if !end_digits.is_empty() {
                    if let Ok(end_l) = end_digits.parse::<usize>() {
                        let rest = after_comma[end_bytes..].trim_start();
                        if let Some(after_s) = strip_norm_char(rest, 's') {
                            (ExRange::LineRange(start_l, end_l), after_s)
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                } else if let Some(after_dollar) = strip_norm_char(after_comma, '$') {
                    let rest = after_dollar.trim_start();
                    if let Some(after_s) = strip_norm_char(rest, 's') {
                        let ex_range = if start_l <= 1 {
                            ExRange::EntireBuffer
                        } else {
                            ExRange::LineRange(start_l, usize::MAX)
                        };
                        (ex_range, after_s)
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
    let norm_delim = normalize_ex_char(delimiter);
    if norm_delim.is_alphanumeric() || norm_delim.is_whitespace() || norm_delim == '\\' {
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
    let flags: String = chars_iter.map(normalize_ex_char).collect();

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
    let s = strip_norm_char(body, '%').unwrap_or(body).trim_start();
    let (invert, rest) = if let Some(after_g) = strip_norm_char(s, 'g') {
        if let Some(after_bang) = strip_norm_char(after_g, '!') {
            (true, after_bang)
        } else {
            (false, after_g)
        }
    } else if let Some(after_v) = strip_norm_char(s, 'v') {
        (true, after_v)
    } else {
        return None;
    };

    let delimiter = rest.chars().next()?;
    let norm_delim = normalize_ex_char(delimiter);
    if norm_delim.is_alphanumeric() || norm_delim.is_whitespace() || norm_delim == '\\' {
        return None;
    }
    let rest_str = &rest[delimiter.len_utf8()..];
    let mut pattern = String::new();
    let mut chars_iter = rest_str.chars();
    let mut escaped = false;
    let mut closed = false;
    while let Some(c) = chars_iter.next() {
        if escaped {
            if c == delimiter {
                pattern.push(c);
            } else {
                pattern.push('\\');
                pattern.push(c);
            }
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == delimiter {
            closed = true;
            break;
        } else {
            pattern.push(c);
        }
    }
    if escaped {
        pattern.push('\\');
    }
    let action_str: String = if closed {
        chars_iter.map(normalize_ex_char).collect::<String>().trim().to_string()
    } else {
        "d".to_string()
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
/// Handles full-width IME characters in command syntax (colons, ranges, command names,
/// delimiters, flags) while preserving raw payload characters in patterns, replacements,
/// file paths, and shell commands.
pub fn parse_ex_command(input: &str) -> ExCommand {
    let trimmed = input.trim();

    // Strip leading ASCII/full-width colon(s) and surrounding whitespace
    let mut body = trimmed;
    while let Some(rest) = strip_norm_char(body, ':') {
        body = rest.trim_start();
    }
    let body = body.trim();

    if body.is_empty() {
        return ExCommand::Empty;
    }

    // Check for shell command (e.g. :!git status, :!ls) keeping command payload raw
    if let Some(shell_cmd) = strip_norm_char(body, '!') {
        return ExCommand::Shell(shell_cmd.trim().to_string());
    }

    // Check if it's purely a line number jump (e.g. ":42", "：１２３")
    let norm_digits: String = body.chars().map(normalize_ex_char).collect();
    if let Ok(line_num) = norm_digits.parse::<usize>() {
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

    // Split into command name (normalized for IME) and raw argument payload
    let cmd_end = body
        .char_indices()
        .find(|&(_, c)| c.is_whitespace())
        .map(|(i, _)| i)
        .unwrap_or(body.len());
    let raw_cmd = &body[..cmd_end];
    let cmd_name: String = raw_cmd.chars().map(normalize_ex_char).collect();
    let raw_rest = body[cmd_end..].trim();
    let rest_arg = if raw_rest.is_empty() {
        None
    } else {
        Some(raw_rest.to_string())
    };
    let mut rest_parts = raw_rest.split_whitespace();
    let arg = rest_parts.next().map(|s| s.to_string());

    match cmd_name.as_str() {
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
            if let Some(cmd) = strip_norm_char(raw_rest, '!') {
                ExCommand::ReadCommand(cmd.trim().to_string())
            } else if !raw_rest.is_empty() {
                ExCommand::ReadFile(raw_rest.to_string())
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
            if let Some(opt_raw) = arg {
                let opt_str: String = opt_raw.chars().map(normalize_ex_char).collect();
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
            let subcmd = arg
                .map(|s| s.chars().map(normalize_ex_char).collect())
                .unwrap_or_else(|| "list".to_string());
            let plugin_target = rest_parts.next().map(|s| s.to_string());
            let plugin_extra = rest_parts.next().map(|s| s.to_string());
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

    #[test]
    fn test_pass2_vi_cmd_fullwidth_payload_escaped_global_and_backslash_delimiter() {
        // Full-width space and parentheses inside substitute pattern/replacement must stay raw
        assert_eq!(
            parse_ex_command(":%s/　//g"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "　".into(),
                replacement: "".into(),
                global: true,
                ignore_case: false,
            }
        );
        assert_eq!(
            parse_ex_command(":%s/（/(/g"),
            ExCommand::Substitute {
                range: ExRange::EntireBuffer,
                pattern: "（".into(),
                replacement: "(".into(),
                global: true,
                ignore_case: false,
            }
        );
        // Full-width chars in file paths must stay raw
        assert_eq!(
            parse_ex_command(":e 議事録（１）.md"),
            ExCommand::Edit { path: Some("議事録（１）.md".into()), force: false }
        );
        // Backslash-escaped delimiter in :g and :v
        assert_eq!(
            parse_ex_command(r":g/\/usr\/bin/d"),
            ExCommand::Global {
                pattern: "/usr/bin".into(),
                invert: false,
                action: "d".into(),
            }
        );
        // Backslash as delimiter must be rejected
        assert!(matches!(parse_ex_command(r":s\foo\bar\g"), ExCommand::Unknown(_)));
    }
}
