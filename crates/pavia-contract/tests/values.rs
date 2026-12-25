use std::collections::{BTreeMap, HashMap};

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
