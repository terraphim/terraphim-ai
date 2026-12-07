use std::fmt::{self, Debug, Display};

use crate::path::Path;

/// Result alias for this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error while reading or writing YAML.
pub struct Error(Box<ErrorImpl>);

struct ErrorImpl {
    message: String,
    /// Where in the document the error happened, as `serde_yaml` reports
    /// it (`jobs.build.steps[0]`). `None` at the document root.
    path: Option<String>,
}

impl Error {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Error(Box::new(ErrorImpl {
            message: message.into(),
            path: None,
        }))
    }

    pub(crate) fn end_of_stream() -> Self {
        Error::new("EOF while parsing a value")
    }

    pub(crate) fn more_than_one_document() -> Self {
        Error::new("deserializing from YAML containing more than one document is not supported")
    }

    pub(crate) fn recursion_limit_exceeded() -> Self {
        Error::new("recursion limit exceeded")
    }

    pub(crate) fn bytes_unsupported() -> Self {
        Error::new("serialization and deserialization of bytes in YAML is not implemented")
    }

    /// Record the innermost path at which the error happened. An error that
    /// already carries a path keeps it, as in `serde_yaml`'s `fix_mark`.
    pub(crate) fn with_path(mut self, path: &Path<'_>) -> Self {
        if self.0.path.is_none() && !path.is_root() {
            self.0.path = Some(path.to_string());
        }
        self
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0.path {
            Some(path) => write!(f, "{path}: {}", self.0.message),
            None => f.write_str(&self.0.message),
        }
    }
}

impl Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Error({:?})", self.to_string())
    }
}

impl std::error::Error for Error {}

impl serde::de::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Error::new(msg.to_string())
    }
}

impl serde::ser::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Error::new(msg.to_string())
    }
}
