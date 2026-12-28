//! The sink of a server-stream or bidirectional handler (§8.3): each item it sends is encoded in the
//! handler's task and handed to the session's task, which puts it on the wire as ITEM and answers
//! whether it did.

use std::sync::Arc;

use bytes::Bytes;
use pavia_codec::{ErrorKind, TypedError};
use pavia_proto::data::{Codec, EncodeError, Value};
use pavia_proto::session::ItemRefused;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use super::{HandlerError, Typing, encode};

/// Where a server-stream or bidirectional handler sends its items, made by the session for each
/// call of a handler made with [`Handler::server_stream`](super::Handler::server_stream) or
/// [`Handler::bidi`](super::Handler::bidi). Items reach the client in the order they are sent, and
/// the call's END or ERROR follows the last one (§8.3, §8.9). Such a
/// handler registered for a NOTIFY method has no call to stream on: the manifest export refuses
/// it, and when it runs anyway every item it sends is refused with [`ItemRefused::Closed`].
#[derive(Debug)]
pub struct Yields {
  codec: Codec,
  typing: Option<Arc<Typing>>,
  call: Option<(u64, mpsc::Sender<Yielded>)>,
}

impl Yields {
  /// The sink of the call on `stream`, whose items go to the session's task through `session`.
  pub(crate) const fn new(stream: u64, codec: Codec, session: mpsc::Sender<Yielded>, typing: Option<Arc<Typing>>) -> Self {
    Self {
      codec,
      typing,
      call: Some((stream, session)),
    }
  }

  /// A sink with no call behind it, for a handler that runs for a notification (§9.1).
  pub(crate) const fn closed(codec: Codec) -> Self {
    Self {
      codec,
      typing: None,
      call: None,
    }
  }

  /// Sends `item` as the call's next ITEM, encoded in the session codec (§8.3, §12.3). It returns
  /// once the session has queued the ITEM for the client, or refused it; one item is in flight at a
  /// time, so the next waits for this one. While the client's credit on the call does not cover the
  /// ITEM, it waits for a CREDIT that does (§6.4), with no time limit of its own: a stalled call is
  /// bounded only by a deadline (#91), so a handler should not hold pooled resources (a
  /// database connection, a lock) across it. It waits for a slot in the session's item queue before
  /// it encodes, so a sink whose call or session is gone answers [`ItemRefused::Closed`] whatever
  /// `item` holds. A session that ends before it answers, even while `item` is being encoded, also
  /// answers [`ItemRefused::Closed`]; an answer the session already gave is never lost to it.
  ///
  /// # Errors
  ///
  /// - [`ItemError::Typed`] when the item does not fit the registered yield type.
  /// - [`ItemError::Encode`] on both typed and untyped methods when the session codec cannot
  ///   encode `item` or the item exceeds the nesting limit (§12.3).
  /// - [`ItemError::Refused`] with [`ItemRefused::TooLarge`] when its ITEM is above the client's
  ///   `max_frame` or the default header limit (§6.4); the call stays open.
  /// - [`ItemError::Refused`] with [`ItemRefused::Closed`] when the call takes no more items: it
  ///   was cancelled or has ended, or its session has.
  ///
  /// It never returns [`ItemRefused::NoCredit`]: an ITEM short of credit waits instead.
  ///
  /// Nothing is sent in any of these cases, and the handler may go on: `?` turns the first three
  /// into an unexpected error, which ends the call INTERNAL, and the last into
  /// [`HandlerError::Closed`].
  ///
  /// # Cancel safety
  ///
  /// Dropping the future before it completes leaves the item either queued for the client or not
  /// sent at all; the caller cannot tell which. An item waiting for credit whose future was already
  /// dropped when a CREDIT covers it is never sent; one whose future is dropped while that credit
  /// arrives may still be sent.
  pub async fn send(&mut self, item: Value) -> Result<(), ItemError> {
    self.send_with(|| Ok(item)).await
  }

  pub(crate) async fn send_with(&mut self, convert: impl FnOnce() -> Result<Value, TypedError>) -> Result<(), ItemError> {
    let Some((stream, session)) = &self.call else {
      return Err(ItemError::Refused(ItemRefused::Closed));
    };
    let Ok(slot) = session.reserve().await else {
      return Err(ItemError::Refused(ItemRefused::Closed));
    };
    let item = convert().map_err(item_error)?;
    let data = match &self.typing {
      Some(typing) => {
        let ty = typing.yields();
        let encoded = pavia_codec::encode(ty, &typing.types, &item, self.codec).map_err(item_error)?;
        Bytes::from(encoded)
      }
      None => encode(&item, self.codec, 0).map_err(ItemError::Encode)?,
    };
    let (reply, answer) = oneshot::channel();
    slot.send(Yielded {
      stream: *stream,
      data,
      reply,
    });
    let answered = tokio::select! {
      biased;
      answered = answer => answered.unwrap_or(Err(ItemRefused::Closed)),
      () = session.closed() => Err(ItemRefused::Closed),
    };
    answered.map_err(ItemError::Refused)
  }
}

fn item_error(error: TypedError) -> ItemError {
  match error.kind() {
    ErrorKind::Unencodable(failure) => ItemError::Encode(failure),
    ErrorKind::TooDeep => ItemError::Encode(EncodeError::TooDeep),
    _ => ItemError::Typed(error),
  }
}

/// One encoded item on its way to the session's task, with the reply its sender waits on.
#[derive(Debug)]
pub(crate) struct Yielded {
  pub(crate) stream: u64,
  pub(crate) data: Bytes,
  pub(crate) reply: oneshot::Sender<Result<(), ItemRefused>>,
}

/// Why a handler could not send a stream item.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ItemError {
  /// The item does not fit the method's yield type. It has the wrong kind, falls outside the
  /// allowed range, or has a missing or unknown field. Depth limits produce [`Self::Encode`].
  #[error("the item does not match the declared yield type")]
  Typed(#[source] TypedError),
  /// The session codec cannot encode the item, or the item exceeds the nesting limit (§12.3).
  /// Typed and untyped methods both report [`EncodeError::TooDeep`] without a path, whether
  /// the limit stopped conversion from Rust or encoding.
  #[error("the item does not encode")]
  Encode(#[source] EncodeError),
  /// The session did not send the item's ITEM.
  #[error("the session did not send the item")]
  Refused(#[source] ItemRefused),
}

impl<D> From<ItemError> for HandlerError<D> {
  fn from(error: ItemError) -> Self {
    match error {
      ItemError::Refused(ItemRefused::Closed) => Self::Closed,
      error => Self::Unexpected(Box::new(error)),
    }
  }
}
