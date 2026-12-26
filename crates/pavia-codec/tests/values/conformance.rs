use super::derived::{Empty, Mode, Options, Pair, Point, Status};
use super::*;
use pavia_proto::data;

fn compare<T: ContractValue>(id: &str, bytes: &[u8], limits: DataLimits) -> pavia_codec::TypedError {
  let mut table = TypeTable::new();
  let ty = table.add::<T>();
  let types = table.finish().unwrap();
  let walk = decode(&ty, &types, bytes, Codec::Cbor, &limits).unwrap_err();
  let value = data::decode(bytes, Codec::Cbor, &limits).unwrap();
  let Err(convert) = from_value::<T>(value, limits) else {
    panic!("conversion accepted {id}");
  };
  assert_eq!((walk.at(), walk.problem()), (convert.at(), convert.problem()), "{id}");
  walk
}

fn hand<T: ContractValue>(id: &str, value: Value) {
  let mut bytes = Vec::new();
  data::encode(&value, Codec::Cbor, &mut bytes).unwrap();
  compare::<T>(id, &bytes, DataLimits::default());
}

pub(super) fn refuse<T: ContractValue>(value: &Value, expected: ValueError) {
  let mut table = TypeTable::new();
  let ty = table.add::<T>();
  let types = table.finish().unwrap();
  let mut bytes = Vec::new();
  data::encode(value, Codec::Cbor, &mut bytes).unwrap();
  let id = format!("{ty:?} given {value:?}");
  let read = compare::<T>(&id, &bytes, DataLimits::default());
  let write = encode(&ty, &types, value, Codec::Cbor).unwrap_err();
  let problem = Problem::Value(expected);
  for error in [read, write] {
    assert_eq!((error.at(), error.problem()), ("$", &problem), "{id}");
  }
}

#[test]
fn names_the_repeated_key_for_each_path() {
  let mut table = TypeTable::new();
  let point = table.add::<Point>();
  let map = table.add::<BTreeMap<String, u8>>();
  let types = table.finish().unwrap();
  let limits = DataLimits::default();
  let mut failures = Vec::new();
  for (keys, struct_key, map_key, encode_key) in [
    ("bbaa", "b", "b", "b"),
    ("xyyx", "y", "y", "y"),
    ("cbacba", "c", "c", "c"),
    ("xybbaa", "b", "b", "b"),
    ("aabb", "b", "a", "a"),
  ] {
    let input = Value::Map(
      keys
        .chars()
        .map(|key| (Value::Text(key.to_string()), Value::Unsigned(1)))
        .collect(),
    );
    let write = |ty, codec| encode(ty, &types, &input, codec).unwrap_err();
    let paths = [
      ("encode map CBOR", write(&map, Codec::Cbor), encode_key),
      ("encode map JSON", write(&map, Codec::Json), encode_key),
      ("encode struct CBOR", write(&point, Codec::Cbor), encode_key),
      ("encode struct JSON", write(&point, Codec::Json), encode_key),
      (
        "convert struct",
        from_value::<Point>(input.clone(), limits).unwrap_err(),
        struct_key,
      ),
      (
        "convert tree map",
        from_value::<BTreeMap<String, u8>>(input.clone(), limits).unwrap_err(),
        map_key,
      ),
      (
        "convert hash map",
        from_value::<HashMap<String, u8>>(input, limits).unwrap_err(),
        map_key,
      ),
    ];
    for (path, error, key) in paths {
      let expected = Problem::Value(ValueError::DuplicateKey(key.into()));
      if (error.at(), error.problem()) != ("$", &expected) {
        failures.push(format!("{path} for {keys} expected {expected:?} at $, got {error:?}"));
      }
    }
  }
  assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn checks_text_keys_before_repeats_on_every_path() {
  let mut table = TypeTable::new();
  let point = table.add::<Point>();
  let map = table.add::<BTreeMap<String, u8>>();
  let types = table.finish().unwrap();
  let limits = DataLimits::default();
  let x = (Value::Text("x".into()), Value::Unsigned(1));
  let repeated = Value::Map(vec![x.clone(), x.clone()]);
  let error = from_value::<Point>(repeated, limits).unwrap_err();
  assert_eq!(error.at(), "$");
  assert_eq!(error.problem(), &Problem::Value(ValueError::DuplicateKey("x".into())));

  let number = |n| (Value::Unsigned(n), Value::Unsigned(1));
  let numbers = Value::Map(vec![number(1), number(2)]);
  let inputs = [
    (
      Value::Map(vec![x.clone(), x.clone(), number(1)]),
      Value::Map(vec![x, number(1)]),
    ),
    (numbers.clone(), numbers),
  ];
  let expected = Problem::Value(ValueError::Expected("text keys"));
  let mut failures = Vec::new();
  for (input, wire) in inputs {
    let mut bytes = Vec::new();
    data::encode(&wire, Codec::Cbor, &mut bytes).unwrap();
    let read = |ty| decode(ty, &types, &bytes, Codec::Cbor, &limits).unwrap_err();
    let write = |ty, codec| encode(ty, &types, &input, codec).unwrap_err();
    let paths = [
      (
        "convert tree map",
        from_value::<BTreeMap<String, u8>>(input.clone(), limits).unwrap_err(),
      ),
      (
        "convert hash map",
        from_value::<HashMap<String, u8>>(input.clone(), limits).unwrap_err(),
      ),
      ("convert struct", from_value::<Point>(input.clone(), limits).unwrap_err()),
      ("decode map, data rejects repeats first", read(&map)),
      ("decode struct, data rejects repeats first", read(&point)),
      ("encode map CBOR", write(&map, Codec::Cbor)),
      ("encode map JSON", write(&map, Codec::Json)),
      ("encode struct CBOR", write(&point, Codec::Cbor)),
      ("encode struct JSON", write(&point, Codec::Json)),
    ];
    for (path, error) in paths {
      if (error.at(), error.problem()) != ("$", &expected) {
        failures.push(format!("{path} for {input:?} returned {error:?}"));
      }
    }
  }
  assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn containers_report_their_form_before_scalar_errors() {
  for value in [
    Value::Tag(99, Box::new(Value::Unsigned(0))),
    Value::Undefined,
    Value::Simple(9),
    Value::Tag(1, Box::new(Value::Float(f64::NAN))),
    Value::Tag(37, Box::new(Value::Bytes(vec![0; 15]))),
  ] {
    let map = ValueError::Expected("a map");
    let array = ValueError::Expected("an array");
    let variant = ValueError::Expected("a variant name or a one-entry map");
    refuse::<Point>(&value, map.clone());
    refuse::<Empty>(&value, map.clone());
    refuse::<BTreeMap<String, u8>>(&value, map);
    refuse::<Vec<u8>>(&value, array.clone());
    refuse::<(u8, String)>(&value, array.clone());
    refuse::<Pair>(&value, array);
    refuse::<Status>(&value, variant.clone());
    refuse::<Mode>(&value, variant);
  }
}

#[test]
fn walk_and_conversion_refuse_alike() {
  let all = cases();
  let vector = |id: &str| {
    let suffix = format!("invalid.json#{id}");
    let (_, case) = all
      .iter()
      .find(|(_, case)| case.id.ends_with(&suffix))
      .unwrap_or_else(|| panic!("missing {id}"));
    assert_eq!(case.error, Some(Codec::Cbor), "{id}");
    case
  };
  macro_rules! check {
    ($ty:ty, $($id:literal),+ $(,)?) => {$(
      let case = vector($id);
      assert_eq!(case.ty, TypeTable::new().add::<$ty>(), "{}", case.id);
      compare::<$ty>(&case.id, case.cbor.as_deref().unwrap(), case.limits);
    )+};
  }
  check!(Options, "optional-wrong-form-cbor");
  check!(
    Status,
    "variant-wrong-form-cbor",
    "unit-variant-wrong-form-cbor",
    "enum-unit-variant-with-value"
  );
  check!(Point, "struct-wrong-form-cbor");
  check!(BTreeMap<String, u8>, "map-wrong-form-cbor");
  check!(Vec<u8>, "list-wrong-form-cbor");
  check!((u8, String), "tuple-wrong-form-cbor", "tuple-short");
  check!(Mode, "open-enum-name-too-long-cbor");
  check!(u8, "u8-300-cbor", "u8-float-cbor");
  check!(i32, "i32-2-31-cbor");
  check!(u32, "u32-negative-cbor");
  check!(f32, "f32-2-128-cbor", "f32-negative-2-128-cbor", "f32-halfway-past-max-cbor");
  check!(
    Timestamp,
    "timestamp-tag-1-nan",
    "timestamp-tag-1-out-of-range",
    "timestamp-after-max-cbor",
    "timestamp-before-min-cbor"
  );
  check!(Uuid, "uuid-15-bytes");

  hand::<(u8, u8)>("long tuple", Value::Array(vec![Value::Unsigned(1); 3]));
  hand::<Point>("array as record", Value::Array(vec![]));
  hand::<Status>("numeric variant", Value::Map(vec![(Value::Unsigned(1), Value::Unsigned(2))]));
  hand::<Point>("missing x", Value::Map(vec![(Value::Text("y".into()), Value::Float(1.0))]));
  hand::<Point>(
    "numeric fields",
    Value::Map(vec![(Value::Unsigned(1), Value::Null), (Value::Unsigned(2), Value::Null)]),
  );
  hand::<Status>("missing payload", Value::Text("Busy".into()));
  hand::<Mode>("long name", Value::Text("a".repeat(70_000)));
}
