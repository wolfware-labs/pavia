//! What the decoders hold as a value is decoded, measured with a counting global allocator, so a
//! test binary of its own: the peak and the bytes kept against what the decoded-size budget
//! charges, for the `json` and the `cbor` codec.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use pavia_proto::data::{Codec, DataLimits, DecodeError, Value, decode};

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

const KEY_LEN: usize = 8;

#[test]
fn holds_a_decoded_json_object_within_what_it_charges() {
  for count in [1_usize, 4, 5, 16, 17, 32, 33, 1000, 1025, 5000] {
    let data = format!(
      "{{{}}}",
      (0..count).map(|key| format!("\"{key:08}\":0")).collect::<Vec<_>>().join(",")
    );
    let slots = if count == 0 { 0 } else { count.next_power_of_two().max(4) };
    let records = if count > 16 { count * 32 } else { 0 };
    let settled = 32 + slots * 64 + count * KEY_LEN + records;
    let growing = 32 + (slots + slots / 2) * 64 + (slots / 2 + 1) * KEY_LEN;
    let charge = if slots > 4 { settled.max(growing) } else { settled };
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
    assert!(kept <= settled, "{count} keys: held {kept} past the charge {settled}");
    assert!(reached <= charge, "{count} keys: peak {reached} past the charge {charge}");
    drop(value);
    assert_eq!(
      decode(data.as_bytes(), Codec::Json, &limits(charge - 1)),
      Err(DecodeError::OverBudget)
    );
  }
}

fn cbor_indefinite_zeros(count: usize) -> Vec<u8> {
  let mut data = vec![0x9f];
  data.extend(vec![0x00; count]);
  data.push(0xff);
  data
}

fn json_zeros(count: usize) -> Vec<u8> {
  format!("[{}]", vec!["0"; count].join(",")).into_bytes()
}

fn json_object(count: usize) -> Vec<u8> {
  format!(
    "{{{}}}",
    (0..count).map(|key| format!("\"k{key:03}\":0")).collect::<Vec<_>>().join(",")
  )
  .into_bytes()
}

fn peak_decoding(data: &[u8], codec: Codec, charge: usize) -> usize {
  let limits = |max_decoded| DataLimits {
    max_decoded,
    ..DataLimits::default()
  };
  let before = held();
  restart_peak();
  let value = decode(data, codec, &limits(charge)).unwrap();
  let reached = peak() - before;
  drop(value);
  reached
}

fn refused_below(data: &[u8], codec: Codec, charge: usize) {
  let limits = DataLimits {
    max_decoded: charge - 1,
    ..DataLimits::default()
  };
  assert_eq!(decode(data, codec, &limits), Err(DecodeError::OverBudget));
}

#[test]
fn refuses_an_escaped_json_string_past_the_budget_before_it_copies_the_text() {
  let escapes = 3500;
  let data = format!("\"{}\"", "\\n".repeat(escapes)).into_bytes();
  let charge = 32 + escapes;
  let limits = DataLimits {
    max_decoded: charge - 1,
    ..DataLimits::default()
  };
  let before = held();
  restart_peak();
  let refused = decode(&data, Codec::Json, &limits);
  let reached = peak() - before;
  println!("escaped string of {} bytes refused at peak {reached}", data.len());
  assert_eq!(refused, Err(DecodeError::OverBudget));
  assert!(
    reached < 2 * escapes,
    "peak {reached} reaches {}: the unescaped text and a copy of it held at once",
    2 * escapes
  );
  assert_eq!(
    decode(
      &data,
      Codec::Json,
      &DataLimits {
        max_decoded: charge,
        ..limits
      }
    ),
    Ok(Value::Text("\n".repeat(escapes)))
  );
}

#[test]
fn peaks_within_the_charge_while_a_container_reallocates() {
  let count = (1_usize << 17) + 1;
  let slots = count.next_power_of_two();
  let array_charge = 32 * (1 + slots + slots / 2);
  let object_charge = 32 + 64 * (8 + 4) + 5 * 4;
  let cases = [
    ("cbor array", cbor_indefinite_zeros(count), Codec::Cbor, array_charge),
    ("json array", json_zeros(count), Codec::Json, array_charge),
    ("json object", json_object(5), Codec::Json, object_charge),
  ];
  for (name, data, codec, charge) in cases {
    let reached = peak_decoding(&data, codec, charge);
    println!("{name} charged {charge} peak {reached}");
    assert!(reached <= charge, "{name}: peak {reached} past the charge {charge}");
    refused_below(&data, codec, charge);
  }
}
