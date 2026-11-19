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
        .env_remove("LLM_PROXY_URL")
        .env_remove("LLM_PROXY_API_KEY")
        .env("RLM_SKIP_OP", "1")
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

async fn query(mut cmd: Command) -> std::process::Output {
    let mut child = cmd
        .args(["query", "--session-id", "auto"])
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
    response: &str,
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

    stream.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
        response.len()
    ).as_bytes()).await.unwrap();
}

#[tokio::test]
async fn query_discovers_authenticated_proxy_when_ollama_stalls() {
    let ollama = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cmd = cli();
    cmd.env("RLM_OLLAMA_ADDR", ollama.local_addr().unwrap().to_string())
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
        r#"{"choices":[{"message":{"content":"automatic proxy response"}}]}"#,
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
        r#"{"message":{"content":"configured model response"},"done_reason":"stop"}"#,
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
