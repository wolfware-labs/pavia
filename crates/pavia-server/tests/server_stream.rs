//! Server-stream calls (§8.3) played as scripts against `session::run`, in the cbor and json codecs:
//! a handler's items go out as ITEM in order and its return ends the call with END or ERROR.

mod runner;
mod support;

use std::sync::Arc;

use pavia_proto::data::{Codec, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::{Config as SessionConfig, ItemRefused};
use pavia_proto::stream::Shape;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{Handler, HandlerError, ItemError, MethodEntry, MethodRegistry, StatusError, Yields};
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
use runner::{Script, Verdict};
use serde_json::json;

const LARGE_ITEM: usize = 65_536;

fn feed<F, Fut>(run: F) -> MethodEntry<Handler>
where
  F: Fn(Yields) -> Fut + Send + Sync + 'static,
  Fut: Future<Output = Result<(), HandlerError>> + Send + 'static,
{
  let handler = Handler::server_stream(0, move |_, yields, _| run(yields));
  MethodEntry::call(handler).with_shape(Shape::ServerStream).yields::<u64>()
}

async fn three(mut yields: Yields) -> Result<(), HandlerError> {
  for item in 1..=3 {
    yields.send(Value::Unsigned(item)).await?;
  }
  Ok(())
}

async fn fails(mut yields: Yields) -> Result<(), HandlerError> {
  for item in 1..=2 {
    yields.send(Value::Unsigned(item)).await?;
  }
  let code = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
  Err(StatusError::new(code, "no such feed").into())
}

async fn deep(mut yields: Yields) -> Result<(), HandlerError> {
  let deep = (0..17).fold(Value::Null, |item, _| Value::Array(vec![item]));
  let refused = matches!(yields.send(deep).await, Err(ItemError::Encode(_)));
  yields
    .send(Value::Text(if refused { "after" } else { "sent" }.into()))
    .await?;
  Ok(())
}

async fn large(mut yields: Yields) -> Result<(), HandlerError> {
  let large = yields.send(Value::Text("x".repeat(LARGE_ITEM))).await;
  let refused = matches!(large, Err(ItemError::Refused(ItemRefused::TooLarge { .. })));
  yields
    .send(Value::Text(if refused { "small" } else { "sent" }.into()))
    .await?;
  Ok(())
}

async fn forever(mut yields: Yields) -> Result<(), HandlerError> {
  yields.send(Value::Unsigned(1)).await?;
  std::future::pending().await
}

fn methods() -> Arc<MethodRegistry<Handler>> {
  let mut methods = MethodRegistry::new();
  let entries = [
    ("feed/three", feed(three)),
    ("feed/fails", feed(fails)),
    ("feed/empty", feed(|_| async { Ok(()) })),
    ("feed/deep", feed(deep)),
    ("feed/large", feed(large)),
    ("feed/forever", feed(forever)),
    (
      "feed/upload",
      MethodEntry::call(Handler::new(0, |_| async { Value::Null }))
        .with_shape(Shape::ClientStream)
        .accepts::<u64>(),
    ),
  ];
  for (name, entry) in entries {
    methods.register_server_method(name, entry).unwrap();
  }
  Arc::new(methods)
}

fn run(codec: &str, max_calls: u64, steps: Vec<serde_json::Value>) -> Verdict {
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  config.max_calls = max_calls;
  let config = config.validate().unwrap();
  let methods = methods();
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let methods = Arc::clone(&methods);
    async move {
      session::run(transport, &Registry::new(), &methods, &Permissive, &Arc::new(AllowAll)).await;
    }
  });
  let script = Script::parse(&json!({
    "id": format!("server-stream-{codec}"), "spec": ["8.3"], "note": "", "binding": "ws", "codec": codec,
    "steps": steps,
  }))
  .unwrap();
  runner::run_in_both_modes(&script, endpoint).unwrap()
}

fn handshake(codec: &str, limits: &str) -> Vec<serde_json::Value> {
  let header = format!("{{14: [1], 16: [\"{codec}\"], 18: [\"calls\", \"streams\"]{limits}}}");
  vec![
    json!({"send": {"stream": 0, "type": 1, "header": header, "data": null}}),
    json!({"expect": {"stream": 0, "type": 2, "header": "{...}", "data": null}}),
  ]
}

fn call(stream: u64, method: &str, codec: &str) -> serde_json::Value {
  shaped_call(stream, method, 1, codec)
}

fn shaped_call(stream: u64, method: &str, shape: u64, codec: &str) -> serde_json::Value {
  json!({"send": {
    "stream": stream, "type": 16, "header": format!("{{2: \"{method}\", 5: {shape}}}"), "data": "[]", "codec": codec,
  }})
}

fn item(stream: u64, data: &str, codec: &str) -> serde_json::Value {
  json!({"expect": {"stream": stream, "type": 17, "header": null, "data": data, "codec": codec}})
}

fn end(stream: u64) -> serde_json::Value {
  json!({"expect": {"stream": stream, "type": 18, "header": null, "data": null}})
}

fn error(stream: u64, header: &str) -> serde_json::Value {
  json!({"expect": {"stream": stream, "type": 20, "header": header, "data": null}})
}

fn nothing_more() -> serde_json::Value {
  json!({"expect_nothing_within": {"ms": 200}})
}

fn script(codec: &str, limits: &str, steps: impl IntoIterator<Item = serde_json::Value>) -> Vec<serde_json::Value> {
  let mut all = handshake(codec, limits);
  all.extend(steps);
  all
}

#[test]
fn sends_each_item_then_end() {
  for codec in ["cbor", "json"] {
    let steps = script(
      codec,
      "",
      [
        call(2, "feed/three", codec),
        item(2, "1", codec),
        item(2, "2", codec),
        item(2, "3", codec),
        end(2),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn ends_with_the_handler_error_after_the_items_it_sent() {
  for codec in ["cbor", "json"] {
    let steps = script(
      codec,
      "",
      [
        call(2, "feed/fails", codec),
        item(2, "1", codec),
        item(2, "2", codec),
        error(2, "{6: 5, 7: \"no such feed\"}"),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn ends_an_empty_stream_with_end_alone() {
  for codec in ["cbor", "json"] {
    let steps = script(codec, "", [call(2, "feed/empty", codec), end(2), nothing_more()]);
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn frees_the_call_slot_at_end() {
  for codec in ["cbor", "json"] {
    let steps = script(
      codec,
      "",
      [
        call(2, "feed/empty", codec),
        end(2),
        call(4, "feed/three", codec),
        item(4, "1", codec),
        item(4, "2", codec),
        item(4, "3", codec),
        end(4),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn sends_nothing_for_an_item_that_does_not_encode_and_goes_on() {
  for codec in ["cbor", "json"] {
    let steps = script(
      codec,
      "",
      [
        call(2, "feed/deep", codec),
        item(2, "\"after\"", codec),
        end(2),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn sends_nothing_for_an_item_above_the_client_max_frame_and_goes_on() {
  for codec in ["cbor", "json"] {
    let steps = script(
      codec,
      ", 21: {49: 65536}",
      [
        call(2, "feed/large", codec),
        item(2, "\"small\"", codec),
        end(2),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn answers_a_cancel_after_the_first_item_with_cancelled_and_nothing_after() {
  for codec in ["cbor", "json"] {
    let steps = script(
      codec,
      "",
      [
        call(2, "feed/forever", codec),
        item(2, "1", codec),
        json!({"send": {"stream": 2, "type": 21, "header": null, "data": null}}),
        error(2, "{6: 1, 7: \"cancelled\"}"),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn answers_a_client_stream_call_unimplemented_ignores_its_items_and_serves_the_next_call() {
  for codec in ["cbor", "json"] {
    let steps = script(
      codec,
      "",
      [
        shaped_call(2, "feed/upload", 2, codec),
        error(2, "{6: 12, 7: \"the handler does not serve client_stream calls\", 45: true}"),
        json!({"send": {"stream": 2, "type": 17, "header": null, "data": "1", "codec": codec}}),
        call(4, "feed/three", codec),
        item(4, "1", codec),
        item(4, "2", codec),
        item(4, "3", codec),
        end(4),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}
