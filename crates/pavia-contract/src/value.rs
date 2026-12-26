use thiserror::Error;

use crate::{Bytes, Contract, Timestamp, Uuid};

mod containers;
mod context;
mod path;
mod primitives;
mod shape;

pub use context::{Chosen, FieldReader, FieldWriter, ItemReader, ItemWriter, Payload, ValueContext};
pub use path::Step;
pub use shape::{Choice, Extras, FieldShape, FieldTable, Form, Keys, Matched, Reading, Record, VariantShape, VariantTable};

/// A Rust value with the representation described by its [`Contract`] (§12.3).
///
/// Use one [`ValueContext`] operation for each shape. For example, [`ValueContext::read_record`]
/// checks all the field names before handing the values to the builder. For a tuple, call
/// [`ItemReader::read_next`] once per position. Each child shares the same limits and error path.
///
/// An open enum accepts an unknown name only if it is valid manifest text. The codec discards any
/// unknown payload before conversion. A catch-all cannot be written, even if its string
/// names a declared variant.
///
/// ```
/// use pavia_contract::schema::{Definition, Enum, Type, Variant};
/// use pavia_contract::{
///   Choice, Chosen, Contract, ContractValue, TypeTable, ValueContext, ValueError,
///   ValueModel, VariantShape,
/// };
///
/// enum State {
///   Idle,
///   Other(String),
/// }
///
/// impl Contract for State {
///   fn name() -> String {
///     "State".into()
///   }
///
///   fn contract_type(table: &mut TypeTable) -> Type {
///     table.define::<Self>(|_| Definition::Enum(Enum::new(vec![Variant::unit("Idle")]).open()))
///   }
/// }
///
/// const STATES: Choice<1> = Choice::new([VariantShape::unit("Idle")]).open();
///
/// impl ContractValue for State {
///   fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
///     cx.read_variant(value, &STATES, |chosen| match chosen {
///       Chosen::Unit(0) => Ok(Self::Idle),
///       Chosen::CatchAll(name) => Ok(Self::Other(name)),
///       _ => unreachable!("Idle is the only declared variant and has no payload"),
///     })
///   }
///
///   fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
///     match self {
///       Self::Idle => cx.write_unit(&STATES, 0),
///       Self::Other(_) => cx.write_catch_all(),
///     }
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
  /// Valid scalars split successfully and have form [`Form::Other`]. A refused value also
  /// has form [`Form::Other`], so only scalar conversions propagate the split error.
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
