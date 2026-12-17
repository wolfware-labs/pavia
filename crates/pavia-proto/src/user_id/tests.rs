use std::borrow::Borrow;
use std::collections::HashMap;

use super::{InvalidUserId, UserId};

fn valid_user_ids() -> [String; 4] {
  ["a".into(), "ana".into(), "a".repeat(255), format!("{}a", "é".repeat(127))]
}

#[test]
fn parses_user_ids_within_the_byte_bounds() {
  for text in valid_user_ids().iter().map(String::as_str) {
    assert_eq!(UserId::parse(text).as_ref().map(UserId::as_str), Ok(text));
    let parsed = text.parse::<UserId>().expect("a valid user ID");
    assert_eq!(parsed.as_str(), text);
    assert_eq!(parsed.to_string(), text);
    assert_eq!(format!("{parsed}"), text);
  }
  for text in ["", &"a".repeat(256), &"é".repeat(128)] {
    assert_eq!(UserId::parse(text), Err(InvalidUserId));
    assert_eq!(text.parse::<UserId>(), Err(InvalidUserId));
  }
  assert_eq!(InvalidUserId.to_string(), "user ID must be 1 to 255 bytes");
}

#[test]
fn looks_up_user_ids_by_borrowed_text() {
  let texts = valid_user_ids();
  let mut users = HashMap::new();
  for (index, text) in texts.iter().enumerate() {
    let id = UserId::parse(text).expect("a valid user ID");
    assert_eq!(Borrow::<str>::borrow(&id), text.as_str());
    users.insert(id, index);
  }
  for (index, text) in texts.iter().enumerate() {
    assert_eq!(users.get(text.as_str()), Some(&index));
  }
  assert_eq!(users.get("bo"), None);
}

#[test]
fn compares_user_ids_byte_for_byte() {
  assert_ne!(UserId::parse("Ana"), UserId::parse("ana"));
  assert_ne!(UserId::parse("é"), UserId::parse("e\u{301}"));
}
