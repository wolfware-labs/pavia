use std::borrow::Borrow;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use pavia_proto::session_id::SessionId;

/// Whether a membership change starts or ends local interest in the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Edge {
  First,
  Last,
  Neither,
}

/// The sessions under each key. A key exists only while it has members.
#[derive(Debug)]
pub(super) struct Members<K> {
  /// Nonempty membership sets indexed by their shared key.
  by_key: HashMap<K, HashSet<SessionId>>,
}

impl<K> Default for Members<K> {
  fn default() -> Self {
    Self { by_key: HashMap::new() }
  }
}

impl<K: Eq + Hash> Members<K> {
  /// Reports the first member only on the transition from an empty set.
  pub(super) fn insert(&mut self, key: K, id: SessionId) -> Edge {
    let members = self.by_key.entry(key).or_default();
    if members.insert(id) && members.len() == 1 {
      Edge::First
    } else {
      Edge::Neither
    }
  }

  /// Removes a session and drops the key if its last member left.
  pub(super) fn remove(&mut self, key: K, id: &SessionId) -> Edge {
    let Entry::Occupied(mut entry) = self.by_key.entry(key) else {
      return Edge::Neither;
    };
    entry.get_mut().remove(id);
    if entry.get().is_empty() {
      entry.remove();
      Edge::Last
    } else {
      Edge::Neither
    }
  }

  /// The sessions under a key, looked up by its borrowed form.
  pub(super) fn get<Q: Eq + Hash + ?Sized>(&self, key: &Q) -> Option<&HashSet<SessionId>>
  where
    K: Borrow<Q>,
  {
    self.by_key.get(key)
  }

  /// The number of nonempty keys.
  #[cfg(test)]
  pub(super) fn len(&self) -> usize {
    self.by_key.len()
  }
}

#[cfg(test)]
mod tests;
