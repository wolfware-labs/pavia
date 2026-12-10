//! What a `HashSet<String>` holds as keys go in, measured with a counting global allocator, so a
//! test binary of its own. The set is std's, which is hashbrown 0.17.1 in the library lock of the
//! toolchain that builds this crate; the json decoder kept one per object to find a repeated key.
//! The same binary measures what the decoder holds now, against what it charges.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::HashSet;

use pavia_proto::data::{Codec, DataLimits, DecodeError, decode};

struct Counting;

thread_local! {
  static HELD: Cell<isize> = const { Cell::new(0) };
  static PEAK: Cell<isize> = const { Cell::new(0) };
}

fn held() -> usize {
  HELD.get().max(0).unsigned_abs()
}

fn restart_peak() {
  PEAK.set(HELD.get());
}

fn peak() -> usize {
  PEAK.get().max(0).unsigned_abs()
}

fn grow(bytes: isize) {
  let now = HELD.get() + bytes;
  HELD.set(now);
  PEAK.set(PEAK.get().max(now));
}

unsafe impl GlobalAlloc for Counting {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    grow(layout.size().cast_signed());
    unsafe { System.alloc(layout) }
  }

  unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
    HELD.set(HELD.get() - layout.size().cast_signed());
    unsafe { System.dealloc(pointer, layout) }
  }

  unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    grow(size.cast_signed());
    HELD.set(HELD.get() - layout.size().cast_signed());
    unsafe { System.realloc(pointer, layout, size) }
  }
}

#[global_allocator]
static ALLOC: Counting = Counting;

const JUST_PAST_GROWTH: [usize; 8] = [1, 4, 8, 15, 29, 57, 1000, 60000];
const SIZES: [usize; 13] = [1, 3, 4, 7, 8, 14, 15, 28, 29, 56, 57, 1000, 60000];
const KEY_LEN: usize = 8;
const CHARGED_PER_KEY: usize = KEY_LEN + 32;

fn keys(count: usize) -> Vec<String> {
  (0..count).map(|index| format!("{index:08}")).collect()
}

#[test]
fn holds_a_key_set_beyond_the_bytes_a_key_and_a_slot_cover() {
  let mut worst = 0_usize;
  for count in SIZES {
    let mut strings = keys(count);
    let before = held();
    restart_peak();
    let mut set = HashSet::new();
    for key in strings.drain(..) {
      set.insert(key);
    }
    let table = held() - before;
    let transient = peak() - before;
    println!(
      "keys {count:>6} capacity {:>6} table {table:>9} per_key {:>7.2} transient_peak {transient:>9}",
      set.capacity(),
      table as f64 / count as f64
    );
    assert!(table >= count * 25, "{count} keys: {table}");
    if JUST_PAST_GROWTH.contains(&count) {
      assert!(table > count * (CHARGED_PER_KEY - KEY_LEN), "{count} keys: {table}");
    }
    worst = worst.max(table.div_ceil(count));
  }
  assert!(worst >= 116, "{worst}");
}

#[test]
fn holds_a_decoded_json_object_within_what_it_charges() {
  for count in [1_usize, 4, 5, 16, 17, 32, 33, 1000, 1025, 5000] {
    let data = format!(
      "{{{}}}",
      (0..count).map(|key| format!("\"{key:08}\":0")).collect::<Vec<_>>().join(",")
    );
    let slots = if count == 0 { 0 } else { count.next_power_of_two().max(4) };
    let records = if count > 16 { count * 32 } else { 0 };
    let charge = 32 + slots * 64 + count * KEY_LEN + records;
    let limits = |max_decoded| DataLimits {
      max_decoded,
      ..DataLimits::default()
    };
    let before = held();
    restart_peak();
    let value = decode(data.as_bytes(), Codec::Json, &limits(charge)).unwrap();
    let reached = peak() - before;
    let kept = held() - before;
    println!("keys {count:>6} charged {charge:>9} peak {reached:>9} held {kept:>9}");
    assert!(kept <= charge, "{count} keys: held {kept} past the charge {charge}");
    drop(value);
    assert_eq!(
      decode(data.as_bytes(), Codec::Json, &limits(charge - 1)),
      Err(DecodeError::OverBudget)
    );
  }
}
