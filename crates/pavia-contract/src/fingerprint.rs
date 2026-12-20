//! The contract fingerprint (§12.5) identifies one exact contract version.
//!
//! [`fingerprint`] rejects `null` and any optional field equal to its default. Omit empty `params`,
//! `"returns": "unit"` and false values of `idempotent`, `open`, `history` and `optional`.
//! All collections must appear, even when empty. The root has `services`, `channels`, `datagrams` and
//! `types`. Each service has `server_methods` and `client_methods`, each struct has `fields` and each
//! enum has `variants`. The keys of `types` always name types, even when they match schema words.
//! The root, each service, each struct or enum body and `types` must be objects. All required collections
//! except `types` must be arrays. Use [`crate::manifest::Manifest::read`] for full schema validation.
//! Sort services and methods by name, channels by namespace and datagrams by topic in byte order.
//!
//! The fingerprint is SHA-256 over the JSON Canonicalization Scheme (RFC 8785) encoding after removing
//! every `docs` field and the top-level `name`. Use [`crate::manifest::Document::diff`] to check compatibility.
//!
//! ```
//! use pavia_contract::fingerprint::{canonical, fingerprint};
//!
//! let manifest = serde_json::json!({"pavia": 1, "name": "app", "services": [], "channels": [], "datagrams": [], "types": {}});
//! assert_eq!(canonical(&manifest).unwrap(), r#"{"channels":[],"datagrams":[],"pavia":1,"services":[],"types":{}}"#);
//! assert_eq!(fingerprint(&manifest).unwrap().len(), 32);
//! ```

use std::collections::BTreeSet;

use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::manifest::{Manifest, ReadError, read};

/// The SHA-256 of the canonical manifest text (§12.5).
///
/// # Errors
///
/// [`FingerprintError`] if the reader refuses the manifest or the writer would change it.
pub fn fingerprint(value: &Value) -> Result<[u8; 32], FingerprintError> {
  Ok(hash_written(&checked(value)?))
}

/// The RFC 8785 text that [`fingerprint`] hashes, without documentation or the root name.
///
/// # Errors
///
/// [`FingerprintError`] if the reader refuses the manifest or the writer would change it.
pub fn canonical(value: &Value) -> Result<String, FingerprintError> {
  Ok(jcs(&checked(value)?))
}

fn checked(value: &Value) -> Result<Value, FingerprintError> {
  let manifest = read::validated(value).map_err(FingerprintError::NotAManifest)?;
  canonical_tree(value, &manifest).map_err(FingerprintError::NotCanonical)
}

pub(crate) fn canonical_tree(value: &Value, manifest: &Manifest) -> Result<Value, Deviation> {
  let source = normative(value);
  let target = normative(&manifest.to_json());
  if source == target {
    Ok(target)
  } else {
    Err(deviation(&source, &target))
  }
}

pub(crate) fn hash_written(tree: &Value) -> [u8; 32] {
  Sha256::digest(jcs(tree)).into()
}

/// Why a manifest has no fingerprint (§12.5).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum FingerprintError {
  /// The reader returned [`ReadError::Form`], [`ReadError::TooDeep`], [`ReadError::Version`]
  /// or [`ReadError::Invalid`]. Only text readers check byte length and JSON syntax.
  #[error(transparent)]
  NotAManifest(ReadError),
  /// The reader accepted the manifest, but its writer would change the contract text.
  #[error(transparent)]
  NotCanonical(Deviation),
}

/// The first difference from the writer's output in byte order of object keys.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{at} {kind} (spec 12.2)")]
pub struct Deviation {
  /// The source path, using zero-based indexes, for example `$.services[0].server_methods`.
  pub at: String,
  /// How the source differs from the writer's output.
  pub kind: DeviationKind,
}

/// How a readable manifest departs from canonical form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum DeviationKind {
  /// An explicit default that the writer omits.
  #[error("holds its default value and must be omitted")]
  Default,
  /// A collection that the writer includes even when empty.
  #[error("is missing")]
  Missing,
  /// The same entries in a different order.
  #[error("is not sorted in byte order")]
  Unsorted,
  /// Another difference, including a reordered array with changes inside its entries.
  #[error("differs from the canonical spelling")]
  Spelling,
}

fn deviation(mut source: &Value, mut target: &Value) -> Deviation {
  let mut at = String::from("$");
  let kind = loop {
    match (source, target) {
      (Value::Object(left), Value::Object(right)) => {
        let keys: BTreeSet<_> = left.keys().chain(right.keys()).collect();
        let Some(key) = keys.into_iter().find(|key| left.get(*key) != right.get(*key)) else {
          break DeviationKind::Spelling;
        };
        at.push('.');
        at.push_str(key);
        let Some(a) = left.get(key) else {
          break DeviationKind::Missing;
        };
        let Some(b) = right.get(key) else {
          break DeviationKind::Default;
        };
        (source, target) = (a, b);
      }
      (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
        let Some(index) = left.iter().zip(right).position(|(a, b)| a != b) else {
          break DeviationKind::Spelling;
        };
        if element_texts(left) == element_texts(right) {
          break DeviationKind::Unsorted;
        }
        at.push_str(&format!("[{index}]"));
        (source, target) = (&left[index], &right[index]);
      }
      _ => break DeviationKind::Spelling,
    }
  };
  Deviation { at, kind }
}

fn element_texts(items: &[Value]) -> Vec<String> {
  let mut texts: Vec<_> = items.iter().map(jcs).collect();
  texts.sort_unstable();
  texts
}

/// The manifest without what §12.5 leaves out of the fingerprint: its top-level `name` and every `docs`
/// field. The keys of `types` are type names, not fields, so a type named `docs` stays.
pub(crate) fn normative(value: &Value) -> Value {
  let Value::Object(top) = value else { return value.clone() };
  Value::Object(
    top
      .iter()
      .filter(|(key, _)| !matches!(key.as_str(), "name" | "docs"))
      .map(|(key, member)| {
        let member = match member {
          Value::Object(types) if key == "types" => Value::Object(
            types
              .iter()
              .map(|(name, definition)| (name.clone(), strip_docs(definition)))
              .collect(),
          ),
          other => strip_docs(other),
        };
        (key.clone(), member)
      })
      .collect(),
  )
}

/// `value` without the `docs` member of any object in it.
fn strip_docs(value: &Value) -> Value {
  match value {
    Value::Array(items) => Value::Array(items.iter().map(strip_docs).collect()),
    Value::Object(members) => Value::Object(
      members
        .iter()
        .filter(|(key, _)| *key != "docs")
        .map(|(key, member)| (key.clone(), strip_docs(member)))
        .collect::<Map<_, _>>(),
    ),
    other => other.clone(),
  }
}

/// `value` written with the JSON Canonicalization Scheme (RFC 8785): the same text whatever order
/// serde_json's map keeps its members in, so code generated from a manifest does not change with
/// serde_json's features. Unlike [`canonical`], it keeps every member and refuses nothing: a number
/// is written through its `f64`, and one with no finite `f64` (only serde_json's
/// `arbitrary_precision` builds one) is written as `0`.
///
/// ```
/// use pavia_contract::fingerprint::jcs;
///
/// let value = serde_json::json!({"type": "u8", "name": "id", "optional": true});
/// assert_eq!(jcs(&value), r#"{"name":"id","optional":true,"type":"u8"}"#);
/// ```
#[must_use]
pub fn jcs(value: &Value) -> String {
  let mut out = String::new();
  write_jcs(value, &mut out);
  out
}

/// Writes `value` as RFC 8785 serializes it: object members sorted by the UTF-16 code units of their
/// keys, no whitespace, strings and numbers as ECMAScript's `JSON.stringify` writes them.
fn write_jcs(value: &Value, out: &mut String) {
  match value {
    Value::Null => out.push_str("null"),
    Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
    Value::Number(number) => number_text(number, out),
    Value::String(text) => string(text, out),
    Value::Array(items) => {
      out.push('[');
      for (index, item) in items.iter().enumerate() {
        if index > 0 {
          out.push(',');
        }
        write_jcs(item, out);
      }
      out.push(']');
    }
    Value::Object(members) => {
      let mut sorted: Vec<(&String, &Value)> = members.iter().collect();
      sorted.sort_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
      out.push('{');
      for (index, (key, member)) in sorted.into_iter().enumerate() {
        if index > 0 {
          out.push(',');
        }
        string(key, out);
        out.push(':');
        write_jcs(member, out);
      }
      out.push('}');
    }
  }
}

/// A number as ECMAScript writes it, through its `f64`: an integer beyond 2^53 reads as the nearest
/// `f64`, as it does in ECMAScript. A number with no finite `f64` (only serde_json's
/// `arbitrary_precision`, which an application may turn on, builds one) is written as `0` by [`jcs`].
fn number_text(number: &Number, out: &mut String) {
  out.push_str(ryu_js::Buffer::new().format_finite(number.as_f64().unwrap_or_default()));
}

/// A string as RFC 8785 writes it, which is how serde_json escapes one: `"`, `\\` and the control
/// characters, with `\b \f \n \r \t` and lowercase `\u00xx` for the others.
fn string(text: &str, out: &mut String) {
  out.push_str(&serde_json::to_string(text).expect("a string always serializes"));
}

#[cfg(test)]
pub(crate) mod tests;
