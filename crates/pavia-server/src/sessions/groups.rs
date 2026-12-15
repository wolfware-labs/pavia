use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use thiserror::Error;

/// A case-sensitive name for a group of sessions (§13.2).
///
/// ```
/// use pavia_server::sessions::GroupName;
///
/// assert_eq!(GroupName::parse("room:42")?.as_str(), "room:42");
/// assert!(GroupName::parse("room 42").is_err());
/// # Ok::<(), pavia_server::sessions::InvalidGroupName>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GroupName(Arc<str>);

impl GroupName {
  /// Checks the name against the group name rule of §13.2.
  ///
  /// # Errors
  ///
  /// Returns [`InvalidGroupName`] if the length or a character falls outside the routing name grammar.
  pub fn parse(name: &str) -> Result<Self, InvalidGroupName> {
    if pavia_contract::name::is_valid_routing_name(name) {
      Ok(Self(name.into()))
    } else {
      Err(InvalidGroupName)
    }
  }

  /// The name as written.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }
}

impl FromStr for GroupName {
  type Err = InvalidGroupName;

  fn from_str(name: &str) -> Result<Self, Self::Err> {
    Self::parse(name)
  }
}

impl Borrow<str> for GroupName {
  fn borrow(&self) -> &str {
    self.as_str()
  }
}

impl fmt::Display for GroupName {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str(self.as_str())
  }
}

/// A name outside the group name grammar of §13.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("group name must be 1 to 255 bytes from [A-Za-z0-9:_-./@]")]
pub struct InvalidGroupName;

/// A new membership would exceed the per-session group limit (§13.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("session group limit of {limit} reached")]
pub struct TooManyGroups {
  /// The registry's configured maximum number of distinct groups per session.
  pub limit: usize,
}

#[cfg(test)]
mod tests;
