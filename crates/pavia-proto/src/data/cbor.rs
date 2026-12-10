//! The `cbor` codec of data sections (§12.3). [`decode`] reads any valid encoding, indefinite
//! lengths included, counting the arrays and maps and, apart, the tags along each path from the
//! root against `max_depth`, counting the bytes the values take, the capacity of each array and
//! map included, against `max_decoded` before it allocates for each, refusing a declared length
//! the remaining bytes cannot hold before it allocates, and refusing a map with a key twice;
//! [`encode`] writes the shortest forms through the header layer's [`Sink`], after [`check`] has
//! refused the reserved simple values and maps with a key twice.
//!
//! Both walk each item once, generic over an [`Absorb`]er, as the header decoder does: [`Skip`]
//! outside map keys, and inside a key that is not an integer, text or a byte string the
//! [`KeyHasher`] of that key, from a function of its own that the map hands the rest of itself to.

use std::collections::hash_map::RandomState;

use bytes::BufMut;
use minicbor::Decoder;
use minicbor::data::Type;

use super::{DecodeError, ENTRY_COST, EncodeError, VALUE_COST, Value, growth, key_records};
use crate::wire::header::{
  Absorb, Key, KeyHasher, NEGATIVE, Out, PAIRWISE_KEYS, SIMPLE, Sink, Skip, TAG, Token, plain_key_type, repeats_a_key,
};

const BREAK: u8 = 0xff;
const DIGEST_COST: usize = std::mem::size_of::<u64>();
const KEYED_ENTRY_COST: usize = ENTRY_COST + DIGEST_COST;

pub(super) fn decode(data: &[u8], max_depth: usize, max_decoded: usize) -> Result<Value, DecodeError> {
  let mut decoder = Decoder::new(data);
  let mut budget = Budget {
    max_depth,
    remaining: max_decoded,
  };
  let value = item(&mut decoder, Path::default(), &mut budget, &mut Skip)?;
  if decoder.position() < data.len() {
    return Err(DecodeError::TrailingBytes);
  }
  Ok(value)
}

pub(super) fn encode(value: &Value, max_depth: usize, out: &mut impl BufMut) -> Result<(), EncodeError> {
  check(value, max_depth, 0)?;
  write(value, &mut Out(out));
  Ok(())
}

/// What a decode may still spend: the depth limit and the bytes the values it holds may take,
/// the protocol's [`VALUE_COST`] for each value and the bytes of its text or byte string (§12.3,
/// §14), and the capacity each array and map reserves, charged as a whole when it is reserved: a
/// definite length once, from its header; an indefinite one in the steps of [`growth`], each before
/// the reservation it pays for, together with the block it replaces, which is held until the
/// contents have moved, so the charge covers the old and the new block for that long. An element or
/// entry that lands in a reserved slot is paid for by that slot (see [`take_slot`]), so an array is
/// charged `max(elements, capacity)` slots. Each charge is made before the allocation it pays for,
/// so a refusal leaves nothing allocated past the limit.
struct Budget {
  max_depth: usize,
  remaining: usize,
}

impl Budget {
  fn charge(&mut self, bytes: usize) -> Result<(), DecodeError> {
    self.remaining = self.remaining.checked_sub(bytes).ok_or(DecodeError::OverBudget)?;
    Ok(())
  }

  fn release(&mut self, bytes: usize) {
    self.remaining = self.remaining.saturating_add(bytes);
  }
}

/// Makes room in `items` for the element about to be read and pays for it. A full vector grows by
/// [`growth`] slots of `size` bytes each, charged before they are reserved together with the
/// capacity it has now, which stays held while its contents move, and given back after; the element then
/// takes a slot that is already paid for, so the charge for the element's own value, made when it is
/// read, is given back here first. A definite length reserves all its slots at the header, so it
/// never grows; an indefinite one starts empty.
fn take_slot<T>(items: &mut Vec<T>, budget: &mut Budget, size: usize) -> Result<(), DecodeError> {
  if items.len() == items.capacity() {
    let old = items.capacity().saturating_mul(size);
    let more = growth(items.capacity());
    budget.charge(more.saturating_mul(size).saturating_add(old))?;
    items.reserve_exact(more);
    budget.release(old);
  }
  budget.release(size);
  Ok(())
}

/// [`take_slot`] for the entries of a map and the digest of each, which grow together.
fn take_entry(entries: &mut Vec<(Value, Value)>, digests: &mut Vec<u64>, budget: &mut Budget) -> Result<(), DecodeError> {
  if entries.len() == entries.capacity() {
    let old = entries
      .capacity()
      .saturating_mul(ENTRY_COST)
      .saturating_add(digests.capacity().saturating_mul(DIGEST_COST));
    let more = growth(entries.capacity());
    budget.charge(more.saturating_mul(KEYED_ENTRY_COST).saturating_add(old))?;
    entries.reserve_exact(more);
    digests.reserve_exact(entries.capacity() - digests.len());
    budget.release(old);
  }
  budget.release(ENTRY_COST);
  Ok(())
}

/// Whether `entries` repeat a key, as [`repeats_a_plain_key`] decides it, or as
/// [`repeats_a_key_of`] does with `digests`. A map past [`PAIRWISE_KEYS`] sorts a record for each
/// key while it checks; [`key_records`] are charged for that long.
fn repeats_a_key_charged(
  entries: &[(Value, Value)],
  digests: Option<&[u64]>,
  budget: &mut Budget,
) -> Result<bool, DecodeError> {
  let records = key_records(entries.len());
  budget.charge(records)?;
  let repeats = match digests {
    Some(digests) => repeats_a_key_of(entries, digests),
    None => repeats_a_plain_key(entries),
  };
  budget.release(records);
  Ok(repeats)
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
fn item<A: Absorb>(
  decoder: &mut Decoder<'_>,
  parent: Path,
  budget: &mut Budget,
  absorber: &mut A,
) -> Result<Value, DecodeError> {
  let kind = decoder.datatype().map_err(|_| DecodeError::Malformed)?;
  item_of(decoder, kind, parent, budget, absorber)
}

/// The item next in `decoder`, whose type `kind` was read, fed into `absorber`.
fn item_of<A: Absorb>(
  decoder: &mut Decoder<'_>,
  kind: Type,
  parent: Path,
  budget: &mut Budget,
  absorber: &mut A,
) -> Result<Value, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  if kind != Type::Tag {
    budget.charge(VALUE_COST)?;
  }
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
    | Type::StringIndef => plain(decoder, kind, budget, absorber),
    Type::F16 => absorbed(absorber, Value::Float(f64::from(decoder.f16().map_err(malformed)?))),
    Type::F32 => absorbed(absorber, Value::Float(f64::from(decoder.f32().map_err(malformed)?))),
    Type::F64 => absorbed(absorber, Value::Float(decoder.f64().map_err(malformed)?)),
    Type::Bool => absorbed(absorber, Value::Bool(decoder.bool().map_err(malformed)?)),
    Type::Null => absorbed(absorber, decoder.null().map(|()| Value::Null).map_err(malformed)?),
    Type::Undefined => absorbed(absorber, decoder.undefined().map(|()| Value::Undefined).map_err(malformed)?),
    Type::Simple => absorbed(absorber, simple(decoder)?),
    Type::Array | Type::ArrayIndef => {
      let depth = nested(parent, budget.max_depth)?;
      let length = decoder.array().map_err(malformed)?;
      let capacity = reserved(decoder, length, 1, budget, VALUE_COST)?;
      let mut items = Vec::with_capacity(capacity);
      absorber.absorb(Token::Array);
      while more(decoder, length, items.len())? {
        take_slot(&mut items, budget, VALUE_COST)?;
        items.push(item(decoder, depth, budget, absorber)?);
      }
      absorber.absorb(Token::End(items.len()));
      Ok(Value::Array(items))
    }
    Type::Map | Type::MapIndef if absorber.key_state().is_some() => map_in_key(decoder, parent, budget, absorber),
    Type::Map | Type::MapIndef => map(decoder, parent, budget),
    Type::Tag => tagged(decoder, parent, budget, absorber),
    Type::Break | Type::Unknown(_) => Err(DecodeError::Malformed),
  }
}

/// The integer, text or byte string next in `decoder`, whose type `kind` [`plain_key_type`] admits,
/// fed into `absorber`; a `kind` it does not admit is read as an integer, which refuses any other
/// item as malformed.
///
/// [`map`] reads its integer, text and byte-string keys here rather than through [`item_of`]; with
/// [`same_bytes`], that cut `data/decode/cbor` by 3.9% of its instructions per pass, measured as
/// [`map_in_key`] says.
/// Each arm hands [`absorbed`] a value of a known variant, so [`leaf`] folds away in each copy;
/// returning the value for one call to [`absorbed`] in [`item_of`] cost `data/decode/cbor_key_ladder`
/// 19% more.
fn plain<A: Absorb>(
  decoder: &mut Decoder<'_>,
  kind: Type,
  budget: &mut Budget,
  absorber: &mut A,
) -> Result<Value, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  match kind {
    Type::Bytes => {
      let bytes = decoder.bytes().map_err(malformed)?;
      budget.charge(bytes.len())?;
      absorbed(absorber, Value::Bytes(bytes.to_vec()))
    }
    Type::BytesIndef => {
      let mut scan = decoder.clone();
      let mut length = 0_usize;
      for chunk in scan.bytes_iter().map_err(malformed)? {
        let chunk = chunk.map_err(malformed)?;
        budget.charge(chunk.len())?;
        length += chunk.len();
      }
      let mut bytes = Vec::with_capacity(length);
      for chunk in decoder.bytes_iter().map_err(malformed)? {
        bytes.extend_from_slice(chunk.map_err(malformed)?);
      }
      absorbed(absorber, Value::Bytes(bytes))
    }
    Type::String => {
      let text = decoder.str().map_err(malformed)?;
      budget.charge(text.len())?;
      absorbed(absorber, Value::Text(text.to_owned()))
    }
    Type::StringIndef => {
      let mut scan = decoder.clone();
      let mut length = 0_usize;
      for chunk in scan.str_iter().map_err(malformed)? {
        let chunk = chunk.map_err(malformed)?;
        budget.charge(chunk.len())?;
        length += chunk.len();
      }
      let mut text = String::with_capacity(length);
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
fn map(decoder: &mut Decoder<'_>, parent: Path, budget: &mut Budget) -> Result<Value, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  let depth = nested(parent, budget.max_depth)?;
  let length = decoder.map().map_err(malformed)?;
  let capacity = reserved(decoder, length, 2, budget, ENTRY_COST)?;
  let mut entries = Vec::with_capacity(capacity);
  while more(decoder, length, entries.len())? {
    take_slot(&mut entries, budget, ENTRY_COST)?;
    let kind = decoder.datatype().map_err(malformed)?;
    let key = if plain_key_type(kind) {
      budget.charge(VALUE_COST)?;
      plain(decoder, kind, budget, &mut Skip)?
    } else if length != Some(1) {
      return map_with_composite_keys(decoder, kind, depth, budget, length, entries);
    } else {
      item_of(decoder, kind, depth, budget, &mut Skip)?
    };
    let value = item(decoder, depth, budget, &mut Skip)?;
    entries.push((key, value));
  }
  if repeats_a_key_charged(&entries, None, budget)? {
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
  budget: &mut Budget,
  absorber: &mut A,
) -> Result<Value, DecodeError> {
  let depth = nested(parent, budget.max_depth)?;
  let length = decoder.map().map_err(|_| DecodeError::Malformed)?;
  let capacity = reserved(decoder, length, 2, budget, KEYED_ENTRY_COST)?;
  let mut entries = Vec::with_capacity(capacity);
  let state = absorber
    .key_state()
    .cloned()
    .expect("item_of calls map_in_key only for an absorber with a key state");
  absorber.absorb(Token::Map);
  let mut digests = Vec::with_capacity(entries.capacity());
  while more(decoder, length, entries.len())? {
    take_entry(&mut entries, &mut digests, budget)?;
    let kind = decoder.datatype().map_err(|_| DecodeError::Malformed)?;
    let key = if plain_key_type(kind) {
      digests.push(0);
      item_of(decoder, kind, depth, budget, absorber)?
    } else {
      let mut hasher = KeyHasher::new(&state);
      let key = item_of(decoder, kind, depth, budget, &mut hasher)?;
      let digest = hasher.finish();
      absorber.absorb(Token::Key(digest));
      digests.push(digest);
      key
    };
    let value = item(decoder, depth, budget, absorber)?;
    entries.push((key, value));
  }
  if repeats_a_key_charged(&entries, Some(&digests), budget)? {
    return Err(DecodeError::DuplicateKey);
  }
  budget.release(digests.capacity() * DIGEST_COST);
  absorber.absorb(Token::End(entries.len()));
  Ok(Value::Map(entries))
}

/// The rest of a map outside map keys, from its first key that is not an integer, text or a byte
/// string, of type `kind`, after `entries`: each such key is hashed into a [`KeyHasher`] of its
/// own, and the others compare by value. The slot of the entry at `kind` is taken already, by the
/// caller; each later one is taken here, and the digests grow with the entries, charged with them.
#[cold]
#[inline(never)]
fn map_with_composite_keys(
  decoder: &mut Decoder<'_>,
  mut kind: Type,
  depth: Path,
  budget: &mut Budget,
  length: Option<u64>,
  mut entries: Vec<(Value, Value)>,
) -> Result<Value, DecodeError> {
  let state = RandomState::new();
  budget.charge(entries.capacity().saturating_mul(DIGEST_COST))?;
  let mut digests = Vec::with_capacity(entries.capacity());
  digests.resize(entries.len(), 0);
  loop {
    let key = if plain_key_type(kind) {
      digests.push(0);
      item_of(decoder, kind, depth, budget, &mut Skip)?
    } else {
      let mut hasher = KeyHasher::new(&state);
      let key = item_of(decoder, kind, depth, budget, &mut hasher)?;
      digests.push(hasher.finish());
      key
    };
    let value = item(decoder, depth, budget, &mut Skip)?;
    entries.push((key, value));
    if !more(decoder, length, entries.len())? {
      break;
    }
    take_entry(&mut entries, &mut digests, budget)?;
    kind = decoder.datatype().map_err(|_| DecodeError::Malformed)?;
  }
  if repeats_a_key_charged(&entries, Some(&digests), budget)? {
    return Err(DecodeError::DuplicateKey);
  }
  budget.release(digests.capacity() * DIGEST_COST);
  Ok(Value::Map(entries))
}

/// The run of tags next in `decoder` around the item after them, fed into `absorber`. The run is
/// read in a loop, so it takes no stack frame per tag; each tag counts against `max_depth` along
/// the path, with the tags above it.
fn tagged<A: Absorb>(
  decoder: &mut Decoder<'_>,
  parent: Path,
  budget: &mut Budget,
  absorber: &mut A,
) -> Result<Value, DecodeError> {
  let malformed = |_| DecodeError::Malformed;
  let mut path = parent;
  let mut run = Vec::new();
  while decoder.datatype().map_err(malformed)? == Type::Tag {
    if path.tags == budget.max_depth {
      return Err(DecodeError::TooDeep);
    }
    path.tags += 1;
    budget.charge(VALUE_COST)?;
    let tag = decoder.tag().map_err(malformed)?.as_u64();
    absorber.absorb(Token::Tag(tag));
    run.push(tag);
  }
  let content = item(decoder, path, budget, absorber)?;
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

/// The number of slots a definite `length` of items of at least `bytes_per_item` bytes each
/// reserves, charged now at `slot` bytes each, before they are allocated; 0 for an indefinite one,
/// which [`take_slot`] grows as it reads. A length the bytes left cannot hold is malformed.
fn reserved(
  decoder: &Decoder<'_>,
  length: Option<u64>,
  bytes_per_item: u64,
  budget: &mut Budget,
  slot: usize,
) -> Result<usize, DecodeError> {
  let Some(length) = length else {
    return Ok(0);
  };
  let remaining = (decoder.input().len() - decoder.position()) as u64;
  if length > remaining / bytes_per_item {
    return Err(DecodeError::Malformed);
  }
  let slots = usize::try_from(length).unwrap_or(usize::MAX);
  budget.charge(slots.saturating_mul(slot))?;
  Ok(slots)
}

/// Refuses a reserved simple value, a map with a key twice, and a value past `max_depth` in arrays
/// and maps or in tags on a path, as [`decode`] counts them, with `value` inside `parent` arrays
/// and maps and no tag, in one walk that stops at the first level past the limit.
pub(super) fn check(value: &Value, max_depth: usize, parent: usize) -> Result<(), EncodeError> {
  let path = Path { depth: parent, tags: 0 };
  check_at(value, path, max_depth, &mut Skip)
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
      check_map(entries, inner, max_depth, absorber)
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

/// [`check_at`] of the map `entries` whose items sit at `inner`: inside a map key, as
/// [`map_in_key`] reads it, each composite key hashed into a [`KeyHasher`] keyed by `absorber`'s
/// state; outside, as [`map`] reads it, the key of a map of one entry checked without hashing.
///
/// Unlike [`map_in_key`], the branch for map keys is not split out: encoders stop at depth 16
/// (§12.3), so the stack it would save is small. Measured with rustc 1.100.1 on x86_64 Linux
/// against the split, a release build counts 1.3% to 1.8% fewer instructions per pass on
/// `data/encode/cbor_key_{near_duplicates,repeated,ladder}` and the same on `data/encode/cbor`
/// and `data/encode/cbor_key_{chain,large}`. The smallest thread stack that encodes 16 maps nested
/// as keys alternating with 16 tags grew from 38 KiB to 41 KiB in a debug build, and 16 maps
/// alternating with 16 tags as values from 30 KiB to 41 KiB; a release build encodes both on the
/// smallest stack a thread can be given.
fn check_map<A: Absorb>(
  entries: &[(Value, Value)],
  inner: Path,
  max_depth: usize,
  absorber: &mut A,
) -> Result<(), EncodeError> {
  if let Some(state) = absorber.key_state().cloned() {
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
    return Ok(());
  }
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
pub(super) fn repeats_a_plain_key(entries: &[(Value, Value)]) -> bool {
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

/// `value` in `cbor` as [`encode`] writes it, but unchecked and at any depth.
pub(super) fn written(value: &Value) -> Vec<u8> {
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
