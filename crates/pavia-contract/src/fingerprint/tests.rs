use serde_json::{Value, json};

use super::{FingerprintError, canonical, fingerprint, jcs};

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
  let named_docs =
    |definition: Value| json!({"pavia": 1, "channels": [], "datagrams": [], "services": [], "types": {"docs": definition}});
  assert_eq!(
    canonical(&named_docs(json!({"alias": "string", "docs": "A name."}))).unwrap(),
    r#"{"channels":[],"datagrams":[],"pavia":1,"services":[],"types":{"docs":{"alias":"string"}}}"#
  );
  assert_ne!(
    fingerprint(&named_docs(json!({"alias": "string"}))),
    fingerprint(&named_docs(json!({"alias": "u32"})))
  );
}

#[test]
fn refuses_null_and_default_values() {
  let mut example = spec_example();
  example["services"][0]["server_methods"][1]["idempotent"] = json!(false);
  assert_eq!(
    fingerprint(&example),
    Err(FingerprintError::Default {
      at: "$.services[0].server_methods[1].idempotent".into()
    })
  );
  let mut example = spec_example();
  example["services"][0]["server_methods"][3]["params"] = json!([]);
  assert_eq!(
    fingerprint(&example),
    Err(FingerprintError::Default {
      at: "$.services[0].server_methods[3].params".into()
    })
  );
  for (key, value) in [("returns", json!("unit")), ("returns", Value::Null), ("docs", Value::Null)] {
    let mut example = spec_example();
    example["services"][0]["client_methods"][0][key] = value;
    assert!(fingerprint(&example).is_err(), "{key}");
  }
  let mut example = spec_example();
  example["channels"][0]["history"] = json!(false);
  assert!(matches!(fingerprint(&example), Err(FingerprintError::Default { .. })));
  let mut example = spec_example();
  example["types"]["Member"]["struct"]["fields"][0]["optional"] = json!(false);
  assert_eq!(
    fingerprint(&example),
    Err(FingerprintError::Default {
      at: "$.types.Member.struct.fields[0].optional".into()
    })
  );
  let mut example = spec_example();
  example["types"]["SendError"]["enum"]["open"] = json!(false);
  assert!(matches!(fingerprint(&example), Err(FingerprintError::Default { .. })));
  assert_eq!(
    fingerprint(&complete(json!({"services": [null]}))),
    Err(FingerprintError::Null {
      at: "$.services[0]".into()
    })
  );
  for root in [json!([]), Value::Null] {
    assert_eq!(fingerprint(&root), Err(FingerprintError::NotAnObject { at: "$".into() }));
  }
}

#[test]
fn checks_collection_locations_before_order_but_after_defaults() {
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
    let mut doc = spec_example();
    assert!(
      doc
        .pointer_mut(pointer)
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove(key)
        .is_some()
    );
    assert_eq!(canonical(&doc), Err(FingerprintError::Missing { at: at.into() }));
  }
  let mut doc = json!({"types": {}, "services": "bad"});
  assert!(canonical(&doc).unwrap_err().to_string().starts_with("$.channels "));
  doc["history"] = json!(false);
  assert!(matches!(canonical(&doc), Err(FingerprintError::Default { .. })));
  doc["history"] = Value::Null;
  assert!(matches!(canonical(&doc), Err(FingerprintError::Null { .. })));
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
  assert_eq!(
    fingerprint(&example),
    Err(FingerprintError::Unsorted {
      at: "$.services[0].server_methods".into(),
      key: "name"
    })
  );
  let mut swapped = spec_example();
  let params = swapped["services"][0]["server_methods"][1]["params"].as_array_mut().unwrap();
  params.swap(0, 1);
  assert_ne!(fingerprint(&swapped).unwrap(), fingerprint(&spec_example()).unwrap());
  let unsorted = [
    json!({"services": [{"name": "b"}, {"name": "a"}]}),
    json!({"services": [{"name": "a"}, {"name": "a"}]}),
    json!({"services": [{"name": "B"}, {"name": "a"}, {"name": "A"}]}),
    json!({"channels": [{"namespace": "room"}, {"namespace": "feed"}]}),
    json!({"datagrams": [{"topic": "pos"}, {"topic": "cursor"}]}),
    json!({"services": [{"name": "a", "client_methods": [{"name": "y"}, {"name": "x"}]}]}),
    json!({"services": [{"title": "a"}]}),
  ];
  for manifest in unsorted {
    assert!(
      matches!(
        fingerprint(&complete(manifest.clone())),
        Err(FingerprintError::Unsorted { .. })
      ),
      "{manifest}"
    );
  }
  assert!(fingerprint(&complete(json!({"services": [{"name": "B"}, {"name": "a"}]}))).is_ok());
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
  let object = |at: &str| FingerprintError::NotAnObject { at: at.into() };
  let array = |at: &str| FingerprintError::NotAnArray { at: at.into() };
  for (pointer, value, expected) in [
    ("/types", json!([]), object("$.types")),
    ("/types", json!("x"), object("$.types")),
    ("/services", json!({}), array("$.services")),
    ("/channels", json!({}), array("$.channels")),
    ("/datagrams", json!({}), array("$.datagrams")),
    ("/channels", json!("room"), array("$.channels")),
    ("/datagrams", json!(1), array("$.datagrams")),
    ("/services/0", json!("a"), object("$.services[0]")),
    ("/services/0/server_methods", json!({}), array("$.services[0].server_methods")),
    ("/services/0/client_methods", json!({}), array("$.services[0].client_methods")),
    (
      "/types/Member/struct/fields",
      json!({}),
      array("$.types.Member.struct.fields"),
    ),
    ("/types/Member/struct", json!([]), object("$.types.Member.struct")),
    (
      "/types/SendError/enum/variants",
      json!({}),
      array("$.types.SendError.enum.variants"),
    ),
    ("/types/SendError/enum", json!([]), object("$.types.SendError.enum")),
    (
      "/types/SendError/enum/variants/1/type/struct/fields",
      json!("x"),
      array("$.types.SendError.enum.variants[1].type.struct.fields"),
    ),
  ] {
    let mut doc = spec_example();
    *doc.pointer_mut(pointer).unwrap() = value;
    assert_eq!(canonical(&doc), Err(expected), "{pointer}");
  }
  let doc = complete(json!({"services": [{"name": "b"}, {"name": "a"}], "types": []}));
  assert_eq!(canonical(&doc), Err(object("$.types")));
}

#[test]
fn strips_docs_inside_every_top_level_member_but_the_type_names() {
  let manifest = json!({"pavia": 1, "extra": {"docs": "Gone.", "kept": 1}, "types": {"docs": {"alias": "string"}}});
  assert_eq!(
    canonical(&complete(manifest)).unwrap(),
    r#"{"channels":[],"datagrams":[],"extra":{"kept":1},"pavia":1,"services":[],"types":{"docs":{"alias":"string"}}}"#
  );
}
