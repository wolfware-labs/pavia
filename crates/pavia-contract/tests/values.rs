use std::collections::{BTreeMap, HashMap};

use pavia_contract::__private::{
  Choice, Chosen, Extras, FieldShape, FieldValue, Form, Keys, OwnedForm, Reading, Record, Variant, VariantShape,
};
use pavia_contract::{Contract, Node, ValueContext, ValueError, ValueModel};

#[derive(Debug)]
struct Value(Node<Self>);

impl ValueModel for Value {
  type Value = Self;

  fn is_null(value: &Self) -> bool {
    matches!(value.0, Node::Null)
  }

  fn text(value: &Self) -> Option<&str> {
    match &value.0 {
      Node::Text(text) => Some(text),
      _ => None,
    }
  }

  fn split(value: Self) -> Result<Node<Self>, ValueError> {
    Ok(value.0)
  }

  fn join(node: Node<Self>) -> Result<Self, ValueError> {
    Ok(Self(node))
  }
}

fn text(name: &str) -> Value {
  Value(Node::Text(name.into()))
}

/// Mirrors the hand-written `Contract` implementations in `mapping.rs`.
#[test]
fn hand_written_std_mappings_convert() {
  use pavia_contract::{ContractValue, OptionValue};
  use std::hash::{BuildHasher, RandomState};

  fn converts<T: ContractValue>() {}
  fn containers<T: ContractValue, S: BuildHasher + Default + 'static>() {
    converts::<Vec<T>>();
    converts::<Box<T>>();
    converts::<BTreeMap<String, T>>();
    converts::<HashMap<String, T, S>>();
  }
  fn optional<T: ContractValue + OptionValue>() {
    converts::<Option<T>>();
  }

  converts::<()>();
  containers::<(), RandomState>();
  optional::<u8>();
}

#[test]
fn siblings_share_storage_but_reuse_depth_and_steps() {
  let rows = vec![vec![Some(7_u8)], vec![None, Some(9)]];
  let bytes = 2 * size_of::<Vec<Option<u8>>>() + 3 * size_of::<Option<u8>>();
  for budget in [bytes, bytes - 1] {
    let input = ValueContext::<Value>::new(4, 2, 0).write(&rows).unwrap();
    let mut cx = ValueContext::<Value>::new(4, 2, budget);
    let result = cx.read::<Vec<Vec<Option<u8>>>>(input);
    if budget == bytes {
      assert_eq!(result.as_ref(), Ok(&rows));
    } else {
      assert_eq!(result, Err(ValueError::OverBudget));
      assert_eq!(cx.path(), "[1]");
    }
  }
}

#[test]
fn both_map_readers_reject_non_maps() {
  let mut cx = ValueContext::<Value>::new(2, 1, 1024);
  assert_eq!(
    cx.read::<BTreeMap<String, u8>>(Value(Node::Null)),
    Err(ValueError::Expected("a map"))
  );
  assert_eq!(
    cx.read::<HashMap<String, u8>>(Value(Node::Null)),
    Err(ValueError::Expected("a map"))
  );
}

#[test]
fn reports_the_key_and_index_of_the_failed_read() {
  let items = Value(Node::Array(vec![Value(Node::Integer(7)), Value(Node::Integer(256))]));
  let input = Value(Node::Map(vec![(text("samples"), items)]));
  let mut cx = ValueContext::<Value>::new(3, 2, 1024);
  assert_eq!(cx.read::<HashMap<String, Vec<u8>>>(input), Err(ValueError::OutOfRange("u8")));
  assert_eq!(cx.path(), r#"["samples"][1]"#);
}

fn entry(name: &str, number: i128) -> (Value, Value) {
  (text(name), Value(Node::Integer(number)))
}

#[test]
fn custom_map_insert_returns_the_repeated_key_for_display() {
  let key = format!("\n{}", "x".repeat(299));
  let input = Value(Node::Map(vec![entry(&key, 1), entry(&key, 2)]));
  let mut cx = ValueContext::<Value>::new(2, 1, 4096);
  let result = cx.read_map(
    input,
    |len, slot| len.checked_mul(slot).ok_or(ValueError::OverBudget),
    |len| Ok(Vec::<(String, u8)>::with_capacity(len)),
    |entries, name, value| {
      if entries.iter().any(|(existing, _)| existing == &name) {
        return Err(name);
      }
      entries.push((name, value));
      Ok(())
    },
  );
  assert_eq!(
    result,
    Err(ValueError::DuplicateKey(pavia_contract::manifest::shown(&key).to_string()))
  );
}

#[test]
fn maps_refuse_non_text_keys_before_duplicates() {
  let input = || {
    Value(Node::Map(vec![
      entry("a", 1),
      entry("a", 2),
      (Value(Node::Integer(1)), Value(Node::Integer(3))),
    ]))
  };
  let mut cx = ValueContext::<Value>::new(2, 1, 4096);
  assert_eq!(
    cx.read::<BTreeMap<String, u8>>(input()),
    Err(ValueError::Expected("text keys"))
  );
  assert_eq!(
    cx.read::<HashMap<String, u8>>(input()),
    Err(ValueError::Expected("text keys"))
  );
}

const CHOICE: Choice<2> = Choice::new([VariantShape::unit("Idle"), VariantShape::data("Busy")]);
const ONE_FIELD: Record<1> = Record::new([FieldShape::required("x")]);
const OPTIONAL_FIELD: Record<1> = Record::new([FieldShape::optional("x")]);

#[test]
fn sorted_owned_maps_find_separated_repeats() {
  let input = OwnedForm::<Value>::Map(vec![entry("x", 1), entry("y", 2), entry("x", 3)]);
  assert_eq!(input.map(Keys::Sorted).err(), Some(ValueError::DuplicateKey("x".into())));
}

#[test]
fn borrowed_sorted_records_check_adjacent_names() {
  let entries = [
    entry("x", 1),
    entry("x", 2),
    (Value(Node::Integer(1)), Value(Node::Integer(1))),
  ];
  let mut slots = [None];
  Form::<Value>::Map(&entries[..1])
    .record(&ONE_FIELD, Keys::Sorted, Extras::Refuse, &mut slots)
    .unwrap();
  assert!(matches!(slots[0], Some(FieldValue::Required(("x", value))) if std::ptr::eq(value, &entries[0].1)));
  assert_eq!(
    Form::<Value>::Map(&entries[..2]).record(&ONE_FIELD, Keys::Sorted, Extras::Refuse, &mut slots),
    Err(ValueError::DuplicateKey("x".into()))
  );
  assert_eq!(
    Form::<Value>::Map(&entries).record(&ONE_FIELD, Keys::Sorted, Extras::Refuse, &mut slots),
    Err(ValueError::Expected("text keys"))
  );
}

#[test]
fn borrowed_maps_keep_input_order_and_report_the_first_repeat() {
  for entries in [[entry("x", 1), entry("y", 2)], [entry("y", 2), entry("x", 1)]] {
    let pairs = Form::<Value>::Map(&entries).map(Keys::Any).unwrap();
    assert_eq!(pairs.len(), entries.len());
    for ((name, item), (key, value)) in pairs.into_iter().zip(&entries) {
      assert_eq!(Some(name), Value::text(key));
      assert!(std::ptr::eq(item, value));
    }
  }

  let repeated = [entry("x", 1), entry("y", 2), entry("y", 3), entry("x", 4)];
  assert_eq!(
    Form::<Value>::Map(&repeated).map(Keys::Any).unwrap_err(),
    ValueError::DuplicateKey("y".into())
  );
}

#[test]
fn borrowed_variants_return_the_declared_index_and_payload() {
  assert!(matches!(Form::<Value>::Text("Idle").declared(&CHOICE), Ok((0, None))));
  let entries = [entry("Busy", 7)];
  let busy = Form::<Value>::Map(&entries).declared(&CHOICE);
  assert!(matches!(busy, Ok((1, Some(payload))) if std::ptr::eq(payload, &entries[0].1)));
  assert_eq!(
    Form::<Value>::Text("New").declared(&CHOICE).unwrap_err(),
    ValueError::UnknownVariant("New".into())
  );
}

#[test]
fn owned_sorted_maps_return_pairs_in_key_order() {
  let input = OwnedForm::<Value>::Map(vec![entry("y", 2), entry("x", 1)]);
  let mut entries = input.map(Keys::Sorted).unwrap();
  assert!(matches!(entries.next(), Some(Ok((name, Value(Node::Integer(1))))) if name == "x"));
  assert!(matches!(entries.next(), Some(Ok((name, Value(Node::Integer(2))))) if name == "y"));
  assert!(entries.next().is_none());
}

#[test]
fn shape_rules_return_the_checked_parts() {
  let owned = |node| OwnedForm::<Value>::of_split(Value::split(Value(node)));
  let array = || owned(Node::Array(vec![Value(Node::Integer(7))]));
  assert!(matches!(array().list().unwrap().as_slice(), [Value(Node::Integer(7))]));
  assert!(matches!(array().tuple(1).unwrap().as_slice(), [Value(Node::Integer(7))]));

  let items = [Value(Node::Integer(7))];
  let borrowed = Form::<Value>::Array(&items);
  assert!(std::ptr::eq(borrowed.list().unwrap(), &items[..]));
  assert!(std::ptr::eq(borrowed.tuple(1).unwrap(), &items[..]));

  let mut entries = owned(Node::Map(vec![entry("x", 1)])).map(Keys::Unique).unwrap();
  assert_eq!(entries.len(), 1);
  assert!(matches!(entries.next(), Some(Ok((name, Value(Node::Integer(1))))) if name == "x"));
  assert_eq!(entries.len(), 0);

  let repeated = owned(Node::Map(vec![entry("a", 1), entry("a", 2), entry("b", 3), entry("b", 4)]));
  assert_eq!(repeated.map(Keys::Sorted).err(), Some(ValueError::DuplicateKey("b".into())));

  let fields = Record::new([
    FieldShape::required("x"),
    FieldShape::optional("y"),
    FieldShape::optional("z"),
  ]);
  let mut slots = [const { None }; 3];
  owned(Node::Map(vec![entry("z", 3), entry("x", 1)]))
    .record(&fields, Keys::Sorted, Extras::Ignore, &mut slots)
    .unwrap();
  assert!(matches!(&slots[0], Some(FieldValue::Required((name, Value(Node::Integer(1))))) if name == "x"));
  assert!(matches!(&slots[1], Some(FieldValue::Optional(None))));
  assert!(matches!(&slots[2], Some(FieldValue::Optional(Some((name, Value(Node::Integer(3)))))) if name == "z"));

  let table = CHOICE.open();
  let declared = owned(Node::Map(vec![entry("Busy", 7)]))
    .variant(&table, Reading::Normalized)
    .unwrap();
  assert!(matches!(declared, Variant::Declared { index: 1, name, payload: Some(Value(Node::Integer(7))) } if name == "Busy"));
}

#[test]
fn reads_variants_against_schema_and_rust_tables() {
  use Reading::{Normalized, WireDecode};
  use pavia_contract::__private::VariantTable;
  use pavia_contract::schema;

  #[derive(Debug)]
  enum Expected {
    Idle,
    Busy,
    Undeclared,
    Unknown(&'static str),
  }

  fn check<T: VariantTable>(closed: &T, open: &T) {
    use Expected::{Busy, Idle, Undeclared, Unknown};

    let data = |name, value| Value(Node::Map(vec![entry(name, value)]));
    for (table, input, reading, expected) in [
      (closed, text("Idle"), Normalized, Idle),
      (closed, data("Busy", 7), Normalized, Busy),
      (closed, text("New"), WireDecode, Unknown("New")),
      (closed, text("New"), Normalized, Unknown("New")),
      (open, text("New"), WireDecode, Undeclared),
      (open, data("New", 9), WireDecode, Undeclared),
      (open, data("New", 9), Normalized, Unknown("New")),
      (open, text("1New"), WireDecode, Unknown("1New")),
    ] {
      let result = OwnedForm::<Value>::of_split(Value::split(input)).variant(table, reading);
      match (expected, result) {
        (
          Idle,
          Ok(Variant::Declared {
            index: 0,
            name,
            payload: None,
          }),
        ) => assert_eq!(name, "Idle"),
        (
          Busy,
          Ok(Variant::Declared {
            index: 1,
            name,
            payload: Some(Value(Node::Integer(7))),
          }),
        ) => assert_eq!(name, "Busy"),
        (Undeclared, Ok(Variant::Undeclared(name))) => assert_eq!(name, "New"),
        (Unknown(name), Err(error)) => assert_eq!(error, ValueError::UnknownVariant(name.into())),
        (expected, actual) => panic!("expected {expected:?}, got {actual:?} for {reading:?}"),
      }
    }
  }

  let schema = schema::Enum::new(vec![
    schema::Variant::unit("Idle"),
    schema::Variant::new("Busy", schema::Type::from(schema::Primitive::U8)),
  ]);
  check(&schema, &schema.clone().open());
  check(&CHOICE, &CHOICE.open());
}

#[test]
fn reads_records_against_schema_and_rust_tables() {
  use pavia_contract::__private::FieldTable;
  use pavia_contract::schema::{Field, Primitive, Struct, Type};

  fn check<T: FieldTable>(table: &T) {
    let read = |entries, extras| -> Result<_, ValueError> {
      let mut slots = [None, None];
      OwnedForm::<Value>::Map(entries).record(table, Keys::Unique, extras, &mut slots)?;
      Ok(slots)
    };
    for (entries, extras, present) in [
      (vec![entry("x", 1)], Extras::Refuse, false),
      (vec![entry("y", 2), entry("x", 1)], Extras::Refuse, true),
      (vec![entry("x", 1), entry("z", 3)], Extras::Ignore, false),
    ] {
      let [x, y] = read(entries, extras).unwrap();
      assert!(matches!(x, Some(FieldValue::Required((name, Value(Node::Integer(1))))) if name == "x"));
      if present {
        assert!(matches!(y, Some(FieldValue::Optional(Some((name, Value(Node::Integer(2)))))) if name == "y"));
      } else {
        assert!(matches!(y, Some(FieldValue::Optional(None))));
      }
    }
    assert_eq!(
      read(vec![entry("y", 2)], Extras::Refuse).unwrap_err(),
      ValueError::MissingField("x".into())
    );
    assert_eq!(
      read(vec![entry("x", 1), entry("z", 3)], Extras::Refuse).unwrap_err(),
      ValueError::UnknownField("z".into())
    );
  }

  check(&Struct::new(vec![
    Field::new("x", Type::from(Primitive::U8)),
    Field::new("y", Type::from(Primitive::U8)).optional(),
  ]));
  check(&Record::new([FieldShape::required("x"), FieldShape::optional("y")]));
}

#[test]
fn shape_tables_compare_by_content() {
  use pavia_contract::__private::Step;

  let record = Record::new([FieldShape::required("x")]);
  assert_eq!(record, ONE_FIELD);
  assert_ne!(record, Record::new([FieldShape::optional("x")]));

  let choice = Choice::new([VariantShape::unit("Idle")]);
  assert_eq!(choice, Choice::new([VariantShape::unit("Idle")]));
  assert_ne!(choice, choice.clone().open());

  fn check_copy<T: Copy + Eq + std::fmt::Debug>(value: T) {
    let copy = value;
    assert_eq!(value, copy);
  }

  check_copy(Keys::Sorted);
  check_copy(Extras::Ignore);
  check_copy(Reading::Normalized);
  check_copy(Step::Key("x"));
}

fn context() -> ValueContext<Value> {
  ValueContext::new(3, 2, 0)
}

#[test]
#[should_panic(expected = "required field x was not written")]
fn write_record_requires_every_required_field() {
  let _ = pavia_contract::__private::write_record(
    &mut context(),
    &ONE_FIELD,
    |_: &mut pavia_contract::__private::FieldWriter<'_, Value, 1>| Ok(()),
  );
}

#[test]
#[should_panic(expected = "field x is optional")]
fn required_refuses_an_optional_field_even_when_present() {
  let input = Value(Node::Map(vec![entry("x", 1)]));
  let _ = pavia_contract::__private::read_record(&mut context(), input, &OPTIONAL_FIELD, |fields| fields.required::<u8>(0));
}

#[test]
#[should_panic(expected = "field x read twice")]
fn optional_field_cannot_be_read_twice() {
  let _ = pavia_contract::__private::read_record(&mut context(), Value(Node::Map(vec![])), &OPTIONAL_FIELD, |fields| {
    fields.optional::<Option<u8>>(0)?;
    fields.optional::<Option<u8>>(0)
  });
}

#[test]
#[should_panic(expected = "field x read twice")]
fn required_field_cannot_be_read_twice() {
  let input = Value(Node::Map(vec![entry("x", 1)]));
  let _ = pavia_contract::__private::read_record(&mut context(), input, &ONE_FIELD, |fields| {
    fields.required::<u8>(0)?;
    fields.required::<u8>(0)
  });
}

#[test]
#[should_panic(expected = "unread tuple items")]
fn read_tuple_requires_every_item() {
  let input = Value(Node::Array(vec![Value(Node::Integer(1))]));
  let _ = pavia_contract::__private::read_tuple::<1, _, _>(
    &mut context(),
    input,
    |_: &mut pavia_contract::__private::ItemReader<'_, Value>| Ok(()),
  );
}

#[test]
#[should_panic(expected = "wrong number of tuple items")]
fn write_tuple_requires_every_item() {
  let _ = pavia_contract::__private::write_tuple::<2, _>(
    &mut context(),
    |items: &mut pavia_contract::__private::ItemWriter<'_, Value>| items.put(&1_u8),
  );
}

#[test]
#[should_panic(expected = "tuple has no more items")]
fn read_next_stops_at_the_end() {
  let input = Value(Node::Array(vec![Value(Node::Integer(1))]));
  let _ = pavia_contract::__private::read_tuple::<1, _, _>(&mut context(), input, |items| {
    items.read_next::<u8>()?;
    items.read_next::<u8>()
  });
}

#[test]
#[should_panic(expected = "variant Busy requires a payload")]
fn write_unit_refuses_a_data_variant() {
  let table = Choice::new([VariantShape::data("Busy")]);
  let _ = pavia_contract::__private::write_unit(&mut context(), &table, 0);
}

#[test]
#[should_panic(expected = "variant Idle has no payload")]
fn write_payload_refuses_a_unit_variant() {
  let table = Choice::new([VariantShape::unit("Idle")]);
  let _ = pavia_contract::__private::write_payload(&mut context(), &table, 0, |cx| cx.write(&1_u8));
}

#[test]
fn reads_a_tuple_payload_in_order() {
  let table = Choice::new([VariantShape::data("Busy")]);
  let tuple = Value(Node::Array(vec![Value(Node::Integer(1)), Value(Node::Integer(2))]));
  let input = Value(Node::Map(vec![(text("Busy"), tuple)]));
  let result = pavia_contract::__private::read_variant(&mut context(), input, &table, |chosen| {
    let payload: pavia_contract::__private::Payload<'_, Value> = match chosen {
      Chosen::Data(0, payload) => payload,
      _ => panic!("expected Busy"),
    };
    payload.read_tuple::<2, _>(|items| Ok((items.read_next::<u8>()?, items.read_next::<u8>()?)))
  });
  assert_eq!(result, Ok((1, 2)));
}

#[test]
#[should_panic(expected = "assertion `left == right` failed")]
fn record_needs_one_slot_per_field() {
  let input = Node::Map(vec![entry("x", 1)]);
  let _ = OwnedForm::<Value>::of_split(Ok(input)).record(&ONE_FIELD, Keys::Unique, Extras::Ignore, &mut []);
}

#[test]
fn hand_written_record_counts_container_depth() {
  let read = |depth| {
    let input = Value(Node::Map(vec![entry("x", 7)]));
    let mut cx = ValueContext::<Value>::new(2, depth, 0);
    pavia_contract::__private::read_record(
      &mut cx,
      input,
      &ONE_FIELD,
      |fields: &mut pavia_contract::__private::FieldReader<'_, Value, 1>| fields.required::<u8>(0),
    )
  };
  assert_eq!(read(0), Err(ValueError::TooDeep));
  assert_eq!(read(1), Ok(7));
}

#[test]
fn reads_and_writes_optional_fields() {
  #[derive(Contract, Debug, PartialEq)]
  struct Note {
    x: Option<u8>,
    #[pavia(optional)]
    note: Option<u8>,
  }

  let input = Value(Node::Map(vec![entry("x", 1), entry("note", 7)]));
  let filled = Note {
    x: Some(1),
    note: Some(7),
  };
  assert_eq!(context().read::<Note>(input).unwrap(), filled);

  let write = |note: &Note| match context().write(note).unwrap().0 {
    Node::Map(entries) => entries,
    _ => panic!("expected a record"),
  };
  let empty = Note { x: None, note: None };
  assert!(matches!(write(&empty).as_slice(), [(Value(Node::Text(x)), Value(Node::Null))] if x == "x"));
  assert!(matches!(
    write(&filled).as_slice(),
    [(Value(Node::Text(x)), Value(Node::Integer(1))), (Value(Node::Text(note)), Value(Node::Integer(7)))]
      if x == "x" && note == "note"
  ));
}

#[test]
fn optional_null_costs_no_conversion_step() {
  #[derive(Contract, Debug, PartialEq)]
  struct Only {
    #[pavia(optional)]
    note: Option<u8>,
  }

  let mut cx = ValueContext::<Value>::new(1, 1, 0);
  let null = Value(Node::Map(vec![(text("note"), Value(Node::Null))]));
  assert_eq!(cx.read::<Only>(null), Ok(Only { note: None }));
  let present = Value(Node::Map(vec![entry("note", 7)]));
  assert_eq!(cx.read::<Only>(present), Err(ValueError::TooDeep));
}

#[test]
fn writes_tuple_items_in_order() {
  let value = pavia_contract::__private::write_tuple::<2, _>(&mut context(), |items| {
    items.put(&1_u8)?;
    items.put(&2_u8)
  })
  .unwrap();
  let Value(Node::Array(items)) = value else {
    panic!("expected an array")
  };
  assert!(matches!(items.as_slice(), [Value(Node::Integer(1)), Value(Node::Integer(2))]));
}

#[test]
fn reports_the_tuple_index_at_the_container_limit() {
  let mut cx = ValueContext::<Value>::new(8, 1, 0);
  assert_eq!(cx.write(&(1_u8, vec![2_u8])).unwrap_err(), ValueError::TooDeep);
  assert_eq!(cx.path(), "[1]");
}

#[test]
fn reads_distinct_fields_and_rejects_repeated_names() {
  #[derive(Contract, Debug, PartialEq)]
  struct Point {
    x: u8,
    y: u8,
  }

  let read = |entries| ValueContext::<Value>::new(2, 1, 0).read::<Point>(Value(Node::Map(entries)));
  assert_eq!(read(vec![entry("y", 2), entry("x", 1)]), Ok(Point { x: 1, y: 2 }));
  assert_eq!(
    read(vec![entry("x", 1), entry("y", 2), entry("x", 3)]),
    Err(ValueError::DuplicateKey("x".into()))
  );
}

#[test]
fn reads_a_unit_name_or_exactly_one_variant_entry() {
  #[derive(Contract, Debug, PartialEq)]
  enum State {
    Idle,
    Busy(u8),
  }

  let read = |value| ValueContext::<Value>::new(2, 1, 0).read::<State>(value);
  assert_eq!(read(text("Idle")), Ok(State::Idle));
  assert_eq!(read(Value(Node::Map(vec![entry("Busy", 7)]))), Ok(State::Busy(7)));
  for entries in [vec![], vec![entry("Busy", 1), entry("Busy", 2)]] {
    assert_eq!(
      read(Value(Node::Map(entries))),
      Err(ValueError::Expected("a variant name or a one-entry map"))
    );
  }
}
