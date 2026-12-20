use std::collections::{BTreeMap, HashMap};

use pavia_contract::{Node, ValueContext, ValueError, ValueModel};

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
