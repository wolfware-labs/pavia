use pavia_contract::{ContractValue, Node, Uuid, ValueContext, ValueError, ValueModel};
use pavia_proto::data::{DEPTH_CEILING, DataLimits, Value};

use crate::{Problem, TypedError, UUID_TAG, uuid_bytes};

const MAX_VALUE_DEPTH: usize = 2 * DEPTH_CEILING;

/// Converts a Rust value to the normalized input of [`crate::encode`] without writing bytes.
pub fn to_value<T: ContractValue>(value: &T) -> Result<Value, TypedError> {
  ValueContext::<DataModel>::new(MAX_VALUE_DEPTH)
    .write(value)
    .map_err(conversion)
}

/// Reads a Rust value from the normalized output of [`crate::decode`].
pub fn from_value<T: ContractValue>(value: Value, _limits: DataLimits) -> Result<T, TypedError> {
  ValueContext::<DataModel>::new(MAX_VALUE_DEPTH)
    .read(value)
    .map_err(conversion)
}

fn conversion(error: ValueError) -> TypedError {
  TypedError::new(Problem::Conversion(error))
}

struct DataModel;

impl ValueModel for DataModel {
  type Value = Value;

  fn split(value: Value) -> Result<Node<Value>, ValueError> {
    match value {
      Value::Tag(UUID_TAG, content) => uuid_bytes(&content)
        .map(|bytes| Node::Uuid(Uuid::from_bytes(bytes)))
        .ok_or(ValueError::Expected("16 bytes in tag 37")),
      Value::Array(items) => Ok(Node::Array(items)),
      _ => Err(ValueError::Expected("a contract value")),
    }
  }

  fn join(node: Node<Value>) -> Result<Value, ValueError> {
    match node {
      Node::Uuid(id) => Ok(Value::Tag(UUID_TAG, Box::new(Value::Bytes(id.bytes().to_vec())))),
      Node::Array(items) => Ok(Value::Array(items)),
      _ => Err(ValueError::Expected("a contract value")),
    }
  }
}
