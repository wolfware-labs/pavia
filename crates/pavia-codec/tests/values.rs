mod common;

use common::{Case, cases, same};
use pavia_codec::{Problem, decode, encode, from_value, to_value};
use pavia_contract::schema::{Definition, Type, Types};
use pavia_contract::{Contract, ContractValue, Node, TypeTable, Uuid, ValueContext, ValueError, ValueModel};
use pavia_proto::data::{Codec, DataLimits, Value};
use proptest::prelude::*;

#[derive(Debug, PartialEq)]
struct MessageId(Uuid);

impl Contract for MessageId {
  fn name() -> String {
    "MessageId".into()
  }

  fn contract_type(table: &mut TypeTable) -> Type {
    table.define::<Self>(|table| Definition::Alias(table.add::<Uuid>()))
  }
}

impl ContractValue for MessageId {
  fn read<M: ValueModel>(value: M::Value, _: &mut ValueContext<M>) -> Result<Self, ValueError> {
    match M::split(value)? {
      Node::Uuid(id) => Ok(Self(id)),
      _ => Err(ValueError::Expected("uuid")),
    }
  }

  fn write<M: ValueModel>(&self, _: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
    M::join(Node::Uuid(self.0))
  }
}

fn vector<T: ContractValue>(case: &Case, types: &Types) {
  let id = &case.id;
  let mut table = TypeTable::new();
  let ty = table.add::<T>();
  let actual = table.finish().unwrap();
  assert_eq!(ty, case.ty, "{id}");
  for (name, definition) in &actual {
    assert_eq!(definition, &types[name], "{id}");
  }
  let limits = case.limits;
  if case.direction == "encode" {
    let codec = case.error.unwrap();
    assert!(case.reason.is_some());
    if let Ok(rust) = from_value::<T>(case.value.clone().unwrap(), limits)
      && let Ok(normalized) = to_value(&rust)
    {
      assert!(encode(&ty, &actual, &normalized, codec).is_err(), "{id}");
    }
    return;
  }
  for (codec, input) in [
    (Codec::Cbor, case.cbor.as_deref()),
    (Codec::Json, case.json.as_deref().map(str::as_bytes)),
  ] {
    let Some(input) = input else { continue };
    let result = decode(&ty, &actual, input, codec, &limits).and_then(|value| from_value::<T>(value, limits));
    if case.error == Some(codec) {
      assert!(result.is_err(), "{id}");
      continue;
    }
    let rust = result.unwrap_or_else(|e| panic!("{id} {codec:?}: {e}"));
    let normalized = to_value(&rust).unwrap_or_else(|e| panic!("{id}: {e}"));
    assert!(same(&normalized, case.value.as_ref().unwrap()), "{id}");
    if case.direction == "both" {
      assert_eq!(encode(&ty, &actual, &normalized, codec).unwrap(), input, "{id}");
    }
  }
}

#[test]
fn typed_vectors() {
  let all = cases();
  assert_eq!(all.len(), 272);
  let mut checked = 0;
  for (types, case) in &all {
    if case.ty == Type::Ref("MessageId".into()) {
      vector::<MessageId>(case, types);
      checked += 1;
    }
  }
  assert_eq!(checked, 1);
}

#[test]
fn rejects_wrong_forms() {
  for value in [
    Value::Map(vec![]),
    Value::Unsigned(7),
    Value::Tag(37, Box::new(Value::Bytes(vec![0; 15]))),
  ] {
    let err = from_value::<MessageId>(value, DataLimits::default()).unwrap_err();
    assert_eq!(err.at(), "$");
    assert!(matches!(err.problem(), Problem::Conversion(ValueError::Expected(_))));
    assert_eq!(err.encode_failure(), None);
    assert_eq!(err.decode_failure(), None);
  }
}

fn round_trip<T: ContractValue + PartialEq + std::fmt::Debug>(rust: T, expected: Value) {
  let mut table = TypeTable::new();
  let ty = table.add::<T>();
  let types = table.finish().unwrap();
  let value = to_value(&rust).unwrap();
  assert_eq!(value, expected);
  for codec in [Codec::Cbor, Codec::Json] {
    let bytes = encode(&ty, &types, &value, codec).unwrap();
    let limits = DataLimits::default();
    let decoded = decode(&ty, &types, &bytes, codec, &limits).unwrap();
    assert_eq!(from_value::<T>(decoded, limits).unwrap(), rust);
  }
}

proptest! {
  #[test]
  fn typed_round_trip(bytes in any::<[u8;16]>()) {
    round_trip(MessageId(Uuid::from_bytes(bytes)), Value::Tag(37, Box::new(Value::Bytes(bytes.to_vec()))));
  }
}
