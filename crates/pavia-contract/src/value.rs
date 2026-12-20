use std::marker::PhantomData;

use thiserror::Error;

use crate::{Contract, Uuid};

/// A Rust value with the representation described by its [`Contract`] (§12.3).
///
/// Read and write children through [`ValueContext`] so nested conversions share the same limits.
/// Open enums accept an unknown name only as valid manifest text. A catch-all cannot be written,
/// even if its string names a declared variant. Its original payload is no longer available.
///
/// The untyped `pavia_proto::data::Value` never implements this trait. A typed `any` needs its own
/// carrier, independent of the model chosen by the caller.
#[diagnostic::on_unimplemented(
  message = "`{Self}` has no ContractValue mapping (spec 12.3)",
  label = "no contract value conversion",
  note = "derive `pavia_contract::Contract` or implement `ContractValue` for this type"
)]
pub trait ContractValue: Contract + Sized {
  /// Reads one normalized value, taking ownership of its buffers.
  fn read<M: ValueModel>(value: M::Value, context: &mut ValueContext<M>) -> Result<Self, ValueError>;

  /// Builds one normalized value without consuming the application value.
  fn write<M: ValueModel>(&self, context: &mut ValueContext<M>) -> Result<M::Value, ValueError>;
}

/// The operations a codec supplies to move one layer of a normalized value.
pub trait ValueModel {
  /// The codec's owned value, including any children.
  type Value;

  /// Takes apart the outer layer. Child values stay in their original representation.
  fn split(value: Self::Value) -> Result<Node<Self::Value>, ValueError>;

  /// Builds the outer layer around already converted children.
  fn join(node: Node<Self::Value>) -> Result<Self::Value, ValueError>;
}

/// One layer of a contract value. Each child is still a value of the underlying model.
#[derive(Debug)]
#[non_exhaustive]
pub enum Node<V> {
  /// A UUID in network byte order.
  Uuid(Uuid),
  /// List or tuple elements in order.
  Array(Vec<V>),
}

/// Why a Rust value and its normalized form could not be converted.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ValueError {
  /// The value has a different shape.
  #[error("expected {0}")]
  Expected(&'static str),
  /// The conversion crossed a nesting limit.
  #[error("value nests deeper than the depth limit")]
  TooDeep,
}

/// Limits shared by all conversions of one value, including transparent wrappers.
pub struct ValueContext<M> {
  remaining: usize,
  model: PhantomData<M>,
}

impl<M: ValueModel> ValueContext<M> {
  /// Allows at most `steps` conversions on one path, including the root.
  #[must_use]
  pub fn new(steps: usize) -> Self {
    Self {
      remaining: steps,
      model: PhantomData,
    }
  }

  /// Reads a child, counting this conversion even if it consumes no container.
  pub fn read<T: ContractValue>(&mut self, value: M::Value) -> Result<T, ValueError> {
    self.nested(|cx| T::read(value, cx))
  }

  /// Writes a child, counting this conversion even if it produces no container.
  pub fn write<T: ContractValue>(&mut self, value: &T) -> Result<M::Value, ValueError> {
    self.nested(|cx| value.write(cx))
  }

  fn nested<T>(&mut self, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    self.remaining = self.remaining.checked_sub(1).ok_or(ValueError::TooDeep)?;
    let result = convert(self);
    self.remaining += 1;
    result
  }
}
