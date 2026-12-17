//! The sessions selected by one target (§13.1).

use std::collections::HashSet;

use pavia_proto::session_id::SessionId;

use super::{GroupName, UserId};

/// A set of notification recipients, resolved against the live registry at send time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
  /// The sessions or memberships to include.
  pub(super) selection: Selection,
  /// The sessions to remove from the combined membership.
  except: HashSet<SessionId>,
}

/// The selection to resolve before removing excluded sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Selection {
  /// Every live session.
  All,
  /// One session, checked in its own codec.
  Session(SessionId),
  /// A set of sessions, checked in every offered codec.
  Sessions(HashSet<SessionId>),
  /// The union of the members of these groups.
  Groups(HashSet<GroupName>),
  /// The union of the authenticated sessions of these users.
  Users(HashSet<UserId>),
}

impl Target {
  /// The session whose codec determines admission for a single-session send.
  #[must_use]
  pub(crate) fn single_session(&self) -> Option<&SessionId> {
    match &self.selection {
      Selection::Session(id) => Some(id),
      _ => None,
    }
  }

  pub(crate) fn excludes(&self, id: &SessionId) -> bool {
    self.except.contains(id)
  }

  /// Selects every live session.
  #[must_use]
  pub fn all() -> Self {
    Self {
      selection: Selection::All,
      except: HashSet::new(),
    }
  }

  /// Selects one session. An unknown or ended session receives nothing.
  /// Session IDs are public and grant no authority. Authorize the caller before using a client-supplied ID.
  #[must_use]
  pub fn session(id: SessionId) -> Self {
    Self {
      selection: Selection::Session(id),
      except: HashSet::new(),
    }
  }

  /// Selects each distinct live session in `ids`.
  /// Session IDs are public and grant no authority. Authorize the caller before using a client-supplied ID.
  #[must_use]
  pub fn sessions(ids: impl IntoIterator<Item = SessionId>) -> Self {
    Self {
      selection: Selection::Sessions(ids.into_iter().collect()),
      except: HashSet::new(),
    }
  }

  /// Selects every live member of one group.
  #[must_use]
  pub fn group(name: GroupName) -> Self {
    Self::groups([name])
  }

  /// Selects each live session in any of the groups once.
  #[must_use]
  pub fn groups(names: impl IntoIterator<Item = GroupName>) -> Self {
    Self {
      selection: Selection::Groups(names.into_iter().collect()),
      except: HashSet::new(),
    }
  }

  /// Selects the live sessions of one authenticated user (§13.3). An unknown user selects none.
  #[must_use]
  pub fn user(id: UserId) -> Self {
    Self::users([id])
  }

  /// Selects each live session belonging to any of the users once. Anonymous sessions are skipped.
  /// [`Self::except`] can exclude individual sessions of a selected user.
  #[must_use]
  pub fn users(ids: impl IntoIterator<Item = UserId>) -> Self {
    Self {
      selection: Selection::Users(ids.into_iter().collect()),
      except: HashSet::new(),
    }
  }

  /// Excludes these sessions as well as any previously excluded.
  #[must_use]
  pub fn except(mut self, ids: impl IntoIterator<Item = SessionId>) -> Self {
    self.except.extend(ids);
    self
  }
}

#[cfg(test)]
mod tests;
