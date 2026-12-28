use pavia_contract::ValueError;
use pavia_contract::schema::{Definition, Enum, Field, Primitive, Struct, Type, Types, Variant};
use pavia_proto::data::{self, Codec, DataLimits, DecodeError, EncodeError, Value};
use proptest::prelude::*;

use super::{ErrorKind, Problem, TypedError, cbor_order, decode, encode, scalar};

fn primitive(primitive: Primitive) -> Type {
  Type::from(primitive)
}

fn reference(name: &str) -> Type {
  Type::Ref(name.into())
}

fn text(text: &str) -> Value {
  Value::Text(text.into())
}

fn map(entries: &[(&str, Value)]) -> Value {
  Value::Map(entries.iter().map(|(key, value)| (text(key), value.clone())).collect())
}

fn types() -> Types {
  Types::from([
    (
      "Message".into(),
      Definition::Struct(Struct::new(vec![
        Field::new("id", primitive(Primitive::U32)),
        Field::new("tags", Type::List(Box::new(primitive(Primitive::String)))),
        Field::new("note", Type::Option(Box::new(primitive(Primitive::String)))).optional(),
      ])),
    ),
    (
      "Status".into(),
      Definition::Enum(Enum::new(vec![
        Variant::unit("Idle"),
        Variant::new("Busy", primitive(Primitive::U8)),
      ])),
    ),
    (
      "Open".into(),
      Definition::Enum(Enum::new(vec![Variant::unit("Idle"), Variant::new("Busy", primitive(Primitive::U8))]).open()),
    ),
    ("Loop".into(), Definition::Alias(reference("Again"))),
    ("Again".into(), Definition::Alias(reference("Loop"))),
    (
      "Nested".into(),
      Definition::Alias(Type::Option(Box::new(reference("Nested")))),
    ),
  ])
}

fn tagged(tags: usize) -> Value {
  (0..tags).fold(Value::Unsigned(0), |item, _| Value::Tag(1, Box::new(item)))
}

fn arrays(depth: usize) -> Value {
  (0..depth).fold(Value::Null, |item, _| Value::Array(vec![item]))
}

fn maps(depth: usize) -> Value {
  (0..depth).fold(Value::Null, |item, _| Value::Map(vec![(text("k"), item)]))
}

fn links(depth: usize) -> Value {
  (0..depth).fold(text("End"), |item, _| Value::Map(vec![(text("Next"), item)]))
}

fn tree() -> (Type, Types) {
  let types = Types::from([(
    "Tree".into(),
    Definition::Struct(Struct::new(vec![Field::new("kids", Type::List(Box::new(reference("Tree"))))])),
  )]);
  (Type::List(Box::new(reference("Tree"))), types)
}

fn chains() -> Types {
  Types::from([
    (
      "Link".into(),
      Definition::Enum(Enum::new(vec![Variant::unit("End"), Variant::new("Next", reference("Link"))])),
    ),
    ("ByName".into(), Definition::Alias(Type::Map(Box::new(reference("ByName"))))),
    ("Pair".into(), Definition::Alias(Type::Tuple(vec![reference("Pair")]))),
    ("Items".into(), Definition::Alias(Type::List(Box::new(reference("Items"))))),
  ])
}

fn nested_in_each_container(levels: usize) -> [(Type, Value, &'static str); 4] {
  let nest = |ty: fn(Type) -> Type, item: fn(Value) -> Value| {
    (
      (0..levels).fold(primitive(Primitive::U8), |inner, _| ty(inner)),
      (0..levels).fold(Value::Unsigned(1), |inner, _| item(inner)),
    )
  };
  let (list, in_lists) = nest(|ty| Type::List(Box::new(ty)), |item| Value::Array(vec![item]));
  let (tuple, in_tuples) = nest(|ty| Type::Tuple(vec![ty]), |item| Value::Array(vec![item]));
  let (by_name, in_maps) = nest(|ty| Type::Map(Box::new(ty)), |item| Value::Map(vec![(text("a"), item)]));
  [
    (list, in_lists, "[0]"),
    (tuple, in_tuples, "[0]"),
    (by_name, in_maps, "[\"a\"]"),
    (reference("Link"), links(levels), ".Next"),
  ]
}

fn problem_of(ty: &Type, value: &Value, codec: Codec) -> (String, Problem) {
  let error = encode(ty, &types(), value, codec).unwrap_err();
  (error.at().to_owned(), error.problem().clone())
}

fn decode_problem(ty: &Type, data: &[u8], codec: Codec) -> (String, Problem) {
  let error = decode(ty, &types(), data, codec, &DataLimits::default()).unwrap_err();
  (error.at().to_owned(), error.problem().clone())
}

#[test]
fn classifies_each_problem_as_a_mismatch_or_a_codec_failure() {
  let cases = [
    (Problem::Decode(DecodeError::Malformed), None, Some(DecodeError::Malformed)),
    (
      Problem::Encode(EncodeError::DuplicateKey),
      Some(EncodeError::DuplicateKey),
      None,
    ),
    (Problem::Value(ValueError::Expected("u64")), None, None),
    (Problem::Value(ValueError::OutOfRange("u8")), None, None),
    (Problem::Tag(1), None, None),
    (Problem::Value(ValueError::DuplicateKey("id".into())), None, None),
    (Problem::Value(ValueError::MissingField("id".into())), None, None),
    (Problem::Value(ValueError::UnknownField("id".into())), None, None),
    (Problem::Value(ValueError::UnknownVariant("Idle".into())), None, None),
    (Problem::Value(ValueError::TupleLength { expected: 1, found: 2 }), None, None),
    (Problem::UnknownType("Event".into()), None, None),
    (Problem::TooDeep, Some(EncodeError::TooDeep), None),
  ];
  for (problem, encode, decode) in cases {
    let error = TypedError::new(problem);
    assert_eq!(
      (error.encode_failure(), error.decode_failure()),
      (encode, decode),
      "{error:?}"
    );
  }
}

#[test]
fn kind_sorts_each_problem_by_how_a_caller_answers_it() {
  let cases = [
    (
      Problem::Decode(DecodeError::Malformed),
      ErrorKind::Undecodable(DecodeError::Malformed),
    ),
    (
      Problem::Decode(DecodeError::TooDeep),
      ErrorKind::Undecodable(DecodeError::TooDeep),
    ),
    (
      Problem::Encode(EncodeError::DuplicateKey),
      ErrorKind::Unencodable(EncodeError::DuplicateKey),
    ),
    (
      Problem::Encode(EncodeError::NotJson),
      ErrorKind::Unencodable(EncodeError::NotJson),
    ),
    (
      Problem::Encode(EncodeError::ReservedSimpleValue),
      ErrorKind::Unencodable(EncodeError::ReservedSimpleValue),
    ),
    (Problem::Encode(EncodeError::TooDeep), ErrorKind::TooDeep),
    (Problem::TooDeep, ErrorKind::TooDeep),
    (Problem::Value(ValueError::TooDeep), ErrorKind::TooDeep),
    (Problem::Value(ValueError::OverBudget), ErrorKind::OverBudget),
    (Problem::Value(ValueError::Expected("u64")), ErrorKind::Mismatch),
    (Problem::Value(ValueError::OutOfRange("u8")), ErrorKind::Mismatch),
    (Problem::Value(ValueError::DuplicateKey("id".into())), ErrorKind::Mismatch),
    (Problem::Value(ValueError::MissingField("id".into())), ErrorKind::Mismatch),
    (Problem::Value(ValueError::UnknownField("id".into())), ErrorKind::Mismatch),
    (Problem::Value(ValueError::UnknownVariant("Idle".into())), ErrorKind::Mismatch),
    (
      Problem::Value(ValueError::TupleLength { expected: 1, found: 2 }),
      ErrorKind::Mismatch,
    ),
    (Problem::Value(ValueError::CatchAllNotEncodable), ErrorKind::Mismatch),
    (Problem::Tag(1), ErrorKind::Mismatch),
    (Problem::UnknownType("Event".into()), ErrorKind::Mismatch),
  ];
  for (problem, expected) in cases {
    let error = TypedError::new(problem);
    assert_eq!(error.kind(), expected, "{error:?}");
  }
}

#[test]
fn classifies_refusals_from_encode_and_decode() {
  let types = Types::new();
  let unsigned = primitive(Primitive::U64);
  let any = primitive(Primitive::Any);
  let list = (0..17).fold(any.clone(), |inner, _| Type::List(Box::new(inner)));
  let nan = Value::Float(f64::NAN);
  let cases = [
    (&unsigned, Value::Bool(true), Codec::Cbor, None, ErrorKind::Mismatch),
    (
      &primitive(Primitive::F64),
      nan.clone(),
      Codec::Json,
      Some(EncodeError::NotJson),
      ErrorKind::Unencodable(EncodeError::NotJson),
    ),
    (
      &any,
      Value::Array(vec![nan]),
      Codec::Json,
      Some(EncodeError::NotJson),
      ErrorKind::Unencodable(EncodeError::NotJson),
    ),
    (&any, arrays(17), Codec::Cbor, Some(EncodeError::TooDeep), ErrorKind::TooDeep),
    (&list, arrays(17), Codec::Cbor, Some(EncodeError::TooDeep), ErrorKind::TooDeep),
  ];
  for (ty, value, codec, expected, kind) in cases {
    let error = encode(ty, &types, &value, codec).unwrap_err();
    assert_eq!((error.encode_failure(), error.decode_failure()), (expected, None), "{ty:?}");
    assert_eq!(error.kind(), kind, "{ty:?}");
  }

  let limits = DataLimits::default();
  let small = DataLimits {
    max_decoded: 0,
    ..DataLimits::default()
  };
  for (bytes, limits) in [([0x18], &limits), ([0x01], &small)] {
    let expected = data::decode(&bytes, Codec::Cbor, limits).unwrap_err();
    let error = decode(&unsigned, &types, &bytes, Codec::Cbor, limits).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Undecodable(expected), "{bytes:?}");
    assert_eq!(
      (error.encode_failure(), error.decode_failure()),
      (None, Some(expected)),
      "{bytes:?}"
    );
  }
  let error = decode(&unsigned, &types, &[0x61, b'x'], Codec::Cbor, &limits).unwrap_err();
  assert_eq!(error.kind(), ErrorKind::Mismatch);
  assert_eq!((error.encode_failure(), error.decode_failure()), (None, None));
}

#[test]
fn names_where_an_encoded_value_does_not_fit() {
  let message = reference("Message");
  let cases = [
    (
      map(&[
        ("id", Value::Unsigned(1)),
        ("tags", Value::Array(vec![text("a"), Value::Unsigned(2)])),
      ]),
      ("$.tags[1]", Problem::Value(ValueError::Expected("string"))),
    ),
    (
      map(&[("id", Value::Unsigned(1))]),
      ("$", Problem::Value(ValueError::MissingField("tags".into()))),
    ),
    (
      map(&[
        ("id", Value::Unsigned(1)),
        ("tags", Value::Array(vec![])),
        ("extra", Value::Null),
      ]),
      ("$", Problem::Value(ValueError::UnknownField("extra".into()))),
    ),
    (
      map(&[("id", Value::Unsigned(1)), ("id", Value::Unsigned(2))]),
      ("$", Problem::Value(ValueError::DuplicateKey("id".into()))),
    ),
    (
      map(&[("id", Value::Negative(0)), ("tags", Value::Array(vec![]))]),
      ("$.id", Problem::Value(ValueError::OutOfRange("u32"))),
    ),
    (text("message"), ("$", Problem::Value(ValueError::Expected("a map")))),
    (
      Value::Map(vec![(Value::Unsigned(1), Value::Null)]),
      ("$", Problem::Value(ValueError::Expected("text keys"))),
    ),
  ];
  for (value, (at, problem)) in cases {
    assert_eq!(problem_of(&message, &value, Codec::Cbor), (at.to_owned(), problem));
  }
}

#[test]
fn refuses_variants_tuples_and_types_that_do_not_fit() {
  let status = reference("Status");
  assert_eq!(
    problem_of(&status, &text("Gone"), Codec::Json),
    ("$".into(), Problem::Value(ValueError::UnknownVariant("Gone".into())))
  );
  assert_eq!(
    problem_of(&status, &map(&[("Idle", Value::Null)]), Codec::Json),
    ("$".into(), Problem::Value(ValueError::UnknownVariant("Idle".into())))
  );
  assert_eq!(
    problem_of(&status, &text("Busy"), Codec::Json),
    ("$".into(), Problem::Value(ValueError::UnknownVariant("Busy".into())))
  );
  assert_eq!(
    problem_of(&status, &map(&[("Busy", Value::Unsigned(300))]), Codec::Json),
    ("$.Busy".into(), Problem::Value(ValueError::OutOfRange("u8")))
  );
  assert_eq!(
    problem_of(&status, &Value::Unsigned(1), Codec::Json),
    (
      "$".into(),
      Problem::Value(ValueError::Expected("a variant name or a one-entry map"))
    )
  );
  let pair = Type::Tuple(vec![primitive(Primitive::U8), primitive(Primitive::Bool)]);
  assert_eq!(
    problem_of(&pair, &Value::Array(vec![Value::Unsigned(1)]), Codec::Cbor),
    ("$".into(), Problem::Value(ValueError::TupleLength { expected: 2, found: 1 }))
  );
  assert_eq!(
    problem_of(&pair, &Value::Array(vec![Value::Unsigned(1), Value::Null]), Codec::Cbor),
    ("$[1]".into(), Problem::Value(ValueError::Expected("bool")))
  );
  assert_eq!(
    problem_of(&reference("Missing"), &Value::Null, Codec::Cbor),
    ("$".into(), Problem::UnknownType("Missing".into()))
  );
  assert_eq!(
    problem_of(&reference("Loop"), &Value::Null, Codec::Cbor),
    ("$".into(), Problem::UnknownType("Loop".into()))
  );
}

#[test]
fn refuses_scalars_outside_their_type() {
  let cases = [
    (
      Primitive::F32,
      Value::Float(1e40),
      Problem::Value(ValueError::OutOfRange("f32")),
    ),
    (
      Primitive::F32,
      Value::Float(0.1),
      Problem::Value(ValueError::OutOfRange("f32")),
    ),
    (
      Primitive::F64,
      Value::Unsigned(1),
      Problem::Value(ValueError::Expected("f64")),
    ),
    (
      Primitive::Timestamp,
      Value::Tag(1, Box::new(Value::Float(f64::NAN))),
      Problem::Value(ValueError::OutOfRange("timestamp")),
    ),
    (
      Primitive::Timestamp,
      Value::Tag(0, Box::new(text("2025"))),
      Problem::Value(ValueError::Expected("timestamp")),
    ),
    (
      Primitive::Uuid,
      Value::Tag(37, Box::new(Value::Bytes(vec![0; 15]))),
      Problem::Value(ValueError::Expected("16 bytes in tag 37")),
    ),
    (
      Primitive::Uuid,
      Value::Tag(37, Box::new(text("x"))),
      Problem::Value(ValueError::Expected("16 bytes in tag 37")),
    ),
    (Primitive::Bytes, text("AA"), Problem::Value(ValueError::Expected("bytes"))),
    (
      Primitive::Unit,
      Value::Bool(false),
      Problem::Value(ValueError::Expected("unit")),
    ),
    (
      Primitive::I64,
      Value::Unsigned(u64::MAX),
      Problem::Value(ValueError::OutOfRange("i64")),
    ),
  ];
  for (primitive, value, expected) in cases {
    for codec in [Codec::Cbor, Codec::Json] {
      assert_eq!(
        problem_of(&Type::from(primitive), &value, codec).1,
        expected,
        "{primitive:?} {value:?}"
      );
    }
  }
  assert_eq!(
    problem_of(&Type::from(Primitive::F32), &Value::Float(f64::NAN), Codec::Json).1,
    Problem::Encode(EncodeError::NotJson)
  );
}

#[test]
fn refuses_a_json_any_at_its_first_tag_however_many_follow() {
  let any = Type::from(Primitive::Any);
  for tags in [1, 16, 17, 18, 100] {
    assert_eq!(
      problem_of(&any, &tagged(tags), Codec::Json),
      ("$".into(), Problem::Encode(EncodeError::NotJson)),
      "{tags} tags"
    );
  }
  for tags in [18, 100] {
    assert_eq!(
      problem_of(&any, &tagged(tags), Codec::Cbor),
      ("$".into(), Problem::TooDeep),
      "{tags} tags"
    );
  }
}

#[test]
fn refuses_a_value_far_too_deep_on_a_small_stack() {
  let refused = std::thread::Builder::new()
    .stack_size(2 << 20)
    .spawn(|| {
      let any = primitive(Primitive::Any);
      let list = Type::List(Box::new(primitive(Primitive::Any)));
      let (tree, mut types) = tree();
      types.extend(chains());
      let chain = tagged(10_000);
      let held = Value::Array(vec![tagged(10_000)]);
      let past = Value::Array(vec![arrays(16), tagged(10_000)]);
      let forest = (0..10_000).fold(Value::Array(vec![]), |kids, _| {
        Value::Array(vec![Value::Map(vec![(text("kids"), kids)])])
      });
      let linked = links(10_000);
      let by_name = maps(10_000);
      let in_arrays = arrays(10_000);
      let problem = |ty: &Type, value: &Value, codec: Codec| {
        let error = encode(ty, &types, value, codec).unwrap_err();
        (error.at().to_owned(), error.problem().clone())
      };
      let problems = [
        problem(&any, &chain, Codec::Json),
        problem(&list, &held, Codec::Json),
        problem(&any, &chain, Codec::Cbor),
        problem(&list, &held, Codec::Cbor),
        problem(&any, &past, Codec::Json),
        problem(&any, &past, Codec::Cbor),
        problem(&tree, &forest, Codec::Json),
        problem(&tree, &forest, Codec::Cbor),
        problem(&reference("Link"), &linked, Codec::Json),
        problem(&reference("Link"), &linked, Codec::Cbor),
        problem(&reference("ByName"), &by_name, Codec::Json),
        problem(&reference("ByName"), &by_name, Codec::Cbor),
        problem(&reference("Pair"), &in_arrays, Codec::Json),
        problem(&reference("Pair"), &in_arrays, Codec::Cbor),
        problem(&reference("Items"), &in_arrays, Codec::Json),
        problem(&reference("Items"), &in_arrays, Codec::Cbor),
      ];
      std::mem::forget(chain);
      std::mem::forget(held);
      std::mem::forget(past);
      std::mem::forget(forest);
      std::mem::forget(linked);
      std::mem::forget(by_name);
      std::mem::forget(in_arrays);
      problems
    })
    .unwrap()
    .join()
    .unwrap();
  let forest_at = format!("$[0]{}.kids", ".kids[0]".repeat(7));
  let links_at = format!("${}", ".Next".repeat(16));
  let by_name_at = format!("${}", "[\"k\"]".repeat(16));
  let arrays_at = format!("${}", "[0]".repeat(16));
  assert_eq!(
    refused,
    [
      ("$".into(), Problem::Encode(EncodeError::NotJson)),
      ("$[0]".into(), Problem::Encode(EncodeError::NotJson)),
      ("$".into(), Problem::TooDeep),
      ("$[0]".into(), Problem::TooDeep),
      ("$".into(), Problem::TooDeep),
      ("$".into(), Problem::TooDeep),
      (forest_at.clone(), Problem::TooDeep),
      (forest_at, Problem::TooDeep),
      (links_at.clone(), Problem::TooDeep),
      (links_at, Problem::TooDeep),
      (by_name_at.clone(), Problem::TooDeep),
      (by_name_at, Problem::TooDeep),
      (arrays_at.clone(), Problem::TooDeep),
      (arrays_at.clone(), Problem::TooDeep),
      (arrays_at.clone(), Problem::TooDeep),
      (arrays_at, Problem::TooDeep),
    ]
  );
}

#[test]
fn refuses_a_data_section_past_the_decoded_size_limit_whatever_its_type() {
  let list = Type::List(Box::new(primitive(Primitive::U8)));
  let value = Value::Array(vec![Value::Unsigned(1); 100]);
  for codec in [Codec::Cbor, Codec::Json] {
    let data = encode(&list, &types(), &value, codec).unwrap();
    let size = 32 * if codec == Codec::Json { 1 + 128 + 64 } else { 1 + 100 };
    let at = DataLimits {
      max_decoded: size,
      ..DataLimits::default()
    };
    assert_eq!(decode(&list, &types(), &data, codec, &at), Ok(value.clone()));
    let below = DataLimits {
      max_decoded: size - 1,
      ..DataLimits::default()
    };
    let error = decode(&list, &types(), &data, codec, &below).unwrap_err();
    assert_eq!(error.at(), "$");
    assert_eq!(error.problem(), &Problem::Decode(DecodeError::OverBudget));
  }
}

#[test]
fn passes_any_through_and_refuses_it_where_the_codec_has_no_form() {
  let any = Type::from(Primitive::Any);
  let tagged = Value::Map(vec![(Value::Unsigned(1), Value::Tag(2, Box::new(Value::Bytes(vec![1]))))]);
  let cbor = encode(&any, &types(), &tagged, Codec::Cbor).unwrap();
  assert_eq!(
    decode(&any, &types(), &cbor, Codec::Cbor, &DataLimits::default()),
    Ok(tagged.clone())
  );
  assert_eq!(
    problem_of(&any, &tagged, Codec::Json),
    ("$".into(), Problem::Encode(EncodeError::NotJson))
  );
}

#[test]
fn compatible_values_keep_only_the_name_and_cannot_be_written_back() {
  let ty = reference("Open");
  let longest = "A".repeat(255);
  for codec in [Codec::Cbor, Codec::Json] {
    for name in ["New", "Unknown", "_Next2", &longest] {
      for value in [text(name), map(&[(name, maps(2))])] {
        let mut data = Vec::new();
        data::encode(&value, codec, &mut data).unwrap();
        let decoded = decode(&ty, &types(), &data, codec, &DataLimits::default()).unwrap();
        assert_eq!(decoded, text(name));
        assert_eq!(
          problem_of(&ty, &decoded, codec),
          ("$".into(), Problem::Value(ValueError::UnknownVariant(name.into())))
        );
        assert_eq!(
          decode_problem(&reference("Status"), &data, codec).1,
          Problem::Value(ValueError::UnknownVariant(name.into()))
        );
      }
    }
  }
  assert_eq!(
    decode(&ty, &types(), br#""N\u0065w""#, Codec::Json, &DataLimits::default()),
    Ok(text("New"))
  );
}

#[test]
fn escapes_an_unknown_variant_once() {
  let (at, problem) = decode_problem(&reference("Open"), br#""\nX""#, Codec::Json);
  let error = TypedError { at, problem };
  assert_eq!(error.to_string(), r"$: variant `\nX` is not in the type");
}

#[test]
fn compatible_values_require_valid_names_and_declared_shapes() {
  let ty = reference("Open");
  for codec in [Codec::Cbor, Codec::Json] {
    for name in ["", "0a", "a-b", "a\nb", "é", &"x".repeat(256)] {
      for value in [text(name), map(&[(name, Value::Null)])] {
        let mut data = Vec::new();
        data::encode(&value, codec, &mut data).unwrap();
        assert!(matches!(
          decode_problem(&ty, &data, codec).1,
          Problem::Value(ValueError::UnknownVariant(_))
        ));
      }
    }
    let huge = text(&format!("\n{}", "x".repeat(65_535)));
    let mut data = Vec::new();
    data::encode(&huge, codec, &mut data).unwrap();
    for kind in [&ty, &reference("Status")] {
      let Problem::Value(ValueError::UnknownVariant(name)) = decode_problem(kind, &data, codec).1 else {
        panic!()
      };
      assert_eq!(name.len(), 259);
      assert_eq!(name, format!("\\n{}…", "x".repeat(254)));
    }
  }
  assert_eq!(
    decode_problem(&ty, br#"{"Busy":256}"#, Codec::Json),
    ("$.Busy".into(), Problem::Value(ValueError::OutOfRange("u8")))
  );
  assert_eq!(
    decode(
      &ty,
      &types(),
      &[0xa1, 0x61, b'X', 0x81, 0xa1, 0xc5, 0, 1],
      Codec::Cbor,
      &DataLimits::default()
    ),
    Ok(text("X"))
  );
}

#[test]
fn checks_struct_keys_before_required_fields() {
  let point = Type::Struct(Struct::new(vec![Field::new("x", primitive(Primitive::U32))]));
  assert_eq!(
    decode_problem(&point, &[0xa1, 1, 0], Codec::Cbor),
    ("$".into(), Problem::Value(ValueError::Expected("text keys")))
  );
}

#[test]
fn ignored_fields_still_obey_parser_limits() {
  let ty = Type::Struct(Struct::new(vec![]));
  let empty = Value::Map(vec![]);
  let limits = DataLimits::default();
  for codec in [Codec::Cbor, Codec::Json] {
    let mut data = Vec::new();
    data::encode(&map(&[("z", arrays(15))]), codec, &mut data).unwrap();
    assert_eq!(decode(&ty, &types(), &data, codec, &limits), Ok(empty.clone()));
    let small = DataLimits {
      max_decoded: 512,
      ..limits
    };
    assert_eq!(
      decode(&ty, &types(), &data, codec, &small).unwrap_err().decode_failure(),
      Some(DecodeError::OverBudget)
    );
  }
  for (codec, data) in [
    (Codec::Cbor, &[0xa2, 0x61, b'z', 0, 0x61, b'z', 1][..]),
    (Codec::Json, &br#"{"z":0,"z":1}"#[..]),
  ] {
    assert_eq!(decode_problem(&ty, data, codec).1, Problem::Decode(DecodeError::DuplicateKey));
  }
  assert_eq!(
    decode_problem(&ty, b"{\"z\":\"\xff\"}", Codec::Json).1,
    Problem::Decode(DecodeError::InvalidUtf8)
  );
  assert_eq!(
    decode_problem(&ty, &[0xa1, 1, 1], Codec::Cbor).1,
    Problem::Value(ValueError::Expected("text keys"))
  );
}

#[test]
fn ignored_fields_accept_newer_tagged_types() {
  let older = Type::Struct(Struct::new(vec![]));
  let limits = DataLimits::default();
  for (kind, value) in [
    (Primitive::Timestamp, Value::Tag(1, Box::new(Value::Unsigned(1_700_000_000)))),
    (Primitive::Uuid, Value::Tag(37, Box::new(Value::Bytes(vec![0; 16])))),
    (Primitive::Any, Value::Tag(4, Box::new(Value::Null))),
  ] {
    let newer = Type::Struct(Struct::new(vec![
      Field::new("extra", Type::Option(Box::new(primitive(kind)))).optional(),
    ]));
    for codec in [Codec::Cbor, Codec::Json] {
      if kind == Primitive::Any && codec == Codec::Json {
        continue;
      }
      let bytes = encode(&newer, &types(), &map(&[("extra", value.clone())]), codec).unwrap();
      assert_eq!(decode(&older, &types(), &bytes, codec, &limits), Ok(map(&[])));
    }
  }
}

#[test]
fn ignored_fields_obey_the_tag_limit_at_the_depth_ceiling() {
  let ty = Type::Struct(Struct::new(vec![]));
  let limits = DataLimits {
    max_depth: data::DEPTH_CEILING,
    ..DataLimits::default()
  };
  let mut data = vec![0xa1, 0x61, b'z'];
  data.extend(std::iter::repeat_n(0xa1, limits.max_depth - 1));
  data.extend(std::iter::repeat_n(0xc5, limits.max_depth));
  data.extend(std::iter::repeat_n(0, limits.max_depth));
  assert_eq!(decode(&ty, &types(), &data, Codec::Cbor, &limits), Ok(map(&[])));
  data.insert(limits.max_depth + 2, 0xc5);
  assert_eq!(
    decode(&ty, &types(), &data, Codec::Cbor, &limits)
      .unwrap_err()
      .decode_failure(),
    Some(DecodeError::TooDeep)
  );
}

#[test]
fn ignored_fields_drop_a_tagged_value_under_a_long_key() {
  let ty = Type::Struct(Struct::new(vec![]));
  let name = format!("\n{}", "z".repeat(65_535));
  let mut data = Vec::new();
  data::encode(&map(&[(&name, tagged(1))]), Codec::Cbor, &mut data).unwrap();
  assert_eq!(
    decode(&ty, &types(), &data, Codec::Cbor, &DataLimits::default()),
    Ok(map(&[]))
  );
}

#[test]
fn reports_where_a_decoded_value_does_not_fit() {
  let list = Type::List(Box::new(reference("Status")));
  assert_eq!(
    decode_problem(&list, br#"["Idle",{"Busy":"7"}]"#, Codec::Json),
    ("$[1].Busy".into(), Problem::Value(ValueError::Expected("u8")))
  );
  assert_eq!(
    decode_problem(&list, br#"["Idle",{"Busy":1,"Idle":2}]"#, Codec::Json),
    (
      "$[1]".into(),
      Problem::Value(ValueError::Expected("a variant name or a one-entry map"))
    )
  );
  assert_eq!(
    decode_problem(&list, &[0x81, 0xa1, 0x01, 0x01], Codec::Cbor),
    (
      "$[0]".into(),
      Problem::Value(ValueError::Expected("a variant name or a one-entry map"))
    )
  );
  assert_eq!(
    decode_problem(&reference("Message"), br#"{"id":1,"x":1}"#, Codec::Json),
    ("$".into(), Problem::Value(ValueError::MissingField("tags".into())))
  );
  assert_eq!(
    decode_problem(&primitive(Primitive::U8), b"[", Codec::Json),
    ("$".into(), Problem::Decode(DecodeError::Malformed))
  );
  assert_eq!(
    decode_problem(
      &primitive(Primitive::F32),
      &[0xfb, 0x48, 0x3d, 0x6e, 0x3d, 0x00, 0, 0, 0],
      Codec::Cbor
    ),
    ("$".into(), Problem::Value(ValueError::OutOfRange("f32")))
  );
  assert_eq!(
    decode_problem(&primitive(Primitive::Bool), &[0xc5, 0xf5], Codec::Cbor),
    ("$".into(), Problem::Tag(5))
  );
  assert_eq!(
    decode_problem(&primitive(Primitive::Bytes), b"\"AA==\"", Codec::Json),
    ("$".into(), Problem::Value(ValueError::Expected("unpadded base64url")))
  );
  assert_eq!(
    decode_problem(
      &Type::Map(Box::new(primitive(Primitive::U8))),
      &[0xa1, 0x01, 0x01],
      Codec::Cbor
    ),
    ("$".into(), Problem::Value(ValueError::Expected("text keys")))
  );
  assert_eq!(
    decode_problem(&Type::Tuple(vec![primitive(Primitive::U8)]), b"{}", Codec::Json),
    ("$".into(), Problem::Value(ValueError::Expected("an array")))
  );
}

#[test]
fn refuses_a_type_that_loops_through_options_without_reading_the_value() {
  let nested = reference("Nested");
  let refused = ("$".to_owned(), Problem::UnknownType("Nested".into()));
  for codec in [Codec::Cbor, Codec::Json] {
    assert_eq!(problem_of(&nested, &Value::Unsigned(1), codec), refused, "{codec:?}");
    assert_eq!(
      encode(&nested, &types(), &Value::Null, codec).map(|_| ()),
      Ok(()),
      "{codec:?}"
    );
  }
  assert_eq!(decode_problem(&nested, &[0x01], Codec::Cbor), refused);
  assert_eq!(decode_problem(&nested, b"1", Codec::Json), refused);
  assert_eq!(
    decode(&nested, &types(), &[0xf6], Codec::Cbor, &DataLimits::default()),
    Ok(Value::Null)
  );
  let doubled = Type::Option(Box::new(Type::Option(Box::new(primitive(Primitive::U8)))));
  assert_eq!(
    decode(&doubled, &types(), b"7", Codec::Json, &DataLimits::default()),
    Ok(Value::Unsigned(7))
  );
}

#[test]
fn try_integer_accepts_exactly_the_cbor_integer_range() {
  assert_eq!(scalar::try_integer(-18_446_744_073_709_551_617), None);
  assert_eq!(
    scalar::try_integer(-18_446_744_073_709_551_616),
    Some(Value::Negative(u64::MAX))
  );
  assert_eq!(
    scalar::try_integer(18_446_744_073_709_551_615),
    Some(Value::Unsigned(u64::MAX))
  );
  assert_eq!(scalar::try_integer(18_446_744_073_709_551_616), None);
}

#[test]
fn reads_a_json_integer_as_a_float_and_rounds_f32() {
  let limits = DataLimits::default();
  assert_eq!(
    decode(&primitive(Primitive::F64), &types(), b"-3", Codec::Json, &limits),
    Ok(Value::Float(-3.0))
  );
  assert_eq!(
    decode(&primitive(Primitive::F32), &types(), b"0.1", Codec::Json, &limits),
    Ok(Value::Float(f64::from(0.1_f32)))
  );
  assert_eq!(
    decode(&primitive(Primitive::F64), &types(), &[0x01], Codec::Cbor, &limits).map_err(|error| error.to_string()),
    Err("$: expected f64".to_owned())
  );
}

fn rich() -> (Type, Types) {
  let field = |name: &str, primitive: Primitive| Field::new(name, Type::from(primitive));
  let mut fields: Vec<Field> = [
    Primitive::Unit,
    Primitive::Bool,
    Primitive::I8,
    Primitive::I16,
    Primitive::I32,
    Primitive::I64,
    Primitive::U8,
    Primitive::U16,
    Primitive::U32,
    Primitive::U64,
    Primitive::F32,
    Primitive::F64,
    Primitive::String,
    Primitive::Bytes,
    Primitive::Timestamp,
    Primitive::Uuid,
  ]
  .into_iter()
  .map(|primitive| field(primitive.name(), primitive))
  .collect();
  fields.push(Field::new("maybe", Type::Option(Box::new(primitive(Primitive::U8)))).optional());
  fields.push(Field::new("list", Type::List(Box::new(primitive(Primitive::I16)))));
  fields.push(Field::new("map", Type::Map(Box::new(primitive(Primitive::Bool)))));
  fields.push(Field::new(
    "pair",
    Type::Tuple(vec![primitive(Primitive::U8), primitive(Primitive::String)]),
  ));
  fields.push(Field::new("status", reference("Status")));
  let types = Types::from([
    ("Rich".into(), Definition::Struct(Struct::new(fields))),
    (
      "Status".into(),
      Definition::Enum(Enum::new(vec![
        Variant::unit("Idle"),
        Variant::new("Busy", primitive(Primitive::U8)),
      ])),
    ),
  ]);
  (reference("Rich"), types)
}

fn integer_in(low: i128, high: i128) -> impl Strategy<Value = Value> {
  (low..=high).prop_map(scalar::integer)
}

fn rich_value() -> impl Strategy<Value = Value> {
  let scalars = (
    any::<bool>(),
    integer_in(i128::from(i8::MIN), i128::from(i8::MAX)),
    integer_in(i128::from(i16::MIN), i128::from(i16::MAX)),
    integer_in(i128::from(i32::MIN), i128::from(i32::MAX)),
    integer_in(i128::from(i64::MIN), i128::from(i64::MAX)),
    integer_in(0, i128::from(u8::MAX)),
    integer_in(0, i128::from(u16::MAX)),
    integer_in(0, i128::from(u32::MAX)),
    integer_in(0, i128::from(u64::MAX)),
  );
  let others = (
    any::<f32>().prop_filter("finite", |float| float.is_finite()),
    any::<f64>().prop_filter("finite", |float| float.is_finite()),
    ".*",
    proptest::collection::vec(any::<u8>(), 0..8),
    scalar::MIN_MILLIS..=scalar::MAX_MILLIS,
    any::<[u8; 16]>(),
    proptest::option::of(any::<u8>()),
    proptest::collection::vec(any::<i16>(), 0..4),
    proptest::collection::btree_map(".{0,3}", any::<bool>(), 0..4),
    (any::<u8>(), ".{0,3}"),
    proptest::option::of(any::<u8>()),
  );
  (scalars, others).prop_map(
    |(
      (flag, i8, i16, i32, i64, u8, u16, u32, u64),
      (f32, f64, string, bytes, millis, uuid, maybe, list, entries, (first, second), busy),
    )| {
      let mut entries: Vec<(String, bool)> = entries.into_iter().collect();
      entries.sort_by(|(left, _), (right, _)| cbor_order(left, right));
      let mut fields = vec![
        ("unit", Value::Null),
        ("bool", Value::Bool(flag)),
        ("i8", i8),
        ("i16", i16),
        ("i32", i32),
        ("i64", i64),
        ("u8", u8),
        ("u16", u16),
        ("u32", u32),
        ("u64", u64),
        ("f32", Value::Float(f64::from(f32))),
        ("f64", Value::Float(f64)),
        ("string", Value::Text(string)),
        ("bytes", Value::Bytes(bytes)),
        ("timestamp", Value::Tag(1, Box::new(scalar::epoch_seconds(millis)))),
        ("uuid", Value::Tag(37, Box::new(Value::Bytes(uuid.to_vec())))),
      ];
      if let Some(maybe) = maybe {
        fields.push(("maybe", Value::Unsigned(u64::from(maybe))));
      }
      fields.push((
        "list",
        Value::Array(list.into_iter().map(|item| scalar::integer(i128::from(item))).collect()),
      ));
      fields.push((
        "map",
        Value::Map(
          entries
            .into_iter()
            .map(|(key, flag)| (Value::Text(key), Value::Bool(flag)))
            .collect(),
        ),
      ));
      fields.push((
        "pair",
        Value::Array(vec![Value::Unsigned(u64::from(first)), Value::Text(second)]),
      ));
      fields.push((
        "status",
        busy.map_or_else(|| text("Idle"), |busy| map(&[("Busy", Value::Unsigned(u64::from(busy)))])),
      ));
      map(&fields)
    },
  )
}

proptest! {
  #[test]
  fn every_type_round_trips_in_both_codecs(value in rich_value()) {
    let (ty, types) = rich();
    for codec in [Codec::Cbor, Codec::Json] {
      let encoded = encode(&ty, &types, &value, codec).unwrap();
      let decoded = decode(&ty, &types, &encoded, codec, &DataLimits::default()).unwrap();
      prop_assert_eq!(&decoded, &value);
      prop_assert_eq!(encode(&ty, &types, &decoded, codec).unwrap(), encoded);
    }
  }
}

#[test]
fn refuses_to_encode_a_value_deeper_than_sixteen_whatever_this_side_reads() {
  let (_, tree) = tree();
  let mut value = map(&[("kids", Value::Array(vec![]))]);
  for _ in 0..7 {
    value = map(&[("kids", Value::Array(vec![value]))]);
  }
  let deeper = map(&[("kids", Value::Array(vec![value.clone()]))]);
  let reads_deeper = DataLimits {
    max_depth: 18,
    ..DataLimits::default()
  };
  let timestamps = (0..16).fold(primitive(Primitive::Timestamp), |ty, _| Type::List(Box::new(ty)));
  let stamped = (0..16).fold(Value::Tag(1, Box::new(Value::Unsigned(0))), |item, _| {
    Value::Array(vec![item])
  });
  for codec in [Codec::Cbor, Codec::Json] {
    let encoded = encode(&reference("Tree"), &tree, &value, codec).unwrap();
    assert_eq!(
      decode(&reference("Tree"), &tree, &encoded, codec, &reads_deeper),
      Ok(value.clone())
    );
    let written = match codec {
      Codec::Cbor => [&[0xa1, 0x64][..], b"kids", &[0x81], &encoded].concat(),
      Codec::Json => [&b"{\"kids\":["[..], &encoded, b"]}"].concat(),
    };
    assert_eq!(
      decode(&reference("Tree"), &tree, &written, codec, &reads_deeper),
      Ok(deeper.clone())
    );
    let error = encode(&reference("Tree"), &tree, &deeper, codec).unwrap_err();
    let at = format!("${}", ".kids[0]".repeat(8));
    assert_eq!((error.at(), error.problem()), (at.as_str(), &Problem::TooDeep), "{codec:?}");
    assert!(encode(&timestamps, &tree, &stamped, codec).is_ok(), "{codec:?}");
  }
  let tags = (0..17).fold(Value::Unsigned(0), |item, _| Value::Tag(2, Box::new(item)));
  let error = encode(&primitive(Primitive::Any), &tree, &tags, Codec::Cbor).unwrap_err();
  assert_eq!((error.at(), error.problem()), ("$", &Problem::TooDeep));
  let holder = Type::Struct(Struct::new(vec![Field::new("payload", primitive(Primitive::Any))]));
  let arrays = arrays(16);
  for codec in [Codec::Cbor, Codec::Json] {
    let error = encode(&holder, &tree, &map(&[("payload", arrays.clone())]), codec).unwrap_err();
    assert_eq!((error.at(), error.problem()), ("$.payload", &Problem::TooDeep), "{codec:?}");
    let alone = Value::Array(vec![arrays.clone()]);
    let error = encode(&primitive(Primitive::Any), &tree, &alone, codec).unwrap_err();
    assert_eq!((error.at(), error.problem()), ("$", &Problem::TooDeep), "{codec:?}");
  }
  let chains = chains();
  for codec in [Codec::Cbor, Codec::Json] {
    for (ty, value, step) in nested_in_each_container(16) {
      assert!(encode(&ty, &chains, &value, codec).is_ok(), "16 through {step} {codec:?}");
    }
    for (ty, value, step) in nested_in_each_container(17) {
      let error = encode(&ty, &chains, &value, codec).unwrap_err();
      let at = format!("${}", step.repeat(16));
      assert_eq!(
        (error.at(), error.problem()),
        (at.as_str(), &Problem::TooDeep),
        "17 through {step} {codec:?}"
      );
    }
  }
}

#[test]
fn map_reads_propagate_a_key_the_model_cannot_move() {
  use std::collections::BTreeMap;

  use super::model::DataModel;
  use pavia_contract::{Node, OwnedForm, ValueContext, ValueModel};

  struct Inconsistent;

  impl ValueModel for Inconsistent {
    type Value = Value;

    fn is_null(value: &Value) -> bool {
      DataModel::is_null(value)
    }

    fn text(value: &Value) -> Option<&str> {
      DataModel::text(value)
    }

    fn split(value: Value) -> Result<Node<Value>, ValueError> {
      if matches!(value, Value::Text(_)) {
        return Err(ValueError::Expected("a number"));
      }
      DataModel::split(value)
    }

    fn join(node: Node<Value>) -> Result<Value, ValueError> {
      DataModel::join(node)
    }
  }

  #[derive(pavia_contract::Contract, Debug)]
  struct Point {
    x: u8,
  }

  let input = map(&[("x", Value::Unsigned(1))]);
  let mut context = ValueContext::<Inconsistent>::new(16, 16, usize::MAX);
  let error = context.read::<Point>(input.clone()).unwrap_err();
  assert_eq!(error, ValueError::Expected("text keys"));
  assert_eq!(context.path(), "");

  let mut context = ValueContext::<Inconsistent>::new(16, 16, usize::MAX);
  let error = context.read::<BTreeMap<String, u8>>(input.clone()).unwrap_err();
  assert_eq!(error, ValueError::Expected("text keys"));
  assert_eq!(context.path(), "");

  let walk = super::Walk {
    types: &types(),
    codec: Codec::Cbor,
  };
  let form = || OwnedForm::<Inconsistent>::of_split(Inconsistent::split(input.clone()));
  let ty = primitive(Primitive::U8);
  let fields = Struct::new(vec![Field::new("x", ty.clone())]);
  for error in [
    walk.map_typed_of(&ty, form()).unwrap_err(),
    walk.struct_typed_of(&fields, form()).unwrap_err(),
  ] {
    assert_eq!(
      (error.at(), error.problem()),
      ("$", &Problem::Value(ValueError::Expected("text keys")))
    );
  }
}

#[test]
fn form_of_agrees_with_split() {
  use super::model::{DataModel, form_of};
  use pavia_contract::{Form, OwnedForm, ValueModel};

  for value in [
    Value::Tag(42, Box::new(Value::Null)),
    Value::Tag(1, Box::new(Value::Float(f64::NAN))),
    Value::Tag(37, Box::new(Value::Bytes(vec![0; 15]))),
    Value::Simple(9),
    Value::Undefined,
  ] {
    assert!(matches!(form_of(&value), Form::Other), "{value:?}");
    let node = DataModel::split(value.clone());
    assert!(node.is_err(), "{value:?}");
    assert!(
      matches!(OwnedForm::<DataModel>::of_split(node), OwnedForm::Other),
      "{value:?}"
    );
  }

  for value in [
    Value::Null,
    Value::Bool(true),
    Value::Unsigned(1),
    Value::Negative(2),
    Value::Float(0.5),
    Value::Bytes(vec![1]),
    Value::Tag(1, Box::new(Value::Unsigned(0))),
    Value::Tag(37, Box::new(Value::Bytes(vec![0; 16]))),
  ] {
    assert!(matches!(form_of(&value), Form::Other), "{value:?}");
    let node = DataModel::split(value.clone());
    assert!(node.is_ok(), "{value:?}");
    assert!(
      matches!(OwnedForm::<DataModel>::of_split(node), OwnedForm::Other),
      "{value:?}"
    );
  }

  for value in [
    text("name"),
    Value::Array(vec![Value::Null, text("item")]),
    map(&[("y", Value::Unsigned(1)), ("x", Value::Unsigned(2))]),
  ] {
    let node = DataModel::split(value.clone());
    match (form_of(&value), OwnedForm::<DataModel>::of_split(node)) {
      (Form::Text(a), OwnedForm::Text(b)) => assert_eq!(a, b),
      (Form::Array(a), OwnedForm::Array(b)) => assert_eq!(a, b),
      (Form::Map(a), OwnedForm::Map(b)) => assert_eq!(a, b),
      _ => panic!("different forms for {value:?}"),
    }
  }
}

#[test]
fn encode_refuses_non_text_keys_before_repeated_keys() {
  let ty = Type::Map(Box::new(primitive(Primitive::U8)));
  let value = Value::Map(vec![
    (text("a"), Value::Unsigned(1)),
    (text("a"), Value::Unsigned(2)),
    (Value::Unsigned(1), Value::Unsigned(3)),
  ]);
  for codec in [Codec::Cbor, Codec::Json] {
    assert_eq!(
      problem_of(&ty, &value, codec),
      ("$".into(), Problem::Value(ValueError::Expected("text keys")))
    );
  }
}

#[test]
fn bounds_peer_map_keys_in_error_paths() {
  let open = Type::Map(Box::new(reference("Open")));
  let by_name = Type::Map(Box::new(primitive(Primitive::U8)));
  let long = "x".repeat(65_536);
  let split = format!("{}é", "x".repeat(254));
  for (key, expected) in [
    (long, format!("$[\"{}…\"]", "x".repeat(255))),
    (split, format!("$[\"{}…\"]", "x".repeat(254))),
    ("x".repeat(255), format!("$[\"{}\"]", "x".repeat(255))),
    ("a\n\"\\".into(), r#"$["a\n\"\\"]"#.into()),
  ] {
    for codec in [Codec::Cbor, Codec::Json] {
      let mut bytes = Vec::new();
      data::encode(&map(&[(&key, Value::Null)]), codec, &mut bytes).unwrap();
      let error = decode(&by_name, &types(), &bytes, codec, &DataLimits::default()).unwrap_err();
      assert_eq!(error.problem(), &Problem::Value(ValueError::Expected("u8")));
      assert!(error.at().len() <= 263, "path has {} bytes", error.at().len());
      assert_eq!(error.at(), expected);

      let input = map(&[(&key, text("New"))]);
      bytes.clear();
      data::encode(&input, codec, &mut bytes).unwrap();
      let decoded = decode(&open, &types(), &bytes, codec, &DataLimits::default()).unwrap();
      assert_eq!(decoded, input);
      let error = encode(&open, &types(), &decoded, codec).unwrap_err();
      assert_eq!(error.problem(), &Problem::Value(ValueError::UnknownVariant("New".into())));
      assert_eq!(error.at().len(), expected.len(), "{codec:?}");
      assert_eq!(error.at(), expected);
    }
  }
}

#[test]
fn names_what_the_container_needs_in_both_directions() {
  let list = Type::List(Box::new(primitive(Primitive::U8)));
  let pair = Type::Tuple(vec![primitive(Primitive::U8)]);
  let by_name = Type::Map(Box::new(primitive(Primitive::U8)));
  assert_eq!(
    problem_of(&list, &Value::Null, Codec::Cbor),
    ("$".into(), Problem::Value(ValueError::Expected("an array")))
  );
  assert_eq!(
    problem_of(&pair, &Value::Null, Codec::Cbor),
    ("$".into(), Problem::Value(ValueError::Expected("an array")))
  );
  assert_eq!(
    problem_of(&by_name, &map(&[("a", text("x"))]), Codec::Json),
    ("$[\"a\"]".into(), Problem::Value(ValueError::Expected("u8")))
  );
  assert_eq!(
    decode_problem(&list, b"{}", Codec::Json),
    ("$".into(), Problem::Value(ValueError::Expected("an array")))
  );
  assert_eq!(
    decode_problem(&list, b"[1,\"x\"]", Codec::Json),
    ("$[1]".into(), Problem::Value(ValueError::Expected("u8")))
  );
  assert_eq!(
    decode_problem(&by_name, br#"{"a":"x"}"#, Codec::Json),
    ("$[\"a\"]".into(), Problem::Value(ValueError::Expected("u8")))
  );
  assert_eq!(
    decode_problem(&pair, b"[\"x\"]", Codec::Json),
    ("$[0]".into(), Problem::Value(ValueError::Expected("u8")))
  );
  assert_eq!(
    decode_problem(&reference("Message"), b"[]", Codec::Json),
    ("$".into(), Problem::Value(ValueError::Expected("a map")))
  );
  assert_eq!(
    decode_problem(&reference("Status"), &[0x01], Codec::Cbor),
    (
      "$".into(),
      Problem::Value(ValueError::Expected("a variant name or a one-entry map"))
    )
  );
  assert_eq!(
    decode_problem(&primitive(Primitive::Bool), &[0x01], Codec::Cbor),
    ("$".into(), Problem::Value(ValueError::Expected("bool")))
  );
  assert_eq!(
    decode_problem(&primitive(Primitive::Bytes), b"1", Codec::Json),
    ("$".into(), Problem::Value(ValueError::Expected("bytes")))
  );
}

#[test]
fn refuses_a_variant_map_whose_key_is_not_a_name() {
  let entry = Value::Map(vec![(Value::Unsigned(1), Value::Unsigned(1))]);
  for codec in [Codec::Cbor, Codec::Json] {
    assert_eq!(
      problem_of(&reference("Status"), &entry, codec),
      (
        "$".into(),
        Problem::Value(ValueError::Expected("a variant name or a one-entry map"))
      )
    );
  }
}

#[test]
fn refuses_a_deep_value_before_walking_it() {
  let deep = arrays(5000);
  for (ty, at) in [
    (primitive(Primitive::Any), "$"),
    (Type::List(Box::new(primitive(Primitive::Any))), "$[0]"),
  ] {
    let error = encode(&ty, &types(), &deep, Codec::Cbor).unwrap_err();
    assert_eq!((error.at(), error.problem()), (at, &Problem::TooDeep));
  }
}

#[test]
fn reports_the_first_problem_in_walk_order() {
  let any = primitive(Primitive::Any);
  let list = Type::List(Box::new(primitive(Primitive::Any)));
  let wrong = primitive(Primitive::U8);
  let pair = |first: &Type, second: &Type| Type::Tuple(vec![first.clone(), second.clone()]);
  let in_key = |depth: usize| Value::Map(vec![(arrays(depth), Value::Null)]);
  let after = |item: Value| Value::Array(vec![text("x"), item]);
  let before = |item: Value| Value::Array(vec![item, text("x")]);
  let wrong_item = ("$[0]".to_owned(), Problem::Value(ValueError::Expected("u8")));
  let too_deep = |at: &str| (at.to_owned(), Problem::TooDeep);
  let mut cases = Vec::new();
  for codec in [Codec::Cbor, Codec::Json] {
    let held = Value::Array(vec![arrays(15)]);
    cases.extend([
      (
        "a list after",
        codec,
        pair(&wrong, &list),
        after(held.clone()),
        wrong_item.clone(),
      ),
      ("a list before", codec, pair(&list, &wrong), before(held), too_deep("$[0][0]")),
      (
        "arrays after",
        codec,
        pair(&wrong, &any),
        after(arrays(16)),
        wrong_item.clone(),
      ),
      (
        "arrays before",
        codec,
        pair(&any, &wrong),
        before(arrays(16)),
        too_deep("$[0]"),
      ),
      ("maps after", codec, pair(&wrong, &any), after(maps(16)), wrong_item.clone()),
      ("maps before", codec, pair(&any, &wrong), before(maps(16)), too_deep("$[0]")),
    ]);
  }
  cases.extend([
    (
      "a key after",
      Codec::Cbor,
      pair(&wrong, &any),
      after(in_key(15)),
      wrong_item.clone(),
    ),
    (
      "a key before",
      Codec::Cbor,
      pair(&any, &wrong),
      before(in_key(15)),
      too_deep("$[0]"),
    ),
  ]);
  for (name, codec, ty, value, expected) in cases {
    assert_eq!(problem_of(&ty, &value, codec), expected, "{name}, {codec:?}");
  }
}

#[test]
fn reports_the_first_problem_in_walk_order_inside_an_any() {
  let any = primitive(Primitive::Any);
  let reserved = Value::Simple(25);
  for (value, expected) in [
    (
      Value::Array(vec![reserved.clone(), arrays(16)]),
      Problem::Encode(EncodeError::ReservedSimpleValue),
    ),
    (Value::Array(vec![arrays(16), reserved.clone()]), Problem::TooDeep),
    (
      Value::Array(vec![reserved.clone(), arrays(17)]),
      Problem::Encode(EncodeError::ReservedSimpleValue),
    ),
  ] {
    assert_eq!(problem_of(&any, &value, Codec::Cbor), ("$".into(), expected), "{value:?}");
  }
}

#[test]
fn reads_the_text_forms_only_in_json() {
  for (ty, input) in [
    (Primitive::Bytes, [0x62, b'A', b'A']),
    (Primitive::Timestamp, [0x62, b'2', b'5']),
    (Primitive::Uuid, [0x62, b'7', b'd']),
  ] {
    assert_eq!(
      decode_problem(&primitive(ty), &input, Codec::Cbor),
      ("$".into(), Problem::Value(ValueError::Expected(ty.name())))
    );
  }
}

#[test]
fn reads_fields_in_schema_order_and_keeps_required_fields() {
  let ty = reference("Message");
  let tags = Value::Array(vec![text("first")]);
  let expected = map(&[("id", Value::Unsigned(7)), ("tags", tags.clone())]);
  for codec in [Codec::Cbor, Codec::Json] {
    let read = |value| {
      let mut data = Vec::new();
      data::encode(&value, codec, &mut data).unwrap();
      decode(&ty, &types(), &data, codec, &DataLimits::default())
    };
    let mut fields = vec![("tags", tags.clone()), ("extra", Value::Null), ("id", Value::Unsigned(7))];
    assert_eq!(read(map(&fields)), Ok(expected.clone()));
    fields.insert(0, ("note", Value::Null));
    assert_eq!(read(map(&fields)), Ok(expected.clone()));
    fields.pop();
    assert_eq!(
      read(map(&fields)).unwrap_err().problem(),
      &Problem::Value(ValueError::MissingField("id".into()))
    );
    assert_eq!(
      read(map(&[("tags", Value::Array(vec![Value::Null])), ("id", Value::Unsigned(7))]))
        .unwrap_err()
        .at(),
      "$.tags[0]"
    );
  }
}

#[test]
fn leaves_out_an_optional_field_given_as_null() {
  let message = reference("Message");
  let without = map(&[("id", Value::Unsigned(1)), ("tags", Value::Array(vec![]))]);
  let with_null = map(&[
    ("id", Value::Unsigned(1)),
    ("tags", Value::Array(vec![])),
    ("note", Value::Null),
  ]);
  for codec in [Codec::Cbor, Codec::Json] {
    assert_eq!(
      encode(&message, &types(), &with_null, codec),
      encode(&message, &types(), &without, codec)
    );
  }
}

#[test]
fn refuses_a_key_that_appears_twice_before_typing_in_either_codec() {
  assert_eq!(
    decode_problem(&reference("Message"), br#"{"id":1,"id":2,"tags":[]}"#, Codec::Json),
    ("$".into(), Problem::Decode(DecodeError::DuplicateKey))
  );
  assert_eq!(
    decode_problem(
      &reference("Message"),
      &[0xa2, 0x62, b'i', b'd', 0x01, 0x62, b'i', b'd', 0x02],
      Codec::Cbor
    ),
    ("$".into(), Problem::Decode(DecodeError::DuplicateKey))
  );
  assert_eq!(
    decode_problem(
      &Type::Map(Box::new(primitive(Primitive::U8))),
      &[0xa2, 0x61, b'a', 0x01, 0x61, b'a', 0x02],
      Codec::Cbor
    ),
    ("$".into(), Problem::Decode(DecodeError::DuplicateKey))
  );
}

#[test]
fn names_where_a_value_has_no_json_form() {
  let holder = Type::Struct(Struct::new(vec![
    Field::new("payload", primitive(Primitive::Any)),
    Field::new("ratio", primitive(Primitive::F64)),
  ]));
  let value = |payload: Value, ratio: f64| map(&[("payload", payload), ("ratio", Value::Float(ratio))]);
  let tagged = Value::Array(vec![Value::Tag(2, Box::new(Value::Bytes(vec![1])))]);
  assert_eq!(
    problem_of(&holder, &value(tagged.clone(), 1.0), Codec::Json),
    ("$.payload".into(), Problem::Encode(EncodeError::NotJson))
  );
  assert_eq!(
    problem_of(&holder, &value(Value::Null, f64::INFINITY), Codec::Json),
    ("$.ratio".into(), Problem::Encode(EncodeError::NotJson))
  );
  assert!(encode(&holder, &types(), &value(tagged, f64::INFINITY), Codec::Cbor).is_ok());
}
