use pavia_contract::fingerprint::fingerprint;
use pavia_contract::manifest::{Call, Channel, Document, Manifest, Method, Service};
use pavia_contract::schema::{Definition, Primitive, Types};
use proptest::prelude::*;
use serde_json::{Value, json};

fn annotated(name: &str, docs: &str) -> Value {
  json!({
    "pavia":1, "name":"app", "docs":docs,
    "services":[{"name":"chat", "docs":docs,"server_methods":[
      {"name":"send", "kind":"notify", "docs":docs,"params":[
        {"name":"value", "docs":docs,"type":{"ref":name,"docs":docs}}
      ]}
    ],"client_methods":[]}],
    "channels":[{"namespace":"room", "publication":"string", "docs":docs}],
    "datagrams":[{"topic":"cursor", "mode":"all", "direction":"both", "payload":"bytes", "docs":docs}],
    "types":{
      (name):{"alias":{"list":"u8", "docs":docs},"docs":docs},
      "S":{"docs":docs,"struct":{"docs":docs,"fields":[{"name":"x", "type":"u8", "docs":docs}]}},
      "E":{"docs":docs,"enum":{"docs":docs,"variants":[{"name":"V", "docs":docs}]}}
    }
  })
}

proptest! {
  #[test]
  fn accepts_metadata_on_every_form(
    name in prop::sample::select(vec!["struct", "enum", "fields", "variants", "services",
      "server_methods", "client_methods", "channels", "datagrams", "types", "optional"]),
    docs in ".{0,32}", flag in any::<bool>(), word in "[a-z]{1,12}"
  ) {
    let mut source = annotated(name, &docs);
    if flag {
      source["types"]["E"]["enum"]["open"] = json!(true);
    }
    source["types"]["S"]["struct"]["fields"][0]["name"] = json!(word);
    let doc = Document::read(&source.to_string()).unwrap();
    prop_assert_eq!(doc.fingerprint(), fingerprint(&source).unwrap());
    prop_assert_eq!(doc.fingerprint(), doc.manifest().fingerprint().unwrap());
    source["types"]["E"]["enum"]["variants"][0]["docs"] = json!(format!("{docs}!"));
    let edited = Document::read(&source.to_string()).unwrap();
    prop_assert_eq!(edited.fingerprint(), doc.fingerprint());
    let report = doc.diff(&edited).unwrap();
    prop_assert_eq!(report.changes().len(), 1);
    prop_assert_eq!(report.changes()[0].rule().id(), "docs_or_name_edited");
    prop_assert!(!report.is_breaking());
  }

  #[test]
  fn refuses_ambiguous_spellings(
    field in prop::sample::select(vec![
      ("", "services"), ("", "channels"), ("", "datagrams"), ("", "types"),
      ("/services/0", "server_methods"), ("/services/0", "client_methods"),
      ("/types/S/struct", "fields"), ("/types/E/enum", "variants"),
      ("/types/S/struct/fields/0", "optional")
    ]), docs in ".{0,16}"
  ) {
    let mut source = annotated("types", &docs);
    source["services"][0]["server_methods"][0]["params"][0]["type"] = json!("u8");
    let (parent, key) = field;
    let object = source.pointer_mut(parent).unwrap().as_object_mut().unwrap();
    if key == "optional" {
      object.insert(key.to_owned(), json!(false));
    } else {
      prop_assert!(object.remove(key).is_some());
    }
    let text = source.to_string();
    prop_assert!(Manifest::read(&text).is_ok());
    prop_assert!(Document::read(&text).is_err());
  }
}

fn document(model: &Manifest) -> Document {
  Document::read(&model.render().unwrap()).unwrap()
}

proptest! {
  #[test]
  fn independent_edits_combine_their_verdicts(
    method in "[a-z]{1,12}", names in prop::collection::btree_set("[A-Z][a-z]{0,5}", 1..8),
    enable in any::<bool>(), disable_history in any::<bool>(), add_types in any::<bool>(),
    edit_result in any::<bool>(), extra_service in any::<bool>(),
  ) {
    let build = |after: bool| {
      let ty = if after && edit_result { Primitive::U16 } else { Primitive::U8 };
      let call = Call::unary(ty.into());
      let call = if enable == after { call.idempotent() } else { call };
      let channel = Channel::new("room", Primitive::String.into());
      let channel = if disable_history != after { channel.history() } else { channel };
      let types: Types = names.iter().filter(|_| after == add_types)
        .map(|name| (name.clone(), Definition::Alias(Primitive::Bool.into()))).collect();
      let mut model = Manifest::new("app").types(types).channel(channel)
        .service(Service::new("chat").server_method(Method::call(&method, call)));
      if after && extra_service {
        model = model.service(Service::new("extra"));
      }
      document(&model)
    };
    let old = build(false);
    let new = build(true);
    let mut expected = vec![
      if enable { ("idempotent_enabled", false) } else { ("idempotent_disabled", true) },
      if disable_history { ("unlisted", true) } else { ("history_enabled", false) },
    ];
    if extra_service { expected.push(("entry_added", false)); }
    if edit_result { expected.push(("type_shape_or_kind_changed", true)); }
    for _ in &names {
      expected.push(if add_types { ("type_added", false) } else { ("removed", true) });
    }
    expected.sort_unstable();
    let report = old.diff(&new).unwrap();
    let mut actual: Vec<_> = report.changes().iter().map(|change| (change.rule().id(), change.is_breaking())).collect();
    actual.sort_unstable();
    prop_assert_eq!(report.is_breaking(), expected.iter().any(|(_, breaking)| *breaking));
    prop_assert_eq!(actual, expected);
    prop_assert_ne!(old.fingerprint(), new.fingerprint());
    prop_assert!(report.is_breaking() || new.diff(&old).unwrap().is_breaking());
  }
}
