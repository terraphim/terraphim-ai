use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
#[cfg(feature = "schema")]
use schemars::schema_for;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::sync::broadcast::Sender;

use crate::AppState;
use crate::config_plane::{self, ConfigWriteLock};
use crate::selection_sync::CommitError;
use terraphim_config::Config;
use terraphim_persistence::Persistable;
use terraphim_rolegraph::RoleGraph;
use terraphim_rolegraph::magic_unpair;
use terraphim_service::{TerraphimService, llm};
use terraphim_types::{Document, IndexedDocument, SearchQuery};
use terraphim_types::{NormalizedTermValue, RoleName};

use crate::error::{Result, Status};
pub type SearchResultsStream = Sender<IndexedDocument>;

/// Response body of the [`health`] readiness probe.
///
/// Deterministic JSON contract so integration test harnesses (and Tauri
/// parity checks) can parse the body rather than only assert the status code:
/// `{"status":"ok"}`. Guards the contract requested by issue #3010.
#[derive(Debug, Serialize)]
pub struct HealthResponse {
    /// Readiness state of the server. Always `"ok"` while the router serves.
    pub status: &'static str,
}

/// Readiness probe.
///
/// Returns HTTP 200 with a fixed JSON body `{"status":"ok"}` and
/// `Content-Type: application/json` once the Axum router is serving requests.
///
/// Used by integration tests to wait for startup instead of a fixed `sleep`.
pub(crate) async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

#[cfg(test)]
mod health_tests {
    use super::*;

    /// AC #3010: the readiness body serialises to exactly `{"status":"ok"}`.
    ///
    /// Locks the JSON contract so a regression to free-form text (e.g. the
    /// historical plain `"OK"`) or an added/renamed field fails this test.
    #[test]
    fn health_serialises_to_fixed_json_status_ok() {
        let body = serde_json::to_string(&HealthResponse { status: "ok" })
            .expect("HealthResponse must serialise");
        assert_eq!(body, r#"{"status":"ok"}"#);
    }

    /// AC #3010: the handler returns the canonical body with `status == "ok"`.
    #[tokio::test]
    async fn health_handler_returns_json_status_ok() {
        let Json(payload) = health().await;
        assert_eq!(payload.status, "ok");
    }
}

/// Response for creating a document
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CreateDocumentResponse {
    /// Status of the document creation
    pub status: Status,
    /// The id of the document that was successfully created
    pub id: String,
}

/// Creates index of the document for each rolegraph
pub(crate) async fn create_document(
    State(app_state): State<AppState>,
    Json(document): Json<Document>,
) -> Result<Json<CreateDocumentResponse>> {
    log::debug!("create_document");
    let mut terraphim_service = TerraphimService::new(app_state.config_state.clone());
    let document = terraphim_service.create_document(document).await?;
    Ok(Json(CreateDocumentResponse {
        status: Status::Success,
        id: document.id,
    }))
}

// TODO: Is this still needed now that we have search?
pub(crate) async fn _list_documents(
    State(rolegraph): State<Arc<Mutex<RoleGraph>>>,
) -> impl IntoResponse {
    let rolegraph = rolegraph.lock().await.clone();
    log::debug!("{rolegraph:?}");

    (StatusCode::OK, Json("Ok"))
}

/// Response envelope returned by the document search endpoints.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SearchResponse {
    /// Status of the search
    pub status: Status,
    /// Vector of results which matched the query
    pub results: Vec<Document>,
    /// The number of documents that match the search query
    pub total: usize,
}

/// Search for documents in all Terraphim graphs defined in the config via GET params
pub(crate) async fn search_documents(
    Extension(_tx): Extension<SearchResultsStream>,
    State(app_state): State<AppState>,
    search_query: Query<SearchQuery>,
) -> Result<Json<SearchResponse>> {
    log::debug!("search_document called with {:?}", search_query);

    let mut terraphim_service = TerraphimService::new(app_state.config_state);
    let results = terraphim_service.search(&search_query.0).await?;
    let total = results.len();

    Ok(Json(SearchResponse {
        status: Status::Success,
        results,
        total,
    }))
}

/// Search for documents in all Terraphim graphs defined in the config via POST body
pub(crate) async fn search_documents_post(
    Extension(_tx): Extension<SearchResultsStream>,
    State(app_state): State<AppState>,
    search_query: Json<SearchQuery>,
) -> Result<Json<SearchResponse>> {
    log::debug!("POST Searching documents with query: {search_query:?}");

    let mut terraphim_service = TerraphimService::new(app_state.config_state);
    let results = terraphim_service.search(&search_query).await?;
    let total = results.len();

    if total == 0 {
        log::debug!("No documents found");
    } else {
        log::debug!("Found {total} documents");
    }

    Ok(Json(SearchResponse {
        status: Status::Success,
        results,
        total,
    }))
}

/// Response type for showing the config
///
/// This is also used when updating the config
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ConfigResponse {
    /// Status of the config fetch
    pub status: Status,
    /// The config
    pub config: Config,
}

/// Serialise `config` as a [`ConfigResponse`]-shaped body with every secret
/// redacted, and attach its `ETag`.
fn redacted_config_response(
    config: &Config,
) -> std::result::Result<Response, config_plane::Rejection> {
    let etag = config_plane::config_etag(config).map_err(internal_error)?;
    let mut redacted = serde_json::to_value(config).map_err(internal_error)?;
    config_plane::redact_in_place(&mut redacted);
    let body = serde_json::json!({ "status": Status::Success, "config": redacted });
    let mut response = Json(body).into_response();
    let etag = HeaderValue::from_str(&etag).map_err(internal_error)?;
    response.headers_mut().insert(header::ETAG, etag);
    Ok(response)
}

fn internal_error(error: impl std::fmt::Display) -> config_plane::Rejection {
    log::error!("config serialisation failed: {error}");
    config_plane::reject(
        StatusCode::INTERNAL_SERVER_ERROR,
        "config serialisation failed",
    )
}

/// Both role pointers must name a configured role.
fn validate_config(config: &Config) -> std::result::Result<(), String> {
    for (field, role) in [
        ("selected_role", &config.selected_role),
        ("default_role", &config.default_role),
    ] {
        if !config.roles.contains_key(role) {
            return Err(format!(
                "{field} `{role}` is not one of the configured roles"
            ));
        }
    }
    Ok(())
}

/// Re-check, under the in-memory config lock, that the config is still the
/// one `If-Match` was checked against: a 412 otherwise.
fn ensure_unchanged(
    current: &Config,
    expected_etag: &str,
) -> std::result::Result<(), config_plane::Rejection> {
    let current_etag = config_plane::config_etag(current).map_err(internal_error)?;
    if current_etag != expected_etag {
        return Err(
            config_plane::precondition_response(config_plane::Precondition::Stale)
                .map(Box::new)
                .unwrap_or_else(|| internal_error("precondition")),
        );
    }
    Ok(())
}

/// A failed write to the host's shared selection: a 500 that leaves the
/// running configuration unchanged.
fn selection_write_failed(error: &std::io::Error) -> config_plane::Rejection {
    log::error!("Failed to write the shared role selection, config unchanged: {error}");
    config_plane::reject(
        StatusCode::INTERNAL_SERVER_ERROR,
        "failed to persist the role selection; the running configuration is unchanged",
    )
}

/// Validate `candidate`, persist it, and only then make it the in-memory
/// config. The caller holds the config write lock and has already checked
/// `If-Match` against `expected_etag`. The in-memory config lock is taken
/// first and held across the ETag re-check, the save and the swap, so a
/// change made outside the config plane is neither overwritten in memory nor
/// shadowed on disk by a candidate that is then rejected with 412.
///
/// A changed role is also written to the host's shared selection
/// (ADR-3756 revision 2), which takes precedence over the Config's own
/// `selected_role`: first, so that a failure there persists nothing. If the
/// Config then fails to persist, the role is put back unless another process
/// has chosen one since, with one known window (terraphim-ai#3775; see
/// [`crate::selection_sync::SharedSelection::restore`]).
async fn persist_then_swap(
    app_state: &AppState,
    candidate: Config,
    expected_etag: &str,
) -> std::result::Result<Response, config_plane::Rejection> {
    validate_config(&candidate)
        .map_err(|message| config_plane::reject(StatusCode::BAD_REQUEST, &message))?;

    let mut current = app_state.config_state.config.lock().await;
    ensure_unchanged(&current, expected_etag)?;

    let changed_role =
        (candidate.selected_role != current.selected_role).then_some(&candidate.selected_role);
    match app_state
        .selection
        .commit_with_role(changed_role, candidate.save())
        .await
    {
        Ok(()) => {}
        Err(CommitError::Selection(error)) => return Err(selection_write_failed(&error)),
        Err(CommitError::Persist(error)) => {
            log::error!("Failed to persist configuration, in-memory config unchanged: {error:?}");
            return Err(config_plane::reject(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to persist configuration; the running configuration is unchanged",
            ));
        }
    }
    *current = candidate;
    log::info!("Configuration persisted and applied");
    redacted_config_response(&current)
}

/// Make `candidate`'s role the host's selection and the in-memory one. Only
/// the shared selection's role record is written: the persisted Config is
/// not rewritten for a role change, because that whole-record rewrite lost
/// concurrent edits of its other fields (ADR-3756 revision 2, decision Q2).
/// Locking and the ETag re-check are as in [`persist_then_swap`].
async fn select_then_swap(
    app_state: &AppState,
    candidate: Config,
    expected_etag: &str,
) -> std::result::Result<Response, config_plane::Rejection> {
    validate_config(&candidate)
        .map_err(|message| config_plane::reject(StatusCode::BAD_REQUEST, &message))?;

    let mut current = app_state.config_state.config.lock().await;
    ensure_unchanged(&current, expected_etag)?;
    app_state
        .selection
        .set_role(&candidate.selected_role)
        .map_err(|error| selection_write_failed(&error))?;
    current.selected_role = candidate.selected_role;
    log::info!("Selected role `{}` applied", current.selected_role);
    redacted_config_response(&current)
}

/// Snapshot the in-memory config and enforce `If-Match` against it.
async fn snapshot_matching(
    app_state: &AppState,
    headers: &HeaderMap,
) -> std::result::Result<(Config, String), config_plane::Rejection> {
    let current = app_state.config_state.config.lock().await.clone();
    let etag = config_plane::config_etag(&current).map_err(internal_error)?;
    if let Some(rejection) =
        config_plane::precondition_response(config_plane::check_if_match(headers, &etag))
    {
        return Err(Box::new(rejection));
    }
    Ok((current, etag))
}

/// API handler for Terraphim Config. Secrets are redacted; the `ETag`
/// header identifies the version for a later `If-Match` write.
pub(crate) async fn get_config(State(app_state): State<AppState>) -> Response {
    log::debug!("Called API endpoint get_config");
    let config = app_state.config_state.config.lock().await.clone();
    redacted_config_response(&config).unwrap_or_else(|response| *response)
}

/// API handler for Terraphim Config update.
///
/// Requires `If-Match` (428 if missing, 412 if stale). Secret fields sent as
/// `"[REDACTED]"` keep the stored value; a marker with nothing stored is a
/// 400. The new config is validated (400), persisted (500 on failure, memory
/// unchanged) and only then swapped in.
pub(crate) async fn update_config(
    State(app_state): State<AppState>,
    Extension(write_lock): Extension<ConfigWriteLock>,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> Response {
    log::info!("Updating configuration");
    let _writer = write_lock.lock().await;
    let result = async {
        let (current, etag) = snapshot_matching(&app_state, &headers).await?;
        let stored = serde_json::to_value(&current).map_err(internal_error)?;
        config_plane::resolve_redacted(&mut body, &stored)
            .map_err(|error| config_plane::reject(StatusCode::BAD_REQUEST, &error.to_string()))?;
        let candidate: Config = serde_json::from_value(body).map_err(|error| {
            config_plane::reject(
                StatusCode::UNPROCESSABLE_ENTITY,
                &format!("invalid config: {error}"),
            )
        })?;
        persist_then_swap(&app_state, candidate, &etag).await
    }
    .await;
    result.unwrap_or_else(|response| *response)
}

/// Returns JSON Schema for Terraphim Config
#[cfg(feature = "schema")]
pub(crate) async fn get_config_schema() -> Json<Value> {
    let schema = schema_for!(Config);
    Json(serde_json::to_value(&schema).expect("schema serialization"))
}

/// Returns JSON Schema for Terraphim Config (placeholder when schema feature disabled)
#[cfg(not(feature = "schema"))]
pub(crate) async fn get_config_schema() -> Json<Value> {
    Json(serde_json::json!({
        "error": "Schema generation not available. Enable 'schema' feature."
    }))
}

/// Request body for updating the selected role only
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SelectedRoleRequest {
    pub selected_role: terraphim_types::RoleName,
}

/// Update only the selected role without replacing the whole config.
///
/// `If-Match` is required, as for [`update_config`]. The role is validated,
/// written to the host's shared selection (500 on failure, memory
/// unchanged) and then swapped in; the persisted Config is not rewritten.
pub(crate) async fn update_selected_role(
    State(app_state): State<AppState>,
    Extension(write_lock): Extension<ConfigWriteLock>,
    headers: HeaderMap,
    Json(payload): Json<SelectedRoleRequest>,
) -> Response {
    let _writer = write_lock.lock().await;
    let result = async {
        let (mut candidate, etag) = snapshot_matching(&app_state, &headers).await?;
        candidate.selected_role = payload.selected_role;
        select_then_swap(&app_state, candidate, &etag).await
    }
    .await;
    result.unwrap_or_else(|response| *response)
}

// NOTE: RoleGraph visualisation DTOs
/// A single node in the role-graph visualisation payload.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GraphNodeDto {
    /// Unique numeric identifier for this node.
    pub id: u64,
    /// Human-readable label (normalised term or raw id if unavailable).
    pub label: String,
    /// PageRank-derived relevance score for this node.
    pub rank: u64,
}

/// A directed edge between two nodes in the role-graph visualisation payload.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GraphEdgeDto {
    /// Identifier of the source node.
    pub source: u64,
    /// Identifier of the target node.
    pub target: u64,
    /// Edge weight reflecting co-occurrence strength.
    pub rank: u64,
}

/// Response envelope for the `GET /rolegraph` endpoint.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RoleGraphResponseDto {
    /// Outcome of the request.
    pub status: Status,
    /// All nodes in the requested role's knowledge graph.
    pub nodes: Vec<GraphNodeDto>,
    /// All edges connecting those nodes.
    pub edges: Vec<GraphEdgeDto>,
    /// Node IDs that have been pinned by the user (may be empty).
    #[serde(default)]
    pub pinned_node_ids: Vec<u64>,
}

#[derive(Debug, Deserialize)]
pub struct RoleGraphQuery {
    role: Option<String>,
}

/// Return nodes and edges for the RoleGraph of the requested role (or currently selected role if omitted)
pub(crate) async fn get_rolegraph(
    State(app_state): State<AppState>,
    Query(query): Query<RoleGraphQuery>,
) -> Result<Json<RoleGraphResponseDto>> {
    // Determine which role we should use
    let role_name: RoleName = if let Some(role_str) = query.role {
        RoleName::new(&role_str)
    } else {
        app_state.config_state.get_selected_role().await
    };

    // Retrieve the rolegraph for the role
    let Some(rolegraph_sync) = app_state.config_state.roles.get(&role_name) else {
        return Err(crate::error::ApiError(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!(format!("Rolegraph not found for role: {role_name}")),
        ));
    };

    let rolegraph = rolegraph_sync.lock().await;

    // Build node DTOs
    let nodes: Vec<GraphNodeDto> = rolegraph
        .nodes_map()
        .iter()
        .map(|(id, node)| {
            let label = rolegraph
                .ac_reverse_nterm
                .get(id)
                .map(|v| v.as_str().to_string())
                .unwrap_or_else(|| id.to_string());
            GraphNodeDto {
                id: *id,
                label,
                rank: node.rank,
            }
        })
        .collect();

    // Build edge DTOs
    let edges: Vec<GraphEdgeDto> = rolegraph
        .edges_map()
        .iter()
        .map(|(edge_id, edge)| {
            let (source, target) = magic_unpair(*edge_id);
            GraphEdgeDto {
                source,
                target,
                rank: edge.rank,
            }
        })
        .collect();

    let pinned_node_ids = rolegraph.get_pinned_node_ids().to_vec();

    Ok(Json(RoleGraphResponseDto {
        status: Status::Success,
        nodes,
        edges,
        pinned_node_ids,
    }))
}

/// Query parameters for KG term search
#[derive(Debug, Deserialize)]
pub struct KgSearchQuery {
    /// The knowledge graph term to search for
    pub term: String,
}

/// Find documents that contain a given knowledge graph term
///
/// This endpoint searches for documents that were the source of a knowledge graph term.
/// For example, given "haystack", it will find documents like "haystack.md" that contain
/// this term or its synonyms ("datasource", "service", "agent").
pub(crate) async fn find_documents_by_kg_term(
    State(app_state): State<AppState>,
    axum::extract::Path(role_name): axum::extract::Path<String>,
    Query(query): Query<KgSearchQuery>,
) -> Result<Json<SearchResponse>> {
    log::debug!(
        "Finding documents for KG term '{}' in role '{}'",
        query.term,
        role_name
    );

    let role_name = RoleName::new(&role_name);
    let mut terraphim_service = TerraphimService::new(app_state.config_state);

    let results = terraphim_service
        .find_documents_for_kg_term(&role_name, &query.term)
        .await?;
    let total = results.len();

    log::debug!("Found {} documents for KG term '{}'", total, query.term);

    Ok(Json(SearchResponse {
        status: Status::Success,
        results,
        total,
    }))
}

/// Request for document summarization
#[derive(Debug, Deserialize)]
pub struct SummarizeDocumentRequest {
    /// Document ID to summarize
    pub document_id: String,
    /// Role to use for summarization (determines OpenRouter configuration)
    pub role: String,
    /// Optional: Override max summary length (default: 250 characters)
    #[allow(dead_code)]
    pub max_length: Option<usize>,
    /// Optional: Force regeneration even if summary exists
    #[allow(dead_code)]
    pub force_regenerate: Option<bool>,
}

/// Response for document summarization
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SummarizeDocumentResponse {
    /// Status of the summarization request
    pub status: Status,
    /// The document ID that was summarized
    pub document_id: String,
    /// The generated summary
    pub summary: Option<String>,
    /// The OpenRouter model used for summarization
    pub model_used: Option<String>,
    /// Whether this summary was newly generated or retrieved from cache
    pub from_cache: bool,
    /// Error message if summarization failed
    pub error: Option<String>,
}

// New async queue API types

/// Request for async document summarization
#[derive(Debug, Deserialize)]
pub struct AsyncSummarizeRequest {
    /// Document ID to summarize
    pub document_id: String,
    /// Role to use for summarization
    pub role: String,
    /// Optional: Priority level (low, normal, high, critical)
    pub priority: Option<String>,
    /// Optional: Override max summary length (default: 250 characters)
    pub max_length: Option<usize>,
    /// Optional: Force regeneration even if summary exists
    pub force_regenerate: Option<bool>,
    /// Optional: Callback URL for completion notification
    pub callback_url: Option<String>,
}

/// Response for async summarization request
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AsyncSummarizeResponse {
    /// Status of the request submission
    pub status: Status,
    /// Task ID for tracking progress
    pub task_id: Option<String>,
    /// Position in queue if successfully queued
    pub position_in_queue: Option<usize>,
    /// Estimated wait time in seconds
    pub estimated_wait_seconds: Option<u64>,
    /// Error message if submission failed
    pub error: Option<String>,
}

/// Response for task status
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TaskStatusResponse {
    /// Status of the request
    pub status: Status,
    /// Task ID
    pub task_id: String,
    /// Current task status
    pub task_status: Option<String>,
    /// Progress percentage (0-100) if processing
    pub progress: Option<f32>,
    /// Result summary if completed
    pub summary: Option<String>,
    /// Error message if failed
    pub error: Option<String>,
    /// Processing duration if completed
    pub processing_duration_ms: Option<u64>,
    /// Next retry time if failed and retryable
    pub next_retry_seconds: Option<u64>,
    /// Retry count
    pub retry_count: Option<u32>,
}

/// Request to cancel a task
#[derive(Debug, Deserialize)]
pub struct CancelTaskRequest {
    /// Task ID to cancel
    #[allow(dead_code)] // Task ID comes from URL path, not request body
    pub task_id: String,
    /// Reason for cancellation
    pub reason: Option<String>,
}

/// Response for task cancellation
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CancelTaskResponse {
    /// Status of the cancellation request
    pub status: Status,
    /// Whether the task was successfully cancelled
    pub cancelled: bool,
    /// Error message if cancellation failed
    pub error: Option<String>,
}

/// Response for queue statistics
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct QueueStatsResponse {
    /// Status of the request
    pub status: Status,
    /// Queue statistics
    pub stats: Option<terraphim_service::summarization_queue::QueueStats>,
    /// Error message if retrieval failed
    pub error: Option<String>,
}

/// Request for batch summarization
#[derive(Debug, Deserialize)]
pub struct BatchSummarizeRequest {
    /// List of documents to summarize
    pub documents: Vec<BatchSummarizeItem>,
    /// Role to use for summarization
    pub role: String,
    /// Priority for all tasks (low, normal, high, critical)
    pub priority: Option<String>,
    /// Optional: Callback URL for batch completion notification
    pub callback_url: Option<String>,
}

/// Single item in batch summarization request
#[derive(Debug, Deserialize)]
pub struct BatchSummarizeItem {
    /// Document ID to summarize
    pub document_id: String,
    /// Optional: Override max summary length
    pub max_length: Option<usize>,
    /// Optional: Force regeneration even if summary exists
    pub force_regenerate: Option<bool>,
}

/// Response for batch summarization
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BatchSummarizeResponse {
    /// Status of the batch request
    pub status: Status,
    /// List of submitted task IDs
    pub task_ids: Vec<String>,
    /// Number of successfully queued tasks
    pub queued_count: usize,
    /// Number of failed submissions
    pub failed_count: usize,
    /// Errors for failed submissions
    pub errors: Vec<String>,
}

/// Query parameters for summarization status
#[derive(Debug, Deserialize)]
pub struct SummarizationStatusQuery {
    /// Role to check summarization status for
    pub role: String,
}

/// Response for summarization status
#[derive(Debug, Serialize, Clone)]
pub struct SummarizationStatusResponse {
    /// Status of the request
    pub status: Status,
    /// Whether LLM is enabled for this role
    pub llm_enabled: bool,
    /// Whether LLM is properly configured for this role
    pub llm_configured: bool,
    /// The model that would be used for summarization
    pub model: Option<String>,
    /// Number of documents with existing summaries for this role
    pub cached_summaries_count: u32,
}

/// Chat message exchanged with the assistant
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChatMessage {
    pub role: String, // "system" | "user" | "assistant"
    pub content: String,
}

/// Chat request payload
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChatRequest {
    /// Random UUIDv4 capability for cancelling this particular generation.
    pub request_id: Option<uuid::Uuid>,
    /// Role to use for chat (determines LLM configuration)
    pub role: String,
    /// Conversation so far
    pub messages: Vec<ChatMessage>,
    /// Optional model override
    pub model: Option<String>,
    /// Optional server-created conversation ID for same-role context and model routing.
    /// Unknown IDs are treated like an omitted ID.
    pub conversation_id: Option<String>,
    /// Optional maximum tokens for the response
    pub max_tokens: Option<u32>,
    /// Optional temperature for response randomness (0.0-1.0)
    pub temperature: Option<f32>,
}

/// Chat response payload
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChatResponse {
    pub status: Status,
    pub message: Option<String>,
    pub model_used: Option<String>,
    pub error: Option<String>,
}

/// Stream-only HTTP extension. Ordinary Rust and JSON chat clients keep their existing request.
#[derive(Deserialize)]
pub(crate) struct ChatWithRoleSearch {
    #[serde(flatten)]
    chat: ChatRequest,
    role_search_query: Option<String>,
    /// Opt in to canonical SSE transcript events and measured usage when the provider supplies it.
    #[serde(default)]
    include_stream_usage: bool,
}

/// Decode a chat search term with the same wire representation as document search.
/// The string conversion used by graph indexing lowercases case-sensitive queries.
fn role_search_term(query: &str) -> serde_json::Result<NormalizedTermValue> {
    serde_json::from_value(Value::String(query.trim().to_owned()))
}

#[cfg(test)]
mod role_search_term_tests {
    use super::*;

    #[test]
    fn chat_preserves_the_same_case_and_punctuation_as_document_search() {
        let documents: SearchQuery = serde_json::from_value(serde_json::json!({
            "search_term": "Which release word?"
        }))
        .unwrap();
        assert_eq!(
            role_search_term("  Which release word?  ").unwrap(),
            documents.search_term
        );
    }
}

/// Handle chat completion via generic LLM client (OpenRouter, Ollama, etc.)
pub(crate) async fn chat_completion(
    State(app_state): State<AppState>,
    Extension(active): Extension<crate::chat_stream::ActiveChats>,
    headers: HeaderMap,
    Json(input): Json<ChatWithRoleSearch>,
) -> Result<Response> {
    let request = input.chat;
    let turn = active.register(request.request_id)?;
    let wants_stream = crate::chat_stream::accepts_events(&headers);
    let role_name = RoleName::new(&request.role);
    let config = app_state.config_state.config.lock().await;

    let Some(role_ref) = config.roles.get(&role_name) else {
        return Ok(Json(ChatResponse {
            status: Status::Error,
            message: None,
            model_used: None,
            error: Some(format!("Role '{}' not found", request.role)),
        })
        .into_response());
    };

    // Clone role data to use after releasing the lock
    let role = role_ref.clone();

    // Check if VM execution is enabled BEFORE role is consumed
    log::info!(
        "Checking VM execution for role: {}, extra keys: {:?}",
        role.name,
        role.extra.keys().collect::<Vec<_>>()
    );
    let has_vm_execution = role
        .extra
        .get("vm_execution")
        .or_else(|| {
            // Handle nested extra field (serialization quirk similar to llm.rs)
            role.extra
                .get("extra")
                .and_then(|nested| nested.get("vm_execution"))
        })
        .and_then(|vm_config| {
            log::info!("Found vm_execution config: {:?}", vm_config);
            vm_config.get("enabled")
        })
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    log::info!("VM execution enabled: {}", has_vm_execution);

    // Clone role again for VM execution if needed
    let role_for_vm = if has_vm_execution {
        Some(role.clone())
    } else {
        None
    };

    drop(config);

    let conversation = if let Some(id) = request.conversation_id.as_deref() {
        let manager = CONTEXT_MANAGER.lock().await;
        chat_conversation(&manager, id, &role_name)
    } else {
        None
    };
    let client = match &conversation {
        Some((id, _)) => llm::build_llm_from_role_for_conversation(&role, *id),
        None => llm::build_llm_from_role(&role),
    };
    let Some(llm_client) = client else {
        return Ok(Json(ChatResponse {
            status: Status::Error,
            message: None,
            model_used: None,
            error: Some("No LLM provider configured for this role. Enable its LLM and configure a provider supported by this server build.".to_string()),
        }).into_response());
    };

    // Build messages array; optionally inject system prompt and context
    let mut messages_json: Vec<serde_json::Value> = Vec::new();

    // Start with system prompt if available (support both OpenRouter and generic formats)
    let system_prompt = {
        #[cfg(feature = "openrouter")]
        {
            role.llm_chat_system_prompt.or_else(|| {
                // Try generic system prompt from extra
                role.extra
                    .get("system_prompt")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
        }
        #[cfg(not(feature = "openrouter"))]
        {
            // Try generic system prompt from extra
            role.extra
                .get("system_prompt")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        }
    };

    if let Some(system) = &system_prompt {
        messages_json.push(serde_json::json!({"role":"system","content":system}));
    }

    if let Some((_, conversation)) = conversation {
        // Build context content from all context items
        let mut context_content = String::new();

        if !conversation.global_context.is_empty() {
            context_content.push_str("=== CONTEXT INFORMATION ===\n");
            context_content.push_str(
                "The following information provides relevant context for this conversation:\n\n",
            );

            for (index, context_item) in conversation.global_context.iter().enumerate() {
                context_content.push_str(&format!(
                    "Context Item {}: {}\n",
                    index + 1,
                    context_item.title
                ));
                if let Some(score) = context_item.relevance_score {
                    context_content.push_str(&format!("Relevance Score: {:.2}\n", score));
                }
                context_content.push_str(&format!("Content: {}\n", context_item.content));
                if !context_item.metadata.is_empty() {
                    context_content.push_str(&format!("Metadata: {:?}\n", context_item.metadata));
                }
                context_content.push_str("\n---\n\n");
            }

            context_content.push_str("=== END CONTEXT ===\n\n");
            context_content.push_str("Please use this context information to inform your responses. You can reference specific context items when relevant.\n\n");

            // Add context as a system message after the main system prompt
            messages_json.push(serde_json::json!({"role": "system", "content": context_content}));
        }
    }

    // Add user messages from the request
    for m in request.messages.iter() {
        messages_json.push(serde_json::json!({"role": m.role, "content": m.content}));
    }

    // Determine model name for response
    let model_name = llm_client
        .configured_model()
        .map(str::to_owned)
        .or(request.model)
        .or({
            #[cfg(feature = "openrouter")]
            {
                role.llm_chat_model
                    .clone()
                    .or_else(|| role.llm_model.clone())
            }
            #[cfg(not(feature = "openrouter"))]
            {
                None
            }
        })
        .or_else(|| {
            role.extra
                .get("llm_model")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .or_else(|| {
            role.extra
                .get("ollama_model")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| format!("{} (default)", llm_client.name()));

    // Configure chat options
    let chat_opts = llm::ChatOptions {
        max_tokens: request.max_tokens.or(Some(1024)),
        temperature: request.temperature.or(Some(0.7)),
    };

    let can_stream = wants_stream && !has_vm_execution && llm_client.supports_chat_stream();
    let search = if let Some(query) = input.role_search_query {
        if !can_stream || query.trim().is_empty() || query.chars().count() > 512 {
            return Err(crate::error::ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                anyhow::anyhow!(
                    "Role search requires a streaming role and a query of 1–512 characters."
                ),
            ));
        }
        Some(crate::chat_stream::RoleSearch {
            query: role_search_term(&query)?,
            role: role_name,
            config: app_state.config_state,
        })
    } else {
        None
    };
    if can_stream {
        return Ok(crate::chat_stream::respond(
            turn,
            llm_client,
            messages_json,
            chat_opts,
            search,
            input.include_stream_usage,
        ));
    }

    tokio::select! {
        biased;
        _ = turn.stop.cancelled() => Err(crate::error::ApiError(StatusCode::CONFLICT, anyhow::anyhow!("Chat stopped"))),
        reply = complete_chat(llm_client, messages_json, chat_opts, model_name, role_for_vm) => Ok(reply.into_response()),
    }
}

async fn complete_chat(
    llm_client: Arc<dyn llm::LlmClient>,
    messages_json: Vec<Value>,
    chat_opts: llm::ChatOptions,
    model_name: String,
    role_for_vm: Option<terraphim_config::Role>,
) -> Json<ChatResponse> {
    // Call the LLM client FIRST
    match llm_client.chat_completion(messages_json, chat_opts).await {
        Ok(mut reply) => {
            // Check for code blocks in LLM response AFTER getting the reply
            let vm_execution_result = if let Some(role_for_vm) = role_for_vm.clone() {
                if reply.contains("```") {
                    use terraphim_multi_agent::{CommandInput, CommandType, TerraphimAgent};
                    use terraphim_persistence::DeviceStorage;

                    log::info!("Detected code blocks in LLM response, attempting VM execution");
                    log::info!(
                        "LLM response length: {}, contains backticks: {}",
                        reply.len(),
                        reply.matches("```").count()
                    );

                    // Create in-memory persistence for this chat session
                    match DeviceStorage::arc_memory_only().await {
                        Ok(persistence) => {
                            match TerraphimAgent::new(role_for_vm, persistence, None).await {
                                Ok(agent) => {
                                    if let Ok(()) = agent.initialize().await {
                                        // Execute code blocks from LLM response
                                        let execute_input =
                                            CommandInput::new(reply.clone(), CommandType::Execute);

                                        match agent.process_command(execute_input).await {
                                            Ok(vm_result) => {
                                                log::info!("VM execution completed successfully");
                                                // Return execution results, not "no code found" messages
                                                if !vm_result
                                                    .text
                                                    .contains("No executable code found")
                                                {
                                                    Some(vm_result.text)
                                                } else {
                                                    None
                                                }
                                            }
                                            Err(e) => {
                                                log::warn!("VM execution failed: {}", e);
                                                Some(format!("VM Execution Error: {}", e))
                                            }
                                        }
                                    } else {
                                        None
                                    }
                                }
                                Err(e) => {
                                    log::warn!("Failed to create agent for VM execution: {}", e);
                                    None
                                }
                            }
                        }
                        Err(e) => {
                            log::warn!("Failed to create persistence for VM execution: {}", e);
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };

            // Append VM execution results if available
            if let Some(vm_output) = vm_execution_result {
                reply = format!("{}\n\n--- VM Execution Results ---\n{}", reply, vm_output);
            }

            Json(ChatResponse {
                status: Status::Success,
                message: Some(reply),
                model_used: Some(model_name),
                error: None,
            })
        }
        Err(e) => Json(ChatResponse {
            status: Status::Error,
            message: None,
            model_used: Some(model_name),
            error: Some(format!("Chat failed: {}", e)),
        }),
    }
}

/// Verify OpenRouter API key and fetch available models
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct OpenRouterModelsRequest {
    pub role: String,
    pub api_key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct OpenRouterModelsResponse {
    pub status: Status,
    pub models: Vec<String>,
    pub error: Option<String>,
}

#[allow(dead_code)]
#[cfg_attr(not(feature = "openrouter"), allow(unused_variables))]
pub(crate) async fn list_openrouter_models(
    State(app_state): State<AppState>,
    Json(req): Json<OpenRouterModelsRequest>,
) -> Result<Json<OpenRouterModelsResponse>> {
    let role_name = RoleName::new(&req.role);
    let config = app_state.config_state.config.lock().await;
    let Some(role) = config.roles.get(&role_name) else {
        return Ok(Json(OpenRouterModelsResponse {
            status: Status::Error,
            models: vec![],
            error: Some(format!("Role '{}' not found", req.role)),
        }));
    };

    #[cfg(feature = "openrouter")]
    {
        // Determine API key preference: request -> role -> env
        let api_key = if let Some(k) = &req.api_key {
            k.clone()
        } else if let Some(k) = &role.llm_api_key {
            k.clone()
        } else {
            match std::env::var("OPENROUTER_KEY") {
                Ok(v) => v,
                Err(_) => {
                    return Ok(Json(OpenRouterModelsResponse {
                        status: Status::Error,
                        models: vec![],
                        error: Some("Missing OpenRouter API key".to_string()),
                    }));
                }
            }
        };

        // Any valid model string works for constructing the client
        let seed_model = role
            .llm_model
            .clone()
            .unwrap_or_else(|| "openai/gpt-3.5-turbo".to_string());

        drop(config);

        use terraphim_service::openrouter::OpenRouterService;
        match OpenRouterService::new(&api_key, &seed_model) {
            Ok(client) => match client.list_models().await {
                Ok(models) => Ok(Json(OpenRouterModelsResponse {
                    status: Status::Success,
                    models,
                    error: None,
                })),
                Err(e) => Ok(Json(OpenRouterModelsResponse {
                    status: Status::Error,
                    models: vec![],
                    error: Some(format!("Failed to list models: {}", e)),
                })),
            },
            Err(e) => Ok(Json(OpenRouterModelsResponse {
                status: Status::Error,
                models: vec![],
                error: Some(format!("Failed to init OpenRouter client: {}", e)),
            })),
        }
    }

    #[cfg(not(feature = "openrouter"))]
    {
        Ok(Json(OpenRouterModelsResponse {
            status: Status::Error,
            models: vec![],
            error: Some("OpenRouter feature not enabled during compilation".to_string()),
        }))
    }
}

/// Generate or retrieve a summary for a document using OpenRouter
///
/// This endpoint generates AI-powered summaries for documents using the OpenRouter service.
/// It requires the role to have OpenRouter properly configured (enabled, API key, model).
/// Summaries are cached in the persistence layer to avoid redundant API calls.
#[cfg_attr(not(feature = "openrouter"), allow(unused_variables))]
pub(crate) async fn summarize_document(
    State(app_state): State<AppState>,
    Json(request): Json<SummarizeDocumentRequest>,
) -> Result<Json<SummarizeDocumentResponse>> {
    log::debug!(
        "Summarizing document '{}' with role '{}'",
        request.document_id,
        request.role
    );

    let role_name = RoleName::new(&request.role);
    let config = app_state.config_state.config.lock().await;

    // Get the role configuration
    let Some(role_ref) = config.roles.get(&role_name) else {
        return Ok(Json(SummarizeDocumentResponse {
            status: Status::Error,
            document_id: request.document_id,
            summary: None,
            model_used: None,
            from_cache: false,
            error: Some(format!("Role '{}' not found", request.role)),
        }));
    };

    // Check if OpenRouter is enabled and configured for this role
    #[cfg(feature = "openrouter")]
    {
        if !role_ref.has_llm_config() {
            return Ok(Json(SummarizeDocumentResponse {
                status: Status::Error,
                document_id: request.document_id,
                summary: None,
                model_used: None,
                from_cache: false,
                error: Some("OpenRouter not properly configured for this role".to_string()),
            }));
        }

        // Clone role to use after dropping lock
        let role = role_ref.clone();

        // Get the API key from environment variable if not set in role
        let api_key = if let Some(key) = &role.llm_api_key {
            key.clone()
        } else {
            std::env::var("OPENROUTER_KEY").map_err(|_| {
                crate::error::ApiError(
                    StatusCode::BAD_REQUEST,
                    anyhow::anyhow!("OpenRouter API key not found in role configuration or OPENROUTER_KEY environment variable"),
                )
            })?
        };

        let model = role.llm_model.as_deref().unwrap_or("openai/gpt-3.5-turbo");
        let max_length = request.max_length.unwrap_or(250);
        let force_regenerate = request.force_regenerate.unwrap_or(false);

        drop(config); // Release the lock before async operations

        let mut terraphim_service = TerraphimService::new(app_state.config_state);

        // Try to load existing document first
        let document_opt = match terraphim_service
            .get_document_by_id(&request.document_id)
            .await
        {
            Ok(doc_opt) => doc_opt,
            Err(e) => {
                log::error!("Failed to load document '{}': {:?}", request.document_id, e);
                return Ok(Json(SummarizeDocumentResponse {
                    status: Status::Error,
                    document_id: request.document_id,
                    summary: None,
                    model_used: None,
                    from_cache: false,
                    error: Some(format!("Document not found: {}", e)),
                }));
            }
        };
        let Some(document) = document_opt else {
            return Ok(Json(SummarizeDocumentResponse {
                status: Status::Error,
                document_id: request.document_id,
                summary: None,
                model_used: None,
                from_cache: false,
                error: Some("Document not found".to_string()),
            }));
        };

        // Check if we already have a summary and don't need to regenerate
        if !force_regenerate
            && let Some(existing_summary) = &document.description
            && !existing_summary.trim().is_empty()
            && existing_summary.len() >= 50
        {
            log::debug!(
                "Using cached summary for document '{}'",
                request.document_id
            );
            return Ok(Json(SummarizeDocumentResponse {
                status: Status::Success,
                document_id: request.document_id,
                summary: Some(existing_summary.clone()),
                model_used: Some(model.to_string()),
                from_cache: true,
                error: None,
            }));
        }

        // Generate new summary using OpenRouter
        match terraphim_service
            .generate_document_summary(&document, &api_key, model, max_length)
            .await
        {
            Ok(summary) => {
                log::info!(
                    "Generated summary for document '{}' using model '{}'",
                    request.document_id,
                    model
                );

                // Save the updated document with the new summary
                let mut updated_doc = document.clone();
                updated_doc.description = Some(summary.clone());

                if let Err(e) = updated_doc.save().await {
                    log::error!(
                        "Failed to save summary for document '{}': {:?}",
                        request.document_id,
                        e
                    );
                }

                Ok(Json(SummarizeDocumentResponse {
                    status: Status::Success,
                    document_id: request.document_id,
                    summary: Some(summary),
                    model_used: Some(model.to_string()),
                    from_cache: false,
                    error: None,
                }))
            }
            Err(e) => {
                log::error!(
                    "Failed to generate summary for document '{}': {:?}",
                    request.document_id,
                    e
                );
                Ok(Json(SummarizeDocumentResponse {
                    status: Status::Error,
                    document_id: request.document_id,
                    summary: None,
                    model_used: Some(model.to_string()),
                    from_cache: false,
                    error: Some(format!("Summarization failed: {}", e)),
                }))
            }
        }
    }

    #[cfg(not(feature = "openrouter"))]
    {
        Ok(Json(SummarizeDocumentResponse {
            status: Status::Error,
            document_id: request.document_id,
            summary: None,
            model_used: None,
            from_cache: false,
            error: Some("OpenRouter feature not enabled during compilation".to_string()),
        }))
    }
}

/// Check summarization status and capabilities for a role
#[cfg_attr(not(feature = "openrouter"), allow(unused_variables))]
pub(crate) async fn get_summarization_status(
    State(app_state): State<AppState>,
    Query(query): Query<SummarizationStatusQuery>,
) -> Result<Json<SummarizationStatusResponse>> {
    let role_name = RoleName::new(&query.role);
    let config = app_state.config_state.config.lock().await;

    let Some(role) = config.roles.get(&role_name) else {
        return Err(crate::error::ApiError(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!(format!("Role '{}' not found", query.role)),
        ));
    };

    #[cfg(feature = "openrouter")]
    {
        let llm_enabled = role.llm_enabled;
        let llm_configured = role.has_llm_config() || std::env::var("OPENROUTER_KEY").is_ok();
        let model = role.get_llm_model().map(|s| s.to_string());

        // Note: For now, we'll set cached_summaries_count to 0
        // In the future, this could query the persistence layer for documents with summaries
        let cached_summaries_count = 0;

        Ok(Json(SummarizationStatusResponse {
            status: Status::Success,
            llm_enabled,
            llm_configured,
            model,
            cached_summaries_count,
        }))
    }

    #[cfg(not(feature = "openrouter"))]
    {
        Ok(Json(SummarizationStatusResponse {
            status: Status::Success,
            llm_enabled: false,
            llm_configured: false,
            model: None,
            cached_summaries_count: 0,
        }))
    }
}

// New Async Queue API Endpoints

/// Submit a document for async summarization
pub(crate) async fn async_summarize_document(
    State(app_state): State<AppState>,
    Extension(summarization_manager): Extension<
        Arc<Mutex<terraphim_service::summarization_manager::SummarizationManager>>,
    >,
    Json(request): Json<AsyncSummarizeRequest>,
) -> Result<Json<AsyncSummarizeResponse>> {
    log::debug!(
        "Async summarizing document '{}' with role '{}'",
        request.document_id,
        request.role
    );

    let role_name = RoleName::new(&request.role);
    let config = app_state.config_state.config.lock().await;

    // Get the role configuration
    let Some(role_ref) = config.roles.get(&role_name) else {
        return Ok(Json(AsyncSummarizeResponse {
            status: Status::Error,
            task_id: None,
            position_in_queue: None,
            estimated_wait_seconds: None,
            error: Some(format!("Role '{}' not found", request.role)),
        }));
    };

    let role = role_ref.clone();
    drop(config); // Release the lock

    // Load the document
    let mut terraphim_service = TerraphimService::new(app_state.config_state);
    let document = match terraphim_service
        .get_document_by_id(&request.document_id)
        .await
    {
        Ok(Some(doc)) => doc,
        Ok(None) => {
            return Ok(Json(AsyncSummarizeResponse {
                status: Status::Error,
                task_id: None,
                position_in_queue: None,
                estimated_wait_seconds: None,
                error: Some("Document not found".to_string()),
            }));
        }
        Err(e) => {
            log::error!("Failed to load document '{}': {:?}", request.document_id, e);
            return Ok(Json(AsyncSummarizeResponse {
                status: Status::Error,
                task_id: None,
                position_in_queue: None,
                estimated_wait_seconds: None,
                error: Some(format!("Failed to load document: {}", e)),
            }));
        }
    };

    // Parse priority
    let priority = match request.priority.as_deref() {
        Some("low") => Some(terraphim_service::summarization_queue::Priority::Low),
        Some("normal") => Some(terraphim_service::summarization_queue::Priority::Normal),
        Some("high") => Some(terraphim_service::summarization_queue::Priority::High),
        Some("critical") => Some(terraphim_service::summarization_queue::Priority::Critical),
        None => None,
        Some(invalid) => {
            return Ok(Json(AsyncSummarizeResponse {
                status: Status::Error,
                task_id: None,
                position_in_queue: None,
                estimated_wait_seconds: None,
                error: Some(format!(
                    "Invalid priority '{}'. Use: low, normal, high, or critical",
                    invalid
                )),
            }));
        }
    };

    // Submit to queue
    let manager = summarization_manager.lock().await;
    match manager
        .summarize_document(
            document,
            role,
            priority,
            request.max_length,
            request.force_regenerate,
            request.callback_url,
        )
        .await
    {
        Ok(result) => match result {
            terraphim_service::summarization_queue::SubmitResult::Queued {
                task_id,
                position_in_queue,
                estimated_wait_time_seconds,
            } => Ok(Json(AsyncSummarizeResponse {
                status: Status::Success,
                task_id: Some(task_id.to_string()),
                position_in_queue: Some(position_in_queue),
                estimated_wait_seconds: estimated_wait_time_seconds,
                error: None,
            })),
            terraphim_service::summarization_queue::SubmitResult::QueueFull => {
                Ok(Json(AsyncSummarizeResponse {
                    status: Status::Error,
                    task_id: None,
                    position_in_queue: None,
                    estimated_wait_seconds: None,
                    error: Some("Queue is full, please try again later".to_string()),
                }))
            }
            terraphim_service::summarization_queue::SubmitResult::Duplicate(existing_id) => {
                Ok(Json(AsyncSummarizeResponse {
                    status: Status::Success,
                    task_id: Some(existing_id.to_string()),
                    position_in_queue: None,
                    estimated_wait_seconds: None,
                    error: Some("Task already exists for this document".to_string()),
                }))
            }
            terraphim_service::summarization_queue::SubmitResult::ValidationError(err) => {
                Ok(Json(AsyncSummarizeResponse {
                    status: Status::Error,
                    task_id: None,
                    position_in_queue: None,
                    estimated_wait_seconds: None,
                    error: Some(err),
                }))
            }
        },
        Err(e) => {
            log::error!("Failed to submit summarization task: {:?}", e);
            Ok(Json(AsyncSummarizeResponse {
                status: Status::Error,
                task_id: None,
                position_in_queue: None,
                estimated_wait_seconds: None,
                error: Some(format!("Failed to submit task: {}", e)),
            }))
        }
    }
}

/// Get the status of a summarization task
pub(crate) async fn get_task_status(
    Extension(summarization_manager): Extension<
        Arc<Mutex<terraphim_service::summarization_manager::SummarizationManager>>,
    >,
    Path(task_id): Path<String>,
) -> Result<Json<TaskStatusResponse>> {
    let task_id = match task_id.parse() {
        Ok(uuid) => terraphim_service::summarization_queue::TaskId(uuid),
        Err(_) => {
            return Ok(Json(TaskStatusResponse {
                status: Status::Error,
                task_id: task_id.clone(),
                task_status: None,
                progress: None,
                summary: None,
                error: Some("Invalid task ID format".to_string()),
                processing_duration_ms: None,
                next_retry_seconds: None,
                retry_count: None,
            }));
        }
    };

    let manager = summarization_manager.lock().await;
    match manager.get_task_status(&task_id).await {
        Some(status) => {
            let (task_status_str, progress, summary, error, duration_ms, next_retry, retry_count) =
                match status {
                    terraphim_service::summarization_queue::TaskStatus::Pending { .. } => {
                        ("pending".to_string(), None, None, None, None, None, None)
                    }
                    terraphim_service::summarization_queue::TaskStatus::Processing {
                        progress,
                        ..
                    } => (
                        "processing".to_string(),
                        progress,
                        None,
                        None,
                        None,
                        None,
                        None,
                    ),
                    terraphim_service::summarization_queue::TaskStatus::Completed {
                        summary,
                        processing_duration_seconds,
                        ..
                    } => (
                        "completed".to_string(),
                        Some(100.0),
                        Some(summary),
                        None,
                        Some(processing_duration_seconds * 1000),
                        None,
                        None,
                    ),
                    terraphim_service::summarization_queue::TaskStatus::Failed {
                        error,
                        retry_count,
                        next_retry_at,
                        ..
                    } => {
                        let next_retry_seconds = next_retry_at.map(|t| {
                            let duration = t.signed_duration_since(chrono::Utc::now());
                            duration.num_seconds().max(0) as u64
                        });
                        (
                            "failed".to_string(),
                            None,
                            None,
                            Some(error),
                            None,
                            next_retry_seconds,
                            Some(retry_count),
                        )
                    }
                    terraphim_service::summarization_queue::TaskStatus::Cancelled {
                        reason,
                        ..
                    } => (
                        "cancelled".to_string(),
                        None,
                        None,
                        Some(reason),
                        None,
                        None,
                        None,
                    ),
                };

            Ok(Json(TaskStatusResponse {
                status: Status::Success,
                task_id: task_id.to_string(),
                task_status: Some(task_status_str),
                progress,
                summary,
                error,
                processing_duration_ms: duration_ms,
                next_retry_seconds: next_retry,
                retry_count,
            }))
        }
        None => Ok(Json(TaskStatusResponse {
            status: Status::Error,
            task_id: task_id.to_string(),
            task_status: None,
            progress: None,
            summary: None,
            error: Some("Task not found".to_string()),
            processing_duration_ms: None,
            next_retry_seconds: None,
            retry_count: None,
        })),
    }
}

/// Cancel a summarization task
pub(crate) async fn cancel_task(
    Extension(summarization_manager): Extension<
        Arc<Mutex<terraphim_service::summarization_manager::SummarizationManager>>,
    >,
    Path(task_id): Path<String>,
    Json(request): Json<CancelTaskRequest>,
) -> Result<Json<CancelTaskResponse>> {
    let task_id = match task_id.parse() {
        Ok(uuid) => terraphim_service::summarization_queue::TaskId(uuid),
        Err(_) => {
            return Ok(Json(CancelTaskResponse {
                status: Status::Error,
                cancelled: false,
                error: Some("Invalid task ID format".to_string()),
            }));
        }
    };

    let manager = summarization_manager.lock().await;
    match manager
        .cancel_task(
            task_id.clone(),
            request
                .reason
                .unwrap_or_else(|| "Cancelled by user".to_string()),
        )
        .await
    {
        Ok(cancelled) => Ok(Json(CancelTaskResponse {
            status: Status::Success,
            cancelled,
            error: None,
        })),
        Err(e) => {
            log::error!("Failed to cancel task {}: {:?}", task_id, e);
            Ok(Json(CancelTaskResponse {
                status: Status::Error,
                cancelled: false,
                error: Some(format!("Failed to cancel task: {}", e)),
            }))
        }
    }
}

/// Get queue statistics
pub(crate) async fn get_queue_stats(
    Extension(summarization_manager): Extension<
        Arc<Mutex<terraphim_service::summarization_manager::SummarizationManager>>,
    >,
) -> Result<Json<QueueStatsResponse>> {
    let manager = summarization_manager.lock().await;
    match manager.get_stats().await {
        Ok(stats) => Ok(Json(QueueStatsResponse {
            status: Status::Success,
            stats: Some(stats),
            error: None,
        })),
        Err(e) => {
            log::error!("Failed to get queue stats: {:?}", e);
            Ok(Json(QueueStatsResponse {
                status: Status::Error,
                stats: None,
                error: Some(format!("Failed to get stats: {}", e)),
            }))
        }
    }
}

/// Submit multiple documents for batch summarization
pub(crate) async fn batch_summarize_documents(
    State(app_state): State<AppState>,
    Extension(summarization_manager): Extension<
        Arc<Mutex<terraphim_service::summarization_manager::SummarizationManager>>,
    >,
    Json(request): Json<BatchSummarizeRequest>,
) -> Result<Json<BatchSummarizeResponse>> {
    log::debug!(
        "Batch summarizing {} documents with role '{}'",
        request.documents.len(),
        request.role
    );

    let role_name = RoleName::new(&request.role);
    let config = app_state.config_state.config.lock().await;

    // Get the role configuration
    let Some(role_ref) = config.roles.get(&role_name) else {
        return Ok(Json(BatchSummarizeResponse {
            status: Status::Error,
            task_ids: vec![],
            queued_count: 0,
            failed_count: request.documents.len(),
            errors: vec![format!("Role '{}' not found", request.role)],
        }));
    };

    let role = role_ref.clone();
    drop(config); // Release the lock

    // Parse priority
    let priority = match request.priority.as_deref() {
        Some("low") => Some(terraphim_service::summarization_queue::Priority::Low),
        Some("normal") => Some(terraphim_service::summarization_queue::Priority::Normal),
        Some("high") => Some(terraphim_service::summarization_queue::Priority::High),
        Some("critical") => Some(terraphim_service::summarization_queue::Priority::Critical),
        None => None,
        Some(invalid) => {
            return Ok(Json(BatchSummarizeResponse {
                status: Status::Error,
                task_ids: vec![],
                queued_count: 0,
                failed_count: request.documents.len(),
                errors: vec![format!(
                    "Invalid priority '{}'. Use: low, normal, high, or critical",
                    invalid
                )],
            }));
        }
    };

    let mut terraphim_service = TerraphimService::new(app_state.config_state);
    let manager = summarization_manager.lock().await;

    let mut task_ids = Vec::new();
    let mut errors = Vec::new();
    let mut queued_count = 0;
    let mut failed_count = 0;

    for item in request.documents.iter() {
        // Load the document
        let document = match terraphim_service
            .get_document_by_id(&item.document_id)
            .await
        {
            Ok(Some(doc)) => doc,
            Ok(None) => {
                errors.push(format!("Document {} not found", item.document_id));
                failed_count += 1;
                continue;
            }
            Err(e) => {
                log::error!("Failed to load document '{}': {:?}", item.document_id, e);
                errors.push(format!(
                    "Failed to load document {}: {}",
                    item.document_id, e
                ));
                failed_count += 1;
                continue;
            }
        };

        // Submit to queue
        match manager
            .summarize_document(
                document,
                role.clone(),
                priority.clone(),
                item.max_length,
                item.force_regenerate,
                request.callback_url.clone(),
            )
            .await
        {
            Ok(result) => {
                match result {
                    terraphim_service::summarization_queue::SubmitResult::Queued {
                        task_id,
                        ..
                    } => {
                        task_ids.push(task_id.to_string());
                        queued_count += 1;
                    }
                    terraphim_service::summarization_queue::SubmitResult::Duplicate(
                        existing_id,
                    ) => {
                        task_ids.push(existing_id.to_string());
                        queued_count += 1; // Count as success for batch
                    }
                    terraphim_service::summarization_queue::SubmitResult::QueueFull => {
                        errors.push(format!("Queue full for document {}", item.document_id));
                        failed_count += 1;
                    }
                    terraphim_service::summarization_queue::SubmitResult::ValidationError(err) => {
                        errors.push(format!(
                            "Validation error for document {}: {}",
                            item.document_id, err
                        ));
                        failed_count += 1;
                    }
                }
            }
            Err(e) => {
                log::error!(
                    "Failed to submit task for document '{}': {:?}",
                    item.document_id,
                    e
                );
                errors.push(format!(
                    "Failed to submit task for document {}: {}",
                    item.document_id, e
                ));
                failed_count += 1;
            }
        }
    }

    Ok(Json(BatchSummarizeResponse {
        status: if failed_count == 0 {
            Status::Success
        } else {
            Status::PartialSuccess
        },
        task_ids,
        queued_count,
        failed_count,
        errors,
    }))
}

/// Response for thesaurus endpoint
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ThesaurusResponse {
    /// Status of the request
    pub status: Status,
    /// The thesaurus data as a hash map of normalized terms
    pub thesaurus: Option<std::collections::HashMap<String, String>>,
    /// Error message if retrieval failed
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AutocompleteResponse {
    /// Status of the request
    pub status: Status,
    /// Autocomplete suggestions from FST search
    pub suggestions: Vec<AutocompleteSuggestion>,
    /// Error message if search failed
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AutocompleteSuggestion {
    /// The suggested term
    pub term: String,
    /// Alternative text property for TipTap compatibility
    #[serde(alias = "text")]
    pub text: String,
    /// Normalized term value for search
    pub normalized_term: String,
    /// URL associated with the term
    pub url: Option<String>,
    /// Snippet/description for the term
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    /// Confidence score (0.0 to 1.0)
    pub score: f64,
    /// Suggestion type for UI categorization
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion_type: Option<String>,
    /// Icon identifier for UI display
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

/// Get thesaurus for a specific role
///
/// This endpoint returns the thesaurus (concept mappings) for a given role,
/// which is used for search bar autocomplete functionality in the UI.
pub(crate) async fn get_thesaurus(
    State(app_state): State<AppState>,
    Path(role_name): Path<String>,
) -> Result<Json<ThesaurusResponse>> {
    log::debug!("Getting thesaurus for role '{}'", role_name);

    let role_name = RoleName::new(&role_name);

    // Get the role graph for the specified role
    let Some(rolegraph_sync) = app_state.config_state.roles.get(&role_name) else {
        return Ok(Json(ThesaurusResponse {
            status: Status::Error,
            thesaurus: None,
            error: Some(format!("Role '{}' not found", role_name)),
        }));
    };

    let rolegraph = rolegraph_sync.lock().await;

    // Convert the thesaurus to a simple HashMap<String, String> format
    // that matches what the UI expects
    let mut thesaurus_map = std::collections::HashMap::new();

    for (key, value) in &rolegraph.thesaurus {
        thesaurus_map.insert(key.as_str().to_string(), value.value.as_str().to_string());
    }

    log::debug!(
        "Found {} thesaurus entries for role '{}'",
        thesaurus_map.len(),
        role_name
    );

    Ok(Json(ThesaurusResponse {
        status: Status::Success,
        thesaurus: Some(thesaurus_map),
        error: None,
    }))
}

/// FST-based autocomplete for a specific role and query
///
/// This endpoint uses the Finite State Transducer (FST) from terraphim_automata
/// to provide fast, intelligent autocomplete suggestions with fuzzy matching.
pub(crate) async fn get_autocomplete(
    State(app_state): State<AppState>,
    Path((role_name, query)): Path<(String, String)>,
) -> Result<Json<AutocompleteResponse>> {
    use terraphim_automata::{
        autocomplete_search, build_autocomplete_index, fuzzy_autocomplete_search,
    };

    log::debug!(
        "Getting autocomplete for role '{}', query '{}'",
        role_name,
        query
    );

    let role_name = RoleName::new(&role_name);

    // Get the role graph for the specified role
    let Some(rolegraph_sync) = app_state.config_state.roles.get(&role_name) else {
        return Ok(Json(AutocompleteResponse {
            status: Status::Error,
            suggestions: vec![],
            error: Some(format!("Role '{}' not found", role_name)),
        }));
    };

    let rolegraph = rolegraph_sync.lock().await;

    // Build FST autocomplete index from the thesaurus
    let autocomplete_index = match build_autocomplete_index(rolegraph.thesaurus.clone(), None) {
        Ok(index) => index,
        Err(e) => {
            log::error!("Failed to build autocomplete index: {}", e);
            return Ok(Json(AutocompleteResponse {
                status: Status::Error,
                suggestions: vec![],
                error: Some(format!("Failed to build autocomplete index: {}", e)),
            }));
        }
    };

    // Try exact prefix search first
    let results = if query.len() >= 3 {
        // For longer queries, try fuzzy search for better UX (0.7 = 70% similarity threshold)
        match fuzzy_autocomplete_search(&autocomplete_index, &query, 0.7, Some(8)) {
            Ok(results) => results,
            Err(e) => {
                log::warn!("Fuzzy search failed, trying exact search: {}", e);
                // Fall back to exact search
                match autocomplete_search(&autocomplete_index, &query, Some(8)) {
                    Ok(results) => results,
                    Err(e) => {
                        log::error!("Autocomplete search failed: {}", e);
                        return Ok(Json(AutocompleteResponse {
                            status: Status::Error,
                            suggestions: vec![],
                            error: Some(format!("Autocomplete search failed: {}", e)),
                        }));
                    }
                }
            }
        }
    } else {
        // For short queries, use exact prefix search only
        match autocomplete_search(&autocomplete_index, &query, Some(8)) {
            Ok(results) => results,
            Err(e) => {
                log::error!("Autocomplete search failed: {}", e);
                return Ok(Json(AutocompleteResponse {
                    status: Status::Error,
                    suggestions: vec![],
                    error: Some(format!("Autocomplete search failed: {}", e)),
                }));
            }
        }
    };

    // Convert FST results to API response format with TipTap compatibility
    let suggestions: Vec<AutocompleteSuggestion> = results
        .into_iter()
        .map(|result| {
            let term = result.term.clone();
            let url = result.url.clone();

            AutocompleteSuggestion {
                term: term.clone(),
                text: term.clone(), // For TipTap compatibility
                normalized_term: result.normalized_term.as_str().to_string(),
                url: url.clone(),
                snippet: url.clone(), // Use URL as snippet for now
                score: result.score,
                suggestion_type: Some("knowledge-graph".to_string()),
                icon: Some("🔗".to_string()), // Default icon for KG terms
            }
        })
        .collect();

    log::debug!(
        "Found {} autocomplete suggestions for query '{}'",
        suggestions.len(),
        query
    );

    Ok(Json(AutocompleteResponse {
        status: Status::Success,
        suggestions,
        error: None,
    }))
}

// =================== CONVERSATION MANAGEMENT API ===================

use terraphim_service::context::{ContextConfig, ContextManager};
use terraphim_types::{ConversationId, ConversationSummary};

/// Global context manager instance
pub static CONTEXT_MANAGER: std::sync::LazyLock<tokio::sync::Mutex<ContextManager>> =
    std::sync::LazyLock::new(|| {
        tokio::sync::Mutex::new(ContextManager::new(ContextConfig::default()))
    });

/// Request to create a new conversation
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CreateConversationRequest {
    /// Human-readable title for the conversation.
    pub title: String,
    /// Role name used to scope the conversation's knowledge graph.
    pub role: String,
}

/// Response for conversation creation
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CreateConversationResponse {
    /// Outcome of the request.
    pub status: Status,
    /// Opaque identifier for the newly created conversation; absent on error.
    pub conversation_id: Option<String>,
    /// Human-readable error description; absent on success.
    pub error: Option<String>,
}

/// Request to list conversations
#[derive(Debug, Deserialize)]
pub struct ListConversationsQuery {
    /// Maximum number of conversations to return; no limit when absent.
    pub limit: Option<usize>,
}

/// Response for listing conversations
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ListConversationsResponse {
    /// Outcome of the request.
    pub status: Status,
    /// Ordered list of conversation summaries.
    pub conversations: Vec<ConversationSummary>,
    /// Human-readable error description; absent on success.
    pub error: Option<String>,
}

/// Response for getting a single conversation
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GetConversationResponse {
    /// Outcome of the request.
    pub status: Status,
    /// Full conversation record; absent when not found or on error.
    pub conversation: Option<terraphim_types::Conversation>,
    /// Human-readable error description; absent on success.
    pub error: Option<String>,
}

/// Request to add a message to a conversation
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AddMessageRequest {
    /// Text content of the message.
    pub content: String,
    /// Speaker role; defaults to `"user"` when absent.
    pub role: Option<String>,
}

/// HTTP extension of the existing message input for clients preserving a completed tool trace.
#[derive(Deserialize)]
pub(crate) struct AddMessageWithTrace {
    #[serde(flatten)]
    message: AddMessageRequest,
    #[serde(default)]
    role_search_trace: Vec<protocol_engine_events::EngineEvent>,
    /// Measured provider token counts for a completed assistant reply.
    #[serde(default)]
    usage: Option<crate::token_usage::TokenUsage>,
}

/// Response for adding a message
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AddMessageResponse {
    /// Outcome of the request.
    pub status: Status,
    /// Opaque identifier assigned to the new message; absent on error.
    pub message_id: Option<String>,
    /// Human-readable error description; absent on success.
    pub error: Option<String>,
}

/// Request to add context to a conversation
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AddContextRequest {
    /// Context kind: `"document"`, `"search_result"`, or `"user_input"`.
    pub context_type: String,
    /// Short display title for this context item.
    pub title: String,
    /// Optional plain-text summary (shown in token-constrained views).
    pub summary: Option<String>,
    /// Full text content of the context item.
    pub content: String,
    /// Arbitrary key-value metadata attached to this context item.
    pub metadata: Option<std::collections::HashMap<String, String>>,
}

/// Response for adding context
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AddContextResponse {
    /// Outcome of the request.
    pub status: Status,
    /// Human-readable error description; absent on success.
    pub error: Option<String>,
}

/// Request to add search results as context
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AddSearchContextRequest {
    /// Original query string that produced the documents.
    pub query: String,
    /// Search result documents to attach as context.
    pub documents: Vec<Document>,
    /// Maximum number of documents to include; includes all when absent.
    pub limit: Option<usize>,
}

/// Request to update context in a conversation
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct UpdateContextRequest {
    /// Replacement context kind, if changing.
    pub context_type: Option<String>,
    /// Replacement display title, if changing.
    pub title: Option<String>,
    /// Replacement summary, if changing.
    pub summary: Option<String>,
    /// Replacement full-text content, if changing.
    pub content: Option<String>,
    /// Replacement metadata map, if changing.
    pub metadata: Option<std::collections::HashMap<String, String>>,
}

/// Response for updating context
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct UpdateContextResponse {
    /// Outcome of the request.
    pub status: Status,
    /// Updated context item as stored; absent on error.
    pub context: Option<terraphim_types::ContextItem>,
    /// Human-readable error description; absent on success.
    pub error: Option<String>,
}

/// Response for deleting context
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DeleteContextResponse {
    /// Outcome of the request.
    pub status: Status,
    /// Human-readable error description; absent on success.
    pub error: Option<String>,
}

// The untrusted request ID is only a lookup key. Both routing and context use the
// same stored, role-matched conversation; callers without a match remain stateless.
fn chat_conversation(
    manager: &ContextManager,
    id: &str,
    role: &RoleName,
) -> Option<(uuid::Uuid, Arc<terraphim_types::Conversation>)> {
    let stored = manager.get_conversation(&ConversationId::from_string(id.to_owned()))?;
    if &stored.role != role {
        return None;
    }
    Some((uuid::Uuid::parse_str(stored.id.as_str()).ok()?, stored))
}

#[cfg(test)]
mod chat_conversation_tests {
    use super::*;

    #[tokio::test]
    async fn only_a_stored_conversation_for_the_current_role_has_a_provider_session() {
        let mut manager = ContextManager::new(ContextConfig::default());
        let engineer = RoleName::new("Engineer");
        let operator = RoleName::new("Operator");
        let first = manager
            .create_conversation("First".into(), engineer.clone())
            .await
            .unwrap();
        let second = manager
            .create_conversation("Second".into(), engineer.clone())
            .await
            .unwrap();
        let first_session = chat_conversation(&manager, first.as_str(), &engineer)
            .unwrap()
            .0;
        let second_session = chat_conversation(&manager, second.as_str(), &engineer)
            .unwrap()
            .0;
        assert_eq!(first_session.to_string(), first.as_str());
        assert_eq!(second_session.to_string(), second.as_str());
        assert_ne!(first_session, second_session);
        assert!(chat_conversation(&manager, first.as_str(), &operator).is_none());
        assert!(chat_conversation(&manager, ConversationId::new().as_str(), &engineer).is_none());
        assert!(chat_conversation(&manager, "caller-selected", &engineer).is_none());
    }
}

#[cfg(test)]
mod add_message_usage_tests {
    use super::*;

    /// Store one message through the add-message handler and read the conversation back.
    async fn store_and_read(
        body: serde_json::Value,
    ) -> (
        Result<Json<AddMessageResponse>>,
        Option<terraphim_types::Conversation>,
    ) {
        let mut manager = CONTEXT_MANAGER.lock().await;
        let conversation_id = manager
            .create_conversation("Measured usage".into(), RoleName::new("Engineer"))
            .await
            .expect("a conversation is created");
        drop(manager);

        let input: AddMessageWithTrace =
            serde_json::from_value(body).expect("the request body is understood");
        let response =
            add_message_to_conversation(Path(conversation_id.as_str().to_string()), Json(input))
                .await;

        let manager = CONTEXT_MANAGER.lock().await;
        let conversation = manager
            .get_conversation(&conversation_id)
            .map(|stored| (*stored).clone());
        (response, conversation)
    }

    /// The measured counts of a stored reply, as the desktop client reads them back.
    fn stored_usage(conversation: &terraphim_types::Conversation) -> Option<serde_json::Value> {
        conversation
            .messages
            .iter()
            .flat_map(|message| message.context_items.iter())
            .find(|item| {
                item.metadata.get("format").map(String::as_str) == Some("terraphim.token-usage.v1")
            })
            .and_then(|item| serde_json::from_str(&item.content).ok())
    }

    #[tokio::test]
    async fn a_measured_reply_keeps_its_counts() {
        let (response, conversation) = store_and_read(serde_json::json!({
            "content": "Measured reply",
            "role": "assistant",
            "usage": { "input_tokens": 12, "output_tokens": 34 },
        }))
        .await;

        let response = response.expect("a measured reply is accepted");
        assert!(matches!(response.status, Status::Success));
        assert!(response.message_id.is_some());

        let conversation = conversation.expect("the conversation is stored");
        assert_eq!(
            stored_usage(&conversation),
            Some(serde_json::json!({ "input_tokens": 12, "output_tokens": 34 }))
        );
    }

    #[tokio::test]
    async fn a_reply_without_counts_is_accepted() {
        let (response, conversation) = store_and_read(serde_json::json!({
            "content": "Plain reply",
            "role": "assistant",
        }))
        .await;

        let response = response.expect("a reply without counts is accepted");
        assert!(matches!(response.status, Status::Success));
        let conversation = conversation.expect("the conversation is stored");
        assert_eq!(stored_usage(&conversation), None);
    }

    #[tokio::test]
    async fn measured_counts_on_a_user_message_are_rejected() {
        let (response, _conversation) = store_and_read(serde_json::json!({
            "content": "A question",
            "role": "user",
            "usage": { "input_tokens": 12, "output_tokens": 34 },
        }))
        .await;

        let error = response.expect_err("counts on a user message are rejected");
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
    }
}

/// Create a new conversation
pub(crate) async fn create_conversation(
    Json(request): Json<CreateConversationRequest>,
) -> Result<Json<CreateConversationResponse>> {
    let role_name = RoleName::new(&request.role);

    let mut manager = CONTEXT_MANAGER.lock().await;
    match manager.create_conversation(request.title, role_name).await {
        Ok(conversation_id) => Ok(Json(CreateConversationResponse {
            status: Status::Success,
            conversation_id: Some(conversation_id.as_str().to_string()),
            error: None,
        })),
        Err(e) => Ok(Json(CreateConversationResponse {
            status: Status::Error,
            conversation_id: None,
            error: Some(format!("Failed to create conversation: {}", e)),
        })),
    }
}

/// List conversations
pub(crate) async fn list_conversations(
    Query(params): Query<ListConversationsQuery>,
) -> Result<Json<ListConversationsResponse>> {
    let manager = CONTEXT_MANAGER.lock().await;
    let conversations = manager.list_conversations(params.limit);
    Ok(Json(ListConversationsResponse {
        status: Status::Success,
        conversations,
        error: None,
    }))
}

/// Get a specific conversation
pub(crate) async fn get_conversation(
    Path(conversation_id): Path<String>,
) -> Result<Json<GetConversationResponse>> {
    let conv_id = ConversationId::from_string(conversation_id);

    let manager = CONTEXT_MANAGER.lock().await;
    match manager.get_conversation(&conv_id) {
        Some(conversation) => Ok(Json(GetConversationResponse {
            status: Status::Success,
            conversation: Some((*conversation).clone()),
            error: None,
        })),
        None => Ok(Json(GetConversationResponse {
            status: Status::Error,
            conversation: None,
            error: Some("Conversation not found".to_string()),
        })),
    }
}

/// Add a message to a conversation
pub(crate) async fn add_message_to_conversation(
    Path(conversation_id): Path<String>,
    Json(input): Json<AddMessageWithTrace>,
) -> Result<Json<AddMessageResponse>> {
    let conv_id = ConversationId::from_string(conversation_id);
    let request = input.message;
    let role = request.role.unwrap_or_else(|| "user".to_string());

    let mut message = if role == "user" {
        terraphim_types::ChatMessage::user(request.content)
    } else if role == "assistant" {
        terraphim_types::ChatMessage::assistant(request.content, None)
    } else if role == "system" {
        terraphim_types::ChatMessage::system(request.content)
    } else {
        return Ok(Json(AddMessageResponse {
            status: Status::Error,
            message_id: None,
            error: Some(format!("Invalid role: {}", role)),
        }));
    };

    if !input.role_search_trace.is_empty() {
        if role != "assistant" {
            return Err(crate::error::ApiError(
                StatusCode::BAD_REQUEST,
                anyhow::anyhow!("Tool traces belong to completed assistant messages."),
            ));
        }
        message.add_context(crate::chat_stream::stored_trace(&input.role_search_trace)?);
    }
    if let Some(usage) = input.usage {
        if role != "assistant" {
            return Err(crate::error::ApiError(
                StatusCode::BAD_REQUEST,
                anyhow::anyhow!("Token usage belongs to completed assistant messages."),
            ));
        }
        message.add_context(crate::token_usage::stored_usage(&usage)?);
    }
    let mut manager = CONTEXT_MANAGER.lock().await;
    match manager.add_message(&conv_id, message) {
        Ok(message_id) => Ok(Json(AddMessageResponse {
            status: Status::Success,
            message_id: Some(message_id.as_str().to_string()),
            error: None,
        })),
        Err(e) => Ok(Json(AddMessageResponse {
            status: Status::Error,
            message_id: None,
            error: Some(format!("Failed to add message: {}", e)),
        })),
    }
}

/// Add context to a conversation
pub(crate) async fn add_context_to_conversation(
    Path(conversation_id): Path<String>,
    Json(request): Json<AddContextRequest>,
) -> Result<Json<AddContextResponse>> {
    let conv_id = ConversationId::from_string(conversation_id);

    let context_type = match request.context_type.as_str() {
        "document" => terraphim_types::ContextType::Document,
        "search_result" => terraphim_types::ContextType::SearchResult,
        "user_input" => terraphim_types::ContextType::UserInput,
        "system" => terraphim_types::ContextType::System,
        "external" => terraphim_types::ContextType::External,
        _ => {
            return Ok(Json(AddContextResponse {
                status: Status::Error,
                error: Some(format!("Invalid context type: {}", request.context_type)),
            }));
        }
    };

    let context_item = terraphim_types::ContextItem {
        id: ulid::Ulid::new().to_string(),
        context_type,
        title: request.title,
        summary: request.summary,
        content: request.content,
        metadata: request.metadata.unwrap_or_default().into_iter().collect(),
        created_at: chrono::Utc::now(),
        relevance_score: None,
    };

    let mut manager = CONTEXT_MANAGER.lock().await;
    match manager.add_context(&conv_id, context_item) {
        Ok(()) => Ok(Json(AddContextResponse {
            status: Status::Success,
            error: None,
        })),
        Err(e) => Ok(Json(AddContextResponse {
            status: Status::Error,
            error: Some(format!("Failed to add context: {}", e)),
        })),
    }
}

/// Add search results as context to a conversation
pub(crate) async fn add_search_context_to_conversation(
    Path(conversation_id): Path<String>,
    Json(request): Json<AddSearchContextRequest>,
) -> Result<Json<AddContextResponse>> {
    let conv_id = ConversationId::from_string(conversation_id);

    let mut manager = CONTEXT_MANAGER.lock().await;
    let context_item =
        manager.create_search_context(&request.query, &request.documents, request.limit);

    match manager.add_context(&conv_id, context_item) {
        Ok(()) => Ok(Json(AddContextResponse {
            status: Status::Success,
            error: None,
        })),
        Err(e) => Ok(Json(AddContextResponse {
            status: Status::Error,
            error: Some(format!("Failed to add search context: {}", e)),
        })),
    }
}

/// Delete context from a conversation
pub(crate) async fn delete_context_from_conversation(
    Path((conversation_id, context_id)): Path<(String, String)>,
) -> Result<Json<DeleteContextResponse>> {
    let conv_id = ConversationId::from_string(conversation_id);

    let mut manager = CONTEXT_MANAGER.lock().await;
    match manager.delete_context(&conv_id, &context_id) {
        Ok(()) => Ok(Json(DeleteContextResponse {
            status: Status::Success,
            error: None,
        })),
        Err(e) => Ok(Json(DeleteContextResponse {
            status: Status::Error,
            error: Some(format!("Failed to delete context: {}", e)),
        })),
    }
}

/// Update context in a conversation
pub(crate) async fn update_context_in_conversation(
    Path((conversation_id, context_id)): Path<(String, String)>,
    Json(request): Json<UpdateContextRequest>,
) -> Result<Json<UpdateContextResponse>> {
    let conv_id = ConversationId::from_string(conversation_id.clone());

    // Get the existing context item first
    let manager = CONTEXT_MANAGER.lock().await;
    let conversation = match manager.get_conversation(&conv_id) {
        Some(conv) => conv,
        None => {
            return Ok(Json(UpdateContextResponse {
                status: Status::Error,
                context: None,
                error: Some(format!("Conversation {} not found", conversation_id)),
            }));
        }
    };

    // Find the existing context item
    let existing_context = conversation
        .global_context
        .iter()
        .find(|item| item.id == context_id);

    let existing_context = match existing_context {
        Some(ctx) => ctx,
        None => {
            return Ok(Json(UpdateContextResponse {
                status: Status::Error,
                context: None,
                error: Some(format!("Context item {} not found", context_id)),
            }));
        }
    };

    // Build the updated context item
    let context_type = if let Some(ref type_str) = request.context_type {
        match type_str.as_str() {
            "document" => terraphim_types::ContextType::Document,
            "search_result" => terraphim_types::ContextType::SearchResult,
            "user_input" => terraphim_types::ContextType::UserInput,
            "system" => terraphim_types::ContextType::System,
            "external" => terraphim_types::ContextType::External,
            _ => existing_context.context_type.clone(),
        }
    } else {
        existing_context.context_type.clone()
    };

    let updated_context = terraphim_types::ContextItem {
        id: context_id.clone(),
        context_type,
        title: request
            .title
            .unwrap_or_else(|| existing_context.title.clone()),
        summary: request.summary.or_else(|| existing_context.summary.clone()),
        content: request
            .content
            .unwrap_or_else(|| existing_context.content.clone()),
        metadata: request
            .metadata
            .map(|m| m.into_iter().collect())
            .unwrap_or_else(|| existing_context.metadata.clone()),
        created_at: existing_context.created_at,
        relevance_score: existing_context.relevance_score,
    };

    drop(manager); // Release the lock before re-acquiring it
    let mut manager = CONTEXT_MANAGER.lock().await;
    match manager.update_context(&conv_id, &context_id, updated_context.clone()) {
        Ok(context) => Ok(Json(UpdateContextResponse {
            status: Status::Success,
            context: Some(context),
            error: None,
        })),
        Err(e) => Ok(Json(UpdateContextResponse {
            status: Status::Error,
            context: None,
            error: Some(format!("Failed to update context: {}", e)),
        })),
    }
}
