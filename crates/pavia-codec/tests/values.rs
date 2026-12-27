mod common;

use std::collections::{BTreeMap, HashMap};

use common::{Case, cases, same};
use pavia_codec::{Problem, decode, encode, from_value, to_value};
use pavia_contract::schema::{Definition, Primitive, Type, Types};
use pavia_contract::{Bytes, Contract, ContractValue, Node, Timestamp, TypeTable, Uuid, ValueContext, ValueError, ValueModel};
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

fn vector<T: ContractValue + PartialEq + std::fmt::Debug>(case: &Case, types: &Types) {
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
    let result = decode(&ty, &actual, input, codec, &limits);
    if case.error == Some(codec) {
      assert!(result.is_err(), "{id}");
      continue;
    }
    let decoded = result.unwrap_or_else(|e| panic!("{id} {codec:?}: {e}"));
    let expected = case.value.as_ref().unwrap();
    assert!(same(&decoded, expected), "{id}");
    let rust = from_value::<T>(decoded, limits).unwrap_or_else(|e| panic!("{id}: {e}"));
    assert_eq!(rust, from_value::<T>(expected.clone(), limits).unwrap(), "{id}");
    if case.direction == "both" {
      let normalized = to_value(&rust).unwrap_or_else(|e| panic!("{id}: {e}"));
      assert_eq!(encode(&ty, &actual, &normalized, codec).unwrap(), input, "{id}");
    }
  }
}

#[path = "values/conformance.rs"]
mod conformance;
#[path = "values/derived.rs"]
mod derived;

#[test]
fn rejects_an_integer_outside_the_model_range() {
  struct Oversized;

  impl Contract for Oversized {
    fn name() -> String {
      u64::name()
    }

    fn contract_type(table: &mut TypeTable) -> Type {
      u64::contract_type(table)
    }
  }

  impl ContractValue for Oversized {
    fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
      cx.read::<u64>(value).map(|_| Self)
    }

    fn write<M: ValueModel>(&self, _: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
      M::join(Node::Integer(1 << 64))
    }
  }

  let err = to_value(&Oversized).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::OutOfRange("integer")));
  assert_eq!(err.at(), "$");
}

#[test]
fn conversion_and_walk_share_error_kinds() {
  let value = Value::Array(vec![Value::Unsigned(1); 3]);
  let mut bytes = Vec::new();
  pavia_proto::data::encode(&value, Codec::Cbor, &mut bytes).unwrap();
  let limits = DataLimits::default();
  let ty = TypeTable::new().add::<(u8, u8)>();
  let walk = decode(&ty, &Types::new(), &bytes, Codec::Cbor, &limits).unwrap_err();
  let conversion = from_value::<(u8, u8)>(value, limits).unwrap_err();
  assert_eq!(walk.problem(), conversion.problem());
}

#[test]
fn missing_fields_are_reported_before_field_types() {
  #[derive(Contract)]
  #[pavia(rename = "Point")]
  struct XFirstPoint {
    x: f64,
    y: f64,
  }

  let value = Value::Map(vec![(Value::Text("x".into()), Value::Text("bad".into()))]);
  conformance::refuse::<XFirstPoint>(&value, ValueError::MissingField("y".into()));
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
    assert!(matches!(err.problem(), Problem::Value(ValueError::Expected(_))));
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

type Four<T> = Vec<Vec<Vec<Vec<T>>>>;
type Sixteen<T> = Four<Four<Four<Four<T>>>>;

fn check_type<T: ContractValue + PartialEq + std::fmt::Debug>(all: &[(Types, Case)]) -> usize {
  let ty = TypeTable::new().add::<T>();
  let mut count = 0;
  for (types, case) in all {
    if case.ty == ty {
      vector::<T>(case, types);
      count += 1;
    }
  }
  assert!(count > 0, "{}", T::name());
  count
}

#[test]
fn standard_vectors() {
  let all = cases();
  let mut count = 0;
  macro_rules! check {
    ($($ty:ty),+ $(,)?) => { $(count += check_type::<$ty>(&all);)+ };
  }
  check!(
    (), bool, i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, String, Bytes, Timestamp, Uuid,
    Option<String>, Option<Uuid>, Vec<u8>, (u8, String), BTreeMap<String, u8>, BTreeMap<String, u32>,
    Sixteen<u8>, Sixteen<Timestamp>, Vec<Sixteen<u8>>,
  );
  let any = all
    .iter()
    .filter(|(_, case)| case.ty == Type::Primitive(Primitive::Any))
    .count();
  let named = all.iter().filter(|(_, case)| matches!(case.ty, Type::Ref(_))).count();
  assert_eq!(any, 96);
  assert_eq!(count + any + named, all.len());
}

fn reject<T: ContractValue>(value: Value) {
  let Err(error) = from_value::<T>(value, DataLimits::default()) else {
    panic!("accepted invalid {}", T::name());
  };
  assert!(matches!(error.problem(), Problem::Value(_)));
}

#[test]
fn scalar_bounds_and_kinds() {
  macro_rules! signed {
    ($($ty:ty),+) => { $(
      round_trip(<$ty>::MIN, Value::Negative(<$ty>::MAX as u64));
      round_trip(<$ty>::MAX, Value::Unsigned(<$ty>::MAX as u64));
      reject::<$ty>(Value::Negative(<$ty>::MAX as u64 + 1));
      reject::<$ty>(Value::Unsigned(<$ty>::MAX as u64 + 1));
    )+ };
  }
  signed!(i8, i16, i32, i64);
  round_trip(u64::MAX, Value::Unsigned(u64::MAX));
  reject::<u64>(Value::Negative(0));
  reject::<u32>(Value::Unsigned(1 << 32));
  reject::<u16>(Value::Unsigned(1 << 16));
  reject::<u8>(Value::Unsigned(256));
  reject::<u64>(Value::Text("1".into()));
  reject::<i32>(Value::Float(2.0));
  reject::<()>(Value::Bool(false));
  reject::<bool>(Value::Null);
  reject::<String>(Value::Bytes(vec![]));
  reject::<f32>(Value::Float(0.1));
  reject::<f32>(Value::Float(f64::MAX));
  reject::<f64>(Value::Unsigned(2));
  reject::<Vec<u8>>(Value::Bytes(vec![1]));
  reject::<Bytes>(Value::Array(vec![Value::Unsigned(1)]));
  reject::<Uuid>(Value::Tag(1, Box::new(Value::Bytes(vec![0; 16]))));
  reject::<Timestamp>(Value::Tag(1, Box::new(Value::Unsigned(253_402_300_800))));
  reject::<Timestamp>(Value::Unsigned(1));
  for millis in [-62_167_219_200_001, 253_402_300_800_000] {
    assert!(matches!(
      to_value(&Timestamp::from_unix_millis(millis)).unwrap_err().problem(),
      Problem::Value(ValueError::OutOfRange(_))
    ));
  }
  for n in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
    let value = to_value(&n).unwrap();
    assert!(same(&value, &Value::Float(n)));
    assert!(encode(&Primitive::F64.into(), &Types::new(), &value, Codec::Json).is_err());
    assert!(encode(&Primitive::F64.into(), &Types::new(), &value, Codec::Cbor).is_ok());
  }
}

#[test]
fn tuples_and_transparent_wrappers() {
  let array = |n| Value::Array((1..=n).map(Value::Unsigned).collect());
  round_trip((1,), array(1));
  round_trip((1, 2), array(2));
  round_trip((1, 2, 3), array(3));
  round_trip((1, 2, 3, 4), array(4));
  round_trip((1, 2, 3, 4, 5), array(5));
  round_trip((1, 2, 3, 4, 5, 6), array(6));
  round_trip((1, 2, 3, 4, 5, 6, 7), array(7));
  round_trip((1, 2, 3, 4, 5, 6, 7, 8), array(8));
  reject::<(u8,)>(array(0));
  reject::<(u8,)>(array(2));
  let limits = DataLimits::default();
  assert_eq!(to_value(&Some(None::<u8>)).unwrap(), Value::Null);
  assert_eq!(from_value::<Option<Option<u8>>>(Value::Null, limits).unwrap(), None);
  round_trip(Box::new(Some(7u8)), Value::Unsigned(7));
  round_trip(Bytes::new(vec![1]), Value::Bytes(vec![1]));
}

#[test]
fn checks_container_depth_and_destination_storage() {
  let mut limits = DataLimits {
    max_depth: 1,
    max_decoded: 16,
  };
  let pair = Value::Array(vec![Value::Unsigned(1), Value::Unsigned(2)]);
  assert_eq!(from_value::<Vec<u64>>(pair.clone(), limits).unwrap(), vec![1, 2]);
  let nested = Value::Array(vec![pair.clone()]);
  limits.max_decoded = 15;
  let err = from_value::<Vec<u64>>(pair, limits).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::OverBudget));
  limits.max_decoded = 1024;
  let err = from_value::<Vec<Vec<u64>>>(nested, limits).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::TooDeep));
  assert_eq!(err.at(), "$[0]");
  let lists = (0..17).fold(Value::Unsigned(0), |item, _| Value::Array(vec![item]));
  limits.max_depth = 17;
  let value = from_value::<Vec<Sixteen<u8>>>(lists, limits).unwrap();
  assert_eq!(to_value(&value).unwrap_err().problem(), &Problem::Value(ValueError::TooDeep));
  limits.max_decoded = 2 * size_of::<Box<i64>>() + 15;
  let boxes = Value::Array(vec![Value::Unsigned(0); 2]);
  let err = from_value::<Vec<Box<i64>>>(boxes, limits).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::OverBudget));
  assert_eq!(err.at(), "$[1]");
  limits.max_decoded = 7;
  let err = from_value::<Box<i64>>(Value::Unsigned(0), limits).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::OverBudget));
}

#[test]
fn reports_the_key_of_a_failed_map_write() {
  let values = BTreeMap::from([(String::from("key"), Timestamp::from_unix_millis(i64::MAX))]);
  let error = to_value(&values).unwrap_err();
  assert_eq!(error.problem(), &Problem::Value(ValueError::OutOfRange("timestamp")));
  assert_eq!(error.at(), r#"$["key"]"#);
}

#[test]
fn reports_the_index_of_a_failed_tuple_write() {
  let error = to_value(&(1_u8, Timestamp::from_unix_millis(i64::MAX))).unwrap_err();
  assert_eq!(error.problem(), &Problem::Value(ValueError::OutOfRange("timestamp")));
  assert_eq!(error.at(), "$[1]");
}

#[test]
fn charges_hash_map_buckets_before_reserving() {
  let mut limits = DataLimits {
    max_decoded: 0,
    ..DataLimits::default()
  };
  assert!(
    from_value::<HashMap<String, u8>>(Value::Map(vec![]), limits)
      .unwrap()
      .is_empty()
  );
  let single = Value::Map(vec![(Value::Text("k".into()), Value::Unsigned(1))]);
  let slot = size_of::<(String, u8)>() + 64;
  limits.max_decoded = 2 * slot;
  let err = from_value::<HashMap<String, u8>>(single.clone(), limits).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::OverBudget));
  limits.max_decoded = 4 * slot;
  assert_eq!(from_value::<HashMap<String, u8>>(single, limits).unwrap()["k"], 1);
}

#[test]
fn bounds_keys_in_duplicate_and_unknown_field_errors() {
  use pavia_contract::manifest::shown;

  let mut table = TypeTable::new();
  let point = table.add::<derived::Point>();
  let map = table.add::<BTreeMap<String, u8>>();
  let types = table.finish().unwrap();
  let write = |ty: &Type, value: &Value| encode(ty, &types, value, Codec::Cbor).unwrap_err();
  let limits = DataLimits::default();

  for (key, expected) in [
    ("x".repeat(65_536), format!("{}…", "x".repeat(255))),
    ("a\n\"b".into(), r#"a\n"b"#.into()),
  ] {
    let name = shown(&key).to_string();
    assert_eq!(name, expected);
    let entry = (Value::Text(key), Value::Unsigned(1));
    let single = Value::Map(vec![entry.clone()]);
    let unknown = write(&point, &single);
    assert_eq!(unknown.at(), "$");
    assert_eq!(unknown.problem(), &Problem::Value(ValueError::UnknownField(name.clone())));

    let repeated = Value::Map(vec![entry.clone(), entry]);
    let duplicate = Problem::Value(ValueError::DuplicateKey(name));
    for error in [
      write(&map, &repeated),
      write(&point, &repeated),
      from_value::<derived::Point>(repeated.clone(), limits).unwrap_err(),
      from_value::<BTreeMap<String, u8>>(repeated.clone(), limits).unwrap_err(),
      from_value::<HashMap<String, u8>>(repeated, limits).unwrap_err(),
    ] {
      assert_eq!(error.at(), "$");
      assert_eq!(error.problem(), &duplicate);
    }
  }
}

#[test]
fn checks_both_map_implementations() {
  let text = |k: &str| Value::Text(k.to_owned());
  let pair = (text("key"), Value::Unsigned(1));
  let dup = Value::Map(vec![pair.clone(), pair.clone()]);
  let bad = Value::Map(vec![(Value::Tag(1, Box::new(text("k"))), Value::Unsigned(1))]);
  let limits = DataLimits {
    max_decoded: 64,
    ..DataLimits::default()
  };
  macro_rules! check {
    ($ty:ty) => {{
      reject::<$ty>(bad.clone());
      let err = from_value::<$ty>(dup.clone(), DataLimits::default()).unwrap_err();
      assert_eq!(err.problem(), &Problem::Value(ValueError::DuplicateKey("key".into())));
      let err = from_value::<$ty>(Value::Map(vec![pair.clone()]), limits).unwrap_err();
      assert_eq!(err.problem(), &Problem::Value(ValueError::OverBudget));
      let quoted = Value::Map(vec![(text("a\"b\\c\n"), Value::Null)]);
      let err = from_value::<$ty>(quoted, DataLimits::default()).unwrap_err();
      assert_eq!(err.at(), r#"$["a\"b\\c\n"]"#);
      let bad_item = Value::Map(vec![(text(&"k".repeat(65536)), Value::Null)]);
      let err = from_value::<$ty>(bad_item, DataLimits::default()).unwrap_err();
      assert_eq!(err.at(), format!("$[\"{}…\"]", "k".repeat(255)));
    }};
  }
  check!(HashMap<String, u8>);
  check!(BTreeMap<String, u8>);

  let mut limits = DataLimits {
    max_decoded: size_of::<(String, u8)>() + 64,
    ..DataLimits::default()
  };
  let single = Value::Map(vec![pair]);
  let err = from_value::<BTreeMap<String, u8>>(single.clone(), limits).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::OverBudget));
  limits.max_decoded *= 11;
  assert_eq!(from_value::<BTreeMap<String, u8>>(single, limits).unwrap()["key"], 1);
}

proptest! {
  #[test]
  fn nested_lists(items in prop::collection::vec(prop::option::of(any::<u8>()), 0..32)) {
    let expected = items.iter().map(|item| item.map_or(Value::Null, |n| Value::Unsigned(n.into()))).collect();
    round_trip(items, Value::Array(expected));
  }

  #[test]
  fn both_maps(items in prop::collection::btree_map("[a-z]{1,5}", any::<u8>(), 0..16)) {
    let expected = Value::Map(items.iter().map(|(k,v)| (Value::Text(k.clone()),Value::Unsigned((*v).into()))).collect());
    round_trip(items.clone(), expected.clone());
    round_trip(items.into_iter().collect::<HashMap<_,_>>(), expected);
  }
}
