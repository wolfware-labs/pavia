//! Method names, handler context and errors (§8.1).
//!
//! Each segment of a method name such as `chat/send` matches `[A-Za-z_][A-Za-z0-9_]*`.
//! Names are case-sensitive. A server method and a client method may share a name.
//! [`Services::add`](crate::service::Services::add) checks names during registration.
//!
//! A handler can use [`HandlerContext`] to read the caller's principal, check group membership,
//! notify the client (§9.1), call a client method (§8.8) or notify a target of sessions (§13.1).
//! Any task can use an [`EndpointContext`] to notify targets, manage groups and call a client.
//! A [`HandlerError`] can carry a deliberate [`StatusError`] or an unexpected failure.
//! The server answers an unexpected failure with INTERNAL (§8.4).

use std::any::{self, TypeId};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use pavia_contract::schema::Type;
use pavia_contract::{Contract, TypeError, TypeTable};
use pavia_proto::data::{self, Codec, DataLimits, EncodeError, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::frame::Meta;
use pavia_proto::session_id::SessionId;
use pavia_proto::stream::Shape;
use thiserror::Error;

use crate::auth::Principal;
pub use crate::delivery::EndpointContext;
use crate::encoded::admit;
use crate::manifest::{SignatureError, manifest_shape};
use crate::service::NoDetail;
use crate::sessions::{CallError, CallOptions, GroupName, Handle, Target, TooManyGroups};

pub(crate) mod accepts;
pub(crate) mod raw;
mod typing;
pub(crate) mod yields;

pub(crate) use raw::{Handler, Kind, MethodEntry, MethodRegistry};

pub(crate) use typing::Typing;

pub use accepts::AcceptError;
pub(crate) use accepts::Accepts;
pub(crate) use accepts::{Delivered, InputState, ItemFailure};
pub use yields::ItemError;
pub(crate) use yields::Yielded;
pub(crate) use yields::Yields;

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

pub(crate) type Running = Pin<Box<dyn Future<Output = Result<Finished, HandlerError<Value>>> + Send>>;

/// How a handler's run ended without an error: the RESULT value of a unary or client-stream call, or
/// the END of a server-stream or bidirectional call.
#[derive(Debug)]
pub(crate) enum Finished {
  Result(Value),
  End,
}

/// What a running handler knows of the session that called it. Cloning it is cheap.
#[derive(Debug, Clone)]
pub struct HandlerContext {
  /// The handle for commands sent to the calling session.
  session: Handle,
  /// The codec negotiated for this session.
  codec: Codec,
  /// The limits for decoding data from the calling session.
  limits: DataLimits,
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
    limits: DataLimits,
    endpoint: EndpointContext,
    id: Option<Arc<SessionId>>,
    principal: Arc<Principal>,
  ) -> Self {
    Self {
      session,
      codec,
      limits,
      endpoint,
      id,
      principal,
    }
  }

  pub(crate) const fn session(&self) -> &Handle {
    &self.session
  }

  pub(crate) const fn codec(&self) -> Codec {
    self.codec
  }

  pub(crate) const fn limits(&self) -> DataLimits {
    self.limits
  }

  /// Borrow the calling session as the target of a typed client proxy.
  #[must_use]
  pub fn calling_session(&self) -> crate::service::CallingSession<'_> {
    crate::service::CallingSession::new(self)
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
  /// in [`Services`](crate::service::Services), including one declared as a `call`, and for a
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
  pub async fn call(
    &self,
    method: &MethodName,
    arguments: Vec<Value>,
    options: CallOptions,
  ) -> Result<Value, CallError<Value>> {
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
    Self::call(client.get(method).ok_or(Self::Method)?, given)
  }

  pub(crate) fn call(registration: &ClientRegistration, given: usize) -> Result<(), Self> {
    let entry = &registration.entry;
    match entry.kind() {
      Kind::Call { shape: Shape::Unary, .. } => Self::count(entry, given),
      Kind::Call { shape, .. } => Err(Self::NotUnary { shape }),
      Kind::Notify => Err(Self::NotACall),
    }
  }

  /// Checks a notification of `method` with `given` arguments against the client declarations
  /// `client`.
  pub(crate) fn check_notify(client: &ClientMethods, method: &str, given: usize) -> Result<(), Self> {
    Self::notify(client.get(method).ok_or(Self::Method)?, given)
  }

  pub(crate) fn notify(registration: &ClientRegistration, given: usize) -> Result<(), Self> {
    let entry = &registration.entry;
    match entry.kind() {
      Kind::Notify => Self::count(entry, given),
      Kind::Call { .. } => Err(Self::NotANotification),
    }
  }

  fn count(entry: &MethodEntry<()>, given: usize) -> Result<(), Self> {
    let declared = entry.signature().params.len();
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
pub enum HandlerError<D = NoDetail> {
  /// A deliberate error. A call gets the status as its answer. For a notification, the server only logs it.
  Status(StatusError<D>),
  /// An unexpected error, such as an I/O failure, that the session logs.
  /// A call gets an INTERNAL answer. A notification gets no answer.
  Unexpected(Box<dyn Error + Send + Sync>),
  /// The call takes no more items: it was cancelled or has ended, or its session has, which is
  /// what `?` makes of [`ItemError::Refused`] with
  /// [`ItemRefused::Closed`](pavia_proto::session::ItemRefused::Closed). Nothing is logged. A call
  /// still open is answered INTERNAL with the configured generic message; a cancelled one is
  /// answered CANCELLED, and one that has ended gets nothing more.
  Closed,
}

impl<D> HandlerError<D> {
  /// An unexpected failure: anything that converts into a boxed error, an `anyhow::Error` too.
  #[must_use]
  pub fn unexpected(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
    Self::Unexpected(error.into())
  }
}

impl<D> From<StatusError<D>> for HandlerError<D> {
  fn from(status: StatusError<D>) -> Self {
    Self::Status(status)
  }
}

pub(crate) fn into_handler_error<D>(
  error: HandlerError<D>,
  encode: impl FnOnce(D) -> Result<Value, pavia_codec::TypedError>,
) -> HandlerError<Value> {
  match error {
    HandlerError::Status(status) => {
      let (code, msg, detail, meta) = status.into_parts();
      match detail.map(encode).transpose() {
        Ok(detail) => HandlerError::Status(StatusError { code, msg, detail, meta }),
        Err(error) => HandlerError::unexpected(error),
      }
    }
    HandlerError::Unexpected(error) => HandlerError::Unexpected(error),
    HandlerError::Closed => HandlerError::Closed,
  }
}

/// A deliberate error: a status that is never OK, a message, and optionally a typed detail and
/// `meta` trailers (§8.4). If the method declares no error type, the server drops the detail,
/// logs the omission and sends ERROR with an empty data section.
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
pub struct StatusError<D = NoDetail> {
  code: ErrorStatus,
  msg: String,
  detail: Option<D>,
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
  pub fn with_detail<D>(self, detail: D) -> StatusError<D> {
    self.detail_as(Some(detail))
  }

  /// Use this status for a method that declares a detail type, without sending a detail.
  #[must_use]
  pub fn without_detail<D>(self) -> StatusError<D> {
    self.detail_as(None)
  }

  fn detail_as<D>(self, detail: Option<D>) -> StatusError<D> {
    StatusError {
      code: self.code,
      msg: self.msg,
      detail,
      meta: self.meta,
    }
  }
}

impl<D> StatusError<D> {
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

  pub(crate) fn into_parts(self) -> (ErrorStatus, String, Option<D>, Option<Meta>) {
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

#[derive(Debug, Clone)]
pub(crate) struct ClientRegistration {
  entry: MethodEntry<()>,
  pub(crate) binding: Option<(TypeId, Arc<Typing>)>,
}

/// The client methods a server declares, by name, shared by every session that calls or notifies
/// them.
pub(crate) type ClientMethods = HashMap<MethodName, ClientRegistration>;

pub(crate) mod registration {
  use std::sync::Arc;

  use pavia_contract::TypeTable;
  use pavia_contract::schema::Types;

  use super::{Handler, MethodEntry, MethodName, MethodRegistry, RegisterError, TypeId, Typing};
  use crate::manifest::{resolve_client_method, resolve_server_method, sorted};
  use crate::service::Services;

  /// One service's methods, staged together for registration.
  pub enum Batch {
    /// Methods the server handles.
    Server(Vec<(&'static str, MethodEntry<Handler>)>),
    /// Methods the client handles.
    Client(Vec<(&'static str, MethodEntry<()>)>),
    /// Client methods associated with a generated proxy.
    TypedClient(TypeId, Vec<(&'static str, MethodEntry<()>)>),
  }

  /// Associates a batch of client methods with its declaration type.
  pub fn register_typed_client<C: 'static>(entries: Vec<(&'static str, MethodEntry<()>)>) -> Batch {
    Batch::TypedClient(TypeId::of::<C>(), entries)
  }

  /// Registers the entire batch after checking its names, signatures and types against the existing services.
  pub fn register_service(services: &mut Services, batch: Batch) -> Result<(), RegisterError> {
    let mut staged = MethodRegistry::new();
    let methods = &mut services.registry;
    let identity = match &batch {
      Batch::TypedClient(id, _) => Some(*id),
      _ => None,
    };
    let mut client_types = Types::new();
    let mut bindings = Vec::new();
    match batch {
      Batch::Server(entries) => {
        for (name, entry) in entries {
          let name = MethodName::parse(name)?;
          if methods.server_method(name.as_str()).is_some() || staged.server_method(name.as_str()).is_some() {
            return Err(RegisterError::Duplicate(name));
          }
          staged.register_typed(name, entry)?;
        }
      }
      Batch::Client(entries) | Batch::TypedClient(_, entries) => {
        for (name, entry) in entries {
          let name = MethodName::parse(name)?;
          if methods.client_method(name.as_str()).is_some() || staged.client_method(name.as_str()).is_some() {
            return Err(RegisterError::Duplicate(name));
          }
          let mut scratch = TypeTable::new();
          let method = resolve_client_method(&name, &entry, &mut scratch).map_err(RegisterError::Signatures)?;
          let types = scratch.finish().map_err(RegisterError::Types)?;
          if identity.is_some() {
            client_types.extend(types);
            bindings.push((name.clone(), method));
          }
          staged.register_client_entry(name, entry)?;
        }
      }
    }
    let mut table = TypeTable::new();
    for (name, entry) in sorted(methods.server_methods().chain(staged.server_methods())) {
      resolve_server_method(name, entry, &mut table).map_err(RegisterError::Signatures)?;
    }
    for (name, entry) in sorted(methods.client_methods().chain(staged.client_methods())) {
      resolve_client_method(name, entry, &mut table).map_err(RegisterError::Signatures)?;
    }
    table.finish().map_err(RegisterError::Types)?;
    if let Some(id) = identity {
      let types = Arc::new(client_types);
      for (name, method) in bindings {
        staged.bind_client(&name, id, Typing::new(&method, Arc::clone(&types)));
      }
    }
    methods.extend(staged);
    Ok(())
  }

  /// Registers a server method and its handler under the given wire name.
  pub fn register_server_method(
    services: &mut Services,
    name: &str,
    method: MethodEntry<Handler>,
  ) -> Result<(), RegisterError> {
    services.registry.register_server_method(name, method)
  }

  /// Declares a method the server can call or notify on the client.
  pub fn register_client_method(services: &mut Services, name: &str, method: MethodEntry<()>) -> Result<(), RegisterError> {
    services.registry.register_client_method(name, method)
  }

  /// Registers a server method with its resolved contract types.
  pub fn register_typed(services: &mut Services, name: &str, method: MethodEntry<Handler>) -> Result<(), RegisterError> {
    services.registry.register_typed(MethodName::parse(name)?, method)
  }
}

#[cfg(test)]
mod tests;
