//! Security policy for the configuration plane (`/config*` endpoints).
//!
//! Issue #3543. The configuration endpoints can read and replace every role,
//! haystack and LLM key the server holds, so they are guarded separately from
//! the search API:
//!
//! * **Authentication.** A bearer key from `TERRAPHIM_SERVER_API_KEY`, compared
//!   in constant time over SHA-256 digests of both sides (the pattern used by
//!   the terraphim-llm-proxy management plane). With no key configured every
//!   config request is refused with 403, unless the server is bound to a
//!   loopback address and `TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK=1`
//!   is set as an explicit developer opt-in.
//! * **Host guard (DNS rebinding).** In that unauthenticated loopback mode a
//!   config request whose `Host` is not `localhost`, a loopback IP literal or
//!   a name in `TERRAPHIM_SERVER_ALLOWED_HOSTS` (comma separated) is refused
//!   with 403, so a page on an attacker domain that resolves to 127.0.0.1
//!   cannot reach the config plane through the browser.
//! * **Content type.** Writes only accept `Content-Type: application/json`
//!   (415 otherwise), so a cross-site "simple" form post cannot reach them.
//! * **CORS.** An origin allow-list from `TERRAPHIM_SERVER_CORS_ORIGINS`
//!   (comma separated), defaulting to the Tauri desktop origins only. Wildcard
//!   origins are never accepted and credentials are never allowed.
//! * **Redaction.** Every JSON field whose name contains one of
//!   [`SECRET_KEY_MARKERS`] (`api_key`, `secret`, `token`, `password`,
//!   `passwd`, `credential`, `private_key`, `access_key`, `client_key`,
//!   `authorization`, `passphrase`, `signing_key`, `encryption_key`,
//!   `webhook_key`, `cookie`) is replaced by `"[REDACTED]"` in responses. On write, a
//!   `"[REDACTED]"` value keeps the stored secret; a marker with nothing stored
//!   behind it is rejected.
//! * **Optimistic concurrency.** `GET /config` carries an opaque `ETag`
//!   (HMAC-SHA256 of the canonical config JSON under a random key drawn once
//!   per process, so it cannot be used to check guesses at redacted secrets,
//!   and tags do not survive a restart). Writes must send a matching `If-Match`: a
//!   missing header returns 428, a stale one 412.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use axum::{
    Json,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use hmac::{Hmac, Mac};
use rand::{TryRng, rngs::SysRng};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tower_http::cors::{AllowOrigin, CorsLayer};

use crate::error::{ErrorResponse, Status};

/// Environment variable holding the config-plane bearer key.
pub const API_KEY_ENV: &str = "TERRAPHIM_SERVER_API_KEY";
/// Environment variable enabling unauthenticated config access on loopback.
pub const ALLOW_UNAUTHENTICATED_LOOPBACK_ENV: &str =
    "TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK";
/// Environment variable holding the comma-separated CORS origin allow-list.
pub const CORS_ORIGINS_ENV: &str = "TERRAPHIM_SERVER_CORS_ORIGINS";
/// Environment variable holding extra `Host` names admitted in loopback mode.
pub const ALLOWED_HOSTS_ENV: &str = "TERRAPHIM_SERVER_ALLOWED_HOSTS";

/// Origins used when `TERRAPHIM_SERVER_CORS_ORIGINS` is unset: the Tauri
/// desktop webview origins (`tauri://localhost` on macOS and Linux,
/// `http(s)://tauri.localhost` on Windows for Tauri 2 and 1 respectively)
/// and the desktop Vite dev server (`yarn dev`, default port 5173).
pub const DEFAULT_CORS_ORIGINS: &[&str] = &[
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
    "http://localhost:5173",
    "http://127.0.0.1:5173",
];

/// Literal that replaces secret values in config responses.
pub const REDACTED: &str = "[REDACTED]";

/// Substrings that mark a JSON key as carrying a secret.
///
/// Matching rule (see [`is_secret_key`]): the key is normalised by splitting
/// camelCase at a lower-to-upper boundary, mapping every character that is
/// not an ASCII letter or digit to `_` and lowercasing; it is a secret when
/// the result contains any marker as a substring. So `apiKey`, `API-KEY` and
/// `llm_api_key` all match `api_key`, and `credential` also covers
/// `credentials` and `aws_credentials_file`. Substring matching errs towards
/// redacting: a benign key that happens to contain a marker is redacted and
/// restored on write, which costs nothing, while a missed secret leaks. Keys
/// that only share a prefix with a marker, such as `author` against
/// `authorization`, do not match.
pub const SECRET_KEY_MARKERS: &[&str] = &[
    "api_key",
    "secret",
    "token",
    "password",
    "passwd",
    "credential",
    "private_key",
    "access_key",
    "client_key",
    "authorization",
    "passphrase",
    "signing_key",
    "encryption_key",
    "webhook_key",
    "cookie",
];

/// Serialises config writers so the `If-Match` check, persistence and swap
/// of one write cannot interleave with another.
pub type ConfigWriteLock = Arc<tokio::sync::Mutex<()>>;

/// How the config endpoints authenticate callers.
#[derive(Clone)]
pub enum ConfigAuth {
    /// A bearer key is required; only its SHA-256 digest is kept.
    ApiKey([u8; 32]),
    /// No key configured, loopback bind, explicit opt-in: no authentication,
    /// but the `Host` header must name a loopback host or an allowed host.
    UnauthenticatedLoopback {
        /// Extra host names (lower case, without port) admitted besides the
        /// loopback names, from `TERRAPHIM_SERVER_ALLOWED_HOSTS`.
        allowed_hosts: Vec<String>,
    },
    /// No key configured: every config request is refused with 403.
    Disabled {
        /// Operator-facing explanation returned in the 403 body.
        reason: &'static str,
    },
}

impl std::fmt::Debug for ConfigAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApiKey(_) => f.write_str("ApiKey([REDACTED])"),
            Self::UnauthenticatedLoopback { allowed_hosts } => f
                .debug_struct("UnauthenticatedLoopback")
                .field("allowed_hosts", allowed_hosts)
                .finish(),
            Self::Disabled { reason } => {
                f.debug_struct("Disabled").field("reason", reason).finish()
            }
        }
    }
}

const REASON_NO_KEY: &str = "config endpoints are disabled: set TERRAPHIM_SERVER_API_KEY and send \
     it as `Authorization: Bearer <key>`";
const REASON_NOT_LOOPBACK: &str = "config endpoints are disabled: \
     TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK only applies to a loopback bind; set \
     TERRAPHIM_SERVER_API_KEY instead";

const REASON_BAD_HOST: &str = "config endpoints in unauthenticated loopback mode only accept a \
     loopback Host (localhost, 127.0.0.1, [::1]) or one listed in TERRAPHIM_SERVER_ALLOWED_HOSTS";

impl ConfigAuth {
    /// Require `key` as a bearer token.
    pub fn with_api_key(key: &str) -> Self {
        Self::ApiKey(hash_secret(key))
    }

    /// Resolve the policy from raw setting values.
    ///
    /// `bind` is the address the server listens on; `None` (an unknown bind,
    /// as in a router built without a listener) never honours the loopback
    /// opt-in. An empty key counts as unset. `allowed_hosts` only matters in
    /// loopback mode; see [`parse_allowed_hosts`].
    pub fn resolve(
        api_key: Option<&str>,
        allow_unauthenticated_loopback: bool,
        bind: Option<SocketAddr>,
        allowed_hosts: Vec<String>,
    ) -> Self {
        match api_key.map(str::trim).filter(|key| !key.is_empty()) {
            Some(key) => Self::with_api_key(key),
            None if allow_unauthenticated_loopback
                && bind.is_some_and(|addr| addr.ip().is_loopback()) =>
            {
                Self::UnauthenticatedLoopback { allowed_hosts }
            }
            None if allow_unauthenticated_loopback => Self::Disabled {
                reason: REASON_NOT_LOOPBACK,
            },
            None => Self::Disabled {
                reason: REASON_NO_KEY,
            },
        }
    }

    /// Check a request against the policy. `host` is the request's target
    /// host (the `Host` header, or the URI authority for HTTP/2).
    pub fn check(&self, headers: &HeaderMap, host: Option<&str>) -> Result<(), Rejection> {
        match self {
            Self::UnauthenticatedLoopback { allowed_hosts } => {
                if host.is_some_and(|host| is_allowed_host(host, allowed_hosts)) {
                    Ok(())
                } else {
                    Err(reject(StatusCode::FORBIDDEN, REASON_BAD_HOST))
                }
            }
            Self::Disabled { reason } => Err(reject(StatusCode::FORBIDDEN, reason)),
            Self::ApiKey(expected) => match bearer_token(headers) {
                Some(token) if constant_time_eq(&hash_secret(token), expected) => Ok(()),
                Some(_) => Err(Box::new(unauthorised("invalid API key"))),
                None => Err(Box::new(unauthorised(
                    "missing API key: send `Authorization: Bearer <TERRAPHIM_SERVER_API_KEY>`",
                ))),
            },
        }
    }
}

/// Security settings shared by the router: config-plane auth and CORS.
#[derive(Debug, Clone)]
pub struct ServerSecurity {
    /// Authentication policy for the `/config*` endpoints.
    pub config_auth: ConfigAuth,
    /// Origins allowed to make cross-origin requests.
    pub cors_origins: Vec<HeaderValue>,
}

impl ServerSecurity {
    /// Require `key` on the config endpoints and allow the default origins.
    pub fn with_api_key(key: &str) -> Self {
        Self {
            config_auth: ConfigAuth::with_api_key(key),
            cors_origins: default_cors_origins(),
        }
    }

    /// Read the policy from the process environment for a server bound to
    /// `bind` and log the outcome.
    pub fn from_env(bind: Option<SocketAddr>) -> Self {
        let security = Self::from_lookup(bind, |name| std::env::var(name).ok());
        security.log_startup(bind);
        security
    }

    /// Resolve the policy from a variable lookup (pure; used by `from_env`).
    pub fn from_lookup(bind: Option<SocketAddr>, lookup: impl Fn(&str) -> Option<String>) -> Self {
        let api_key = lookup(API_KEY_ENV);
        let allow_loopback =
            lookup(ALLOW_UNAUTHENTICATED_LOOPBACK_ENV).is_some_and(|value| value.trim() == "1");
        let cors_origins = match lookup(CORS_ORIGINS_ENV) {
            Some(raw) => parse_cors_origins(&raw),
            None => default_cors_origins(),
        };
        let allowed_hosts = lookup(ALLOWED_HOSTS_ENV)
            .map(|raw| parse_allowed_hosts(&raw))
            .unwrap_or_default();
        Self {
            config_auth: ConfigAuth::resolve(
                api_key.as_deref(),
                allow_loopback,
                bind,
                allowed_hosts,
            ),
            cors_origins,
        }
    }

    fn log_startup(&self, bind: Option<SocketAddr>) {
        match &self.config_auth {
            ConfigAuth::ApiKey(_) => {
                log::info!("Config endpoints require a bearer key ({API_KEY_ENV})");
            }
            ConfigAuth::UnauthenticatedLoopback { allowed_hosts } => log::warn!(
                "{ALLOW_UNAUTHENTICATED_LOOPBACK_ENV}=1 on loopback bind {bind:?}: config \
                 endpoints accept UNAUTHENTICATED requests (developer mode only) whose Host is \
                 loopback or one of {allowed_hosts:?}"
            ),
            ConfigAuth::Disabled { reason } => log::warn!("{reason}"),
        }
        let origins: Vec<&str> = self
            .cors_origins
            .iter()
            .filter_map(|origin| origin.to_str().ok())
            .collect();
        log::info!("CORS allowed origins: {origins:?}");
    }

    /// CORS layer allowing only the configured origins, without credentials.
    pub fn cors_layer(&self) -> CorsLayer {
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(self.cors_origins.clone()))
            .allow_methods([
                Method::GET,
                Method::POST,
                Method::PUT,
                Method::DELETE,
                Method::OPTIONS,
            ])
            .allow_headers([
                header::AUTHORIZATION,
                header::CONTENT_TYPE,
                header::ACCEPT,
                header::IF_MATCH,
            ])
            .expose_headers([header::ETAG])
    }
}

/// The default CORS allow-list as header values.
pub fn default_cors_origins() -> Vec<HeaderValue> {
    DEFAULT_CORS_ORIGINS
        .iter()
        .map(|origin| HeaderValue::from_static(origin))
        .collect()
}

/// Parse a comma-separated origin list. Empty entries, wildcards and values
/// that are not valid header values are dropped with a warning.
pub fn parse_cors_origins(raw: &str) -> Vec<HeaderValue> {
    raw.split(',')
        .map(|origin| origin.trim().trim_end_matches('/'))
        .filter(|origin| !origin.is_empty())
        .filter_map(|origin| {
            if origin.contains('*') {
                log::warn!("{CORS_ORIGINS_ENV}: wildcard origin `{origin}` ignored");
                return None;
            }
            match HeaderValue::from_str(origin) {
                Ok(value) => Some(value),
                Err(_) => {
                    log::warn!("{CORS_ORIGINS_ENV}: invalid origin `{origin}` ignored");
                    None
                }
            }
        })
        .collect()
}

/// Parse a comma-separated host allow-list into lower-case host names
/// without port. Empty and unparseable entries are dropped with a warning.
pub fn parse_allowed_hosts(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| match host_name(entry) {
            Some(name) => Some(name),
            None => {
                log::warn!("{ALLOWED_HOSTS_ENV}: invalid host `{entry}` ignored");
                None
            }
        })
        .collect()
}

/// Lower-case host name of a `Host` value (`name`, `name:port`, `[v6]` or
/// `[v6]:port`), or `None` when it is malformed (including an unbracketed
/// IPv6 literal or a non-numeric port).
fn host_name(value: &str) -> Option<String> {
    let value = value.trim();
    let (name, port) = if let Some(bracketed) = value.strip_prefix('[') {
        let (inside, rest) = bracketed.split_once(']')?;
        let port = match rest {
            "" => None,
            rest => Some(rest.strip_prefix(':')?),
        };
        (format!("[{inside}]"), port)
    } else {
        match value.split_once(':') {
            Some((name, port)) => (name.to_string(), Some(port)),
            None => (value.to_string(), None),
        }
    };
    let bad_port =
        port.is_some_and(|port| port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()));
    (!bad_port && !name.is_empty() && name != "[]").then(|| name.to_ascii_lowercase())
}

/// Whether `host` names `localhost`, a loopback IP literal, or a host in
/// `allowed_hosts` (already normalised by [`parse_allowed_hosts`]).
pub fn is_allowed_host(host: &str, allowed_hosts: &[String]) -> bool {
    let Some(name) = host_name(host) else {
        return false;
    };
    let ip_literal = name.trim_start_matches('[').trim_end_matches(']');
    name == "localhost"
        || ip_literal
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
        || allowed_hosts.contains(&name)
}

/// Axum middleware enforcing [`ConfigAuth`] on the config routes.
pub async fn config_auth_middleware(
    State(auth): State<Arc<ConfigAuth>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| {
            request
                .uri()
                .authority()
                .map(|authority| authority.as_str())
        });
    match auth.check(request.headers(), host) {
        Ok(()) => next.run(request).await,
        Err(response) => *response,
    }
}

/// SHA-256 digest of a secret.
pub fn hash_secret(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

/// Constant-time equality of two digests.
fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|token| !token.is_empty())
}

fn unauthorised(message: &str) -> Response {
    let mut response = error_response(StatusCode::UNAUTHORIZED, message);
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

/// A ready-made error response, boxed to keep `Result` small.
pub type Rejection = Box<Response>;

/// [`error_response`] as a [`Rejection`].
pub fn reject(status: StatusCode, message: &str) -> Rejection {
    Box::new(error_response(status, message))
}

/// JSON error body in the server's standard [`ErrorResponse`] shape.
pub fn error_response(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(ErrorResponse {
            status: Status::Error,
            message: message.to_string(),
            category: None,
            recoverable: None,
        }),
    )
        .into_response()
}

/// Whether a JSON key name carries a secret value. This one classifier drives
/// both [`redact_in_place`] and [`resolve_redacted`], so every field that is
/// redacted on read is restored on write. See [`SECRET_KEY_MARKERS`] for the
/// matching rule.
pub fn is_secret_key(key: &str) -> bool {
    let normalised = normalise_key(key);
    SECRET_KEY_MARKERS
        .iter()
        .any(|marker| normalised.contains(marker))
}

/// Split camelCase, map separators (`-`, `.`, space and the like) to `_`
/// and lowercase.
fn normalise_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + 4);
    let mut previous_lower = false;
    for character in key.chars() {
        if character.is_ascii_uppercase() && previous_lower {
            out.push('_');
        }
        if character.is_ascii_alphanumeric() {
            out.push(character.to_ascii_lowercase());
        } else {
            out.push('_');
        }
        previous_lower = character.is_ascii_lowercase() || character.is_ascii_digit();
    }
    out
}

/// Replace every non-null secret field with [`REDACTED`], recursively through
/// objects (including flattened `extra` maps) and arrays.
pub fn redact_in_place(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, field) in map.iter_mut() {
                if is_secret_key(key) && !field.is_null() {
                    *field = Value::String(REDACTED.to_string());
                } else {
                    redact_in_place(field);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_in_place),
        _ => {}
    }
}

/// A `[REDACTED]` marker in an incoming body had no stored secret to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedRedaction {
    /// JSON path of the offending field, or of the array element.
    pub path: String,
    /// The element shares its identity with stored elements but cannot be
    /// mapped to exactly one of them.
    pub ambiguous: bool,
}

impl std::fmt::Display for UnresolvedRedaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.ambiguous {
            write!(
                f,
                "`{}` carries {REDACTED} but does not match exactly one stored element; send the real values",
                self.path
            )
        } else {
            write!(
                f,
                "`{}` is {REDACTED} but no secret is stored there; send the real value",
                self.path
            )
        }
    }
}

impl std::error::Error for UnresolvedRedaction {}

/// Replace every `[REDACTED]` secret in `incoming` with the value stored at
/// the same place in `stored`.
///
/// Objects match by key (roles are keyed by name). Array elements match by
/// identity (`location` plus `service`, then `name`, then `id`) and occurrence,
/// see [`match_elements`]; elements with none of those keys fall back to the
/// same index. A marker with no stored non-null counterpart is an error, as is
/// a marked element that shares an identity with stored elements but maps to
/// none of them, so the literal can never become a secret and one element can
/// never receive another's.
pub fn resolve_redacted(incoming: &mut Value, stored: &Value) -> Result<(), UnresolvedRedaction> {
    resolve_at(incoming, Some(stored), "$")
}

fn resolve_at(
    incoming: &mut Value,
    stored: Option<&Value>,
    path: &str,
) -> Result<(), UnresolvedRedaction> {
    match incoming {
        Value::Object(map) => {
            for (key, field) in map.iter_mut() {
                let field_path = format!("{path}.{key}");
                let stored_field = stored.and_then(|value| value.get(key));
                if is_secret_key(key) && field.as_str() == Some(REDACTED) {
                    match stored_field {
                        Some(previous)
                            if !previous.is_null() && previous.as_str() != Some(REDACTED) =>
                        {
                            *field = previous.clone();
                        }
                        _ => {
                            return Err(UnresolvedRedaction {
                                path: field_path,
                                ambiguous: false,
                            });
                        }
                    }
                } else {
                    resolve_at(field, stored_field, &field_path)?;
                }
            }
            Ok(())
        }
        Value::Array(items) => {
            let stored_items = stored
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let matches = match_elements(items, stored_items);
            for (index, item) in items.iter_mut().enumerate() {
                let item_path = format!("{path}[{index}]");
                let counterpart = matches[index].map(|position| &stored_items[position]);
                if counterpart.is_none()
                    && has_marker(item)
                    && stored_items
                        .iter()
                        .any(|stored| same_identity(item, stored))
                {
                    return Err(UnresolvedRedaction {
                        path: item_path,
                        ambiguous: true,
                    });
                }
                resolve_at(item, counterpart, &item_path)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

const IDENTITY_KEYS: &[&[&str]] = &[&["location", "service"], &["name"], &["id"]];

/// The identity keys of an array element, or `None` when it has none and
/// matches by position only.
fn identity_keys(item: &Value) -> Option<&'static [&'static str]> {
    IDENTITY_KEYS
        .iter()
        .find(|keys| item.get(keys[0]).is_some())
        .copied()
}

fn same_identity(item: &Value, candidate: &Value) -> bool {
    identity_keys(item)
        .is_some_and(|keys| keys.iter().all(|key| candidate.get(key) == item.get(key)))
}

/// Whether `value` holds a `[REDACTED]` secret anywhere below it.
fn has_marker(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, field)| {
            (is_secret_key(key) && field.as_str() == Some(REDACTED)) || has_marker(field)
        }),
        Value::Array(items) => items.iter().any(has_marker),
        _ => false,
    }
}

fn redacted_copy(value: &Value) -> Value {
    let mut copy = value.clone();
    redact_in_place(&mut copy);
    copy
}

/// Map each incoming array element to at most one stored element, each stored
/// element used at most once.
///
/// Identities are not unique (two haystacks may share `location` and
/// `service`), so the match is by occurrence, in four passes:
/// 1. same position, same identity and same non-secret content;
/// 2. the only unused stored element with the same identity and content;
/// 3. same position, for elements without identity keys only;
/// 4. the only unused stored element left with the same identity (an edited
///    element whose identity is no longer shared by any unused element).
///
/// Position alone never maps an element that has identity keys: an inserted
/// or removed element shifts duplicates, so an edited duplicate is matched
/// only when exactly one candidate is left. An element that none of these
/// maps stays unmatched, so its markers cannot borrow another's secret.
fn match_elements(items: &[Value], stored: &[Value]) -> Vec<Option<usize>> {
    let incoming_content: Vec<Value> = items.iter().map(redacted_copy).collect();
    let stored_content: Vec<Value> = stored.iter().map(redacted_copy).collect();
    let mut consumed = vec![false; stored.len()];
    let mut matches = vec![None; items.len()];

    let positional = |index: usize, consumed: &[bool], same_content: bool| {
        let item = &items[index];
        if index >= stored.len() || consumed[index] {
            return false;
        }
        match identity_keys(item) {
            None => !same_content || incoming_content[index] == stored_content[index],
            Some(_) => {
                same_content
                    && same_identity(item, &stored[index])
                    && incoming_content[index] == stored_content[index]
            }
        }
    };
    let only_unused = |index: usize, consumed: &[bool], same_content: bool| {
        let item = &items[index];
        identity_keys(item)?;
        let mut candidates = (0..stored.len()).filter(|&position| {
            !consumed[position]
                && same_identity(item, &stored[position])
                && (!same_content || incoming_content[index] == stored_content[position])
        });
        let first = candidates.next()?;
        candidates.next().is_none().then_some(first)
    };

    for same_content in [true, false] {
        for index in 0..items.len() {
            if matches[index].is_none() && positional(index, &consumed, same_content) {
                matches[index] = Some(index);
                consumed[index] = true;
            }
        }
        for (index, matched) in matches.iter_mut().enumerate() {
            if matched.is_some() {
                continue;
            }
            if let Some(position) = only_unused(index, &consumed, same_content) {
                *matched = Some(position);
                consumed[position] = true;
            }
        }
    }
    matches
}

/// Strong entity tag for a config: quoted hex HMAC-SHA256 of its canonical
/// JSON (object keys sorted at every depth, so map iteration order is
/// irrelevant), keyed with [`etag_key`].
///
/// The tag covers the full, unredacted config, so a change to a secret alone
/// still invalidates earlier tags. It is keyed rather than a plain digest
/// because it is sent next to the redacted body: a plain hash would let a
/// client confirm a guessed secret offline by re-hashing the config with the
/// guess in place.
pub fn config_etag(config: &impl serde::Serialize) -> serde_json::Result<String> {
    let canonical = canonicalise(serde_json::to_value(config)?);
    let mut mac = HmacSha256::new_from_slice(etag_key()).expect("HMAC takes a key of any length");
    mac.update(&serde_json::to_vec(&canonical)?);
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(format!("\"{hex}\""))
}

type HmacSha256 = Hmac<Sha256>;

/// The ETag HMAC key: 32 bytes from the operating system RNG, drawn once per
/// process on first use. It is never logged or persisted, so tags from an
/// earlier process no longer match and the client simply reads again.
fn etag_key() -> &'static [u8; 32] {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut key = [0u8; 32];
        SysRng
            .try_fill_bytes(&mut key)
            .expect("the operating system RNG must be available to key config ETags");
        key
    })
}

fn canonicalise(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .into_iter()
                .map(|(key, field)| (key, canonicalise(field)))
                .collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonicalise).collect()),
        other => other,
    }
}

/// Outcome of an `If-Match` precondition check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Precondition {
    /// The header names the current entity tag.
    Matches,
    /// The header is absent (428 Precondition Required).
    Missing,
    /// The header names only other tags (412 Precondition Failed).
    Stale,
}

/// Check `If-Match` against `current_etag` using strong comparison. `*` and
/// weak tags never match: a writer must prove which version it read.
pub fn check_if_match(headers: &HeaderMap, current_etag: &str) -> Precondition {
    let values: Vec<&HeaderValue> = headers.get_all(header::IF_MATCH).iter().collect();
    if values.is_empty() {
        return Precondition::Missing;
    }
    let matches = values
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|tag| tag == current_etag);
    if matches {
        Precondition::Matches
    } else {
        Precondition::Stale
    }
}

/// Map a failed precondition to its response.
pub fn precondition_response(precondition: Precondition) -> Option<Response> {
    match precondition {
        Precondition::Matches => None,
        Precondition::Missing => Some(error_response(
            StatusCode::PRECONDITION_REQUIRED,
            "If-Match is required: send the ETag from GET /config",
        )),
        Precondition::Stale => Some(error_response(
            StatusCode::PRECONDITION_FAILED,
            "config changed since it was read: GET /config again and retry with the new ETag",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bearer(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    impl ConfigAuth {
        /// `check` with a loopback `Host`, for tests about authentication.
        fn check_host(&self, headers: &HeaderMap) -> Result<(), Rejection> {
            self.check(headers, Some("127.0.0.1:8000"))
        }
    }

    fn loopback() -> Option<SocketAddr> {
        Some("127.0.0.1:8000".parse().unwrap())
    }

    #[test]
    fn api_key_accepts_exact_key_and_rejects_equal_length_wrong_key() {
        let auth = ConfigAuth::with_api_key("correct-key-0001");
        assert!(auth.check_host(&bearer("Bearer correct-key-0001")).is_ok());
        let wrong = auth
            .check_host(&bearer("Bearer correct-key-0002"))
            .unwrap_err();
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
        let missing = auth.check_host(&HeaderMap::new()).unwrap_err();
        assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(missing.headers()[header::WWW_AUTHENTICATE], "Bearer");
    }

    #[test]
    fn bearer_scheme_is_case_insensitive_and_other_schemes_fail() {
        let auth = ConfigAuth::with_api_key("k");
        assert!(auth.check_host(&bearer("bearer k")).is_ok());
        assert!(auth.check_host(&bearer("Basic k")).is_err());
        assert!(auth.check_host(&bearer("Bearer ")).is_err());
    }

    #[test]
    fn unset_key_refuses_with_403() {
        let auth = ConfigAuth::resolve(None, false, loopback(), vec![]);
        let response = auth.check_host(&bearer("Bearer anything")).unwrap_err();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let empty = ConfigAuth::resolve(Some("  "), false, loopback(), vec![]);
        assert!(matches!(empty, ConfigAuth::Disabled { .. }));
    }

    #[test]
    fn loopback_opt_in_needs_both_loopback_bind_and_variable() {
        assert!(matches!(
            ConfigAuth::resolve(None, true, loopback(), vec![]),
            ConfigAuth::UnauthenticatedLoopback { .. }
        ));
        assert!(matches!(
            ConfigAuth::resolve(None, true, Some("[::1]:8000".parse().unwrap()), vec![]),
            ConfigAuth::UnauthenticatedLoopback { .. }
        ));
        for bind in [Some("0.0.0.0:8000".parse().unwrap()), None] {
            let auth = ConfigAuth::resolve(None, true, bind, vec![]);
            assert_eq!(
                auth.check_host(&HeaderMap::new()).unwrap_err().status(),
                StatusCode::FORBIDDEN
            );
        }
        assert!(matches!(
            ConfigAuth::resolve(None, false, loopback(), vec![]),
            ConfigAuth::Disabled { .. }
        ));
        // A configured key always wins over the opt-in.
        assert!(matches!(
            ConfigAuth::resolve(Some("k"), true, loopback(), vec![]),
            ConfigAuth::ApiKey(_)
        ));
    }

    #[test]
    fn from_lookup_reads_variables() {
        let security = ServerSecurity::from_lookup(loopback(), |name| match name {
            ALLOW_UNAUTHENTICATED_LOOPBACK_ENV => Some("1".into()),
            CORS_ORIGINS_ENV => Some("http://localhost:5173, *".into()),
            ALLOWED_HOSTS_ENV => Some(" Dev.Example:8000 ,, bad:port ".into()),
            _ => None,
        });
        match &security.config_auth {
            ConfigAuth::UnauthenticatedLoopback { allowed_hosts } => {
                assert_eq!(allowed_hosts, &vec!["dev.example".to_string()]);
            }
            other => panic!("expected loopback mode, got {other:?}"),
        }
        assert_eq!(security.cors_origins, vec!["http://localhost:5173"]);

        let defaults = ServerSecurity::from_lookup(loopback(), |_| None);
        assert_eq!(defaults.cors_origins, default_cors_origins());
        assert!(matches!(defaults.config_auth, ConfigAuth::Disabled { .. }));
    }

    #[test]
    fn default_cors_origins_include_tauri_and_vite_dev_server() {
        let origins = default_cors_origins();
        for origin in [
            "tauri://localhost",
            "http://tauri.localhost",
            "http://localhost:5173",
            "http://127.0.0.1:5173",
        ] {
            assert!(origins.iter().any(|value| value == origin), "{origin}");
        }
    }

    #[test]
    fn host_guard_admits_loopback_names_and_listed_hosts_only() {
        let allowed = parse_allowed_hosts("desktop.internal");
        for host in [
            "localhost",
            "localhost:8000",
            "LOCALHOST:8000",
            "127.0.0.1",
            "127.0.0.1:8000",
            "[::1]",
            "[::1]:8000",
            "desktop.internal:9000",
        ] {
            assert!(is_allowed_host(host, &allowed), "{host}");
        }
        for host in [
            "evil.example",
            "evil.example:8000",
            "localhost.evil.example",
            "127.0.0.1.evil.example",
            "::1",
            "localhost:",
            "localhost:80a",
            "[::1]x",
            "user@localhost",
            "",
        ] {
            assert!(!is_allowed_host(host, &allowed), "{host}");
        }
    }

    #[test]
    fn loopback_mode_rejects_foreign_or_missing_host_with_403() {
        let auth = ConfigAuth::resolve(None, true, loopback(), vec![]);
        assert!(
            auth.check(&HeaderMap::new(), Some("localhost:8000"))
                .is_ok()
        );
        for host in [Some("evil.example"), None] {
            let response = auth.check(&HeaderMap::new(), host).unwrap_err();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{host:?}");
        }
        // With a key the Host is not consulted: the key is the guard.
        let keyed = ConfigAuth::with_api_key("k");
        assert!(
            keyed
                .check(&bearer("Bearer k"), Some("server.example"))
                .is_ok()
        );
    }

    #[test]
    fn cors_parsing_drops_wildcards_blanks_and_trailing_slashes() {
        let origins =
            parse_cors_origins(" https://a.example/ ,,*,https://*.example, tauri://localhost");
        assert_eq!(origins, vec!["https://a.example", "tauri://localhost"]);
        assert!(parse_cors_origins("").is_empty());
    }

    #[test]
    fn debug_never_prints_key_digest() {
        let rendered = format!("{:?}", ConfigAuth::with_api_key("secret"));
        assert_eq!(rendered, "ApiKey([REDACTED])");
    }

    #[test]
    fn secret_markers_match_case_and_camel_case() {
        for key in [
            "llm_api_key",
            "openrouter_api_key",
            "apiKey",
            "atomic_server_secret",
            "clientSecret",
            "access_token",
            "TOKEN",
        ] {
            assert!(is_secret_key(key), "{key}");
        }
        for key in ["name", "location", "llm_model", "key_rotation"] {
            assert!(!is_secret_key(key), "{key}");
        }
    }

    #[test]
    fn new_secret_markers_match_every_key_style() {
        for key in [
            // snake_case
            "db_password",
            "smtp_passwd",
            "aws_credentials",
            "ssh_private_key",
            "s3_access_key",
            "mtls_client_key",
            "proxy_authorization",
            // kebab-case
            "db-password",
            "api-key",
            "private-key",
            "access-key-id",
            "client-key",
            // UPPER
            "PASSWORD",
            "AWS_ACCESS_KEY_ID",
            "PRIVATE_KEY",
            "AUTHORIZATION",
            "CREDENTIALS",
            // camelCase
            "dbPassword",
            "privateKey",
            "accessKey",
            "clientKey",
            "credential",
            "Authorization",
        ] {
            assert!(is_secret_key(key), "{key}");
        }
    }

    #[test]
    fn benign_keys_sharing_a_prefix_are_not_secrets() {
        for key in [
            "author",
            "Author",
            "author_name",
            "access",
            "private",
            "client",
            "session",
            "session_id",
            "signing",
            "encryption",
            "webhook_url",
        ] {
            assert!(!is_secret_key(key), "{key}");
        }
    }

    #[test]
    fn new_markers_redact_and_restore_in_nested_extra_maps() {
        let stored = json!({
            "roles": {
                "Engineer": {
                    "name": "Engineer",
                    "extra": {
                        "db_password": "pw-snake",
                        "smtp-passwd": "pw-kebab",
                        "AWS_CREDENTIALS": "cred-upper",
                        "privateKey": "pk-camel",
                        "nested": {"proxy-authorization": "Basic abc", "author": "Alex"}
                    },
                    "haystacks": [{
                        "location": "https://a",
                        "service": "Quickwit",
                        "extra_parameters": {
                            "access_key": "ak-snake",
                            "client-key": "ck-kebab",
                            "PASSWORD": "pw-upper",
                            "clientKey": "ck-camel",
                            "author": "Alex"
                        }
                    }]
                }
            }
        });
        let mut redacted = stored.clone();
        redact_in_place(&mut redacted);
        let rendered = redacted.to_string();
        for secret in [
            "pw-snake",
            "pw-kebab",
            "cred-upper",
            "pk-camel",
            "Basic abc",
            "ak-snake",
            "ck-kebab",
            "pw-upper",
            "ck-camel",
        ] {
            assert!(!rendered.contains(secret), "{secret} leaked: {rendered}");
        }
        let role = &redacted["roles"]["Engineer"];
        assert_eq!(role["extra"]["nested"]["author"], "Alex");
        assert_eq!(role["haystacks"][0]["extra_parameters"]["author"], "Alex");

        let mut incoming = redacted;
        resolve_redacted(&mut incoming, &stored).unwrap();
        assert_eq!(incoming, stored);
    }

    #[test]
    fn key_material_markers_match_every_key_style() {
        for key in [
            "ssh_passphrase",
            "gpg-passphrase",
            "PASSPHRASE",
            "keyPassphrase",
            "signing_key",
            "signingKey",
            "release-signing-key",
            "encryption_key",
            "encryptionKey",
            "DATA_ENCRYPTION_KEY",
            "webhook_key",
            "webhookKey",
            "github-webhook-key",
            "cookie",
            "session_cookie",
            "authCookie",
            "COOKIE_JAR",
        ] {
            assert!(is_secret_key(key), "{key}");
        }
    }

    #[test]
    fn key_material_markers_redact_and_restore_in_nested_extra_maps() {
        let stored = json!({
            "roles": {
                "Engineer": {
                    "name": "Engineer",
                    "extra": {
                        "ssh_passphrase": "pp-snake",
                        "signingKey": "sk-camel",
                        "nested": {"encryption-key": "ek-kebab", "session": "keep-me"}
                    },
                    "haystacks": [{
                        "location": "https://a",
                        "service": "Quickwit",
                        "extra_parameters": {
                            "WEBHOOK_KEY": "wk-upper",
                            "sessionCookie": "ck-camel",
                            "auth": {"ssh_passphrase": "pp-deep", "signingKey": "sk-deep"},
                            "session_id": "keep-me-too"
                        }
                    }]
                }
            }
        });
        let mut redacted = stored.clone();
        redact_in_place(&mut redacted);
        let rendered = redacted.to_string();
        for secret in [
            "pp-snake", "sk-camel", "ek-kebab", "wk-upper", "ck-camel", "pp-deep", "sk-deep",
        ] {
            assert!(!rendered.contains(secret), "{secret} leaked: {rendered}");
        }
        let role = &redacted["roles"]["Engineer"];
        assert_eq!(role["extra"]["nested"]["session"], "keep-me");
        assert_eq!(
            role["haystacks"][0]["extra_parameters"]["session_id"],
            "keep-me-too"
        );

        let mut incoming = redacted;
        resolve_redacted(&mut incoming, &stored).unwrap();
        assert_eq!(incoming, stored);
    }

    fn stored_config() -> Value {
        json!({
            "roles": {
                "Engineer": {
                    "name": "Engineer",
                    "llm_api_key": "sk-stored",
                    "openrouter_api_key": "or-stored",
                    "haystacks": [
                        {"location": "https://a", "service": "Atomic", "atomic_server_secret": "atomic-a"},
                        {"location": "https://b", "service": "Atomic", "atomic_server_secret": "atomic-b"}
                    ]
                }
            },
            "nested": {"extra": {"deep": {"auth_token": "bearer-stored"}}},
            "absent_secret": null
        })
    }

    #[test]
    fn redaction_covers_typed_fields_extra_maps_and_arrays() {
        let mut value = stored_config();
        redact_in_place(&mut value);
        let rendered = value.to_string();
        for secret in [
            "sk-stored",
            "or-stored",
            "atomic-a",
            "atomic-b",
            "bearer-stored",
        ] {
            assert!(!rendered.contains(secret), "{secret} leaked: {rendered}");
        }
        assert_eq!(value["roles"]["Engineer"]["llm_api_key"], REDACTED);
        assert_eq!(value["nested"]["extra"]["deep"]["auth_token"], REDACTED);
        assert!(value["absent_secret"].is_null());
        assert_eq!(value["roles"]["Engineer"]["name"], "Engineer");
    }

    #[test]
    fn redacted_round_trip_restores_every_stored_secret() {
        let stored = stored_config();
        let mut incoming = stored.clone();
        redact_in_place(&mut incoming);
        resolve_redacted(&mut incoming, &stored).unwrap();
        assert_eq!(incoming, stored);
    }

    #[test]
    fn array_elements_match_by_identity_not_position() {
        let stored = stored_config();
        let mut incoming = stored.clone();
        redact_in_place(&mut incoming);
        // Drop the first haystack: the remaining one must keep `atomic-b`.
        incoming["roles"]["Engineer"]["haystacks"]
            .as_array_mut()
            .unwrap()
            .remove(0);
        resolve_redacted(&mut incoming, &stored).unwrap();
        assert_eq!(
            incoming["roles"]["Engineer"]["haystacks"][0]["atomic_server_secret"],
            "atomic-b"
        );
    }

    /// Two haystacks with the same `location` and `service`: identity alone
    /// does not tell them apart.
    fn duplicate_haystacks() -> Value {
        json!({
            "haystacks": [
                {"location": "https://a", "service": "Atomic", "read_only": true, "atomic_server_secret": "secret-one"},
                {"location": "https://a", "service": "Atomic", "read_only": false, "atomic_server_secret": "secret-two"}
            ]
        })
    }

    fn haystack_secrets(value: &Value) -> Vec<&str> {
        value["haystacks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|haystack| haystack["atomic_server_secret"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn duplicate_identities_keep_their_own_secrets() {
        let stored = duplicate_haystacks();
        let mut incoming = redacted_copy(&stored);
        resolve_redacted(&mut incoming, &stored).unwrap();
        assert_eq!(incoming, stored);

        // Same identity and same non-secret content: only position tells
        // them apart, and each keeps its own secret.
        let mut twins = duplicate_haystacks();
        twins["haystacks"][1]["read_only"] = json!(true);
        let mut incoming = redacted_copy(&twins);
        resolve_redacted(&mut incoming, &twins).unwrap();
        assert_eq!(haystack_secrets(&incoming), ["secret-one", "secret-two"]);
    }

    #[test]
    fn swapped_duplicates_resolve_by_content_never_cross_assigned() {
        let stored = duplicate_haystacks();
        let mut incoming = redacted_copy(&stored);
        incoming["haystacks"].as_array_mut().unwrap().swap(0, 1);
        resolve_redacted(&mut incoming, &stored).unwrap();
        assert_eq!(incoming["haystacks"][0]["read_only"], false);
        assert_eq!(haystack_secrets(&incoming), ["secret-two", "secret-one"]);
    }

    #[test]
    fn duplicate_edited_in_place_keeps_its_own_secret() {
        let stored = duplicate_haystacks();
        let mut incoming = redacted_copy(&stored);
        incoming["haystacks"][1]["read_only"] = json!(true);
        incoming["haystacks"][1]["extra_parameters"] = json!({"k": "v"});
        resolve_redacted(&mut incoming, &stored).unwrap();
        assert_eq!(haystack_secrets(&incoming), ["secret-one", "secret-two"]);
    }

    #[test]
    fn extra_marked_duplicate_without_stored_counterpart_is_rejected() {
        let stored = duplicate_haystacks();
        let mut incoming = redacted_copy(&stored);
        let copy = incoming["haystacks"][0].clone();
        incoming["haystacks"].as_array_mut().unwrap().push(copy);
        let error = resolve_redacted(&mut incoming, &stored).unwrap_err();
        assert_eq!(error.path, "$.haystacks[2]");
        assert!(error.ambiguous);
        assert!(error.to_string().contains("$.haystacks[2]"));

        // Without the marker the extra duplicate is a new element.
        let mut incoming = redacted_copy(&stored);
        incoming["haystacks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"location": "https://a", "service": "Atomic", "atomic_server_secret": "secret-three"}));
        resolve_redacted(&mut incoming, &stored).unwrap();
        assert_eq!(
            haystack_secrets(&incoming),
            ["secret-one", "secret-two", "secret-three"]
        );
    }

    #[test]
    fn ambiguous_reorder_of_edited_duplicates_is_rejected() {
        let stored = duplicate_haystacks();
        // A new element first pushes both duplicates off their positions,
        // and both are edited, so no pass can tell which secret is whose.
        let mut incoming = redacted_copy(&stored);
        let haystacks = incoming["haystacks"].as_array_mut().unwrap();
        haystacks.insert(0, json!({"location": "https://new", "service": "Ripgrep"}));
        haystacks[1]["extra_parameters"] = json!({"edited": "1"});
        haystacks[2]["extra_parameters"] = json!({"edited": "2"});
        let error = resolve_redacted(&mut incoming, &stored).unwrap_err();
        assert_eq!(error.path, "$.haystacks[1]");
        assert!(error.ambiguous);
    }

    #[test]
    fn marker_without_stored_secret_is_rejected() {
        let stored = stored_config();
        let mut new_role = stored.clone();
        new_role["roles"]["Other"] = json!({"name": "Other", "llm_api_key": REDACTED});
        let error = resolve_redacted(&mut new_role, &stored).unwrap_err();
        assert_eq!(error.path, "$.roles.Other.llm_api_key");

        let mut null_slot = stored.clone();
        null_slot["absent_secret"] = json!(REDACTED);
        assert!(resolve_redacted(&mut null_slot, &stored).is_err());
    }

    #[test]
    fn new_real_secret_replaces_stored_one() {
        let stored = stored_config();
        let mut incoming = stored.clone();
        incoming["roles"]["Engineer"]["llm_api_key"] = json!("sk-new");
        resolve_redacted(&mut incoming, &stored).unwrap();
        assert_eq!(incoming["roles"]["Engineer"]["llm_api_key"], "sk-new");
    }

    #[test]
    fn etag_is_order_independent_and_changes_with_content() {
        let a = json!({"b": 1, "a": {"y": 2, "x": 3}});
        let b: Value = serde_json::from_str(r#"{"a": {"x": 3, "y": 2}, "b": 1}"#).unwrap();
        assert_eq!(config_etag(&a).unwrap(), config_etag(&b).unwrap());
        assert_ne!(
            config_etag(&a).unwrap(),
            config_etag(&json!({"b": 2})).unwrap()
        );
        let tag = config_etag(&a).unwrap();
        assert!(tag.starts_with('"') && tag.ends_with('"') && tag.len() == 66);
    }

    #[test]
    fn etag_changes_when_only_a_secret_changes() {
        let stored = stored_config();
        let mut rotated = stored.clone();
        rotated["roles"]["Engineer"]["llm_api_key"] = json!("sk-rotated");
        assert_ne!(
            config_etag(&stored).unwrap(),
            config_etag(&rotated).unwrap()
        );
    }

    #[test]
    fn etag_is_not_a_plain_digest_of_the_config() {
        // A plain SHA-256 would let a client confirm a guessed secret offline
        // by re-hashing the redacted body with the guess filled in.
        let config = stored_config();
        let canonical = serde_json::to_vec(&canonicalise(config.clone())).unwrap();
        let plain: String = Sha256::digest(&canonical)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_ne!(config_etag(&config).unwrap(), format!("\"{plain}\""));
    }

    #[test]
    fn if_match_requires_current_strong_tag() {
        let current = "\"abc\"";
        assert_eq!(
            check_if_match(&HeaderMap::new(), current),
            Precondition::Missing
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            header::IF_MATCH,
            HeaderValue::from_static("\"old\", \"abc\""),
        );
        assert_eq!(check_if_match(&headers, current), Precondition::Matches);
        for stale in ["\"old\"", "*", "W/\"abc\""] {
            let mut headers = HeaderMap::new();
            headers.insert(header::IF_MATCH, HeaderValue::from_static(stale));
            assert_eq!(
                check_if_match(&headers, current),
                Precondition::Stale,
                "{stale}"
            );
        }
        assert_eq!(
            precondition_response(Precondition::Missing)
                .unwrap()
                .status(),
            StatusCode::PRECONDITION_REQUIRED
        );
        assert_eq!(
            precondition_response(Precondition::Stale).unwrap().status(),
            StatusCode::PRECONDITION_FAILED
        );
    }
}
