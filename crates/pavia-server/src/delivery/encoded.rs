//! Admission of a value for local or forwarded delivery (§12.3).

use bytes::Bytes;
use pavia_proto::data::{self, Codec, EncodeError, Value};

use crate::methods::encode;

/// A shared data section for each codec used by the recipients.
#[derive(Debug)]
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
/// Each codec in `needed` must be distinct and present in `offered`.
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
