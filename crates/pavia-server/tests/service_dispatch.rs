mod runner;
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use pavia_server::auth::{Authorizer, Decision, MethodRequest, Principal};
use pavia_server::contract::Contract;
use pavia_server::methods::{HandlerContext, HandlerError, StatusError};
use pavia_server::proto::data::{Codec, DataLimits, Value};
use pavia_server::proto::error::ErrorStatus;
use pavia_server::proto::registry::StatusCode;
use pavia_server::proto::session::Config;
use pavia_server::service::{Accepts, ServiceError, Services, Yields, service};
use pavia_server::sessions::Registry;
use runner::steps::{
  expect_credit, expect_end, expect_error, expect_item, expect_result, nothing_more, script, send_call, send_cancel, send_end,
  send_item, send_notify,
};
use runner::{Mode, Script, Verdict};
use serde_json::json;

#[derive(Contract)]
#[pavia(open)]
enum State {
  Ready,
  #[pavia(catch_all)]
  Unknown(String),
}

impl ServiceError for State {
  fn into_status(self) -> StatusError<Self> {
    StatusError::new(ErrorStatus::try_from(StatusCode::NotFound).unwrap(), "unknown").with_detail(self)
  }
}

#[derive(Contract)]
struct DocumentTarget {
  #[pavia(rename = "owner")]
  owner_id: String,
}

#[service(rename = "test")]
trait Probe {
  async fn read(&self, target: DocumentTarget) -> String;
  async fn count(&self, #[pavia(context)] ctx: HandlerContext, add: u32) -> u32;
  #[pavia(notify)]
  async fn bump(&self, value: u32);
  async fn name(&self, value: State) -> String;
  async fn repeat(&self, value: State) -> State;
  async fn reject(&self, value: State) -> Result<(), HandlerError<State>>;
  async fn send(&self, #[pavia(yields)] sink: Yields<State>, value: State) -> Result<(), HandlerError>;
  async fn first(&self, #[pavia(accepts)] source: Accepts<u32>) -> Result<u32, HandlerError>;
  async fn echo(&self, #[pavia(accepts)] source: Accepts<u32>, #[pavia(yields)] sink: Yields<u32>) -> Result<(), HandlerError>;
}

#[derive(Default)]
struct Counter(AtomicU32);

impl Probe for Counter {
  async fn read(&self, target: DocumentTarget) -> String {
    self.0.fetch_add(1, Ordering::SeqCst);
    target.owner_id
  }

  async fn count(&self, ctx: HandlerContext, add: u32) -> u32 {
    assert!(ctx.session_id().is_some());
    self.0.fetch_add(add, Ordering::SeqCst) + add
  }

  async fn bump(&self, value: u32) {
    self.0.fetch_add(value, Ordering::SeqCst);
  }

  async fn name(&self, value: State) -> String {
    self.0.fetch_add(1, Ordering::SeqCst);
    match value {
      State::Ready => "Ready".into(),
      State::Unknown(name) => name,
    }
  }

  async fn repeat(&self, value: State) -> State {
    value
  }

  async fn reject(&self, value: State) -> Result<(), HandlerError<State>> {
    Err(value.into_status().into())
  }

  async fn send(&self, mut sink: Yields<State>, value: State) -> Result<(), HandlerError> {
    sink.send(value).await?;
    Ok(())
  }

  async fn first(&self, mut source: Accepts<u32>) -> Result<u32, HandlerError> {
    Ok(source.next().await?.unwrap_or_default())
  }

  async fn echo(&self, mut source: Accepts<u32>, mut sink: Yields<u32>) -> Result<(), HandlerError> {
    while let Some(item) = source.next().await? {
      sink.send(item).await?;
    }
    Ok(())
  }
}

fn check(codec: &str, steps: impl IntoIterator<Item = serde_json::Value>) {
  let script = Script::parse(&json!({
    "id": format!("service-{codec}"), "spec": ["8.4"], "note": "", "binding": "ws", "codec": codec,
    "steps": script(codec, "", steps),
  }))
  .unwrap();
  for mode in [Mode::InMemory, Mode::Socket] {
    let mut config = Config::default();
    config.codecs = vec![Codec::Cbor, Codec::Json];
    let mut services = Services::new();
    services.add(ProbeService::new(Counter::default())).unwrap();
    let endpoint = support::endpoint(Registry::new(), Arc::new(services), config);
    assert_eq!(runner::run(&script, mode, endpoint, &[]), Ok(Verdict::Passed), "{codec}");
  }
}

#[service(rename = "chat")]
trait Chat {
  async fn say(&self, #[pavia(context)] context: HandlerContext, room: String, text: String);
}

impl Chat for Counter {
  async fn say(&self, context: HandlerContext, room: String, text: String) {
    assert_eq!(context.principal(), &Principal::for_user("ana"));
    assert_eq!((room.as_str(), text.as_str()), ("general", "hello"));
    self.0.fetch_add(1, Ordering::SeqCst);
  }
}

struct Policy {
  allow: bool,
  checks: AtomicU32,
}

type Authorization = Result<Decision, Box<dyn std::error::Error + Send + Sync>>;

impl Authorizer for Policy {
  async fn authorize(&self, request: &MethodRequest<'_>) -> Authorization {
    assert_eq!(request.principal(), &Principal::for_user("ana"));
    assert_eq!(request.method().as_str(), "chat/say");
    assert_eq!(
      request.arguments(),
      [Value::Text("general".into()), Value::Text("hello".into())]
    );
    self.checks.fetch_add(1, Ordering::SeqCst);
    Ok(if self.allow { Decision::Allow } else { Decision::Deny })
  }
}

#[test]
fn authorizes_the_wire_name_for_the_same_principal_before_any_effect() {
  for codec in ["cbor", "json"] {
    for allow in [false, true] {
      let reply = if allow {
        expect_result(2, "null", codec)
      } else {
        expect_error(2, r#"{6: 7, 7: "not allowed to call this method", 45: true}"#)
      };
      let request = send_call(2, "chat/say", r#"["general", "hello"]"#, 0, codec);
      let script = Script::parse(&json!({
        "id": "chat-policy", "spec": ["14"], "note": "", "binding": "ws", "codec": codec,
        "steps": script(codec, "", [request, reply]),
      }))
      .unwrap();
      let counter = Arc::new(Counter::default());
      let policy = Arc::new(Policy {
        allow,
        checks: AtomicU32::new(0),
      });
      let mut services = Services::new();
      services.add(ChatService::from(Arc::clone(&counter))).unwrap();
      let mut config = Config::default();
      config.codecs = vec![Codec::Cbor, Codec::Json];
      let auth = support::TestUser::Fixed(Principal::for_user("ana"));
      let result = runner::served::play_with(&script, config, Arc::new(services), auth, Arc::clone(&policy));
      assert_eq!(result, Ok(Verdict::Passed), "{codec} {allow}");
      assert_eq!(policy.checks.load(Ordering::SeqCst), 2);
      assert_eq!(counter.0.load(Ordering::SeqCst), if allow { 2 } else { 0 });
    }
  }
}

struct Inspect {
  limits: DataLimits,
  checks: AtomicU32,
}

impl Authorizer for Inspect {
  async fn authorize(&self, request: &MethodRequest<'_>) -> Authorization {
    self.checks.fetch_add(1, Ordering::SeqCst);
    assert_eq!(request.principal().user(), Some("ana"));
    let allow = match (request.method().as_str(), request.arguments()) {
      ("test/read", [value @ Value::Map(fields)]) => {
        let [(Value::Text(key), Value::Text(owner))] = fields.as_slice() else {
          panic!("only the declared field should survive decoding")
        };
        assert_eq!(key, "owner");
        assert!(matches!(owner.as_str(), "ana" | "bob"));
        pavia_server::codec::from_value::<DocumentTarget>(value.clone(), self.limits)
          .is_ok_and(|target| target.owner_id == *owner && Some(target.owner_id.as_str()) == request.principal().user())
      }
      ("test/name", [Value::Text(name)]) => {
        assert!(matches!(name.as_str(), "Ready" | "Busy"));
        name == "Ready"
      }
      ("test/count", [Value::Unsigned(0)]) | ("test/first" | "test/echo", []) => true,
      ("test/send", [Value::Text(name)]) => name == "Ready",
      _ => panic!("unexpected method or argument representation"),
    };
    Ok(if allow { Decision::Allow } else { Decision::Deny })
  }
}

fn inspect_calls(codec: &str, steps: impl IntoIterator<Item = serde_json::Value>, checks: u32, effects: u32) {
  let script = Script::parse(&json!({
    "id": "typed-policy", "spec": ["8.2"], "note": "", "binding": "ws", "codec": codec,
    "steps": script(codec, "", steps),
  }))
  .unwrap();
  let counter = Arc::new(Counter::default());
  let mut services = Services::new();
  services.add(ProbeService::from(Arc::clone(&counter))).unwrap();
  let mut config = Config::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  let policy = Arc::new(Inspect {
    limits: config.clone().validate().unwrap().data_limits(),
    checks: AtomicU32::new(0),
  });
  let auth = support::TestUser::Fixed(Principal::for_user("ana"));
  let result = runner::served::play_with(&script, config, Arc::new(services), auth, Arc::clone(&policy));
  assert_eq!(result, Ok(Verdict::Passed), "{codec}");
  assert_eq!(policy.checks.load(Ordering::SeqCst), 2 * checks);
  assert_eq!(counter.0.load(Ordering::SeqCst), 2 * effects);
}

#[test]
fn authorizes_renamed_fields() {
  for codec in ["cbor", "json"] {
    inspect_calls(
      codec,
      [
        send_call(2, "test/read", r#"[{"owner_id": "ana"}]"#, 0, codec),
        expect_error(2, r#"{6: 3, 7: "arguments do not match the method signature", 45: true}"#),
        send_call(4, "test/read", r#"[{"owner": "bob", "owner_id": "ana"}]"#, 0, codec),
        expect_error(4, r#"{6: 7, 7: "not allowed to call this method", 45: true}"#),
        send_call(6, "test/read", r#"[{"owner": "ana", "owner_id": "bob"}]"#, 0, codec),
        expect_result(6, r#""ana""#, codec),
      ],
      2,
      1,
    );
  }
}

#[test]
fn denies_unknown_variants() {
  for codec in ["cbor", "json"] {
    inspect_calls(
      codec,
      [
        send_call(2, "test/name", r#"["Busy"]"#, 0, codec),
        expect_error(2, r#"{6: 7, 7: "not allowed to call this method", 45: true}"#),
        send_call(4, "test/name", r#"["Ready"]"#, 0, codec),
        expect_result(4, r#""Ready""#, codec),
      ],
      2,
      1,
    );
  }
}

#[test]
fn authorizes_streams_once_with_only_the_start_arguments() {
  for codec in ["cbor", "json"] {
    inspect_calls(
      codec,
      [
        send_call(2, "test/count", "[0]", 0, codec),
        expect_result(2, "0", codec),
        send_call(4, "test/send", r#"["Ready"]"#, 1, codec),
        expect_item(4, r#""Ready""#, codec),
        expect_end(4),
        send_call(6, "test/first", "[]", 2, codec),
        send_item(6, "2", codec),
        expect_credit(6, 1),
        expect_result(6, "2", codec),
        send_call(8, "test/echo", "[]", 3, codec),
        send_item(8, "3", codec),
        expect_credit(8, 1),
        expect_item(8, "3", codec),
        send_end(8),
        expect_end(8),
      ],
      4,
      0,
    );
  }
}

#[test]
fn shares_state_and_refuses_bad_input_before_dispatch() {
  for codec in ["cbor", "json"] {
    check(
      codec,
      [
        send_call(2, "test/count", "[1]", 0, codec),
        expect_result(2, "1", codec),
        send_call(4, "test/count", "[true]", 0, codec),
        expect_error(4, r#"{6: 3, 7: "arguments do not match the method signature", 45: true}"#),
        send_call(6, "test/count", "[1]", 0, codec),
        expect_result(6, "2", codec),
        send_notify("test/bump", "[false]", codec),
        send_notify("test/bump", "[2]", codec),
        nothing_more(),
        send_call(8, "test/count", "[0]", 0, codec),
        expect_result(8, "4", codec),
      ],
    );
  }
}

#[test]
fn accepts_new_variants_but_refuses_to_return_send_or_report_them() {
  for codec in ["cbor", "json"] {
    let new = r#"["Busy"]"#;
    let internal = r#"{6: 13, 7: "internal error"}"#;
    check(
      codec,
      [
        send_call(2, "test/name", new, 0, codec),
        expect_result(2, r#""Busy""#, codec),
        send_call(4, "test/repeat", new, 0, codec),
        expect_error(4, internal),
        send_call(6, "test/reject", new, 0, codec),
        expect_error(6, internal),
        send_call(8, "test/send", new, 1, codec),
        expect_error(8, internal),
        send_call(10, "test/reject", r#"["Ready"]"#, 0, codec),
        json!({"expect": {"stream": 10, "type": 20, "header": r#"{6: 5, 7: "unknown"}"#, "data": r#""Ready""#, "codec": codec}}),
        send_call(12, "test/send", r#"["Ready"]"#, 1, codec),
        expect_item(12, r#""Ready""#, codec),
        expect_end(12),
      ],
    );
  }
}

#[test]
fn streams_grant_credit_and_reject_bad_items_without_nx() {
  for codec in ["cbor", "json"] {
    check(
      codec,
      [
        send_call(2, "test/first", "[]", 2, codec),
        send_item(2, "1", codec),
        expect_credit(2, 1),
        expect_result(2, "1", codec),
        send_call(4, "test/first", "[]", 2, codec),
        send_item(4, "true", codec),
        expect_credit(4, if codec == "cbor" { 1 } else { 4 }),
        expect_error(4, r#"{6: 3, 7: "item does not decode"}"#),
        send_call(6, "test/echo", "[]", 3, codec),
        send_item(6, "2", codec),
        expect_credit(6, 1),
        expect_item(6, "2", codec),
        send_end(6),
        expect_end(6),
        send_call(8, "test/first", "[]", 2, codec),
        send_cancel(8),
        expect_error(8, r#"{6: 1, 7: "cancelled"}"#),
      ],
    );
  }
}
