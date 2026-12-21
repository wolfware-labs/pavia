//! Pre-dispatch refusals carry nx (§8.4). A handler's own error never does, even with the same status.

mod runner;
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pavia_proto::data::{Codec, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::__private::{Handler, MethodEntry, register_server_method};
use pavia_server::auth::{AllowAll, Authenticator, Authorizer, Decision, MethodRequest, Permissive, Principal};
use pavia_server::methods::StatusError;
use pavia_server::service::Services;
use runner::steps::{MAX_CALLS_ONE, expect_error, expect_result, script, send_call, send_call_within, send_cancel};
use runner::{Script, Verdict, served};
use serde_json::{Value as Json, json};
use support::TestUser;

#[test]
fn answers_a_handler_resource_exhausted_without_nx() {
  check_call("test/busy", 0, r#"{6: 8, 7: "busy"}"#);
}

#[test]
fn answers_a_handler_invalid_argument_without_nx() {
  check_call("test/invalid", 0, r#"{6: 3, 7: "bad input"}"#);
}

fn methods() -> Arc<Services> {
  let mut methods = Services::new();
  for (name, code, msg) in [
    ("test/busy", StatusCode::ResourceExhausted, "busy"),
    ("test/invalid", StatusCode::InvalidArgument, "bad input"),
  ] {
    let status = ErrorStatus::try_from(code).unwrap();
    let handler = Handler::fallible(0, move |_| async move {
      Err(StatusError::new(status, msg).without_detail().into())
    });
    register_server_method(&mut methods, name, MethodEntry::call(handler)).unwrap();
  }
  register_server_method(
    &mut methods,
    "test/one",
    MethodEntry::call(Handler::new(1, |_| async { Value::Null })),
  )
  .unwrap();
  register_server_method(
    &mut methods,
    "test/wait",
    MethodEntry::call(Handler::new(0, |_| std::future::pending::<Value>())),
  )
  .unwrap();
  register_server_method(
    &mut methods,
    "test/crash",
    MethodEntry::call(Handler::new(0, |_| async { panic!("handler failed") })),
  )
  .unwrap();
  register_server_method(
    &mut methods,
    "docs/delete",
    MethodEntry::call(Handler::new(1, |_| async { Value::Null })),
  )
  .unwrap();
  Arc::new(methods)
}

fn play(
  codec: &str,
  limits: &str,
  steps: impl IntoIterator<Item = Json>,
  authenticator: impl Authenticator + 'static,
  authorizer: impl Authorizer + 'static,
) {
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  if limits == MAX_CALLS_ONE {
    config.max_calls = 1;
  }
  let script = Script::parse(&json!({
    "id": format!("nx-{codec}"), "spec": ["8.4"], "note": "", "binding": "ws", "codec": codec,
    "steps": script(codec, limits, steps),
  }))
  .unwrap();
  assert_eq!(
    served::play_with(&script, config, methods(), authenticator, Arc::new(authorizer)),
    Ok(Verdict::Passed),
    "{codec}"
  );
}

fn check_call(method: &str, shape: u64, header: &str) {
  for codec in ["cbor", "json"] {
    play(
      codec,
      "",
      [send_call(2, method, "[]", shape, codec), expect_error(2, header)],
      Permissive,
      AllowAll,
    );
  }
}

#[test]
fn refuses_an_unknown_method_with_nx() {
  check_call("test/missing", 0, r#"{6: 12, 7: "unknown method", 45: true}"#);
}

#[test]
fn refuses_a_shape_mismatch_with_nx() {
  check_call("test/one", 1, r#"{6: 3, 7: "shape does not match the method", 45: true}"#);
}

#[test]
fn refuses_the_wrong_argument_count_with_nx() {
  check_call("test/one", 0, r#"{6: 3, 7: "expected 1 arguments, got 0", 45: true}"#);
}

#[derive(Clone)]
struct Documents {
  expected: Value,
  checks: Arc<AtomicUsize>,
}

type Authorization = Result<Decision, Box<dyn std::error::Error + Send + Sync>>;

impl Authorizer for Documents {
  async fn authorize(&self, request: &MethodRequest<'_>) -> Authorization {
    self.checks.fetch_add(1, Ordering::SeqCst);
    assert_eq!(request.arguments(), std::slice::from_ref(&self.expected));
    Ok(
      if request.method().as_str() == "docs/delete" && request.principal().user() == Some("alice") {
        Decision::Allow
      } else {
        Decision::Deny
      },
    )
  }
}

#[test]
fn authorizes_delete_after_validation() {
  for codec in ["cbor", "json"] {
    for (principal, response) in [
      (
        Principal::for_user("bob"),
        expect_error(4, r#"{6: 7, 7: "not allowed to call this method", 45: true}"#),
      ),
      (
        Principal::anonymous(),
        expect_error(4, r#"{6: 16, 7: "not allowed to call this method", 45: true}"#),
      ),
      (Principal::for_user("alice"), expect_result(4, "null", codec)),
    ] {
      let policy = Documents {
        expected: if codec == "cbor" {
          Value::Bytes(vec![b'a'])
        } else {
          Value::Text("a".into())
        },
        checks: Arc::default(),
      };
      let value = if codec == "cbor" { "[h'61']" } else { r#"["a"]"# };
      play(
        codec,
        "",
        [
          send_call(2, "docs/delete", "[]", 0, codec),
          expect_error(2, r#"{6: 3, 7: "expected 1 arguments, got 0", 45: true}"#),
          send_call(4, "docs/delete", value, 0, codec),
          response,
        ],
        TestUser::Fixed(principal),
        policy.clone(),
      );
      assert_eq!(policy.checks.load(Ordering::SeqCst), 2);
    }
  }
}

struct DenyAll;

impl Authorizer for DenyAll {
  async fn authorize(&self, _: &MethodRequest<'_>) -> Authorization {
    Ok(Decision::Deny)
  }
}

#[test]
fn refuses_an_anonymous_caller_with_nx() {
  for codec in ["cbor", "json"] {
    let error = expect_error(2, r#"{6: 16, 7: "not allowed to call this method", 45: true}"#);
    play(
      codec,
      "",
      [send_call(2, "test/busy", "[]", 0, codec), error],
      Permissive,
      DenyAll,
    );
  }
}

#[test]
fn refuses_an_authenticated_caller_with_nx() {
  for codec in ["cbor", "json"] {
    let error = expect_error(2, r#"{6: 7, 7: "not allowed to call this method", 45: true}"#);
    play(
      codec,
      "",
      [send_call(2, "test/busy", "[]", 0, codec), error],
      TestUser::Fixed(Principal::for_user("u-1")),
      DenyAll,
    );
  }
}

#[test]
fn refuses_a_call_beyond_max_calls_with_nx() {
  for codec in ["cbor", "json"] {
    play(
      codec,
      MAX_CALLS_ONE,
      [
        send_call(2, "test/wait", "[]", 0, codec),
        send_call(4, "test/busy", "[]", 0, codec),
        expect_error(4, r#"{6: 8, 7: "too many open calls", 45: true}"#),
        send_cancel(2),
        expect_error(2, r#"{6: 1, 7: "cancelled"}"#),
      ],
      Permissive,
      AllowAll,
    );
  }
}

#[derive(Clone, Copy)]
struct Panics;

impl Authorizer for Panics {
  async fn authorize(&self, _: &MethodRequest<'_>) -> Authorization {
    panic!("authorizer failed")
  }
}

#[derive(Clone, Copy)]
struct PanicsBeforeFuture;

impl Authorizer for PanicsBeforeFuture {
  fn authorize(&self, request: &MethodRequest<'_>) -> impl Future<Output = Authorization> + Send {
    assert_ne!(request.method().as_str(), "test/busy", "authorizer failed");
    std::future::ready(Ok(Decision::Allow))
  }
}

fn check_authorizer_panic(authorizer: impl Authorizer + Copy + 'static) {
  for codec in ["cbor", "json"] {
    let error = expect_error(2, r#"{6: 13, 7: "internal error", 45: true}"#);
    play(
      codec,
      "",
      [send_call(2, "test/busy", "[]", 0, codec), error],
      Permissive,
      authorizer,
    );
  }
}

#[test]
fn answers_an_authorizer_panic_with_nx() {
  check_authorizer_panic(Panics);
}

#[test]
fn answers_a_synchronous_authorizer_panic_with_nx() {
  check_authorizer_panic(PanicsBeforeFuture);
}

#[test]
fn answers_a_handler_panic_without_nx() {
  check_call("test/crash", 0, r#"{6: 13, 7: "internal error"}"#);
}

#[test]
fn answers_an_expired_call_without_nx() {
  for codec in ["cbor", "json"] {
    play(
      codec,
      "",
      [
        send_call_within(2, "test/wait", 100, codec),
        expect_error(2, r#"{6: 4, 7: "deadline exceeded"}"#),
      ],
      Permissive,
      AllowAll,
    );
  }
}

#[test]
fn answers_a_cancelled_call_without_nx() {
  for codec in ["cbor", "json"] {
    play(
      codec,
      "",
      [
        send_call(2, "test/wait", "[]", 0, codec),
        send_cancel(2),
        expect_error(2, r#"{6: 1, 7: "cancelled"}"#),
      ],
      Permissive,
      AllowAll,
    );
  }
}
