use std::any::TypeId;
use std::sync::Arc;

use pavia_codec::TypedError;
use pavia_contract::ContractValue;
use pavia_proto::data::{DataLimits, Value};
use pavia_proto::registry::StatusCode;
use pavia_proto::session_id::SessionId;
use thiserror::Error;

use crate::methods::{ClientRegistration, HandlerContext, MethodName, Typing, Undeclared};
use crate::sessions::{CallError, CallOptions};

/// The session that invoked a handler, borrowed for a client proxy.
#[derive(Debug, Clone, Copy)]
pub struct CallingSession<'a>(&'a HandlerContext);

impl<'a> CallingSession<'a> {
  pub(crate) fn new(context: &'a HandlerContext) -> Self {
    Self(context)
  }
}

/// A destination for notifications from a generated client proxy.
pub trait NotifyTarget: sealed::Notify<Self::Sent> + Sync {
  /// The queue outcome. For the calling session this is true if the notification was queued.
  type Sent;
}

/// A proxy destination identifying exactly one session.
pub trait CallTarget: NotifyTarget + sealed::Call {}

impl NotifyTarget for CallingSession<'_> {
  type Sent = bool;
}

impl CallTarget for CallingSession<'_> {}

/// A typed notification refused before reaching a session queue.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum NotifyError {
  /// The endpoint did not register this client declaration.
  #[error("client notification is not registered")]
  Unregistered,
  /// An argument could not be converted to a contract value.
  #[error("notification argument conversion failed")]
  Conversion(#[source] TypedError),
  /// The codec could not encode the declared arguments.
  #[error("notification encoding failed")]
  Encoding(#[source] TypedError),
}

mod sealed {
  use super::*;

  pub trait Notify<S> {
    fn send_notification(
      &self,
      id: TypeId,
      method: &str,
      count: usize,
      arguments: impl FnOnce() -> Result<Vec<Value>, TypedError> + Send,
    ) -> impl Future<Output = Result<S, NotifyError>> + Send;
  }

  pub trait Call {
    fn send_call<R: ContractValue, D>(
      &self,
      id: TypeId,
      method: &str,
      count: usize,
      arguments: impl FnOnce() -> Result<Vec<Value>, TypedError> + Send,
      options: CallOptions,
      detail: Option<Decode<D>>,
    ) -> impl Future<Output = Result<R, CallError<D>>> + Send;
  }
}

fn binding<'a>(
  ctx: &'a HandlerContext,
  id: TypeId,
  method: &str,
  count: usize,
  check: fn(&ClientRegistration, usize) -> Result<(), Undeclared>,
) -> Result<(&'a MethodName, &'a Arc<Typing>), Undeclared> {
  let (name, registration) = ctx
    .endpoint()
    .delivery()
    .client
    .get_key_value(method)
    .ok_or(Undeclared::Method)?;
  check(registration, count)?;
  match &registration.binding {
    Some((registered, typing)) if *registered == id => Ok((name, typing)),
    _ => Err(Undeclared::OtherDeclaration),
  }
}

impl sealed::Notify<bool> for CallingSession<'_> {
  async fn send_notification(
    &self,
    id: TypeId,
    method: &str,
    count: usize,
    arguments: impl FnOnce() -> Result<Vec<Value>, TypedError> + Send,
  ) -> Result<bool, NotifyError> {
    let ctx = self.0;
    let (name, typing) = binding(ctx, id, method, count, Undeclared::notify).map_err(|undeclared| {
      tracing::warn!(
        session = ctx.session_id().map(SessionId::as_str),
        method,
        reason = %undeclared,
        "notification to the client refused"
      );
      NotifyError::Unregistered
    })?;
    let args = Value::Array(arguments().map_err(NotifyError::Conversion)?);
    let data = pavia_codec::encode(&typing.params, &typing.types, &args, ctx.codec()).map_err(NotifyError::Encoding)?;
    Ok(
      ctx
        .session()
        .send_checked(name.as_str().to_owned(), data.into())
        .await
        .is_ok(),
    )
  }
}

/// Sends a generated notification after checking its client declaration.
pub async fn notify<C: 'static, T: NotifyTarget>(
  target: &T,
  method: &'static str,
  count: usize,
  arguments: impl FnOnce() -> Result<Vec<Value>, TypedError> + Send,
) -> Result<T::Sent, NotifyError> {
  target.send_notification(TypeId::of::<C>(), method, count, arguments).await
}

type Decode<D> = fn(Value, DataLimits) -> Result<D, TypedError>;

/// Calls a declared client method and decodes its result.
pub async fn call<C: 'static, T: CallTarget, R: ContractValue, D>(
  target: &T,
  method: &'static str,
  count: usize,
  arguments: impl FnOnce() -> Result<Vec<Value>, TypedError> + Send,
  options: CallOptions,
  detail: Option<Decode<D>>,
) -> Result<R, CallError<D>> {
  target
    .send_call(TypeId::of::<C>(), method, count, arguments, options, detail)
    .await
}

impl sealed::Call for CallingSession<'_> {
  async fn send_call<R: ContractValue, D>(
    &self,
    id: TypeId,
    method: &str,
    count: usize,
    arguments: impl FnOnce() -> Result<Vec<Value>, TypedError> + Send,
    options: CallOptions,
    detail: Option<Decode<D>>,
  ) -> Result<R, CallError<D>> {
    let ctx = self.0;
    let Ok((name, typing)) = binding(ctx, id, method, count, Undeclared::call) else {
      return Err(CallError::new(
        StatusCode::Unimplemented,
        "client call is not registered",
        true,
        None,
      ));
    };
    let args = arguments().map_err(|error| CallError::new(StatusCode::InvalidArgument, error.to_string(), true, None))?;
    match ctx
      .session()
      .call_with_typing(name, args, options, Some(Arc::clone(typing)))
      .await
    {
      Ok(value) => pavia_codec::from_value(value, ctx.limits()).map_err(|_| CallError::undecodable("RESULT")),
      Err(error) => Err(
        error
          .map_detail(|value| detail.and_then(|decode| decode(value, ctx.limits()).ok()).ok_or(()))
          .unwrap_or_else(|()| CallError::undecodable("ERROR detail")),
      ),
    }
  }
}
