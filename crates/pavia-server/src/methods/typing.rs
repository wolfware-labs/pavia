use pavia_contract::TypeTable;
use pavia_contract::manifest::Call;
use pavia_contract::schema::{Type, Types};

use super::{Handler, MethodEntry, MethodName, RegisterError};
use crate::manifest::{ExportError, resolve_server_method};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Typing {
  pub(crate) types: Types,
  pub(crate) params: Type,
  pub(crate) call: Option<Call>,
}

impl Typing {
  pub(super) fn resolve(name: &MethodName, entry: &MethodEntry<Handler>) -> Result<Self, RegisterError> {
    let mut table = TypeTable::new();
    let method = resolve_server_method(name, entry, &mut table)
      .map_err(|errors| RegisterError::Types(ExportError::Signatures(errors).to_string()))?;
    let types = table
      .finish()
      .map_err(|errors| RegisterError::Types(ExportError::Types(errors).to_string()))?;
    Ok(Self {
      types,
      params: Type::Tuple(method.params().iter().map(|param| param.ty().clone()).collect()),
      call: method.as_call().cloned(),
    })
  }
}
