mod runner;
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::StreamExt;
use pavia_proto::data::{Codec, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::frame::{MetaName, MetaValue};
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::__private::{Failure, Handler, MethodEntry, register_server_method};
use pavia_server::contract::Contract;
use pavia_server::methods::{HandlerError, StatusError};
use pavia_server::service::{ServiceError, Services, Yields, service};
use runner::served;
use runner::steps::{self, send_call};
use runner::{Script, Verdict};
use serde_json::json;

fn not_found() -> Handler {
  Handler::fallible(0, |_| async {
    let code = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
    let detail = Value::Map(vec![(Value::Text("id".into()), Value::Text("u1".into()))]);
    Err(StatusError::new(code, "no such user").with_detail(detail).into())
  })
}

fn methods() -> Arc<Services> {
  let mut methods = Services::new();
  register_server_method(&mut methods, "users/get", MethodEntry::call(not_found())).unwrap();
  register_server_method(
    &mut methods,
    "users/find",
    MethodEntry::call(not_found()).error::<BTreeMap<String, String>>(),
  )
  .unwrap();
  Arc::new(methods)
}

fn run(codec: &str, steps: Vec<serde_json::Value>) -> Verdict {
  play(codec, steps, methods(), false)
}

fn play(codec: &str, steps: Vec<serde_json::Value>, services: Arc<Services>, disclose: bool) -> Verdict {
  let mut config = SessionConfig::default();
  config.disclose_internal_errors = disclose;
  config.codecs = vec![Codec::Cbor, Codec::Json];
  let script = Script::parse(&json!({
    "id": format!("error-data-{codec}"), "spec": ["8.4"], "note": "", "binding": "ws", "codec": codec,
    "steps": steps,
  }))
  .unwrap();
  served::play(&script, config, services).unwrap()
}

#[test]
fn sends_error_with_no_data_for_a_method_that_declares_no_error_type() {
  for codec in ["cbor", "json"] {
    let mut steps = steps::handshake(codec, &["calls"], "");
    steps.push(send_call(2, "users/get", "[]", 0, codec));
    steps.push(json!({"expect": {"stream": 2, "type": 20, "header": "{6: 5, 7: \"no such user\"}", "data": null}}));
    assert_eq!(run(codec, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn sends_the_detail_of_a_method_that_declares_an_error_type() {
  for (codec, detail) in [("cbor", "{\"id\": \"u1\"}"), ("json", "{\"id\":\"u1\"}")] {
    let mut steps = steps::handshake(codec, &["calls"], "");
    steps.push(send_call(2, "users/find", "[]", 0, codec));
    steps.push(json!({"expect": {
      "stream": 2, "type": 20, "header": "{6: 5, 7: \"no such user\"}", "data": detail, "codec": codec,
    }}));
    assert_eq!(run(codec, steps), Verdict::Passed, "{codec}");
  }
}

const MARKER: &str = "private-io-marker";
const MISSING: &str = r#"{6: 5, 7: "room not found"}"#;
const ROOM: &str = r#""RoomNotFound""#;
const INTERNAL: &str = r#"{6: 13, 7: "internal error"}"#;

#[derive(Debug, Contract, thiserror::Error, ServiceError)]
enum SendError {
  #[service_error(status = NotFound, msg = "room not found")]
  #[error("lookup failed")]
  RoomNotFound,
  #[service_error(status = InvalidArgument, msg = "maximum {max}")]
  #[error("too long")]
  TooLong { max: u32 },
}

#[derive(Contract)]
#[pavia(rename = "SendError")]
enum Manual {
  RoomNotFound,
  TooLong { max: u32 },
}

impl ServiceError for Manual {
  fn into_status(self) -> StatusError<Self> {
    let (status, msg) = match &self {
      Self::RoomNotFound => (StatusCode::NotFound, "room not found".to_owned()),
      Self::TooLong { max } => (StatusCode::InvalidArgument, format!("maximum {max}")),
    };
    StatusError::new(ErrorStatus::try_from(status).unwrap(), msg).with_detail(self)
  }
}

#[test]
fn declared_error_mapping_leaves_the_manifest_unchanged() {
  fn render<E: ServiceError>() -> String {
    let mut services = Services::new();
    let entry = E::declare(MethodEntry::call(not_found()));
    register_server_method(&mut services, "chat/send", entry).unwrap();
    pavia_server::manifest::render("chat", &services).unwrap()
  }

  assert_eq!(render::<Manual>(), render::<SendError>());
}

impl From<std::io::Error> for SendError {
  fn from(_: std::io::Error) -> Self {
    Self::RoomNotFound
  }
}

#[derive(Contract, ServiceError)]
#[pavia(open)]
enum Reason {
  #[service_error(status = InvalidArgument, msg = "quota")]
  Quota,
  #[pavia(catch_all)]
  Other(String),
}

#[derive(Contract)]
struct Rejection {
  reason: Reason,
}

impl ServiceError for Rejection {
  fn into_status(self) -> StatusError<Self> {
    let reason = match &self.reason {
      Reason::Quota => "quota",
      Reason::Other(name) => name.as_str(),
    };
    let meta = [(MetaName::try_from("x-reason").unwrap(), MetaValue::Text(reason.into()))];
    StatusError::new(ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap(), "rejected")
      .with_detail(self)
      .with_meta(meta.into_iter().collect())
  }
}

type Declared = SendError;
type Mixed = HandlerError<Declared>;

#[service(rename = "chat")]
trait Chat {
  async fn send(&self, length: u32) -> Result<(), SendError>;
  async fn mixed(&self, length: u32) -> Result<(), Mixed>;
  async fn stream(&self, #[pavia(yields)] sink: Yields<u32>) -> Result<(), HandlerError<SendError>>;
  async fn mapped(&self) -> Result<(), Declared>;
  async fn unexpected(&self) -> Result<(), Mixed>;
  async fn plain(&self) -> Result<(), HandlerError>;
  async fn reject(&self, reason: Reason) -> Result<(), Rejection>;
  async fn reason(&self, reason: Reason) -> Result<(), Reason>;
}

struct Rooms;

fn lookup(length: u32) -> Result<(), SendError> {
  if length > 2000 {
    return Err(SendError::TooLong { max: 2000 });
  }
  Err(SendError::RoomNotFound)
}

fn load() -> std::io::Result<()> {
  Err(std::io::Error::other(MARKER))
}

impl Chat for Rooms {
  async fn send(&self, length: u32) -> Result<(), SendError> {
    lookup(length)?;
    Ok(())
  }

  async fn mixed(&self, length: u32) -> Result<(), Mixed> {
    lookup(length)?;
    Ok(())
  }

  async fn stream(&self, mut sink: Yields<u32>) -> Result<(), HandlerError<SendError>> {
    sink.send(1).await?;
    lookup(1)?;
    Ok(())
  }

  async fn mapped(&self) -> Result<(), Declared> {
    load()?;
    Ok(())
  }

  async fn unexpected(&self) -> Result<(), Mixed> {
    load().map_err(HandlerError::unexpected)?;
    Ok(())
  }

  async fn plain(&self) -> Result<(), HandlerError> {
    Err(StatusError::new(ErrorStatus::try_from(StatusCode::NotFound).unwrap(), "room not found").into())
  }

  async fn reject(&self, reason: Reason) -> Result<(), Rejection> {
    Err(Rejection { reason })
  }

  async fn reason(&self, reason: Reason) -> Result<(), Reason> {
    Err(reason)
  }
}

fn chat() -> Arc<Services> {
  let mut services = Services::new();
  services.add(ChatService::new(Rooms)).unwrap();
  Arc::new(services)
}

fn detail(stream: u64, header: &str, data: &str) -> serde_json::Value {
  json!({"expect": {"stream": stream, "type": 20, "header": header, "data": data}})
}

#[test]
fn declared_error_preserves_the_status_detail_and_stream_terminal() {
  for codec in ["cbor", "json"] {
    let mut script = steps::handshake(codec, &["calls", "streams"], "");
    script.extend([
      send_call(2, "chat/send", "[1]", 0, codec),
      detail(2, MISSING, ROOM),
      send_call(4, "chat/send", "[2001]", 0, codec),
      detail(4, r#"{6: 3, 7: "maximum 2000"}"#, r#"{"TooLong":{"max":2000}}"#),
      send_call(6, "chat/reject", r#"["Quota"]"#, 0, codec),
      detail(
        6,
        r#"{3: {"x-reason": "quota"}, 6: 3, 7: "rejected"}"#,
        r#"{"reason":"Quota"}"#,
      ),
      send_call(8, "chat/reject", r#"["NewReason"]"#, 0, codec),
      steps::expect_error(8, INTERNAL),
      send_call(10, "chat/plain", "[]", 0, codec),
      steps::expect_error(10, MISSING),
      send_call(12, "chat/stream", "[]", 1, codec),
      steps::expect_item(12, "1", codec),
      detail(12, MISSING, ROOM),
      send_call(14, "chat/reason", r#"["NewReason"]"#, 0, codec),
      steps::expect_error(14, INTERNAL),
      steps::nothing_more(),
    ]);
    assert_eq!(play(codec, script, chat(), false), Verdict::Passed, "{codec}");
  }
}

#[test]
fn declared_error_discloses_only_unexpected_errors_in_development() {
  for codec in ["cbor", "json"] {
    for disclose in [false, true] {
      let disclosed = format!(r#"{{6: 13, 7: "{MARKER}"}}"#);
      let mut script = steps::handshake(codec, &["calls"], "");
      script.extend([
        send_call(2, "chat/mapped", "[]", 0, codec),
        detail(2, MISSING, ROOM),
        send_call(4, "chat/unexpected", "[]", 0, codec),
        steps::expect_error(4, if disclose { &disclosed } else { INTERNAL }),
      ]);
      assert_eq!(play(codec, script, chat(), disclose), Verdict::Passed, "{codec} {disclose}");
    }
  }
}

async fn answer(codec: Codec, method: &str, args: Vec<u8>) -> bytes::Bytes {
  let registry = pavia_server::__private::registry();
  let mut config = SessionConfig::default();
  config.codecs = vec![codec];
  let endpoint = support::endpoint(registry.clone(), chat(), config);
  let (mut socket, _) = support::welcomed_with_codec(&endpoint, &registry, 1, None, codec).await;
  support::send(
    &mut socket,
    2,
    16,
    vec![(2.into(), method.into()), (5.into(), 0.into())],
    args,
  )
  .await;
  let response = tokio::time::timeout(support::EXPECT_WITHIN, socket.next())
    .await
    .unwrap()
    .unwrap()
    .unwrap();
  let bytes = response.into_data();
  let frames = runner::wire::decode(&bytes).unwrap();
  assert_eq!(frames.len(), 1);
  assert_eq!((frames[0].stream, frames[0].frame_type), (2, 20));
  assert!(!bytes.windows(MARKER.len()).any(|part| part == MARKER.as_bytes()));
  bytes
}

#[tokio::test]
async fn declared_error_answers_match_byte_for_byte() {
  for (codec, empty, short, long) in [
    (Codec::Json, b"[]".to_vec(), b"[1]".to_vec(), b"[2001]".to_vec()),
    (Codec::Cbor, vec![0x80], vec![0x81, 1], vec![0x81, 0x19, 7, 0xd1]),
  ] {
    let missing = answer(codec, "chat/send", short.clone()).await;
    assert_eq!(missing, answer(codec, "chat/mixed", short).await);
    assert_eq!(missing, answer(codec, "chat/mapped", empty.clone()).await);
    assert_eq!(
      answer(codec, "chat/send", long.clone()).await,
      answer(codec, "chat/mixed", long).await
    );
    answer(codec, "chat/unexpected", empty).await;
  }
}

#[test]
fn declared_error_is_the_manifest_detail_for_both_forms() {
  let rendered = pavia_server::manifest::render("chat", &chat()).unwrap();
  let manifest: serde_json::Value = serde_json::from_str(&rendered).unwrap();
  let methods = manifest["services"][0]["server_methods"].as_array().unwrap();
  assert_eq!(methods.len(), 8);
  for method in methods {
    match method["name"].as_str().unwrap() {
      "plain" => assert!(method.get("error").is_none()),
      "reason" => assert_eq!(method["error"], json!({"ref": "Reason"})),
      "reject" => assert_eq!(method["error"], json!({"ref": "Rejection"})),
      _ => assert_eq!(method["error"], json!({"ref": "SendError"})),
    }
  }
}
