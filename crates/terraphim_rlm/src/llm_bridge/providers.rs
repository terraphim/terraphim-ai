use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use terraphim_config::Role;
use terraphim_service::llm::{ChatOptions, LlmClient, SummarizeOptions, build_llm_from_role};
use terraphim_service::{Result as ServiceResult, ServiceError};

use crate::error::{RlmError, RlmResult};

type Client = Arc<dyn LlmClient>;

pub(crate) async fn from_environment(
    openrouter_api_key: impl FnOnce() -> Option<String>,
) -> RlmResult<Vec<Client>> {
    discover(
        std::env::var("RLM_PROVIDER").ok().as_deref(),
        ([127, 0, 0, 1], 11434).into(),
        std::env::var("LLM_PROXY_URL").ok(),
        openrouter_api_key,
    )
    .await
}

async fn discover(
    provider: Option<&str>,
    ollama_addr: SocketAddr,
    proxy_url: Option<String>,
    openrouter_api_key: impl FnOnce() -> Option<String>,
) -> RlmResult<Vec<Client>> {
    let mut clients = Vec::new();
    if let Some(provider) = provider {
        let client = match provider {
            "ollama" | "genai" => build_provider(provider, ollama_addr, None),
            "openrouter" => build_provider(provider, ollama_addr, openrouter_api_key()),
            "proxy" => Some(Arc::new(ProxyLlmClient::new(
                proxy_url.unwrap_or_else(|| "http://127.0.0.1:3456".into()),
                std::env::var("OPENROUTER_API_KEY").ok(),
            )?) as Client),
            _ => {
                return Err(RlmError::ConfigError {
                    message: format!(
                        "Unsupported RLM_PROVIDER {provider:?}; expected ollama, openrouter, genai, or proxy"
                    ),
                });
            }
        };
        clients.extend(client);
    } else {
        if matches!(
            tokio::time::timeout(
                Duration::from_millis(300),
                tokio::net::TcpStream::connect(ollama_addr),
            )
            .await,
            Ok(Ok(_))
        ) {
            clients.extend(build_provider("ollama", ollama_addr, None));
        }
        clients.extend(build_provider(
            "openrouter",
            ollama_addr,
            openrouter_api_key(),
        ));
        if let Some(url) = proxy_url {
            clients.push(Arc::new(ProxyLlmClient::new(
                url,
                std::env::var("OPENROUTER_API_KEY").ok(),
            )?));
        }
    }

    if clients.is_empty() {
        return Err(RlmError::LlmNotConfigured);
    }
    for client in &clients {
        log::info!("RLM LLM bridge configured with provider: {}", client.name());
    }
    Ok(clients)
}

fn build_provider(provider: &str, ollama_addr: SocketAddr, key: Option<String>) -> Option<Client> {
    let model = std::env::var("RLM_MODEL")
        .ok()
        .filter(|model| !model.is_empty());
    let mut role = Role::new("rlm-auto".to_string());
    role.llm_enabled = true;
    role.extra.insert("llm_provider".into(), json!(provider));

    match provider {
        "openrouter" => {
            role.llm_api_key = key.filter(|key| !key.is_empty());
            role.llm_api_key.as_ref()?;
            role.llm_model = Some(
                std::env::var("RLM_OPENROUTER_MODEL")
                    .ok()
                    .filter(|model| !model.is_empty())
                    .unwrap_or_else(|| "meta-llama/llama-3.2-3b-instruct:free".into()),
            );
        }
        "ollama" => {
            role.extra.insert(
                "llm_model".into(),
                json!(model.unwrap_or_else(|| "gemma3:270m".into())),
            );
            role.extra.insert(
                "llm_base_url".into(),
                json!(format!("http://{ollama_addr}")),
            );
        }
        _ => role.llm_model = model,
    }

    // The service builder can substitute Ollama for OpenRouter if construction
    // fails. Keep the selected provider set explicit at the RLM boundary.
    build_llm_from_role(&role).filter(|client| client.name() == provider)
}

pub(crate) async fn chat_completion(
    clients: &[Client],
    messages: Vec<Value>,
    opts: ChatOptions,
) -> RlmResult<String> {
    let Some((last, preferred)) = clients.split_last() else {
        return Err(RlmError::LlmNotConfigured);
    };

    for client in preferred {
        match client.chat_completion(messages.clone(), opts.clone()).await {
            Ok(response) => return Ok(response),
            Err(error) => log::warn!("RLM provider {} failed: {error}", client.name()),
        }
    }

    last.chat_completion(messages, opts)
        .await
        .map_err(|error| RlmError::LlmCallFailed {
            message: error.to_string(),
        })
}

struct ProxyLlmClient {
    http: reqwest::Client,
    base_url: String,
    key: Option<String>,
}

impl ProxyLlmClient {
    fn new(base_url: String, key: Option<String>) -> RlmResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|error| RlmError::ConfigError {
                message: error.to_string(),
            })?;
        Ok(Self {
            http,
            base_url,
            key: key.filter(|key| !key.is_empty()),
        })
    }
}

#[async_trait::async_trait]
impl LlmClient for ProxyLlmClient {
    fn name(&self) -> &'static str {
        "external_proxy_llm"
    }

    async fn summarize(&self, content: &str, opts: SummarizeOptions) -> ServiceResult<String> {
        self.chat_completion(
            vec![json!({
                "role": "user",
                "content": format!("Summarize in {} characters or less:\n\n{content}", opts.max_length),
            })],
            ChatOptions {
                max_tokens: Some(opts.max_length.min(1024) as u32),
                temperature: Some(0.3),
            },
        )
        .await
    }

    async fn chat_completion(
        &self,
        messages: Vec<Value>,
        opts: ChatOptions,
    ) -> ServiceResult<String> {
        let url = format!(
            "{}/v1/chat/completions",
            self.base_url.trim_end_matches('/')
        );
        let mut request = self.http.post(url).json(&json!({
            "model": "auto",
            "messages": messages,
            "max_tokens": opts.max_tokens.unwrap_or(1024),
            "temperature": opts.temperature.unwrap_or(0.7),
        }));
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        let response: Value = async { request.send().await?.error_for_status()?.json().await }
            .await
            .map_err(|error| {
                ServiceError::Config(format!("Proxy chat completion failed: {error}"))
            })?;

        response["choices"][0]["message"]["content"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ServiceError::Config("Proxy response is missing message content".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpSocket};
    use tokio::task::JoinHandle;

    fn bound_without_listener() -> TcpSocket {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
        socket
    }

    async fn serve_completion() -> (String, JoinHandle<Option<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, "POST /v1/chat/completions HTTP/1.1\r\n");

            let mut authorization = None;
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("authorization") {
                    authorization = Some(value.trim().to_owned());
                }
            }

            let body = r#"{"choices":[{"message":{"content":"working provider"}}]}"#;
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
            authorization
        });
        (url, server)
    }

    fn chat_options() -> ChatOptions {
        ChatOptions {
            max_tokens: Some(32),
            temperature: None,
        }
    }

    #[tokio::test]
    async fn explicit_provider_skips_other_providers() {
        let clients = discover(
            Some("ollama"),
            bound_without_listener().local_addr().unwrap(),
            Some("http://127.0.0.1:3456".into()),
            || panic!("explicit Ollama must skip OpenRouter discovery"),
        )
        .await
        .unwrap();
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].name(), "ollama");
    }

    #[tokio::test]
    async fn discovery_skips_unreachable_ollama() {
        let socket = bound_without_listener();
        let clients = discover(None, socket.local_addr().unwrap(), None, || {
            Some("test-fixture".into())
        })
        .await
        .unwrap();
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].name(), "openrouter");
    }

    #[tokio::test]
    async fn chat_falls_back_after_transport_failure() {
        let socket = bound_without_listener();
        let (url, server) = serve_completion().await;
        let clients = [
            build_provider("ollama", socket.local_addr().unwrap(), None).unwrap(),
            Arc::new(ProxyLlmClient::new(url, None).unwrap()),
        ];
        let response = chat_completion(&clients, vec![], chat_options())
            .await
            .unwrap();
        assert_eq!(response, "working provider");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_sends_bearer_authorization() {
        const CHILD: &str = "RLM_PROXY_AUTH_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let clients =
                from_environment(|| panic!("explicit proxy must skip OpenRouter discovery"))
                    .await
                    .unwrap();
            assert_eq!(clients.len(), 1);
            assert_eq!(clients[0].name(), "external_proxy_llm");
            let response = chat_completion(&clients, vec![], chat_options())
                .await
                .unwrap();
            assert_eq!(response, "working provider");
            return;
        }

        let (url, server) = serve_completion().await;
        let status = tokio::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(
                concat!(module_path!(), "::proxy_sends_bearer_authorization")
                    .trim_start_matches("terraphim_rlm::"),
            )
            .env(CHILD, "1")
            .env("RLM_PROVIDER", "proxy")
            .env("LLM_PROXY_URL", url)
            .env("OPENROUTER_API_KEY", "test-fixture")
            .kill_on_drop(true)
            .status()
            .await
            .unwrap();
        assert!(status.success());
        let authorization = tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(authorization.as_deref(), Some("Bearer test-fixture"));
    }
}
