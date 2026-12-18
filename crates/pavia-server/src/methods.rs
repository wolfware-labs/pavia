//! The method registry (§8.1): the methods each side of a session exposes, by name.
//!
//! A method is addressed as `"<service>/<method>"`, each segment `[A-Za-z_][A-Za-z0-9_]*`, and
//! names are case-sensitive. Server methods, which the client calls, and client methods, which
//! the server calls, are separate namespaces, so one name can be both. A name is checked when it
//! is registered, so a bad or duplicate name fails when the application builds its registry, not
//! when a peer first calls it. A [`Handler`] is the code behind a method: the session runs it
//! with the CALL arguments as dynamic values. A handler that fails returns a [`HandlerError`]: a
//! deliberate [`StatusError`], answered as given, or an unexpected error, answered INTERNAL (§8.4).
//! A handler made with [`Handler::with_context`] also gets a [`HandlerContext`], through which it
//! can read the calling session's principal and check whether that session is in a group.
//! It can also notify the session's client (§9.1), call one of its methods (§8.8), or notify
//! a target of sessions through [`HandlerContext::notify_target`] (§13.1).
//! Any task can use an [`EndpointContext`] to notify targets, manage groups and call a client.
//! A handler made with [`Handler::server_stream`] serves a server-stream method: it sends each item
//! through its [`Yields`], and its return ends the call with END or ERROR (§8.3). A handler made
//! with [`Handler::client_stream`] serves a client-stream method: it takes each item the caller sent
//! through its [`Accepts`], and its return value answers the call with RESULT (§8.3). A handler made
//! with [`Handler::bidi`] serves a bidirectional method: it takes the caller's items through its
//! [`Accepts`] and sends its own through its [`Yields`], in any interleaving (§8.3).
//!
//! ```text
//!  register_server_method("chat/send") ─▶ name rule ─▶ not on the server side yet ─▶ stored
//!  CALL from the client "chat/send"    ─▶ server_method("chat/send")
//!  CALL from the server "ui/alert"     ─▶ client_method("ui/alert")
//! ```

use std::any::{self, TypeId};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use pavia_contract::schema::Type;
use pavia_contract::{Contract, TypeError, TypeTable};
use pavia_proto::data::{self, Codec, EncodeError, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::frame::Meta;
use pavia_proto::session_id::SessionId;
use pavia_proto::stream::Shape;
use thiserror::Error;

use crate::auth::Principal;
pub use crate::delivery::EndpointContext;
use crate::encoded::admit;
use crate::manifest::{SignatureError, manifest_shape};
use crate::sessions::{CallError, CallOptions, GroupName, Handle, Target, TooManyGroups};

mod accepts;
mod typing;
mod yields;

pub(crate) use typing::Typing;

pub use accepts::{AcceptError, Accepts};
pub(crate) use accepts::{Delivered, Pull};
pub(crate) use yields::Yielded;
pub use yields::{ItemError, Yields};

/// A method name that follows the rule of §8.1: `"<service>/<method>"`, each segment
/// `[A-Za-z_][A-Za-z0-9_]*`.
///
/// ```
/// use pavia_server::methods::MethodName;
///
/// assert!(MethodName::parse("chat/send").is_ok());
/// assert!(MethodName::parse("chat/1bad").is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MethodName(Arc<str>);

impl MethodName {
  /// Checks `name` against the rule of §8.1.
  ///
  /// # Errors
  ///
  /// [`InvalidMethodName`] unless `name` is two segments joined by one `/`, each segment an ASCII
  /// letter or `_` followed by ASCII letters, digits or `_`.
  pub fn parse(name: &str) -> Result<Self, InvalidMethodName> {
    match name.split_once('/') {
      Some((service, method)) if pavia_contract::name::is_valid(service) && pavia_contract::name::is_valid(method) => {
        Ok(Self(name.into()))
      }
      _ => Err(InvalidMethodName(name.to_owned())),
    }
  }

  /// The name as written.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }

  /// The service segment, before the `/`.
  #[must_use]
  pub fn service(&self) -> &str {
    self.halves().0
  }

  /// The method segment, after the `/`.
  #[must_use]
  pub fn method(&self) -> &str {
    self.halves().1
  }

  fn halves(&self) -> (&str, &str) {
    self.0.split_once('/').unwrap_or((&self.0, ""))
  }
}

impl FromStr for MethodName {
  type Err = InvalidMethodName;

  fn from_str(name: &str) -> Result<Self, InvalidMethodName> {
    Self::parse(name)
  }
}

impl Borrow<str> for MethodName {
  fn borrow(&self) -> &str {
    &self.0
  }
}

impl fmt::Display for MethodName {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str(&self.0)
  }
}

/// A name that breaks the method name rule of §8.1.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid method name {0:?}: expected \"<service>/<method>\", each segment [A-Za-z_][A-Za-z0-9_]*")]
pub struct InvalidMethodName(pub String);

/// Whether a method answers CALL or takes NOTIFY. A CALL naming a `Notify` method is answered
/// INVALID_ARGUMENT (§8.2 check 3, #48), and a NOTIFY naming a `Call` method is handled like one to
/// an unknown method (§9.1, #55); the registry only records the kind. Only a CALL method has a
/// shape and can be idempotent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Kind {
  /// Invoked with CALL; the callee answers.
  Call {
    /// Who streams in the call (§8.1).
    shape: Shape,
    /// Whether a caller may retry the call (§12.2).
    idempotent: bool,
  },
  /// Invoked with NOTIFY; nothing answers.
  Notify,
}

/// One registered method: its handler, the facts about it the session reads, and its signature, the
/// contract types the manifest lists for it (§12.2). A client method, which the client runs, is a
/// declaration without a handler, a `MethodEntry<()>`
/// ([`register_client_method`](MethodRegistry::register_client_method)).
///
/// A signature is declared with [`param`](Self::param), [`returns`](Self::returns),
/// [`yields`](Self::yields), [`accepts`](Self::accepts) and [`error`](Self::error);
/// [`manifest::render`](crate::manifest::render) checks it against the kind, the shape and, for a server
/// method, the handler.
/// [`register_server_method`](MethodRegistry::register_server_method) leaves values untyped.
/// The internal typed registration path resolves the signature once so the session driver can
/// check arguments, results, error details and stream items with [`crate::codec`].
///
/// ```
/// use pavia_proto::stream::Shape;
/// use pavia_server::methods::MethodEntry;
///
/// let history = MethodEntry::call(()).with_shape(Shape::ServerStream).param::<String>("room").yields::<String>();
/// assert!(!history.declares_error());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MethodEntry<H> {
  /// What runs when the method is invoked.
  pub handler: H,
  /// CALL, with its shape and idempotence, or NOTIFY.
  pub kind: Kind,
  signature: Signature,
  typing: Option<Arc<Typing>>,
}

/// The contract types of a method's parameters, result, streams and error, and its docs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Signature {
  pub(crate) params: Vec<(String, ContractType)>,
  pub(crate) returns: Option<ContractType>,
  pub(crate) yields: Option<ContractType>,
  pub(crate) accepts: Option<ContractType>,
  pub(crate) error: Option<ContractType>,
  pub(crate) docs: Option<String>,
}

impl Signature {
  const EMPTY: Self = Self {
    params: Vec::new(),
    returns: None,
    yields: None,
    accepts: None,
    error: None,
    docs: None,
  };
}

/// A Rust type that stands for a contract type in a signature, added to a [`TypeTable`] when the manifest
/// is exported. Two are equal when they stand for the same Rust type.
#[derive(Clone, Copy)]
pub(crate) struct ContractType {
  id: TypeId,
  name: &'static str,
  add: fn(&mut TypeTable) -> Type,
}

impl ContractType {
  fn of<T: Contract>() -> Self {
    Self {
      id: TypeId::of::<T>(),
      name: any::type_name::<T>(),
      add: TypeTable::add::<T>,
    }
  }

  pub(crate) fn add(self, table: &mut TypeTable) -> Type {
    (self.add)(table)
  }
}

impl PartialEq for ContractType {
  fn eq(&self, other: &Self) -> bool {
    self.id == other.id
  }
}

impl Eq for ContractType {}

impl fmt::Debug for ContractType {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str(self.name)
  }
}

impl<H> MethodEntry<H> {
  /// A unary CALL method, not idempotent.
  #[must_use]
  pub const fn call(handler: H) -> Self {
    Self {
      handler,
      kind: Kind::Call {
        shape: Shape::Unary,
        idempotent: false,
      },
      signature: Signature::EMPTY,
      typing: None,
    }
  }

  /// A NOTIFY method.
  #[must_use]
  pub const fn notify(handler: H) -> Self {
    Self {
      handler,
      kind: Kind::Notify,
      signature: Signature::EMPTY,
      typing: None,
    }
  }

  /// The same method with `shape`. A NOTIFY method has no shape and comes back unchanged.
  #[must_use]
  pub const fn with_shape(mut self, shape: Shape) -> Self {
    if let Kind::Call { idempotent, .. } = self.kind {
      self.kind = Kind::Call { shape, idempotent };
    }
    self
  }

  /// The same method, marked idempotent. A NOTIFY method is never retried and comes back
  /// unchanged.
  #[must_use]
  pub const fn idempotent(mut self) -> Self {
    if let Kind::Call { shape, .. } = self.kind {
      self.kind = Kind::Call { shape, idempotent: true };
    }
    self
  }

  /// The same method with a parameter named `name` of `T`'s contract type, after its other parameters.
  /// Arguments are encoded in parameter order (§8.2).
  #[must_use]
  pub fn param<T: Contract>(mut self, name: impl Into<String>) -> Self {
    self.signature.params.push((name.into(), ContractType::of::<T>()));
    self
  }

  /// The same method, returning `T`: the RESULT value of a `unary` or `client_stream` call. A call that
  /// declares none returns `unit`.
  #[must_use]
  pub fn returns<T: Contract>(mut self) -> Self {
    self.signature.returns = Some(ContractType::of::<T>());
    self
  }

  /// The same method, whose callee streams items of `T`: a `server_stream` or `bidi` call.
  #[must_use]
  pub fn yields<T: Contract>(mut self) -> Self {
    self.signature.yields = Some(ContractType::of::<T>());
    self
  }

  /// The same method, whose caller streams items of `T`: a `client_stream` or `bidi` call.
  #[must_use]
  pub fn accepts<T: Contract>(mut self) -> Self {
    self.signature.accepts = Some(ContractType::of::<T>());
    self
  }

  /// The same method, whose ERROR may carry a detail of `T` (§8.4). A call that declares none sends
  /// every ERROR with an empty data section.
  #[must_use]
  pub fn error<T: Contract>(mut self) -> Self {
    self.signature.error = Some(ContractType::of::<T>());
    self
  }

  /// The same method, documented in the manifest.
  #[must_use]
  pub fn docs(mut self, docs: impl Into<String>) -> Self {
    self.signature.docs = Some(docs.into());
    self
  }

  /// Whether the method declares an error type, so that its ERROR may carry a detail (§8.4).
  #[must_use]
  pub const fn declares_error(&self) -> bool {
    self.signature.error.is_some()
  }

  pub(crate) const fn typing(&self) -> Option<&Arc<Typing>> {
    self.typing.as_ref()
  }

  pub(crate) const fn signature(&self) -> &Signature {
    &self.signature
  }
}

pub(crate) type Running = Pin<Box<dyn Future<Output = Result<Finished, HandlerError>> + Send>>;

type Run = dyn Fn(HandlerContext, Vec<Value>) -> Running + Send + Sync;

type RunServerStream = dyn Fn(HandlerContext, Yields, Vec<Value>) -> Running + Send + Sync;

type RunClientStream = dyn Fn(HandlerContext, Accepts, Vec<Value>) -> Running + Send + Sync;

type RunBidi = dyn Fn(HandlerContext, Yields, Accepts, Vec<Value>) -> Running + Send + Sync;

/// The code behind a method: it takes the CALL arguments as dynamic values (§8.2, §12.3) and
/// returns the RESULT value, or with [`fallible`](Self::fallible) a [`HandlerError`]. A method
/// with no return value returns [`Value::Null`], the codec's unit value. A handler made with
/// [`with_context`](Self::with_context) also gets the [`HandlerContext`] of the session that
/// called it. A handler made with [`server_stream`](Self::server_stream) serves a server-stream
/// method instead: it sends its items and returns no value. A handler made with
/// [`client_stream`](Self::client_stream) serves a client-stream method: it takes the caller's items
/// and returns the RESULT value. A handler made with [`bidi`](Self::bidi) serves a bidirectional
/// method: it takes the caller's items and sends its own. A handler serves the shape of its body
/// only. A CALL of another shape is answered UNIMPLEMENTED with `nx`.
///
/// Both registration paths pass [`Value`]s to the handler. With typed registration the driver
/// converts each argument to its contract representation. For example, a `u64` sent as a JSON
/// decimal string reaches the handler as [`Value::Unsigned`].
#[derive(Clone)]
pub struct Handler {
  params: usize,
  body: Body,
}

#[derive(Clone)]
enum Body {
  Unary(Arc<Run>),
  ServerStream(Arc<RunServerStream>),
  ClientStream(Arc<RunClientStream>),
  Bidi(Arc<RunBidi>),
}

/// How a handler's run ended without an error: the RESULT value of a unary or client-stream call, or
/// the END of a server-stream or bidirectional call.
#[derive(Debug)]
pub(crate) enum Finished {
  Result(Value),
  End,
}

impl Handler {
  /// A handler for a method with `params` parameters. The session checks the argument count
  /// before it runs `run`, so `run` always gets exactly `params` values.
  #[must_use]
  pub fn new<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Value> + Send + 'static,
  {
    Self::fallible(params, move |arguments| {
      let running = run(arguments);
      async move { Ok(running.await) }
    })
  }

  /// A handler for a method with `params` parameters that can fail. A [`HandlerError::Status`]
  /// is answered as given; any other error is unexpected and answered INTERNAL (§8.4).
  #[must_use]
  pub fn fallible<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, HandlerError>> + Send + 'static,
  {
    Self::with_context(params, move |_, arguments| run(arguments))
  }

  /// A handler for a method with `params` parameters that can fail and reaches the session that
  /// called it through its [`HandlerContext`], to notify the client for one.
  #[must_use]
  pub fn with_context<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(HandlerContext, Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, HandlerError>> + Send + 'static,
  {
    Self {
      params,
      body: Body::Unary(Arc::new(move |context, arguments| {
        let running = run(context, arguments);
        Box::pin(async move { running.await.map(Finished::Result) })
      })),
    }
  }

  /// A handler for a server-stream method with `params` parameters (§8.3). It sends each item
  /// through its [`Yields`], in order, and returns once the stream is done: `Ok(())` ends the call
  /// with END after the items, and an error ends it with ERROR as a unary handler's would (§8.4).
  /// A handler that does not need its [`HandlerContext`] names it `_`.
  ///
  /// ```
  /// use pavia_proto::data::Value;
  /// use pavia_proto::stream::Shape;
  /// use pavia_server::methods::{Handler, MethodEntry, Yields};
  ///
  /// let count = Handler::server_stream(0, |_, mut yields: Yields, _| async move {
  ///   for n in 1..=3u64 {
  ///     yields.send(Value::Unsigned(n)).await?;
  ///   }
  ///   Ok(())
  /// });
  /// let entry = MethodEntry::call(count).with_shape(Shape::ServerStream).yields::<u64>();
  /// # let _ = entry;
  /// ```
  #[must_use]
  pub fn server_stream<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(HandlerContext, Yields, Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), HandlerError>> + Send + 'static,
  {
    Self {
      params,
      body: Body::ServerStream(Arc::new(move |context, yields, arguments| {
        let running = run(context, yields, arguments);
        Box::pin(async move { running.await.map(|()| Finished::End) })
      })),
    }
  }

  /// A handler for a client-stream method with `params` parameters (§8.3). It takes each item the
  /// caller sent through its [`Accepts`], in order, and returns the call's RESULT value, or an error
  /// that answers as a unary handler's would (§8.4). It may return before the caller's END: the
  /// call is answered then, and the items and END still in flight are ignored. An item that does not
  /// decode answers the call ERROR INVALID_ARGUMENT whatever the handler returns (§8.10). A handler
  /// that does not need its [`HandlerContext`] names it `_`.
  ///
  /// ```
  /// use pavia_proto::data::Value;
  /// use pavia_proto::stream::Shape;
  /// use pavia_server::methods::{Accepts, Handler, MethodEntry};
  ///
  /// let count = Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
  ///   let mut items = 0u64;
  ///   while accepts.next().await?.is_some() {
  ///     items += 1;
  ///   }
  ///   Ok(Value::Unsigned(items))
  /// });
  /// let entry = MethodEntry::call(count)
  ///   .with_shape(Shape::ClientStream)
  ///   .accepts::<u64>()
  ///   .returns::<u64>();
  /// # let _ = entry;
  /// ```
  #[must_use]
  pub fn client_stream<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(HandlerContext, Accepts, Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, HandlerError>> + Send + 'static,
  {
    Self {
      params,
      body: Body::ClientStream(Arc::new(move |context, accepts, arguments| {
        let running = run(context, accepts, arguments);
        Box::pin(async move { running.await.map(Finished::Result) })
      })),
    }
  }

  /// A handler for a bidirectional method with `params` parameters (§8.3). It takes each item the
  /// caller sent through its [`Accepts`] and sends its own through its [`Yields`], in any
  /// interleaving: an echo reads one item and sends it back on one task, and a handler that reads
  /// and writes independently moves either value to a task it spawns. `Ok(())` ends the response
  /// half with END; the call stays open until the caller's END or CANCEL. An error ends the call
  /// with ERROR as a unary handler's would (§8.4), whatever the caller still sends. An item that
  /// does not decode answers the call ERROR INVALID_ARGUMENT whatever the handler returns (§8.10). A
  /// handler that does not need its [`HandlerContext`] names it `_`.
  ///
  /// A `tokio::select!` may race [`Accepts::next`], which is cancel safe, but never
  /// [`Yields::send`]: a dropped `send` leaves its item sent or not, and the handler cannot tell
  /// which. A handler that waits in `send` for the caller's credit takes no item meanwhile, so a
  /// caller that reads nothing until it has sent everything can stall both once the credits run
  /// out; read and write on separate tasks to avoid it.
  ///
  /// A handler that drops its [`Accepts`] while it runs takes nothing more, and the caller stalls
  /// at its starting credit until the handler returns (§6.4); once it has returned, the session
  /// discards the caller's items it did not take, queued or still to come, and grants their credit
  /// back.
  ///
  /// ```
  /// use pavia_proto::stream::Shape;
  /// use pavia_server::methods::{Accepts, Handler, MethodEntry, Yields};
  ///
  /// let echo = Handler::bidi(0, |_, mut yields: Yields, mut accepts: Accepts, _| async move {
  ///   while let Some(item) = accepts.next().await? {
  ///     yields.send(item).await?;
  ///   }
  ///   Ok(())
  /// });
  /// let entry = MethodEntry::call(echo)
  ///   .with_shape(Shape::Bidirectional)
  ///   .accepts::<u64>()
  ///   .yields::<u64>();
  /// # let _ = entry;
  /// ```
  #[must_use]
  pub fn bidi<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(HandlerContext, Yields, Accepts, Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), HandlerError>> + Send + 'static,
  {
    Self {
      params,
      body: Body::Bidi(Arc::new(move |context, yields, accepts, arguments| {
        let running = run(context, yields, accepts, arguments);
        Box::pin(async move { running.await.map(|()| Finished::End) })
      })),
    }
  }

  /// How many arguments the method takes.
  #[must_use]
  pub const fn params(&self) -> usize {
    self.params
  }

  /// The shape of the calls the handler's body serves.
  pub(crate) const fn shape(&self) -> Shape {
    match &self.body {
      Body::Unary(_) => Shape::Unary,
      Body::ServerStream(_) => Shape::ServerStream,
      Body::ClientStream(_) => Shape::ClientStream,
      Body::Bidi(_) => Shape::Bidirectional,
    }
  }

  /// Whether the handler's body serves calls of `shape`.
  pub(crate) fn serves(&self, shape: Shape) -> bool {
    self.shape() == shape
  }

  /// Runs the handler. Each body takes the sink or source of its own shape and drops the other.
  pub(crate) fn run(&self, context: HandlerContext, yields: Yields, accepts: Accepts, arguments: Vec<Value>) -> Running {
    match &self.body {
      Body::Unary(run) => run(context, arguments),
      Body::ServerStream(run) => run(context, yields, arguments),
      Body::ClientStream(run) => run(context, accepts, arguments),
      Body::Bidi(run) => run(context, yields, accepts, arguments),
    }
  }
}

impl fmt::Debug for Handler {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter
      .debug_struct("Handler")
      .field("params", &self.params)
      .finish_non_exhaustive()
  }
}

/// What a running handler knows of the session that called it. Cloning it is cheap.
#[derive(Debug, Clone)]
pub struct HandlerContext {
  /// The handle for commands sent to the calling session.
  session: Handle,
  /// The codec negotiated for this session.
  codec: Codec,
  /// The endpoint shared by the calling session and background tasks.
  endpoint: EndpointContext,
  /// The established session that invoked the handler.
  id: Option<Arc<SessionId>>,
  /// The principal the authenticator returned for the calling session.
  principal: Arc<Principal>,
}

impl HandlerContext {
  pub(crate) const fn new(
    session: Handle,
    codec: Codec,
    endpoint: EndpointContext,
    id: Option<Arc<SessionId>>,
    principal: Arc<Principal>,
  ) -> Self {
    Self {
      session,
      codec,
      endpoint,
      id,
      principal,
    }
  }

  pub(crate) const fn codec(&self) -> Codec {
    self.codec
  }

  /// The endpoint handle. Clone it to send from a background task.
  #[must_use]
  pub fn endpoint(&self) -> &EndpointContext {
    &self.endpoint
  }

  /// The public session ID from WELCOME, when established. The ID grants no authority.
  #[must_use]
  pub fn session_id(&self) -> Option<&SessionId> {
    self.id.as_deref()
  }

  /// The principal the authenticator returned for the calling session, fixed for its life
  /// (§7.5). [`Principal::user`] returns `None` for an anonymous session. Use this principal
  /// to name the caller. Never take the caller's identity from a method argument.
  #[must_use]
  pub fn principal(&self) -> &Principal {
    &self.principal
  }

  /// Adds the calling session to `group`. Returns true if the calling session is now a member,
  /// a repeated join included, and false if the context has no registered session or the session has ended.
  ///
  /// # Errors
  ///
  /// Returns [`TooManyGroups`] if the new membership would exceed the registry's per-session limit.
  pub fn join_group(&self, group: &GroupName) -> Result<bool, TooManyGroups> {
    let Some(id) = self.session_id() else {
      return Ok(false);
    };
    self.endpoint.add_to_group(id, group)
  }

  /// Removes the calling session from `group`. Returns true if it was a member.
  pub fn leave_group(&self, group: &str) -> bool {
    self.session_id().is_some_and(|id| self.endpoint.remove_from_group(id, group))
  }

  /// Returns true while the calling session belongs to `group`. Returns false after the
  /// session leaves the group or ends, or if the context has no established session.
  /// This is a snapshot. Another handler on the same session can join or leave the group
  /// between this check and the next step.
  #[must_use]
  pub fn is_in_group(&self, group: &GroupName) -> bool {
    self
      .session_id()
      .is_some_and(|id| self.endpoint.delivery().registry.is_in_group(id, group))
  }

  /// Sends NOTIFY to the session's client, calling its client method `method` with `arguments`
  /// encoded as one array in the session codec (§9.1). Notifications from one handler reach the
  /// client in the order they were sent, on the control stream; nothing orders them against the
  /// call's answer (§8.9). If the command queue stays full for one slow-consumer grace period,
  /// this returns `false` and requests a SLOW_CONSUMER close. The client never answers, so a
  /// notification it cannot take, such as one above its `max_frame`, is dropped and logged.
  ///
  /// Returns `true` once the notification is queued for the session, and `false`, sending
  /// nothing, once the session has ended, including while its last frames are still being
  /// written: a send to an ended session is a no-op (§13.1). A notification queued just before the
  /// session ends is dropped with it. It also returns `false`, sending nothing and logging a
  /// warning with the session ID, for a `method` the server does not declare as a client `notify` method
  /// ([`MethodRegistry::register_client_method`]), one declared as a `call` among them, and for a
  /// number of `arguments` other than its declared params: the manifest lists only the declared
  /// methods, so the client has no handler for anything else. That check comes first, before the
  /// arguments are encoded. A notification that passes is queued as checked, so the session sends
  /// it without decoding it again; a [`Command::Notify`](pavia_proto::session::Command::Notify)
  /// sent through [`Handle::send`] is checked by the session instead.
  ///
  /// # Errors
  ///
  /// [`EncodeError`] when the session codec cannot encode `arguments`, and
  /// [`EncodeError::TooDeep`] when they nest deeper than the client decodes (§12.3), whether or
  /// not the session has ended: the arguments are the handler's mistake, so they are checked
  /// before the notification is queued. Nothing is sent.
  pub async fn notify(&self, method: &MethodName, arguments: Vec<Value>) -> Result<bool, EncodeError> {
    if !notify_declared(&self.endpoint.delivery().client, method, arguments.len(), self.session_id()) {
      return Ok(false);
    }
    let encoded = admit(&Value::Array(arguments), &[self.codec], 0)?;
    let data = encoded.get(self.codec).expect("admitted the session codec").clone();
    Ok(self.session.send_checked(method.as_str().to_owned(), data).await.is_ok())
  }

  /// Sends as [`EndpointContext::notify`] does and names the calling session in warnings.
  ///
  /// # Errors
  ///
  /// The errors of [`EndpointContext::notify`].
  pub async fn notify_target(&self, target: &Target, method: &MethodName, arguments: Vec<Value>) -> Result<(), EncodeError> {
    self.endpoint.notify_from(self.session_id(), target, method, arguments).await
  }

  /// Calls the client method `method` of the session that called this handler and returns its
  /// answer, as [`Handle::call`] does (§8.8).
  /// With default options, the call fails with DEADLINE_EXCEEDED if it has no answer
  /// by [`DEFAULT_CALL_DEADLINE`](crate::sessions::DEFAULT_CALL_DEADLINE).
  /// Use [`CallOptions::without_deadline`] to wait for the answer without a deadline.
  /// A full call queue still holds the caller for at most one slow-consumer grace period.
  ///
  /// # Errors
  ///
  /// The errors of [`Handle::call`].
  pub async fn call(&self, method: &MethodName, arguments: Vec<Value>, options: CallOptions) -> Result<Value, CallError> {
    self.session.call(method, arguments, options).await
  }
}

/// Why a server call or notification is refused before anything is sent (§8.8, §9.1): the server
/// declares no client method of that name, one of the other kind, or one with another number of
/// params.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub(crate) enum Undeclared {
  /// No client method of that name is declared.
  #[error("the client declares no method of this name")]
  Method,
  /// A call to a method declared as a notification.
  #[error("the client method takes NOTIFY, not CALL")]
  NotACall,
  /// A notification to a method declared as a call.
  #[error("the client method takes CALL, not NOTIFY")]
  NotANotification,
  /// A call to a method declared with a streaming shape: this server sends server calls unary
  /// only, since streaming server calls are not implemented.
  #[error("the client method is a {} call; server calls are unary only", manifest_shape(*shape).name())]
  NotUnary {
    /// The shape the method is declared with.
    shape: Shape,
  },
  /// The method is declared with `declared` params and was given `given` arguments.
  #[error("expected {declared} arguments, got {given}")]
  Count {
    /// Params the declaration lists.
    declared: usize,
    /// Arguments the call or notification carries.
    given: usize,
  },
}

impl Undeclared {
  /// Checks a server call of `method` with `given` arguments against the client declarations
  /// `client`.
  pub(crate) fn check_call(client: &ClientMethods, method: &str, given: usize) -> Result<(), Self> {
    let entry = client.get(method).ok_or(Self::Method)?;
    match entry.kind {
      Kind::Call { shape: Shape::Unary, .. } => Self::count(entry, given),
      Kind::Call { shape, .. } => Err(Self::NotUnary { shape }),
      Kind::Notify => Err(Self::NotACall),
    }
  }

  /// Checks a notification of `method` with `given` arguments against the client declarations
  /// `client`.
  pub(crate) fn check_notify(client: &ClientMethods, method: &str, given: usize) -> Result<(), Self> {
    let entry = client.get(method).ok_or(Self::Method)?;
    match entry.kind {
      Kind::Notify => Self::count(entry, given),
      Kind::Call { .. } => Err(Self::NotANotification),
    }
  }

  fn count(entry: &MethodEntry<()>, given: usize) -> Result<(), Self> {
    let declared = entry.signature.params.len();
    if declared == given {
      Ok(())
    } else {
      Err(Self::Count { declared, given })
    }
  }
}

/// Checks the client declaration and logs a single warning when the notification is refused.
pub(crate) fn notify_declared(client: &ClientMethods, method: &MethodName, count: usize, sender: Option<&SessionId>) -> bool {
  if let Err(undeclared) = Undeclared::check_notify(client, method.as_str(), count) {
    tracing::warn!(
      session = sender.map(SessionId::as_str),
      method = method.as_str(),
      reason = %undeclared,
      "notification to the client refused"
    );
    return false;
  }
  true
}

/// Encodes `value` in `codec` as a data section for the client, refusing a value nested deeper
/// than 16 including the `parent` framing containers, which a client may refuse (§12.3).
pub(crate) fn encode(value: &Value, codec: Codec, parent: usize) -> Result<Bytes, EncodeError> {
  let mut encoded = BytesMut::new();
  data::encode_at(value, codec, parent, &mut encoded)?;
  Ok(encoded.freeze())
}

/// How a handler failed (§8.4).
#[derive(Debug)]
#[non_exhaustive]
pub enum HandlerError {
  /// A deliberate error, answered exactly as given.
  Status(StatusError),
  /// Anything else, such as a database or I/O error. A call gets INTERNAL with the configured
  /// generic message, or the error's own text in development mode. In both modes the log joins
  /// the error and its sources with `: `, cuts the text to `MAX_INTERNAL_ERROR_MESSAGE` bytes
  /// and escapes it. Each session logs five failures and one final notice per method and kind.
  Unexpected(Box<dyn Error + Send + Sync>),
  /// The call takes no more items: it was cancelled or has ended, or its session has, which is
  /// what `?` makes of [`ItemError::Refused`] with
  /// [`ItemRefused::Closed`](pavia_proto::session::ItemRefused::Closed). Nothing is logged. A call
  /// still open is answered INTERNAL with the configured generic message; a cancelled one is
  /// answered CANCELLED, and one that has ended gets nothing more.
  Closed,
}

impl HandlerError {
  /// An unexpected failure: anything that converts into a boxed error, an `anyhow::Error` too.
  #[must_use]
  pub fn unexpected(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
    Self::Unexpected(error.into())
  }
}

impl From<StatusError> for HandlerError {
  fn from(status: StatusError) -> Self {
    Self::Status(status)
  }
}

/// A deliberate error: a status that is never OK, a message, and optionally a typed detail and
/// `meta` trailers (§8.4). The detail of a method that declares no error type
/// ([`MethodEntry::error`]) is dropped and logged: its ERROR carries an empty data section.
///
/// ```
/// use pavia_proto::error::ErrorStatus;
/// use pavia_proto::registry::StatusCode;
/// use pavia_server::methods::StatusError;
///
/// let not_found = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
/// let error = StatusError::new(not_found, "no such user");
/// assert_eq!(error.msg(), "no such user");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct StatusError {
  code: ErrorStatus,
  msg: String,
  detail: Option<Value>,
  meta: Option<Meta>,
}

impl StatusError {
  /// An error with `code` and `msg`, no detail and no trailers.
  #[must_use]
  pub fn new(code: ErrorStatus, msg: impl Into<String>) -> Self {
    Self {
      code,
      msg: msg.into(),
      detail: None,
      meta: None,
    }
  }

  /// The same error with a typed detail, sent in the ERROR data section.
  #[must_use]
  pub fn with_detail(mut self, detail: Value) -> Self {
    self.detail = Some(detail);
    self
  }

  /// The same error with `meta` trailers in the ERROR header.
  #[must_use]
  pub fn with_meta(mut self, meta: Meta) -> Self {
    self.meta = Some(meta);
    self
  }

  /// The status.
  #[must_use]
  pub const fn code(&self) -> ErrorStatus {
    self.code
  }

  /// The message.
  #[must_use]
  pub fn msg(&self) -> &str {
    &self.msg
  }

  pub(crate) fn into_parts(self) -> (ErrorStatus, String, Option<Value>, Option<Meta>) {
    (self.code, self.msg, self.detail, self.meta)
  }
}

/// Why a method could not be registered.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum RegisterError {
  /// The name breaks the rule of §8.1.
  #[error(transparent)]
  InvalidName(#[from] InvalidMethodName),
  /// A method with this name is already registered on the same side.
  #[error("method {0} is already registered")]
  Duplicate(MethodName),
  /// The signature does not fit its handler, kind or shape.
  #[error("{}", crate::manifest::lines(.0))]
  Signatures(Vec<SignatureError>),
  /// The contract types do not make a valid `types` table (§12.1).
  #[error("{}", crate::manifest::lines(.0))]
  Types(Vec<TypeError>),
}

/// The client methods a server declares, by name, shared by every session that calls or notifies
/// them.
pub(crate) type ClientMethods = HashMap<MethodName, MethodEntry<()>>;

/// The methods of both sides, built once when the application starts and then only read. A server
/// method carries the handler `H` that runs it; a client method is only declared, since the client
/// runs it (§8.8).
#[derive(Debug, Clone)]
pub struct MethodRegistry<H> {
  server: HashMap<MethodName, MethodEntry<H>>,
  client: Arc<ClientMethods>,
}

impl<H> Default for MethodRegistry<H> {
  fn default() -> Self {
    Self {
      server: HashMap::new(),
      client: Arc::default(),
    }
  }
}

impl<H> MethodRegistry<H> {
  /// A registry with no methods.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Registers `method` as a server method, which the client calls.
  ///
  /// # Errors
  ///
  /// [`RegisterError`] for a name that breaks §8.1 or that the server side already has; the
  /// registered method stays as it was.
  pub fn register_server_method(&mut self, name: &str, mut method: MethodEntry<H>) -> Result<(), RegisterError> {
    method.typing = None;
    register(&mut self.server, MethodName::parse(name)?, method)
  }

  /// Declares `method` as a client method, which the server calls or notifies and the client runs
  /// (§8.8), so it has no handler: `MethodEntry::call(())` or `MethodEntry::notify(())`.
  ///
  /// ```
  /// use pavia_server::methods::{Handler, MethodEntry, MethodRegistry};
  ///
  /// let mut methods = MethodRegistry::<Handler>::new();
  /// methods
  ///   .register_client_method("ui/confirm", MethodEntry::call(()).param::<String>("prompt").returns::<bool>())
  ///   .unwrap();
  /// assert!(methods.client_method("ui/confirm").is_some());
  /// ```
  ///
  /// # Errors
  ///
  /// [`RegisterError`] for a name that breaks §8.1 or that the client side already has; the
  /// registered method stays as it was.
  pub fn register_client_method(&mut self, name: &str, method: MethodEntry<()>) -> Result<(), RegisterError> {
    register(Arc::make_mut(&mut self.client), MethodName::parse(name)?, method)
  }

  /// The server method `name`, which a CALL or NOTIFY from the client resolves to.
  #[must_use]
  pub fn server_method(&self, name: &str) -> Option<&MethodEntry<H>> {
    self.server.get(name)
  }

  pub(crate) fn server_entry(&self, name: &str) -> Option<(&MethodName, &MethodEntry<H>)> {
    self.server.get_key_value(name)
  }

  /// The client method `name`, which a CALL or NOTIFY from the server resolves to.
  #[must_use]
  pub fn client_method(&self, name: &str) -> Option<&MethodEntry<()>> {
    self.client.get(name)
  }

  /// The client declarations, shared with the handlers that call or notify them.
  pub(crate) const fn client_declarations(&self) -> &Arc<ClientMethods> {
    &self.client
  }

  /// Every server method, in no particular order.
  pub fn server_methods(&self) -> impl Iterator<Item = (&MethodName, &MethodEntry<H>)> {
    self.server.iter()
  }

  /// Every client method, in no particular order.
  pub fn client_methods(&self) -> impl Iterator<Item = (&MethodName, &MethodEntry<()>)> {
    self.client.iter()
  }
}

pub(crate) mod registration {
  use std::sync::Arc;

  use super::{Handler, MethodEntry, MethodName, MethodRegistry, RegisterError, Typing, register};

  /// Registers a server method with its resolved contract types.
  ///
  /// # Errors
  ///
  /// Returns [`RegisterError`] for an invalid or duplicate name, a signature that does not match
  /// its handler, or an invalid type table.
  pub fn register_typed(
    methods: &mut MethodRegistry<Handler>,
    name: &str,
    mut method: MethodEntry<Handler>,
  ) -> Result<(), RegisterError> {
    let name = MethodName::parse(name)?;
    method.typing = Some(Arc::new(Typing::resolve(&name, &method)?));
    register(&mut methods.server, name, method)
  }
}

/// Adds `method` to `table` as `name` unless `table` already has it.
fn register<E>(table: &mut HashMap<MethodName, E>, name: MethodName, method: E) -> Result<(), RegisterError> {
  match table.entry(name) {
    Entry::Occupied(entry) => Err(RegisterError::Duplicate(entry.key().clone())),
    Entry::Vacant(entry) => {
      entry.insert(method);
      Ok(())
    }
  }
}

#[cfg(test)]
mod tests;
