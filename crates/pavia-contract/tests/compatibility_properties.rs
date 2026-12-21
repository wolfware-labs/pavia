use std::collections::BTreeSet;

use pavia_contract::fingerprint::{Deviation, DeviationKind, fingerprint};
use pavia_contract::manifest::{
  Call, Channel, Datagram, Direction, Document, Manifest, Method, Mode, Param, ReadError, Rule, Service,
};
use pavia_contract::schema::{Definition, Enum, Field, Primitive, Struct, Type, Types, Variant};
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
      ("", "services", "$.services"),
      ("", "channels", "$.channels"),
      ("", "datagrams", "$.datagrams"),
      ("", "types", "$.types"),
      ("/services/0", "server_methods", "$.services[0].server_methods"),
      ("/services/0", "client_methods", "$.services[0].client_methods"),
      ("/types/S/struct", "fields", "$.types.S.struct.fields"),
      ("/types/E/enum", "variants", "$.types.E.enum.variants"),
      ("/types/S/struct/fields/0", "optional", "$.types.S.struct.fields[0].optional")
    ]), docs in ".{0,16}"
  ) {
    let mut source = annotated("types", &docs);
    source["services"][0]["server_methods"][0]["params"][0]["type"] = json!("u8");
    let (parent, key, at) = field;
    let object = source.pointer_mut(parent).unwrap().as_object_mut().unwrap();
    let kind = if key == "optional" {
      object.insert(key.to_owned(), json!(false));
      DeviationKind::Default
    } else {
      prop_assert!(object.remove(key).is_some());
      DeviationKind::Missing
    };
    let text = source.to_string();
    prop_assert!(Manifest::read(&text).is_ok());
    prop_assert_eq!(Document::read(&text), Err(ReadError::NotCanonical(Deviation { kind, at: at.into() })));
  }
}

fn document(model: &Manifest) -> Document {
  Document::read(&model.render().unwrap()).unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edit {
  Idempotence,
  History,
  Aliases,
  ResultType,
  DefinitionKind,
  ParamKind,
  ExtraService,
  OptionalField,
  RequiredField,
  ReorderFields,
  Openness,
  ExtraVariant,
  ExtraParam,
  Mode,
  Direction,
  Snapshot,
}

const EDITS: &[Edit] = &[
  Edit::Idempotence,
  Edit::History,
  Edit::Aliases,
  Edit::ResultType,
  Edit::DefinitionKind,
  Edit::ParamKind,
  Edit::ExtraService,
  Edit::OptionalField,
  Edit::RequiredField,
  Edit::ReorderFields,
  Edit::Openness,
  Edit::ExtraVariant,
  Edit::ExtraParam,
  Edit::Mode,
  Edit::Direction,
  Edit::Snapshot,
];

struct Start {
  idempotent: bool,
  history: bool,
  aliases: bool,
  open: bool,
}

impl Start {
  fn build(&self, method: &str, names: &BTreeSet<String>, edits: &[Edit]) -> Document {
    let mut fields = vec![Field::new("a", Primitive::U8.into()), Field::new("b", Primitive::U8.into())];
    if edits.contains(&Edit::ReorderFields) {
      fields.swap(0, 1);
    }
    if edits.contains(&Edit::OptionalField) {
      fields.push(Field::new("o", Type::Option(Box::new(Primitive::String.into()))).optional());
    }
    if edits.contains(&Edit::RequiredField) {
      fields.push(Field::new("r", Primitive::U8.into()));
    }
    let mut variants = vec![Variant::unit("one")];
    if edits.contains(&Edit::ExtraVariant) {
      variants.push(Variant::unit("two"));
    }
    let mut enumeration = Enum::new(variants);
    if self.open != edits.contains(&Edit::Openness) {
      enumeration = enumeration.open();
    }
    let definition = if edits.contains(&Edit::DefinitionKind) {
      Definition::Struct(Struct::new(Vec::new()))
    } else {
      Definition::Alias(Primitive::U8.into())
    };
    let mut types = Types::from([
      ("T".to_owned(), definition),
      ("S".to_owned(), Definition::Struct(Struct::new(fields))),
      ("E".to_owned(), Definition::Enum(enumeration)),
    ]);
    if self.aliases != edits.contains(&Edit::Aliases) {
      types.extend(
        names
          .iter()
          .map(|name| (name.clone(), Definition::Alias(Primitive::Bool.into()))),
      );
    }
    let ty = if edits.contains(&Edit::ResultType) {
      Primitive::U16
    } else {
      Primitive::U8
    };
    let mut call = Call::unary(ty.into());
    if self.idempotent != edits.contains(&Edit::Idempotence) {
      call = call.idempotent();
    }
    let first = if edits.contains(&Edit::ParamKind) {
      Type::List(Box::new(Primitive::String.into()))
    } else {
      Primitive::String.into()
    };
    let mut method = Method::call(method, call).param(Param::new("first", first));
    if edits.contains(&Edit::ExtraParam) {
      method = method.param(Param::new("second", Primitive::Bool.into()));
    }
    let mut channel = Channel::new("room", Primitive::String.into());
    if self.history != edits.contains(&Edit::History) {
      channel = channel.history();
    }
    if edits.contains(&Edit::Snapshot) {
      channel = channel.snapshot(Primitive::String.into());
    }
    let mode = if edits.contains(&Edit::Mode) {
      Mode::Latest
    } else {
      Mode::All
    };
    let direction = if edits.contains(&Edit::Direction) {
      Direction::ToServer
    } else {
      Direction::Both
    };
    let mut model = Manifest::new("app")
      .types(types)
      .channel(channel)
      .datagram(Datagram::new("cursor", direction, mode, Primitive::U8.into()))
      .service(Service::new("chat").server_method(method));
    if edits.contains(&Edit::ExtraService) {
      model = model.service(Service::new("extra"));
    }
    document(&model)
  }

  fn expected(&self, edits: &[Edit], aliases: usize) -> Vec<(Rule, bool)> {
    let mut expected = Vec::new();
    for edit in edits {
      let verdict = match edit {
        Edit::Idempotence if self.idempotent => (Rule::IdempotentDisabled, true),
        Edit::Idempotence => (Rule::IdempotentEnabled, false),
        Edit::History if self.history => (Rule::Unlisted, true),
        Edit::History => (Rule::HistoryEnabled, false),
        Edit::Aliases => {
          let verdict = if self.aliases {
            (Rule::Removed, true)
          } else {
            (Rule::TypeAdded, false)
          };
          expected.extend(std::iter::repeat_n(verdict, aliases));
          continue;
        }
        Edit::ResultType | Edit::DefinitionKind | Edit::ParamKind => (Rule::TypeShapeOrKindChanged, true),
        Edit::ExtraService => (Rule::EntryAdded, false),
        Edit::OptionalField => (Rule::OptionalFieldAdded, false),
        Edit::RequiredField => (Rule::RequiredFieldAdded, true),
        Edit::ReorderFields => (Rule::Unlisted, true),
        Edit::Openness if self.open => (Rule::EnumClosed, true),
        Edit::Openness => (Rule::EnumOpened, false),
        Edit::ExtraVariant if self.open => (Rule::OpenEnumVariantAdded, false),
        Edit::ExtraVariant => (Rule::ClosedEnumVariantAdded, true),
        Edit::ExtraParam => (Rule::ParameterAdded, true),
        Edit::Mode | Edit::Direction => (Rule::DatagramModeOrDirectionChanged, true),
        Edit::Snapshot => (Rule::DataSectionAdded, true),
      };
      expected.push(verdict);
    }
    expected.sort_unstable();
    expected
  }

  fn check(&self, method: &str, names: &BTreeSet<String>, edits: &[Edit]) -> BTreeSet<Rule> {
    let old = self.build(method, names, &[]);
    let new = self.build(method, names, edits);
    let expected = self.expected(edits, names.len());
    let report = old.diff(&new).unwrap();
    let mut actual: Vec<_> = report
      .changes()
      .iter()
      .map(|change| (change.rule(), change.is_breaking()))
      .collect();
    actual.sort_unstable();
    assert_eq!(report.is_breaking(), expected.iter().any(|(_, breaking)| *breaking));
    assert_eq!(actual, expected, "{edits:?}");
    assert_ne!(old.fingerprint(), new.fingerprint());
    assert!(report.is_breaking() || new.diff(&old).unwrap().is_breaking());
    actual.into_iter().map(|(rule, _)| rule).collect()
  }
}

#[test]
fn catalog_covers_every_normative_rule() {
  let names = BTreeSet::from(["Alias".to_owned()]);
  let mut seen = BTreeSet::new();
  for enabled in [false, true] {
    let start = Start {
      idempotent: enabled,
      history: enabled,
      aliases: enabled,
      open: enabled,
    };
    seen.extend(start.check("send", &names, EDITS));
    for edit in EDITS {
      seen.extend(start.check("send", &names, &[*edit]));
    }
  }
  assert_eq!(
    seen,
    BTreeSet::from([
      Rule::EntryAdded,
      Rule::TypeAdded,
      Rule::OptionalFieldAdded,
      Rule::OpenEnumVariantAdded,
      Rule::EnumOpened,
      Rule::IdempotentEnabled,
      Rule::HistoryEnabled,
      Rule::RequiredFieldAdded,
      Rule::Removed,
      Rule::ClosedEnumVariantAdded,
      Rule::TypeShapeOrKindChanged,
      Rule::ParameterAdded,
      Rule::EnumClosed,
      Rule::IdempotentDisabled,
      Rule::DatagramModeOrDirectionChanged,
      Rule::DataSectionAdded,
      Rule::Unlisted,
    ])
  );
}

proptest! {
  #[test]
  fn independent_edits_combine_their_verdicts(
    method in "[a-z]{1,12}", names in prop::collection::btree_set("T[A-Z][a-z]{0,5}", 1..8),
    idempotent in any::<bool>(), history in any::<bool>(), aliases in any::<bool>(), open in any::<bool>(),
    edits in prop::sample::subsequence(EDITS, 1..=EDITS.len()),
  ) {
    Start { idempotent, history, aliases, open }.check(&method, &names, &edits);
  }
}
