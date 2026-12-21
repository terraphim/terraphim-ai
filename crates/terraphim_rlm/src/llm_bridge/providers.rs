//! Provider selection for the RLM CLI.
//!
//! Automatic discovery tries Ollama when its catalog contains the selected
//! model, followed by configured OpenRouter and the configured proxy. Prompt
//! content and `RLM_ROUTER_STRATEGY` do not affect this order. With the default
//! features and previous default model, the pinned `terraphim_service` builder
//! on `main` already returned a GenAI client before prompt routing.
//!
use std::error::Error;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use genai::chat::{ChatMessage, ChatRequest};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use terraphim_config::Role;
use terraphim_config::llm_router::{LlmRouterConfig, RouterMode, RouterStrategy};
use terraphim_service::llm::{ChatOptions, LlmClient, build_llm_from_role};
use tracing::instrument::WithSubscriber;

use crate::error::{RlmError, RlmResult};

const DEFAULT_OLLAMA_MODEL: &str = "gemma3:270m";
const ATTEMPT_DEADLINE: Duration = Duration::from_secs(30);
const PROBE_DEADLINE: Duration = Duration::from_millis(300);

pub(crate) async fn from_environment(
    openrouter_api_key: impl FnOnce() -> Option<String>,
) -> RlmResult<Vec<Provider>> {
    let provider = std::env::var("RLM_PROVIDER").ok();
    let model = std::env::var("RLM_MODEL").ok();
    let mut ollama_addr = ([127, 0, 0, 1], 11434).into();
    if (provider.as_deref() == Some("ollama") || (provider.is_none() && model.is_none()))
        && let Ok(addr) = std::env::var("RLM_OLLAMA_ADDR")
    {
        ollama_addr = addr
            .parse()
            .map_err(|_| config_error("RLM_OLLAMA_ADDR must be a socket address"))?;
    }
    discover(
        provider.as_deref(),
        model,
        ollama_addr,
        std::env::var("LLM_PROXY_URL").ok(),
        openrouter_api_key,
    )
    .await
}

async fn discover(
    provider: Option<&str>,
    model: Option<String>,
    ollama_addr: SocketAddr,
    proxy_url: Option<String>,
    openrouter_api_key: impl FnOnce() -> Option<String>,
) -> RlmResult<Vec<Provider>> {
    // The requested model reaches the proxy provider too: a caller that asks
    // for `fastest` (or any other model the proxy understands, including its
    // own dynamic aliases) must not have it silently replaced by `auto`.
    let requested_model = model.clone();
    let proxy = |url| {
        HttpProvider::proxy(
            url,
            std::env::var("LLM_PROXY_API_KEY").ok(),
            requested_model.as_deref(),
        )
        .map(Provider::Http)
    };
    let ollama = || {
        HttpProvider::ollama(
            ollama_addr,
            model.as_deref().unwrap_or(DEFAULT_OLLAMA_MODEL),
        )
    };
    // A configured model keeps the original service model selection. The
    // discovery list applies only when neither a model nor a provider is pinned.
    let clients = match provider {
        Some("genai") => service_provider(model, true).into_iter().collect(),
        None if model.is_some() => service_provider(model, false).into_iter().collect(),
        Some("ollama") => vec![Provider::Http(ollama()?)],
        Some("openrouter") => HttpProvider::openrouter(openrouter_api_key())?
            .map(Provider::Http)
            .into_iter()
            .collect(),
        Some("proxy") => vec![proxy(
            proxy_url.unwrap_or_else(|| "http://127.0.0.1:3456".into()),
        )?],
        Some(provider) => {
            return Err(config_error(format!(
                "Unsupported RLM_PROVIDER {provider:?}; expected ollama, openrouter, genai, or proxy"
            )));
        }
        None => {
            let mut clients = Vec::new();
            let local = ollama()?;
            if local.ollama_ready().await {
                clients.push(Provider::Http(local));
            }
            match HttpProvider::openrouter(openrouter_api_key()) {
                Ok(client) => clients.extend(client.map(Provider::Http)),
                Err(error) => clients.push(Provider::ConfigError("openrouter", error)),
            }
            if let Some(url) = proxy_url {
                let client = proxy(url)
                    .unwrap_or_else(|error| Provider::ConfigError("external_proxy_llm", error));
                clients.push(client);
            }
            clients
        }
    };
    if clients.is_empty() {
        return Err(RlmError::LlmNotConfigured);
    }
    for client in &clients {
        log::info!("RLM LLM bridge configured with provider: {}", client.name());
    }
    Ok(clients)
}

fn service_provider(model: Option<String>, explicit: bool) -> Option<Provider> {
    let mut role = Role::new("rlm-auto");
    role.llm_enabled = true;
    if explicit {
        role.extra.insert("llm_provider".into(), json!("genai"));
    }
    if let Some(model) = &model {
        role.extra.insert("llm_model".into(), json!(model));
    }
    let strategy = match std::env::var("RLM_ROUTER_STRATEGY").as_deref() {
        Ok("cost_first") => RouterStrategy::CostFirst,
        Ok("balanced") => RouterStrategy::Balanced,
        Ok("static") => RouterStrategy::Static,
        _ => RouterStrategy::QualityFirst,
    };
    role.llm_router_enabled = true;
    role.llm_router_config = Some(LlmRouterConfig {
        enabled: true,
        strategy,
        mode: RouterMode::Library,
        ..Default::default()
    });
    let client = build_llm_from_role(&role)?;
    // The service trait returns only text and flattens GenAI errors. Keep
    // the builder's selection, but inspect the GenAI response before it is erased.
    if client.name() == "genai" {
        Some(Provider::GenAi(GenAiProvider {
            client: genai::Client::builder()
                .with_reqwest(genai_http_client())
                .build(),
            model: model.unwrap_or_else(|| "ollama/gemma3:270m".into()),
        }))
    } else {
        Some(Provider::Service(client))
    }
}

fn config_error(message: impl Into<String>) -> RlmError {
    RlmError::ConfigError {
        message: message.into(),
    }
}

pub(crate) enum Provider {
    Service(Arc<dyn LlmClient>),
    GenAi(GenAiProvider),
    Http(HttpProvider),
    ConfigError(&'static str, RlmError),
}

impl Provider {
    fn name(&self) -> &'static str {
        match self {
            Self::Service(client) => client.name(),
            Self::GenAi(_) => "genai",
            Self::Http(client) => client.name,
            Self::ConfigError(name, _) => name,
        }
    }
}

struct Failure {
    transport: bool,
    cause: String,
}

impl Failure {
    fn terminal(cause: impl Into<String>) -> Self {
        Self {
            transport: false,
            cause: cause.into(),
        }
    }

    fn http(error: reqwest::Error, awaiting_headers: bool) -> Self {
        let connecting = error.is_connect();
        let timed_out = error.is_timeout();
        let mut transport = timed_out;
        let mut refused = false;
        let mut source = error.source();
        while let Some(error) = source {
            if let Some(error) = error.downcast_ref::<std::io::Error>() {
                refused |= error.kind() == ErrorKind::ConnectionRefused;
                transport |= matches!(
                    error.kind(),
                    ErrorKind::ConnectionRefused
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::TimedOut
                        | ErrorKind::HostUnreachable
                        | ErrorKind::NetworkUnreachable
                        | ErrorKind::NetworkDown
                        | ErrorKind::BrokenPipe
                );
            }
            transport |= (connecting && error.to_string() == "dns error")
                || (awaiting_headers
                    && error
                        .downcast_ref::<hyper::Error>()
                        .is_some_and(hyper::Error::is_incomplete_message));
            source = error.source();
        }
        let cause = if timed_out {
            "provider deadline exceeded"
        } else if refused {
            "Connection refused"
        } else if error.is_decode() {
            "provider returned a malformed response"
        } else if transport {
            "provider connection failed"
        } else {
            "provider request failed"
        };
        Self {
            transport,
            cause: cause.into(),
        }
    }
}

pub(crate) async fn chat_completion(
    clients: &[Provider],
    messages: Vec<Value>,
    opts: ChatOptions,
) -> RlmResult<String> {
    if clients.is_empty() {
        return Err(RlmError::LlmNotConfigured);
    }

    let mut failures = Vec::new();
    for client in clients {
        let result = match client {
            Provider::ConfigError(name, error) => {
                // Keep the cause for an exhausted chain without attempting a request.
                failures.push(format!("{name}: {error}"));
                continue;
            }
            Provider::Http(client) => client.chat_completion(messages.clone(), opts.clone()).await,
            Provider::GenAi(client) => client.chat_completion(messages.clone(), opts.clone()).await,
            Provider::Service(client) => {
                // The service trait can erase transport errors. This path has
                // one selected backend, and its errors are surfaced directly.
                match tokio::time::timeout(
                    ATTEMPT_DEADLINE,
                    client.chat_completion(messages.clone(), opts.clone()),
                )
                .await
                {
                    Ok(result) => result.map_err(|_| Failure::terminal("provider request failed")),
                    Err(_) => Err(Failure::terminal("provider deadline exceeded")),
                }
            }
        };
        match result {
            Ok(response) if response.is_empty() => {
                failures.push(format!(
                    "{}: response has empty message content",
                    client.name()
                ));
                break;
            }
            Ok(response) => return Ok(response),
            Err(error) => {
                failures.push(format!("{}: {}", client.name(), error.cause));
                if !error.transport {
                    break;
                }
            }
        }
    }
    Err(RlmError::LlmCallFailed {
        message: failures.join("; "),
    })
}

fn genai_http_client() -> reqwest::Client {
    // genai's own default client, on a builder that also trusts the bundled
    // Mozilla roots, so that it works without a system CA store.
    genai::WebConfig::default()
        .apply_to_builder(terraphim_types::http_client::client_builder())
        .build()
        .expect("the genai HTTP client builds")
}

pub(crate) struct GenAiProvider {
    client: genai::Client,
    model: String,
}

impl GenAiProvider {
    const ERROR_BODY_CAUSE: &str =
        "provider returned a successful response carrying an error body (exact status unavailable)";

    async fn chat_completion(
        &self,
        messages: Vec<Value>,
        opts: ChatOptions,
    ) -> Result<String, Failure> {
        let messages = messages
            .iter()
            .filter_map(|message| {
                let content = message.get("content")?.as_str()?;
                Some(match message.get("role")?.as_str()? {
                    "system" => ChatMessage::system(content),
                    "assistant" => ChatMessage::assistant(content),
                    _ => ChatMessage::user(content),
                })
            })
            .collect();
        let mut options = genai::chat::ChatOptions::default().with_capture_raw_body(true);
        if let Some(max_tokens) = opts.max_tokens {
            options = options.with_max_tokens(max_tokens);
        }
        if let Some(temperature) = opts.temperature {
            options = options.with_temperature(f64::from(temperature));
        }
        // GenAI traces raw provider bodies. Disable its tracing for this request.
        let request = self
            .client
            .exec_chat(&self.model, ChatRequest::new(messages), Some(&options))
            .with_subscriber(tracing::Dispatch::none());
        let response = tokio::time::timeout(ATTEMPT_DEADLINE, request)
            .await
            .map_err(|_| Failure::terminal("provider deadline exceeded"))?
            .map_err(Self::failure)?;
        if response
            .captured_raw_body
            .as_ref()
            .is_some_and(|body| body.get("error").is_some())
        {
            return Err(Failure::terminal(Self::ERROR_BODY_CAUSE));
        }
        let content = response.content.joined_texts().unwrap_or_default();
        if content.is_empty() {
            return Err(Failure::terminal(
                "response has empty message content (exact status unavailable)",
            ));
        }
        Ok(content)
    }

    fn failure(error: genai::Error) -> Failure {
        use genai::webc::Error as WebError;

        match error {
            genai::Error::WebModelCall {
                webc_error: WebError::ResponseFailedStatus { status, .. },
                ..
            }
            | genai::Error::HttpError { status, .. } => {
                Failure::terminal(format!("{status}: provider rejected the request"))
            }
            genai::Error::ChatResponseGeneration { response_body, .. }
                if response_body.get("error").is_some() =>
            {
                Failure::terminal(Self::ERROR_BODY_CAUSE)
            }
            genai::Error::ChatResponseGeneration { .. }
            | genai::Error::WebModelCall {
                webc_error:
                    WebError::ResponseFailedInvalidJson { .. } | WebError::ResponseFailedNotJson { .. },
                ..
            } => Failure::terminal(
                "provider returned a malformed response (exact status unavailable)",
            ),
            _ => Failure::terminal("provider request failed"),
        }
    }
}

pub(crate) struct HttpProvider {
    http: Client,
    url: Url,
    name: &'static str,
    model: String,
    key: Option<String>,
}

impl HttpProvider {
    fn new(
        name: &'static str,
        base_url: &str,
        path: &str,
        model: &str,
        key: Option<String>,
    ) -> RlmResult<Self> {
        let mut url =
            Url::parse(base_url).map_err(|_| config_error(format!("{name}: invalid URL")))?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(config_error(format!(
                "{name}: expected an HTTP(S) base URL"
            )));
        }
        let loopback = url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        if key.is_some() && url.scheme() != "https" && !loopback {
            return Err(config_error(if name == "external_proxy_llm" {
                "LLM_PROXY_URL must use HTTPS with LLM_PROXY_API_KEY outside loopback".into()
            } else {
                format!("{name}: authenticated endpoints must use HTTPS outside loopback")
            }));
        }
        url.set_path(&format!("{}{path}", url.path().trim_end_matches('/')));
        let mut http = terraphim_types::http_client::client_builder()
            .redirect(reqwest::redirect::Policy::none());
        if name == "openrouter" {
            http = http.default_headers(HeaderMap::from_iter([
                (
                    HeaderName::from_static("http-referer"),
                    HeaderValue::from_static("https://terraphim.ai"),
                ),
                (
                    HeaderName::from_static("x-title"),
                    HeaderValue::from_static("Terraphim AI"),
                ),
            ]));
        }
        if loopback {
            http = http.no_proxy();
            if url.host_str() == Some("localhost") {
                http = http.resolve_to_addrs(
                    "localhost",
                    &[
                        (std::net::Ipv4Addr::LOCALHOST, 0).into(),
                        (std::net::Ipv6Addr::LOCALHOST, 0).into(),
                    ],
                );
            }
        }
        Ok(Self {
            http: http
                .build()
                .map_err(|error| config_error(error.to_string()))?,
            url,
            name,
            model: model.into(),
            key,
        })
    }

    fn ollama(addr: SocketAddr, model: &str) -> RlmResult<Self> {
        Self::new(
            "ollama",
            &format!("http://{addr}"),
            "/api/chat",
            model,
            None,
        )
    }

    async fn ollama_ready(&self) -> bool {
        let mut url = self.url.clone();
        url.set_path("/api/tags");
        let probe = async {
            let response = self.http.get(url).send().await?.error_for_status()?;
            let body: Value = response.json().await?;
            Ok::<_, reqwest::Error>(body["models"].as_array().is_some_and(|models| {
                models.iter().any(|model| {
                    ["name", "model"]
                        .iter()
                        .any(|field| model.get(field).and_then(Value::as_str) == Some(&self.model))
                })
            }))
        };
        matches!(
            tokio::time::timeout(PROBE_DEADLINE, probe).await,
            Ok(Ok(true))
        )
    }

    fn openrouter(key: Option<String>) -> RlmResult<Option<Self>> {
        let Some(mut key) = key.filter(|key| !key.is_empty()) else {
            return Ok(None);
        };
        let model = std::env::var("RLM_OPENROUTER_MODEL")
            .ok()
            .filter(|model| !model.is_empty())
            .unwrap_or_else(|| "meta-llama/llama-3.2-3b-instruct:free".into());
        let anthropic = model.starts_with("anthropic/") || model.contains("claude");
        let url = anthropic
            .then(|| std::env::var("ANTHROPIC_BASE_URL").ok())
            .flatten()
            .or_else(|| std::env::var("OPENROUTER_BASE_URL").ok())
            .unwrap_or_else(|| "https://openrouter.ai/api/v1".into());
        if anthropic
            && url.contains("z.ai")
            && let Ok(token) = std::env::var("ANTHROPIC_AUTH_TOKEN")
        {
            key = token;
        }
        Self::new("openrouter", &url, "/chat/completions", &model, Some(key)).map(Some)
    }

    /// The proxy provider addresses the local `terraphim-llm-proxy`.
    ///
    /// `url` is the **base** of the proxy: the provider appends
    /// `/v1/chat/completions` itself, so a URL that already ends in `/v1`
    /// produces `/v1/v1/chat/completions` and the proxy answers 404.
    ///
    /// `model` is the model the caller asked for. It defaults to `auto`, the
    /// proxy's own dynamic alias, and may equally be one of the proxy's other
    /// aliases (`fastest`, `cheapest`) or a concrete model id — the proxy
    /// resolves aliases per request from its measured latency.
    fn proxy(url: String, key: Option<String>, model: Option<&str>) -> RlmResult<Self> {
        let model = model
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .unwrap_or("auto");
        Self::new(
            "external_proxy_llm",
            &url,
            "/v1/chat/completions",
            model,
            key.filter(|key| !key.is_empty()),
        )
    }

    async fn chat_completion(
        &self,
        messages: Vec<Value>,
        opts: ChatOptions,
    ) -> Result<String, Failure> {
        let (body, content_path) = if self.name == "ollama" {
            (
                json!({
                    "model": self.model, "messages": messages, "stream": false,
                    "options": { "temperature": opts.temperature.unwrap_or(0.7), "num_predict": opts.max_tokens.unwrap_or(1024) }
                }),
                "/message/content",
            )
        } else {
            let (max_tokens, temperature) = if self.name == "openrouter" {
                (512, 0.2)
            } else {
                (1024, 0.7)
            };
            (
                json!({
                    "model": self.model, "messages": messages, "stream": false,
                    "max_tokens": opts.max_tokens.unwrap_or(max_tokens),
                    "temperature": opts.temperature.unwrap_or(temperature),
                }),
                "/choices/0/message/content",
            )
        };
        let mut request = self
            .http
            .post(self.url.clone())
            .timeout(ATTEMPT_DEADLINE)
            .json(&body);
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        let result = async {
            let response = request
                .send()
                .await
                .map_err(|error| Failure::http(error, true))?;
            let status = response.status();
            if !status.is_success() {
                return Err(Failure::terminal(format!(
                    "{status}: provider rejected the request"
                )));
            }
            let response: Value = response.json().await.map_err(|error| {
                let mut failure = Failure::http(error, false);
                failure.cause = format!("{status}: {}", failure.cause);
                failure
            })?;
            if response.get("error").is_some() {
                return Err(Failure::terminal(format!(
                    "{status}: provider returned an error"
                )));
            }
            match response.pointer(content_path).and_then(Value::as_str) {
                Some("") => Err(Failure::terminal(format!(
                    "{status}: response has empty message content"
                ))),
                Some(content) => Ok(content.to_owned()),
                None => Err(Failure::terminal(format!(
                    "{status}: response is missing message content"
                ))),
            }
        }
        .await;
        result.map_err(|mut failure| {
            failure.cause = self.redact_key(failure.cause);
            failure
        })
    }

    fn redact_key(&self, cause: String) -> String {
        match &self.key {
            Some(key) if !key.is_empty() => cause.replace(key, "[redacted]"),
            _ => cause,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    /// Linux only: there `SSL_CERT_FILE` and `SSL_CERT_DIR` select the CA
    /// store, so an empty directory stands in for a container without one.
    /// The test runs itself again as a child process with them set.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_genai_provider_builds_without_a_system_ca_store() {
        const CHILD: &str = "TERRAPHIM_TEST_NO_CA_STORE";
        if std::env::var_os(CHILD).is_none() {
            let empty = tempfile::tempdir().unwrap();
            let name = std::thread::current().name().unwrap().to_owned();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name])
                .env(CHILD, "1")
                .env("SSL_CERT_FILE", empty.path().join("missing.pem"))
                .env("SSL_CERT_DIR", empty.path())
                .status()
                .unwrap();
            assert!(status.success(), "the run without a CA store failed");
            return;
        }
        assert!(
            reqwest::Client::builder().build().is_err(),
            "the store is not empty, so this test proves nothing"
        );
        let provider = service_provider(Some("claude-haiku-5-5".into()), true);
        assert!(matches!(provider, Some(Provider::GenAi(_))));
    }

    fn reserved_refused_endpoint() -> std::net::TcpStream {
        // A merely bound socket drops incoming SYNs on Darwin. A connected
        // client's source port stays reserved and refuses new connections.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        drop(listener.accept().unwrap());
        client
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

    /// A fixture that reports the model the client asked for in the request body.
    async fn serve_completion_capturing_model() -> (String, JoinHandle<Option<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, "POST /v1/chat/completions HTTP/1.1\r\n");

            let mut content_length = 0usize;
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap();
                }
            }

            let mut body = vec![0u8; content_length];
            stream.read_exact(&mut body).await.unwrap();
            let body = String::from_utf8(body).unwrap();
            let model = serde_json::from_str::<Value>(&body).ok().and_then(|value| {
                value
                    .get("model")
                    .and_then(|model| model.as_str())
                    .map(str::to_owned)
            });

            let payload = r#"{"choices":[{"message":{"content":"working provider"}}]}"#;
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
            model
        });
        (url, server)
    }

    /// The model a caller asks for must reach the proxy verbatim: the proxy
    /// resolves its own dynamic aliases (`fastest`, `auto`, `cheapest`) per
    /// request, so a hard-coded `auto` silently overrides the caller's choice.
    #[tokio::test]
    async fn proxy_provider_sends_the_requested_model() {
        const CHILD: &str = "RLM_PROXY_MODEL_TEST_CHILD";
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

        async fn observed_model(requested: Option<&str>) -> Option<String> {
            let (url, server) = serve_completion_capturing_model().await;
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            command
                .arg("--exact")
                .arg(
                    concat!(module_path!(), "::proxy_provider_sends_the_requested_model")
                        .trim_start_matches("terraphim_rlm::"),
                )
                .env(CHILD, "1")
                .env("RLM_PROVIDER", "proxy")
                .env("LLM_PROXY_URL", url)
                .env("OPENROUTER_API_KEY", "upstream-fixture")
                .env("LLM_PROXY_API_KEY", "test-fixture")
                .kill_on_drop(true);
            match requested {
                Some(model) => {
                    command.env("RLM_MODEL", model);
                }
                None => {
                    command.env_remove("RLM_MODEL");
                }
            }
            let status = command.status().await.unwrap();
            assert!(status.success());
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap()
        }

        assert_eq!(
            observed_model(Some("fastest")).await.as_deref(),
            Some("fastest"),
            "the requested model must reach the proxy"
        );
        assert_eq!(
            observed_model(None).await.as_deref(),
            Some("auto"),
            "without a requested model the proxy keeps its own alias"
        );
        assert_eq!(
            observed_model(Some("   ")).await.as_deref(),
            Some("auto"),
            "a blank model falls back to the proxy's own alias"
        );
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
            None,
            reserved_refused_endpoint().local_addr().unwrap(),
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
        let socket = reserved_refused_endpoint();
        let clients = discover(None, None, socket.local_addr().unwrap(), None, || {
            Some("test-fixture".into())
        })
        .await
        .unwrap();
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].name(), "openrouter");
    }

    #[tokio::test]
    async fn chat_falls_back_after_transport_failure() {
        let socket = reserved_refused_endpoint();
        let (url, server) = serve_completion().await;
        let clients = [
            Provider::Http(
                HttpProvider::ollama(socket.local_addr().unwrap(), DEFAULT_OLLAMA_MODEL).unwrap(),
            ),
            Provider::Http(HttpProvider::proxy(url, None, None).unwrap()),
        ];
        let response = chat_completion(&clients, vec![], chat_options())
            .await
            .unwrap();
        assert_eq!(response, "working provider");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn openrouter_rejection_stops_before_proxy() {
        let rejected = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", rejected.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = rejected.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, "POST /chat/completions HTTP/1.1\r\n");
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 8\r\nConnection: close\r\n\r\nbad auth").await.unwrap();
        });

        let unavailable = reserved_refused_endpoint();
        let addr = unavailable.local_addr().unwrap();
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let clients = [
            Provider::Http(HttpProvider::ollama(addr, DEFAULT_OLLAMA_MODEL).unwrap()),
            Provider::Http(
                HttpProvider::new("openrouter", &url, "/chat/completions", "fixture", None)
                    .unwrap(),
            ),
            Provider::Http(
                HttpProvider::proxy(
                    format!("http://{}", proxy.local_addr().unwrap()),
                    None,
                    None,
                )
                .unwrap(),
            ),
        ];
        let error = chat_completion(&clients, vec![], chat_options())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("ollama:") && error.contains("Connection refused"),
            "{error}"
        );
        assert!(
            error.contains("openrouter: 401 Unauthorized: provider rejected the request"),
            "{error}"
        );
        server.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), proxy.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn exhausted_transport_errors_keep_each_provider_and_cause() {
        let socket = reserved_refused_endpoint();
        let addr = socket.local_addr().unwrap();
        let clients = [
            Provider::Http(HttpProvider::ollama(addr, DEFAULT_OLLAMA_MODEL).unwrap()),
            Provider::Http(HttpProvider::proxy(format!("http://{addr}"), None, None).unwrap()),
        ];
        let error = chat_completion(&clients, vec![], chat_options())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("ollama:") && error.contains("external_proxy_llm:"),
            "{error}"
        );
        assert_eq!(error.matches("Connection refused").count(), 2, "{error}");
    }

    #[test]
    fn proxy_credentials_require_tls_outside_loopback() {
        let key = || Some("test-fixture".into());
        assert!(HttpProvider::proxy("http://192.0.2.1".into(), key(), None).is_err());
        assert!(HttpProvider::proxy("https://192.0.2.1".into(), key(), None).is_ok());
        assert!(HttpProvider::proxy("http://[::1]:3456".into(), key(), None).is_ok());
        assert!(HttpProvider::proxy("http://192.0.2.1".into(), None, None).is_ok());
        assert!(HttpProvider::proxy("http://[::1]:3456".into(), key(), Some("fastest")).is_ok());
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
            .env("OPENROUTER_API_KEY", "upstream-fixture")
            .env("LLM_PROXY_API_KEY", "test-fixture")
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
