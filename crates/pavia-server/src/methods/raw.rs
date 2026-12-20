use std::any::TypeId;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use pavia_contract::Contract;
use pavia_proto::data::Value;
use pavia_proto::stream::Shape;

use super::{
  Accepts, ClientMethods, ClientRegistration, ContractType, Finished, HandlerContext, HandlerError, MethodName, RegisterError,
  Running, Signature, Typing, Yields,
};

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
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MethodEntry<H> {
  handler: H,
  kind: Kind,
  signature: Signature,
  typing: Option<Arc<Typing>>,
}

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

/// The methods of both sides, built once when the application starts and then only read. A server
/// method carries the handler `H` that runs it; a client method is only declared, since the client
/// runs it (§8.8).
#[derive(Debug, Clone)]
pub struct MethodRegistry<H> {
  server: HashMap<MethodName, MethodEntry<H>>,
  client: Arc<ClientMethods>,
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

  pub(crate) const fn handler(&self) -> &H {
    &self.handler
  }

  pub(crate) const fn kind(&self) -> Kind {
    self.kind
  }

  pub(crate) const fn typing(&self) -> Option<&Arc<Typing>> {
    self.typing.as_ref()
  }

  pub(crate) const fn signature(&self) -> &Signature {
    &self.signature
  }
}

type Run = dyn Fn(HandlerContext, Vec<Value>) -> Running + Send + Sync;

type RunServerStream = dyn Fn(HandlerContext, Yields, Vec<Value>) -> Running + Send + Sync;

type RunClientStream = dyn Fn(HandlerContext, Accepts, Vec<Value>) -> Running + Send + Sync;

type RunBidi = dyn Fn(HandlerContext, Yields, Accepts, Vec<Value>) -> Running + Send + Sync;

#[derive(Clone)]
enum Body {
  Unary(Arc<Run>),
  ServerStream(Arc<RunServerStream>),
  ClientStream(Arc<RunClientStream>),
  Bidi(Arc<RunBidi>),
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
    Fut: Future<Output = Result<Value, HandlerError<Value>>> + Send + 'static,
  {
    Self::with_context(params, move |_, arguments| run(arguments))
  }

  /// A handler for a method with `params` parameters that can fail and reaches the session that
  /// called it through its [`HandlerContext`], to notify the client for one.
  #[must_use]
  pub fn with_context<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(HandlerContext, Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, HandlerError<Value>>> + Send + 'static,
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
  #[must_use]
  pub fn server_stream<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(HandlerContext, Yields, Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), HandlerError<Value>>> + Send + 'static,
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
  #[must_use]
  pub fn client_stream<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(HandlerContext, Accepts, Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, HandlerError<Value>>> + Send + 'static,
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
  #[must_use]
  pub fn bidi<F, Fut>(params: usize, run: F) -> Self
  where
    F: Fn(HandlerContext, Yields, Accepts, Vec<Value>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), HandlerError<Value>>> + Send + 'static,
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
  /// # Errors
  ///
  /// [`RegisterError`] for a name that breaks §8.1 or that the client side already has; the
  /// registered method stays as it was.
  pub fn register_client_method(&mut self, name: &str, method: MethodEntry<()>) -> Result<(), RegisterError> {
    self.register_client_entry(MethodName::parse(name)?, method)
  }

  pub(crate) fn extend(&mut self, staged: Self) {
    self.server.extend(staged.server);
    if !staged.client.is_empty() {
      Arc::make_mut(&mut self.client).extend(Arc::unwrap_or_clone(staged.client));
    }
  }

  pub(crate) fn register_client_entry(&mut self, name: MethodName, method: MethodEntry<()>) -> Result<(), RegisterError> {
    let registration = ClientRegistration {
      entry: method,
      binding: None,
    };
    register(Arc::make_mut(&mut self.client), name, registration)
  }

  pub(crate) fn bind_client(&mut self, name: &MethodName, id: TypeId, typing: Typing) {
    let registration = Arc::make_mut(&mut self.client)
      .get_mut(name.as_str())
      .expect("the client method was staged");
    registration.binding = Some((id, Arc::new(typing)));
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
    self.client.get(name).map(|item| &item.entry)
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
    self.client.iter().map(|(name, item)| (name, &item.entry))
  }
}

impl MethodRegistry<Handler> {
  pub(crate) fn register_typed(&mut self, name: MethodName, mut method: MethodEntry<Handler>) -> Result<(), RegisterError> {
    method.typing = Some(Arc::new(Typing::resolve(&name, &method)?));
    register(&mut self.server, name, method)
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
