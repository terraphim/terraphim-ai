//! End-to-end EDM diagnostic tests through the real tower-lsp server.
//!
//! The registry scanner processes real document text. Pull and push clients
//! exercise the server's existing diagnostic lifecycle without a mock service.

use std::time::Duration;

use futures::StreamExt;
use serde_json::json;
use tower::{Service, ServiceExt};
use tower_lsp::jsonrpc::Request;
use tower_lsp::lsp_types::*;
use tower_lsp::{LanguageServer, LspService};

use terraphim_lsp::TerraphimLspServer;
use terraphim_types::{NormalizedTerm, NormalizedTermValue, Thesaurus};

fn thesaurus() -> Thesaurus {
    let mut thesaurus = Thesaurus::new("edm-tests".to_string());
    thesaurus.insert(
        NormalizedTermValue::from("rust"),
        NormalizedTerm::with_auto_id(NormalizedTermValue::from("rust")),
    );
    thesaurus
}

fn uri(path: &str) -> Url {
    Url::parse(&format!("file:///tmp/{path}")).unwrap()
}

fn initialise(edm_scan: bool, pull: bool) -> InitializeParams {
    let mut params = InitializeParams {
        initialization_options: Some(json!({"edmScan": edm_scan})),
        ..InitializeParams::default()
    };
    if pull {
        params.capabilities.text_document = Some(TextDocumentClientCapabilities {
            diagnostic: Some(DiagnosticClientCapabilities::default()),
            ..TextDocumentClientCapabilities::default()
        });
    }
    params
}

async fn open_as(
    server: &TerraphimLspServer,
    uri: Url,
    language_id: &str,
    text: &str,
    version: i32,
) {
    server
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri,
                language_id: language_id.to_string(),
                version,
                text: text.to_string(),
            },
        })
        .await;
}

async fn open(server: &TerraphimLspServer, uri: Url, text: &str, version: i32) {
    open_as(server, uri, "rust", text, version).await;
}

async fn change(server: &TerraphimLspServer, uri: Url, text: &str, version: i32) {
    server
        .did_change(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier { uri, version },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: text.to_string(),
            }],
        })
        .await;
}

async fn pull(server: &TerraphimLspServer, uri: Url) -> Vec<Diagnostic> {
    let report = server
        .diagnostic(DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier { uri },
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
        other => panic!("expected a full diagnostic report, got {other:?}"),
    }
}

fn edm(diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.source.as_deref() == Some("terraphim-edm"))
        .collect()
}

#[tokio::test]
async fn edm_pull_is_opt_in_and_uses_bounded_utf16_ranges() {
    let text = "😀 todo!();\n";
    for (enabled, expected) in [(false, 0), (true, 1)] {
        let (service, _socket) =
            LspService::new(|client| TerraphimLspServer::new(client, thesaurus()));
        let server = service.inner();
        let response = server.initialize(initialise(enabled, true)).await.unwrap();
        assert!(response.capabilities.diagnostic_provider.is_some());
        let document = uri("src/utf16.rs");
        open(server, document.clone(), text, 1).await;
        let findings = edm(pull(server, document).await);
        assert_eq!(findings.len(), expected);
        if enabled {
            assert_eq!(
                findings[0].range,
                Range::new(Position::new(0, 0), Position::new(0, 11))
            );
            assert_eq!(findings[0].severity, Some(DiagnosticSeverity::ERROR));
        }
    }
}

#[tokio::test]
async fn edm_pull_skips_non_rust_documents() {
    let (service, _socket) = LspService::new(|client| TerraphimLspServer::new(client, thesaurus()));
    let server = service.inner();
    server.initialize(initialise(true, true)).await.unwrap();

    let markdown = uri("guide.md");
    open_as(
        server,
        markdown.clone(),
        "markdown",
        "```rust\nfn value() { todo!() }\n```\n",
        1,
    )
    .await;
    assert!(edm(pull(server, markdown).await).is_empty());

    let rust_with_generic_language = uri("src/fallback.rs");
    open_as(
        server,
        rust_with_generic_language.clone(),
        "plaintext",
        "fn value() { todo!() }\n",
        1,
    )
    .await;
    assert_eq!(edm(pull(server, rust_with_generic_language).await).len(), 1);
}

#[tokio::test]
async fn edm_pull_converts_a_batch_of_findings_with_correct_ranges() {
    let (service, _socket) = LspService::new(|client| TerraphimLspServer::new(client, thesaurus()));
    let server = service.inner();
    server.initialize(initialise(true, true)).await.unwrap();
    let document = uri("src/batch.rs");
    open(
        server,
        document.clone(),
        "fn first() { todo!() }\nfn second() { unimplemented!() }\n",
        1,
    )
    .await;

    let findings = edm(pull(server, document).await);
    assert_eq!(findings.len(), 2);
    assert_eq!(
        findings
            .iter()
            .map(|diagnostic| diagnostic.range)
            .collect::<Vec<_>>(),
        [
            Range::new(Position::new(0, 0), Position::new(0, 22)),
            Range::new(Position::new(1, 0), Position::new(1, 32)),
        ]
    );
}

#[tokio::test]
async fn edm_pull_replaces_findings_after_document_changes() {
    let (service, _socket) = LspService::new(|client| TerraphimLspServer::new(client, thesaurus()));
    let server = service.inner();
    server.initialize(initialise(true, true)).await.unwrap();
    let document = uri("src/change.rs");
    open(server, document.clone(), "fn value() { todo!() }\n", 1).await;
    assert_eq!(edm(pull(server, document.clone()).await).len(), 1);

    change(server, document.clone(), "fn value() { 42 }\n", 2).await;
    assert!(edm(pull(server, document.clone()).await).is_empty());

    change(
        server,
        document.clone(),
        "fn value() { unimplemented!() }\n",
        3,
    )
    .await;
    let findings = edm(pull(server, document).await);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].message.contains("unimplemented!()"));
}

#[tokio::test]
async fn edm_pull_honours_suppression_and_path_exclusion() {
    let (service, _socket) = LspService::new(|client| TerraphimLspServer::new(client, thesaurus()));
    let server = service.inner();
    server.initialize(initialise(true, true)).await.unwrap();

    let suppressed = uri("src/suppressed.rs");
    open(
        server,
        suppressed.clone(),
        "fn value() { todo!() } // terraphim: allow(stub)\n",
        1,
    )
    .await;
    assert!(edm(pull(server, suppressed).await).is_empty());

    let excluded = uri("tests/edm.rs");
    open(server, excluded.clone(), "fn value() { todo!() }\n", 1).await;
    assert!(edm(pull(server, excluded).await).is_empty());
}

#[tokio::test]
async fn edm_findings_are_pushed_for_push_only_clients() {
    let (mut service, socket) =
        LspService::new(|client| TerraphimLspServer::new(client, thesaurus()));
    let (mut messages, _responses) = socket.split();
    let request = Request::build("initialize")
        .params(json!({
            "processId": null,
            "rootUri": null,
            "capabilities": {},
            "initializationOptions": {"edmScan": true}
        }))
        .id(1)
        .finish();
    service.ready().await.unwrap().call(request).await.unwrap();
    let initialized = Request::build("initialized").params(json!({})).finish();
    service
        .ready()
        .await
        .unwrap()
        .call(initialized)
        .await
        .unwrap();
    assert!(service.inner().settings().edm_scan);
    let server = service.inner();
    let document = uri("src/push.rs");
    open(server, document.clone(), "fn value() { todo!() }\n", 7).await;

    let pushed = loop {
        let request = tokio::time::timeout(Duration::from_secs(2), messages.next())
            .await
            .expect("server did not publish diagnostics")
            .expect("client socket closed before diagnostics were published");
        if request.method() == "textDocument/publishDiagnostics" {
            break request;
        }
    };
    let params: PublishDiagnosticsParams =
        serde_json::from_value(pushed.params().cloned().unwrap()).unwrap();
    assert_eq!(params.uri, document);
    assert_eq!(params.version, Some(7));
    assert_eq!(edm(params.diagnostics).len(), 1);
}
