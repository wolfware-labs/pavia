use super::{InvalidUserId, MAX_USER_ID_BYTES, UserId};

#[test]
fn parses_user_ids_within_the_byte_bounds() {
  let ascii = "a".repeat(MAX_USER_ID_BYTES);
  let multibyte = format!("{}a", "é".repeat(MAX_USER_ID_BYTES / 2));
  for text in ["a", "ana", &ascii, &multibyte] {
    assert_eq!(UserId::parse(text).as_ref().map(UserId::as_str), Ok(text));
  }
  for text in ["", &"a".repeat(MAX_USER_ID_BYTES + 1), &"é".repeat(MAX_USER_ID_BYTES / 2 + 1)] {
    assert_eq!(UserId::parse(text), Err(InvalidUserId));
  }
  assert_eq!(
    InvalidUserId.to_string(),
    format!("user ID must be 1 to {MAX_USER_ID_BYTES} bytes")
  );
}

#[test]
fn compares_user_ids_byte_for_byte() {
  assert_ne!(UserId::parse("Ana"), UserId::parse("ana"));
  assert_ne!(UserId::parse("é"), UserId::parse("e\u{301}"));
}
