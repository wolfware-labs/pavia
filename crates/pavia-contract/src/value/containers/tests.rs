use std::collections::HashMap;

use super::{hash_slots, tree_bytes};
use crate::ValueError;

#[test]
fn hash_slots_cover_reserved_buckets() {
  let boundaries = (0..=20).flat_map(|power| {
    let n = 1usize << power;
    [n - 1, n, n + 1]
  });
  for count in (0..=4096).chain(boundaries) {
    let mut map = HashMap::<String, u8>::default();
    map.try_reserve(count).unwrap();
    let buckets = match map.capacity() {
      0 => 0,
      n @ 1..=7 => n + 1,
      n => (n * 8 / 7).next_power_of_two(),
    };
    let slots = hash_slots(count).unwrap();
    assert!(
      slots >= buckets,
      "{count} entries charged {slots} slots for {buckets} buckets"
    );
  }
}

#[test]
fn tree_storage_includes_each_internal_level_and_its_child_pointers() {
  let largest_slot = usize::MAX / 11;
  assert_eq!(tree_bytes(1, largest_slot), Ok(11 * largest_slot));
  assert_eq!(tree_bytes(1, largest_slot + 1), Err(ValueError::OverBudget));

  let slot = 152;
  let leaf = 11 * slot;
  let branch = leaf + 12 * size_of::<usize>();
  for (count, bytes) in [
    (0, 0),
    (1, leaf),
    (5, leaf),
    (6, 2 * leaf + branch),
    (30, 6 * leaf + branch),
    (31, 7 * leaf + 3 * branch),
  ] {
    assert_eq!(tree_bytes(count, slot), Ok(bytes), "{count} entries");
  }
}

#[test]
fn unrepresentable_map_sizes_exceed_the_budget() {
  assert_eq!(hash_slots(usize::MAX), Err(ValueError::OverBudget));
  assert_eq!(tree_bytes(usize::MAX, 152), Err(ValueError::OverBudget));
  assert_eq!(tree_bytes(1, usize::MAX), Err(ValueError::OverBudget));
}
