//! WebSocket scripts for panic isolation (§8.4). With both CBOR and JSON, a panic ends
//! the affected call with an internal error and leaves the session able to serve other calls.

mod runner;
mod support;

use std::sync::Arc;

use pavia_proto::data::{Codec, Value};
use pavia_proto::session::Config as SessionConfig;
use pavia_server::methods::{Handler, MethodEntry, MethodRegistry};
use runner::steps::{expect_error, expect_result, handshake, send_call};
use runner::{Script, Verdict, served};
use serde_json::json;

fn methods() -> Arc<MethodRegistry<Handler>> {
  let mut methods = MethodRegistry::new();
  methods
    .register_server_method(
      "test/panic",
      MethodEntry::call(Handler::new(0, |_| async { panic!("handler failed") })),
    )
    .unwrap();
  methods
    .register_server_method(
      "chat/send",
      MethodEntry::call(Handler::new(0, |_| async { Value::Unsigned(42) })),
    )
    .unwrap();
  Arc::new(methods)
}

fn play(count: u64, max_calls: u64, reconnect: bool) {
  for codec in ["cbor", "json"] {
    let mut config = SessionConfig::default();
    config.codecs = vec![Codec::Cbor, Codec::Json];
    config.max_calls = max_calls;
    let mut steps = handshake(codec, &["calls"], "");
    for i in 0..count {
      let stream = 2 + 4 * i;
      steps.extend([
        send_call(stream, "test/panic", "[]", 0, codec),
        expect_error(stream, r#"{6: 13, 7: "internal error"}"#),
        send_call(stream + 2, "chat/send", "[]", 0, codec),
        expect_result(stream + 2, "42", codec),
      ]);
    }
    if reconnect {
      steps.push(json!({"close_transport": {}}));
      steps.extend(handshake(codec, &["calls"], ""));
      steps.push(send_call(2, "chat/send", "[]", 0, codec));
      steps.push(expect_result(2, "42", codec));
    }
    let script = Script::parse(&json!({
      "id": format!("panics-{codec}-{count}-{max_calls}"), "spec": ["8.4"], "note": "", "binding": "ws", "codec": codec,
      "steps": steps,
    }))
    .unwrap();
    assert_eq!(served::play(&script, config, methods()), Ok(Verdict::Passed));
  }
}

#[test]
fn panic_isolation_keeps_the_session_serving() {
  play(1, 100, false);
}

#[test]
fn panic_isolation_survives_a_hundred_panics_and_a_reconnect() {
  play(100, 100, true);
}

#[test]
fn panic_isolation_frees_the_only_call_slot() {
  play(1, 1, false);
}
