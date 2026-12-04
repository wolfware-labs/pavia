use std::collections::hash_map::RandomState;

use super::{Absorb, HASHER_WRITES, KeyHasher, Token};

/// How many times a [`KeyHasher`] hashed what it gathered from `tokens`, its last call included.
fn hasher_writes(tokens: &[Token<'_>]) -> usize {
  HASHER_WRITES.set(0);
  let mut hasher = KeyHasher::new(&RandomState::new());
  for token in tokens {
    hasher.absorb(*token);
  }
  hasher.finish();
  HASHER_WRITES.get()
}

/// A token with a number takes 9 bytes of room, its widest form, so it starts a new buffer
/// past 55 bytes gathered.
#[test]
fn hashes_what_it_gathers_only_when_the_next_token_may_not_fit_its_buffer() {
  let a = |length: usize| "a".repeat(length);
  let (forty, sixty_two, sixty_three, sixty_four, fifty_three, fifty_four) = (a(40), a(62), a(63), a(64), a(53), a(54));
  let cases = [
    ("a text that fills 42 bytes", vec![Token::Text(&forty)], 1),
    ("a text that fills the buffer", vec![Token::Text(&sixty_two)], 1),
    ("a text one byte past the buffer", vec![Token::Text(&sixty_three)], 2),
    ("a text as long as the buffer", vec![Token::Text(&sixty_four)], 2),
    (
      "a number with 9 bytes of room left",
      vec![Token::Text(&fifty_three), Token::Unsigned(1)],
      1,
    ),
    (
      "a number with 8 bytes of room left",
      vec![Token::Text(&fifty_four), Token::Unsigned(1)],
      2,
    ),
  ];
  for (name, tokens, writes) in cases {
    assert_eq!(hasher_writes(&tokens), writes, "{name}");
  }
}
