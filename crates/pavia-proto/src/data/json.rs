//! The `json` codec of data sections (§12.3). [`decode`] reads the text with a reader of its own
//! that counts depth and the bytes the values take, charging each value before it allocates for
//! it: a string is checked to its closing quote and its unescaped length charged before its text is
//! built, once. [`encode`] writes compact RFC 8785 text, after [`check`] has run the same writer
//! with no output to find a value that has no `json` form.
//!
//! A repeated object key is refused when its object has been read, by the check `cbor` maps use:
//! the keys are compared in place up to 16 of them, and a larger object sorts a record for each,
//! [`key_records`](super::budget::key_records) bytes charged while it runs. No key is copied, so the decoder holds nothing that
//! is not charged: a `HashSet` of the keys held 54 to 57 bytes a key past a growth step, more than
//! the 32 a key is charged beyond its bytes, and twice its table while it grew. The allocator peaks
//! of the budget are checked in `tests/decoded_memory.rs`. A fault later in the object is reported before a
//! repeat in it, since the repeat is found at the object's end.

#[cfg(test)]
mod reference;

use std::collections::HashSet;

use bytes::BufMut;

use super::budget::{Budget, ENTRY_COST, VALUE_COST, repeats_a_plain_key};
use super::{DEPTH_CEILING, DecodeError, EncodeError, Value};

/// The nesting at which a container is refused as malformed input before the depth limit is
/// checked: one past [`DEPTH_CEILING`], so a section at the ceiling reads and the next level is
/// malformed, not [`DecodeError::TooDeep`], as it was when serde_json read data sections
/// (`Config::DEPTH_CEILING`).
const NESTING_LIMIT: usize = DEPTH_CEILING + 1;

pub(super) fn decode(data: &[u8], max_depth: usize, max_decoded: usize) -> Result<Value, DecodeError> {
  let text = std::str::from_utf8(data).map_err(|_| DecodeError::InvalidUtf8)?;
  let mut reader = Reader {
    text,
    pos: 0,
    max_depth,
    budget: Budget::new(max_decoded),
  };
  let value = reader.value(0)?;
  reader.space();
  if reader.pos < text.len() {
    return Err(DecodeError::TrailingBytes);
  }
  Ok(value)
}

/// Writes the JSON bytes at the same framing depth used by [`super::check`].
pub(super) fn encode(value: &Value, max_depth: usize, parent: usize, out: &mut impl BufMut) -> Result<(), EncodeError> {
  write(value, &mut JsonOut(out), parent, max_depth)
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

/// One decode: the text, where it has read to, the depth limit and the [`Budget`] of decoded bytes.
/// Each value is charged once its text is checked and before anything is allocated for it.
struct Reader<'t> {
  text: &'t str,
  pos: usize,
  max_depth: usize,
  budget: Budget,
}

impl Reader<'_> {
  fn peek(&self) -> Option<u8> {
    self.text.as_bytes().get(self.pos).copied()
  }

  fn space(&mut self) {
    self.pos += self.run(|byte| matches!(byte, b' ' | b'\n' | b'\t' | b'\r'));
  }

  /// How many bytes from `pos` on `kind` takes, counted without moving `pos`.
  fn run(&self, kind: impl Fn(u8) -> bool) -> usize {
    self.text.as_bytes()[self.pos..]
      .iter()
      .take_while(|byte| kind(**byte))
      .count()
  }

  fn charge(&self, bytes: usize) -> Result<(), DecodeError> {
    Ok(self.budget.charge(bytes)?)
  }

  /// The value that starts after any whitespace at `pos`, inside `parent` arrays and objects.
  fn value(&mut self, parent: usize) -> Result<Value, DecodeError> {
    self.space();
    match self.peek() {
      Some(b'[') => self.array(parent),
      Some(b'{') => self.object(parent),
      Some(b'"') => Ok(Value::Text(self.string()?)),
      Some(b't') => self.literal("true", Value::Bool(true)),
      Some(b'f') => self.literal("false", Value::Bool(false)),
      Some(b'n') => self.literal("null", Value::Null),
      Some(b'-' | b'0'..=b'9') => self.number(),
      _ => Err(DecodeError::Malformed),
    }
  }

  fn literal(&mut self, word: &str, value: Value) -> Result<Value, DecodeError> {
    if !self.text[self.pos..].starts_with(word) {
      return Err(DecodeError::Malformed);
    }
    self.pos += word.len();
    self.charge(VALUE_COST)?;
    Ok(value)
  }

  /// A number as RFC 8259 writes it: an integer that fits `u64`, or a negative one that fits
  /// `i64`, as an integer, and any other as the nearest `f64`, refusing one past the `f64` range.
  /// `-0` is a float, negative zero.
  fn number(&mut self) -> Result<Value, DecodeError> {
    let start = self.pos;
    let negative = self.peek() == Some(b'-');
    if negative {
      self.pos += 1;
    }
    match self.peek() {
      Some(b'0') => {
        self.pos += 1;
        if matches!(self.peek(), Some(b'0'..=b'9')) {
          return Err(DecodeError::Malformed);
        }
      }
      Some(b'1'..=b'9') => self.digits(),
      _ => return Err(DecodeError::Malformed),
    }
    let integer = self.pos;
    if self.peek() == Some(b'.') {
      self.pos += 1;
      self.some_digits()?;
    }
    if matches!(self.peek(), Some(b'e' | b'E')) {
      self.pos += 1;
      if matches!(self.peek(), Some(b'+' | b'-')) {
        self.pos += 1;
      }
      self.some_digits()?;
    }
    let token = &self.text[start..self.pos];
    let value = match (self.pos == integer, negative) {
      (true, false) => token.parse().map_or_else(|_| float(token), |n| Ok(Value::Unsigned(n))),
      (true, true) => match token.parse::<i64>() {
        Ok(0) => Ok(Value::Float(-0.0)),
        Ok(n) => Ok(Value::Negative(!n as u64)),
        Err(_) => float(token),
      },
      (false, _) => float(token),
    }?;
    self.charge(VALUE_COST)?;
    Ok(value)
  }

  fn digits(&mut self) {
    self.pos += self.run(|byte| byte.is_ascii_digit());
  }

  fn some_digits(&mut self) -> Result<(), DecodeError> {
    let start = self.pos;
    self.digits();
    if self.pos == start {
      return Err(DecodeError::Malformed);
    }
    Ok(())
  }

  /// The string whose opening quote is at `pos`, as a value or an object key: its text is checked
  /// up to the closing quote and its unescaped UTF-8 length counted, then the value and that length
  /// are charged, and only then is the text built, in one allocation of the length charged. Each
  /// step of the check reads at least one byte, so it takes at most one step for each byte of the
  /// text.
  fn string(&mut self) -> Result<String, DecodeError> {
    let bytes = self.text.as_bytes();
    let start = self.pos + 1;
    let mut at = start;
    let mut length = 0;
    let mut escaped = false;
    let mut steps = bytes.len();
    loop {
      steps = steps.checked_sub(1).ok_or(DecodeError::Malformed)?;
      match bytes.get(at) {
        Some(b'"') => break,
        Some(b'\\') => {
          let (unescaped, next) = escape(bytes, at)?;
          length += unescaped.len_utf8();
          at = next;
          escaped = true;
        }
        Some(byte) if *byte >= 0x20 => {
          length += 1;
          at += 1;
        }
        _ => return Err(DecodeError::Malformed),
      }
    }
    self.charge(VALUE_COST)?;
    self.charge(length)?;
    let raw = &self.text[start..at];
    self.pos = at + 1;
    if escaped { unescape(raw, length) } else { Ok(raw.to_owned()) }
  }

  /// Refuses a container at [`NESTING_LIMIT`] as malformed, and one past `max_depth` as too deep.
  fn nested(&self, parent: usize) -> Result<usize, DecodeError> {
    let depth = parent + 1;
    if depth >= NESTING_LIMIT {
      Err(DecodeError::Malformed)
    } else if depth > self.max_depth {
      Err(DecodeError::TooDeep)
    } else {
      Ok(depth)
    }
  }

  /// Whether another element or entry follows in a container that `close` ends, past the comma
  /// and the whitespace before it unless it is the `first`; the closing byte is read here when it
  /// comes. A comma before the closing byte is refused by the read that follows, which finds no
  /// value or key there.
  fn next_in(&mut self, close: u8, first: bool) -> Result<bool, DecodeError> {
    self.space();
    match self.peek() {
      Some(byte) if byte == close => {
        self.pos += 1;
        Ok(false)
      }
      Some(_) if first => Ok(true),
      Some(b',') => {
        self.pos += 1;
        self.space();
        Ok(true)
      }
      _ => Err(DecodeError::Malformed),
    }
  }

  fn array(&mut self, parent: usize) -> Result<Value, DecodeError> {
    let depth = self.nested(parent)?;
    self.pos += 1;
    self.charge(VALUE_COST)?;
    let mut items = Vec::new();
    loop {
      let spare = self.before(&items, VALUE_COST);
      let next = if self.next_in(b']', items.is_empty())? {
        Some(self.value(depth)?)
      } else {
        None
      };
      self.after(&mut items, spare, next.is_some(), VALUE_COST)?;
      let Some(item) = next else {
        break;
      };
      items.push(item);
    }
    Ok(Value::Array(items))
  }

  fn object(&mut self, parent: usize) -> Result<Value, DecodeError> {
    let depth = self.nested(parent)?;
    self.pos += 1;
    self.charge(VALUE_COST)?;
    let mut entries = Vec::new();
    loop {
      let spare = self.before(&entries, ENTRY_COST);
      if !self.next_in(b'}', entries.is_empty())? {
        self.after(&mut entries, spare, false, ENTRY_COST)?;
        break;
      }
      if self.peek() != Some(b'"') {
        return Err(DecodeError::Malformed);
      }
      let key = self.string()?;
      self.space();
      if self.peek() != Some(b':') {
        return Err(DecodeError::Malformed);
      }
      self.pos += 1;
      let value = self.value(depth)?;
      self.after(&mut entries, spare, true, ENTRY_COST)?;
      entries.push((Value::Text(key), value));
    }
    if self.budget.check_keys(entries.len(), || repeats_a_plain_key(&entries))? {
      return Err(DecodeError::DuplicateKey);
    }
    Ok(Value::Map(entries))
  }

  /// Before the next element or entry of `items` is read: when `items` has a reserved slot left,
  /// gives back the charge of that slot, which the element's own charge then replaces, and says so.
  /// A decoder that is given no length cannot grow `items` before it knows there is an element.
  fn before<T>(&self, items: &Vec<T>, size: usize) -> bool {
    let spare = items.len() < items.capacity();
    if spare {
      self.budget.release(size);
    }
    spare
  }

  /// After the element or entry was read, or found missing, as `found` says, in a slot that was
  /// `spare` before it: a missing one takes back the charge of the slot given back; one that has
  /// no slot, because `items` was full, gives back the charge it made for its own value and grows
  /// through [`Budget::grow_slots`], so an array is charged `max(elements, capacity)` slots of
  /// `size` bytes whichever way it grew.
  fn after<T>(&self, items: &mut Vec<T>, spare: bool, found: bool, size: usize) -> Result<(), DecodeError> {
    match (found, spare) {
      (false, true) => self.charge(size),
      (true, false) => {
        self.budget.release(size);
        Ok(self.budget.grow_slots(items, size)?)
      }
      _ => Ok(()),
    }
  }
}

/// The nearest `f64` to a number `token`, or malformed past the `f64` range.
fn float(token: &str) -> Result<Value, DecodeError> {
  match token.parse::<f64>() {
    Ok(x) if x.is_finite() => Ok(Value::Float(x)),
    _ => Err(DecodeError::Malformed),
  }
}

/// The character of the escape whose backslash is at `at`, and where the text goes on after it. A
/// `\u` escape of a UTF-16 surrogate is refused unless a high one is followed by a `\u` escape of a
/// low one, which together name one character.
fn escape(bytes: &[u8], at: usize) -> Result<(char, usize), DecodeError> {
  let unescaped = match bytes.get(at + 1) {
    Some(b'"') => '"',
    Some(b'\\') => '\\',
    Some(b'/') => '/',
    Some(b'b') => '\u{8}',
    Some(b'f') => '\u{c}',
    Some(b'n') => '\n',
    Some(b'r') => '\r',
    Some(b't') => '\t',
    Some(b'u') => return unicode_escape(bytes, at + 2),
    _ => return Err(DecodeError::Malformed),
  };
  Ok((unescaped, at + 2))
}

/// The character of the `\u` escape whose hex digits start at `at`, and where the text goes on
/// after it. A low surrogate on its own names no character, so `char::from_u32` refuses it.
fn unicode_escape(bytes: &[u8], at: usize) -> Result<(char, usize), DecodeError> {
  let unit = hex4(bytes, at)?;
  let (point, next) = if (0xD800..=0xDBFF).contains(&unit) {
    if bytes.get(at + 4..at + 6) != Some(b"\\u") {
      return Err(DecodeError::Malformed);
    }
    let low = hex4(bytes, at + 6)?;
    if !(0xDC00..=0xDFFF).contains(&low) {
      return Err(DecodeError::Malformed);
    }
    (0x1_0000 + (unit - 0xD800) * 0x400 + (low - 0xDC00), at + 10)
  } else {
    (unit, at + 4)
  };
  Ok((char::from_u32(point).ok_or(DecodeError::Malformed)?, next))
}

fn hex4(bytes: &[u8], at: usize) -> Result<u32, DecodeError> {
  let digits = bytes.get(at..at + 4).ok_or(DecodeError::Malformed)?;
  digits.iter().try_fold(0, |unit, digit| {
    let value = char::from(*digit).to_digit(16).ok_or(DecodeError::Malformed)?;
    Ok(unit * 16 + value)
  })
}

/// The text of the checked string body `raw`, its escapes replaced, built in `length` bytes. Each
/// escape it replaces takes at least two bytes, so it takes at most one step for each byte.
fn unescape(raw: &str, length: usize) -> Result<String, DecodeError> {
  let bytes = raw.as_bytes();
  let mut text = String::with_capacity(length);
  let mut at = 0;
  let mut steps = bytes.len();
  while let Some(offset) = bytes[at..].iter().position(|byte| *byte == b'\\') {
    steps = steps.checked_sub(1).ok_or(DecodeError::Malformed)?;
    text.push_str(&raw[at..at + offset]);
    let (unescaped, next) = escape(bytes, at + offset)?;
    text.push(unescaped);
    at = next;
  }
  text.push_str(&raw[at..]);
  Ok(text)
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
  use std::io::Write as _;

  use super::{Discard, JsonWriter};

  #[test]
  fn flushes_a_json_sink_as_a_writer() {
    assert!(JsonWriter(&mut Discard).flush().is_ok());
  }
}
