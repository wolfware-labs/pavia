use std::collections::{BTreeMap, HashMap};

use pavia_contract::{Contract, FieldShape, Node, Record, ValueContext, ValueError, ValueModel};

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

#[test]
fn every_mapped_std_type_converts() {
  use pavia_contract::{Bytes, ContractValue, OptionValue, Timestamp, Uuid};
  use std::hash::{BuildHasher, RandomState};

  fn converts<T: ContractValue>() {}
  fn containers<T: ContractValue, S: BuildHasher + Default + 'static>() {
    converts::<Vec<T>>();
    converts::<Box<T>>();
    converts::<BTreeMap<String, T>>();
    converts::<HashMap<String, T, S>>();
    converts::<(T,)>();
    converts::<(T, T)>();
    converts::<(T, T, T)>();
    converts::<(T, T, T, T)>();
    converts::<(T, T, T, T, T)>();
    converts::<(T, T, T, T, T, T)>();
    converts::<(T, T, T, T, T, T, T)>();
    converts::<(T, T, T, T, T, T, T, T)>();
  }
  fn optional<T: ContractValue + OptionValue>() {
    converts::<Option<T>>();
  }

  converts::<()>();
  converts::<bool>();
  converts::<i8>();
  converts::<i16>();
  converts::<i32>();
  converts::<i64>();
  converts::<u8>();
  converts::<u16>();
  converts::<u32>();
  converts::<u64>();
  converts::<f32>();
  converts::<f64>();
  converts::<String>();
  converts::<Bytes>();
  converts::<Timestamp>();
  converts::<Uuid>();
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

#[test]
fn hand_written_record_counts_container_depth() {
  let table = Record::new([FieldShape::required("x")]);
  let read = |depth| {
    let input = Value(Node::Map(vec![entry("x", 7)]));
    ValueContext::<Value>::new(2, depth, 0).read_record(input, &table, |fields| fields.required::<u8>(0))
  };
  assert_eq!(read(0), Err(ValueError::TooDeep));
  assert_eq!(read(1), Ok(7));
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
