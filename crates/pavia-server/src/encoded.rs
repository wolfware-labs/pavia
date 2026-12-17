//! Admission of a value for local or forwarded delivery (§12.3).

use bytes::Bytes;
use pavia_proto::data::{self, Codec, EncodeError, Value};

use crate::methods::encode;

/// Shared data for every distinct offered codec on a fan-out or the session's codec on a single send.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone, PartialEq))]
pub(crate) struct Encoded {
  /// Encodings in the order requested.
  by_codec: Vec<(Codec, Bytes)>,
}

impl Encoded {
  /// The data section for a recipient using `codec`, when requested.
  #[must_use]
  pub(crate) fn get(&self, codec: Codec) -> Option<&Bytes> {
    self.by_codec.iter().find(|(key, _)| *key == codec).map(|(_, bytes)| bytes)
  }
}

/// Admits `value` in all offered codecs at its framing depth and encodes the codecs in `needed`.
/// A fan-out needs every distinct offered codec. A single session needs only its negotiated codec.
pub(crate) fn admit(value: &Value, offered: &[Codec], needed: &[Codec], parent: usize) -> Result<Encoded, EncodeError> {
  for &codec in offered.iter().filter(|codec| !needed.contains(codec)) {
    data::check(value, codec, parent)?;
  }
  let by_codec = needed
    .iter()
    .map(|&codec| Ok((codec, encode(value, codec, parent)?)))
    .collect::<Result<_, EncodeError>>()?;
  Ok(Encoded { by_codec })
}

#[cfg(test)]
mod tests;
