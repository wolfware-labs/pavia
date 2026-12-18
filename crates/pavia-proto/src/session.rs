//! The session state machine (§7), driven as sans-IO: the driver feeds [`Input`]s with
//! [`Session::handle_input`] and then drains [`Session::poll_output`] until it returns `None`.
//!
//! So far it is the server side through the handshake: a validated HELLO with its version, codec
//! and capabilities chosen (§6.2, §7.1, §7.2, §7.10), authentication by the driver's
//! authenticator (§7.5), WELCOME, the capability gate on every later frame, the heartbeat
//! (§7.4), and every way a session ends (§7.3, §7.7, §13.4). Time is an input: the session is
//! built with the accept time, every [`Session::handle_input`] call takes `now`, and
//! [`Session::poll_timeout`] gives the handshake deadline, then the earliest of the next heartbeat
//! PING, the idle deadline and the deadlines of unary calls from the client.
//!
//! ```text
//!  AwaitHello ──HELLO──▶ Handshaking ──Authenticated: WELCOME──▶ Established
//!
//!  AwaitHello                no common version or codec       ▶ REJECT UNSUPPORTED_VERSION
//!  AwaitHello                resume without `resume`          ▶ REJECT RESUME_FAILED
//!  AwaitHello                a first frame that is not HELLO  ▶ CLOSE PROTOCOL_ERROR
//!  Handshaking               AuthFailed                       ▶ REJECT UNAUTHENTICATED or FORBIDDEN
//!  AwaitHello, Handshaking   deadline                         ▶ CLOSE HANDSHAKE_TIMEOUT
//!  Handshaking, Established  second HELLO                     ▶ CLOSE PROTOCOL_ERROR
//!  Established               a capability not granted         ▶ CLOSE PROTOCOL_ERROR
//!  Established               CREDIT on the control stream     ▶ CLOSE PROTOCOL_ERROR
//!  Established               PING with up to 8 bytes          ▶ PONG with the same bytes
//!  Established               hb with nothing sent             ▶ PING
//!  Established               idle with nothing received       ▶ CLOSE IDLE_TIMEOUT
//!  any                       CLOSE received, TransportLost    ▶ Ended
//! ```
//!
//! A validated HELLO yields [`Output::Authenticate`]. The driver runs the authenticator and feeds
//! its answer back as [`Input::Authenticated`] or [`Input::AuthFailed`]; the handshake timer keeps
//! running meanwhile, so a slow authenticator ends in HANDSHAKE_TIMEOUT (§7.1). Right before
//! WELCOME it yields [`Output::Established`] with the new session ID and the authenticated user ID,
//! if any. The driver makes the session reachable once that WELCOME is written (§13.4, §14). WELCOME carries the
//! configured contract fingerprint, and a HELLO whose fingerprint differs or is missing yields
//! [`Output::ContractMismatch`] between [`Output::Established`] and that WELCOME; a server without
//! a fingerprint never does (§7.2).
//!
//! After WELCOME every received message, on any stream, moves the idle deadline to `now + idle`;
//! a timeout at or past it closes with IDLE_TIMEOUT (§7.4). A message that reaches the session
//! past the deadline is still read and moves it, since the peer is alive and the delay was the
//! driver's. Sending does not move it: that is the heartbeat timer. A message at or past the
//! next heartbeat also sends the due PING, so a peer that keeps the driver busy with messages
//! that need no answer still gets one every `hb` (§7.4).
//!
//! Every ending yields exactly one [`Output::Ended`], and after it the session ignores all input.
//! Every message, HELLO and frames pipelined behind it included, is checked against the
//! configured `max_frame`: a Length above it closes with FRAME_TOO_LARGE before any payload byte
//! is read (§5.2), and a message above [`ValidConfig::max_message`] with PROTOCOL_ERROR (§4.3).
//! A text message is a PROTOCOL_ERROR in every state (§4.3). Frames the client pipelines before
//! WELCOME are dropped until the pre-authentication buffer exists (#40). After WELCOME every frame
//! passes [`caps::check`]. A CALL on a new client stream becomes [`Output::Call`]. The driver can
//! refuse it before dispatch with [`Session::refuse`]. The driver can also answer with
//! [`Command::Result`] or [`Command::Error`]. Every frame on the stream goes through the call state
//! machine, and the stream is freed once the call is complete (§6.1, §6.3). On a server-stream
//! call the driver sends each element with [`Session::send_item`] and ends the call with
//! [`Command::End`] or [`Command::Error`], which leave after the items (§8.3).
//! An answer above the client's `max_frame` (§5.2) or the default header limit (§5.4.1) is sent as
//! RESOURCE_EXHAUSTED instead; an ITEM above them is refused to the driver and not sent, and the
//! call stays open (§6.4). ITEMs are held to per-stream credit (§6.4): each direction of a call
//! starts at `max(window, max_frame - 1)` of the receiver's limits; [`Session::send_item`] refuses
//! an ITEM the client's credit does not cover, and [`Output::Unblocked`] says when its CREDIT does.
//! An ITEM from the client beyond this server's credit closes with PROTOCOL_ERROR. On a call the
//! client streams on (client-stream and bidirectional), the data of each accepted ITEM stays in the
//! session, packed per call beside its receive window, until the driver takes it: [`Output::Readable`] says when a call has
//! something to take, [`Session::take_item`] hands the items out in order and then the client's
//! END, and grants each item's data back with CREDIT (§6.3, §6.4). A CREDIT on a call where this
//! side sends no more ITEMs is ignored; one on the control stream closes with PROTOCOL_ERROR
//! (§5.6).
//! A CALL beyond `max_calls` open calls is answered RESOURCE_EXHAUSTED with `nx` before its header
//! is read, the first of the callee checks of §8.2; the driver makes the rest. CANCEL on a call
//! still waiting for its answer yields [`Output::Cancelled`]; the driver answers ERROR CANCELLED
//! once the handler has stopped, and that answer frees the call's slot (§8.5). A unary call from
//! the client runs from receipt until its deadline (§8.6). After applying each input, the session
//! reports due calls through [`Output::DeadlineExceeded`]. A NOTIFY on the
//! control stream becomes [`Output::Notify`], in arrival order, and is never answered (§9.1); the
//! driver's [`Command::Notify`] sends one to the client the same way. With `server-calls` granted,
//! [`Session::call`] opens a unary call to a client method on the next odd stream, bounded by the
//! client's HELLO `max_calls` and [`Config::max_server_calls`]. Server calls count separately from
//! client calls. The client's RESULT or ERROR comes back as [`Output::Answered`], and
//! [`Command::Cancel`] requests cancellation (§8.8). Other frames on the control stream are
//! ignored until their feature lands.
//! PING, PONG and CLOSE skip ahead of other queued outputs, in the order they were made (§6.6,
//! §13.5), but never ahead of WELCOME, the server's first frame (§6.2). Sending CLOSE drops what is
//! still queued behind it, since nothing follows CLOSE on the transport (§7.7). Receiving CLOSE
//! drops every frame still queued for transmission, including PING and PONG (§4.1).
//! Only the WebSocket binding exists so far: one [`Output::Transmit`] is one binary message.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use thiserror::Error;

use crate::caps::{self, Capability, Caps};
use crate::contract::{ContractPolicy, Fingerprint};
use crate::data::Codec;
use crate::error::{ErrorStatus, Outcome, ProtocolError};
use crate::frame::{
  Auth, Call, CallError, CallResult, Cancel, Close, Credit, End, Frame, FrameType, Heartbeat, Hello, Item, Meta, Notify,
  Reject, Sequencing, Welcome,
};
use crate::negotiate;
use crate::registry::{CloseCode, StatusCode};
use crate::session_id::SessionId;
use crate::stream::call::{CallState, Step};
use crate::stream::credit::{ReceiveWindow, SendWindow, initial_credit};
use crate::stream::ids::{self, Admitted, StreamIds};
use crate::stream::queue::{ItemQueue, Take};
use crate::stream::{self, Binding, CONTROL, Origin, Role, Shape, Side};
use crate::user_id::UserId;
use crate::wire::envelope;
use crate::wire::header::HeaderLimits;
use crate::wire::varint;

mod admission;
mod config;

pub use admission::Admission;
pub use config::{Config, ConfigError, ValidConfig};

/// What the driver tells the session.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Input {
  /// One whole binary WebSocket message.
  Message(Bytes),
  /// A text WebSocket message, which closes the session with PROTOCOL_ERROR at any point (§4.3).
  TextMessage,
  /// A WebSocket message above `2 × max_frame` that the transport refused before buffering it,
  /// which closes the session with PROTOCOL_ERROR (§4.3).
  MessageTooLarge,
  /// The transport closed or failed without CLOSE.
  TransportLost,
  /// The time from [`Session::poll_timeout`] has come.
  Timeout,
  /// The authenticator accepted the client after [`Output::Authenticate`]: the session sends
  /// WELCOME and the handshake timer stops (§7.2).
  Authenticated {
    /// The session ID the driver assigned, WELCOME `session`.
    session: SessionId,
    /// The principal's user ID, WELCOME `user`; `None` for an anonymous session (§2).
    user: Option<UserId>,
  },
  /// The authenticator refused the client after [`Output::Authenticate`].
  AuthFailed(AuthFailure),
  /// A request from the application.
  Command(Command),
}

/// A request from the application.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Command {
  /// End the session: send CLOSE with `code` and `msg`, then close the transport (§7.7).
  Close {
    /// The close code.
    code: CloseCode,
    /// The CLOSE `msg`, also the transport close reason.
    msg: Option<String>,
  },
  /// Answer the call on `stream` with RESULT carrying `data`, the return value already encoded in
  /// the session codec (§8.4). Ignored once the call has its answer or has gone.
  Result {
    /// The call stream, from [`Output::Call`].
    stream: u64,
    /// The data section.
    data: Bytes,
  },
  /// End the server-stream call on `stream` with END, after the items sent with
  /// [`Session::send_item`] (§8.3, §8.4). END carries no `meta` trailers. Ignored once the call has
  /// its answer or has gone, and on a call whose shape does not end with END.
  End {
    /// The call stream, from [`Output::Call`].
    stream: u64,
  },
  /// Answer the call on `stream` with ERROR (§8.4). Ignored once the call has its answer or has
  /// gone. ERROR never carries OK, so [`StatusCode::Ok`] is sent as INTERNAL.
  /// This command cannot set `nx`. To refuse a call before dispatch, use [`Session::refuse`].
  ///
  /// ```
  /// use bytes::Bytes;
  /// use pavia_proto::registry::StatusCode;
  /// use pavia_proto::session::Command;
  ///
  /// let error = Command::Error {
  ///   stream: 2,
  ///   code: StatusCode::InvalidArgument,
  ///   msg: "bad input".into(),
  ///   meta: None,
  ///   detail: Bytes::new(),
  /// };
  /// ```
  ///
  /// Setting `nx` on the same command fails to compile.
  ///
  /// ```compile_fail,E0559
  /// use bytes::Bytes;
  /// use pavia_proto::registry::StatusCode;
  /// use pavia_proto::session::Command;
  ///
  /// let error = Command::Error {
  ///   stream: 2,
  ///   code: StatusCode::InvalidArgument,
  ///   msg: "bad input".into(),
  ///   nx: true,
  ///   meta: None,
  ///   detail: Bytes::new(),
  /// };
  /// ```
  Error {
    /// The call stream, from [`Output::Call`].
    stream: u64,
    /// The status code.
    code: StatusCode,
    /// The message.
    msg: String,
    /// `meta` trailers (§8.7).
    meta: Option<Meta>,
    /// The typed error detail, already encoded in the session codec, or empty (§8.4).
    detail: Bytes,
  },
  /// Send NOTIFY on the control stream, calling the client method `method` with `data`, the
  /// arguments already encoded as one array in the session codec (§9.1). Ignored unless the
  /// session is established. A frame above the client's `max_frame` or the default header limit
  /// is not sent and yields [`Output::NotifyTooLarge`] instead, since the client never answers a
  /// NOTIFY.
  Notify {
    /// The client method.
    method: String,
    /// The data section.
    data: Bytes,
  },
  /// Cancel the server call on `stream`, from [`Session::call`], with CANCEL (§8.5). Ignored
  /// unless that call is still waiting for its answer and not cancelled yet.
  Cancel {
    /// The call stream.
    stream: u64,
  },
}

/// What the session asks the driver to do, in order.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Output {
  /// Send one binary WebSocket message, already in the `WsFrame` envelope (§5.4).
  Transmit(Bytes),
  /// Run the authenticator on HELLO `auth` (`None` when HELLO has none) and the upgrade request,
  /// then feed its answer back (§7.5). Emitted once, after HELLO is validated and negotiated. The
  /// credential moves out of the session here, so [`Session::hello`] no longer holds it.
  Authenticate {
    /// HELLO `auth`.
    auth: Option<Auth>,
  },
  /// The session is established under `session`; the next [`Output::Transmit`] is the WELCOME that
  /// says so, with only an [`Output::ContractMismatch`] possibly between them. The driver makes
  /// the session reachable once that WELCOME is written, never before: nothing
  /// sent to the session ahead of WELCOME may reach it (§13.4, §14).
  Established {
    /// The session ID WELCOME carries.
    session: SessionId,
    /// The authenticated user ID WELCOME carries, if any.
    user: Option<UserId>,
  },
  /// Close the transport. On WebSocket the close code is `4000 + code` and the reason is cut
  /// to 123 bytes on a character boundary (§4.3, §7.7).
  CloseTransport {
    /// The session close code.
    code: CloseCode,
    /// The close reason.
    reason: String,
  },
  /// The client called a server method on `stream` (§8.2). The driver checks it from step 2 of
  /// §8.2 on, runs it and answers with [`Command::Result`] or [`Command::Error`] for the same
  /// stream; a server-stream call gets its items through [`Session::send_item`] and ends with
  /// [`Command::End`] or [`Command::Error`] (§8.3). Only established sessions emit it, one per
  /// call stream, and only while fewer than `max_calls` calls are open: the session answers the
  /// rest RESOURCE_EXHAUSTED with `nx` itself, without reading their header (§6.5, §8.2 step 1).
  /// `call.shape` is the value the client sent, known or not. A shape the session does not know
  /// is tracked as a client stream, so ITEMs and END the client sent behind it are taken as
  /// frames of that call, until the driver refuses it at step 3, which frees what it queued. A
  /// call the client streams on gets its items through [`Session::take_item`] once
  /// [`Output::Readable`] says there is one (§8.3). For a unary call, the session applies
  /// [`Config::default_deadline`] and [`Config::max_deadline`] from receipt and leaves
  /// the client's original deadline in `call`.
  Call {
    /// The call stream.
    stream: u64,
    /// The CALL frame: method, shape, deadline, meta and the encoded arguments.
    call: Call,
    /// Return to [`Session::refuse`] for a refusal with `nx`, or consume with [`Admission::dispatch`]
    /// before invoking the handler.
    admission: Admission,
  },
  /// The client cancelled the call on `stream` before its answer (§8.5). The driver stops the
  /// call's handler and, once it has stopped, answers [`Command::Error`] with
  /// [`StatusCode::Cancelled`] in place of whatever the handler returned. The call keeps its
  /// `max_calls` slot until that answer, so a handler still stopping is counted.
  Cancelled {
    /// The call stream, from [`Output::Call`].
    stream: u64,
  },
  /// A unary client call reached its deadline (§8.6). Stop its handler and answer
  /// [`Command::Error`] with [`StatusCode::DeadlineExceeded`] once it has stopped, unless
  /// [`Output::Cancelled`] requires CANCELLED instead. The call holds its slot until the answer.
  DeadlineExceeded {
    /// The call stream, from [`Output::Call`].
    stream: u64,
  },
  /// The client sent NOTIFY on the control stream, lane 0 (§9.1, §9.2). The driver runs the
  /// named server method and never answers: an unknown method, a `call` method, arguments that do
  /// not fit, a refusal by the authorizer or a failing handler is logged and dropped. Handlers of
  /// one lane run one at a time, in the order these outputs come.
  Notify {
    /// The NOTIFY frame: method, meta and the encoded arguments.
    notify: Notify,
  },
  /// The client answered the server call on `stream`, from [`Session::call`], with RESULT or
  /// ERROR (§8.4, §8.8). The call is complete.
  Answered {
    /// The call stream.
    stream: u64,
    /// The answer.
    answer: Answer,
  },
  /// A [`Command::Notify`] was not sent: its NOTIFY is `length` bytes, above the client's
  /// `max_frame` or the default header limit, `limit` (§5.2, §5.4.1). Nothing tells the client;
  /// the driver logs it.
  NotifyTooLarge {
    /// The client method.
    method: String,
    /// The frame's Length, or its header's length when only the header is too large.
    length: u64,
    /// The limit it is above.
    limit: u64,
  },
  /// The client's HELLO carries a contract fingerprint other than this server's, or none, and
  /// the policy is [`ContractPolicy::Warn`]: the session goes on and the driver reports it (§7.2).
  /// Never emitted by a server without a fingerprint. Comes between [`Output::Established`] and
  /// the WELCOME's [`Output::Transmit`].
  ContractMismatch {
    /// The client's fingerprint, or `None` when its HELLO has none.
    client: Option<Fingerprint>,
    /// This server's fingerprint.
    server: Fingerprint,
  },
  /// The client's CREDIT on `stream` now covers the ITEM [`Session::send_item`] last refused there
  /// with [`ItemRefused::NoCredit`] (§6.4): the driver sends it again. Emitted once per refusal,
  /// however many CREDITs it took, and not at all once [`Session::send_item`] was called on the
  /// stream again, whether that ITEM was sent or refused.
  Unblocked {
    /// The call stream.
    stream: u64,
  },
  /// A call the client streams on, on `stream`, went from nothing to take to something: its first
  /// item since the last [`Taken::Pending`], or its END. The driver takes with [`Session::take_item`]
  /// until that answers [`Taken::Pending`] or [`Taken::Ended`]. One message raises at most one per
  /// call, however many ITEM frames it holds, and a call raises no more until
  /// [`Session::take_item`] has answered [`Taken::Pending`] (§8.3).
  Readable {
    /// The call stream, from [`Output::Call`].
    stream: u64,
  },
  /// The session is over. Emitted once, as the last output.
  Ended(Ending),
}

/// Why the authenticator refused a client (§7.5). The session answers with REJECT and the
/// matching code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthFailure {
  /// Missing, invalid or expired credentials: UNAUTHENTICATED.
  Unauthenticated,
  /// Credentials for a principal that may not connect: FORBIDDEN.
  Forbidden,
}

impl AuthFailure {
  const fn reject(self) -> (CloseCode, &'static str) {
    match self {
      Self::Unauthenticated => (CloseCode::Unauthenticated, "unauthenticated"),
      Self::Forbidden => (CloseCode::Forbidden, "forbidden"),
    }
  }
}

/// How a session ended (§13.4).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Ending {
  /// CLOSE was sent or received.
  Closed {
    /// The close code. A received code outside §15.1 is [`CloseCode::Internal`] (§15).
    code: CloseCode,
    /// The CLOSE `msg`.
    msg: Option<String>,
    /// The side that sent CLOSE.
    by: Side,
  },
  /// The server sent REJECT instead of WELCOME (§7.3).
  Rejected {
    /// The REJECT code.
    code: CloseCode,
    /// The REJECT `msg`.
    msg: String,
  },
  /// The transport closed or failed without CLOSE. Without resumption this ends the session.
  TransportLost,
}

/// The version and codec chosen from a HELLO (§7.2), announced in WELCOME.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Negotiated {
  /// The protocol major version.
  pub version: u64,
  /// The data-section codec.
  pub codec: Codec,
  /// The granted capabilities (§7.10), fixed for the life of the session.
  pub caps: Caps,
}

#[derive(Debug)]
enum State {
  AwaitHello {
    deadline: Instant,
  },
  Handshaking {
    deadline: Instant,
    hello: Box<Hello>,
    negotiated: Negotiated,
  },
  Established {
    hello: Box<Hello>,
    negotiated: Negotiated,
    ping_at: Instant,
    idle_at: Instant,
  },
  Ended,
}

#[derive(Debug)]
struct Calls {
  /// The stream IDs for this session.
  ids: StreamIds,
  /// The open calls by stream ID.
  open: HashMap<u64, OpenCall>,
  /// Armed unary call timers, earliest first. Each leaves the set when its call settles or expires.
  deadlines: BTreeSet<(Instant, u64)>,
  /// The streams whose queue's cut dropped an ITEM of the message being received, each once, in
  /// the order they first did, so their credit is granted once per message
  /// (`grant_dropped_of_message`). [`OpenCall::recorded`] says which calls are in it.
  dropped: Vec<u64>,
}

/// An open call: its state, and the credit of each direction (§6.4).
#[derive(Debug)]
struct OpenCall {
  /// The call state machine.
  call: CallState,
  /// When this call expires, or `None` if no timer was armed. Together with the stream ID,
  /// this instant is the key in [`Calls::deadlines`].
  deadline: Option<Instant>,
  /// The credit this side has for the ITEMs it sends.
  send: SendWindow,
  /// The credit this side gave for the ITEMs it receives.
  receive: ReceiveWindow,
  /// The ITEM data received and not yet taken, and the caller's END.
  queue: ItemQueue,
  /// The call is in [`Calls::dropped`] for the message being received: set when its cut first
  /// drops an ITEM there, cleared when the message's grants are made.
  recorded: bool,
}

impl Calls {
  fn new(local: Side) -> Self {
    Self {
      ids: StreamIds::new(local),
      open: HashMap::new(),
      deadlines: BTreeSet::new(),
      dropped: Vec::new(),
    }
  }

  /// Records that the queue's cut on `stream` dropped an ITEM of the message being received, once
  /// per stream and message, at the cost of one lookup however many calls are recorded.
  fn dropped_on(&mut self, stream: u64) {
    if let Some(open) = self.open.get_mut(&stream)
      && !std::mem::replace(&mut open.recorded, true)
    {
      self.dropped.push(stream);
    }
  }

  fn opened_by(&self, side: Side) -> u64 {
    let opened = self.open.keys().filter(|&&stream| ids::initiator(stream) == side).count();
    u64::try_from(opened).unwrap_or(u64::MAX)
  }

  fn settle(&mut self, stream: u64) {
    if self.open.get(&stream).is_some_and(|open| open.call.is_complete()) {
      if let Some(at) = self.open.remove(&stream).and_then(|open| open.deadline) {
        self.deadlines.remove(&(at, stream));
      }
      self.ids.close(stream);
    }
  }
}

/// The client's answer to a server call (§8.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
  /// RESULT: the call succeeded.
  Result(CallResult),
  /// ERROR: the call failed.
  Error(CallError),
}

/// Why [`Session::call`] made no call. Nothing was sent, so the caller reports it with `nx`
/// (§8.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallRefused {
  /// The session is not established, or has ended (§8.8).
  NotEstablished,
  /// The client was not granted `server-calls`; a CALL from the server would be a protocol
  /// error (§7.10).
  NotGranted,
  /// The session reached the client's `max_calls` (100 if omitted) or [`Config::max_server_calls`],
  /// or used up the server stream IDs (§6.5).
  TooManyCalls,
  /// The CALL is above the client's `max_frame` or the default header limit (§5.2, §5.4.1).
  TooLarge,
}

impl CallRefused {
  /// The status the caller reports: NOT_FOUND, FAILED_PRECONDITION or RESOURCE_EXHAUSTED.
  #[must_use]
  pub const fn code(self) -> StatusCode {
    match self {
      Self::NotEstablished => StatusCode::NotFound,
      Self::NotGranted => StatusCode::FailedPrecondition,
      Self::TooManyCalls | Self::TooLarge => StatusCode::ResourceExhausted,
    }
  }

  /// A message for the caller's local error.
  #[must_use]
  pub const fn msg(self) -> &'static str {
    match self {
      Self::NotEstablished => "the session has ended",
      Self::NotGranted => "the client was not granted server-calls",
      Self::TooManyCalls => "the session has reached its limit on open server calls",
      Self::TooLarge => "the CALL is above the client's max_frame or header limit",
    }
  }
}

/// What [`Session::take_item`] found on a call stream.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Taken {
  /// The next item the client sent, its data section as received, in the session codec. It may be
  /// empty, which no codec decodes.
  Item(Bytes),
  /// The client's END came and every item before it was taken. Every later take answers the same.
  Ended,
  /// Nothing is queued and no END came. [`Output::Readable`] says when to ask again.
  Pending,
  /// The call takes no items: none is open on the stream, the client does not stream on it, the
  /// client cancelled it (§8.5), the call is complete, or the session has not been established or
  /// has ended.
  Closed,
}

/// Why [`Session::send_item`] sent no ITEM. Nothing was queued, and the call is as it was, except
/// that [`ItemRefused::NoCredit`] arms one [`Output::Unblocked`] for the refused ITEM, which the
/// next [`Session::send_item`] on the call disarms, whether it sends its ITEM or refuses it as
/// [`ItemRefused::TooLarge`] or [`ItemRefused::NoCredit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ItemRefused {
  /// The session is not established or has ended, the stream holds no call the client opened, or
  /// the call takes no ITEM from this side: its shape does not stream to the caller, the caller
  /// cancelled it, or its END or ERROR is already sent (§6.3, §8.3, §8.5).
  #[error("the call takes no more items")]
  Closed,
  /// The ITEM frame is `length` bytes, above the client's `max_frame` or the default header limit,
  /// `limit` (§5.2, §5.4.1, §6.4). The call stays open, so a smaller item can still be sent.
  #[error("the ITEM frame is {length} bytes, above the client's limit of {limit}")]
  TooLarge {
    /// The frame's Length, or its header's length when only the header is too large.
    length: u64,
    /// The limit it is above.
    limit: u64,
  },
  /// The ITEM's data section is `length` bytes, more than the `limit` bytes of credit the client
  /// has left on the call (§6.4). It waits: [`Output::Unblocked`] says when to send it again, and
  /// the call stays open meanwhile.
  #[error("the ITEM data is {length} bytes, above the {limit} bytes of credit left")]
  NoCredit {
    /// The ITEM's data section length.
    length: u64,
    /// The credit left on the call.
    limit: u64,
  },
}

/// One server session.
#[derive(Debug)]
pub struct Session {
  local: Side,
  now: Instant,
  config: ValidConfig,
  limits: HeaderLimits,
  calls: Calls,
  state: State,
  outputs: VecDeque<Output>,
  urgent: usize,
}

impl Session {
  /// A server session on a WebSocket transport accepted at `now`. The handshake timer starts
  /// here, not at the first byte (§7.1).
  #[must_use]
  pub fn server(config: &ValidConfig, now: Instant) -> Self {
    Self {
      local: Side::Server,
      now,
      config: config.clone(),
      limits: config.header_limits(),
      calls: Calls::new(Side::Server),
      state: State::AwaitHello {
        deadline: now + config.0.handshake_timeout,
      },
      outputs: VecDeque::new(),
      urgent: 0,
    }
  }

  /// How many calls are open: opened by CALL and not complete yet (§6.3). Zero once the session ends.
  #[must_use]
  pub fn open_calls(&self) -> usize {
    self.calls.open.len()
  }

  /// Calls the client method `method` with `data`, the arguments already encoded as one array in
  /// the session codec, as a unary server call on the next server stream (§6.1, §8.8). `deadline`
  /// goes in the CALL for the client, in whole ms; enforcing it is the caller's, with
  /// [`Command::Cancel`] (§8.6). The answer comes as [`Output::Answered`] for the returned stream.
  ///
  /// # Errors
  ///
  /// [`CallRefused`] when the call cannot be made; nothing is sent then.
  pub fn call(&mut self, method: String, data: Bytes, deadline: Option<Duration>) -> Result<u64, CallRefused> {
    let State::Established { negotiated, .. } = &self.state else {
      return Err(CallRefused::NotEstablished);
    };
    if !negotiated.caps.contains(Capability::ServerCalls) {
      return Err(CallRefused::NotGranted);
    }
    let limit = self.peer_max_calls().min(self.config.0.max_server_calls);
    if self.calls.opened_by(self.local) >= limit {
      return Err(CallRefused::TooManyCalls);
    }
    let call = Frame::Call(Call {
      method,
      shape: 0,
      deadline: deadline.map(config::millis),
      meta: None,
      data,
    });
    if !self.fits(&call) {
      return Err(CallRefused::TooLarge);
    }
    let stream = self.calls.ids.open_next().ok_or(CallRefused::TooManyCalls)?;
    self.track(stream, CallState::new(Shape::Unary, Role::Caller), None);
    self.transmit_on(stream, &call);
    Ok(stream)
  }

  /// Refuses an undispatched CALL with ERROR and `nx` set (§8.4). The admission must come
  /// from this session. The driver owns one session per connection and never crosses sessions.
  /// An answered call or an ended session gets no further frame.
  ///
  /// A refusal above the peer's frame or header limit becomes RESOURCE_EXHAUSTED with
  /// `nx` still set. The handler never ran.
  pub fn refuse(&mut self, admission: Admission, status: ErrorStatus, msg: String, now: Instant) {
    self.now = now;
    let mut frame = Frame::Error(refusal(status, msg));
    if !self.fits(&frame) {
      let status = ErrorStatus::try_from(StatusCode::ResourceExhausted).expect("RESOURCE_EXHAUSTED is an error");
      frame = Frame::Error(refusal(status, "refusal too large".to_owned()));
    }
    self.finish_answer(admission.into_stream(), &frame);
  }

  /// Sends `data`, one stream element already encoded in the session codec, as ITEM on the call
  /// the client opened on `stream`, at `now` (§8.3). Items leave in the order they are sent, and
  /// [`Command::End`] or [`Command::Error`] ends the call after them.
  ///
  /// # Errors
  ///
  /// - [`ItemRefused::Closed`] when the call takes no ITEM: none is open on `stream`, its shape does
  ///   not stream to the caller, the caller cancelled it (§8.5), or it has its END or ERROR
  ///   already.
  /// - [`ItemRefused::TooLarge`] when the ITEM is above the client's `max_frame` or the default
  ///   header limit (§5.2, §6.4); the call stays open.
  /// - [`ItemRefused::NoCredit`] when its data section is more than the credit the client has left
  ///   on the call (§6.4); [`Output::Unblocked`] comes once a CREDIT covers it, unless `send_item`
  ///   is called on the call again first, and the call stays open. Only an ITEM that passed the two
  ///   checks above waits, so one above `max_frame` never does.
  ///
  /// Nothing is sent in any case. A call that takes an ITEM forgets any earlier refused one on every
  /// attempt, so [`Output::Unblocked`] only ever refers to the newest.
  pub fn send_item(&mut self, stream: u64, data: Bytes, now: Instant) -> Result<(), ItemRefused> {
    if !matches!(self.state, State::Established { .. }) || ids::initiator(stream) == self.local {
      return Err(ItemRefused::Closed);
    }
    let Some(mut call) = self.calls.open.get(&stream).map(|open| open.call) else {
      return Err(ItemRefused::Closed);
    };
    if !matches!(call.on_frame(Role::Callee, FrameType::Item), Ok(Step::Accepted)) {
      return Err(ItemRefused::Closed);
    }
    let length = u64::try_from(data.len()).unwrap_or(u64::MAX);
    let item = Frame::Item(Item { meta: None, data });
    let excess = self.excess(&item);
    let open = self.calls.open.get_mut(&stream).expect("found above");
    open.send.clear_blocked();
    if let Some((length, limit)) = excess {
      return Err(ItemRefused::TooLarge { length, limit });
    }
    if !open.send.admits(length) {
      open.send.block(length);
      let limit = open.send.remaining();
      return Err(ItemRefused::NoCredit { length, limit });
    }
    open.send.spend(length);
    open.call = call;
    self.now = now;
    self.transmit_on(stream, &item);
    Ok(())
  }

  /// Records that `bytes` of ITEM data received on `stream` were taken, at `now`: the consumption
  /// point of §6.4, reached through [`take_item`](Self::take_item) with the taken item's data
  /// length.
  ///
  /// The bytes are granted back with CREDIT once half the stream's initial credit is owed or
  /// nothing received is left untaken. Bytes beyond what was received and not yet taken are not
  /// granted. Ignored for a stream with no open call, or one on which the client sends no more
  /// ITEMs.
  fn consumed(&mut self, stream: u64, bytes: u64, now: Instant) {
    if !matches!(self.state, State::Established { .. }) {
      return;
    }
    let sender = self.peer_role(stream);
    let Some(open) = self.calls.open.get_mut(&stream).filter(|open| open.call.items_from(sender)) else {
      return;
    };
    if let Some(credit) = open.receive.consumed(bytes) {
      self.now = now;
      self.transmit_on(stream, &Frame::Credit(Credit { credit }));
    }
  }

  /// Takes the next item the client sent on the call on `stream`, at `now` (§8.3). The drivers of
  /// the calls the client streams on call it when [`Output::Readable`] says the call has something
  /// to take, and again until it answers [`Taken::Pending`].
  ///
  /// The item's data length is granted back with CREDIT once half the stream's initial credit is
  /// owed or nothing received is left untaken, never as ITEMs arrive, so a handler that stops
  /// taking items stops the client (§6.4). No CREDIT leaves for an item taken after the client's
  /// END, since the client sends no more ITEMs.
  ///
  /// Nothing else is sent. The session applies every frame of a received message before the
  /// driver takes anything, so an END or CANCEL behind the ITEMs in the same message is known by
  /// then.
  pub fn take_item(&mut self, stream: u64, now: Instant) -> Taken {
    if !matches!(self.state, State::Established { .. }) || ids::initiator(stream) == self.local {
      return Taken::Closed;
    }
    let Some(open) = self.calls.open.get_mut(&stream).filter(|open| open.call.takes_items()) else {
      return Taken::Closed;
    };
    match open.queue.take() {
      Take::Item(data) => {
        let length = u64::try_from(data.len()).unwrap_or(u64::MAX);
        self.consumed(stream, length, now);
        Taken::Item(data)
      }
      Take::Ended => Taken::Ended,
      Take::Pending => Taken::Pending,
    }
  }

  /// Whether the session has ended. Every later input is ignored.
  #[must_use]
  pub const fn is_ended(&self) -> bool {
    matches!(self.state, State::Ended)
  }

  /// The client's HELLO, once it has arrived and passed validation.
  #[must_use]
  pub fn hello(&self) -> Option<&Hello> {
    match &self.state {
      State::Handshaking { hello, .. } | State::Established { hello, .. } => Some(hello),
      State::AwaitHello { .. } | State::Ended => None,
    }
  }

  /// The version, codec and capabilities chosen from the client's HELLO.
  #[must_use]
  pub const fn negotiated(&self) -> Option<&Negotiated> {
    match &self.state {
      State::Handshaking { negotiated, .. } | State::Established { negotiated, .. } => Some(negotiated),
      State::AwaitHello { .. } | State::Ended => None,
    }
  }

  /// When the driver must feed [`Input::Timeout`], or `None` when no timer is running.
  #[must_use]
  pub fn poll_timeout(&self) -> Option<Instant> {
    match self.state {
      State::AwaitHello { deadline } | State::Handshaking { deadline, .. } => Some(deadline),
      State::Established { ping_at, idle_at, .. } => {
        let next = ping_at.min(idle_at);
        Some(self.calls.deadlines.first().map_or(next, |&(at, _)| next.min(at)))
      }
      State::Ended => None,
    }
  }

  /// Applies one input that arrived at `now`. Drain [`poll_output`](Self::poll_output) and read
  /// [`poll_timeout`](Self::poll_timeout) afterwards.
  pub fn handle_input(&mut self, input: Input, now: Instant) {
    if self.is_ended() {
      return;
    }
    self.now = now;
    let expired = matches!(self.state, State::AwaitHello { deadline } | State::Handshaking { deadline, .. } if now >= deadline);
    let idle = matches!(self.state, State::Established { idle_at, .. } if now >= idle_at);
    match input {
      Input::TransportLost => self.end(Ending::TransportLost),
      Input::TextMessage => self.fail(&ProtocolError::TextMessage),
      Input::MessageTooLarge => self.fail(&ProtocolError::MessageTooLarge),
      Input::Command(Command::Close { code, msg }) => self.close(code, msg),
      Input::Command(Command::Result { stream, data }) => {
        self.answer(stream, &Frame::Result(CallResult { meta: None, data }));
      }
      Input::Command(Command::End { stream }) => self.answer(stream, &Frame::End(End { meta: None })),
      Input::Command(Command::Error {
        stream,
        code,
        msg,
        meta,
        detail,
      }) => {
        let error = CallError {
          meta,
          data: detail,
          ..call_error(code, msg)
        };
        self.answer(stream, &Frame::Error(error));
      }
      Input::Command(Command::Notify { method, data }) => self.notify(method, data),
      Input::Command(Command::Cancel { stream }) => self.cancel(stream),
      Input::Message(_) | Input::Timeout | Input::Authenticated { .. } | Input::AuthFailed(_) if expired => {
        self.close(CloseCode::HandshakeTimeout, None);
      }
      Input::Timeout if idle => self.close(CloseCode::IdleTimeout, None),
      Input::Message(message) => {
        self.receive(message);
        self.send_due_ping();
      }
      Input::Authenticated { session, user } => self.welcome(&session, user),
      Input::AuthFailed(failure) => {
        if let State::Handshaking { .. } = self.state {
          let (code, msg) = failure.reject();
          self.reject(code, msg);
        }
      }
      Input::Timeout => self.send_due_ping(),
    }
    if matches!(self.state, State::Established { .. }) {
      self.expire_calls();
    }
  }

  fn expire_calls(&mut self) {
    while let Some(&(at, stream)) = self.calls.deadlines.first()
      && at <= self.now
    {
      self.calls.deadlines.pop_first();
      self.outputs.push_back(Output::DeadlineExceeded { stream });
    }
  }

  /// The next output, or `None` when there is nothing to do until the next input.
  pub fn poll_output(&mut self) -> Option<Output> {
    self.urgent = self.urgent.saturating_sub(1);
    self.outputs.pop_front()
  }

  fn send_due_ping(&mut self) {
    if matches!(self.state, State::Established { ping_at, .. } if self.now >= ping_at) {
      self.transmit(&Frame::Ping {
        data: Heartbeat::default(),
      });
    }
  }

  fn receive(&mut self, message: Bytes) {
    self.receive_frames(message);
    self.grant_dropped_of_message();
  }

  fn receive_frames(&mut self, message: Bytes) {
    if let State::Established { idle_at, .. } = &mut self.state {
      *idle_at = self.now + self.config.0.idle_timeout;
    }
    let frames = match envelope::decode_message(message, self.config.0.max_frame) {
      Ok(frames) => frames,
      Err(error) => return self.fail(&error),
    };
    for ws_frame in frames {
      if ws_frame.frame.frame_type == u8::from(FrameType::Call)
        && ws_frame.stream_id != CONTROL
        && matches!(self.state, State::Established { .. })
        && self.calls_full()
      {
        self.refuse_beyond_max_calls(ws_frame.stream_id);
        if self.is_ended() {
          return;
        }
        continue;
      }
      let frame = match Frame::from_raw(&ws_frame.frame, &self.limits) {
        Ok(frame) => frame,
        Err(error) => {
          let error = ProtocolError::from(error);
          let fatal = matches!(error.outcome(), Outcome::SessionFatal(_));
          if !fatal && matches!(self.state, State::AwaitHello { .. }) {
            return self.fail(&ProtocolError::FrameTypeNotAllowed);
          }
          self.fail(&error);
          if self.is_ended() {
            return;
          }
          continue;
        }
      };
      let on_control = ws_frame.stream_id == CONTROL;
      match (&self.state, frame) {
        (State::AwaitHello { deadline }, Frame::Hello(mut hello)) if on_control => {
          if hello.versions.is_empty() || hello.codecs.is_empty() {
            return self.fail(&ProtocolError::InvalidHeaderField);
          }
          let caps = Caps::grant(hello.caps.as_deref());
          if hello.resume.is_some() && !caps.contains(Capability::Resume) {
            return self.reject(CloseCode::ResumeFailed, "unknown session");
          }
          let version = negotiate::version(&hello.versions, &self.config.0.versions);
          let codec = negotiate::codec(&hello.codecs, &self.config.0.codecs);
          let (Some(version), Some(codec)) = (version, codec) else {
            return self.reject(CloseCode::UnsupportedVersion, "no common protocol version or codec");
          };
          if self.config.0.contract_policy == ContractPolicy::Strict && self.contract_mismatch(&hello).is_some() {
            return self.reject(CloseCode::ContractMismatch, "contract mismatch");
          }
          let auth = hello.auth.take();
          self.state = State::Handshaking {
            deadline: *deadline,
            hello: Box::new(hello),
            negotiated: Negotiated { version, codec, caps },
          };
          self.outputs.push_back(Output::Authenticate { auth });
        }
        (State::Handshaking { .. } | State::Established { .. }, Frame::Close(close)) if on_control => {
          return self.peer_closed(close);
        }
        (State::Established { .. }, Frame::Ping { data }) if on_control => self.transmit(&Frame::Pong { data }),
        (State::Established { .. }, Frame::Pong { .. }) if on_control => {}
        (State::AwaitHello { .. }, _)
        | (State::Handshaking { .. } | State::Established { .. }, Frame::Hello(_) | Frame::Close(_))
        | (State::Established { .. }, Frame::Ping { .. } | Frame::Pong { .. }) => {
          return self.fail(&ProtocolError::FrameTypeNotAllowed);
        }
        (State::Handshaking { .. }, _) => {}
        (State::Established { negotiated, .. }, frame) => {
          if let Err(error) = caps::check(&negotiated.caps, &frame, self.local.peer()) {
            return self.fail(&error);
          }
          match frame {
            frame if !on_control => {
              self.on_call_stream(ws_frame.stream_id, frame);
              if self.is_ended() {
                return;
              }
            }
            Frame::Notify(notify) => self.outputs.push_back(Output::Notify { notify }),
            Frame::Credit(_) => {
              if let Err(error) = stream::check(FrameType::Credit, Origin::Control(self.local.peer()), Binding::WebSocket) {
                return self.fail(&error);
              }
            }
            _ => {}
          }
        }
        (State::Ended, _) => return,
      }
    }
  }

  fn welcome(&mut self, session: &SessionId, user: Option<UserId>) {
    let (hello, negotiated) = match std::mem::replace(&mut self.state, State::Ended) {
      State::Handshaking { hello, negotiated, .. } => (hello, negotiated),
      other => {
        self.state = other;
        return;
      }
    };
    let welcome = Frame::Welcome(Welcome {
      version: negotiated.version,
      codec: negotiated.codec.name().to_owned(),
      caps: negotiated.caps.names().map(str::to_owned).collect(),
      session: session.as_str().to_owned(),
      token: None,
      limits: self.config.limits(),
      hb: self.config.heartbeat_ms(),
      idle: self.config.idle_ms(),
      resume_window: None,
      contract: self.config.0.contract.map(|server| server.bytes()),
      user: user.as_ref().map(|id| id.as_str().to_owned()),
      resumed: None,
      ack: None,
      lost: None,
      transports: None,
    });
    let mismatch = self.contract_mismatch(&hello);
    self.state = State::Established {
      hello,
      negotiated,
      ping_at: self.now,
      idle_at: self.now + self.config.0.idle_timeout,
    };
    self.outputs.push_back(Output::Established {
      session: session.clone(),
      user,
    });
    self.outputs.extend(mismatch);
    self.transmit(&welcome);
    self.urgent = self.outputs.len();
  }

  fn contract_mismatch(&self, hello: &Hello) -> Option<Output> {
    let server = self.config.0.contract?;
    let client = hello.contract.map(Fingerprint::new);
    (client != Some(server)).then_some(Output::ContractMismatch { client, server })
  }

  fn fail(&mut self, error: &ProtocolError) {
    if let Outcome::SessionFatal(code) = error.outcome() {
      self.close(code, None);
    }
  }

  fn peer_closed(&mut self, close: Close) {
    self.outputs.retain(|output| !matches!(output, Output::Transmit(_)));
    self.urgent = 0;
    let code = CloseCode::from_u64_lossy(close.code);
    self.outputs.push_back(Output::CloseTransport {
      code,
      reason: close.msg.clone().unwrap_or_default(),
    });
    self.end(Ending::Closed {
      code,
      msg: close.msg,
      by: self.local.peer(),
    });
  }

  fn close(&mut self, code: CloseCode, msg: Option<String>) {
    self.outputs.truncate(self.urgent);
    let close = Frame::Close(Close {
      code: u64::from(code),
      msg: msg.clone(),
    });
    self.transmit(&close);
    self.outputs.push_back(Output::CloseTransport {
      code,
      reason: msg.clone().unwrap_or_default(),
    });
    self.end(Ending::Closed {
      code,
      msg,
      by: self.local,
    });
  }

  fn reject(&mut self, code: CloseCode, msg: &str) {
    let reject = Frame::Reject(Reject {
      code: u64::from(code),
      msg: msg.to_owned(),
      retry: None,
    });
    self.transmit(&reject);
    self.outputs.push_back(Output::CloseTransport {
      code,
      reason: msg.to_owned(),
    });
    self.end(Ending::Rejected {
      code,
      msg: msg.to_owned(),
    });
  }

  fn on_call_stream(&mut self, stream: u64, frame: Frame) {
    let Some(frame_type) = frame.frame_type() else {
      return;
    };
    match (self.calls.ids.receive(stream, frame_type), frame) {
      (Err(error), _) => self.fail(&error),
      (Ok(Admitted::Opened), Frame::Call(call)) => self.open_call(stream, call),
      (Ok(_), frame) => {
        let sender = self.peer_role(stream);
        let step = self
          .calls
          .open
          .get_mut(&stream)
          .map_or(Ok(Step::Ignored), |open| open.call.on_frame(sender, frame_type));
        self.calls.settle(stream);
        match (step, frame) {
          (Ok(Step::Accepted), _) if frame_type == FrameType::Cancel => self.cancelled(stream),
          (Ok(Step::Accepted), Frame::Result(result)) => {
            let answer = Answer::Result(result);
            self.outputs.push_back(Output::Answered { stream, answer });
          }
          (Ok(Step::Accepted), Frame::Error(error)) => {
            let answer = Answer::Error(error);
            self.outputs.push_back(Output::Answered { stream, answer });
          }
          (Ok(Step::Accepted), Frame::Credit(credit)) => self.credit(stream, credit.credit),
          (Ok(Step::Accepted), Frame::Item(item)) => self.received(stream, &item),
          (Ok(Step::Accepted), Frame::End(_)) => {
            self.queued(stream, ItemQueue::end);
          }
          (Ok(_), _) => {}
          (Err(error), _) => self.fail(&error),
        }
      }
    }
  }

  /// Drops what the caller left queued on `stream` and tells the driver, unless the CANCEL also
  /// completed the call, which is gone then (§6.3).
  fn cancelled(&mut self, stream: u64) {
    if let Some(open) = self.calls.open.get_mut(&stream) {
      open.queue.clear();
      self.outputs.push_back(Output::Cancelled { stream });
    }
  }

  fn open_call(&mut self, stream: u64, call: Call) {
    let shape = Shape::try_from(call.shape).unwrap_or(Shape::ClientStream);
    let mut deadline = None;
    if shape == Shape::Unary
      && let Some(duration) = self.config.call_deadline(call.deadline)
      && let Some(at) = self.now.checked_add(duration)
    {
      deadline = Some(at);
      self.calls.deadlines.insert((at, stream));
    }
    self.track(stream, CallState::new(shape, Role::Callee), deadline);
    self.outputs.push_back(Output::Call {
      stream,
      call,
      admission: Admission::new(stream),
    });
  }

  /// Opens `call` on `stream` with the starting credit of each direction: toward the client from
  /// its HELLO `window` and `max_frame`, toward this server from its own (§6.4).
  fn track(&mut self, stream: u64, call: CallState, deadline: Option<Instant>) {
    let credit = initial_credit(self.config.0.window, self.config.0.max_frame);
    let open = OpenCall {
      call,
      deadline,
      send: SendWindow::new(initial_credit(self.peer_window(), self.peer_max_frame())),
      receive: ReceiveWindow::new(credit),
      queue: ItemQueue::new(credit),
      recorded: false,
    };
    self.calls.open.insert(stream, open);
  }

  /// Applies a CREDIT of `credit` bytes the client sent on `stream`, if this side still sends ITEMs
  /// there; otherwise it changes nothing (§6.4).
  fn credit(&mut self, stream: u64, credit: u64) {
    let role = self.peer_role(stream).peer();
    let Some(open) = self.calls.open.get_mut(&stream).filter(|open| open.call.items_from(role)) else {
      return;
    };
    match open.send.grant(credit) {
      Ok(true) => self.outputs.push_back(Output::Unblocked { stream }),
      Ok(false) => {}
      Err(error) => self.fail(&error),
    }
  }

  /// Counts an ITEM the client sent on `stream` against the credit this side gave, then queues
  /// its data for [`take_item`](Self::take_item) (§6.4), or, behind a queue's cut, records the
  /// stream so the message's dropped bytes are granted back together once it is applied
  /// (`grant_dropped_of_message`). Nothing is queued once the count failed.
  /// Only the client's ITEMs reach here: a server call is unary, so the shape refuses the
  /// client's ITEM on it before this runs.
  fn received(&mut self, stream: u64, item: &Item) {
    let length = u64::try_from(item.data.len()).unwrap_or(u64::MAX);
    let counted = self
      .calls
      .open
      .get_mut(&stream)
      .map_or(Ok(()), |open| open.receive.receive(length));
    match counted {
      Ok(()) => {
        if self.queued(stream, |queue| queue.push(&item.data)) == Some(false) {
          self.calls.dropped_on(stream);
        }
      }
      Err(error) => self.fail(&error),
    }
  }

  /// Grants back, once per call, the credit of the items the queue's cut dropped in the message
  /// just applied (`grant_dropped`), so a message of N dropped ITEMs earns one CREDIT, not N.
  fn grant_dropped_of_message(&mut self) {
    let mut streams = std::mem::take(&mut self.calls.dropped);
    for &stream in &streams {
      if let Some(open) = self.calls.open.get_mut(&stream) {
        open.recorded = false;
      }
      self.grant_dropped(stream);
    }
    streams.clear();
    self.calls.dropped = streams;
  }

  /// Grants back the credit of the items the queue's cut dropped on `stream`, once this side has
  /// closed the response half with END: nothing will take them, and a caller still sending must
  /// not stall (§6.3, §6.4). While the response half is open they stay owed, as on a client
  /// stream, whose cut item fails the call when it is taken. After RESULT or ERROR nothing is
  /// granted: the call is complete, so the caller sends no more ITEMs and no credit applies.
  fn grant_dropped(&mut self, stream: u64) {
    let Some(open) = self.calls.open.get_mut(&stream).filter(|open| !open.call.response_open()) else {
      return;
    };
    let dropped = open.queue.take_dropped();
    self.consumed(stream, dropped, self.now);
  }

  /// Applies `change` to the queue of `stream`, and raises [`Output::Readable`] when it took the
  /// call from nothing to take to something. Answers what `change` did, or `None` for a stream
  /// with no open call.
  fn queued<R>(&mut self, stream: u64, change: impl FnOnce(&mut ItemQueue) -> R) -> Option<R> {
    let open = self.calls.open.get_mut(&stream)?;
    let waiting = open.queue.is_pending();
    let changed = change(&mut open.queue);
    if waiting && !open.queue.is_pending() {
      self.outputs.push_back(Output::Readable { stream });
    }
    Some(changed)
  }

  /// The client's role on `stream`: the sender of every frame this side receives there.
  fn peer_role(&self, stream: u64) -> Role {
    if ids::initiator(stream) == self.local {
      Role::Callee
    } else {
      Role::Caller
    }
  }

  fn calls_full(&self) -> bool {
    self.calls.opened_by(Side::Client) >= self.config.0.max_calls
  }

  fn cancel(&mut self, stream: u64) {
    if ids::initiator(stream) == self.local
      && let Some(open) = self.calls.open.get_mut(&stream)
      && matches!(open.call.on_frame(Role::Caller, FrameType::Cancel), Ok(Step::Accepted))
    {
      self.transmit_on(stream, &Frame::Cancel(Cancel { msg: None }));
    }
  }

  fn refuse_beyond_max_calls(&mut self, stream: u64) {
    match self.calls.ids.receive(stream, FrameType::Call) {
      Err(error) => self.fail(&error),
      Ok(_) => {
        self.track(stream, CallState::new(Shape::ClientStream, Role::Callee), None);
        let status = ProtocolError::CallAboveMaxCalls
          .outcome()
          .per_call_status()
          .expect("a call above max_calls fails only that call");
        self.refuse(Admission::new(stream), status, "too many open calls".to_owned(), self.now);
      }
    }
  }

  fn notify(&mut self, method: String, data: Bytes) {
    if !matches!(self.state, State::Established { .. }) {
      return;
    }
    let notify = Frame::Notify(Notify {
      method: method.clone(),
      meta: None,
      sequencing: Sequencing::default(),
      data,
    });
    match self.excess(&notify) {
      None => self.transmit(&notify),
      Some((length, limit)) => self.outputs.push_back(Output::NotifyTooLarge { method, length, limit }),
    }
  }

  fn fits(&self, frame: &Frame) -> bool {
    self.excess(frame).is_none()
  }

  fn excess(&self, frame: &Frame) -> Option<(u64, u64)> {
    let (length, max_frame) = (frame.payload_length().unwrap_or(u64::MAX), self.peer_max_frame());
    let header = u64::try_from(frame.header_length()).unwrap_or(u64::MAX);
    let max_header = u64::try_from(peer_max_header()).unwrap_or(u64::MAX);
    if length > max_frame {
      Some((length, max_frame))
    } else {
      (header > max_header).then_some((header, max_header))
    }
  }

  fn answer(&mut self, stream: u64, frame: &Frame) {
    let too_large;
    let frame = if self.fits(frame) {
      frame
    } else {
      too_large = Frame::Error(call_error(
        StatusCode::ResourceExhausted,
        "answer above the client's max_frame or header limit".to_owned(),
      ));
      &too_large
    };
    self.finish_answer(stream, frame);
  }

  fn finish_answer(&mut self, stream: u64, frame: &Frame) {
    if let (Some(open), Some(frame_type)) = (self.calls.open.get_mut(&stream), frame.frame_type())
      && open.call.on_frame(Role::Callee, frame_type).is_ok()
    {
      self.grant_dropped(stream);
      self.calls.settle(stream);
      self.transmit_on(stream, frame);
    }
  }

  fn peer_max_frame(&self) -> u64 {
    self
      .hello()
      .and_then(|hello| hello.limits.as_ref())
      .and_then(|limits| limits.max_frame)
      .unwrap_or(envelope::DEFAULT_MAX_FRAME)
  }

  fn peer_window(&self) -> u64 {
    self
      .hello()
      .and_then(|hello| hello.limits.as_ref())
      .and_then(|limits| limits.window)
      .unwrap_or(config::DEFAULT_WINDOW)
  }

  fn peer_max_calls(&self) -> u64 {
    self
      .hello()
      .and_then(|hello| hello.limits.as_ref())
      .and_then(|limits| limits.max_calls)
      .unwrap_or(config::DEFAULT_MAX_CALLS)
  }

  fn transmit(&mut self, frame: &Frame) {
    self.transmit_on(CONTROL, frame);
  }

  fn transmit_on(&mut self, stream: u64, frame: &Frame) {
    let mut message = BytesMut::new();
    varint::encode(stream, &mut message).expect("stream IDs come from varints, so they fit one");
    if frame.encode(&mut message).is_ok() {
      let output = Output::Transmit(message.freeze());
      if matches!(frame, Frame::Ping { .. } | Frame::Pong { .. } | Frame::Close(_)) {
        self.outputs.insert(self.urgent, output);
        self.urgent += 1;
      } else {
        self.outputs.push_back(output);
      }
      if let State::Established { ping_at, .. } = &mut self.state {
        *ping_at = self.now + self.config.0.heartbeat;
      }
    }
  }

  fn end(&mut self, ending: Ending) {
    self.calls = Calls::new(self.local);
    self.state = State::Ended;
    self.outputs.push_back(Output::Ended(ending));
  }
}

/// The client's header limit: HELLO does not carry one, so it is the §5.4.1 default, whatever
/// limit this session reads headers with.
fn peer_max_header() -> usize {
  HeaderLimits::default().max_size
}

fn refusal(status: ErrorStatus, msg: String) -> CallError {
  CallError {
    nx: Some(true),
    ..call_error(status.into(), msg)
  }
}

fn call_error(code: StatusCode, msg: String) -> CallError {
  let code = if code == StatusCode::Ok { StatusCode::Internal } else { code };
  CallError {
    code: u64::from(code),
    msg,
    nx: None,
    meta: None,
    data: Bytes::new(),
  }
}

#[cfg(test)]
mod tests;
