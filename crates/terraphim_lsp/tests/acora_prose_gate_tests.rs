//! No prose feature on an Acora program (terraphim-ai#3648).
//!
//! No mocks: the real server with the real Lab engine and the writing
//! thesaurus, driven through its tower `Service`, so it really sends
//! `workspace/applyEdit` and `textDocument/publishDiagnostics` to the client
//! this test plays. One test also runs the real Acora compiler.
//!
//! Every "nothing on an Acora program" assertion has a control: the same
//! text opened as Markdown in the same session gets the feature. So a
//! request that answers nothing for another reason (no term under the
//! cursor, no trim preview) cannot pass for a gate, and Markdown is shown to
//! be unchanged.
//!
//! The compiler test needs `ACORA_CHECKOUT` (the path of a clone of
//! terraphim/acora) and `python3`; without the variable it prints a skip
//! line and passes, and `ACORA_TESTS_REQUIRED=1` makes that a failure.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tower::{Service, ServiceExt};
use tower_lsp::jsonrpc::{ErrorCode, Request, Response};
use tower_lsp::lsp_types::*;
use tower_lsp::{LanguageServer, LspService};

use terraphim_lsp::TerraphimLspServer;
use terraphim_lsp::commands;
use terraphim_types::Thesaurus;

const THESAURUS_JSON: &str =
    include_str!("../../terraphim_lsp_core/tests/fixtures/writing_thesaurus.json");
/// About 480 words of prose, enough for every trim level to cut something.
const DOC: &str = include_str!("../../terraphim_lsp_core/tests/fixtures/trim_review_doc.md");
/// A document that ends in an annotation block (the folding range).
const ANNOTATED: &str = include_str!("../../terraphim_lsp_core/tests/fixtures/annotated_doc.md");
/// A sentence with thesaurus terms ("choice", "eraser", "decision").
const TERMS: &str = "The choice of eraser was an easy decision.";

/// The text every document of these tests holds, whatever it is opened as.
fn text() -> String {
    format!("{DOC}\n{TERMS}\n")
}

/// Settings under which every prose feature is on, with the Acora mode as
/// given.
fn settings(acora: Value) -> Value {
    json!({
        "inlayHints": true,
        "ghostDiagnostics": true,
        "unknownTerms": true,
        "lab": {
            "actions": ["typos_and_punctuation", "hedges_and_filler"],
            "trigger": "save",
        },
        "acora": acora,
    })
}

/// The Acora mode off, and on with a compiler that cannot be started (the
/// mode then reports `acora-compiler-unavailable` against the entry).
fn modes() -> [Value; 2] {
    [
        json!({"enabled": false}),
        json!({"enabled": true, "command": "/nonexistent/acorac"}),
    ]
}

/// A directory of documents: one Markdown file and the three ways a
/// document is an Acora program.
struct Documents {
    _root: tempfile::TempDir,
    directory: PathBuf,
}

impl Documents {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().canonicalize().unwrap();
        Self {
            _root: root,
            directory,
        }
    }

    fn uri(&self, name: &str) -> Url {
        Url::from_file_path(self.directory.join(name)).unwrap()
    }

    /// Prose, opened as Markdown: the control.
    fn markdown(&self) -> (Url, &'static str) {
        (self.uri("notes.md"), "markdown")
    }

    /// The Acora programs: by language identifier and name, by language
    /// identifier alone, and by name alone.
    fn programs(&self) -> [(Url, &'static str); 3] {
        [
            (self.uri("ops.acora"), "acora"),
            (self.uri("scratch.txt"), "acora"),
            (self.uri("other.acora"), "plaintext"),
        ]
    }
}

/// A client session: the server, and every message it sent to the client.
/// The client takes `workspace/applyEdit` and refuses each edit.
struct Session {
    service: LspService<TerraphimLspServer>,
    inbox: UnboundedReceiver<(String, Value)>,
    seen: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Session {
    async fn start(options: Value, workspace: &Path) -> Self {
        let thesaurus: Thesaurus = serde_json::from_str(THESAURUS_JSON).unwrap();
        let (mut service, socket) =
            LspService::new(move |client| TerraphimLspServer::new(client, thesaurus.clone()));
        let (mut stream, mut replies) = socket.split();
        let (sender, inbox) = unbounded_channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Some(request) = stream.next().await {
                let params = request.params().cloned().unwrap_or(Value::Null);
                let message = (request.method().to_string(), params);
                record.lock().unwrap().push(message.clone());
                if let Some(id) = request.id().cloned() {
                    let result = if request.method() == "workspace/applyEdit" {
                        json!({"applied": false, "failureReason": "the test applies no edit"})
                    } else {
                        Value::Null
                    };
                    if replies.send(Response::from_ok(id, result)).await.is_err() {
                        break;
                    }
                }
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let initialize = Request::build("initialize")
            .params(json!({
                "processId": null,
                "rootUri": Url::from_file_path(workspace).unwrap(),
                "capabilities": {"workspace": {"applyEdit": true}},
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
        Self {
            service,
            inbox,
            seen,
        }
    }

    fn server(&self) -> &TerraphimLspServer {
        self.service.inner()
    }

    async fn open(&self, uri: &Url, language_id: &str, text: &str) {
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

    async fn save(&self, uri: &Url) {
        self.server()
            .did_save(DidSaveTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                text: None,
            })
            .await;
    }

    async fn hover(&self, uri: &Url, position: Position) -> Option<Hover> {
        self.server()
            .hover(HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position,
                },
                work_done_progress_params: Default::default(),
            })
            .await
            .unwrap()
    }

    async fn inlay_hints(&self, uri: &Url, range: Range) -> Option<Vec<InlayHint>> {
        self.server()
            .inlay_hint(InlayHintParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                range,
                work_done_progress_params: Default::default(),
            })
            .await
            .unwrap()
    }

    async fn completion(&self, uri: &Url, position: Position) -> Option<CompletionResponse> {
        self.server()
            .completion(CompletionParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position,
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            })
            .await
            .unwrap()
    }

    async fn folding(&self, uri: &Url) -> Option<Vec<FoldingRange>> {
        self.server()
            .folding_range(FoldingRangeParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .unwrap()
    }

    /// The code action response for `range`, with no kind filter.
    async fn actions(&self, uri: &Url, range: Range) -> Option<CodeActionResponse> {
        self.server()
            .code_action(CodeActionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                range,
                context: CodeActionContext {
                    diagnostics: vec![],
                    only: None,
                    trigger_kind: None,
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .unwrap()
    }

    async fn execute(&self, command: &str, argument: Value) -> tower_lsp::jsonrpc::Result<Value> {
        self.server()
            .execute_command(ExecuteCommandParams {
                command: command.to_string(),
                arguments: vec![argument],
                work_done_progress_params: Default::default(),
            })
            .await
            .map(|value| value.unwrap_or(Value::Null))
    }

    /// The diagnostics a pulling client gets, with the related documents.
    async fn pull(&self, uri: &Url) -> Vec<Diagnostic> {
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
        match report {
            DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(full)) => {
                full.full_document_diagnostic_report.items
            }
            other => panic!("expected a full report, got {other:?}"),
        }
    }

    /// The next message from the server that `wanted` accepts.
    async fn next(&mut self, what: &str, wanted: impl Fn(&str, &Value) -> bool) -> Value {
        loop {
            let (method, params) = tokio::time::timeout(Duration::from_secs(20), self.inbox.recv())
                .await
                .unwrap_or_else(|_| panic!("no {what} from the server"))
                .expect("socket open");
            if wanted(&method, &params) {
                return params;
            }
        }
    }

    /// The next `publishDiagnostics` for `uri` that `wanted` accepts.
    async fn pushed(&mut self, uri: &Url, wanted: impl Fn(&[Diagnostic]) -> bool) {
        self.next("publishDiagnostics", |method, params| {
            method == "textDocument/publishDiagnostics"
                && params["uri"] == json!(uri)
                && wanted(&diagnostics_of(params))
        })
        .await;
    }

    /// Every message of `method` the server has sent so far.
    fn sent(&self, method: &str) -> Vec<Value> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(sent, _)| sent == method)
            .map(|(_, params)| params.clone())
            .collect()
    }
}

fn diagnostics_of(params: &Value) -> Vec<Diagnostic> {
    serde_json::from_value(params["diagnostics"].clone()).unwrap()
}

/// The position of the first character of `needle` in `text`.
fn position_of(text: &str, needle: &str) -> Position {
    let at = text.find(needle).unwrap_or_else(|| panic!("no {needle:?}"));
    let line_start = text[..at].rfind('\n').map_or(0, |newline| newline + 1);
    Position {
        line: text[..at].matches('\n').count() as u32,
        character: text[line_start..at].encode_utf16().count() as u32,
    }
}

fn end_of(text: &str) -> Position {
    Position {
        line: text.matches('\n').count() as u32,
        character: 0,
    }
}

fn whole(text: &str) -> Range {
    Range {
        start: Position::default(),
        end: end_of(text),
    }
}

/// The cursor on "choice", the sentence around it selected, and the whole
/// document: between them every prose action is offered on prose.
fn ranges(text: &str) -> [Range; 3] {
    let start = position_of(text, TERMS);
    let term = position_of(text, "choice of eraser");
    [
        Range {
            start: term,
            end: term,
        },
        Range {
            start,
            end: Position {
                line: start.line,
                character: start.character + TERMS.encode_utf16().count() as u32,
            },
        },
        whole(text),
    ]
}

fn titles(response: Option<CodeActionResponse>) -> Vec<String> {
    response
        .unwrap_or_default()
        .into_iter()
        .map(|action| match action {
            CodeActionOrCommand::CodeAction(action) => action.title,
            CodeActionOrCommand::Command(command) => command.title,
        })
        .collect()
}

fn is_acora(diagnostic: &Diagnostic) -> bool {
    diagnostic.source.as_deref() == Some("acora")
}

fn code(diagnostic: &Diagnostic) -> Option<&str> {
    match diagnostic.code.as_ref()? {
        NumberOrString::String(code) => Some(code),
        NumberOrString::Number(_) => None,
    }
}

/// A valid argument for every command the server advertises, so a refusal
/// is about the document and not about the argument. A command added to
/// [`commands::ALL`] without a case here fails the test that uses this.
fn argument(command: &str, uri: &Url, text: &str) -> Value {
    let sentence = ranges(text)[1];
    match command {
        commands::ADD_ALTERNATIVE => json!({"uri": uri, "range": sentence, "text": "A choice."}),
        commands::LAB_MARK => json!({"uri": uri, "action": "hedges_and_filler"}),
        commands::LAB_CLEAR | commands::TRIM_CLEAR => json!({"uri": uri}),
        commands::TRIM_PREVIEW => json!({"uri": uri, "level": "half"}),
        commands::TRIM_KEEP => json!({"uri": uri, "cut": 0}),
        commands::TRIM_MAKE_CUTS | commands::EXPORT | commands::EXPORT_KNOWLEDGE_GRAPH => {
            json!({"uri": uri, "version": 1})
        }
        commands::TRIM_NEXT => json!({"uri": uri, "position": Position::default()}),
        other => panic!("no argument for {other}: add one, and its Acora refusal is tested"),
    }
}

/// Whether a `WorkspaceEdit` (as JSON) names `uri`.
fn edits(edit: &Value, uri: &Url) -> bool {
    let uri = json!(uri);
    edit["changes"]
        .as_object()
        .is_some_and(|changes| changes.contains_key(uri.as_str().unwrap()))
        || edit["documentChanges"].as_array().is_some_and(|changes| {
            changes
                .iter()
                .any(|change| change["textDocument"]["uri"] == uri || change["uri"] == uri)
        })
}

#[tokio::test(flavor = "multi_thread")]
async fn hover_hints_completion_and_actions_answer_nothing_on_an_acora_program() {
    for acora in modes() {
        let documents = Documents::new();
        let session = Session::start(settings(acora.clone()), &documents.directory).await;
        let text = text();
        let cursor = ranges(&text)[0].start;
        // "cho|ice": completion of the thesaurus terms starting with "cho".
        let typing = Position {
            line: cursor.line,
            character: cursor.character + 3,
        };

        let (markdown, language_id) = documents.markdown();
        session.open(&markdown, language_id, &text).await;
        assert!(session.hover(&markdown, cursor).await.is_some(), "{acora}");
        assert!(
            session
                .inlay_hints(&markdown, whole(&text))
                .await
                .is_some_and(|hints| !hints.is_empty()),
            "{acora}"
        );
        assert!(
            session.completion(&markdown, typing).await.is_some(),
            "{acora}"
        );
        let mut offered = Vec::new();
        for range in ranges(&text) {
            offered.extend(titles(session.actions(&markdown, range).await));
        }
        for wanted in [
            "Replace with ",
            "Ghost it",
            "Stash in Overflow",
            "Lab: ",
            "Trim: ",
        ] {
            assert!(
                offered.iter().any(|title| title.starts_with(wanted)),
                "{acora}: no {wanted:?} action on Markdown in {offered:?}"
            );
        }

        for (program, language_id) in documents.programs() {
            let what = format!("{program} as {language_id}, acora {acora}");
            session.open(&program, language_id, &text).await;
            assert_eq!(session.hover(&program, cursor).await, None, "{what}");
            assert!(
                session.inlay_hints(&program, whole(&text)).await.is_none(),
                "{what}"
            );
            assert_eq!(session.completion(&program, typing).await, None, "{what}");
            for range in ranges(&text) {
                assert_eq!(session.actions(&program, range).await, None, "{what}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_annotation_block_of_an_acora_program_is_not_folded_or_exported() {
    let documents = Documents::new();
    let session = Session::start(settings(json!({"enabled": false})), &documents.directory).await;
    let (markdown, language_id) = documents.markdown();
    session.open(&markdown, language_id, ANNOTATED).await;
    assert!(session.folding(&markdown).await.is_some());
    let offered = titles(session.actions(&markdown, whole(ANNOTATED)).await);
    assert!(
        offered.iter().any(|title| title == "Export clean Markdown"),
        "{offered:?}"
    );
    for (program, language_id) in documents.programs() {
        session.open(&program, language_id, ANNOTATED).await;
        assert_eq!(
            session.actions(&program, whole(ANNOTATED)).await,
            None,
            "{program} as {language_id}"
        );
        assert_eq!(
            session.folding(&program).await,
            None,
            "{program} as {language_id}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acora_program_gets_no_prose_diagnostic_pulled_or_pushed() {
    for acora in modes() {
        let enabled = acora["enabled"] == json!(true);
        let documents = Documents::new();
        let mut session = Session::start(settings(acora.clone()), &documents.directory).await;
        let text = text();

        // The control: the Lab actions of the settings mark this text.
        let (markdown, language_id) = documents.markdown();
        session.open(&markdown, language_id, &text).await;
        let prose = session.pull(&markdown).await;
        assert!(
            prose.iter().any(|diagnostic| !is_acora(diagnostic)),
            "{acora}: the Lab marks nothing on Markdown: {prose:?}"
        );
        session.pushed(&markdown, |pushed| !pushed.is_empty()).await;

        for (program, language_id) in documents.programs() {
            let what = format!("{program} as {language_id}, acora {acora}");
            std::fs::write(program.to_file_path().unwrap(), &text).unwrap();
            session.open(&program, language_id, &text).await;
            session.save(&program).await;
            let pulled = session.pull(&program).await;
            assert!(pulled.iter().all(is_acora), "{what}: {pulled:?}");
            // The mode checks what is named `.acora`; the compiler of this
            // mode cannot be started, which it reports against the entry.
            let checked = enabled && program.path().ends_with(".acora");
            let unavailable: Vec<_> = pulled.iter().filter_map(code).collect();
            if checked {
                assert_eq!(unavailable, ["acora-compiler-unavailable"], "{what}");
                session
                    .pushed(&program, |pushed| {
                        pushed.iter().filter_map(code).collect::<Vec<_>>()
                            == ["acora-compiler-unavailable"]
                    })
                    .await;
            } else {
                assert!(pulled.is_empty(), "{what}: {pulled:?}");
                session.pushed(&program, |_| true).await;
            }
        }
        // Every push for a program, in the whole session, held only what
        // the Acora mode reported.
        for (program, _) in documents.programs() {
            let pushes: Vec<Value> = session
                .sent("textDocument/publishDiagnostics")
                .into_iter()
                .filter(|params| params["uri"] == json!(program))
                .collect();
            assert!(!pushes.is_empty(), "{program}: nothing was pushed");
            for params in pushes {
                let pushed = diagnostics_of(&params);
                assert!(pushed.iter().all(is_acora), "{program}: {pushed:?}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_command_is_refused_on_an_acora_program_and_no_edit_is_sent() {
    for acora in modes() {
        let documents = Documents::new();
        let mut session = Session::start(settings(acora.clone()), &documents.directory).await;
        let text = text();

        // A program that is not open is refused by its name.
        let mut programs = documents.programs().to_vec();
        for (program, language_id) in &programs {
            session.open(program, language_id, &text).await;
        }
        programs.push((documents.uri("closed.acora"), "not open"));
        for (program, language_id) in &programs {
            for command in commands::ALL {
                let what = format!("{command} on {program} ({language_id}), acora {acora}");
                let refused = session
                    .execute(command, argument(command, program, &text))
                    .await
                    .expect_err(&what);
                assert_eq!(refused.code, ErrorCode::InvalidParams, "{what}");
                assert!(
                    refused.message.contains("is an Acora program"),
                    "{what}: {}",
                    refused.message
                );
            }
        }

        // The control, after the programs so that an edit of one of them
        // would be on the wire first: the same commands cut the same text
        // opened as Markdown, with `workspace/applyEdit`.
        let (markdown, language_id) = documents.markdown();
        session.open(&markdown, language_id, &text).await;
        let marked = session
            .execute(
                commands::LAB_MARK,
                argument(commands::LAB_MARK, &markdown, &text),
            )
            .await
            .unwrap();
        assert!(marked["marks"].as_u64().unwrap() > 0, "{marked}");
        let preview = session
            .execute(
                commands::TRIM_PREVIEW,
                argument(commands::TRIM_PREVIEW, &markdown, &text),
            )
            .await
            .unwrap();
        assert!(preview["candidates"].as_u64().unwrap() > 0, "{preview}");
        let cut = session
            .execute(
                commands::TRIM_MAKE_CUTS,
                argument(commands::TRIM_MAKE_CUTS, &markdown, &text),
            )
            .await
            .unwrap();
        assert!(cut["edits"].as_u64().unwrap() > 0, "{cut}");
        let applied = session
            .next("workspace/applyEdit", |method, _| {
                method == "workspace/applyEdit"
            })
            .await;
        assert!(edits(&applied["edit"], &markdown), "{applied}");
        for params in session.sent("workspace/applyEdit") {
            for (program, _) in &programs {
                assert!(
                    !edits(&params["edit"], program),
                    "an edit of {program} was sent: {params}"
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_markdown_file_of_an_acora_module_keeps_its_prose_features() {
    // `commands.md` beside an entry belongs to that entry's module: the
    // mode checks it, and it is still prose.
    let documents = Documents::new();
    let text = text();
    let (entry, policy) = (documents.uri("ops.acora"), documents.uri("commands.md"));
    std::fs::write(entry.to_file_path().unwrap(), "import std;\n").unwrap();
    std::fs::write(policy.to_file_path().unwrap(), &text).unwrap();
    let acora = json!({"enabled": true, "command": "/nonexistent/acorac"});
    let mut session = Session::start(settings(acora), &documents.directory).await;

    session.open(&policy, "markdown", &text).await;
    // The module was checked because of the Markdown file: it is attached.
    session
        .next("the module's check", |method, params| {
            method == "textDocument/publishDiagnostics"
                && diagnostics_of(params)
                    .iter()
                    .any(|diagnostic| code(diagnostic) == Some("acora-compiler-unavailable"))
        })
        .await;
    let cursor = ranges(&text)[0].start;
    assert!(session.hover(&policy, cursor).await.is_some());
    assert!(
        session
            .inlay_hints(&policy, whole(&text))
            .await
            .is_some_and(|hints| !hints.is_empty())
    );
    let offered = titles(session.actions(&policy, whole(&text)).await);
    for wanted in ["Lab: ", "Trim: "] {
        assert!(
            offered.iter().any(|title| title.starts_with(wanted)),
            "no {wanted:?} action in {offered:?}"
        );
    }
    let prose = session.pull(&policy).await;
    assert!(
        prose.iter().any(|diagnostic| !is_acora(diagnostic)),
        "{prose:?}"
    );
    let preview = session
        .execute(
            commands::TRIM_PREVIEW,
            argument(commands::TRIM_PREVIEW, &policy, &text),
        )
        .await
        .unwrap();
    assert!(preview["candidates"].as_u64().unwrap() > 0, "{preview}");
}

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

#[tokio::test(flavor = "multi_thread")]
async fn the_compiler_diagnostic_still_arrives_and_is_the_only_one() {
    let Some((checkout, argv)) =
        compiler("the_compiler_diagnostic_still_arrives_and_is_the_only_one")
    else {
        return;
    };
    // A copy of the checkout's policy example, with an error in the entry.
    let documents = Documents::new();
    let source = checkout.join("proto/examples/policy");
    for item in std::fs::read_dir(&source).unwrap() {
        let item = item.unwrap();
        if item.file_type().unwrap().is_file() {
            std::fs::copy(item.path(), documents.directory.join(item.file_name())).unwrap();
        }
    }
    let entry = documents.uri("ops.acora");
    let path = entry.to_file_path().unwrap();
    let program = std::fs::read_to_string(&path).unwrap();
    assert!(program.contains("import std;"), "{program}");
    // The comment gives every prose feature something to answer on.
    let program = format!(
        "// {TERMS}\n{}",
        program.replacen("import std;", "import nosuch;", 1)
    );
    std::fs::write(&path, &program).unwrap();

    let acora = json!({"enabled": true, "command": argv});
    let mut session = Session::start(settings(acora), &documents.directory).await;

    // The control: the comment line as Markdown is prose to the server.
    let (markdown, language_id) = documents.markdown();
    session.open(&markdown, language_id, &program).await;
    let cursor = position_of(&program, "choice of eraser");
    assert!(session.hover(&markdown, cursor).await.is_some());
    assert!(session.actions(&markdown, whole(&program)).await.is_some());

    session.open(&entry, "acora", &program).await;
    session.save(&entry).await;
    let reported = |diagnostics: &[Diagnostic]| {
        diagnostics.len() == 1
            && is_acora(&diagnostics[0])
            && diagnostics[0].severity == Some(DiagnosticSeverity::ERROR)
    };
    session
        .pushed(&entry, |pushed| pushed.iter().any(is_acora))
        .await;
    let pulled = session.pull(&entry).await;
    assert!(reported(&pulled), "{pulled:?}");
    assert_eq!(session.hover(&entry, cursor).await, None);
    assert!(session.inlay_hints(&entry, whole(&program)).await.is_none());
    assert_eq!(session.actions(&entry, whole(&program)).await, None);
    let refused = session
        .execute(
            commands::TRIM_PREVIEW,
            json!({"uri": entry, "level": "half"}),
        )
        .await
        .expect_err("a trim preview of a program");
    assert!(
        refused.message.contains("is an Acora program"),
        "{}",
        refused.message
    );
    assert!(session.sent("workspace/applyEdit").is_empty());
}
