//! Measured token usage for one assistant reply.
//!
//! The counts arrive with the client that stores the reply. They are kept as a
//! context item tagged with a format marker, so a stored conversation can be
//! read back with its totals without changing the shared message type.

use serde::{Deserialize, Serialize};
use terraphim_types::{ContextItem, ContextType};

/// The metadata marker that identifies a stored token usage item.
const USAGE_FORMAT: &str = "terraphim.token-usage.v1";

/// The largest count a stored reply may claim; no provider reports more.
const MAX_TOKENS: u64 = u32::MAX as u64;

/// Provider-measured token counts for one assistant reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TokenUsage {
    /// Tokens the provider counted for the request.
    pub(crate) input_tokens: u64,
    /// Tokens the provider counted for the reply.
    pub(crate) output_tokens: u64,
}

/// Keep the measured counts with the assistant message, outside the model history.
pub(crate) fn stored_usage(usage: &TokenUsage) -> crate::error::Result<ContextItem> {
    if usage.input_tokens > MAX_TOKENS || usage.output_tokens > MAX_TOKENS {
        return Err(invalid_usage());
    }
    Ok(ContextItem {
        id: uuid::Uuid::new_v4().to_string(),
        context_type: ContextType::External,
        title: "Measured token usage".to_string(),
        summary: None,
        content: serde_json::to_string(usage).map_err(|_| invalid_usage())?,
        metadata: [("format".into(), USAGE_FORMAT.into())].into(),
        created_at: chrono::Utc::now(),
        relevance_score: None,
    })
}

fn invalid_usage() -> crate::error::ApiError {
    crate::error::ApiError(
        axum::http::StatusCode::BAD_REQUEST,
        anyhow::anyhow!("Invalid measured token usage."),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_reply_keeps_its_measured_counts() {
        let stored = stored_usage(&TokenUsage {
            input_tokens: 12,
            output_tokens: 34,
        })
        .expect("a measured reply is stored");
        assert_eq!(
            stored.metadata.get("format").map(String::as_str),
            Some(USAGE_FORMAT)
        );
        assert_eq!(stored.content, r#"{"input_tokens":12,"output_tokens":34}"#);
    }

    #[test]
    fn an_implausible_count_is_rejected() {
        let error = stored_usage(&TokenUsage {
            input_tokens: MAX_TOKENS + 1,
            output_tokens: 0,
        })
        .expect_err("an implausible count is not stored");
        assert_eq!(error.0, axum::http::StatusCode::BAD_REQUEST);
    }
}
