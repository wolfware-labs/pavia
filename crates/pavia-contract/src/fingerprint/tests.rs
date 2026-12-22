use serde_json::{Value, json};

use super::{Deviation, DeviationKind, FingerprintError, canonical, deviation, fingerprint, jcs};
use crate::manifest::{Document, MAX_TYPE_DEPTH, Manifest, ReadError};

/// The fingerprint of the spec 12.2 example, computed outside this crate: the example's JSON without
/// `docs` and `name`, keys sorted, no whitespace, then SHA-256.
pub(crate) const SPEC_EXAMPLE: &str = "dedf47918edc5b0734cae064374cbb478f796a735cbd1ad7d2584f109a610097";

fn spec_example() -> Value {
  let spec = include_str!("../../../../spec/pavia-protocol.md");
  let section = &spec[spec.find("### 12.2 Manifest format").expect("section 12.2")..];
  let start = section.find("```json").expect("the example") + "```json".len();
  let block = &section[start..];
  serde_json::from_str(&block[..block.find("```").expect("the example's end")]).expect("the example parses")
}

pub(crate) fn hex(bytes: [u8; 32]) -> String {
  bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn fingerprints_the_example_of_spec_12_2() {
  assert_eq!(hex(fingerprint(&spec_example()).unwrap()), SPEC_EXAMPLE);
}

#[test]
fn writes_the_rfc_8785_example() {
  let input: Value = serde_json::from_str(
    r#"{"numbers": [333333333.33333329, 1E30, 4.50, 2e-3, 0.000000000000000000000000001],
        "string": "\u20ac$\u000F\u000aA'\u0042\u0022\u005c\\\"\/",
        "literals": [null, true, false]}"#,
  )
  .unwrap();
  assert_eq!(
    jcs(&input),
    r#"{"literals":[null,true,false],"numbers":[333333333.3333333,1e+30,4.5,0.002,1e-27],"string":"€$\u000f\nA'B\"\\\\\"/"}"#
  );
}

#[test]
fn sorts_members_by_utf16_code_units() {
  let input: Value = serde_json::from_str(
    r#"{"€": "Euro Sign", "\r": "Carriage Return", "דּ": "Hebrew Letter Dalet With Dagesh",
        "1": "One", "😀": "Emoji: Grinning Face", "\u0080": "Control", "ö": "Latin Small Letter O With Diaeresis"}"#,
  )
  .unwrap();
  assert_eq!(
    jcs(&input),
    concat!(
      "{\"\\r\":\"Carriage Return\",\"1\":\"One\",\"\u{80}\":\"Control\",",
      "\"\u{f6}\":\"Latin Small Letter O With Diaeresis\",\"\u{20ac}\":\"Euro Sign\",",
      "\"\u{1f600}\":\"Emoji: Grinning Face\",\"\u{fb33}\":\"Hebrew Letter Dalet With Dagesh\"}"
    )
  );
}

#[test]
fn writes_numbers_as_ecmascript_does() {
  for (number, text) in [
    (json!(0), "0"),
    (json!(-0.0), "0"),
    (json!(1), "1"),
    (json!(-1), "-1"),
    (json!(9_007_199_254_740_992_u64), "9007199254740992"),
    (json!(9_007_199_254_740_993_u64), "9007199254740992"),
    (json!(-9_007_199_254_740_993_i64), "-9007199254740992"),
    (json!(1e21), "1e+21"),
    (json!(1e20), "100000000000000000000"),
    (json!(0.000_001), "0.000001"),
    (json!(1e-7), "1e-7"),
    (json!(5e-324), "5e-324"),
    (json!(1.797_693_134_862_315_7e308), "1.7976931348623157e+308"),
  ] {
    assert_eq!(jcs(&number), text, "{number}");
  }
}

#[test]
fn leaves_out_docs_and_the_top_level_name() {
  let documented = json!({
    "pavia": 1,
    "channels": [], "datagrams": [],
    "name": "one-name",
    "docs": "The app.",
    "services": [{"name": "chat", "docs": "Chat.", "server_methods": [], "client_methods": []}],
    "types": {"Room": {"struct": {"fields": [{"name": "name", "type": "string", "docs": "The name."}]}}}
  });
  let plain = json!({
    "pavia": 1,
    "channels": [], "datagrams": [],
    "name": "another-name",
    "services": [{"name": "chat", "server_methods": [], "client_methods": []}],
    "types": {"Room": {"struct": {"fields": [{"name": "name", "type": "string"}]}}}
  });
  assert_eq!(canonical(&documented), canonical(&plain));
  assert_eq!(fingerprint(&documented), fingerprint(&plain));
  assert!(canonical(&plain).unwrap().contains(r#""name":"chat""#));
}

#[test]
fn keeps_a_type_named_docs_and_leaves_out_its_docs() {
  let named_docs = |definition: Value| json!({"name":"app","pavia": 1, "channels": [], "datagrams": [], "services": [], "types": {"docs": definition}});
  assert_eq!(
    canonical(&named_docs(json!({"alias": "string", "docs": "A name."}))).unwrap(),
    r#"{"channels":[],"datagrams":[],"pavia":1,"services":[],"types":{"docs":{"alias":"string"}}}"#
  );
  assert_ne!(
    fingerprint(&named_docs(json!({"alias": "string"}))),
    fingerprint(&named_docs(json!({"alias": "u32"})))
  );
}

fn refuses(doc: &Value, kind: DeviationKind, at: &str) {
  let difference = Deviation { kind, at: at.into() };
  assert_eq!(
    Document::read(&doc.to_string()).unwrap_err(),
    ReadError::NotCanonical(difference.clone())
  );
  let expected = FingerprintError::NotCanonical(difference);
  assert_eq!(canonical(doc).unwrap_err(), expected);
  assert_eq!(fingerprint(doc).unwrap_err(), expected);
}

#[test]
fn locates_explicit_defaults() {
  for (pointer, key, value, at) in [
    (
      "/services/0/server_methods/1",
      "idempotent",
      json!(false),
      "$.services[0].server_methods[1].idempotent",
    ),
    (
      "/services/0/server_methods/3",
      "params",
      json!([]),
      "$.services[0].server_methods[3].params",
    ),
    (
      "/services/0/client_methods/0",
      "returns",
      json!("unit"),
      "$.services[0].client_methods[0].returns",
    ),
    ("/channels/0", "history", json!(false), "$.channels[0].history"),
    (
      "/types/Member/struct/fields/0",
      "optional",
      json!(false),
      "$.types.Member.struct.fields[0].optional",
    ),
    ("/types/SendError/enum", "open", json!(false), "$.types.SendError.enum.open"),
  ] {
    let mut doc = spec_example();
    doc.pointer_mut(pointer).unwrap()[key] = value;
    refuses(&doc, DeviationKind::Default, at);
  }
}

#[test]
fn locates_omitted_collections() {
  for (pointer, key, at) in [
    ("", "services", "$.services"),
    ("", "channels", "$.channels"),
    ("", "datagrams", "$.datagrams"),
    ("", "types", "$.types"),
    ("/services/0", "server_methods", "$.services[0].server_methods"),
    ("/services/0", "client_methods", "$.services[0].client_methods"),
    ("/types/Member/struct", "fields", "$.types.Member.struct.fields"),
    ("/types/SendError/enum", "variants", "$.types.SendError.enum.variants"),
    (
      "/types/SendError/enum/variants/1/type/struct",
      "fields",
      "$.types.SendError.enum.variants[1].type.struct.fields",
    ),
  ] {
    let mut doc = if key == "types" { complete(json!({})) } else { spec_example() };
    assert!(
      doc
        .pointer_mut(pointer)
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove(key)
        .is_some()
    );
    refuses(&doc, DeviationKind::Missing, at);
  }
  refuses(&json!({"name":"app","pavia":1}), DeviationKind::Missing, "$.channels");
}

#[test]
fn schema_words_in_the_type_table_are_ordinary_type_names() {
  for name in [
    "struct",
    "enum",
    "fields",
    "variants",
    "services",
    "server_methods",
    "client_methods",
    "channels",
    "datagrams",
    "types",
    "optional",
  ] {
    let doc = complete(json!({"types": { (name): {"alias": "u8"} }}));
    let model = crate::manifest::Manifest::read(&doc.to_string()).unwrap();
    assert_eq!(fingerprint(&doc).unwrap(), model.fingerprint().unwrap());
  }
}

fn complete(mut doc: Value) -> Value {
  let root = doc.as_object_mut().unwrap();
  for (key, value) in [
    ("pavia", json!(1)),
    ("name", json!("app")),
    ("services", json!([])),
    ("channels", json!([])),
    ("datagrams", json!([])),
    ("types", json!({})),
  ] {
    root.entry(key).or_insert(value);
  }
  if let Some(services) = doc["services"].as_array_mut() {
    for service in services.iter_mut().filter_map(Value::as_object_mut) {
      service.entry("server_methods").or_insert(json!([]));
      service.entry("client_methods").or_insert(json!([]));
    }
  }
  doc
}

#[test]
fn refuses_named_entries_out_of_byte_order_and_keeps_params_in_theirs() {
  let mut example = spec_example();
  let methods = example["services"][0]["server_methods"].as_array_mut().unwrap();
  methods.swap(0, 1);
  refuses(&example, DeviationKind::Unsorted, "$.services[0].server_methods");
  let mut swapped = spec_example();
  let params = swapped["services"][0]["server_methods"][1]["params"].as_array_mut().unwrap();
  params.swap(0, 1);
  assert_ne!(fingerprint(&swapped).unwrap(), fingerprint(&spec_example()).unwrap());
  for (input, at) in [
    (json!({"services": [{"name": "b"}, {"name": "a"}]}), "$.services"),
    (
      json!({"services": [{"name": "B"}, {"name": "a"}, {"name": "A"}]}),
      "$.services",
    ),
    (
      json!({"channels": [{"namespace":"room","publication":"u8"},{"namespace":"feed","publication":"u8"}]}),
      "$.channels",
    ),
    (
      json!({"datagrams": [
        {"topic":"pos","payload":"u8","mode":"all","direction":"both"},
        {"topic":"cursor","payload":"u8","mode":"all","direction":"both"}
      ]}),
      "$.datagrams",
    ),
    (
      json!({"services": [{"name":"a","client_methods":[{"name":"y","kind":"notify"},{"name":"x","kind":"notify"}]}]}),
      "$.services[0].client_methods",
    ),
  ] {
    refuses(&complete(input), DeviationKind::Unsorted, at);
  }
  assert!(fingerprint(&complete(json!({"services": [{"name": "B"}, {"name": "a"}]}))).is_ok());
}

#[test]
fn reports_method_order_before_comparing_different_methods() {
  let mut doc = complete(json!({"services":[{"name":"chat","server_methods":[
    {"name":"y","kind":"call","shape":"unary","idempotent":true},
    {"name":"x","kind":"notify","params":[]}
  ]}]}));
  refuses(&doc, DeviationKind::Unsorted, "$.services[0].server_methods");
  doc["services"][0]["server_methods"].as_array_mut().unwrap().swap(0, 1);
  refuses(&doc, DeviationKind::Default, "$.services[0].server_methods[0].params");
}

#[test]
fn reports_service_order_before_comparing_different_services() {
  let mut doc = complete(json!({"services":[
    {"name":"b","client_methods":[{"name":"x","kind":"notify","params":[]}]},
    {"name":"a"}
  ]}));
  refuses(&doc, DeviationKind::Unsorted, "$.services");
  doc["services"].as_array_mut().unwrap().swap(0, 1);
  refuses(&doc, DeviationKind::Default, "$.services[1].client_methods[0].params");
}

#[test]
fn checks_the_whole_list_order_before_an_earlier_nested_default() {
  let mut doc = complete(json!({"services":[
    {"name":"a","server_methods":[{"name":"x","kind":"notify","params":[]}]},
    {"name":"c"},
    {"name":"b"}
  ]}));
  refuses(&doc, DeviationKind::Unsorted, "$.services");
  doc["services"].as_array_mut().unwrap().swap(1, 2);
  refuses(&doc, DeviationKind::Default, "$.services[0].server_methods[0].params");
  doc["channels"] = json!([{"namespace":"room","publication":"u8","history":false}]);
  doc["services"].as_array_mut().unwrap().swap(1, 2);
  refuses(&doc, DeviationKind::Default, "$.channels[0].history");
}

#[test]
fn classifies_other_differences_and_falls_back_to_the_root() {
  for (source, target, at) in [
    (json!({"b":0,"a":1}), json!({"b":1,"a":2}), "$.a"),
    (json!([1]), json!([2]), "$[0]"),
    (json!({"list":[]}), json!({"list":[1]}), "$.list"),
    (json!({"x":1}), json!({"x":1}), "$"),
    (json!([]), json!([]), "$"),
  ] {
    assert_eq!(
      deviation(&source, &target),
      Deviation {
        at: at.into(),
        kind: DeviationKind::Spelling
      }
    );
  }
}

#[test]
fn writes_control_characters_with_their_short_escapes() {
  assert_eq!(jcs(&json!("\u{8}\u{c}\t\n\r\u{1}")), r#""\b\f\t\n\r\u0001""#);
}

#[test]
fn fingerprints_empty_collections() {
  assert_eq!(
    canonical(&complete(json!({}))).unwrap(),
    r#"{"channels":[],"datagrams":[],"pavia":1,"services":[],"types":{}}"#
  );
}

#[test]
fn refuses_collections_of_the_wrong_kind() {
  for (pointer, value, at) in [
    ("/types", json!([]), "$.types"),
    ("/types", json!("x"), "$.types"),
    ("/services", json!({}), "$.services"),
    ("/channels", json!({}), "$.channels"),
    ("/datagrams", json!({}), "$.datagrams"),
    ("/channels", json!("room"), "$.channels"),
    ("/datagrams", json!(1), "$.datagrams"),
    ("/services/0", json!("a"), "$.services[0]"),
    ("/services/0/server_methods", json!({}), "$.services[0].server_methods"),
    ("/services/0/client_methods", json!({}), "$.services[0].client_methods"),
    ("/types/Member/struct/fields", json!({}), "$.types.Member.struct.fields"),
    ("/types/Member/struct", json!([]), "$.types.Member.struct"),
    ("/types/SendError/enum/variants", json!({}), "$.types.SendError.enum.variants"),
    ("/types/SendError/enum", json!([]), "$.types.SendError.enum"),
    (
      "/types/SendError/enum/variants/1/type/struct/fields",
      json!("x"),
      "$.types.SendError.enum.variants[1].type.struct.fields",
    ),
  ] {
    let mut doc = spec_example();
    *doc.pointer_mut(pointer).unwrap() = value;
    assert!(
      matches!(canonical(&doc), Err(FingerprintError::NotAManifest(ReadError::Form { at: found, .. })) if found == at),
      "{pointer}"
    );
  }
}

#[test]
fn reports_the_readers_error_before_comparing_trees() {
  for doc in [
    json!([]),
    Value::Null,
    json!({"pavia":1}),
    json!({"pavia":1,"name":"app","extra":true}),
    complete(json!({"services":[null]})),
    complete(json!({"services":[{"title":"a"}]})),
    complete(json!({"services":[{"name":"a"},{"name":"a"}]})),
    complete(json!({"services":[{"name":"b"},{"name":"a"}],"types":[]})),
    complete(json!({"docs":null})),
    complete(json!({"pavia":1.0})),
    complete(json!({"types":{"T":{"alias":{"ref":"Unknown"}}}})),
  ] {
    let expected = FingerprintError::NotAManifest(Manifest::read(&doc.to_string()).unwrap_err());
    assert_eq!(canonical(&doc).unwrap_err(), expected);
    assert_eq!(fingerprint(&doc).unwrap_err(), expected);
  }
}

#[test]
fn reports_the_kind_of_a_nested_version_without_rendering_it() {
  let mut array = json!(1);
  let mut object = json!(1);
  for _ in 0..=MAX_TYPE_DEPTH {
    array = Value::Array(vec![array]);
    object = Value::Object([("nested".to_owned(), object)].into_iter().collect());
  }
  for (version, kind) in [(array, "array"), (object, "object")] {
    let mut doc = complete(json!({}));
    doc["pavia"] = version;
    let expected = ReadError::Version { found: kind.into() };
    assert_eq!(Manifest::read(&doc.to_string()).unwrap_err(), expected);
    assert_eq!(fingerprint(&doc).unwrap_err(), FingerprintError::NotAManifest(expected));
  }
}

#[test]
fn strips_docs_inside_every_top_level_member_but_the_type_names() {
  let mut doc = spec_example();
  doc["types"]["docs"] = json!({"alias":{"list":"string"}});
  let plain = canonical(&doc).unwrap();
  assert!(plain.contains(r#""docs":{"alias":{"list":"string"}}"#));
  for pointer in [
    "",
    "/services/0",
    "/services/0/server_methods/0",
    "/services/0/server_methods/0/params/0",
    "/services/0/server_methods/0/params/0/type",
    "/channels/0",
    "/datagrams/0",
    "/types/docs",
    "/types/docs/alias",
    "/types/Member",
    "/types/Member/struct",
    "/types/Member/struct/fields/0",
    "/types/SendError/enum",
    "/types/SendError/enum/variants/1",
    "/types/SendError/enum/variants/1/type",
    "/types/SendError/enum/variants/1/type/struct",
  ] {
    doc.pointer_mut(pointer).unwrap()["docs"] = json!("documentation");
  }
  assert_eq!(canonical(&doc).unwrap(), plain);
}
