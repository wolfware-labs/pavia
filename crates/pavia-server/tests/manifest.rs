//! The example app's contract: the services of the spec 12.2 example, registered as an application
//! would, exported, and compared with the committed `tests/manifest/example.json`.
//!
//! After a deliberate contract change, regenerate the file with
//! `PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-server --test manifest`.
//!
//! `scripts/check-exit-criterion.sh` applies `scripts/exit-criterion/send-gains-a-parameter.patch`,
//! which gives `send` a third parameter; a change to `send` needs that patch made again.
#![expect(dead_code, reason = "the types exist for their derived impls, which never read a field")]

use std::env;
use std::fs;
use std::path::PathBuf;

use pavia_contract::{Bytes, Contract, Timestamp, Uuid};
use pavia_proto::data::Value;
use pavia_proto::stream::Shape;
use pavia_server::__private::{Handler, MethodEntry, register_client_method, register_server_method};
use pavia_server::manifest;
use pavia_server::methods::{HandlerError, StatusError};
use pavia_server::proto::error::ErrorStatus;
use pavia_server::service::{Accepts, ServiceError, Services, Yields, client, service};
use serde_json::json;

#[derive(Contract)]
struct RoomId(String);

#[derive(Contract)]
struct MessageId(Uuid);

#[derive(Contract)]
struct Message {
  id: MessageId,
  author: String,
  text: String,
  sent_at: Timestamp,
}

#[derive(Contract)]
enum SendError {
  RoomNotFound,
  TooLong { max: u32 },
}

impl ServiceError for SendError {
  fn into_status(self) -> StatusError<Self> {
    StatusError::new(ErrorStatus::INVALID_ARGUMENT, "send failed").with_detail(self)
  }
}

#[service(rename = "chat")]
trait Chat {
  async fn send(&self, room: RoomId, text: String) -> Result<MessageId, HandlerError<SendError>>;
  #[pavia(notify)]
  async fn typing(&self, room: RoomId);
  async fn upload(&self, #[pavia(accepts)] items: Accepts<Bytes>) -> u64;
  async fn history(&self, #[pavia(yields)] messages: Yields<Message>, room: RoomId);
}

struct Example;

impl Chat for Example {
  async fn send(&self, _: RoomId, _: String) -> Result<MessageId, HandlerError<SendError>> {
    Ok(MessageId(Uuid::from_bytes([1; 16])))
  }
  async fn typing(&self, _: RoomId) {}
  async fn upload(&self, _: Accepts<Bytes>) -> u64 {
    0
  }
  async fn history(&self, _: Yields<Message>, _: RoomId) {}
}

#[client(rename = "chat")]
trait Callback {
  #[pavia(notify, rename = "systemNotice")]
  fn system_notice(text: String);
  fn confirm(prompt: String) -> bool;
}

const NAME: &str = "example-app";

fn handler(params: usize) -> Handler {
  Handler::new(params, |_| async { Value::Null })
}

fn send() -> MethodEntry<Handler> {
  MethodEntry::call(handler(2))
    .param::<RoomId>("room")
    .param::<String>("text")
    .returns::<MessageId>()
    .error::<SendError>()
}

fn server_methods() -> Vec<(&'static str, MethodEntry<Handler>)> {
  vec![
    ("chat/send", send()),
    ("chat/typing", MethodEntry::notify(handler(1)).param::<RoomId>("room")),
    (
      "chat/history",
      MethodEntry::call(Handler::server_stream(1, |_, _, _| async { Ok(()) }))
        .with_shape(Shape::ServerStream)
        .param::<RoomId>("room")
        .yields::<Message>(),
    ),
    (
      "chat/upload",
      MethodEntry::call(Handler::client_stream(0, |_, _, _| async { Ok(Value::Null) }))
        .with_shape(Shape::ClientStream)
        .accepts::<Bytes>()
        .returns::<u64>(),
    ),
  ]
}

fn client_methods() -> Vec<(&'static str, MethodEntry<()>)> {
  vec![
    (
      "chat/confirm",
      MethodEntry::call(()).param::<String>("prompt").returns::<bool>(),
    ),
    ("chat/systemNotice", MethodEntry::notify(()).param::<String>("text")),
  ]
}

fn registry(server: Vec<(&str, MethodEntry<Handler>)>, client: Vec<(&str, MethodEntry<()>)>) -> Services {
  let mut methods = Services::new();
  for (name, method) in server {
    register_server_method(&mut methods, name, method).unwrap();
  }
  for (name, method) in client {
    register_client_method(&mut methods, name, method).unwrap();
  }
  methods
}

fn committed() -> PathBuf {
  PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/manifest/example.json")
}

#[test]
fn macro_chat_matches_the_manual_and_committed_contract() {
  let manual = registry(server_methods(), client_methods());
  let mut generated = Services::new();
  generated.add(ChatService::new(Example)).unwrap().add(CallbackClient).unwrap();
  let mut mixed = registry(Vec::new(), client_methods());
  mixed.add(ChatService::new(Example)).unwrap();

  let text = fs::read_to_string(committed()).unwrap();
  let fingerprint = pavia_contract::manifest::Manifest::read(&text)
    .unwrap()
    .fingerprint()
    .unwrap();
  for services in [&manual, &generated, &mixed] {
    assert_eq!(manifest::render(NAME, services).unwrap(), text);
    assert_eq!(manifest::fingerprint(NAME, services).unwrap().bytes(), fingerprint);
  }
}

#[test]
fn macro_docs_are_public_only_on_opt_in_and_do_not_affect_the_fingerprint() {
  #[client(rename = "system")]
  #[pavia(docs)]
  #[doc = "The trait stays private."]
  trait All {
    #[doc = "One."]
    #[doc = "Two."]
    #[pavia(idempotent)]
    fn r#type();
    fn ping();
  }

  #[client(rename = "system")]
  trait Selected {
    #[doc = "Internal"]
    fn ping();
    #[doc = "One."]
    #[doc = "Two."]
    #[pavia(docs, idempotent)]
    fn r#type();
  }

  #[client(rename = "system")]
  trait NonePublished {
    #[doc = "Internal"]
    #[pavia(idempotent)]
    fn r#type();
    fn ping();
  }

  let mut all = Services::new();
  let mut selected = Services::new();
  let mut private = Services::new();
  all.add(AllClient).unwrap();
  selected.add(SelectedClient).unwrap();
  private.add(NonePublishedClient).unwrap();
  let public = manifest::render(NAME, &all).unwrap();
  assert_eq!(public, manifest::render(NAME, &selected).unwrap());
  let parsed: serde_json::Value = serde_json::from_str(&public).unwrap();
  let service = &parsed["services"][0];
  assert!(service.get("docs").is_none());
  assert_eq!(
    service["client_methods"],
    json!([
      {"name":"ping", "kind":"call", "shape":"unary"},
      {"name":"type", "kind":"call", "shape":"unary", "idempotent":true, "docs":"One.\nTwo."}
    ])
  );
  assert!(!manifest::render(NAME, &private).unwrap().contains("docs"));
  assert_eq!(
    manifest::fingerprint(NAME, &private).unwrap().bytes(),
    manifest::fingerprint(NAME, &all).unwrap().bytes()
  );
}

#[test]
fn keeps_the_committed_manifest_current() {
  let mut methods = Services::new();
  methods.add(ChatService::new(Example)).unwrap().add(CallbackClient).unwrap();
  manifest::check_committed(NAME, &methods, committed()).unwrap();
}

#[test]
fn notices_a_changed_signature() {
  let mut server = server_methods();
  server[0].1 = MethodEntry::call(handler(2))
    .param::<RoomId>("room")
    .param::<String>("text")
    .returns::<String>()
    .error::<SendError>();
  let changed = manifest::render(NAME, &registry(server, client_methods())).unwrap();
  assert_ne!(changed, fs::read_to_string(committed()).unwrap());
}

#[test]
fn writes_the_same_bytes_whatever_the_registration_order() {
  let mut server = server_methods();
  server.reverse();
  let mut client = client_methods();
  client.reverse();
  assert_eq!(
    manifest::render(NAME, &registry(server, client)).unwrap(),
    manifest::render(NAME, &registry(server_methods(), client_methods())).unwrap()
  );
}

#[test]
fn service_method_order_does_not_change_the_manifest() {
  #[service(rename = "order")]
  trait Forward {
    async fn system_notice(&self);
    async fn r#type(&self);
  }

  #[service(rename = "order")]
  trait Reverse {
    async fn r#type(&self);
    async fn system_notice(&self);
  }

  impl Forward for Example {
    async fn system_notice(&self) {}
    async fn r#type(&self) {}
  }

  impl Reverse for Example {
    async fn system_notice(&self) {}
    async fn r#type(&self) {}
  }

  let mut forward = Services::new();
  let mut reverse = Services::new();
  forward.add(ForwardService::new(Example)).unwrap();
  reverse.add(ReverseService::new(Example)).unwrap();

  let text = manifest::render(NAME, &forward).unwrap();
  assert_eq!(text, manifest::render(NAME, &reverse).unwrap());
  let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
  let service = &parsed["services"][0];
  assert_eq!(service["name"], "order");
  assert_eq!(
    service["server_methods"],
    json!([
      {"name":"system_notice", "kind":"call", "shape":"unary"},
      {"name":"type", "kind":"call", "shape":"unary"}
    ])
  );
  assert_eq!(
    manifest::fingerprint(NAME, &forward).unwrap().bytes(),
    manifest::fingerprint(NAME, &reverse).unwrap().bytes()
  );
}

#[test]
fn unrenamed_services_use_the_rust_trait_names() {
  #[service]
  trait SystemLog {
    async fn record(&self);
  }

  #[service]
  trait r#Type {
    async fn describe(&self);
  }

  #[client]
  trait UserEvents {
    fn changed();
  }

  impl SystemLog for Example {
    async fn record(&self) {}
  }

  impl r#Type for Example {
    async fn describe(&self) {}
  }

  let mut services = Services::new();
  services.add(UserEventsClient).unwrap();
  services.add(TypeService::new(Example)).unwrap();
  services.add(SystemLogService::new(Example)).unwrap();

  let text = manifest::render(NAME, &services).unwrap();
  let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
  let names: Vec<_> = parsed["services"]
    .as_array()
    .unwrap()
    .iter()
    .map(|service| service["name"].as_str().unwrap())
    .collect();
  assert_eq!(names, ["SystemLog", "Type", "UserEvents"]);
}

#[test]
fn matches_the_services_and_types_of_the_spec_example() {
  let exported: serde_json::Value = serde_json::from_str(&fs::read_to_string(committed()).unwrap()).unwrap();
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
      ]}}
    },
    "channels": [],
    "datagrams": []
  });
  assert_eq!(exported, expected);
  let text = fs::read_to_string(committed()).unwrap();
  for forbidden in ["\"idempotent\": false", "\"returns\": \"unit\"", "\"params\": []", "null"] {
    assert!(!text.contains(forbidden), "{forbidden}");
  }
}

#[test]
fn fingerprints_the_committed_manifest() {
  let methods = registry(server_methods(), client_methods());
  let committed: serde_json::Value = serde_json::from_str(&fs::read_to_string(committed()).unwrap()).unwrap();
  let expected = pavia_contract::fingerprint::fingerprint(&committed).unwrap();
  assert_eq!(manifest::fingerprint(NAME, &methods).unwrap().bytes(), expected);
  assert_eq!(manifest::fingerprint("another-name", &methods).unwrap().bytes(), expected);
}

#[test]
fn reads_the_committed_manifest_back_as_the_same_contract() {
  let text = fs::read_to_string(committed()).unwrap();
  let read = pavia_contract::manifest::Manifest::read(&text).unwrap();
  assert_eq!(read.render().unwrap(), text);
  let methods = registry(server_methods(), client_methods());
  assert_eq!(
    read.fingerprint().unwrap(),
    manifest::fingerprint(NAME, &methods).unwrap().bytes()
  );
}

#[test]
fn fingerprints_no_contract_whose_manifest_it_cannot_write() {
  let names: Vec<String> = (0..20_000)
    .map(|index| format!("chat/{}{index:05}", "a".repeat(200)))
    .collect();
  let methods = registry(names.iter().map(|name| (name.as_str(), send())).collect(), Vec::new());
  for result in [
    manifest::fingerprint(NAME, &methods).map(|_| ()),
    manifest::render(NAME, &methods).map(|_| ()),
  ] {
    match result {
      Err(manifest::ExportError::Manifest(errors)) => assert!(
        matches!(errors.as_slice(), [pavia_contract::manifest::ManifestError::TooLarge { .. }]),
        "{errors:?}"
      ),
      other => panic!("expected a size error, got {other:?}"),
    }
  }
}
