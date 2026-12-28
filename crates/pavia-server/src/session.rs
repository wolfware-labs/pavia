//! The task that drives one [`pavia_proto::session::Session`] over a WebSocket [`Transport`].
//!
//! [`run`] feeds every received message, transport event, [`Command`] sent through the session's
//! [`Handle`] and answer of a method handler into the session and carries out its outputs in
//! order: a CLOSE frame is flushed before the transport closes (§7.7). It returns the session's
//! [`Ending`], so each session reports its end exactly once (§13.4), and leaves the connection
//! to [`Transport::linger`] on a task of its own, so the peer reads the close before the
//! connection drops.

use std::collections::HashMap;
use std::error::Error;
use std::future::Future;
use std::io;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use futures_util::FutureExt;
use pavia_codec::ErrorKind;
use pavia_contract::schema::{Type, Types};
use pavia_proto::caps::Capability;
use pavia_proto::data::{self, Codec, DataLimits, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::frame::{Auth, Call, Meta, MetaValue};
use pavia_proto::registry::{CloseCode, StatusCode};
use pavia_proto::session::{Admission, Command, Config as SessionConfig, Ending, Input, ItemRefused, Output, Session, Taken};
use pavia_proto::session_id::SessionId;
use pavia_proto::stream::Shape;
use pavia_proto::user_id::{MAX_USER_ID_BYTES, UserId};
use tokio::sync::mpsc;
use tokio::task::{self, AbortHandle, JoinError, JoinSet};
use tokio::time::{Instant, sleep_until};

use crate::auth::{AuthFailure, Authenticator, Authorizer, Principal, RequestContext};
use crate::manifest::manifest_shape;
use crate::methods::{
  Accepts, ClientMethods, Delivered, EndpointContext, Finished, Handler, HandlerContext, HandlerError, InputState, ItemFailure,
  Kind, MethodEntry, MethodName, MethodRegistry, Running, Typing, Undeclared, Yielded, Yields, encode,
};
use crate::service::Services;
use crate::session_id;
use crate::sessions::{self, Handle, Inbox, Queued, Registration, Registry, Welcomed};
use crate::websocket::{CLOSE_FLUSH, Inbound, Received, Transport, TransportError};

mod failures;
mod lane;
mod outgoing;

use failures::{Caught, Failure, FailureLog, Fault, Scope, drop_or_forget, dropped, report_authentication};
use lane::Lane;
use outgoing::Outgoing;

const QUEUE_OVERFLOW: Input = Input::Command(Command::Close {
  code: CloseCode::SlowConsumer,
  msg: None,
});

type Authentication = Result<Principal, AuthFailure>;
type Authenticating<'a> = Caught<'a, Result<Authentication, Fault>>;

#[derive(Default)]
struct PendingRequest(Option<RequestContext>);

impl PendingRequest {
  async fn authenticate(mut self, authenticator: &impl Authenticator, auth: Option<Auth>) -> Result<Authentication, Fault> {
    let context = self.0.as_ref().expect("authentication owns the upgrade request");
    let result = authenticator.authenticate(auth.as_ref(), context).await;
    self.release()?;
    Ok(result)
  }

  fn release(&mut self) -> Result<(), Fault> {
    if let Some(context) = self.0.take() {
      dropped(context).map_err(|payload| Fault::panic(Failure::RequestDropPanic, payload))?;
    }
    Ok(())
  }
}

impl Drop for PendingRequest {
  fn drop(&mut self) {
    if std::thread::panicking() {
      drop_or_forget(self.0.take());
    } else if let Err(fault) = self.release() {
      report_authentication(&fault);
    }
  }
}

/// Runs a server session on `transport` until it ends.
///
/// The session joins `registry` once its WELCOME is written and leaves when it ends, before
/// the final writes (§13.4). The application reaches it through [`Registry::get`] in between.
/// Before WELCOME nothing can reach it (§14), and a session whose WELCOME cannot be written never
/// joins.
///
/// Each CALL from the client runs the server method of that name from `services` on a task of its
/// own, so a slow handler holds up no other call, and its value goes back as RESULT (§8.2, §8.4).
/// A unary client call's deadline runs from receipt (§8.6). The server applies
/// [`SessionConfig::default_deadline`] and [`SessionConfig::max_deadline`]. At expiry the
/// server aborts the handler task and answers DEADLINE_EXCEEDED once the future has been
/// dropped. A CANCEL before the answer takes precedence (§8.5). A handler must yield for
/// the abort to take effect. Work it spawned or moved to a blocking task keeps running
/// unless the handler ties that work to the call.
///
/// Before the handler runs, the callee checks of §8.2 run in order and the first that fails
/// answers ERROR with `nx`: more than `max_calls` calls open (RESOURCE_EXHAUSTED, checked by the
/// session), an unknown method (UNIMPLEMENTED), a NOTIFY method or a shape other than the method's
/// (INVALID_ARGUMENT), arguments that are not an array in the session codec within the
/// configured `max_depth` and `max_decoded`, a wrong argument count or, with capability `idempotency`, a
/// `pavia-idempotency-key` above 128 bytes (INVALID_ARGUMENT), and last `authorizer`, on the
/// call's task (UNAUTHENTICATED for an anonymous session, PERMISSION_DENIED otherwise). An
/// authorizer panic answers INTERNAL with `nx`. Once the handler starts, no answer carries `nx`.
/// A call whose shape the method's handler does not serve is answered UNIMPLEMENTED with `nx` right after
/// the shape check. A client-stream handler reads the caller's items in order.
/// Each read asks the session for the next item. The session takes that item out of
/// the call's queue and grants the caller's credit back
/// (§6.4), so a handler that stops taking items stops the caller once its starting credit is spent.
/// The item is decoded on the handler's task in the session codec within the configured
/// `max_depth` and `max_decoded`. The handler's return answers the call, early or not: an early RESULT or ERROR frees
/// the call's `max_calls` slot and its queue, and the ITEMs and END still in flight are ignored. An
/// ITEM that fails to decode or exceeds a conversion limit answers INVALID_ARGUMENT without
/// a log entry. Other Rust conversion failures are logged and answer INTERNAL. Either failure
/// stops the handler and decides the answer without `nx` even if the handler ignores the error
/// (§8.10). Handler panics, including panics on drop, are logged independently. Cancellation
/// and deadline expiry take precedence. A server-stream handler sends items to the session.
/// The session sends each ITEM in order or refuses it to the
/// handler, sending nothing, when it does not encode or is above the client's `max_frame` (§6.4,
/// §12.3), and the call stays open. Its return ends the call with END after the last item, or with
/// ERROR as a unary handler's error would (§8.3). An item the client's credit on the call does not
/// cover waits in the session, its `send` still pending, and goes out once a CREDIT covers it
/// (§6.4); nothing times the wait out until a deadline bounds the call (#91), so a handler
/// should not hold pooled resources while sending an item. A waiting item whose call is cancelled
/// or answered, or whose `send` was already dropped when the credit covers it, is never sent; a
/// `send` dropped while that credit arrives may still have its item sent. A handler's
/// [`StatusError`](crate::methods::StatusError) is answered as
/// given, with its `meta`, and with its detail when the method declares an error type; otherwise the
/// detail is dropped and logged, and ERROR carries an empty data section (§8.4).
///
/// An unexpected handler error, an application panic or an encoding failure (§12.3) produces
/// an INTERNAL answer. The client gets the configured generic message. In development
/// mode it gets the error's own text or the panic text, cut at a
/// character boundary within [`SessionConfig::MAX_INTERNAL_ERROR_MESSAGE`] bytes (§8.4, §14).
/// A non-text panic payload reads as `the panic payload is not text`.
///
/// In both modes the log joins an error and its sources with `: `, then cuts and escapes
/// that text or the panic text using the same byte limit. For each method and failure kind
/// (authorizer panic, handler panic, unexpected error, encoding failure or server panic),
/// the session logs five failures and one final notice. It counts calls and notifications
/// separately. Each call still gets its answer.
///
/// A bidirectional handler uses both streams. It takes the caller's items and sends its
/// own, and the two halves of the call close independently. Its `Ok(())` sends END and closes only
/// the response half; the call stays open, holding its `max_calls` slot, until the caller's END or
/// CANCEL (§6.3). The caller's items the handler did not take, those queued at that END and those
/// arriving later, are discarded and their credit granted back, so a caller that is still sending
/// is never stalled: at most three CREDITs for those queued at the END, which go out before it, and
/// at most three for each later message, never more than one per ITEM. A caller that sends one
/// ITEM per message gets one CREDIT per message. Items behind an empty ITEM, which the session
/// drops, are granted back the same way. An error ends the call with ERROR at once, frees its slot
/// and its queue, and the caller's items and END still in flight are ignored. A handler that
/// dropped its input stream while it runs takes nothing more, and the caller stalls at its starting
/// credit until the handler returns (§6.4). An item that does not decode answers
/// ERROR INVALID_ARGUMENT after the items the handler already sent, and a CANCEL before the
/// handler's END answers CANCELLED.
/// A handler can notify the client through its
/// [`HandlerContext`] while it runs: each NOTIFY goes out on the control stream in the order the
/// handler sent it, with nothing ordering it against the call's answer (§8.9, §9.1). The
/// application calls a method of the client through the session's [`Handle`], or a handler through
/// its context: the call goes out on the next odd stream and waits for the client's answer, and a
/// call still waiting when the session ends fails with UNAVAILABLE (§8.8). A call or notification
/// to a client method `services` does not declare as a method of that kind, or with another number
/// of arguments than its declared params, is refused before anything is sent: the call fails with
/// `nx`, UNIMPLEMENTED for an undeclared name and INVALID_ARGUMENT for a method declared as a
/// notification or a wrong count, as a callee answers them (§8.2), and UNIMPLEMENTED for a method
/// declared with a streaming shape, since server calls go out unary; the notification is dropped
/// with a warning with the session ID, the method and the reason. That holds for a
/// [`Command::Notify`] sent through the [`Handle`] too, and for one whose data is not an array in
/// the session codec within the client's limits.
/// When the session decides to end, it aborts its running handlers, releases queued items and
/// refuses new commands through its [`Handle`] before it writes its final frames.
/// A CANCEL from the client on a call not answered yet drops that call's handler, and once it is
/// dropped the call is answered ERROR CANCELLED in place of whatever the handler returned; a
/// failure it had already hit is still logged (§8.5).
/// A NOTIFY on the control stream runs its `notify` method and is never answered: an unknown
/// method, a `call` method, arguments that do not fit, a refusal by the authorizer or a failing
/// handler is logged with the session ID and the method and dropped. Notification handlers run one
/// at a time, in delivery order, each after the previous one has completed (§9.1, §9.2).
///
/// When the session's configuration names a contract fingerprint and the client's HELLO carries
/// another one, or none, the session goes on and the mismatch is logged as a warning with the
/// session ID and both fingerprints in hex (§7.2).
///
/// `authenticator` runs once, after HELLO (§7.5). The transport keeps being read while it runs,
/// so a CLOSE, a transport loss or the handshake deadline still ends the session. When it
/// accepts, the session gets a new ID and sends WELCOME; if the operating system cannot supply
/// the ID's randomness, the session closes with INTERNAL instead.
/// An authenticator panic is logged and closes the session with INTERNAL before registration.
/// If the authenticator panics as the session ends, the session logs the panic and keeps
/// its original close reason. The application remains responsible for shared state, including
/// state in the authenticator and authorizer.
///
/// The session takes the request context from the transport and releases it when authentication
/// ends, before WELCOME or REJECT. A panic while dropping the context is logged as
/// `request context drop panicked`, unless an authenticator panic is already being handled; then
/// only the authenticator's panic is logged. The session closes with INTERNAL when the drop
/// follows an authenticator that returned, whatever it answered, or that panicked while running.
/// In every other ending the session ends as it would have without the drop panic: with
/// HANDSHAKE_TIMEOUT at the handshake deadline, with the close code of a bad HELLO, or with no
/// close frame when the connection is lost.
///
/// When a deadline has passed and a whole message is already readable, the message goes in
/// first: a late poll of this task is not the peer's silence. Past the idle deadline, a waiting
/// message moves it instead of ending the session with IDLE_TIMEOUT, and a waiting CLOSE is
/// mirrored. Past the handshake deadline the session still closes with HANDSHAKE_TIMEOUT
/// (§7.1). The handshake deadline also bounds the write of WELCOME. A stalled WELCOME never
/// registers the session. If the socket drains during the closing writes, the peer can still
/// receive the buffered WELCOME followed by CLOSE HANDSHAKE_TIMEOUT.
///
/// After WELCOME, each write gets its own slow-consumer grace period, including the PONG
/// owed for a WebSocket PING (§4.3, §13.5). A stalled write ends the session with SLOW_CONSUMER.
/// A batch of writes can delay the idle check by one grace period per write. A sender that
/// waits one grace period for command or call queue space requests a SLOW_CONSUMER close.
/// The final frames and WebSocket close then share one second.
///
/// At or past a call deadline the session applies the input before expiring calls,
/// so an answer the input brings still goes out.
///
/// The session is built from the configuration of the transport's endpoint
/// ([`Config::session`](crate::websocket::Config::session)), so its limits and the transport's
/// message cap come from one value. The handshake timer starts at [`Transport::accepted`], before
/// the upgrade. The clock is tokio's, so a test that pauses time drives the session's timers too.
pub async fn run<A: Authenticator, Z: Authorizer + 'static>(
  mut transport: Transport,
  registry: &Registry,
  services: &Services,
  authenticator: &A,
  authorizer: &Arc<Z>,
) -> Ending {
  let grace = transport.session().slow_consumer_grace();
  let (handle, mut inbox) = Handle::channel(grace);
  let (items, item_inbox) = mpsc::channel(sessions::QUEUE);
  let (pulls, pull_inbox) = mpsc::channel(sessions::QUEUE);
  let mut membership = Membership {
    registry,
    handle: handle.clone(),
    welcoming: None,
    registration: None,
  };
  let mut calls = Calls {
    methods: &services.registry,
    codec: Codec::Cbor,
    authorizer: Arc::clone(authorizer),
    principal: Arc::new(Principal::anonymous()),
    disclosure: Disclosure {
      generic: transport.session().internal_error_message().to_owned(),
      disclose: transport.session().disclose_internal_errors(),
    },
    failures: FailureLog::default(),
    limits: transport.session().data_limits(),
    running: JoinSet::new(),
    streams: HashMap::new(),
    tasks: HashMap::new(),
    endpoint: EndpointContext::new(registry.clone(), services, transport.config()),
    id: None,
    lane: Lane::default(),
    outgoing: Outgoing::default(),
    handle,
    items,
    item_inbox,
    parked: HashMap::new(),
    pulls,
    pull_inbox,
    slots: HashMap::new(),
  };
  let mut session = Session::server(transport.session(), transport.accepted().into_std());
  let writes = WriteDeadline {
    handshake: Instant::from_std(session.poll_timeout().expect("a new server session has a handshake deadline")),
    grace,
  };
  let mut request = PendingRequest(Some(transport.take_context()));
  let authentication_fault = Arc::new(OnceLock::new());
  let mut authenticating: Option<Authenticating<'_>> = None;
  loop {
    let mut answered = false;
    let mut pong = false;
    let deadline = session.poll_timeout().map(Instant::from_std);
    let input = tokio::select! {
      () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
        let input = transport.next_inbound().now_or_never().and_then(|message| received_input(message, &mut pong));
        Some(input.unwrap_or(Input::Timeout))
      }
      answer = async { authenticating.as_mut().expect("guarded by the branch condition").await },
        if authenticating.is_some() => {
        answered = true;
        Some(match answer.flatten() {
          Ok(Ok(principal)) => {
            let input = authenticated(&principal, session_id::generate());
            calls.principal = Arc::new(principal);
            input
          }
          Ok(Err(failure)) => Input::AuthFailed(failure),
          Err(fault) => {
            report_authentication(&fault);
            internal_close()
          }
        })
      },
      received = transport.next_inbound() => received_input(received, &mut pong),
      () = inbox.overflowed.notified() => Some(QUEUE_OVERFLOW),
      Some(queued) = inbox.commands.recv() => calls.admitted(queued).map(Input::Command),
      Some(calling) = inbox.calls.recv() => {
        calls.outgoing.open(&mut session, calling, calls.codec, calls.methods);
        None
      }
      Some(token) = inbox.abandoned.recv() => {
        calls.outgoing.abandon(token).map(|stream| Input::Command(Command::Cancel { stream }))
      }
      Some(yielded) = calls.item_inbox.recv(), if calls.yielding() => {
        calls.send_item(&mut session, yielded);
        None
      }
      Some(stream) = calls.pull_inbox.recv(), if calls.accepting() => {
        calls.take(&mut session, stream);
        None
      }
      Some(joined) = calls.running.join_next_with_id(), if !calls.running.is_empty() => {
        calls.answered(joined, &mut session)
      }
      Some(joined) = calls.lane.join() => {
        calls.lane.finished(calls.id.as_deref().map(SessionId::as_str), &mut calls.failures, joined);
        continue;
      }
    };
    if pong {
      let (deadline, code) = writes.next(membership.registration.is_some());
      live_write(&mut session, deadline, code, transport.flush_pong()).await;
    }
    if answered {
      authenticating = None;
    }
    if let Some(input) = input {
      session.handle_input(input, Instant::now().into_std());
    }
    match carry_out(&mut session, &mut transport, &mut membership, &mut calls, &mut inbox, &writes).await {
      Step::Continue => {}
      Step::Authenticate(auth) => {
        let context = std::mem::take(&mut request);
        authenticating = Some(Caught::start(
          Failure::AuthenticatorPanic,
          Some(Arc::clone(&authentication_fault)),
          || Box::pin(context.authenticate(authenticator, auth)),
        ));
      }
      Step::Ended(ending) => {
        drop(request);
        drop(authenticating);
        if let Some(fault) = authentication_fault.get() {
          report_authentication(fault);
        }
        tokio::spawn(transport.linger());
        return ending;
      }
    }
  }
}

fn received_input(received: Option<Result<Inbound, TransportError>>, pong: &mut bool) -> Option<Input> {
  Some(match received {
    Some(Ok(Inbound::Received(Received::Binary(message)))) => Input::Message(message),
    Some(Ok(Inbound::Received(Received::Text))) => Input::TextMessage,
    Some(Ok(Inbound::Received(Received::TooLarge))) => Input::MessageTooLarge,
    Some(Ok(Inbound::Ping)) => {
      *pong = true;
      return None;
    }
    Some(Err(_)) | None => Input::TransportLost,
  })
}

fn internal_close() -> Input {
  Input::Command(Command::Close {
    code: CloseCode::Internal,
    msg: None,
  })
}

fn authenticated(principal: &Principal, id: io::Result<SessionId>) -> Input {
  let session = match id {
    Ok(session) => session,
    Err(error) => {
      tracing::error!(%error, "session ID could not be generated");
      return internal_close();
    }
  };
  let user = match principal.user() {
    None => None,
    Some(text) => match UserId::parse(text) {
      Ok(user) => Some(user),
      Err(_) => {
        tracing::error!(
          length = text.len(),
          limit = MAX_USER_ID_BYTES,
          "user ID outside the protocol byte bounds"
        );
        return internal_close();
      }
    },
  };
  Input::Authenticated { session, user }
}

struct Membership<'a> {
  registry: &'a Registry,
  handle: Handle,
  welcoming: Option<Welcomed>,
  registration: Option<Registration>,
}

impl Membership<'_> {
  fn join(&mut self, welcomed: Welcomed) {
    self.registration = Some(self.registry.register(welcomed, self.handle.clone()));
  }
}

struct Calls<'a, Z> {
  /// The methods declared for this endpoint.
  methods: &'a MethodRegistry<Handler>,
  /// The codec negotiated for this session.
  codec: Codec,
  /// The policy that authorizes incoming method calls.
  authorizer: Arc<Z>,
  /// The principal associated with the session.
  principal: Arc<Principal>,
  /// The policy for disclosing unexpected handler errors.
  disclosure: Disclosure,
  /// The failure log shared by calls and notifications.
  failures: FailureLog,
  /// The limits for decoding data sections.
  limits: DataLimits,
  /// The tasks running incoming calls.
  running: JoinSet<Settled>,
  /// The call state for each running task.
  streams: HashMap<task::Id, RunningCall>,
  /// The task to abort for each active stream.
  tasks: HashMap<u64, AbortHandle>,
  /// The endpoint's delivery state shared with every handler.
  endpoint: EndpointContext,
  /// The session identity shared with every handler context after establishment.
  id: Option<Arc<SessionId>>,
  /// The lane that runs incoming notification handlers in order.
  lane: Lane,
  /// The pending server-initiated calls to the client.
  outgoing: Outgoing,
  /// The handle through which handlers send commands to this session.
  handle: Handle,
  /// The channel handlers use to yield outgoing stream items.
  items: mpsc::Sender<Yielded>,
  /// The receiving end for yielded items.
  item_inbox: mpsc::Receiver<Yielded>,
  /// The yielded item waiting for credit on each blocked stream.
  parked: HashMap<u64, Yielded>,
  /// The channel handlers use to request incoming stream items.
  pulls: mpsc::Sender<u64>,
  /// The receiving end for item requests.
  pull_inbox: mpsc::Receiver<u64>,
  /// The delivery slot for each incoming item stream.
  slots: HashMap<u64, Slot>,
}

/// Where a client-stream call's next item goes: the sender of the one-slot channel its
/// [`Accepts`] reads, and whether the handler asked for an item the session did not have yet.
struct Slot {
  delivery: mpsc::Sender<Delivered>,
  waiting: bool,
}

struct RunningCall {
  stream: u64,
  method: MethodName,
  drop_fault: Arc<OnceLock<Fault>>,
  stop: Option<Stop>,
  input: Option<Arc<InputState>>,
}

struct Disclosure {
  generic: String,
  disclose: bool,
}

impl Disclosure {
  fn answer(&self, stream: u64, fault: &Fault) -> Command {
    internal_error(stream, self.msg(fault))
  }

  fn msg(&self, fault: &Fault) -> String {
    if self.disclose {
      let text = fault.message();
      text[..text.floor_char_boundary(SessionConfig::MAX_INTERNAL_ERROR_MESSAGE)].to_owned()
    } else {
      self.generic.clone()
    }
  }

  /// The answer to a call whose handler stopped at [`HandlerError::Closed`]: nothing is logged, and
  /// the session ignores it unless the call is still open.
  fn closed(&self, stream: u64) -> Command {
    internal_error(stream, self.generic.clone())
  }
}

fn internal_error(stream: u64, msg: String) -> Command {
  Command::Error {
    stream,
    code: StatusCode::Internal,
    msg,
    meta: None,
    detail: Bytes::new(),
  }
}

#[derive(Debug, PartialEq, Eq)]
struct Refusal {
  status: ErrorStatus,
  msg: String,
}

impl Refusal {
  fn new(code: StatusCode, msg: impl Into<String>) -> Self {
    Self {
      status: ErrorStatus::try_from(code).expect("a refusal cannot be OK"),
      msg: msg.into(),
    }
  }

  fn denied(principal: &Principal) -> Self {
    let code = if principal.is_anonymous() {
      StatusCode::Unauthenticated
    } else {
      StatusCode::PermissionDenied
    };
    Self::new(code, "not allowed to call this method")
  }
}

enum Settled {
  Result(Bytes),
  End,
  Status {
    code: StatusCode,
    msg: String,
    meta: Option<Meta>,
    detail: Bytes,
    detail_dropped: bool,
  },
  Closed,
  Refused {
    admission: Admission,
    reason: Refused,
  },
  Faulted(Fault),
}

impl Settled {
  fn handler(
    guarded: Result<Result<Finished, HandlerError<Value>>, Fault>,
    codec: Codec,
    typing: Option<&Typing>,
    declares_error: bool,
  ) -> Self {
    let outcome = match guarded {
      Ok(outcome) => outcome,
      Err(fault) => return Self::Faulted(fault),
    };
    let encoded = match outcome {
      Ok(Finished::Result(value)) => encode_answer(&value, codec, typing.map(|t| (t.returns(), &t.types))).map(Self::Result),
      Ok(Finished::End) => return Self::End,
      Err(HandlerError::Closed) => return Self::Closed,
      Err(HandlerError::Unexpected(error)) => return Self::Faulted(Fault::error(Failure::Unexpected, error)),
      Err(HandlerError::Status(status)) => {
        let (code, msg, detail, meta) = status.into_parts();
        let detail_dropped = detail.is_some() && !declares_error;
        let encoded = match detail {
          Some(value) if declares_error => encode_answer(&value, codec, typing.map(|t| (t.error(), &t.types))),
          _ => Ok(Bytes::new()),
        };
        encoded.map(|detail| Self::Status {
          code: code.into(),
          msg,
          meta,
          detail,
          detail_dropped,
        })
      }
    };
    encoded.unwrap_or_else(|error| Self::Faulted(Fault::error(Failure::Unencodable, error)))
  }
}

enum Refused {
  Denied(Refusal),
  Faulted(Fault),
}

fn dispatched(
  admission: Admission,
  handler: &Handler,
  context: HandlerContext,
  yields: Yields,
  accepts: Accepts,
  arguments: Vec<Value>,
) -> Running {
  admission.dispatch();
  handler.run(context, yields, accepts, arguments)
}

const IDEMPOTENCY_KEY: &str = "pavia-idempotency-key";
const MAX_IDEMPOTENCY_KEY: usize = 128;

fn validate_call<'m>(
  call: &Call,
  methods: &'m MethodRegistry<Handler>,
  codec: Codec,
  limits: &DataLimits,
  idempotency: bool,
) -> Result<(&'m MethodName, &'m MethodEntry<Handler>, Vec<Value>), Refusal> {
  let Some((name, method)) = methods.server_entry(&call.method) else {
    return Err(Refusal::new(StatusCode::Unimplemented, "unknown method"));
  };
  let Kind::Call { shape, .. } = method.kind() else {
    return Err(Refusal::new(StatusCode::InvalidArgument, "method takes NOTIFY, not CALL"));
  };
  if Shape::try_from(call.shape) != Ok(shape) {
    return Err(Refusal::new(StatusCode::InvalidArgument, "shape does not match the method"));
  }
  if !method.handler().serves(shape) {
    let msg = format!("the handler does not serve {} calls", manifest_shape(shape).name());
    return Err(Refusal::new(StatusCode::Unimplemented, msg));
  }
  let arguments = arguments(&call.data, codec, limits, method)?;
  if idempotency && idempotency_key_length(call).is_some_and(|length| length > MAX_IDEMPOTENCY_KEY) {
    return Err(Refusal::new(StatusCode::InvalidArgument, "idempotency key above 128 bytes"));
  }
  Ok((name, method, arguments))
}

fn arguments(data: &Bytes, codec: Codec, limits: &DataLimits, method: &MethodEntry<Handler>) -> Result<Vec<Value>, Refusal> {
  if let Some(typing) = method.typing() {
    return match pavia_codec::decode(&typing.params, &typing.types, data, codec, limits) {
      Ok(Value::Array(arguments)) => Ok(arguments),
      Err(error) if matches!(error.kind(), ErrorKind::Undecodable(_)) => {
        Err(Refusal::new(StatusCode::InvalidArgument, "arguments do not decode"))
      }
      _ => Err(Refusal::new(
        StatusCode::InvalidArgument,
        "arguments do not match the method signature",
      )),
    };
  }
  let handler = method.handler();
  let arguments = match data::decode(data, codec, limits) {
    Ok(Value::Array(arguments)) => arguments,
    Ok(_) => return Err(Refusal::new(StatusCode::InvalidArgument, "arguments are not an array")),
    Err(_) => return Err(Refusal::new(StatusCode::InvalidArgument, "arguments do not decode")),
  };
  if arguments.len() != handler.params() {
    let msg = format!("expected {} arguments, got {}", handler.params(), arguments.len());
    return Err(Refusal::new(StatusCode::InvalidArgument, msg));
  }
  Ok(arguments)
}

fn idempotency_key_length(call: &Call) -> Option<usize> {
  let (_, value) = call
    .meta
    .as_ref()?
    .iter()
    .find(|(name, _)| name.as_str() == IDEMPOTENCY_KEY)?;
  Some(match value {
    MetaValue::Text(text) => text.len(),
    MetaValue::Bytes(bytes) => bytes.len(),
  })
}

/// Why a NOTIFY for the client with `data` in `codec` is refused, if it is: its method is not a
/// declared client `notify` method, or its data is not an array, within the client's limits, of
/// that method's declared params. The decoded-size limit is a receiver's own and no sender knows
/// it (§12.3), so the server's data is counted with none.
fn refused_notification(client: &ClientMethods, method: &str, data: &[u8], codec: Codec) -> Option<String> {
  let unbudgeted = DataLimits {
    max_decoded: usize::MAX,
    ..DataLimits::peer()
  };
  let given = match data::decode(data, codec, &unbudgeted) {
    Ok(Value::Array(arguments)) => arguments.len(),
    Ok(_) => return Some("arguments are not an array".to_owned()),
    Err(_) => return Some("arguments do not decode".to_owned()),
  };
  Undeclared::check_notify(client, method, given)
    .err()
    .map(|undeclared| undeclared.to_string())
}

impl<Z> Calls<'_, Z> {
  fn session_id(&self) -> Option<&str> {
    self.id.as_deref().map(SessionId::as_str)
  }
}

impl<Z: Authorizer + 'static> Calls<'_, Z> {
  /// Names every field so additions require a teardown decision, and leaves both task sets empty.
  fn end(&mut self) {
    let Self {
      methods: _,
      codec: _,
      authorizer: _,
      principal: _,
      disclosure: _,
      failures,
      limits: _,
      running,
      streams,
      tasks,
      endpoint: _,
      id: _,
      lane,
      outgoing,
      handle: _,
      items: _,
      item_inbox,
      parked,
      pulls: _,
      pull_inbox,
      slots,
    } = self;
    drop(std::mem::take(running));
    lane.end();
    drop(std::mem::take(failures));
    drop(std::mem::take(streams));
    drop(std::mem::take(tasks));
    drop(std::mem::take(outgoing));
    drop(std::mem::take(parked));
    drop(std::mem::take(slots));
    item_inbox.close();
    pull_inbox.close();
    while item_inbox.try_recv().is_ok() {}
    while pull_inbox.try_recv().is_ok() {}
  }

  /// The command, unless it is a raw NOTIFY the client declarations refuse: that one is logged and
  /// dropped, as [`HandlerContext::notify`] refuses it, so a [`Command::Notify`] sent through the
  /// session's [`Handle`] is checked too. A NOTIFY the context already checked passes as it is.
  fn admitted(&self, queued: Queued) -> Option<Command> {
    let command = match queued {
      Queued::Raw(command) => command,
      checked @ Queued::CheckedNotify { .. } => return Some(checked.into_command()),
    };
    if let Command::Notify { method, data } = &command
      && let Some(reason) = refused_notification(self.methods.client_declarations(), method, data, self.codec)
    {
      let session = self.session_id();
      tracing::warn!(session, method, reason, "notification to the client dropped");
      return None;
    }
    Some(command)
  }

  fn context(&self) -> HandlerContext {
    HandlerContext::new(
      self.handle.clone(),
      self.codec,
      self.limits,
      self.endpoint.clone(),
      self.id.clone(),
      Arc::clone(&self.principal),
    )
  }

  /// The sink of the call on `stream` that `entry` serves: one that reaches the session for a
  /// server-stream or bidirectional handler, a closed one for any other, so a unary call holds no sender.
  fn yields(&self, stream: u64, entry: &MethodEntry<Handler>) -> Yields {
    if entry.handler().shape().callee_streams() {
      Yields::new(stream, self.codec, self.items.clone(), entry.typing().cloned())
    } else {
      Yields::closed(self.codec)
    }
  }

  /// Whether a [`Yields`] can still send, or an item is still queued: the loop listens for items
  /// only then, so a session with no server-stream call open polls nothing more for them. An item
  /// left by a handler that stopped before its answer is still read, and the session refuses it
  /// once the call has its END or ERROR.
  fn yielding(&self) -> bool {
    self.item_inbox.sender_strong_count() > 1 || !self.item_inbox.is_empty()
  }

  /// A client-stream or bidirectional call gets a delivery slot and a failure record that
  /// wakes its task. Other calls get a closed source and need no channel or record.
  fn accepts(&mut self, stream: u64, entry: &MethodEntry<Handler>) -> (Accepts, Option<Arc<InputState>>) {
    if !entry.handler().shape().caller_streams() {
      return (Accepts::closed(self.codec), None);
    }
    let (delivery, delivered) = mpsc::channel(1);
    let input = Arc::new(InputState::default());
    self.slots.insert(
      stream,
      Slot {
        delivery,
        waiting: false,
      },
    );
    let accepts = Accepts::new(
      stream,
      self.codec,
      self.limits,
      self.pulls.clone(),
      delivered,
      Arc::clone(&input),
      entry.typing().cloned(),
    );
    (accepts, Some(input))
  }

  /// Whether an [`Accepts`] can still pull, or a pull is still queued: the loop listens for pulls
  /// only then, so a session with no client-stream call open polls nothing more for them.
  fn accepting(&self) -> bool {
    self.pull_inbox.sender_strong_count() > 1 || !self.pull_inbox.is_empty()
  }

  fn dispatch(&mut self, stream: u64, call: &Call, admission: Admission, session: &mut Session) {
    let idempotency = session
      .negotiated()
      .is_some_and(|negotiated| negotiated.caps.contains(Capability::Idempotency));
    let (name, entry, arguments) = match validate_call(call, self.methods, self.codec, &self.limits, idempotency) {
      Ok(approved) => approved,
      Err(refusal) => return session.refuse(admission, refusal.status, refusal.msg, Instant::now().into_std()),
    };
    let (method, handler) = (name.clone(), entry.handler().clone());
    let authorizer = Arc::clone(&self.authorizer);
    let context = self.context();
    let yields = self.yields(stream, entry);
    let (accepts, input) = self.accepts(stream, entry);
    let watch = input.clone();
    let codec = self.codec;
    let typing = entry.typing().cloned();
    let declares_error = entry.declares_error();
    let drop_fault = Arc::new(OnceLock::new());
    let slot = Arc::clone(&drop_fault);
    let task = self.running.spawn(async move {
      let allowed = Caught::start(Failure::AuthorizerPanic, Some(Arc::clone(&slot)), || {
        Box::pin(authorizer.authorize(context.principal(), &method))
      })
      .await;
      let reason = match allowed {
        Ok(true) => {
          let running = Caught::start(Failure::HandlerPanic, Some(slot), || {
            dispatched(admission, &handler, context, yields, accepts, arguments)
          });
          let result = match watch {
            Some(input) => tokio::select! {
              biased;
              result = running => result,
              () = input.failed() => return Settled::Closed,
            },
            None => running.await,
          };
          return Settled::handler(result, codec, typing.as_deref(), declares_error);
        }
        Ok(false) => Refused::Denied(Refusal::denied(context.principal())),
        Err(fault) => Refused::Faulted(fault),
      };
      Settled::Refused { admission, reason }
    });
    let running = RunningCall {
      stream,
      method: name.clone(),
      drop_fault,
      stop: None,
      input,
    };
    self.streams.insert(task.id(), running);
    self.tasks.insert(stream, task);
  }

  fn stop(&mut self, stream: u64, stop: Stop) {
    self.parked.remove(&stream);
    self.slots.remove(&stream);
    if let Some(task) = self.tasks.get(&stream) {
      task.abort();
      let call = self.streams.get_mut(&task.id()).expect("every running call has a stream");
      if !matches!(call.stop, Some(Stop::Cancelled)) {
        call.stop = Some(stop);
      }
    }
  }

  /// Takes the call's next item and the credit it earns, and gives it to the handler waiting on it,
  /// unless the call has no slot or its slot already waits for [`Output::Readable`]: `Pending`
  /// leaves the slot waiting, and a call that takes no more items loses its slot, so a handler still
  /// pulling sees its channel close.
  fn take(&mut self, session: &mut Session, stream: u64) {
    let Some(slot) = self.slots.get_mut(&stream).filter(|slot| !slot.waiting) else {
      return;
    };
    let delivered = match session.take_item(stream, Instant::now().into_std()) {
      Taken::Item(item) => Delivered::Item(item),
      Taken::Ended => Delivered::Ended,
      Taken::Pending => {
        slot.waiting = true;
        return;
      }
      _ => {
        self.slots.remove(&stream);
        return;
      }
    };
    if slot.delivery.try_send(delivered).is_err() {
      self.slots.remove(&stream);
    }
  }

  /// Gives the handler waiting on `stream` the item that now can be taken. A call with no running
  /// handler, and so no slot either, is one whose handler has returned END while the caller still
  /// sends: its items are drained.
  fn readable(&mut self, session: &mut Session, stream: u64) {
    if let Some(slot) = self.slots.get_mut(&stream).filter(|slot| slot.waiting) {
      slot.waiting = false;
      self.take(session, stream);
    } else if !self.tasks.contains_key(&stream) {
      Self::drain(session, stream);
    }
  }

  /// Takes and drops every item the call on `stream` holds, so the session grants their credit
  /// back (§6.3, §6.4): the call's handler has returned and takes no more. Taking stops at the first
  /// answer that is not an item, and the session sends at most three CREDITs for the lot: one each
  /// time half the initial credit is owed, and one for the rest. The driver drains once at the
  /// handler's END and then once per received message that brings items, so one ITEM per message
  /// earns one CREDIT per message.
  fn drain(session: &mut Session, stream: u64) {
    while let Taken::Item(_) = session.take_item(stream, Instant::now().into_std()) {}
  }

  /// Hands one item a handler sent to the session and answers the handler with what the session
  /// did. An item the client's credit does not cover is parked, unanswered, until
  /// [`Output::Unblocked`]. Any item the same stream left parked is dropped unsent first: its
  /// handler stopped waiting for it before sending this one, so a stream parks at most its latest
  /// item. A handler that stopped waiting is not told.
  fn send_item(&mut self, session: &mut Session, yielded: Yielded) {
    let Yielded { stream, data, reply } = yielded;
    self.parked.remove(&stream);
    match session.send_item(stream, data.clone(), Instant::now().into_std()) {
      Err(ItemRefused::NoCredit { .. }) => {
        self.parked.insert(stream, Yielded { stream, data, reply });
      }
      answer => {
        let _ = reply.send(answer);
      }
    }
  }

  /// Sends again the item parked on `stream`, now that the client's credit covers it, unless the
  /// `send` waiting on it was already dropped. The check cannot be atomic with the send: a `send`
  /// dropped on its own task just after the check still has its item sent.
  fn unblocked(&mut self, session: &mut Session, stream: u64) {
    if let Some(yielded) = self.parked.remove(&stream).filter(|yielded| !yielded.reply.is_closed()) {
      self.send_item(session, yielded);
    }
  }

  fn answered(&mut self, joined: Result<(task::Id, Settled), JoinError>, session: &mut Session) -> Option<Input> {
    let (id, answer) = match joined {
      Ok((id, answer)) => (id, Ok(answer)),
      Err(error) => (error.id(), Err(error)),
    };
    let RunningCall {
      stream,
      method,
      drop_fault,
      stop,
      input,
    } = self.streams.remove(&id).expect("every running call has a stream");
    self.tasks.remove(&stream);
    self.parked.remove(&stream);
    self.slots.remove(&stream);
    let id = self.id.as_deref().map(SessionId::as_str);
    let mut report = |fault: &Fault| {
      self.failures.report(id, Scope::Call { stream, method: &method }, fault);
    };
    let answer = if let Some(failure) = input.as_deref().and_then(InputState::failure) {
      if let Ok(Settled::Faulted(fault)) = &answer
        && fault.is_handler_panic()
      {
        report(fault);
      }
      if let Some(fault) = drop_fault.get() {
        report(fault);
      }
      if let Some(stop) = stop {
        return Some(Input::Command(stop.answer(stream)));
      }
      match failure {
        ItemFailure::Undecodable => return Some(Input::Command(undecodable_answer(stream))),
        ItemFailure::Conversion => Ok(Settled::Faulted(Fault::error(
          Failure::Unexpected,
          "stream item conversion failed".into(),
        ))),
      }
    } else {
      answer
    };
    let command = match answer {
      Ok(Settled::Result(data)) => Command::Result { stream, data },
      Ok(Settled::End) => {
        Self::drain(session, stream);
        Command::End { stream }
      }
      Ok(Settled::Refused { admission, reason }) => {
        let refusal = match reason {
          Refused::Denied(refusal) => refusal,
          Refused::Faulted(fault) => {
            report(&fault);
            Refusal::new(StatusCode::Internal, self.disclosure.msg(&fault))
          }
        };
        if let Some(stop) = stop {
          return Some(Input::Command(stop.answer(stream)));
        }
        session.refuse(admission, refusal.status, refusal.msg, Instant::now().into_std());
        return None;
      }
      Ok(Settled::Status {
        code,
        msg,
        meta,
        detail,
        detail_dropped,
      }) => {
        if detail_dropped {
          tracing::warn!(
            stream,
            method = method.as_str(),
            "error detail dropped: the method declares no error type"
          );
        }
        Command::Error {
          stream,
          code,
          msg,
          meta,
          detail,
        }
      }
      Ok(Settled::Closed) => self.disclosure.closed(stream),
      Ok(Settled::Faulted(fault)) => {
        report(&fault);
        self.disclosure.answer(stream, &fault)
      }
      Err(error) => {
        let joined = Fault::joined(error);
        if let Some(fault) = drop_fault.get().or(joined.as_ref()) {
          report(fault);
          self.disclosure.answer(stream, fault)
        } else {
          Stop::Cancelled.answer(stream)
        }
      }
    };
    Some(Input::Command(stop.map_or(command, |stop| stop.answer(stream))))
  }
}

fn encode_answer(value: &Value, codec: Codec, typed: Option<(&Type, &Types)>) -> Result<Bytes, Box<dyn Error + Send + Sync>> {
  let Some((ty, types)) = typed else {
    return Ok(encode(value, codec, 0)?);
  };
  Ok(Bytes::from(pavia_codec::encode(ty, types, value, codec)?))
}

/// The answer to a call whose caller sent an ITEM that does not decode (§8.10): not `nx`, since the
/// method exists, and not logged, since the peer's data is not a server failure.
fn undecodable_answer(stream: u64) -> Command {
  Command::Error {
    stream,
    code: StatusCode::InvalidArgument,
    msg: "item does not decode".to_owned(),
    meta: None,
    detail: Bytes::new(),
  }
}

#[derive(Clone, Copy)]
enum Stop {
  Cancelled,
  DeadlineExceeded,
}

impl Stop {
  fn answer(self, stream: u64) -> Command {
    let (code, msg) = match self {
      Self::Cancelled => (StatusCode::Cancelled, "cancelled"),
      Self::DeadlineExceeded => (StatusCode::DeadlineExceeded, "deadline exceeded"),
    };
    Command::Error {
      stream,
      code,
      msg: msg.to_owned(),
      meta: None,
      detail: Bytes::new(),
    }
  }
}

enum Step {
  Continue,
  Authenticate(Option<Auth>),
  Ended(Ending),
}

/// Delivers answers and logs diagnostics until the next output that needs action.
fn next_action<Z>(session: &mut Session, calls: &mut Calls<'_, Z>, registry: &Registry) -> Option<Output> {
  while let Some(output) = session.poll_output() {
    match output {
      Output::Answered { stream, answer } => calls.outgoing.answered(stream, answer, calls.codec, &calls.limits),
      Output::ContractMismatch { client, server } => {
        let mismatches = registry.count_contract_mismatch();
        if mismatches.is_power_of_two() {
          let session = calls.session_id();
          match client {
            Some(client) => {
              tracing::warn!(session, %client, %server, mismatches, "contract fingerprint differs from the server's");
            }
            None => tracing::warn!(session, %server, mismatches, "HELLO carries no contract fingerprint"),
          }
        }
      }
      Output::NotifyTooLarge { method, length, limit } => {
        let session = calls.session_id();
        tracing::warn!(
          session,
          method,
          length,
          limit,
          "notification to the client above its limit dropped"
        );
      }
      action => return Some(action),
    }
  }
  None
}

struct WriteDeadline {
  handshake: Instant,
  grace: Duration,
}

impl WriteDeadline {
  fn next(&self, welcomed: bool) -> (Instant, CloseCode) {
    if welcomed {
      (Instant::now() + self.grace, CloseCode::SlowConsumer)
    } else {
      (self.handshake, CloseCode::HandshakeTimeout)
    }
  }
}

async fn live_write(
  session: &mut Session,
  deadline: Instant,
  code: CloseCode,
  write: impl Future<Output = Result<(), TransportError>>,
) -> bool {
  let input = match sessions::before(Some(deadline), write).await {
    Some(Ok(())) => return true,
    Some(Err(_)) => Input::TransportLost,
    None => Input::Command(Command::Close { code, msg: None }),
  };
  session.handle_input(input, Instant::now().into_std());
  false
}

async fn closing_write<F: Future>(deadline: Instant, write: F) -> Option<F::Output> {
  if Instant::now() >= deadline {
    return None;
  }
  sessions::before(Some(deadline), write).await
}

/// Delivers answers, closes the inbox, refuses queued calls and ends active calls before writing under one deadline.
async fn finish<Z: Authorizer + 'static>(
  session: &mut Session,
  transport: &mut Transport,
  membership: &mut Membership<'_>,
  calls: &mut Calls<'_, Z>,
  inbox: &mut Inbox,
) -> Ending {
  let mut messages = Vec::new();
  let mut close = None;
  let ending = loop {
    match next_action(session, calls, membership.registry).expect("an ended session has a final Ending") {
      Output::Transmit(message) => messages.push(message),
      Output::CloseTransport { code, reason } => close = Some((code, reason)),
      Output::Ended(ending) => break ending,
      _ => {}
    }
  };
  inbox.close();
  inbox.refuse_queued_calls();
  calls.end();
  drop(membership.registration.take());
  let deadline = Instant::now() + CLOSE_FLUSH;
  for message in messages {
    if closing_write(deadline, transport.send(message)).await.is_none() {
      return ending;
    }
  }
  if let Some((code, reason)) = close {
    let _ = closing_write(deadline, transport.close(code, &reason)).await;
  }
  ending
}

async fn carry_out<Z: Authorizer + 'static>(
  session: &mut Session,
  transport: &mut Transport,
  membership: &mut Membership<'_>,
  calls: &mut Calls<'_, Z>,
  inbox: &mut Inbox,
  writes: &WriteDeadline,
) -> Step {
  let mut step = Step::Continue;
  while !session.is_ended() {
    if inbox.overflowed.notified().now_or_never().is_some() {
      session.handle_input(QUEUE_OVERFLOW, Instant::now().into_std());
      break;
    }
    let Some(output) = next_action(session, calls, membership.registry) else {
      return step;
    };
    match output {
      Output::Transmit(message) => {
        let welcoming = membership.welcoming.take();
        let (deadline, code) = writes.next(membership.registration.is_some());
        if live_write(session, deadline, code, transport.send(message)).await
          && let Some(welcomed) = welcoming
        {
          membership.join(welcomed);
        }
      }
      Output::Authenticate { auth } => step = Step::Authenticate(auth),
      Output::Established { session: id, user } => {
        calls.codec = session.negotiated().expect("an established session has a codec").codec;
        calls.id = Some(Arc::new(id.clone()));
        membership.welcoming = Some(Welcomed {
          id,
          user,
          codec: calls.codec,
        });
      }
      Output::Notify { notify } => {
        let context = calls.context();
        calls
          .lane
          .receive(&notify, calls.methods, context, &calls.limits, &calls.authorizer);
      }
      Output::Call { stream, call, admission } => calls.dispatch(stream, &call, admission, session),
      Output::Cancelled { stream } => calls.stop(stream, Stop::Cancelled),
      Output::DeadlineExceeded { stream } => calls.stop(stream, Stop::DeadlineExceeded),
      Output::Readable { stream } => calls.readable(session, stream),
      Output::Unblocked { stream } => calls.unblocked(session, stream),
      _ => {}
    }
  }
  Step::Ended(finish(session, transport, membership, calls, inbox).await)
}

#[cfg(test)]
mod tests;
