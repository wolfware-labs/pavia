//! Data sections (§5.5): one value in the session codec, `cbor` or `json`, without a contract type.
//!
//! [`decode`] reads any valid encoding and keeps map entries in the order received. [`encode`]
//! writes the one encoding of §12.3: definite lengths and the shortest integer, length and float
//! forms in `cbor`, compact RFC 8785 strings and numbers in `json`, and map entries in the order the
//! [`Value`] holds them. Putting struct fields and map keys in order is the typed layer's job.
//!
//! Both codecs count what a decode holds against [`DataLimits::max_decoded`] through one private
//! module, `budget`: the protocol's unit for each value, the slots an array or map reserves, the
//! growth step that holds the old block beside the new one, and the check for a repeated key.
//!
//! A decode failure is never session-fatal. The receive path wraps it in
//! [`ProtocolError::UndecodableData`](crate::error::ProtocolError::UndecodableData) for the data
//! section at hand, which decides the outcome (§8.10).

use bytes::BufMut;
use thiserror::Error;

mod budget;
mod cbor;
mod json;

use crate::wire::envelope::DEFAULT_MAX_FRAME;
pub use crate::wire::header::DEPTH_CEILING;
use crate::wire::header::capped;

pub(crate) use budget::{decoded_budget, frame_text_cost};

/// Limits a data-section decoder enforces on input from the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataLimits {
  /// How deep a value may nest (§12.3, the same limit as headers in §5.4.1). The outermost array
  /// or map has depth 1 and every one inside it adds one; other items, tags included, add nothing.
  /// Tags are counted apart: the path from the root to any item holds at most this many tags, in
  /// one run or spread between arrays and maps, so a decoder recurses at most twice this deep.
  /// A value above [`DEPTH_CEILING`] counts as the ceiling: [`decode`] and
  /// [`admits_depth`](Self::admits_depth) apply at most 127, so no limit makes the decoder recurse past what
  /// a 2 MiB stack holds.
  pub max_depth: usize,
  /// How many bytes the decoded value may take (§12.3, §14): each value in it, a map key and a tag
  /// included, costs 32 bytes, the protocol's unit, plus the bytes of its text or byte string, and
  /// an array or map costs the slots it reserves, not only those it fills: all of a definite
  /// length, and an indefinite `cbor` or any `json` one, whose length is not known, from 4 slots
  /// doubling as it grows. The total is what [`decode`] holds for the result, whatever the encoded
  /// form was, and while it checks a map of more than 16 keys for a key twice it also holds a
  /// sorted record for each key, exactly that many and no copy of any key. [`decode`] counts as it
  /// reads and refuses at the first value or reservation that would pass the limit, before it
  /// allocates what that needs. While an indefinite `cbor` or a `json` array or map grows from `c`
  /// slots to `c` plus `growth(c)`, which doubles it, the old block and the new one are held
  /// together, so the charge for that step is the old `c` slots as well, `3 c` slots in all, given
  /// back once the contents have moved. The limit counts the bytes [`decode`] requests, not what an
  /// allocator reserves for them. The limit is local: no handshake field carries it.
  pub max_decoded: usize,
}

impl Default for DataLimits {
  /// A depth of 16, the protocol default, and a decoded size of 8 × the default `max_frame`,
  /// 8 MiB (§16).
  fn default() -> Self {
    Self {
      max_depth: 16,
      max_decoded: decoded_budget(DEFAULT_MAX_FRAME),
    }
  }
}

impl DataLimits {
  /// The limits a peer decodes data sections with. HELLO and WELCOME carry no depth limit, so
  /// every peer is assumed to take the protocol default (§5.4.1, §16), and [`encode`] and
  /// [`check`] check every value against these. The decoded-size limit is 8 × the default
  /// `max_frame`, 8 MiB, the same as [`default`](Self::default). It is a receiver's own limit and
  /// no handshake field carries it (§12.3), so a sender that decodes its own data to check it
  /// sets `max_decoded` itself rather than hold that data to this one.
  #[must_use]
  pub fn peer() -> Self {
    Self::default()
  }

  /// Whether `value` is within `max_depth`: it nests at most that deep and no path from its root
  /// holds more tags than that, the depth rules [`decode`] applies. It does not check
  /// `max_decoded`: what a decoder charges depends on the codec and the encoded form, not on the
  /// value alone, and a sender cannot read a receiver's bound (§12.3), so [`decode`] is the one
  /// check of the decoded size. [`encode`] and [`check`] refuse every value
  /// [`peer`](Self::peer) does not admit by depth, in the walk that checks the value's form, so an
  /// encoder needs no separate call to this.
  #[must_use]
  pub fn admits_depth(&self, value: &Value) -> bool {
    self.admits_under(value, 0, 0)
  }

  /// [`admits_depth`](Self::admits_depth) for `value` inside `parent` arrays and maps and `tags` tags. It
  /// stops at the first level past the limit, so it recurses no deeper than a decoder.
  fn admits_under(&self, value: &Value, parent: usize, tags: usize) -> bool {
    let max_depth = capped(self.max_depth);
    match value {
      Value::Array(items) => parent < max_depth && items.iter().all(|item| self.admits_under(item, parent + 1, tags)),
      Value::Map(entries) => {
        parent < max_depth
          && entries
            .iter()
            .all(|(key, item)| self.admits_under(key, parent + 1, tags) && self.admits_under(item, parent + 1, tags))
      }
      Value::Tag(_, content) => tags < max_depth && self.admits_under(content, parent, tags + 1),
      _ => true,
    }
  }
}

/// The session codec, chosen in the handshake (§5.5, §7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
  /// CBOR (RFC 8949), the default every implementation supports.
  Cbor,
  /// JSON (RFC 8259) in UTF-8, meant for debugging.
  Json,
}

impl Codec {
  /// The name used in HELLO and WELCOME.
  #[must_use]
  pub const fn name(self) -> &'static str {
    match self {
      Self::Cbor => "cbor",
      Self::Json => "json",
    }
  }

  /// The codec with this name, if Pavia defines one.
  #[must_use]
  pub fn from_name(name: &str) -> Option<Self> {
    match name {
      "cbor" => Some(Self::Cbor),
      "json" => Some(Self::Json),
      _ => None,
    }
  }
}

/// One data-section value without a contract type.
///
/// It covers every CBOR data item. A `json` value uses `Null`, `Bool`, the number variants, `Text`,
/// `Array` and maps with text keys. JSON has one number type: integers decode to `Unsigned` or
/// `Negative` when they fit, anything else to `Float`.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
  /// `null`.
  Null,
  /// CBOR `undefined`.
  Undefined,
  /// `false` or `true`.
  Bool(bool),
  /// An integer from 0 to 2^64 − 1.
  Unsigned(u64),
  /// The integer −1 − n, from −1 down to −2^64.
  Negative(u64),
  /// A floating-point number.
  Float(f64),
  /// A text string.
  Text(String),
  /// A byte string (CBOR only).
  Bytes(Vec<u8>),
  /// An array.
  Array(Vec<Value>),
  /// A map, with its entries in order.
  Map(Vec<(Value, Value)>),
  /// A tagged item (CBOR only).
  Tag(u64, Box<Value>),
  /// Any other CBOR simple value: 0 to 19 or 32 to 255. The encoder refuses 20 to 31, which are
  /// `false`, `true`, `null`, `undefined` or reserved.
  Simple(u8),
}

/// A data section that does not decode in the session codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum DecodeError {
  /// The bytes are not one well-formed CBOR item or JSON value.
  #[error("data section is not well-formed")]
  Malformed,
  /// Bytes follow the single item.
  #[error("bytes after the data section's value")]
  TrailingBytes,
  /// The value nests deeper than [`DataLimits::max_depth`].
  #[error("data section nests deeper than the depth limit")]
  TooDeep,
  /// A `json` data section that is not valid UTF-8 (§12.3).
  #[error("json data section is not valid UTF-8")]
  InvalidUtf8,
  /// A `json` object with the same key twice, or a `cbor` map with two keys of the same value or
  /// encoding, at any depth (§12.3, RFC 8949 §5.6).
  #[error("data section has a duplicate map key")]
  DuplicateKey,
  /// The value would decode to more than [`DataLimits::max_decoded`] bytes (§12.3, §14).
  #[error("data section decodes to more than the size limit")]
  OverBudget,
}

/// A [`Value`] the codec cannot carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum EncodeError {
  /// A [`Value::Simple`] from 20 to 31.
  #[error("simple value 20 to 31 has another form or none")]
  ReservedSimpleValue,
  /// `json` has no form for byte strings, tags, `undefined`, simple values, map keys that are not
  /// text or repeat, NaN or infinities.
  #[error("value has no json form")]
  NotJson,
  /// The value nests deeper than 16 in arrays and maps, or holds more than 16 tags on a path: past
  /// [`DataLimits::peer`], the depth every receiver accepts, so a receiver may refuse it (§12.3).
  /// In `json` a tag has no form at all, so only arrays and maps count there.
  #[error("value nests deeper than the peer accepts")]
  TooDeep,
  /// A `cbor` map with two keys of the same encoding (§12.3, RFC 8949 §5.6). `json` reports a
  /// repeated key as [`NotJson`](Self::NotJson).
  #[error("map has the same key twice")]
  DuplicateKey,
}

/// Decodes one data section in `codec`, within `limits`.
///
/// # Errors
///
/// Returns a [`DecodeError`] for input that is not exactly one value of `codec` within `limits`,
/// or `json` that breaks the rules of §12.3. A value that would decode to more than
/// [`DataLimits::max_decoded`] bytes is [`DecodeError::OverBudget`], found as it is read: nothing
/// past the limit is allocated, however long the input. A `json` object with a repeated key is
/// [`DecodeError::DuplicateKey`] once the whole object is read, so a fault later in the same object
/// (malformed text, too deep, over the limit) is reported instead.
pub fn decode(data: &[u8], codec: Codec, limits: &DataLimits) -> Result<Value, DecodeError> {
  match codec {
    Codec::Cbor => cbor::decode(data, capped(limits.max_depth), limits.max_decoded),
    Codec::Json => json::decode(data, capped(limits.max_depth), limits.max_decoded),
  }
}

/// Whether `value`, inside `parent` arrays and maps and with no tag above it, has a form in `codec`
/// and nests within the depth every receiver accepts, without writing anything. With `parent` 0
/// this is the check [`encode`] makes; a caller that builds a larger value around `value` passes
/// the arrays and maps it will sit in, so the check bounds the whole before the value is copied
/// into it.
///
/// # Errors
///
/// The errors of [`encode`], and [`EncodeError::TooDeep`] for any `value`, a scalar included, when
/// `parent` is past 16: the whole it will sit in already nests deeper than a receiver accepts.
pub fn check(value: &Value, codec: Codec, parent: usize) -> Result<(), EncodeError> {
  let max_depth = DataLimits::peer().max_depth;
  if parent > max_depth {
    return Err(EncodeError::TooDeep);
  }
  match codec {
    Codec::Cbor => cbor::check(value, max_depth, parent),
    Codec::Json => json::check(value, max_depth, parent),
  }
}

/// Encodes `value` as a data section in `codec`, for any receiver: a value nested deeper than
/// [`DataLimits::peer`], 16, in arrays and maps, or with more tags than that on a path, is refused,
/// since a receiver may refuse it (§12.3), whatever depth this side accepts for its own reads. The
/// depth is counted in the walk that checks the value has a form, which stops at the first level
/// past it, before anything is written, so encoding never recurses deeper.
///
/// # Errors
///
/// Returns [`EncodeError::TooDeep`] for a value nested past 16,
/// [`EncodeError::ReservedSimpleValue`] for a simple value from 20 to 31,
/// [`EncodeError::DuplicateKey`] for a `cbor` map with two keys of one encoding, and
/// [`EncodeError::NotJson`] for a `json` value with no JSON form. A value with more than one of
/// these problems is refused with one of them, and which one is not specified (§12.3). Nothing is
/// written to `out` in any case.
pub fn encode(value: &Value, codec: Codec, out: &mut impl BufMut) -> Result<(), EncodeError> {
  encode_at(value, codec, 0, out)
}

/// Encodes `value` inside the `parent` arrays and maps of its framing.
///
/// # Errors
///
/// Returns the errors of [`encode`], including [`EncodeError::TooDeep`] if the framing alone
/// or the value inside it exceeds the peer depth limit. An error leaves `out` untouched.
pub fn encode_at(value: &Value, codec: Codec, parent: usize, out: &mut impl BufMut) -> Result<(), EncodeError> {
  let max_depth = DataLimits::peer().max_depth;
  if parent > max_depth {
    return Err(EncodeError::TooDeep);
  }
  match codec {
    Codec::Cbor => cbor::encode(value, max_depth, parent, out),
    Codec::Json => json::encode(value, max_depth, parent, out),
  }
}

#[cfg(test)]
mod tests;
