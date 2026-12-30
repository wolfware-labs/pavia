//! The source of a client-stream or bidirectional handler (§8.3): the session's task takes each
//! item the caller sent out of the session when the handler asks for it, and the handler decodes it
//! on its own task.

use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use pavia_codec::{ErrorKind, TypedError};
use pavia_proto::data::{self, Codec, DataLimits, DecodeError, Value};
use thiserror::Error;
use tokio::sync::{Notify, mpsc};

use super::{HandlerError, Typing};

/// Where a client-stream or bidirectional handler takes the caller's items from, made by the
/// session for each call of a handler made with
/// [`Handler::client_stream`](super::Handler::client_stream) or
/// [`Handler::bidi`](super::Handler::bidi). Items come in the order the caller sent them, and the
/// caller's END ends the stream after the last one (§8.3). Each item is decoded in the session codec
/// within the session's depth and decoded-size limits. For a typed method, the decoded item
/// must also fit the declared input type.
///
/// The session grants the caller credit back for an item as it takes it for the handler, so a
/// handler that stops taking items stops the caller once its starting credit is spent (§6.4). A
/// handler registered for a NOTIFY method, or one that serves neither shape, has no stream to take
/// from: every take answers [`AcceptError::Closed`].
///
/// A client-stream handler may answer before the stream ends: its return value or error is the
/// call's answer, and the caller's remaining items and END are ignored (§8.3). A bidirectional
/// handler's `Ok(())` ends only its own half: the session then discards every item of the caller's
/// it did not take, queued or still to come, granting their credit back, until the caller's END
/// (§6.3); its error is answered as a client-stream handler's is. Dropping the `Accepts` takes
/// nothing more; items already sent stay queued in the session up to the caller's credit.
#[derive(Debug)]
pub struct Accepts {
  codec: Codec,
  limits: DataLimits,
  call: Option<Live>,
  asked: bool,
  ended: bool,
}

#[derive(Debug)]
struct Live {
  stream: u64,
  pulls: mpsc::Sender<u64>,
  delivery: mpsc::Receiver<Delivered>,
  input: Arc<InputState>,
  typing: Option<Arc<Typing>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ItemFailure {
  Undecodable,
  Conversion,
}

#[derive(Debug, Default)]
pub(crate) struct InputState {
  failure: OnceLock<ItemFailure>,
  wake: Notify,
}

impl InputState {
  pub(crate) fn failure(&self) -> Option<ItemFailure> {
    self.failure.get().copied()
  }

  pub(crate) fn record(&self, failure: ItemFailure) {
    self.failure.set(failure).expect("the first failure closes the source");
    self.wake.notify_one();
  }

  pub(crate) async fn failed(&self) {
    self.wake.notified().await;
  }
}

impl Accepts {
  /// The source records the first failed read in `input` and wakes the call task.
  /// The session reads the same record when it settles the call.
  pub(crate) const fn new(
    stream: u64,
    codec: Codec,
    limits: DataLimits,
    pulls: mpsc::Sender<u64>,
    delivery: mpsc::Receiver<Delivered>,
    input: Arc<InputState>,
    typing: Option<Arc<Typing>>,
  ) -> Self {
    Self {
      codec,
      limits,
      call: Some(Live {
        stream,
        pulls,
        delivery,
        input,
        typing,
      }),
      asked: false,
      ended: false,
    }
  }

  /// A source with no call behind it, for a handler that runs for a notification (§9.1) or is
  /// not a client-stream handler.
  pub(crate) fn closed(codec: Codec) -> Self {
    Self {
      codec,
      limits: DataLimits::default(),
      call: None,
      asked: false,
      ended: false,
    }
  }

  /// Takes the caller's next item. It waits until the caller has sent one or its END, with no time
  /// limit of its own: a stalled call is bounded only by a deadline (#91), so a handler should
  /// not hold pooled resources (a database connection, a lock) across it. `Ok(None)` says the
  /// caller's END came and every item before it was taken, and answers every later call the same.
  ///
  /// # Errors
  ///
  /// - [`AcceptError::Undecodable`] when the wire value does not decode within the session's
  ///   [`DataLimits`] (§12.3). The call fails with INVALID_ARGUMENT.
  /// - [`AcceptError::Typed`] when a decoded item does not fit its declared type or exceeds a
  ///   conversion limit. The call fails with INVALID_ARGUMENT.
  /// - [`AcceptError::Conversion`] when an item fits the declared type but cannot be converted
  ///   to its Rust type. The call fails with INTERNAL.
  /// - [`AcceptError::Closed`] when the call takes no more items: it was cancelled or answered, or
  ///   its session has ended, or the source has no call.
  ///
  /// A failed item stops the handler and decides the answer without `nx` even if the handler
  /// ignores the error (§8.10). Cancellation and deadline expiry take precedence. Later reads
  /// return [`AcceptError::Closed`], which `?` turns into [`HandlerError::Closed`].
  ///
  /// # Cancel safety
  ///
  /// Dropping the future loses no item: one the session already delivered stays in the call's
  /// one-slot channel, and the next call reads it without asking again. The credit for that one
  /// item was granted when it reached the channel, not when the handler reads it.
  pub async fn next(&mut self) -> Result<Option<Value>, AcceptError> {
    self.next_with(|value, _| Ok(value)).await
  }

  pub(crate) async fn next_with<T>(
    &mut self,
    convert: impl FnOnce(Value, DataLimits) -> Result<T, TypedError>,
  ) -> Result<Option<T>, AcceptError> {
    if self.ended {
      return Ok(None);
    }
    let Some(call) = &mut self.call else {
      return Err(AcceptError::Closed);
    };
    if call.input.failure().is_some() {
      return Err(AcceptError::Closed);
    }
    if !self.asked {
      let Ok(slot) = call.pulls.reserve().await else {
        return Err(AcceptError::Closed);
      };
      slot.send(call.stream);
      self.asked = true;
    }
    let Some(delivered) = call.delivery.recv().await else {
      return Err(AcceptError::Closed);
    };
    self.asked = false;
    match delivered {
      Delivered::Ended => {
        self.ended = true;
        Ok(None)
      }
      Delivered::Item(bytes) => {
        let decoded = match &call.typing {
          Some(typing) => {
            let ty = typing.accepts();
            pavia_codec::decode(ty, &typing.types, &bytes, self.codec, &self.limits).map_err(|error| match error.kind() {
              ErrorKind::Undecodable(failure) => AcceptError::Undecodable(failure),
              _ => AcceptError::Typed(error),
            })
          }
          None => data::decode(&bytes, self.codec, &self.limits).map_err(AcceptError::Undecodable),
        }
        .map_err(|error| (ItemFailure::Undecodable, error));
        let item = decoded.and_then(|value| convert(value, self.limits).map_err(conversion_failure));
        match item {
          Ok(value) => Ok(Some(value)),
          Err((failure, error)) => {
            call.input.record(failure);
            Err(error)
          }
        }
      }
    }
  }
}

fn conversion_failure(error: TypedError) -> (ItemFailure, AcceptError) {
  if crate::service::exceeds_limit(&error) {
    (ItemFailure::Undecodable, AcceptError::Typed(error))
  } else {
    (ItemFailure::Conversion, AcceptError::Conversion(error))
  }
}

/// What the session's task puts in a call's one-slot channel.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Delivered {
  /// The next item's data section, as received.
  Item(Bytes),
  /// The caller's END, after the last item.
  Ended,
}

/// Why a handler could not read a stream item.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AcceptError {
  /// The item fits the declared type, but the Rust conversion failed. The call fails
  /// with INTERNAL even if the handler ignores the error.
  #[error("the item could not be converted to its Rust type")]
  Conversion(#[source] TypedError),
  /// The decoded item does not fit its declared type, or conversion to Rust hit a nesting
  /// or storage limit ([`ErrorKind::TooDeep`] or [`ErrorKind::OverBudget`]).
  #[error("the item does not match the declared input type or exceeds a conversion limit")]
  Typed(#[source] TypedError),
  /// The wire value does not decode in the session codec within its [`DataLimits`] (§12.3).
  /// This includes depth and decoded-size limits on both typed and untyped methods.
  #[error("the item does not decode")]
  Undecodable(#[source] DecodeError),
  /// The call takes no more items: it was cancelled or answered, or its session has ended.
  #[error("the call takes no more items")]
  Closed,
}

impl<D> From<AcceptError> for HandlerError<D> {
  fn from(error: AcceptError) -> Self {
    match error {
      AcceptError::Closed => Self::Closed,
      error => Self::Unexpected(Box::new(error)),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::{AcceptError, DataLimits, ItemFailure, Value};

  #[test]
  fn conversion_failure_preserves_the_error_and_records_a_fault() {
    let error = pavia_codec::from_value::<u8>(Value::Null, DataLimits::default()).unwrap_err();
    assert!(matches!(
      super::conversion_failure(error),
      (ItemFailure::Conversion, AcceptError::Conversion(_))
    ));
  }
}
