use std::marker::PhantomData;

use thiserror::Error;

use crate::{Bytes, Contract, Timestamp, Uuid};

mod containers;
mod primitives;

/// A Rust value with the representation described by its [`Contract`] (§12.3).
///
/// Read and write children through [`ValueContext`] so nested conversions share the same limits.
/// Open enums accept an unknown name only as valid manifest text. A catch-all cannot be written,
/// even if its string names a declared variant. Its original payload is no longer available.
///
/// Reading a HashMap constructs its hasher with Default. The hasher processes peer keys. A fixed
/// seed can expose the receiver to collisions. Nested options share one null representation,
/// so reading a null always returns the outer None.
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

  /// Whether an optional value is absent.
  fn is_null(value: &Self::Value) -> bool;

  /// Takes apart the outer layer. Child values stay in their original representation.
  fn split(value: Self::Value) -> Result<Node<Self::Value>, ValueError>;

  /// Builds the outer layer around already converted children.
  fn join(node: Node<Self::Value>) -> Result<Self::Value, ValueError>;
}

/// One layer of a contract value. Each child is still a value of the underlying model.
#[derive(Debug)]
#[non_exhaustive]
pub enum Node<V> {
  /// The unit value or an absent option.
  Null,
  /// A boolean.
  Bool(bool),
  /// A signed or unsigned integer without a floating-point intermediate.
  Integer(i128),
  /// A single or double precision number.
  Float(f64),
  /// A UTF-8 string.
  Text(String),
  /// A byte string.
  Bytes(Bytes),
  /// An instant in milliseconds.
  Timestamp(Timestamp),
  /// A UUID in network byte order.
  Uuid(Uuid),
  /// List or tuple elements in order.
  Array(Vec<V>),
  /// Map entries in the order supplied by the model.
  Map(Vec<(V, V)>),
}

/// Why a Rust value and its normalized form could not be converted.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ValueError {
  /// The value has a different shape.
  #[error("expected {0}")]
  Expected(&'static str),
  /// A number or timestamp cannot be represented by its contract type.
  #[error("out of range for {0}")]
  OutOfRange(&'static str),
  /// Two entries use the same key.
  #[error("duplicate map key")]
  DuplicateKey,
  /// The destination storage would exceed its allowance.
  #[error("converted value exceeds the storage limit")]
  OverBudget,
  /// The conversion crossed a nesting limit.
  #[error("value nests deeper than the depth limit")]
  TooDeep,
}

/// Limits shared by all conversions of one value, including transparent wrappers.
pub struct ValueContext<M> {
  remaining: usize,
  depth: usize,
  budget: usize,
  path: String,
  model: PhantomData<M>,
}

impl<M: ValueModel> ValueContext<M> {
  /// Limits conversion steps per path, nested containers and destination storage in bytes.
  #[must_use]
  pub fn new(steps: usize, depth: usize, budget: usize) -> Self {
    Self {
      remaining: steps,
      depth,
      budget,
      path: String::new(),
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

  /// The path from the root to a failed conversion, excluding the root marker.
  #[must_use]
  pub fn path(&self) -> &str {
    &self.path
  }

  /// Counts an array or map on the current path.
  pub fn container<T>(&mut self, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    self.depth = self.depth.checked_sub(1).ok_or(ValueError::TooDeep)?;
    let result = convert(self);
    self.depth += 1;
    result
  }

  /// Adds the position of a list or tuple element only on failure.
  pub fn index<T>(&mut self, index: usize, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    convert(self).inspect_err(|_| self.path.insert_str(0, &format!("[{index}]")))
  }

  fn key<T>(&mut self, key: &str, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    convert(self).inspect_err(|_| {
      let shown = crate::manifest::escaped_within(key, crate::manifest::MAX_NAME_BYTES);
      self.path.insert_str(0, &format!("[\"{shown}\"]"));
    })
  }

  fn charge(&mut self, slots: usize, size: usize) -> Result<(), ValueError> {
    let bytes = slots.checked_mul(size).ok_or(ValueError::OverBudget)?;
    self.budget = self.budget.checked_sub(bytes).ok_or(ValueError::OverBudget)?;
    Ok(())
  }

  fn nested<T>(&mut self, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    self.remaining = self.remaining.checked_sub(1).ok_or(ValueError::TooDeep)?;
    let result = convert(self);
    self.remaining += 1;
    result
  }
}
