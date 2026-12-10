mod runner;
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use pavia_proto::data::{Codec, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{Handler, MethodEntry, MethodRegistry, StatusError};
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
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

fn methods() -> Arc<MethodRegistry<Handler>> {
  let mut methods = MethodRegistry::new();
  methods
    .register_server_method("users/get", MethodEntry::call(not_found()))
    .unwrap();
  methods
    .register_server_method(
      "users/find",
      MethodEntry::call(not_found()).error::<BTreeMap<String, String>>(),
    )
    .unwrap();
  Arc::new(methods)
}

fn run(codec: &str, steps: Vec<serde_json::Value>) -> Verdict {
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  let config = config.validate().unwrap();
  let methods = methods();
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let methods = Arc::clone(&methods);
    async move {
      session::run(transport, &Registry::new(), &methods, &Permissive, &Arc::new(AllowAll)).await;
    }
  });
  let script = Script::parse(&json!({
    "id": format!("error-data-{codec}"), "spec": ["8.4"], "note": "", "binding": "ws", "codec": codec,
    "steps": steps,
  }))
  .unwrap();
  runner::run_in_both_modes(&script, endpoint).unwrap()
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
