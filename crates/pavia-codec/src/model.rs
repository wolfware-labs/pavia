use pavia_contract::__private::Form;
use pavia_contract::{Bytes, ContractValue, Node, Timestamp, Uuid, ValueContext, ValueError, ValueModel};
use pavia_proto::data::{DEPTH_CEILING, DataLimits, Value};

use crate::{TIMESTAMP_TAG, TypedError, UUID_TAG, scalar, uuid_bytes};

const MAX_VALUE_DEPTH: usize = 2 * DEPTH_CEILING;

/// Converts a Rust value to the normalized input of [`crate::encode`] without writing bytes.
///
/// # Errors
///
/// The codec reports conversion failures through [`crate::Problem::Value`].
/// Writing a catch-all returns [`ValueError::CatchAllNotEncodable`]. A value the model cannot
/// represent returns [`ValueError::Expected`] or [`ValueError::OutOfRange`]. Excessive nesting
/// returns [`ValueError::TooDeep`], classified as [`crate::ErrorKind::TooDeep`] just as in [`crate::encode`].
/// Custom [`ContractValue`] implementations can return other [`ValueError`] variants.
pub fn to_value<T: ContractValue>(value: &T) -> Result<Value, TypedError> {
  convert(DataLimits::peer(), |context| context.write(value))
}

/// Reads a Rust value from the normalized output of [`crate::decode`].
///
/// The destination has its own `max_decoded` allowance for collection slots and boxed contents.
/// The model moves existing string and byte buffers. This limit excludes allocator overhead,
/// stack frames and allocations made by application-defined conversions.
///
/// # Errors
///
/// The codec reports conversion failures through [`crate::Problem::Value`].
/// Invalid input can produce [`ValueError::Expected`], [`ValueError::OutOfRange`],
/// [`ValueError::DuplicateKey`], [`ValueError::MissingField`], [`ValueError::TupleLength`]
/// or [`ValueError::UnknownVariant`].
/// Exceeding a limit produces [`ValueError::TooDeep`] or [`ValueError::OverBudget`].
/// Custom [`ContractValue`] implementations can return other [`ValueError`] variants.
pub fn from_value<T: ContractValue>(value: Value, limits: DataLimits) -> Result<T, TypedError> {
  convert(limits, |context| context.read(value))
}

fn convert<T>(
  limits: DataLimits,
  operation: impl FnOnce(&mut ValueContext<DataModel>) -> Result<T, ValueError>,
) -> Result<T, TypedError> {
  let mut context = ValueContext::new(MAX_VALUE_DEPTH, limits.max_depth.min(DEPTH_CEILING), limits.max_decoded);
  operation(&mut context).map_err(|error| TypedError::value(error).at_path(context.path()))
}

pub(super) struct DataModel;

pub(super) fn form_of(value: &Value) -> Form<'_, DataModel> {
  match value {
    Value::Text(text) => Form::Text(text),
    Value::Array(items) => Form::Array(items),
    Value::Map(entries) => Form::Map(entries),
    _ => Form::Other,
  }
}

impl ValueModel for DataModel {
  type Value = Value;

  fn is_null(value: &Value) -> bool {
    matches!(value, Value::Null)
  }

  fn text(value: &Value) -> Option<&str> {
    match value {
      Value::Text(text) => Some(text),
      _ => None,
    }
  }

  fn split(value: Value) -> Result<Node<Value>, ValueError> {
    match value {
      Value::Null => Ok(Node::Null),
      Value::Bool(v) => Ok(Node::Bool(v)),
      Value::Float(v) => Ok(Node::Float(v)),
      Value::Text(v) => Ok(Node::Text(v)),
      Value::Bytes(v) => Ok(Node::Bytes(Bytes::new(v))),
      Value::Tag(TIMESTAMP_TAG, content) => scalar::millis_of_epoch_seconds(&content)
        .map(|ms| Node::Timestamp(Timestamp::from_unix_millis(ms)))
        .ok_or(ValueError::OutOfRange("timestamp")),
      Value::Tag(UUID_TAG, content) => uuid_bytes(&content)
        .map(|bytes| Node::Uuid(Uuid::from_bytes(bytes)))
        .ok_or(ValueError::Expected("16 bytes in tag 37")),
      Value::Array(items) => Ok(Node::Array(items)),
      Value::Map(entries) => Ok(Node::Map(entries)),
      other => scalar::integer_of(&other)
        .map(Node::Integer)
        .ok_or(ValueError::Expected("a contract value")),
    }
  }

  fn join(node: Node<Value>) -> Result<Value, ValueError> {
    match node {
      Node::Null => Ok(Value::Null),
      Node::Bool(v) => Ok(Value::Bool(v)),
      Node::Integer(n) => scalar::try_integer(n).ok_or(ValueError::OutOfRange("integer")),
      Node::Float(v) => Ok(Value::Float(v)),
      Node::Text(v) => Ok(Value::Text(v)),
      Node::Bytes(v) => Ok(Value::Bytes(v.into_vec())),
      Node::Timestamp(time) => {
        let millis = time.unix_millis();
        if !(scalar::MIN_MILLIS..=scalar::MAX_MILLIS).contains(&millis) {
          return Err(ValueError::OutOfRange("timestamp"));
        }
        Ok(Value::Tag(TIMESTAMP_TAG, Box::new(scalar::epoch_seconds(millis))))
      }
      Node::Uuid(id) => Ok(Value::Tag(UUID_TAG, Box::new(Value::Bytes(id.bytes().to_vec())))),
      Node::Array(items) => Ok(Value::Array(items)),
      Node::Map(entries) => Ok(Value::Map(entries)),
    }
  }
}
