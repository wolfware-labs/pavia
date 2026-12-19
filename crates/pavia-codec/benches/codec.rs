//! Benchmarks of the public API: encoding a typed struct that holds an `any` value and a list of
//! timestamps in both data-section codecs (§12.3), through the walk that counts its depth and
//! checks the `any` value in that codec, and decoding it in both codecs.
//! `codec/encode/refused` and `codec/decode/refused` measure classifying a NaN refused by
//! `json` and a truncated integer refused by `cbor`.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use pavia_codec::{decode, encode};
use pavia_contract::schema::{Definition, Field, Primitive, Struct, Type, Types};
use pavia_proto::data::{Codec, DataLimits, DecodeError, EncodeError, Value};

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

criterion_group!(benches, codec_encode, codec_decode, codec_refused);
criterion_main!(benches);
