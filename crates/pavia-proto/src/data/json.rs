//! The `json` codec of data sections (§12.3). [`decode`] reads through serde_json with a seed
//! that counts depth and the bytes the values take; [`encode`] writes compact RFC 8785 text, after
//! [`check`] has run the same writer with no output to find a value that has no `json` form.
//!
//! A repeated object key is refused when its object has been read, by the check `cbor` maps use:
//! the keys are compared in place up to 16 of them, and a larger object sorts a record for each,
//! `key_records` bytes charged while it runs. No key is copied, so the decoder holds nothing that
//! is not charged: a `HashSet` of the keys held 54 to 57 bytes a key past a growth step, and
//! 25 more than the 32 a key was charged beyond its bytes, even when full, and twice its table
//! while it grew (`tests/json_key_set_memory.rs`). A fault later in the object is reported before a
//! repeat in it, since the repeat is found at the object's end.

use std::cell::Cell;
use std::collections::HashSet;
use std::fmt;

use bytes::BufMut;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

use super::cbor::repeats_a_plain_key;
use super::{DecodeError, ENTRY_COST, EncodeError, VALUE_COST, Value, growth, key_records};

const DUPLICATE_KEY: &str = "duplicate object key";
const TOO_DEEP: &str = "nested deeper than the depth limit";
const OVER_BUDGET: &str = "decoded past the size limit";

pub(super) fn decode(data: &[u8], max_depth: usize, max_decoded: usize) -> Result<Value, DecodeError> {
  let text = std::str::from_utf8(data).map_err(|_| DecodeError::InvalidUtf8)?;
  let mut deserializer = serde_json::Deserializer::from_str(text);
  let remaining = Cell::new(max_decoded);
  let seed = Seed {
    parent: 0,
    max_depth,
    remaining: &remaining,
  };
  let value = seed.deserialize(&mut deserializer).map_err(|error| {
    let message = error.to_string();
    if message.starts_with(DUPLICATE_KEY) {
      DecodeError::DuplicateKey
    } else if message.starts_with(TOO_DEEP) {
      DecodeError::TooDeep
    } else if message.starts_with(OVER_BUDGET) {
      DecodeError::OverBudget
    } else {
      DecodeError::Malformed
    }
  })?;
  deserializer.end().map_err(|_| DecodeError::TrailingBytes)?;
  Ok(value)
}

pub(super) fn encode(value: &Value, max_depth: usize, out: &mut impl BufMut) -> Result<(), EncodeError> {
  check(value, max_depth, 0)?;
  write(value, &mut JsonOut(out), 0, max_depth)
}

/// Refuses a value with no JSON form, or nested past `max_depth` in arrays and objects with
/// `value` inside `parent` of them, in one walk that writes nothing and stops at the first level
/// past the limit.
pub(super) fn check(value: &Value, max_depth: usize, parent: usize) -> Result<(), EncodeError> {
  write(value, &mut Discard, parent, max_depth)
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

/// The state of one decode: how deep the value being read sits, the depth limit, and what the
/// values read so far leave of the decoded-size limit, shared by every seed of the decode.
#[derive(Clone, Copy)]
struct Seed<'a> {
  parent: usize,
  max_depth: usize,
  remaining: &'a Cell<usize>,
}

impl Seed<'_> {
  fn nested<E: de::Error>(self) -> Result<Self, E> {
    let depth = self.parent + 1;
    if depth > self.max_depth {
      Err(E::custom(TOO_DEEP))
    } else {
      Ok(Self { parent: depth, ..self })
    }
  }

  fn charge<E: de::Error>(self, bytes: usize) -> Result<(), E> {
    let left = self
      .remaining
      .get()
      .checked_sub(bytes)
      .ok_or_else(|| E::custom(OVER_BUDGET))?;
    self.remaining.set(left);
    Ok(())
  }

  fn release(self, bytes: usize) {
    self.remaining.set(self.remaining.get().saturating_add(bytes));
  }

  /// Before the next element or entry of `items` is read: when `items` has a reserved slot left,
  /// gives back the charge of that slot, which the element's own charge then replaces, and says so.
  /// A decoder that is given no length cannot grow `items` before it knows there is an element.
  fn before<T>(self, items: &Vec<T>, size: usize) -> bool {
    let spare = items.len() < items.capacity();
    if spare {
      self.release(size);
    }
    spare
  }

  /// After the element or entry was read, or found missing, as `found` says, in a slot that was
  /// `spare` before it: a missing one takes back the charge of the slot given back; one that has
  /// no slot, because `items` was full, gives back the charge it made for its own value, pays for
  /// the slots that [`growth`] adds, and for the block they replace, which stays held while its
  /// contents move, before they are reserved, reserves them, and gives the old block's charge back,
  /// so an array is charged `max(elements, capacity)` slots of `size` bytes whichever way it grew.
  fn after<T, E: de::Error>(self, items: &mut Vec<T>, spare: bool, found: bool, size: usize) -> Result<(), E> {
    match (found, spare) {
      (false, true) => self.charge(size),
      (true, false) => {
        self.release(size);
        let old = items.capacity().saturating_mul(size);
        let more = growth(items.capacity());
        self.charge(more.saturating_mul(size).saturating_add(old))?;
        items.reserve_exact(more);
        self.release(old);
        Ok(())
      }
      _ => Ok(()),
    }
  }
}

impl<'de> DeserializeSeed<'de> for Seed<'_> {
  type Value = Value;

  fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
    deserializer.deserialize_any(JsonVisitor(self))
  }
}

struct JsonVisitor<'a>(Seed<'a>);

impl<'de> Visitor<'de> for JsonVisitor<'_> {
  type Value = Value;

  fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str("a JSON value")
  }

  fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(Value::Null)
  }

  fn visit_bool<E: de::Error>(self, b: bool) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(Value::Bool(b))
  }

  fn visit_u64<E: de::Error>(self, n: u64) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(Value::Unsigned(n))
  }

  fn visit_i64<E: de::Error>(self, n: i64) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(match u64::try_from(n) {
      Ok(n) => Value::Unsigned(n),
      Err(_) => Value::Negative(!n as u64),
    })
  }

  fn visit_f64<E: de::Error>(self, x: f64) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(Value::Float(x))
  }

  fn visit_str<E: de::Error>(self, text: &str) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    self.0.charge(text.len())?;
    Ok(Value::Text(text.to_owned()))
  }

  fn visit_string<E: de::Error>(self, text: String) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    self.0.charge(text.len())?;
    Ok(Value::Text(text))
  }

  fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
    let seed = self.0.nested()?;
    self.0.charge(VALUE_COST)?;
    let mut items = Vec::new();
    loop {
      let spare = seed.before(&items, VALUE_COST);
      let next = seq.next_element_seed(seed)?;
      seed.after(&mut items, spare, next.is_some(), VALUE_COST)?;
      let Some(item) = next else {
        break;
      };
      items.push(item);
    }
    Ok(Value::Array(items))
  }

  fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
    let seed = self.0.nested()?;
    self.0.charge(VALUE_COST)?;
    let mut entries = Vec::new();
    loop {
      let spare = seed.before(&entries, ENTRY_COST);
      let Some(key) = map.next_key_seed(KeySeed(seed))? else {
        seed.after(&mut entries, spare, false, ENTRY_COST)?;
        break;
      };
      let value = map.next_value_seed(seed)?;
      seed.after(&mut entries, spare, true, ENTRY_COST)?;
      entries.push((Value::Text(key), value));
    }
    let records = key_records(entries.len());
    seed.charge(records)?;
    let repeats = repeats_a_plain_key(&entries);
    seed.release(records);
    if repeats {
      return Err(de::Error::custom(DUPLICATE_KEY));
    }
    Ok(Value::Map(entries))
  }
}

/// Reads an object key as text, charging it as a value of its own, before it is copied.
struct KeySeed<'a>(Seed<'a>);

impl<'de> DeserializeSeed<'de> for KeySeed<'_> {
  type Value = String;

  fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<String, D::Error> {
    deserializer.deserialize_str(self)
  }
}

impl<'de> Visitor<'de> for KeySeed<'_> {
  type Value = String;

  fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str("a string key")
  }

  fn visit_str<E: de::Error>(self, key: &str) -> Result<String, E> {
    self.0.charge(VALUE_COST)?;
    self.0.charge(key.len())?;
    Ok(key.to_owned())
  }
}

/// Writes `value`, inside `parent` arrays and objects, refusing one nested past `max_depth`. Errors
/// come in walk order. A tag has no JSON form, so the walk stops at the first one with
/// [`EncodeError::NotJson`] and never looks at what it holds: a chain of tags is refused before its
/// count matters.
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
    Value::Float(_) | Value::Undefined | Value::Bytes(_) | Value::Simple(_) | Value::Tag(..) => {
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

  use std::cell::Cell;
  use std::io::Write as _;

  use super::{Discard, JsonVisitor, JsonWriter, KeySeed, Seed, VALUE_COST, Value};

  fn seed(remaining: &Cell<usize>) -> Seed<'_> {
    Seed {
      parent: 0,
      max_depth: 16,
      remaining,
    }
  }

  #[test]
  fn handles_the_calls_serde_json_does_not_make() {
    let remaining = Cell::new(1 << 10);
    let seed = seed(&remaining);
    assert_eq!(
      JsonVisitor(seed).visit_i64::<serde_json::Error>(5).ok(),
      Some(Value::Unsigned(5))
    );
    assert_eq!(
      JsonVisitor(seed).visit_string::<serde_json::Error>("a".to_owned()).ok(),
      Some(Value::Text("a".to_owned()))
    );
    assert_eq!(remaining.get(), (1 << 10) - 2 * VALUE_COST - 1);
    let error = JsonVisitor(seed).visit_bytes::<serde_json::Error>(b"a").unwrap_err();
    assert_eq!(
      error.to_string(),
      serde_json::Error::invalid_type(serde::de::Unexpected::Bytes(b"a"), &JsonVisitor(seed)).to_string()
    );
    assert!(error.to_string().contains("a JSON value"));
    let key = KeySeed(seed).visit_bytes::<serde_json::Error>(b"a").unwrap_err();
    assert!(key.to_string().contains("a string key"), "{key}");
    assert!(JsonWriter(&mut Discard).flush().is_ok());
  }
}
