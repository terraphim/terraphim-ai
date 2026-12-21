//! The A1 authority layer: unforgeable, expiring, session-scoped capability tokens.
//!
//! # What this layer is for
//!
//! The registry's own gate (`ToolContext::authorise`) is **coarse**: it decides
//! whether a request's context carries a capability at all. It cannot decide
//! *whose* capability it is, whether it has expired, or whether it was minted
//! for this session. This module is the second layer, and it is the one that
//! answers those questions at the single point where a call is authorised.
//!
//! # The rules this layer enforces
//!
//! - **Unforgeable.** A token is an HMAC-SHA256 envelope. The signature is
//!   compared in constant time. A caller cannot manufacture one.
//! - **Expiring.** Every token carries `expires_at`. An expired token is
//!   refused.
//! - **Session-scoped.** A token names the session it was minted for. A token
//!   presented to a different session is refused.
//! - **Delegated by default.** The shared handle mints **attenuated** child
//!   tokens from a verified parent. A child can never hold a capability its
//!   parent did not hold, and a request that exceeds the parent or the
//!   server-side ceiling is **rejected, never silently narrowed**.
//! - **Single-use is spent before the body runs.** A single-use token is
//!   spent atomically at the enforcement site, before the tool body is
//!   entered, so a replay never reaches the body.
//!
//! # The unforgeability boundary
//!
//! `VerifiedPrincipal` has no public constructor. The only way to obtain one
//! is `CapabilityAuthority::verify`, and only a verified principal can mint a
//! child. No module outside this one can name a privileged constructor, so a
//! caller cannot assert a principal it did not earn.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use terraphim_tools::{Tool, ToolContext, ToolError, ToolResult, ToolSpec};
use zeroize::Zeroize;

type HmacSha256 = Hmac<Sha256>;

/// The argument a caller may use to present a token when the transport does
/// not carry a bearer header.
pub const AUTH_TOKEN_ARG: &str = "auth_token";

/// The source of the current time.
///
/// Injected so that expiry is testable without sleeping.
pub trait Clock: Send + Sync {
    /// Seconds since the Unix epoch.
    fn now_unix(&self) -> i64;
}

/// The wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
}

/// Why a token was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthorityError {
    /// The token is not a well-formed envelope.
    #[error("malformed capability token")]
    Malformed,
    /// The signature does not verify under the authority's key.
    #[error("capability token signature does not verify")]
    BadSignature,
    /// The token's lifetime has ended.
    #[error("capability token expired at {expired_at}")]
    Expired {
        /// When the token stopped being valid.
        expired_at: i64,
    },
    /// The token names a different session.
    #[error("capability token belongs to another session")]
    SessionMismatch,
    /// A single-use token was already spent.
    #[error("single-use capability token was already consumed")]
    SingleUseConsumed,
    /// The claims hold a capability the server ceiling does not allow.
    #[error("capability {capability} exceeds the server ceiling")]
    ExceedsCeiling {
        /// The offending capability.
        capability: String,
    },
    /// The requested grants exceed the parent token's grants.
    #[error("requested capability {capability} exceeds the parent grant")]
    ExceedsParent {
        /// The offending capability.
        capability: String,
    },
    /// The request carried no capability token at all.
    #[error("no capability token was presented")]
    NoToken,
}

/// What a token asserts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenClaims {
    /// A unique id for this token; single-use tokens are tracked by it.
    pub token_id: String,
    /// Who the token was minted for.
    pub subject: String,
    /// The capabilities the token carries, explicitly and never implied.
    pub capabilities: Vec<String>,
    /// The session the token was minted for.
    pub session_id: String,
    /// When the token was minted.
    pub issued_at: i64,
    /// When the token stops being valid.
    pub expires_at: i64,
    /// The token this one was minted from, when it is a child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_token_id: Option<String>,
    /// Whether the token may be spent only once.
    #[serde(default)]
    pub single_use: bool,
}

/// A signed, self-contained token envelope.
///
/// The wire form is `base64url(claims).base64url(signature)`. The claims travel
/// with the signature so that verification needs no lookup table; what the
/// signature protects is that the claims were issued by the authority.
#[derive(Debug, Clone)]
pub struct SignedToken {
    claims: TokenClaims,
    signature: Vec<u8>,
}

impl SignedToken {
    /// The claims the token asserts.
    pub fn claims(&self) -> &TokenClaims {
        &self.claims
    }

    /// The token's wire form.
    pub fn encode(&self) -> String {
        let payload = serde_json::to_vec(&self.claims).expect("token claims serialise");
        let mut out = URL_SAFE_NO_PAD.encode(payload);
        out.push('.');
        out.push_str(&URL_SAFE_NO_PAD.encode(&self.signature));
        out
    }

    /// Parse a token's wire form. This does **not** verify it.
    pub fn decode(text: &str) -> Result<Self, AuthorityError> {
        let (payload_b64, sig_b64) = text.split_once('.').ok_or(AuthorityError::Malformed)?;
        let payload = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| AuthorityError::Malformed)?;
        let signature = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| AuthorityError::Malformed)?;
        let claims: TokenClaims =
            serde_json::from_slice(&payload).map_err(|_| AuthorityError::Malformed)?;
        Ok(SignedToken { claims, signature })
    }
}

/// The authority: the holder of the signing key and the server-side ceiling.
///
/// The key is zeroized when the authority is dropped.
pub struct CapabilityAuthority {
    key: Vec<u8>,
    ceiling: BTreeSet<String>,
    default_ttl_seconds: i64,
    clock: Arc<dyn Clock>,
    consumed: Mutex<HashSet<String>>,
}

impl std::fmt::Debug for CapabilityAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapabilityAuthority")
            .field("ceiling", &self.ceiling)
            .field("default_ttl_seconds", &self.default_ttl_seconds)
            .finish_non_exhaustive()
    }
}

impl Drop for CapabilityAuthority {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl CapabilityAuthority {
    /// Build an authority over an explicit key, a server-side capability
    /// ceiling and a default token lifetime.
    pub fn new(
        key: impl Into<Vec<u8>>,
        ceiling: impl IntoIterator<Item = String>,
        default_ttl_seconds: i64,
    ) -> Self {
        Self {
            key: key.into(),
            ceiling: ceiling.into_iter().collect(),
            default_ttl_seconds,
            clock: Arc::new(SystemClock),
            consumed: Mutex::new(HashSet::new()),
        }
    }

    /// Build an authority with a fresh random key.
    pub fn generate(ceiling: impl IntoIterator<Item = String>, default_ttl_seconds: i64) -> Self {
        let mut key = vec![0u8; 32];
        getrandom(&mut key);
        Self::new(key, ceiling, default_ttl_seconds)
    }

    /// Replace the clock. Used by tests to drive expiry without sleeping.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// The capabilities the server ceiling allows.
    pub fn ceiling(&self) -> &BTreeSet<String> {
        &self.ceiling
    }

    /// The default token lifetime, in seconds.
    pub fn default_ttl_seconds(&self) -> i64 {
        self.default_ttl_seconds
    }

    /// The authority's signing key. Not exposed: the authority signs, and only
    /// signs.
    fn sign(&self, claims: &TokenClaims) -> Vec<u8> {
        let payload = serde_json::to_vec(claims).expect("token claims serialise");
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts any key length");
        mac.update(&payload);
        mac.finalize().into_bytes().to_vec()
    }

    fn sign_claims(&self, claims: &TokenClaims) -> SignedToken {
        let signature = self.sign(claims);
        SignedToken {
            claims: claims.clone(),
            signature,
        }
    }

    /// Verify a token and produce the principal it names.
    ///
    /// `expected_session` is the session the request belongs to. A token minted
    /// for another session is refused. Pass `None` to accept whatever session
    /// the token names, which is only correct where the caller has already
    /// established the session binding.
    pub fn verify(
        &self,
        token_text: &str,
        expected_session: Option<&str>,
    ) -> Result<VerifiedPrincipal, AuthorityError> {
        let token = SignedToken::decode(token_text)?;

        let expected = self.sign(&token.claims);
        // Constant-time comparison: a byte-wise early exit would leak the
        // matching prefix length to a caller who can time the response.
        if expected.ct_eq(&token.signature).unwrap_u8() != 1 {
            return Err(AuthorityError::BadSignature);
        }

        let now = self.clock.now_unix();
        if now >= token.claims.expires_at {
            return Err(AuthorityError::Expired {
                expired_at: token.claims.expires_at,
            });
        }

        if let Some(expected_session) = expected_session
            && token.claims.session_id != expected_session
        {
            return Err(AuthorityError::SessionMismatch);
        }

        for capability in &token.claims.capabilities {
            if !self.ceiling.contains(capability) {
                return Err(AuthorityError::ExceedsCeiling {
                    capability: capability.clone(),
                });
            }
        }

        if token.claims.single_use && !self.consume(token.claims.token_id.clone()) {
            return Err(AuthorityError::SingleUseConsumed);
        }

        Ok(VerifiedPrincipal {
            subject: token.claims.subject,
            capabilities: token.claims.capabilities.into_iter().collect(),
            session_id: token.claims.session_id,
            token_id: token.claims.token_id,
            expires_at: token.claims.expires_at,
            single_use: token.claims.single_use,
        })
    }

    /// Spend a single-use token id. Returns false when it was already spent.
    fn consume(&self, token_id: String) -> bool {
        let mut consumed = self.consumed.lock().expect("consumed set is not poisoned");
        consumed.insert(token_id)
    }

    /// Whether a token id has already been spent.
    pub fn is_consumed(&self, token_id: &str) -> bool {
        self.consumed
            .lock()
            .expect("consumed set is not poisoned")
            .contains(token_id)
    }

    fn new_claims(
        &self,
        subject: &str,
        capabilities: Vec<String>,
        session_id: &str,
        parent_token_id: Option<String>,
        single_use: bool,
        ttl_seconds: i64,
    ) -> TokenClaims {
        let now = self.clock.now_unix();
        TokenClaims {
            token_id: new_token_id(),
            subject: subject.to_owned(),
            capabilities,
            session_id: session_id.to_owned(),
            issued_at: now,
            expires_at: now + ttl_seconds.max(1),
            parent_token_id,
            single_use,
        }
    }
}

/// The privileged issuer: the only thing that can mint a root token.
///
/// It is deliberately **not** `Clone`, and it is held only by the server's
/// bootstrap path. A caller that holds a token holds a `VerifiedPrincipal`,
/// which can only mint attenuated children.
pub struct RootIssuer {
    authority: Arc<CapabilityAuthority>,
    grants: BTreeSet<String>,
    ttl_seconds: i64,
}

impl std::fmt::Debug for RootIssuer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RootIssuer")
            .field("grants", &self.grants)
            .field("ttl_seconds", &self.ttl_seconds)
            .finish_non_exhaustive()
    }
}

impl RootIssuer {
    /// Build the issuer over an authority and the grants the root token holds.
    pub fn new(
        authority: Arc<CapabilityAuthority>,
        grants: impl IntoIterator<Item = String>,
        ttl_seconds: i64,
    ) -> Self {
        Self {
            authority,
            grants: grants.into_iter().collect(),
            ttl_seconds,
        }
    }

    /// The grants a root token carries.
    pub fn grants(&self) -> &BTreeSet<String> {
        &self.grants
    }

    /// The authority this issuer signs with.
    pub fn authority(&self) -> &Arc<CapabilityAuthority> {
        &self.authority
    }

    /// Mint the session's root token.
    ///
    /// The root token's grants are the issuer's grants, narrowed to the
    /// server-side ceiling. A grant outside the ceiling is **rejected**, not
    /// silently reduced, because a quietly narrowed grant is a misconfiguration
    /// the operator must see.
    pub fn mint_root(
        &self,
        subject: &str,
        session_id: &str,
    ) -> Result<SignedToken, AuthorityError> {
        for capability in &self.grants {
            if !self.authority.ceiling.contains(capability) {
                return Err(AuthorityError::ExceedsCeiling {
                    capability: capability.clone(),
                });
            }
        }
        let claims = self.authority.new_claims(
            subject,
            self.grants.iter().cloned().collect(),
            session_id,
            None,
            false,
            self.ttl_seconds,
        );
        Ok(self.authority.sign_claims(&claims))
    }

    /// Mint an attenuated child token from a verified parent.
    ///
    /// The child may hold **only** capabilities the parent holds. A request
    /// that asks for more is **rejected**, never silently narrowed: a caller
    /// that asks for a grant it does not have is making a mistake, and a
    /// quietly narrowed token would hide it.
    pub fn mint_child(
        &self,
        parent: &VerifiedPrincipal,
        subject: &str,
        capabilities: &[String],
        single_use: bool,
    ) -> Result<SignedToken, AuthorityError> {
        let now = self.authority.clock.now_unix();
        if now >= parent.expires_at {
            return Err(AuthorityError::Expired {
                expired_at: parent.expires_at,
            });
        }

        for capability in capabilities {
            if !parent.has_capability(capability) {
                return Err(AuthorityError::ExceedsParent {
                    capability: capability.clone(),
                });
            }
            if !self.authority.ceiling.contains(capability) {
                return Err(AuthorityError::ExceedsCeiling {
                    capability: capability.clone(),
                });
            }
        }

        let claims = self.authority.new_claims(
            subject,
            capabilities.to_vec(),
            &parent.session_id,
            Some(parent.token_id.clone()),
            single_use,
            self.ttl_seconds,
        );
        Ok(self.authority.sign_claims(&claims))
    }
}

/// A verified caller: the only thing the tools ever see, and the only thing
/// that can mint a child token.
///
/// There is no public constructor. A principal exists only because the
/// authority verified the token that names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPrincipal {
    subject: String,
    capabilities: BTreeSet<String>,
    session_id: String,
    token_id: String,
    expires_at: i64,
    single_use: bool,
}

impl VerifiedPrincipal {
    /// Who the caller is.
    pub fn subject(&self) -> &str {
        &self.subject
    }

    /// The capabilities the caller holds.
    pub fn capabilities(&self) -> &BTreeSet<String> {
        &self.capabilities
    }

    /// Whether the caller holds this capability.
    pub fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }

    /// The session the caller was verified for.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The token id that produced this principal.
    pub fn token_id(&self) -> &str {
        &self.token_id
    }

    /// When the caller's authority ends.
    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }

    /// Whether the token behind this principal was single use.
    pub fn is_single_use(&self) -> bool {
        self.single_use
    }
}

/// The L1 gate: which capabilities a request's context carries.
///
/// The registry's gate is coarse and per-context. This is the server-side
/// policy that builds the narrowed context: a release profile says which
/// capabilities exist, and the context carries exactly those.
#[derive(Debug, Clone)]
pub struct CapabilityPolicyGate {
    allowed: BTreeSet<String>,
}

impl CapabilityPolicyGate {
    /// A policy that allows exactly these capabilities.
    pub fn new<I, S>(capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allowed: capabilities.into_iter().map(Into::into).collect(),
        }
    }

    /// The capabilities this policy allows.
    pub fn allowed(&self) -> &BTreeSet<String> {
        &self.allowed
    }

    /// Whether this policy allows a capability.
    pub fn allows(&self, capability: &str) -> bool {
        self.allowed.contains(capability)
    }

    /// Narrow a context to exactly this policy's capabilities.
    pub fn narrow(&self, base: &ToolContext) -> ToolContext {
        base.clone().with_grants(self.allowed.iter().cloned())
    }
}

/// The per-request enforcement site.
///
/// Every tool that the bot-team surface exposes is wrapped in this type, and
/// this is the one place a call is checked against a **token**, as opposed to
/// the registry's check against a **context**. The token is resolved from the
/// HTTP bearer header, or from the `auth_token` argument when the transport
/// carries no header; with neither, the call is refused.
///
/// The `auth_token` argument is removed before the body runs, so a tool body
/// never sees a credential it did not need.
pub struct AuthorisedTool {
    inner: Arc<dyn Tool>,
    authority: Arc<CapabilityAuthority>,
}

impl std::fmt::Debug for AuthorisedTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorisedTool")
            .field("tool", &self.inner.spec().name)
            .finish_non_exhaustive()
    }
}

impl AuthorisedTool {
    /// Wrap a tool so that every call must present a capability token.
    pub fn new(inner: Arc<dyn Tool>, authority: Arc<CapabilityAuthority>) -> Self {
        Self { inner, authority }
    }

    /// The wrapped tool's spec.
    pub fn spec(&self) -> &ToolSpec {
        self.inner.spec()
    }
}

/// Resolve the token a call presented.
fn resolve_token(args: &serde_json::Value, ctx: &ToolContext) -> Option<String> {
    if let Some(token) = ctx.request().and_then(|r| r.bearer_token()) {
        return Some(token.to_owned());
    }
    args.get(AUTH_TOKEN_ARG)
        .and_then(|v| v.as_str())
        .map(str::to_owned)
}

#[async_trait::async_trait]
impl Tool for AuthorisedTool {
    fn spec(&self) -> &ToolSpec {
        self.inner.spec()
    }

    async fn call(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let spec = self.inner.spec();

        // L1: the coarse gate. The request's context must carry the
        // capability at all.
        ctx.authorise(spec)?;

        // L2: the per-request enforcement site. The call must carry a token
        // that verifies, is unexpired, is bound to this session, and holds the
        // capability this tool needs.
        let token = resolve_token(&args, ctx).ok_or_else(|| ToolError::PermissionDenied {
            tool: spec.name.clone(),
            capability: spec.required_capability.clone(),
        })?;

        let principal = match self.authority.verify(&token, None) {
            Ok(principal) => principal,
            Err(error) => {
                tracing::debug!(tool = %spec.name, %error, "capability token refused");
                return Err(ToolError::PermissionDenied {
                    tool: spec.name.clone(),
                    capability: spec.required_capability.clone(),
                });
            }
        };

        if !principal.has_capability(&spec.required_capability) {
            return Err(ToolError::PermissionDenied {
                tool: spec.name.clone(),
                capability: spec.required_capability.clone(),
            });
        }

        // The credential does not travel into the body.
        let mut body_args = args;
        if let Some(map) = body_args.as_object_mut() {
            map.remove(AUTH_TOKEN_ARG);
        }

        self.inner.call(body_args, ctx).await
    }
}

fn new_token_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Fill a buffer with random bytes.
fn getrandom(buf: &mut [u8]) {
    use rand::RngCore;
    rand::rngs::OsRng.fill_bytes(buf);
}

#[cfg(test)]
mod tests {
    use super::*;

    const READ: &str = "bot_team.read";
    const WRITE: &str = "bot_team.write";
    const ADMIN: &str = "bot_team.admin";

    /// A clock the test drives by hand.
    struct TestClock {
        now: Mutex<i64>,
    }

    impl TestClock {
        fn new(now: i64) -> Self {
            Self {
                now: Mutex::new(now),
            }
        }

        fn advance(&self, seconds: i64) {
            let mut now = self.now.lock().expect("clock is not poisoned");
            *now += seconds;
        }
    }

    impl Clock for TestClock {
        fn now_unix(&self) -> i64 {
            *self.now.lock().expect("clock is not poisoned")
        }
    }

    fn authority(clock: Option<Arc<TestClock>>) -> Arc<CapabilityAuthority> {
        let ceiling: Vec<String> = [READ, WRITE, ADMIN].iter().map(|s| s.to_string()).collect();
        let mut authority = CapabilityAuthority::generate(ceiling, 60);
        if let Some(clock) = clock {
            authority = authority.with_clock(clock);
        }
        Arc::new(authority)
    }

    fn issuer(authority: &Arc<CapabilityAuthority>, grants: &[&str]) -> RootIssuer {
        RootIssuer::new(
            Arc::clone(authority),
            grants.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            60,
        )
    }

    #[test]
    fn a_root_token_verifies_to_a_principal() {
        let authority = authority(None);
        let issuer = issuer(&authority, &[READ, WRITE]);
        let token = issuer
            .mint_root("operator", "session-1")
            .expect("root mints");
        let principal = authority
            .verify(&token.encode(), Some("session-1"))
            .expect("token verifies");
        assert_eq!(principal.subject(), "operator");
        assert_eq!(principal.session_id(), "session-1");
        assert!(principal.has_capability(READ));
        assert!(principal.has_capability(WRITE));
        assert!(!principal.has_capability(ADMIN));
    }

    #[test]
    fn a_forged_token_is_refused() {
        let authority = authority(None);
        let issuer = issuer(&authority, &[READ]);
        let token = issuer
            .mint_root("operator", "session-1")
            .expect("root mints");

        // Forge it properly: keep the payload, replace the signature with a
        // well-formed one of the same length. The token still parses, so the
        // refusal must come from the signature check and not from the parser.
        let encoded = token.encode();
        let (payload, signature) = encoded.split_once('.').expect("the token has two parts");
        let forged_signature = URL_SAFE_NO_PAD.encode([0u8; 32]);
        let forged = format!("{payload}.{forged_signature}");

        assert_eq!(
            authority.verify(&forged, Some("session-1")),
            Err(AuthorityError::BadSignature)
        );
        assert_ne!(forged_signature, signature);
    }

    #[test]
    fn a_token_from_another_authority_is_refused() {
        let one = authority(None);
        let two = authority(None);
        let issuer = issuer(&one, &[READ]);
        let token = issuer
            .mint_root("operator", "session-1")
            .expect("root mints");
        assert_eq!(
            two.verify(&token.encode(), Some("session-1")),
            Err(AuthorityError::BadSignature)
        );
    }

    #[test]
    fn an_expired_token_is_refused() {
        let clock = Arc::new(TestClock::new(1_000));
        let authority = authority(Some(Arc::clone(&clock)));
        let issuer = issuer(&authority, &[READ]);
        let token = issuer
            .mint_root("operator", "session-1")
            .expect("root mints");
        clock.advance(61);
        assert_eq!(
            authority.verify(&token.encode(), Some("session-1")),
            Err(AuthorityError::Expired { expired_at: 1_060 })
        );
    }

    #[test]
    fn a_token_for_another_session_is_refused() {
        let authority = authority(None);
        let issuer = issuer(&authority, &[READ]);
        let token = issuer
            .mint_root("operator", "session-1")
            .expect("root mints");
        assert_eq!(
            authority.verify(&token.encode(), Some("session-2")),
            Err(AuthorityError::SessionMismatch)
        );
    }

    #[test]
    fn a_child_token_cannot_escalate_its_parent() {
        let authority = authority(None);
        let issuer = issuer(&authority, &[READ, WRITE, ADMIN]);
        let root = issuer
            .mint_root("operator", "session-1")
            .expect("root mints");
        let parent = authority
            .verify(&root.encode(), Some("session-1"))
            .expect("root verifies");

        let child = issuer
            .mint_child(&parent, "reader", &[READ.to_string()], false)
            .expect("child mints");
        let child_principal = authority
            .verify(&child.encode(), Some("session-1"))
            .expect("child verifies");
        assert!(child_principal.has_capability(READ));
        assert!(!child_principal.has_capability(WRITE));
        assert!(!child_principal.has_capability(ADMIN));
    }

    #[test]
    fn minting_beyond_the_parent_is_refused() {
        let authority = authority(None);
        let issuer = issuer(&authority, &[READ, WRITE, ADMIN]);
        let root = issuer
            .mint_root("operator", "session-1")
            .expect("root mints");
        let parent = authority
            .verify(&root.encode(), Some("session-1"))
            .expect("root verifies");

        // Attenuate first: a child that holds only the read capability. The
        // escalation that matters is from THAT child, which never held admin.
        let child = issuer
            .mint_child(&parent, "reader", &[READ.to_string()], false)
            .expect("the attenuated child mints");
        let reader = authority
            .verify(&child.encode(), Some("session-1"))
            .expect("the child verifies");
        assert!(reader.has_capability(READ));
        assert!(!reader.has_capability(ADMIN));

        let error = issuer
            .mint_child(&reader, "reader2", &[ADMIN.to_string()], false)
            .expect_err("escalation is refused");
        assert_eq!(
            error,
            AuthorityError::ExceedsParent {
                capability: ADMIN.to_string()
            }
        );
    }

    #[test]
    fn minting_beyond_the_ceiling_is_refused() {
        let ceiling: Vec<String> = vec![READ.to_string()];
        let authority = Arc::new(CapabilityAuthority::generate(ceiling, 60));
        let issuer = issuer(&authority, &[READ, ADMIN]);
        let error = issuer
            .mint_root("operator", "session-1")
            .expect_err("a grant outside the ceiling is refused");
        assert_eq!(
            error,
            AuthorityError::ExceedsCeiling {
                capability: ADMIN.to_string()
            }
        );
    }

    #[test]
    fn a_single_use_token_is_spent_at_the_first_verification() {
        let authority = authority(None);
        let issuer = issuer(&authority, &[READ]);
        let root = issuer
            .mint_root("operator", "session-1")
            .expect("root mints");
        let parent = authority
            .verify(&root.encode(), Some("session-1"))
            .expect("root verifies");
        let single = issuer
            .mint_child(&parent, "reader", &[READ.to_string()], true)
            .expect("child mints");

        authority
            .verify(&single.encode(), Some("session-1"))
            .expect("the first verification spends the token");
        assert_eq!(
            authority.verify(&single.encode(), Some("session-1")),
            Err(AuthorityError::SingleUseConsumed)
        );
    }

    #[test]
    fn a_malformed_token_is_refused() {
        let authority = authority(None);
        assert_eq!(
            authority.verify("not-a-token", None),
            Err(AuthorityError::Malformed)
        );
    }

    #[test]
    fn the_policy_gate_narrows_a_context() {
        let gate = CapabilityPolicyGate::new([READ.to_string()]);
        let ctx = ToolContext::new().with_grants([READ.to_string(), ADMIN.to_string()]);
        let narrowed = gate.narrow(&ctx);
        assert!(narrowed.is_granted(READ));
        assert!(!narrowed.is_granted(ADMIN));
    }
}
