//! Data sections (§5.5): one value in the session codec, `cbor` or `json`, without a contract type.
//!
//! [`decode`] reads any valid encoding and keeps map entries in the order received. [`encode`]
//! writes the one encoding of §12.3: definite lengths and the shortest integer, length and float
//! forms in `cbor`, compact RFC 8785 strings and numbers in `json`, and map entries in the order the
//! [`Value`] holds them. Putting struct fields and map keys in order is the typed layer's job.
//!
//! A decode failure is never session-fatal. The receive path wraps it in
//! [`ProtocolError::UndecodableData`](crate::error::ProtocolError::UndecodableData) for the data
//! section at hand, which decides the outcome (§8.10).

use bytes::BufMut;
use thiserror::Error;

mod cbor;
mod json;

pub use crate::wire::header::DEPTH_CEILING;
use crate::wire::header::capped;

/// Limits a data-section decoder enforces on input from the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataLimits {
  /// How deep a value may nest (§12.3, the same limit as headers in §5.4.1). The outermost array
  /// or map has depth 1 and every one inside it adds one; other items, tags included, add nothing.
  /// Tags are counted apart: the path from the root to any item holds at most this many tags, in
  /// one run or spread between arrays and maps, so a decoder recurses at most twice this deep.
  /// A value above [`DEPTH_CEILING`] counts as the ceiling: [`decode`] and
  /// [`admits`](Self::admits) apply at most 127, so no limit makes the decoder recurse past what
  /// a 2 MiB stack holds.
  pub max_depth: usize,
}

impl Default for DataLimits {
  /// A depth of 16, the protocol default.
  fn default() -> Self {
    Self { max_depth: 16 }
  }
}

impl DataLimits {
  /// The limits a peer decodes data sections with. HELLO and WELCOME carry no depth limit, so
  /// every peer is assumed to take the protocol default (§5.4.1, §16), and [`encode`] and
  /// [`check`] check every value against these.
  #[must_use]
  pub fn peer() -> Self {
    Self::default()
  }

  /// Whether a decoder with these limits accepts `value`: it nests at most `max_depth` deep and no
  /// path from its root holds more than `max_depth` tags, the rules [`decode`] applies. An encoder
  /// checks this to refuse a value that every receiver would refuse.
  #[must_use]
  pub fn admits(&self, value: &Value) -> bool {
    self.admits_in(value, Codec::Cbor)
  }

  /// Whether `value` stays within these limits as `codec` counts it. In `cbor` this is
  /// [`admits`](Self::admits). In `json` a tag has no form, so [`encode`] stops at the first one
  /// with [`EncodeError::NotJson`], and only the arrays and maps outside every tag count: an
  /// encoder that walks a value before [`encode`] checks this to bound its walk.
  #[must_use]
  pub fn admits_in(&self, value: &Value, codec: Codec) -> bool {
    self.admits_under(value, codec, 0, 0)
  }

  /// [`admits_in`](Self::admits_in) for `value` inside `parent` arrays and maps and `tags` tags. It
  /// stops at the first level past the limit, so it recurses no deeper than a decoder.
  fn admits_under(&self, value: &Value, codec: Codec, parent: usize, tags: usize) -> bool {
    let max_depth = capped(self.max_depth);
    let within = |item: &Value| self.admits_under(item, codec, parent + 1, tags);
    match value {
      Value::Array(items) => parent < max_depth && items.iter().all(within),
      Value::Map(entries) => parent < max_depth && entries.iter().all(|(key, item)| within(key) && within(item)),
      Value::Tag(_, content) => match codec {
        Codec::Cbor => tags < max_depth && self.admits_under(content, codec, parent, tags + 1),
        Codec::Json => true,
      },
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
  /// In `json` a tag is [`NotJson`](Self::NotJson) however many follow it, since the walk stops at
  /// the first one.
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
/// or `json` that breaks the rules of §12.3.
pub fn decode(data: &[u8], codec: Codec, limits: &DataLimits) -> Result<Value, DecodeError> {
  match codec {
    Codec::Cbor => cbor::decode(data, capped(limits.max_depth)),
    Codec::Json => json::decode(data, capped(limits.max_depth)),
  }
}

/// Whether `value` has a form in `codec` and nests within the depth every receiver accepts, as
/// [`encode`] would find it, without writing anything.
///
/// # Errors
///
/// The errors of [`encode`].
pub fn check(value: &Value, codec: Codec) -> Result<(), EncodeError> {
  let max_depth = DataLimits::peer().max_depth;
  match codec {
    Codec::Cbor => cbor::check(value, max_depth),
    Codec::Json => json::check(value, max_depth),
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
/// [`EncodeError::NotJson`] for a `json` value with no JSON form. The errors come in walk order: a
/// value too deep that has a form problem met earlier in the walk gets that error instead of
/// `TooDeep`, so in `json` a chain of tags is `NotJson` at its first tag. It is refused either way,
/// and nothing is written to `out` in any case.
pub fn encode(value: &Value, codec: Codec, out: &mut impl BufMut) -> Result<(), EncodeError> {
  let max_depth = DataLimits::peer().max_depth;
  match codec {
    Codec::Cbor => cbor::encode(value, max_depth, out),
    Codec::Json => json::encode(value, max_depth, out),
  }
}

#[cfg(test)]
mod tests;
