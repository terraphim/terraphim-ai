//! UTF-16 offsets and ranges.
//!
//! Browser text APIs count UTF-16 code units, so every offset this crate
//! reports is a count of code units, never of bytes or characters. One
//! character outside the Basic Multilingual Plane (an astral character such as
//! an emoji) counts as two units.

use serde::{Deserialize, Serialize};

/// The number of UTF-16 code units in `text`.
///
/// ```
/// use terraphim_ui_core::utf16_len;
///
/// assert_eq!(utf16_len("abc"), 3);
/// assert_eq!(utf16_len("é"), 1);
/// assert_eq!(utf16_len("😀"), 2);
/// ```
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The byte offset of the UTF-16 offset `offset` in `text`.
///
/// Returns `None` when `offset` is past the end of the text, or when it falls
/// between the two halves of a surrogate pair, where no character boundary
/// exists.
pub fn utf16_to_byte(text: &str, offset: usize) -> Option<usize> {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units == offset {
            return Some(byte);
        }
        units += ch.len_utf16();
        if units > offset {
            return None;
        }
    }
    if units == offset {
        Some(text.len())
    } else {
        None
    }
}

/// A half-open range `[start, end)` of UTF-16 code units.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Utf16Range {
    /// The first position inside the range.
    pub start: usize,
    /// The first position after the range.
    pub end: usize,
}

impl Utf16Range {
    /// A range from `start` to `end`.
    ///
    /// The range should have `start` at or before `end`. An inverted range
    /// can still be built, because the fields are public: the edits and
    /// [`crate::TypedView::value_range`] reject one, and the methods below
    /// treat it as empty rather than panic.
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// An empty range at `at`.
    pub fn empty(at: usize) -> Self {
        Self { start: at, end: at }
    }

    /// The number of UTF-16 units in the range; zero for an inverted range.
    pub fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Whether the range covers no units, as an inverted range does not.
    pub fn is_empty(&self) -> bool {
        self.start >= self.end
    }

    /// Whether the range starts after it ends.
    pub fn is_inverted(&self) -> bool {
        self.start > self.end
    }

    /// Whether `offset` lies inside the range, the end excluded.
    pub fn contains(&self, offset: usize) -> bool {
        self.start <= offset && offset < self.end
    }

    /// Whether `offset` lies inside the range or exactly at its end.
    pub fn touches(&self, offset: usize) -> bool {
        self.start <= offset && offset <= self.end
    }

    /// The range moved by `delta` units, each end clamped to zero below and
    /// to `usize::MAX` above.
    pub fn shifted(&self, delta: isize) -> Self {
        Self {
            start: self.start.saturating_add_signed(delta),
            end: self.end.saturating_add_signed(delta),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_count_code_units() {
        assert_eq!(utf16_len(""), 0);
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("é"), 1);
        assert_eq!(utf16_len("😀"), 2);
        assert_eq!(utf16_len("a😀b"), 4);
    }

    #[test]
    fn byte_conversion_rejects_split_surrogates() {
        let text = "a😀b";
        assert_eq!(utf16_to_byte(text, 0), Some(0));
        assert_eq!(utf16_to_byte(text, 1), Some(1));
        assert_eq!(utf16_to_byte(text, 2), None);
        assert_eq!(utf16_to_byte(text, 3), Some(5));
        assert_eq!(utf16_to_byte(text, 4), Some(6));
        assert_eq!(utf16_to_byte(text, 9), None);
    }

    #[test]
    fn ranges_report_their_geometry() {
        let range = Utf16Range::new(2, 5);
        assert_eq!(range.len(), 3);
        assert!(!range.is_empty());
        assert!(range.contains(2));
        assert!(!range.contains(5));
        assert!(range.touches(5));
        assert_eq!(range.shifted(1), Utf16Range::new(3, 6));
        assert_eq!(range.shifted(-3), Utf16Range::new(0, 2));
    }

    #[test]
    fn an_inverted_range_is_empty_and_does_not_panic() {
        let range = Utf16Range::new(5, 2);
        assert!(range.is_inverted());
        assert!(range.is_empty());
        assert_eq!(range.len(), 0);
        assert!(!range.contains(3));
        assert!(!range.touches(3));
    }

    #[test]
    fn shifting_saturates_at_both_ends() {
        let range = Utf16Range::new(usize::MAX - 1, usize::MAX);
        assert_eq!(range.shifted(isize::MAX), Utf16Range::empty(usize::MAX));
        assert_eq!(
            Utf16Range::new(0, 1).shifted(isize::MIN),
            Utf16Range::empty(0)
        );
    }
}
