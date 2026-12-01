//! The opt-in Acora mode, end to end: the real tower-lsp server, the real
//! Acora compiler (`proto/acorac.py` of a terraphim/acora checkout) and real
//! module files copied from that checkout into a temporary workspace. No
//! mocks and no stand-in compiler.
//!
//! The checkout comes from the `ACORA_CHECKOUT` environment variable (the
//! path of a clone of terraphim/acora); `python3` must be on `PATH` and able
//! to import what that checkout's `requirements.txt` requires (`blake3`); a
//! compiler that cannot start its imports fails these tests through the
//! mode's own `acora-check-failed` report rather than passing. Without
//! the variable every test here prints why it is skipped and returns, the
//! pattern this repository uses for tests that need an external tool (see
//! `terraphim_rlm`'s `OPENROUTER_API_KEY` tests). With
//! `ACORA_TESTS_REQUIRED=1` a missing checkout fails the test instead, for
//! runs that must not pass by skipping.
//!
//! The tests hold for a compiler that reports only a line and for one that
//! also reports `col` / `end_col` / `end_line` (terraphim/acora#281).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use tower::{Service, ServiceExt};
use tower_lsp::jsonrpc::Request;
use tower_lsp::lsp_types::*;
use tower_lsp::{LanguageServer, LspService};

use terraphim_lsp::TerraphimLspServer;
use terraphim_lsp::acora::{self, CheckOutcome, Failure};
use terraphim_types::{NormalizedTerm, NormalizedTermValue, Thesaurus};

const RULES_DOC: &str = "docs/15-remediation-contracts.md";

/// The compiler argv, or `None` (after printing why) when no checkout is
/// configured and the run does not require one.
fn compiler(test: &str) -> Option<(PathBuf, Vec<String>)> {
    let checkout = std::env::var_os("ACORA_CHECKOUT").filter(|value| !value.is_empty());
    let required = std::env::var("ACORA_TESTS_REQUIRED").is_ok_and(|value| value == "1");
    let Some(checkout) = checkout else {
        assert!(
            !required,
            "{test}: ACORA_TESTS_REQUIRED=1 but ACORA_CHECKOUT is not set; point it at a \
             checkout of terraphim/acora"
        );
        eprintln!("Skipping {test}: ACORA_CHECKOUT (a checkout of terraphim/acora) is not set");
        return None;
    };
    let checkout = PathBuf::from(checkout);
    let script = checkout.join("proto/acorac.py");
    assert!(
        script.is_file(),
        "{test}: ACORA_CHECKOUT has no proto/acorac.py: {}",
        script.display()
    );
    let argv = vec!["python3".to_string(), script.to_str().unwrap().to_string()];
    Some((checkout, argv))
}

/// A copy of the checkout's `proto/examples/policy` module inside a
/// temporary workspace that also holds the rules document, laid out as in
/// the Acora repository.
struct Module {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    directory: PathBuf,
}

impl Module {
    fn copy_of_policy_example(checkout: &Path) -> Self {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap().join("ws");
        let directory = workspace.join("proto/examples/policy");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::create_dir_all(workspace.join("docs")).unwrap();
        let source = checkout.join("proto/examples/policy");
        for item in std::fs::read_dir(&source).unwrap() {
            let item = item.unwrap();
            if item.file_type().unwrap().is_file() {
                std::fs::copy(item.path(), directory.join(item.file_name())).unwrap();
            }
        }
        std::fs::copy(checkout.join(RULES_DOC), workspace.join(RULES_DOC)).unwrap();
        Self {
            _root: root,
            workspace,
            directory,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    fn uri(&self, name: &str) -> Url {
        Url::from_file_path(self.path(name)).unwrap()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    /// Rewrite `name` on disk with `from` replaced by `to`; the new text.
    fn replace(&self, name: &str, from: &str, to: &str) -> String {
        let text = self.read(name);
        assert!(text.contains(from), "{name} has no {from:?}");
        let text = text.replacen(from, to, 1);
        self.write(name, &text);
        text
    }
}

fn thesaurus() -> Thesaurus {
    let mut thesaurus = Thesaurus::new("acora-tests".to_string());
    thesaurus.insert(
        NormalizedTermValue::from("rust"),
        NormalizedTerm::with_auto_id(NormalizedTermValue::from("rust")),
    );
    thesaurus
}

/// A server initialised through the service, so the client is live, with
/// everything it sends to the client recorded.
struct Session {
    service: LspService<TerraphimLspServer>,
    seen: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Session {
    async fn start(options: Value, pull: bool, workspace: Option<&Path>) -> Self {
        let (mut service, socket) =
            LspService::new(|client| TerraphimLspServer::new(client, thesaurus()));
        let capabilities = if pull {
            json!({"textDocument": {"diagnostic": {"dynamicRegistration": false}}})
        } else {
            json!({})
        };
        let initialize = Request::build("initialize")
            .params(json!({
                "processId": null,
                "rootUri": workspace.map(|path| Url::from_file_path(path).unwrap()),
                "capabilities": capabilities,
                "initializationOptions": options,
            }))
            .id(1)
            .finish();
        let answer = service
            .ready()
            .await
            .unwrap()
            .call(initialize)
            .await
            .unwrap();
        assert!(
            answer.is_some_and(|answer| answer.is_ok()),
            "initialize failed"
        );
        let initialized = Request::build("initialized").params(json!({})).finish();
        service
            .ready()
            .await
            .unwrap()
            .call(initialized)
            .await
            .unwrap();

        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        tokio::spawn(async move {
            let (mut messages, _responses) = socket.split();
            while let Some(message) = messages.next().await {
                let params = message.params().cloned().unwrap_or(Value::Null);
                record
                    .lock()
                    .unwrap()
                    .push((message.method().to_string(), params));
            }
        });
        Self { service, seen }
    }

    fn server(&self) -> &TerraphimLspServer {
        self.service.inner()
    }

    async fn open(&self, uri: &Url, text: &str) {
        let language_id = if uri.path().ends_with(".md") {
            "markdown"
        } else {
            "acora"
        };
        self.server()
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: language_id.to_string(),
                    version: 1,
                    text: text.to_string(),
                },
            })
            .await;
    }

    async fn change(&self, uri: &Url, text: &str, version: i32) {
        self.server()
            .did_change(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: text.to_string(),
                }],
            })
            .await;
    }

    async fn save(&self, uri: &Url) {
        self.server()
            .did_save(DidSaveTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                text: None,
            })
            .await;
    }

    async fn close(&self, uri: &Url) {
        self.server()
            .did_close(DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
            })
            .await;
    }

    async fn configure(&self, settings: Value) {
        self.server()
            .did_change_configuration(DidChangeConfigurationParams { settings })
            .await;
    }

    /// Pull `uri`: its diagnostics and the related documents of the report.
    async fn pull(&self, uri: &Url) -> (Vec<Diagnostic>, Vec<(Url, Vec<Diagnostic>)>) {
        let report = self
            .server()
            .diagnostic(DocumentDiagnosticParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                identifier: None,
                previous_result_id: None,
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .unwrap();
        let DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(full)) = report
        else {
            panic!("expected a full diagnostic report");
        };
        let related = full
            .related_documents
            .unwrap_or_default()
            .into_iter()
            .map(|(uri, report)| match report {
                DocumentDiagnosticReportKind::Full(full) => (uri, full.items),
                DocumentDiagnosticReportKind::Unchanged(_) => panic!("unexpected unchanged report"),
            })
            .collect();
        (full.full_document_diagnostic_report.items, related)
    }

    /// Every `publishDiagnostics` sent for `uri` so far, oldest first.
    fn pushes(&self, uri: &Url) -> Vec<Vec<Diagnostic>> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "textDocument/publishDiagnostics")
            .filter_map(|(_, params)| {
                serde_json::from_value::<PublishDiagnosticsParams>(params.clone()).ok()
            })
            .filter(|params| &params.uri == uri)
            .map(|params| params.diagnostics)
            .collect()
    }

    /// The Acora diagnostics of the latest push for `uri`, once one that
    /// satisfies `wanted` has arrived. Panics after ten seconds.
    async fn pushed(&self, uri: &Url, wanted: impl Fn(&[Diagnostic]) -> bool) -> Vec<Diagnostic> {
        for _ in 0..500 {
            if let Some(latest) = self.pushes(uri).last() {
                let found = of_acora(latest.clone());
                if wanted(&found) {
                    return found;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "no matching publishDiagnostics for {uri}; pushes so far: {:?}",
            self.pushes(uri)
        );
    }

    /// The `window/showMessage` texts, once at least `count` have arrived
    /// (the client records them on a task of its own). Panics after ten
    /// seconds.
    async fn shown_at_least(&self, count: usize) -> Vec<String> {
        for _ in 0..500 {
            let shown = self.shown();
            if shown.len() >= count {
                return shown;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("fewer than {count} messages shown: {:?}", self.shown());
    }

    /// The `window/showMessage` texts sent so far.
    fn shown(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "window/showMessage")
            .map(|(_, params)| params["message"].as_str().unwrap_or_default().to_string())
            .collect()
    }
}

fn of_acora(diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.source.as_deref() == Some("acora"))
        .collect()
}

fn code(diagnostic: &Diagnostic) -> Option<&str> {
    match diagnostic.code.as_ref()? {
        NumberOrString::String(code) => Some(code),
        NumberOrString::Number(_) => None,
    }
}

/// The zero-based line of `text` that contains `needle`, with that line.
fn line_with<'a>(text: &'a str, needle: &str) -> (u32, &'a str) {
    let (number, line) = text
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(needle))
        .unwrap_or_else(|| panic!("no line with {needle:?}"));
    (u32::try_from(number).unwrap(), line)
}

fn whole_line(text: &str, needle: &str) -> Range {
    let (line, content) = line_with(text, needle);
    let units = u32::try_from(content.encode_utf16().count()).unwrap();
    Range::new(Position::new(line, 0), Position::new(line, units))
}

fn enabled(argv: &[String]) -> Value {
    json!({"acora": {"enabled": true, "command": argv}})
}

#[tokio::test]
async fn an_error_in_the_entry_carries_the_rule_the_hint_and_the_link() {
    let Some((checkout, argv)) = compiler("an_error_in_the_entry") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let text = module.replace("ops.acora", "import std;", "import nosuch;");
    let session = Session::start(enabled(&argv), true, Some(&module.workspace)).await;
    let entry = module.uri("ops.acora");
    session.open(&entry, &text).await;

    let (items, related) = session.pull(&entry).await;
    let found = of_acora(items);
    assert_eq!(found.len(), 1, "{found:?}");
    let diagnostic = &found[0];
    assert_eq!(code(diagnostic), Some("C-56"));
    assert_eq!(diagnostic.severity, Some(DiagnosticSeverity::ERROR));
    assert_eq!(
        diagnostic.message,
        "unknown import 'nosuch'; the known surfaces are std, os, http\n\
         hint: import only std/os/http; an unknown module is a fail-closed error, not a silent no-op"
    );
    assert_eq!(diagnostic.range, whole_line(&text, "import nosuch;"));
    assert_eq!(
        diagnostic
            .code_description
            .as_ref()
            .map(|description| description.href.clone()),
        Some(Url::from_file_path(module.workspace.join(RULES_DOC)).unwrap()),
        "the rules document exists in the workspace"
    );
    assert!(related.is_empty(), "{related:?}");
    assert!(session.shown().is_empty(), "a diagnostic is not a failure");
}

#[tokio::test]
async fn a_rule_document_outside_the_workspace_is_not_linked() {
    let Some((checkout, argv)) = compiler("a_rule_document_outside_the_workspace") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let text = module.replace("ops.acora", "import std;", "import nosuch;");
    // The workspace is the module directory alone: `docs/` is outside it.
    let session = Session::start(enabled(&argv), true, Some(&module.directory)).await;
    let entry = module.uri("ops.acora");
    session.open(&entry, &text).await;
    let found = of_acora(session.pull(&entry).await.0);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(code(&found[0]), Some("C-56"));
    assert_eq!(found[0].code_description, None);
}

#[tokio::test]
async fn a_non_ascii_line_gets_a_utf16_range_and_no_rule_means_no_code() {
    let Some((checkout, argv)) = compiler("a_non_ascii_line") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let text = module.replace(
        "ops.acora",
        "    print(\"run: \", cmd);",
        "    print(\"é😀 run: \", cmd) @;",
    );
    let session = Session::start(enabled(&argv), true, Some(&module.workspace)).await;
    let entry = module.uri("ops.acora");
    session.open(&entry, &text).await;

    let found = of_acora(session.pull(&entry).await.0);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].message, "unexpected character '@'");
    assert_eq!(found[0].code, None);
    assert_eq!(found[0].code_description, None);
    let (line, content) = line_with(&text, "é😀");
    // 29 scalar values but 30 UTF-16 units: the emoji is two, so the `@`
    // is scalar 27 and UTF-16 unit 28.
    assert_eq!(content.chars().count(), 29);
    assert_eq!(
        content.chars().position(|character| character == '@'),
        Some(27)
    );
    // The compiler decides the extent: one that reports columns (acora
    // #281) marks the character itself, an older one only the line. Ask it
    // which it is, then expect exactly that.
    let reported = acora::run_check(
        &argv,
        &module.path("ops.acora"),
        Duration::from_secs(5),
        acora::MAX_OUTPUT_BYTES,
    )
    .await;
    let CheckOutcome::Reported(reported) = reported else {
        panic!("expected a diagnostic, got {reported:?}");
    };
    let expected = if reported.col.is_some() {
        assert_eq!(
            (reported.col, reported.end_line, reported.end_col),
            (Some(28), Some(line + 1), Some(29)),
            "zero-based UTF-16 columns, exclusive end, one-based lines"
        );
        Range::new(Position::new(line, 28), Position::new(line, 29))
    } else {
        Range::new(Position::new(line, 0), Position::new(line, 30))
    };
    assert_eq!(found[0].range, expected);
}

#[tokio::test]
async fn an_error_in_a_markdown_file_is_pushed_against_it_cleared_and_moved() {
    let Some((checkout, argv)) = compiler("an_error_in_a_markdown_file (push)") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let original = module.read("commands.md");
    let broken = format!("{original}verb:: again\n");
    module.write("commands.md", &broken);
    let entry_text = module.read("ops.acora");
    let session = Session::start(enabled(&argv), false, Some(&module.workspace)).await;
    let entry = module.uri("ops.acora");
    let commands = module.uri("commands.md");

    // Only the entry is open: the problem is in a file that is not.
    session.open(&entry, &entry_text).await;
    let found = session.pushed(&commands, |found| !found.is_empty()).await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(code(&found[0]), Some("C-31"));
    assert_eq!(found[0].message, "repeated directive 'verb::'");
    assert_eq!(found[0].range, whole_line(&broken, "verb:: again"));
    assert!(session.pushed(&entry, |_| true).await.is_empty());

    // Opened, the Markdown file carries it once, although it now belongs to
    // both entries of the directory and each reports it.
    session.open(&commands, &broken).await;
    let found = session.pushed(&commands, |found| !found.is_empty()).await;
    assert_eq!(found.len(), 1, "{found:?}");

    // Fixed and saved: cleared.
    module.write("commands.md", &original);
    session.change(&commands, &original, 2).await;
    session.save(&commands).await;
    session.pushed(&commands, <[Diagnostic]>::is_empty).await;

    // A new error in the entry: reported there, the Markdown file stays clear.
    let broken_entry = module.replace("ops.acora", "import std;", "import nosuch;");
    session.change(&entry, &broken_entry, 2).await;
    session.save(&entry).await;
    let found = session.pushed(&entry, |found| !found.is_empty()).await;
    assert_eq!(code(&found[0]), Some("C-56"));
    assert!(session.pushed(&commands, |_| true).await.is_empty());

    // The error moves back to the Markdown file: the entry is cleared.
    module.write("ops.acora", &entry_text);
    module.write("commands.md", &broken);
    session.change(&entry, &entry_text, 3).await;
    session.save(&entry).await;
    session.pushed(&entry, <[Diagnostic]>::is_empty).await;
    session.pushed(&commands, |found| found.len() == 1).await;

    // Closing the Markdown file keeps what the open entry reports for it;
    // closing the entry too drops it.
    session.close(&commands).await;
    session.pushed(&commands, |found| found.len() == 1).await;
    let before = session.pushes(&commands).len();
    session.close(&entry).await;
    session.pushed(&commands, <[Diagnostic]>::is_empty).await;
    assert!(session.pushes(&commands).len() > before);
    assert!(session.shown().is_empty());
}

#[tokio::test]
async fn a_pulling_client_gets_a_markdown_error_on_that_file_or_as_a_related_document() {
    let Some((checkout, argv)) = compiler("an_error_in_a_markdown_file (pull)") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let original = module.read("commands.md");
    let broken = format!("{original}verb:: again\n");
    module.write("commands.md", &broken);
    let entry_text = module.read("ops.acora");
    let session = Session::start(enabled(&argv), true, Some(&module.workspace)).await;
    let entry = module.uri("ops.acora");
    let commands = module.uri("commands.md");

    session.open(&entry, &entry_text).await;
    let (items, related) = session.pull(&entry).await;
    assert!(of_acora(items).is_empty());
    assert_eq!(related.len(), 1, "{related:?}");
    assert_eq!(related[0].0, commands);
    assert_eq!(related[0].1.len(), 1);
    assert_eq!(code(&related[0].1[0]), Some("C-31"));
    assert!(
        session.pushes(&commands).is_empty(),
        "a pulling client is never pushed to"
    );

    // Fixed while still closed: the next pull of the entry clears it.
    module.write("commands.md", &original);
    session.save(&entry).await;
    let (_, related) = session.pull(&entry).await;
    assert_eq!(related, [(commands.clone(), Vec::new())]);
    assert!(session.pull(&entry).await.1.is_empty());

    // Open, the file is pulled itself and is no longer a related document.
    module.write("commands.md", &broken);
    session.open(&commands, &broken).await;
    let (items, related) = session.pull(&commands).await;
    let found = of_acora(items);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].range, whole_line(&broken, "verb:: again"));
    assert!(related.is_empty());
    assert!(session.pull(&entry).await.1.is_empty());

    module.write("commands.md", &original);
    session.change(&commands, &original, 2).await;
    session.save(&commands).await;
    assert!(of_acora(session.pull(&commands).await.0).is_empty());
}

#[tokio::test]
async fn reconfiguring_clears_a_related_document_for_a_pulling_client() {
    let Some((checkout, argv)) = compiler("reconfiguring_clears_a_related_document") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let original = module.read("commands.md");
    module.write("commands.md", &format!("{original}verb:: again\n"));
    let entry_text = module.read("ops.acora");
    let entry = module.uri("ops.acora");
    let commands = module.uri("commands.md");

    // Turned off: the closed file's diagnostic is withdrawn by the next pull.
    let session = Session::start(enabled(&argv), true, Some(&module.workspace)).await;
    session.open(&entry, &entry_text).await;
    assert_eq!(session.pull(&entry).await.1.len(), 1);
    session
        .configure(json!({"acora": {"enabled": false}}))
        .await;
    assert_eq!(
        session.pull(&entry).await.1,
        [(commands.clone(), Vec::new())]
    );
    assert!(session.pull(&entry).await.1.is_empty());

    // Another deadline (every result is dropped and the module checked
    // again) after the file was fixed: withdrawn as well.
    session.configure(enabled(&argv)).await;
    assert_eq!(session.pull(&entry).await.1[0].1.len(), 1);
    module.write("commands.md", &original);
    session
        .configure(json!({"acora": {"enabled": true, "command": argv, "timeoutMs": 6000}}))
        .await;
    assert_eq!(session.pull(&entry).await.1, [(commands, Vec::new())]);
    assert!(session.pull(&entry).await.1.is_empty());
}

#[tokio::test]
async fn the_mode_is_off_by_default() {
    let Some((checkout, argv)) = compiler("the_mode_is_off_by_default") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let text = module.replace("ops.acora", "import std;", "import nosuch;");
    let entry = module.uri("ops.acora");
    // No settings at all, and a compiler named without `enabled`: neither
    // runs it. The second names one that would fail loudly if it were run.
    for options in [
        json!({}),
        json!({"acora": {"command": argv}}),
        json!({"acora": {"command": "/nonexistent/acorac"}}),
    ] {
        let pulling = Session::start(options.clone(), true, Some(&module.workspace)).await;
        pulling.open(&entry, &text).await;
        pulling.save(&entry).await;
        let (items, related) = pulling.pull(&entry).await;
        assert!(of_acora(items).is_empty(), "{options}");
        assert!(related.is_empty(), "{options}");

        let pushing = Session::start(options.clone(), false, Some(&module.workspace)).await;
        pushing.open(&entry, &text).await;
        pushing.save(&entry).await;
        assert!(
            pushing.pushed(&entry, |_| true).await.is_empty(),
            "{options}"
        );
        assert!(pushing.shown().is_empty(), "{options}");
    }
}

#[tokio::test]
async fn a_missing_compiler_is_reported_once_and_recovers() {
    let Some((checkout, argv)) = compiler("a_missing_compiler") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let text = module.read("ops.acora");
    let missing = json!({"acora": {"enabled": true, "command": "/nonexistent/acorac"}});
    let session = Session::start(missing.clone(), false, Some(&module.workspace)).await;
    let entry = module.uri("ops.acora");

    session.open(&entry, &text).await;
    let found = session.pushed(&entry, |found| !found.is_empty()).await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(code(&found[0]), Some("acora-compiler-unavailable"));
    assert_eq!(found[0].severity, Some(DiagnosticSeverity::ERROR));
    assert!(
        found[0].message.contains("was not checked"),
        "{}",
        found[0].message
    );
    assert!(
        found[0].message.contains("/nonexistent/acorac"),
        "{}",
        found[0].message
    );
    let first_line = text.lines().next().unwrap();
    assert_eq!(found[0].range, whole_line(&text, first_line));

    // Saving again is the same condition: still shown, announced once.
    session.save(&entry).await;
    session.save(&entry).await;
    assert_eq!(session.pushed(&entry, |_| true).await.len(), 1);
    let shown = session.shown();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0].contains("was not checked"), "{shown:?}");

    // The right command clears it; the module is fine.
    session.configure(enabled(&argv)).await;
    session.pushed(&entry, <[Diagnostic]>::is_empty).await;
    assert_eq!(session.shown().len(), 1);

    // An empty command is the same condition, not a pass.
    session
        .configure(json!({"acora": {"enabled": true, "command": []}}))
        .await;
    let found = session.pushed(&entry, |found| !found.is_empty()).await;
    assert_eq!(code(&found[0]), Some("acora-compiler-unavailable"));
    assert_eq!(session.shown().len(), 2);

    // Turning the mode off removes it without a pass being claimed.
    session
        .configure(json!({"acora": {"enabled": false}}))
        .await;
    session.pushed(&entry, <[Diagnostic]>::is_empty).await;
}

#[tokio::test]
async fn a_timeout_and_a_failure_without_a_diagnostic_are_not_a_pass() {
    let Some((checkout, argv)) = compiler("a_timeout_and_a_failure_without_a_diagnostic") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let text = module.read("ops.acora");
    let entry = module.uri("ops.acora");

    // One millisecond is less than the interpreter needs to start.
    let hurried = json!({"acora": {"enabled": true, "command": argv, "timeoutMs": 1}});
    let session = Session::start(hurried, true, Some(&module.workspace)).await;
    session.open(&entry, &text).await;
    let found = of_acora(session.pull(&entry).await.0);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(code(&found[0]), Some("acora-timeout"));
    assert_eq!(session.shown_at_least(1).await.len(), 1);

    // With the default deadline the same module passes.
    session.configure(enabled(&argv)).await;
    assert!(of_acora(session.pull(&entry).await.0).is_empty());

    // The real compiler, invoked so that it refuses with a usage error:
    // `acorac.py build check <entry> --json` exits non-zero and prints no
    // JSON.
    let mut misused = argv.clone();
    misused.push("build".to_string());
    session.configure(enabled(&misused)).await;
    let found = of_acora(session.pull(&entry).await.0);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(code(&found[0]), Some("acora-check-failed"));
    assert!(
        found[0].message.contains("was not checked"),
        "{}",
        found[0].message
    );
    assert!(
        found[0].message.contains("--json is only valid"),
        "{}",
        found[0].message
    );
    assert_eq!(session.shown_at_least(2).await.len(), 2);
}

#[tokio::test]
async fn output_past_the_cap_stops_the_compiler_and_is_not_a_pass() {
    let Some((checkout, argv)) = compiler("output_past_the_cap") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    module.replace("ops.acora", "import std;", "import nosuch;");
    let entry = module.path("ops.acora");
    let deadline = Duration::from_secs(5);

    // The diagnostic is a few hundred bytes: it fits the real cap and not
    // a cap of sixteen bytes.
    let fits = acora::run_check(&argv, &entry, deadline, acora::MAX_OUTPUT_BYTES).await;
    let CheckOutcome::Reported(reported) = fits else {
        panic!("expected a diagnostic, got {fits:?}");
    };
    assert_eq!(reported.rule_id.as_deref(), Some("C-56"));
    assert_eq!(reported.line, Some(8));
    assert_eq!(
        acora::run_check(&argv, &entry, deadline, 16).await,
        CheckOutcome::Failed(Failure::OutputTooLarge { limit: 16 })
    );
}

#[tokio::test]
async fn markdown_outside_any_module_is_untouched() {
    let Some((checkout, argv)) = compiler("markdown_outside_any_module") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    // In the module directory but named by no entry, and elsewhere in the
    // workspace. A broken entry beside the first would be reported if the
    // file were (wrongly) taken for a member.
    module.replace("ops.acora", "import std;", "import nosuch;");
    module.replace("ops_ext.acora", "import std;", "import nosuch;");
    module.write("README.md", "# Notes\n\nNot part of the module.\n");
    let notes = module.workspace.join("notes.md");
    std::fs::write(&notes, "# Notes\n").unwrap();
    let inside = module.uri("README.md");
    let outside = Url::from_file_path(&notes).unwrap();

    for options in [
        enabled(&argv),
        json!({"acora": {"enabled": true, "command": "/nonexistent/acorac"}}),
    ] {
        let pushing = Session::start(options.clone(), false, Some(&module.workspace)).await;
        let pulling = Session::start(options.clone(), true, Some(&module.workspace)).await;
        for uri in [&inside, &outside] {
            let text = std::fs::read_to_string(uri.to_file_path().unwrap()).unwrap();
            pushing.open(uri, &text).await;
            pushing.save(uri).await;
            assert!(pushing.pushed(uri, |_| true).await.is_empty(), "{uri}");
            pulling.open(uri, &text).await;
            let (items, related) = pulling.pull(uri).await;
            assert!(of_acora(items).is_empty(), "{uri}");
            assert!(related.is_empty(), "{uri}");
        }
        assert!(pushing.shown().is_empty(), "{options}");
        let other = module.uri("ops.acora");
        assert!(pushing.pushes(&other).is_empty(), "nothing was checked");
    }
}

#[tokio::test]
async fn acora_and_terraphim_diagnostics_share_a_document() {
    let Some((checkout, argv)) = compiler("acora_and_terraphim_diagnostics") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    // A Markdown file of the module: prose, which the mode also checks. (An
    // Acora program gets the compiler's diagnostic alone, #3648; see
    // `acora_prose_gate_tests.rs`.)
    let original = module.read("commands.md");
    let text = format!("{original}verb:: again\n");
    module.write("commands.md", &text);
    let entry = module.uri("commands.md");
    let unknown = |diagnostics: &[Diagnostic]| -> Vec<Diagnostic> {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.source.as_deref() == Some("terraphim-lsp"))
            .cloned()
            .collect()
    };

    // What the server reports for this text on its own.
    let alone = Session::start(json!({"unknownTerms": true}), true, None).await;
    alone.open(&entry, &text).await;
    let expected = alone.pull(&entry).await.0;
    assert!(!expected.is_empty(), "the text has unknown terms");
    assert_eq!(unknown(&expected).len(), expected.len());

    let mut options = enabled(&argv);
    options["unknownTerms"] = json!(true);

    let pulling = Session::start(options.clone(), true, Some(&module.workspace)).await;
    pulling.open(&entry, &text).await;
    let items = pulling.pull(&entry).await.0;
    assert_eq!(unknown(&items), expected, "nothing dropped or repeated");
    assert_eq!(of_acora(items.clone()).len(), 1);
    assert_eq!(items.len(), expected.len() + 1);

    let pushing = Session::start(options, false, Some(&module.workspace)).await;
    pushing.open(&entry, &text).await;
    pushing.save(&entry).await;
    pushing.pushed(&entry, |found| found.len() == 1).await;
    let latest = pushing.pushes(&entry).pop().unwrap();
    assert_eq!(unknown(&latest), expected);
    assert_eq!(latest.len(), expected.len() + 1);

    // Fixing the Acora error leaves the others exactly as they were.
    module.write("commands.md", &original);
    let fixed = original;
    pulling.change(&entry, &fixed, 2).await;
    pulling.save(&entry).await;
    let items = pulling.pull(&entry).await.0;
    assert!(of_acora(items.clone()).is_empty());
    alone.change(&entry, &fixed, 2).await;
    assert_eq!(items, alone.pull(&entry).await.0);
}

#[tokio::test]
async fn a_change_is_checked_only_when_the_buffers_equal_the_files() {
    let Some((checkout, argv)) = compiler("a_change_is_checked") else {
        return;
    };
    let module = Module::copy_of_policy_example(&checkout);
    let good = module.read("ops.acora");
    let session = Session::start(enabled(&argv), false, Some(&module.workspace)).await;
    let entry = module.uri("ops.acora");
    session.open(&entry, &good).await;
    assert!(session.pushed(&entry, |_| true).await.is_empty());

    // An unsaved edit that would not compile: the compiler reads the file
    // on disk, which is still fine, so nothing is checked and nothing shown.
    let broken = good.replacen("import std;", "import nosuch;", 1);
    session.change(&entry, &broken, 2).await;
    tokio::time::sleep(acora::DEBOUNCE * 3).await;
    assert!(session.pushed(&entry, |_| true).await.is_empty());

    // The file now changes on disk to the same text (a reload, or a save
    // the client did not announce): the debounced check reports it.
    module.write("ops.acora", &broken);
    session.change(&entry, &broken, 3).await;
    let found = session.pushed(&entry, |found| !found.is_empty()).await;
    assert_eq!(code(&found[0]), Some("C-56"));

    // Typing on: the buffer leaves the file behind. The result of the saved
    // module stays, and a fix that exists only in the buffer does not
    // clear it.
    session.change(&entry, &good, 4).await;
    tokio::time::sleep(acora::DEBOUNCE * 3).await;
    let found = session.pushed(&entry, |_| true).await;
    assert_eq!(found.len(), 1, "the saved file is still broken");
    assert_eq!(code(&found[0]), Some("C-56"));

    // Saved: the fix is on disk and the diagnostic goes.
    module.write("ops.acora", &good);
    session.save(&entry).await;
    session.pushed(&entry, <[Diagnostic]>::is_empty).await;
}
