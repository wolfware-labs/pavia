use pavia_proto::session_id::SessionId;

use crate::sessions::members::{Edge, Members};

#[test]
fn inserting_twice_and_removing_once_drops_the_key() {
  let mut members = Members::default();
  let id = SessionId::parse("s_a").unwrap();
  assert_eq!(members.insert("g".to_owned(), id.clone()), Edge::First);
  assert_eq!(members.insert("g".to_owned(), id.clone()), Edge::Neither);
  assert_eq!(members.get("g").unwrap().len(), 1);
  assert_eq!(members.remove("g".to_owned(), &id), Edge::Last);
  assert!(members.get("g").is_none());
  assert_eq!(members.len(), 0);
}

#[test]
fn keeps_the_key_until_its_last_member_leaves() {
  let mut members = Members::default();
  let first = SessionId::parse("s_a").unwrap();
  let second = SessionId::parse("s_b").unwrap();
  assert_eq!(members.remove("g", &first), Edge::Neither);
  assert_eq!(members.insert("g", first.clone()), Edge::First);
  assert_eq!(members.remove("g", &second), Edge::Neither);
  assert_eq!(members.insert("g", second.clone()), Edge::Neither);
  assert_eq!(members.remove("g", &first), Edge::Neither);
  assert!(members.get("g").unwrap().contains(&second));
  assert_eq!(members.len(), 1);
  assert_eq!(members.remove("g", &second), Edge::Last);
  assert_eq!(members.len(), 0);
}
