//! A minimal MCP client speaking newline-delimited JSON-RPC over any byte
//! stream, so the tests see exactly the bytes the server writes. It drives
//! the real server; nothing here imitates one.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

/// How long one response may take before the test fails instead of hanging.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

/// The client end of one session.
pub struct Session<R, W> {
    reader: R,
    writer: W,
    next_id: u64,
    /// Every line read from the server, in order.
    pub received: Vec<String>,
}

impl<R, W> Session<R, W>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            next_id: 1,
            received: Vec::new(),
        }
    }

    async fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_vec(message).unwrap();
        line.push(b'\n');
        self.writer.write_all(&line).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    /// The next line from the server, parsed. Panics if it is not JSON.
    async fn read_message(&mut self) -> Value {
        let mut line = String::new();
        let read = tokio::time::timeout(RESPONSE_TIMEOUT, self.reader.read_line(&mut line))
            .await
            .expect("the server answers in time")
            .unwrap();
        assert!(read > 0, "the server closed the stream");
        self.received.push(line.clone());
        serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("the server wrote a non-JSON line {line:?}: {e}"))
    }

    /// Send a request and return its response, skipping any notification the
    /// server sends first.
    pub async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let message = self.read_message().await;
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    pub async fn notify(&mut self, method: &str) {
        self.send(&json!({"jsonrpc": "2.0", "method": method}))
            .await;
    }

    /// `initialize` then `notifications/initialized`; the `initialize`
    /// response.
    pub async fn initialize(&mut self) -> Value {
        let response = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "io-session-test", "version": "0"}
                }),
            )
            .await;
        self.notify("notifications/initialized").await;
        response
    }

    /// Close the client's write side and read what is left of the server's
    /// output until it closes its side too.
    pub async fn finish(mut self) -> Vec<String> {
        self.writer.shutdown().await.unwrap();
        drop(self.writer);
        loop {
            let mut line = String::new();
            let read = tokio::time::timeout(RESPONSE_TIMEOUT, self.reader.read_line(&mut line))
                .await
                .expect("the server closes the stream in time")
                .unwrap();
            if read == 0 {
                break;
            }
            self.received.push(line);
        }
        self.received
    }
}
