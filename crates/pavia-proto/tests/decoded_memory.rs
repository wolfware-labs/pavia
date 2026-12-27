//! What the decoders hold as a value is decoded, measured with a counting global allocator, so a
//! test binary of its own: the peak and the bytes kept against what the decoded-size budget
//! charges, for the `json` and the `cbor` codec, and that a refused metadata name allocates nothing.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use pavia_proto::data::{Codec, DataLimits, DecodeError, Value, decode};
use pavia_proto::frame::{InvalidMetaName, MetaName};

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

fn peak_growth_since(start: isize) -> isize {
  PEAK.get() - start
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

const REFUSED_META_NAMES: [&str; 6] = ["", "Trace", "a_b", "é", "Pavia-Idempotency-Key", "traceparent_"];

#[test]
fn refuses_a_metadata_name_without_allocating() {
  for name in REFUSED_META_NAMES {
    restart_peak();
    let start = HELD.get();
    let parsed = name.parse::<MetaName>();
    let grown = peak_growth_since(start);
    assert_eq!(parsed, Err(InvalidMetaName), "{name:?} through parse");
    assert_eq!(grown, 0, "{name:?} through parse allocated");
    restart_peak();
    let start = HELD.get();
    let converted = MetaName::try_from(name);
    let grown = peak_growth_since(start);
    assert_eq!(converted, Err(InvalidMetaName), "{name:?} through try_from");
    assert_eq!(grown, 0, "{name:?} through try_from allocated");
  }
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

const LARGE: usize = 100_000;

fn cbor_large_text() -> Vec<u8> {
  let mut text = vec![0x7a];
  text.extend(u32::try_from(LARGE).unwrap().to_be_bytes());
  text.extend(vec![b'x'; LARGE]);
  text
}

fn least_budget(data: &[u8], codec: Codec) -> usize {
  let (mut refused, mut accepted) = (0, 4 * LARGE);
  while accepted - refused > 1 {
    let middle = usize::midpoint(refused, accepted);
    let limits = DataLimits {
      max_decoded: middle,
      ..DataLimits::default()
    };
    match decode(data, codec, &limits) {
      Ok(_) => accepted = middle,
      Err(DecodeError::OverBudget) => refused = middle,
      Err(error) => panic!("{error:?} at {middle}"),
    }
  }
  accepted
}

#[test]
fn holds_no_more_than_the_charge_when_a_full_container_cannot_grow_for_a_large_element() {
  let text = "x".repeat(LARGE);
  let mut cbor_array = vec![0x9f, 0x00, 0x00, 0x00, 0x00];
  cbor_array.extend(cbor_large_text());
  cbor_array.push(0xff);
  let mut cbor_map = vec![
    0xbf, 0x61, b'a', 0x00, 0x61, b'b', 0x00, 0x61, b'c', 0x00, 0x61, b'd', 0x00, 0x61, b'e',
  ];
  cbor_map.extend(cbor_large_text());
  cbor_map.push(0xff);
  let cases = [
    (
      "json array",
      format!("[0,0,0,0,\"{text}\"]").into_bytes(),
      Codec::Json,
      true,
      2 * 4 * 32,
    ),
    (
      "json object",
      format!("{{\"a\":0,\"b\":0,\"c\":0,\"d\":0,\"e\":\"{text}\"}}").into_bytes(),
      Codec::Json,
      true,
      2 * 4 * 64,
    ),
    ("cbor array", cbor_array, Codec::Cbor, false, 2 * 4 * 32),
    ("cbor map", cbor_map, Codec::Cbor, false, 2 * 4 * (64 + 8)),
  ];
  for (name, data, codec, read_first, growth) in cases {
    let least = least_budget(&data, codec);
    let max_decoded = least - 1;
    let (refused, reached) = refused_peak(&data, codec, max_decoded);
    println!("{name} refused at max_decoded {max_decoded} with peak {reached}");
    assert_eq!(refused, Err(DecodeError::OverBudget), "{name}");
    assert_eq!(
      reached >= LARGE,
      read_first,
      "{name}: peak {reached}, the element read before the growth"
    );
    assert!(
      reached <= max_decoded,
      "{name}: peak {reached} past max_decoded {max_decoded}"
    );
    let below_growth = least - growth;
    let (refused, reached) = refused_peak(&data, codec, below_growth);
    println!("{name} refused at max_decoded {below_growth}, below the growth step, with peak {reached}");
    assert_eq!(refused, Err(DecodeError::OverBudget), "{name} below the growth step");
    assert!(
      reached <= below_growth,
      "{name}: peak {reached} past max_decoded {below_growth} below the growth step"
    );
  }
}

fn refused_peak(data: &[u8], codec: Codec, max_decoded: usize) -> (Result<Value, DecodeError>, usize) {
  let limits = DataLimits {
    max_decoded,
    ..DataLimits::default()
  };
  let before = held();
  restart_peak();
  let refused = decode(data, codec, &limits);
  (refused, peak() - before)
}

#[test]
fn holds_an_escaped_json_string_within_max_decoded_at_the_least_budget() {
  for escapes in [3_500, 100_000, 500_000] {
    let data = format!("\"{}\"", "\\n".repeat(escapes)).into_bytes();
    let max_decoded = 32 + escapes;
    let limits = DataLimits {
      max_decoded,
      ..DataLimits::default()
    };
    let before = held();
    restart_peak();
    let value = decode(&data, Codec::Json, &limits);
    let reached = peak() - before;
    println!("{escapes} escapes decoded at max_decoded {max_decoded} with peak {reached}");
    assert_eq!(value, Ok(Value::Text("\n".repeat(escapes))), "{escapes} escapes");
    assert!(
      reached <= max_decoded,
      "{escapes} escapes: peak {reached} past max_decoded {max_decoded}"
    );
  }
}

#[test]
fn holds_no_more_than_the_charge_below_the_growth_step_of_a_large_array() {
  let items = 1025;
  let growth = 2 * 1024 * 32;
  for (name, data, codec) in [
    ("json", json_zeros(items), Codec::Json),
    ("cbor", cbor_indefinite_zeros(items), Codec::Cbor),
  ] {
    let least = least_budget(&data, codec);
    for max_decoded in [least - 1, least - growth / 2, least - growth] {
      let (refused, reached) = refused_peak(&data, codec, max_decoded);
      println!("{name} array of {items} refused at max_decoded {max_decoded} with peak {reached}");
      assert_eq!(refused, Err(DecodeError::OverBudget), "{name} at {max_decoded}");
      assert!(
        reached <= max_decoded,
        "{name}: peak {reached} past max_decoded {max_decoded}"
      );
    }
  }
}
