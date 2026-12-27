//! Benchmarks of the public API: the data-section codecs (§5.5) on a 100-item value, `json`
//! decoding of 100 long strings, plain and escaped (`data/decode/json_strings_{plain,escaped}`; §12.3), `cbor`
//! decoding of an array of the most one-byte items the decoded-size limit admits and of one more
//! (`data/decode/{cbor,json}_{budget,past_budget}`; §12.3, §14), `cbor` decoding of arrays of 1025
//! one-byte items under that limit (`data/decode/cbor_nested_budget`; §12.3, §14), `cbor`
//! decoding of 100 items each under tag runs split around an array (§12.3), `cbor` decoding and
//! encoding of one map of 100 entries with keys of every kind the duplicate-key check compares
//! (§12.3), `cbor` decoding of small maps whose keys are maps (§12.3), `cbor` decoding and encoding
//! of maps keyed by large keys (`data/{decode,encode}/cbor_key_{chain,large,near_duplicates}`:
//! maps nested as keys around a large array, one large array key, and 16 keys that differ only in
//! their last item; §12.3), refusing such a map whose last two keys are one key
//! (`data/{decode,encode}/cbor_key_repeated`, which compares them by their encoded bytes; §12.3),
//! `cbor` decoding and encoding of maps keyed by maps at every level of a key
//! (`data/{decode,encode}/cbor_key_ladder` and `data/decode/cbor_key_ladder_127`: maps nested as
//! keys, each also keyed by three two-item arrays, to the default depth and to the ceiling, which
//! only a receiver reads, since encoders stop at 16; `data/decode/cbor_key_tree`: a binary tree of
//! maps keyed by maps; §12.3), and the depth check a server runs on it before
//! sending it (§12.3), a server session handling the minimal WebSocket HELLO vector (§7.1), the
//! same HELLO with an unknown key whose value is a map keyed by maps (§5.4.1), the same HELLO with
//! that key holding near-duplicate array keys, a chain of maps nested as keys or a ladder of them
//! that fills the header (`session/hello_key_{near_duplicates,chain,ladder}`), and with the last
//! two of those array keys made one key (`session/hello_key_repeated`), answering it with WELCOME
//! (§7.2), and answering the unary CALL vector with RESULT (§8.2, §8.4), taking a CALL tracked as a
//! client stream with its ITEMs and END (§6.3, §8.3), taking a client stream's items and END with
//! `Session::take_item` (`session/client_stream_take`) and cutting one at an empty ITEM
//! (`session/client_stream_cut`; §6.4, §8.3), cancelling one behind its ITEMs
//! (`session/client_stream_cancel`; §6.3, §8.5), sending 8 ITEMs and END on a server-stream call
//! (`session/server_stream`, §8.3), refusing a CALL beyond `max_calls` (§6.5),
//! ending on the peer's CLOSE with zero or 25 open calls (§7.7, §15.1), session-ID parsing, metadata-name parsing
//! (§8.7), and validating a session configuration (§16).

use std::hint::black_box;
use std::time::{Duration, Instant};

use bytes::Bytes;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use pavia_proto::data::{self, Codec, DataLimits, DecodeError, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::frame::MetaName;
use pavia_proto::registry::{CloseCode, StatusCode};
use pavia_proto::session::{Command, Config, Input, Output, Session, Taken, ValidConfig};
use pavia_proto::session_id::SessionId;
use pavia_proto::user_id::{MAX_USER_ID_BYTES, UserId};

fn handshake_case(id: &str) -> Bytes {
  let doc = pavia_vectors::load(&pavia_vectors::vectors_dir().join("frames/handshake.json"));
  let case = doc["cases"]
    .as_array()
    .and_then(|cases| cases.iter().find(|case| case["id"] == id))
    .unwrap_or_else(|| panic!("handshake.json has the {id} case"));
  Bytes::from(pavia_vectors::hex(case["hex"].as_str().expect("the case has hex bytes")))
}

fn hello_ws() -> Bytes {
  handshake_case("hello-minimal-ws")
}

fn authenticated() -> Input {
  Input::Authenticated {
    session: SessionId::from_random([0x5a; 16]),
    user: Some(UserId::parse("user-1").expect("a valid user ID")),
  }
}

fn drain(session: &mut Session) {
  while let Some(output) = session.poll_output() {
    black_box(output);
  }
}

fn greeted(config: &ValidConfig, hello: &Bytes, now: Instant) -> Session {
  let mut session = Session::server(config, now);
  session.handle_input(Input::Message(hello.clone()), now);
  drain(&mut session);
  session
}

fn established(config: &ValidConfig, hello: &Bytes, now: Instant) -> Session {
  let mut session = greeted(config, hello, now);
  session.handle_input(authenticated(), now);
  drain(&mut session);
  session
}

fn order(index: u32) -> Value {
  Value::Map(vec![
    (Value::Text("id".into()), Value::Unsigned(index.into())),
    (Value::Text("sku".into()), Value::Text(format!("SKU-{index:05}"))),
    (Value::Text("price".into()), Value::Float(f64::from(index) * 1.25)),
    (Value::Text("delta".into()), Value::Negative(index.into())),
    (Value::Text("paid".into()), Value::Bool(index.is_multiple_of(2))),
    (Value::Text("note".into()), Value::Null),
  ])
}

fn orders() -> Value {
  Value::Map(vec![
    (Value::Text("page".into()), Value::Unsigned(1)),
    (Value::Text("items".into()), Value::Array((0..100).map(order).collect())),
  ])
}

fn data_codecs(c: &mut Criterion) {
  let value = orders();
  let limits = ValidConfig::default().data_limits();
  for codec in [Codec::Cbor, Codec::Json] {
    let mut encoded = Vec::new();
    data::encode(&value, codec, &mut encoded).expect("the value encodes");
    c.bench_function(&format!("data/encode/{}", codec.name()), |b| {
      b.iter(|| {
        let mut out = Vec::with_capacity(encoded.len());
        data::encode(black_box(&value), codec, &mut out).expect("the value encodes");
        out
      });
    });
    c.bench_function(&format!("data/decode/{}", codec.name()), |b| {
      b.iter(|| data::decode(black_box(&encoded), codec, &limits).expect("the bytes decode"));
    });
  }
}

/// A `json` object of 100 distinct keys, past the 16 the repeat check compares in place, so the
/// decode sorts a record for each.
fn data_json_keys_sorted(c: &mut Criterion) {
  let limits = ValidConfig::default().data_limits();
  let object = Value::Map(
    (0..100_u64)
      .map(|key| (Value::Text(format!("key{key:03}")), Value::Unsigned(key)))
      .collect(),
  );
  let mut encoded = Vec::new();
  data::encode(&object, Codec::Json, &mut encoded).expect("the value encodes");
  assert_eq!(data::decode(&encoded, Codec::Json, &limits).as_ref(), Ok(&object));
  c.bench_function("data/decode/json_keys_sorted", |b| {
    b.iter(|| data::decode(black_box(&encoded), Codec::Json, &limits).expect("the bytes decode"));
  });
}

/// A `json` array of 100 strings of 1000 characters, plain and with an escape every 10 characters:
/// each string is checked to its closing quote and charged before its text is built.
fn data_json_strings(c: &mut Criterion) {
  let limits = ValidConfig::default().data_limits();
  for (name, piece, text) in [
    ("plain", "abcdefghij", "abcdefghij"),
    ("escaped", "abcdefgh\\n", "abcdefgh\n"),
  ] {
    let input = format!("[{}]", vec![format!("\"{}\"", piece.repeat(100)); 100].join(",")).into_bytes();
    let expected = Value::Array(vec![Value::Text(text.repeat(100)); 100]);
    assert_eq!(data::decode(&input, Codec::Json, &limits).as_ref(), Ok(&expected));
    c.bench_function(&format!("data/decode/json_strings_{name}"), |b| {
      b.iter(|| data::decode(black_box(&input), Codec::Json, &limits).expect("the bytes decode"));
    });
  }
}

/// An array of `items` zeros in `codec`, the cheapest input to write that decodes to the most
/// values: one byte each in `cbor` (an array of indefinite length), two in `json`.
fn zeros(items: usize, codec: Codec) -> Vec<u8> {
  match codec {
    Codec::Cbor => [&[0x9f][..], &vec![0x00; items], &[0xff]].concat(),
    Codec::Json => format!("[{}]", vec!["0"; items].join(",")).into_bytes(),
  }
}

const VALUE_COST: usize = 32;

/// The most items an array of indefinite length, or in `json`, can hold within `max_decoded`: it
/// reserves 4 slots, then doubles, and each slot costs 32 bytes besides the array's own.
fn most_items(max_decoded: usize) -> usize {
  let slots = max_decoded / VALUE_COST - 1;
  1 << slots.ilog2()
}

fn data_decode_budget(c: &mut Criterion) {
  let limits = DataLimits::default();
  let items = most_items(limits.max_decoded);
  for codec in [Codec::Cbor, Codec::Json] {
    let within = zeros(items, codec);
    let past = zeros(items + 1, codec);
    assert!(
      matches!(data::decode(&within, codec, &limits), Ok(Value::Array(array)) if array.len() == items),
      "the input of data/decode/{}_budget decodes within the budget",
      codec.name()
    );
    assert_eq!(
      data::decode(&past, codec, &limits),
      Err(DecodeError::OverBudget),
      "the input of data/decode/{}_past_budget is refused",
      codec.name()
    );
    c.bench_function(&format!("data/decode/{}_budget", codec.name()), |b| {
      b.iter(|| data::decode(black_box(&within), codec, &limits).expect("the bytes decode"));
    });
    c.bench_function(&format!("data/decode/{}_past_budget", codec.name()), |b| {
      b.iter(|| data::decode(black_box(&past), codec, &limits).expect_err("the bytes are refused"));
    });
  }
}

/// 127 definite arrays, each of 1025 one-byte items of indefinite length, which reserve 2048 slots
/// each: the most that decode within the default decoded-size limit, as the first of 128 does not.
fn data_decode_nested_budget(c: &mut Criterion) {
  let limits = DataLimits::default();
  let (outer, inner) = (127, 1025);
  let member = [&[0x9f][..], &vec![0x00; inner], &[0xff]].concat();
  let data = [&[0x98, outer][..], &member.repeat(usize::from(outer))].concat();
  assert!(
    matches!(data::decode(&data, Codec::Cbor, &limits), Ok(Value::Array(array)) if array.len() == usize::from(outer)),
    "the input of data/decode/cbor_nested_budget decodes within the budget"
  );
  let past = [&[0x98, outer + 1][..], &member.repeat(usize::from(outer) + 1)].concat();
  assert_eq!(
    data::decode(&past, Codec::Cbor, &limits),
    Err(DecodeError::OverBudget),
    "one more array is past the budget"
  );
  c.bench_function("data/decode/cbor_nested_budget", |b| {
    b.iter(|| data::decode(black_box(&data), Codec::Cbor, &limits).expect("the bytes decode"));
  });
}

/// 100 items, each 8 tags around an array that holds 8 tags around an integer: 16 tags on every
/// path, the default limit.
fn tag_runs() -> Value {
  let tagged = |tags: usize, item: Value| (0..tags).fold(item, |item, _| Value::Tag(1, Box::new(item)));
  Value::Array(
    (0..100)
      .map(|index| tagged(8, Value::Array(vec![tagged(8, Value::Unsigned(index))])))
      .collect(),
  )
}

fn data_decode_tags(c: &mut Criterion) {
  let value = tag_runs();
  let limits = ValidConfig::default().data_limits();
  let mut encoded = Vec::new();
  data::encode(&value, Codec::Cbor, &mut encoded).expect("the value encodes");
  assert_eq!(data::decode(&encoded, Codec::Cbor, &limits).as_ref(), Ok(&value));
  c.bench_function("data/decode/cbor_tags", |b| {
    b.iter(|| data::decode(black_box(&encoded), Codec::Cbor, &limits).expect("the bytes decode"));
  });
}

/// One map of 100 entries whose keys take turns as text, an unsigned integer, a byte string and a
/// one-item array, so the duplicate-key check (§12.3) meets every kind of key it compares.
fn mixed_key_map() -> Value {
  Value::Map(
    (0..100_u64)
      .map(|index| {
        let key = match index % 4 {
          0 => Value::Text(format!("field-{index:03}")),
          1 => Value::Unsigned(index),
          2 => Value::Bytes(index.to_be_bytes().to_vec()),
          _ => Value::Array(vec![Value::Unsigned(index)]),
        };
        (key, Value::Unsigned(index))
      })
      .collect(),
  )
}

fn data_decode_map(c: &mut Criterion) {
  let value = mixed_key_map();
  let limits = ValidConfig::default().data_limits();
  let mut encoded = Vec::new();
  data::encode(&value, Codec::Cbor, &mut encoded).expect("the value encodes");
  assert_eq!(encoded.len(), 766, "the input of the client's data/decode/cbor_map_any");
  assert_eq!(data::decode(&encoded, Codec::Cbor, &limits).as_ref(), Ok(&value));
  c.bench_function("data/decode/cbor_map_any", |b| {
    b.iter(|| data::decode(black_box(&encoded), Codec::Cbor, &limits).expect("the bytes decode"));
  });
  c.bench_function("data/encode/cbor_map_any", |b| {
    b.iter(|| {
      let mut out = Vec::with_capacity(encoded.len());
      data::encode(black_box(&value), Codec::Cbor, &mut out).expect("the value encodes");
      out
    });
  });
}

/// 32 maps of 8 entries whose keys are one-entry maps, so the duplicate-key check (§12.3) compares
/// every key by its encoded bytes.
fn map_keyed_maps() -> Value {
  Value::Array(
    (0..32_u64)
      .map(|map| {
        Value::Map(
          (0..8_u64)
            .map(|entry| {
              let key = Value::Map(vec![(Value::Text("id".to_owned()), Value::Unsigned(map * 8 + entry))]);
              (key, Value::Unsigned(entry))
            })
            .collect(),
        )
      })
      .collect(),
  )
}

fn data_decode_map_keys(c: &mut Criterion) {
  let value = map_keyed_maps();
  let limits = ValidConfig::default().data_limits();
  let mut encoded = Vec::new();
  data::encode(&value, Codec::Cbor, &mut encoded).expect("the value encodes");
  assert_eq!(encoded.len(), 1802, "the input of the client's data/decode/cbor_map_keys");
  assert_eq!(data::decode(&encoded, Codec::Cbor, &limits).as_ref(), Ok(&value));
  c.bench_function("data/decode/cbor_map_keys", |b| {
    b.iter(|| data::decode(black_box(&encoded), Codec::Cbor, &limits).expect("the bytes decode"));
  });
}

/// `count` integers, item `i` holding `i % 24`, each one byte in `cbor`.
fn residues(count: u64) -> Vec<Value> {
  (0..count).map(|index| Value::Unsigned(index % 24)).collect()
}

/// `inner` as the key of `levels` maps nested as keys, each with the value null.
fn chained_key(levels: usize, inner: Value) -> Value {
  (0..levels).fold(inner, |key, _| Value::Map(vec![(key, Value::Null)]))
}

/// One map of `keys` keys, each an array of `items` [`residues`] that differs from the others only
/// in its last item, the key's index.
fn near_duplicate_keys(keys: u64, items: u64) -> Value {
  Value::Map(
    (0..keys)
      .map(|key| {
        let mut array = residues(items);
        if let Some(last) = array.last_mut() {
          *last = Value::Unsigned(key);
        }
        (Value::Array(array), Value::Null)
      })
      .collect(),
  )
}

/// The shapes that make a duplicate-key check (§12.3) walk large keys: 15 maps nested as keys
/// around an array of 65536 integers (depth 16, the default limit), one map keyed by that array,
/// and one map of 16 keys of 4096 integers each that differ only in their last item.
fn large_key_shapes() -> [(&'static str, Value, usize); 3] {
  [
    ("chain", chained_key(15, Value::Array(residues(65_536))), 65_571),
    ("large", chained_key(1, Value::Array(residues(65_536))), 65_543),
    ("near_duplicates", near_duplicate_keys(16, 4096), 65_601),
  ]
}

fn data_large_keys(c: &mut Criterion) {
  let limits = ValidConfig::default().data_limits();
  for (name, value, length) in large_key_shapes() {
    let mut encoded = Vec::new();
    data::encode(&value, Codec::Cbor, &mut encoded).expect("the value encodes");
    assert_eq!(encoded.len(), length, "the input of the client's data/decode/cbor_key_{name}");
    assert_eq!(data::decode(&encoded, Codec::Cbor, &limits).as_ref(), Ok(&value));
    c.bench_function(&format!("data/decode/cbor_key_{name}"), |b| {
      b.iter(|| data::decode(black_box(&encoded), Codec::Cbor, &limits).expect("the bytes decode"));
    });
    c.bench_function(&format!("data/encode/cbor_key_{name}"), |b| {
      b.iter(|| {
        let mut out = Vec::with_capacity(encoded.len());
        data::encode(black_box(&value), Codec::Cbor, &mut out).expect("the value encodes");
        out
      });
    });
  }
}

/// [`near_duplicate_keys`] with its last key equal to the one before it: the two keys share a
/// digest, so the decoder and the encoder compare them by the bytes the encoder writes before they
/// refuse the map (§12.3).
fn data_repeated_key(c: &mut Criterion) {
  let limits = ValidConfig::default().data_limits();
  let Value::Map(mut entries) = near_duplicate_keys(16, 4096) else {
    panic!("near_duplicate_keys is a map");
  };
  let mut encoded = Vec::new();
  data::encode(&Value::Map(entries.clone()), Codec::Cbor, &mut encoded).expect("the value encodes");
  let last_item = encoded.len() - 2;
  assert_eq!(encoded[last_item], 15, "the last item of the last key");
  encoded[last_item] = 14;
  entries[15].0 = entries[14].0.clone();
  let value = Value::Map(entries);
  assert_eq!(
    data::decode(&encoded, Codec::Cbor, &limits),
    Err(data::DecodeError::DuplicateKey)
  );
  assert_eq!(
    data::encode(&value, Codec::Cbor, &mut Vec::new()),
    Err(data::EncodeError::DuplicateKey)
  );
  c.bench_function("data/decode/cbor_key_repeated", |b| {
    b.iter(|| data::decode(black_box(&encoded), Codec::Cbor, &limits).expect_err("the map repeats a key"));
  });
  c.bench_function("data/encode/cbor_key_repeated", |b| {
    b.iter(|| {
      let mut out = Vec::with_capacity(encoded.len());
      data::encode(black_box(&value), Codec::Cbor, &mut out).expect_err("the map repeats a key")
    });
  });
}

/// `inner` as the key of `levels` maps nested as keys, each map also keyed by `siblings` two-item
/// arrays `[level, sibling]`, each entry with the value null.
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

/// A binary tree of maps keyed by maps, `levels` deep: each map has two keys, its two subtrees,
/// and each leaf is a one-item array holding its own number.
fn tree_key(levels: u32, seed: u64) -> Value {
  if levels == 0 {
    return Value::Array(vec![Value::Unsigned(seed)]);
  }
  Value::Map(vec![
    (tree_key(levels - 1, seed * 2), Value::Null),
    (tree_key(levels - 1, seed * 2 + 1), Value::Null),
  ])
}

/// The shapes that put maps keyed by maps at every level of a key: 15 ladder maps around an array
/// of 65356 integers (depth 16, the default limit), a tree of maps keyed by maps 13 levels deep,
/// and 126 ladder maps around an array of 63844 integers (depth 127, the ceiling), with the depth
/// limit each is read with and whether its encoding is benched. Encoders stop at 16 (§12.3), so
/// the shape at the ceiling is written by [`written`].
fn keyed_key_shapes() -> [(&'static str, Value, usize, usize, bool); 3] {
  [
    ("ladder", ladder_key(15, Value::Array(residues(65_356)), 3), 65_569, 16, true),
    ("tree", tree_key(13, 0), 57_061, 16, false),
    (
      "ladder_127",
      ladder_key(126, Value::Array(residues(65_356 - 126 * 12)), 3),
      65_917,
      data::DEPTH_CEILING,
      false,
    ),
  ]
}

/// `value` in `cbor` as [`data::encode`] writes it, but at any depth: null, unsigned integers,
/// arrays and maps, the items of [`ladder_key`].
fn written(value: &Value, out: &mut Vec<u8>) {
  match value {
    Value::Null => out.push(0xf6),
    Value::Unsigned(n) => head(out, 0, *n),
    Value::Array(items) => {
      head(out, 4, items.len() as u64);
      for item in items {
        written(item, out);
      }
    }
    Value::Map(entries) => {
      head(out, 5, entries.len() as u64);
      for (key, item) in entries {
        written(key, out);
        written(item, out);
      }
    }
    other => panic!("written takes null, unsigned integers, arrays and maps, not {other:?}"),
  }
}

/// The head of a `cbor` item of `major` type with `argument` in its shortest form.
fn head(out: &mut Vec<u8>, major: u8, argument: u64) {
  let bytes = argument.to_be_bytes();
  let (info, width) = match argument {
    0..=23 => (bytes[7], 0),
    24..=0xff => (24, 1),
    0x100..=0xffff => (25, 2),
    0x1_0000..=0xffff_ffff => (26, 4),
    _ => (27, 8),
  };
  out.push((major << 5) | info);
  out.extend_from_slice(&bytes[8 - width..]);
}

fn data_keyed_keys(c: &mut Criterion) {
  let ladder = ladder_key(15, Value::Array(residues(65_356)), 3);
  let (mut by_hand, mut by_encoder) = (Vec::new(), Vec::new());
  written(&ladder, &mut by_hand);
  data::encode(&ladder, Codec::Cbor, &mut by_encoder).expect("the ladder encodes");
  assert_eq!(by_hand, by_encoder, "written writes what the encoder writes");
  for (name, value, length, max_depth, encodes) in keyed_key_shapes() {
    let limits = DataLimits {
      max_depth,
      ..DataLimits::peer()
    };
    let mut encoded = Vec::new();
    if max_depth > DataLimits::peer().max_depth {
      written(&value, &mut encoded);
    } else {
      data::encode(&value, Codec::Cbor, &mut encoded).expect("the value encodes");
    }
    assert_eq!(encoded.len(), length, "the input of data/decode/cbor_key_{name}");
    assert_eq!(data::decode(&encoded, Codec::Cbor, &limits).as_ref(), Ok(&value));
    c.bench_function(&format!("data/decode/cbor_key_{name}"), |b| {
      b.iter(|| data::decode(black_box(&encoded), Codec::Cbor, &limits).expect("the bytes decode"));
    });
    if encodes {
      c.bench_function(&format!("data/encode/cbor_key_{name}"), |b| {
        b.iter(|| {
          let mut out = Vec::with_capacity(encoded.len());
          data::encode(black_box(&value), Codec::Cbor, &mut out).expect("the value encodes");
          out
        });
      });
    }
  }
}

fn data_admits_depth(c: &mut Criterion) {
  let value = orders();
  let limits = DataLimits::peer();
  assert!(limits.admits_depth(&value), "the value is within the peer's limits");
  c.bench_function("data/admits", |b| b.iter(|| limits.admits_depth(black_box(&value))));
}

fn session_config_validate(c: &mut Criterion) {
  c.bench_function("session/config_validate", |b| {
    b.iter(|| black_box(Config::default()).validate().expect("the default config is valid"));
  });
}

fn session_hello(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = hello_ws();
  let now = Instant::now();
  c.bench_function("session/hello", |b| {
    b.iter(|| {
      let mut session = Session::server(&config, now);
      session.handle_input(Input::Message(black_box(hello.clone())), now);
      while let Some(output) = session.poll_output() {
        black_box(output);
      }
    });
  });
}

/// The `hello-minimal-ws` HELLO with one more key, 99, which the session does not know and ignores
/// (§5.4.1): its value is a map of 8 entries whose keys are one-entry maps, so the header decoder
/// compares every one of them by the bytes a data section writes for it (§12.3).
const HELLO_MAP_KEYS: &str = "00 01 00 40 48 40 46 a4 0e 81 01 10 81 64 63 62 6f 72 12 81 65 63 61 6c 6c 73 18 63 a8 \
  a1 62 69 64 00 00 a1 62 69 64 01 01 a1 62 69 64 02 02 a1 62 69 64 03 03 \
  a1 62 69 64 04 04 a1 62 69 64 05 05 a1 62 69 64 06 06 a1 62 69 64 07 07";

fn session_hello_map_keys(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = Bytes::from(pavia_vectors::hex(HELLO_MAP_KEYS));
  let now = Instant::now();
  let outputs = |hello: &Bytes| {
    let mut session = Session::server(&config, now);
    session.handle_input(Input::Message(hello.clone()), now);
    std::iter::from_fn(|| session.poll_output()).collect::<Vec<Output>>()
  };
  assert_eq!(outputs(&hello), outputs(&hello_ws()), "the session ignores key 99");
  let mut repeated = hello.to_vec();
  let last_id = repeated.len() - 2;
  repeated[last_id] = 0x06;
  assert_ne!(
    outputs(&Bytes::from(repeated)),
    outputs(&hello_ws()),
    "the header decoder compares the keys under key 99"
  );
  c.bench_function("session/hello_map_keys", |b| {
    b.iter(|| {
      let mut session = Session::server(&config, now);
      session.handle_input(Input::Message(black_box(hello.clone())), now);
      drain(&mut session);
    });
  });
}

/// `n` as the shortest QUIC varint (§5.1), for lengths up to 2^30 − 1.
fn varint(n: usize) -> Vec<u8> {
  match u32::try_from(n).expect("a frame length fits 30 bits") {
    small @ 0..=0x3f => vec![small as u8],
    medium @ 0x40..=0x3fff => (medium as u16 | 0x4000).to_be_bytes().to_vec(),
    large => (large | 0x8000_0000).to_be_bytes().to_vec(),
  }
}

/// The header of the `hello-minimal-ws` HELLO with one more key, 99, whose value is `value`, which
/// the session ignores (§5.4.1).
fn hello_header_with_key_99(value: &Value) -> Vec<u8> {
  let minimal = hello_ws();
  assert_eq!(minimal[..6], [0x00, 0x01, 0x00, 0x14, 0x13, 0xa3], "a HELLO of three keys");
  let mut header = vec![0xa4];
  header.extend_from_slice(&minimal[6..]);
  header.extend([0x18, 0x63]);
  data::encode(value, Codec::Cbor, &mut header).expect("the value encodes");
  header
}

/// A HELLO on the control stream, as one WebSocket message, with the header `header`.
fn hello_message(header: &[u8]) -> Bytes {
  let mut frame = varint(header.len());
  frame.extend_from_slice(header);
  let mut message = vec![0x00, 0x01, 0x00];
  message.extend(varint(frame.len()));
  message.extend(frame);
  Bytes::from(message)
}

fn session_hello_large_keys(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let max_header = Config::default().max_header;
  let now = Instant::now();
  let outputs = |hello: &Bytes| {
    let mut session = Session::server(&config, now);
    session.handle_input(Input::Message(hello.clone()), now);
    std::iter::from_fn(|| session.poll_output()).collect::<Vec<Output>>()
  };
  let Value::Array(maps) = map_keyed_maps() else {
    panic!("map_keyed_maps is an array");
  };
  assert_eq!(
    hello_message(&hello_header_with_key_99(&maps[0])),
    pavia_vectors::hex(HELLO_MAP_KEYS),
    "the HELLO framing"
  );
  let unfilled = hello_header_with_key_99(&chained_key(14, Value::Array(residues(256)))).len() - 256;
  let chain = chained_key(14, Value::Array(residues((max_header - unfilled) as u64)));
  assert_eq!(
    hello_header_with_key_99(&chain).len(),
    max_header,
    "the chain fills the header"
  );
  let unfilled = hello_header_with_key_99(&ladder_key(14, Value::Array(residues(256)), 3)).len() - 256;
  let ladder = ladder_key(14, Value::Array(residues((max_header - unfilled) as u64)), 3);
  assert_eq!(
    hello_header_with_key_99(&ladder).len(),
    max_header,
    "the ladder fills the header"
  );
  let near_duplicates = near_duplicate_keys(16, 960);
  let shapes = [
    ("near_duplicates", near_duplicates.clone(), near_duplicates, 2),
    ("chain", chain, chained_key(13, near_duplicate_keys(2, 8000)), 15),
    ("ladder", ladder.clone(), ladder, 2),
  ];
  for (name, value, probe, from_end) in shapes {
    let header = hello_header_with_key_99(&value);
    assert!(header.len() <= max_header, "{name}: the header fits the default limit");
    let hello = hello_message(&header);
    assert_eq!(outputs(&hello), outputs(&hello_ws()), "{name}: the session ignores key 99");
    let mut repeated = hello_header_with_key_99(&probe);
    assert!(repeated.len() <= max_header, "{name}: the probe fits the default limit");
    assert_eq!(
      outputs(&hello_message(&repeated)),
      outputs(&hello_ws()),
      "{name}: distinct keys"
    );
    let index = repeated.len() - from_end;
    assert!(repeated[index] > 0, "{name}: the last item of the last key");
    repeated[index] -= 1;
    assert_ne!(
      outputs(&hello_message(&repeated)),
      outputs(&hello_ws()),
      "{name}: the header decoder compares the keys under key 99"
    );
    c.bench_function(&format!("session/hello_key_{name}"), |b| {
      b.iter(|| {
        let mut session = Session::server(&config, now);
        session.handle_input(Input::Message(black_box(hello.clone())), now);
        drain(&mut session);
      });
    });
  }
  let mut header = hello_header_with_key_99(&near_duplicate_keys(16, 960));
  let last_item = header.len() - 2;
  assert_eq!(header[last_item], 15, "the last item of the last key");
  header[last_item] = 14;
  let refused = hello_message(&header);
  assert_ne!(
    outputs(&refused),
    outputs(&hello_ws()),
    "the session refuses the HELLO whose last two keys under key 99 are one key"
  );
  c.bench_function("session/hello_key_repeated", |b| {
    b.iter(|| {
      let mut session = Session::server(&config, now);
      session.handle_input(Input::Message(black_box(refused.clone())), now);
      drain(&mut session);
    });
  });
}

fn session_welcome(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = hello_ws();
  let now = Instant::now();
  let mut session = greeted(&config, &hello, now);
  session.handle_input(authenticated(), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert!(
    matches!(outputs.as_slice(), [Output::Established { .. }, Output::Transmit(_)]),
    "{outputs:?}"
  );
  c.bench_function("session/welcome", |b| {
    b.iter_batched(
      || greeted(&config, &hello, now),
      |mut session| {
        session.handle_input(black_box(authenticated()), now);
        drain(&mut session);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

fn session_call(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = hello_ws();
  let call = handshake_case("call-unary-ws");
  let mut result = Vec::new();
  data::encode(&Value::Text("sent".into()), Codec::Cbor, &mut result).expect("the value encodes");
  let result = Bytes::from(result);
  let now = Instant::now();
  c.bench_function("session/call", |b| {
    b.iter_batched(
      || established(&config, &hello, now),
      |mut session| {
        session.handle_input(Input::Message(black_box(call.clone())), now);
        let mut stream = None;
        while let Some(output) = session.poll_output() {
          if let Output::Call { stream: called, .. } = &output {
            stream = Some(*called);
          }
          black_box(output);
        }
        let stream = stream.expect("the CALL reaches the driver");
        session.handle_input(
          Input::Command(Command::Result {
            stream,
            data: black_box(result.clone()),
          }),
          now,
        );
        drain(&mut session);
        assert_eq!(session.open_calls(), 0, "the RESULT completes the call");
        session
      },
      BatchSize::SmallInput,
    );
  });
}

fn session_call_deadline(c: &mut Criterion) {
  let config = ValidConfig::default();
  let hello = hello_ws();
  let call = Bytes::from(pavia_vectors::hex(
    "02 10 00 21 11 a3 02 69 63 68 61 74 2f 73 65 6e 64 04 18 64 05 00 82 67 67 65 6e 65 72 61 6c 65 68 65 6c 6c 6f",
  ));
  let now = Instant::now();
  let due = now + Duration::from_millis(100);
  c.bench_function("session/call_deadline", |b| {
    b.iter_batched(
      || established(&config, &hello, now),
      |mut session| {
        session.handle_input(Input::Message(black_box(call.clone())), now);
        assert!(matches!(session.poll_output(), Some(Output::Call { stream: 2, .. })));
        assert_eq!(session.poll_timeout(), Some(due));
        session.handle_input(Input::Timeout, due);
        assert_eq!(session.poll_output(), Some(Output::DeadlineExceeded { stream: 2 }));
        session.handle_input(
          Input::Command(Command::Error {
            stream: 2,
            code: StatusCode::DeadlineExceeded,
            msg: "deadline exceeded".into(),
            meta: None,
            detail: Bytes::new(),
          }),
          due,
        );
        drain(&mut session);
        assert_eq!(session.open_calls(), 0);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

fn session_poll_timeout_calls(c: &mut Criterion) {
  let config = ValidConfig::default();
  let now = Instant::now();
  let mut session = established(&config, &hello_ws(), now);
  let call = handshake_case("call-unary-ws");
  for stream in (2..=200).step_by(2) {
    let mut frame = varint(stream);
    frame.extend_from_slice(&call[1..]);
    session.handle_input(Input::Message(frame.into()), now);
    drain(&mut session);
  }
  assert_eq!(session.open_calls(), 100);
  assert_eq!(session.poll_timeout(), Some(now + Duration::from_secs(5)));
  c.bench_function("session/poll_timeout_calls", |b| {
    b.iter(|| black_box(&session).poll_timeout());
  });
}

/// CALL on stream 2 with shape 7: the `call-unary-ws` vector with a shape the session does not know,
/// which it tracks as a client stream. Shapes 1-3 need the `streams` capability (§7.10), which the
/// minimal HELLO does not ask for.
const CLIENT_STREAM_CALL: &str =
  "02 10 00 22 12 a3 02 69 63 68 61 74 2f 73 65 6e 64 04 19 13 88 05 07 82 67 67 65 6e 65 72 61 6c 65 68 65 6c 6c 6f";

/// ITEM on stream 2 with no header and a null data section.
const ITEM: &str = "02 11 00 02 00 f6";

/// END on stream 2 with no header.
const END: &str = "02 12 00 01 00";

/// CANCEL on stream 2 with no header.
const CANCEL: &str = "02 15 00 01 00";

/// How many ITEMs the caller sends before END.
const ITEMS: usize = 8;

/// One message with the caller's ITEMs on stream 2 and the END that closes its request half.
fn request_items() -> Bytes {
  let mut message = Vec::new();
  for _ in 0..ITEMS {
    message.extend(pavia_vectors::hex(ITEM));
  }
  message.extend(pavia_vectors::hex(END));
  Bytes::from(message)
}

fn session_call_stream(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = hello_ws();
  let call = Bytes::from(pavia_vectors::hex(CLIENT_STREAM_CALL));
  let items = request_items();
  let now = Instant::now();
  let mut session = established(&config, &hello, now);
  session.handle_input(Input::Message(call.clone()), now);
  session.handle_input(Input::Message(items.clone()), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert!(
    matches!(
      outputs.as_slice(),
      [Output::Call { stream: 2, .. }, Output::Readable { stream: 2 }]
    ),
    "{outputs:?}"
  );
  assert!(!session.is_ended(), "the caller's ITEMs and END are accepted");
  assert_eq!(session.open_calls(), 1, "the call waits for its RESULT");
  session.handle_input(Input::Message(Bytes::from(pavia_vectors::hex(ITEM))), now);
  assert!(session.is_ended(), "an ITEM after END closes the session");
  c.bench_function("session/call_stream", |b| {
    b.iter_batched(
      || established(&config, &hello, now),
      |mut session| {
        session.handle_input(Input::Message(black_box(call.clone())), now);
        session.handle_input(Input::Message(black_box(items.clone())), now);
        drain(&mut session);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

/// HELLO as the `hello-minimal-ws` vector, asking for `streams` beside `calls` (§7.10): header
/// `{14: [1], 16: ["cbor"], 18: ["calls", "streams"]}`.
const HELLO_STREAMS: &str = "00 01 00 1c 1b a3 0e 81 01 10 81 64 63 62 6f 72 12 82 65 63 61 6c 6c 73 67 73 74 72 65 61 6d 73";

/// CALL on stream 2 with shape 1, server stream: the `call-unary-ws` vector with its shape changed.
const SERVER_STREAM_CALL: &str =
  "02 10 00 22 12 a3 02 69 63 68 61 74 2f 73 65 6e 64 04 19 13 88 05 01 82 67 67 65 6e 65 72 61 6c 65 68 65 6c 6c 6f";

fn streaming(config: &ValidConfig, hello: &Bytes, call: &Bytes, now: Instant) -> Session {
  let mut session = established(config, hello, now);
  session.handle_input(Input::Message(call.clone()), now);
  drain(&mut session);
  session
}

fn stream_items(session: &mut Session, item: &Bytes, now: Instant) {
  for _ in 0..ITEMS {
    session
      .send_item(2, black_box(item.clone()), now)
      .expect("the call takes the ITEM");
  }
  session.handle_input(Input::Command(Command::End { stream: 2 }), now);
  drain(session);
}

fn session_server_stream(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = Bytes::from(pavia_vectors::hex(HELLO_STREAMS));
  let call = Bytes::from(pavia_vectors::hex(SERVER_STREAM_CALL));
  let mut item = Vec::new();
  data::encode(&Value::Text("sent".into()), Codec::Cbor, &mut item).expect("the value encodes");
  let item = Bytes::from(item);
  let now = Instant::now();
  let mut session = established(&config, &hello, now);
  let granted = session
    .negotiated()
    .map(|negotiated| negotiated.caps.names().collect::<Vec<_>>());
  assert_eq!(granted, Some(vec!["calls", "streams"]), "the HELLO asks for streams");
  session.handle_input(Input::Message(call.clone()), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert!(matches!(outputs.as_slice(), [Output::Call { stream: 2, .. }]), "{outputs:?}");
  assert_eq!(session.open_calls(), 1, "the call waits for its items");
  stream_items(&mut session, &item, now);
  assert_eq!(session.open_calls(), 0, "END completes the call");
  c.bench_function("session/server_stream", |b| {
    b.iter_batched(
      || streaming(&config, &hello, &call, now),
      |mut session| {
        stream_items(&mut session, &item, now);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

/// CALL on stream 4: the `call-unary-ws` vector on the client's second stream.
const SECOND_CALL: &str =
  "04 10 00 22 12 a3 02 69 63 68 61 74 2f 73 65 6e 64 04 19 13 88 05 00 82 67 67 65 6e 65 72 61 6c 65 68 65 6c 6c 6f";

fn one_call_open(config: &ValidConfig, hello: &Bytes, call: &Bytes, now: Instant) -> Session {
  let mut session = established(config, hello, now);
  session.handle_input(Input::Message(call.clone()), now);
  drain(&mut session);
  session
}

fn error_status(c: &mut Criterion) {
  for (name, code, accepted) in [
    ("error_status/ok", StatusCode::Ok, false),
    ("error_status/invalid_argument", StatusCode::InvalidArgument, true),
  ] {
    assert_eq!(ErrorStatus::try_from(code).is_ok(), accepted);
    c.bench_function(name, |b| b.iter(|| ErrorStatus::try_from(black_box(code))));
  }
}

fn session_call_refuse(c: &mut Criterion) {
  let config = ValidConfig::default();
  let hello = hello_ws();
  let call = handshake_case("call-unary-ws");
  let now = Instant::now();
  let status = ErrorStatus::try_from(StatusCode::Unimplemented).expect("an error status");
  let refuse = |session: &mut Session, msg: &str| {
    session.handle_input(Input::Message(black_box(call.clone())), now);
    let Some(Output::Call {
      stream: 2, admission, ..
    }) = session.poll_output()
    else {
      panic!("expected a call on stream 2");
    };
    session.refuse(admission, status, msg.to_owned(), now);
  };
  let mut session = established(&config, &hello, now);
  let unknown = "unknown method";
  refuse(&mut session, unknown);
  let expected = pavia_vectors::hex("02 14 00 17 16 a3 06 0c 07 6e 75 6e 6b 6e 6f 77 6e 20 6d 65 74 68 6f 64 18 2d f5");
  assert_eq!(
    session.poll_output(),
    Some(Output::Transmit(expected.into())),
    "UNIMPLEMENTED with nx"
  );
  assert_eq!(session.poll_output(), None);
  assert_eq!(session.open_calls(), 0);
  let oversized = "m".repeat(SIXTEEN_KIB);
  for (name, msg) in [
    ("session/call_refuse", unknown),
    ("session/call_refuse_oversized", &oversized),
  ] {
    c.bench_function(name, |b| {
      b.iter_batched(
        || established(&config, &hello, now),
        |mut session| {
          refuse(&mut session, msg);
          drain(&mut session);
          session
        },
        BatchSize::SmallInput,
      );
    });
  }
}

fn session_call_refused(c: &mut Criterion) {
  let mut config = Config::default();
  config.max_calls = 1;
  let config = config.validate().expect("a max_calls of 1 is valid");
  let hello = hello_ws();
  let first = handshake_case("call-unary-ws");
  let second = Bytes::from(pavia_vectors::hex(SECOND_CALL));
  let now = Instant::now();
  let mut session = one_call_open(&config, &hello, &first, now);
  assert_eq!(session.open_calls(), 1, "the first CALL fills max_calls");
  session.handle_input(Input::Message(second.clone()), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert!(matches!(outputs.as_slice(), [Output::Transmit(_)]), "{outputs:?}");
  assert!(!session.is_ended(), "a refused CALL keeps the session");
  assert_eq!(session.open_calls(), 1, "the refused CALL takes no slot");
  c.bench_function("session/call_refused", |b| {
    b.iter_batched(
      || one_call_open(&config, &hello, &first, now),
      |mut session| {
        session.handle_input(Input::Message(black_box(second.clone())), now);
        drain(&mut session);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

/// HELLO as [`HELLO_STREAMS`] with `limits` `{40: 65536, 49: 65536}`, so each call stream toward the
/// client starts with 65,536 bytes of credit (§6.4).
const HELLO_STREAMS_FLOOR: &str = "00 01 00 2c 2b a4 0e 81 01 10 81 64 63 62 6f 72 12 82 65 63 61 6c 6c 73 67 73 74 72 65 61 6d 73 \
  15 a2 18 28 1a 00 01 00 00 18 31 1a 00 01 00 00";

/// CREDIT `{25: 16384}` on stream 2.
const CREDIT_16_KIB: &str = "02 16 00 07 06 a1 18 19 19 40 00";

/// CREDIT `{25: 1}` on stream 2.
const CREDIT_ONE: &str = "02 16 00 05 04 a1 18 19 01";

/// The size of each streamed item in the credit benchmarks.
const SIXTEEN_KIB: usize = 16 * 1024;

/// Sends [`ITEMS`] items of 16 KiB on stream 2 of a call whose window holds four: from the fifth on
/// each waits, a CREDIT of 16 KiB unblocks it and it goes. Returns how many waited.
fn stream_items_under_credit(session: &mut Session, item: &Bytes, credit: &Bytes, now: Instant) -> usize {
  let mut waited = 0;
  for _ in 0..ITEMS {
    if session.send_item(2, black_box(item.clone()), now).is_err() {
      waited += 1;
      session.handle_input(Input::Message(black_box(credit.clone())), now);
      assert_eq!(unblocked_count(session), 1, "the CREDIT covers the waiting item");
      session
        .send_item(2, black_box(item.clone()), now)
        .expect("the credit admits the item");
    }
  }
  session.handle_input(Input::Command(Command::End { stream: 2 }), now);
  drain(session);
  waited
}

fn session_server_stream_credit(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = Bytes::from(pavia_vectors::hex(HELLO_STREAMS_FLOOR));
  let call = Bytes::from(pavia_vectors::hex(SERVER_STREAM_CALL));
  let credit = Bytes::from(pavia_vectors::hex(CREDIT_16_KIB));
  let item = Bytes::from(vec![0; SIXTEEN_KIB]);
  let now = Instant::now();
  let mut session = streaming(&config, &hello, &call, now);
  assert_eq!(session.open_calls(), 1, "the call waits for its items");
  assert_eq!(
    stream_items_under_credit(&mut session, &item, &credit, now),
    ITEMS - 4,
    "every item past the fourth waits for credit"
  );
  assert_eq!(session.open_calls(), 0, "END completes the call");
  c.bench_function("session/server_stream_credit", |b| {
    b.iter_batched(
      || streaming(&config, &hello, &call, now),
      |mut session| {
        stream_items_under_credit(&mut session, &item, &credit, now);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

/// How many one-byte CREDITs the flood benchmark sends: more than the 16,383 that cover the waiting
/// item.
const FLOOD: usize = 20_000;

/// A server-stream call whose credit is spent to one byte, with a 16 KiB item waiting.
fn blocked(config: &ValidConfig, hello: &Bytes, call: &Bytes, now: Instant) -> Session {
  let mut session = streaming(config, hello, call, now);
  session
    .send_item(2, Bytes::from(vec![0; 65_535]), now)
    .expect("the first item takes all but one byte");
  session
    .send_item(2, Bytes::from(vec![0; SIXTEEN_KIB]), now)
    .expect_err("the second item waits");
  drain(&mut session);
  session
}

fn unblocked_count(session: &mut Session) -> usize {
  std::iter::from_fn(|| session.poll_output())
    .filter(|output| matches!(output, Output::Unblocked { stream: 2 }))
    .count()
}

fn session_credit_flood(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = Bytes::from(pavia_vectors::hex(HELLO_STREAMS_FLOOR));
  let call = Bytes::from(pavia_vectors::hex(SERVER_STREAM_CALL));
  let flood = Bytes::from(pavia_vectors::hex(CREDIT_ONE).repeat(FLOOD));
  let now = Instant::now();
  let mut session = blocked(&config, &hello, &call, now);
  session.handle_input(Input::Message(flood.clone()), now);
  assert_eq!(unblocked_count(&mut session), 1, "one wakeup for the whole flood");
  assert!(!session.is_ended(), "the flood stays under the window ceiling");
  c.bench_function("session/credit_flood", |b| {
    b.iter_batched(
      || blocked(&config, &hello, &call, now),
      |mut session| {
        session.handle_input(Input::Message(black_box(flood.clone())), now);
        drain(&mut session);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

/// CALL on stream 2 with shape 2, client stream: the `call-unary-ws` vector with its shape changed.
const CLIENT_STREAM_SHAPED_CALL: &str =
  "02 10 00 22 12 a3 02 69 63 68 61 74 2f 73 65 6e 64 04 19 13 88 05 02 82 67 67 65 6e 65 72 61 6c 65 68 65 6c 6c 6f";

/// One message with four ITEMs of 16 KiB on stream 2, each with no header: stream 2, type `0x11`,
/// flags 0, the Length varint `80 00 40 01` (16,385) and HeaderLength 0.
fn four_received_items() -> Bytes {
  let mut message = Vec::new();
  for _ in 0..4 {
    message.extend([0x02, 0x11, 0x00, 0x80, 0x00, 0x40, 0x01, 0x00]);
    message.extend(std::iter::repeat_n(0, SIXTEEN_KIB));
  }
  Bytes::from(message)
}

/// Receives four 16 KiB items on a client stream whose window holds four and takes each; returns the
/// CREDIT messages the session sent back.
fn take_items(session: &mut Session, items: &Bytes, now: Instant) -> usize {
  session.handle_input(Input::Message(black_box(items.clone())), now);
  drain(session);
  for _ in 0..4 {
    black_box(session.take_item(2, now));
  }
  std::iter::from_fn(|| session.poll_output())
    .filter(|output| matches!(output, Output::Transmit(_)))
    .count()
}

fn session_client_stream_credit(c: &mut Criterion) {
  let mut config = Config::default();
  (config.window, config.max_frame) = (65_536, 65_536);
  let config = config.validate().expect("a window and max_frame of 64 KiB are valid");
  let hello = Bytes::from(pavia_vectors::hex(HELLO_STREAMS));
  let call = Bytes::from(pavia_vectors::hex(CLIENT_STREAM_SHAPED_CALL));
  let items = four_received_items();
  let now = Instant::now();
  let mut session = one_call_open(&config, &hello, &call, now);
  assert_eq!(session.open_calls(), 1, "the client stream is open");
  assert_eq!(take_items(&mut session, &items, now), 2, "a CREDIT at each half window taken");
  assert!(!session.is_ended(), "four items fill the window and no more");
  session.handle_input(Input::Message(items.clone()), now);
  drain(&mut session);
  assert!(!session.is_ended(), "the granted credit admits four more");
  c.bench_function("session/client_stream_credit", |b| {
    b.iter_batched(
      || one_call_open(&config, &hello, &call, now),
      |mut session| {
        take_items(&mut session, &items, now);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

/// How many one-byte ITEMs `session/client_stream_take` sends before END.
const TAKEN_ITEMS: usize = 64;

/// How many ITEMs follow the first, empty one in `session/client_stream_cut`.
const CUT_ITEMS: usize = 10_000;

/// ITEM on stream 2 with no header and an empty data section.
const EMPTY_ITEM: &str = "02 11 00 01 00";

/// One message with 64 one-byte ITEMs on stream 2 and the END that closes its request half.
fn one_byte_items() -> Bytes {
  let mut message = Vec::new();
  for _ in 0..TAKEN_ITEMS {
    message.extend(pavia_vectors::hex(ITEM));
  }
  message.extend(pavia_vectors::hex(END));
  Bytes::from(message)
}

/// One message with an empty ITEM on stream 2 and 10,000 more behind it.
fn empty_items() -> Bytes {
  let mut message = Vec::new();
  for _ in 0..=CUT_ITEMS {
    message.extend(pavia_vectors::hex(EMPTY_ITEM));
  }
  Bytes::from(message)
}

/// Receives the items of `message` on the open client stream, then takes every item and the END;
/// returns how many items it took.
fn take_all(session: &mut Session, message: &Bytes, now: Instant) -> usize {
  session.handle_input(Input::Message(black_box(message.clone())), now);
  drain(session);
  let mut taken = 0;
  while let Taken::Item(item) = session.take_item(2, now) {
    black_box(item);
    taken += 1;
  }
  taken
}

fn session_client_stream_take(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = Bytes::from(pavia_vectors::hex(HELLO_STREAMS));
  let call = Bytes::from(pavia_vectors::hex(CLIENT_STREAM_SHAPED_CALL));
  let items = one_byte_items();
  let now = Instant::now();
  let mut session = one_call_open(&config, &hello, &call, now);
  session.handle_input(Input::Message(items.clone()), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert_eq!(outputs, [Output::Readable { stream: 2 }], "one Readable for 64 ITEMs and END");
  for _ in 0..TAKEN_ITEMS {
    assert!(matches!(session.take_item(2, now), Taken::Item(item) if item.len() == 1));
  }
  assert_eq!(session.take_item(2, now), Taken::Ended, "END follows the last item");
  assert!(!session.is_ended());
  c.bench_function("session/client_stream_take", |b| {
    b.iter_batched(
      || one_call_open(&config, &hello, &call, now),
      |mut session| {
        take_all(&mut session, &items, now);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

fn session_client_stream_cut(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = Bytes::from(pavia_vectors::hex(HELLO_STREAMS));
  let call = Bytes::from(pavia_vectors::hex(CLIENT_STREAM_SHAPED_CALL));
  let items = empty_items();
  let now = Instant::now();
  let mut session = one_call_open(&config, &hello, &call, now);
  session.handle_input(Input::Message(items.clone()), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert_eq!(outputs, [Output::Readable { stream: 2 }], "one Readable for the cut");
  assert_eq!(
    session.take_item(2, now),
    Taken::Item(Bytes::new()),
    "the empty ITEM is stored"
  );
  assert_eq!(session.take_item(2, now), Taken::Pending, "the ITEMs behind it were dropped");
  assert!(!session.is_ended());
  c.bench_function("session/client_stream_cut", |b| {
    b.iter_batched(
      || one_call_open(&config, &hello, &call, now),
      |mut session| {
        take_all(&mut session, &items, now);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

/// One message with 64 one-byte ITEMs on stream 2 and the CANCEL that ends the call behind them.
fn items_then_cancel() -> Bytes {
  let mut message = Vec::new();
  for _ in 0..TAKEN_ITEMS {
    message.extend(pavia_vectors::hex(ITEM));
  }
  message.extend(pavia_vectors::hex(CANCEL));
  Bytes::from(message)
}

fn session_client_stream_cancel(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = Bytes::from(pavia_vectors::hex(HELLO_STREAMS));
  let call = Bytes::from(pavia_vectors::hex(CLIENT_STREAM_SHAPED_CALL));
  let cancel = items_then_cancel();
  let now = Instant::now();
  let mut session = one_call_open(&config, &hello, &call, now);
  session.handle_input(Input::Message(cancel.clone()), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert_eq!(
    outputs,
    [Output::Readable { stream: 2 }, Output::Cancelled { stream: 2 }],
    "the ITEMs are readable, then the call is cancelled"
  );
  assert_eq!(
    session.take_item(2, now),
    Taken::Closed,
    "the cancel dropped the queued ITEMs"
  );
  assert_eq!(session.open_calls(), 1, "the call waits for its answer");
  assert!(!session.is_ended());
  c.bench_function("session/client_stream_cancel", |b| {
    b.iter_batched(
      || one_call_open(&config, &hello, &call, now),
      |mut session| {
        session.handle_input(Input::Message(black_box(cancel.clone())), now);
        drain(&mut session);
        black_box(session.take_item(2, now));
        session
      },
      BatchSize::SmallInput,
    );
  });
}

fn close_message(config: &ValidConfig, hello: &Bytes, now: Instant) -> Bytes {
  let mut session = established(config, hello, now);
  session.handle_input(
    Input::Command(Command::Close {
      code: CloseCode::Normal,
      msg: None,
    }),
    now,
  );
  std::iter::from_fn(|| session.poll_output())
    .find_map(|output| match output {
      Output::Transmit(message) => Some(message),
      _ => None,
    })
    .expect("closing sends a CLOSE message")
}

fn session_close(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = hello_ws();
  let now = Instant::now();
  let close = close_message(&config, &hello, now);
  let mut session = established(&config, &hello, now);
  session.handle_input(Input::Message(close.clone()), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert!(
    outputs.iter().any(|output| matches!(
      output,
      Output::CloseTransport {
        code: CloseCode::Normal,
        ..
      }
    )),
    "{outputs:?}"
  );
  assert!(session.is_ended(), "the peer's CLOSE ends the session");
  c.bench_function("session/close", |b| {
    b.iter_batched(
      || established(&config, &hello, now),
      |mut session| {
        session.handle_input(Input::Message(black_box(close.clone())), now);
        drain(&mut session);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

fn session_close_open_calls(c: &mut Criterion) {
  let config = ValidConfig::default();
  let hello = Bytes::from(pavia_vectors::hex(HELLO_STREAMS));
  let now = Instant::now();
  let close = close_message(&config, &hello, now);
  let mut call = pavia_vectors::hex(CLIENT_STREAM_SHAPED_CALL);
  let mut item = pavia_vectors::hex(ITEM);
  let mut frames = Vec::new();
  for stream in (2..=50).step_by(2) {
    call[0] = stream;
    item[0] = stream;
    frames.extend_from_slice(&call);
    frames.extend_from_slice(&item);
  }
  let frames = Bytes::from(frames);
  let setup = || {
    let mut session = established(&config, &hello, now);
    session.handle_input(Input::Message(frames.clone()), now);
    drain(&mut session);
    session
  };
  let mut session = setup();
  assert_eq!(session.open_calls(), 25);
  session.handle_input(Input::Message(close.clone()), now);
  assert!(session.is_ended());
  assert_eq!(session.open_calls(), 0);
  c.bench_function("session/close_open_calls", |b| {
    b.iter_batched(
      setup,
      |mut session| {
        session.handle_input(Input::Message(black_box(close.clone())), now);
        drain(&mut session);
        session
      },
      BatchSize::LargeInput,
    );
  });
}

fn session_ids(c: &mut Criterion) {
  let id = SessionId::from_random([0x5a; 16]).to_string();
  c.bench_function("session_id/parse", |b| {
    b.iter(|| SessionId::parse(black_box(&id)).expect("the ID parses"));
  });
}

/// Parses an authenticated user's ID at the protocol byte limit.
fn user_ids(c: &mut Criterion) {
  let id = "x".repeat(MAX_USER_ID_BYTES);
  c.bench_function("user_id/parse", |b| {
    b.iter(|| UserId::parse(black_box(&id)).expect("the ID parses"));
  });
}

/// Parses a metadata name from text (§8.7).
fn meta_names(c: &mut Criterion) {
  c.bench_function("meta_name/parse", |b| {
    b.iter(|| {
      black_box("pavia-idempotency-key")
        .parse::<MetaName>()
        .expect("the name parses")
    });
  });
}

fn config_validate(c: &mut Criterion) {
  let mut config = Config::default();
  config.max_depth = Config::DEPTH_CEILING;
  assert!(config.clone().validate().is_ok(), "the ceiling is a valid max_depth");
  c.bench_function("config/validate", |b| {
    b.iter_batched(
      || config.clone(),
      |config| black_box(config).validate(),
      BatchSize::SmallInput,
    );
  });
}

criterion_group!(
  benches,
  data_codecs,
  data_json_keys_sorted,
  data_json_strings,
  data_decode_budget,
  data_decode_nested_budget,
  data_decode_tags,
  data_decode_map,
  data_decode_map_keys,
  data_large_keys,
  data_repeated_key,
  data_keyed_keys,
  data_admits_depth,
  session_config_validate,
  session_hello,
  session_hello_map_keys,
  session_hello_large_keys,
  session_welcome,
  session_call,
  session_call_deadline,
  session_poll_timeout_calls,
  session_call_stream,
  session_server_stream,
  session_server_stream_credit,
  session_credit_flood,
  session_client_stream_credit,
  session_client_stream_take,
  session_client_stream_cut,
  session_client_stream_cancel,
  error_status,
  session_call_refuse,
  session_call_refused,
  session_close,
  session_close_open_calls,
  session_ids,
  user_ids,
  meta_names,
  config_validate
);
criterion_main!(benches);
