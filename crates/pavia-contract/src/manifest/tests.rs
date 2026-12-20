use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{
  Call, Channel, Datagram, Direction, Document, MAX_ERRORS, MAX_NAME_BYTES, Manifest, ManifestError, Method, Mode, Param,
  Service, Shape, escaped,
};
use crate::fingerprint::tests::{SPEC_EXAMPLE, hex};
use crate::schema::{Definition, Enum, Field, Primitive, Struct, Type, Types, Variant};

fn reference(name: &str) -> Type {
  Type::Ref(name.into())
}

fn string() -> Type {
  Primitive::String.into()
}

fn option(inner: Type) -> Type {
  Type::Option(Box::new(inner))
}

fn spec_types() -> Types {
  let field = |name: &str, ty: Type| Field::new(name, ty);
  BTreeMap::from([
    ("RoomId".into(), Definition::Alias(string())),
    ("MessageId".into(), Definition::Alias(Primitive::Uuid.into())),
    (
      "Message".into(),
      Definition::Struct(Struct::new(vec![
        field("id", reference("MessageId")),
        field("author", string()),
        field("text", string()),
        field("sent_at", Primitive::Timestamp.into()),
      ])),
    ),
    (
      "SendError".into(),
      Definition::Enum(Enum::new(vec![
        Variant::unit("RoomNotFound"),
        Variant::new(
          "TooLong",
          Type::Struct(Struct::new(vec![field("max", Primitive::U32.into())])),
        ),
      ])),
    ),
    (
      "Member".into(),
      Definition::Struct(Struct::new(vec![field("display_name", string())])),
    ),
    (
      "RoomOptions".into(),
      Definition::Struct(Struct::new(vec![field("lang", option(string())).optional()])),
    ),
    (
      "CursorPos".into(),
      Definition::Struct(Struct::new(vec![
        field("x", Primitive::F32.into()),
        field("y", Primitive::F32.into()),
      ])),
    ),
  ])
}

fn chat() -> Service {
  let room = || Param::new("room", reference("RoomId"));
  Service::new("chat")
    .server_method(Method::call(
      "upload",
      Call::client_stream(Primitive::Bytes.into(), Primitive::U64.into()),
    ))
    .server_method(
      Method::call("send", Call::unary(reference("MessageId")).error(reference("SendError")))
        .param(room())
        .param(Param::new("text", string())),
    )
    .server_method(Method::notify("typing").param(room()))
    .server_method(Method::call("history", Call::server_stream(reference("Message"))).param(room()))
    .client_method(Method::notify("systemNotice").param(Param::new("text", string())))
    .client_method(Method::call("confirm", Call::unary(Primitive::Bool.into())).param(Param::new("prompt", string())))
}

pub(super) fn spec_example() -> Manifest {
  Manifest::new("example-app")
    .service(chat())
    .channel(
      Channel::new("room", reference("Message"))
        .presence_info(reference("Member"))
        .subscribe(reference("RoomOptions"))
        .history(),
    )
    .datagram(Datagram::new("cursor", Direction::Both, Mode::Latest, reference("CursorPos")))
    .types(spec_types())
}

fn rendered(manifest: &Manifest) -> Value {
  serde_json::from_str(&manifest.render().unwrap()).unwrap()
}

fn errors(manifest: &Manifest) -> Vec<ManifestError> {
  manifest.render().unwrap_err()
}

#[test]
fn writes_the_example_of_spec_12_2() {
  let expected = json!({
    "pavia": 1,
    "name": "example-app",
    "services": [{
      "name": "chat",
      "server_methods": [
        {
          "name": "history", "kind": "call", "shape": "server_stream",
          "params": [{"name": "room", "type": {"ref": "RoomId"}}],
          "yields": {"ref": "Message"}
        },
        {
          "name": "send", "kind": "call", "shape": "unary",
          "params": [{"name": "room", "type": {"ref": "RoomId"}}, {"name": "text", "type": "string"}],
          "returns": {"ref": "MessageId"},
          "error": {"ref": "SendError"}
        },
        {"name": "typing", "kind": "notify", "params": [{"name": "room", "type": {"ref": "RoomId"}}]},
        {"name": "upload", "kind": "call", "shape": "client_stream", "accepts": "bytes", "returns": "u64"}
      ],
      "client_methods": [
        {
          "name": "confirm", "kind": "call", "shape": "unary",
          "params": [{"name": "prompt", "type": "string"}],
          "returns": "bool"
        },
        {"name": "systemNotice", "kind": "notify", "params": [{"name": "text", "type": "string"}]}
      ]
    }],
    "channels": [{
      "namespace": "room",
      "publication": {"ref": "Message"},
      "presence_info": {"ref": "Member"},
      "subscribe": {"ref": "RoomOptions"},
      "history": true
    }],
    "datagrams": [{"topic": "cursor", "direction": "both", "mode": "latest", "payload": {"ref": "CursorPos"}}],
    "types": {
      "RoomId": {"alias": "string"},
      "MessageId": {"alias": "uuid"},
      "Message": {"struct": {"fields": [
        {"name": "id", "type": {"ref": "MessageId"}},
        {"name": "author", "type": "string"},
        {"name": "text", "type": "string"},
        {"name": "sent_at", "type": "timestamp"}
      ]}},
      "SendError": {"enum": {"variants": [
        {"name": "RoomNotFound"},
        {"name": "TooLong", "type": {"struct": {"fields": [{"name": "max", "type": "u32"}]}}}
      ]}},
      "Member": {"struct": {"fields": [{"name": "display_name", "type": "string"}]}},
      "RoomOptions": {"struct": {"fields": [{"name": "lang", "type": {"option": "string"}, "optional": true}]}},
      "CursorPos": {"struct": {"fields": [{"name": "x", "type": "f32"}, {"name": "y", "type": "f32"}]}}
    }
  });
  assert_eq!(rendered(&spec_example()), expected);
}

#[test]
fn writes_the_same_bytes_whatever_the_declaration_order() {
  let reversed = Manifest::new("example-app")
    .datagram(Datagram::new("cursor", Direction::Both, Mode::Latest, reference("CursorPos")))
    .channel(
      Channel::new("room", reference("Message"))
        .history()
        .subscribe(reference("RoomOptions"))
        .presence_info(reference("Member")),
    )
    .service(Service::new("auth"))
    .service(chat())
    .types(spec_types());
  let forward = spec_example().service(Service::new("auth"));
  let text = forward.render().unwrap();
  assert_eq!(text, reversed.render().unwrap());
  assert_eq!(text, forward.render().unwrap());
  assert!(text.ends_with("}\n"));
  assert!(text.starts_with("{\n  \"channels\""));
}

#[test]
fn sorts_named_entries_by_name_in_byte_order() {
  let manifest = Manifest::new("app")
    .service(
      Service::new("b")
        .server_method(Method::notify("b"))
        .server_method(Method::notify("B")),
    )
    .service(Service::new("a"))
    .service(Service::new("Z"))
    .channel(Channel::new("room", string()))
    .channel(Channel::new("feed", string()))
    .datagram(Datagram::new("pos", Direction::ToServer, Mode::All, string()))
    .datagram(Datagram::new("cursor", Direction::ToClient, Mode::Latest, string()));
  let json = rendered(&manifest);
  let names = |list: &Value, key: &str| -> Vec<String> {
    list
      .as_array()
      .unwrap()
      .iter()
      .map(|entry| entry[key].as_str().unwrap().to_owned())
      .collect()
  };
  assert_eq!(names(&json["services"], "name"), ["Z", "a", "b"]);
  assert_eq!(names(&json["services"][2]["server_methods"], "name"), ["B", "b"]);
  assert_eq!(names(&json["channels"], "namespace"), ["feed", "room"]);
  assert_eq!(names(&json["datagrams"], "topic"), ["cursor", "pos"]);
  assert_eq!(json["datagrams"][0]["direction"], "to_client");
  assert_eq!(json["datagrams"][1]["direction"], "to_server");
  assert_eq!(json["datagrams"][1]["mode"], "all");
}

#[test]
fn keeps_params_in_declaration_order() {
  let method = |first: &str, second: &str| {
    Manifest::new("app").service(
      Service::new("chat").server_method(
        Method::call("send", Call::unary(Primitive::Unit.into()))
          .param(Param::new(first, string()))
          .param(Param::new(second, Primitive::U32.into())),
      ),
    )
  };
  let params = rendered(&method("text", "count"))["services"][0]["server_methods"][0]["params"].clone();
  assert_eq!(
    params,
    json!([{"name": "text", "type": "string"}, {"name": "count", "type": "u32"}])
  );
  let swapped = rendered(&method("count", "text"))["services"][0]["server_methods"][0]["params"].clone();
  assert_eq!(swapped[0]["name"], "count");
  assert_ne!(
    method("text", "count").render().unwrap(),
    method("count", "text").render().unwrap()
  );
}

#[test]
fn omits_absent_and_default_fields() {
  let manifest = Manifest::new("app").service(
    Service::new("chat")
      .server_method(Method::call("ping", Call::unary(Primitive::Unit.into())))
      .server_method(Method::call("drain", Call::client_stream(string(), Primitive::Unit.into())))
      .server_method(Method::notify("poke")),
  );
  let text = manifest.render().unwrap();
  for forbidden in [
    "null",
    "\"idempotent\"",
    "\"returns\"",
    "\"params\"",
    "\"docs\"",
    "\"history\"",
  ] {
    assert!(!text.contains(forbidden), "{forbidden} in {text}");
  }
  let json = rendered(&manifest);
  assert_eq!(
    json["services"][0]["server_methods"],
    json!([
      {"name": "drain", "kind": "call", "shape": "client_stream", "accepts": "string"},
      {"name": "ping", "kind": "call", "shape": "unary"},
      {"name": "poke", "kind": "notify"}
    ])
  );
  assert_eq!(json["channels"], json!([]));
  assert_eq!(json["datagrams"], json!([]));
  assert_eq!(json["types"], json!({}));
  assert_eq!(json["services"][0]["client_methods"], json!([]));
}

#[test]
fn writes_every_shape_with_its_types() {
  let manifest = Manifest::new("app").service(
    Service::new("s")
      .server_method(Method::call("unary", Call::unary(string()).idempotent()))
      .server_method(Method::call("server", Call::server_stream(string())))
      .server_method(Method::call("client", Call::client_stream(Primitive::U8.into(), string())))
      .server_method(Method::call(
        "bidi",
        Call::bidi(Primitive::U8.into(), string()).error(string()),
      )),
  );
  assert_eq!(
    rendered(&manifest)["services"][0]["server_methods"],
    json!([
      {"name": "bidi", "kind": "call", "shape": "bidi", "accepts": "u8", "yields": "string", "error": "string"},
      {"name": "client", "kind": "call", "shape": "client_stream", "accepts": "u8", "returns": "string"},
      {"name": "server", "kind": "call", "shape": "server_stream", "yields": "string"},
      {"name": "unary", "kind": "call", "shape": "unary", "returns": "string", "idempotent": true}
    ])
  );
  assert_eq!(Call::bidi(string(), string()).shape(), Shape::Bidi);
  let names = [
    (Shape::Unary, "unary"),
    (Shape::ServerStream, "server_stream"),
    (Shape::ClientStream, "client_stream"),
    (Shape::Bidi, "bidi"),
  ];
  assert_eq!(names.map(|(shape, _)| shape), Shape::ALL);
  for (shape, name) in names {
    assert_eq!(shape.name(), name);
  }
}

#[test]
fn names_every_direction_and_mode() {
  let directions = [
    (Direction::ToServer, "to_server"),
    (Direction::ToClient, "to_client"),
    (Direction::Both, "both"),
  ];
  assert_eq!(directions.map(|(direction, _)| direction), Direction::ALL);
  for (direction, name) in directions {
    assert_eq!(direction.name(), name);
  }
  let modes = [(Mode::Latest, "latest"), (Mode::All, "all")];
  assert_eq!(modes.map(|(mode, _)| mode), Mode::ALL);
  for (mode, name) in modes {
    assert_eq!(mode.name(), name);
  }
}

#[test]
fn writes_docs_where_they_are_given() {
  let manifest = Manifest::new("app")
    .docs("The app.")
    .service(
      Service::new("chat").docs("Chat.").server_method(
        Method::notify("typing")
          .docs("Typing.")
          .param(Param::new("room", string()).docs("The room.")),
      ),
    )
    .channel(Channel::new("room", string()).snapshot(Primitive::U32.into()).docs("Rooms."))
    .datagram(Datagram::new("cursor", Direction::Both, Mode::Latest, string()).docs("Cursors."));
  let json = rendered(&manifest);
  assert_eq!(json["docs"], "The app.");
  assert_eq!(json["services"][0]["docs"], "Chat.");
  assert_eq!(json["services"][0]["server_methods"][0]["docs"], "Typing.");
  assert_eq!(json["services"][0]["server_methods"][0]["params"][0]["docs"], "The room.");
  assert_eq!(
    json["channels"][0],
    json!({"namespace": "room", "docs": "Rooms.", "publication": "string", "snapshot": "u32"})
  );
  assert_eq!(json["datagrams"][0]["docs"], "Cursors.");
}

#[test]
fn refuses_names_outside_the_grammar() {
  let manifest = Manifest::new("not-checked")
    .service(
      Service::new("chat-room")
        .server_method(Method::notify("1bad"))
        .client_method(Method::notify("ok")),
    )
    .datagram(Datagram::new("cur sor", Direction::Both, Mode::All, string()))
    .types(BTreeMap::from([
      (
        "Bad-Type".into(),
        Definition::Struct(Struct::new(vec![Field::new("foo-bar", string())])),
      ),
      ("Choice".into(), Definition::Enum(Enum::new(vec![Variant::unit("not.ok")]))),
    ]));
  let names: Vec<(String, String)> = errors(&manifest)
    .into_iter()
    .map(|error| match error {
      ManifestError::InvalidName { what, name } => (what, name),
      other => panic!("{other}"),
    })
    .collect();
  assert_eq!(
    names,
    [
      ("service", "chat-room"),
      ("server method of service `chat-room`", "1bad"),
      ("datagram topic", "cur sor"),
      ("type", "Bad-Type"),
      ("field of type `Bad-Type`", "foo-bar"),
      ("variant of type `Choice`", "not.ok"),
    ]
    .map(|(what, name)| (what.to_owned(), name.to_owned()))
  );
}

#[test]
fn refuses_a_name_longer_than_255_bytes_wherever_it_names() {
  let long = "a".repeat(MAX_NAME_BYTES + 1);
  let manifest = |name: &str| {
    Manifest::new("app")
      .service(Service::new(name).server_method(Method::notify(name).param(Param::new(name, string()))))
      .datagram(Datagram::new(name, Direction::Both, Mode::All, string()))
      .types(BTreeMap::from([
        (
          name.to_owned(),
          Definition::Struct(Struct::new(vec![Field::new(name, string())])),
        ),
        (
          format!("E{}", &name[1..]),
          Definition::Enum(Enum::new(vec![Variant::unit(name)])),
        ),
      ]))
  };
  assert!(errors(&manifest(&long)).iter().all(|error| matches!(
    error,
    ManifestError::NameTooLong {
      size: 256,
      limit: 255,
      ..
    }
  )));
  assert_eq!(errors(&manifest(&long)).len(), 8);
  assert!(manifest(&long[1..]).render().is_ok());
}

#[test]
fn quotes_at_most_255_bytes_of_a_name_in_an_error() {
  let long = "a".repeat(100_000);
  let mut method = Method::notify("n");
  for _ in 0..50 {
    method = method.param(Param::new("-", reference("Missing")));
  }
  let manifest = Manifest::new("app").service(Service::new(&long).server_method(method));
  let found = errors(&manifest);
  assert!(found.len() > 50);
  for error in &found {
    assert!(error.to_string().len() < 1_000, "{error}");
  }
  assert!(found[0].to_string().contains(&format!("`{}…`", "a".repeat(255))));
}

#[test]
fn cuts_a_quoted_name_on_a_character_boundary() {
  let long = "é".repeat(200);
  let found = errors(&Manifest::new("app").service(Service::new(&long)));
  assert!(
    matches!(found.as_slice(), [ManifestError::NameTooLong { size: 400, .. }]),
    "{found:?}"
  );
  assert!(
    found[0].to_string().contains(&format!("`{}…`", "é".repeat(127))),
    "{}",
    found[0]
  );
}

#[test]
fn refuses_a_long_name_outside_the_grammar_for_its_length() {
  let long = "-".repeat(256);
  let found = errors(&Manifest::new("app").service(Service::new(&long)));
  assert!(
    matches!(found.as_slice(), [ManifestError::NameTooLong { size: 256, .. }]),
    "{found:?}"
  );
  assert!(found[0].to_string().len() < 400, "{}", found[0]);
}

#[test]
fn writes_control_characters_of_a_quoted_name_as_escapes() {
  let found = errors(&Manifest::new("app").service(Service::new("a\u{1b}[2J\nb")));
  assert!(matches!(found.as_slice(), [ManifestError::InvalidName { .. }]), "{found:?}");
  let text = found[0].to_string();
  assert!(!text.chars().any(char::is_control), "{text:?}");
  assert!(text.contains(r"`a\u{1b}[2J\nb`"), "{text}");
}

#[test]
fn writes_line_separators_and_direction_marks_of_a_quoted_name_as_escapes() {
  let name = "a\u{2028}b\u{2029}c\u{202e}d\u{2066}e\u{200f}f";
  let found = errors(&Manifest::new("app").service(Service::new(name)));
  let text = found[0].to_string();
  assert!(text.contains(r"`a\u{2028}b\u{2029}c\u{202e}d\u{2066}e\u{200f}f`"), "{text:?}");
}

#[test]
fn shown_debug_quotes_and_escapes_the_bounded_text() {
  assert_eq!(format!("{:?}", super::shown("plain")), r#""plain""#);
  assert_eq!(format!("{:?}", super::shown("a\"b\\c\n")), r#""a\"b\\c\n""#);
  let prefix = "a".repeat(254);
  assert_eq!(
    format!("{:?}", super::shown(&format!("{prefix}é"))),
    format!(r#""{prefix}…""#)
  );
  assert_eq!(format!("{:?}", super::shown("")), r#""""#);
}

#[test]
fn escaped_within_cuts_the_input_on_a_character_boundary() {
  let long = "é".repeat(600);
  let expected = format!("{}…", "é".repeat(512));
  assert_eq!(super::escaped_within(&long, 1024).to_string(), expected);
  assert_eq!(super::escaped_within(&long, 1025).to_string(), expected);
  assert_eq!(super::escaped_within("é", 0).to_string(), "…");
  assert_eq!(super::escaped_within("", 0).to_string(), "");
}

#[test]
fn escaped_within_escapes_after_cutting_and_keeps_text_at_the_limit() {
  assert_eq!(super::escaped_within("a\u{1b}é", 4).to_string(), r"a\u{1b}é");
  assert_eq!(super::escaped_within("a\u{1b}é", 2).to_string(), r"a\u{1b}…");
}

#[test]
fn escapes_text_of_any_length_without_cutting_it() {
  let long = "é".repeat(MAX_NAME_BYTES);
  assert_eq!(
    escaped(&format!("a\u{1b}\n\u{2029}\u{2067}{long}")).to_string(),
    format!(r"a\u{{1b}}\n\u{{2029}}\u{{2067}}{long}")
  );
}

#[test]
fn stops_collecting_errors_after_100() {
  let mut method = Method::notify("n");
  for index in 0..500 {
    method = method.param(Param::new(format!("-{index}"), string()));
  }
  let manifest = Manifest::new("app").service(Service::new("s").server_method(method));
  assert_eq!(errors(&manifest).len(), MAX_ERRORS);
}

#[test]
fn refuses_a_channel_namespace_with_a_colon() {
  let manifest = Manifest::new("app").channel(Channel::new("room:x", string()));
  assert_eq!(
    errors(&manifest),
    [ManifestError::InvalidNamespace {
      namespace: "room:x".into()
    }]
  );
  assert!(errors(&manifest)[0].to_string().contains("no `:`"));
}

#[test]
fn refuses_a_reference_to_no_named_type() {
  let manifest = Manifest::new("app")
    .service(
      Service::new("chat").server_method(
        Method::call("send", Call::unary(reference("Nope")).error(reference("Gone")))
          .param(Param::new("room", reference("RoomId"))),
      ),
    )
    .channel(Channel::new("room", reference("Lost")))
    .types(BTreeMap::from([(
      "Wrapper".into(),
      Definition::Alias(Type::List(Box::new(reference("Missing")))),
    )]));
  let errors = errors(&manifest);
  assert_eq!(
    errors,
    [
      ManifestError::UnknownType {
        name: "RoomId".into(),
        at: "param `room` of server method `chat/send`".into()
      },
      ManifestError::UnknownType {
        name: "Nope".into(),
        at: "`returns` of server method `chat/send`".into()
      },
      ManifestError::UnknownType {
        name: "Gone".into(),
        at: "`error` of server method `chat/send`".into()
      },
      ManifestError::UnknownType {
        name: "Lost".into(),
        at: "`publication` of channel namespace `room`".into()
      },
      ManifestError::UnknownType {
        name: "Missing".into(),
        at: "type `Wrapper`".into()
      },
    ]
  );
  assert_eq!(
    errors[0].to_string(),
    "param `room` of server method `chat/send` refers to `RoomId`, which is not in `types`"
  );
}

#[test]
fn refuses_an_option_of_unit_built_by_hand() {
  let unit = || option(Primitive::Unit.into());
  let manifest = Manifest::new("app")
    .service(Service::new("s").client_method(Method::notify("n").param(Param::new("p", Type::Tuple(vec![unit()])))))
    .datagram(Datagram::new("d", Direction::Both, Mode::All, Type::Map(Box::new(unit()))))
    .types(BTreeMap::from([(
      "Holder".into(),
      Definition::Enum(Enum::new(vec![Variant::new(
        "Some",
        Type::Struct(Struct::new(vec![Field::new("value", option(unit()))])),
      )])),
    )]));
  assert_eq!(
    errors(&manifest),
    [
      ManifestError::OptionOfUnit {
        at: "param `p` of client method `s/n`".into()
      },
      ManifestError::OptionOfUnit {
        at: "datagram topic `d`".into()
      },
      ManifestError::OptionOfUnit {
        at: "field `value` of variant `Some` of type `Holder`".into()
      },
    ]
  );
}

#[test]
fn refuses_two_entries_with_one_name() {
  let manifest = Manifest::new("app")
    .service(
      Service::new("chat")
        .server_method(Method::notify("send"))
        .server_method(Method::notify("send"))
        .server_method(Method::notify("send"))
        .client_method(Method::notify("send")),
    )
    .service(Service::new("chat"))
    .channel(Channel::new("room", string()))
    .channel(Channel::new("room", string()))
    .datagram(Datagram::new("cursor", Direction::Both, Mode::All, string()))
    .datagram(Datagram::new("cursor", Direction::Both, Mode::All, string()));
  let duplicates: Vec<String> = errors(&manifest)
    .into_iter()
    .map(|error| match error {
      ManifestError::Duplicate { what, name } => format!("{what}: {name}"),
      other => panic!("{other}"),
    })
    .collect();
  assert_eq!(
    duplicates,
    [
      "service: chat",
      "server method of service `chat`: send",
      "channel namespace: room",
      "datagram topic: cursor"
    ]
  );
}

#[test]
fn refuses_params_fields_and_variants_with_one_name_or_outside_the_grammar() {
  let manifest = Manifest::new("app")
    .service(
      Service::new("s").server_method(
        Method::notify("n")
          .param(Param::new("a", string()))
          .param(Param::new("a", string()))
          .param(Param::new("foo-bar", string())),
      ),
    )
    .types(BTreeMap::from([
      (
        "Pair".into(),
        Definition::Struct(Struct::new(vec![Field::new("x", string()), Field::new("x", string())])),
      ),
      (
        "Choice".into(),
        Definition::Enum(Enum::new(vec![
          Variant::unit("V"),
          Variant::unit("V"),
          Variant::new(
            "W",
            Type::Struct(Struct::new(vec![Field::new("y", string()), Field::new("y", string())])),
          ),
        ])),
      ),
    ]));
  let found: Vec<String> = errors(&manifest).iter().map(ToString::to_string).collect();
  assert_eq!(
    found,
    [
      "more than one param of server method `s/n` is named `a`",
      "param of server method `s/n` name `foo-bar` is not a contract name: names match [A-Za-z_][A-Za-z0-9_]* (spec 12.2)",
      "more than one variant of type `Choice` is named `V`",
      "more than one field of variant `W` of type `Choice` is named `y`",
      "more than one field of type `Pair` is named `x`",
    ]
  );
}

#[test]
fn refuses_an_open_enum_with_a_variant_named_unknown_and_takes_it_in_a_closed_one() {
  let variants = || vec![Variant::unit("Idle"), Variant::unit("Unknown")];
  let manifest =
    |definition: Enum| Manifest::new("app").types(BTreeMap::from([("Status".into(), Definition::Enum(definition))]));
  assert_eq!(
    errors(&manifest(Enum::new(variants()).open())),
    [ManifestError::UnknownInOpenEnum {
      at: "type `Status`".into()
    }]
  );
  assert!(manifest(Enum::new(variants())).render().is_ok());
  let declared = vec![Variant::unit("Idle"), Variant::unit("Busy")];
  assert!(manifest(Enum::new(declared).open()).render().is_ok());
}

#[test]
fn refuses_an_optional_field_whose_type_is_not_an_option() {
  let manifest = Manifest::new("app").types(BTreeMap::from([(
    "Options".into(),
    Definition::Struct(Struct::new(vec![
      Field::new("lang", string()).optional(),
      Field::new("tz", option(string())).optional(),
    ])),
  )]));
  assert_eq!(
    errors(&manifest),
    [ManifestError::OptionalNotOption {
      at: "field `lang` of type `Options`".into()
    }]
  );
}

#[test]
fn refuses_an_option_of_an_alias_of_unit_and_an_alias_cycle() {
  let manifest = Manifest::new("app").types(BTreeMap::from([
    ("Nothing".into(), Definition::Alias(Primitive::Unit.into())),
    ("Again".into(), Definition::Alias(reference("Nothing"))),
    ("Maybe".into(), Definition::Alias(option(reference("Again")))),
    ("Fine".into(), Definition::Alias(option(reference("Nested")))),
    ("Nested".into(), Definition::Alias(option(string()))),
    ("Left".into(), Definition::Alias(reference("Right"))),
    ("Right".into(), Definition::Alias(reference("Left"))),
  ]));
  assert_eq!(
    errors(&manifest),
    [
      ManifestError::OptionOfUnit {
        at: "type `Maybe`".into()
      },
      ManifestError::AliasCycle { name: "Left".into() },
      ManifestError::AliasCycle { name: "Right".into() },
    ]
  );
}

#[test]
fn fingerprints_only_a_valid_manifest_and_leaves_out_its_name_and_docs() {
  let example = spec_example().fingerprint().unwrap();
  assert_eq!(hex(example), SPEC_EXAMPLE);
  let renamed = Manifest::new("another-name").docs("Docs.");
  let plain = Manifest::new("app");
  assert_eq!(renamed.fingerprint(), plain.fingerprint());
  assert!(
    Manifest::new("app")
      .channel(Channel::new("room:x", string()))
      .fingerprint()
      .is_err()
  );
}

#[test]
fn gives_back_every_part_through_its_accessors() {
  let byte = || Type::from(Primitive::U8);
  let send = Method::call("send", Call::unary(byte()).error(Type::from(Primitive::String)).idempotent())
    .param(Param::new("room", Type::from(Primitive::String)).docs("The room."))
    .docs("Sends.");
  let upload = Method::call("upload", Call::client_stream(byte(), Type::from(Primitive::U64)));
  let watch = Method::call("watch", Call::bidi(byte(), Type::from(Primitive::Bool)));
  let feed = Method::call("feed", Call::server_stream(byte()));
  let service = Service::new("chat")
    .docs("Chat rooms.")
    .server_method(send)
    .server_method(upload)
    .server_method(watch)
    .client_method(Method::notify("ping").param(Param::new("at", byte())))
    .client_method(feed);
  let manifest = Manifest::new("app")
    .docs("The app.")
    .service(service)
    .types(spec_example().type_table().clone());
  assert_eq!(manifest.name(), "app");
  assert_eq!(manifest.documentation(), Some("The app."));
  assert_eq!(manifest.type_table(), spec_example().type_table());
  let [service] = manifest.services() else {
    panic!("one service")
  };
  assert_eq!((service.name(), service.documentation()), ("chat", Some("Chat rooms.")));
  let [send, upload, watch] = service.server_methods() else {
    panic!("three server methods")
  };
  assert_eq!((send.name(), send.documentation()), ("send", Some("Sends.")));
  let [room] = send.params() else { panic!("one param") };
  assert_eq!(
    (room.name(), room.ty(), room.documentation()),
    ("room", &Type::from(Primitive::String), Some("The room."))
  );
  let call = send.as_call().unwrap();
  assert_eq!((call.shape(), call.is_idempotent()), (Shape::Unary, true));
  assert_eq!((call.accepts(), call.yields(), call.returns()), (None, None, Some(&byte())));
  assert_eq!(call.error_type(), Some(&Type::from(Primitive::String)));
  let upload = upload.as_call().unwrap();
  assert_eq!(
    (upload.accepts(), upload.yields(), upload.returns(), upload.is_idempotent()),
    (Some(&byte()), None, Some(&Type::from(Primitive::U64)), false)
  );
  let watch = watch.as_call().unwrap();
  assert_eq!(
    (watch.accepts(), watch.yields(), watch.returns(), watch.error_type()),
    (Some(&byte()), Some(&Type::from(Primitive::Bool)), None, None)
  );
  let [ping, feed] = service.client_methods() else {
    panic!("two client methods")
  };
  assert!(ping.as_call().is_none());
  assert_eq!(ping.documentation(), None);
  let feed = feed.as_call().unwrap();
  assert_eq!((feed.accepts(), feed.yields(), feed.returns()), (None, Some(&byte()), None));
}

#[test]
fn tells_unit_types_through_chains_of_aliases() {
  let alias = |ty: Type| Definition::Alias(ty);
  let manifest = Manifest::new("app").types(BTreeMap::from([
    ("Nothing".into(), alias(Type::Primitive(Primitive::Unit))),
    ("Still".into(), alias(reference("Nothing"))),
    ("Count".into(), alias(Type::Primitive(Primitive::U8))),
    ("Loop".into(), alias(reference("Loop"))),
    ("Maybe".into(), alias(option(reference("Nothing")))),
  ]));
  let units = manifest.unit_types();
  for (ty, unit) in [
    (Type::Primitive(Primitive::Unit), true),
    (reference("Nothing"), true),
    (reference("Still"), true),
    (reference("Count"), false),
    (reference("Loop"), false),
    (reference("Maybe"), false),
    (reference("Missing"), false),
    (Type::Primitive(Primitive::U8), false),
    (option(Type::Primitive(Primitive::Unit)), false),
  ] {
    assert_eq!(units.is_unit(&ty), unit, "{ty:?}");
  }
}

#[test]
fn formats_unit_types_for_debugging() {
  let manifest = Manifest::new("app").types(BTreeMap::from([
    ("Nothing".into(), Definition::Alias(Type::Primitive(Primitive::Unit))),
    ("Still".into(), Definition::Alias(reference("Nothing"))),
  ]));
  let printed = format!("{:?}", manifest.unit_types());
  assert!(printed.starts_with("UnitTypes"), "{printed}");
  assert!(printed.contains("\"Still\""), "{printed}");
}

#[test]
fn diff_checks_both_fingerprint_invariants() {
  let old = Document::read(&Manifest::new("app").render().unwrap()).unwrap();
  let mut new = old.clone();
  new.fingerprint[0] ^= 1;
  let report = old.diff(&new).unwrap();
  assert!(report.is_breaking());
  assert_eq!(report.changes().len(), 1);
  assert_eq!(report.changes()[0].rule(), super::Rule::Unlisted);
  assert!(report.changes()[0].path().is_empty());

  let mut other = Document::read(&Manifest::new("app").service(Service::new("chat")).render().unwrap()).unwrap();
  other.fingerprint = old.fingerprint;
  assert!(old.diff(&other).is_err());
}

#[test]
fn pins_the_compatibility_rules_and_verdicts() {
  use super::Rule;

  for (rule, id, breaking) in [
    (Rule::EntryAdded, "entry_added", false),
    (Rule::TypeAdded, "type_added", false),
    (Rule::OptionalFieldAdded, "optional_field_added", false),
    (Rule::OpenEnumVariantAdded, "open_enum_variant_added", false),
    (Rule::DocsOrNameEdited, "docs_or_name_edited", false),
    (Rule::EnumOpened, "enum_opened", false),
    (Rule::IdempotentEnabled, "idempotent_enabled", false),
    (Rule::HistoryEnabled, "history_enabled", false),
    (Rule::RequiredFieldAdded, "required_field_added", true),
    (Rule::Removed, "removed", true),
    (Rule::ClosedEnumVariantAdded, "closed_enum_variant_added", true),
    (Rule::TypeShapeOrKindChanged, "type_shape_or_kind_changed", true),
    (Rule::ParameterAdded, "parameter_added", true),
    (Rule::EnumClosed, "enum_closed", true),
    (Rule::IdempotentDisabled, "idempotent_disabled", true),
    (
      Rule::DatagramModeOrDirectionChanged,
      "datagram_mode_or_direction_changed",
      true,
    ),
    (Rule::DataSectionAdded, "data_section_added", true),
    (Rule::Unlisted, "unlisted", true),
  ] {
    assert_eq!(rule.id(), id);
    assert_eq!(rule.is_breaking(), breaking, "{id}");
  }
}
