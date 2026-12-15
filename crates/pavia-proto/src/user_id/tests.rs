use super::{InvalidUserId, UserId};

#[test]
fn parses_user_ids_within_the_byte_bounds() {
  let ascii = "a".repeat(255);
  let multibyte = format!("{}a", "é".repeat(127));
  for text in ["a", "ana", &ascii, &multibyte] {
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
fn compares_user_ids_byte_for_byte() {
  assert_ne!(UserId::parse("Ana"), UserId::parse("ana"));
  assert_ne!(UserId::parse("é"), UserId::parse("e\u{301}"));
}
