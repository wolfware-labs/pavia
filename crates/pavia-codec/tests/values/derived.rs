use super::*;
use pavia_proto::data::{self, DEPTH_CEILING, DecodeError};

#[derive(Contract, Debug, PartialEq)]
struct Message {
  id: MessageId,
  author: String,
  text: String,
  sent_at: Timestamp,
}

#[derive(Contract, Debug, PartialEq)]
enum SendError {
  RoomNotFound,
  TooLong { max: u32 },
}

#[derive(Contract, Debug, PartialEq)]
pub(super) struct Point {
  y: f64,
  x: f64,
}

#[derive(Contract, Debug, PartialEq)]
#[pavia(rename = "Point")]
struct CompatiblePoint {
  x: u32,
  #[pavia(optional)]
  y: Option<u32>,
}

#[derive(Contract, Debug, PartialEq)]
struct Event {
  #[pavia(optional)]
  at: Option<Timestamp>,
  id: Option<Uuid>,
}

#[derive(Contract, Debug, PartialEq)]
pub(super) struct Options {
  #[pavia(optional, rename = "lang")]
  language: Option<String>,
}

#[derive(Contract, Debug, PartialEq)]
enum Closed {
  Idle,
  Busy(u32),
}

#[derive(Contract, Debug, PartialEq)]
pub(super) enum Status {
  Idle,
  Busy(u32),
}

type Name = String;

#[derive(Contract, Debug, PartialEq)]
#[pavia(open)]
enum Open {
  Idle,
  #[pavia(rename = "Busy")]
  Active(u32),
  #[pavia(catch_all)]
  Other(Name),
}

#[derive(Contract, Debug, PartialEq)]
#[pavia(open)]
pub(super) enum Mode {
  Idle,
  #[pavia(catch_all)]
  Other(String),
}

#[test]
fn typed_vectors() {
  let all = cases();
  assert_eq!(all.len(), 292);
  for (types, case) in &all {
    let Type::Ref(name) = &case.ty else { continue };
    match name.as_str() {
      "MessageId" => vector::<MessageId>(case, types),
      "Message" => vector::<Message>(case, types),
      "SendError" => vector::<SendError>(case, types),
      "Point" if case.id.contains("compatibility.json#") => vector::<CompatiblePoint>(case, types),
      "Point" => vector::<Point>(case, types),
      "Event" => vector::<Event>(case, types),
      "Options" => vector::<Options>(case, types),
      "Closed" => vector::<Closed>(case, types),
      "Status" => vector::<Status>(case, types),
      "Mode" => vector::<Mode>(case, types),
      "Open" => vector::<Open>(case, types),
      _ => panic!("missing fixture for {}", case.id),
    }
  }
}

#[derive(Contract, Debug, PartialEq)]
pub(super) struct Empty;

#[derive(Contract, Debug, PartialEq)]
struct Braces {}

#[derive(Contract, Debug, PartialEq)]
struct Alias(u64);

#[derive(Contract, Debug, PartialEq)]
pub(super) struct Pair(u32, u32);

#[derive(Contract, Debug, PartialEq)]
enum Envelope<T>
where
  T: std::fmt::Debug,
{
  Unit,
  Single(T),
  Pair(T, T),
  #[pavia(rename = "Record")]
  Fields {
    #[pavia(rename = "type")]
    kind: T,
    #[pavia(optional)]
    note: Option<T>,
  },
}

fn text(name: &str) -> Value {
  Value::Text(name.to_owned())
}

fn entry(key: &str, value: Value) -> Value {
  Value::Map(vec![(text(key), value)])
}

#[test]
fn optional_fields_omit_every_spelling_of_null() {
  #[derive(Contract)]
  struct Preferences {
    #[pavia(optional)]
    note: Option<Option<String>>,
  }

  for note in [None, Some(None)] {
    let value = to_value(&Preferences { note }).unwrap();
    assert_eq!(value, Value::Map(vec![]));
    assert_eq!(from_value::<Preferences>(value, DataLimits::default()).unwrap().note, None);
  }
}

#[test]
fn tuple_reads_require_an_array_of_the_declared_length() {
  for (value, expected) in [
    (Value::Bool(false), ValueError::Expected("an array")),
    (
      Value::Array(vec![Value::Unsigned(1)]),
      ValueError::TupleLength { expected: 2, found: 1 },
    ),
    (
      Value::Array(vec![Value::Unsigned(1); 3]),
      ValueError::TupleLength { expected: 2, found: 3 },
    ),
  ] {
    let limits = DataLimits::default();
    for error in [
      from_value::<Pair>(value.clone(), limits).unwrap_err(),
      from_value::<(u32, u32)>(value, limits).unwrap_err(),
    ] {
      assert_eq!(error.problem(), &Problem::Value(expected.clone()));
      assert_eq!(error.at(), "$");
    }
  }
}

#[test]
fn structs_distinguish_empty_maps_unit_and_nullable_fields() {
  round_trip(Empty, Value::Map(vec![]));
  round_trip(Braces {}, Value::Map(vec![]));
  round_trip(Alias(u64::MAX), Value::Unsigned(u64::MAX));
  reject::<Empty>(Value::Null);
  reject::<Braces>(Value::Array(vec![]));
  reject::<Alias>(Value::Array(vec![Value::Unsigned(1)]));
  reject::<Pair>(Value::Array(vec![Value::Unsigned(1)]));
  reject::<Pair>(Value::Array(vec![Value::Unsigned(1); 3]));
  let limits = DataLimits::default();
  let err = from_value::<Event>(Value::Map(vec![]), limits).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::MissingField("id".into())));
  round_trip(Event { at: None, id: None }, entry("id", Value::Null));
  round_trip(Options { language: None }, Value::Map(vec![]));
  let some = Options {
    language: Some("en".into()),
  };
  let lang = (text("lang"), text("en"));
  round_trip(some, entry("lang", text("en")));
  reject::<Options>(Value::Map(vec![lang.clone(), lang.clone()]));
  reject::<Options>(Value::Map(vec![(text("extra"), Value::Null); 2]));
  reject::<Options>(entry("lang", Value::Array(vec![])));
  for key in [Value::Tag(1, Box::new(text("lang"))), Value::Map(vec![])] {
    reject::<Options>(Value::Map(vec![(key, Value::Null)]));
  }
  let raw = Value::Map(vec![(text("extra"), Value::Tag(5, Box::new(Value::Undefined))), lang]);
  assert_eq!(from_value::<Options>(raw, limits).unwrap().language.as_deref(), Some("en"));
}

proptest! {
  #[test]
  fn same_type_fields_keep_their_names(author in "[a-z]{1,8}", text_body in "[A-Z]{1,8}") {
    let message = Message {
      id: MessageId(Uuid::from_bytes([0; 16])),
      author: author.clone(),
      text: text_body.clone(),
      sent_at: Timestamp::from_unix_millis(0),
    };
    let expected = Value::Map(vec![
      (text("id"), Value::Tag(37, Box::new(Value::Bytes(vec![0; 16])))),
      (text("author"), text(&author)),
      (text("text"), text(&text_body)),
      (text("sent_at"), Value::Tag(1, Box::new(Value::Unsigned(0)))),
    ]);
    round_trip(message, expected);
  }

  #[test]
  fn derived_shapes(a in any::<u32>(), b in any::<u32>(), note in prop::option::of(any::<u32>()), active in any::<bool>()) {
    let left = Value::Unsigned(a.into());
    let right = Value::Unsigned(b.into());
    let pair = Value::Array(vec![left.clone(), right]);
    round_trip(Pair(a, b), pair.clone());
    round_trip(Envelope::Pair(a, b), entry("Pair", pair));
    round_trip(Envelope::Single(a), entry("Single", left.clone()));
    let mut fields = vec![(text("type"), left)];
    if let Some(n) = note {
      fields.push((text("note"), Value::Unsigned(n.into())));
    }
    round_trip(Envelope::Fields { kind: a, note }, entry("Record", Value::Map(fields)));
    if active {
      round_trip(Open::Active(b), entry("Busy", Value::Unsigned(b.into())));
    } else {
      round_trip(Open::Idle, text("Idle"));
    }
  }

  #[test]
  fn catch_all_is_read_only(name in "New[a-zA-Z0-9_]{0,30}") {
    let rust = from_value::<Open>(text(&name), DataLimits::default()).unwrap();
    prop_assert_eq!(&rust, &Open::Other(name));
    let err = to_value(&rust).unwrap_err();
    prop_assert_eq!(err.problem(), &Problem::Value(ValueError::CatchAllNotEncodable));
  }
}

#[derive(Contract, Debug, PartialEq)]
#[pavia(open)]
enum Outer {
  Known(Open),
  #[pavia(catch_all)]
  Fallback(String),
}

#[derive(Contract, Debug, PartialEq)]
struct Nested {
  items: Vec<Option<Box<Outer>>>,
  pair: (u8, Outer),
  map: BTreeMap<String, Outer>,
}

#[test]
fn unit_variant_rejects_a_payload_at_the_enum() {
  let err = from_value::<Open>(entry("Idle", Value::Null), DataLimits::default()).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::UnknownVariant("Idle".into())));
  assert_eq!(err.at(), "$");
}

#[test]
fn data_variant_requires_a_payload_at_the_enum() {
  let err = from_value::<Open>(text("Busy"), DataLimits::default()).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::UnknownVariant("Busy".into())));
  assert_eq!(err.at(), "$");
}

#[test]
fn non_text_keys_are_invalid_before_duplicate_detection() {
  let value = Value::Map(vec![(Value::Null, Value::Null), (Value::Bool(true), Value::Null)]);
  let err = from_value::<Options>(value, DataLimits::default()).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::Expected("text keys")));
  assert_eq!(err.at(), "$");
}

#[test]
fn only_normalized_text_enters_the_catch_all() {
  let limits = DataLimits::default();
  for name in ["Idle", "Busy", "Unknown", "New"] {
    let err = to_value(&Open::Other(name.into())).unwrap_err();
    assert_eq!(err.problem(), &Problem::Value(ValueError::CatchAllNotEncodable));
  }
  for name in ["", "bad\nname", "🦀", &"x".repeat(256), &"y".repeat(65536)] {
    let err = from_value::<Open>(text(name), limits).unwrap_err();
    assert!(matches!(err.problem(), Problem::Value(ValueError::UnknownVariant(_))));
    assert!(err.to_string().len() < 320);
    assert!(!err.to_string().contains('\n'));
  }
  let name = "z".repeat(255);
  assert_eq!(from_value::<Open>(text(&name), limits).unwrap(), Open::Other(name));
  reject::<Closed>(text("New"));
  reject::<Open>(entry("New", Value::Null));
  reject::<Open>(entry("Busy", text("7")));
  reject::<Open>(Value::Map(vec![]));
  reject::<Open>(Value::Map(vec![(text("A"), Value::Null), (text("B"), Value::Null)]));
  reject::<Open>(Value::Map(vec![(Value::Map(vec![]), Value::Null)]));
  reject::<Open>(Value::Map(vec![(Value::Tag(1, Box::new(text("New"))), Value::Null)]));
  reject::<Open>(Value::Tag(5, Box::new(Value::Tag(5, Box::new(text("New"))))));
  let err = from_value::<Outer>(entry("Known", entry("Busy", Value::Null)), limits).unwrap_err();
  assert_eq!(err.at(), "$.Known.Busy");
}

#[test]
fn nested_unknowns_belong_to_the_inner_enum() {
  let limits = DataLimits::default();
  let mut table = TypeTable::new();
  let ty = table.add::<Nested>();
  let types = table.finish().unwrap();
  let new = || Outer::Known(Open::Other("New".into()));
  let expected = Nested {
    items: vec![Some(Box::new(new()))],
    pair: (3, new()),
    map: BTreeMap::from([("k".into(), new())]),
  };
  let raw = |child: Value| {
    let known = entry("Known", child);
    Value::Map(vec![
      (text("map"), entry("k", known.clone())),
      (text("items"), Value::Array(vec![known.clone()])),
      (text("pair"), Value::Array(vec![Value::Unsigned(3), known])),
    ])
  };
  assert_eq!(from_value::<Nested>(raw(text("New")), limits).unwrap(), expected);
  for codec in [Codec::Cbor, Codec::Json] {
    for child in [text("New"), entry("New", entry("ignored", Value::Bool(true)))] {
      let mut bytes = Vec::new();
      data::encode(&raw(child), codec, &mut bytes).unwrap();
      let value = decode(&ty, &types, &bytes, codec, &limits).unwrap();
      assert_eq!(from_value::<Nested>(value, limits).unwrap(), expected);
    }
  }
  let err = to_value(&expected).unwrap_err();
  assert_eq!(err.problem(), &Problem::Value(ValueError::CatchAllNotEncodable));
  assert_eq!(err.at(), "$.items[0].Known");
  let err = from_value::<Nested>(raw(entry("Busy", text("7"))), limits).unwrap_err();
  assert_eq!(err.at(), "$.items[0].Known.Busy");
}

#[derive(Contract)]
struct Chain(Option<Box<Chain>>);

#[derive(Contract)]
struct Links(Vec<Links>);

#[derive(Contract)]
struct Tree<T> {
  value: T,
  #[pavia(optional)]
  next: Option<Box<Tree<T>>>,
}

#[derive(Contract)]
struct Wide {
  #[pavia(optional)]
  f0: Option<String>,
  #[pavia(optional)]
  f1: Option<String>,
  #[pavia(optional)]
  f2: Option<String>,
  #[pavia(optional)]
  f3: Option<String>,
  #[pavia(optional)]
  f4: Option<String>,
  #[pavia(optional)]
  f5: Option<String>,
  #[pavia(optional)]
  f6: Option<String>,
  #[pavia(optional)]
  f7: Option<String>,
  #[pavia(optional)]
  f8: Option<String>,
  #[pavia(optional)]
  f9: Option<String>,
  #[pavia(optional)]
  f10: Option<String>,
  #[pavia(optional)]
  f11: Option<String>,
  #[pavia(optional)]
  f12: Option<String>,
  #[pavia(optional)]
  f13: Option<String>,
  #[pavia(optional)]
  f14: Option<String>,
  #[pavia(optional)]
  f15: Option<String>,
  #[pavia(optional)]
  f16: Option<String>,
  #[pavia(optional)]
  f17: Option<String>,
  #[pavia(optional)]
  f18: Option<String>,
  #[pavia(optional)]
  f19: Option<String>,
  #[pavia(optional)]
  f20: Option<String>,
  #[pavia(optional)]
  f21: Option<String>,
  #[pavia(optional)]
  f22: Option<String>,
  #[pavia(optional)]
  f23: Option<String>,
}

fn fails_with<T>(result: Result<T, pavia_codec::TypedError>, expected: ValueError) {
  let Err(err) = result else { panic!("accepted invalid input") };
  assert_eq!(err.problem(), &Problem::Value(expected));
}

#[test]
fn recursion_is_bounded_even_for_transparent_aliases() {
  std::thread::Builder::new()
    .stack_size(2 * 1024 * 1024)
    .spawn(|| {
      let limits = DataLimits {
        max_depth: usize::MAX,
        ..DataLimits::default()
      };
      fails_with(from_value::<Chain>(Value::Unsigned(1), limits), ValueError::TooDeep);
      let mut chain = Chain(None);
      for _ in 0..100_000 {
        chain = Chain(Some(Box::new(chain)));
      }
      let result = to_value(&chain);
      while let Some(inner) = chain.0 {
        chain = *inner;
      }
      fails_with(result, ValueError::TooDeep);
      let arrays = |count| (1..count).fold(Value::Array(vec![]), |child, _| Value::Array(vec![child]));
      let links = arrays(DEPTH_CEILING);
      assert!(from_value::<Links>(links.clone(), limits).is_ok());
      fails_with(from_value::<Links>(Value::Array(vec![links]), limits), ValueError::TooDeep);

      let layers = arrays(126);
      assert!(
        from_value::<Option<Box<Links>>>(layers.clone(), limits).is_ok(),
        "126 Links and their vectors plus Option and Box take 126 * 2 + 2 = 254 steps"
      );
      let wrapped = Value::Array(vec![layers]);
      let Err(err) = from_value::<Vec<Option<Box<Links>>>>(wrapped.clone(), limits) else {
        panic!("one more vector takes 255 steps in 127 containers");
      };
      assert_eq!(err.problem(), &Problem::Value(ValueError::TooDeep));
      assert_eq!(err.at(), format!("${}", "[0]".repeat(126)));

      assert!(
        from_value::<Vec<Links>>(wrapped.clone(), limits).is_ok(),
        "126 Links and one outer vector take 127 containers and 253 steps"
      );
      let Err(err) = from_value::<Vec<Vec<Links>>>(Value::Array(vec![wrapped]), limits) else {
        panic!("one more vector takes 128 containers in 254 steps");
      };
      assert_eq!(err.problem(), &Problem::Value(ValueError::TooDeep));
      assert_eq!(err.at(), format!("${}", "[0]".repeat(127)));

      let wide = (0..80).fold(Value::Null, |child, _| {
        Value::Map(vec![(text("value"), Value::Map(vec![])), (text("next"), child)])
      });
      let tree = from_value::<Tree<Wide>>(wide, limits).unwrap();
      fails_with(to_value(&tree), ValueError::TooDeep);
    })
    .unwrap()
    .join()
    .unwrap();
}

#[test]
fn empty_maps_can_fit_on_the_wire_and_exceed_the_rust_allocation_budget() {
  let limits = DataLimits::default();
  let raw = Value::Array(vec![Value::Map(vec![]); 262_144]);
  fails_with(from_value::<Vec<Wide>>(raw, limits), ValueError::OverBudget);
  let mut table = TypeTable::new();
  let ty = table.add::<Vec<Wide>>();
  let types = table.finish().unwrap();
  for count in [131_071_u32, 131_072, 262_143, 262_144] {
    let mut bytes = vec![0x9a];
    bytes.extend_from_slice(&count.to_be_bytes());
    bytes.resize(5 + count as usize, 0xa0);
    let raw = data::decode(&bytes, Codec::Cbor, &limits);
    if count == 262_144 {
      assert_eq!(raw.unwrap_err(), DecodeError::OverBudget);
    } else {
      assert!(matches!(raw, Ok(Value::Array(ref a)) if a.len() == count as usize));
      drop(raw);
      let normalized = decode(&ty, &types, &bytes, Codec::Cbor, &limits).unwrap();
      fails_with(from_value::<Vec<Wide>>(normalized, limits), ValueError::OverBudget);
    }
  }
}
