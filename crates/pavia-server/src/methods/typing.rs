//! The contract types bound by typed registration (§12.1, §12.3).

use std::sync::Arc;

use pavia_contract::TypeTable;
use pavia_contract::manifest::{Call, Method};
use pavia_contract::schema::{Type, Types};

use super::{Handler, MethodEntry, MethodName, RegisterError};
use crate::manifest::resolve_server_method;

/// The parameter tuple and optional call that `register_typed` resolves with the manifest's rules for each shape.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Typing {
  pub(crate) types: Arc<Types>,
  pub(crate) params: Type,
  call: Option<Call>,
}

impl Typing {
  pub(super) fn resolve(name: &MethodName, entry: &MethodEntry<Handler>) -> Result<Self, RegisterError> {
    let mut table = TypeTable::new();
    let method = resolve_server_method(name, entry, &mut table).map_err(RegisterError::Signatures)?;
    let types = table.finish().map_err(RegisterError::Types)?;
    Ok(Self::new(&method, Arc::new(types)))
  }

  pub(super) fn new(method: &Method, types: Arc<Types>) -> Self {
    Self {
      types,
      params: Type::Tuple(method.params().iter().map(|param| param.ty().clone()).collect()),
      call: method.as_call().cloned(),
    }
  }

  pub(crate) fn yields(&self) -> &Type {
    self
      .call
      .as_ref()
      .and_then(Call::yields)
      .expect("a typed sender requires a server_stream or bidi call with yields")
  }

  pub(crate) fn accepts(&self) -> &Type {
    self
      .call
      .as_ref()
      .and_then(Call::accepts)
      .expect("a typed receiver requires a client_stream or bidi call with accepts")
  }

  pub(crate) fn returns(&self) -> &Type {
    self
      .call
      .as_ref()
      .and_then(Call::returns)
      .expect("only unary and client_stream calls send RESULT and both have a return type")
  }

  pub(crate) fn detail(&self) -> Option<&Type> {
    self.call.as_ref().and_then(Call::error_type)
  }

  pub(crate) fn error(&self) -> &Type {
    self
      .detail()
      .expect("the session encodes a detail only when the method declares an error type")
  }
}
