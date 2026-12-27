#![no_main]

use libfuzzer_sys::fuzz_target;
use pavia_codec::{Problem, decode, encode};
use pavia_contract::ValueError;
use pavia_contract::schema::{Definition, Enum, Field, Primitive, Struct, Type, Types, Variant};
use pavia_proto::data::{Codec, DataLimits, Value};

fn schema() -> (Type, Types) {
  let mut fields: Vec<Field> = Primitive::ALL
    .into_iter()
    .map(|primitive| Field::new(primitive.name(), Type::from(primitive)).optional())
    .map(|field| Field::new(field.name(), Type::Option(Box::new(field.ty().clone()))).optional())
    .filter(|field| field.name() != "unit")
    .collect();
  let item = Type::Ref("Item".into());
  fields.push(Field::new("items", Type::List(Box::new(item.clone()))).optional());
  fields.push(Field::new("by_name", Type::Map(Box::new(item.clone()))).optional());
  fields.push(Field::new("pair", Type::Tuple(vec![Type::from(Primitive::U8), item])).optional());
  let types = Types::from([
    ("Rich".into(), Definition::Struct(Struct::new(fields))),
    (
      "Item".into(),
      Definition::Enum(
        Enum::new(vec![
          Variant::unit("Empty"),
          Variant::new("Rich", Type::Ref("Rich".into())),
          Variant::new("Unit", Type::from(Primitive::Unit)),
        ])
        .open(),
      ),
    ),
  ]);
  (Type::List(Box::new(Type::Ref("Rich".into()))), types)
}

fn has_item(rich: &Value, name: &str) -> bool {
  let Value::Map(fields) = rich else { return false };
  let matches_item = |item: &Value| match item {
    Value::Text(variant) => variant == name,
    Value::Map(entries) => {
      matches!(entries.as_slice(), [(Value::Text(variant), child)] if variant == "Rich" && has_item(child, name))
    }
    _ => false,
  };
  fields.iter().any(|(key, value)| {
    let Value::Text(field) = key else { return false };
    match (field.as_str(), value) {
      ("items", Value::Array(items)) => items.iter().any(matches_item),
      ("by_name", Value::Map(entries)) => entries.iter().any(|(_, item)| matches_item(item)),
      ("pair", Value::Array(pair)) => pair.get(1).is_some_and(matches_item),
      _ => false,
    }
  })
}

fuzz_target!(|data: &[u8]| {
  let Some((&selector, data)) = data.split_first() else {
    return;
  };
  let codec = if selector % 2 == 0 { Codec::Cbor } else { Codec::Json };
  let (ty, types) = schema();
  let limits = DataLimits::default();
  let Ok(value) = decode(&ty, &types, data, codec, &limits) else {
    return;
  };
  let first = match encode(&ty, &types, &value, codec) {
    Ok(first) => first,
    Err(error) => {
      let Problem::Value(ValueError::UnknownVariant(name)) = error.problem() else {
        panic!("unexpected encode failure: {error}");
      };
      let Definition::Enum(item) = &types["Item"] else {
        unreachable!()
      };
      assert!(item.variants().iter().all(|variant| variant.name() != name));
      assert!(matches!(&value, Value::Array(rows) if rows.iter().any(|row| has_item(row, name))));
      return;
    }
  };
  let again = decode(&ty, &types, &first, codec, &limits).expect("encoder output decodes");
  assert_eq!(encode(&ty, &types, &again, codec).expect("re-encoding succeeds"), first);
});
