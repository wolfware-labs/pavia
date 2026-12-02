//! The `cbor` codec of data sections (§12.3). [`decode`] reads any valid encoding, indefinite
//! lengths included, counting the arrays and maps and, apart, the tags along each path from the
//! root against `max_depth`, refusing a declared length the remaining bytes cannot hold before
//! it allocates, and refusing a map with a key twice; [`encode`] writes the shortest forms
//! through the header layer's [`Sink`], after [`check`] has refused the reserved simple values and
//! maps with a key twice.

use bytes::BufMut;
use minicbor::Decoder;
use minicbor::data::Type;

use super::{DecodeError, EncodeError, Value};
use crate::wire::header::{
  Key, KeyId, KeyIds, Leaf, MapKeys, NEGATIVE, NodeKind, Out, Position, SIMPLE, Sink, TAG, repeats_a_key,
};

const BREAK: u8 = 0xff;
const MAX_PREALLOCATED: u64 = 1024;

pub(super) fn decode(data: &[u8], max_depth: usize) -> Result<Value, DecodeError> {
  let mut decoder = Decoder::new(data);
  let (value, _) = item(&mut decoder, Path::default(), max_depth, &mut None, Position::Value)?;
  if decoder.position() < data.len() {
    return Err(DecodeError::TrailingBytes);
  }
  Ok(value)
}

pub(super) fn encode(value: &Value, max_depth: usize, out: &mut impl BufMut) -> Result<(), EncodeError> {
  check(value, max_depth)?;
  write(value, &mut Out(out));
  Ok(())
}

/// Where an item sits: inside `depth` arrays and maps and `tags` tags, counted from the root.
/// Each is at most `max_depth`, so the decoder recurses at most `2 × max_depth` deep.
#[derive(Debug, Clone, Copy, Default)]
struct Path {
  depth: usize,
  tags: usize,
}

fn nested(parent: Path, max_depth: usize) -> Result<Path, DecodeError> {
  let depth = parent.depth + 1;
  if depth > max_depth {
    Err(DecodeError::TooDeep)
  } else {
    Ok(Path { depth, ..parent })
  }
}

/// The item next in `decoder`, and its id when it sits `at` a position that has one.
fn item(
  decoder: &mut Decoder<'_>,
  parent: Path,
  max_depth: usize,
  ids: &mut Option<KeyIds>,
  at: Position,
) -> Result<(Value, Option<KeyId>), DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  let value = match decoder.datatype().map_err(malformed)? {
    Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Int => {
      let integer = i128::from(decoder.int().map_err(malformed)?);
      match u64::try_from(integer) {
        Ok(n) => Value::Unsigned(n),
        Err(_) => Value::Negative(u64::try_from(-1 - integer).map_err(|_| DecodeError::Malformed)?),
      }
    }
    Type::F16 => Value::Float(f64::from(decoder.f16().map_err(malformed)?)),
    Type::F32 => Value::Float(f64::from(decoder.f32().map_err(malformed)?)),
    Type::F64 => Value::Float(decoder.f64().map_err(malformed)?),
    Type::Bool => Value::Bool(decoder.bool().map_err(malformed)?),
    Type::Null => decoder.null().map(|()| Value::Null).map_err(malformed)?,
    Type::Undefined => decoder.undefined().map(|()| Value::Undefined).map_err(malformed)?,
    Type::Simple => simple(decoder)?,
    Type::Bytes => Value::Bytes(decoder.bytes().map_err(malformed)?.to_vec()),
    Type::BytesIndef => {
      let mut bytes = Vec::new();
      for chunk in decoder.bytes_iter().map_err(malformed)? {
        bytes.extend_from_slice(chunk.map_err(malformed)?);
      }
      Value::Bytes(bytes)
    }
    Type::String => Value::Text(decoder.str().map_err(malformed)?.to_owned()),
    Type::StringIndef => {
      let mut text = String::new();
      for chunk in decoder.str_iter().map_err(malformed)? {
        text.push_str(chunk.map_err(malformed)?);
      }
      Value::Text(text)
    }
    Type::Array | Type::ArrayIndef => {
      let depth = nested(parent, max_depth)?;
      let length = decoder.array().map_err(malformed)?;
      let mut items = Vec::with_capacity(capacity_for(decoder, length, 1)?);
      let mut children = Vec::new();
      while more(decoder, length, items.len())? {
        let (item, id) = item(decoder, depth, max_depth, ids, at.of_children())?;
        children.extend(id);
        items.push(item);
      }
      let id = KeyIds::node_at(ids, at, NodeKind::Array, &children);
      return Ok((Value::Array(items), id));
    }
    Type::Map | Type::MapIndef => return map(decoder, parent, max_depth, ids, at),
    Type::Tag => return tagged(decoder, parent, max_depth, ids, at),
    Type::Break | Type::Unknown(_) => return Err(DecodeError::Malformed),
  };
  let id = leaf_of(&value).and_then(|leaf| KeyIds::leaf_at(ids, at, leaf));
  Ok((value, id))
}

fn map(
  decoder: &mut Decoder<'_>,
  parent: Path,
  max_depth: usize,
  ids: &mut Option<KeyIds>,
  at: Position,
) -> Result<(Value, Option<KeyId>), DecodeError> {
  let depth = nested(parent, max_depth)?;
  let length = decoder.map().map_err(|_| DecodeError::Malformed)?;
  let mut entries = Vec::with_capacity(capacity_for(decoder, length, 2)?);
  let mut keys = MapKeys::default();
  let mut children = Vec::new();
  while more(decoder, length, entries.len())? {
    let (key, key_id) = item(decoder, depth, max_depth, ids, at.of_keys())?;
    let (value, value_id) = item(decoder, depth, max_depth, ids, at.of_children())?;
    keys.push(entries.len(), key_id);
    if at != Position::Value {
      children.extend(key_id);
      children.extend(value_id);
    }
    entries.push((key, value));
  }
  if repeats_a_key(entries.len(), |index| key_of(&entries[index].0, keys.id(index))) {
    return Err(DecodeError::DuplicateKey);
  }
  let id = KeyIds::node_at(ids, at, NodeKind::Map, &children);
  Ok((Value::Map(entries), id))
}

/// The run of tags next in `decoder` around the item after them. The run is read in a loop, so
/// it takes no stack frame per tag; each tag counts against `max_depth` along the path, with the
/// tags above it.
fn tagged(
  decoder: &mut Decoder<'_>,
  parent: Path,
  max_depth: usize,
  ids: &mut Option<KeyIds>,
  at: Position,
) -> Result<(Value, Option<KeyId>), DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  let mut path = parent;
  let mut run = Vec::new();
  while decoder.datatype().map_err(malformed)? == Type::Tag {
    if path.tags == max_depth {
      return Err(DecodeError::TooDeep);
    }
    path.tags += 1;
    run.push(decoder.tag().map_err(malformed)?.as_u64());
  }
  let (mut value, mut id) = item(decoder, path, max_depth, ids, at.of_children())?;
  for tag in run.into_iter().rev() {
    value = Value::Tag(tag, Box::new(value));
    id = id.and_then(|item| KeyIds::node_at(ids, at, NodeKind::Tag(tag), &[item]));
  }
  Ok((value, id))
}

fn simple(decoder: &mut Decoder<'_>) -> Result<Value, DecodeError> {
  if matches!(
    decoder.input().get(decoder.position()..),
    Some([0xf8, 0x00..0x20, ..] | [0xf8])
  ) {
    return Err(DecodeError::Malformed);
  }
  decoder.simple().map(Value::Simple).map_err(|_| DecodeError::Malformed)
}

fn more(decoder: &mut Decoder<'_>, length: Option<u64>, read: usize) -> Result<bool, DecodeError> {
  match length {
    Some(length) => Ok((read as u64) < length),
    None => match decoder.input().get(decoder.position()) {
      Some(&BREAK) => {
        decoder.set_position(decoder.position() + 1);
        Ok(false)
      }
      Some(_) => Ok(true),
      None => Err(DecodeError::Malformed),
    },
  }
}

fn capacity_for(decoder: &Decoder<'_>, length: Option<u64>, bytes_per_item: u64) -> Result<usize, DecodeError> {
  let Some(length) = length else {
    return Ok(0);
  };
  let remaining = (decoder.input().len() - decoder.position()) as u64;
  if length > remaining / bytes_per_item {
    return Err(DecodeError::Malformed);
  }
  Ok(usize::try_from(length.min(MAX_PREALLOCATED)).unwrap_or(0))
}

/// Refuses a reserved simple value, a map with a key twice, and a value past `max_depth` in arrays
/// and maps or in tags on a path, as [`decode`] counts them, in one walk that stops at the first
/// level past the limit.
pub(super) fn check(value: &Value, max_depth: usize) -> Result<(), EncodeError> {
  check_at(value, Path::default(), max_depth, &mut None, Position::Value).map(|_| ())
}

/// [`check`] of `value` at `path`, and its id when it sits `at` a position that has one.
fn check_at(
  value: &Value,
  path: Path,
  max_depth: usize,
  ids: &mut Option<KeyIds>,
  at: Position,
) -> Result<Option<KeyId>, EncodeError> {
  let too_deep = |_| EncodeError::TooDeep;
  match value {
    Value::Simple(20..=31) => Err(EncodeError::ReservedSimpleValue),
    Value::Array(items) => {
      let inner = nested(path, max_depth).map_err(too_deep)?;
      let mut children = Vec::new();
      for item in items {
        children.extend(check_at(item, inner, max_depth, ids, at.of_children())?);
      }
      Ok(KeyIds::node_at(ids, at, NodeKind::Array, &children))
    }
    Value::Map(entries) => {
      let inner = nested(path, max_depth).map_err(too_deep)?;
      let mut keys = MapKeys::default();
      let mut children = Vec::new();
      for (index, (key, value)) in entries.iter().enumerate() {
        let key_id = check_at(key, inner, max_depth, ids, at.of_keys())?;
        let value_id = check_at(value, inner, max_depth, ids, at.of_children())?;
        keys.push(index, key_id);
        if at != Position::Value {
          children.extend(key_id);
          children.extend(value_id);
        }
      }
      if repeats_a_key(entries.len(), |index| key_of(&entries[index].0, keys.id(index))) {
        Err(EncodeError::DuplicateKey)
      } else {
        Ok(KeyIds::node_at(ids, at, NodeKind::Map, &children))
      }
    }
    Value::Tag(tag, item) if path.tags < max_depth => {
      let inner = Path {
        tags: path.tags + 1,
        ..path
      };
      let id = check_at(item, inner, max_depth, ids, at.of_children())?;
      Ok(id.and_then(|item| KeyIds::node_at(ids, at, NodeKind::Tag(*tag), &[item])))
    }
    Value::Tag(..) => Err(EncodeError::TooDeep),
    leaf => Ok(leaf_of(leaf).and_then(|leaf| KeyIds::leaf_at(ids, at, leaf))),
  }
}

/// `key` as [`repeats_a_key`] compares it: by its id when it has one, else by its value.
fn key_of(key: &Value, id: Option<KeyId>) -> Key<'_> {
  match id {
    Some(id) => Key::Id(id),
    None => leaf_of(key)
      .and_then(Leaf::plain)
      .expect("a map key without an id is an integer, text or a byte string"),
  }
}

/// `value` as a [`Leaf`], unless it is an array, a map or a tag.
fn leaf_of(value: &Value) -> Option<Leaf<'_>> {
  match value {
    Value::Null => Some(Leaf::Null),
    Value::Undefined => Some(Leaf::Undefined),
    Value::Bool(b) => Some(Leaf::Bool(*b)),
    Value::Unsigned(n) => Some(Leaf::Unsigned(*n)),
    Value::Negative(n) => Some(Leaf::Negative(*n)),
    Value::Float(x) => Some(Leaf::Float(*x)),
    Value::Text(text) => Some(Leaf::Text(text)),
    Value::Bytes(bytes) => Some(Leaf::Bytes(bytes)),
    Value::Simple(n) => Some(Leaf::Simple(*n)),
    Value::Array(_) | Value::Map(_) | Value::Tag(..) => None,
  }
}

fn write(value: &Value, sink: &mut impl Sink) {
  match value {
    Value::Null => sink.null(),
    Value::Undefined => sink.undefined(),
    Value::Bool(b) => sink.bool(*b),
    Value::Unsigned(n) => sink.uint(*n),
    Value::Negative(n) => sink.head(NEGATIVE, *n),
    Value::Float(x) => sink.float(*x),
    Value::Text(text) => sink.text(text),
    Value::Bytes(bytes) => sink.bytes(bytes),
    Value::Array(items) => {
      sink.array(items.len() as u64);
      for item in items {
        write(item, sink);
      }
    }
    Value::Map(entries) => {
      sink.map(entries.len() as u64);
      for (key, value) in entries {
        write(key, sink);
        write(value, sink);
      }
    }
    Value::Tag(tag, item) => {
      sink.head(TAG, *tag);
      write(item, sink);
    }
    Value::Simple(n) => sink.head(SIMPLE, u64::from(*n)),
  }
}
