mod runner;
mod support;

use std::sync::Arc;

use pavia_proto::data::{Codec, Value};
use pavia_proto::session::Config as SessionConfig;
use pavia_server::__private::{Handler, MethodEntry, register_server_method};
use pavia_server::service::Services;
use runner::steps::{MAX_CALLS_ONE, expect_error, expect_result, nothing_more, script, send_call, send_call_within};
use runner::{Script, Verdict, served};
use serde_json::{Value as Json, json};
use tokio::sync::Notify;

fn play(codec: &str, limits: &str, steps: impl IntoIterator<Item = Json>) {
  let mut methods = Services::new();
  register_server_method(
    &mut methods,
    "test/wait",
    MethodEntry::call(Handler::new(0, |_| std::future::pending::<Value>())),
  )
  .unwrap();
  register_server_method(
    &mut methods,
    "test/done",
    MethodEntry::call(served::releases(Arc::new(Notify::new()))),
  )
  .unwrap();
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  if limits == MAX_CALLS_ONE {
    config.max_calls = 1;
  }
  let script = Script::parse(&json!({
    "id": format!("deadlines-{codec}"), "spec": ["8.6"], "note": "", "binding": "ws", "codec": codec,
    "steps": script(codec, limits, steps),
  }))
  .unwrap();
  assert_eq!(
    served::play(&script, config, Arc::new(methods)),
    Ok(Verdict::Passed),
    "{codec}"
  );
}

#[test]
fn stops_a_pending_call_at_its_deadline() {
  for codec in ["cbor", "json"] {
    play(
      codec,
      "",
      [
        send_call_within(2, "test/wait", 100, codec),
        json!({"expect_nothing_within": {"ms": 90}}),
        expect_error(2, r#"{6: 4, 7: "deadline exceeded"}"#),
        nothing_more(),
      ],
    );
  }
}

#[test]
fn sends_no_error_after_a_result() {
  for codec in ["cbor", "json"] {
    play(
      codec,
      "",
      [
        send_call_within(2, "test/done", 1_000, codec),
        expect_result(2, "null", codec),
        json!({"expect_nothing_within": {"ms": 1500}}),
      ],
    );
  }
}

#[test]
fn accepts_a_call_after_expiry_with_one_slot() {
  for codec in ["cbor", "json"] {
    play(
      codec,
      MAX_CALLS_ONE,
      [
        send_call_within(2, "test/wait", 100, codec),
        expect_error(2, r#"{6: 4, 7: "deadline exceeded"}"#),
        send_call(4, "test/done", "[]", 0, codec),
        expect_result(4, "null", codec),
        nothing_more(),
      ],
    );
  }
}
