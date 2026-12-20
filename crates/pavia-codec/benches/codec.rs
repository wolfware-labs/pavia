//! Benchmarks of the public API: encoding a typed struct that holds an `any` value and a list of
//! timestamps in both data-section codecs (§12.3), through the walk that counts its depth and
//! checks the `any` value in that codec, and decoding it in both codecs.
//! `codec/encode/refused` and `codec/decode/refused` measure classifying a NaN refused by
//! `json` and a truncated integer refused by `cbor`.
//! `codec/compatibility/{cbor,json}` measures ignored extras (including tagged CBOR), known and
//! unknown variants, refusals, a 32-field scan at the decoded-size limit and a refused catch-all write.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use pavia_codec::{Problem, decode, encode};
use pavia_contract::schema::{Definition, Enum, Field, Primitive, Struct, Type, Types, Variant};
use pavia_proto::data::{self, Codec, DataLimits, DecodeError, EncodeError, Value};

/// How many timestamps the event holds.
const TIMES: u64 = 20;

fn types() -> Types {
  Types::from([(
    "Event".into(),
    Definition::Struct(Struct::new(vec![
      Field::new("payload", Type::from(Primitive::Any)),
      Field::new("times", Type::List(Box::new(Type::from(Primitive::Timestamp)))),
    ])),
  )])
}

fn text(text: &str) -> Value {
  Value::Text(text.into())
}

/// An `Event`: an `any` payload of a small map with a nested list, and 20 whole-second timestamps.
fn event() -> Value {
  let payload = Value::Map(vec![
    (text("kind"), text("ping")),
    (text("seq"), Value::Unsigned(42)),
    (
      text("hops"),
      Value::Array(vec![text("a"), text("b"), Value::Bool(true), Value::Null]),
    ),
  ]);
  let times = (0..TIMES)
    .map(|index| Value::Tag(1, Box::new(Value::Unsigned(1_758_499_200 + index))))
    .collect();
  Value::Map(vec![(text("payload"), payload), (text("times"), Value::Array(times))])
}

fn codec_encode(c: &mut Criterion) {
  let (ty, types, value, limits) = (Type::Ref("Event".into()), types(), event(), DataLimits::default());
  for codec in [Codec::Cbor, Codec::Json] {
    let encoded = encode(&ty, &types, &value, codec).expect("the event encodes");
    assert_eq!(decode(&ty, &types, &encoded, codec, &limits), Ok(value.clone()), "{codec:?}");
    c.bench_function(&format!("codec/encode/{}", codec.name()), |b| {
      b.iter(|| encode(&ty, &types, black_box(&value), codec).expect("the event encodes"));
    });
  }
}

fn codec_decode(c: &mut Criterion) {
  let (ty, types, value, limits) = (Type::Ref("Event".into()), types(), event(), DataLimits::default());
  for codec in [Codec::Cbor, Codec::Json] {
    let encoded = encode(&ty, &types, &value, codec).expect("the event encodes");
    assert_eq!(decode(&ty, &types, &encoded, codec, &limits), Ok(value.clone()), "{codec:?}");
    c.bench_function(&format!("codec/decode/{}", codec.name()), |b| {
      b.iter(|| decode(&ty, &types, black_box(&encoded), codec, &limits).expect("the event decodes"));
    });
  }
}

fn codec_refused(c: &mut Criterion) {
  let ty = Type::from(Primitive::Any);
  let types = Types::new();
  let value = Value::Array(vec![Value::Float(f64::NAN)]);
  let refuse_nan = || {
    encode(&ty, &types, black_box(&value), Codec::Json)
      .expect_err("JSON refuses NaN")
      .encode_failure()
  };
  assert_eq!(refuse_nan(), Some(EncodeError::NotJson));
  c.bench_function("codec/encode/refused", |b| b.iter(refuse_nan));

  let limits = DataLimits::default();
  let refuse_truncated = || {
    decode(&ty, &types, black_box(&[0x18]), Codec::Cbor, &limits)
      .expect_err("the CBOR integer is truncated")
      .decode_failure()
  };
  assert_eq!(refuse_truncated(), Some(DecodeError::Malformed));
  c.bench_function("codec/decode/refused", |b| b.iter(refuse_truncated));
}

fn wide_map(count: usize) -> Value {
  Value::Map(
    (0..count)
      .map(|index| (Value::Text(format!("x{index:05}")), Value::Null))
      .collect(),
  )
}

fn bytes(value: &Value, codec: Codec) -> Vec<u8> {
  let mut bytes = Vec::new();
  data::encode(value, codec, &mut bytes).expect("valid untyped input");
  bytes
}

fn codec_compatibility(c: &mut Criterion) {
  let variants = Enum::new(vec![Variant::unit("Idle"), Variant::new("Busy", Primitive::U8.into())]);
  let types = Types::from([
    ("Closed".into(), Definition::Enum(variants.clone())),
    ("Open".into(), Definition::Enum(variants.open())),
  ]);
  let open = Type::Ref("Open".into());
  let closed = Type::Ref("Closed".into());
  let empty = Type::Struct(Struct::new(vec![]));
  let wide = Type::Struct(Struct::new(
    (0..32)
      .map(|index| Field::new(format!("f{index:05}"), Type::Option(Box::new(Primitive::U8.into()))).optional())
      .collect(),
  ));
  let limits = DataLimits::default();
  let entry = |key: &str, value| Value::Map(vec![(text(key), value)]);
  let nested = || Value::Array(vec![entry("nested", Value::Bool(true))]);
  let huge = format!("\n{}", "x".repeat(65_535));
  let bounded = format!("\\n{}…", "x".repeat(254));
  for (codec, count) in [(Codec::Cbor, 82_240), (Codec::Json, 65_536)] {
    let mut group = c.benchmark_group(format!("codec/compatibility/{}", codec.name()));
    if cfg!(target_pointer_width = "64") {
      assert_eq!(
        data::decode(&bytes(&wide_map(count + 1), codec), codec, &limits).unwrap_err(),
        DecodeError::OverBudget
      );
    }
    let mut accepted = vec![
      (
        "ignored_scalar",
        &empty,
        entry("extra", Value::Unsigned(1)),
        Value::Map(vec![]),
      ),
      ("ignored_nested", &empty, entry("extra", nested()), Value::Map(vec![])),
      ("known_unit", &open, text("Idle"), text("Idle")),
      (
        "known_data",
        &open,
        entry("Busy", Value::Unsigned(7)),
        entry("Busy", Value::Unsigned(7)),
      ),
      ("unknown_unit", &open, text("New"), text("New")),
      ("unknown_data", &open, entry("New", nested()), text("New")),
      ("fields_32_at_limit", &wide, wide_map(count), Value::Map(vec![])),
    ];
    if codec == Codec::Cbor {
      let tagged = || Value::Array(vec![Value::Tag(5, Box::new(Value::Null))]);
      accepted.push(("ignored_64k_key_tagged", &empty, entry(&huge, tagged()), Value::Map(vec![])));
      accepted.push(("unknown_data_tagged", &open, entry("New", tagged()), text("New")));
    }
    for (name, ty, input, expected) in accepted {
      let input = bytes(&input, codec);
      let read = || decode(ty, &types, black_box(&input), codec, &limits);
      assert_eq!(read(), Ok(expected));
      group.bench_function(name, |b| b.iter(read));
    }
    let refusals = [
      ("closed_unit", &closed, text("New"), Problem::UnknownVariant("New".into())),
      (
        "closed_data",
        &closed,
        entry("New", nested()),
        Problem::UnknownVariant("New".into()),
      ),
      ("invalid_name", &open, text("a-b"), Problem::UnknownVariant("a-b".into())),
      ("name_64k", &open, text(&huge), Problem::UnknownVariant(bounded.clone())),
    ];
    for (name, ty, input, expected) in refusals {
      let input = bytes(&input, codec);
      let read = || decode(ty, &types, black_box(&input), codec, &limits);
      assert_eq!(read().unwrap_err().problem(), &expected);
      group.bench_function(name, |b| b.iter(read));
    }
    let by_name = Type::Map(Box::new(Primitive::U8.into()));
    let input = bytes(&entry(&huge, Value::Null), codec);
    let read = || decode(&by_name, &types, black_box(&input), codec, &limits);
    assert_eq!(read().unwrap_err().at(), format!("$[\"{bounded}\"]"));
    group.bench_function("map_key_64k", |b| b.iter(read));
    let value = text("New");
    let write = || encode(&open, &types, black_box(&value), codec);
    assert_eq!(write().unwrap_err().problem(), &Problem::UnknownVariant("New".into()));
    group.bench_function("refuse_write", |b| b.iter(write));
    group.finish();
  }
}

criterion_group!(benches, codec_encode, codec_decode, codec_refused, codec_compatibility);
criterion_main!(benches);
