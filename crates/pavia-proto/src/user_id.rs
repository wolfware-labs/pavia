//! The authenticated user ID carried by WELCOME and used for user targeting (§7.2, §13.3).
//!
//! A user ID contains 1 to 255 UTF-8 bytes, inclusive. IDs retain their original bytes and compare
//! byte for byte, including case. Anonymous sessions have no user ID.

use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use thiserror::Error;

/// The longest UTF-8 user ID allowed by §13.3, in bytes.
pub const MAX_USER_ID_BYTES: usize = 255;

/// The validated ID of an authenticated user (§13.3).
///
/// ```
/// use pavia_proto::user_id::{InvalidUserId, MAX_USER_ID_BYTES, UserId};
///
/// assert_eq!(UserId::parse("ana")?.as_str(), "ana");
/// assert!(UserId::parse("").is_err());
/// assert!(UserId::parse(&"x".repeat(MAX_USER_ID_BYTES + 1)).is_err());
/// # Ok::<(), InvalidUserId>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UserId(Arc<str>);

impl UserId {
  /// Checks the byte length and retains the ID exactly as written.
  ///
  /// # Errors
  ///
  /// Returns [`InvalidUserId`] if `text` is empty or exceeds [`MAX_USER_ID_BYTES`].
  pub fn parse(text: &str) -> Result<Self, InvalidUserId> {
    if text.is_empty() || text.len() > MAX_USER_ID_BYTES {
      Err(InvalidUserId)
    } else {
      Ok(Self(text.into()))
    }
  }

  /// The user ID as supplied by the authenticator.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }
}

impl FromStr for UserId {
  type Err = InvalidUserId;

  fn from_str(text: &str) -> Result<Self, Self::Err> {
    Self::parse(text)
  }
}

impl Borrow<str> for UserId {
  fn borrow(&self) -> &str {
    self.as_str()
  }
}

impl fmt::Display for UserId {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str(self.as_str())
  }
}

/// A user ID outside the byte-length bounds of §13.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("user ID must be 1 to {MAX_USER_ID_BYTES} bytes")]
pub struct InvalidUserId;

#[cfg(test)]
mod tests;
