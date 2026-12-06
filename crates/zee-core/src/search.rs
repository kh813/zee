use std::ops::Range;
use regex::RegexBuilder;
use crate::buffer::Editor;

#[derive(Debug, Clone, Default)]
pub struct SearchFlags {
    pub match_case: bool,
    pub whole_word: bool,
    pub use_regex: bool,
}

#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub pattern: String,
    pub flags: SearchFlags,
}

#[derive(Debug, Clone)]
pub struct Match {
    pub char_range: Range<usize>,
}

impl SearchQuery {
    /// Compiles this query into a [`regex::Regex`], returning a concise human-readable error
    /// message when `flags.use_regex` is enabled and the pattern has a syntax error.
    pub fn compile_regex(&self) -> Result<regex::Regex, String> {
        let pattern = if self.flags.use_regex {
            self.pattern.clone()
        } else {
            regex::escape(&self.pattern)
        };

        let pattern = if self.flags.whole_word {
            format!(r"\b{}\b", pattern)
        } else {
            pattern
        };

        let mut builder = RegexBuilder::new(&pattern);
        builder.case_insensitive(!self.flags.match_case);
        builder.multi_line(true);

        builder.build().map_err(|err| {
            // `regex::Error::Syntax` formats multi-line caret diagrams; keep the concise summary line.
            err.to_string()
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().trim_start_matches("error: ").to_string())
                .unwrap_or_else(|| "Invalid regex".to_string())
        })
    }
}

impl Editor {
    /// Searches the entire buffer (or an optional character `scope` range) for `query`,
    /// returning `Err(reason)` if `query.flags.use_regex` is enabled with an invalid regex.
    pub fn search_in_range_checked(
        &self,
        query: &SearchQuery,
        scope: Option<Range<usize>>,
    ) -> Result<Vec<Match>, String> {
        if query.pattern.is_empty() {
            return Ok(Vec::new());
        }

        let re = query.compile_regex()?;
        let total_chars = self.rope.len_chars();
        let (slice_start_char, slice_end_char) = match scope {
            Some(r) => {
                let s = r.start.min(total_chars);
                let e = r.end.min(total_chars);
                if s >= e {
                    return Ok(Vec::new());
                }
                (s, e)
            }
            None => (0, total_chars),
        };

        let slice = self.rope.slice(slice_start_char..slice_end_char);
        let text = slice.to_string();
        let mut matches = Vec::new();

        for m in re.find_iter(&text) {
            let start_char = slice_start_char + slice.byte_to_char(m.start());
            let end_char = slice_start_char + slice.byte_to_char(m.end());
            matches.push(Match {
                char_range: start_char..end_char,
            });
        }

        Ok(matches)
    }

    /// Searches the entire buffer and returns a syntax error string on invalid regexes.
    pub fn search_checked(&self, query: &SearchQuery) -> Result<Vec<Match>, String> {
        self.search_in_range_checked(query, None)
    }

    pub fn search(&self, query: &SearchQuery) -> Vec<Match> {
        self.search_checked(query).unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSearchMatch {
    pub path: std::path::PathBuf,
    pub rel_path: String,
    pub line_number: usize, // 1-indexed
    pub col: usize,         // 0-indexed char offset
    pub line_text: String,
}

pub fn search_project<P: AsRef<std::path::Path>>(
    root: P,
    query: &SearchQuery,
    max_results: usize,
) -> Vec<ProjectSearchMatch> {
    if query.pattern.is_empty() {
        return Vec::new();
    }

    let root = root.as_ref();
    if !root.exists() || !root.is_dir() {
        return Vec::new();
    }

    let pattern = if query.flags.use_regex {
        query.pattern.clone()
    } else {
        regex::escape(&query.pattern)
    };

    let pattern = if query.flags.whole_word {
        format!(r"\b{}\b", pattern)
    } else {
        pattern
    };

    let mut builder = RegexBuilder::new(&pattern);
    builder.case_insensitive(!query.flags.match_case);
    builder.multi_line(false);

    let re = match builder.build() {
        Ok(re) => re,
        Err(_) => return Vec::new(),
    };

    let mut results = Vec::new();
    let walker = walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            let file_name = entry.file_name().to_string_lossy();
            if entry.file_type().is_dir() {
                !matches!(
                    file_name.as_ref(),
                    ".git" | "target" | "node_modules" | "dist" | "build" | ".idea" | ".vscode" | ".zed"
                )
            } else {
                true
            }
        });

    for entry in walker.filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }

        let path = entry.path();
        // Skip binary extensions
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if matches!(
                ext.to_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "ico" | "pdf" | "zip" | "tar" | "gz" | "wasm" | "exe" | "dylib" | "so" | "dll" | "bin"
            ) {
                continue;
            }
        }

        let rel_path = path
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| path.to_string_lossy().to_string());

        if let Ok(content) = std::fs::read_to_string(path) {
            for (line_idx, line) in content.lines().enumerate() {
                if let Some(m) = re.find(line) {
                    let col = line[..m.start()].chars().count();
                    results.push(ProjectSearchMatch {
                        path: path.to_path_buf(),
                        rel_path: rel_path.clone(),
                        line_number: line_idx + 1,
                        col,
                        line_text: line.to_string(),
                    });

                    if results.len() >= max_results {
                        return results;
                    }
                }
            }
        }
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_search_project_basic() {
        let temp = std::env::temp_dir().join("zee_test_proj_search");
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::write(temp.join("a.rs"), "fn hello_world() {}\n").unwrap();
        std::fs::write(temp.join("b.txt"), "hello there\nsecond line\n").unwrap();

        let query = SearchQuery {
            pattern: "hello".to_string(),
            flags: SearchFlags::default(),
        };

        let results = search_project(&temp, &query, 100);
        assert_eq!(results.len(), 2);
        assert!(results.iter().any(|r| r.line_text.contains("hello_world")));
        assert!(results.iter().any(|r| r.line_text.contains("hello there")));

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn test_search_checked_regex_error_and_range_scope() {
        let mut editor = Editor::new();
        editor.insert(0, "foo 日本語 foo [unclosed\nfoo target foo\nfoo end");

        // Invalid regex returns descriptive Err when use_regex = true
        let bad_regex = SearchQuery {
            pattern: "[unclosed".to_string(),
            flags: SearchFlags {
                match_case: false,
                whole_word: false,
                use_regex: true,
            },
        };
        let err = editor
            .search_checked(&bad_regex)
            .expect_err("Invalid regex must return Err");
        assert!(!err.is_empty());

        // Same text in literal mode succeeds cleanly
        let literal = SearchQuery {
            pattern: "[unclosed".to_string(),
            flags: SearchFlags::default(),
        };
        let lit_matches = editor.search_checked(&literal).expect("Literal search must succeed");
        assert_eq!(lit_matches.len(), 1);

        // Scoped search only matches inside the given character range
        let line1_start = editor.rope.line_to_char(1);
        let line2_start = editor.rope.line_to_char(2);
        let foo_q = SearchQuery {
            pattern: "foo".to_string(),
            flags: SearchFlags::default(),
        };
        let scoped = editor
            .search_in_range_checked(&foo_q, Some(line1_start..line2_start))
            .unwrap();
        assert_eq!(scoped.len(), 2, "Only the 2 occurrences on line 1 should match");
        for m in &scoped {
            assert!(m.char_range.start >= line1_start && m.char_range.end <= line2_start);
        }
    }
}
