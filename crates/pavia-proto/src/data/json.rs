//! The `json` codec of data sections (§12.3). [`decode`] reads through serde_json with a seed
//! that counts depth and refuses duplicate object keys; [`encode`] writes compact RFC 8785 text,
//! after [`check`] has run the same writer with no output to find a value that has no `json` form.

use std::collections::HashSet;
use std::fmt;

use bytes::BufMut;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

use super::{DataLimits, DecodeError, EncodeError, Value};

const DUPLICATE_KEY: &str = "duplicate object key";
const TOO_DEEP: &str = "nested deeper than the depth limit";

pub(super) fn decode(data: &[u8], max_depth: usize) -> Result<Value, DecodeError> {
  let text = std::str::from_utf8(data).map_err(|_| DecodeError::InvalidUtf8)?;
  let mut deserializer = serde_json::Deserializer::from_str(text);
  let seed = Seed { parent: 0, max_depth };
  let value = seed.deserialize(&mut deserializer).map_err(|error| {
    let message = error.to_string();
    if message.starts_with(DUPLICATE_KEY) {
      DecodeError::DuplicateKey
    } else if message.starts_with(TOO_DEEP) {
      DecodeError::TooDeep
    } else {
      DecodeError::Malformed
    }
  })?;
  deserializer.end().map_err(|_| DecodeError::TrailingBytes)?;
  Ok(value)
}

pub(super) fn encode(value: &Value, max_depth: usize, out: &mut impl BufMut) -> Result<(), EncodeError> {
  check(value, max_depth)?;
  write(value, &mut JsonOut(out), 0, max_depth)
}

/// Refuses a value with no JSON form, or nested past `max_depth` in arrays and objects, in one
/// walk that writes nothing and stops at the first level past the limit.
pub(super) fn check(value: &Value, max_depth: usize) -> Result<(), EncodeError> {
  write(value, &mut Discard, 0, max_depth)
}

/// Where the JSON writer puts its text: a buffer when encoding, nowhere when only checking.
trait JsonSink {
  fn put(&mut self, bytes: &[u8]);
}

/// A [`JsonSink`] that drops everything, for [`check`].
struct Discard;

impl JsonSink for Discard {
  fn put(&mut self, _: &[u8]) {}
}

/// A [`JsonSink`] that appends to a buffer, for [`encode`].
struct JsonOut<'b, B: BufMut>(&'b mut B);

impl<B: BufMut> JsonSink for JsonOut<'_, B> {
  fn put(&mut self, bytes: &[u8]) {
    self.0.put_slice(bytes);
  }
}

#[derive(Clone, Copy)]
struct Seed {
  parent: usize,
  max_depth: usize,
}

impl Seed {
  fn nested<E: de::Error>(self) -> Result<Self, E> {
    let depth = self.parent + 1;
    if depth > self.max_depth {
      Err(E::custom(TOO_DEEP))
    } else {
      Ok(Self {
        parent: depth,
        max_depth: self.max_depth,
      })
    }
  }
}

impl<'de> DeserializeSeed<'de> for Seed {
  type Value = Value;

  fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
    deserializer.deserialize_any(JsonVisitor(self))
  }
}

struct JsonVisitor(Seed);

impl<'de> Visitor<'de> for JsonVisitor {
  type Value = Value;

  fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str("a JSON value")
  }

  fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
    Ok(Value::Null)
  }

  fn visit_bool<E: de::Error>(self, b: bool) -> Result<Value, E> {
    Ok(Value::Bool(b))
  }

  fn visit_u64<E: de::Error>(self, n: u64) -> Result<Value, E> {
    Ok(Value::Unsigned(n))
  }

  fn visit_i64<E: de::Error>(self, n: i64) -> Result<Value, E> {
    Ok(match u64::try_from(n) {
      Ok(n) => Value::Unsigned(n),
      Err(_) => Value::Negative(!n as u64),
    })
  }

  fn visit_f64<E: de::Error>(self, x: f64) -> Result<Value, E> {
    Ok(Value::Float(x))
  }

  fn visit_str<E: de::Error>(self, text: &str) -> Result<Value, E> {
    Ok(Value::Text(text.to_owned()))
  }

  fn visit_string<E: de::Error>(self, text: String) -> Result<Value, E> {
    Ok(Value::Text(text))
  }

  fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
    let seed = self.0.nested()?;
    let mut items = Vec::new();
    while let Some(item) = seq.next_element_seed(seed)? {
      items.push(item);
    }
    Ok(Value::Array(items))
  }

  fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
    let seed = self.0.nested()?;
    let mut keys = HashSet::new();
    let mut entries = Vec::new();
    while let Some(key) = map.next_key::<String>()? {
      if !keys.insert(key.clone()) {
        return Err(de::Error::custom(DUPLICATE_KEY));
      }
      let value = map.next_value_seed(seed)?;
      entries.push((Value::Text(key), value));
    }
    Ok(Value::Map(entries))
  }
}

/// Writes `value`, inside `parent` arrays and objects, refusing one nested past `max_depth`. Errors
/// come in walk order, except at a tag: it has no JSON form, but when the subtree it opens breaks
/// the limits ([`DataLimits::admits`] on that subtree, tags counted from it) the error is
/// [`EncodeError::TooDeep`], as [`encode`](super::encode) reports for a tag chain past them in
/// either codec.
fn write(value: &Value, out: &mut impl JsonSink, parent: usize, max_depth: usize) -> Result<(), EncodeError> {
  if matches!(value, Value::Array(_) | Value::Map(_)) && parent >= max_depth {
    return Err(EncodeError::TooDeep);
  }
  match value {
    Value::Null => out.put(b"null"),
    Value::Bool(b) => out.put(if *b { b"true" } else { b"false" }),
    Value::Unsigned(n) => out.put(n.to_string().as_bytes()),
    Value::Negative(n) => out.put(format!("-{}", u128::from(*n) + 1).as_bytes()),
    Value::Float(x) if x.is_finite() => out.put(ryu_js::Buffer::new().format_finite(*x).as_bytes()),
    Value::Text(text) => write_string(text, out),
    Value::Array(items) => {
      out.put(b"[");
      for (index, item) in items.iter().enumerate() {
        if index > 0 {
          out.put(b",");
        }
        write(item, out, parent + 1, max_depth)?;
      }
      out.put(b"]");
    }
    Value::Map(entries) => {
      let mut keys = HashSet::new();
      out.put(b"{");
      for (index, (key, value)) in entries.iter().enumerate() {
        let Value::Text(key) = key else {
          return Err(EncodeError::NotJson);
        };
        if !keys.insert(key.as_str()) {
          return Err(EncodeError::NotJson);
        }
        if index > 0 {
          out.put(b",");
        }
        write_string(key, out);
        out.put(b":");
        write(value, out, parent + 1, max_depth)?;
      }
      out.put(b"}");
    }
    Value::Tag(..) => {
      let limits = DataLimits { max_depth };
      return Err(if limits.admits_under(value, parent, 0) {
        EncodeError::NotJson
      } else {
        EncodeError::TooDeep
      });
    }
    Value::Float(_) | Value::Undefined | Value::Bytes(_) | Value::Simple(_) => {
      return Err(EncodeError::NotJson);
    }
  }
  Ok(())
}

/// Writes `text` as RFC 8785 does, which is how serde_json escapes a string: `"`, `\\` and the control
/// characters, with `\b \f \n \r \t` and lowercase `\u00xx` for the others.
fn write_string(text: &str, out: &mut impl JsonSink) {
  serde_json::to_writer(JsonWriter(out), text).expect("a JsonSink takes every write");
}

/// A [`JsonSink`] as an [`io::Write`](std::io::Write), for serde_json's string writer.
struct JsonWriter<'t, T: JsonSink>(&'t mut T);

impl<T: JsonSink> std::io::Write for JsonWriter<'_, T> {
  fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
    self.0.put(bytes);
    Ok(bytes.len())
  }

  fn flush(&mut self) -> std::io::Result<()> {
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use serde::de::{Error as _, Visitor};

  use std::io::Write as _;

  use super::{Discard, JsonVisitor, JsonWriter, Seed, Value};

  const SEED: Seed = Seed {
    parent: 0,
    max_depth: 16,
  };

  #[test]
  fn handles_the_calls_serde_json_does_not_make() {
    assert_eq!(
      JsonVisitor(SEED).visit_i64::<serde_json::Error>(5).ok(),
      Some(Value::Unsigned(5))
    );
    assert_eq!(
      JsonVisitor(SEED).visit_string::<serde_json::Error>("a".to_owned()).ok(),
      Some(Value::Text("a".to_owned()))
    );
    let error = JsonVisitor(SEED).visit_bytes::<serde_json::Error>(b"a").unwrap_err();
    assert_eq!(
      error.to_string(),
      serde_json::Error::invalid_type(serde::de::Unexpected::Bytes(b"a"), &JsonVisitor(SEED)).to_string()
    );
    assert!(error.to_string().contains("a JSON value"));
    assert!(JsonWriter(&mut Discard).flush().is_ok());
  }
}
