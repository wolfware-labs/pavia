//! The `cbor` codec of data sections (§12.3). [`decode`] reads any valid encoding, indefinite
//! lengths included, counting the arrays and maps and, apart, the tags along each path from the
//! root against `max_depth`, and refusing a declared length the remaining bytes cannot hold before
//! it allocates; [`encode`] writes the shortest forms
//! through the header layer's [`Sink`], after [`check`] has refused the reserved simple values.

use bytes::BufMut;
use minicbor::Decoder;
use minicbor::data::Type;

use super::{DecodeError, EncodeError, Value};
use crate::wire::header::{NEGATIVE, Out, SIMPLE, Sink, TAG};

const BREAK: u8 = 0xff;
const MAX_PREALLOCATED: u64 = 1024;

pub(super) fn decode(data: &[u8], max_depth: usize) -> Result<Value, DecodeError> {
  let mut decoder = Decoder::new(data);
  let value = item(&mut decoder, Path::default(), max_depth)?;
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

fn item(decoder: &mut Decoder<'_>, parent: Path, max_depth: usize) -> Result<Value, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  match decoder.datatype().map_err(malformed)? {
    Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Int => {
      let integer = i128::from(decoder.int().map_err(malformed)?);
      match u64::try_from(integer) {
        Ok(n) => Ok(Value::Unsigned(n)),
        Err(_) => u64::try_from(-1 - integer)
          .map(Value::Negative)
          .map_err(|_| DecodeError::Malformed),
      }
    }
    Type::F16 => Ok(Value::Float(f64::from(decoder.f16().map_err(malformed)?))),
    Type::F32 => Ok(Value::Float(f64::from(decoder.f32().map_err(malformed)?))),
    Type::F64 => Ok(Value::Float(decoder.f64().map_err(malformed)?)),
    Type::Bool => Ok(Value::Bool(decoder.bool().map_err(malformed)?)),
    Type::Null => decoder.null().map(|()| Value::Null).map_err(malformed),
    Type::Undefined => decoder.undefined().map(|()| Value::Undefined).map_err(malformed),
    Type::Simple => simple(decoder),
    Type::Bytes => Ok(Value::Bytes(decoder.bytes().map_err(malformed)?.to_vec())),
    Type::BytesIndef => {
      let mut bytes = Vec::new();
      for chunk in decoder.bytes_iter().map_err(malformed)? {
        bytes.extend_from_slice(chunk.map_err(malformed)?);
      }
      Ok(Value::Bytes(bytes))
    }
    Type::String => Ok(Value::Text(decoder.str().map_err(malformed)?.to_owned())),
    Type::StringIndef => {
      let mut text = String::new();
      for chunk in decoder.str_iter().map_err(malformed)? {
        text.push_str(chunk.map_err(malformed)?);
      }
      Ok(Value::Text(text))
    }
    Type::Array | Type::ArrayIndef => {
      let depth = nested(parent, max_depth)?;
      let length = decoder.array().map_err(malformed)?;
      let mut items = Vec::with_capacity(capacity_for(decoder, length, 1)?);
      while more(decoder, length, items.len())? {
        items.push(item(decoder, depth, max_depth)?);
      }
      Ok(Value::Array(items))
    }
    Type::Map | Type::MapIndef => {
      let depth = nested(parent, max_depth)?;
      let length = decoder.map().map_err(malformed)?;
      let mut entries = Vec::with_capacity(capacity_for(decoder, length, 2)?);
      while more(decoder, length, entries.len())? {
        let key = item(decoder, depth, max_depth)?;
        let value = item(decoder, depth, max_depth)?;
        entries.push((key, value));
      }
      Ok(Value::Map(entries))
    }
    Type::Tag => tagged(decoder, parent, max_depth),
    Type::Break | Type::Unknown(_) => Err(DecodeError::Malformed),
  }
}

/// The run of tags next in `decoder` around the item after them. The run is read in a loop, so
/// it takes no stack frame per tag; each tag counts against `max_depth` along the path, with the
/// tags above it.
fn tagged(decoder: &mut Decoder<'_>, parent: Path, max_depth: usize) -> Result<Value, DecodeError> {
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
  let content = item(decoder, path, max_depth)?;
  Ok(
    run
      .into_iter()
      .rev()
      .fold(content, |content, tag| Value::Tag(tag, Box::new(content))),
  )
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

/// Refuses a reserved simple value, and a value past `max_depth` in arrays and maps or in tags on a
/// path, as [`decode`] counts them, in one walk that stops at the first level past the limit.
pub(super) fn check(value: &Value, max_depth: usize) -> Result<(), EncodeError> {
  check_at(value, Path::default(), max_depth)
}

fn check_at(value: &Value, path: Path, max_depth: usize) -> Result<(), EncodeError> {
  let too_deep = |_| EncodeError::TooDeep;
  match value {
    Value::Simple(20..=31) => Err(EncodeError::ReservedSimpleValue),
    Value::Array(items) => {
      let inner = nested(path, max_depth).map_err(too_deep)?;
      items.iter().try_for_each(|item| check_at(item, inner, max_depth))
    }
    Value::Map(entries) => {
      let inner = nested(path, max_depth).map_err(too_deep)?;
      entries.iter().try_for_each(|(key, value)| {
        check_at(key, inner, max_depth)?;
        check_at(value, inner, max_depth)
      })
    }
    Value::Tag(_, item) if path.tags < max_depth => check_at(
      item,
      Path {
        tags: path.tags + 1,
        ..path
      },
      max_depth,
    ),
    Value::Tag(..) => Err(EncodeError::TooDeep),
    _ => Ok(()),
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
