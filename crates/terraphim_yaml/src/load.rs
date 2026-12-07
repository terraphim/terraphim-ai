//! Loading text into saphyr's raw tree.
//!
//! saphyr is run with `early_parse(false)`, so every scalar arrives as
//! `Yaml::Representation(text, style, tag)` and resolution happens later, per
//! target type, in `de.rs`. Anchors and aliases are resolved by saphyr's
//! loader (with its alias-expansion budget), and duplicate mapping keys are
//! rejected by it.

use std::borrow::Cow;

use saphyr::{Yaml, YamlLoader};
use saphyr_parser::{Event, Parser, ScalarStyle, Span, SpannedEventReceiver};

use crate::error::{Error, Result};

/// Deepest collection nesting accepted while loading.
///
/// Typed deserialisation stops at 128 levels, as `serde_yaml` does
/// (`de.rs`). This separate, larger limit exists because saphyr's scanner
/// bounds only flow nesting (255 levels) and not block nesting, and a deep
/// tree is built and dropped recursively: without it a hostile workflow file
/// could overflow the stack.
pub(crate) const MAX_LOAD_DEPTH: usize = 1024;

/// Forwards events to saphyr's loader while counting collection depth.
struct DepthGuard<'input> {
    loader: YamlLoader<'input, Yaml<'input>>,
    depth: usize,
    exceeded: bool,
    /// The input's length in characters when its last line has content and
    /// no line break; see `trim_block_scalar_at_eof`.
    eof_without_break: Option<usize>,
}

/// Whether the input's final line, after its last line break, holds
/// something other than spaces and tabs. Only then does a block scalar's
/// last content line lack a line break.
fn last_line_has_content(input: &str) -> bool {
    let last_line = input.rsplit(['\n', '\r']).next().unwrap_or(input);
    last_line.chars().any(|c| c != ' ' && c != '\t')
}

/// A literal (`|`) or folded (`>`) block scalar that runs to the end of an
/// input with no final line break has no final line break in its value
/// under libyaml, and so under `serde_yaml`. saphyr 0.4.1 adds one. Remove
/// it, so `run: |` as the last line of a workflow file reads the same.
fn trim_block_scalar_at_eof<'input>(
    event: Event<'input>,
    span: Span,
    eof_without_break: Option<usize>,
) -> Event<'input> {
    match event {
        Event::Scalar(value, style @ (ScalarStyle::Literal | ScalarStyle::Folded), anchor, tag)
            if eof_without_break == Some(span.end.index()) && value.ends_with('\n') =>
        {
            let trimmed = match value {
                Cow::Borrowed(v) => Cow::Borrowed(&v[..v.len() - 1]),
                Cow::Owned(mut v) => {
                    v.pop();
                    Cow::Owned(v)
                }
            };
            Event::Scalar(trimmed, style, anchor, tag)
        }
        other => other,
    }
}

impl<'input> SpannedEventReceiver<'input> for DepthGuard<'input> {
    fn on_event(&mut self, ev: Event<'input>, span: Span) {
        if self.exceeded {
            return;
        }
        match ev {
            Event::SequenceStart(..) | Event::MappingStart(..) => {
                self.depth += 1;
                if self.depth > MAX_LOAD_DEPTH {
                    self.exceeded = true;
                    return;
                }
            }
            Event::SequenceEnd | Event::MappingEnd => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
        let ev = trim_block_scalar_at_eof(ev, span, self.eof_without_break);
        self.loader.on_event(ev, span);
    }
}

/// Load at most one document. `Ok(None)` means the input has no document
/// (empty, or only comments).
pub(crate) fn load_single(input: &str) -> Result<Option<Yaml<'_>>> {
    let mut loader = YamlLoader::default();
    loader.early_parse(false);
    let mut guard = DepthGuard {
        loader,
        depth: 0,
        exceeded: false,
        eof_without_break: last_line_has_content(input).then(|| input.chars().count()),
    };
    // Drive the parser's event iterator rather than `Parser::load`: `load`
    // recurses once per nesting level of a block collection, so a deeply
    // nested input overflows the stack inside saphyr before any limit here
    // can act. The iterator does not recurse.
    for event in Parser::new_from_str(input) {
        let (event, span) = event.map_err(|error| Error::new(error.to_string()))?;
        guard.on_event(event, span);
        if guard.exceeded {
            return Err(Error::recursion_limit_exceeded());
        }
    }
    if let Some(error) = guard.loader.error() {
        return Err(Error::new(error.to_string()));
    }
    let mut documents = guard.loader.into_documents();
    match documents.len() {
        0 => Ok(None),
        1 => Ok(documents.pop()),
        _ => Err(Error::more_than_one_document()),
    }
}
