use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};

use pavia_codec::{Problem, from_value};
use pavia_contract::{Contract, ContractValue, ValueError};
use pavia_proto::data::{DataLimits, Value};

thread_local! {
  static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
  static ALLOCATED: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    ALLOCATIONS.set(ALLOCATIONS.get().saturating_add(1));
    ALLOCATED.set(ALLOCATED.get().saturating_add(layout.size()));
    unsafe { System.alloc(layout) }
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    unsafe { System.dealloc(ptr, layout) }
  }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[derive(Contract)]
struct Wide {
  f0: u64,
  f1: u64,
  f2: u64,
  f3: u64,
  f4: u64,
  f5: u64,
  f6: u64,
  f7: u64,
  f8: u64,
  f9: u64,
  f10: u64,
  f11: u64,
  f12: u64,
  f13: u64,
  f14: u64,
  f15: u64,
}

fn check_storage<T: ContractValue>() {
  let fields = (0..16).map(|i| (Value::Text(format!("f{i}")), Value::Unsigned(i))).collect();
  let entry = Value::Map(vec![(Value::Text("key".into()), Value::Map(fields))]);
  let input = Value::Array(vec![entry; 128]);
  let limits = |max_decoded| DataLimits {
    max_decoded,
    ..DataLimits::default()
  };
  let copy = input.clone();
  ALLOCATED.set(0);
  let values = from_value::<Vec<T>>(copy, limits(usize::MAX)).unwrap();
  let allocated = ALLOCATED.get();
  assert_eq!(values.len(), 128);
  assert!(allocated > 128 * size_of::<T>());
  let Err(error) = from_value::<Vec<T>>(input, limits(allocated - 1)) else {
    panic!("accepted a budget below the {allocated} bytes allocated");
  };
  assert_eq!(error.problem(), &Problem::Value(ValueError::OverBudget));
}

#[test]
fn charges_tree_nodes_for_one_entry_maps() {
  check_storage::<BTreeMap<String, Wide>>();
}

#[test]
fn charges_hash_buckets_for_one_entry_maps() {
  check_storage::<HashMap<String, Wide>>();
}

#[test]
fn reads_a_hash_map_with_one_allocation() {
  let input = Value::Map((0..1_000).map(|i| (Value::Text(i.to_string()), Value::Unsigned(i))).collect());
  let limits = DataLimits::default();
  ALLOCATIONS.set(0);
  let values = from_value::<HashMap<String, u64>>(input, limits).unwrap();
  assert_eq!(ALLOCATIONS.get(), 1);
  assert_eq!(values.len(), 1_000);
}

#[test]
fn reads_a_record_with_extra_keys_without_allocating() {
  let mut fields: Vec<_> = (0..16).map(|i| (Value::Text(format!("f{i}")), Value::Unsigned(i))).collect();
  fields.push((Value::Text("extra".into()), Value::Unsigned(16)));
  fields.reverse();
  let input = Value::Map(fields);
  let limits = DataLimits::default();
  ALLOCATED.set(0);
  let value = from_value::<Wide>(input, limits).unwrap();
  let allocated = ALLOCATED.get();
  assert_eq!(allocated, 0);
  assert_eq!((value.f0, value.f15), (0, 15));
}
