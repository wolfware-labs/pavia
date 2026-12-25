use super::derived::{Mode, Options, Point, Status};
use super::*;
use pavia_proto::data;

fn compare<T: ContractValue>(id: &str, bytes: &[u8], limits: DataLimits) {
  let mut table = TypeTable::new();
  let ty = table.add::<T>();
  let types = table.finish().unwrap();
  let walk = decode(&ty, &types, bytes, Codec::Cbor, &limits).unwrap_err();
  let value = data::decode(bytes, Codec::Cbor, &limits).unwrap();
  let Err(convert) = from_value::<T>(value, limits) else {
    panic!("conversion accepted {id}");
  };
  assert_eq!((walk.at(), walk.problem()), (convert.at(), convert.problem()), "{id}");
}

fn hand<T: ContractValue>(id: &str, value: Value) {
  let mut bytes = Vec::new();
  data::encode(&value, Codec::Cbor, &mut bytes).unwrap();
  compare::<T>(id, &bytes, DataLimits::default());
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
