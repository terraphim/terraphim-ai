//! The opt-in Acora mode: diagnostics from the real Acora compiler.
//!
//! Off unless the `acora.enabled` setting is on (see [`crate::settings`]).
//! The server never re-implements an Acora rule. For a `.acora` document, or
//! a Markdown document that belongs to an Acora module, it runs
//!
//! ```text
//! <acora.command> check <entry.acora> --json
//! ```
//!
//! and turns the one JSON object the compiler prints on failure into one LSP
//! diagnostic with source `acora`. This module holds the parts that do not
//! need the server: finding the module a file belongs to ([`ModuleIndex`]),
//! running the compiler within bounds ([`run_check`]), converting its
//! diagnostic ([`diagnostic`]) and remembering the last result of every
//! entry ([`AcoraStore`]). The server decides when to check and publishes.
//!
//! # Module membership
//!
//! The compiler is given an entry, a `.acora` file, and reads the other
//! files of the module itself. A `.acora` document is its own entry. A
//! Markdown document belongs to an entry when the entry sits in the
//! document's directory or one of the [`MAX_ANCESTORS`] directories above
//! it and either
//!
//! - a `role`, `checklist`, `policy` or `tools` declaration of the entry
//!   names it in `from "..."` (a `role` names a directory: every file below
//!   it belongs), or
//! - it is the `commands.md` beside the entry, which the compiler reads
//!   without a declaration.
//!
//! Declarations are read line by line, outside `//` comments; a declaration
//! split over several lines is not seen. Paths are compared as written
//! (lexically normalised), so a file reached through a symbolic link is not
//! recognised. A document can belong to several entries (two programs
//! sharing a policy file); each is checked, up to
//! [`MAX_ENTRIES_PER_DOCUMENT`].
//!
//! # Bounds
//!
//! No shell is involved: the command is an argv. One run is bounded by the
//! `acora.timeoutMs` deadline and by [`MAX_OUTPUT_BYTES`] of standard
//! output; the process is killed when either is exceeded. Discovery reads at
//! most [`MAX_ENTRIES_PER_DIRECTORY`] entries of at most
//! [`MAX_ENTRY_BYTES`] per directory, and re-reads an entry only when its
//! modification time or length changed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use terraphim_lsp_core::{LineIndex, LinePosition};
use tokio::io::{AsyncRead, AsyncReadExt};
use tower_lsp::lsp_types::{
    CodeDescription, Diagnostic, DiagnosticSeverity, NumberOrString, Range, Url,
};

use crate::convert;

/// Source name of every diagnostic of the Acora mode.
pub const SOURCE: &str = "acora";

/// The most standard output one compiler run may produce. A diagnostic is a
/// few hundred bytes; anything near this size is not one.
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// How much of the compiler's standard error is kept for a failure message.
/// The rest is read and dropped, so the compiler never blocks on a full pipe.
const STDERR_KEPT_BYTES: usize = 4 * 1024;

/// How long the server waits after a change before checking, so a burst of
/// changes costs one compiler run.
pub const DEBOUNCE: Duration = Duration::from_millis(300);

/// How many directories above a Markdown document's own directory are
/// searched for entries.
pub const MAX_ANCESTORS: usize = 4;

/// How many `.acora` files of one directory are read (in name order).
pub const MAX_ENTRIES_PER_DIRECTORY: usize = 32;

/// The largest `.acora` file read while looking for declarations.
pub const MAX_ENTRY_BYTES: u64 = 1024 * 1024;

/// How many entries are checked for one document.
pub const MAX_ENTRIES_PER_DOCUMENT: usize = 8;

/// Diagnostic code: the compiler could not be started.
pub const CODE_UNAVAILABLE: &str = "acora-compiler-unavailable";
/// Diagnostic code: the compiler did not finish within the deadline.
pub const CODE_TIMEOUT: &str = "acora-timeout";
/// Diagnostic code: the compiler printed more than [`MAX_OUTPUT_BYTES`].
pub const CODE_OUTPUT_TOO_LARGE: &str = "acora-output-too-large";
/// Diagnostic code: the compiler failed without a diagnostic that can be read.
pub const CODE_CHECK_FAILED: &str = "acora-check-failed";

// ------------------------------------------------------------ compiler --

/// The JSON object `acorac check --json` prints on failure.
///
/// `col`, `end_col` and `end_line` are optional; when they are absent the
/// diagnostic covers the whole line.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct CompilerDiagnostic {
    /// The rule identifier, such as `C-56`, when the message has one.
    pub rule_id: Option<String>,
    /// The file the diagnostic is in; absent for a module-level failure.
    pub file: Option<String>,
    /// One-based line.
    pub line: Option<u32>,
    /// Zero-based column, counted in UTF-16 code units.
    pub col: Option<u32>,
    /// One-based line of the end; the start line when absent.
    pub end_line: Option<u32>,
    /// Zero-based column just past the end, in UTF-16 code units.
    pub end_col: Option<u32>,
    /// What is wrong.
    pub message: String,
    /// How to put it right; may be empty.
    pub hint: Option<String>,
    /// The document that explains the rule, relative to the Acora repository.
    pub doc: Option<String>,
}

/// Why a check produced neither a pass nor a diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The compiler could not be started (not found, not executable, or no
    /// command configured).
    Unavailable {
        /// The command as configured.
        command: String,
        /// The operating system's reason.
        error: String,
    },
    /// The compiler was killed at the deadline.
    Timeout {
        /// The deadline it exceeded.
        deadline: Duration,
    },
    /// The compiler was killed after printing more than the output cap.
    OutputTooLarge {
        /// The cap in bytes.
        limit: usize,
    },
    /// The compiler exited with a failure and printed no diagnostic that
    /// can be read.
    Unparseable {
        /// The exit status.
        status: String,
        /// The first line of what it wrote to standard error, if anything.
        detail: String,
    },
}

impl Failure {
    /// The diagnostic code of this condition.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable { .. } => CODE_UNAVAILABLE,
            Self::Timeout { .. } => CODE_TIMEOUT,
            Self::OutputTooLarge { .. } => CODE_OUTPUT_TOO_LARGE,
            Self::Unparseable { .. } => CODE_CHECK_FAILED,
        }
    }

    /// The message shown to the user. It always says the module was not
    /// checked, so the condition cannot be read as a pass.
    pub fn message(&self) -> String {
        let reason = match self {
            Self::Unavailable { command, error } if command.is_empty() => {
                format!("no compiler command is configured ({error})")
            }
            Self::Unavailable { command, error } => {
                format!("the compiler `{command}` could not be started: {error}")
            }
            Self::Timeout { deadline } => format!(
                "the compiler did not finish within {} ms and was stopped",
                deadline.as_millis()
            ),
            Self::OutputTooLarge { limit } => {
                format!("the compiler printed more than {limit} bytes and was stopped")
            }
            Self::Unparseable { status, detail } if detail.is_empty() => {
                format!("the compiler failed ({status}) without a diagnostic")
            }
            Self::Unparseable { status, detail } => {
                format!("the compiler failed ({status}) without a diagnostic: {detail}")
            }
        };
        format!("Acora: this module was not checked; {reason}. Set `acora.command` if it is wrong.")
    }
}

/// The result of one compiler run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// The compiler exited with success.
    Pass,
    /// The compiler reported a diagnostic.
    Reported(CompilerDiagnostic),
    /// The module was not checked.
    Failed(Failure),
}

struct Overflow;

/// Read `reader` to its end, refusing more than `cap` bytes.
async fn read_capped<R: AsyncRead + Unpin>(
    reader: Option<R>,
    cap: usize,
) -> Result<Vec<u8>, Overflow> {
    let Some(mut reader) = reader else {
        return Ok(Vec::new());
    };
    let mut output = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => return Ok(output),
            Ok(read) if output.len() + read > cap => return Err(Overflow),
            Ok(read) => output.extend_from_slice(&buffer[..read]),
        }
    }
}

/// Read `reader` to its end, keeping only its first `keep` bytes.
async fn read_keeping<R: AsyncRead + Unpin>(
    reader: Option<R>,
    keep: usize,
) -> Result<Vec<u8>, Overflow> {
    let Some(mut reader) = reader else {
        return Ok(Vec::new());
    };
    let mut kept = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => return Ok(kept),
            Ok(read) => {
                let room = keep.saturating_sub(kept.len()).min(read);
                kept.extend_from_slice(&buffer[..room]);
            }
        }
    }
}

/// The diagnostic in the compiler's standard output, if it is one: a JSON
/// object with a non-empty `message`.
pub fn parse_diagnostic(stdout: &[u8]) -> Option<CompilerDiagnostic> {
    serde_json::from_slice::<CompilerDiagnostic>(stdout)
        .ok()
        .filter(|diagnostic| !diagnostic.message.trim().is_empty())
}

/// Run `<argv> check <entry> --json` in the entry's directory, with no
/// shell, and classify the result.
///
/// The exit status decides: success is a pass whatever was printed (with
/// `--json` the compiler prints a summary object on success, and warnings
/// on standard error). A failure is a diagnostic only if standard output is
/// one; otherwise it is reported as a [`Failure`], as are a compiler that
/// cannot be started, a run longer than `deadline` and more than `cap`
/// bytes of standard output. The process is killed in the last two cases.
pub async fn run_check(
    argv: &[String],
    entry: &Path,
    deadline: Duration,
    cap: usize,
) -> CheckOutcome {
    let Some((program, arguments)) = argv.split_first() else {
        return CheckOutcome::Failed(Failure::Unavailable {
            command: String::new(),
            error: "`acora.command` is empty".to_string(),
        });
    };
    let mut command = tokio::process::Command::new(program);
    command
        .args(arguments)
        .arg("check")
        .arg(entry)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(directory) = entry.parent().filter(|directory| directory.is_dir()) {
        command.current_dir(directory);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return CheckOutcome::Failed(Failure::Unavailable {
                command: argv.join(" "),
                error: error.to_string(),
            });
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let finished = tokio::time::timeout(deadline, async {
        let (stdout, stderr) = tokio::try_join!(
            read_capped(stdout, cap),
            read_keeping(stderr, STDERR_KEPT_BYTES)
        )?;
        Ok::<_, Overflow>((stdout, stderr, child.wait().await))
    })
    .await;
    let (stdout, stderr, status) = match finished {
        Err(_) => {
            let _ = child.kill().await;
            return CheckOutcome::Failed(Failure::Timeout { deadline });
        }
        Ok(Err(Overflow)) => {
            let _ = child.kill().await;
            return CheckOutcome::Failed(Failure::OutputTooLarge { limit: cap });
        }
        Ok(Ok(finished)) => finished,
    };
    let status = match status {
        Ok(status) if status.success() => return CheckOutcome::Pass,
        Ok(status) => status.to_string(),
        Err(error) => format!("wait failed: {error}"),
    };
    match parse_diagnostic(&stdout) {
        Some(diagnostic) => CheckOutcome::Reported(diagnostic),
        None => CheckOutcome::Failed(Failure::Unparseable {
            status,
            detail: last_line(&stderr),
        }),
    }
}

/// The last non-blank line of `stderr`, shortened: for a crashed compiler
/// that is the error itself rather than the start of a traceback.
fn last_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim();
    line.chars().take(200).collect()
}

// ---------------------------------------------------------- conversion --

/// The file a compiler diagnostic is in: `file` as given when absolute,
/// relative to the entry's directory otherwise, and the entry itself when
/// the compiler named none.
pub fn target_path(diagnostic: &CompilerDiagnostic, entry: &Path) -> PathBuf {
    match diagnostic.file.as_deref().filter(|file| !file.is_empty()) {
        None => entry.to_path_buf(),
        Some(file) => {
            let file = Path::new(file);
            if file.is_absolute() {
                normalise(file)
            } else {
                normalise(&entry.parent().unwrap_or(Path::new("")).join(file))
            }
        }
    }
}

/// The byte range of line `line` (zero-based) of the indexed text, without
/// its line ending. Past the last line both ends clamp to the end of the text.
fn line_bytes(index: &LineIndex<'_>, line: u32) -> (usize, usize) {
    let start = index.byte_offset(LinePosition { line, character: 0 });
    let end = index.byte_offset(LinePosition {
        line,
        character: u32::MAX,
    });
    (start, end.max(start))
}

/// The byte offset of the zero-based column `column`, counted in UTF-16
/// code units, on line `line` (zero-based); past the end of the line it is
/// the end of the line. The one place the compiler's column convention is
/// read.
fn column_byte(index: &LineIndex<'_>, line: u32, column: u32) -> usize {
    index.byte_offset(LinePosition {
        line,
        character: column,
    })
}

/// The LSP range of a compiler diagnostic in `text`, in UTF-16 code units
/// (through the core's [`LineIndex`]).
///
/// Without `col` it is the whole line, without the line ending. With `col`
/// it starts there and ends at `end_col` (on `end_line`, else the same
/// line), or at the end of the line when `end_col` is absent. Lines are
/// one-based; columns are zero-based UTF-16 code units and `end_col` is
/// exclusive, so they are LSP characters as they stand. A range that would
/// end before it starts falls back to the whole line. A missing line is the
/// first line.
pub fn range(diagnostic: &CompilerDiagnostic, text: &str) -> Range {
    let index = LineIndex::new(text);
    let line = diagnostic.line.unwrap_or(1).saturating_sub(1);
    let whole = line_bytes(&index, line);
    let Some(column) = diagnostic.col else {
        return convert::byte_range(&index, whole.0, whole.1);
    };
    let start = column_byte(&index, line, column);
    let end = match diagnostic.end_col {
        Some(end_column) => {
            let end_line = diagnostic
                .end_line
                .map_or(line, |end| end.saturating_sub(1));
            column_byte(&index, end_line, end_column)
        }
        None => whole.1,
    };
    if end < start {
        return convert::byte_range(&index, whole.0, whole.1);
    }
    convert::byte_range(&index, start, end)
}

/// The LSP diagnostic for a compiler diagnostic in the file whose text is
/// `text`: source `acora`, severity Error, code = `rule_id`, message plus
/// the hint when there is one. `doc` is the resolved link of the compiler's
/// `doc` (see [`resolve_doc`]); it is attached as the code's description,
/// so only a diagnostic with a rule identifier carries it.
pub fn diagnostic(diagnostic: &CompilerDiagnostic, text: &str, doc: Option<Url>) -> Diagnostic {
    let code = diagnostic
        .rule_id
        .as_deref()
        .filter(|rule| !rule.is_empty())
        .map(|rule| NumberOrString::String(rule.to_string()));
    let hint = diagnostic.hint.as_deref().unwrap_or_default().trim();
    let message = if hint.is_empty() {
        diagnostic.message.clone()
    } else {
        format!("{}\nhint: {hint}", diagnostic.message)
    };
    Diagnostic {
        range: range(diagnostic, text),
        severity: Some(DiagnosticSeverity::ERROR),
        code_description: code.as_ref().and(doc).map(|href| CodeDescription { href }),
        code,
        source: Some(SOURCE.to_string()),
        message,
        related_information: None,
        tags: None,
        data: None,
    }
}

/// The diagnostic for a module that was not checked: the first line of the
/// entry (`text`), severity Error, the condition's own code.
pub fn failure_diagnostic(failure: &Failure, text: &str) -> Diagnostic {
    let index = LineIndex::new(text);
    let (start, end) = line_bytes(&index, 0);
    Diagnostic {
        range: convert::byte_range(&index, start, end),
        severity: Some(DiagnosticSeverity::ERROR),
        code: Some(NumberOrString::String(failure.code().to_string())),
        code_description: None,
        source: Some(SOURCE.to_string()),
        message: failure.message(),
        related_information: None,
        tags: None,
        data: None,
    }
}

/// The link for the compiler's `doc`, when it names a file in the
/// workspace.
///
/// `doc` is relative to the Acora repository, which the module usually sits
/// inside, so it is looked up from the entry's directory upwards, never
/// leaving the workspace folder that contains the entry. An absolute `doc`
/// must itself be a file inside a workspace folder. Anything else (no
/// workspace folder, a path with `..`, a file that does not exist) gives no
/// link.
pub fn resolve_doc(doc: Option<&str>, entry: &Path, workspace: &[PathBuf]) -> Option<Url> {
    let doc = Path::new(doc.filter(|doc| !doc.trim().is_empty())?);
    if doc
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return None;
    }
    if doc.is_absolute() {
        let inside = workspace.iter().any(|root| doc.starts_with(root));
        return (inside && doc.is_file())
            .then(|| Url::from_file_path(doc).ok())
            .flatten();
    }
    let directory = entry.parent()?;
    let root = workspace
        .iter()
        .filter(|root| directory.starts_with(root))
        .max_by_key(|root| root.components().count())?;
    directory
        .ancestors()
        .take_while(|ancestor| ancestor.starts_with(root))
        .map(|ancestor| ancestor.join(doc))
        .find(|candidate| candidate.is_file())
        .and_then(|found| Url::from_file_path(found).ok())
}

// ----------------------------------------------------------- discovery --

/// `path` without `.` components and with `..` resolved lexically.
pub fn normalise(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normal.pop() {
                    normal.push(part);
                }
            }
            other => normal.push(other),
        }
    }
    normal
}

fn has_extension(path: &Path, wanted: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| wanted.iter().any(|w| extension.eq_ignore_ascii_case(w)))
}

/// Whether `path` is an Acora program.
pub fn is_entry(path: &Path) -> bool {
    has_extension(path, &["acora"])
}

/// The language identifier editors give an Acora program.
pub const LANGUAGE_ID: &str = "acora";

/// Whether a document is an Acora program rather than prose: it was opened
/// with the language identifier [`LANGUAGE_ID`], or it is named as an entry
/// ([`is_entry`], what the mode itself checks as a program). Pass an empty
/// `language_id` for a document that is not open.
///
/// The Markdown files of an Acora module are prose and are not programs,
/// although the mode checks them.
pub fn is_program(language_id: &str, uri: &Url) -> bool {
    language_id == LANGUAGE_ID
        || is_entry(
            &uri.to_file_path()
                .unwrap_or_else(|()| PathBuf::from(uri.path())),
        )
}

fn is_markdown(path: &Path) -> bool {
    has_extension(path, &["md", "markdown"])
}

/// `line` without a trailing `//` comment (a `//` inside a string is kept).
fn without_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut previous = '\0';
    for (byte, character) in line.char_indices() {
        match character {
            '"' if previous != '\\' => in_string = !in_string,
            '/' if !in_string && previous == '/' => return &line[..byte - 1],
            _ => {}
        }
        previous = character;
    }
    line
}

/// The paths named by the `role`, `checklist`, `policy` and `tools`
/// declarations of an Acora source, as written.
pub fn declared_sources(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let line = without_comment(line).trim();
            let mut words = line.split_whitespace();
            let keyword = words.next()?;
            if !matches!(keyword, "role" | "checklist" | "policy" | "tools") {
                return None;
            }
            words.next()?;
            if words.next()? != "from" {
                return None;
            }
            let (_, rest) = line.split_once(" from")?;
            let (_, quoted) = rest.split_once('"')?;
            let (path, _) = quoted.split_once('"')?;
            (!path.is_empty()).then(|| path.to_string())
        })
        .collect()
}

#[derive(Debug, Clone)]
struct ScannedEntry {
    modified: Option<SystemTime>,
    length: u64,
    /// The declared paths, joined to the entry's directory and normalised.
    sources: Vec<PathBuf>,
}

/// Finds the entries a document belongs to, remembering the declarations
/// of every `.acora` file it has read until that file changes.
#[derive(Debug, Default)]
pub struct ModuleIndex {
    scanned: Mutex<HashMap<PathBuf, ScannedEntry>>,
}

impl ModuleIndex {
    /// An empty index.
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget what was read from `entry`, so the next lookup reads it again
    /// even if its modification time and length are unchanged.
    pub fn forget(&self, entry: &Path) {
        self.scanned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(entry);
    }

    /// The entries `document` (an absolute path) belongs to, sorted: the
    /// document itself when it is a `.acora` file, the entries naming it
    /// when it is Markdown (see the module documentation), nothing
    /// otherwise. Reads the file system; call it off the async threads.
    pub fn entries_for(&self, document: &Path) -> Vec<PathBuf> {
        let document = normalise(document);
        if is_entry(&document) {
            return vec![document];
        }
        if !is_markdown(&document) {
            return Vec::new();
        }
        let mut entries = Vec::new();
        // The document's own directory, then `MAX_ANCESTORS` above it.
        for directory in document.ancestors().skip(1).take(MAX_ANCESTORS + 1) {
            for (entry, sources) in self.scan(directory) {
                let beside = document.parent() == Some(directory)
                    && document
                        .file_name()
                        .is_some_and(|name| name == "commands.md");
                if beside || sources.iter().any(|source| document.starts_with(source)) {
                    entries.push(entry);
                }
            }
        }
        entries.sort();
        entries.dedup();
        entries.truncate(MAX_ENTRIES_PER_DOCUMENT);
        entries
    }

    /// The `.acora` files of `directory` with the paths they declare.
    fn scan(&self, directory: &Path) -> Vec<(PathBuf, Vec<PathBuf>)> {
        let Ok(listing) = std::fs::read_dir(directory) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = listing
            .filter_map(|item| item.ok().map(|item| item.path()))
            .filter(|path| is_entry(path))
            .collect();
        paths.sort();
        paths.truncate(MAX_ENTRIES_PER_DIRECTORY);
        let mut found = Vec::new();
        for path in paths {
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            if !metadata.is_file() || metadata.len() > MAX_ENTRY_BYTES {
                continue;
            }
            let modified = metadata.modified().ok();
            let cached = self
                .scanned
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&path)
                .filter(|entry| entry.modified == modified && entry.length == metadata.len())
                .map(|entry| entry.sources.clone());
            let sources = match cached {
                Some(sources) => sources,
                None => {
                    let Ok(source) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    let sources: Vec<PathBuf> = declared_sources(&source)
                        .iter()
                        .map(|declared| normalise(&directory.join(declared)))
                        .collect();
                    self.scanned
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(
                            path.clone(),
                            ScannedEntry {
                                modified,
                                length: metadata.len(),
                                sources: sources.clone(),
                            },
                        );
                    sources
                }
            };
            found.push((path, sources));
        }
        found
    }
}

// --------------------------------------------------------------- store --

/// One diagnostic of a check and the document it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct Published {
    /// The document the diagnostic is published against.
    pub uri: Url,
    /// The diagnostic.
    pub diagnostic: Diagnostic,
}

#[derive(Debug, Default)]
struct EntryState {
    /// The token of the check of this entry started last; only that check
    /// installs its result.
    started: u64,
    /// The token of the last change event, so a debounced check runs only
    /// for the last change of a burst.
    changes: u64,
    /// The result of the last installed check.
    published: Vec<Published>,
    /// The code of the failure the last installed check ended with.
    failure: Option<&'static str>,
}

#[derive(Debug, Default)]
struct Inner {
    /// The source of every token, so one handed out before an entry was
    /// dropped and tracked again never matches a later one.
    clock: u64,
    entries: BTreeMap<PathBuf, EntryState>,
    /// Every open document that belongs to a module, with its entries.
    documents: HashMap<Url, Vec<PathBuf>>,
    /// The other documents whose Acora diagnostics the last pull of a
    /// document reported with it, so the next pull can clear them.
    related: HashMap<Url, HashSet<Url>>,
}

impl Inner {
    /// Drop the entries no open document belongs to; the documents their
    /// results were published against.
    fn drop_unused(&mut self) -> Vec<Url> {
        let used: HashSet<&PathBuf> = self.documents.values().flatten().collect();
        let unused: Vec<PathBuf> = self
            .entries
            .keys()
            .filter(|entry| !used.contains(entry))
            .cloned()
            .collect();
        let mut affected = Vec::new();
        for entry in unused {
            if let Some(state) = self.entries.remove(&entry) {
                affected.extend(state.published.into_iter().map(|published| published.uri));
            }
        }
        affected
    }

    fn diagnostics_for(&self, uri: &Url) -> Vec<Diagnostic> {
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        for published in self.entries.values().flat_map(|state| &state.published) {
            if &published.uri == uri && !diagnostics.contains(&published.diagnostic) {
                diagnostics.push(published.diagnostic.clone());
            }
        }
        diagnostics
    }
}

/// What installing a check result changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Every document whose Acora diagnostics may have changed: the ones
    /// the previous result and the new one were published against.
    pub affected: Vec<Url>,
    /// Whether the check ended in a failure condition the previous result
    /// did not have, so the user is told once per condition.
    pub announce: bool,
}

/// The last check result of every entry that has an open document, and
/// which open documents belong to which entries.
///
/// Results are kept per entry, not per file: a file's Acora diagnostics are
/// the union over the entries it was reported for, so a result that passes
/// or moves to another file clears exactly what it had published.
#[derive(Debug, Default)]
pub struct AcoraStore {
    inner: Mutex<Inner>,
}

impl AcoraStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record that the open document `uri` belongs to `entries` (none
    /// removes it). Entries left without a document are dropped; returns
    /// the documents their results were published against.
    pub fn attach(&self, uri: &Url, entries: Vec<PathBuf>) -> Vec<Url> {
        let mut inner = self.lock();
        if entries.is_empty() {
            inner.documents.remove(uri);
        } else {
            for entry in &entries {
                inner.entries.entry(entry.clone()).or_default();
            }
            inner.documents.insert(uri.clone(), entries);
        }
        inner.drop_unused()
    }

    /// Forget the closed document `uri`; see [`Self::attach`]. What its
    /// pulls reported for other documents is forgotten too: a client drops
    /// the results of a document it closes.
    pub fn detach(&self, uri: &Url) -> Vec<Url> {
        self.lock().related.remove(uri);
        self.attach(uri, Vec::new())
    }

    /// Forget every result and membership; the documents results were
    /// published against. What earlier pulls reported for other documents
    /// is kept, so the next pull still clears it (see [`Self::related_for`]).
    pub fn clear(&self) -> Vec<Url> {
        let mut inner = self.lock();
        inner.documents.clear();
        inner.drop_unused()
    }

    /// The entries the open document `uri` was last attached to.
    pub fn entries_of(&self, uri: &Url) -> Vec<PathBuf> {
        self.lock().documents.get(uri).cloned().unwrap_or_default()
    }

    /// The open documents that belong to `entry`.
    pub fn documents_of(&self, entry: &Path) -> Vec<Url> {
        self.lock()
            .documents
            .iter()
            .filter(|(_, entries)| entries.iter().any(|candidate| candidate == entry))
            .map(|(uri, _)| uri.clone())
            .collect()
    }

    /// Note a change to a document of `entry`; the token to pass to
    /// [`Self::is_last_change`] after the debounce. `None` when the entry
    /// is not tracked.
    pub fn changed(&self, entry: &Path) -> Option<u64> {
        let mut inner = self.lock();
        inner.clock += 1;
        let token = inner.clock;
        inner.entries.get_mut(entry)?.changes = token;
        Some(token)
    }

    /// Whether no change was noted for `entry` after the one with `token`.
    pub fn is_last_change(&self, entry: &Path, token: u64) -> bool {
        self.lock()
            .entries
            .get(entry)
            .is_some_and(|state| state.changes == token)
    }

    /// Start a check of `entry` for an open or a save; the token to pass
    /// to [`Self::install`]. `None` when the entry is not tracked (no open
    /// document needs it). A debounced check still waiting for this entry is
    /// superseded in the same step, so it cannot start during this check
    /// and have this check's result refused.
    pub fn begin(&self, entry: &Path) -> Option<u64> {
        let mut inner = self.lock();
        inner.clock += 1;
        let token = inner.clock;
        let state = inner.entries.get_mut(entry)?;
        state.changes = token;
        state.started = token;
        Some(token)
    }

    /// Start the debounced check of `entry` for the change with `change`
    /// (from [`Self::changed`]); the token to pass to [`Self::install`].
    /// `None` when another change, or a check for an open or a save, came
    /// after that change: decided and claimed under one lock, so nothing
    /// can come between.
    pub fn begin_debounced(&self, entry: &Path, change: u64) -> Option<u64> {
        let mut inner = self.lock();
        inner.clock += 1;
        let token = inner.clock;
        let state = inner
            .entries
            .get_mut(entry)
            .filter(|state| state.changes == change)?;
        state.started = token;
        Some(token)
    }

    /// Install the result of the check of `entry` started with `token`.
    /// `None`, and nothing changes, when a later check has started or the
    /// entry is no longer tracked: every check reads the files on disk, so
    /// the one started last has the newest view.
    pub fn install(
        &self,
        entry: &Path,
        token: u64,
        published: Vec<Published>,
        failure: Option<&'static str>,
    ) -> Option<Installed> {
        let mut inner = self.lock();
        let state = inner
            .entries
            .get_mut(entry)
            .filter(|state| state.started == token)?;
        let mut affected: Vec<Url> = state
            .published
            .iter()
            .chain(&published)
            .map(|published| published.uri.clone())
            .collect();
        affected.sort();
        affected.dedup();
        let announce = failure.is_some() && failure != state.failure;
        state.published = published;
        state.failure = failure;
        Some(Installed { affected, announce })
    }

    /// The Acora diagnostics of `uri`, over every entry, without repeats
    /// (two entries sharing a file report the same problem in it once).
    pub fn diagnostics_for(&self, uri: &Url) -> Vec<Diagnostic> {
        self.lock().diagnostics_for(uri)
    }

    /// For a pull of the open document `uri`: the Acora diagnostics its
    /// entries have for documents that are not open (which the client
    /// cannot pull), keyed by document. A document reported by the previous
    /// pull of `uri` and clear now is included with no diagnostics, once,
    /// so the client drops what it was given.
    pub fn related_for(
        &self,
        uri: &Url,
        is_open: impl Fn(&Url) -> bool,
    ) -> HashMap<Url, Vec<Diagnostic>> {
        let mut inner = self.lock();
        // No entries when the mode was turned off or the document left its
        // module: what was reported before is then only cleared.
        let entries = inner.documents.get(uri).cloned().unwrap_or_default();
        let mut related: HashMap<Url, Vec<Diagnostic>> = HashMap::new();
        for entry in &entries {
            let targets = inner.entries.get(entry).map(|state| &state.published);
            for published in targets.into_iter().flatten() {
                if &published.uri != uri && !is_open(&published.uri) {
                    related.entry(published.uri.clone()).or_default();
                }
            }
        }
        for (target, diagnostics) in &mut related {
            *diagnostics = inner.diagnostics_for(target);
        }
        let current: HashSet<Url> = related.keys().cloned().collect();
        let previous = if current.is_empty() {
            inner.related.remove(uri)
        } else {
            inner.related.insert(uri.clone(), current)
        };
        for target in previous.unwrap_or_default() {
            if !is_open(&target) {
                related.entry(target).or_default();
            }
        }
        related
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_lsp::lsp_types::Position;

    fn reported(json: &str) -> CompilerDiagnostic {
        parse_diagnostic(json.as_bytes()).expect("a diagnostic")
    }

    #[test]
    fn a_failure_object_parses_and_a_summary_or_noise_does_not() {
        let diagnostic = reported(
            r#"{"rule_id": "C-56", "file": "/m/ops.acora", "line": 8,
                "message": "unknown import", "hint": "import only std", "doc": "docs/15.md"}"#,
        );
        assert_eq!(diagnostic.rule_id.as_deref(), Some("C-56"));
        assert_eq!(diagnostic.line, Some(8));
        assert_eq!(diagnostic.col, None);
        let nulls = reported(
            r#"{"rule_id": null, "file": null, "line": null, "message": "cannot read x",
                "hint": "", "doc": "docs/15.md"}"#,
        );
        assert_eq!((nulls.rule_id, nulls.file, nulls.line), (None, None, None));
        for not_one in [
            "",
            "Traceback (most recent call last):",
            r#"{"ok": true, "verbs": 2}"#,
            r#"{"message": "  "}"#,
            r#"{"message": "x", "line": "eight"}"#,
            r#"["message"]"#,
        ] {
            assert_eq!(parse_diagnostic(not_one.as_bytes()), None, "{not_one}");
        }
    }

    #[test]
    fn without_columns_the_range_is_the_whole_line_in_utf16_units() {
        let text = "first\n  let s = \"é😀\" @;\nlast";
        let diagnostic = reported(r#"{"message": "m", "line": 2}"#);
        // The line is 17 scalar values; the emoji is two UTF-16 units.
        assert_eq!(
            range(&diagnostic, text),
            Range::new(Position::new(1, 0), Position::new(1, 18))
        );
        let no_line = reported(r#"{"message": "m"}"#);
        assert_eq!(
            range(&no_line, text),
            Range::new(Position::new(0, 0), Position::new(0, 5))
        );
        let past_the_end = reported(r#"{"message": "m", "line": 40}"#);
        let end = range(&past_the_end, text);
        assert_eq!(end.start, end.end);
        assert_eq!(end.start, Position::new(2, 4));
    }

    #[test]
    fn reported_columns_are_zero_based_utf16_units_with_an_exclusive_end() {
        let text = "x\né😀 bad token\nnext line";
        // `é` is one UTF-16 unit and the emoji two, so `bad` is units 4..7.
        let span = reported(r#"{"message": "m", "line": 2, "col": 4, "end_col": 7}"#);
        assert_eq!(
            range(&span, text),
            Range::new(Position::new(1, 4), Position::new(1, 7))
        );
        let from_the_start = reported(r#"{"message": "m", "line": 2, "col": 0, "end_col": 1}"#);
        assert_eq!(
            range(&from_the_start, text),
            Range::new(Position::new(1, 0), Position::new(1, 1))
        );
        let to_line_end = reported(r#"{"message": "m", "line": 2, "col": 4}"#);
        assert_eq!(
            range(&to_line_end, text),
            Range::new(Position::new(1, 4), Position::new(1, 13))
        );
        let two_lines =
            reported(r#"{"message": "m", "line": 2, "col": 8, "end_line": 3, "end_col": 4}"#);
        assert_eq!(
            range(&two_lines, text),
            Range::new(Position::new(1, 8), Position::new(2, 4))
        );
        let past_the_line = reported(r#"{"message": "m", "line": 2, "col": 90, "end_col": 99}"#);
        assert_eq!(
            range(&past_the_line, text),
            Range::new(Position::new(1, 13), Position::new(1, 13))
        );
        for backwards in [
            r#"{"message": "m", "line": 2, "col": 7, "end_col": 4}"#,
            r#"{"message": "m", "line": 2, "col": 4, "end_line": 1, "end_col": 1}"#,
        ] {
            assert_eq!(
                range(&reported(backwards), text),
                Range::new(Position::new(1, 0), Position::new(1, 13)),
                "{backwards}"
            );
        }
    }

    #[test]
    fn the_diagnostic_carries_code_hint_and_link() {
        let href = Url::parse("file:///ws/docs/15.md").unwrap();
        let with_rule = reported(
            r#"{"rule_id": "C-56", "line": 1, "message": "unknown import", "hint": "use std"}"#,
        );
        let lsp = diagnostic(&with_rule, "import x;", Some(href.clone()));
        assert_eq!(lsp.source.as_deref(), Some("acora"));
        assert_eq!(lsp.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(lsp.code, Some(NumberOrString::String("C-56".to_string())));
        assert_eq!(lsp.message, "unknown import\nhint: use std");
        assert_eq!(
            lsp.code_description.map(|description| description.href),
            Some(href.clone())
        );

        let without_rule =
            reported(r#"{"rule_id": null, "line": 1, "message": "bad", "hint": ""}"#);
        let lsp = diagnostic(&without_rule, "x", Some(href));
        assert_eq!(lsp.code, None);
        assert_eq!(lsp.code_description, None, "a link describes a code");
        assert_eq!(lsp.message, "bad");
    }

    #[test]
    fn every_failure_has_its_own_code_and_says_nothing_was_checked() {
        let failures = [
            Failure::Unavailable {
                command: "acorac".to_string(),
                error: "No such file or directory".to_string(),
            },
            Failure::Timeout {
                deadline: Duration::from_millis(5000),
            },
            Failure::OutputTooLarge { limit: 10 },
            Failure::Unparseable {
                status: "exit status: 1".to_string(),
                detail: "ValueError: boom".to_string(),
            },
        ];
        let codes: HashSet<&str> = failures.iter().map(Failure::code).collect();
        assert_eq!(codes.len(), failures.len());
        for failure in &failures {
            let lsp = failure_diagnostic(failure, "é😀 first\nsecond");
            assert!(lsp.message.contains("was not checked"), "{}", lsp.message);
            assert_eq!(lsp.severity, Some(DiagnosticSeverity::ERROR));
            assert_eq!(lsp.source.as_deref(), Some("acora"));
            assert_eq!(
                lsp.code,
                Some(NumberOrString::String(failure.code().to_string()))
            );
            assert_eq!(
                lsp.range,
                Range::new(Position::new(0, 0), Position::new(0, 9))
            );
        }
    }

    #[test]
    fn declarations_are_read_outside_comments() {
        let source = r#"
// `policy ops from "commented.md"` is prose.
import std;
role eng from "kg/";
checklist selected from "selected.md";
tools delivery from "tools.md"; // from "trailing.md"
  policy publish from "sub/publish policy.md";
policy from "missing-name.md";
let from = "not-a-declaration.md";
fn policy(x: str) -> i64 { return 0; }
"#;
        assert_eq!(
            declared_sources(source),
            ["kg/", "selected.md", "tools.md", "sub/publish policy.md"]
        );
    }

    #[test]
    fn target_paths_are_absolute_and_default_to_the_entry() {
        let entry = Path::new("/ws/mod/ops.acora");
        let named = |file: &str| CompilerDiagnostic {
            file: Some(file.to_string()),
            ..CompilerDiagnostic::default()
        };
        assert_eq!(target_path(&CompilerDiagnostic::default(), entry), entry);
        assert_eq!(target_path(&named(""), entry), entry);
        assert_eq!(
            target_path(&named("/ws/mod/./kg/../policy.md"), entry),
            Path::new("/ws/mod/policy.md")
        );
        assert_eq!(
            target_path(&named("kg/term.md"), entry),
            Path::new("/ws/mod/kg/term.md")
        );
    }

    fn published(uri: &Url, message: &str) -> Published {
        Published {
            uri: uri.clone(),
            diagnostic: Diagnostic {
                message: message.to_string(),
                source: Some(SOURCE.to_string()),
                ..Diagnostic::default()
            },
        }
    }

    #[test]
    fn only_the_check_started_last_installs_and_results_clear_what_they_published() {
        let store = AcoraStore::new();
        let entry = Path::new("/m/ops.acora");
        let entry_uri = Url::parse("file:///m/ops.acora").unwrap();
        let policy = Url::parse("file:///m/policy.md").unwrap();
        assert_eq!(
            store.begin(entry),
            None,
            "not tracked before a document is attached"
        );
        assert!(
            store
                .attach(&entry_uri, vec![entry.to_path_buf()])
                .is_empty()
        );

        let first = store.begin(entry).unwrap();
        let second = store.begin(entry).unwrap();
        assert_eq!(
            store.install(entry, first, vec![published(&entry_uri, "stale")], None),
            None
        );
        let installed = store
            .install(entry, second, vec![published(&policy, "in policy")], None)
            .unwrap();
        assert_eq!(installed.affected, std::slice::from_ref(&policy));
        assert!(store.diagnostics_for(&entry_uri).is_empty());
        assert_eq!(store.diagnostics_for(&policy).len(), 1);

        // The next result moves to the entry: both documents are affected
        // and the policy file is clear.
        let third = store.begin(entry).unwrap();
        let moved = store
            .install(entry, third, vec![published(&entry_uri, "in entry")], None)
            .unwrap();
        assert_eq!(moved.affected, [entry_uri.clone(), policy.clone()]);
        assert!(store.diagnostics_for(&policy).is_empty());

        // Closing the last document of the entry drops its result.
        assert_eq!(store.detach(&entry_uri), std::slice::from_ref(&entry_uri));
        assert!(store.diagnostics_for(&entry_uri).is_empty());
        assert_eq!(store.begin(entry), None);
    }

    #[test]
    fn a_failure_is_announced_once_per_condition() {
        let store = AcoraStore::new();
        let entry = Path::new("/m/ops.acora");
        let uri = Url::parse("file:///m/ops.acora").unwrap();
        store.attach(&uri, vec![entry.to_path_buf()]);
        let install = |failure| {
            let token = store.begin(entry).unwrap();
            store
                .install(entry, token, Vec::new(), failure)
                .unwrap()
                .announce
        };
        assert!(install(Some(CODE_UNAVAILABLE)));
        assert!(!install(Some(CODE_UNAVAILABLE)), "the same condition again");
        assert!(install(Some(CODE_TIMEOUT)), "another condition");
        assert!(!install(None), "recovery is not a failure");
        assert!(install(Some(CODE_TIMEOUT)), "the condition came back");
    }

    #[test]
    fn two_entries_sharing_a_file_report_it_once_and_clear_independently() {
        let store = AcoraStore::new();
        let (first, second) = (Path::new("/m/a.acora"), Path::new("/m/b.acora"));
        let commands = Url::parse("file:///m/commands.md").unwrap();
        store.attach(&commands, vec![first.to_path_buf(), second.to_path_buf()]);
        assert_eq!(store.documents_of(first), std::slice::from_ref(&commands));
        assert_eq!(store.entries_of(&commands), [first, second]);
        for entry in [first, second] {
            let token = store.begin(entry).unwrap();
            store.install(entry, token, vec![published(&commands, "repeated")], None);
        }
        assert_eq!(store.diagnostics_for(&commands).len(), 1);
        let token = store.begin(first).unwrap();
        store.install(first, token, Vec::new(), None);
        assert_eq!(
            store.diagnostics_for(&commands).len(),
            1,
            "the other entry still reports it"
        );
        let token = store.begin(second).unwrap();
        store.install(second, token, Vec::new(), None);
        assert!(store.diagnostics_for(&commands).is_empty());
    }

    #[test]
    fn a_burst_of_changes_leaves_one_current_token() {
        let store = AcoraStore::new();
        let entry = Path::new("/m/ops.acora");
        assert_eq!(store.changed(entry), None);
        store.attach(
            &Url::parse("file:///m/ops.acora").unwrap(),
            vec![entry.to_path_buf()],
        );
        let first = store.changed(entry).unwrap();
        let second = store.changed(entry).unwrap();
        assert!(!store.is_last_change(entry, first));
        assert!(store.is_last_change(entry, second));
        assert_eq!(store.begin_debounced(entry, first), None);

        // The debounced check of the last change starts, and installs.
        let debounced = store.begin_debounced(entry, second).unwrap();
        assert!(store.install(entry, debounced, Vec::new(), None).is_some());

        // A check for a save supersedes a change still waiting: the
        // debounced check cannot start, so the save's result is installed.
        let waiting = store.changed(entry).unwrap();
        let saved = store.begin(entry).unwrap();
        assert!(!store.is_last_change(entry, waiting));
        assert_eq!(store.begin_debounced(entry, waiting), None);
        assert!(store.install(entry, saved, Vec::new(), None).is_some());
    }

    #[test]
    fn a_pull_reports_closed_documents_and_clears_them_once() {
        let store = AcoraStore::new();
        let entry = Path::new("/m/ops.acora");
        let entry_uri = Url::parse("file:///m/ops.acora").unwrap();
        let policy = Url::parse("file:///m/policy.md").unwrap();
        store.attach(&entry_uri, vec![entry.to_path_buf()]);
        let token = store.begin(entry).unwrap();
        store.install(entry, token, vec![published(&policy, "in policy")], None);

        let closed = |_: &Url| false;
        let related = store.related_for(&entry_uri, closed);
        assert_eq!(related.len(), 1);
        assert_eq!(related[&policy].len(), 1);
        assert!(
            store.related_for(&entry_uri, |_| true).is_empty(),
            "an open document is pulled by the client itself"
        );
        store.related_for(&entry_uri, closed);

        let token = store.begin(entry).unwrap();
        store.install(entry, token, Vec::new(), None);
        let cleared = store.related_for(&entry_uri, closed);
        assert_eq!(cleared.len(), 1);
        assert!(cleared[&policy].is_empty(), "an empty report clears it");
        assert!(
            store.related_for(&entry_uri, closed).is_empty(),
            "and only once"
        );

        // Dropping every result (the mode turned off, another compiler)
        // still clears what a pull reported; closing the document does not,
        // as the client drops a closed document's results itself.
        for close in [false, true] {
            store.attach(&entry_uri, vec![entry.to_path_buf()]);
            let token = store.begin(entry).unwrap();
            store.install(entry, token, vec![published(&policy, "in policy")], None);
            assert_eq!(store.related_for(&entry_uri, closed).len(), 1);
            if close {
                store.detach(&entry_uri);
                assert!(store.related_for(&entry_uri, closed).is_empty());
            } else {
                store.clear();
                let cleared = store.related_for(&entry_uri, closed);
                assert_eq!(cleared.len(), 1);
                assert!(cleared[&policy].is_empty());
                assert!(store.related_for(&entry_uri, closed).is_empty());
            }
        }
    }

    #[test]
    fn membership_follows_declarations_commands_and_role_directories() {
        let root = tempfile::tempdir().unwrap();
        let module = root.path().join("module");
        std::fs::create_dir_all(module.join("kg/deep")).unwrap();
        std::fs::create_dir_all(module.join("notes")).unwrap();
        let write = |name: &str, text: &str| std::fs::write(module.join(name), text).unwrap();
        write(
            "ops.acora",
            "// policy x from \"README.md\";\nrole eng from \"kg\";\npolicy ops from \"policy.md\";\n",
        );
        write("ext.acora", "policy ops from \"policy.md\";\n");
        for name in [
            "policy.md",
            "commands.md",
            "README.md",
            "kg/deep/term.md",
            "notes/commands.md",
            "notes/free.md",
            "data.txt",
        ] {
            write(name, "text\n");
        }
        let index = ModuleIndex::new();
        let ops = module.join("ops.acora");
        let ext = module.join("ext.acora");
        let entries = |name: &str| index.entries_for(&module.join(name));
        assert_eq!(entries("ops.acora"), std::slice::from_ref(&ops));
        assert_eq!(entries("policy.md"), [ext.clone(), ops.clone()]);
        assert_eq!(entries("commands.md"), [ext.clone(), ops.clone()]);
        assert_eq!(entries("kg/deep/term.md"), std::slice::from_ref(&ops));
        for outside in [
            "README.md",
            "notes/commands.md",
            "notes/free.md",
            "data.txt",
        ] {
            assert!(entries(outside).is_empty(), "{outside}");
        }

        // The entry may be four directories above the document's own, and
        // no further.
        std::fs::create_dir_all(module.join("kg/a/b/c/d")).unwrap();
        write("kg/a/b/c/four.md", "text\n");
        write("kg/a/b/c/d/five.md", "text\n");
        assert_eq!(entries("kg/a/b/c/four.md"), std::slice::from_ref(&ops));
        assert!(entries("kg/a/b/c/d/five.md").is_empty());

        // A rewritten entry is read again; here its length changes.
        write(
            "ext.acora",
            "policy ops from \"README.md\";\n// longer now\n",
        );
        assert_eq!(entries("policy.md"), std::slice::from_ref(&ops));
        assert_eq!(entries("README.md"), [ext]);
    }

    #[test]
    fn doc_links_resolve_only_to_files_inside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws");
        let module = workspace.join("proto/examples/policy");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::create_dir_all(workspace.join("docs")).unwrap();
        std::fs::write(workspace.join("docs/15.md"), "rules\n").unwrap();
        std::fs::write(root.path().join("outside.md"), "outside\n").unwrap();
        let entry = module.join("ops.acora");
        let roots = [workspace.clone()];
        let expected = Url::from_file_path(workspace.join("docs/15.md")).unwrap();

        assert_eq!(
            resolve_doc(Some("docs/15.md"), &entry, &roots),
            Some(expected.clone())
        );
        let absolute = workspace.join("docs/15.md");
        assert_eq!(
            resolve_doc(absolute.to_str(), &entry, &roots),
            Some(expected)
        );
        assert_eq!(resolve_doc(Some("docs/missing.md"), &entry, &roots), None);
        assert_eq!(
            resolve_doc(Some("docs/15.md"), &entry, &[]),
            None,
            "no workspace"
        );
        assert_eq!(resolve_doc(Some("../outside.md"), &entry, &roots), None);
        assert_eq!(
            resolve_doc(root.path().join("outside.md").to_str(), &entry, &roots),
            None
        );
        assert_eq!(resolve_doc(Some(""), &entry, &roots), None);
        assert_eq!(resolve_doc(None, &entry, &roots), None);
        // The search stops at the workspace folder that holds the entry.
        assert_eq!(resolve_doc(Some("outside.md"), &entry, &roots), None);
        let narrow = [module.clone()];
        assert_eq!(resolve_doc(Some("docs/15.md"), &entry, &narrow), None);
    }
}
