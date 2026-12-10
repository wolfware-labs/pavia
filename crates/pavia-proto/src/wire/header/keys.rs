//! Map keys as the decoders and the data encoder compare them to find one twice (§12.3, §5.4.1):
//! integers, text and byte strings by value, whatever width or chunks encode them, and any other
//! key by a keyed digest of its value, confirmed, when two digests match, by the bytes a data
//! section's `cbor` encoder writes for both keys. The header decoder and the data codecs above it
//! both use this module.
//!
//! A reader walks each item once, generic over an [`Absorb`]er. Outside map keys it walks with
//! [`Skip`], which does nothing, so values cost what they cost with no key check. Inside a key
//! that is not an integer, text or a byte string, each item is fed once, as [`Token`]s, into the
//! [`KeyHasher`] of its nearest enclosing such key, and such a key nested in another key enters
//! its parent's stream as its own digest, so no item is hashed twice, however deep it sits.

use std::collections::hash_map::{DefaultHasher, RandomState};
use std::hash::{BuildHasher, Hasher};

use minicbor::data::Type;

#[cfg(test)]
pub(crate) mod encodings;
#[cfg(test)]
mod tests;

/// A map key as [`repeats_a_key`] compares it: an integer, text or a byte string by value, any
/// other key by its digest from a [`KeyHasher`]. A [`Key::Digest`] never equals a key compared by
/// value.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Key<'a> {
  Unsigned(u64),
  Negative(u64),
  Text(&'a str),
  Bytes(&'a [u8]),
  Digest(u64),
}

/// Whether an item of type `kind` is a key compared by value: an integer, text or a byte string,
/// of any width, definite or indefinite.
pub(crate) fn plain_key_type(kind: Type) -> bool {
  matches!(
    kind,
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
      | Type::StringIndef
  )
}

/// One step of an item as a [`KeyHasher`] takes it, under the rule of §12.3: the stream of an
/// item is the same for two items exactly when they are one key, apart from a digest collision.
/// Leaves come by value (a float by its value at any width, with every NaN one value and 0.0 and
/// -0.0 apart; text and byte strings whole, whatever chunks held them); an array is [`Token::Array`],
/// its items and [`Token::End`]; a map is [`Token::Map`], each entry as its key (an integer, text
/// or a byte string as its own token, any other key as the [`Token::Key`] of its digest) and the
/// value's tokens, in the order held, and [`Token::End`]; a tag is [`Token::Tag`] then its item.
/// Each token starts with a byte that holds its kind and the width of the number after it, and
/// lengths come before contents, so the stream delimits itself.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Token<'a> {
  Unsigned(u64),
  Negative(u64),
  Text(&'a str),
  Bytes(&'a [u8]),
  Float(f64),
  Bool(bool),
  Null,
  Undefined,
  Simple(u8),
  Array,
  Map,
  Key(u64),
  End(usize),
  Tag(u64),
}

/// Where a reader feeds the items it walks: [`Skip`] outside map keys, a [`KeyHasher`] inside one.
pub(crate) trait Absorb {
  /// The state the keys of a map here hash with, each into a [`KeyHasher`] of its own; `None`
  /// outside map keys, where a map compares integer, text and byte-string keys by value.
  fn key_state(&self) -> Option<&RandomState>;

  /// Takes `token`, the next step of the item being walked.
  fn absorb(&mut self, token: Token<'_>);
}

/// The [`Absorb`]er of items outside map keys: it takes nothing.
#[derive(Debug)]
pub(crate) struct Skip;

impl Absorb for Skip {
  #[inline(always)]
  fn key_state(&self) -> Option<&RandomState> {
    None
  }

  #[inline(always)]
  fn absorb(&mut self, _: Token<'_>) {}
}

/// The digest of one map key, from the [`Token`]s of its items: SipHash-1-3 (std's
/// [`DefaultHasher`]) keyed by a [`RandomState`], so a peer cannot choose keys whose digests
/// collide. A digest only sorts keys out: two keys with one digest are one key when the bytes a
/// data section's `cbor` encoder writes for them are equal, the rule of §12.3 word for word, so a
/// collision costs one such comparison and never a wrong answer.
///
/// Cost: one hasher per map key that is not an integer, text or a byte string, each item of the
/// key fed once, its tokens gathered in a buffer of [`BUFFER`] bytes, and 8 bytes per entry of
/// each map inside a key for the digests it compares; no table. Counted in instructions per pass
/// against comparing such keys by their encoded bytes: maps of plain keys are within
/// 0.6% (`data/decode/cbor`, `data/decode/cbor_tags`) or cheaper (`data/encode/cbor` -12.5%,
/// `session/hello` -11.4%); maps nested as keys at every level cost a fraction
/// (`data/decode/cbor_key_ladder` -79.9%, `cbor_key_ladder_127` -97.1%, `cbor_key_tree` -55.4%);
/// a large key alone in its map, which that check never encoded, costs 1.7 to 1.8% more to decode
/// and 5.3% less to encode (`data/{decode,encode}/cbor_key_{chain,large}`, bench-ab instructions
/// per pass, rustc 1.100.1); small map keys cost 6.4% more (`data/decode/cbor_map_keys`).
/// Writing each token in its own hasher call cost the chain 35% more than the buffer; interning
/// every item of a key in a table instead made plain decoding 16.8% and encoding 47.3% slower.
#[derive(Debug)]
pub(crate) struct KeyHasher {
  state: RandomState,
  sip: DefaultHasher,
  buffer: [u8; BUFFER],
  filled: usize,
}

/// How many bytes of tokens a [`KeyHasher`] gathers before it hashes them in one call.
const BUFFER: usize = 64;

#[cfg(test)]
thread_local! {
  /// How many items the [`KeyHasher`]s took: one per leaf, array, map and tag.
  pub(crate) static ABSORBED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
  /// How many pairs of keys [`repeats_a_key`] compared by their encoded bytes.
  pub(crate) static EXACT_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
  /// Whether every [`KeyHasher`] gives one digest, so every pair of keys collides.
  pub(crate) static COLLIDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
  /// How many times the [`KeyHasher`]s wrote to SipHash: once per flush of their buffer, and once
  /// per text or byte string longer than it.
  pub(crate) static HASHER_WRITES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
  /// How many [`Key`]s [`repeats_a_key`] took from its `key`.
  pub(crate) static KEYS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The bits every NaN key is hashed as.
const NAN_BITS: u64 = 0x7ff8_0000_0000_0000;

impl KeyHasher {
  /// A hasher for one map key, keyed by `state`.
  pub(crate) fn new(state: &RandomState) -> Self {
    Self {
      state: state.clone(),
      sip: state.build_hasher(),
      buffer: [0; BUFFER],
      filled: 0,
    }
  }

  /// The digest of the tokens taken.
  pub(crate) fn finish(mut self) -> u64 {
    self.flush();
    #[cfg(test)]
    if COLLIDING.get() {
      return 0;
    }
    self.sip.finish()
  }

  fn flush(&mut self) {
    #[cfg(test)]
    HASHER_WRITES.set(HASHER_WRITES.get() + 1);
    self.sip.write(&self.buffer[..self.filled]);
    self.filled = 0;
  }

  fn put(&mut self, bytes: &[u8]) {
    if self.filled + bytes.len() > BUFFER {
      self.flush();
      if bytes.len() > BUFFER {
        #[cfg(test)]
        HASHER_WRITES.set(HASHER_WRITES.get() + 1);
        self.sip.write(bytes);
        return;
      }
    }
    self.buffer[self.filled..self.filled + bytes.len()].copy_from_slice(bytes);
    self.filled += bytes.len();
  }

  /// A token of kind `kind` (below 16) with the number `n`: one byte with the kind in its low four
  /// bits and the width of `n` in bytes in its high four, then those bytes of `n`, least
  /// significant first. All 8 bytes of `n` are copied, a fixed-size copy, and only the width is
  /// kept. The kind is added to the shifted width: with `kind` below 16 that equals or-ing them,
  /// and so would an exclusive or, a change no test could see.
  fn head(&mut self, kind: u8, n: u64) {
    if self.filled > BUFFER - 9 {
      self.flush();
    }
    let width = (u64::BITS - n.leading_zeros()).div_ceil(8) as usize;
    let at = self.filled;
    self.buffer[at] = kind + ((width as u8) << 4);
    self.buffer[at + 1..at + 9].copy_from_slice(&n.to_le_bytes());
    self.filled = at + 1 + width;
  }

  /// A token of one byte, `kind`, with no number.
  fn byte(&mut self, kind: u8) {
    if self.filled == BUFFER {
      self.flush();
    }
    self.buffer[self.filled] = kind;
    self.filled += 1;
  }
}

impl Absorb for KeyHasher {
  fn key_state(&self) -> Option<&RandomState> {
    Some(&self.state)
  }

  fn absorb(&mut self, token: Token<'_>) {
    #[cfg(test)]
    if !matches!(token, Token::Key(_) | Token::End(_)) {
      ABSORBED.set(ABSORBED.get() + 1);
    }
    match token {
      Token::Unsigned(n) => self.head(0, n),
      Token::Negative(n) => self.head(1, n),
      Token::Bytes(bytes) => {
        self.head(2, bytes.len() as u64);
        self.put(bytes);
      }
      Token::Text(text) => {
        self.head(3, text.len() as u64);
        self.put(text.as_bytes());
      }
      Token::Array => self.byte(4),
      Token::Map => self.byte(5),
      Token::Tag(tag) => self.head(6, tag),
      Token::Float(x) => self.head(7, if x.is_nan() { NAN_BITS } else { x.to_bits() }),
      Token::Bool(b) => self.byte(8 + u8::from(b)),
      Token::Null => self.byte(10),
      Token::Undefined => self.byte(11),
      Token::Simple(n) => self.head(12, u64::from(n)),
      Token::End(length) => self.head(13, length as u64),
      Token::Key(digest) => self.head(14, digest),
    }
  }
}

/// Whether two of the `count` keys that `key` gives by index are one key; `exact` says whether
/// the keys at two indexes, whose digests match, are written alike by the encoder.
///
/// A map of up to [`PAIRWISE_KEYS`] keys compares each pair in place, with no allocation; a larger
/// one sorts its keys and compares those that sort together, every pair of a run of one digest.
/// A `HashSet` per map, as the header decoder kept before, made `data/encode/cbor` 168% and
/// `data/decode/cbor` 42% slower than with no check, on maps of 6 keys; comparing pairs made them
/// 16% and 5% slower.
pub(crate) fn repeats_a_key<'a>(count: usize, key: impl Fn(usize) -> Key<'a>, exact: impl Fn(usize, usize) -> bool) -> bool {
  #[cfg(test)]
  let key = |index| {
    KEYS_BUILT.set(KEYS_BUILT.get() + 1);
    key(index)
  };
  let same = |a: Key<'a>, b: Key<'a>, first: usize, second: usize| {
    a == b && (!matches!(a, Key::Digest(_)) || exactly(&exact, first, second))
  };
  if count > PAIRWISE_KEYS {
    let mut keys: Vec<(Key<'a>, usize)> = (0..count).map(|index| (key(index), index)).collect();
    keys.sort_unstable();
    return keys.chunk_by(|a, b| a.0 == b.0).any(|run| match run {
      [] | [_] => false,
      [(Key::Digest(_), _), ..] => {
        (1..run.len()).any(|later| (0..later).any(|earlier| exactly(&exact, run[earlier].1, run[later].1)))
      }
      _ => true,
    });
  }
  (1..count).any(|later| {
    let later_key = key(later);
    (0..later).any(|earlier| same(key(earlier), later_key, earlier, later))
  })
}

fn exactly(exact: &impl Fn(usize, usize) -> bool, first: usize, second: usize) -> bool {
  #[cfg(test)]
  EXACT_CHECKS.set(EXACT_CHECKS.get() + 1);
  exact(first, second)
}

/// The most keys [`repeats_a_key`] compares pair by pair, 120 comparisons at most. It also bounds
/// the exact class of the decoded-size rule (§12.3): a definite `cbor` map of at most this many
/// integer, text or byte-string keys costs exactly the protocol's unit for each value, because it
/// sorts no key records, so the rule holds only while this stays at 16 or more.
pub(crate) const PAIRWISE_KEYS: usize = 16;

const _: () = assert!(PAIRWISE_KEYS >= 16);
