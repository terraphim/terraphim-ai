//! The `[@label](type:value)` codec.
//!
//! A token is written as `[@label](type:value)`: the label is what a reader
//! sees, the type says what the token is and the value is what it stands for.
//! Text around the tokens is written as it is.
//!
//! # Escaping
//!
//! The wire form has three fields, each with its own delimiter, so each
//! field escapes the delimiter it would otherwise end the field, and the
//! backslash itself:
//!
//! | Field | Escaped |
//! |---|---|
//! | label | `\` and `]` |
//! | type | `\` and `:` |
//! | value | `\` and `)` |
//!
//! Text outside a token escapes `\` and `[`, so that a typed `[@` can never
//! be mistaken for the start of a token.
//!
//! Escaping is lossless for every string, including labels with brackets,
//! parentheses, non-ASCII text and characters outside the Basic Multilingual
//! Plane, which are one Rust character and two UTF-16 code units. Decoding
//! a wire form gives the same label, type and value that encoding it gave.
//!
//! The token's id and payload are not part of the wire form: they belong to
//! the session, not to the text. A host that must keep them uses the serde
//! form of [`Value`], which carries every field.

use crate::value::{Segment, Token, Value};

/// A problem with a wire form.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    /// The wire form ended in the middle of a token.
    #[error("the wire form ended inside a token")]
    UnexpectedEnd,
    /// A delimiter was missing.
    #[error("expected {expected:?}")]
    Expected {
        /// The character that was expected.
        expected: char,
    },
    /// A backslash was followed by a character that may not be escaped.
    #[error("`\\{0}` is not an escape sequence here")]
    InvalidEscape(char),
    /// The wire form held more than one token.
    #[error("the wire form holds more than one token")]
    TrailingInput,
}

/// Write a token as `[@label](type:value)`.
pub fn encode_token(token: &Token) -> String {
    format!(
        "[@{}]({}:{})",
        escape(&token.label, &['\\', ']']),
        escape(&token.token_type, &['\\', ':']),
        escape(&token.value, &['\\', ')'])
    )
}

/// Read one token from its wire form.
pub fn decode_token(text: &str) -> Result<Token, CodecError> {
    let mut parser = Parser::new(text);
    let token = parser.token()?;
    parser.expect_end()?;
    Ok(token)
}

/// Write a whole value: its text and its tokens.
pub fn encode_value(value: &Value) -> String {
    let mut out = String::new();
    for segment in value {
        match segment {
            Segment::Text(text) => out.push_str(&escape(text, &['\\', '['])),
            Segment::Token(token) => out.push_str(&encode_token(token)),
        }
    }
    out
}

/// Read a whole value from its wire form.
///
/// Tokens read back without an id and without a payload, because neither is
/// part of the wire form.
pub fn decode_value(text: &str) -> Result<Value, CodecError> {
    let mut parser = Parser::new(text);
    let value = parser.value()?;
    parser.expect_end()?;
    Ok(value)
}

/// Escape the characters of `text` that `specials` lists.
fn escape(text: &str, specials: &[char]) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if specials.contains(&ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// A reader over a wire form.
struct Parser<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            chars: text.chars().peekable(),
        }
    }

    fn next(&mut self) -> Option<char> {
        self.chars.next()
    }

    fn peek(&mut self) -> Option<char> {
        self.chars.peek().copied()
    }

    fn expect(&mut self, expected: char) -> Result<(), CodecError> {
        match self.next() {
            Some(ch) if ch == expected => Ok(()),
            _ => Err(CodecError::Expected { expected }),
        }
    }

    fn expect_end(&mut self) -> Result<(), CodecError> {
        match self.peek() {
            None => Ok(()),
            Some(_) => Err(CodecError::TrailingInput),
        }
    }

    /// Read a token, starting at its opening bracket.
    fn token(&mut self) -> Result<Token, CodecError> {
        self.expect('[')?;
        self.expect('@')?;
        self.token_body()
    }

    /// Read a field up to its closing delimiter.
    ///
    /// A backslash escapes the next character, which must be one of
    /// `escapable` or the closing delimiter itself.
    fn field(&mut self, escapable: &[char], closing: char) -> Result<String, CodecError> {
        let mut out = String::new();
        loop {
            let Some(ch) = self.next() else {
                return Err(CodecError::UnexpectedEnd);
            };
            if ch == '\\' {
                let Some(escaped) = self.next() else {
                    return Err(CodecError::UnexpectedEnd);
                };
                if escaped != closing && !escapable.contains(&escaped) {
                    return Err(CodecError::InvalidEscape(escaped));
                }
                out.push(escaped);
                continue;
            }
            if ch == closing {
                return Ok(out);
            }
            out.push(ch);
        }
    }

    /// Read a whole value.
    fn value(&mut self) -> Result<Value, CodecError> {
        let mut segments: Vec<Segment> = Vec::new();
        let mut text = String::new();
        while let Some(ch) = self.next() {
            match ch {
                '\\' => {
                    let Some(escaped) = self.next() else {
                        return Err(CodecError::UnexpectedEnd);
                    };
                    if escaped != '\\' && escaped != '[' {
                        return Err(CodecError::InvalidEscape(escaped));
                    }
                    text.push(escaped);
                }
                '[' => {
                    if self.peek() == Some('@') {
                        self.next();
                        if !text.is_empty() {
                            segments.push(Segment::Text(std::mem::take(&mut text)));
                        }
                        segments.push(Segment::Token(self.token_body()?));
                    } else {
                        text.push('[');
                    }
                }
                other => text.push(other),
            }
        }
        if !text.is_empty() {
            segments.push(Segment::Text(text));
        }
        Ok(segments)
    }

    /// Read a token whose opening bracket and `@` have been consumed.
    fn token_body(&mut self) -> Result<Token, CodecError> {
        let label = self.field(&['\\', ']'], ']')?;
        self.expect('(')?;
        let token_type = self.field(&['\\', ':'], ':')?;
        let value = self.field(&['\\', ')'], ')')?;
        Ok(Token {
            id: String::new(),
            token_type,
            value,
            label,
            data: serde_json::Value::Null,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(label: &str, token_type: &str, value: &str) -> Token {
        Token::new("", token_type, value, label)
    }

    #[test]
    fn a_token_round_trips() {
        let original = token("Decision", "concept", "decision");
        let wire = encode_token(&original);
        assert_eq!(wire, "[@Decision](concept:decision)");
        let read = decode_token(&wire).unwrap();
        assert_eq!(read.label, "Decision");
        assert_eq!(read.token_type, "concept");
        assert_eq!(read.value, "decision");
    }

    #[test]
    fn labels_with_brackets_and_parentheses_round_trip() {
        for label in ["a]b", "a(b)c", "[nested]", "a\\b", "]("] {
            let original = token(label, "concept", "v");
            let wire = encode_token(&original);
            let read = decode_token(&wire).unwrap();
            assert_eq!(read.label, label, "{wire}");
        }
    }

    #[test]
    fn values_with_parentheses_round_trip() {
        let original = token("l", "concept", "a)b(c");
        let wire = encode_token(&original);
        let read = decode_token(&wire).unwrap();
        assert_eq!(read.value, "a)b(c");
    }

    #[test]
    fn non_ascii_labels_round_trip() {
        for label in ["café", "日本語", "😀 emoji", "naïve"] {
            let original = token(label, "concept", "v");
            let wire = encode_token(&original);
            let read = decode_token(&wire).unwrap();
            assert_eq!(read.label, label, "{wire}");
        }
    }

    #[test]
    fn a_value_round_trips() {
        let value = vec![
            Segment::Text("hello ".to_string()),
            Segment::Token(token("Decision", "concept", "decision")),
            Segment::Text(" world".to_string()),
        ];
        let wire = encode_value(&value);
        assert_eq!(wire, "hello [@Decision](concept:decision) world");
        let read = decode_value(&wire).unwrap();
        assert_eq!(read.len(), 3);
        assert_eq!(read[0], Segment::Text("hello ".to_string()));
        assert_eq!(read[1].token().map(|t| t.label.as_str()), Some("Decision"));
        assert_eq!(read[2], Segment::Text(" world".to_string()));
    }

    #[test]
    fn text_that_looks_like_a_token_stays_text() {
        let value = vec![Segment::Text("see [@not a token] here".to_string())];
        let wire = encode_value(&value);
        let read = decode_value(&wire).unwrap();
        assert_eq!(read, value);
    }

    #[test]
    fn a_broken_wire_form_is_reported() {
        assert_eq!(
            decode_value("[@label](").unwrap_err(),
            CodecError::UnexpectedEnd
        );
        assert_eq!(
            decode_value("[@label](type:value").unwrap_err(),
            CodecError::UnexpectedEnd
        );
        assert_eq!(
            decode_token("[@label](type:value) extra").unwrap_err(),
            CodecError::TrailingInput
        );
        assert_eq!(
            decode_value("text \\q").unwrap_err(),
            CodecError::InvalidEscape('q')
        );
    }
}
