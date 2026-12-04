//! The `cbor` codec of data sections (§12.3). [`decode`] reads any valid encoding, indefinite
//! lengths included, counting the arrays and maps and, apart, the tags along each path from the
//! root against `max_depth`, refusing a declared length the remaining bytes cannot hold before
//! it allocates, and refusing a map with a key twice; [`encode`] writes the shortest forms
//! through the header layer's [`Sink`], after [`check`] has refused the reserved simple values and
//! maps with a key twice.
//!
//! Both walk each item once, generic over an [`Absorb`]er, as the header decoder does: [`Skip`]
//! outside map keys, and inside a key that is not an integer, text or a byte string the
//! [`KeyHasher`] of that key, from a function of its own that the map hands the rest of itself to.

use std::collections::hash_map::RandomState;

use bytes::BufMut;
use minicbor::Decoder;
use minicbor::data::Type;

use super::{DecodeError, EncodeError, Value};
use crate::wire::header::{
  Absorb, Key, KeyHasher, NEGATIVE, Out, PAIRWISE_KEYS, SIMPLE, Sink, Skip, TAG, Token, plain_key_type, repeats_a_key,
};

const BREAK: u8 = 0xff;
const MAX_PREALLOCATED: u64 = 1024;

pub(super) fn decode(data: &[u8], max_depth: usize) -> Result<Value, DecodeError> {
  let mut decoder = Decoder::new(data);
  let value = item(&mut decoder, Path::default(), max_depth, &mut Skip)?;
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

/// The item next in `decoder`, fed into `absorber`.
fn item<A: Absorb>(decoder: &mut Decoder<'_>, parent: Path, max_depth: usize, absorber: &mut A) -> Result<Value, DecodeError> {
  let kind = decoder.datatype().map_err(|_| DecodeError::Malformed)?;
  item_of(decoder, kind, parent, max_depth, absorber)
}

/// The item next in `decoder`, whose type `kind` was read, fed into `absorber`.
fn item_of<A: Absorb>(
  decoder: &mut Decoder<'_>,
  kind: Type,
  parent: Path,
  max_depth: usize,
  absorber: &mut A,
) -> Result<Value, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  match kind {
    Type::U8
    | Type::U16
    | Type::U32
    | Type::U64
    | Type::I8
    | Type::I16
    | Type::I32
    | Type::I64
    | Type::Int
    | Type::Bytes
    | Type::BytesIndef
    | Type::String
    | Type::StringIndef => plain(decoder, kind, absorber),
    Type::F16 => absorbed(absorber, Value::Float(f64::from(decoder.f16().map_err(malformed)?))),
    Type::F32 => absorbed(absorber, Value::Float(f64::from(decoder.f32().map_err(malformed)?))),
    Type::F64 => absorbed(absorber, Value::Float(decoder.f64().map_err(malformed)?)),
    Type::Bool => absorbed(absorber, Value::Bool(decoder.bool().map_err(malformed)?)),
    Type::Null => absorbed(absorber, decoder.null().map(|()| Value::Null).map_err(malformed)?),
    Type::Undefined => absorbed(absorber, decoder.undefined().map(|()| Value::Undefined).map_err(malformed)?),
    Type::Simple => absorbed(absorber, simple(decoder)?),
    Type::Array | Type::ArrayIndef => {
      let depth = nested(parent, max_depth)?;
      let length = decoder.array().map_err(malformed)?;
      let mut items = Vec::with_capacity(capacity_for(decoder, length, 1)?);
      absorber.absorb(Token::Array);
      while more(decoder, length, items.len())? {
        items.push(item(decoder, depth, max_depth, absorber)?);
      }
      absorber.absorb(Token::End(items.len()));
      Ok(Value::Array(items))
    }
    Type::Map | Type::MapIndef if absorber.key_state().is_some() => map_in_key(decoder, parent, max_depth, absorber),
    Type::Map | Type::MapIndef => map(decoder, parent, max_depth),
    Type::Tag => tagged(decoder, parent, max_depth, absorber),
    Type::Break | Type::Unknown(_) => Err(DecodeError::Malformed),
  }
}

/// The integer, text or byte string next in `decoder`, whose type `kind` [`plain_key_type`] admits,
/// fed into `absorber`; a `kind` it does not admit is read as an integer, which refuses any other
/// item as malformed.
///
/// [`map`] reads its integer, text and byte-string keys here rather than through [`item_of`]; with
/// [`same_bytes`], that cut `data/decode/cbor` by 4.2% of its instructions per pass, measured as
/// [`map_in_key`] says.
/// Each arm hands [`absorbed`] a value of a known variant, so [`leaf`] folds away in each copy;
/// returning the value for one call to [`absorbed`] in [`item_of`] cost `data/decode/cbor_key_ladder`
/// 19% more.
fn plain<A: Absorb>(decoder: &mut Decoder<'_>, kind: Type, absorber: &mut A) -> Result<Value, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  match kind {
    Type::Bytes => absorbed(absorber, Value::Bytes(decoder.bytes().map_err(malformed)?.to_vec())),
    Type::BytesIndef => {
      let mut bytes = Vec::new();
      for chunk in decoder.bytes_iter().map_err(malformed)? {
        bytes.extend_from_slice(chunk.map_err(malformed)?);
      }
      absorbed(absorber, Value::Bytes(bytes))
    }
    Type::String => absorbed(absorber, Value::Text(decoder.str().map_err(malformed)?.to_owned())),
    Type::StringIndef => {
      let mut text = String::new();
      for chunk in decoder.str_iter().map_err(malformed)? {
        text.push_str(chunk.map_err(malformed)?);
      }
      absorbed(absorber, Value::Text(text))
    }
    _ => {
      let integer = i128::from(decoder.int().map_err(malformed)?);
      match u64::try_from(integer) {
        Ok(n) => absorbed(absorber, Value::Unsigned(n)),
        Err(_) => absorbed(
          absorber,
          Value::Negative(u64::try_from(-1 - integer).map_err(|_| DecodeError::Malformed)?),
        ),
      }
    }
  }
}

/// `value`, an item with no children, after `absorber` took it.
///
/// It and [`leaf`] are forced inline only when debug assertions are off. In a release build,
/// leaving either to the inliner cost `data/decode/cbor` 2.5% more instructions; in a debug build,
/// forcing them put the temporaries of each of the copies in [`item_of`] into its frame, which a
/// deep value repeats at each level. A build that optimizes with debug assertions on, as
/// `cargo fuzz` does by default, leaves them to the inliner too.
#[cfg_attr(debug_assertions, inline)]
#[cfg_attr(not(debug_assertions), inline(always))]
fn absorbed<A: Absorb>(absorber: &mut A, value: Value) -> Result<Value, DecodeError> {
  absorber.absorb(leaf(&value));
  Ok(value)
}

/// The map next in `decoder`, outside map keys. It reads integer, text and byte-string keys and
/// compares them by value, until a key of another kind hands the rest of the map to
/// [`map_with_composite_keys`]. A map of a definite length of one entry cannot repeat a key and
/// no stream reads its key's digest, so its key, of any kind, is read without hashing.
fn map(decoder: &mut Decoder<'_>, parent: Path, max_depth: usize) -> Result<Value, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  let depth = nested(parent, max_depth)?;
  let length = decoder.map().map_err(malformed)?;
  let mut entries = Vec::with_capacity(capacity_for(decoder, length, 2)?);
  while more(decoder, length, entries.len())? {
    let kind = decoder.datatype().map_err(malformed)?;
    let key = if plain_key_type(kind) {
      plain(decoder, kind, &mut Skip)?
    } else if length != Some(1) {
      return map_with_composite_keys(decoder, kind, depth, max_depth, length, entries);
    } else {
      item_of(decoder, kind, depth, max_depth, &mut Skip)?
    };
    let value = item(decoder, depth, max_depth, &mut Skip)?;
    entries.push((key, value));
  }
  if repeats_a_plain_key(&entries) {
    return Err(DecodeError::DuplicateKey);
  }
  Ok(Value::Map(entries))
}

/// The map next in `decoder`, inside a map key, fed into `absorber`: integer, text and
/// byte-string keys as they are, and each other key hashed into a [`KeyHasher`] of its own, keyed
/// by the state `absorber` holds, whose digest `absorber` takes in place of the key.
///
/// [`item_of`] calls it in place of [`map`], and it is never inlined, so the hasher and the
/// digests take no room in the frame of each item around it, the frames a deep value repeats at
/// each level. Measured with rustc 1.100.1 on x86_64 Linux, the smallest thread stack that decodes
/// the deepest shapes at the depth ceiling, 127 maps alternating with 127 tags, as values or nested
/// as keys, was 1969 KiB in a debug build and 227 KiB in a release build with this branch inside
/// [`map`], and 1841 KiB and 147 KiB with it apart. With [`absorbed`] and [`leaf`] no longer forced
/// inline in debug builds, the debug figure is 1179 KiB. The split costs instructions: with the
/// same compiler, a release build with this branch apart counted 1.1% to 3.3% more per pass than
/// with it inside [`map`] on `data/decode/cbor_key_{near_duplicates,repeated,ladder,ladder_127}`,
/// the median of three counts each, and 0.3% more on `data/decode/cbor`, whose maps hold no
/// composite key. The figures move with the compiler; the test
/// `decodes_data_nested_to_the_depth_ceiling_on_a_two_mib_stack` holds these shapes to a 2 MiB
/// stack in a debug build.
#[inline(never)]
fn map_in_key<A: Absorb>(
  decoder: &mut Decoder<'_>,
  parent: Path,
  max_depth: usize,
  absorber: &mut A,
) -> Result<Value, DecodeError> {
  let depth = nested(parent, max_depth)?;
  let length = decoder.map().map_err(|_| DecodeError::Malformed)?;
  let mut entries = Vec::with_capacity(capacity_for(decoder, length, 2)?);
  let state = absorber
    .key_state()
    .cloned()
    .expect("item_of calls map_in_key only for an absorber with a key state");
  absorber.absorb(Token::Map);
  let mut digests = Vec::with_capacity(entries.capacity());
  while more(decoder, length, entries.len())? {
    let kind = decoder.datatype().map_err(|_| DecodeError::Malformed)?;
    let key = if plain_key_type(kind) {
      digests.push(0);
      item_of(decoder, kind, depth, max_depth, absorber)?
    } else {
      let mut hasher = KeyHasher::new(&state);
      let key = item_of(decoder, kind, depth, max_depth, &mut hasher)?;
      let digest = hasher.finish();
      absorber.absorb(Token::Key(digest));
      digests.push(digest);
      key
    };
    let value = item(decoder, depth, max_depth, absorber)?;
    entries.push((key, value));
  }
  if repeats_a_key_of(&entries, &digests) {
    return Err(DecodeError::DuplicateKey);
  }
  absorber.absorb(Token::End(entries.len()));
  Ok(Value::Map(entries))
}

/// The rest of a map outside map keys, from its first key that is not an integer, text or a byte
/// string, of type `kind`, after `entries`: each such key is hashed into a [`KeyHasher`] of its
/// own, and the others compare by value.
#[cold]
#[inline(never)]
fn map_with_composite_keys(
  decoder: &mut Decoder<'_>,
  mut kind: Type,
  depth: Path,
  max_depth: usize,
  length: Option<u64>,
  mut entries: Vec<(Value, Value)>,
) -> Result<Value, DecodeError> {
  let state = RandomState::new();
  let mut digests = vec![0; entries.len()];
  loop {
    let key = if plain_key_type(kind) {
      digests.push(0);
      item_of(decoder, kind, depth, max_depth, &mut Skip)?
    } else {
      let mut hasher = KeyHasher::new(&state);
      let key = item_of(decoder, kind, depth, max_depth, &mut hasher)?;
      digests.push(hasher.finish());
      key
    };
    let value = item(decoder, depth, max_depth, &mut Skip)?;
    entries.push((key, value));
    if !more(decoder, length, entries.len())? {
      break;
    }
    kind = decoder.datatype().map_err(|_| DecodeError::Malformed)?;
  }
  if repeats_a_key_of(&entries, &digests) {
    return Err(DecodeError::DuplicateKey);
  }
  Ok(Value::Map(entries))
}

/// The run of tags next in `decoder` around the item after them, fed into `absorber`. The run is
/// read in a loop, so it takes no stack frame per tag; each tag counts against `max_depth` along
/// the path, with the tags above it.
fn tagged<A: Absorb>(
  decoder: &mut Decoder<'_>,
  parent: Path,
  max_depth: usize,
  absorber: &mut A,
) -> Result<Value, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  let mut path = parent;
  let mut run = Vec::new();
  while decoder.datatype().map_err(malformed)? == Type::Tag {
    if path.tags == max_depth {
      return Err(DecodeError::TooDeep);
    }
    path.tags += 1;
    let tag = decoder.tag().map_err(malformed)?.as_u64();
    absorber.absorb(Token::Tag(tag));
    run.push(tag);
  }
  let content = item(decoder, path, max_depth, absorber)?;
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

/// Refuses a reserved simple value, a map with a key twice, and a value past `max_depth` in arrays
/// and maps or in tags on a path, as [`decode`] counts them, in one walk that stops at the first
/// level past the limit.
pub(super) fn check(value: &Value, max_depth: usize) -> Result<(), EncodeError> {
  check_at(value, Path::default(), max_depth, &mut Skip)
}

/// [`check`] of `value` at `path`, fed into `absorber`.
fn check_at<A: Absorb>(value: &Value, path: Path, max_depth: usize, absorber: &mut A) -> Result<(), EncodeError> {
  let too_deep = |_| EncodeError::TooDeep;
  match value {
    Value::Simple(20..=31) => Err(EncodeError::ReservedSimpleValue),
    Value::Array(items) => {
      let inner = nested(path, max_depth).map_err(too_deep)?;
      absorber.absorb(Token::Array);
      items.iter().try_for_each(|item| check_at(item, inner, max_depth, absorber))?;
      absorber.absorb(Token::End(items.len()));
      Ok(())
    }
    Value::Map(entries) => {
      let inner = nested(path, max_depth).map_err(too_deep)?;
      if absorber.key_state().is_some() {
        check_map_in_key(entries, inner, max_depth, absorber)
      } else {
        check_map(entries, inner, max_depth)
      }
    }
    Value::Tag(tag, item) if path.tags < max_depth => {
      absorber.absorb(Token::Tag(*tag));
      let inner = Path {
        tags: path.tags + 1,
        ..path
      };
      check_at(item, inner, max_depth, absorber)
    }
    Value::Tag(..) => Err(EncodeError::TooDeep),
    leaf_value => {
      absorber.absorb(leaf(leaf_value));
      Ok(())
    }
  }
}

/// [`check_at`] of the map `entries` whose items sit at `inner`, outside map keys, as [`map`] reads
/// it: the key of a map of one entry is checked without hashing.
fn check_map(entries: &[(Value, Value)], inner: Path, max_depth: usize) -> Result<(), EncodeError> {
  for (index, (key, value)) in entries.iter().enumerate() {
    if !plain_key(key) {
      if entries.len() != 1 {
        return check_map_with_composite_keys(entries, index, inner, max_depth);
      }
      check_at(key, inner, max_depth, &mut Skip)?;
    }
    check_at(value, inner, max_depth, &mut Skip)?;
  }
  if repeats_a_plain_key(entries) {
    Err(EncodeError::DuplicateKey)
  } else {
    Ok(())
  }
}

/// [`check_at`] of the map `entries` whose items sit at `inner`, inside a map key, as
/// [`map_in_key`] reads it, and apart from [`check_map`] for the same reason: measured as there,
/// the smallest thread stack that encodes 127 maps nested as keys alternating with 127 tags was
/// 70 KiB in a release build and 283 KiB in a debug build with this branch inside [`check_map`],
/// and 69 KiB and 268 KiB with it apart; 248 KiB in a debug build once [`leaf`] is no longer forced
/// inline there. Counted as there, a release build spends 0.6% to 1.9% more instructions per pass
/// on `data/encode/cbor_key_{near_duplicates,repeated,ladder,ladder_127}` with this branch apart,
/// and 0.0% more on `data/encode/cbor`. The test
/// `refuses_to_encode_past_the_ceiling_and_leaks_the_hand_built_values_it_refuses` holds this
/// shape to a 2 MiB stack in a debug build.
#[inline(never)]
fn check_map_in_key<A: Absorb>(
  entries: &[(Value, Value)],
  inner: Path,
  max_depth: usize,
  absorber: &mut A,
) -> Result<(), EncodeError> {
  let state = absorber
    .key_state()
    .cloned()
    .expect("check_at calls check_map_in_key only for an absorber with a key state");
  absorber.absorb(Token::Map);
  let mut digests = Vec::with_capacity(entries.len());
  for (key, value) in entries {
    if plain_key(key) {
      check_at(key, inner, max_depth, absorber)?;
      digests.push(0);
    } else {
      let mut hasher = KeyHasher::new(&state);
      check_at(key, inner, max_depth, &mut hasher)?;
      let digest = hasher.finish();
      absorber.absorb(Token::Key(digest));
      digests.push(digest);
    }
    check_at(value, inner, max_depth, absorber)?;
  }
  if repeats_a_key_of(entries, &digests) {
    return Err(EncodeError::DuplicateKey);
  }
  absorber.absorb(Token::End(entries.len()));
  Ok(())
}

/// The rest of [`check_map`] from entry `from`, its first key that is not an integer, text or a
/// byte string, as [`map_with_composite_keys`] reads it.
#[cold]
#[inline(never)]
fn check_map_with_composite_keys(
  entries: &[(Value, Value)],
  from: usize,
  inner: Path,
  max_depth: usize,
) -> Result<(), EncodeError> {
  let state = RandomState::new();
  let mut digests = vec![0; entries.len()];
  for (index, (key, value)) in entries.iter().enumerate().skip(from) {
    if !plain_key(key) {
      let mut hasher = KeyHasher::new(&state);
      check_at(key, inner, max_depth, &mut hasher)?;
      digests[index] = hasher.finish();
    }
    check_at(value, inner, max_depth, &mut Skip)?;
  }
  if repeats_a_key_of(entries, &digests) {
    Err(EncodeError::DuplicateKey)
  } else {
    Ok(())
  }
}

/// Whether `key` is an integer, text or a byte string, a key compared by value.
fn plain_key(key: &Value) -> bool {
  matches!(
    key,
    Value::Unsigned(_) | Value::Negative(_) | Value::Text(_) | Value::Bytes(_)
  )
}

/// Whether two keys of `entries`, all integers, text or byte strings, are one key. A map of up to
/// [`PAIRWISE_KEYS`] keys compares each pair by value in place, as [`repeats_a_key`] does, without
/// building a [`Key`] for each comparison, which cost `data/decode/cbor` 1.87% more instructions;
/// a larger one goes through [`repeats_a_key_of`].
fn repeats_a_plain_key(entries: &[(Value, Value)]) -> bool {
  if entries.len() > PAIRWISE_KEYS {
    return repeats_a_key_of(entries, &[]);
  }
  entries
    .iter()
    .enumerate()
    .any(|(index, (key, _))| entries[..index].iter().any(|(earlier, _)| same_plain_key(earlier, key)))
}

fn same_plain_key(a: &Value, b: &Value) -> bool {
  match (a, b) {
    (Value::Unsigned(x), Value::Unsigned(y)) | (Value::Negative(x), Value::Negative(y)) => x == y,
    (Value::Text(x), Value::Text(y)) => same_bytes(x.as_bytes(), y.as_bytes()),
    (Value::Bytes(x), Value::Bytes(y)) => same_bytes(x, y),
    _ => false,
  }
}

/// Whether `x` and `y` hold the same bytes. Keys of one length that differ in their first byte
/// are told apart without a call to `memcmp`, which cut `data/encode/cbor` by 1.7% of its
/// instructions per pass. The last test compares only the bytes after the first: `x == y` there
/// would decide the result alone, whatever the first-byte test said. Comparing the tail costs 1.3%
/// of the instructions of `data/encode/cbor` and 0.3% of `data/decode/cbor` against `x == y`, the
/// median of three counts each.
fn same_bytes(x: &[u8], y: &[u8]) -> bool {
  x.len() == y.len() && x.first() == y.first() && x.get(1..) == y.get(1..)
}

/// Whether two keys of `entries` are one key: integer, text and byte-string keys by value, the
/// others by `digests`, the digest of each such key by its index, and, when two digests match, by
/// the bytes [`write()`] gives both.
fn repeats_a_key_of(entries: &[(Value, Value)], digests: &[u64]) -> bool {
  let key = |index: usize| match &entries[index].0 {
    Value::Unsigned(n) => Key::Unsigned(*n),
    Value::Negative(n) => Key::Negative(*n),
    Value::Text(text) => Key::Text(text),
    Value::Bytes(bytes) => Key::Bytes(bytes),
    _ => Key::Digest(digests[index]),
  };
  repeats_a_key(entries.len(), key, |first, second| {
    written(&entries[first].0) == written(&entries[second].0)
  })
}

fn written(value: &Value) -> Vec<u8> {
  let mut out = Vec::new();
  write(value, &mut Out(&mut out));
  out
}

/// `value`, an item with no children, as a [`Token`], forced inline as [`absorbed`] is.
#[cfg_attr(debug_assertions, inline)]
#[cfg_attr(not(debug_assertions), inline(always))]
fn leaf(value: &Value) -> Token<'_> {
  match value {
    Value::Unsigned(n) => Token::Unsigned(*n),
    Value::Negative(n) => Token::Negative(*n),
    Value::Text(text) => Token::Text(text),
    Value::Bytes(bytes) => Token::Bytes(bytes),
    Value::Float(x) => Token::Float(*x),
    Value::Bool(b) => Token::Bool(*b),
    Value::Null => Token::Null,
    Value::Undefined => Token::Undefined,
    Value::Simple(n) => Token::Simple(*n),
    Value::Array(_) | Value::Map(_) | Value::Tag(..) => {
      unreachable!("an array, a map or a tag is walked, not taken as a leaf")
    }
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
