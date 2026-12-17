//! Admission of a value for local or forwarded delivery (§12.3).

use bytes::Bytes;
use pavia_proto::data::{Codec, EncodeError, Value};

use crate::methods::encode;

/// One shared data section per distinct codec requested by the sender.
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

/// Encodes `value` at framing depth `parent` in each of the distinct `codecs`.
/// A fan-out uses all offered codecs. A single session uses its negotiated codec.
pub(crate) fn admit(value: &Value, codecs: &[Codec], parent: usize) -> Result<Encoded, EncodeError> {
  let by_codec = codecs
    .iter()
    .map(|&codec| Ok((codec, encode(value, codec, parent)?)))
    .collect::<Result<_, EncodeError>>()?;
  Ok(Encoded { by_codec })
}

#[cfg(test)]
mod tests;
