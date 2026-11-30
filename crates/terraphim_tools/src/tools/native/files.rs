//! File search tools over fff-search (`native`).
//!
//! Ported from terraphim-clients `crates/terraphim_mcp_server/src/lib.rs`:
//! `terraphim_find_files`, `terraphim_grep` and `terraphim_multi_grep`, with
//! the server's two fff-search hardenings kept intact:
//!
//! - UF-039 (terraphim-clients #293): fff-search memory-maps file content and
//!   a concurrent writer can then raise SIGBUS. [`no_mmap_budget`] refuses its
//!   content cache so every read lands in an owned buffer.
//! - UF-040 (terraphim-clients #296): fff-search stores paths lossily in a
//!   4096-byte buffer and returns them through `from_utf8_unchecked`.
//!   [`reject_hostile_tree`] refuses a tree that could overflow or split it.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::Path;

use base64::Engine;
use fff_search::{
    FFFMode, FilePicker, FilePickerOptions, FuzzySearchOptions, GrepMode, GrepSearchOptions,
    PaginationArgs, QueryParser, parse_grep_query,
};
use serde_json::{Value, json};

use crate::args::Args;
use crate::registry::{BuiltinTool, ToolContext, builtin};
use crate::result::{Content, ToolError, ToolOutput, ToolResult};
use crate::spec::{ToolAnnotations, ToolSpec, capability};

/// Upper bound on the size of a file the grep tools read. Shared by the
/// content-cache budget and `GrepSearchOptions` so the two cannot drift.
const MAX_GREP_FILE_SIZE: u64 = 10 * 1024 * 1024;

/// Mirrors fff-search's `PATH_BUF_SIZE` (`simd_path.rs`), which is not
/// configurable upstream. If a later fff-search changes it, the guard becomes
/// conservative rather than unsound.
const PATH_BUF_SIZE: usize = 4096;

/// A content-cache budget that refuses fff-search's mmap cache outright.
///
/// `max_files: 0` makes `get_cached_content` return `None` at its count guard
/// before it reaches `Mmap::map`, so every read takes the slow path into an
/// owned buffer. `max_file_size` must stay non-zero: it also gates the slow
/// path, and zero would silence grep entirely. `ContentCacheBudget::from_overrides`
/// reads `max_files: 0` as "use the default", hence the struct literal.
fn no_mmap_budget() -> fff_search::ContentCacheBudget {
    use std::sync::atomic::{AtomicU64, AtomicUsize};

    fff_search::ContentCacheBudget {
        max_files: 0,
        max_bytes: 0,
        max_file_size: MAX_GREP_FILE_SIZE,
        cached_count: AtomicUsize::new(0),
        cached_bytes: AtomicU64::new(0),
    }
}

/// Bytes `write_absolute_path` uses before the relative path: the root's
/// encoded bytes plus one separator unless the root already ends in one.
fn base_prefix_len(base: &Path) -> usize {
    let bytes = base.as_os_str().as_encoded_bytes();
    let base_len = bytes.len();
    let sep_len =
        usize::from(base_len > 0 && bytes[base_len - 1] != std::path::MAIN_SEPARATOR as u8);
    base_len + sep_len
}

/// Decide one directory entry, returning its length relative to the search root.
///
/// The guard uses `>=` where fff-search's own threshold is `>`, deliberately:
/// one rule then also covers `write_relative_cstr`, which reserves its last
/// byte for a NUL, and stays off the exact dependency boundary.
fn check_entry(
    base: &Path,
    dir: &Path,
    name: &OsStr,
    base_end_idx: usize,
    parent_rel_len: usize,
) -> Result<usize, String> {
    if name.to_str().is_none() {
        return Err(format!(
            "refusing to search {}: entry {:?} under {} has a name that is not \
             valid UTF-8. fff-search stores paths lossily, which inflates each \
             invalid byte threefold, and the shared {PATH_BUF_SIZE}-byte path \
             buffer then truncates inside a replacement character and returns \
             the result through `from_utf8_unchecked` (UF-040 / #296).",
            base.display(),
            name,
            dir.display(),
        ));
    }

    let name_len = name.as_encoded_bytes().len();
    let rel_len = if parent_rel_len == 0 {
        name_len
    } else {
        parent_rel_len + 1 + name_len
    };

    if base_end_idx + rel_len >= PATH_BUF_SIZE {
        return Err(format!(
            "refusing to search {}: the absolute path to {:?} under {} would be \
             {} bytes ({base_end_idx} for the search root and its separator, plus \
             {rel_len} relative), at or over fff-search's {PATH_BUF_SIZE}-byte path \
             buffer. `write_absolute_path` writes both halves into that one buffer \
             and truncates whatever does not fit, then returns the result through \
             `from_utf8_unchecked`, which cuts a multi-byte character in half. \
             Searching from a shorter root is usually enough to fix this \
             (UF-040 / #296).",
            base.display(),
            name,
            dir.display(),
            base_end_idx + rel_len,
        ));
    }

    Ok(rel_len)
}

/// Refuse a tree that would defeat fff-search's `from_utf8_unchecked`.
///
/// Fails when the root is not valid UTF-8, when the root alone fills the path
/// buffer (fff-search panics rather than truncates), when an entry name is not
/// valid UTF-8, or when root plus relative path reaches the buffer. Symbolic
/// links are not followed, matching `follow_symlinks: false`; unreadable
/// directories are skipped, as fff-search skips them. A TOCTOU window remains
/// for entries created between this walk and fff-search's own scan.
fn reject_hostile_tree(base: &Path) -> Result<(), String> {
    if base.to_str().is_none() {
        return Err(format!(
            "refusing to search {:?}: the search root's own path is not valid \
             UTF-8. fff-search stores it lossily, which both inflates each invalid \
             byte threefold past the {PATH_BUF_SIZE}-byte path buffer and leaves a \
             stored name that no longer refers to the directory on disk, so no file \
             under it could be opened (UF-040 / #296).",
            base.as_os_str(),
        ));
    }

    let base_end_idx = base_prefix_len(base);
    if base_end_idx >= PATH_BUF_SIZE {
        return Err(format!(
            "refusing to search {}: the search root alone is {base_end_idx} bytes \
             with its separator, at or over fff-search's {PATH_BUF_SIZE}-byte path \
             buffer, which leaves no room for any relative path. \
             `write_absolute_path` copies the root into that buffer unconditionally, \
             so a root this long panics the library rather than merely truncating \
             (UF-040 / #296).",
            base.display(),
        ));
    }

    let mut stack = vec![(base.to_path_buf(), 0usize)];
    while let Some((dir, rel_len)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let entry_rel_len = check_entry(base, &dir, &name, base_end_idx, rel_len)?;
            // `file_type` reports a symbolic link as such, so links are never
            // descended into: no `metadata` call and no loop to detect.
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push((entry.path(), entry_rel_len));
            }
        }
    }
    Ok(())
}

/// A scanned picker over `base_path`, with both hardenings applied.
fn scanned_picker(base_path: &str) -> Result<FilePicker, ToolError> {
    reject_hostile_tree(Path::new(base_path)).map_err(ToolError::InvalidParams)?;
    let mut picker = FilePicker::new(FilePickerOptions {
        base_path: base_path.to_owned(),
        mode: FFFMode::Ai,
        watch: false,
        cache_budget: Some(no_mmap_budget()),
        // Stated rather than inherited from the upstream default, so the walk
        // above and fff-search agree on which entries are indexed.
        follow_symlinks: false,
        ..FilePickerOptions::default()
    })
    .map_err(|e| ToolError::Internal(format!("FilePicker init failed: {e}")))?;
    picker
        .collect_files()
        .map_err(|e| ToolError::Internal(format!("File scan failed: {e}")))?;
    Ok(picker)
}

fn no_files(base_path: &str) -> ToolOutput {
    ToolOutput::success(vec![Content::text(format!(
        "No files found under '{base_path}'"
    ))])
}

/// The file offset a `next_cursor` token encodes, or 0.
fn decode_cursor(cursor: Option<&str>) -> usize {
    cursor
        .and_then(|c| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(c)
                .ok()
        })
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0)
}

fn grep_options(file_offset: usize, page_limit: usize) -> GrepSearchOptions {
    GrepSearchOptions {
        max_file_size: MAX_GREP_FILE_SIZE,
        max_matches_per_file: 200,
        smart_case: true,
        file_offset,
        page_limit,
        mode: GrepMode::PlainText,
        time_budget_ms: 0,
        before_context: 0,
        after_context: 0,
        classify_definitions: false,
        ..GrepSearchOptions::default()
    }
}

/// Matches as `file:line:text` (or unique paths) plus a `next_cursor` line.
fn grep_contents(
    picker: &FilePicker,
    result: &fff_search::GrepResult<'_>,
    max_results: usize,
    files_only: bool,
    header: String,
) -> Vec<Content> {
    let mut contents = vec![Content::text(header)];
    if files_only {
        let mut seen = HashSet::new();
        for m in &result.matches {
            if let Some(file) = result.files.get(m.file_index) {
                let relative_path = file.relative_path(picker);
                if seen.insert(relative_path.clone()) {
                    contents.push(Content::text(relative_path));
                }
            }
        }
    } else {
        for m in result.matches.iter().take(max_results) {
            if let Some(file) = result.files.get(m.file_index) {
                contents.push(Content::text(format!(
                    "{}:{}:{}",
                    file.relative_path(picker),
                    m.line_number,
                    m.line_content.trim_end()
                )));
            }
        }
    }
    if result.next_file_offset > 0 {
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(result.next_file_offset.to_string());
        contents.push(Content::text(format!("next_cursor: {token}")));
    }
    contents
}

async fn find_files(args: Value, ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let query = args.required_str("query")?;
    let base_path = args.opt_str("path").unwrap_or_else(|| ".".to_owned());
    let max_results = args.opt_usize("limit").unwrap_or(20);

    let picker = scanned_picker(&base_path)?;
    if picker.get_files().is_empty() {
        return Ok(no_files(&base_path));
    }
    let fff_query = QueryParser::default().parse(&query);
    let result = picker.fuzzy_search(
        &fff_query,
        None,
        FuzzySearchOptions {
            max_threads: 0,
            pagination: PaginationArgs {
                offset: 0,
                // Over-fetch so knowledge-graph re-ranking has material to work
                // with. Saturating: a negative `limit` arrives as a huge usize
                // (the server's `as usize` reading), and `* 4` would overflow.
                limit: max_results.saturating_mul(4),
            },
            ..Default::default()
        },
    );

    // Add each path's knowledge-graph concept score to its fuzzy score.
    let mut scored: Vec<(i32, String)> = result
        .items
        .iter()
        .zip(result.scores.iter())
        .map(|(file, score)| {
            let relative_path = file.relative_path(&picker);
            let kg_boost = ctx
                .kg_scorer()
                .map_or(0, |scorer| scorer.score_path(&relative_path));
            (score.total + kg_boost, relative_path)
        })
        .collect();
    scored.sort_by_key(|entry| std::cmp::Reverse(entry.0));

    let mut contents = vec![Content::text(format!(
        "Found {} files matching '{}' (searched {} files under '{}')",
        result.total_matched.min(max_results),
        query,
        result.total_files,
        base_path
    ))];
    contents.extend(
        scored
            .into_iter()
            .take(max_results)
            .map(|(score, path)| Content::text(format!("{score:>5}  {path}"))),
    );
    Ok(ToolOutput::success(contents))
}

async fn grep(args: Value, _ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let query = args.required_str("query")?;
    let base_path = args.opt_str("path").unwrap_or_else(|| ".".to_owned());
    let max_results = args.opt_usize("limit").unwrap_or(50);
    let files_only = args.opt_str("output_mode").as_deref() == Some("files");
    let file_offset = decode_cursor(args.opt_str("cursor").as_deref());

    let picker = scanned_picker(&base_path)?;
    if picker.get_files().is_empty() {
        return Ok(no_files(&base_path));
    }
    let result = picker.grep(
        &parse_grep_query(&query),
        &grep_options(file_offset, max_results),
    );
    let header = format!(
        "Found {} matches across {} files (searched {} files under '{}')",
        result.matches.len(),
        result.files_with_matches,
        result.total_files_searched,
        base_path
    );
    Ok(ToolOutput::success(grep_contents(
        &picker,
        &result,
        max_results,
        files_only,
        header,
    )))
}

async fn multi_grep(args: Value, _ctx: &ToolContext) -> ToolResult {
    let args = Args::new(args);
    let patterns: Vec<String> = args
        .get("patterns")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if patterns.is_empty() {
        return Err(ToolError::InvalidParams(
            "Missing or empty 'patterns' parameter".to_owned(),
        ));
    }
    let base_path = args.opt_str("path").unwrap_or_else(|| ".".to_owned());
    let constraints = args.opt_str("constraints");
    let max_results = args.opt_usize("limit").unwrap_or(50);
    let files_only = args.opt_str("output_mode").as_deref() == Some("files");
    let file_offset = decode_cursor(args.opt_str("cursor").as_deref());

    let picker = scanned_picker(&base_path)?;
    if picker.get_files().is_empty() {
        return Ok(no_files(&base_path));
    }
    let pattern_refs: Vec<&str> = patterns.iter().map(String::as_str).collect();
    let parsed =
        QueryParser::new(fff_search::AiGrepConfig).parse(constraints.as_deref().unwrap_or(""));
    let result = picker.multi_grep(
        &pattern_refs,
        parsed.constraints.as_slice(),
        &grep_options(file_offset, max_results),
    );
    let header = format!(
        "Found {} matches across {} files for patterns {:?} (searched {} files under '{}')",
        result.matches.len(),
        result.files_with_matches,
        patterns,
        result.total_files_searched,
        base_path
    );
    Ok(ToolOutput::success(grep_contents(
        &picker,
        &result,
        max_results,
        files_only,
        header,
    )))
}

pub(crate) fn find_files_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "terraphim_find_files",
            "Find Files (KG-boosted)",
            "Fuzzy file search using fff-search with optional knowledge-graph path scoring. Results are ranked by fuzzy match score plus KG concept boost.",
            json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Fuzzy search string"
                    },
                    "path": {
                        "type": "string",
                        "description": "Directory to search (defaults to current directory)"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of results (default 20)"
                    }
                },
                "required": ["query"]
            }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::FS_READ,
        ),
        find_files
    )
}

pub(crate) fn grep_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "terraphim_grep",
            "Grep (KG-ordered, paginated)",
            "Search file contents with ripgrep-style matching. Files are searched in KG path-score order so conceptually relevant files appear first. Supports cursor-based pagination for large result sets.",
            json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search pattern (plain text)"
                    },
                    "path": {
                        "type": "string",
                        "description": "Directory to search (defaults to current directory)"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of matches to return (default 50)"
                    },
                    "output_mode": {
                        "type": "string",
                        "enum": ["content", "files"],
                        "description": "Return 'content' (file:line:text, default) or 'files' (unique file paths only)"
                    },
                    "cursor": {
                        "type": "string",
                        "description": "Pagination cursor from a previous result's next_cursor field"
                    }
                },
                "required": ["query"]
            }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::FS_READ,
        ),
        grep
    )
}

pub(crate) fn multi_grep_tool() -> BuiltinTool {
    builtin!(
        ToolSpec::new(
            "terraphim_multi_grep",
            "Multi-Grep (OR patterns, KG-ordered, paginated)",
            "Search file contents for lines matching ANY of multiple patterns (OR logic) using Aho-Corasick. Faster than running separate grep calls. Files are KG path-score ordered. Supports cursor pagination.",
            json!({
                "type": "object",
                "properties": {
                    "patterns": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Patterns to match (OR logic). Include all naming conventions: snake_case, PascalCase, camelCase."
                    },
                    "path": {
                        "type": "string",
                        "description": "Directory to search (defaults to current directory)"
                    },
                    "constraints": {
                        "type": "string",
                        "description": "File constraints (e.g. '*.rs !test/')"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of matches to return (default 50)"
                    },
                    "output_mode": {
                        "type": "string",
                        "enum": ["content", "files"],
                        "description": "Return 'content' (file:line:text, default) or 'files' (unique file paths only)"
                    },
                    "cursor": {
                        "type": "string",
                        "description": "Pagination cursor from a previous result's next_cursor field"
                    }
                },
                "required": ["patterns"]
            }),
            ToolAnnotations::READ_ONLY_OPEN,
            capability::FS_READ,
        ),
        multi_grep
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_counts_a_separator_only_when_missing() {
        assert_eq!(base_prefix_len(Path::new("/tmp")), 5);
        assert_eq!(base_prefix_len(Path::new("/tmp/")), 5);
    }

    #[test]
    fn entry_reaching_the_buffer_is_refused() {
        let base = Path::new("/r");
        let base_end_idx = base_prefix_len(base);
        let fits = "a".repeat(PATH_BUF_SIZE - base_end_idx - 1);
        assert!(check_entry(base, base, OsStr::new(&fits), base_end_idx, 0).is_ok());
        let reaches = "a".repeat(PATH_BUF_SIZE - base_end_idx);
        let err = check_entry(base, base, OsStr::new(&reaches), base_end_idx, 0).unwrap_err();
        assert!(err.contains("path buffer"), "{err}");
    }

    #[test]
    fn nested_relative_length_counts_the_separator() {
        let base = Path::new("/r");
        assert_eq!(check_entry(base, base, OsStr::new("abc"), 3, 4), Ok(8));
        assert_eq!(check_entry(base, base, OsStr::new("abc"), 3, 0), Ok(3));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_entry_name_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let base = Path::new("/r");
        let err = check_entry(base, base, OsStr::from_bytes(b"bad\xff"), 3, 0).unwrap_err();
        assert!(err.contains("not valid UTF-8"), "{err}");
    }

    #[test]
    fn cursor_round_trips_and_garbage_starts_at_zero() {
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("17");
        assert_eq!(decode_cursor(Some(&token)), 17);
        assert_eq!(decode_cursor(Some("!!not base64!!")), 0);
        assert_eq!(decode_cursor(None), 0);
    }
}
