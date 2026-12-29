use std::cmp::Reverse;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use crate::{GrepFileEntry, GrepLine, GrepMatchGroup};
use grep_regex::RegexMatcher;
use grep_searcher::Searcher;
use grep_searcher::SearcherBuilder;
use grep_searcher::{Sink, SinkContext, SinkFinish, SinkMatch};
use ignore::WalkState;
use regex::bytes::Regex;
use tracing::debug;

use super::{mtime, resolve_search_path, truncate_bytes, walk_builder};

pub(super) const INVALID_REGEX: &str = "invalid regex pattern";
const INVALID_EXCLUDE_PREFIX: &str = "invalid regex pattern in exclude_lines (filters line content, not file paths; to exclude files use glob: '!*.ext'):";
const MULTILINE_HEAP_LIMIT: usize = 64 * 1024 * 1024;
const DEFAULT_MAX_LINE_BYTES: usize = 500;

const INVALID_REGEX_CTRL_PREFIX: &str = "pattern contains";
const INVALID_REGEX_ESCAPING_NOTE: &str = "pass as a JS `/regex/` literal or via `vars` in `code_execution` (writing backslashes in JSON `vars` arguments as `\\\\`), never inside inline JS strings";
const LOOKAROUND_ERR_SUBSTR: &str = "look-around";
const LOOKAROUND_HINT: &str = "Rust regex does not support lookaround (`(?=...)`, `(?!...)`, `(?<=...)`, `(?<!...)`); use a plain pattern or filter matches after searching.";

fn append_lookaround_hint(mut msg: String) -> String {
    if msg.contains(LOOKAROUND_ERR_SUBSTR) {
        msg.push_str("\n\nHint: ");
        msg.push_str(LOOKAROUND_HINT);
    }
    msg
}

fn control_char_hint(byte: u8) -> Option<&'static str> {
    match byte {
        b'\x08' => Some("backspace control character U+0008 (unescaped '\\b' in a JS/JSON string)"),
        b'\x0c' => Some("form-feed control character U+000C (unescaped '\\f' in a JS/JSON string)"),
        b'\x0b' => Some("vertical-tab control character U+000B (unescaped '\\v' in a JS string)"),
        _ => None,
    }
}

fn needs_multiline(pattern: &str) -> bool {
    pattern.contains("\\n") || pattern.contains("(?s)") || pattern.contains("(?m)")
}

fn validate_pattern(pattern: &str) -> Result<(), String> {
    for byte in pattern.bytes() {
        if let Some(desc) = control_char_hint(byte) {
            return Err(format!(
                "{INVALID_REGEX}: {INVALID_REGEX_CTRL_PREFIX} {desc}; {INVALID_REGEX_ESCAPING_NOTE}"
            ));
        }
        if (byte < 0x20 && !matches!(byte, b'\t' | b'\n' | b'\r')) || byte == 0x7f {
            return Err(format!(
                "{INVALID_REGEX}: {INVALID_REGEX_CTRL_PREFIX} control character U+{byte:04X}; {INVALID_REGEX_ESCAPING_NOTE}"
            ));
        }
    }
    Ok(())
}

pub struct GrepParams {
    pub pattern: String,
    pub path: Option<String>,
    pub include: Option<String>,
    /// A match is dropped when this regex matches its text.
    pub exclude: Option<String>,
    pub context_before: usize,
    pub context_after: usize,
    pub limit: usize,
    pub max_line_bytes: usize,
}

impl GrepParams {
    pub fn new(pattern: String) -> Self {
        Self {
            pattern,
            path: None,
            include: None,
            exclude: None,
            context_before: 0,
            context_after: 0,
            limit: 100,
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
        }
    }
}

/// What `limit` cut. `files` counts every file that lost a group, including
/// one that still shows some.
#[derive(Debug, PartialEq, Eq)]
pub struct Omitted {
    pub groups: usize,
    pub files: usize,
}

#[derive(Debug)]
pub struct GrepResults {
    pub base: PathBuf,
    /// Paths are relative to `base`.
    pub entries: Vec<GrepFileEntry>,
    pub omitted: Option<Omitted>,
}

/// A file that has matching lines, and how many.
#[derive(Debug, PartialEq, Eq)]
pub struct GrepFileCount {
    pub path: PathBuf,
    pub matches: usize,
}

fn search_files<T>(
    params: &GrepParams,
    search_file: impl Fn(&mut Searcher, &RegexMatcher, Option<&Regex>, &Path) -> Option<T> + Sync,
    collect: impl FnMut(SystemTime, String, T) + Send,
) -> Result<PathBuf, String> {
    let search_path = resolve_search_path(params.path.as_deref())?;
    validate_pattern(&params.pattern)?;
    if let Some(exclude) = params.exclude.as_deref() {
        validate_pattern(exclude)?;
    }
    let is_multiline = needs_multiline(&params.pattern);
    debug!(
        pattern = %params.pattern,
        include = ?params.include,
        exclude = ?params.exclude,
        path = %search_path,
        context_before = params.context_before,
        context_after = params.context_after,
        is_multiline,
        "grep executing"
    );

    let matcher = if is_multiline {
        RegexMatcher::new(&params.pattern)
            .map_err(|e| append_lookaround_hint(format!("{INVALID_REGEX}: {e}")))?
    } else {
        RegexMatcher::new_line_matcher(&params.pattern)
            .or_else(|_| RegexMatcher::new(&params.pattern))
            .map_err(|e| append_lookaround_hint(format!("{INVALID_REGEX}: {e}")))?
    };

    let exclude = params
        .exclude
        .as_deref()
        .map(Regex::new)
        .transpose()
        .map_err(|e| append_lookaround_hint(format!("{INVALID_EXCLUDE_PREFIX} {e}")))?;

    let patterns: Vec<&str> = params.include.as_deref().into_iter().collect();
    let walker = walk_builder(&search_path, &patterns)?;

    let mut builder = SearcherBuilder::new();
    builder
        .binary_detection(grep_searcher::BinaryDetection::quit(b'\x00'))
        .line_number(true)
        .before_context(params.context_before)
        .after_context(params.context_after)
        .multi_line(is_multiline);

    if is_multiline {
        builder.heap_limit(Some(MULTILINE_HEAP_LIMIT));
    }

    let search = Path::new(&search_path);
    let base = if search.is_file() {
        search.parent().unwrap_or(search)
    } else {
        search
    };
    let collect = Mutex::new(collect);

    walker.build_parallel().run({
        let (collect, matcher, search_file) = (&collect, &matcher, &search_file);
        let exclude = exclude.as_ref();
        move || {
            let mut searcher = builder.build();
            Box::new(move |entry| {
                let entry = match entry {
                    Ok(e) => e,
                    Err(_) => return WalkState::Continue,
                };
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    return WalkState::Continue;
                }
                let path = entry.into_path();
                if let Some(hit) = search_file(&mut searcher, matcher, exclude, &path) {
                    let rel = path
                        .strip_prefix(base)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .into_owned();
                    let modified = mtime(&base.join(&rel));
                    let mut collect = collect.lock().unwrap_or_else(PoisonError::into_inner);
                    collect(modified, rel, hit);
                }
                WalkState::Continue
            })
        }
    });

    Ok(base.to_path_buf())
}

/// Counts the matching lines of each file instead of collecting them.
/// Blocking — caller must run on a thread pool.
pub fn grep_count(params: &GrepParams) -> Result<Vec<GrepFileCount>, String> {
    let mut hits = Vec::new();
    let base = search_files(
        params,
        |searcher, matcher, exclude, path| {
            let mut sink = CountSink { count: 0, exclude };
            let _ = searcher.search_path(matcher, path, &mut sink);
            (sink.count > 0).then_some(sink.count)
        },
        |modified, path, count| hits.push(((Reverse(modified), path), count)),
    )?;
    hits.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(hits
        .into_iter()
        .map(|((_, path), matches)| GrepFileCount {
            path: base.join(path),
            matches,
        })
        .collect())
}

#[derive(Default)]
struct FileHits {
    groups: Vec<GrepMatchGroup>,
    total: usize,
}

#[derive(Default)]
struct RankedHits {
    files: BTreeMap<(Reverse<SystemTime>, String, usize), FileHits>,
    kept: usize,
    total: usize,
    matching_files: usize,
}

impl RankedHits {
    fn insert(&mut self, modified: SystemTime, path: String, hits: FileHits, limit: usize) {
        self.matching_files += 1;
        self.total += hits.total;
        let key = (Reverse(modified), path, self.matching_files);
        if limit == 0
            || (self.kept == limit
                && self
                    .files
                    .last_key_value()
                    .is_some_and(|(last, _)| *last < key))
        {
            return;
        }
        self.kept += hits.groups.len();
        self.files.insert(key, hits);
        while self.kept > limit {
            let Some(mut last) = self.files.last_entry() else {
                break;
            };
            let groups = &mut last.get_mut().groups;
            let remove = (self.kept - limit).min(groups.len());
            self.kept -= remove;
            if remove == groups.len() {
                last.remove();
            } else {
                groups.truncate(groups.len() - remove);
            }
        }
    }

    fn finish(self, base: PathBuf) -> GrepResults {
        let mut omitted = Omitted {
            groups: self.total - self.kept,
            files: self.matching_files - self.files.len(),
        };
        let entries = self
            .files
            .into_iter()
            .map(|((_, path, _), hits)| {
                if hits.groups.len() < hits.total {
                    omitted.files += 1;
                }
                GrepFileEntry {
                    path,
                    groups: hits.groups,
                }
            })
            .collect();
        GrepResults {
            base,
            entries,
            omitted: (omitted.groups > 0).then_some(omitted),
        }
    }
}

/// Core grep logic. Blocking — caller must run on a thread pool.
pub fn grep_search(params: GrepParams) -> Result<GrepResults, String> {
    let mut hits = RankedHits::default();
    let base = search_files(
        &params,
        |searcher, matcher, exclude, path| {
            let mut sink = GrepSink::new(&params, exclude);
            let _ = searcher.search_path(matcher, path, &mut sink);
            (sink.hits.total > 0).then_some(sink.hits)
        },
        |modified, path, file| hits.insert(modified, path, file, params.limit),
    )?;
    Ok(hits.finish(base))
}

fn is_excluded(exclude: Option<&Regex>, bytes: &[u8]) -> bool {
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    exclude.is_some_and(|regex| regex.is_match(bytes))
}

struct CountSink<'a> {
    count: usize,
    exclude: Option<&'a Regex>,
}

impl Sink for CountSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, io::Error> {
        if !is_excluded(self.exclude, mat.bytes()) {
            self.count += mat.lines().count();
        }
        Ok(true)
    }
}

struct GrepSink<'a> {
    params: &'a GrepParams,
    exclude: Option<&'a Regex>,
    hits: FileHits,
    current_group: Vec<GrepLine>,
    before: VecDeque<GrepLine>,
    last_match: Option<usize>,
}

impl<'a> GrepSink<'a> {
    fn new(params: &'a GrepParams, exclude: Option<&'a Regex>) -> Self {
        Self {
            params,
            exclude,
            hits: FileHits::default(),
            current_group: Vec::new(),
            before: VecDeque::new(),
            last_match: None,
        }
    }

    fn end_group(&mut self) {
        if self.last_match.take().is_some() {
            self.hits.total += 1;
            if !self.current_group.is_empty() {
                self.hits.groups.push(GrepMatchGroup {
                    lines: mem::take(&mut self.current_group),
                });
            }
        }
    }

    fn flush(&mut self) {
        self.end_group();
        self.before.clear();
    }

    fn line(&self, bytes: &[u8], line_nr: usize, is_match: bool) -> GrepLine {
        let text = String::from_utf8_lossy(bytes);
        let text = text.strip_suffix('\n').unwrap_or(&text);
        let text = text.strip_suffix('\r').unwrap_or(text);
        let max = self.params.max_line_bytes;
        let cut = max != 0 && text.len() > max;
        GrepLine {
            line_nr,
            text: if cut {
                truncate_bytes(text, max)
            } else {
                text.to_owned()
            },
            is_match,
            cut,
        }
    }

    fn push_line(&mut self, bytes: &[u8], line_nr: usize, is_match: bool) {
        if self.exclude.is_none() {
            self.last_match = Some(line_nr);
            if self.hits.total < self.params.limit {
                self.current_group.push(self.line(bytes, line_nr, is_match));
            }
            return;
        }
        let before = self.params.context_before;
        let after = self.params.context_after;
        if is_match {
            if self.last_match.is_some_and(|last| {
                line_nr.saturating_sub(before) > last.saturating_add(after).saturating_add(1)
            }) {
                self.end_group();
            }
            self.last_match = Some(line_nr);
        }
        if self.hits.total >= self.params.limit {
            return;
        }
        if is_match {
            self.current_group.extend(self.before.drain(..));
        } else if self
            .last_match
            .is_none_or(|last| line_nr > last.saturating_add(after))
        {
            if before > 0 {
                if self.before.len() == before {
                    self.before.pop_front();
                }
                self.before.push_back(self.line(bytes, line_nr, false));
            }
            return;
        }
        self.current_group.push(self.line(bytes, line_nr, is_match));
    }
}

impl Sink for GrepSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, io::Error> {
        let start_line = mat.line_number().unwrap_or(1) as usize;
        let is_match = !is_excluded(self.exclude, mat.bytes());
        if self.params.context_before == 0 && self.params.context_after == 0 {
            self.end_group();
            if !is_match || mat.bytes().is_empty() {
                return Ok(true);
            }
            if self.hits.total >= self.params.limit {
                self.last_match = Some(start_line);
                return Ok(true);
            }
        }
        for (i, line) in mat.lines().enumerate() {
            self.push_line(line, start_line + i, is_match);
        }
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        context: &SinkContext<'_>,
    ) -> Result<bool, io::Error> {
        let line_nr = context.line_number().unwrap_or(1) as usize;
        self.push_line(context.bytes(), line_nr, false);
        Ok(true)
    }

    fn context_break(&mut self, _searcher: &Searcher) -> Result<bool, io::Error> {
        self.flush();
        Ok(true)
    }

    fn finish(&mut self, _searcher: &Searcher, _: &SinkFinish) -> Result<(), io::Error> {
        self.flush();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::time::Duration;

    use test_case::test_case;

    use super::*;

    const TEST_LINE: &[u8] = "match é tail\r\n".as_bytes();
    const NEEDLE: &str = "needle";

    #[test_case("foo",       false ; "simple_pattern")]
    #[test_case("foo\\nbar", true  ; "literal_newline")]
    #[test_case("(?s)foo",   true  ; "dotall_flag")]
    #[test_case("(?m)^foo",  true  ; "multiline_flag")]
    fn needs_multiline_detection(pattern: &str, expected: bool) {
        assert_eq!(needs_multiline(pattern), expected);
    }

    #[test_case(0, "match é tail", false ; "unlimited")]
    #[test_case(7, "match ...", true ; "bounded_utf8")]
    fn sink_line_byte_limit(max_line_bytes: usize, expected: &str, cut: bool) {
        let params = GrepParams {
            max_line_bytes,
            context_before: 1,
            context_after: 1,
            ..GrepParams::new(NEEDLE.into())
        };
        let mut sink = GrepSink::new(&params, None);
        sink.push_line(TEST_LINE, 2, true);
        sink.push_line(TEST_LINE, 3, false);
        sink.flush();

        let lines = &sink.hits.groups[0].lines;
        assert_eq!(lines[0].text, expected);
        assert_eq!(lines[1].text, expected);
        assert_eq!(lines[0].cut, cut);
    }

    #[test_case(None, None, &[("one.rs", 1), ("two.txt", 2)] ; "every_file_with_a_match")]
    #[test_case(Some("*.txt"), None, &[("two.txt", 2)] ; "only_included_files")]
    #[test_case(Some("!*.txt"), None, &[("one.rs", 1)] ; "negated_include")]
    #[test_case(None, Some("txt"), &[("one.rs", 1), ("two.txt", 2)] ; "exclude_ignores_paths")]
    #[test_case(None, Some("needle needle"), &[("one.rs", 1), ("two.txt", 1)] ; "excluded_line")]
    fn count_lists_matching_lines_per_file(
        include: Option<&str>,
        exclude: Option<&str>,
        expected: &[(&str, usize)],
    ) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one.rs"), "needle\nhay\n").unwrap();
        std::fs::write(dir.path().join("two.txt"), "needle needle\nhay\nneedle\n").unwrap();
        std::fs::write(dir.path().join("none.txt"), "hay\n").unwrap();
        let params = GrepParams {
            path: Some(dir.path().to_string_lossy().into_owned()),
            include: include.map(str::to_owned),
            exclude: exclude.map(str::to_owned),
            ..GrepParams::new(NEEDLE.into())
        };

        let mut counts: Vec<_> = grep_count(&params)
            .unwrap()
            .into_iter()
            .map(|file| (file.path.file_name().unwrap().to_owned(), file.matches))
            .collect();
        counts.sort();

        let expected: Vec<_> = expected
            .iter()
            .map(|&(name, matches)| (name.into(), matches))
            .collect();
        assert_eq!(counts, expected);
    }

    #[test_case(0, &[&[(1, true)], &[(5, true)]] ; "without_context")]
    #[test_case(1, &[&[(1, true), (2, false)], &[(4, false), (5, true), (6, false)]] ; "excluded_line_stays_as_context")]
    fn search_drops_excluded_matches(context: usize, expected: &[&[(usize, bool)]]) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.rs"),
            "needle\n// needle\nhay\n// needle\nneedle end\n\n\n// needle\n",
        )
        .unwrap();
        let params = GrepParams {
            path: Some(dir.path().to_string_lossy().into_owned()),
            exclude: Some(r"^\s*//".into()),
            context_before: context,
            context_after: context,
            ..GrepParams::new(NEEDLE.into())
        };

        let results = grep_search(params).unwrap();
        let [entry] = &results.entries[..] else {
            panic!("expected one file, got {:?}", results.entries);
        };
        let groups: Vec<Vec<_>> = entry
            .groups
            .iter()
            .map(|group| {
                group
                    .lines
                    .iter()
                    .map(|l| (l.line_nr, l.is_match))
                    .collect()
            })
            .collect();
        assert_eq!(groups, expected);
    }

    #[test_case(0 ; "count_only")]
    #[test_case(2 ; "bounded_prefix")]
    fn search_limits_retained_groups_during_collection(limit: usize) {
        const FILES: usize = 8;
        const GROUPS: usize = 32;
        let params = GrepParams {
            limit,
            ..GrepParams::new(NEEDLE.into())
        };
        let matcher = RegexMatcher::new_line_matcher(NEEDLE).unwrap();
        let mut searcher = SearcherBuilder::new().line_number(true).build();
        let input = "needle\n".repeat(GROUPS);
        let mut hits = RankedHits::default();
        for i in (0..FILES).rev() {
            let mut sink = GrepSink::new(&params, None);
            searcher
                .search_slice(&matcher, input.as_bytes(), &mut sink)
                .unwrap();
            assert_eq!(sink.hits.groups.len(), limit);
            assert_eq!(sink.hits.total, GROUPS);
            hits.insert(SystemTime::UNIX_EPOCH, i.to_string(), sink.hits, limit);
            assert_eq!(
                hits.files
                    .values()
                    .map(|file| file.groups.len())
                    .sum::<usize>(),
                limit
            );
        }
        let result = hits.finish(PathBuf::new());
        assert_eq!(
            result.omitted,
            Some(Omitted {
                groups: FILES * GROUPS - limit,
                files: FILES
            })
        );
    }

    #[test_case(0, &[], 9, 3 ; "zero_limit")]
    #[test_case(1, &[("new", 1)], 8, 3 ; "first_file_partial")]
    #[test_case(2, &[("new", 2)], 7, 2 ; "exact_file_boundary")]
    #[test_case(4, &[("new", 2), ("a", 2)], 5, 2 ; "tie_break_and_partial_file")]
    #[test_case(9, &[("new", 2), ("a", 3), ("b", 4)], 0, 0 ; "exact_limit")]
    fn limited_results_keep_newest_files_and_count_all_omissions(
        limit: usize,
        expected: &[(&str, usize)],
        groups: usize,
        files: usize,
    ) {
        let dir = tempfile::tempdir().unwrap();
        for (name, count, seconds) in [("b", 4, 10), ("a", 3, 10), ("new", 2, 20)] {
            let path = dir.path().join(name);
            fs::write(&path, "needle\n".repeat(count)).unwrap();
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
                .unwrap();
        }
        let result = grep_search(GrepParams {
            path: Some(dir.path().to_string_lossy().into_owned()),
            limit,
            ..GrepParams::new(NEEDLE.into())
        })
        .unwrap();
        let actual: Vec<_> = result
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.groups.len()))
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(
            result.omitted,
            (groups > 0).then_some(Omitted { groups, files })
        );
    }

    #[test_case("(?m)^$", "a\n\nb\n\nc\nd\n", None, 1, 0, &[1, 2, 3, 4], 1 ; "zero_width_context_at_eof")]
    #[test_case(r"needle\nnext", "needle\nnext\ngap\nneedle\nnext\n", None, 0, 0, &[1, 2], 1 ; "multiline_counts_one_group")]
    #[test_case(NEEDLE, "needle\n// needle\ngap\n// needle\nneedle\n", Some("//"), 1, 1, &[1, 2], 1 ; "excluded_matches_split_groups")]
    #[test_case(NEEDLE, "needle\n// needle\n// needle\nneedle\n", Some("//"), 1, 1, &[1, 2, 3, 4], 0 ; "touching_context_stays_together")]
    fn limited_search_keeps_whole_groups(
        pattern: &str,
        content: &str,
        exclude: Option<&str>,
        context_before: usize,
        context_after: usize,
        lines: &[usize],
        omitted: usize,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        fs::write(&path, content).unwrap();
        let result = grep_search(GrepParams {
            path: Some(path.to_string_lossy().into_owned()),
            limit: 1,
            context_before,
            context_after,
            exclude: exclude.map(str::to_owned),
            ..GrepParams::new(pattern.into())
        })
        .unwrap();
        let [group] = result.entries[0].groups.as_slice() else {
            panic!("expected one group")
        };
        assert_eq!(
            group.lines.iter().map(|l| l.line_nr).collect::<Vec<_>>(),
            lines
        );
        assert_eq!(
            result.omitted,
            (omitted > 0).then_some(Omitted {
                groups: omitted,
                files: 1
            })
        );
    }

    #[test_case("(", false ; "unclosed_group")]
    #[test_case("*.test.ts", false ; "glob_passed_to_exclude")]
    #[test_case("^(?!x)", true ; "negative_lookahead_in_exclude")]
    #[test_case("(?<=foo)bar", true ; "positive_lookbehind_in_exclude")]
    fn invalid_exclude_is_reported(exclude: &str, expect_lookaround_hint: bool) {
        let params = GrepParams {
            exclude: Some(exclude.into()),
            ..GrepParams::new(NEEDLE.into())
        };
        let err = grep_search(params).unwrap_err();
        assert!(err.starts_with(INVALID_EXCLUDE_PREFIX), "got: {err}");
        assert_eq!(
            err.contains(LOOKAROUND_HINT),
            expect_lookaround_hint,
            "lookaround hint mismatch for {exclude:?}: {err}"
        );
    }

    #[test_case("^(?!foo)bar", true ; "negative_lookahead_in_pattern")]
    #[test_case("foo(?=bar)", true ; "positive_lookahead_in_pattern")]
    #[test_case("(", false ; "unclosed_group_in_pattern")]
    fn invalid_pattern_lookaround_hint(pattern: &str, expect_lookaround_hint: bool) {
        let err = grep_search(GrepParams::new(pattern.into())).unwrap_err();
        assert!(err.starts_with(INVALID_REGEX), "got: {err}");
        assert_eq!(
            err.contains(LOOKAROUND_HINT),
            expect_lookaround_hint,
            "lookaround hint mismatch for {pattern:?}: {err}"
        );
    }

    #[test_case("\x08",         Some("U+0008") ; "bare_backspace")]
    #[test_case("os\x08error",  Some("U+0008") ; "embedded_backspace")]
    #[test_case("foo\x0cbar",   Some("U+000C") ; "form_feed")]
    #[test_case("foo\x0bbar",   Some("U+000B") ; "vertical_tab")]
    #[test_case("foo\x01bar",   Some("U+0001") ; "other_control_char")]
    #[test_case("foo\x7fbar",   Some("U+007F") ; "del_control_char")]
    #[test_case("foo\\bbar",    None           ; "escaped_word_boundary")]
    #[test_case("foo\tbar",     None           ; "literal_tab_allowed")]
    #[test_case("foo\nbar",     None           ; "literal_newline_allowed")]
    fn validate_pattern_control_chars(pattern: &str, expected_codepoint: Option<&str>) {
        let res = validate_pattern(pattern);
        match expected_codepoint {
            Some(cp) => {
                let err = res.unwrap_err();
                assert!(err.starts_with(INVALID_REGEX), "got: {err}");
                assert!(err.contains(cp), "expected {cp} in: {err}");
                assert!(
                    err.contains(INVALID_REGEX_ESCAPING_NOTE),
                    "expected escaping note in: {err}"
                );
            }
            None => assert!(res.is_ok(), "unexpected error: {res:?}"),
        }
    }

    #[test]
    fn grep_rejects_control_chars_in_pattern_and_exclude() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "os error\n").unwrap();
        let dir_str = dir.path().to_string_lossy().into_owned();

        let err = grep_search(GrepParams {
            path: Some(dir_str.clone()),
            ..GrepParams::new("os\x08error".into())
        })
        .unwrap_err();
        assert!(err.starts_with(INVALID_REGEX));
        assert!(err.contains(INVALID_REGEX_ESCAPING_NOTE));

        let count_err = grep_count(&GrepParams {
            path: Some(dir_str.clone()),
            ..GrepParams::new("foo\x0cbar".into())
        })
        .unwrap_err();
        assert!(count_err.contains("U+000C"));
        assert!(count_err.contains(INVALID_REGEX_ESCAPING_NOTE));

        let exclude_err = grep_search(GrepParams {
            path: Some(dir_str),
            exclude: Some("skip\x08me".into()),
            ..GrepParams::new(NEEDLE.into())
        })
        .unwrap_err();
        assert!(exclude_err.contains(INVALID_REGEX_ESCAPING_NOTE));
    }
}
