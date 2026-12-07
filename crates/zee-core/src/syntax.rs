//! Syntax definition loading and regex-based line highlighting.
//!
//! # Architecture & Performance Design
//! - Built-in syntax definitions are embedded via `include_str!` as TOML files and cached
//!   once per process in [`SyntaxDefinition::builtins_cached`] using `OnceLock`.
//! - Compiling a [`SyntaxHighlighter`] builds a `Vec<regex::Regex>` for all rules in the
//!   matched language. While fast in isolation, combining TOML loading, custom user override
//!   scanning in `~/.config/zee/syntax/`, and regex compilation can cause noticeable frame
//!   hitches if executed repeatedly on the GUI main thread (e.g. during Save As).
//! - Callers on the GUI thread should invoke [`Editor::detect_syntax`] on a background
//!   executor and hand the resulting `Send`-safe [`SyntaxHighlighter`] back to the UI thread.

use serde::{Deserialize, Serialize};
use regex::Regex;
use std::ops::Range;
use std::sync::OnceLock;
use rayon::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenType {
    Keyword,
    TypeName,
    Function,
    String,
    Number,
    Comment,
    Operator,
    Punctuation,
    Constant,
    Attribute,
    Error,
    Heading1,
    Heading2,
    Heading3,
    Heading4,
    Heading5,
    Heading6,
    InlineCode,
    CodeBlock,
    Bold,
    Link,
    ListMarker,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyntaxDefinition {
    pub meta: SyntaxMeta,
    #[serde(rename = "rule", default)]
    pub rules: Vec<SyntaxRuleDef>,
}

impl SyntaxDefinition {
    pub fn builtins() -> Vec<Self> {
        let files = [
            include_str!("../../../assets/syntax/batch.toml"),
            include_str!("../../../assets/syntax/c.toml"),
            include_str!("../../../assets/syntax/cpp.toml"),
            include_str!("../../../assets/syntax/csharp.toml"),
            include_str!("../../../assets/syntax/css.toml"),
            include_str!("../../../assets/syntax/diff.toml"),
            include_str!("../../../assets/syntax/dockerfile.toml"),
            include_str!("../../../assets/syntax/elixir.toml"),
            include_str!("../../../assets/syntax/go.toml"),
            include_str!("../../../assets/syntax/html.toml"),
            include_str!("../../../assets/syntax/ini.toml"),
            include_str!("../../../assets/syntax/java.toml"),
            include_str!("../../../assets/syntax/javascript.toml"),
            include_str!("../../../assets/syntax/json.toml"),
            include_str!("../../../assets/syntax/latex.toml"),
            include_str!("../../../assets/syntax/log.toml"),
            include_str!("../../../assets/syntax/lua.toml"),
            include_str!("../../../assets/syntax/makefile.toml"),
            include_str!("../../../assets/syntax/markdown.toml"),
            include_str!("../../../assets/syntax/perl.toml"),
            include_str!("../../../assets/syntax/php.toml"),
            include_str!("../../../assets/syntax/plain-text.toml"),
            include_str!("../../../assets/syntax/postscript.toml"),
            include_str!("../../../assets/syntax/powershell.toml"),
            include_str!("../../../assets/syntax/python.toml"),
            include_str!("../../../assets/syntax/ruby.toml"),
            include_str!("../../../assets/syntax/rust.toml"),
            include_str!("../../../assets/syntax/shell.toml"),
            include_str!("../../../assets/syntax/sql.toml"),
            include_str!("../../../assets/syntax/swift.toml"),
            include_str!("../../../assets/syntax/toml.toml"),
            include_str!("../../../assets/syntax/typescript.toml"),
            include_str!("../../../assets/syntax/xml.toml"),
            include_str!("../../../assets/syntax/yaml.toml"),
        ];

        files
            .iter()
            .map(|s| toml::from_str(s).expect("failed to parse builtin syntax definition"))
            .collect()
    }

    /// Returns a process-wide cached slice of all built-in syntax definitions.
    ///
    /// # Design Note
    /// Parsing all 17+ bundled TOML syntax definitions on every file open or first-time
    /// Save As adds unnecessary CPU latency (especially when triggered from GUI paths).
    /// Built-in definitions are immutable at runtime, so caching them in a `OnceLock`
    /// eliminates repeated TOML deserialization while `load_all()` still dynamically reads
    /// any user-supplied overrides in `~/.config/zee/syntax/`.
    pub fn builtins_cached() -> &'static [Self] {
        static BUILTINS: OnceLock<Vec<SyntaxDefinition>> = OnceLock::new();
        BUILTINS.get_or_init(Self::builtins).as_slice()
    }

    /// Loads all syntax definitions by cloning the cached built-ins and merging any custom
    /// `.toml` definitions found under the user's `syntax/` config directory.
    pub fn load_all() -> Vec<Self> {
        let mut syntaxes = Self::builtins_cached().to_vec();

        if let Some(syntax_dir) = crate::config::Config::syntax_dir() {
            if syntax_dir.exists() {
                if let Ok(entries) = std::fs::read_dir(syntax_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml") {
                            if let Ok(content) = std::fs::read_to_string(&path) {
                                if let Ok(mut custom_syntax) = toml::from_str::<SyntaxDefinition>(&content) {
                                    if custom_syntax.meta.name.is_empty() {
                                        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                                            custom_syntax.meta.name = stem.to_string();
                                        }
                                    }
                                    // If custom syntax has same name as a built-in, override it
                                    if let Some(pos) = syntaxes.iter().position(|s| s.meta.name.eq_ignore_ascii_case(&custom_syntax.meta.name)) {
                                        syntaxes[pos] = custom_syntax;
                                    } else {
                                        syntaxes.push(custom_syntax);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        syntaxes
    }

    /// Returns all available syntax names (built-in + custom `~/.config/zee/syntax/*.toml`)
    /// in deterministic menu display order: `"Plain Text"` first, followed by all remaining
    /// languages sorted alphabetically (case-insensitive).
    ///
    /// # Design & Performance Note
    /// Built-in names are read directly from [`Self::builtins_cached`] without cloning rule
    /// vectors, and custom TOML files parse only their `[meta]` table via a lightweight header
    /// struct. This keeps repeated GUI menu rebuilds (e.g. macOS `update_native_menus` on tab
    /// switches or edits) fast while always staying in sync with all built-in and user-installed
    /// syntax definitions.
    pub fn menu_names() -> Vec<String> {
        let dir = crate::config::Config::syntax_dir();
        Self::menu_names_with_dir(dir.as_deref())
    }

    /// Testable core of [`Self::menu_names`] accepting an explicit optional custom syntax
    /// directory instead of reading process-global config state.
    pub fn menu_names_with_dir(syntax_dir: Option<&std::path::Path>) -> Vec<String> {
        #[derive(Deserialize)]
        struct SyntaxHeaderOnly {
            meta: SyntaxMeta,
        }

        let mut names: Vec<String> = Self::builtins_cached()
            .iter()
            .map(|s| s.meta.name.clone())
            .collect();

        if let Some(dir) = syntax_dir {
            if dir.exists() {
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml") {
                            if let Ok(content) = std::fs::read_to_string(&path) {
                                if let Ok(mut header) = toml::from_str::<SyntaxHeaderOnly>(&content) {
                                    if header.meta.name.is_empty() {
                                        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                                            header.meta.name = stem.to_string();
                                        }
                                    }
                                    if !header.meta.name.is_empty() {
                                        if let Some(pos) = names.iter().position(|n| n.eq_ignore_ascii_case(&header.meta.name)) {
                                            names[pos] = header.meta.name;
                                        } else {
                                            names.push(header.meta.name);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Self::sort_menu_names(&mut names);
        names
    }

    /// Returns syntax names extracted from an existing slice of [`SyntaxDefinition`]s in the
    /// canonical menu display order (`"Plain Text"` first, then alphabetical case-insensitive).
    pub fn menu_names_from_defs(defs: &[Self]) -> Vec<String> {
        let mut names: Vec<String> = Vec::with_capacity(defs.len());
        for def in defs {
            if def.meta.name.is_empty() {
                continue;
            }
            if let Some(pos) = names.iter().position(|n| n.eq_ignore_ascii_case(&def.meta.name)) {
                names[pos] = def.meta.name.clone();
            } else {
                names.push(def.meta.name.clone());
            }
        }
        Self::sort_menu_names(&mut names);
        names
    }

    /// Sorts menu syntax names with `"Plain Text"` pinned first and all other languages sorted
    /// alphabetically (case-insensitive, with exact-case tie-breaking for determinism).
    fn sort_menu_names(names: &mut [String]) {
        names.sort_by(|a, b| {
            let a_plain = a.eq_ignore_ascii_case("Plain Text");
            let b_plain = b.eq_ignore_ascii_case("Plain Text");
            match (a_plain, b_plain) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a
                    .to_ascii_lowercase()
                    .cmp(&b.to_ascii_lowercase())
                    .then_with(|| a.cmp(b)),
            }
        });
    }

    /// Finds a built-in or user-overridden syntax definition by display name (case-insensitive).
    pub fn find_by_name(name: &str) -> Option<Self> {
        Self::load_all()
            .into_iter()
            .find(|s| s.meta.name.eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentSyntax {
    Line(String),
    Block(String, String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyntaxMeta {
    pub name: String,
    pub extensions: Vec<String>,
    #[serde(default)]
    pub line_comment: Option<String>,
    #[serde(default)]
    pub block_comment: Option<Vec<String>>,
}

impl SyntaxMeta {
    pub fn comment_syntax(&self) -> Option<CommentSyntax> {
        if let Some(ref l) = self.line_comment {
            return Some(CommentSyntax::Line(l.clone()));
        }
        if let Some(ref b) = self.block_comment {
            if b.len() == 2 {
                return Some(CommentSyntax::Block(b[0].clone(), b[1].clone()));
            }
        }
        let name_lower = self.name.to_lowercase();
        match name_lower.as_str() {
            "python" | "shell" | "sh" | "bash" | "zsh" | "yaml" | "toml" | "ruby" | "perl" => {
                Some(CommentSyntax::Line("#".to_string()))
            }
            "rust" | "c" | "cpp" | "c++" | "go" | "javascript" | "typescript" | "swift" | "java" | "csharp" => {
                Some(CommentSyntax::Line("//".to_string()))
            }
            "sql" | "lua" | "haskell" => {
                Some(CommentSyntax::Line("--".to_string()))
            }
            "ini" => {
                Some(CommentSyntax::Line(";".to_string()))
            }
            "css" => {
                Some(CommentSyntax::Block("/*".to_string(), "*/".to_string()))
            }
            "html" | "xml" | "markdown" => {
                Some(CommentSyntax::Block("<!--".to_string(), "-->".to_string()))
            }
            _ => {
                if self.extensions.iter().any(|e| matches!(e.to_lowercase().as_str(), "py" | "sh" | "bash" | "zsh" | "yml" | "yaml" | "toml" | "rb" | "pl")) {
                    Some(CommentSyntax::Line("#".to_string()))
                } else if self.extensions.iter().any(|e| matches!(e.to_lowercase().as_str(), "rs" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs" | "go" | "js" | "ts" | "jsx" | "tsx" | "swift" | "java")) {
                    Some(CommentSyntax::Line("//".to_string()))
                } else if self.extensions.iter().any(|e| matches!(e.to_lowercase().as_str(), "sql" | "lua")) {
                    Some(CommentSyntax::Line("--".to_string()))
                } else if self.extensions.iter().any(|e| matches!(e.to_lowercase().as_str(), "html" | "xml" | "md" | "markdown")) {
                    Some(CommentSyntax::Block("<!--".to_string(), "-->".to_string()))
                } else if self.extensions.iter().any(|e| matches!(e.to_lowercase().as_str(), "css")) {
                    Some(CommentSyntax::Block("/*".to_string(), "*/".to_string()))
                } else {
                    None
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyntaxRuleDef {
    pub token: TokenType,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub start: Option<String>,
    #[serde(default)]
    pub end: Option<String>,
    #[serde(default)]
    pub word_boundary: bool,
    #[serde(default)]
    pub escape: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineState {
    Normal,
    InsideRegion { rule_index: usize },
}

#[derive(Debug, Clone)]
pub struct TokenSpan {
    pub byte_range: Range<usize>,
    pub token: TokenType,
}

pub struct CompiledRule {
    pub token: TokenType,
    pub start_re: Regex,
    pub end_re: Option<Regex>,
    pub escape: Option<char>,
}

pub struct SyntaxHighlighter {
    pub def: SyntaxDefinition,
    pub rules: Vec<CompiledRule>,
}

impl SyntaxHighlighter {
    pub fn new(def: SyntaxDefinition) -> anyhow::Result<Self> {
        let mut rules = Vec::new();
        for rule in &def.rules {
            if let Some(ref pattern) = rule.pattern {
                let pattern = if rule.word_boundary {
                    format!(r"\b(?:{})\b", pattern)
                } else {
                    pattern.clone()
                };
                rules.push(CompiledRule {
                    token: rule.token,
                    start_re: Regex::new(&pattern)?,
                    end_re: None,
                    escape: None,
                });
            } else if let (Some(start), Some(end)) = (&rule.start, &rule.end) {
                rules.push(CompiledRule {
                    token: rule.token,
                    start_re: Regex::new(start)?,
                    end_re: Some(Regex::new(end)?),
                    escape: rule.escape.as_ref().and_then(|s| s.chars().next()),
                });
            }
        }
        Ok(Self { def, rules })
    }

    /// Linear pre-pass to resolve multi-line region boundaries.
    /// Returns the state at the START of each line.
    pub fn compute_line_states(&self, lines: &[String], initial_state: LineState) -> Vec<LineState> {
        let mut states = Vec::with_capacity(lines.len());
        let mut current_state = initial_state;

        for line in lines {
            states.push(current_state);
            current_state = self.next_line_state(line, current_state);
        }

        states
    }

    pub fn next_line_state(&self, line: &str, mut state: LineState) -> LineState {
        let mut offset = 0;
        while offset < line.len() {
            match state {
                LineState::Normal => {
                    let mut best_match: Option<(usize, usize, usize)> = None; // (rule_index, abs_start, abs_end)
                    for (i, rule) in self.rules.iter().enumerate() {
                        if let Some(caps) = rule.start_re.captures_at(line, offset) {
                            let m = caps.get(0).unwrap();
                            if best_match.is_none() || m.start() < best_match.unwrap().1 {
                                best_match = Some((i, m.start(), m.end()));
                            }
                        }
                    }

                    if let Some((i, _start, end)) = best_match {
                        let rule = &self.rules[i];
                        if rule.end_re.is_some() {
                            state = LineState::InsideRegion { rule_index: i };
                        }
                        if end > offset {
                            offset = end;
                        } else if let Some(ch) = line[offset..].chars().next() {
                            offset += ch.len_utf8();
                        } else {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                LineState::InsideRegion { rule_index } => {
                    let rule = &self.rules[rule_index];
                    let end_re = rule.end_re.as_ref().unwrap();
                    
                    let mut search_offset = offset;
                    let mut found_end = false;
                    while let Some(m) = end_re.find_at(line, search_offset) {
                        let end_pos = m.start();
                        if let Some(esc) = rule.escape {
                            if end_pos > 0 && line.as_bytes()[end_pos - 1] as char == esc {
                                // Check if the escape is escaped
                                let mut esc_count = 0;
                                for c in line[..end_pos].chars().rev() {
                                    if c == esc { esc_count += 1; } else { break; }
                                }
                                if esc_count % 2 != 0 {
                                    // Escaped: advance past only the single escaped character at end_pos
                                    // so multi-char delimiters like `"""` after `\"` still match at end_pos + 1.
                                    search_offset = if let Some(ch) = line[end_pos..].chars().next() {
                                        end_pos + ch.len_utf8()
                                    } else {
                                        break;
                                    };
                                    continue;
                                }
                            }
                        }
                        offset = if m.end() > offset {
                            m.end()
                        } else if let Some(ch) = line[offset..].chars().next() {
                            offset + ch.len_utf8()
                        } else {
                            line.len()
                        };
                        state = LineState::Normal;
                        found_end = true;
                        break;
                    }
                    if !found_end {
                        return state;
                    }
                }
            }
        }
        state
    }

    pub fn highlight_line(&self, line: &str, mut state: LineState) -> Vec<TokenSpan> {
        let mut spans = Vec::new();
        let mut offset = 0;

        while offset < line.len() {
            match state {
                LineState::Normal => {
                    let mut best_match: Option<(usize, usize, usize, usize, usize)> = None; // (rule_index, abs_m_start, abs_m_end, abs_s_start, abs_s_end)
                    for (i, rule) in self.rules.iter().enumerate() {
                        if let Some(caps) = rule.start_re.captures_at(line, offset) {
                            let m = caps.get(0).unwrap();
                            if best_match.is_none() || m.start() < best_match.unwrap().1 {
                                let (s_start, s_end) = if let Some(g1) = caps.get(1) {
                                    (g1.start(), g1.end())
                                } else {
                                    (m.start(), m.end())
                                };
                                best_match = Some((i, m.start(), m.end(), s_start, s_end));
                            }
                        }
                    }

                    if let Some((i, _m_start, m_end, s_start, s_end)) = best_match {
                        let rule = &self.rules[i];
                        if rule.end_re.is_some() {
                            state = LineState::InsideRegion { rule_index: i };
                        }
                        spans.push(TokenSpan {
                            byte_range: s_start..s_end,
                            token: rule.token,
                        });
                        offset = if m_end > offset {
                            m_end
                        } else if let Some(ch) = line[offset..].chars().next() {
                            offset + ch.len_utf8()
                        } else {
                            break;
                        };
                    } else {
                        break;
                    }
                }
                LineState::InsideRegion { rule_index } => {
                    let rule = &self.rules[rule_index];
                    let end_re = rule.end_re.as_ref().unwrap();
                    
                    let mut search_offset = offset;
                    let mut found_end = false;
                    while let Some(m) = end_re.find_at(line, search_offset) {
                        let end_pos = m.start();
                        if let Some(esc) = rule.escape {
                            if end_pos > 0 && line.as_bytes()[end_pos - 1] as char == esc {
                                let mut esc_count = 0;
                                for c in line[..end_pos].chars().rev() {
                                    if c == esc { esc_count += 1; } else { break; }
                                }
                                if esc_count % 2 != 0 {
                                    search_offset = if let Some(ch) = line[end_pos..].chars().next() {
                                        end_pos + ch.len_utf8()
                                    } else {
                                        break;
                                    };
                                    continue;
                                }
                            }
                        }
                        let abs_end = m.end();
                        spans.push(TokenSpan {
                            byte_range: offset..abs_end,
                            token: rule.token,
                        });
                        offset = if abs_end > offset {
                            abs_end
                        } else if let Some(ch) = line[offset..].chars().next() {
                            offset + ch.len_utf8()
                        } else {
                            line.len()
                        };
                        state = LineState::Normal;
                        found_end = true;
                        break;
                    }
                    if !found_end {
                        spans.push(TokenSpan {
                            byte_range: offset..line.len(),
                            token: rule.token,
                        });
                        offset = line.len();
                    }
                }
            }
        }
        spans
    }

    pub fn highlight_lines_parallel(&self, lines: &[String], line_states: &[LineState]) -> Vec<Vec<TokenSpan>> {
        lines.par_iter().zip(line_states.par_iter())
            .map(|(line, state)| self.highlight_line(line, *state))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_builtin_syntaxes_compile() {
        let builtins = SyntaxDefinition::builtins();
        assert!(builtins.iter().any(|b| b.meta.name == "JSON"));
        for def in builtins {
            let name = def.meta.name.clone();
            if let Err(e) = SyntaxHighlighter::new(def) {
                panic!("Failed to compile syntax {}: {}", name, e);
            }
        }
    }

    #[test]
    fn test_json_syntax_highlighting() {
        let builtins = SyntaxDefinition::builtins();
        let json_def = builtins.into_iter().find(|b| b.meta.name == "JSON").unwrap();
        let highlighter = SyntaxHighlighter::new(json_def).unwrap();

        let line = r#"{"name": "zee", "count": 42, "valid": true}"#;
        let spans = highlighter.highlight_line(line, LineState::Normal);
        assert!(!spans.is_empty());
        // Verify key, string, number, constant, punctuation are captured
        let has_type = spans.iter().any(|s| s.token == TokenType::TypeName);
        let has_string = spans.iter().any(|s| s.token == TokenType::String);
        let has_number = spans.iter().any(|s| s.token == TokenType::Number);
        let has_const = spans.iter().any(|s| s.token == TokenType::Constant);
        let has_punct = spans.iter().any(|s| s.token == TokenType::Punctuation);
        assert!(has_type);
        assert!(has_string);
        assert!(has_number);
        assert!(has_const);
        assert!(has_punct);
    }

    #[test]
    fn test_shell_syntax_highlighting() {
        let builtins = SyntaxDefinition::builtins();
        let shell_def = builtins.into_iter().find(|b| b.meta.name == "Shell").unwrap();
        let highlighter = SyntaxHighlighter::new(shell_def).unwrap();

        let line = r#"if [ $ENV = "production" ]; then # check env"#;
        let spans = highlighter.highlight_line(line, LineState::Normal);
        assert!(!spans.is_empty());
        assert!(spans.iter().any(|s| s.token == TokenType::Keyword));
        assert!(spans.iter().any(|s| s.token == TokenType::Attribute)); // $ENV
        assert!(spans.iter().any(|s| s.token == TokenType::String)); // "production"
        assert!(spans.iter().any(|s| s.token == TokenType::Comment)); // # check env
    }

    #[test]
    fn test_markdown_heading_and_fenced_code_block_edge_cases() {
        let builtins = SyntaxDefinition::builtins();
        let md_def = builtins.into_iter().find(|b| b.meta.name == "Markdown").unwrap();
        let highlighter = SyntaxHighlighter::new(md_def).unwrap();

        // 1. Inline triple backticks in prose must NOT hijack subsequent # Heading1 lines
        let lines = vec![
            "コードブロックは ``` で囲みます。\n".to_string(),
            "# 見出し1\n".to_string(),
            "```rust\n".to_string(),
            "# not a heading inside code fence\n".to_string(),
            "```\n".to_string(),
            "# 見出し1 復帰\n".to_string(),
        ];
        let states = highlighter.compute_line_states(&lines, LineState::Normal);
        assert_eq!(states[1], LineState::Normal);
        let h1_spans = highlighter.highlight_line(&lines[1], states[1]);
        assert_eq!(h1_spans.first().map(|s| s.token), Some(TokenType::Heading1));

        // Inside fenced code block -> CodeBlock, after closing fence -> back to Normal / Heading1
        let inside_spans = highlighter.highlight_line(&lines[3], states[3]);
        assert_eq!(inside_spans.first().map(|s| s.token), Some(TokenType::CodeBlock));
        assert_eq!(states[5], LineState::Normal);
        let h1_after_spans = highlighter.highlight_line(&lines[5], states[5]);
        assert_eq!(h1_after_spans.first().map(|s| s.token), Some(TokenType::Heading1));

        // 2. Start-of-line anchor (^) must NOT match mid-line after another token
        let inline_hash = "`code`#not-a-heading\n";
        let spans = highlighter.highlight_line(inline_hash, LineState::Normal);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].token, TokenType::InlineCode);
        assert_eq!(spans[0].byte_range, 0..6);

        // 3. Inline quadruple backticks (```` ````) on a single line must NOT enter a multi-line fence
        let quad_inline_lines = vec![
            "```` ```` この文字列があると壊れる\n".to_string(),
            "# 見出し1\n".to_string(),
            "```` ``` ```` inline triple backticks\n".to_string(),
            "## 見出し2\n".to_string(),
            "```inline``` single line triple backticks\n".to_string(),
            "# 見出し1 まだ正常\n".to_string(),
        ];
        let quad_states = highlighter.compute_line_states(&quad_inline_lines, LineState::Normal);
        assert_eq!(quad_states[1], LineState::Normal);
        assert_eq!(quad_states[3], LineState::Normal);
        assert_eq!(quad_states[5], LineState::Normal);
        assert_eq!(
            highlighter.highlight_line(&quad_inline_lines[1], quad_states[1]).first().map(|s| s.token),
            Some(TokenType::Heading1)
        );
        assert_eq!(
            highlighter.highlight_line(&quad_inline_lines[3], quad_states[3]).first().map(|s| s.token),
            Some(TokenType::Heading2)
        );
        assert_eq!(
            highlighter.highlight_line(&quad_inline_lines[5], quad_states[5]).first().map(|s| s.token),
            Some(TokenType::Heading1)
        );

        // 4. Nested 4-backtick fenced code block containing a 3-backtick code block
        let nested_fence_lines = vec![
            "````markdown\n".to_string(),
            "```rust\n".to_string(),
            "fn main() {}\n".to_string(),
            "```\n".to_string(),
            "````\n".to_string(),
            "# 見出し1 ネスト後\n".to_string(),
        ];
        let nested_states = highlighter.compute_line_states(&nested_fence_lines, LineState::Normal);
        // Lines 1..=4 must stay inside the 4-backtick fence (inner ``` must NOT close it prematurely)
        assert_ne!(nested_states[1], LineState::Normal);
        assert_ne!(nested_states[2], LineState::Normal);
        assert_ne!(nested_states[3], LineState::Normal);
        assert_ne!(nested_states[4], LineState::Normal);
        // Line 5 (after closing ````) must return to Normal and highlight as Heading1
        assert_eq!(nested_states[5], LineState::Normal);
        assert_eq!(
            highlighter.highlight_line(&nested_fence_lines[5], nested_states[5]).first().map(|s| s.token),
            Some(TokenType::Heading1)
        );
    }

    #[test]
    fn test_python_multiline_docstrings_and_escaped_strings() {
        let builtins = SyntaxDefinition::builtins();
        let py_def = builtins.into_iter().find(|b| b.meta.name == "Python").unwrap();
        let hl = SyntaxHighlighter::new(py_def).unwrap();

        let lines = vec![
            "\"\"\"\n".to_string(),
            "docstring line 1\n".to_string(),
            "\"\"\"\n".to_string(),
            "'''\n".to_string(),
            "single-quote docstring\n".to_string(),
            "'''\n".to_string(),
            "x = \"hello \\\"world\\\" # not a comment\"\n".to_string(),
            "def ok():\n".to_string(),
        ];
        let states = hl.compute_line_states(&lines, LineState::Normal);
        assert_ne!(states[1], LineState::Normal, "Inside \"\"\" docstring must be InsideRegion");
        assert_eq!(states[3], LineState::Normal, "After closing \"\"\" must return to Normal");
        assert_ne!(states[4], LineState::Normal, "Inside ''' docstring must be InsideRegion");
        assert_eq!(states[6], LineState::Normal, "After closing ''' must return to Normal");

        // Escaped quotes inside string must keep entire literal as String (no bogus Comment on '#')
        let str_spans = hl.highlight_line(&lines[6], states[6]);
        assert!(str_spans.iter().any(|s| s.token == TokenType::String && s.byte_range == (4..37)));
        assert!(!str_spans.iter().any(|s| s.token == TokenType::Comment));

        // Following function definition must highlight cleanly
        let fn_spans = hl.highlight_line(&lines[7], states[7]);
        assert_eq!(fn_spans[0].token, TokenType::Keyword);
        assert_eq!(fn_spans[1].token, TokenType::Function);
    }

    #[test]
    fn test_go_multiline_raw_strings_and_escapes() {
        let builtins = SyntaxDefinition::builtins();
        let go_def = builtins.into_iter().find(|b| b.meta.name == "Go").unwrap();
        let hl = SyntaxHighlighter::new(go_def).unwrap();

        let lines = vec![
            "s := `\n".to_string(),
            "/* not a block comment */\n".to_string(),
            "`\n".to_string(),
            "msg := \"hello \\\"/*\\\" world\"\n".to_string(),
            "func main() {}\n".to_string(),
        ];
        let states = hl.compute_line_states(&lines, LineState::Normal);
        assert_ne!(states[1], LineState::Normal);
        let inside = hl.highlight_line(&lines[1], states[1]);
        assert_eq!(inside.first().map(|s| s.token), Some(TokenType::String));
        assert_eq!(states[3], LineState::Normal);

        // Escaped quote before /* must NOT start a block comment
        assert_eq!(states[4], LineState::Normal);
        let main_spans = hl.highlight_line(&lines[4], states[4]);
        assert_eq!(main_spans[0].token, TokenType::Keyword);
    }

    #[test]
    fn test_rust_raw_strings_and_escaped_quotes() {
        let builtins = SyntaxDefinition::builtins();
        let rs_def = builtins.into_iter().find(|b| b.meta.name == "Rust").unwrap();
        let hl = SyntaxHighlighter::new(rs_def).unwrap();

        let lines = vec![
            "let a = r##\"contains \"# and /* not comment */\"##;\n".to_string(),
            "let b = r#\"\n".to_string(),
            "multiline \"raw\" /* still string */\n".to_string(),
            "\"#;\n".to_string(),
            "let c = \"escaped \\\"/*\\\" quote\";\n".to_string(),
            "fn main() {}\n".to_string(),
        ];
        let states = hl.compute_line_states(&lines, LineState::Normal);
        assert_eq!(states[1], LineState::Normal, "Single-line r##\"...\"## must close on same line");
        assert_ne!(states[2], LineState::Normal, "Multiline r#\"...\"# must stay InsideRegion");
        let inside = hl.highlight_line(&lines[2], states[2]);
        assert_eq!(inside.first().map(|s| s.token), Some(TokenType::String));
        assert_eq!(states[4], LineState::Normal, "After closing \"# must return to Normal");
        assert_eq!(states[5], LineState::Normal, "Escaped quote before /* must not open comment");
        let fn_spans = hl.highlight_line(&lines[5], states[5]);
        assert_eq!(fn_spans[0].token, TokenType::Keyword);
    }

    #[test]
    fn test_js_ts_multiline_template_literals_with_escape() {
        let builtins = SyntaxDefinition::builtins();
        for lang in ["JavaScript", "TypeScript"] {
            let def = builtins.iter().find(|b| b.meta.name == lang).unwrap().clone();
            let hl = SyntaxHighlighter::new(def).unwrap();

            let lines = vec![
                "const s = `line 1 \\`still template\\`\n".to_string(),
                "/* not a comment */\n".to_string(),
                "`;\n".to_string(),
                "const x = \"a \\\"/*\\\" b\";\n".to_string(),
                "function ok() {}\n".to_string(),
            ];
            let states = hl.compute_line_states(&lines, LineState::Normal);
            assert_ne!(states[1], LineState::Normal, "{lang}: escaped backtick must not close template literal");
            assert_eq!(hl.highlight_line(&lines[1], states[1]).first().map(|s| s.token), Some(TokenType::String));
            assert_eq!(states[3], LineState::Normal, "{lang}: closing backtick must restore Normal");
            assert_eq!(states[4], LineState::Normal, "{lang}: escaped quote before /* must not open comment");
            assert_eq!(hl.highlight_line(&lines[4], states[4])[0].token, TokenType::Keyword);
        }
    }

    #[test]
    fn test_c_cpp_swift_escaped_strings_and_multiline_literals() {
        let builtins = SyntaxDefinition::builtins();

        for lang in ["C", "C++"] {
            let def = builtins.iter().find(|b| b.meta.name == lang).unwrap().clone();
            let hl = SyntaxHighlighter::new(def).unwrap();
            let lines = vec![
                "const char *s = \"escaped \\\"/*\\\" quote\";\n".to_string(),
                "int main() { return 0; }\n".to_string(),
            ];
            let states = hl.compute_line_states(&lines, LineState::Normal);
            assert_eq!(states[1], LineState::Normal, "{lang}: escaped quote before /* must not leak block comment");
            assert_eq!(hl.highlight_line(&lines[1], states[1])[0].token, TokenType::Keyword);
        }

        let swift_def = builtins.iter().find(|b| b.meta.name == "Swift").unwrap().clone();
        let swift_hl = SyntaxHighlighter::new(swift_def).unwrap();
        let swift_lines = vec![
            "let text = \"\"\"\n".to_string(),
            "/* not a comment */\n".to_string(),
            "\"\"\"\n".to_string(),
            "let msg = \"escaped \\\"/*\\\" quote\"\n".to_string(),
            "func run() {}\n".to_string(),
        ];
        let swift_states = swift_hl.compute_line_states(&swift_lines, LineState::Normal);
        assert_ne!(swift_states[1], LineState::Normal, "Swift multiline \"\"\" must stay InsideRegion");
        assert_eq!(swift_hl.highlight_line(&swift_lines[1], swift_states[1])[0].token, TokenType::String);
        assert_eq!(swift_states[3], LineState::Normal);
        assert_eq!(swift_states[4], LineState::Normal);
        assert_eq!(swift_hl.highlight_line(&swift_lines[4], swift_states[4])[0].token, TokenType::Keyword);
    }

    #[test]
    fn test_builtins_cached_is_stable_and_complete() {
        let first = SyntaxDefinition::builtins_cached();
        let second = SyntaxDefinition::builtins_cached();
        assert!(
            std::ptr::eq(first.as_ptr(), second.as_ptr()),
            "builtins_cached() must return the same OnceLock-cached slice across calls"
        );
        assert_eq!(first.len(), SyntaxDefinition::builtins().len());
        for expected in [
            "Batch", "C", "C++", "C#", "CSS", "Diff", "Dockerfile", "Elixir",
            "Go", "HTML", "INI", "Java", "JavaScript", "JSON", "LaTeX", "Log", "Lua",
            "Makefile", "Markdown", "Perl", "PHP", "Plain Text", "PostScript",
            "PowerShell", "Python", "Ruby", "Rust", "Shell", "SQL", "Swift",
            "TOML", "TypeScript", "XML", "YAML",
        ] {
            assert!(
                first.iter().any(|s| s.meta.name.eq_ignore_ascii_case(expected)),
                "Cached built-in syntaxes must include {}",
                expected
            );
        }
    }

    #[test]
    fn test_new_builtin_syntaxes_highlight_accurately() {
        let builtins = SyntaxDefinition::builtins_cached();
        let get_hl = |name: &str| {
            let def = builtins
                .iter()
                .find(|s| s.meta.name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("Missing built-in syntax: {}", name))
                .clone();
            SyntaxHighlighter::new(def).unwrap()
        };

        // Batch (.bat / .cmd)
        let bat = get_hl("Batch");
        assert_eq!(bat.highlight_line("REM build script\n", LineState::Normal)[0].token, TokenType::Comment);
        assert_eq!(bat.highlight_line(":: quick comment\n", LineState::Normal)[0].token, TokenType::Comment);
        let bat_echo = bat.highlight_line("@echo off\n", LineState::Normal);
        assert!(bat_echo.iter().any(|s| s.token == TokenType::Keyword));
        let bat_var = bat.highlight_line("set DIR=%~dp0\n", LineState::Normal);
        assert!(bat_var.iter().any(|s| s.token == TokenType::Attribute));
        assert_eq!(bat.highlight_line(":done\n", LineState::Normal)[0].token, TokenType::Function);

        // INI (.ini / .cfg / .env / .editorconfig)
        let ini = get_hl("INI");
        assert_eq!(ini.highlight_line("; semicolon comment\n", LineState::Normal)[0].token, TokenType::Comment);
        assert_eq!(ini.highlight_line("[database]\n", LineState::Normal)[0].token, TokenType::Keyword);
        let ini_kv = ini.highlight_line("enabled = true\n", LineState::Normal);
        assert_eq!(ini_kv[0].token, TokenType::TypeName);
        assert!(ini_kv.iter().any(|s| s.token == TokenType::Constant));

        // Ruby (.rb / Gemfile) including =begin .. =end multi-line comment
        let rb = get_hl("Ruby");
        let rb_lines = vec![
            "=begin\n".to_string(),
            "def not_code\n".to_string(),
            "=end\n".to_string(),
            "def greet(name); puts :ok; @count = 1; end\n".to_string(),
        ];
        let rb_states = rb.compute_line_states(&rb_lines, LineState::Normal);
        assert_ne!(rb_states[1], LineState::Normal);
        assert_eq!(rb.highlight_line(&rb_lines[1], rb_states[1])[0].token, TokenType::Comment);
        assert_eq!(rb_states[3], LineState::Normal);
        let rb_code = rb.highlight_line(&rb_lines[3], rb_states[3]);
        assert!(rb_code.iter().any(|s| s.token == TokenType::Keyword));
        assert!(rb_code.iter().any(|s| s.token == TokenType::Constant));
        assert!(rb_code.iter().any(|s| s.token == TokenType::Attribute));

        // Elixir (.ex / .exs) including """ heredoc
        let ex = get_hl("Elixir");
        let ex_lines = vec![
            "@doc \"\"\"\n".to_string(),
            "def not_code\n".to_string(),
            "\"\"\"\n".to_string(),
            "defmodule Demo do :ok |> IO.inspect() end\n".to_string(),
        ];
        let ex_states = ex.compute_line_states(&ex_lines, LineState::Normal);
        assert_ne!(ex_states[1], LineState::Normal);
        assert_eq!(ex.highlight_line(&ex_lines[1], ex_states[1])[0].token, TokenType::String);
        assert_eq!(ex_states[3], LineState::Normal);
        let ex_code = ex.highlight_line(&ex_lines[3], ex_states[3]);
        assert!(ex_code.iter().any(|s| s.token == TokenType::Keyword));
        assert!(ex_code.iter().any(|s| s.token == TokenType::Constant));
        assert!(ex_code.iter().any(|s| s.token == TokenType::Operator));

        // LaTeX (.tex) including escaped \% vs % comment
        let tex = get_hl("LaTeX");
        let tex_esc = tex.highlight_line("100\\% done % real comment\n", LineState::Normal);
        assert!(tex_esc.iter().any(|s| s.token == TokenType::Constant));
        assert!(tex_esc.iter().any(|s| s.token == TokenType::Comment));
        assert_eq!(tex.highlight_line("\\section{Intro}\n", LineState::Normal)[0].token, TokenType::Keyword);

        // Perl (.pl / .pm) including =pod .. =cut block
        let pl = get_hl("Perl");
        let pl_lines = vec![
            "=pod\n".to_string(),
            "sub doc_only {}\n".to_string(),
            "=cut\n".to_string(),
            "my $x = 42;\n".to_string(),
        ];
        let pl_states = pl.compute_line_states(&pl_lines, LineState::Normal);
        assert_ne!(pl_states[1], LineState::Normal);
        assert_eq!(pl_states[3], LineState::Normal);
        let pl_code = pl.highlight_line(&pl_lines[3], pl_states[3]);
        assert!(pl_code.iter().any(|s| s.token == TokenType::Keyword));
        assert!(pl_code.iter().any(|s| s.token == TokenType::Attribute));

        // PostScript (.ps / .eps)
        let ps = get_hl("PostScript");
        assert_eq!(ps.highlight_line("%!PS-Adobe-3.0\n", LineState::Normal)[0].token, TokenType::Attribute);
        let ps_line = ps.highlight_line("/Helvetica findfont 12 scalefont (Hello) show showpage\n", LineState::Normal);
        assert!(ps_line.iter().any(|s| s.token == TokenType::TypeName));
        assert!(ps_line.iter().any(|s| s.token == TokenType::Keyword));
        assert!(ps_line.iter().any(|s| s.token == TokenType::String));

        // PowerShell (.ps1), Lua (.lua), C# (.cs), PHP (.php), Java (.java), Dockerfile, Makefile, Diff
        let ps1 = get_hl("PowerShell");
        let ps1_line = ps1.highlight_line("if ($x -eq 1) { Get-ChildItem }\n", LineState::Normal);
        assert!(ps1_line.iter().any(|s| s.token == TokenType::Keyword));
        assert!(ps1_line.iter().any(|s| s.token == TokenType::Attribute));
        assert!(ps1_line.iter().any(|s| s.token == TokenType::Function));

        let lua = get_hl("Lua");
        assert!(lua.highlight_line("local function hi() return true end\n", LineState::Normal).iter().any(|s| s.token == TokenType::Keyword));

        let cs = get_hl("C#");
        assert!(cs.highlight_line("public async Task Run() {}\n", LineState::Normal).iter().any(|s| s.token == TokenType::Keyword));

        let php = get_hl("PHP");
        assert!(php.highlight_line("<?php echo $msg; ?>\n", LineState::Normal).iter().any(|s| s.token == TokenType::Attribute));

        let java = get_hl("Java");
        assert!(java.highlight_line("@Override public void run() {}\n", LineState::Normal).iter().any(|s| s.token == TokenType::Attribute));

        let docker = get_hl("Dockerfile");
        assert_eq!(docker.highlight_line("FROM rust:1.80 AS builder\n", LineState::Normal)[0].token, TokenType::Keyword);

        let make = get_hl("Makefile");
        assert_eq!(make.highlight_line("build: $(SRCS)\n", LineState::Normal)[0].token, TokenType::Function);

        let diff = get_hl("Diff");
        assert_eq!(diff.highlight_line("@@ -1,2 +1,3 @@\n", LineState::Normal)[0].token, TokenType::Attribute);
        assert_eq!(diff.highlight_line("+added line\n", LineState::Normal)[0].token, TokenType::String);
        assert_eq!(diff.highlight_line("-removed line\n", LineState::Normal)[0].token, TokenType::Error);

        // Log (.log): diverse timestamp formats (ISO 8601, YYYYMMDD, slash, syslog, CLF) & severities
        let log = get_hl("Log");
        let iso_err = log.highlight_line("2026-12-04T19:18:22.123+09:00 [ERROR] NullPointerException at 192.168.1.10:8080\n", LineState::Normal);
        assert_eq!(iso_err[0].token, TokenType::TypeName, "ISO 8601 timestamp must highlight as TypeName");
        assert!(iso_err.iter().any(|s| s.token == TokenType::Error), "ERROR must highlight as Error");
        assert!(iso_err.iter().any(|s| s.token == TokenType::Attribute), "IPv4:port must highlight as Attribute");

        let yyyymmdd_warn = log.highlight_line("20261204 19:18:22.456 WARN retry in 250ms https://example.com/health\n", LineState::Normal);
        assert_eq!(yyyymmdd_warn[0].token, TokenType::TypeName, "YYYYMMDD timestamp must highlight as TypeName");
        assert!(yyyymmdd_warn.iter().any(|s| s.token == TokenType::Constant), "WARN must highlight as Constant");
        assert!(yyyymmdd_warn.iter().any(|s| s.token == TokenType::Number), "Duration 250ms must highlight as Number");
        assert!(yyyymmdd_warn.iter().any(|s| s.token == TokenType::Link), "URL must highlight as Link");

        let compact_info = log.highlight_line("20261204 INFO POST /api/v1 status=200\n", LineState::Normal);
        assert_eq!(compact_info[0].token, TokenType::TypeName, "Compact YYYYMMDD date must highlight as TypeName");
        assert!(compact_info.iter().any(|s| s.token == TokenType::Function), "INFO must highlight as Function");
        assert!(compact_info.iter().any(|s| s.token == TokenType::Keyword), "HTTP POST must highlight as Keyword");

        let syslog_debug = log.highlight_line("Dec  4 19:18:22 app[42] debug: trace detail\n", LineState::Normal);
        assert_eq!(syslog_debug[0].token, TokenType::TypeName, "Syslog timestamp must highlight as TypeName");
        assert!(syslog_debug.iter().any(|s| s.token == TokenType::Comment), "DEBUG/TRACE must highlight as Comment");

        let json_log = log.highlight_line(r#"{"ts":"2026-12-04T19:18:22Z","level":"FATAL","req":"550e8400-e29b-41d4-a716-446655440000"}"#, LineState::Normal);
        assert!(json_log.iter().any(|s| s.token == TokenType::TypeName), "JSON log timestamp must highlight");
        assert!(json_log.iter().any(|s| s.token == TokenType::Error), "JSON log FATAL must highlight as Error");
        assert!(json_log.iter().any(|s| s.token == TokenType::Attribute), "JSON log UUID must highlight as Attribute");
    }

    #[test]
    fn test_manual_documents_all_builtin_syntaxes() {
        let manual = include_str!("../../../MANUAL.md");
        for def in SyntaxDefinition::builtins_cached() {
            let marker = format!("**{}**", def.meta.name);
            assert!(
                manual.contains(&marker),
                "MANUAL.md must document built-in syntax '{}' (expected '{}')",
                def.meta.name,
                marker
            );
        }
    }

    #[test]
    fn test_menu_names_includes_all_builtins_ordered_and_custom_overrides() {
        // 1. Built-ins only: Plain Text must be pinned first, all 33 built-ins included,
        //    and all remaining languages sorted alphabetically (case-insensitive).
        let builtin_names = SyntaxDefinition::menu_names_with_dir(None);
        let builtins = SyntaxDefinition::builtins_cached();
        assert_eq!(builtin_names.len(), builtins.len());
        assert_eq!(builtin_names.first().map(|s| s.as_str()), Some("Plain Text"));

        for def in builtins {
            assert!(
                builtin_names.iter().any(|n| n == &def.meta.name),
                "menu_names must include built-in syntax '{}'",
                def.meta.name
            );
        }
        assert!(builtin_names.contains(&"C#".to_string()));
        assert!(builtin_names.contains(&"PowerShell".to_string()));
        assert!(builtin_names.contains(&"Elixir".to_string()));

        // Verify A-Z ordering after Plain Text
        let rest = &builtin_names[1..];
        for pair in rest.windows(2) {
            assert!(
                pair[0].to_ascii_lowercase() <= pair[1].to_ascii_lowercase(),
                "Expected alphabetical order after Plain Text, got '{}' before '{}'",
                pair[0],
                pair[1]
            );
        }

        // 2. menu_names_from_defs matches menu_names_with_dir(None)
        assert_eq!(SyntaxDefinition::menu_names_from_defs(builtins), builtin_names);

        // 3. Custom syntax directory adds new syntaxes in sorted position and overrides case-insensitively
        let tmp_dir = std::env::temp_dir().join(format!(
            "zee_test_syntax_menu_names_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        std::fs::write(
            tmp_dir.join("zig.toml"),
            "[meta]\nname = \"Zig\"\nextensions = [\"zig\"]\n",
        )
        .unwrap();
        std::fs::write(
            tmp_dir.join("override_rust.toml"),
            "[meta]\nname = \"Rust\"\nextensions = [\"rs\"]\n",
        )
        .unwrap();
        // Empty name falls back to filename stem
        std::fs::write(
            tmp_dir.join("Astro.toml"),
            "[meta]\nname = \"\"\nextensions = [\"astro\"]\n",
        )
        .unwrap();

        let with_custom = SyntaxDefinition::menu_names_with_dir(Some(&tmp_dir));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        assert_eq!(with_custom.first().map(|s| s.as_str()), Some("Plain Text"));
        assert_eq!(with_custom.len(), builtins.len() + 2, "Should add Zig and Astro without duplicating Rust");
        assert!(with_custom.contains(&"Zig".to_string()));
        assert!(with_custom.contains(&"Astro".to_string()));
        assert_eq!(with_custom.iter().filter(|n| n.eq_ignore_ascii_case("Rust")).count(), 1);
        let astro_pos = with_custom.iter().position(|n| n == "Astro").unwrap();
        let batch_pos = with_custom.iter().position(|n| n == "Batch").unwrap();
        assert!(astro_pos < batch_pos, "Custom 'Astro' should sort alphabetically before 'Batch'");
    }

    #[test]
    fn test_find_by_name_resolves_builtins_case_insensitively() {
        let cs = SyntaxDefinition::find_by_name("C#").expect("C# should resolve");
        assert_eq!(cs.meta.name, "C#");

        let cs_lower = SyntaxDefinition::find_by_name("c#").expect("c# should resolve case-insensitively");
        assert_eq!(cs_lower.meta.name, "C#");

        let plain = SyntaxDefinition::find_by_name("Plain Text").expect("Plain Text should resolve");
        assert_eq!(plain.meta.name, "Plain Text");
        assert!(plain.rules.is_empty());

        assert!(SyntaxDefinition::find_by_name("NonExistentSyntaxXYZ").is_none());
    }

    #[test]
    fn test_all_asset_syntax_files_are_embedded_in_builtins() {
        // Guards against adding a new `assets/syntax/*.toml` file and forgetting to register
        // `include_str!(...)` in `SyntaxDefinition::builtins()`.
        let assets_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/syntax");
        let entries: Vec<_> = std::fs::read_dir(&assets_dir)
            .expect("assets/syntax directory must exist")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("toml"))
            .collect();

        let builtins = SyntaxDefinition::builtins_cached();
        assert_eq!(
            entries.len(),
            builtins.len(),
            "Every assets/syntax/*.toml file ({}) must be registered in SyntaxDefinition::builtins() ({})",
            entries.len(),
            builtins.len()
        );

        for path in entries {
            let content = std::fs::read_to_string(&path).expect("failed to read asset syntax file");
            let def: SyntaxDefinition = toml::from_str(&content)
                .unwrap_or_else(|e| panic!("failed to parse {:?}: {}", path, e));
            assert!(
                builtins.iter().any(|b| b.meta.name == def.meta.name),
                "Asset syntax {:?} ('{}') is missing from SyntaxDefinition::builtins()",
                path,
                def.meta.name
            );
        }
    }

    #[test]
    fn test_word_boundary_alternation_and_escaped_triple_quote_end() {
        // Every built-in syntax definition must compile cleanly with grouped word boundaries.
        for def in SyntaxDefinition::builtins_cached() {
            SyntaxHighlighter::new(def.clone())
                .unwrap_or_else(|e| panic!("Built-in syntax '{}' failed to compile: {}", def.meta.name, e));
        }

        // Rust: `in` inside `main` and `for`/`str` inside `format_str` must NOT match keywords/types.
        let rust_def = SyntaxDefinition::find_by_name("Rust").expect("Rust syntax");
        let rust_hl = SyntaxHighlighter::new(rust_def).unwrap();
        let line1 = "let main = 1;";
        let spans1 = rust_hl.highlight_line(line1, LineState::Normal);
        assert!(
            !spans1.iter().any(|s| &line1[s.byte_range.clone()] == "in"),
            "`in` inside `main` should not be highlighted as a keyword: {:?}",
            spans1
        );
        let line2 = "let format_str = 1;";
        let spans2 = rust_hl.highlight_line(line2, LineState::Normal);
        assert!(
            !spans2.iter().any(|s| {
                let text = &line2[s.byte_range.clone()];
                text == "for" || text == "str"
            }),
            "substrings of `format_str` should not match keywords/types: {:?}",
            spans2
        );

        // Python: triple-quoted string ending with an escaped quote `\"` before closing `"""`
        // must close on the same line and leave the next line in LineState::Normal.
        let py_def = SyntaxDefinition::find_by_name("Python").expect("Python syntax");
        let py_hl = SyntaxHighlighter::new(py_def).unwrap();
        let lines = vec![
            "s = \"\"\"hello \\\"\"\"\"".to_string(),
            "x = 1".to_string(),
        ];
        let states = py_hl.compute_line_states(&lines, LineState::Normal);
        assert_eq!(states, vec![LineState::Normal, LineState::Normal]);
        let spans_py = py_hl.highlight_line(&lines[0], LineState::Normal);
        assert!(
            spans_py.iter().any(|s| s.byte_range.end == lines[0].len()),
            "triple-quoted string with trailing escaped quote should close at EOL: {:?}",
            spans_py
        );
    }
}

