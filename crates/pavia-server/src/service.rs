//! Assemble the server and client methods of an endpoint.

use crate::methods::registration::{Batch, register_service};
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
pub trait Service {
  #[doc(hidden)]
  fn into_batch(self) -> Batch<'static>;
}
