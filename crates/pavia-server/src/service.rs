//! Assemble the server and client methods of an endpoint.
//!
//! Fallible methods declared with [`macro@service`] or [`macro@client`] use
//! [`std::result::Result`]. A local type named `Result` cannot replace it.

pub(crate) mod proxy;

pub use proxy::{CallTarget, CallingSession, NotifyError, NotifyTarget};

use std::marker::PhantomData;

use pavia_codec::{ErrorKind, TypedError};
use pavia_contract::ContractValue;
pub use pavia_macros::{ServiceError, client, service};

use crate::methods::registration::{Batch, register_service};
use crate::methods::{self, AcceptError, ItemError, StatusError};
use crate::methods::{Handler, MethodRegistry, RegisterError};

/// The services an endpoint hosts and the client methods it can call.
#[derive(Debug, Default)]
pub struct Services {
  pub(crate) registry: MethodRegistry<Handler>,
}

impl Services {
  /// An endpoint with no registered methods.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Register a service or declare a set of client methods.
  ///
  /// # Errors
  ///
  /// Returns [`RegisterError`] for the first error in batch order. For each method, registration
  /// checks for an invalid name, a duplicate on the same side, an invalid signature or
  /// a contract-type conflict within one method's own signature.
  ///
  /// After the batch passes these checks, registration checks all existing methods again.
  /// A manually registered method with an invalid signature causes every otherwise valid
  /// addition to fail with that method's signature error. Registration then checks for
  /// contract-type conflicts between methods in the batch and with types already registered
  /// on either side of the endpoint.
  ///
  /// If registration fails, all previously registered methods stay unchanged and no new method is added.
  pub fn add(&mut self, service: impl Service) -> Result<&mut Self, RegisterError> {
    register_service(self, service.into_batch())?;
    Ok(self)
  }
}

/// A server implementation or client declaration that [`Services::add`] can register.
#[diagnostic::on_unimplemented(message = "{Self} is not a service. Declare it with #[service] or #[client]")]
pub trait Service {
  #[doc(hidden)]
  fn into_batch(self) -> Batch;
}

/// The default detail type for methods that declare no error detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoDetail {}

/// A method's declared error detail and the status it sends to the caller.
///
/// Return `Result<T, E>` when every failure is a declared error. For streams or unexpected
/// failures, use `Result<T, HandlerError<E>>`. Both forms declare `E` in the manifest and
/// send the same error for `E`. Use [`HandlerError`](crate::methods::HandlerError) alone
/// when the method declares no detail. A status or message change alone leaves the
/// contract fingerprint unchanged.
///
/// Derive [`macro@ServiceError`] on a contract enum or implement the trait yourself, including
/// for a struct. Each mapped variant sends its value as detail. Only include public fields.
/// Keep client text in the detail because an oversized header changes the status to
/// RESOURCE_EXHAUSTED. A decode-only catch-all produces INTERNAL without detail.
///
/// The derive generates no logging or conversions from other errors. Write your own
/// `From<Inner> for E` to discard an inner error and choose a public variant. The `?`
/// operator converts once. In the mixed form, map the inner error to `E` first, or
/// use [`HandlerError::unexpected`](crate::methods::HandlerError::unexpected) to log it
/// on the server and send a generic INTERNAL message by default.
///
/// ```
/// use std::collections::HashMap;
/// use pavia_server::contract::Contract;
/// use pavia_server::methods::HandlerError;
/// use pavia_server::service::{ServiceError, Yields, service};
///
/// #[derive(Contract, ServiceError)]
/// enum SendError {
///   #[service_error(status = NOT_FOUND, msg = "room not found")]
///   RoomNotFound,
///   #[service_error(status = INVALID_ARGUMENT, msg = "maximum {max} characters")]
///   TooLong { max: u32 },
///   #[service_error(status = UNAVAILABLE, msg = "room unavailable")]
///   Unavailable,
/// }
///
/// impl From<std::io::Error> for SendError {
///   fn from(_: std::io::Error) -> Self {
///     Self::Unavailable
///   }
/// }
///
/// #[service]
/// trait Chat {
///   async fn lookup(&self, id: u32) -> Result<String, SendError>;
///   async fn read(&self, id: u32) -> Result<String, HandlerError<SendError>>;
///   async fn stream(&self, #[pavia(yields)] out: Yields<String>) -> Result<(), HandlerError<SendError>>;
/// }
///
/// struct Rooms {
///   rooms: HashMap<u32, String>,
/// }
///
/// impl Rooms {
///   async fn load(&self, room: String) -> std::io::Result<String> {
///     Ok(room)
///   }
/// }
///
/// impl Chat for Rooms {
///   async fn lookup(&self, id: u32) -> Result<String, SendError> {
///     self.rooms.get(&id).cloned().ok_or(SendError::RoomNotFound)
///   }
///
///   async fn read(&self, id: u32) -> Result<String, HandlerError<SendError>> {
///     let room = self.lookup(id).await?;
///     Ok(self.load(room).await.map_err(HandlerError::unexpected)?)
///   }
///
///   async fn stream(&self, mut out: Yields<String>) -> Result<(), HandlerError<SendError>> {
///     out.send(String::from("first")).await?;
///     Err(SendError::RoomNotFound.into())
///   }
/// }
///
/// fn mapped(result: std::io::Result<()>) -> Result<(), HandlerError<SendError>> {
///   result.map_err(SendError::from)?;
///   Ok(())
/// }
/// ```
#[diagnostic::on_unimplemented(message = "error detail `{Self}` must implement `pavia_server::service::ServiceError`")]
pub trait ServiceError: ContractValue {
  /// Choose the status, public message, optional detail and trailers for this error.
  fn into_status(self) -> StatusError<Self>;
}

impl<E: ServiceError> From<E> for methods::HandlerError<E> {
  fn from(error: E) -> Self {
    Self::Status(error.into_status())
  }
}

/// The caller's stream of items. Reading an item grants the caller more credit.
#[derive(Debug)]
pub struct Accepts<T> {
  inner: methods::Accepts,
  item: PhantomData<fn() -> T>,
}

impl<T: ContractValue> Accepts<T> {
  pub(crate) fn new(inner: methods::Accepts) -> Self {
    Self {
      inner,
      item: PhantomData,
    }
  }

  /// Wait for the next item, or return `None` once the caller ends its stream.
  /// Dropping this future while waiting leaves the item for the next read.
  ///
  /// # Errors
  ///
  /// Invalid items and conversion limits fail the call with INVALID_ARGUMENT, even if
  /// the handler ignores the error. Other conversion failures are server faults.
  /// Validate application rules in the handler so it can choose the caller's status.
  /// A canceled or closed call returns [`AcceptError::Closed`].
  pub async fn next(&mut self) -> Result<Option<T>, AcceptError> {
    self.inner.next_with(pavia_codec::from_value).await
  }
}

/// The stream of items a handler sends to its caller.
#[derive(Debug)]
pub struct Yields<T> {
  inner: methods::Yields,
  item: PhantomData<fn(T)>,
}

impl<T: ContractValue> Yields<T> {
  pub(crate) fn new(inner: methods::Yields) -> Self {
    Self {
      inner,
      item: PhantomData,
    }
  }

  /// Send an item, waiting for the session to accept it.
  ///
  /// # Errors
  ///
  /// Returns [`ItemError::Encode`] when the session codec cannot represent the item or a
  /// nesting limit stops conversion or encoding. Other conversion errors and type mismatches
  /// return [`ItemError::Typed`]. A session refusal returns [`ItemError::Refused`].
  pub async fn send(&mut self, item: T) -> Result<(), ItemError> {
    self.inner.send_with(move || pavia_codec::to_value(&item)).await
  }
}

pub(crate) fn exceeds_limit(error: &TypedError) -> bool {
  matches!(error.kind(), ErrorKind::TooDeep | ErrorKind::OverBudget)
}

pub(crate) mod adapter {
  use pavia_contract::ContractValue;
  use pavia_proto::data::Value;
  use pavia_proto::error::ErrorStatus;

  use super::{Accepts, NoDetail, ServiceError, Yields, exceeds_limit};
  use crate::methods::{self, HandlerContext, HandlerError, MethodEntry, StatusError};

  mod sealed {
    use super::{Accepts, HandlerContext, HandlerError, ServiceError, Yields};

    pub struct Failing;

    pub trait Sealed<Args = ()> {}

    impl<S, E> Sealed<(S, E)> for Result<S, E> {}

    impl Sealed for HandlerContext {}

    impl<D> Sealed<Failing> for HandlerError<D> {}

    impl<E: ServiceError> Sealed<Failing> for E {}

    impl<T> Sealed for Accepts<T> {}

    impl<T> Sealed for Yields<T> {}
  }

  #[diagnostic::on_unimplemented(
    message = "expected `std::result::Result<Success, Error>`",
    label = "use std::result::Result here"
  )]
  /// Checks that a fallible method returns the standard result type.
  #[doc(hidden)]
  pub trait Settle<S, E>: sealed::Sealed<(S, E)> {
    /// Returns the success or error unchanged.
    fn into_result(self) -> Result<S, E>;
  }

  #[diagnostic::do_not_recommend]
  impl<S, E> Settle<S, E> for Result<S, E> {
    fn into_result(self) -> Self {
      self
    }
  }

  #[diagnostic::on_unimplemented(
    message = "expected `pavia_server::methods::HandlerContext`",
    label = "use HandlerContext here"
  )]
  /// Identifies the context parameter of a service method.
  #[doc(hidden)]
  pub trait Context: sealed::Sealed {
    /// Supplies the context for this invocation.
    fn from_context(context: HandlerContext) -> Self;
  }

  #[diagnostic::do_not_recommend]
  impl Context for HandlerContext {
    fn from_context(context: HandlerContext) -> Self {
      context
    }
  }

  #[diagnostic::on_unimplemented(
    message = "expected `pavia_server::methods::HandlerError`, `HandlerError<D>` or `D` where `D: pavia_server::service::ServiceError`",
    label = "use a handler error here"
  )]
  /// Describes the error of a fallible service method.
  #[doc(hidden)]
  pub trait Failure: sealed::Sealed<sealed::Failing> {
    /// The declared error detail, or `NoDetail` for an untyped error.
    type Detail;
    /// Adds the error detail type to the method signature when present.
    fn declare<H>(entry: MethodEntry<H>) -> MethodEntry<H>;
    /// Converts any typed detail to a protocol value.
    fn into_handler_error(self) -> HandlerError<Value>;
  }

  /// Registers a fallible method with the conversion for its declared error.
  pub fn declare_error<E: Failure, H>(build: impl FnOnce(fn(E) -> HandlerError<Value>) -> MethodEntry<H>) -> MethodEntry<H> {
    E::declare(build(E::into_handler_error))
  }

  #[diagnostic::do_not_recommend]
  impl Failure for HandlerError {
    type Detail = NoDetail;

    fn declare<H>(entry: MethodEntry<H>) -> MethodEntry<H> {
      entry
    }

    fn into_handler_error(self) -> HandlerError<Value> {
      methods::into_handler_error(self, |never| match never {})
    }
  }

  #[diagnostic::do_not_recommend]
  impl<D: ServiceError> Failure for HandlerError<D> {
    type Detail = D;

    fn declare<H>(entry: MethodEntry<H>) -> MethodEntry<H> {
      entry.error::<Self::Detail>()
    }

    fn into_handler_error(self) -> HandlerError<Value> {
      methods::into_handler_error(self, |detail| pavia_codec::to_value(&detail))
    }
  }

  #[diagnostic::do_not_recommend]
  impl<E: ServiceError> Failure for E {
    type Detail = E;

    fn declare<H>(entry: MethodEntry<H>) -> MethodEntry<H> {
      HandlerError::<E>::declare(entry)
    }

    fn into_handler_error(self) -> HandlerError<Value> {
      HandlerError::from(self).into_handler_error()
    }
  }

  #[diagnostic::on_unimplemented(
    message = "expected `pavia_server::service::Accepts<T>` where `T: ContractValue` for `accepts`",
    label = "use Accepts here"
  )]
  /// Identifies the incoming stream parameter.
  #[doc(hidden)]
  pub trait Input: sealed::Sealed {
    /// The contract type of each stream item.
    type Item: ContractValue;
    /// Wraps the incoming stream for the method.
    fn from_stream(stream: methods::Accepts) -> Self;
  }

  #[diagnostic::do_not_recommend]
  impl<T: ContractValue> Input for Accepts<T> {
    type Item = T;

    fn from_stream(stream: methods::Accepts) -> Self {
      Self::new(stream)
    }
  }

  #[diagnostic::on_unimplemented(
    message = "expected `pavia_server::service::Yields<T>` where `T: ContractValue` for `yields`",
    label = "use Yields here"
  )]
  /// Identifies the outgoing stream parameter.
  #[doc(hidden)]
  pub trait Output: sealed::Sealed {
    /// The contract type of each stream item.
    type Item: ContractValue;
    /// Wraps the outgoing stream for the method.
    fn from_stream(stream: methods::Yields) -> Self;
  }

  #[diagnostic::do_not_recommend]
  impl<T: ContractValue> Output for Yields<T> {
    type Item = T;

    fn from_stream(stream: methods::Yields) -> Self {
      Self::new(stream)
    }
  }

  /// Reads the argument tuple within the configured limits.
  pub fn read_arguments<T: ContractValue>(ctx: &HandlerContext, args: Vec<Value>) -> Result<T, HandlerError<Value>> {
    pavia_codec::from_value(Value::Array(args), ctx.limits()).map_err(|error| {
      if exceeds_limit(&error) {
        StatusError::new(ErrorStatus::INVALID_ARGUMENT, "arguments exceed conversion limits")
          .without_detail()
          .into()
      } else {
        HandlerError::unexpected(error)
      }
    })
  }
}
