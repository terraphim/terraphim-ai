//! Argument extraction with the MCP server's exact lenience and error messages.
//!
//! The server read each argument with `get(..).and_then(as_*)`, so a value of
//! the wrong type counted as absent. These helpers keep that behaviour.

use serde_json::{Map, Value};

use crate::result::ToolError;

pub(crate) struct Args(Map<String, Value>);

impl Args {
    /// Anything other than a JSON object is treated as no arguments, as the
    /// server's `arguments.unwrap_or_default()` did.
    pub(crate) fn new(args: Value) -> Self {
        match args {
            Value::Object(map) => Self(map),
            _ => Self(Map::new()),
        }
    }

    #[cfg(feature = "native")]
    pub(crate) fn into_map(self) -> Map<String, Value> {
        self.0
    }

    #[cfg(feature = "native")]
    pub(crate) fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }

    /// A required string: `Missing '<name>' parameter` when absent.
    pub(crate) fn required_str(&self, name: &str) -> Result<String, ToolError> {
        self.opt_str(name)
            .ok_or_else(|| ToolError::InvalidParams(format!("Missing '{name}' parameter")))
    }

    pub(crate) fn opt_str(&self, name: &str) -> Option<String> {
        self.0.get(name).and_then(Value::as_str).map(str::to_owned)
    }

    /// An integer read as the server did, `as_i64().map(|i| i as usize)`.
    pub(crate) fn opt_usize(&self, name: &str) -> Option<usize> {
        self.0
            .get(name)
            .and_then(Value::as_i64)
            .map(|value| value as usize)
    }

    pub(crate) fn opt_f64(&self, name: &str) -> Option<f64> {
        self.0.get(name).and_then(Value::as_f64)
    }

    #[cfg(feature = "native")]
    pub(crate) fn opt_bool(&self, name: &str) -> Option<bool> {
        self.0.get(name).and_then(Value::as_bool)
    }
}
