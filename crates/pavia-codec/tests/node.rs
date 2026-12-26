use pavia_contract::Node;

#[test]
fn models_can_match_every_node_kind() {
  fn children(node: Node<()>) -> usize {
    match node {
      Node::Null
      | Node::Bool(_)
      | Node::Integer(_)
      | Node::Float(_)
      | Node::Text(_)
      | Node::Bytes(_)
      | Node::Timestamp(_)
      | Node::Uuid(_) => 0,
      Node::Array(items) => items.len(),
      Node::Map(entries) => 2 * entries.len(),
    }
  }

  assert_eq!(children(Node::Null), 0);
  assert_eq!(children(Node::Array(vec![()])), 1);
  assert_eq!(children(Node::Map(vec![((), ())])), 2);
}
