//! WebSocket scripts for panic isolation (§8.4). With both CBOR and JSON, a panic ends
//! the affected call with an internal error and leaves the session able to serve other calls.

mod runner;
mod support;

use std::sync::Arc;
use std::time::Duration;

use pavia_proto::data::{Codec, Value};
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::stream::Shape;
use pavia_server::__private::{Accepts, Handler, MethodEntry, Yields, register_server_method};
use pavia_server::methods::HandlerError;
use pavia_server::service::Services;
use runner::steps::{
  self, WINDOW_64_KIB, expect_credit, expect_error, expect_item, expect_result, handshake, nothing_more, send_call,
  send_cancel, send_credit, send_end, send_item,
};
use runner::{Script, Verdict, served};
use serde_json::json;

const INTERNAL: &str = r#"{6: 13, 7: "internal error"}"#;

fn window_item(marker: u8) -> String {
  char::from(b'a' + marker).to_string().repeat(16_381)
}

fn methods() -> Arc<Services> {
  let mut methods = Services::new();
  let feed_panics = Handler::server_stream(0, |_, mut yields: Yields, _| async move {
    yields.send(Value::Unsigned(1)).await?;
    yields.send(Value::Unsigned(2)).await?;
    yields.send(Value::Unsigned(3)).await?;
    panic!("feed panicked after three items")
  });
  register_server_method(
    &mut methods,
    "test/feed_panics",
    MethodEntry::call(feed_panics).with_shape(Shape::ServerStream).yields::<u64>(),
  )
  .unwrap();
  let parked = Handler::server_stream(0, |_, mut yields: Yields, _| async move {
    for marker in 0..4 {
      yields.send(Value::Text(window_item(marker))).await?;
    }
    let waited = tokio::time::timeout(Duration::from_millis(100), yields.send(Value::Text(window_item(4)))).await;
    if waited.is_err() {
      panic!("panicked while an item waited for credit");
    }
    Ok::<(), HandlerError<Value>>(())
  });
  register_server_method(
    &mut methods,
    "test/parked_panics",
    MethodEntry::call(parked).with_shape(Shape::ServerStream).yields::<String>(),
  )
  .unwrap();
  let upload = Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
    if accepts.next().await?.is_some() {
      panic!("upload panicked after one item");
    }
    Ok::<Value, HandlerError<Value>>(Value::Null)
  });
  register_server_method(
    &mut methods,
    "test/upload_panics",
    MethodEntry::call(upload)
      .with_shape(Shape::ClientStream)
      .accepts::<u64>()
      .returns::<u64>(),
  )
  .unwrap();
  let bidi = Handler::bidi(0, |_, mut yields: Yields, mut accepts: Accepts, _| async move {
    if let Some(item) = accepts.next().await? {
      yields.send(item).await?;
    }
    if accepts.next().await?.is_some() {
      panic!("bidi panicked after one echo");
    }
    Ok::<(), HandlerError<Value>>(())
  });
  register_server_method(
    &mut methods,
    "test/bidi_panics",
    MethodEntry::call(bidi)
      .with_shape(Shape::Bidirectional)
      .accepts::<u64>()
      .yields::<u64>(),
  )
  .unwrap();
  let forever = Handler::server_stream(0, |_, mut yields: Yields, _| async move {
    yields.send(Value::Unsigned(1)).await?;
    std::future::pending::<()>().await;
    Ok::<(), HandlerError<Value>>(())
  });
  register_server_method(
    &mut methods,
    "test/forever",
    MethodEntry::call(forever).with_shape(Shape::ServerStream).yields::<u64>(),
  )
  .unwrap();
  register_server_method(
    &mut methods,
    "test/panic",
    MethodEntry::call(Handler::new(0, |_| async { panic!("handler failed") })),
  )
  .unwrap();
  register_server_method(
    &mut methods,
    "chat/send",
    MethodEntry::call(Handler::new(0, |_| async { Value::Unsigned(42) })),
  )
  .unwrap();
  Arc::new(methods)
}

fn run(codec: &str, max_calls: u64, steps: Vec<serde_json::Value>) -> Verdict {
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  config.max_calls = max_calls;
  let script = Script::parse(&json!({
    "id": format!("panics-{codec}-{max_calls}"), "spec": ["8.4"], "note": "", "binding": "ws", "codec": codec,
    "steps": steps,
  }))
  .unwrap();
  served::play(&script, config, methods()).unwrap()
}

fn play(count: u64, max_calls: u64, reconnect: bool) {
  for codec in ["cbor", "json"] {
    let mut steps = handshake(codec, &["calls"], "");
    for i in 0..count {
      let stream = 2 + 4 * i;
      steps.extend([
        send_call(stream, "test/panic", "[]", 0, codec),
        expect_error(stream, INTERNAL),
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
    assert_eq!(run(codec, max_calls, steps), Verdict::Passed, "{codec}");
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

#[test]
fn server_stream_panic_after_items_answers_internal_and_frees_the_slot() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "test/feed_panics", "[]", 1, codec),
        expect_item(2, "1", codec),
        expect_item(2, "2", codec),
        expect_item(2, "3", codec),
        expect_error(2, INTERNAL),
        send_call(4, "chat/send", "[]", 0, codec),
        expect_result(4, "42", codec),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn server_stream_panic_with_a_parked_item_sends_nothing_after_internal() {
  for codec in ["cbor", "json"] {
    let mut steps = vec![send_call(2, "test/parked_panics", "[]", 1, codec)];
    steps.extend((0..4).map(|marker| expect_item(2, &format!("\"{}\"", window_item(marker)), codec)));
    steps.extend([
      expect_error(2, INTERNAL),
      send_credit(2, 65_536),
      send_call(4, "chat/send", "[]", 0, codec),
      expect_result(4, "42", codec),
      nothing_more(),
    ]);
    assert_eq!(
      run(codec, 1, steps::script(codec, WINDOW_64_KIB, steps)),
      Verdict::Passed,
      "{codec}"
    );
  }
}

#[test]
fn client_stream_panic_answers_internal_and_frees_the_slot() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "test/upload_panics", "[]", 2, codec),
        send_item(2, "1", codec),
        expect_credit(2, 1),
        expect_error(2, INTERNAL),
        send_item(2, "2", codec),
        send_end(2),
        send_call(4, "chat/send", "[]", 0, codec),
        expect_result(4, "42", codec),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn bidi_panic_answers_internal_and_frees_the_slot() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "test/bidi_panics", "[]", 3, codec),
        send_item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_item(2, "2", codec),
        expect_credit(2, 1),
        expect_error(2, INTERNAL),
        send_end(2),
        send_call(4, "chat/send", "[]", 0, codec),
        expect_result(4, "42", codec),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn unary_panic_leaves_an_open_stream_call_running() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "test/forever", "[]", 1, codec),
        expect_item(2, "1", codec),
        send_call(4, "test/panic", "[]", 0, codec),
        expect_error(4, INTERNAL),
        send_cancel(2),
        expect_error(2, r#"{6: 1, 7: "cancelled"}"#),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}
