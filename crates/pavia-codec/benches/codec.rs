//! Benchmarks of the public API: encoding a typed struct that holds an `any` value and a list of
//! timestamps in both data-section codecs (§12.3), through the walk that counts its depth and
//! checks the `any` value in that codec, and decoding it in both codecs.
//! `codec/encode/refused` and `codec/decode/refused` measure classifying a NaN refused by
//! `json` and a truncated integer refused by `cbor`.
//! `codec/compatibility/{cbor,json}` measures ignored extras (including tagged CBOR), known and
//! unknown variants, refusals, a 32-field scan at the decoded-size limit and a refused catch-all write.
//! `codec/typed_event/{cbor,json}` compares encoding and decoding a list of timestamps in a
//! Rust event with encoding and decoding its normalized value.
//! `codec/typed_shapes` measures `to_value` and `from_value` for scalars, collections, tuples,
//! derived structs and enums, including skipped fields, catch-alls and conversion errors.
//! `duplicate_map_key/btree` and `duplicate_map_key/hash` measure repeated keys in map reads.
//! `wide_struct` includes CBOR encoding on write and measures decoding separately. Its read
//! and decode inputs each have 24 declared fields and 24 extra fields in reverse order.

use std::collections::{BTreeMap, HashMap};
use std::hint::black_box;

use criterion::measurement::WallTime;
use criterion::{BatchSize, BenchmarkGroup, Criterion, criterion_group, criterion_main};
use pavia_codec::{ErrorKind, Problem, decode, encode, from_value, to_value};
use pavia_contract::schema::{Definition, Enum, Field, Primitive, Struct, Type, Types, Variant};
use pavia_contract::{Bytes, Contract, ContractValue, Timestamp, TypeTable, Uuid, ValueError};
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
      .kind()
  };
  assert_eq!(refuse_nan(), ErrorKind::Unencodable(EncodeError::NotJson));
  c.bench_function("codec/encode/refused", |b| b.iter(refuse_nan));

  let limits = DataLimits::default();
  let refuse_truncated = || {
    decode(&ty, &types, black_box(&[0x18]), Codec::Cbor, &limits)
      .expect_err("the CBOR integer is truncated")
      .kind()
  };
  assert_eq!(refuse_truncated(), ErrorKind::Undecodable(DecodeError::Malformed));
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
      (
        "closed_unit",
        &closed,
        text("New"),
        Problem::Value(ValueError::UnknownVariant("New".into())),
      ),
      (
        "closed_data",
        &closed,
        entry("New", nested()),
        Problem::Value(ValueError::UnknownVariant("New".into())),
      ),
      (
        "invalid_name",
        &open,
        text("a-b"),
        Problem::Value(ValueError::UnknownVariant("a-b".into())),
      ),
      (
        "name_64k",
        &open,
        text(&huge),
        Problem::Value(ValueError::UnknownVariant(bounded.clone())),
      ),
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
    let by_name = Type::Map(Box::new(open.clone()));
    let input = entry(&huge, text("New"));
    let write = || encode(&by_name, &types, black_box(&input), codec);
    let error = write().unwrap_err();
    assert_eq!(error.at(), format!("$[\"{bounded}\"]"));
    assert_eq!(error.problem(), &Problem::Value(ValueError::UnknownVariant("New".into())));
    group.bench_function("map_key_64k_write", |b| b.iter(write));
    let value = text("New");
    let write = || encode(&open, &types, black_box(&value), codec);
    assert_eq!(
      write().unwrap_err().problem(),
      &Problem::Value(ValueError::UnknownVariant("New".into()))
    );
    group.bench_function("refuse_write", |b| b.iter(write));
    group.finish();
  }
}

#[derive(Contract, Debug, PartialEq)]
struct Event {
  times: Vec<Timestamp>,
}

fn typed_event(c: &mut Criterion) {
  let event = Event {
    times: (0..TIMES)
      .map(|i| Timestamp::from_unix_millis((1_758_499_200 + i as i64) * 1000))
      .collect(),
  };
  let value = to_value(&event).unwrap();
  let mut table = TypeTable::new();
  let ty = table.add::<Event>();
  let types = table.finish().unwrap();
  let limits = DataLimits::default();
  for codec in [Codec::Cbor, Codec::Json] {
    let encode_value = || encode(&ty, &types, black_box(&value), codec).unwrap();
    let encode_rust = || {
      let normalized = to_value(black_box(&event)).unwrap();
      encode(&ty, &types, &normalized, codec).unwrap()
    };
    let bytes = encode_value();
    assert_eq!(encode_rust(), bytes);
    let decode_value = || decode(&ty, &types, black_box(&bytes), codec, &limits).unwrap();
    let decode_rust = || from_value::<Event>(decode_value(), limits).unwrap();
    assert_eq!(decode_value(), value);
    assert_eq!(decode_rust(), event);

    let mut group = c.benchmark_group(format!("codec/typed_event/{}", codec.name()));
    group.bench_function("encode_value", |b| b.iter(encode_value));
    group.bench_function("encode_rust", |b| b.iter(encode_rust));
    group.bench_function("decode_value", |b| b.iter(decode_value));
    group.bench_function("decode_rust", |b| b.iter(decode_rust));
    group.finish();
  }
}

#[derive(Contract, Debug, PartialEq)]
struct Reading {
  tick: u32,
  value: u32,
}

#[derive(Contract, Debug, PartialEq)]
enum NameError {
  Empty,
  TooLong { max: u32 },
}

#[derive(Contract, Debug, PartialEq)]
struct Empty;

#[derive(Contract, Debug, PartialEq)]
struct Id(u64);

#[derive(Contract, Debug, PartialEq)]
struct Pair(u32, String);

#[derive(Contract, Debug, PartialEq)]
#[pavia(open)]
enum Change {
  Added(Id),
  Moved(u32, u32),
  #[pavia(catch_all)]
  Unknown(String),
}

#[derive(Contract, Debug, PartialEq)]
struct Page {
  items: Vec<Option<Box<Change>>>,
  #[pavia(optional)]
  next: Option<String>,
}

fn shape<T: ContractValue + PartialEq + std::fmt::Debug>(group: &mut BenchmarkGroup<'_, WallTime>, name: &str, rust: T) {
  let write = || to_value(black_box(&rust)).unwrap();
  let value = write();
  let limits = DataLimits::default();
  let read = |v| from_value::<T>(v, limits).unwrap();
  assert_eq!(read(value.clone()), rust);
  group.bench_function(format!("{name}/write"), |b| b.iter(write));
  group.bench_function(format!("{name}/read"), |b| {
    b.iter_batched(|| value.clone(), read, BatchSize::SmallInput)
  });
}

fn wide_struct(group: &mut BenchmarkGroup<'_, WallTime>) {
  macro_rules! fields {
    ($($name:ident),+) => {
      #[derive(Contract, Debug, PartialEq)]
      struct Wide {
        $(
          #[pavia(optional)]
          $name: Option<String>,
        )+
      }

      impl Wide {
        fn sample() -> Self {
          Self { $($name: Some(stringify!($name).into())),+ }
        }
      }
    };
  }

  fields!(
    f0, f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14, f15, f16, f17, f18, f19, f20, f21, f22, f23
  );
  let rust = Wide::sample();
  let mut table = TypeTable::new();
  let ty = table.add::<Wide>();
  let types = table.finish().unwrap();
  let limits = DataLimits::default();
  let normalized = to_value(&rust).unwrap();
  let write = || {
    let value = to_value(black_box(&rust)).unwrap();
    encode(&ty, &types, &value, Codec::Cbor).unwrap()
  };
  assert_eq!(write(), encode(&ty, &types, &normalized, Codec::Cbor).unwrap());

  let Value::Map(mut entries) = normalized.clone() else {
    unreachable!("Wide is a record")
  };
  let Value::Map(extra) = wide_map(24) else {
    unreachable!("wide_map returns a map")
  };
  entries.extend(extra);
  entries.reverse();
  let input = Value::Map(entries);
  let read = |value| from_value::<Wide>(value, limits).unwrap();
  let encoded = bytes(&input, Codec::Cbor);
  let decode_value = || decode(&ty, &types, black_box(&encoded), Codec::Cbor, &limits).unwrap();
  assert_eq!(read(input.clone()), rust);
  assert_eq!(decode_value(), normalized);

  group.bench_function("wide_struct/write", |b| b.iter(write));
  group.bench_function("wide_struct/read", |b| {
    b.iter_batched(|| input.clone(), read, BatchSize::SmallInput)
  });
  group.bench_function("wide_struct/decode", |b| b.iter(decode_value));
}

fn typed_shapes(c: &mut Criterion) {
  let mut group = c.benchmark_group("codec/typed_shapes");
  shape(&mut group, "unit", ());
  shape(
    &mut group,
    "integers",
    (i8::MIN, i16::MIN, i32::MIN, i64::MIN, u8::MAX, u16::MAX, u32::MAX, u64::MAX),
  );
  shape(
    &mut group,
    "scalars",
    (
      true,
      0.25_f32,
      0.1_f64,
      String::from("name"),
      Timestamp::from_unix_millis(-1234),
      Uuid::from_bytes([7; 16]),
    ),
  );
  shape(&mut group, "list", vec![42_u8; 64]);
  shape(&mut group, "bytes", Bytes::new(vec![42; 64]));
  let map: BTreeMap<_, _> = (0_u32..16).map(|n| (format!("k{n}"), n)).collect();
  shape(&mut group, "hash_map", map.clone().into_iter().collect::<HashMap<_, _>>());
  shape(&mut group, "tree_map", map);
  shape(&mut group, "tuple1", (1,));
  shape(&mut group, "tuple2", (1, 2));
  shape(&mut group, "tuple3", (1, 2, 3));
  shape(&mut group, "tuple4", (1, 2, 3, 4));
  shape(&mut group, "tuple5", (1, 2, 3, 4, 5));
  shape(&mut group, "tuple7", (1, 2, 3, 4, 5, 6, 7));
  shape(&mut group, "reading", Reading { tick: 5, value: 30 });
  shape(&mut group, "empty", NameError::Empty);
  shape(&mut group, "too_long", NameError::TooLong { max: 40 });
  shape(&mut group, "unit_struct", Empty);
  shape(&mut group, "alias", Id(5));
  shape(&mut group, "pair", Pair(4, "four".into()));
  shape(
    &mut group,
    "nested",
    Page {
      items: vec![
        Some(Box::new(Change::Added(Id(1)))),
        None,
        Some(Box::new(Change::Moved(3, 4))),
      ],
      next: Some("cursor".into()),
    },
  );

  let limits = DataLimits::default();
  let skipped = Value::Map(vec![(text("items"), Value::Array(vec![])), (text("extra"), wide_map(8))]);
  let skip = |v| from_value::<Page>(v, limits).unwrap();
  assert_eq!(
    skip(skipped.clone()),
    Page {
      items: vec![],
      next: None
    }
  );
  group.bench_function("skip", |b| b.iter_batched(|| skipped.clone(), skip, BatchSize::SmallInput));
  let read = |v| from_value::<Change>(v, limits).unwrap();
  let unknown = Change::Unknown("New".into());
  assert_eq!(read(text("New")), unknown);
  group.bench_function("catch_all/read", |b| {
    b.iter_batched(|| text("New"), read, BatchSize::SmallInput)
  });
  let refuse = || to_value(black_box(&unknown)).unwrap_err();
  assert_eq!(refuse().problem(), &Problem::Value(ValueError::CatchAllNotEncodable));
  group.bench_function("catch_all/write", |b| b.iter(refuse));

  wide_struct(&mut group);
  typed_refusals(&mut group, limits);
  group.finish();
}

fn repeated_key_read<T: ContractValue + std::fmt::Debug>(
  group: &mut BenchmarkGroup<'_, WallTime>,
  name: &str,
  repeated: &Value,
  limits: DataLimits,
) {
  let read = |v| from_value::<T>(v, limits).unwrap_err();
  assert_eq!(
    read(repeated.clone()).problem(),
    &Problem::Value(ValueError::DuplicateKey("tick".into()))
  );
  group.bench_function(name, |b| b.iter_batched(|| repeated.clone(), read, BatchSize::SmallInput));
}

fn typed_refusals(group: &mut BenchmarkGroup<'_, WallTime>, limits: DataLimits) {
  let malformed = Value::Map(vec![(Value::Text("k".repeat(65_536)), Value::Null)]);
  let bad_key = |v| from_value::<BTreeMap<String, u8>>(v, limits).unwrap_err();
  assert_eq!(bad_key(malformed.clone()).at(), format!("$[\"{}…\"]", "k".repeat(255)));
  group.bench_function("map_key_64k", |b| {
    b.iter_batched(|| malformed.clone(), bad_key, BatchSize::LargeInput)
  });
  let repeated = Value::Map(vec![(text("tick"), Value::Unsigned(1)); 2]);
  repeated_key_read::<Reading>(group, "duplicate", &repeated, limits);
  repeated_key_read::<BTreeMap<String, u8>>(group, "duplicate_map_key/btree", &repeated, limits);
  repeated_key_read::<HashMap<String, u8>>(group, "duplicate_map_key/hash", &repeated, limits);
  let time = Timestamp::from_unix_millis(i64::MAX);
  let invalid_time = || to_value(black_box(&time)).unwrap_err();
  assert_eq!(invalid_time().problem(), &Problem::Value(ValueError::OutOfRange("timestamp")));
  group.bench_function("bad_timestamp", |b| b.iter(invalid_time));
  let page = Page {
    items: vec![Some(Box::new(Change::Unknown("New".into())))],
    next: None,
  };
  let nested = || to_value(black_box(&page)).unwrap_err();
  assert_eq!(nested().at(), "$.items[0]");
  group.bench_function("nested_error", |b| b.iter(nested));
  let wrong = || from_value::<Reading>(black_box(Value::Null), limits).unwrap_err();
  assert_eq!(wrong().problem(), &Problem::Value(ValueError::Expected("a map")));
  group.bench_function("wrong_form", |b| b.iter(wrong));
  let over_budget = || {
    from_value::<Box<u64>>(
      black_box(Value::Unsigned(1)),
      DataLimits {
        max_decoded: 7,
        ..limits
      },
    )
    .unwrap_err()
  };
  assert_eq!(over_budget().problem(), &Problem::Value(ValueError::OverBudget));
  group.bench_function("over_budget", |b| b.iter(over_budget));
  let too_deep = || from_value::<Empty>(black_box(Value::Map(vec![])), DataLimits { max_depth: 0, ..limits }).unwrap_err();
  assert_eq!(too_deep().problem(), &Problem::Value(ValueError::TooDeep));
  group.bench_function("too_deep", |b| b.iter(too_deep));
  let types = Types::new();
  let list = (0..17).fold(Type::from(Primitive::Any), |inner, _| Type::List(Box::new(inner)));
  let arrays = (0..17).fold(Value::Null, |item, _| Value::Array(vec![item]));
  let encode_too_deep = || encode(&list, &types, black_box(&arrays), Codec::Cbor).unwrap_err().kind();
  assert_eq!(encode_too_deep(), ErrorKind::TooDeep);
  group.bench_function("encode_too_deep", |b| b.iter(encode_too_deep));
}

criterion_group!(
  benches,
  codec_encode,
  codec_decode,
  codec_refused,
  codec_compatibility,
  typed_event,
  typed_shapes
);
criterion_main!(benches);
