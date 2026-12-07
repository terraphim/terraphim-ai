//! Shared helpers for the differential tests: run the same input through
//! terraphim_yaml and through serde_yaml 0.9 (the reference, a dev-only
//! dependency) and record every case where they disagree.

#![allow(dead_code)]

use std::fmt::Debug;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use terraphim_yaml::{Tag, TaggedValue, Value};

/// Convert a serde_yaml value into a terraphim_yaml value by hand, so the
/// comparison does not depend on this crate's own `Value` visitor.
pub fn convert(v: &serde_yaml::Value) -> Value {
    match v {
        serde_yaml::Value::Null => Value::Null,
        serde_yaml::Value::Bool(b) => Value::Bool(*b),
        serde_yaml::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Value::from(u)
            } else if let Some(i) = n.as_i64() {
                Value::from(i)
            } else {
                Value::from(n.as_f64().expect("serde_yaml numbers are u64, i64 or f64"))
            }
        }
        serde_yaml::Value::String(s) => Value::String(s.clone()),
        serde_yaml::Value::Sequence(seq) => Value::Sequence(seq.iter().map(convert).collect()),
        serde_yaml::Value::Mapping(map) => {
            Value::Mapping(map.iter().map(|(k, v)| (convert(k), convert(v))).collect())
        }
        serde_yaml::Value::Tagged(tagged) => Value::Tagged(Box::new(TaggedValue {
            tag: Tag::new(tagged.tag.to_string()),
            value: convert(&tagged.value),
        })),
    }
}

/// An `f64` that compares NaN equal to NaN, so float targets can be compared.
#[derive(Debug)]
pub struct F(pub f64);

impl PartialEq for F {
    fn eq(&self, other: &F) -> bool {
        self.0 == other.0 || (self.0.is_nan() && other.0.is_nan())
    }
}

impl<'de> Deserialize<'de> for F {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        f64::deserialize(d).map(F)
    }
}

/// One disagreement: which target and input, and whether each library
/// succeeded. `detail` holds both results for the failure message.
#[derive(Debug, Clone, PartialEq)]
pub struct Divergence {
    pub target: String,
    pub src: String,
    pub ours_ok: bool,
    pub reference_ok: bool,
    pub detail: String,
}

impl std::fmt::Display for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {:?}: {}", self.target, self.src, self.detail)
    }
}

/// Collects disagreements between the two implementations.
#[derive(Default)]
pub struct Diff {
    pub divergences: Vec<Divergence>,
    pub compared: usize,
}

impl Diff {
    fn record<A: PartialEq + Debug, E1: std::fmt::Display, E2: std::fmt::Display>(
        &mut self,
        target: &str,
        src: &str,
        ours: &Result<A, E1>,
        reference: &Result<A, E2>,
    ) {
        match (ours, reference) {
            (Ok(a), Ok(b)) if a == b => {}
            (Err(_), Err(_)) => {}
            _ => self.divergences.push(Divergence {
                target: target.to_owned(),
                src: src.to_owned(),
                ours_ok: ours.is_ok(),
                reference_ok: reference.is_ok(),
                detail: format!("ours {}, serde_yaml {}", show(ours), show(reference)),
            }),
        }
    }

    /// Deserialise `src` into `T` with both libraries. Agreement means both
    /// succeed with equal values, or both fail.
    pub fn typed<T: DeserializeOwned + PartialEq + Debug>(&mut self, target: &str, src: &str) {
        self.compared += 1;
        let ours = terraphim_yaml::from_str::<T>(src);
        let theirs = serde_yaml::from_str::<T>(src);
        self.record(target, src, &ours, &theirs);
    }

    /// Compare the dynamic value two ways: serde_yaml's own `Value`
    /// converted by hand, and serde_yaml's deserialiser driving this crate's
    /// `Value` visitor (which isolates the deserialiser).
    pub fn value(&mut self, src: &str) {
        self.compared += 1;
        let ours = terraphim_yaml::from_str::<Value>(src);
        let theirs = serde_yaml::from_str::<serde_yaml::Value>(src).map(|v| convert(&v));
        self.record("Value", src, &ours, &theirs);
        let via_reference = serde_yaml::from_str::<Value>(src);
        self.record("Value(visitor)", src, &ours, &via_reference);
    }
}

fn show<T: Debug, E: std::fmt::Display>(r: &Result<T, E>) -> String {
    match r {
        Ok(v) => format!("Ok({v:?})"),
        Err(e) => format!("Err({e})"),
    }
}
