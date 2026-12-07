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
    /// Returns `true` when this query is guaranteed to match only within a single line
    /// (never spanning `\n` or `\r`), enabling zero-copy line-by-line scanning over `Rope`
    /// without allocating a full-document `String`.
    pub fn can_scan_line_by_line(&self, has_custom_scope: bool) -> bool {
        if self.pattern.contains('\n') || self.pattern.contains('\r') {
            return false;
        }
        if !self.flags.use_regex {
            return true;
        }
        // Conservative check for regex constructs that can span newlines or depend on
        // mid-line slice boundaries when a custom selection scope is active.
        let p = &self.pattern;
        let may_span_newlines = p.contains(r"\n")
            || p.contains(r"\r")
            || p.contains(r"\s")
            || p.contains(r"\S")
            || p.contains(r"\W")
            || p.contains(r"\D")
            || p.contains(r"\A")
            || p.contains(r"\z")
            || p.contains(r"\p")
            || p.contains(r"\P")
            || p.contains("[^")
            || p.contains("[:")
            || p.contains("(?")
            || p.contains(r"\x0a")
            || p.contains(r"\x0A")
            || p.contains(r"\x0d")
            || p.contains(r"\x0D")
            || p.contains(r"\x{")
            || p.contains(r"\u")
            || p.contains(r"\U")
            || p.contains(r"\v")
            || p.contains(r"\f");
        if may_span_newlines {
            return false;
        }
        if has_custom_scope && (p.contains('^') || p.contains('$')) {
            return false;
        }
        true
    }

    /// Compiles this query into a [`regex::Regex`], returning a concise human-readable error
    /// message when `flags.use_regex` is enabled and the pattern has a syntax error.
    pub fn compile_regex(&self) -> Result<regex::Regex, String> {
        let pattern = if self.flags.use_regex {
            self.pattern.clone()
        } else {
            regex::escape(&self.pattern)
        };

        let pattern = if self.flags.whole_word {
            format!(r"\b(?:{})\b", pattern)
        } else {
            pattern
        };

        let mut builder = RegexBuilder::new(&pattern);
        builder.case_insensitive(!self.flags.match_case);
        builder.multi_line(true);
        builder.crlf(true);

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
    ///
    /// # Performance
    /// For single-line queries (`SearchQuery::can_scan_line_by_line`), scans `self.rope`
    /// line-by-line via borrowed `RopeSlice::as_str()` chunks when contiguous, avoiding
    /// allocating a full-buffer `String` on every keystroke. Multi-line regex patterns fall
    /// back to contiguous slice scanning.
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
        let has_custom_scope = scope.is_some();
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

        let mut matches = Vec::new();

        if query.can_scan_line_by_line(has_custom_scope) {
            let start_line = self.rope.char_to_line(slice_start_char);
            let end_line = self.rope.char_to_line(slice_end_char.saturating_sub(1));

            for line_idx in start_line..=end_line {
                let line_start = self.rope.line_to_char(line_idx);
                let line_slice = self.rope.line(line_idx);
                let mut content_len = line_slice.len_chars();
                // Strip trailing line break (\r\n, \n, or \r) so regex `^`/`$`/`.*` match
                // each logical line once and never emit spurious matches after `\n`.
                if content_len > 0 && line_slice.char(content_len - 1) == '\n' {
                    content_len -= 1;
                    if content_len > 0 && line_slice.char(content_len - 1) == '\r' {
                        content_len -= 1;
                    }
                } else if content_len > 0 && line_slice.char(content_len - 1) == '\r' {
                    content_len -= 1;
                }

                let local_start = slice_start_char.saturating_sub(line_start).min(content_len);
                let local_end = slice_end_char.saturating_sub(line_start).min(content_len);
                if local_start > local_end
                    || (local_start == local_end
                        && ((content_len > 0
                            && (slice_start_char >= line_start + content_len
                                || slice_end_char <= line_start))
                            || (content_len == 0 && slice_start_char > line_start)))
                {
                    continue;
                }

                let sub = line_slice.slice(local_start..local_end);
                let cow: std::borrow::Cow<'_, str> = match sub.as_str() {
                    Some(s) => std::borrow::Cow::Borrowed(s),
                    None => std::borrow::Cow::Owned(sub.to_string()),
                };

                for m in re.find_iter(&cow) {
                    let start_char = line_start + local_start + sub.byte_to_char(m.start());
                    let end_char = line_start + local_start + sub.byte_to_char(m.end());
                    matches.push(Match {
                        char_range: start_char..end_char,
                    });
                }
            }
            return Ok(matches);
        }

        let slice = self.rope.slice(slice_start_char..slice_end_char);
        let text = slice.to_string();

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
    if query.pattern.is_empty() || max_results == 0 {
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
        format!(r"\b(?:{})\b", pattern)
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
            if entry.depth() > 0 && entry.file_type().is_dir() {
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

        // Line-by-line fast path vs multiline fallback checks
        let mut ml = Editor::new();
        ml.insert(0, "alpha\r\n日本語 foo\n\nbeta foo\n");
        let q_single = SearchQuery {
            pattern: "foo$".to_string(),
            flags: SearchFlags { match_case: true, whole_word: false, use_regex: true },
        };
        assert!(q_single.can_scan_line_by_line(false));
        let single_res = ml.search_checked(&q_single).unwrap();
        assert_eq!(single_res.len(), 2, "`foo$` must match once per line without duplicate after newline");

        // Empty-line anchor `^$` matches only the actual blank line (line 2), never after trailing `\n`
        let q_empty_line = SearchQuery {
            pattern: "^$".to_string(),
            flags: SearchFlags { match_case: false, whole_word: false, use_regex: true },
        };
        let empty_res = ml.search_checked(&q_empty_line).unwrap();
        assert_eq!(empty_res.len(), 1);
        assert_eq!(ml.rope.char_to_line(empty_res[0].char_range.start), 2);

        // Multiline regex pattern falls back to slice scanning and matches across line breaks
        let q_multiline = SearchQuery {
            pattern: r"foo\n\nbeta".to_string(),
            flags: SearchFlags { match_case: false, whole_word: false, use_regex: true },
        };
        assert!(!q_multiline.can_scan_line_by_line(false));
        let ml_res = ml.search_checked(&q_multiline).unwrap();
        assert_eq!(ml_res.len(), 1);

        // Scoped single-line regex matching empty text on an isolated blank line (line 1 = "\n")
        let mut blank = Editor::new();
        blank.insert(0, "abc\n\ndef");
        let q_zero = SearchQuery {
            pattern: "z*".to_string(),
            flags: SearchFlags { match_case: false, whole_word: false, use_regex: true },
        };
        assert!(q_zero.can_scan_line_by_line(true));
        let blank_only = blank.search_in_range_checked(&q_zero, Some(4..5)).unwrap();
        assert_eq!(
            blank_only.len(),
            1,
            "Isolated blank line inside custom scope must still be scanned"
        );
        assert_eq!(blank_only[0].char_range, 4..4);

        // Scope covering only the trailing '\n' of a non-empty line ("abc\n" at 3..4) must not match
        let nl_only = blank.search_in_range_checked(&q_zero, Some(3..4)).unwrap();
        assert!(
            nl_only.is_empty(),
            "Scope covering only a non-empty line's trailing newline must be skipped"
        );

        // whole_word + regex alternation must group alternatives: `foo|bar` must NOT match inside `foobar`
        let mut ww = Editor::new();
        ww.insert(0, "foobar foo bar");
        let q_ww = SearchQuery {
            pattern: "foo|bar".to_string(),
            flags: SearchFlags { match_case: false, whole_word: true, use_regex: true },
        };
        let ww_res = ww.search_checked(&q_ww).unwrap();
        assert_eq!(ww_res.len(), 2);
        assert_eq!(ww_res[0].char_range, 7..10);
        assert_eq!(ww_res[1].char_range, 11..14);

        // Whole-buffer anchor `\Afoo` must only match line 0, and CRLF `foo$` must match in scoped fallback
        let mut anch = Editor::new();
        anch.insert(0, "foo\r\nfoo\r\n");
        let q_start = SearchQuery {
            pattern: r"\Afoo".to_string(),
            flags: SearchFlags { match_case: false, whole_word: false, use_regex: true },
        };
        assert!(!q_start.can_scan_line_by_line(false));
        assert_eq!(anch.search_checked(&q_start).unwrap().len(), 1);
        let q_eol = SearchQuery {
            pattern: "foo$".to_string(),
            flags: SearchFlags { match_case: false, whole_word: false, use_regex: true },
        };
        assert_eq!(anch.search_in_range_checked(&q_eol, Some(0..10)).unwrap().len(), 2);

        // search_project must NOT prune a root directory named `build` and must return empty on max_results == 0
        let root_build = std::env::temp_dir().join(format!("zee_search_root_{}", std::process::id())).join("build");
        let _ = std::fs::remove_dir_all(root_build.parent().unwrap());
        std::fs::create_dir_all(&root_build).unwrap();
        std::fs::write(root_build.join("a.txt"), "needle here\n").unwrap();
        let q_proj = SearchQuery {
            pattern: "needle".to_string(),
            flags: SearchFlags::default(),
        };
        assert_eq!(search_project(&root_build, &q_proj, 10).len(), 1);
        assert!(search_project(&root_build, &q_proj, 0).is_empty());
        let _ = std::fs::remove_dir_all(root_build.parent().unwrap());
    }
}
