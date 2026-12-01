//! Per-call request metadata: which transport a call arrived on and, for
//! HTTP, the request's headers.
//!
//! A protocol edge (such as `terraphim_mcp`'s server) attaches a
//! [`RequestMetadata`] to the [`ToolContext`](crate::ToolContext) of every
//! call it runs, and a tool reads it with
//! [`ToolContext::request`](crate::ToolContext::request). The types here hold
//! plain strings and bytes, not the types of any HTTP or MCP crate.

use std::sync::Arc;

/// The transport a call arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Transport {
    /// The standard input and output of this process: a local client that
    /// started the server.
    Stdio,
    /// An HTTP request (for MCP, the streamable HTTP transport), possibly
    /// from a remote client.
    Http,
}

/// The read-only headers of one HTTP request.
///
/// Names are matched without regard to ASCII case. A header sent several
/// times keeps every value, in the order received. `Debug` redacts the values
/// of credential headers (`Authorization`, `Proxy-Authorization`, `Cookie`),
/// so logging a context does not leak a caller's token.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HttpHeaders {
    /// `(lower-case name, raw value)`, in the order received.
    entries: Vec<(String, Vec<u8>)>,
}

/// Header names whose values `Debug` hides.
const REDACTED: [&str; 3] = ["authorization", "proxy-authorization", "cookie"];

impl HttpHeaders {
    /// No headers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a header, keeping any earlier value of the same name.
    pub fn append(&mut self, name: impl AsRef<str>, value: impl Into<Vec<u8>>) {
        self.entries
            .push((name.as_ref().to_ascii_lowercase(), value.into()));
    }

    /// The first value of `name` as text, or `None` if the header is absent
    /// or its value is not UTF-8.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.get_bytes(name)
            .and_then(|value| std::str::from_utf8(value).ok())
    }

    /// The first value of `name`, as sent.
    pub fn get_bytes(&self, name: &str) -> Option<&[u8]> {
        self.get_all(name).next()
    }

    /// Every value of `name`, as sent, in the order received.
    pub fn get_all<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        let name = name.to_ascii_lowercase();
        self.entries
            .iter()
            .filter(move |(entry, _)| *entry == name)
            .map(|(_, value)| value.as_slice())
    }

    /// Whether `name` was sent.
    pub fn contains(&self, name: &str) -> bool {
        self.get_bytes(name).is_some()
    }

    /// Every header as `(lower-case name, value)`, in the order received.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.entries
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_slice()))
    }

    /// Number of header values.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no headers.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The token of the first `Authorization: Bearer <token>` header (the
    /// scheme matched without regard to case, surrounding spaces trimmed), or
    /// `None` if there is none or the token is empty.
    pub fn bearer_token(&self) -> Option<&str> {
        let value = self.get("authorization")?.trim();
        let (scheme, token) = value.split_once(' ')?;
        let token = token.trim();
        (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
    }
}

impl<N: AsRef<str>, V: Into<Vec<u8>>> FromIterator<(N, V)> for HttpHeaders {
    fn from_iter<I: IntoIterator<Item = (N, V)>>(iter: I) -> Self {
        let mut headers = Self::new();
        for (name, value) in iter {
            headers.append(name, value);
        }
        headers
    }
}

impl std::fmt::Debug for HttpHeaders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.entries.iter().map(|(name, value)| {
                let shown = if REDACTED.contains(&name.as_str()) {
                    "<redacted>".to_owned()
                } else {
                    String::from_utf8_lossy(value).into_owned()
                };
                (name.as_str(), shown)
            }))
            .finish()
    }
}

/// Where one call came from: its [`Transport`] and, for HTTP, the request's
/// headers.
///
/// A stdio call has no headers, so a tool tells a local caller from a remote
/// one by [`RequestMetadata::http_headers`] being `None`. Cheap to clone: the
/// headers are shared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestMetadata {
    transport: Transport,
    headers: Option<Arc<HttpHeaders>>,
}

impl RequestMetadata {
    /// A call over stdio.
    pub fn stdio() -> Self {
        Self {
            transport: Transport::Stdio,
            headers: None,
        }
    }

    /// A call over HTTP with the request's headers.
    pub fn http(headers: HttpHeaders) -> Self {
        Self {
            transport: Transport::Http,
            headers: Some(Arc::new(headers)),
        }
    }

    /// The transport the call arrived on.
    pub fn transport(&self) -> Transport {
        self.transport
    }

    /// The HTTP request's headers; `None` for every transport but HTTP.
    pub fn http_headers(&self) -> Option<&HttpHeaders> {
        self.headers.as_deref()
    }

    /// The bearer token of the HTTP request's `Authorization` header (see
    /// [`HttpHeaders::bearer_token`]); `None` for stdio.
    pub fn bearer_token(&self) -> Option<&str> {
        self.http_headers().and_then(HttpHeaders::bearer_token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers() -> HttpHeaders {
        [
            ("Authorization", "Bearer  tok-123 "),
            ("X-Multi", "a"),
            ("x-multi", "b"),
            ("Cookie", "session=s3cret"),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn names_match_without_case_and_keep_every_value() {
        let headers = headers();
        assert_eq!(headers.get("AUTHORIZATION"), Some("Bearer  tok-123 "));
        assert_eq!(
            headers.get_all("X-MULTI").collect::<Vec<_>>(),
            [b"a".as_slice(), b"b".as_slice()]
        );
        assert_eq!(headers.len(), 4);
        assert!(headers.contains("cookie"));
        assert!(!headers.contains("x-absent"));
        assert_eq!(headers.iter().next().unwrap().0, "authorization");
    }

    #[test]
    fn bearer_token_needs_the_bearer_scheme_and_a_token() {
        assert_eq!(headers().bearer_token(), Some("tok-123"));
        let lower: HttpHeaders = [("authorization", "bearer abc")].into_iter().collect();
        assert_eq!(lower.bearer_token(), Some("abc"));
        for value in ["Basic dXNlcg==", "Bearer ", "Bearer", "tok"] {
            let other: HttpHeaders = [("Authorization", value)].into_iter().collect();
            assert_eq!(other.bearer_token(), None, "{value}");
        }
        assert_eq!(HttpHeaders::new().bearer_token(), None);
    }

    #[test]
    fn non_utf8_values_are_kept_as_bytes() {
        let headers: HttpHeaders = [("x-raw", vec![0xff, 0x41])].into_iter().collect();
        assert_eq!(headers.get("x-raw"), None);
        assert_eq!(headers.get_bytes("x-raw"), Some([0xff, 0x41].as_slice()));
    }

    #[test]
    fn debug_redacts_credentials() {
        let shown = format!("{:?}", RequestMetadata::http(headers()));
        assert!(!shown.contains("tok-123"), "{shown}");
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(shown.contains("x-multi"), "{shown}");
    }

    #[test]
    fn stdio_has_no_headers() {
        let stdio = RequestMetadata::stdio();
        assert_eq!(stdio.transport(), Transport::Stdio);
        assert!(stdio.http_headers().is_none());
        assert_eq!(stdio.bearer_token(), None);
        let http = RequestMetadata::http(headers());
        assert_eq!(http.transport(), Transport::Http);
        assert_eq!(http.bearer_token(), Some("tok-123"));
    }

    #[test]
    fn a_context_carries_the_request_it_was_given() {
        let ctx = crate::ToolContext::new();
        assert!(ctx.request().is_none());
        let ctx = ctx.with_request(RequestMetadata::http(headers()));
        let clone = ctx.clone();
        assert_eq!(
            clone.request().map(RequestMetadata::transport),
            Some(Transport::Http)
        );
        let ctx = ctx.with_request(RequestMetadata::stdio());
        assert_eq!(ctx.request(), Some(&RequestMetadata::stdio()));
        assert!(!format!("{ctx:?}").contains("tok-123"));
    }
}
