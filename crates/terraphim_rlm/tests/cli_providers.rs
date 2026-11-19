#![cfg(all(feature = "cli", feature = "llm"))]

use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;

const TEST_DEADLINE: Duration = Duration::from_secs(15);

fn cli() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_terraphim_rlm"));
    cmd.env_remove("RLM_PROVIDER")
        .env_remove("RLM_MODEL")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("OPENROUTER_BASE_URL")
        .env_remove("RLM_OPENROUTER_MODEL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("LLM_PROXY_URL")
        .env_remove("LLM_PROXY_API_KEY")
        .env("RLM_SKIP_OP", "1")
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

async fn query(cmd: Command) -> std::process::Output {
    query_in_session(cmd, "auto").await
}

async fn query_in_session(mut cmd: Command, session_id: &str) -> std::process::Output {
    let mut child = cmd
        .args(["query", "--session-id", session_id])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(br#"{"prompt":"fixture prompt"}"#)
        .await
        .unwrap();
    drop(stdin);
    tokio::time::timeout(TEST_DEADLINE, child.wait_with_output())
        .await
        .unwrap()
        .unwrap()
}

async fn serve_chat(
    listener: TcpListener,
    request_line: &str,
    authorization: Option<&str>,
    model: &str,
    response: Option<&str>,
) {
    serve_chat_response(
        listener,
        request_line,
        authorization,
        model,
        "200 OK",
        response,
    )
    .await;
}

async fn serve_chat_response(
    listener: TcpListener,
    request_line: &str,
    authorization: Option<&str>,
    model: &str,
    status: &str,
    response: Option<&str>,
) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut stream = BufReader::new(stream);
    let mut request = String::new();
    stream.read_line(&mut request).await.unwrap();
    assert_eq!(request, request_line);
    let mut content_length = 0;
    let mut received_auth = None;
    loop {
        request.clear();
        assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
        if request == "\r\n" {
            break;
        }
        let (name, value) = request.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("authorization") {
            received_auth = Some(value.trim().to_owned());
        }
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse().unwrap();
        }
    }
    if let Some(authorization) = authorization {
        assert_eq!(received_auth.as_deref(), Some(authorization));
    }
    let mut body = vec![0; content_length];
    stream.read_exact(&mut body).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["model"], model);
    assert_eq!(body["messages"][0]["content"], "fixture prompt");

    let Some(response) = response else {
        stream.shutdown().await.unwrap();
        return;
    };
    stream.write_all(format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
        response.len()
    ).as_bytes()).await.unwrap();
}

#[tokio::test]
async fn query_uses_authenticated_proxy_when_ollama_stalls_and_openrouter_is_invalid() {
    let ollama = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cmd = cli();
    cmd.env("RLM_OLLAMA_ADDR", ollama.local_addr().unwrap().to_string())
        .env("OPENROUTER_API_KEY", "openrouter-fixture")
        .env("OPENROUTER_BASE_URL", "invalid-openrouter-url")
        .env(
            "LLM_PROXY_URL",
            format!("http://{}", proxy.local_addr().unwrap()),
        )
        .env("LLM_PROXY_API_KEY", "proxy-fixture");

    let ollama = tokio::spawn(async move {
        let (stream, _) = ollama.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut request = String::new();
        stream.read_line(&mut request).await.unwrap();
        assert_eq!(request, "GET /api/tags HTTP/1.1\r\n");
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).await.unwrap();
    });
    let proxy = tokio::spawn(serve_chat(
        proxy,
        "POST /v1/chat/completions HTTP/1.1\r\n",
        Some("Bearer proxy-fixture"),
        "auto",
        Some(r#"{"choices":[{"message":{"content":"automatic proxy response"}}]}"#),
    ));

    let output = query(cmd).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["data"]["response"], "automatic proxy response");
    proxy.await.unwrap();
    tokio::time::timeout(TEST_DEADLINE, ollama)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn configured_gpt_model_still_connects_to_openai_through_genai() {
    let forward_proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cmd = cli();
    cmd.env("RLM_MODEL", "gpt-4o")
        .env("OPENAI_API_KEY", "openai-fixture")
        .env(
            "HTTPS_PROXY",
            format!("http://{}", forward_proxy.local_addr().unwrap()),
        )
        .env_remove("https_proxy")
        .env_remove("no_proxy")
        .env_remove("NO_PROXY");

    let proxy = tokio::spawn(async move {
        let (stream, _) = forward_proxy.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut request = String::new();
        stream.read_line(&mut request).await.unwrap();
        assert_eq!(request, "CONNECT api.openai.com:443 HTTP/1.1\r\n");
        stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });

    let output = query(cmd).await;
    assert!(!output.status.success());
    tokio::time::timeout(TEST_DEADLINE, proxy)
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("genai"));
}

#[tokio::test]
async fn configured_ollama_model_completes_through_legacy_genai_endpoint() {
    let forward_proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cmd = cli();
    cmd.env("RLM_MODEL", "ollama::gemma3:270m")
        .env(
            "HTTP_PROXY",
            format!("http://{}", forward_proxy.local_addr().unwrap()),
        )
        .env_remove("http_proxy")
        .env_remove("no_proxy")
        .env_remove("NO_PROXY");
    let proxy = tokio::spawn(serve_chat(
        forward_proxy,
        "POST http://localhost:11434/api/chat HTTP/1.1\r\n",
        None,
        "gemma3:270m",
        Some(r#"{"message":{"content":"configured model response"},"done_reason":"stop"}"#),
    ));

    let output = query(cmd).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["data"]["response"], "configured model response");
    proxy.await.unwrap();
}

#[tokio::test]
async fn provider_errors_keep_query_content_out_of_cli_output() {
    const ANSWER_MARKER: &str = "fixture private answer";
    for service_builder in [false, true] {
        for (status, cause, include_content) in [
            ("400 Bad Request", "provider rejected the request", false),
            (
                "503 Service Unavailable",
                "provider rejected the request",
                false,
            ),
            ("200 OK", "provider returned an error", false),
            ("200 OK", "provider returned an error", true),
            ("201 Created", "provider returned an error", false),
            ("201 Created", "provider returned an error", true),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let mut cmd = cli();
            cmd.env("RUST_LOG", "trace");
            let (name, request_line, authorization, model) = if service_builder {
                cmd.env("RLM_MODEL", "ollama::gemma3:270m")
                    .env("HTTP_PROXY", url)
                    .env_remove("http_proxy")
                    .env_remove("no_proxy")
                    .env_remove("NO_PROXY");
                (
                    "genai",
                    "POST http://localhost:11434/api/chat HTTP/1.1\r\n",
                    None,
                    "gemma3:270m",
                )
            } else {
                cmd.env("RLM_PROVIDER", "proxy")
                    .env("LLM_PROXY_URL", url)
                    .env("LLM_PROXY_API_KEY", "proxy-fixture");
                (
                    "external_proxy_llm",
                    "POST /v1/chat/completions HTTP/1.1\r\n",
                    Some("Bearer proxy-fixture"),
                    "auto",
                )
            };
            let mut body = serde_json::json!({
                "error": format!("fixture prompt {ANSWER_MARKER} proxy-fixture")
            });
            if include_content {
                let message = serde_json::json!({"content": ANSWER_MARKER});
                body["message"] = message.clone();
                body["done_reason"] = "stop".into();
                body["choices"] = serde_json::json!([{"message": message}]);
            }
            let server = tokio::spawn(async move {
                serve_chat_response(
                    listener,
                    request_line,
                    authorization,
                    model,
                    status,
                    Some(&body.to_string()),
                )
                .await;
            });

            let output = query(cmd).await;
            assert!(!output.status.success());
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            if service_builder && status.starts_with('2') {
                assert!(stderr.contains(
                    "genai: provider returned a successful response carrying an error body (exact status unavailable)"
                ));
                assert!(!stderr.contains("200 OK"));
                assert!(!stderr.contains("201 Created"));
            } else {
                assert!(stderr.contains(&format!("{name}: {status}: {cause}")));
            }
            for marker in ["fixture prompt", ANSWER_MARKER, "proxy-fixture"] {
                assert!(!stderr.contains(marker));
                assert!(!stdout.contains(marker));
            }
            server.await.unwrap();
        }
    }
}

#[tokio::test]
async fn non_query_command_skips_provider_configuration() {
    let output = cli()
        .env("RLM_PROVIDER", "invalid-provider-fixture")
        .env("RUST_LOG", "warn")
        .args(["session", "create"])
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("invalid-provider-fixture"));
}

async fn serve_catalog(listener: &TcpListener, body: &str) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    assert_eq!(line, "GET /api/tags HTTP/1.1\r\n");
    loop {
        line.clear();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
    }
    stream
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn automatic_query_skips_ollama_without_selected_model() {
    let ollama = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cmd = cli();
    cmd.env("RLM_OLLAMA_ADDR", ollama.local_addr().unwrap().to_string())
        .env(
            "LLM_PROXY_URL",
            format!("http://{}", proxy.local_addr().unwrap()),
        );

    let output = async {
        tokio::join!(
            query(cmd),
            serve_catalog(&ollama, r#"{"models":[{"name":"another:latest"}]}"#),
            serve_chat(
                proxy,
                "POST /v1/chat/completions HTTP/1.1\r\n",
                None,
                "auto",
                Some(r#"{"choices":[{"message":{"content":"proxy response"}}]}"#),
            ),
        )
        .0
    };
    let output = tokio::time::timeout(TEST_DEADLINE, output).await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), ollama.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn automatic_query_falls_back_after_close_without_headers() {
    let ollama = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cmd = cli();
    cmd.env("RLM_OLLAMA_ADDR", ollama.local_addr().unwrap().to_string())
        .env(
            "LLM_PROXY_URL",
            format!("http://{}", proxy.local_addr().unwrap()),
        );

    let (output, (), ()) = tokio::time::timeout(TEST_DEADLINE, async {
        tokio::join!(
            query(cmd),
            async {
                serve_catalog(&ollama, r#"{"models":[{"model":"gemma3:270m"}]}"#).await;
                serve_chat(
                    ollama,
                    "POST /api/chat HTTP/1.1\r\n",
                    None,
                    "gemma3:270m",
                    None,
                )
                .await;
            },
            serve_chat(
                proxy,
                "POST /v1/chat/completions HTTP/1.1\r\n",
                None,
                "auto",
                Some(r#"{"choices":[{"message":{"content":"proxy response"}}]}"#),
            ),
        )
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["data"]["response"], "proxy response");
}

#[tokio::test]
async fn automatic_query_reports_proxy_config_error_only_if_reached() {
    check_deferred_config_error("LLM_PROXY_URL", "external_proxy_llm").await;
}

#[tokio::test]
async fn automatic_query_reports_openrouter_config_error_only_if_reached() {
    check_deferred_config_error("OPENROUTER_BASE_URL", "openrouter").await;
}

async fn check_deferred_config_error(url_var: &str, provider: &str) {
    for response in [
        Some(r#"{"message":{"content":"Ollama response"}}"#),
        None,
        Some(r#"{"message":{"content":""}}"#),
    ] {
        let ollama = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cmd = cli();
        cmd.env("RLM_OLLAMA_ADDR", ollama.local_addr().unwrap().to_string())
            .env(url_var, "invalid-provider-url");
        if provider == "openrouter" {
            cmd.env("OPENROUTER_API_KEY", "openrouter-fixture");
        }

        let (output, ()) = tokio::time::timeout(TEST_DEADLINE, async {
            tokio::join!(query(cmd), async {
                serve_catalog(&ollama, r#"{"models":[{"name":"gemma3:270m"}]}"#).await;
                serve_chat(
                    ollama,
                    "POST /api/chat HTTP/1.1\r\n",
                    None,
                    "gemma3:270m",
                    response,
                )
                .await;
            })
        })
        .await
        .unwrap();

        let stderr = String::from_utf8_lossy(&output.stderr);
        match response {
            None => assert!(
                !output.status.success() && stderr.contains(&format!("{provider}: invalid URL")),
                "{stderr}"
            ),
            Some(body) if body.contains("Ollama response") => {
                assert!(output.status.success(), "{stderr}");
                let result: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(result["data"]["response"], "Ollama response");
            }
            Some(_) => {
                assert!(
                    !output.status.success()
                        && stderr.contains("ollama: 200 OK: response has empty message content"),
                    "{stderr}"
                );
                assert!(!stderr.contains("invalid URL"), "{stderr}");
            }
        }
    }
}

#[tokio::test]
async fn authenticated_remote_overrides_require_https() {
    for (provider, url_var, model, host) in [
        (
            "openrouter",
            "OPENROUTER_BASE_URL",
            "fixture-model",
            "192.0.2.1",
        ),
        (
            "openrouter",
            "ANTHROPIC_BASE_URL",
            "anthropic/claude-fixture",
            "192.0.2.1",
        ),
        (
            "openrouter",
            "ANTHROPIC_BASE_URL",
            "anthropic/claude-fixture",
            "z.ai.invalid",
        ),
        ("proxy", "LLM_PROXY_URL", "fixture-model", "192.0.2.1"),
    ] {
        let mut cmd = cli();
        cmd.env("RLM_PROVIDER", provider)
            .env(url_var, format!("http://{host}"))
            .env("RLM_OPENROUTER_MODEL", model)
            .env("OPENROUTER_API_KEY", "openrouter-fixture")
            .env("ANTHROPIC_AUTH_TOKEN", "anthropic-fixture")
            .env("LLM_PROXY_API_KEY", "proxy-fixture");

        let output = query(cmd).await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success()
                && stderr.contains("must use HTTPS")
                && stderr.contains("outside loopback"),
            "{url_var} ({host}): {stderr}"
        );
    }
}

#[tokio::test]
async fn invalid_query_sessions_skip_discovery() {
    for (session_id, expected) in [
        ("invalid-session", "invalid"),
        ("01ARZ3NDEKTSV4RRFFQ69G5FAV", "Session not found"),
    ] {
        let mut cmd = cli();
        cmd.env("RLM_PROVIDER", "provider-discovery-fixture");
        let output = query_in_session(cmd, session_id).await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(stderr.contains(expected), "{stderr}");
        assert!(!stderr.contains("provider-discovery-fixture"), "{stderr}");
    }
}
