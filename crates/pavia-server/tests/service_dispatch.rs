#[path = "support/conversion.rs"]
mod conversion;
#[path = "support/log.rs"]
mod log;
mod runner;
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use conversion::CheckedItem;
use pavia_server::auth::{Authorizer, Principal};
use pavia_server::codec::ErrorKind;
use pavia_server::contract::Contract;
use pavia_server::methods::{AcceptError, HandlerContext, HandlerError, ItemError, MethodName, StatusError};
use pavia_server::proto::data::{Codec, EncodeError};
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

impl ServiceError for CheckedItem {
  fn into_status(self) -> StatusError<Self> {
    StatusError::new(ErrorStatus::try_from(StatusCode::NotFound).unwrap(), "missing").with_detail(self)
  }
}

#[service(rename = "test")]
trait Probe {
  async fn count(&self, #[pavia(context)] ctx: HandlerContext, add: u32) -> u32;
  #[pavia(notify)]
  async fn bump(&self, value: u32);
  async fn checked(&self, value: CheckedItem) -> u32;
  #[pavia(notify)]
  async fn note(&self, value: CheckedItem);
  async fn output(&self, value: u32) -> CheckedItem;
  async fn detail(&self, value: u32) -> Result<(), HandlerError<CheckedItem>>;
  async fn exchange(
    &self,
    #[pavia(accepts)] source: Accepts<CheckedItem>,
    #[pavia(yields)] sink: Yields<u32>,
    exit: String,
  ) -> Result<(), HandlerError>;
  async fn name(&self, value: State) -> String;
  async fn repeat(&self, value: State) -> State;
  async fn reject(&self, value: State) -> Result<(), HandlerError<State>>;
  async fn send(&self, #[pavia(yields)] sink: Yields<State>, value: State) -> Result<(), HandlerError>;
  async fn ignore(&self, #[pavia(accepts)] source: Accepts<CheckedItem>) -> u32;
  async fn produce(&self, #[pavia(yields)] sink: Yields<CheckedItem>, value: u32) -> Result<(), HandlerError>;
  async fn recover(&self, #[pavia(yields)] sink: Yields<CheckedItem>) -> Result<(), HandlerError>;
  async fn first(&self, #[pavia(accepts)] source: Accepts<u32>) -> Result<u32, HandlerError>;
  async fn echo(&self, #[pavia(accepts)] source: Accepts<u32>, #[pavia(yields)] sink: Yields<u32>) -> Result<(), HandlerError>;
}

#[derive(Default)]
struct Counter(AtomicU32);

impl Probe for Counter {
  async fn count(&self, ctx: HandlerContext, add: u32) -> u32 {
    assert!(ctx.session_id().is_some());
    self.0.fetch_add(add, Ordering::SeqCst) + add
  }

  async fn bump(&self, value: u32) {
    self.0.fetch_add(value, Ordering::SeqCst);
  }

  async fn checked(&self, value: CheckedItem) -> u32 {
    self.0.fetch_add(1, Ordering::SeqCst);
    value.0
  }

  async fn note(&self, value: CheckedItem) {
    self.bump(value.0).await;
  }

  async fn output(&self, value: u32) -> CheckedItem {
    CheckedItem(value)
  }

  async fn detail(&self, value: u32) -> Result<(), HandlerError<CheckedItem>> {
    Err(CheckedItem(value).into_status().into())
  }

  async fn exchange(&self, mut source: Accepts<CheckedItem>, mut sink: Yields<u32>, exit: String) -> Result<(), HandlerError> {
    let result = source.next().await;
    let error = match result {
      Ok(Some(value)) => return sink.send(value.0).await.map_err(Into::into),
      Ok(None) => return Ok(()),
      Err(error) => error,
    };
    assert!(matches!(source.next().await, Err(AcceptError::Closed)));
    match exit.as_str() {
      "ignore" => Ok(()),
      "status" => Err(StatusError::new(ErrorStatus::try_from(StatusCode::NotFound).unwrap(), "missing").into()),
      "propagate" => Err(error.into()),
      "panic" => panic!("input panic"),
      "pending" => std::future::pending().await,
      _ => unreachable!(),
    }
  }

  async fn name(&self, value: State) -> String {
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

  async fn ignore(&self, mut source: Accepts<CheckedItem>) -> u32 {
    let _ = source.next().await;
    42
  }

  async fn produce(&self, mut sink: Yields<CheckedItem>, value: u32) -> Result<(), HandlerError> {
    sink.send(CheckedItem(value)).await?;
    Ok(())
  }

  async fn recover(&self, mut sink: Yields<CheckedItem>) -> Result<(), HandlerError> {
    assert!(matches!(
      sink.send(CheckedItem(1)).await,
      Err(ItemError::Encode(EncodeError::TooDeep))
    ));
    assert!(matches!(
      sink.send(CheckedItem(2)).await,
      Err(ItemError::Typed(error)) if error.kind() == ErrorKind::OverBudget
    ));
    sink.send(CheckedItem(3)).await?;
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
  check_logs(codec, steps, |_| {});
}

fn check_logs(codec: &str, steps: impl IntoIterator<Item = serde_json::Value>, inspect: impl Fn(&str)) {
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
    let (log, _guard) = log::capture_log();
    assert_eq!(runner::run(&script, mode, endpoint, &[]), Ok(Verdict::Passed), "{codec}");
    inspect(&log.text());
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

impl Authorizer for Policy {
  async fn authorize(&self, principal: &Principal, method: &MethodName) -> bool {
    assert_eq!(principal, &Principal::for_user("ana"));
    assert_eq!(method.as_str(), "chat/say");
    self.checks.fetch_add(1, Ordering::SeqCst);
    self.allow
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
fn argument_limits_after_dispatch_have_no_nx() {
  for codec in ["cbor", "json"] {
    let limit = r#"{6: 3, 7: "arguments exceed conversion limits"}"#;
    check_logs(
      codec,
      [
        send_call(2, "test/checked", "[1]", 0, codec),
        expect_error(2, limit),
        send_call(4, "test/checked", "[2]", 0, codec),
        expect_error(4, limit),
        send_call(6, "test/count", "[0]", 0, codec),
        expect_result(6, "0", codec),
        send_call(8, "test/checked", "[3]", 0, codec),
        expect_result(8, "3", codec),
      ],
      |log| assert!(!log.contains("failed unexpectedly"), "{log}"),
    );
  }
}

#[test]
fn argument_mismatch_never_enters_user_code() {
  for codec in ["cbor", "json"] {
    check_logs(
      codec,
      [
        send_call(2, "test/checked", "[0]", 0, codec),
        expect_error(2, r#"{6: 13, 7: "internal error"}"#),
        send_call(4, "test/count", "[0]", 0, codec),
        expect_result(4, "0", codec),
        send_call(6, "test/checked", "[3]", 0, codec),
        expect_result(6, "3", codec),
      ],
      |log| assert_eq!(log.matches("call failed unexpectedly").count(), 1, "{log}"),
    );
  }
}

#[test]
fn notification_conversion_failures_do_not_stop_the_lane() {
  for codec in ["cbor", "json"] {
    check_logs(
      codec,
      [
        send_notify("test/note", "[1]", codec),
        send_notify("test/note", "[2]", codec),
        send_notify("test/note", "[0]", codec),
        send_notify("test/note", "[3]", codec),
        nothing_more(),
        send_call(2, "test/count", "[0]", 0, codec),
        expect_result(2, "3", codec),
      ],
      |log| {
        assert_eq!(log.matches("notification handler returned an error").count(), 2, "{log}");
        assert_eq!(log.matches("arguments exceed conversion limits").count(), 2, "{log}");
        assert_eq!(log.matches("notification failed unexpectedly").count(), 1, "{log}");
      },
    );
  }
}

#[test]
fn return_and_detail_limits_are_faults() {
  for codec in ["cbor", "json"] {
    let mut steps = Vec::new();
    let mut stream = 2;
    for method in ["test/output", "test/detail"] {
      for value in ["[0]", "[1]", "[2]"] {
        steps.push(send_call(stream, method, value, 0, codec));
        steps.push(expect_error(stream, r#"{6: 13, 7: "internal error"}"#));
        stream += 2;
      }
    }
    steps.extend([
      send_call(stream, "test/output", "[3]", 0, codec),
      expect_result(stream, "3", codec),
      send_call(stream + 2, "test/detail", "[3]", 0, codec),
      json!({"expect": {"stream": stream + 2, "type": 20, "header": r#"{6: 5, 7: "missing"}"#, "data": "3", "codec": codec}}),
    ]);
    check_logs(codec, steps, |log| {
      assert_eq!(log.matches("call failed unexpectedly").count(), 6, "{log}")
    });
  }
}

fn check_bidi_failure(item: &str, exit: &str, expected: &str) {
  for codec in ["cbor", "json"] {
    let args = format!(r#"["{exit}"]"#);
    check_logs(
      codec,
      [
        send_call(2, "test/exchange", &args, 3, codec),
        send_item(2, item, codec),
        expect_credit(2, 1),
        expect_error(2, expected),
        send_call(4, "test/exchange", &args, 3, codec),
        send_item(4, "3", codec),
        expect_credit(4, 1),
        expect_item(4, "3", codec),
        expect_end(4),
        send_end(4),
      ],
      |log| {
        assert_eq!(
          log.matches("stream item conversion failed").count(),
          usize::from(item == "0"),
          "{log}"
        );
        assert_eq!(
          log.matches("call failed unexpectedly").count(),
          usize::from(item == "0"),
          "{log}"
        );
        assert_eq!(
          log.matches("call handler panicked").count(),
          usize::from(exit == "panic"),
          "{log}"
        );
        assert_eq!(log.matches("input panic").count(), usize::from(exit == "panic"), "{log}");
      },
    );
  }
}

#[test]
fn bidi_limits_override_end() {
  for item in ["1", "2"] {
    check_bidi_failure(item, "ignore", r#"{6: 3, 7: "item does not decode"}"#);
  }
}

#[test]
fn bidi_conversion_fault_overrides_all_exits() {
  for exit in ["ignore", "status", "propagate", "panic", "pending"] {
    check_bidi_failure("0", exit, r#"{6: 13, 7: "internal error"}"#);
  }
}

#[test]
fn ignored_input_conversion_faults_cannot_return_success() {
  for codec in ["cbor", "json"] {
    check(
      codec,
      [
        send_call(2, "test/ignore", "[]", 2, codec),
        send_item(2, "0", codec),
        expect_credit(2, 1),
        expect_error(2, r#"{6: 13, 7: "internal error"}"#),
        send_call(4, "test/ignore", "[]", 2, codec),
        send_item(4, "1", codec),
        expect_credit(4, 1),
        expect_error(4, r#"{6: 3, 7: "item does not decode"}"#),
        send_call(6, "test/ignore", "[]", 2, codec),
        send_item(6, "2", codec),
        expect_credit(6, 1),
        expect_error(6, r#"{6: 3, 7: "item does not decode"}"#),
        send_call(8, "test/ignore", "[]", 2, codec),
        send_item(8, "3", codec),
        expect_credit(8, 1),
        expect_result(8, "42", codec),
      ],
    );
  }
}

#[test]
fn outgoing_conversion_limits_allow_retry_and_propagate_as_internal() {
  for codec in ["cbor", "json"] {
    check(
      codec,
      [
        send_call(2, "test/produce", "[1]", 1, codec),
        expect_error(2, r#"{6: 13, 7: "internal error"}"#),
        send_call(4, "test/produce", "[2]", 1, codec),
        expect_error(4, r#"{6: 13, 7: "internal error"}"#),
        send_call(6, "test/recover", "[]", 1, codec),
        expect_item(6, "3", codec),
        expect_end(6),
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
