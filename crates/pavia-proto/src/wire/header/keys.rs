//! Map keys as the decoders and the data encoder compare them to find one twice (§12.3, §5.4.1):
//! integers, text and byte strings by value, whatever width or chunks encode them, and any other
//! key by an id from [`KeyIds`], which two keys share exactly when a data section's `cbor` encoder
//! writes them alike. The header decoder and the data codecs above it both use this module.
//!
//! A reader gives ids bottom up, in the walk it already makes: each item in key position gets its
//! id from its own value or from the ids of its children, so a key is never walked twice, however
//! deep it sits in other keys.

use std::collections::HashMap;

#[cfg(test)]
pub(crate) mod encodings;

/// A map key as [`repeats_a_key`] compares it: an integer, text or a byte string by value, any
/// other key by its [`KeyId`]. A [`Key::Id`] never equals a key compared by value.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Key<'a> {
  Unsigned(u64),
  Negative(u64),
  Text(&'a str),
  Bytes(&'a [u8]),
  Id(KeyId),
}

/// The id [`KeyIds`] gives an item in key position.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub(crate) struct KeyId(u64);

impl KeyId {
  /// The `prev` and `child` of the record that starts a node with no children; never a real id.
  const NONE: Self = Self(u64::MAX);
}

/// An item with no children, as [`KeyIds::leaf`] takes it: every CBOR item but an array, a map
/// and a tag.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Leaf<'a> {
  Unsigned(u64),
  Negative(u64),
  Text(&'a str),
  Bytes(&'a [u8]),
  Float(f64),
  Bool(bool),
  Null,
  Undefined,
  Simple(u8),
}

impl<'a> Leaf<'a> {
  /// The leaf as a key compared by value, when it is an integer, text or a byte string.
  pub(crate) fn plain(self) -> Option<Key<'a>> {
    match self {
      Self::Unsigned(n) => Some(Key::Unsigned(n)),
      Self::Negative(n) => Some(Key::Negative(n)),
      Self::Text(text) => Some(Key::Text(text)),
      Self::Bytes(bytes) => Some(Key::Bytes(bytes)),
      Self::Float(_) | Self::Bool(_) | Self::Null | Self::Undefined | Self::Simple(_) => None,
    }
  }
}

/// An item with children, as [`KeyIds::node`] takes it, with the children in the order held: an
/// array's items; a map's keys and values, `k1, v1, k2, v2, ...`; a tag's one item.
#[derive(Debug, Clone, Copy)]
pub(crate) enum NodeKind {
  Array,
  Map,
  Tag(u64),
}

/// Where an item sits, which decides whether it gets an id.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum Position {
  /// Not inside a map key: no id.
  Value,
  /// A map key: an id, unless it is an integer, text or a byte string, which compare by value.
  Key,
  /// Inside a map key that gets an id: always an id, since the key's id is made from it.
  InKey,
}

impl Position {
  /// Where the keys of a map at `self` sit.
  pub(crate) fn of_keys(self) -> Self {
    match self {
      Self::Value => Self::Key,
      Self::Key | Self::InKey => Self::InKey,
    }
  }

  /// Where the items of an array, the values of a map and the item of a tag at `self` sit.
  pub(crate) fn of_children(self) -> Self {
    match self {
      Self::Value => Self::Value,
      Self::Key | Self::InKey => Self::InKey,
    }
  }
}

/// The ids of the items in key position of one decode or one encode check, which owns the table
/// and drops it at its end. Two items get one id exactly when a data section's `cbor` encoder
/// writes them alike: integers, text and byte strings by value, whatever encoding or chunks held
/// them; floats by value at any width, with every NaN one value and 0.0 and -0.0 apart; arrays,
/// maps and tags by their kind, length or tag number and the ids of their children in order; a
/// definite and an indefinite length alike. A leaf's id carries its kind, so `1.0` is not `1`.
///
/// Leaves are interned by value in one map per kind, text and byte strings owning a copy. A node
/// is interned as a chain of fixed-size records `(kind, length or tag number, prev, child)`, one
/// per child, each `prev` the id of the record before it, so a node costs one record per child and
/// its id is the last record's; a node with no children is the one record `(kind, 0, NONE, NONE)`.
/// Leaves and records take their ids from one counter.
///
/// Memory: a record is a 32-byte key and an 8-byte id in a std `HashMap`, 41 bytes with its control
/// byte, so about 47 bytes per child edge at the map's 7/8 load and 94 right after it grows; only
/// items in key position cost anything. The worst case of a 1 MiB data section, one array key of
/// 1,048,570 empty arrays, takes about 46.9 MiB (93.7 MiB right after growth) against a 32.0 MiB
/// decoded tree: linear, at 1.5 to 2.9 times the tree.
#[derive(Debug, Default)]
pub(crate) struct KeyIds {
  scalars: HashMap<Scalar, KeyId>,
  texts: HashMap<Box<str>, KeyId>,
  bytes: HashMap<Box<[u8]>, KeyId>,
  nodes: HashMap<Record, KeyId>,
  next: u64,
}

#[derive(Debug, Eq, PartialEq, Hash)]
enum Scalar {
  Unsigned(u64),
  Negative(u64),
  Float(u64),
  Bool(bool),
  Null,
  Undefined,
  Simple(u8),
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
enum RecordKind {
  Array,
  Map,
  Tag,
}

#[derive(Debug, Eq, PartialEq, Hash)]
struct Record {
  kind: RecordKind,
  arg: u64,
  prev: KeyId,
  child: KeyId,
}

#[cfg(test)]
thread_local! {
  /// How many items got an id, counted by [`KeyIds::leaf`] and [`KeyIds::node`].
  pub(crate) static KEY_ITEMS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn fresh(next: &mut u64) -> KeyId {
  let id = KeyId(*next);
  *next += 1;
  id
}

impl KeyIds {
  /// The id of `leaf` at `at`, from the table in `ids`, made at the first id: none outside map
  /// keys, nor for an integer, text or byte string that is a map key itself.
  pub(crate) fn leaf_at(ids: &mut Option<Self>, at: Position, leaf: Leaf<'_>) -> Option<KeyId> {
    match at {
      Position::Value => None,
      Position::Key if leaf.plain().is_some() => None,
      Position::Key | Position::InKey => Some(ids.get_or_insert_with(Self::default).leaf(leaf)),
    }
  }

  /// The id of the node `kind` with the ids `children` at `at`, from the table in `ids`, made at
  /// the first id: none outside map keys, where the children have no ids either.
  pub(crate) fn node_at(ids: &mut Option<Self>, at: Position, kind: NodeKind, children: &[KeyId]) -> Option<KeyId> {
    match at {
      Position::Value => None,
      Position::Key | Position::InKey => Some(ids.get_or_insert_with(Self::default).node(kind, children)),
    }
  }

  /// The id of `leaf`.
  pub(crate) fn leaf(&mut self, leaf: Leaf<'_>) -> KeyId {
    #[cfg(test)]
    KEY_ITEMS.set(KEY_ITEMS.get() + 1);
    let next = &mut self.next;
    let scalar = match leaf {
      Leaf::Text(text) => {
        if let Some(&id) = self.texts.get(text) {
          return id;
        }
        let id = fresh(next);
        self.texts.insert(text.into(), id);
        return id;
      }
      Leaf::Bytes(bytes) => {
        if let Some(&id) = self.bytes.get(bytes) {
          return id;
        }
        let id = fresh(next);
        self.bytes.insert(bytes.into(), id);
        return id;
      }
      Leaf::Unsigned(n) => Scalar::Unsigned(n),
      Leaf::Negative(n) => Scalar::Negative(n),
      Leaf::Float(x) if x.is_nan() => Scalar::Float(f64::NAN.to_bits()),
      Leaf::Float(x) => Scalar::Float(x.to_bits()),
      Leaf::Bool(b) => Scalar::Bool(b),
      Leaf::Null => Scalar::Null,
      Leaf::Undefined => Scalar::Undefined,
      Leaf::Simple(n) => Scalar::Simple(n),
    };
    *self.scalars.entry(scalar).or_insert_with(|| fresh(next))
  }

  /// The id of the node `kind` whose children have the ids `children`, in the order held. An
  /// array's or a map's length is its number of children, so a map's is twice its entries.
  pub(crate) fn node(&mut self, kind: NodeKind, children: &[KeyId]) -> KeyId {
    #[cfg(test)]
    KEY_ITEMS.set(KEY_ITEMS.get() + 1);
    let (kind, arg) = match kind {
      NodeKind::Array => (RecordKind::Array, children.len() as u64),
      NodeKind::Map => (RecordKind::Map, children.len() as u64),
      NodeKind::Tag(tag) => (RecordKind::Tag, tag),
    };
    let next = &mut self.next;
    let mut record = |prev, child| {
      *self
        .nodes
        .entry(Record { kind, arg, prev, child })
        .or_insert_with(|| fresh(next))
    };
    match children {
      [] => record(KeyId::NONE, KeyId::NONE),
      children => children.iter().fold(KeyId::NONE, |prev, &child| record(prev, child)),
    }
  }
}

/// The ids of one map's keys while it is read, by index; the list is allocated at the first key
/// that has an id, so a map of keys compared by value allocates nothing for them.
#[derive(Debug, Default)]
pub(crate) struct MapKeys(Option<Vec<Option<KeyId>>>);

impl MapKeys {
  /// Records `id` as the id of key number `index`, the next one.
  pub(crate) fn push(&mut self, index: usize, id: Option<KeyId>) {
    match (&mut self.0, id) {
      (Some(ids), id) => ids.push(id),
      (None, Some(id)) => {
        let mut ids = vec![None; index];
        ids.push(Some(id));
        self.0 = Some(ids);
      }
      (None, None) => {}
    }
  }

  /// The id of key number `index`, if it has one.
  pub(crate) fn id(&self, index: usize) -> Option<KeyId> {
    self.0.as_ref().and_then(|ids| ids.get(index).copied().flatten())
  }
}

/// Whether two of the `count` keys that `key` gives by index are one key.
///
/// A map of up to [`PAIRWISE_KEYS`] keys compares each pair in place, with no allocation; a larger
/// one sorts its keys and compares neighbours. A `HashSet` per map, as the header decoder kept
/// before, made `data/encode/cbor` 168% and `data/decode/cbor` 42% slower than with no check, on
/// maps of 6 keys; comparing pairs made them 16% and 5% slower.
pub(crate) fn repeats_a_key<'a>(count: usize, key: impl Fn(usize) -> Key<'a>) -> bool {
  if count > PAIRWISE_KEYS {
    let mut keys: Vec<Key<'a>> = (0..count).map(key).collect();
    keys.sort_unstable();
    return keys.windows(2).any(|pair| pair[0] == pair[1]);
  }
  (1..count).any(|index| {
    let later = key(index);
    (0..index).any(|earlier| key(earlier) == later)
  })
}

/// The most keys [`repeats_a_key`] compares pair by pair, 120 comparisons at most.
const PAIRWISE_KEYS: usize = 16;
