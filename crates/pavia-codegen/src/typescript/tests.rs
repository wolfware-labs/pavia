use std::collections::BTreeMap;

use pavia_contract::manifest::{Call, Manifest, Method, Param, Service};
use pavia_contract::schema::{Definition, Enum, Field, Primitive, Struct, Type, Variant};

use super::{Naming, generate, generate_with};
use crate::GenerateError;

fn prim(primitive: Primitive) -> Type {
  Type::from(primitive)
}

fn reference(name: &str) -> Type {
  Type::Ref(name.into())
}

fn with_types(types: Vec<(&str, Definition)>) -> Manifest {
  Manifest::new("app").types(
    types
      .into_iter()
      .map(|(name, definition)| (name.to_owned(), definition))
      .collect(),
  )
}

fn code(manifest: &Manifest) -> String {
  generate(manifest).unwrap_or_else(|error| panic!("{error}"))
}

fn assert_imports(code: &str, expected: &str) {
  let imports = code.lines().skip(1).take_while(|line| !line.is_empty()).collect::<Vec<_>>();
  assert_eq!(imports.join("\n"), expected);
  assert_eq!(code.matches("import {").count(), expected.matches("import {").count());
}

fn has(code: &str, line: &str) {
  assert!(
    code.lines().any(|candidate| candidate == line),
    "no line `{line}` in:\n{code}"
  );
}

#[test]
fn maps_every_primitive() {
  let expected = [
    (Primitive::Unit, "null"),
    (Primitive::Bool, "boolean"),
    (Primitive::I8, "number"),
    (Primitive::I16, "number"),
    (Primitive::I32, "number"),
    (Primitive::I64, "bigint"),
    (Primitive::U8, "number"),
    (Primitive::U16, "number"),
    (Primitive::U32, "number"),
    (Primitive::U64, "bigint"),
    (Primitive::F32, "number"),
    (Primitive::F64, "number"),
    (Primitive::String, "string"),
    (Primitive::Bytes, "Uint8Array"),
    (Primitive::Timestamp, "Date"),
    (Primitive::Uuid, "string"),
    (Primitive::Any, "CborItem"),
  ];
  assert_eq!(expected.len(), Primitive::ALL.len());
  for (primitive, ts) in expected {
    let code = code(&with_types(vec![("T", Definition::Alias(prim(primitive)))]));
    has(&code, &format!("export type T = {ts};"));
  }
}

#[test]
fn maps_every_composite_type() {
  let cases = [
    (Type::Option(Box::new(prim(Primitive::U8))), "number | null"),
    (Type::List(Box::new(prim(Primitive::String))), "string[]"),
    (Type::Map(Box::new(prim(Primitive::U64))), "Map<string, bigint>"),
    (
      Type::Tuple(vec![prim(Primitive::Bool), prim(Primitive::Bytes)]),
      "[boolean, Uint8Array]",
    ),
    (Type::Tuple(Vec::new()), "[]"),
    (
      Type::List(Box::new(Type::Option(Box::new(prim(Primitive::U8))))),
      "(number | null)[]",
    ),
    (
      Type::Struct(Struct::new(vec![
        Field::new("x", prim(Primitive::F32)),
        Field::new("label", Type::Option(Box::new(prim(Primitive::String)))).optional(),
      ])),
      "{ x: number; label?: string | null }",
    ),
    (Type::Struct(Struct::new(Vec::new())), "Record<string, never>"),
    (reference("Other"), "Other"),
  ];
  for (ty, ts) in cases {
    let code = code(&with_types(vec![
      ("T", Definition::Alias(ty)),
      ("Other", Definition::Alias(prim(Primitive::U8))),
    ]));
    has(&code, &format!("export type T = {ts};"));
  }
}

#[test]
fn writes_a_struct_without_fields_as_an_object_without_keys() {
  let code = code(&with_types(vec![("Empty", Definition::Struct(Struct::new(Vec::new())))]));
  has(&code, "export type Empty = Record<string, never>;");
}

#[test]
fn writes_a_named_struct_as_an_interface_with_optional_fields() {
  let code = code(&with_types(vec![(
    "Message",
    Definition::Struct(Struct::new(vec![
      Field::new("text", prim(Primitive::String)),
      Field::new("sent_at", prim(Primitive::Timestamp)),
      Field::new("lang", Type::Option(Box::new(prim(Primitive::String)))).optional(),
    ])),
  )]));
  let start = code.find("export interface Message {").expect("the interface");
  let body: Vec<&str> = code[start..].lines().take(5).collect();
  assert_eq!(
    body,
    [
      "export interface Message {",
      "  text: string;",
      "  sent_at: Date;",
      "  lang?: string | null;",
      "}"
    ]
  );
}

#[test]
fn writes_an_enum_as_a_tagged_union() {
  let code = code(&with_types(vec![(
    "SendError",
    Definition::Enum(Enum::new(vec![
      Variant::unit("RoomNotFound"),
      Variant::new(
        "TooLong",
        Type::Struct(Struct::new(vec![Field::new("max", prim(Primitive::U32))])),
      ),
    ])),
  )]));
  has(
    &code,
    "export type SendError = { kind: \"RoomNotFound\" } | { kind: \"TooLong\"; value: { max: number } };",
  );
  assert!(!code.contains("SendErrorInput"));
}

#[test]
fn gives_an_open_enum_a_catch_all_when_decoded_and_none_as_an_argument() {
  let code = code(&with_types(vec![
    (
      "Status",
      Definition::Enum(Enum::new(vec![Variant::unit("Idle"), Variant::unit("Busy")]).open()),
    ),
    (
      "Member",
      Definition::Struct(Struct::new(vec![Field::new("status", reference("Status"))])),
    ),
    ("Statuses", Definition::Alias(Type::List(Box::new(reference("Member"))))),
    ("Plain", Definition::Alias(prim(Primitive::U8))),
  ]));
  has(
    &code,
    "export type Status = { kind: \"Idle\" } | { kind: \"Busy\" } | { kind: \"Unknown\"; name: string };",
  );
  has(&code, "export type StatusInput = { kind: \"Idle\" } | { kind: \"Busy\" };");
  has(&code, "export interface MemberInput {");
  has(&code, "  status: StatusInput;");
  has(&code, "export type Statuses = Member[];");
  has(&code, "export type StatusesInput = MemberInput[];");
  assert!(!code.contains("PlainInput"));
}

fn chat() -> Manifest {
  let room = || Param::new("room", reference("RoomId"));
  let service = Service::new("chat")
    .server_method(
      Method::call(
        "send",
        Call::unary(reference("MessageId")).error(reference("SendError")).idempotent(),
      )
      .param(room())
      .param(Param::new("text", prim(Primitive::String))),
    )
    .server_method(Method::notify("typing").param(room()))
    .server_method(Method::call("history", Call::server_stream(reference("Message"))).param(room()))
    .server_method(
      Method::call(
        "watch",
        Call::server_stream(reference("Message"))
          .error(reference("SendError"))
          .idempotent(),
      )
      .param(room()),
    )
    .server_method(Method::call(
      "upload",
      Call::client_stream(prim(Primitive::Bytes), prim(Primitive::U64)),
    ))
    .server_method(Method::call(
      "relay",
      Call::bidi(prim(Primitive::String), prim(Primitive::String)),
    ))
    .server_method(Method::call("clear", Call::unary(prim(Primitive::Unit))))
    .client_method(
      Method::call("confirm", Call::unary(prim(Primitive::Bool))).param(Param::new("prompt", prim(Primitive::String))),
    )
    .client_method(Method::notify("system_notice").param(Param::new("text", prim(Primitive::String))));
  Manifest::new("app").service(service).types(BTreeMap::from([
    ("RoomId".into(), Definition::Alias(prim(Primitive::String))),
    ("MessageId".into(), Definition::Alias(prim(Primitive::Uuid))),
    (
      "Message".into(),
      Definition::Struct(Struct::new(vec![Field::new("text", prim(Primitive::String))])),
    ),
    (
      "SendError".into(),
      Definition::Enum(Enum::new(vec![Variant::unit("RoomNotFound")])),
    ),
  ]))
}

#[test]
fn writes_a_client_class_per_service_with_a_method_per_server_method() {
  let code = code(&chat());
  for line in [
    "export class ChatClient {",
    "  readonly #connection: Connection;",
    "  async send(room: RoomId, text: string, options?: CallOptions): Promise<MessageId> {",
    "      return await this.#connection.call<MessageId>(CALLS[\"chat/send\"], [room, text], options);",
    "  typing(room: RoomId, options?: NotifyOptions): void {",
    "    this.#connection.notify(NOTIFICATIONS[\"chat/typing\"], [room], options);",
    "  async clear(options?: CallOptions): Promise<void> {",
    "    await this.#connection.call(CALLS[\"chat/clear\"], [], options);",
    "  history(room: RoomId, options?: CallOptions): AsyncIterable<Message> {",
    "    return this.#connection.serverStream<Message>(SERVER_STREAMS[\"chat/history\"], [room], options);",
    "  async upload(items: AsyncIterable<Uint8Array>, options?: CallOptions): Promise<bigint> {",
    "    return this.#connection.clientStream<bigint>(REQUEST_STREAMS[\"chat/upload\"], [], items, options);",
    "  relay(items: AsyncIterable<string>, options?: CallOptions): AsyncIterable<string> {",
    "    return this.#connection.bidiStream<string>(BIDI_STREAMS[\"chat/relay\"], [], items, options);",
  ] {
    has(&code, line);
  }
}

#[test]
fn rethrows_a_typed_error_for_a_method_with_an_error_type() {
  let code = code(&chat());
  for line in [
    "export class ChatSendError extends StatusError {",
    "  override readonly name = \"ChatSendError\";",
    "  declare readonly detail: SendError | undefined;",
    "      if (error instanceof StatusError) throw ChatSendError.from(error);",
    "export class ChatWatchError extends StatusError {",
  ] {
    has(&code, line);
  }
  assert!(code.contains(
    "  watch(room: RoomId, options?: CallOptions): AsyncIterable<Message> {\n    return mapFailures(\n      \
     this.#connection.serverStream<Message>(SERVER_STREAMS[\"chat/watch\"], [room], options),\n      (error) => \
     ChatWatchError.from(error),\n    );\n  }"
  ));
  assert!(!code.contains("async *"), "{code}");
  for absent in ["ChatClearError", "ChatHistoryError", "ChatUploadError", "ChatRelayError"] {
    assert!(!code.contains(absent), "{absent}");
  }
}

fn streaming() -> Manifest {
  let room = || Param::new("room", reference("RoomId"));
  let service = Service::new("chat")
    .server_method(
      Method::call(
        "upload",
        Call::client_stream(prim(Primitive::Bytes), reference("MessageId"))
          .error(reference("SendError"))
          .idempotent(),
      )
      .param(room()),
    )
    .server_method(Method::call(
      "ingest",
      Call::client_stream(prim(Primitive::Bytes), prim(Primitive::Unit)),
    ))
    .server_method(
      Method::call(
        "relay",
        Call::bidi(prim(Primitive::String), reference("Message")).error(reference("SendError")),
      )
      .param(room()),
    );
  Manifest::new("app").service(service).types(BTreeMap::from([
    ("RoomId".into(), Definition::Alias(prim(Primitive::String))),
    ("MessageId".into(), Definition::Alias(prim(Primitive::Uuid))),
    (
      "Message".into(),
      Definition::Struct(Struct::new(vec![Field::new("text", prim(Primitive::String))])),
    ),
    (
      "SendError".into(),
      Definition::Enum(Enum::new(vec![Variant::unit("RoomNotFound")])),
    ),
  ]))
}

#[test]
fn rethrows_a_typed_error_from_a_client_stream_and_maps_the_failures_of_a_bidi_stream() {
  let code = code(&streaming());
  assert!(code.contains(
    "  async upload(room: RoomId, items: AsyncIterable<Uint8Array>, options?: CallOptions): Promise<MessageId> {\n    \
     try {\n      return await this.#connection.clientStream<MessageId>(REQUEST_STREAMS[\"chat/upload\"], [room], items, \
     options);\n    } catch (error) {\n      if (error instanceof StatusError) throw ChatUploadError.from(error);\n      \
     throw error;\n    }\n  }"
  ));
  assert!(code.contains(
    "  relay(room: RoomId, items: AsyncIterable<string>, options?: CallOptions): AsyncIterable<Message> {\n    return \
     mapFailures(\n      this.#connection.bidiStream<Message>(BIDI_STREAMS[\"chat/relay\"], [room], items, options),\n      \
     (error) => ChatRelayError.from(error),\n    );\n  }"
  ));
  has(&code, "export class ChatUploadError extends StatusError {");
  has(&code, "  declare readonly detail: SendError | undefined;");
  has(&code, "export class ChatRelayError extends StatusError {");
  assert!(!code.contains("ChatIngestError"), "{code}");
  has(
    &code,
    "  async ingest(items: AsyncIterable<Uint8Array>, options?: CallOptions): Promise<void> {",
  );
  has(
    &code,
    "    await this.#connection.clientStream(REQUEST_STREAMS[\"chat/ingest\"], [], items, options);",
  );
}

#[test]
fn writes_the_signatures_of_client_streams_and_bidi_streams() {
  let code = code(&streaming());
  let table = |name: &str| {
    let start = code.find(&format!("const {name} = {{")).unwrap_or_else(|| panic!("{name}"));
    let end = code[start..].find("} satisfies").expect("the end of the table");
    &code[start..start + end]
  };
  let uploads = table("REQUEST_STREAMS");
  assert!(uploads.contains(
    "  \"chat/upload\": {\n    method: \"chat/upload\",\n    params: [{\"ref\":\"RoomId\"}],\n    accepts: \"bytes\",\n    returns: \
     {\"ref\":\"MessageId\"},\n    error: {\"ref\":\"SendError\"},\n    idempotent: true,\n    types: TYPES,\n  },"
  ));
  assert!(uploads.contains(
    "  \"chat/ingest\": {\n    method: \"chat/ingest\",\n    params: [],\n    accepts: \"bytes\",\n    returns: \"unit\",\n    \
     types: TYPES,\n  },"
  ));
  assert!(!uploads.contains("chat/relay"));
  assert!(table("BIDI_STREAMS").contains(
    "  \"chat/relay\": {\n    method: \"chat/relay\",\n    params: [{\"ref\":\"RoomId\"}],\n    accepts: \"string\",\n    \
     yields: {\"ref\":\"Message\"},\n    error: {\"ref\":\"SendError\"},\n    types: TYPES,\n  },"
  ));
  assert!(code.contains("} satisfies Record<string, ClientStreamSignature>;"));
  assert!(code.contains("} satisfies Record<string, BidiStreamSignature>;"));
  assert!(!code.contains("SERVER_STREAMS"), "{code}");
  assert_imports(
    &code,
    "import { type CallOptions, type Connection, StatusError } from \"@pavia/client\";\n\
     import { type BidiStreamSignature, type ClientStreamSignature, mapFailures, type Types } from \"@pavia/client/generated\";",
  );
}

#[test]
fn writes_signatures_with_the_contract_types_and_the_idempotent_flag() {
  let code = code(&chat());
  let calls = code.find("const CALLS = {").expect("the call signatures");
  let send = &code[calls..];
  assert!(send.contains(
    "  \"chat/send\": {\n    method: \"chat/send\",\n    params: [{\"ref\":\"RoomId\"},\"string\"],\n    returns: \
     {\"ref\":\"MessageId\"},\n    error: {\"ref\":\"SendError\"},\n    idempotent: true,\n    types: TYPES,\n  },"
  ));
  assert!(code.contains("} satisfies Record<string, CallSignature>;"));
  assert!(code.contains("} satisfies Record<string, NotifySignature>;"));
  let streams = code.find("const SERVER_STREAMS = {").expect("the server-stream signatures");
  let end = code[streams..].find("} satisfies").expect("the end of the table");
  let watch = &code[streams..streams + end];
  assert!(watch.contains(
    "  \"chat/watch\": {\n    method: \"chat/watch\",\n    params: [{\"ref\":\"RoomId\"}],\n    yields: \
     {\"ref\":\"Message\"},\n    error: {\"ref\":\"SendError\"},\n    idempotent: true,\n    types: TYPES,\n  },"
  ));
  assert!(watch.contains(
    "  \"chat/history\": {\n    method: \"chat/history\",\n    params: [{\"ref\":\"RoomId\"}],\n    \
     yields: {\"ref\":\"Message\"},\n    types: TYPES,\n  },"
  ));
  assert!(!watch.contains("chat/upload"));
  assert!(code.contains("} satisfies Record<string, ServerStreamSignature>;"));
}

#[test]
fn writes_the_signatures_of_a_module_with_only_calls_or_only_notifications() {
  let calls =
    code(&Manifest::new("app").service(Service::new("s").server_method(Method::call("get", Call::unary(prim(Primitive::U8))))));
  assert!(calls.contains("const TYPES: Types = {};"), "{calls}");
  assert!(calls.contains("const CALLS = {"), "{calls}");
  assert!(!calls.contains("const NOTIFICATIONS"), "{calls}");
  let notifications = code(&Manifest::new("app").service(Service::new("s").server_method(Method::notify("n"))));
  assert!(notifications.contains("const TYPES: Types = {};"), "{notifications}");
  assert!(notifications.contains("const NOTIFICATIONS = {"), "{notifications}");
  assert!(!notifications.contains("const CALLS"), "{notifications}");
}

#[test]
fn writes_the_signatures_of_a_module_with_only_a_client_stream_or_only_a_bidi_stream() {
  let module = |call: Call| code(&Manifest::new("app").service(Service::new("s").server_method(Method::call("m", call))));
  let uploads = module(Call::client_stream(prim(Primitive::Bytes), prim(Primitive::U8)));
  assert!(uploads.contains("const TYPES: Types = {};"), "{uploads}");
  assert!(uploads.contains("const REQUEST_STREAMS = {"), "{uploads}");
  assert!(!uploads.contains("const BIDI_STREAMS"), "{uploads}");
  let relays = module(Call::bidi(prim(Primitive::String), prim(Primitive::U8)));
  assert!(relays.contains("const TYPES: Types = {};"), "{relays}");
  assert!(relays.contains("const BIDI_STREAMS = {"), "{relays}");
  assert!(!relays.contains("const REQUEST_STREAMS"), "{relays}");
}

#[test]
fn gives_an_error_class_to_a_call_of_any_shape_with_an_error_type() {
  let manifest = Manifest::new("app")
    .service(
      Service::new("chat")
        .server_method(Method::notify("typing"))
        .server_method(Method::call(
          "upload",
          Call::client_stream(prim(Primitive::Bytes), prim(Primitive::U64)).error(reference("Failure")),
        )),
    )
    .types(BTreeMap::from([
      ("Failure".into(), Definition::Alias(prim(Primitive::String))),
      ("ChatTypingError".into(), Definition::Alias(prim(Primitive::U8))),
    ]));
  let code = code(&manifest);
  assert!(code.contains("export class ChatUploadError extends StatusError {"), "{code}");
  assert!(!code.contains("class ChatTypingError"), "{code}");
  let taken = Manifest::new("app")
    .service(Service::new("chat").server_method(Method::call(
      "upload",
      Call::client_stream(prim(Primitive::Bytes), prim(Primitive::U64)).error(reference("Failure")),
    )))
    .types(BTreeMap::from([
      ("Failure".into(), Definition::Alias(prim(Primitive::String))),
      ("ChatUploadError".into(), Definition::Alias(prim(Primitive::U8))),
    ]));
  match generate(&taken) {
    Err(GenerateError::Collision { name, .. }) => assert_eq!(name, "ChatUploadError"),
    other => panic!("expected a collision, got {other:?}"),
  }
}

#[test]
fn types_the_client_methods_as_handlers() {
  let code = code(&chat());
  has(&code, "export interface ChatHandlers {");
  has(
    &code,
    "  confirm(prompt: string, context: CallContext): boolean | Promise<boolean>;",
  );
  has(
    &code,
    "  system_notice(text: string, context: NotifyContext): void | Promise<void>;",
  );
}

#[test]
fn embeds_the_fingerprint_of_the_manifest() {
  let manifest = chat();
  let bytes = manifest.fingerprint().unwrap();
  let rows: Vec<String> = bytes
    .chunks(16)
    .map(|row| row.iter().map(u8::to_string).collect::<Vec<_>>().join(", "))
    .collect();
  let expected = format!(
    "export const CONTRACT: Uint8Array = Uint8Array.from([\n  {},\n  {},\n]);",
    rows[0], rows[1]
  );
  assert!(code(&manifest).contains(&expected));
}

#[test]
fn imports_only_what_the_code_uses() {
  let code = code(&with_types(vec![("T", Definition::Alias(prim(Primitive::U8)))]));
  assert!(!code.contains("import"), "{code}");
  let code = generate(&Manifest::new("app").service(Service::new("s").server_method(Method::notify("n")))).unwrap();
  assert_imports(
    &code,
    "import { type Connection, type NotifyOptions } from \"@pavia/client\";\n\
     import { type NotifySignature, type Types } from \"@pavia/client/generated\";",
  );
  assert_imports(
    &generate(&chat()).unwrap(),
    "import {\n  type CallContext,\n  type CallOptions,\n  type Connection,\n  type NotifyContext,\n  type NotifyOptions,\n  StatusError,\n} from \"@pavia/client\";\n\
     import {\n  type BidiStreamSignature,\n  type CallSignature,\n  type ClientStreamSignature,\n  Handlers,\n  mapFailures,\n  type NotifySignature,\n  type ServerStreamSignature,\n  type Types,\n} from \"@pavia/client/generated\";",
  );
}

#[test]
fn imports_map_failures_only_for_a_server_stream_with_an_error_type() {
  let stream =
    |call: Call| generate(&Manifest::new("app").service(Service::new("s").server_method(Method::call("w", call)))).unwrap();
  let untyped = stream(Call::server_stream(prim(Primitive::U8)));
  assert!(!untyped.contains("mapFailures"), "{untyped}");
  let typed = stream(Call::server_stream(prim(Primitive::U8)).error(prim(Primitive::String)));
  assert_imports(
    &typed,
    "import { type CallOptions, type Connection, StatusError } from \"@pavia/client\";\n\
     import { mapFailures, type ServerStreamSignature, type Types } from \"@pavia/client/generated\";",
  );
  let unary = stream(Call::unary(prim(Primitive::U8)).error(prim(Primitive::String)));
  assert!(!unary.contains("mapFailures"), "{unary}");
}

#[test]
fn escapes_docs_so_they_cannot_end_the_comment() {
  let manifest =
    with_types(vec![("T", Definition::Alias(prim(Primitive::U8)))]).docs("A */ close\u{2028}then\u{2029}more\r\nlines");
  let code = code(&manifest);
  has(&code, "/**");
  has(&code, " * A *\\/ close");
  has(&code, " * then");
  has(&code, " * more");
  has(&code, " * lines");
  assert!(!code.contains('\u{2028}') && !code.contains('\u{2029}') && !code.contains('\r'));
}

#[test]
fn keeps_a_blank_line_of_docs_as_a_bare_star() {
  let manifest = with_types(vec![("T", Definition::Alias(prim(Primitive::U8)))]).docs("First.\n\nSecond.");
  let code = code(&manifest);
  let start = code.find("/**").expect("the doc comment");
  let doc: Vec<&str> = code[start..].lines().take(5).collect();
  assert_eq!(doc, ["/**", " * First.", " *", " * Second.", " */"]);
}

#[test]
fn refuses_names_typescript_reserves_or_the_generated_code_uses() {
  let reserved = |manifest: Manifest| match generate(&manifest) {
    Err(GenerateError::Reserved { name, .. }) => name,
    other => panic!("expected a reserved name, got {other:?}"),
  };
  let alias = |name: &str| with_types(vec![(name, Definition::Alias(prim(Primitive::U8)))]);
  for name in [
    "Promise",
    "Date",
    "Uint8Array",
    "Map",
    "StatusError",
    "Connection",
    "TYPES",
    "string",
    "class",
    "intrinsic",
    "__proto__",
    "constructor",
    "then",
    "Handlers",
    "CallContext",
    "NotifyContext",
    "CLIENT_CALLS",
    "CLIENT_NOTIFICATIONS",
    "mapFailures",
    "REQUEST_STREAMS",
    "BIDI_STREAMS",
    "CLIENT_SERVER_STREAMS",
    "CLIENT_REQUEST_STREAMS",
    "CLIENT_BIDI_STREAMS",
    "ClientStreamSignature",
    "BidiStreamSignature",
  ] {
    assert_eq!(reserved(alias(name)), name);
  }
  let method = |name: &str| Manifest::new("app").service(Service::new("s").server_method(Method::notify(name)));
  let handler = |name: &str| Manifest::new("app").service(Service::new("s").client_method(Method::notify(name)));
  for name in [
    "then",
    "constructor",
    "__proto__",
    "toString",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
  ] {
    assert_eq!(reserved(method(name)), name);
    assert_eq!(reserved(handler(name)), name);
  }
  let param = |name: &str| {
    Manifest::new("app")
      .service(Service::new("s").server_method(Method::notify("n").param(Param::new(name, prim(Primitive::U8)))))
  };
  for name in ["class", "options", "error", "items", "CALLS", "eval", "mapFailures"] {
    assert_eq!(reserved(param(name)), name);
  }
  let fields = |name: &str| Struct::new(vec![Field::new(name, prim(Primitive::U8))]);
  for name in ["__proto__", "constructor", "prototype", "then", "toString"] {
    assert_eq!(reserved(with_types(vec![("T", Definition::Struct(fields(name)))])), name);
    let inline = Manifest::new("app")
      .service(Service::new("s").server_method(Method::notify("n").param(Param::new("p", Type::Struct(fields(name))))));
    assert_eq!(reserved(inline), name);
  }
  assert_eq!(reserved(method("prototype")), "prototype");
  let variant = with_types(vec![("T", Definition::Enum(Enum::new(vec![Variant::unit("__proto__")])))]);
  assert!(generate(&variant).is_ok());
}

#[test]
fn refuses_two_parts_that_would_get_one_name() {
  let collision = |manifest: Manifest| match generate(&manifest) {
    Err(GenerateError::Collision { name, .. }) => name,
    other => panic!("expected a collision, got {other:?}"),
  };
  let services = Manifest::new("app")
    .service(Service::new("a_b").server_method(Method::notify("n")))
    .service(Service::new("aB").server_method(Method::notify("n")));
  assert_eq!(collision(services), "ABClient");
  let input = with_types(vec![
    ("Status", Definition::Enum(Enum::new(vec![Variant::unit("Idle")]).open())),
    ("StatusInput", Definition::Alias(prim(Primitive::U8))),
  ]);
  assert_eq!(collision(input), "StatusInput");
  let global = Manifest::new("app").service(Service::new("_").server_method(Method::call(
    "_",
    Call::unary(prim(Primitive::U8)).error(prim(Primitive::String)),
  )));
  assert_eq!(collision(global), "Error");
  let runtime = Manifest::new("app").service(Service::new("_").client_method(Method::notify("x")));
  assert_eq!(collision(runtime), "Handlers");
}

#[test]
fn gives_the_input_form_to_every_type_on_a_cycle_that_reaches_an_open_enum() {
  let code = code(&with_types(vec![
    ("Status", Definition::Enum(Enum::new(vec![Variant::unit("Idle")]).open())),
    (
      "Node",
      Definition::Struct(Struct::new(vec![Field::new(
        "next",
        Type::Option(Box::new(reference("Edge"))),
      )])),
    ),
    (
      "Edge",
      Definition::Struct(Struct::new(vec![
        Field::new("to", Type::Option(Box::new(reference("Node")))),
        Field::new("status", reference("Status")),
      ])),
    ),
    (
      "Loop",
      Definition::Struct(Struct::new(vec![Field::new(
        "again",
        Type::Option(Box::new(reference("Loop"))),
      )])),
    ),
  ]));
  has(&code, "  next: EdgeInput | null;");
  has(&code, "  to: NodeInput | null;");
  assert!(!code.contains("LoopInput"), "{code}");
}

#[test]
fn starts_a_derived_class_name_with_an_underscore_when_its_service_name_gives_a_digit() {
  let service = Service::new("_2fa")
    .server_method(Method::call(
      "verify",
      Call::unary(prim(Primitive::Bool)).error(prim(Primitive::String)),
    ))
    .client_method(Method::notify("prompt"));
  let code = code(&Manifest::new("app").service(service));
  has(&code, "export class _2faClient {");
  has(&code, "export class _2faVerifyError extends StatusError {");
  has(&code, "export interface _2faHandlers {");
}

#[test]
fn quotes_a_handler_named_new_so_it_stays_a_method() {
  let service = Service::new("s").client_method(Method::notify("new").param(Param::new("x", prim(Primitive::String))));
  let code = code(&Manifest::new("app").service(service));
  has(&code, "  \"new\"(x: string, context: NotifyContext): void | Promise<void>;");
  has(
    &code,
    "    .notify(CLIENT_NOTIFICATIONS[\"s/new\"], (args, context) => impl.new(args[0] as string, context));",
  );
}

#[test]
fn refuses_a_type_that_is_an_option_of_itself() {
  let option = |ty: Type| Type::Option(Box::new(ty));
  let cycle = |types: Vec<(&str, Definition)>| match generate(&with_types(types)) {
    Err(GenerateError::OptionCycle { name, .. }) => name,
    other => panic!("expected an option cycle, got {other:?}"),
  };
  assert_eq!(cycle(vec![("A", Definition::Alias(option(reference("A"))))]), "A");
  assert_eq!(
    cycle(vec![
      ("B", Definition::Alias(option(option(reference("C"))))),
      ("C", Definition::Alias(reference("B"))),
    ]),
    "B"
  );
  let fine = with_types(vec![
    ("L", Definition::Alias(option(Type::List(Box::new(reference("L")))))),
    (
      "S",
      Definition::Struct(Struct::new(vec![Field::new("next", option(reference("T")))])),
    ),
    ("T", Definition::Alias(option(reference("S")))),
  ]);
  let code = code(&fine);
  has(&code, "export type L = L[] | null;");
  has(&code, "export type T = S | null;");
}

#[test]
fn types_what_the_client_sends_in_the_input_form_and_what_it_receives_as_decoded() {
  let status = || reference("Status");
  let service = Service::new("s")
    .server_method(Method::call("set", Call::unary(status()).error(status())).param(Param::new("value", status())))
    .server_method(Method::notify("tell").param(Param::new("value", status())))
    .server_method(Method::call("push", Call::client_stream(status(), status())))
    .server_method(Method::call("watch", Call::server_stream(status())))
    .client_method(Method::call("ask", Call::unary(status())).param(Param::new("value", status())))
    .client_method(Method::call("feed", Call::bidi(status(), status())));
  let manifest = Manifest::new("app").service(service).types(BTreeMap::from([(
    "Status".into(),
    Definition::Enum(Enum::new(vec![Variant::unit("Idle")]).open()),
  )]));
  let code = code(&manifest);
  for line in [
    "  async set(value: StatusInput, options?: CallOptions): Promise<Status> {",
    "  declare readonly detail: Status | undefined;",
    "  tell(value: StatusInput, options?: NotifyOptions): void {",
    "  async push(items: AsyncIterable<StatusInput>, options?: CallOptions): Promise<Status> {",
    "  watch(options?: CallOptions): AsyncIterable<Status> {",
    "  ask(value: Status, context: CallContext): StatusInput | Promise<StatusInput>;",
    "    .call(CLIENT_CALLS[\"s/ask\"], (args, context) => impl.ask(args[0] as Status, context))",
  ] {
    has(&code, line);
  }
  has(
    &code,
    "  feed(items: AsyncIterable<Status>, context: CallContext): AsyncIterable<StatusInput> | Iterable<StatusInput>;",
  );
}

#[test]
fn refuses_a_manifest_that_does_not_validate() {
  let manifest = with_types(vec![("T", Definition::Alias(reference("Missing")))]);
  assert!(matches!(generate(&manifest), Err(GenerateError::Invalid(_))));
}

#[test]
fn gives_input_forms_along_a_long_chain_of_aliases_in_one_walk() {
  let count = 50_000;
  let mut types: Vec<(String, Definition)> = (0..count - 1)
    .map(|index| {
      (
        format!("A{index:05}"),
        Definition::Alias(reference(&format!("A{:05}", index + 1))),
      )
    })
    .collect();
  types.push((
    format!("A{:05}", count - 1),
    Definition::Enum(Enum::new(vec![Variant::unit("Idle")]).open()),
  ));
  let manifest = Manifest::new("app").types(types.into_iter().collect());
  let code = code(&manifest);
  has(&code, "export type A00000Input = A00001Input;");
  has(&code, &format!("export type A{:05}Input = {{ kind: \"Idle\" }};", count - 1));
}

#[test]
fn names_a_form_it_does_not_know_by_its_manifest_json() {
  let error = crate::front::unsupported(&serde_json::json!({"set": "u8"}));
  assert_eq!(
    error,
    GenerateError::Unsupported {
      form: r#"{"set":"u8"}"#.into()
    }
  );
  assert_eq!(error.to_string(), r#"{"set":"u8"} is in a form this generator does not know"#);
}

#[test]
fn writes_no_client_class_for_a_service_without_server_methods() {
  let code = code(&Manifest::new("app").service(Service::new("s").client_method(Method::notify("show"))));
  assert!(!code.contains("class SClient"), "{code}");
  assert!(!code.contains("Connection"), "{code}");
  has(&code, "export interface SHandlers {");
}

#[test]
fn passes_the_items_of_a_streaming_method_to_the_connection() {
  let call = Call::client_stream(prim(Primitive::String), prim(Primitive::String));
  let service = Service::new("s").server_method(Method::call("follow", call));
  let code = code(&Manifest::new("app").service(service));
  has(
    &code,
    "    return this.#connection.clientStream<string>(REQUEST_STREAMS[\"s/follow\"], [], items, options);",
  );
  assert!(!code.contains("not implemented"), "{code}");
}

fn generate_camel(manifest: &Manifest) -> Result<String, GenerateError> {
  generate_with(manifest, Naming::Camel)
}

fn struct_of(names: &[&str]) -> Struct {
  Struct::new(names.iter().map(|name| Field::new(*name, prim(Primitive::U8))).collect())
}

#[test]
fn refuses_two_names_of_one_scope_that_meet_under_camel_case() {
  let named = |names: &[&str]| with_types(vec![("Message", Definition::Struct(struct_of(names)))]);
  let inline = |names: &[&str]| {
    Manifest::new("app").service(
      Service::new("chat").server_method(Method::notify("post").param(Param::new("body", Type::Struct(struct_of(names))))),
    )
  };
  let payload = |names: &[&str]| {
    with_types(vec![(
      "Failure",
      Definition::Enum(Enum::new(vec![Variant::new("TooLong", Type::Struct(struct_of(names)))])),
    )])
  };
  let server = Manifest::new("app").service(
    Service::new("chat")
      .server_method(Method::notify("send_msg"))
      .server_method(Method::notify("sendMsg")),
  );
  let client = Manifest::new("app").service(
    Service::new("chat")
      .client_method(Method::notify("system_notice"))
      .client_method(Method::notify("systemNotice")),
  );
  let params = Manifest::new("app").service(
    Service::new("chat").server_method(
      Method::notify("post")
        .param(Param::new("room_id", prim(Primitive::String)))
        .param(Param::new("roomId", prim(Primitive::String))),
    ),
  );
  for (manifest, message) in [
    (
      named(&["sent_at", "sentAt"]),
      "`sentAt` would name both field `sent_at` of type `Message` and field `sentAt` of type `Message`",
    ),
    (
      named(&["x_1", "x1"]),
      "`x1` would name both field `x_1` of type `Message` and field `x1` of type `Message`",
    ),
    (
      named(&["a__b", "a_b"]),
      "`aB` would name both field `a__b` of type `Message` and field `a_b` of type `Message`",
    ),
    (
      inline(&["sent_at", "sentAt"]),
      "`sentAt` would name both field `sent_at` of server method of service `chat` `post` and field `sentAt` of server \
       method of service `chat` `post`",
    ),
    (
      payload(&["max_len", "maxLen"]),
      "`maxLen` would name both field `max_len` of type `Failure` and field `maxLen` of type `Failure`",
    ),
    (
      server,
      "`sendMsg` would name both server method `send_msg` of service `chat` and server method `sendMsg` of service `chat`",
    ),
    (
      client,
      "`systemNotice` would name both client method `system_notice` of service `chat` and client method `systemNotice` \
       of service `chat`",
    ),
    (
      params,
      "`roomId` would name both param `room_id` of server method of service `chat` `post` and param `roomId` of server \
       method of service `chat` `post`",
    ),
  ] {
    assert!(generate(&manifest).is_ok(), "{message}");
    match generate_camel(&manifest) {
      Err(error @ GenerateError::Collision { .. }) => assert_eq!(error.to_string(), message),
      other => panic!("expected `{message}`, got {other:?}"),
    }
  }
}

#[test]
fn keeps_leading_underscores_so_a_name_and_its_underscored_form_stay_apart() {
  let code = generate_camel(&with_types(vec![("T", Definition::Struct(struct_of(&["_x", "x", "x_"])))])).unwrap();
  has(&code, "  _x: number;");
  has(&code, "  x: number;");
  has(&code, "  x_: number;");
}

#[test]
fn refuses_a_camel_case_name_typescript_reserves_and_names_its_manifest_name() {
  let field = |name: &str| with_types(vec![("T", Definition::Struct(struct_of(&[name])))]);
  let method = |name: &str| Manifest::new("app").service(Service::new("s").server_method(Method::notify(name)));
  let handler = |name: &str| Manifest::new("app").service(Service::new("s").client_method(Method::notify(name)));
  let param = |name: &str| {
    Manifest::new("app")
      .service(Service::new("chat").server_method(Method::notify("n").param(Param::new(name, prim(Primitive::U8)))))
      .types(BTreeMap::from([(
        "RoomId".into(),
        Definition::Alias(prim(Primitive::String)),
      )]))
  };
  for (manifest, message) in [
    (
      field("to_string"),
      "field of type `T` (`to_string` in the manifest) `toString` is a name TypeScript code reserves",
    ),
    (
      field("value_of"),
      "field of type `T` (`value_of` in the manifest) `valueOf` is a name TypeScript code reserves",
    ),
    (
      field("has_own_property"),
      "field of type `T` (`has_own_property` in the manifest) `hasOwnProperty` is a name TypeScript code reserves",
    ),
    (
      method("to_string"),
      "server method of service `s` (`to_string` in the manifest) `toString` is a name TypeScript code reserves",
    ),
    (
      handler("value_of"),
      "client method of service `s` (`value_of` in the manifest) `valueOf` is a name TypeScript code reserves",
    ),
    (
      param("Uint8_array"),
      "param of server method of service `chat` `n` (`Uint8_array` in the manifest) `Uint8Array` is a name TypeScript \
       code reserves",
    ),
    (
      param("Room_id"),
      "param of server method of service `chat` `n` (`Room_id` in the manifest) `RoomId` is a name TypeScript code \
       reserves",
    ),
    (
      param("Chat_client"),
      "param of server method of service `chat` `n` (`Chat_client` in the manifest) `ChatClient` is a name TypeScript \
       code reserves",
    ),
  ] {
    assert!(generate(&manifest).is_ok(), "{message}");
    match generate_camel(&manifest) {
      Err(error @ GenerateError::Reserved { .. }) => assert_eq!(error.to_string(), message),
      other => panic!("expected `{message}`, got {other:?}"),
    }
  }
}

fn snake_case_chat() -> Manifest {
  let body = Type::Struct(Struct::new(vec![
    Field::new("sent_at", prim(Primitive::Timestamp)),
    Field::new("reply_to", Type::Option(Box::new(prim(Primitive::U64)))).optional(),
  ]));
  let service = Service::new("chat")
    .server_method(
      Method::call(
        "send_message",
        Call::unary(reference("MessageId")).error(reference("Failure")),
      )
      .param(Param::new("room_id", reference("RoomId")))
      .param(Param::new("body", body)),
    )
    .server_method(
      Method::call(
        "edit_message",
        Call::unary(Type::Struct(struct_of(&["edited_at"]))).error(Type::Struct(struct_of(&["retry_after"]))),
      )
      .param(Param::new("message_id", reference("MessageId"))),
    )
    .server_method(Method::notify("mark_read").param(Param::new("message_id", reference("MessageId"))))
    .server_method(
      Method::call("watch_room", Call::server_stream(reference("Message"))).param(Param::new("room_id", reference("RoomId"))),
    )
    .client_method(Method::notify("system_notice").param(Param::new("notice_text", prim(Primitive::String))))
    .client_method(Method::call("confirm_exit", Call::unary(prim(Primitive::Bool))));
  Manifest::new("app").service(service).types(BTreeMap::from([
    ("RoomId".into(), Definition::Alias(prim(Primitive::String))),
    ("MessageId".into(), Definition::Alias(prim(Primitive::Uuid))),
    (
      "Message".into(),
      Definition::Struct(Struct::new(vec![
        Field::new("message_id", reference("MessageId")),
        Field::new("sent_at", prim(Primitive::Timestamp)),
      ])),
    ),
    (
      "Failure".into(),
      Definition::Enum(Enum::new(vec![
        Variant::new("TooLong", Type::Struct(struct_of(&["max_len"]))),
        Variant::unit("Room_gone"),
      ])),
    ),
    (
      "Seen".into(),
      Definition::Alias(Type::Map(Box::new(Type::Struct(Struct::new(vec![Field::new(
        "last_seen",
        prim(Primitive::Timestamp),
      )]))))),
    ),
  ]))
}

#[test]
fn camel_cases_fields_params_and_methods_and_keeps_the_wire_names_in_the_signatures() {
  let code = generate_camel(&snake_case_chat()).unwrap();
  for line in [
    "// Generated by `pavia codegen ts --names camel`. Do not edit.",
    "  messageId: MessageId;",
    "  sentAt: Date;",
    "export type Failure = { kind: \"TooLong\"; value: { maxLen: number } } | { kind: \"Room_gone\" };",
    "export type Seen = Map<string, { lastSeen: Date }>;",
    "  \"Message\": {\"struct\":{\"fields\":[{\"local\":\"messageId\",\"name\":\"message_id\",\"type\":{\"ref\":\"MessageId\"}},\
     {\"local\":\"sentAt\",\"name\":\"sent_at\",\"type\":\"timestamp\"}]}},",
    "  \"Failure\": {\"enum\":{\"variants\":[{\"name\":\"TooLong\",\"type\":{\"struct\":{\"fields\":[{\"local\":\"maxLen\",\
     \"name\":\"max_len\",\"type\":\"u8\"}]}}},{\"name\":\"Room_gone\"}]}},",
    "  \"Seen\": {\"alias\":{\"map\":{\"struct\":{\"fields\":[{\"local\":\"lastSeen\",\"name\":\"last_seen\",\"type\":\
     \"timestamp\"}]}}}},",
    "  \"chat/send_message\": {",
    "    method: \"chat/send_message\",",
    "    params: [{\"ref\":\"RoomId\"},{\"struct\":{\"fields\":[{\"local\":\"sentAt\",\"name\":\"sent_at\",\"type\":\
     \"timestamp\"},{\"local\":\"replyTo\",\"name\":\"reply_to\",\"optional\":true,\"type\":{\"option\":\"u64\"}}]}}],",
    "  async sendMessage(roomId: RoomId, body: { sentAt: Date; replyTo?: bigint | null }, options?: CallOptions): \
     Promise<MessageId> {",
    "      return await this.#connection.call<MessageId>(CALLS[\"chat/send_message\"], [roomId, body], options);",
    "    returns: {\"struct\":{\"fields\":[{\"local\":\"editedAt\",\"name\":\"edited_at\",\"type\":\"u8\"}]}},",
    "    error: {\"struct\":{\"fields\":[{\"local\":\"retryAfter\",\"name\":\"retry_after\",\"type\":\"u8\"}]}},",
    "  markRead(messageId: MessageId, options?: NotifyOptions): void {",
    "    this.#connection.notify(NOTIFICATIONS[\"chat/mark_read\"], [messageId], options);",
    "  watchRoom(roomId: RoomId, options?: CallOptions): AsyncIterable<Message> {",
    "    return this.#connection.serverStream<Message>(SERVER_STREAMS[\"chat/watch_room\"], [roomId], options);",
    "  systemNotice(noticeText: string, context: NotifyContext): void | Promise<void>;",
    "  confirmExit(context: CallContext): boolean | Promise<boolean>;",
    "    .notify(CLIENT_NOTIFICATIONS[\"chat/system_notice\"], (args, context) =>",
    "      impl.systemNotice(args[0] as string, context),",
    "    )",
    "    .call(CLIENT_CALLS[\"chat/confirm_exit\"], (_args, context) => impl.confirmExit(context));",
    "export class ChatSendMessageError extends StatusError {",
  ] {
    has(&code, line);
  }
}

#[test]
fn writes_manifest_names_as_they_are_under_the_identity_policy() {
  let manifest = snake_case_chat();
  let code = generate_with(&manifest, Naming::Identity).unwrap();
  assert_eq!(code, generate(&manifest).unwrap());
  assert_eq!(Naming::default(), Naming::Identity);
  assert!(
    code.starts_with("// Generated by `pavia codegen ts`. Do not edit.\n"),
    "{code}"
  );
  assert!(!code.contains("\"local\""), "{code}");
  for line in [
    "  message_id: MessageId;",
    "  sent_at: Date;",
    "  async send_message(room_id: RoomId, body: { sent_at: Date; reply_to?: bigint | null }, options?: CallOptions): \
     Promise<MessageId> {",
    "  system_notice(notice_text: string, context: NotifyContext): void | Promise<void>;",
  ] {
    has(&code, line);
  }
}

#[test]
fn registers_the_client_methods_of_a_service_through_closures() {
  let code = code(&chat());
  let start = code.find("const CLIENT_CALLS = {").expect("the client call signatures");
  let tables: Vec<&str> = code[start..].lines().take(16).collect();
  assert_eq!(
    tables,
    [
      "const CLIENT_CALLS = {",
      "  \"chat/confirm\": {",
      "    method: \"chat/confirm\",",
      "    params: [\"string\"],",
      "    returns: \"bool\",",
      "    types: TYPES,",
      "  },",
      "} satisfies Record<string, CallSignature>;",
      "",
      "const CLIENT_NOTIFICATIONS = {",
      "  \"chat/system_notice\": {",
      "    method: \"chat/system_notice\",",
      "    params: [\"string\"],",
      "    types: TYPES,",
      "  },",
      "} satisfies Record<string, NotifySignature>;",
    ]
  );
  let start = code
    .find("  system_notice(text: string, context: NotifyContext)")
    .expect("the last handler of the interface");
  let function: Vec<&str> = code[start..].lines().skip(1).take(10).collect();
  assert_eq!(
    function,
    [
      "}",
      "",
      "/** Registers the client methods of service `chat` with `impl`, in `handlers` or a new registry. */",
      "export function registerChatHandlers(impl: ChatHandlers, handlers: Handlers = new Handlers()): Handlers {",
      "  return handlers",
      "    .call(CLIENT_CALLS[\"chat/confirm\"], (args, context) => impl.confirm(args[0] as string, context))",
      "    .notify(CLIENT_NOTIFICATIONS[\"chat/system_notice\"], (args, context) =>",
      "      impl.system_notice(args[0] as string, context),",
      "    );",
      "}",
    ]
  );
}

#[test]
fn keeps_a_registered_closure_on_one_line_up_to_the_width_and_breaks_it_past() {
  let module = |service: &str| {
    code(&Manifest::new("app").service(
      Service::new(service).client_method(Method::notify("abcdefghijklm").param(Param::new("x", prim(Primitive::String)))),
    ))
  };
  let fits = "    .notify(CLIENT_NOTIFICATIONS[\"s/abcdefghijklm\"], (args, context) => impl.abcdefghijklm(args[0] as string, \
              context));";
  assert_eq!(fits.len(), 120);
  has(&module("s"), fits);
  let past = module("st");
  let start = past.find("    .notify(").expect("the registered closure");
  let closure: Vec<&str> = past[start..].lines().take(3).collect();
  assert_eq!(
    closure,
    [
      "    .notify(CLIENT_NOTIFICATIONS[\"st/abcdefghijklm\"], (args, context) =>",
      "      impl.abcdefghijklm(args[0] as string, context),",
      "    );",
    ]
  );
}

#[test]
fn casts_each_argument_to_its_param_type_and_names_unused_arguments_with_an_underscore() {
  let service = Service::new("s")
    .client_method(
      Method::call("pick", Call::unary(prim(Primitive::Unit)).error(prim(Primitive::String)))
        .param(Param::new("room", reference("RoomId")))
        .param(Param::new("limit", Type::Option(Box::new(prim(Primitive::U64))))),
    )
    .client_method(Method::notify("show"));
  let manifest = Manifest::new("app").service(service).types(BTreeMap::from([(
    "RoomId".into(),
    Definition::Alias(prim(Primitive::String)),
  )]));
  let code = code(&manifest);
  for line in [
    "  pick(room: RoomId, limit: bigint | null, context: CallContext): void | Promise<void>;",
    "  show(context: NotifyContext): void | Promise<void>;",
    "    .call(CLIENT_CALLS[\"s/pick\"], (args, context) => impl.pick(args[0] as RoomId, args[1] as bigint | null, context))",
    "    .notify(CLIENT_NOTIFICATIONS[\"s/show\"], (_args, context) => impl.show(context));",
    "    error: \"string\",",
  ] {
    has(&code, line);
  }
}

#[test]
fn registers_a_client_call_that_returns_unit_with_the_same_plain_closure_as_any_other() {
  let service = Service::new("s")
    .client_method(Method::call("ok", Call::unary(prim(Primitive::Unit))))
    .client_method(Method::call("yes", Call::unary(prim(Primitive::Bool))));
  let code = code(&Manifest::new("app").service(service));
  has(
    &code,
    "    .call(CLIENT_CALLS[\"s/ok\"], (_args, context) => impl.ok(context))",
  );
  has(
    &code,
    "    .call(CLIENT_CALLS[\"s/yes\"], (_args, context) => impl.yes(context));",
  );
  has(&code, "  ok(context: CallContext): void | Promise<void>;");
}

#[test]
fn writes_the_tables_and_imports_of_a_module_with_only_client_methods() {
  let service = Service::new("prompts")
    .client_method(Method::notify("show"))
    .client_method(Method::call("ask", Call::unary(prim(Primitive::Bool))).param(Param::new("q", prim(Primitive::String))));
  let code = code(&Manifest::new("app").service(service));
  assert_imports(
    &code,
    "import { type CallContext, type NotifyContext } from \"@pavia/client\";\n\
     import { type CallSignature, Handlers, type NotifySignature, type Types } from \"@pavia/client/generated\";",
  );
  has(&code, "const TYPES: Types = {};");
  has(&code, "const CLIENT_CALLS = {");
  has(&code, "const CLIENT_NOTIFICATIONS = {");
  assert!(
    !code.contains("const CALLS") && !code.contains("const NOTIFICATIONS"),
    "{code}"
  );
  has(
    &code,
    "export function registerPromptsHandlers(impl: PromptsHandlers, handlers: Handlers = new Handlers()): Handlers {",
  );
}

fn streaming_client() -> Manifest {
  let service = Service::new("s")
    .server_method(Method::notify("n"))
    .client_method(
      Method::call("watch", Call::server_stream(prim(Primitive::U8))).param(Param::new("room", prim(Primitive::String))),
    )
    .client_method(Method::call(
      "upload",
      Call::client_stream(prim(Primitive::Bytes), prim(Primitive::Bool)).error(prim(Primitive::String)),
    ))
    .client_method(Method::call(
      "ingest",
      Call::client_stream(prim(Primitive::Bytes), prim(Primitive::Unit)),
    ))
    .client_method(Method::call(
      "feed",
      Call::bidi(prim(Primitive::String), prim(Primitive::U64)),
    ));
  Manifest::new("app").service(service)
}

#[test]
fn types_the_streaming_client_methods_as_handlers() {
  let code = code(&streaming_client());
  has(&code, "export interface SHandlers {");
  has(
    &code,
    "  watch(room: string, context: CallContext): AsyncIterable<number> | Iterable<number>;",
  );
  has(
    &code,
    "  upload(items: AsyncIterable<Uint8Array>, context: CallContext): boolean | Promise<boolean>;",
  );
  has(
    &code,
    "  ingest(items: AsyncIterable<Uint8Array>, context: CallContext): void | Promise<void>;",
  );
  has(
    &code,
    "  feed(items: AsyncIterable<string>, context: CallContext): AsyncIterable<bigint> | Iterable<bigint>;",
  );
}

#[test]
fn registers_each_streaming_client_method_by_its_shape() {
  let code = code(&streaming_client());
  let start = code
    .find("export function registerSHandlers")
    .expect("the registration function");
  let function: Vec<&str> = code[start..].lines().take(10).collect();
  assert_eq!(
    function,
    [
      "export function registerSHandlers(impl: SHandlers, handlers: Handlers = new Handlers()): Handlers {",
      "  return handlers",
      "    .serverStream(CLIENT_SERVER_STREAMS[\"s/watch\"], (args, context) => impl.watch(args[0] as string, context))",
      "    .clientStream(CLIENT_REQUEST_STREAMS[\"s/upload\"], (_args, items, context) =>",
      "      impl.upload(items as AsyncIterable<Uint8Array>, context),",
      "    )",
      "    .clientStream(CLIENT_REQUEST_STREAMS[\"s/ingest\"], (_args, items, context) =>",
      "      impl.ingest(items as AsyncIterable<Uint8Array>, context),",
      "    )",
      "    .bidiStream(CLIENT_BIDI_STREAMS[\"s/feed\"], (_args, items, context) =>",
    ]
  );
}

#[test]
fn writes_and_imports_the_client_tables_of_the_streaming_client_methods() {
  let code = code(&streaming_client());
  let table = |name: &str| {
    let start = code.find(&format!("const {name} = {{")).unwrap_or_else(|| panic!("{name}"));
    let end = code[start..].find("} satisfies").expect("the end of the table");
    &code[start..start + end]
  };
  assert!(table("CLIENT_SERVER_STREAMS").contains(
    "  \"s/watch\": {\n    method: \"s/watch\",\n    params: [\"string\"],\n    yields: \"u8\",\n    types: TYPES,\n  },"
  ));
  assert!(table("CLIENT_REQUEST_STREAMS").contains(
    "  \"s/upload\": {\n    method: \"s/upload\",\n    params: [],\n    accepts: \"bytes\",\n    returns: \"bool\",\n    \
     error: \"string\",\n    types: TYPES,\n  },"
  ));
  assert!(table("CLIENT_BIDI_STREAMS").contains("    accepts: \"string\",\n    yields: \"u64\",\n"));
  for name in ["SERVER_STREAMS", "REQUEST_STREAMS", "BIDI_STREAMS"] {
    assert!(!code.contains(&format!("const {name} = ")), "{name} in:\n{code}");
  }
  has(&code, "} satisfies Record<string, ServerStreamSignature>;");
  has(&code, "} satisfies Record<string, ClientStreamSignature>;");
  has(&code, "} satisfies Record<string, BidiStreamSignature>;");
  assert_imports(
    &code,
    "import { type CallContext, type Connection, type NotifyOptions } from \"@pavia/client\";\n\
     import {\n  type BidiStreamSignature,\n  type ClientStreamSignature,\n  Handlers,\n  type NotifySignature,\n  type ServerStreamSignature,\n  type Types,\n} from \"@pavia/client/generated\";",
  );
}

#[test]
fn names_the_registration_function_after_the_handlers_interface() {
  let two_fa = Service::new("_2fa").client_method(Method::notify("prompt"));
  let two_fa = code(&Manifest::new("app").service(two_fa));
  has(&two_fa, "export interface _2faHandlers {");
  has(
    &two_fa,
    "export function register_2faHandlers(impl: _2faHandlers, handlers: Handlers = new Handlers()): Handlers {",
  );
  let capital = Service::new("Chat")
    .server_method(Method::notify("n"))
    .client_method(Method::notify("prompt"));
  let code = code(&Manifest::new("app").service(capital));
  has(&code, "export class ChatClient {");
  has(&code, "export interface ChatHandlers {");
  has(
    &code,
    "export function registerChatHandlers(impl: ChatHandlers, handlers: Handlers = new Handlers()): Handlers {",
  );
}

#[test]
fn refuses_a_registration_function_that_another_part_would_name() {
  let manifest = Manifest::new("app")
    .service(Service::new("chat").client_method(Method::notify("prompt")))
    .types(BTreeMap::from([(
      "registerChatHandlers".into(),
      Definition::Alias(prim(Primitive::U8)),
    )]));
  match generate(&manifest) {
    Err(GenerateError::Collision { name, .. }) => assert_eq!(name, "registerChatHandlers"),
    other => panic!("expected a collision, got {other:?}"),
  }
}

#[test]
fn reserves_context_for_the_params_of_client_methods_only() {
  let param = || Param::new("context", prim(Primitive::String));
  let client = Manifest::new("app").service(Service::new("s").client_method(Method::notify("n").param(param())));
  match generate(&client) {
    Err(error @ GenerateError::Reserved { .. }) => assert_eq!(
      error.to_string(),
      "param of client method of service `s` `n` `context` is a name TypeScript code reserves"
    ),
    other => panic!("expected a reserved name, got {other:?}"),
  }
  let capital = Manifest::new("app")
    .service(Service::new("s").client_method(Method::notify("n").param(Param::new("Context", prim(Primitive::String)))));
  assert!(generate(&capital).is_ok());
  let server = Manifest::new("app").service(Service::new("s").server_method(Method::notify("n").param(param())));
  has(&code(&server), "  n(context: string, options?: NotifyOptions): void {");
}

#[test]
fn imports_only_the_context_and_signature_types_of_the_kinds_of_client_methods_a_module_has() {
  let notifications = Service::new("ui")
    .client_method(Method::notify("show"))
    .client_method(Method::notify("tell").param(Param::new("text", prim(Primitive::String))));
  assert_imports(
    &code(&Manifest::new("app").service(notifications)),
    "import { type NotifyContext } from \"@pavia/client\";\n\
     import { Handlers, type NotifySignature, type Types } from \"@pavia/client/generated\";",
  );
  let calls = Service::new("ui")
    .client_method(Method::call("ask", Call::unary(prim(Primitive::Bool))))
    .client_method(Method::call("pick", Call::unary(prim(Primitive::U8))).param(Param::new("n", prim(Primitive::U8))));
  assert_imports(
    &code(&Manifest::new("app").service(calls)),
    "import { type CallContext } from \"@pavia/client\";\n\
     import { type CallSignature, Handlers, type Types } from \"@pavia/client/generated\";",
  );
}

#[test]
fn types_any_as_the_cbor_item_the_codec_takes_and_gives() {
  let any = || prim(Primitive::Any);
  let service = Service::new("s")
    .server_method(Method::call("send", Call::unary(any())).param(Param::new("value", any())))
    .server_method(Method::notify("put").param(Param::new("payload", reference("Payload"))))
    .client_method(Method::call("ask", Call::unary(any())).param(Param::new("value", any())));
  let manifest = Manifest::new("app").service(service).types(BTreeMap::from([
    (
      "Payload".into(),
      Definition::Struct(Struct::new(vec![
        Field::new("body", any()),
        Field::new("status", reference("Status")),
      ])),
    ),
    (
      "Status".into(),
      Definition::Enum(Enum::new(vec![Variant::unit("Idle")]).open()),
    ),
  ]));
  let code = code(&manifest);
  assert_imports(
    &code,
    "import { type CallContext, type CallOptions, type CborItem, type Connection, type NotifyOptions } from \"@pavia/client\";\n\
     import { type CallSignature, Handlers, type NotifySignature, type Types } from \"@pavia/client/generated\";",
  );
  for line in [
    "  body: CborItem;",
    "  async send(value: CborItem, options?: CallOptions): Promise<CborItem> {",
    "  put(payload: PayloadInput, options?: NotifyOptions): void {",
    "  ask(value: CborItem, context: CallContext): CborItem | Promise<CborItem>;",
    "    .call(CLIENT_CALLS[\"s/ask\"], (args, context) => impl.ask(args[0] as CborItem, context));",
  ] {
    has(&code, line);
  }
  assert!(!code.contains("unknown"), "{code}");
}

#[test]
fn imports_only_the_app_type_for_an_any_alias() {
  let alias = with_types(vec![("Payload", Definition::Alias(prim(Primitive::Any)))]);
  assert_imports(&code(&alias), "import { type CborItem } from \"@pavia/client\";");
}

#[test]
fn imports_the_cbor_item_type_only_where_the_module_writes_it() {
  assert!(!code(&chat()).contains("CborItem"));
  let streaming = Service::new("s")
    .server_method(Method::notify("n"))
    .client_method(Method::call("feed", Call::bidi(prim(Primitive::Any), prim(Primitive::Any))));
  let code = code(&Manifest::new("app").service(streaming));
  assert_imports(
    &code,
    "import { type CallContext, type CborItem, type Connection, type NotifyOptions } from \"@pavia/client\";\n\
     import { type BidiStreamSignature, Handlers, type NotifySignature, type Types } from \"@pavia/client/generated\";",
  );
  has(
    &code,
    "  feed(items: AsyncIterable<CborItem>, context: CallContext): AsyncIterable<CborItem> | Iterable<CborItem>;",
  );
}

#[test]
fn reserves_the_cbor_item_type_name() {
  let alias = with_types(vec![("CborItem", Definition::Alias(prim(Primitive::U8)))]);
  assert!(matches!(generate(&alias), Err(GenerateError::Reserved { name, .. }) if name == "CborItem"));
}

#[test]
fn answers_an_alias_of_unit_as_unit() {
  let service = Service::new("s")
    .server_method(Method::call("clear", Call::unary(reference("Nothing"))))
    .server_method(Method::call("reset", Call::unary(reference("Still"))))
    .client_method(Method::call("wipe", Call::unary(reference("Nothing"))))
    .client_method(Method::call("drop", Call::unary(reference("Still"))));
  let manifest = Manifest::new("app").service(service).types(BTreeMap::from([
    ("Nothing".into(), Definition::Alias(prim(Primitive::Unit))),
    ("Still".into(), Definition::Alias(reference("Nothing"))),
  ]));
  let code = code(&manifest);
  for line in [
    "  async clear(options?: CallOptions): Promise<void> {",
    "    await this.#connection.call(CALLS[\"s/clear\"], [], options);",
    "  async reset(options?: CallOptions): Promise<void> {",
    "    await this.#connection.call(CALLS[\"s/reset\"], [], options);",
    "  wipe(context: CallContext): void | Promise<void>;",
    "  drop(context: CallContext): void | Promise<void>;",
    "    .call(CLIENT_CALLS[\"s/wipe\"], (_args, context) => impl.wipe(context))",
    "    .call(CLIENT_CALLS[\"s/drop\"], (_args, context) => impl.drop(context));",
  ] {
    has(&code, line);
  }
}
