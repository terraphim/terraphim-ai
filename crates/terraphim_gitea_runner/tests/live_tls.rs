//! Live TLS: the runner's real HTTP client reaches a real Gitea over HTTPS.
//!
//! `ReqwestRunnerClient` uses reqwest with rustls and the webpki root store.
//! This test sends a `Register` call with a token that cannot be valid to
//! the Gitea instance in `TERRAPHIM_LIVE_TLS_GITEA_URL` (default
//! `https://git.terraphim.cloud`). Registration is refused, so nothing is
//! created on the server. What the test checks is how the call fails: an
//! HTTP response from Gitea's runner service proves the TLS handshake and
//! certificate verification succeeded. A transport failure (`request
//! failed`), such as an unknown issuer or a handshake error, fails the test.
//!
//! Needs network access, so it is ignored by default:
//!
//!     cargo test -p terraphim_gitea_runner --test live_tls -- --ignored

use terraphim_gitea_runner::client::{GiteaRunnerClient, ReqwestRunnerClient};
use terraphim_gitea_runner::types::RegisterRequest;

#[tokio::test]
#[ignore = "requires network access to a Gitea instance over HTTPS"]
async fn runner_client_completes_a_tls_handshake_with_gitea() {
    let url = std::env::var("TERRAPHIM_LIVE_TLS_GITEA_URL")
        .unwrap_or_else(|_| "https://git.terraphim.cloud".to_string());
    assert!(url.starts_with("https://"), "{url} must be an https URL");

    let client = ReqwestRunnerClient::new(&url);
    let err = client
        .register(RegisterRequest {
            token: "terraphim-live-tls-test-not-a-registration-token".to_string(),
            name: "terraphim-live-tls-test".to_string(),
            version: "0.0.0".to_string(),
            labels: vec![],
        })
        .await
        .expect_err("a made-up registration token must be refused");

    let message = err.to_string();
    assert!(
        !message.contains("request failed"),
        "the TLS connection to {url} failed: {message}"
    );
    // Gitea answers an unknown registration token with HTTP 500 and this
    // Connect error message: the request reached its handler.
    assert!(
        message.contains("Register: HTTP ")
            && message.contains("runner registration token not found"),
        "expected Gitea to refuse the token, got: {message}"
    );
}
