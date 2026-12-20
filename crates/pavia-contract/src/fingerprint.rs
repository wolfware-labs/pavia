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

use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;

enum Kind {
  Array,
  Object,
}

const REQUIRED_TOP: [(&str, Kind); 4] = [
  ("services", Kind::Array),
  ("channels", Kind::Array),
  ("datagrams", Kind::Array),
  ("types", Kind::Object),
];
const REQUIRED_IN_SERVICE: [(&str, Kind); 2] = [("server_methods", Kind::Array), ("client_methods", Kind::Array)];

/// The arrays of named entries §12.2 sorts, and the key each is sorted by: top-level arrays, then the
/// method arrays of a service.
const SORTED_TOP: [(&str, &str); 3] = [("services", "name"), ("channels", "namespace"), ("datagrams", "topic")];
const SORTED_IN_SERVICE: [(&str, &str); 2] = [("server_methods", "name"), ("client_methods", "name")];

/// The SHA-256 of `manifest` in canonical form.
///
/// # Errors
///
/// [`FingerprintError`] for a manifest outside its canonical form.
pub fn fingerprint(manifest: &Value) -> Result<[u8; 32], FingerprintError> {
  Ok(Sha256::digest(canonical(manifest)?.as_bytes()).into())
}

/// `manifest` without its `docs` fields and top-level `name`, written with RFC 8785: the bytes
/// [`fingerprint`] hashes.
///
/// # Errors
///
/// [`FingerprintError`] for a manifest outside its canonical form.
pub fn canonical(manifest: &Value) -> Result<String, FingerprintError> {
  if manifest.is_object() {
    check(manifest, None, defaults)?;
  }
  let top = require(manifest, &REQUIRED_TOP)?;
  let services = checked_array(manifest, "services");
  for (index, service) in services.iter().enumerate() {
    require(service, &REQUIRED_IN_SERVICE).map_err(|error| error.under(&format!(".services[{index}]")))?;
  }
  check(manifest, None, collections)?;
  for (array, key) in SORTED_TOP {
    sorted(checked_array(manifest, array), key, &format!("$.{array}"))?;
  }
  for (index, service) in services.iter().enumerate() {
    for (array, key) in SORTED_IN_SERVICE {
      sorted(checked_array(service, array), key, &format!("$.services[{index}].{array}"))?;
    }
  }
  Ok(jcs(&normative(top)))
}

/// Why a manifest has no fingerprint (§12.5).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum FingerprintError {
  /// The root, a service, a struct or enum body, or `types` is not a JSON object.
  #[error("{at} is not a JSON object (spec 12.2)")]
  NotAnObject {
    /// Where the object was expected.
    at: String,
  },
  /// A `null` anywhere: §12.2 omits an absent optional field instead.
  #[error("{at} is null; an absent field is omitted (spec 12.2)")]
  Null {
    /// Where it is: `$.services[0].server_methods[1].returns`.
    at: String,
  },
  /// An optional field equal to its default (`"idempotent": false`, `"returns": "unit"`, `"params":
  /// []`), which §12.2 omits.
  #[error("{at} holds its default value and must be omitted (spec 12.2)")]
  Default {
    /// Where it is.
    at: String,
  },
  /// A required collection was omitted, even though an empty one must appear.
  #[error("{at} is missing (spec 12.2)")]
  Missing {
    /// The expected location of the collection.
    at: String,
  },
  /// A number that is not a finite IEEE-754 double, which RFC 8785 cannot write. serde_json refuses
  /// one when it parses, unless a crate in the build turns on its `arbitrary_precision` feature.
  #[error("{at} is not a finite double, which RFC 8785 cannot write")]
  NotADouble {
    /// Where it is.
    at: String,
  },
  /// A required collection or named list that is not an array.
  #[error("{at} is not an array (spec 12.2)")]
  NotAnArray {
    /// Where it is.
    at: String,
  },
  /// An array of named entries out of byte order by name, or with one name twice.
  #[error("{at} is not sorted by {key} in byte order (spec 12.2)")]
  Unsorted {
    /// The array.
    at: String,
    /// The key it is sorted by.
    key: &'static str,
  },
}

impl FingerprintError {
  /// The same problem, one `step` further from the root: [`check`] adds each step on its way back up, so
  /// a manifest in canonical form never pays for a location.
  fn under(mut self, step: &str) -> Self {
    let (Self::NotAnObject { at }
    | Self::Null { at }
    | Self::Missing { at }
    | Self::Default { at }
    | Self::NotADouble { at }
    | Self::NotAnArray { at }
    | Self::Unsorted { at, .. }) = &mut self;
    at.insert_str(1, step);
    self
  }
}

fn check(
  value: &Value,
  field: Option<&str>,
  inspect: fn(&Value, Option<&str>) -> Result<(), FingerprintError>,
) -> Result<(), FingerprintError> {
  inspect(value, field)?;
  match value {
    Value::Array(items) => items
      .iter()
      .enumerate()
      .try_for_each(|(index, item)| check(item, None, inspect).map_err(|error| error.under(&format!("[{index}]")))),
    Value::Object(members) => members.iter().try_for_each(|(key, member)| {
      let child = (field != Some("types")).then_some(key.as_str());
      check(member, child, inspect).map_err(|error| error.under(&format!(".{key}")))
    }),
    _ => Ok(()),
  }
}

fn defaults(value: &Value, field: Option<&str>) -> Result<(), FingerprintError> {
  match value {
    Value::Null => Err(FingerprintError::Null { at: "$".to_owned() }),
    Value::Number(number) if !number.as_f64().is_some_and(f64::is_finite) => {
      Err(FingerprintError::NotADouble { at: "$".to_owned() })
    }
    _ if field.is_some_and(|key| is_default(key, value)) => Err(FingerprintError::Default { at: "$".to_owned() }),
    _ => Ok(()),
  }
}

/// Whether `value` is the default of the optional field `key` (§12.2).
fn is_default(key: &str, value: &Value) -> bool {
  match key {
    "idempotent" | "open" | "history" | "optional" => *value == Value::Bool(false),
    "returns" => value.as_str() == Some("unit"),
    "params" => value.as_array().is_some_and(Vec::is_empty),
    _ => false,
  }
}

fn require<'a>(container: &'a Value, required: &[(&str, Kind)]) -> Result<&'a Map<String, Value>, FingerprintError> {
  let members = container
    .as_object()
    .ok_or_else(|| FingerprintError::NotAnObject { at: "$".to_owned() })?;
  for (key, _) in required {
    if !members.contains_key(*key) {
      return Err(FingerprintError::Missing { at: format!("$.{key}") });
    }
  }
  for (key, kind) in required {
    match (kind, &members[*key]) {
      (Kind::Array, Value::Array(_)) | (Kind::Object, Value::Object(_)) => {}
      (Kind::Array, _) => return Err(FingerprintError::NotAnArray { at: format!("$.{key}") }),
      (Kind::Object, _) => return Err(FingerprintError::NotAnObject { at: format!("$.{key}") }),
    }
  }
  Ok(members)
}

fn checked_array<'a>(container: &'a Value, key: &str) -> &'a [Value] {
  container[key].as_array().expect("require checked this array")
}

fn collections(value: &Value, field: Option<&str>) -> Result<(), FingerprintError> {
  match field {
    Some("struct") => require(value, &[("fields", Kind::Array)])?,
    Some("enum") => require(value, &[("variants", Kind::Array)])?,
    _ => return Ok(()),
  };
  Ok(())
}

/// Refuses an array of named entries that is not strictly sorted by `key` in byte order.
fn sorted(entries: &[Value], key: &'static str, at: &str) -> Result<(), FingerprintError> {
  let names: Option<Vec<&str>> = entries.iter().map(|entry| entry.get(key).and_then(Value::as_str)).collect();
  match names {
    Some(names) if names.windows(2).all(|pair| pair[0].as_bytes() < pair[1].as_bytes()) => Ok(()),
    _ => Err(FingerprintError::Unsorted { at: at.to_owned(), key }),
  }
}

/// The manifest without what §12.5 leaves out of the fingerprint: its top-level `name` and every `docs`
/// field. The keys of `types` are type names, not fields, so a type named `docs` stays.
fn normative(top: &Map<String, Value>) -> Value {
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
/// `arbitrary_precision`, which an application may turn on, builds one) is written as `0`: [`check`]
/// refuses such a number before [`canonical`] writes, and [`jcs`] says so to its callers.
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
