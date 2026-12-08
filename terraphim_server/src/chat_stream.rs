//! Per-request chat cancellation and delivery of provider deltas as SSE.
mod role_search;
pub(crate) use role_search::{RoleSearch, stored_trace};

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Extension, Json};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response, Sse, sse::Event};
use futures_util::stream;
use protocol_engine_events::EngineEvent;
use serde::Deserialize;
use serde_json::{Value, json};
use terraphim_service::llm::{ChatOptions, LlmClient};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::{Uuid, Variant, Version};

use crate::error::{ApiError, Result};

#[derive(Default)]
struct Requests {
    active: HashMap<Uuid, CancellationToken>,
    // A fast Stop can reach the listener before its corresponding chat POST.
    early_stops: HashMap<Uuid, Instant>,
}

#[derive(Default, Clone)]
pub(crate) struct ActiveChats(Arc<Mutex<Requests>>);

pub(crate) struct Turn {
    pub(crate) stop: CancellationToken,
    registration: Option<(ActiveChats, Uuid)>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some((chats, id)) = &self.registration {
            chats.0.lock().unwrap().active.remove(id);
        }
    }
}

fn validate_capability(id: Uuid) -> Result<()> {
    if id.get_variant() != Variant::RFC4122 || id.get_version() != Some(Version::Random) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("Expected a random request UUID"),
        ));
    }
    Ok(())
}

impl ActiveChats {
    pub(crate) fn register(&self, id: Option<Uuid>) -> Result<Turn> {
        let stop = CancellationToken::new();
        if let Some(id) = id {
            validate_capability(id)?;
            let mut requests = self.0.lock().unwrap();
            if requests.active.contains_key(&id) {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    anyhow::anyhow!("Duplicate active request"),
                ));
            }
            if requests
                .early_stops
                .get(&id)
                .is_some_and(|expires| *expires > Instant::now())
            {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    anyhow::anyhow!("Chat stopped"),
                ));
            }
            requests.active.insert(id, stop.clone());
        }
        Ok(Turn {
            stop,
            registration: id.map(|id| (self.clone(), id)),
        })
    }

    fn stop(&self, id: Uuid) -> Result<()> {
        validate_capability(id)?;
        let mut requests = self.0.lock().unwrap();
        if let Some(stop) = requests.active.get(&id) {
            stop.cancel();
        } else {
            let now = Instant::now();
            requests.early_stops.retain(|_, expires| *expires > now);
            if requests.early_stops.len() >= 512 && !requests.early_stops.contains_key(&id) {
                return Err(ApiError(
                    StatusCode::TOO_MANY_REQUESTS,
                    anyhow::anyhow!("Too many early cancellation requests"),
                ));
            }
            requests
                .early_stops
                .insert(id, now + Duration::from_secs(30));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub(crate) struct CancelChat {
    request_id: Uuid,
}

pub(crate) async fn cancel(
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Extension(chats): Extension<ActiveChats>,
    Json(request): Json<CancelChat>,
) -> Result<StatusCode> {
    if !peer.is_some_and(|Extension(ConnectInfo(addr))| addr.ip().is_loopback()) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            anyhow::anyhow!("Local connections only"),
        ));
    }
    chats.stop(request.request_id)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn accepts_events(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|media| {
            let mut params = media.split(';').map(str::trim);
            params
                .next()
                .is_some_and(|mime| mime.eq_ignore_ascii_case("text/event-stream"))
                && !params.filter_map(|p| p.split_once('=')).any(|(k, v)| {
                    k.trim().eq_ignore_ascii_case("q")
                        && v.trim()
                            .parse::<f32>()
                            .map_or(true, |q| !(q > 0.0 && q <= 1.0))
                })
        })
}

/// A bounded queue preserves backpressure. The provider future and stream are
/// dropped even when cancelled while opening, blocked upstream or blocked on
/// a slow consumer. No model task survives the HTTP body's receiver.
pub(crate) fn respond(
    turn: Turn,
    llm: Arc<dyn LlmClient>,
    messages: Vec<Value>,
    opts: ChatOptions,
    search: Option<RoleSearch>,
    include_usage: bool,
) -> Response {
    let rx = stream_events(turn, llm, messages, opts, search, include_usage);
    let events = stream::unfold(rx, |mut rx| async {
        let value = rx.recv().await?;
        Some((
            Ok::<Event, Infallible>(Event::default().data(value.to_string())),
            rx,
        ))
    });
    Sse::new(events).into_response()
}

fn stream_events(
    turn: Turn,
    llm: Arc<dyn LlmClient>,
    mut messages: Vec<Value>,
    opts: ChatOptions,
    search: Option<RoleSearch>,
    include_usage: bool,
) -> mpsc::Receiver<Value> {
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        // Only the opt-in response includes the published transcript vocabulary.
        let message_id = (search.is_some() || include_usage).then(|| Uuid::new_v4().to_string());
        let generate = async {
            if let Some(id) = &message_id {
                tx.send(json!({"event": EngineEvent::MessageStart { id: id.clone(), role: "assistant".into() }}))
                    .await.map_err(|_| "Client disconnected")?;
            }
            if let Some(search) = search {
                let reference = search.run(&tx).await?;
                let position = messages
                    .iter()
                    .rposition(|message| message["role"] == "user")
                    .unwrap_or(messages.len());
                messages.insert(position, reference);
            }
            log::debug!("Chat stream opening upstream");
            let mut upstream = llm
                .chat_completion_stream(messages, opts)
                .await
                .map_err(|_| "The provider interrupted the reply")?;
            // Reserve capacity before asking the provider for another delta.
            while let Ok(permit) = tx.reserve().await {
                let Some(delta) = upstream
                    .next_delta()
                    .await
                    .map_err(|_| "The provider interrupted the reply")?
                else {
                    break;
                };
                let frame = match &message_id {
                    Some(id) => {
                        json!({"event": EngineEvent::MessageDelta { id: id.clone(), text: delta }})
                    }
                    None => json!({"delta": delta}),
                };
                permit.send(frame);
            }
            Ok::<_, &'static str>(upstream.token_usage())
        };
        let terminal = tokio::select! {
            biased;
            _ = tx.closed() => {
                log::info!("Chat stream disconnected; dropping upstream generation");
                return;
            }
            _ = turn.stop.cancelled() => {
                log::info!("Chat stream cancelled; dropping upstream generation");
                json!({"status":"error","done":true,"error":"Chat stopped"})
            },
            result = generate => match result {
                Ok(usage) => {
                    if let Some(usage) = usage.filter(|_| include_usage) {
                        let event = EngineEvent::UsageUpdate {
                            input_tokens: usage.input_tokens,
                            output_tokens: usage.output_tokens,
                        };
                        if tx.send(json!({"event": event})).await.is_err() {
                            return;
                        }
                    }
                    log::info!("Chat stream completed");
                    match &message_id {
                        Some(id) => json!({"status":"success","done":true,"event":EngineEvent::MessageEnd { id: id.clone() }}),
                        None => json!({"status":"success","done":true}),
                    }
                },
                Err(reason) => json!({"status":"error","done":true,"error":reason}),
            }
        };
        drop(turn);
        let _ = tx.send(terminal).await;
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_is_scoped_to_one_generation() {
        let chats = ActiveChats::default();
        let id = Uuid::new_v4();
        let active = chats.register(Some(id)).unwrap();
        let sibling = chats.register(Some(Uuid::new_v4())).unwrap();
        assert!(matches!(
            chats.register(Some(id)),
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        chats.stop(id).unwrap();
        chats.stop(id).unwrap();
        assert!(active.stop.is_cancelled());
        assert!(!sibling.stop.is_cancelled());
        drop(active);
        assert!(!chats.0.lock().unwrap().active.contains_key(&id));
        assert_eq!(chats.0.lock().unwrap().active.len(), 1);
    }

    #[test]
    fn cancelled_before_registration_does_not_open_the_provider() {
        let chats = ActiveChats::default();
        let id = Uuid::new_v4();
        chats.stop(id).unwrap();
        assert!(matches!(
            chats.register(Some(id)),
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert!(matches!(
            chats.register(Some(id)),
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert!(chats.0.lock().unwrap().active.is_empty());
        assert!(chats.register(Some(Uuid::nil())).is_err());
        assert!(chats.stop(Uuid::nil()).is_err());
    }

    #[test]
    fn accept_stream_requires_an_enabled_event_stream_media_type() {
        let mut headers = HeaderMap::new();
        assert!(!accepts_events(&headers));
        headers.insert(
            header::ACCEPT,
            "text/event-stream;q=0, application/json".parse().unwrap(),
        );
        assert!(!accepts_events(&headers));
        headers.append(header::ACCEPT, "text/event-stream;q=0.8".parse().unwrap());
        assert!(accepts_events(&headers));
    }
}

#[cfg(all(test, feature = "ollama"))]
mod lifecycle;
