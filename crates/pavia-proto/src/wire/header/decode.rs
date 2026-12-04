//! Decoding a header section: exactly one CBOR map, checked against the rules of §5.4.1.
//!
//! [`decode`] checks the size before it parses and the depth while it descends, so a header from
//! the peer cannot make it recurse or allocate past its [`HeaderLimits`]. Text and byte strings in
//! the result borrow from the input.

use std::collections::hash_map::RandomState;

use minicbor::Decoder;
use minicbor::data::Type;
use thiserror::Error;

use super::Value;
use super::keys::{Absorb, Key, KeyHasher, Skip, Token, plain_key_type, repeats_a_key};
use super::write::{NEGATIVE, Out, SIMPLE, Sink};

/// A header section that breaks the rules of §5.4.1. Each one makes the frame malformed, a
/// PROTOCOL_ERROR.
#[derive(Debug, Error)]
pub enum DecodeError {
  /// The header is longer than [`HeaderLimits::max_size`]. It is checked before any parsing.
  #[error("header is {actual_size} bytes, limit is {max_size}")]
  TooLarge {
    /// The header's length in bytes.
    actual_size: usize,
    /// The limit it is over, in bytes.
    max_size: usize,
  },
  /// Arrays and maps nest deeper than [`HeaderLimits::max_depth`], in a key or a value.
  #[error("header is nested deeper than the depth limit")]
  TooDeep,
  /// The header's outermost item is not a map.
  #[error("header is not a CBOR map")]
  NotAMap,
  /// A string, array or map of indefinite length, the outermost map included.
  #[error("header contains an indefinite-length item")]
  IndefiniteLength,
  /// The bytes are not well-formed CBOR (RFC 8949 §3), such as a truncated item, reserved
  /// additional information, or `f8` followed by a byte below 32.
  #[error("header is not well-formed CBOR")]
  Malformed,
  /// One map, the header or one inside it, has the same key twice. Integer, text and byte string
  /// keys compare by value, whatever width encodes them; other keys compare by the bytes a data
  /// section's `cbor` encoder writes for them (§12.3), so 1.0 as a half and as a single float is
  /// one key.
  #[error("header has a duplicate key")]
  DuplicateKey,
  /// A CBOR tag (major type 6), anywhere in the header.
  #[error("header contains a CBOR tag")]
  Tag,
  /// Bytes follow the map.
  #[error("header has bytes after the map")]
  TrailingBytes,
}

/// The deepest nesting, and the most tags on a path, that the decoders of this crate take, whatever
/// a header limit or a [`DataLimits`](crate::data::DataLimits) asks for: 127 arrays and maps
/// and 127 tags along one path decode and drop within a 2 MiB thread stack, and deeper input would
/// recurse past it. It lives in the wire layer, the lowest one that reads nested input, so the
/// header decoder and the data codecs above it share it.
pub const DEPTH_CEILING: usize = 127;

/// `max_depth` capped at [`DEPTH_CEILING`], the depth a decoder applies.
pub(crate) fn capped(max_depth: usize) -> usize {
  max_depth.min(DEPTH_CEILING)
}

/// Limits the header decoder enforces on input from the peer (§5.4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderLimits {
  /// The longest header accepted, in bytes.
  pub max_size: usize,
  /// How deep arrays and maps may nest. The header map has depth 1 and every array or map inside
  /// it adds one; other items add nothing. A value above [`DEPTH_CEILING`] counts as the ceiling,
  /// 127, so no limit makes the decoder recurse past what a 2 MiB stack holds.
  pub max_depth: usize,
}

impl Default for HeaderLimits {
  /// 16 KiB (16,384 bytes) and a depth of 16, the protocol defaults (§16).
  fn default() -> Self {
    Self {
      max_size: 1024 * 16,
      max_depth: 16,
    }
  }
}

/// Decodes the header section `header` within `limits`.
///
/// An empty section, HeaderLength 0, is a frame without a header and returns `None`. Anything
/// else must be exactly one map. Its entries come back in the order received, unknown keys
/// included: the caller ignores the keys it does not read (§5.4.1).
///
/// # Errors
///
/// Returns a [`DecodeError`] for a header that is not exactly one CBOR map within `limits`, or
/// that holds an indefinite length, a tag or a duplicate key.
pub fn decode<'a>(header: &'a [u8], limits: &HeaderLimits) -> Result<Option<Vec<(Value<'a>, Value<'a>)>>, DecodeError> {
  if header.is_empty() {
    return Ok(None);
  }

  if header.len() > limits.max_size {
    return Err(DecodeError::TooLarge {
      actual_size: header.len(),
      max_size: limits.max_size,
    });
  }
  let mut decoder = Decoder::new(header);
  match next_type(&mut decoder)? {
    Type::Map => {
      let max_depth = capped(limits.max_depth);
      let depth = next_depth(0, max_depth)?;
      let header_map = walk_map(&mut decoder, depth, max_depth, &mut Skip)?;
      if decoder.position() < header.len() {
        Err(DecodeError::TrailingBytes)
      } else {
        Ok(Some(header_map))
      }
    }
    Type::MapIndef => Err(DecodeError::IndefiniteLength),
    _ => Err(DecodeError::NotAMap),
  }
}

/// The entries of a map, in the order decoded.
type Entries<'a> = Vec<(Value<'a>, Value<'a>)>;

/// The map next in `decoder`, its items at `current_depth`. Outside map keys it reads
/// integer, text and byte-string keys and compares them by value, until a key of another kind
/// hands the rest of the map to [`walk_map_with_composite_keys`]. A map of one entry cannot repeat
/// a key and no stream reads its key's digest, so its key, of any kind, is walked without hashing.
/// Inside a key, `absorber` takes integer, text and byte-string keys as they are, and each other
/// key is hashed into a [`KeyHasher`] of its own, whose digest `absorber` takes in place of the key.
fn walk_map<'a, A: Absorb>(
  decoder: &mut Decoder<'a>,
  current_depth: usize,
  max_depth: usize,
  absorber: &mut A,
) -> Result<Entries<'a>, DecodeError> {
  let length = decoder
    .map()
    .map_err(|_| DecodeError::Malformed)?
    .ok_or(DecodeError::IndefiniteLength)?;
  let mut entries = Vec::with_capacity(capacity_hint(decoder, length));
  if let Some(state) = absorber.key_state().cloned() {
    absorber.absorb(Token::Map);
    let mut digests = Vec::with_capacity(entries.capacity());
    for _ in 0..length {
      let kind = next_type(decoder)?;
      let key = if plain_key_type(kind) {
        digests.push(0);
        walk_of(decoder, kind, current_depth, max_depth, absorber)?
      } else {
        let mut hasher = KeyHasher::new(&state);
        let key = walk_of(decoder, kind, current_depth, max_depth, &mut hasher)?;
        let digest = hasher.finish();
        absorber.absorb(Token::Key(digest));
        digests.push(digest);
        key
      };
      let value = walk_value(decoder, current_depth, max_depth, absorber)?;
      entries.push((key, value));
    }
    if repeats_a_key_of(&entries, &digests) {
      return Err(DecodeError::DuplicateKey);
    }
    absorber.absorb(Token::End(entries.len()));
    return Ok(entries);
  }
  for _ in 0..length {
    let kind = next_type(decoder)?;
    if !plain_key_type(kind) && length != 1 {
      return walk_map_with_composite_keys(decoder, kind, current_depth, max_depth, length, entries);
    }
    let key = walk_of(decoder, kind, current_depth, max_depth, &mut Skip)?;
    let value = walk_value(decoder, current_depth, max_depth, &mut Skip)?;
    entries.push((key, value));
  }
  if repeats_a_key_of(&entries, &[]) {
    return Err(DecodeError::DuplicateKey);
  }
  Ok(entries)
}

/// The rest of a map of `length` entries outside map keys, from its first key that is not an
/// integer, text or a byte string, of type `kind`, after `entries`: each such key is hashed into a
/// [`KeyHasher`] of its own, and the others compare by value.
#[cold]
#[inline(never)]
fn walk_map_with_composite_keys<'a>(
  decoder: &mut Decoder<'a>,
  mut kind: Type,
  current_depth: usize,
  max_depth: usize,
  length: u64,
  mut entries: Entries<'a>,
) -> Result<Entries<'a>, DecodeError> {
  let state = RandomState::new();
  let mut digests = vec![0; entries.len()];
  loop {
    let key = if plain_key_type(kind) {
      digests.push(0);
      walk_of(decoder, kind, current_depth, max_depth, &mut Skip)?
    } else {
      let mut hasher = KeyHasher::new(&state);
      let key = walk_of(decoder, kind, current_depth, max_depth, &mut hasher)?;
      digests.push(hasher.finish());
      key
    };
    let value = walk_value(decoder, current_depth, max_depth, &mut Skip)?;
    entries.push((key, value));
    if entries.len() as u64 == length {
      break;
    }
    kind = next_type(decoder)?;
  }
  if repeats_a_key_of(&entries, &digests) {
    return Err(DecodeError::DuplicateKey);
  }
  Ok(entries)
}

/// Whether two keys of `entries` are one key: integer, text and byte-string keys by value, the
/// others by `digests`, the digest of each such key by its index, and, when two digests match, by
/// the bytes [`write_in_order`] gives both.
fn repeats_a_key_of(entries: &[(Value<'_>, Value<'_>)], digests: &[u64]) -> bool {
  let key = |index: usize| match entries[index].0 {
    Value::Unsigned(n) => Key::Unsigned(n),
    Value::Negative(n) => Key::Negative(n),
    Value::Text(text) => Key::Text(text),
    Value::Bytes(bytes) => Key::Bytes(bytes),
    _ => Key::Digest(digests[index]),
  };
  let written = |value: &Value<'_>| {
    let mut out = Vec::new();
    write_in_order(value, &mut Out(&mut out));
    out
  };
  repeats_a_key(entries.len(), key, |first, second| {
    written(&entries[first].0) == written(&entries[second].0)
  })
}

/// Writes `value` as the `cbor` codec of data sections writes an item (§12.3): the shortest
/// forms, and the entries of each map in the order held. Two header map keys are one key when it
/// writes them alike.
fn write_in_order(value: &Value<'_>, sink: &mut impl Sink) {
  match *value {
    Value::Unsigned(n) => sink.uint(n),
    Value::Negative(n) => sink.head(NEGATIVE, n),
    Value::Bytes(bytes) => sink.bytes(bytes),
    Value::Text(text) => sink.text(text),
    Value::Array(ref items) => {
      sink.array(items.len() as u64);
      for item in items {
        write_in_order(item, sink);
      }
    }
    Value::Map(ref entries) => {
      sink.map(entries.len() as u64);
      for (key, value) in entries {
        write_in_order(key, sink);
        write_in_order(value, sink);
      }
    }
    Value::Bool(b) => sink.bool(b),
    Value::Null => sink.null(),
    Value::Undefined => sink.undefined(),
    Value::Simple(n) => sink.head(SIMPLE, u64::from(n)),
    Value::Float(x) => sink.float(x),
  }
}

/// The item next in `decoder`, fed into `absorber`.
fn walk_value<'a, A: Absorb>(
  decoder: &mut Decoder<'a>,
  current_depth: usize,
  max_depth: usize,
  absorber: &mut A,
) -> Result<Value<'a>, DecodeError> {
  let kind = next_type(decoder)?;
  walk_of(decoder, kind, current_depth, max_depth, absorber)
}

/// The item next in `decoder`, whose type `kind` was read, fed into `absorber`.
fn walk_of<'a, A: Absorb>(
  decoder: &mut Decoder<'a>,
  kind: Type,
  current_depth: usize,
  max_depth: usize,
  absorber: &mut A,
) -> Result<Value<'a>, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  Ok(match kind {
    Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Int => {
      let integer = i128::from(decoder.int().map_err(malformed)?);
      match u64::try_from(integer) {
        Ok(n) => leaf(absorber, n, Token::Unsigned, Value::Unsigned),
        Err(_) => {
          let n = u64::try_from(-1 - integer).map_err(|_| DecodeError::Malformed)?;
          leaf(absorber, n, Token::Negative, Value::Negative)
        }
      }
    }
    Type::Bytes => leaf(absorber, decoder.bytes().map_err(malformed)?, Token::Bytes, Value::Bytes),
    Type::String => leaf(absorber, decoder.str().map_err(malformed)?, Token::Text, Value::Text),
    Type::Array => return walk_array(decoder, next_depth(current_depth, max_depth)?, max_depth, absorber),
    Type::Map => return walk_map(decoder, next_depth(current_depth, max_depth)?, max_depth, absorber).map(Value::Map),
    Type::Bool => leaf(absorber, decoder.bool().map_err(malformed)?, Token::Bool, Value::Bool),
    Type::Null => leaf(
      absorber,
      decoder.null().map_err(malformed)?,
      |()| Token::Null,
      |()| Value::Null,
    ),
    Type::Undefined => leaf(
      absorber,
      decoder.undefined().map_err(malformed)?,
      |()| Token::Undefined,
      |()| Value::Undefined,
    ),
    Type::Simple => leaf(absorber, simple(decoder)?, Token::Simple, Value::Simple),
    Type::F16 => leaf(
      absorber,
      f64::from(decoder.f16().map_err(malformed)?),
      Token::Float,
      Value::Float,
    ),
    Type::F32 => leaf(
      absorber,
      f64::from(decoder.f32().map_err(malformed)?),
      Token::Float,
      Value::Float,
    ),
    Type::F64 => leaf(absorber, decoder.f64().map_err(malformed)?, Token::Float, Value::Float),
    Type::BytesIndef | Type::StringIndef | Type::ArrayIndef | Type::MapIndef => return Err(DecodeError::IndefiniteLength),
    Type::Tag => return Err(DecodeError::Tag),
    Type::Break | Type::Unknown(_) => return Err(DecodeError::Malformed),
  })
}

/// `value(x)`, an item with no children, after `absorber` took `token(x)`.
#[inline(always)]
fn leaf<'a, A: Absorb, T: Copy>(
  absorber: &mut A,
  x: T,
  token: impl FnOnce(T) -> Token<'a>,
  value: impl FnOnce(T) -> Value<'a>,
) -> Value<'a> {
  absorber.absorb(token(x));
  value(x)
}

/// The simple value next in `decoder`, refusing the two-byte encodings of the values below 32.
fn simple(decoder: &mut Decoder) -> Result<u8, DecodeError> {
  if matches!(
    decoder.input().get(decoder.position()..),
    Some([0xF8]) | Some([0xF8, 0x00..0x20, ..])
  ) {
    return Err(DecodeError::Malformed);
  }
  decoder.simple().map_err(|_| DecodeError::Malformed)
}

fn walk_array<'a, A: Absorb>(
  decoder: &mut Decoder<'a>,
  current_depth: usize,
  max_depth: usize,
  absorber: &mut A,
) -> Result<Value<'a>, DecodeError> {
  let length = decoder
    .array()
    .map_err(|_| DecodeError::Malformed)?
    .ok_or(DecodeError::IndefiniteLength)?;
  let mut items = Vec::with_capacity(capacity_hint(decoder, length));
  absorber.absorb(Token::Array);
  for _ in 0..length {
    items.push(walk_value(decoder, current_depth, max_depth, absorber)?);
  }
  absorber.absorb(Token::End(items.len()));
  Ok(Value::Array(items))
}

fn capacity_hint(decoder: &Decoder, length: u64) -> usize {
  let remaining = decoder.input().len() - decoder.position();
  usize::try_from(length).map_or(remaining, |length| length.min(remaining))
}

fn next_type(decoder: &mut Decoder) -> Result<Type, DecodeError> {
  decoder.datatype().map_err(|_| DecodeError::Malformed)
}

fn next_depth(current_depth: usize, max_depth: usize) -> Result<usize, DecodeError> {
  let depth = current_depth + 1;
  if depth > max_depth {
    Err(DecodeError::TooDeep)
  } else {
    Ok(depth)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::wire::header::key_encodings::{Rules, key_pair};
  use crate::wire::header::{ABSORBED, COLLIDING, EXACT_CHECKS};
  use proptest::prelude::*;
  use std::assert_matches;

  const UNKNOWN_KEY: [u8; 3] = [0x19, 0x13, 0x88];

  fn header_with_depth(depth: usize) -> Vec<u8> {
    let mut bytes = vec![0xa1, 0x01];
    bytes.extend(std::iter::repeat_n(0x81, depth - 2));
    bytes.push(0x80);
    bytes
  }

  fn header_with_depth_under_unknown_key(depth: usize) -> Vec<u8> {
    let mut bytes = vec![0xa1];
    bytes.extend(UNKNOWN_KEY);
    bytes.extend(std::iter::repeat_n(0x81, depth - 2));
    bytes.push(0x80);
    bytes
  }

  fn header_with_maps_nested_as_keys(depth: usize) -> Vec<u8> {
    let mut bytes = vec![0xa1];
    bytes.extend(UNKNOWN_KEY);
    bytes.extend(std::iter::repeat_n(0xa2, depth - 1));
    bytes.push(0x00);
    for _ in 1..depth {
      bytes.extend([0xf6, 0x01, 0xf6]);
    }
    bytes
  }

  fn header_of_size(size: usize) -> Vec<u8> {
    let value_length = size - 5;
    let mut bytes = vec![0xa1, 0x01, 0x59];
    bytes.extend(u16::try_from(value_length).unwrap().to_be_bytes());
    bytes.resize(size, 0x00);
    bytes
  }

  fn header_with_unknown_key_value(value: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0xa1];
    bytes.extend(UNKNOWN_KEY);
    bytes.extend(value);
    bytes
  }

  #[test]
  fn accepts_empty_map() {
    let result = decode(&[0xA0], &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_empty_header() {
    let result = decode(&[], &HeaderLimits::default());
    assert_matches!(result, Ok(None));
  }

  #[test]
  fn decodes_header_into_values() {
    let content = [0xa2, 0x05, 0x00, 0x02, 0x62, 0x68, 0x69];
    let result = decode(&content, &HeaderLimits::default()).unwrap();
    assert_eq!(
      result,
      Some(vec![
        (Value::Unsigned(5), Value::Unsigned(0)),
        (Value::Unsigned(2), Value::Text("hi")),
      ])
    );
  }

  #[test]
  fn decodes_every_value_kind() {
    let content = [
      0xa1, 0x19, 0x13, 0x88, 0x8b, 0x18, 0x0e, 0x20, 0x41, 0x61, 0x61, 0x61, 0x81, 0x00, 0xa1, 0x00, 0x00, 0xf5, 0xf6, 0xf7,
      0xf8, 0x20, 0xf9, 0x3e, 0x00,
    ];
    let result = decode(&content, &HeaderLimits::default()).unwrap();
    assert_eq!(
      result,
      Some(vec![(
        Value::Unsigned(5000),
        Value::Array(vec![
          Value::Unsigned(14),
          Value::Negative(0),
          Value::Bytes(b"a"),
          Value::Text("a"),
          Value::Array(vec![Value::Unsigned(0)]),
          Value::Map(vec![(Value::Unsigned(0), Value::Unsigned(0))]),
          Value::Bool(true),
          Value::Null,
          Value::Undefined,
          Value::Simple(32),
          Value::Float(1.5),
        ]),
      )])
    );
  }

  #[test]
  fn decodes_integer_extremes() {
    let content = [
      0xa2, 0x00, 0x1b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01, 0x3b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
      0xff,
    ];
    let result = decode(&content, &HeaderLimits::default()).unwrap();
    assert_eq!(
      result,
      Some(vec![
        (Value::Unsigned(0), Value::Unsigned(u64::MAX)),
        (Value::Unsigned(1), Value::Negative(u64::MAX)),
      ])
    );
  }

  #[test]
  fn borrows_text_from_input() {
    let content = [0xa1, 0x00, 0x62, 0x68, 0x69];
    let Ok(Some(entries)) = decode(&content, &HeaderLimits::default()) else {
      panic!("expected a map");
    };
    let Value::Text(text) = entries[0].1 else {
      panic!("expected text");
    };
    assert!(std::ptr::eq(text.as_ptr(), content[3..].as_ptr()));
  }

  #[test]
  fn rejects_duplicate_negative_key() {
    let result = decode(&[0xa2, 0x20, 0x00, 0x38, 0x00, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::DuplicateKey));
  }

  #[test]
  fn rejects_huge_declared_length_without_allocating_it() {
    let result = decode(
      &[0xa1, 0x00, 0x9b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
      &HeaderLimits::default(),
    );
    assert_matches!(result, Err(DecodeError::Malformed));
  }

  #[test]
  fn rejects_array_at_top_level() {
    let result = decode(&[0x80], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::NotAMap));
  }

  #[test]
  fn rejects_trailing_byte_after_map() {
    let result = decode(&[0xa0, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::TrailingBytes));
  }

  #[test]
  fn rejects_truncated_map() {
    let result = decode(&[0xa2, 0x01, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::Malformed));
  }

  #[test]
  fn rejects_indefinite_map() {
    let result = decode(&[0xbf, 0xff], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::IndefiniteLength));
  }

  #[test]
  fn rejects_indefinite_array_inside_value() {
    let result = decode(&[0xa1, 0x01, 0x9f, 0xff], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::IndefiniteLength));
  }

  #[test]
  fn rejects_indefinite_text_inside_value() {
    let result = decode(&[0xa1, 0x01, 0x7f, 0xff], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::IndefiniteLength));
  }

  #[test]
  fn rejects_indefinite_bytes_under_unknown_key() {
    let content = header_with_unknown_key_value(&[0x5f, 0x41, 0x00, 0xff]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::IndefiniteLength));
  }

  #[test]
  fn rejects_indefinite_item_under_unknown_key() {
    let content = header_with_unknown_key_value(&[0x9f, 0xff]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::IndefiniteLength));
  }

  #[test]
  fn rejects_tag_inside_value() {
    let result = decode(&[0xa1, 0x01, 0xc1, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::Tag));
  }

  #[test]
  fn rejects_tag_as_key() {
    let result = decode(&[0xa1, 0xc1, 0x00, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::Tag));
  }

  #[test]
  fn accepts_two_distinct_keys() {
    let result = decode(&[0xa2, 0x01, 0x00, 0x02, 0x00], &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn rejects_duplicate_key() {
    let result = decode(&[0xa2, 0x01, 0x00, 0x01, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::DuplicateKey));
  }

  #[test]
  fn rejects_duplicate_unknown_key() {
    let result = decode(
      &[0xa2, 0x19, 0x13, 0x88, 0x00, 0x19, 0x13, 0x88, 0x00],
      &HeaderLimits::default(),
    );
    assert_matches!(result, Err(DecodeError::DuplicateKey));
  }

  #[test]
  fn rejects_duplicate_key_with_non_shortest_encoding() {
    let result = decode(&[0xa2, 0x0e, 0x00, 0x18, 0x0e, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::DuplicateKey));
  }

  #[test]
  fn rejects_duplicate_key_in_nested_map() {
    let result = decode(&[0xa1, 0x01, 0xa2, 0x01, 0x00, 0x01, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::DuplicateKey));
  }

  #[test]
  fn rejects_duplicate_text_key() {
    let result = decode(&[0xa2, 0x61, 0x61, 0x00, 0x61, 0x61, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::DuplicateKey));
  }

  #[test]
  fn rejects_duplicate_simple_value_key() {
    let result = decode(&[0xa2, 0xf5, 0x00, 0xf5, 0x00], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::DuplicateKey));
  }

  #[test]
  fn rejects_one_float_key_in_two_widths() {
    let half_and_single = [0xa2, 0xf9, 0x3c, 0x00, 0x00, 0xfa, 0x3f, 0x80, 0x00, 0x00, 0x01];
    assert_matches!(
      decode(&half_and_single, &HeaderLimits::default()),
      Err(DecodeError::DuplicateKey)
    );
  }

  #[test]
  fn compares_map_keys_with_their_entries_in_the_order_held() {
    let reordered = [0xa2, 0xa2, 0x01, 0x00, 0x02, 0x00, 0x00, 0xa2, 0x02, 0x00, 0x01, 0x00, 0x01];
    assert_matches!(decode(&reordered, &HeaderLimits::default()), Ok(Some(_)));
    let zeros = [0xa2, 0xf9, 0x00, 0x00, 0x00, 0xf9, 0x80, 0x00, 0x01];
    assert_matches!(decode(&zeros, &HeaderLimits::default()), Ok(Some(_)));
  }

  #[test]
  fn finds_a_plain_key_repeated_far_from_its_twin_in_a_map_of_sixteen() {
    let names: Vec<String> = (0..16).map(|index| format!("k{index}")).collect();
    let keys: Vec<Value<'_>> = (0..16_u64)
      .map(|index| match index % 2 {
        0 => Value::Unsigned(index),
        _ => Value::Text(&names[index as usize]),
      })
      .collect();
    let written = |keys: &[Value<'_>]| {
      let mut bytes = Vec::new();
      write_in_order(
        &Value::Map(keys.iter().map(|key| (key.clone(), Value::Unsigned(0))).collect()),
        &mut Out(&mut bytes),
      );
      bytes
    };
    assert_matches!(decode(&written(&keys), &HeaderLimits::default()), Ok(Some(_)));
    for (first, second) in [(0, 15), (7, 15)] {
      let mut repeated = keys.clone();
      repeated[second] = repeated[first].clone();
      assert_matches!(
        decode(&written(&repeated), &HeaderLimits::default()),
        Err(DecodeError::DuplicateKey),
        "{second} repeats {first}"
      );
    }
  }

  fn residues(count: u64) -> Vec<Value<'static>> {
    (0..count).map(|index| Value::Unsigned(index % 24)).collect()
  }

  fn chained_key(levels: usize, inner: Value<'static>) -> Value<'static> {
    (0..levels).fold(inner, |key, _| Value::Map(vec![(key, Value::Null)]))
  }

  fn near_duplicate_keys(keys: u64, items: u64) -> Value<'static> {
    Value::Map(
      (0..keys)
        .map(|key| {
          let mut array = residues(items);
          array[items as usize - 1] = Value::Unsigned(key);
          (Value::Array(array), Value::Null)
        })
        .collect(),
    )
  }

  fn ladder_key(levels: u64, inner: Value<'static>, siblings: u64) -> Value<'static> {
    (0..levels).fold(inner, |key, level| {
      let mut entries = vec![(key, Value::Null)];
      entries.extend((0..siblings).map(|sibling| {
        (
          Value::Array(vec![Value::Unsigned(level), Value::Unsigned(sibling)]),
          Value::Null,
        )
      }));
      Value::Map(entries)
    })
  }

  fn items(value: &Value<'_>) -> usize {
    1 + match value {
      Value::Array(values) => values.iter().map(items).sum(),
      Value::Map(entries) => entries.iter().map(|(key, value)| items(key) + items(value)).sum(),
      _ => 0,
    }
  }

  /// The items the key hashers take for `value`: every item of each key that is not an integer,
  /// text or a byte string, in a map of two or more entries, counted once however deep it sits.
  /// The key of a map of one entry is walked for the maps inside it.
  fn items_in_key_position(value: &Value<'_>) -> usize {
    match value {
      Value::Array(values) => values.iter().map(items_in_key_position).sum(),
      Value::Map(entries) => entries
        .iter()
        .map(|(key, value)| {
          let in_key = match key {
            Value::Unsigned(_) | Value::Negative(_) | Value::Text(_) | Value::Bytes(_) => 0,
            key if entries.len() == 1 => items_in_key_position(key),
            key => items(key),
          };
          in_key + items_in_key_position(value)
        })
        .sum(),
      _ => 0,
    }
  }

  fn under_key_99(value: Value<'static>) -> (Entries<'static>, Vec<u8>) {
    let entries = vec![(Value::Unsigned(99), value)];
    let mut bytes = Vec::new();
    write_in_order(&Value::Map(entries.clone()), &mut Out(&mut bytes));
    (entries, bytes)
  }

  #[test]
  fn hashes_each_item_in_key_position_once_and_encodes_no_distinct_key() {
    let max_size = HeaderLimits::default().max_size;
    let (_, unfilled) = under_key_99(chained_key(14, Value::Array(residues(256))));
    let fill = (max_size - (unfilled.len() - 256)) as u64;
    let shapes = [
      ("near_duplicates", near_duplicate_keys(16, 960)),
      ("chain", chained_key(14, Value::Array(residues(fill)))),
      ("ladder", ladder_key(14, Value::Array(residues(1024)), 3)),
    ];
    let mut counts = Vec::new();
    let mut expected = Vec::new();
    for (name, value) in shapes {
      let (entries, bytes) = under_key_99(value);
      assert!(bytes.len() <= max_size, "{name}: {} bytes", bytes.len());
      ABSORBED.set(0);
      EXACT_CHECKS.set(0);
      let decoded = decode(&bytes, &HeaderLimits::default());
      counts.push((name, bytes.len(), ABSORBED.get(), EXACT_CHECKS.get()));
      assert_eq!(decoded.unwrap(), Some(entries.clone()), "{name}");
      let in_key = items_in_key_position(&Value::Map(entries));
      expected.push((name, bytes.len(), in_key, 0));
    }
    assert_eq!(counts[1].1, max_size, "the chain fills the header");
    assert_eq!(counts, expected);
  }

  #[test]
  fn hashes_nothing_for_maps_of_plain_keys() {
    let (entries, bytes) = under_key_99(Value::Map(vec![
      (
        Value::Text("a"),
        Value::Map(vec![(Value::Unsigned(1), Value::Array(residues(8)))]),
      ),
      (Value::Bytes(b"a"), Value::Float(1.5)),
      (Value::Negative(0), Value::Null),
    ]));
    ABSORBED.set(0);
    EXACT_CHECKS.set(0);
    let decoded = decode(&bytes, &HeaderLimits::default());
    assert_eq!((decoded.unwrap(), ABSORBED.get(), EXACT_CHECKS.get()), (Some(entries), 0, 0));
  }

  #[test]
  fn hashes_no_key_of_a_one_entry_map_outside_keys() {
    let lone = chained_key(1, Value::Array(residues(8)));
    let pair = Value::Map(vec![(lone.clone(), Value::Null), (Value::Array(vec![]), Value::Null)]);
    let in_pair = items(&lone) + 1;
    for (name, value, absorbed) in [
      ("chain", chained_key(14, Value::Array(residues(256))), 0),
      ("large", lone, 0),
      ("a key", pair, in_pair),
    ] {
      let (entries, bytes) = under_key_99(value);
      ABSORBED.set(0);
      EXACT_CHECKS.set(0);
      let decoded = decode(&bytes, &HeaderLimits::default());
      assert_eq!(decoded.unwrap(), Some(entries), "{name}");
      assert_eq!((name, ABSORBED.get(), EXACT_CHECKS.get()), (name, absorbed, 0));
    }
  }

  fn header_keyed_by(keys: &[Value<'static>]) -> Value<'static> {
    Value::Map(keys.iter().map(|key| (key.clone(), Value::Null)).collect())
  }

  #[test]
  fn decides_keys_of_one_digest_by_the_bytes_a_data_section_writes() {
    let composite = |n: u64| match n % 3 {
      0 => Value::Array(vec![Value::Unsigned(n)]),
      1 => header_keyed_by(&[Value::Array(vec![Value::Unsigned(n)]), Value::Unsigned(n)]),
      _ => Value::Float(n as f64 + 0.5),
    };
    COLLIDING.set(true);
    for count in [4_u64, 20] {
      let keys: Vec<Value<'static>> = (0..count).map(composite).collect();
      let mut repeated = keys.clone();
      repeated[count as usize - 1] = repeated[0].clone();
      let shapes = [
        ("flat", header_keyed_by(&keys), header_keyed_by(&repeated)),
        (
          "nested",
          header_keyed_by(&[header_keyed_by(&keys)]),
          header_keyed_by(&[header_keyed_by(&repeated)]),
        ),
        (
          "in a key",
          header_keyed_by(&[header_keyed_by(&keys), Value::Null]),
          header_keyed_by(&[header_keyed_by(&repeated), Value::Null]),
        ),
      ];
      for (shape, distinct, twice) in shapes {
        let (entries, bytes) = under_key_99(distinct);
        assert_eq!(
          decode(&bytes, &HeaderLimits::default()).unwrap(),
          Some(entries),
          "{shape} of {count}"
        );
        let (_, bytes) = under_key_99(twice);
        assert_matches!(
          decode(&bytes, &HeaderLimits::default()),
          Err(DecodeError::DuplicateKey),
          "{shape} of {count}"
        );
      }
    }
    let half_and_single = [0xa2, 0xf9, 0x3c, 0x00, 0x00, 0xfa, 0x3f, 0x80, 0x00, 0x00, 0x01];
    assert_matches!(
      decode(&half_and_single, &HeaderLimits::default()),
      Err(DecodeError::DuplicateKey)
    );
    COLLIDING.set(false);
  }

  #[test]
  fn accepts_same_key_in_parent_and_nested_map() {
    let result = decode(&[0xa1, 0x01, 0xa1, 0x01, 0x00], &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_text_and_bytes_keys_with_same_content() {
    let result = decode(&[0xa2, 0x61, 0x61, 0x00, 0x41, 0x61, 0x00], &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_positive_and_negative_keys_with_same_magnitude() {
    let result = decode(&[0xa2, 0x01, 0x00, 0x20, 0x00], &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_depth_16() {
    let content = header_with_depth(16);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn rejects_depth_17() {
    let content = header_with_depth(17);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::TooDeep));
  }

  #[test]
  fn rejects_depth_17_under_unknown_key() {
    let content = header_with_depth_under_unknown_key(17);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::TooDeep));
  }

  #[test]
  fn decodes_a_header_nested_to_the_depth_ceiling_on_a_two_mib_stack() {
    let depth = DEPTH_CEILING;
    let limits = HeaderLimits {
      max_depth: depth,
      ..HeaderLimits::default()
    };
    let decoded = std::thread::Builder::new()
      .stack_size(2 << 20)
      .spawn(move || {
        [
          header_with_depth(depth),
          header_with_depth_under_unknown_key(depth),
          header_with_maps_nested_as_keys(depth),
        ]
        .map(|content| matches!(decode(&content, &limits), Ok(Some(_))))
      })
      .unwrap()
      .join()
      .unwrap();
    assert_eq!(decoded, [true, true, true]);
  }

  #[test]
  fn caps_a_larger_depth_limit_at_the_ceiling() {
    let limits = HeaderLimits {
      max_depth: 1_000_000,
      ..HeaderLimits::default()
    };
    assert_matches!(decode(&header_with_depth(DEPTH_CEILING), &limits), Ok(Some(_)));
    assert_matches!(
      decode(&header_with_depth(DEPTH_CEILING + 1), &limits),
      Err(DecodeError::TooDeep)
    );
  }

  #[test]
  fn rejects_empty_map_with_zero_depth_limit() {
    let limits = HeaderLimits {
      max_depth: 0,
      ..HeaderLimits::default()
    };
    assert_matches!(decode(&[0xa0], &limits), Err(DecodeError::TooDeep));
  }

  #[test]
  fn rejects_depth_above_custom_limit() {
    let limits = HeaderLimits {
      max_depth: 3,
      ..HeaderLimits::default()
    };
    let content = header_with_depth(3);
    assert_matches!(decode(&content, &limits), Ok(Some(_)));
    let content = header_with_depth(4);
    assert_matches!(decode(&content, &limits), Err(DecodeError::TooDeep));
  }

  #[test]
  fn does_not_add_depth_across_siblings() {
    let limits = HeaderLimits {
      max_depth: 3,
      ..HeaderLimits::default()
    };
    let result = decode(&[0xa1, 0x01, 0x83, 0x80, 0x80, 0x80], &limits);
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn rejects_depth_17_in_key() {
    let mut bytes = vec![0xa1];
    bytes.extend(std::iter::repeat_n(0x81, 15));
    bytes.extend([0x80, 0x00]);
    let result = decode(&bytes, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::TooDeep));
  }

  #[test]
  fn accepts_header_at_size_limit() {
    let content = header_of_size(16384);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn rejects_header_above_size_limit() {
    let content = header_of_size(16385);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(
      result,
      Err(DecodeError::TooLarge {
        actual_size: 16385,
        max_size: 16384
      })
    );
  }

  #[test]
  fn checks_size_before_parsing() {
    let result = decode(&[0xff; 16385], &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::TooLarge { .. }));
  }

  #[test]
  fn ignores_unknown_key() {
    let result = decode(&[0xa2, 0x19, 0x13, 0x88, 0x01, 0x02, 0x61, 0x78], &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_keys_out_of_order() {
    let result = decode(&[0xa2, 0x02, 0x00, 0x01, 0x00], &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_non_shortest_key() {
    let result = decode(&[0xa2, 0x18, 0x0e, 0x00, 0x02, 0x00], &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_half_float_value() {
    let content = header_with_unknown_key_value(&[0xf9, 0x3c, 0x00]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_one_byte_simple_value() {
    let content = header_with_unknown_key_value(&[0xe0]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_two_byte_simple_value() {
    let content = header_with_unknown_key_value(&[0xf8, 0x20]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn accepts_simple_value_followed_by_another_entry() {
    let result = decode(&[0xa2, 0x19, 0x13, 0x88, 0xe0, 0x01, 0x00], &HeaderLimits::default());
    assert_matches!(result, Ok(Some(_)));
  }

  #[test]
  fn rejects_simple_value_31_in_its_invalid_two_byte_encoding() {
    let content = header_with_unknown_key_value(&[0xf8, 0x1f]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::Malformed));
  }

  #[test]
  fn rejects_simple_value_with_invalid_two_byte_encoding() {
    let content = header_with_unknown_key_value(&[0xf8, 0x10]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::Malformed));
  }

  #[test]
  fn rejects_truncated_two_byte_simple_value() {
    let content = header_with_unknown_key_value(&[0xf8]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::Malformed));
  }

  #[test]
  fn rejects_a_break_in_place_of_a_key_or_a_value() {
    for content in [header_with_unknown_key_value(&[0xff]), vec![0xa1, 0xff, 0x01]] {
      assert_matches!(
        decode(&content, &HeaderLimits::default()),
        Err(DecodeError::Malformed),
        "{content:02x?}"
      );
    }
  }

  #[test]
  fn rejects_reserved_additional_info() {
    let content = header_with_unknown_key_value(&[0x1c]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::Malformed));
  }

  proptest! {
    #[test]
    fn finds_a_key_twice_exactly_when_a_data_section_writes_both_keys_alike(
      (first, second) in key_pair(Rules { tags_and_indefinite: false })
    ) {
      let limits = HeaderLimits::default();
      let alone = |key: &[u8]| [&[0xa1], key, &[0x00]].concat();
      let (first_alone, second_alone) = (alone(&first), alone(&second));
      let (Ok(Some(a)), Ok(Some(b))) = (decode(&first_alone, &limits), decode(&second_alone, &limits)) else {
        return Err(TestCaseError::reject("a nudged key repeats a key of its own"));
      };
      let written = |entries: &[(Value<'_>, Value<'_>)]| {
        let mut out = Vec::new();
        write_in_order(&entries[0].0, &mut Out(&mut out));
        out
      };
      let same = written(&a) == written(&b);
      let map = [&[0xa2], first.as_slice(), &[0x00], second.as_slice(), &[0x01]].concat();
      let decoded = decode(&map, &limits);
      if same {
        prop_assert!(matches!(decoded, Err(DecodeError::DuplicateKey)), "{decoded:?}");
      } else {
        prop_assert!(matches!(decoded, Ok(Some(_))), "{decoded:?}");
      }
    }
  }
}
