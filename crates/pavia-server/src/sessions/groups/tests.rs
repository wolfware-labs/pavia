use crate::sessions::{GroupName, InvalidGroupName};

#[test]
fn preserves_names_at_both_length_limits() {
  let longest = "n".repeat(255);
  for name in ["a", "room:42", longest.as_str()] {
    let parsed: GroupName = name.parse().unwrap();
    assert_eq!(parsed.as_str(), name);
    assert_eq!(parsed.to_string(), name);
  }
}

#[test]
fn compares_names_byte_for_byte() {
  assert_ne!(GroupName::parse("Lobby").unwrap(), GroupName::parse("lobby").unwrap());
}

#[test]
fn refuses_invalid_names_with_the_rule() {
  let longer = "n".repeat(256);
  for name in ["", "room 42", longer.as_str()] {
    assert_eq!(GroupName::parse(name), Err(InvalidGroupName));
  }
  assert_eq!(
    InvalidGroupName.to_string(),
    "group name must be 1 to 255 bytes from [A-Za-z0-9:_-./@]"
  );
}
