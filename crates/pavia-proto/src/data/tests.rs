use pavia_vectors::hex;
use proptest::prelude::*;

use super::budget::{ENTRY_COST, KEY_RECORD, VALUE_COST};
use super::{Codec, DEPTH_CEILING, DataLimits, DecodeError, EncodeError, Value, check, encode};
use crate::error::{DataSection, ErrorStatus, Outcome, ProtocolError};
use crate::registry::StatusCode;
use crate::wire::header::key_encodings::{Rules, key_pair};
use crate::wire::header::{ABSORBED, COLLIDING, EXACT_CHECKS, KEYS_BUILT, Out, PAIRWISE_KEYS, Sink};

const MAX_DEPTH: usize = 16;

fn decode(data: &[u8], codec: Codec) -> Result<Value, DecodeError> {
  super::decode(data, codec, &DataLimits::default())
}

fn text(value: impl Into<String>) -> Value {
  Value::Text(value.into())
}

fn encoded(value: &Value, codec: Codec) -> Vec<u8> {
  let mut out = Vec::new();
  encode(value, codec, &mut out).unwrap();
  out
}

fn assert_cbor(value: &Value, expected: &str) {
  assert_eq!(encoded(value, Codec::Cbor), hex(expected), "{value:?}");
  assert_eq!(decode(&hex(expected), Codec::Cbor).as_ref(), Ok(value), "{expected}");
}

fn assert_json(value: &Value, expected: &str) {
  assert_eq!(String::from_utf8(encoded(value, Codec::Json)).unwrap(), expected, "{value:?}");
  assert_eq!(decode(expected.as_bytes(), Codec::Json).as_ref(), Ok(value), "{expected}");
}

#[test]
fn round_trips_the_call_arguments_of_appendix_a() {
  let arguments = Value::Array(vec![text("general"), text("hello")]);
  assert_cbor(&arguments, "82 67 67 65 6e 65 72 61 6c 65 68 65 6c 6c 6f");
  assert_json(&arguments, r#"["general","hello"]"#);
}

#[test]
fn matches_the_primitive_vectors_in_both_codecs() {
  let cases = [
    (Value::Null, "f6", "null"),
    (Value::Bool(true), "f5", "true"),
    (Value::Bool(false), "f4", "false"),
    (Value::Unsigned(0), "00", "0"),
    (Value::Negative(0), "20", "-1"),
    (Value::Unsigned(255), "18 ff", "255"),
    (Value::Float(1.5), "f9 3e 00", "1.5"),
    (text("text"), "64 74 65 78 74", r#""text""#),
    (
      Value::Array(vec![Value::Unsigned(1), Value::Unsigned(2)]),
      "82 01 02",
      "[1,2]",
    ),
    (Value::Map(vec![(text("a"), Value::Unsigned(1))]), "a1 61 61 01", r#"{"a":1}"#),
  ];
  for (value, cbor, json) in cases {
    assert_cbor(&value, cbor);
    assert_json(&value, json);
  }
  assert_cbor(&Value::Bytes(vec![1, 2]), "42 01 02");
}

#[test]
fn writes_the_shortest_cbor_forms() {
  assert_cbor(&Value::Float(1.5), "f9 3e 00");
  assert_cbor(&Value::Float(100_000.0), "fa 47 c3 50 00");
  assert_cbor(&Value::Float(1.1), "fb 3f f1 99 99 99 99 99 9a");
  assert_cbor(&Value::Unsigned(24), "18 18");
  assert_cbor(&Value::Unsigned(23), "17");
  let long = "a".repeat(24);
  let mut expected = vec![0x78, 0x18];
  expected.extend(long.as_bytes());
  assert_eq!(encoded(&text(long), Codec::Cbor), expected);
}

#[test]
fn writes_numbers_and_strings_as_rfc_8785_does() {
  let cases = [
    (Value::Float(1e21), "1e+21"),
    (Value::Float(-0.0), "0"),
    (Value::Float(0.000_001), "0.000001"),
    (text("\u{1f}"), r#""\u001f""#),
    (text("/é"), "\"/é\""),
    (text("\"\\\u{08}\u{0c}\n\r\t"), r#""\"\\\b\f\n\r\t""#),
    (Value::Negative(u64::MAX), "-18446744073709551616"),
  ];
  for (value, expected) in cases {
    assert_eq!(
      String::from_utf8(encoded(&value, Codec::Json)).unwrap(),
      expected,
      "{value:?}"
    );
  }
}

#[test]
fn keeps_map_entries_in_value_order() {
  let map = Value::Map(vec![(text("b"), Value::Unsigned(1)), (text("a"), Value::Unsigned(2))]);
  assert_cbor(&map, "a2 61 62 01 61 61 02");
  assert_json(&map, r#"{"b":1,"a":2}"#);
}

#[test]
fn rejects_invalid_json() {
  let cases: [(&[u8], DecodeError); 5] = [
    (b"[\"\xff\"]", DecodeError::InvalidUtf8),
    (b"[NaN]", DecodeError::Malformed),
    (b"[Infinity]", DecodeError::Malformed),
    (br#"{"a": 1, "a": 2}"#, DecodeError::DuplicateKey),
    (b"[1] [2]", DecodeError::TrailingBytes),
  ];
  for (input, expected) in cases {
    assert_eq!(
      decode(input, Codec::Json),
      Err(expected),
      "{}",
      String::from_utf8_lossy(input)
    );
  }
}

#[test]
fn reports_undecodable_call_arguments_as_invalid_argument() {
  assert!(decode(b"[NaN]", Codec::Json).is_err());
  assert_eq!(
    ProtocolError::UndecodableData(DataSection::CallArguments).outcome(),
    Outcome::PerCall {
      status: ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap(),
      nx: true
    }
  );
}

#[test]
fn reads_every_cbor_float_width() {
  for input in ["f9 3e 00", "fa 3f c0 00 00", "fb 3f f8 00 00 00 00 00 00"] {
    assert_eq!(decode(&hex(input), Codec::Cbor), Ok(Value::Float(1.5)), "{input}");
  }
}

#[test]
fn reads_any_valid_cbor_encoding() {
  let cases = [
    ("18 01", Value::Unsigned(1)),
    ("1b ff ff ff ff ff ff ff ff", Value::Unsigned(u64::MAX)),
    ("3b ff ff ff ff ff ff ff ff", Value::Negative(u64::MAX)),
    ("9f 01 02 ff", Value::Array(vec![Value::Unsigned(1), Value::Unsigned(2)])),
    ("bf 61 61 01 ff", Value::Map(vec![(text("a"), Value::Unsigned(1))])),
    ("7f 61 61 61 62 ff", text("ab")),
    ("5f 41 01 41 02 ff", Value::Bytes(vec![1, 2])),
    ("c1 1a 68 d0 a4 80", Value::Tag(1, Box::new(Value::Unsigned(1_758_504_064)))),
    ("f7", Value::Undefined),
    ("f8 20", Value::Simple(32)),
  ];
  for (input, expected) in cases {
    assert_eq!(decode(&hex(input), Codec::Cbor), Ok(expected), "{input}");
  }
}

#[test]
fn rejects_cbor_that_is_not_exactly_one_item() {
  let cases = [
    ("", DecodeError::Malformed),
    ("01 02", DecodeError::TrailingBytes),
    ("82 01", DecodeError::Malformed),
    ("ff", DecodeError::Malformed),
    ("9f 01", DecodeError::Malformed),
    ("f8 18", DecodeError::Malformed),
    ("f8 1f", DecodeError::Malformed),
    ("1c", DecodeError::Malformed),
    ("9b ff ff ff ff ff ff ff ff", DecodeError::Malformed),
    ("83 01 02", DecodeError::Malformed),
    ("a2 01 02 03", DecodeError::Malformed),
    ("62 ff fe", DecodeError::Malformed),
  ];
  for (input, expected) in cases {
    assert_eq!(decode(&hex(input), Codec::Cbor), Err(expected), "{input}");
  }
}

#[test]
fn rejects_a_cbor_map_with_a_key_twice_at_any_depth_and_in_any_encoding() {
  for input in [
    "a2 61 61 01 61 61 02",
    "81 a2 61 61 01 61 61 02",
    "bf 61 61 01 61 61 02 ff",
    "a2 61 61 01 78 01 61 02",
    "a2 7f 61 61 ff 01 61 61 02",
    "a2 01 01 18 01 02",
    "a2 20 01 38 00 02",
    "a2 42 01 02 01 5f 41 01 41 02 ff 02",
    "a2 81 01 01 9f 01 ff 02",
    "a2 f9 3c 00 01 fa 3f 80 00 00 02",
    "a2 c1 01 01 c1 18 01 02",
    "a2 f6 01 f6 02",
    "a1 61 6b a2 a1 61 61 01 01 a1 61 61 01 02",
    "a2 a2 61 61 01 61 61 02 f6 f6 f6",
  ] {
    assert_eq!(decode(&hex(input), Codec::Cbor), Err(DecodeError::DuplicateKey), "{input}");
  }
  for input in [
    "a2 01 01 f9 3c 00 02",
    "a2 61 61 01 41 61 02",
    "a2 60 01 40 02",
    "a2 01 01 21 02",
    "a2 f9 00 00 01 f9 80 00 02",
    "a2 80 01 a0 02",
    "a2 c1 01 01 c2 01 02",
  ] {
    assert!(decode(&hex(input), Codec::Cbor).is_ok(), "{input}");
  }
}

fn keys_of_every_kind(count: u64) -> Vec<Value> {
  (0..count)
    .map(|index| match index % 6 {
      0 => text(format!("k{index}")),
      1 => Value::Unsigned(index),
      2 => Value::Negative(index),
      3 => Value::Bytes(index.to_be_bytes().to_vec()),
      4 => Value::Array(vec![Value::Unsigned(index)]),
      _ => Value::Float(index as f64 + 0.5),
    })
    .collect()
}

#[test]
fn finds_a_key_twice_in_small_and_large_maps_wherever_it_repeats() {
  for count in [2, 16, 17, 40] {
    let keys = keys_of_every_kind(count);
    assert_eq!(check(&keyed_by(&keys), Codec::Cbor, 0), Ok(()), "{count} distinct keys");
    let distinct = encoded(&keyed_by(&keys), Codec::Cbor);
    assert!(decode(&distinct, Codec::Cbor).is_ok(), "{count} distinct keys");
    for (first, second) in [(0, count as usize - 1), (count as usize - 1, 0), (count as usize / 2, 1)] {
      if first == second {
        continue;
      }
      let mut repeated = keys.clone();
      repeated[second] = repeated[first].clone();
      assert_eq!(
        check(&keyed_by(&repeated), Codec::Cbor, 0),
        Err(EncodeError::DuplicateKey),
        "{count}: {first} at {second}"
      );
      assert_eq!(
        decode(&keys_written(&repeated), Codec::Cbor),
        Err(DecodeError::DuplicateKey),
        "{count}: {first} at {second}"
      );
    }
  }
}

fn residues(count: u64) -> Vec<Value> {
  (0..count).map(|index| Value::Unsigned(index % 24)).collect()
}

fn chained_key(levels: usize, inner: Value) -> Value {
  (0..levels).fold(inner, |key, _| Value::Map(vec![(key, Value::Null)]))
}

fn near_duplicate_keys(keys: u64, items: u64) -> Value {
  Value::Map(
    (0..keys)
      .map(|key| {
        let mut array = residues(items);
        array[items as usize - 1] = Value::Unsigned(key);
        (Value::Array(array), Value::Null)
      })
      .collect(),
  )
}

fn ladder_key(levels: u64, inner: Value, siblings: u64) -> Value {
  (0..levels).fold(inner, |key, level| {
    let mut entries = vec![(key, Value::Null)];
    entries.extend((0..siblings).map(|sibling| {
      (
        Value::Array(vec![Value::Unsigned(level), Value::Unsigned(sibling)]),
        Value::Null,
      )
    }));
    Value::Map(entries)
  })
}

fn tree_key(levels: u32, seed: u64) -> Value {
  if levels == 0 {
    return Value::Array(vec![Value::Unsigned(seed)]);
  }
  Value::Map(vec![
    (tree_key(levels - 1, seed * 2), Value::Null),
    (tree_key(levels - 1, seed * 2 + 1), Value::Null),
  ])
}

fn large_key_shapes() -> [(&'static str, Value); 6] {
  [
    ("chain", chained_key(15, Value::Array(residues(65_536)))),
    ("large", chained_key(1, Value::Array(residues(65_536)))),
    ("near_duplicates", near_duplicate_keys(16, 4096)),
    ("ladder", ladder_key(15, Value::Array(residues(4096)), 3)),
    ("tree", tree_key(10, 0)),
    (
      "tags",
      keyed_by(&[chained_key(2, tagged(3, Value::Array(residues(64)))), Value::Array(vec![])]),
    ),
  ]
}

fn items(value: &Value) -> usize {
  1 + match value {
    Value::Array(values) => values.iter().map(items).sum(),
    Value::Map(entries) => entries.iter().map(|(key, value)| items(key) + items(value)).sum(),
    Value::Tag(_, value) => items(value),
    _ => 0,
  }
}

/// The items the key hashers take for `value` written with definite lengths: every item of each
/// key that is not an integer, text or a byte string, in a map of two or more entries, counted
/// once however deep it sits. The key of a map of one entry is walked for the maps inside it.
fn items_in_key_position(value: &Value) -> usize {
  match value {
    Value::Array(values) => values.iter().map(items_in_key_position).sum(),
    Value::Map(entries) => entries
      .iter()
      .map(|(key, value)| {
        let in_key = match key {
          Value::Unsigned(_) | Value::Negative(_) | Value::Text(_) | Value::Bytes(_) => 0,
          key if entries.len() == 1 => items_in_key_position(key),
          key => items(key),
        };
        in_key + items_in_key_position(value)
      })
      .sum(),
    Value::Tag(_, value) => items_in_key_position(value),
    _ => 0,
  }
}

/// The result of `run`, how many items the key hashers took in it, and how many pairs of keys it
/// compared by their encoded bytes.
fn counted<T>(run: impl FnOnce() -> T) -> (T, usize, usize) {
  ABSORBED.set(0);
  EXACT_CHECKS.set(0);
  let result = run();
  (result, ABSORBED.get(), EXACT_CHECKS.get())
}

#[test]
fn hashes_each_item_in_key_position_once_and_encodes_no_distinct_key() {
  let mut counts = Vec::new();
  let mut expected = Vec::new();
  for (name, value) in large_key_shapes() {
    let bytes = encoded(&value, Codec::Cbor);
    let (checked, check_absorbed, check_exact) = counted(|| check(&value, Codec::Cbor, 0));
    assert_eq!(checked, Ok(()), "{name}");
    let (decoded, decode_absorbed, decode_exact) = counted(|| decode(&bytes, Codec::Cbor));
    assert_eq!(decoded.as_ref(), Ok(&value), "{name}");
    counts.push((name, check_absorbed, check_exact, decode_absorbed, decode_exact));
    let in_key = items_in_key_position(&value);
    expected.push((name, in_key, 0, in_key, 0));
  }
  assert_eq!(counts, expected);
}

#[test]
fn hashes_nothing_for_maps_of_plain_keys() {
  let orders = Value::Map(vec![
    (text("page"), Value::Unsigned(1)),
    (
      text("items"),
      Value::Array(
        (0..100_u64)
          .map(|index| {
            Value::Map(vec![
              (text("id"), Value::Unsigned(index)),
              (text("sku"), text(format!("SKU-{index:05}"))),
              (text("price"), Value::Float(index as f64 * 1.25)),
              (text("delta"), Value::Negative(index)),
              (text("paid"), Value::Bool(index % 2 == 0)),
              (text("note"), Value::Null),
            ])
          })
          .collect(),
      ),
    ),
  ]);
  let bytes = encoded(&orders, Codec::Cbor);
  assert_eq!(counted(|| check(&orders, Codec::Cbor, 0)), (Ok(()), 0, 0));
  assert_eq!(counted(|| decode(&bytes, Codec::Cbor)), (Ok(orders), 0, 0));
}

#[test]
fn hashes_no_key_of_a_definite_one_entry_map_outside_keys() {
  for (name, value) in large_key_shapes() {
    if name != "chain" && name != "large" {
      continue;
    }
    let bytes = encoded(&value, Codec::Cbor);
    assert_eq!(counted(|| check(&value, Codec::Cbor, 0)), (Ok(()), 0, 0), "{name}");
    assert_eq!(counted(|| decode(&bytes, Codec::Cbor)), (Ok(value), 0, 0), "{name}");
  }
  let key = Value::Array(residues(8));
  let mut indefinite = vec![0xbf];
  indefinite.extend(encoded(&key, Codec::Cbor));
  indefinite.extend([0xf6, 0xff]);
  let lone = Value::Map(vec![(key.clone(), Value::Null)]);
  assert_eq!(
    counted(|| decode(&indefinite, Codec::Cbor)),
    (Ok(lone.clone()), items(&key), 0),
    "indefinite"
  );
  let pair = Value::Map(vec![(lone.clone(), Value::Null), (Value::Array(vec![]), Value::Null)]);
  let in_key = items(&lone) + 1;
  let bytes = encoded(&pair, Codec::Cbor);
  assert_eq!(counted(|| check(&pair, Codec::Cbor, 0)), (Ok(()), in_key, 0), "a key");
  assert_eq!(counted(|| decode(&bytes, Codec::Cbor)), (Ok(pair), in_key, 0), "a key");
}

#[test]
fn refuses_a_reserved_simple_value_or_a_level_too_deep_in_the_key_of_a_one_entry_map() {
  let lone = |key: Value| Value::Map(vec![(key, Value::Null)]);
  let reserved = lone(Value::Array(vec![Value::Unsigned(1), Value::Simple(24)]));
  let within = |value: &Value| {
    let mut out = Vec::new();
    let result = encode(value, Codec::Cbor, &mut out);
    (result, out.is_empty())
  };
  assert_eq!(
    [
      (check(&reserved, Codec::Cbor, 0), true),
      within(&reserved),
      within(&lone(arrays(MAX_DEPTH - 1, Value::Null))),
      within(&lone(arrays(MAX_DEPTH, Value::Null))),
    ],
    [
      (Err(EncodeError::ReservedSimpleValue), true),
      (Err(EncodeError::ReservedSimpleValue), true),
      (Ok(()), false),
      (Err(EncodeError::TooDeep), true),
    ]
  );
}

fn keyed_by(keys: &[Value]) -> Value {
  Value::Map(keys.iter().map(|key| (key.clone(), Value::Null)).collect())
}

/// The map of `keys`, each the bytes of an item, with the value null, as a `cbor` encoder that
/// checks nothing writes it.
fn map_written(keys: &[Vec<u8>]) -> Vec<u8> {
  let mut bytes = Vec::new();
  Out(&mut bytes).map(keys.len() as u64);
  for key in keys {
    bytes.extend(key);
    bytes.push(0xf6);
  }
  bytes
}

/// The map of `keys`, each with the value null, as a `cbor` encoder that checks nothing writes it.
fn keys_written(keys: &[Value]) -> Vec<u8> {
  map_written(&keys.iter().map(|key| encoded(key, Codec::Cbor)).collect::<Vec<_>>())
}

#[test]
fn decides_keys_of_one_digest_by_the_bytes_the_encoder_writes() {
  let composite = |n: u64| match n % 4 {
    0 => Value::Array(vec![Value::Unsigned(n)]),
    1 => keyed_by(&[Value::Array(vec![Value::Unsigned(n)]), Value::Unsigned(n)]),
    2 => Value::Tag(n, Box::new(Value::Unsigned(n))),
    _ => Value::Float(n as f64 + 0.5),
  };
  COLLIDING.set(true);
  for count in [4_u64, 20] {
    let keys: Vec<Value> = (0..count).map(composite).collect();
    let mut repeated = keys.clone();
    repeated[count as usize - 1] = repeated[0].clone();
    let shapes = [
      ("flat", keyed_by(&keys), keyed_by(&repeated), keys_written(&repeated)),
      (
        "nested",
        keyed_by(&[keyed_by(&keys)]),
        keyed_by(&[keyed_by(&repeated)]),
        map_written(&[keys_written(&repeated)]),
      ),
      (
        "in a key",
        keyed_by(&[keyed_by(&keys), Value::Null]),
        keyed_by(&[keyed_by(&repeated), Value::Null]),
        map_written(&[keys_written(&repeated), vec![0xf6]]),
      ),
    ];
    for (shape, distinct, twice, twice_written) in shapes {
      assert_eq!(check(&distinct, Codec::Cbor, 0), Ok(()), "{shape} of {count}");
      let distinct_written = encoded(&distinct, Codec::Cbor);
      assert_eq!(decode(&distinct_written, Codec::Cbor), Ok(distinct), "{shape} of {count}");
      assert_eq!(
        check(&twice, Codec::Cbor, 0),
        Err(EncodeError::DuplicateKey),
        "{shape} of {count}"
      );
      assert_eq!(
        decode(&twice_written, Codec::Cbor),
        Err(DecodeError::DuplicateKey),
        "{shape} of {count}"
      );
    }
  }
  let half_and_single = hex("a2 f9 3c 00 01 fa 3f 80 00 00 02");
  assert_eq!(decode(&half_and_single, Codec::Cbor), Err(DecodeError::DuplicateKey));
  COLLIDING.set(false);
}

#[test]
fn finds_a_plain_key_repeated_far_from_its_twin_in_a_map_of_sixteen() {
  let keys: Vec<Value> = (0..16_u64)
    .map(|index| match index % 2 {
      0 => Value::Unsigned(index),
      _ => text(format!("k{index}")),
    })
    .collect();
  assert_eq!(check(&keyed_by(&keys), Codec::Cbor, 0), Ok(()));
  assert_eq!(decode(&keys_written(&keys), Codec::Cbor), Ok(keyed_by(&keys)));
  for (first, second) in [(0, 15), (7, 15)] {
    let mut repeated = keys.clone();
    repeated[second] = repeated[first].clone();
    assert_eq!(
      check(&keyed_by(&repeated), Codec::Cbor, 0),
      Err(EncodeError::DuplicateKey),
      "{second} repeats {first}"
    );
    assert_eq!(
      decode(&keys_written(&repeated), Codec::Cbor),
      Err(DecodeError::DuplicateKey),
      "{second} repeats {first}"
    );
  }
}

#[test]
fn finds_a_repeated_key_in_maps_of_seventeen_plain_keys_of_one_kind() {
  let seventeen = 0..17_u64;
  let kinds = [
    ("unsigned", seventeen.clone().map(Value::Unsigned).collect::<Vec<_>>()),
    ("negative", seventeen.clone().map(Value::Negative).collect()),
    ("text", seventeen.clone().map(|index| text(format!("k{index}"))).collect()),
    (
      "bytes",
      seventeen.map(|index| Value::Bytes(index.to_be_bytes().to_vec())).collect(),
    ),
  ];
  for (kind, keys) in kinds {
    let mut repeated = keys.clone();
    repeated[16] = repeated[3].clone();
    assert_eq!(check(&keyed_by(&keys), Codec::Cbor, 0), Ok(()), "{kind}");
    assert_eq!(decode(&keys_written(&keys), Codec::Cbor), Ok(keyed_by(&keys)), "{kind}");
    assert_eq!(
      check(&keyed_by(&repeated), Codec::Cbor, 0),
      Err(EncodeError::DuplicateKey),
      "{kind}"
    );
    assert_eq!(
      decode(&keys_written(&repeated), Codec::Cbor),
      Err(DecodeError::DuplicateKey),
      "{kind}"
    );
  }
}

/// How many keys a pairwise compare of `count` keys that are not all integers, text or byte
/// strings builds: each later key once, and its earlier keys once each. A sorting compare builds
/// each key once.
fn pairwise_keys(count: usize) -> usize {
  (1..count).map(|later| 1 + later).sum()
}

#[test]
fn compares_up_to_sixteen_keys_pair_by_pair_and_sorts_larger_maps() {
  let plain = |count: u64| keyed_by(&(0..count).map(Value::Unsigned).collect::<Vec<_>>());
  let composite = |count: u64| {
    keyed_by(
      &(0..count)
        .map(|index| Value::Array(vec![Value::Unsigned(index)]))
        .collect::<Vec<_>>(),
    )
  };
  let built = |run: &dyn Fn() -> bool| {
    KEYS_BUILT.set(0);
    let fine = run();
    (fine, KEYS_BUILT.get())
  };
  for (shape, value, keys) in [
    ("2 plain", plain(2), 0),
    ("16 plain", plain(16), 0),
    ("17 plain", plain(17), 17),
    ("16 composite", composite(16), pairwise_keys(16)),
    ("17 composite", composite(17), 17),
  ] {
    let bytes = encoded(&value, Codec::Cbor);
    assert_eq!(
      built(&|| check(&value, Codec::Cbor, 0).is_ok()),
      (true, keys),
      "check {shape}"
    );
    assert_eq!(built(&|| decode(&bytes, Codec::Cbor).is_ok()), (true, keys), "decode {shape}");
  }
}

#[test]
fn tells_apart_keys_whose_tokens_differ_only_in_their_kind_or_width() {
  let lone = |item: Value| Value::Array(vec![item]);
  let tag = |number: u64, item: Value| Value::Tag(number, Box::new(item));
  let keys = [
    lone(Value::Unsigned(0)),
    lone(Value::Float(0.0)),
    lone(Value::Bool(false)),
    lone(Value::Bool(true)),
    lone(tag(6, Value::Unsigned(0))),
    lone(tag(0, tag(0, Value::Unsigned(0)))),
  ];
  let map = keyed_by(&keys);
  let absorbed = items_in_key_position(&map);
  let written = encoded(&map, Codec::Cbor);
  assert_eq!(counted(|| check(&map, Codec::Cbor, 0)), (Ok(()), absorbed, 0));
  assert_eq!(counted(|| decode(&written, Codec::Cbor)), (Ok(map), absorbed, 0));
}

#[test]
fn refuses_to_write_a_cbor_map_with_two_keys_of_one_encoding() {
  let twice = |key: Value| Value::Map(vec![(key.clone(), Value::Unsigned(1)), (key, Value::Unsigned(2))]);
  for value in [
    twice(text("a")),
    twice(Value::Unsigned(1)),
    twice(Value::Negative(0)),
    twice(Value::Bytes(vec![1])),
    twice(Value::Array(vec![Value::Unsigned(1)])),
    twice(Value::Float(1.5)),
    twice(Value::Null),
    Value::Map(vec![
      (Value::Float(f64::NAN), Value::Unsigned(1)),
      (Value::Float(-f64::NAN), Value::Unsigned(2)),
    ]),
    Value::Array(vec![twice(Value::Tag(1, Box::new(Value::Unsigned(0))))]),
    Value::Map(vec![(twice(text("a")), Value::Null)]),
    Value::Map(vec![(twice(text("a")), Value::Null), (Value::Null, Value::Null)]),
  ] {
    let mut out = Vec::new();
    assert_eq!(
      encode(&value, Codec::Cbor, &mut out),
      Err(EncodeError::DuplicateKey),
      "{value:?}"
    );
    assert_eq!(check(&value, Codec::Cbor, 0), Err(EncodeError::DuplicateKey), "{value:?}");
    assert!(out.is_empty());
  }
  let distinct = Value::Map(vec![
    (Value::Unsigned(1), Value::Null),
    (Value::Float(1.0), Value::Null),
    (Value::Float(0.0), Value::Null),
    (Value::Float(-0.0), Value::Null),
    (text("a"), Value::Null),
    (Value::Bytes(b"a".to_vec()), Value::Null),
  ]);
  assert_eq!(check(&distinct, Codec::Cbor, 0), Ok(()));
}

#[test]
fn tells_two_text_or_byte_keys_apart_by_their_length_and_every_byte() {
  for (first, second, same) in [
    ("ab", "ac", false),
    ("ab", "cb", false),
    ("a", "ab", false),
    ("", "", true),
    ("a", "a", true),
    ("a", "b", false),
    ("abc", "abc", true),
  ] {
    for (a, b) in [
      (text(first), text(second)),
      (Value::Bytes(first.into()), Value::Bytes(second.into())),
    ] {
      let keys = [a, b];
      let written = keys_written(&keys);
      let map = keyed_by(&keys);
      let (checked, decoded) = if same {
        (Err(EncodeError::DuplicateKey), Err(DecodeError::DuplicateKey))
      } else {
        (Ok(()), Ok(map.clone()))
      };
      assert_eq!(check(&map, Codec::Cbor, 0), checked, "{map:?}");
      assert_eq!(decode(&written, Codec::Cbor), decoded, "{map:?}");
    }
  }
}

#[test]
fn hashes_every_token_across_the_key_hasher_buffer() {
  let near = |length: usize, last: char| format!("{}{last}", "a".repeat(length - 1));
  let alone = |key: Value| Value::Array(vec![key]);
  let after_five = |key: Value| Value::Array(vec![text("abcde"), key]);
  for (name, first, second, same) in [
    ("long text", alone(text(near(100, 'a'))), alone(text(near(100, 'b'))), false),
    (
      "long text twice",
      alone(text(near(100, 'a'))),
      alone(text(near(100, 'a'))),
      true,
    ),
    (
      "long bytes",
      alone(Value::Bytes(near(100, 'a').into())),
      alone(Value::Bytes(near(100, 'b').into())),
      false,
    ),
    (
      "text past the gathered",
      after_five(text(near(60, 'a'))),
      after_five(text(near(60, 'b'))),
      false,
    ),
    (
      "text past the gathered twice",
      after_five(text(near(60, 'a'))),
      after_five(text(near(60, 'a'))),
      true,
    ),
    (
      "a null after a full buffer",
      Value::Array(vec![text(near(61, 'a')), Value::Null]),
      Value::Array(vec![text(near(61, 'a')), Value::Undefined]),
      false,
    ),
  ] {
    let written = map_written(&[encoded(&first, Codec::Cbor), encoded(&second, Codec::Cbor)]);
    let absorbed = items(&first) + items(&second);
    let map = Value::Map(vec![(first, Value::Null), (second, Value::Null)]);
    let exact = usize::from(same);
    let (checked, decoded) = if same {
      (Err(EncodeError::DuplicateKey), Err(DecodeError::DuplicateKey))
    } else {
      (Ok(()), Ok(map.clone()))
    };
    assert_eq!(counted(|| check(&map, Codec::Cbor, 0)), (checked, absorbed, exact), "{name}");
    assert_eq!(
      counted(|| decode(&written, Codec::Cbor)),
      (decoded, absorbed, exact),
      "{name}"
    );
  }
}

#[test]
fn refuses_values_a_codec_cannot_carry() {
  for value in [
    Value::Bytes(vec![1]),
    Value::Tag(1, Box::new(Value::Unsigned(0))),
    Value::Undefined,
    Value::Simple(32),
    Value::Float(f64::NAN),
    Value::Float(f64::INFINITY),
    Value::Map(vec![(Value::Unsigned(1), Value::Null)]),
    Value::Map(vec![(text("a"), Value::Null), (text("a"), Value::Null)]),
  ] {
    let mut out = Vec::new();
    assert_eq!(encode(&value, Codec::Json, &mut out), Err(EncodeError::NotJson), "{value:?}");
    assert_eq!(check(&value, Codec::Json, 0), Err(EncodeError::NotJson), "{value:?}");
    assert!(out.is_empty());
  }
  for simple in 20..=31 {
    let mut out = Vec::new();
    let nested = Value::Array(vec![Value::Simple(simple)]);
    assert_eq!(encode(&nested, Codec::Cbor, &mut out), Err(EncodeError::ReservedSimpleValue));
    assert_eq!(check(&nested, Codec::Cbor, 0), Err(EncodeError::ReservedSimpleValue));
    assert!(out.is_empty());
  }
  let fine = Value::Map(vec![(text("a"), Value::Array(vec![Value::Unsigned(1)]))]);
  assert_eq!(check(&fine, Codec::Json, 0), Ok(()));
  assert_eq!(check(&fine, Codec::Cbor, 0), Ok(()));
}

fn nested_cbor(depth: usize) -> Vec<u8> {
  let mut bytes = vec![0x81; depth - 1];
  bytes.push(0x80);
  bytes
}

fn nested_json(depth: usize) -> String {
  format!("{}{}", "[".repeat(depth), "]".repeat(depth))
}

#[test]
fn limits_nesting_depth_in_both_codecs() {
  assert!(decode(&nested_cbor(MAX_DEPTH), Codec::Cbor).is_ok());
  assert_eq!(decode(&nested_cbor(MAX_DEPTH + 1), Codec::Cbor), Err(DecodeError::TooDeep));
  assert!(decode(nested_json(MAX_DEPTH).as_bytes(), Codec::Json).is_ok());
  assert_eq!(
    decode(nested_json(MAX_DEPTH + 1).as_bytes(), Codec::Json),
    Err(DecodeError::TooDeep)
  );
  let mut tags = vec![0xc1; MAX_DEPTH + 1];
  tags.push(0x00);
  assert_eq!(decode(&tags, Codec::Cbor), Err(DecodeError::TooDeep));
  assert_eq!(decode(&tags[1..], Codec::Cbor).map(|_| ()), Ok(()));
  let mut tagged = vec![0x81; MAX_DEPTH];
  tagged.extend([0xc1, 0x00]);
  let mut expected = Value::Tag(1, Box::new(Value::Unsigned(0)));
  for _ in 0..MAX_DEPTH {
    expected = Value::Array(vec![expected]);
  }
  assert_eq!(decode(&tagged, Codec::Cbor), Ok(expected));
  assert_eq!(decode(&vec![0x81; 100_000], Codec::Cbor), Err(DecodeError::TooDeep));
  assert_eq!(decode("[".repeat(100_000).as_bytes(), Codec::Json), Err(DecodeError::TooDeep));
}

#[test]
fn takes_the_depth_limit_from_the_caller() {
  let limits = DataLimits {
    max_depth: 2,
    ..DataLimits::default()
  };
  assert!(super::decode(&nested_cbor(2), Codec::Cbor, &limits).is_ok());
  assert_eq!(
    super::decode(&nested_cbor(3), Codec::Cbor, &limits),
    Err(DecodeError::TooDeep)
  );
  assert!(super::decode(nested_json(2).as_bytes(), Codec::Json, &limits).is_ok());
  assert_eq!(
    super::decode(nested_json(3).as_bytes(), Codec::Json, &limits),
    Err(DecodeError::TooDeep)
  );
  assert_eq!(DataLimits::default().max_depth, MAX_DEPTH);
}

fn cost(value: &Value) -> usize {
  VALUE_COST
    + match value {
      Value::Text(text) => text.len(),
      Value::Bytes(bytes) => bytes.len(),
      Value::Array(items) => items.iter().map(cost).sum(),
      Value::Map(entries) => entries.iter().map(|(key, item)| cost(key) + cost(item)).sum(),
      Value::Tag(_, content) => cost(content),
      _ => 0,
    }
}

fn decode_within(data: &[u8], codec: Codec, max_decoded: usize) -> Result<Value, DecodeError> {
  let limits = DataLimits {
    max_decoded,
    ..DataLimits::default()
  };
  super::decode(data, codec, &limits)
}

fn slots(count: usize) -> usize {
  if count == 0 { 0 } else { count.next_power_of_two().max(4) }
}

fn overlap(count: usize) -> usize {
  if slots(count) > 4 { slots(count) / 2 } else { 0 }
}

fn flat_peak(count: usize, size: usize, extra: usize, records: usize) -> usize {
  let held = VALUE_COST + slots(count) * size + count * extra + records;
  let growing = VALUE_COST + (slots(count) + overlap(count)) * size + (overlap(count) + 1) * extra;
  if overlap(count) == 0 { held } else { held.max(growing) }
}

fn heap(value: &Value) -> usize {
  match value {
    Value::Text(text) => text.capacity(),
    Value::Bytes(bytes) => bytes.capacity(),
    Value::Array(items) => items.capacity() * VALUE_COST + items.iter().map(heap).sum::<usize>(),
    Value::Map(entries) => {
      entries.capacity() * ENTRY_COST + entries.iter().map(|(key, item)| heap(key) + heap(item)).sum::<usize>()
    }
    Value::Tag(_, content) => VALUE_COST + heap(content),
    _ => 0,
  }
}

fn held(value: &Value) -> usize {
  VALUE_COST + heap(value)
}

fn json_records(value: &Value) -> usize {
  match value {
    Value::Map(entries) if entries.len() > PAIRWISE_KEYS => entries.len() * KEY_RECORD,
    _ => 0,
  }
}

fn json_object(count: usize) -> String {
  format!(
    "{{{}}}",
    (0..count).map(|key| format!("\"k{key:03}\":0")).collect::<Vec<_>>().join(",")
  )
}

fn assert_boundary(data: &[u8], codec: Codec, price: usize) -> Value {
  let value = decode_within(data, codec, price).unwrap_or_else(|error| panic!("refused at {price}: {error:?}"));
  assert_eq!(
    decode_within(data, codec, price - 1),
    Err(DecodeError::OverBudget),
    "accepted at {}",
    price - 1
  );
  value
}

fn assert_priced(data: &[u8], codec: Codec) {
  assert_priced_plus(data, codec, 0);
}

fn assert_priced_plus(data: &[u8], codec: Codec, aside: usize) {
  let value = decode(data, codec).unwrap();
  let records = if codec == Codec::Json { json_records(&value) } else { 0 };
  assert_eq!(
    assert_boundary(data, codec, held(&value) + records + aside),
    value,
    "{data:02x?}"
  );
}

const DIGEST_COST: usize = 8;

fn cbor_int_map(count: u8) -> Vec<u8> {
  let mut data = cbor_head(5, usize::from(count));
  for key in 0..count {
    data.extend([key, 0x00]);
  }
  data
}

#[test]
fn prices_a_definite_cbor_map_of_16_plain_keys_at_the_protocol_unit() {
  let data = cbor_int_map(16);
  let unit = 32 + 16 * (32 + 32);
  assert_eq!(unit, 1056);
  assert_eq!(cost(&decode(&data, Codec::Cbor).unwrap()), unit);
  assert_boundary(&data, Codec::Cbor, unit);
}

#[test]
fn prices_a_definite_cbor_map_of_17_keys_above_the_protocol_unit() {
  let data = cbor_int_map(17);
  let unit = 32 + 17 * (32 + 32);
  let records = 17 * 32;
  assert_eq!((unit, records), (1120, 544));
  assert_eq!(cost(&decode(&data, Codec::Cbor).unwrap()), unit);
  assert_boundary(&data, Codec::Cbor, unit + records);
}

#[test]
fn prices_a_definite_cbor_map_with_composite_keys_above_the_protocol_unit() {
  let two = hex("a2 82 01 02 01 83 01 02 03 02");
  let unit = 32 + (32 + 2 * 32) + 32 + (32 + 3 * 32) + 32;
  assert_eq!(unit, 320);
  assert_eq!(cost(&decode(&two, Codec::Cbor).unwrap()), unit);
  assert_boundary(&two, Codec::Cbor, unit + 2 * 8);
  let mut many = cbor_head(5, 17);
  for key in 0..17_u8 {
    many.extend([0x81, key, 0x00]);
  }
  let unit = 32 + 17 * ((32 + 32) + 32);
  let aside = 17 * 8 + 17 * 32;
  assert_eq!((unit, aside), (1664, 680));
  assert_eq!(cost(&decode(&many, Codec::Cbor).unwrap()), unit);
  assert_boundary(&many, Codec::Cbor, unit + aside);
}

#[test]
fn gives_back_the_digests_of_a_map_with_composite_keys_before_the_next_sibling() {
  let map = hex("a2 82 01 02 01 83 01 02 03 02");
  let mut text = hex("79 03 e8");
  text.extend([b'x'; 1000]);
  let text_cost = 32 + 1000;
  let map_first = [&hex("82")[..], &map, &text].concat();
  let text_first = [&hex("82")[..], &text, &map].concat();
  assert_boundary(&map_first, Codec::Cbor, 32 + 320 + text_cost);
  assert_boundary(&text_first, Codec::Cbor, 32 + text_cost + 320 + 2 * DIGEST_COST);
}

#[test]
fn charges_the_old_entries_and_digests_while_an_indefinite_map_with_composite_keys_grows() {
  let mut data = hex("bf");
  for key in 0..5_u8 {
    data.extend([0x81, key, 0x00]);
  }
  data.push(0xff);
  let filled = 32 + 32 + 32;
  let before = 32 + 4 * (ENTRY_COST + DIGEST_COST) + 4 * (filled - ENTRY_COST);
  let peak = before + 4 * (ENTRY_COST + DIGEST_COST) + 4 * (ENTRY_COST + DIGEST_COST);
  let held = 32 + 8 * (ENTRY_COST + DIGEST_COST) + 5 * (filled - ENTRY_COST);
  assert_eq!((before, peak, held), (448, 1024, 768));
  assert_boundary(&data, Codec::Cbor, peak);
}

#[test]
fn charges_the_digests_grown_with_the_entries_at_each_growth_of_a_map_with_composite_keys() {
  let mut data = hex("bf");
  for key in 0..9_u8 {
    data.extend([0x81, key, 0x00]);
  }
  data.push(0xff);
  let filled = 32 + 32 + 32;
  let slot = ENTRY_COST + DIGEST_COST;
  let before = 32 + 8 * slot + 8 * (filled - ENTRY_COST);
  let peak = before + 8 * slot + 8 * slot;
  let held = 32 + 16 * slot + 9 * (filled - ENTRY_COST);
  assert_eq!((before, peak, held), (864, 2016, 1472));
  assert_boundary(&data, Codec::Cbor, peak);
}

#[test]
fn prices_each_cbor_value_at_the_bytes_it_holds() {
  let cases = [
    ("f6", 0),
    ("f5", 0),
    ("18 ff", 0),
    ("20", 0),
    ("f9 3e 00", 0),
    ("f8 20", 0),
    ("64 74 65 78 74", 0),
    ("7f 62 61 62 62 63 63 ff", 0),
    ("42 01 02", 0),
    ("5f 41 01 42 02 03 ff", 0),
    ("82 01 82 02 63 61 62 63", 0),
    ("9f 01 02 ff", 0),
    ("a2 61 61 01 61 62 02", 0),
    ("bf 61 61 01 ff", 0),
    ("a1 61 61 a1 62 62 62 01", 0),
    ("c1 c2 63 61 62 63", 0),
    ("81 c1 18 2a", 0),
    ("a1 82 01 02 63 61 62 63", 0),
    ("a2 82 01 02 01 83 01 02 03 02", 2 * DIGEST_COST),
    ("a1 a1 01 02 03", 0),
    ("a2 01 02 a1 01 02 03", 2 * DIGEST_COST),
    ("a1 c1 61 61 01", 0),
    ("a2 61 61 01 82 01 02 02", 2 * DIGEST_COST),
    ("bf 82 01 02 01 ff", 4 * DIGEST_COST),
    ("a2 f6 01 f5 02", 2 * DIGEST_COST),
  ];
  for (data, aside) in cases {
    assert_priced_plus(&hex(data), Codec::Cbor, aside);
  }
}

#[test]
fn prices_each_json_value_at_the_bytes_it_holds() {
  let cases = [
    "null",
    "true",
    "255",
    "-1",
    "1.5",
    r#""text""#,
    r#""a\nb""#,
    "[1,[2,\"abc\"]]",
    r#"{"a":1,"bc":[2,3]}"#,
    r#"{"a":{"b":"c"}}"#,
    "[]",
    "{}",
  ];
  for data in cases {
    assert_priced(data.as_bytes(), Codec::Json);
  }
}

#[test]
fn takes_the_decoded_size_limit_from_the_caller_and_defaults_it_to_eight_frames() {
  assert_eq!(DataLimits::default().max_decoded, 8 << 20);
  assert_eq!(DataLimits::peer().max_decoded, 8 << 20);
  assert_eq!(DataLimits::peer(), DataLimits::default());
  assert_eq!(decode_within(&[0xf6], Codec::Cbor, VALUE_COST), Ok(Value::Null));
  assert_eq!(
    decode_within(&[0xf6], Codec::Cbor, VALUE_COST - 1),
    Err(DecodeError::OverBudget)
  );
  assert_eq!(decode_within(&[0xf6], Codec::Cbor, 0), Err(DecodeError::OverBudget));
  assert_eq!(decode_within(b"null", Codec::Json, 0), Err(DecodeError::OverBudget));
  assert_eq!(
    DecodeError::OverBudget.to_string(),
    "data section decodes to more than the size limit"
  );
}

#[test]
fn refuses_a_string_past_the_limit_by_its_length_alone() {
  let long = "x".repeat(1000);
  let mut cbor = vec![0x79, 0x03, 0xe8];
  cbor.extend(long.as_bytes());
  let json = format!("\"{long}\"");
  assert_eq!(
    decode_within(&cbor, Codec::Cbor, VALUE_COST + 1000).map(|v| cost(&v)),
    Ok(VALUE_COST + 1000)
  );
  assert_eq!(
    decode_within(&cbor, Codec::Cbor, VALUE_COST + 999),
    Err(DecodeError::OverBudget)
  );
  assert_eq!(
    decode_within(json.as_bytes(), Codec::Json, VALUE_COST + 1000).map(|v| cost(&v)),
    Ok(VALUE_COST + 1000)
  );
  assert_eq!(
    decode_within(json.as_bytes(), Codec::Json, VALUE_COST + 999),
    Err(DecodeError::OverBudget)
  );
  let mut bytes = vec![0x59, 0x03, 0xe8];
  bytes.extend([0; 1000]);
  assert_eq!(
    decode_within(&bytes, Codec::Cbor, VALUE_COST + 999),
    Err(DecodeError::OverBudget)
  );
  let mut chunked = vec![0x5f];
  for _ in 0..4 {
    chunked.extend([0x58, 250]);
    chunked.extend([0; 250]);
  }
  chunked.push(0xff);
  assert_eq!(
    decode_within(&chunked, Codec::Cbor, VALUE_COST + 999),
    Err(DecodeError::OverBudget)
  );
  assert!(decode_within(&chunked, Codec::Cbor, VALUE_COST + 1000).is_ok());
}

#[test]
fn refuses_a_cbor_array_of_one_byte_elements_past_the_limit() {
  let count = (1 << 20) - 2;
  let limits = DataLimits::default();
  let mut definite = vec![0x9a, 0x00, 0x0f, 0xff, 0xfe];
  definite.extend(vec![0x00; count]);
  assert_eq!(definite.len(), (1 << 20) - 1 + 4);
  let mut indefinite = vec![0x9f];
  indefinite.extend(vec![0x00; count]);
  indefinite.push(0xff);
  let mut map = vec![0xbf];
  map.extend(vec![0x00; count]);
  map.push(0xff);
  for (data, name) in [(&definite, "definite"), (&indefinite, "indefinite"), (&map, "map")] {
    let small = DataLimits {
      max_decoded: 100 * VALUE_COST,
      ..limits
    };
    assert_eq!(
      super::decode(data, Codec::Cbor, &small),
      Err(DecodeError::OverBudget),
      "{name}"
    );
  }
  let all = VALUE_COST * (count + 1);
  let at = DataLimits {
    max_decoded: all,
    ..limits
  };
  assert_eq!(super::decode(&definite, Codec::Cbor, &at).map(|v| cost(&v)), Ok(all));
  let below = DataLimits {
    max_decoded: all - 1,
    ..limits
  };
  assert_eq!(super::decode(&definite, Codec::Cbor, &below), Err(DecodeError::OverBudget));
  assert_eq!(super::decode(&indefinite, Codec::Cbor, &below), Err(DecodeError::OverBudget));
}

#[test]
fn refuses_a_json_array_of_one_byte_elements_past_the_limit() {
  let count = 100_000;
  let data = format!("[{}0]", "0,".repeat(count));
  let all = VALUE_COST * (1 + slots(count + 1) + overlap(count + 1));
  let limits = DataLimits {
    max_decoded: all,
    ..DataLimits::default()
  };
  assert_eq!(
    super::decode(data.as_bytes(), Codec::Json, &limits).map(|v| held(&v) + overlap(count + 1) * VALUE_COST),
    Ok(all)
  );
  let below = DataLimits {
    max_decoded: all - 1,
    ..limits
  };
  assert_eq!(
    super::decode(data.as_bytes(), Codec::Json, &below),
    Err(DecodeError::OverBudget)
  );
  let object = format!("{{{}\"z\":0}}", (0..count).map(|n| format!("\"{n}\":0,")).collect::<String>());
  assert_eq!(
    super::decode(
      object.as_bytes(),
      Codec::Json,
      &DataLimits {
        max_decoded: 1 << 20,
        ..limits
      }
    ),
    Err(DecodeError::OverBudget)
  );
}

#[test]
fn counts_the_decoded_size_of_keys_that_are_values() {
  let key = hex("82 61 61 61 62");
  let mut one = vec![0xa1];
  one.extend(&key);
  one.push(0x01);
  let value = decode(&one, Codec::Cbor).unwrap();
  assert_eq!(cost(&value), VALUE_COST * 5 + 2);
  assert_priced(&one, Codec::Cbor);
}

fn cbor_head(major: u8, length: usize) -> Vec<u8> {
  let major = major << 5;
  match length {
    0..24 => vec![major | u8::try_from(length).unwrap()],
    24..256 => vec![major | 24, u8::try_from(length).unwrap()],
    _ => [vec![major | 25], u16::try_from(length).unwrap().to_be_bytes().to_vec()].concat(),
  }
}

fn cbor_zeros(count: usize, indefinite: bool) -> Vec<u8> {
  let mut data = if indefinite { vec![0x9f] } else { cbor_head(4, count) };
  data.extend(vec![0x00; count]);
  if indefinite {
    data.push(0xff);
  }
  data
}

fn cbor_arrays_of_zeros(inner: usize, outer: usize, indefinite: bool) -> Vec<u8> {
  let mut data = cbor_head(4, outer);
  for _ in 0..outer {
    data.extend(cbor_zeros(inner, indefinite));
  }
  data
}

fn json_zeros(count: usize) -> String {
  format!("[{}]", vec!["0"; count].join(","))
}

fn capacities(value: &Value) -> Vec<usize> {
  let Value::Array(arrays) = value else {
    panic!("not an array: {value:?}");
  };
  arrays
    .iter()
    .map(|array| match array {
      Value::Array(items) => items.capacity(),
      other => panic!("not an array: {other:?}"),
    })
    .collect()
}

#[test]
fn takes_the_protocol_unit_as_the_cost_of_a_value_whatever_the_layout() {
  assert_eq!(VALUE_COST, 32);
  assert_eq!(ENTRY_COST, 64);
  assert!(std::mem::size_of::<Value>() <= VALUE_COST);
}

#[test]
fn allocates_a_definite_cbor_array_exactly_and_charges_its_length() {
  let (inner, outer) = (1025, 2);
  let data = cbor_arrays_of_zeros(inner, outer, false);
  let price = VALUE_COST * (1 + outer + outer * inner);
  let value = assert_boundary(&data, Codec::Cbor, price);
  assert_eq!(capacities(&value), vec![inner; outer]);
  assert_eq!(held(&value), price);
}

#[test]
fn charges_the_capacity_an_indefinite_cbor_array_grows_to() {
  let (inner, outer) = (1025, 2);
  let data = cbor_arrays_of_zeros(inner, outer, true);
  assert_eq!(slots(inner), 2048);
  let price = VALUE_COST * (1 + outer + outer * slots(inner) + overlap(inner));
  let value = assert_boundary(&data, Codec::Cbor, price);
  assert_eq!(capacities(&value), vec![slots(inner); outer]);
  assert_eq!(held(&value) + overlap(inner) * VALUE_COST, price);
}

#[test]
fn charges_the_capacity_a_json_array_grows_to() {
  let (inner, outer) = (1025, 2);
  let data = format!("[{}]", vec![json_zeros(inner); outer].join(","));
  let price = VALUE_COST * (1 + slots(outer) + outer * slots(inner) + overlap(inner));
  let value = assert_boundary(data.as_bytes(), Codec::Json, price);
  assert_eq!(capacities(&value), vec![slots(inner); outer]);
  assert_eq!(held(&value) + overlap(inner) * VALUE_COST, price);
}

#[test]
fn moves_the_boundary_of_a_growing_array_at_each_power_of_two() {
  for count in [1, 3, 4, 5, 8, 9, 1024, 1025] {
    let growing = VALUE_COST * (1 + slots(count) + overlap(count));
    assert_boundary(&cbor_zeros(count, true), Codec::Cbor, growing);
    assert_boundary(json_zeros(count).as_bytes(), Codec::Json, growing);
    assert_boundary(&cbor_zeros(count, false), Codec::Cbor, VALUE_COST * (1 + count));
  }
}

#[test]
fn moves_the_boundary_of_a_growing_map_at_each_power_of_two() {
  for count in [1_usize, 3, 4, 5, 8, 9] {
    let mut indefinite = vec![0xbf];
    let mut definite = cbor_head(5, count);
    for key in 0..u8::try_from(count).unwrap() {
      indefinite.extend([key, 0x00]);
      definite.extend([key, 0x00]);
    }
    indefinite.push(0xff);
    assert_boundary(&indefinite, Codec::Cbor, flat_peak(count, ENTRY_COST, 0, 0));
    assert_boundary(&definite, Codec::Cbor, VALUE_COST + count * ENTRY_COST);
    let json = format!(
      "{{{}}}",
      (0..count).map(|key| format!("\"{key}\":0")).collect::<Vec<_>>().join(",")
    );
    assert_boundary(json.as_bytes(), Codec::Json, flat_peak(count, ENTRY_COST, 1, 0));
  }
}

#[test]
fn moves_the_boundary_of_a_growing_json_object_just_past_each_power_of_two() {
  for count in [4_usize, 5, 8, 9, 16, 17, 32, 33, 64, 65] {
    let data = json_object(count);
    let records = if count > PAIRWISE_KEYS { count * KEY_RECORD } else { 0 };
    let price = flat_peak(count, ENTRY_COST, 4, records);
    let value = assert_boundary(data.as_bytes(), Codec::Json, price);
    assert!(held(&value) + records <= price, "{count} keys");
  }
}

#[test]
fn charges_the_records_that_check_a_large_json_object_for_repeats() {
  let pairwise = PAIRWISE_KEYS;
  assert_boundary(
    json_object(pairwise).as_bytes(),
    Codec::Json,
    flat_peak(pairwise, ENTRY_COST, 4, 0),
  );
  let sorted = pairwise + 1;
  assert_boundary(
    json_object(sorted).as_bytes(),
    Codec::Json,
    flat_peak(sorted, ENTRY_COST, 4, sorted * KEY_RECORD),
  );
}

#[test]
fn releases_the_records_of_a_json_object_once_it_is_read() {
  let object = json_object(PAIRWISE_KEYS + 1);
  let data = format!("[{object},{object}]");
  let value = decode(data.as_bytes(), Codec::Json).unwrap();
  assert_boundary(
    data.as_bytes(),
    Codec::Json,
    held(&value) + overlap(PAIRWISE_KEYS + 1) * ENTRY_COST,
  );
}

#[test]
fn finds_a_repeated_json_key_in_a_small_and_a_large_object() {
  for count in [2_usize, PAIRWISE_KEYS, PAIRWISE_KEYS + 1, 100] {
    let mut keys: Vec<String> = (0..count - 1).map(|key| format!("\"k{key:03}\":0")).collect();
    keys.push("\"k000\":1".to_owned());
    let data = format!("{{{}}}", keys.join(","));
    assert_eq!(
      decode(data.as_bytes(), Codec::Json),
      Err(DecodeError::DuplicateKey),
      "{count} keys"
    );
  }
}

#[test]
fn reports_a_repeated_json_key_when_its_object_ends() {
  assert_eq!(decode(br#"{"a":1,"a":2,"b":}"#, Codec::Json), Err(DecodeError::Malformed));
  assert_eq!(decode(br#"{"a":1,"a":2} 3"#, Codec::Json), Err(DecodeError::DuplicateKey));
  assert_eq!(decode(br#"[{"a":1,"a":2},}"#, Codec::Json), Err(DecodeError::DuplicateKey));
  let data = br#"{"a":1,"a":2,"b":[[[0]]]}"#;
  assert_eq!(
    super::decode(
      data,
      Codec::Json,
      &DataLimits {
        max_depth: 2,
        ..DataLimits::default()
      }
    ),
    Err(DecodeError::TooDeep)
  );
  let long = format!(r#"{{"a":1,"a":2,"b":"{}"}}"#, "x".repeat(200));
  assert_eq!(decode_within(long.as_bytes(), Codec::Json, 400), Err(DecodeError::OverBudget));
  assert_eq!(
    decode_within(br#"{"a":1,"a":2}"#, Codec::Json, 400),
    Err(DecodeError::DuplicateKey)
  );
}

#[test]
fn charges_the_records_that_check_a_large_cbor_map_for_repeats() {
  let map = |count: usize| {
    let mut data = cbor_head(5, count);
    for key in 0..u8::try_from(count).unwrap() {
      data.extend([key, 0x00]);
    }
    data
  };
  let pairwise = PAIRWISE_KEYS;
  assert_boundary(&map(pairwise), Codec::Cbor, VALUE_COST + pairwise * ENTRY_COST);
  let sorted = pairwise + 1;
  let price = VALUE_COST + sorted * ENTRY_COST + sorted * KEY_RECORD;
  assert_boundary(&map(sorted), Codec::Cbor, price);
}

#[test]
fn allocates_an_indefinite_string_exactly_once_it_is_charged() {
  let bytes = decode(&hex("5f 43 01 02 03 43 04 05 06 43 07 08 09 ff"), Codec::Cbor).unwrap();
  let Value::Bytes(bytes) = bytes else {
    panic!("not bytes");
  };
  assert_eq!((bytes.len(), bytes.capacity()), (9, 9));
  let text = decode(&hex("7f 63 61 62 63 63 64 65 66 63 67 68 69 ff"), Codec::Cbor).unwrap();
  let Value::Text(text) = text else {
    panic!("not text");
  };
  assert_eq!((text.len(), text.capacity()), (9, 9));
  let data = hex("5f 43 01 02 03 43 04 05 06 43 07 08 09 ff");
  assert_boundary(&data, Codec::Cbor, VALUE_COST + 9);
}

#[test]
fn decodes_data_nested_to_the_depth_ceiling_on_a_two_mib_stack() {
  let depth = DEPTH_CEILING;
  let limits = DataLimits {
    max_depth: depth,
    ..DataLimits::default()
  };
  let mut worst = Vec::new();
  for _ in 0..depth {
    worst.extend([0xc1, 0x81]);
  }
  worst.push(0x00);
  let mut tag_runs = Vec::new();
  for _ in 0..depth {
    tag_runs.extend(std::iter::repeat_n(0xc1, depth));
    tag_runs.push(0x81);
  }
  tag_runs.push(0x00);
  let mut maps_and_tags = Vec::new();
  for _ in 0..depth {
    maps_and_tags.extend([0xc1, 0xa1, 0x61, b'k']);
  }
  maps_and_tags.push(0x00);
  let keys_and_tags = maps_nested_as_keys(depth, &[0xc1, 0xa2]);
  let keys = maps_nested_as_keys(depth, &[0xa2]);
  let decoded = std::thread::Builder::new()
    .stack_size(2 << 20)
    .spawn(move || {
      let deepest = super::decode(&worst, Codec::Cbor, &limits);
      let admitted = deepest.as_ref().is_ok_and(|value| limits.admits_depth(value));
      drop(deepest);
      [
        super::decode(&maps_and_tags, Codec::Cbor, &limits).is_ok(),
        super::decode(&keys_and_tags, Codec::Cbor, &limits).is_ok(),
        super::decode(&keys, Codec::Cbor, &limits).is_ok(),
        super::decode(&nested_cbor(depth), Codec::Cbor, &limits).is_ok(),
        super::decode(nested_json(depth).as_bytes(), Codec::Json, &limits).is_ok(),
        super::decode(&nested_cbor(depth + 1), Codec::Cbor, &limits) == Err(DecodeError::TooDeep),
        super::decode(nested_json(depth + 1).as_bytes(), Codec::Json, &limits).is_err(),
        admitted,
        super::decode(&tag_runs, Codec::Cbor, &limits) == Err(DecodeError::TooDeep),
      ]
    })
    .unwrap()
    .join()
    .unwrap();
  assert_eq!(decoded, [true; 9]);
}

fn maps_nested_as_keys(depth: usize, level: &[u8]) -> Vec<u8> {
  let mut bytes = level.repeat(depth);
  bytes.push(0x00);
  for _ in 0..depth {
    bytes.extend([0xf6, 0x01, 0xf6]);
  }
  bytes
}

fn tagged(tags: usize, item: Value) -> Value {
  (0..tags).fold(item, |item, _| Value::Tag(1, Box::new(item)))
}

fn arrays(depth: usize, item: Value) -> Value {
  (0..depth).fold(item, |item, _| Value::Array(vec![item]))
}

fn keyed(levels: usize, tags: usize) -> Value {
  (0..levels).fold(Value::Unsigned(0), |key, _| {
    tagged(tags, Value::Map(vec![(key, Value::Null), (Value::Unsigned(1), Value::Null)]))
  })
}

#[test]
fn refuses_to_encode_past_sixteen_and_leaks_the_hand_built_values_it_refuses() {
  let checked = std::thread::Builder::new()
    .stack_size(2 << 20)
    .spawn(move || {
      let encodes = |value: &Value, codec: Codec| encode(value, codec, &mut Vec::new());
      let deepest = arrays(MAX_DEPTH, Value::Null);
      let tags = tagged(MAX_DEPTH, Value::Unsigned(0));
      let past = arrays(DEPTH_CEILING + 1, Value::Null);
      let chain = tagged(10_000, Value::Unsigned(0));
      let maps_and_tags = (0..MAX_DEPTH).fold(Value::Unsigned(0), |item, _| tagged(1, Value::Map(vec![(text("k"), item)])));
      let results = [
        encodes(&maps_and_tags, Codec::Cbor).is_ok(),
        encodes(&keyed(MAX_DEPTH, 1), Codec::Cbor).is_ok(),
        encodes(&keyed(MAX_DEPTH + 1, 0), Codec::Cbor) == Err(EncodeError::TooDeep),
        encodes(&deepest, Codec::Cbor).is_ok(),
        encodes(&deepest, Codec::Json).is_ok(),
        encodes(&tags, Codec::Cbor).is_ok(),
        encodes(&past, Codec::Cbor) == Err(EncodeError::TooDeep),
        encodes(&past, Codec::Json) == Err(EncodeError::TooDeep),
        encodes(&chain, Codec::Cbor) == Err(EncodeError::TooDeep),
        check(&chain, Codec::Cbor, 0) == Err(EncodeError::TooDeep),
        check(&past, Codec::Json, 0) == Err(EncodeError::TooDeep),
      ];
      std::mem::forget(past);
      std::mem::forget(chain);
      results
    })
    .unwrap()
    .join()
    .unwrap();
  assert_eq!(checked, [true; 11]);
}

#[test]
fn encodes_and_checks_against_sixteen_whatever_a_receiver_takes() {
  let maps = |depth: usize| (0..depth).fold(Value::Null, |item, _| Value::Map(vec![(text("k"), item)]));
  for codec in [Codec::Cbor, Codec::Json] {
    for (name, within, past) in [
      ("arrays", arrays(16, Value::Null), arrays(17, Value::Null)),
      ("maps", maps(16), maps(17)),
    ] {
      assert_eq!(check(&within, codec, 0), Ok(()), "{name}, {codec:?}");
      assert!(!encoded(&within, codec).is_empty(), "{name}, {codec:?}");
      assert_eq!(check(&past, codec, 0), Err(EncodeError::TooDeep), "{name}, {codec:?}");
      let mut out = vec![1, 2, 3];
      assert_eq!(encode(&past, codec, &mut out), Err(EncodeError::TooDeep), "{name}, {codec:?}");
      assert_eq!(out, [1, 2, 3], "{name}, {codec:?}");
    }
  }
  let in_key = Value::Map(vec![(maps(16), Value::Null)]);
  let mixed = Value::Array(vec![Value::Unsigned(1), arrays(16, Value::Null)]);
  for (name, within, past) in [
    ("tags", tagged(16, Value::Null), tagged(17, Value::Null)),
    ("a key", Value::Map(vec![(maps(15), Value::Null)]), in_key),
    ("an item after another", arrays(1, Value::Null), mixed),
  ] {
    assert_eq!(check(&within, Codec::Cbor, 0), Ok(()), "{name}");
    let mut out = vec![1, 2, 3];
    assert_eq!(encode(&past, Codec::Cbor, &mut out), Err(EncodeError::TooDeep), "{name}");
    assert_eq!(out, [1, 2, 3], "{name}");
    assert_eq!(check(&past, Codec::Cbor, 0), Err(EncodeError::TooDeep), "{name}");
  }
  for tags in [tagged(16, Value::Null), tagged(17, Value::Null)] {
    assert_eq!(check(&tags, Codec::Json, 0), Err(EncodeError::NotJson), "{tags:?}");
    let mut out = vec![1, 2, 3];
    assert_eq!(encode(&tags, Codec::Json, &mut out), Err(EncodeError::NotJson), "{tags:?}");
    assert_eq!(out, [1, 2, 3], "{tags:?}");
  }
}

/// Values at their framing depths and their expected admission results.
fn parent_rows() -> Vec<(usize, Value, Result<(), EncodeError>)> {
  vec![
    (1, arrays(15, Value::Null), Ok(())),
    (1, arrays(16, Value::Null), Err(EncodeError::TooDeep)),
    (16, Value::Null, Ok(())),
    (16, arrays(1, Value::Null), Err(EncodeError::TooDeep)),
    (15, Value::Map(vec![(text("k"), Value::Null)]), Ok(())),
    (16, Value::Map(vec![(text("k"), Value::Null)]), Err(EncodeError::TooDeep)),
    (17, Value::Null, Err(EncodeError::TooDeep)),
    (17, Value::Unsigned(7), Err(EncodeError::TooDeep)),
    (usize::MAX, Value::Unsigned(7), Err(EncodeError::TooDeep)),
    (usize::MAX, arrays(1, Value::Null), Err(EncodeError::TooDeep)),
    (
      usize::MAX,
      Value::Map(vec![(text("k"), Value::Null)]),
      Err(EncodeError::TooDeep),
    ),
  ]
}

#[test]
fn checks_a_value_as_it_sits_inside_its_parent_arrays_and_maps() {
  for codec in [Codec::Cbor, Codec::Json] {
    for (parent, value, checked) in parent_rows() {
      assert_eq!(check(&value, codec, parent), checked, "{codec:?}, inside {parent}, {value:?}");
    }
  }
  assert_eq!(check(&arrays(1, tagged(16, Value::Null)), Codec::Cbor, 15), Ok(()));
  assert_eq!(
    check(&arrays(1, tagged(17, Value::Null)), Codec::Cbor, 15),
    Err(EncodeError::TooDeep)
  );
  assert_eq!(
    check(&arrays(1, tagged(1, Value::Null)), Codec::Json, 15),
    Err(EncodeError::NotJson)
  );
}

/// Encoding and checking agree at the framing boundary for both codecs.
#[test]
fn encodes_at_each_parent_depth_as_check_admits_it() {
  for codec in [Codec::Cbor, Codec::Json] {
    for (parent, value, checked) in parent_rows() {
      let mut out = Vec::new();
      let result = super::encode_at(&value, codec, parent, &mut out);
      assert_eq!(result, checked, "{codec:?}, inside {parent}, {value:?}");
      assert_eq!(result, check(&value, codec, parent));
      if result.is_ok() {
        assert_eq!(out, encoded(&value, codec));
      } else {
        assert!(out.is_empty());
      }
    }
  }
}

#[test]
fn finds_no_json_form_at_a_tag_whatever_it_holds() {
  for value in [
    tagged(1, Value::Null),
    arrays(16, tagged(1, Value::Null)),
    arrays(16, tagged(1, arrays(1, Value::Null))),
    tagged(1, arrays(17, Value::Null)),
  ] {
    assert_eq!(check(&value, Codec::Json, 0), Err(EncodeError::NotJson), "{value:?}");
    assert_eq!(
      encode(&value, Codec::Json, &mut Vec::new()),
      Err(EncodeError::NotJson),
      "{value:?}"
    );
  }
}

#[test]
fn caps_a_larger_max_depth_at_the_ceiling() {
  let limits = DataLimits {
    max_depth: 1_000_000,
    ..DataLimits::default()
  };
  let mut chain = vec![0xc1; 10_000];
  chain.push(0x00);
  let checked = std::thread::Builder::new()
    .stack_size(2 << 20)
    .spawn(move || {
      [
        super::decode(&nested_cbor(DEPTH_CEILING), Codec::Cbor, &limits).is_ok(),
        super::decode(&nested_cbor(DEPTH_CEILING + 1), Codec::Cbor, &limits) == Err(DecodeError::TooDeep),
        super::decode(nested_json(DEPTH_CEILING + 1).as_bytes(), Codec::Json, &limits).is_err(),
        super::decode(&chain, Codec::Cbor, &limits) == Err(DecodeError::TooDeep),
        limits.admits_depth(&tagged(DEPTH_CEILING, Value::Null)),
        !limits.admits_depth(&tagged(DEPTH_CEILING + 1, Value::Null)),
      ]
    })
    .unwrap()
    .join()
    .unwrap();
  assert_eq!(checked, [true; 6]);
  assert_eq!(DEPTH_CEILING, crate::session::Config::DEPTH_CEILING);
}

#[test]
fn counts_the_tags_along_a_path_against_the_depth_limit() {
  let cases = [
    (tagged(MAX_DEPTH, Value::Unsigned(0)), true),
    (tagged(MAX_DEPTH + 1, Value::Unsigned(0)), false),
    (tagged(8, Value::Array(vec![tagged(8, Value::Unsigned(0))])), true),
    (tagged(8, Value::Array(vec![tagged(9, Value::Unsigned(0))])), false),
    (
      Value::Array(vec![tagged(MAX_DEPTH, Value::Null), tagged(MAX_DEPTH, Value::Null)]),
      true,
    ),
    (
      Value::Map(vec![(
        tagged(4, text("k")),
        tagged(12, Value::Array(vec![tagged(1, Value::Null)])),
      )]),
      true,
    ),
    (
      tagged(
        4,
        Value::Map(vec![(text("k"), tagged(12, Value::Array(vec![tagged(1, Value::Null)])))]),
      ),
      false,
    ),
  ];
  for (index, (value, accepted)) in cases.into_iter().enumerate() {
    let written = super::cbor::written(&value);
    let mut out = Vec::new();
    let encodes = encode(&value, Codec::Cbor, &mut out);
    let decoded = decode(&written, Codec::Cbor);
    assert_eq!(decoded.is_ok(), accepted, "case {index}");
    if accepted {
      assert_eq!((encodes, out), (Ok(()), written), "case {index}");
    } else {
      assert_eq!(decoded, Err(DecodeError::TooDeep), "case {index}");
      assert_eq!(encodes, Err(EncodeError::TooDeep), "case {index}");
    }
    assert_eq!(DataLimits::default().admits_depth(&value), accepted, "case {index}");
  }
}

#[test]
fn admits_by_depth_alone_a_value_past_the_decoded_size_limit() {
  let items = 100;
  let value = Value::Array(vec![Value::Null; items]);
  let limits = DataLimits {
    max_decoded: VALUE_COST * (items + 1) - 1,
    ..DataLimits::default()
  };
  let mut written = Vec::new();
  encode(&value, Codec::Cbor, &mut written).unwrap();
  assert!(limits.admits_depth(&value));
  assert_eq!(super::decode(&written, Codec::Cbor, &limits), Err(DecodeError::OverBudget));
  let at_cost = DataLimits {
    max_decoded: VALUE_COST * (items + 1),
    ..limits
  };
  assert_eq!(super::decode(&written, Codec::Cbor, &at_cost), Ok(value));
}

/// Encoding accounts for the containers supplied by its framing.
#[test]
fn encodes_within_the_depth_left_by_its_framing() {
  let boundary = arrays(16, Value::Null);
  let inner = arrays(15, Value::Null);
  for codec in [Codec::Cbor, Codec::Json] {
    let mut out = Vec::new();
    super::encode_at(&boundary, codec, 0, &mut out).unwrap();
    assert_eq!(out, encoded(&boundary, codec));

    out.clear();
    assert_eq!(super::encode_at(&boundary, codec, 1, &mut out), Err(EncodeError::TooDeep));
    assert!(out.is_empty());
    super::encode_at(&inner, codec, 1, &mut out).unwrap();
    assert_eq!(out, encoded(&inner, codec));

    out.clear();
    assert_eq!(
      super::encode_at(&Value::Null, codec, usize::MAX, &mut out),
      Err(EncodeError::TooDeep)
    );
    assert!(out.is_empty());
  }
}

#[test]
fn assumes_the_protocol_default_depth_for_the_peer() {
  assert_eq!(
    DataLimits::peer(),
    DataLimits {
      max_depth: MAX_DEPTH,
      ..DataLimits::default()
    }
  );
}

fn nested_values() -> Vec<Value> {
  let mut values = Vec::new();
  for depth in 0..=4 {
    let values_in_maps = (0..depth).fold(Value::Null, |item, _| Value::Map(vec![(text("k"), item)]));
    let keys_in_maps = (0..depth).fold(Value::Null, |item, _| Value::Map(vec![(item, Value::Null)]));
    let tags = tagged(depth, Value::Unsigned(0));
    let split = tagged(1, arrays(1, tags.clone()));
    values.extend([arrays(depth, Value::Null), values_in_maps, keys_in_maps, tags, split]);
  }
  values
}

#[test]
fn admits_exactly_what_the_decoders_accept() {
  for max_depth in 0..=3 {
    let limits = DataLimits {
      max_depth,
      ..DataLimits::default()
    };
    for value in nested_values() {
      for codec in [Codec::Cbor, Codec::Json] {
        let mut out = Vec::new();
        if encode(&value, codec, &mut out).is_err() {
          continue;
        }
        let accepted = super::decode(&out, codec, &limits).is_ok();
        assert_eq!(
          limits.admits_depth(&value),
          accepted,
          "max_depth {max_depth}, {codec:?}, {value:?}"
        );
      }
    }
  }
}

#[test]
fn names_the_codecs_as_the_handshake_does() {
  for codec in [Codec::Cbor, Codec::Json] {
    assert_eq!(Codec::from_name(codec.name()), Some(codec));
  }
  assert_eq!(Codec::from_name("msgpack"), None);
}

fn any_json_value() -> impl Strategy<Value = Value> {
  let leaf = prop_oneof![
    Just(Value::Null),
    any::<bool>().prop_map(Value::Bool),
    any::<u64>().prop_map(Value::Unsigned),
    (0..=i64::MAX as u64).prop_map(Value::Negative),
    any::<f64>()
      .prop_filter("finite, not integral", |x| x.is_finite() && x.fract() != 0.0)
      .prop_map(Value::Float),
    ".*".prop_map(Value::Text),
  ];
  leaf.prop_recursive(4, 32, 4, |inner| {
    prop_oneof![
      prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
      prop::collection::btree_map(".*", inner, 0..4)
        .prop_map(|entries| Value::Map(entries.into_iter().map(|(key, value)| (Value::Text(key), value)).collect())),
    ]
  })
}

fn any_cbor_value() -> impl Strategy<Value = Value> {
  let leaf = prop_oneof![
    Just(Value::Null),
    Just(Value::Undefined),
    any::<bool>().prop_map(Value::Bool),
    any::<u64>().prop_map(Value::Unsigned),
    any::<u64>().prop_map(Value::Negative),
    any::<f64>().prop_filter("not NaN", |x| !x.is_nan()).prop_map(Value::Float),
    ".*".prop_map(Value::Text),
    prop::collection::vec(any::<u8>(), 0..8).prop_map(Value::Bytes),
    prop_oneof![0_u8..20, 32_u8..=255].prop_map(Value::Simple),
  ];
  leaf.prop_recursive(4, 32, 4, |inner| {
    prop_oneof![
      prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
      prop::collection::vec((inner.clone(), inner.clone()), 0..4).prop_map(|entries| {
        let mut keys = Vec::new();
        Value::Map(
          entries
            .into_iter()
            .filter(|(key, _)| {
              let fresh = !keys.contains(key);
              keys.push(key.clone());
              fresh
            })
            .collect(),
        )
      }),
      (any::<u64>(), inner).prop_map(|(tag, item)| Value::Tag(tag, Box::new(item))),
    ]
  })
}

proptest! {
  #[test]
  fn decodes_what_it_encodes_in_cbor(value in any_cbor_value()) {
    let bytes = encoded(&value, Codec::Cbor);
    prop_assert_eq!(decode(&bytes, Codec::Cbor), Ok(value));
  }

  #[test]
  fn decodes_what_it_encodes_in_json(value in any_json_value()) {
    let bytes = encoded(&value, Codec::Json);
    prop_assert_eq!(decode(&bytes, Codec::Json), Ok(value));
  }

  #[test]
  fn finds_a_key_twice_exactly_when_the_encoder_writes_both_keys_alike(
    (first, second) in key_pair(Rules { tags_and_indefinite: true })
  ) {
    let (Ok(a), Ok(b)) = (decode(&first, Codec::Cbor), decode(&second, Codec::Cbor)) else {
      return Err(TestCaseError::reject("a nudged key repeats a key of its own"));
    };
    let same = encoded(&a, Codec::Cbor) == encoded(&b, Codec::Cbor);
    let mut map = vec![0xa2];
    map.extend(&first);
    map.push(0x00);
    map.extend(&second);
    map.push(0x01);
    let built = Value::Map(vec![(a, Value::Unsigned(0)), (b, Value::Unsigned(1))]);
    let decoded = decode(&map, Codec::Cbor).map(|value| encoded(&value, Codec::Cbor));
    let checked = check(&built, Codec::Cbor, 0);
    if same {
      prop_assert_eq!(decoded, Err(DecodeError::DuplicateKey));
      prop_assert_eq!(checked, Err(EncodeError::DuplicateKey));
    } else {
      prop_assert_eq!(checked, Ok(()));
      prop_assert_eq!(decoded, Ok(encoded(&built, Codec::Cbor)));
    }
  }

  #[test]
  fn never_panics_on_arbitrary_input(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
    let _ = decode(&bytes, Codec::Cbor);
    let _ = decode(&bytes, Codec::Json);
  }
}
