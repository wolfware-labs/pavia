use pavia_proto::session_id::SessionId;

use crate::sessions::members::Members;

#[test]
fn inserting_twice_and_removing_once_drops_the_key() {
  let mut members = Members::default();
  let id = SessionId::parse("s_a").unwrap();
  assert!(members.insert("g".to_owned(), id.clone()));
  assert!(!members.insert("g".to_owned(), id.clone()));
  assert_eq!(members.get("g").unwrap().len(), 1);
  assert!(members.remove("g".to_owned(), &id));
  assert!(members.get("g").is_none());
  assert_eq!(members.len(), 0);
}

#[test]
fn keeps_the_key_until_its_last_member_leaves() {
  let mut members = Members::default();
  let first = SessionId::parse("s_a").unwrap();
  let second = SessionId::parse("s_b").unwrap();
  assert!(!members.remove("g", &first));
  members.insert("g", first.clone());
  assert!(!members.remove("g", &second));
  members.insert("g", second.clone());
  assert!(members.remove("g", &first));
  assert!(members.get("g").unwrap().contains(&second));
  assert_eq!(members.len(), 1);
  assert!(members.remove("g", &second));
  assert_eq!(members.len(), 0);
}
