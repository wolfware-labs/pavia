use pavia_contract::fingerprint::fingerprint;
use pavia_contract::manifest::{Document, Manifest};
use proptest::prelude::*;
use serde_json::{Value, json};

fn annotated(name: &str, docs: &str) -> Value {
  json!({
    "pavia":1, "name":"app", "docs":docs,
    "services":[{"name":"chat","docs":docs,"server_methods":[
      {"name":"send","kind":"notify","docs":docs,"params":[
        {"name":"value","docs":docs,"type":{"ref":name,"docs":docs}}
      ]}
    ],"client_methods":[]}],
    "channels":[{"namespace":"room","publication":"string","docs":docs}],
    "datagrams":[{"topic":"cursor","mode":"all","direction":"both","payload":"bytes","docs":docs}],
    "types":{
      (name):{"alias":{"list":"u8","docs":docs},"docs":docs},
      "S":{"docs":docs,"struct":{"docs":docs,"fields":[{"name":"x","type":"u8","docs":docs}]}},
      "E":{"docs":docs,"enum":{"docs":docs,"variants":[{"name":"V","docs":docs}]}}
    }
  })
}

proptest! {
  #[test]
  fn accepts_metadata_on_every_form(
    name in prop::sample::select(vec!["struct","enum","fields","variants","services","server_methods","client_methods","channels","datagrams","types","optional"]),
    docs in ".{0,32}", flag in any::<bool>(), word in "[a-z]{1,12}"
  ) {
    let mut source = annotated(name, &docs);
    if flag {
      source["types"]["E"]["enum"]["open"] = json!(true);
    }
    source["types"]["S"]["struct"]["fields"][0]["name"] = json!(word);
    let doc = Document::read(&source.to_string()).unwrap();
    prop_assert_eq!(doc.fingerprint(),fingerprint(&source).unwrap());
    prop_assert_eq!(doc.fingerprint(),doc.manifest().fingerprint().unwrap());
    source["types"]["E"]["enum"]["variants"][0]["docs"] = json!(format!("{docs}!"));
    let edited = Document::read(&source.to_string()).unwrap();
    prop_assert_eq!(edited.fingerprint(),doc.fingerprint());
    prop_assert_ne!(edited,doc);
  }

  #[test]
  fn refuses_ambiguous_spellings(
    field in prop::sample::select(vec![
      ("","services"),("","channels"),("","datagrams"),("","types"),
      ("/services/0","server_methods"),("/services/0","client_methods"),
      ("/types/S/struct","fields"),("/types/E/enum","variants"),
      ("/types/S/struct/fields/0","optional")
    ]), docs in ".{0,16}"
  ) {
    let mut source = annotated("types", &docs);
    source["services"][0]["server_methods"][0]["params"][0]["type"] = json!("u8");
    let (parent, key) = field;
    let object = source.pointer_mut(parent).unwrap().as_object_mut().unwrap();
    if key=="optional" {
      object.insert(key.to_owned(),json!(false));
    } else {
      prop_assert!(object.remove(key).is_some());
    }
    let text=source.to_string();
    prop_assert!(Manifest::read(&text).is_ok());
    prop_assert!(Document::read(&text).is_err());
  }
}
