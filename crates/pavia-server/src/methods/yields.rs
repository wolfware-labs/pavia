//! The sink of a server-stream handler (§8.3): each item it sends is encoded in the handler's task
//! and handed to the session's task, which puts it on the wire as ITEM and answers whether it did.

use bytes::Bytes;
use pavia_proto::data::{Codec, EncodeError, Value};
use pavia_proto::session::ItemRefused;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use super::{HandlerError, encode};

/// Where a server-stream handler sends its items, made by the session for each call of a handler
/// made with [`Handler::server_stream`](super::Handler::server_stream). Items reach the client in
/// the order they are sent, and the call's END or ERROR follows the last one (§8.3, §8.9). Such a
/// handler registered for a NOTIFY method has no call to stream on: the manifest export refuses
/// it, and when it runs anyway every item it sends is refused with [`ItemRefused::Closed`].
#[derive(Debug)]
pub struct Yields {
  codec: Codec,
  call: Option<(u64, mpsc::Sender<Yielded>)>,
}

impl Yields {
  /// The sink of the call on `stream`, whose items go to the session's task through `session`.
  pub(crate) const fn new(stream: u64, codec: Codec, session: mpsc::Sender<Yielded>) -> Self {
    Self {
      codec,
      call: Some((stream, session)),
    }
  }

  /// A sink with no call behind it, for a handler that runs for a notification (§9.1).
  pub(crate) const fn closed(codec: Codec) -> Self {
    Self { codec, call: None }
  }

  /// Sends `item` as the call's next ITEM, encoded in the session codec (§8.3, §12.3). It returns
  /// once the session has queued the ITEM for the client, or refused it; one item is in flight at a
  /// time, so the next waits for this one. It waits while the session's item queue is full.
  ///
  /// # Errors
  ///
  /// - [`ItemError::Encode`] when the session codec cannot encode `item`, or it nests deeper than
  ///   the client decodes (§12.3). Nothing leaves the handler's task. A sink whose call or session
  ///   is already known to be gone answers [`ItemRefused::Closed`] before it encodes.
  /// - [`ItemError::Refused`] with [`ItemRefused::TooLarge`] when its ITEM is above the client's
  ///   `max_frame` or the default header limit (§6.4); the call stays open.
  /// - [`ItemError::Refused`] with [`ItemRefused::Closed`] when the call takes no more items: it
  ///   was cancelled or has ended, or its session has.
  ///
  /// Nothing is sent in any of these cases, and the handler may go on: `?` turns the first two
  /// into an unexpected error, which ends the call INTERNAL, and the last into
  /// [`HandlerError::Closed`].
  ///
  /// # Cancel safety
  ///
  /// Dropping the future before it completes leaves the item either queued for the client or not
  /// sent at all; the caller cannot tell which.
  pub async fn send(&mut self, item: Value) -> Result<(), ItemError> {
    let Some((stream, session)) = self.call.as_ref().filter(|(_, session)| !session.is_closed()) else {
      return Err(ItemError::Refused(ItemRefused::Closed));
    };
    let data = encode(&item, self.codec).map_err(ItemError::Encode)?;
    let (reply, answer) = oneshot::channel();
    let yielded = Yielded {
      stream: *stream,
      data,
      reply,
    };
    if session.send(yielded).await.is_err() {
      return Err(ItemError::Refused(ItemRefused::Closed));
    }
    answer.await.unwrap_or(Err(ItemRefused::Closed)).map_err(ItemError::Refused)
  }
}

/// One encoded item on its way to the session's task, with the reply its sender waits on.
#[derive(Debug)]
pub(crate) struct Yielded {
  pub(crate) stream: u64,
  pub(crate) data: Bytes,
  pub(crate) reply: oneshot::Sender<Result<(), ItemRefused>>,
}

/// Why [`Yields::send`] sent nothing.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ItemError {
  /// The session codec cannot encode the item, or it nests deeper than the client decodes
  /// (§12.3).
  #[error("the item does not encode")]
  Encode(#[source] EncodeError),
  /// The session did not send the item's ITEM.
  #[error("the session did not send the item")]
  Refused(#[source] ItemRefused),
}

impl From<ItemError> for HandlerError {
  fn from(error: ItemError) -> Self {
    match error {
      ItemError::Refused(ItemRefused::Closed) => Self::Closed,
      error => Self::Unexpected(Box::new(error)),
    }
  }
}
