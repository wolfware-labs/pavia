use thiserror::Error;

use crate::{Bytes, Contract, Timestamp, Uuid};

mod containers;
mod context;
mod path;
mod primitives;
mod shape;

pub use context::{
  Chosen, FieldReader, FieldWriter, ItemReader, ItemWriter, Payload, ValueContext, read_record, read_tuple, read_variant,
  write_catch_all, write_payload, write_record, write_tuple, write_unit,
};
pub use path::Step;
pub use shape::{
  Choice, Extras, FieldShape, FieldTable, FieldValue, Form, Keys, OwnedForm, Reading, Record, Variant, VariantShape,
  VariantTable,
};

/// A Rust value with the representation described by its [`Contract`] (§12.3).
///
/// In a hand-written implementation, use [`ValueContext::read`] and [`ValueContext::write`] for
/// child values. For collections, use [`ValueContext::read_list`], [`ValueContext::write_list`],
/// [`ValueContext::read_map`] and [`ValueContext::write_map`]. For a struct or enum, convert
/// through a representation type that derives [`Contract`]. Each child shares the same limits
/// and error path.
///
/// An open enum accepts an unknown name only if it is valid manifest text. The codec discards any
/// unknown payload before conversion. A catch-all cannot be written, even if its string
/// names a declared variant.
///
/// ```
/// use pavia_contract::schema::Type;
/// use pavia_contract::{Contract, ContractValue, TypeTable, ValueContext, ValueError, ValueModel};
///
/// #[derive(Contract)]
/// #[pavia(open, rename = "State")]
/// enum StateRepr {
///   Idle,
///   #[pavia(catch_all)]
///   Other(String),
/// }
///
/// #[derive(Clone)]
/// enum State {
///   Idle,
///   Other(String),
/// }
///
/// impl From<State> for StateRepr {
///   fn from(state: State) -> Self {
///     match state {
///       State::Idle => Self::Idle,
///       State::Other(name) => Self::Other(name),
///     }
///   }
/// }
///
/// impl From<StateRepr> for State {
///   fn from(repr: StateRepr) -> Self {
///     match repr {
///       StateRepr::Idle => Self::Idle,
///       StateRepr::Other(name) => Self::Other(name),
///     }
///   }
/// }
///
/// impl Contract for State {
///   fn name() -> String {
///     StateRepr::name()
///   }
///
///   fn contract_type(table: &mut TypeTable) -> Type {
///     StateRepr::contract_type(table)
///   }
/// }
///
/// impl ContractValue for State {
///   fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
///     cx.read::<StateRepr>(value).map(Self::from)
///   }
///
///   fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
///     cx.write(&StateRepr::from(self.clone()))
///   }
/// }
/// ```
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
  /// [`ValueError::DuplicateKey`], [`ValueError::MissingField`], [`ValueError::TupleLength`]
  /// or [`ValueError::UnknownVariant`].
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
  /// Text, arrays and maps must always split into the matching node with the same contents.
  /// A valid scalar splits into its corresponding scalar node. Container conversions
  /// treat a value the model refuses as a non-container. Only scalar conversions
  /// propagate the split error.
  fn split(value: Self::Value) -> Result<Node<Self::Value>, ValueError>;

  /// Builds the outer layer around already converted children.
  fn join(node: Node<Self::Value>) -> Result<Self::Value, ValueError>;
}

/// One layer of a contract value. Each child is still a value of the underlying model.
#[derive(Debug)]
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
///
/// Each new variant needs a classification in `pavia_codec::TypedError::kind`.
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
  /// A conversion exceeded its nesting limit or the encoding walk exceeded the depth
  /// every receiver accepts.
  #[error("value nests deeper than the depth limit")]
  TooDeep,
}
