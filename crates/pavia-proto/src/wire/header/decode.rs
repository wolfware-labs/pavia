//! Decoding a header section: exactly one CBOR map, checked against the rules of §5.4.1.
//!
//! [`decode`] checks the size before it parses and the depth while it descends, so a header from
//! the peer cannot make it recurse or allocate past its [`HeaderLimits`]. Text and byte strings in
//! the result borrow from the input.

use super::Value;
use super::write::{NEGATIVE, Out, SIMPLE, Sink};
use minicbor::Decoder;
use minicbor::data::Type;
use std::collections::HashSet;
use thiserror::Error;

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

/// A map key as the decoders compare keys to find one twice ([`DecodeError::DuplicateKey`]):
/// integers, text and byte strings by value, whatever width or chunks encode them, and any other
/// key by the bytes a data section's `cbor` encoder writes for it (§12.3), in a header as in a data
/// section.
#[derive(Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub(crate) enum Key<'a> {
  Unsigned(u64),
  Negative(u64),
  Text(&'a str),
  Bytes(&'a [u8]),
  Encoded(Vec<u8>),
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
  match decoder.datatype().map_err(|_| DecodeError::Malformed)? {
    Type::Map => {
      let max_depth = capped(limits.max_depth);
      let depth = next_depth(0, max_depth)?;
      let header_map = walk_map(&mut decoder, depth, max_depth)?;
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

fn walk_map<'a>(
  decoder: &mut Decoder<'a>,
  current_depth: usize,
  max_depth: usize,
) -> Result<Vec<(Value<'a>, Value<'a>)>, DecodeError> {
  let length = decoder
    .map()
    .map_err(|_| DecodeError::Malformed)?
    .ok_or(DecodeError::IndefiniteLength)?;
  let mut keys = HashSet::new();
  let mut entries = Vec::with_capacity(capacity_hint(decoder, length));
  for _ in 0..length {
    let key = walk_value(decoder, current_depth, max_depth)?;
    if !keys.insert(key_of(&key)) {
      return Err(DecodeError::DuplicateKey);
    }

    let value = walk_value(decoder, current_depth, max_depth)?;
    entries.push((key, value));
  }

  Ok(entries)
}

fn key_of<'a>(key: &Value<'a>) -> Key<'a> {
  match *key {
    Value::Unsigned(n) => Key::Unsigned(n),
    Value::Negative(n) => Key::Negative(n),
    Value::Text(text) => Key::Text(text),
    Value::Bytes(bytes) => Key::Bytes(bytes),
    _ => {
      let mut encoded = Vec::new();
      write_in_order(key, &mut Out(&mut encoded));
      Key::Encoded(encoded)
    }
  }
}

/// Writes `value` as the `cbor` codec of data sections writes an item (§12.3): the shortest
/// forms, and the entries of each map in the order held.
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

fn walk_value<'a>(decoder: &mut Decoder<'a>, current_depth: usize, max_depth: usize) -> Result<Value<'a>, DecodeError> {
  match check_type(decoder)? {
    Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Int => {
      let integer = i128::from(decoder.int().map_err(|_| DecodeError::Malformed)?);
      match u64::try_from(integer) {
        Ok(n) => Ok(Value::Unsigned(n)),
        Err(_) => u64::try_from(-1 - integer)
          .map(Value::Negative)
          .map_err(|_| DecodeError::Malformed),
      }
    }
    Type::Bytes => decoder.bytes().map(Value::Bytes).map_err(|_| DecodeError::Malformed),
    Type::String => decoder.str().map(Value::Text).map_err(|_| DecodeError::Malformed),
    Type::Array => walk_array(decoder, next_depth(current_depth, max_depth)?, max_depth),
    Type::Map => walk_map(decoder, next_depth(current_depth, max_depth)?, max_depth).map(Value::Map),
    Type::Bool => decoder.bool().map(Value::Bool).map_err(|_| DecodeError::Malformed),
    Type::Null => decoder.null().map(|()| Value::Null).map_err(|_| DecodeError::Malformed),
    Type::Undefined => decoder
      .undefined()
      .map(|()| Value::Undefined)
      .map_err(|_| DecodeError::Malformed),
    Type::Simple => decoder.simple().map(Value::Simple).map_err(|_| DecodeError::Malformed),
    Type::F16 => decoder
      .f16()
      .map(|f| Value::Float(f64::from(f)))
      .map_err(|_| DecodeError::Malformed),
    Type::F32 => decoder
      .f32()
      .map(|f| Value::Float(f64::from(f)))
      .map_err(|_| DecodeError::Malformed),
    Type::F64 => decoder.f64().map(Value::Float).map_err(|_| DecodeError::Malformed),
    _ => Err(DecodeError::Malformed),
  }
}

fn walk_array<'a>(decoder: &mut Decoder<'a>, current_depth: usize, max_depth: usize) -> Result<Value<'a>, DecodeError> {
  let length = decoder
    .array()
    .map_err(|_| DecodeError::Malformed)?
    .ok_or(DecodeError::IndefiniteLength)?;
  let mut items = Vec::with_capacity(capacity_hint(decoder, length));
  for _ in 0..length {
    items.push(walk_value(decoder, current_depth, max_depth)?);
  }

  Ok(Value::Array(items))
}

fn capacity_hint(decoder: &Decoder, length: u64) -> usize {
  let remaining = decoder.input().len() - decoder.position();
  usize::try_from(length).map_or(remaining, |length| length.min(remaining))
}

fn check_type(decoder: &mut Decoder) -> Result<Type, DecodeError> {
  match decoder.datatype().map_err(|_| DecodeError::Malformed)? {
    Type::BytesIndef | Type::StringIndef | Type::ArrayIndef | Type::MapIndef => Err(DecodeError::IndefiniteLength),
    Type::Tag => Err(DecodeError::Tag),
    Type::Simple
      if matches!(
        decoder.input().get(decoder.position()..),
        Some([0xF8]) | Some([0xF8, 0x00..0x20, ..])
      ) =>
    {
      Err(DecodeError::Malformed)
    }
    Type::Break | Type::Unknown(_) => Err(DecodeError::Malformed),
    t => Ok(t),
  }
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
        [header_with_depth(depth), header_with_depth_under_unknown_key(depth)]
          .map(|content| matches!(decode(&content, &limits), Ok(Some(_))))
      })
      .unwrap()
      .join()
      .unwrap();
    assert_eq!(decoded, [true, true]);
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
  fn rejects_reserved_additional_info() {
    let content = header_with_unknown_key_value(&[0x1c]);
    let result = decode(&content, &HeaderLimits::default());
    assert_matches!(result, Err(DecodeError::Malformed));
  }
}
