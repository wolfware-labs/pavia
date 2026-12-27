mod runner;
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use pavia_proto::data::{Codec, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::__private::{Handler, MethodEntry, register_server_method};
use pavia_server::methods::StatusError;
use pavia_server::service::Services;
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
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  let script = Script::parse(&json!({
    "id": format!("error-data-{codec}"), "spec": ["8.4"], "note": "", "binding": "ws", "codec": codec,
    "steps": steps,
  }))
  .unwrap();
  served::play(&script, config, methods()).unwrap()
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
