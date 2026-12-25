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
  ///
  /// # Errors
  ///
  /// Invalid input can produce [`ValueError::Expected`], [`ValueError::OutOfRange`],
  /// [`ValueError::DuplicateKey`], [`ValueError::MissingField`] or [`ValueError::UnknownVariant`].
  /// Exceeding a limit produces [`ValueError::TooDeep`] or [`ValueError::OverBudget`].
  /// The model and child conversions can also return their own errors.
  fn read<M: ValueModel>(value: M::Value, context: &mut ValueContext<M>) -> Result<Self, ValueError>;

  /// Builds one normalized value without consuming the application value.
  ///
  /// # Errors
  ///
  /// Writing a catch-all returns [`ValueError::CatchAllNotEncodable`]. A value the model cannot
  /// represent returns [`ValueError::Expected`] or [`ValueError::OutOfRange`]. Excessive nesting
  /// returns [`ValueError::TooDeep`]. The model and child conversions can also return their own errors.
  fn write<M: ValueModel>(&self, context: &mut ValueContext<M>) -> Result<M::Value, ValueError>;
}

/// The operations a codec supplies to move one layer of a normalized value.
pub trait ValueModel {
  /// The codec's owned value, including any children.
  type Value;

  /// Whether an optional value is absent.
  fn is_null(value: &Self::Value) -> bool;

  /// Borrows a text key so a struct can check duplicates in place.
  fn text(value: &Self::Value) -> Option<&str>;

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
  #[error("{0} out of range")]
  OutOfRange(&'static str),
  /// Two entries use the same key.
  #[error("key {0:?} appears twice")]
  DuplicateKey(String),
  /// A required struct field was absent.
  #[error("missing field {0:?}")]
  MissingField(String),
  /// A struct value to encode has an undeclared field.
  #[error("field {0:?} is not in the type")]
  UnknownField(String),
  /// A tuple has a different number of items than its type.
  #[error("{found} items where the tuple has {expected}")]
  TupleLength {
    /// Items in the type.
    expected: usize,
    /// Items in the value.
    found: usize,
  },
  /// A closed enum received an undeclared name, an open enum received an invalid manifest
  /// name, or the payload was present or absent contrary to the declaration. An undeclared
  /// name in an open enum must arrive without a payload.
  #[error("variant `{0}` is not in the type")]
  UnknownVariant(String),
  /// The original payload of a catch-all is unavailable.
  #[error("cannot encode a catch-all variant")]
  CatchAllNotEncodable,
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
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::TooDeep`] at the step limit or propagates the errors listed
  /// by [`ContractValue::read`].
  pub fn read<T: ContractValue>(&mut self, value: M::Value) -> Result<T, ValueError> {
    self.nested(|cx| T::read(value, cx))
  }

  /// Writes a child, counting this conversion even if it produces no container.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::TooDeep`] at the step limit or propagates the errors listed
  /// by [`ContractValue::write`].
  pub fn write<T: ContractValue>(&mut self, value: &T) -> Result<M::Value, ValueError> {
    self.nested(|cx| value.write(cx))
  }

  /// The path from the root to a failed conversion, excluding the root marker.
  #[must_use]
  pub fn path(&self) -> &str {
    &self.path
  }

  /// Counts an array or map on the current path.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::TooDeep`] at the container limit or the error from `convert`.
  pub fn container<T>(&mut self, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    self.depth = self.depth.checked_sub(1).ok_or(ValueError::TooDeep)?;
    let result = convert(self);
    self.depth += 1;
    result
  }

  /// Adds the position of a list or tuple element only on failure.
  ///
  /// # Errors
  ///
  /// Propagates any [`ValueError`] from `convert`.
  pub fn index<T>(&mut self, index: usize, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    convert(self).inspect_err(|_| self.path.insert_str(0, &format!("[{index}]")))
  }

  /// Adds a declared field or variant name to the path on failure.
  ///
  /// # Errors
  ///
  /// Propagates any [`ValueError`] from `convert`.
  pub fn field<T>(
    &mut self,
    name: &'static str,
    convert: impl FnOnce(&mut Self) -> Result<T, ValueError>,
  ) -> Result<T, ValueError> {
    convert(self).inspect_err(|_| self.path.insert_str(0, &format!(".{name}")))
  }

  /// Reads a tuple as an array of exactly `N` items, counting one container.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-array, [`ValueError::TupleLength`] for a different length,
  /// [`ValueError::TooDeep`] at the depth limit, or the error from the model or `convert`.
  pub fn tuple<const N: usize, T>(
    &mut self,
    value: M::Value,
    convert: impl FnOnce(&mut Self, [M::Value; N]) -> Result<T, ValueError>,
  ) -> Result<T, ValueError> {
    self.container(|cx| {
      let Node::Array(items) = M::split(value)? else {
        return Err(ValueError::Expected("an array"));
      };
      let items = <[_; N]>::try_from(items).map_err(|items| ValueError::TupleLength {
        expected: N,
        found: items.len(),
      })?;
      convert(cx, items)
    })
  }

  /// Visits the unique text keys of a struct without copying ignored fields.
  ///
  /// This method does not count depth. Wrap this call and the reads of the fields in
  /// one [`Self::container`] call, as the derive does.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-map or a non-text key, [`ValueError::DuplicateKey`]
  /// for a repeated key, or the error from [`ValueModel::split`].
  pub fn fields(value: M::Value, mut visit: impl FnMut(&str, M::Value)) -> Result<(), ValueError> {
    let Node::Map(mut entries) = M::split(value)? else {
      return Err(ValueError::Expected("a struct map"));
    };
    if entries.iter().any(|(key, _)| M::text(key).is_none()) {
      return Err(ValueError::Expected("text keys"));
    }
    entries.sort_unstable_by(|a, b| M::text(&a.0).cmp(&M::text(&b.0)));
    for pair in entries.windows(2) {
      if let Some(key) = M::text(&pair[0].0)
        && M::text(&pair[1].0) == Some(key)
      {
        return Err(ValueError::DuplicateKey(crate::manifest::shown(key).to_string()));
      }
    }
    for (key, value) in entries {
      visit(M::text(&key).ok_or(ValueError::Expected("text keys"))?, value);
    }
    Ok(())
  }

  /// Reads a unit name or the sole entry of a data variant.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a malformed variant or [`ValueError::TooDeep`] at
  /// the container limit. Propagates errors from the model and `convert`, including
  /// [`ValueError::UnknownVariant`] for a name or payload the enum rejects.
  pub fn variant<T>(
    &mut self,
    value: M::Value,
    convert: impl FnOnce(&mut Self, String, Option<M::Value>) -> Result<T, ValueError>,
  ) -> Result<T, ValueError> {
    let expected = ValueError::Expected("a variant name or a one-entry map");
    match M::split(value)? {
      Node::Text(name) => convert(self, name, None),
      Node::Map(mut entries) if entries.len() == 1 => self.container(|cx| {
        let (key, payload) = entries.pop().ok_or(expected)?;
        let Node::Text(name) = M::split(key)? else {
          return Err(ValueError::Expected("a variant name"));
        };
        convert(cx, name, Some(payload))
      }),
      _ => Err(expected),
    }
  }

  /// Builds a data variant with its declared name and converted payload.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::TooDeep`] at the container limit or propagates any [`ValueError`]
  /// from `convert` or [`ValueModel::join`].
  pub fn payload(
    &mut self,
    name: &'static str,
    convert: impl FnOnce(&mut Self) -> Result<M::Value, ValueError>,
  ) -> Result<M::Value, ValueError> {
    self.container(|cx| {
      let value = cx.field(name, convert)?;
      M::join(Node::Map(vec![(M::join(Node::Text(name.to_owned()))?, value)]))
    })
  }

  fn key<T>(&mut self, key: &str, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    convert(self).inspect_err(|_| {
      self.path.insert_str(0, &format!("[{:?}]", crate::manifest::shown(key)));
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
