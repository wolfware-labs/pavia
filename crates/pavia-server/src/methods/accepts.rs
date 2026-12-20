//! The source of a client-stream or bidirectional handler (§8.3): the session's task takes each
//! item the caller sent out of the session when the handler asks for it, and the handler decodes it
//! on its own task.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use pavia_codec::TypedError;
use pavia_proto::data::{self, Codec, DataLimits, DecodeError, Value};
use thiserror::Error;
use tokio::sync::mpsc;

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
  failed: bool,
}

#[derive(Debug)]
struct Live {
  stream: u64,
  pulls: mpsc::Sender<Pull>,
  delivery: mpsc::Receiver<Delivered>,
  undecodable: Arc<AtomicBool>,
  typing: Option<Arc<Typing>>,
}

impl Accepts {
  /// The source of the call on `stream`, which asks the session's task for each item through
  /// `pulls` and reads it from `delivery`. `undecodable` is the call's flag, which the
  /// session reads when it answers the call, however the handler ended.
  ///
  /// It is `Release` on the write here and `Acquire` on the read there, since a handler may move
  /// its `Accepts` to a task it spawned and the answer of the call reads the flag after joining
  /// that task, never at the same instant as the write.
  pub(crate) const fn new(
    stream: u64,
    codec: Codec,
    limits: DataLimits,
    pulls: mpsc::Sender<Pull>,
    delivery: mpsc::Receiver<Delivered>,
    undecodable: Arc<AtomicBool>,
    typing: Option<Arc<Typing>>,
  ) -> Self {
    Self {
      codec,
      limits,
      call: Some(Live {
        stream,
        pulls,
        delivery,
        undecodable,
        typing,
      }),
      asked: false,
      ended: false,
      failed: false,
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
      failed: false,
    }
  }

  /// Takes the caller's next item. It waits until the caller has sent one or its END, with no time
  /// limit of its own: a stalled call is bounded only by a deadline (#91), so a handler should
  /// not hold pooled resources (a database connection, a lock) across it. `Ok(None)` says the
  /// caller's END came and every item before it was taken, and answers every later call the same.
  ///
  /// # Errors
  ///
  /// - [`AcceptError::Typed`] only when a decoded item does not fit its declared type, or
  ///   [`AcceptError::Undecodable`] when the codec cannot decode the item within the session
  ///   limits (§12.3) on a typed or untyped method.
  ///   In either case the call is answered ERROR INVALID_ARGUMENT without `nx`, whatever
  ///   the handler does next or returns (§8.10), and the handler is stopped: every later call
  ///   answers [`AcceptError::Closed`].
  /// - [`AcceptError::Closed`] when the call takes no more items: it was cancelled or answered, or
  ///   its session has ended, or the source has no call.
  ///
  /// `?` turns either decoding failure into an unexpected error, which never decides the answer,
  /// and [`AcceptError::Closed`] into [`HandlerError::Closed`].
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
    if self.failed {
      return Err(AcceptError::Closed);
    }
    if self.ended {
      return Ok(None);
    }
    let Some(call) = &mut self.call else {
      return Err(AcceptError::Closed);
    };
    if !self.asked {
      let Ok(slot) = call.pulls.reserve().await else {
        return Err(AcceptError::Closed);
      };
      slot.send(Pull::Next(call.stream));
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
        let item = match &call.typing {
          Some(typing) => {
            let ty = typing.accepts();
            pavia_codec::decode(ty, &typing.types, &bytes, self.codec, &self.limits).map_err(|error| {
              match error.decode_failure() {
                Some(failure) => AcceptError::Undecodable(failure),
                None => AcceptError::Typed(error),
              }
            })
          }
          None => data::decode(&bytes, self.codec, &self.limits).map_err(AcceptError::Undecodable),
        };
        let item = item.and_then(|value| {
          convert(value, self.limits).map_err(|error| {
            if crate::service::exceeds_limit(&error) {
              AcceptError::Typed(error)
            } else {
              AcceptError::Conversion(error)
            }
          })
        });
        if matches!(item, Err(AcceptError::Typed(_) | AcceptError::Undecodable(_))) {
          call.undecodable.store(true, Ordering::Release);
          self.failed = true;
          let _ = call.pulls.send(Pull::Undecodable(call.stream)).await;
        }
        item.map(Some)
      }
    }
  }
}

/// A request from a handler's task to the session's task.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Pull {
  /// The handler waits for the next item of the call on this stream.
  Next(u64),
  /// An item of the call on this stream did not decode: stop the handler.
  Undecodable(u64),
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
  /// The item fits the declared type, but the Rust conversion failed. Propagating this
  /// error with `?` makes the call fail with INTERNAL.
  #[error("the item could not be converted to its Rust type")]
  Conversion(#[source] TypedError),
  /// The decoded item does not fit its declared type or exceeds a conversion limit.
  #[error("the item does not match the declared input type or exceeds a conversion limit")]
  Typed(#[source] TypedError),
  /// The item does not decode in the session codec, nests deeper than the depth limit, or decodes
  /// to more than the decoded-size limit (§12.3). Typed methods also report codec failures here.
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
