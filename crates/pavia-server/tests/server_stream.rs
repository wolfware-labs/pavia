//! Server-stream calls (§8.3) played as scripts against `session::run`, in the cbor and json codecs:
//! a handler's items go out as ITEM in order and its return ends the call with END or ERROR.

mod runner;
mod support;

use std::sync::Arc;
use std::time::Duration;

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
use tokio::sync::Notify;

const LARGE_ITEM: usize = 65_536;
const SIXTEEN_KIB: usize = 16_381;
const THIRTY_TWO_KIB: usize = 32_765;
const LARGEST_FRAMABLE: usize = 131_066;
const ABOVE_MAX_FRAME: usize = 131_067;
const ONE_KIB: usize = 1_021;
const WINDOW_64_KIB: &str = ", 21: {40: 65536, 49: 65536}";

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

fn blob(marker: u8, length: usize) -> Value {
  let mut bytes = vec![0; length];
  bytes[0] = marker;
  Value::Bytes(bytes)
}

async fn sixteens(mut yields: Yields) -> Result<(), HandlerError> {
  for marker in 0..8 {
    yields.send(blob(marker, SIXTEEN_KIB)).await?;
  }
  Ok(())
}

async fn edges(mut yields: Yields) -> Result<(), HandlerError> {
  yields.send(blob(0, SIXTEEN_KIB)).await?;
  yields.send(blob(1, LARGEST_FRAMABLE)).await?;
  let above = yields.send(blob(2, ABOVE_MAX_FRAME)).await;
  let refused = matches!(above, Err(ItemError::Refused(ItemRefused::TooLarge { .. })));
  yields.send(blob(u8::from(refused), ONE_KIB)).await?;
  Ok(())
}

async fn abandon(yields: &mut Yields, item: Value, abandoned: &Notify) {
  tokio::select! {
    _ = yields.send(item) => {}
    () = tokio::time::sleep(Duration::from_millis(50)) => {}
  }
  abandoned.notify_one();
}

fn impatient(release: Arc<Notify>, abandoned: Arc<Notify>) -> MethodEntry<Handler> {
  feed(move |mut yields| {
    let release = Arc::clone(&release);
    let abandoned = Arc::clone(&abandoned);
    async move {
      for marker in 0..4 {
        yields.send(blob(marker, SIXTEEN_KIB)).await?;
      }
      abandon(&mut yields, blob(4, SIXTEEN_KIB), &abandoned).await;
      release.notified().await;
      Ok(())
    }
  })
}

fn retries(abandoned: Arc<Notify>) -> MethodEntry<Handler> {
  feed(move |mut yields| {
    let abandoned = Arc::clone(&abandoned);
    async move {
      for marker in 0..4 {
        yields.send(blob(marker, SIXTEEN_KIB)).await?;
      }
      abandon(&mut yields, blob(4, SIXTEEN_KIB), &abandoned).await;
      yields.send(blob(5, SIXTEEN_KIB)).await?;
      Ok(())
    }
  })
}

fn settles_for_less(release: Arc<Notify>, abandoned: Arc<Notify>) -> MethodEntry<Handler> {
  feed(move |mut yields| {
    let release = Arc::clone(&release);
    let abandoned = Arc::clone(&abandoned);
    async move {
      for marker in 0..3 {
        yields.send(blob(marker, SIXTEEN_KIB)).await?;
      }
      tokio::select! {
        _ = yields.send(blob(3, THIRTY_TWO_KIB)) => {}
        () = tokio::time::sleep(Duration::from_millis(50)) => {}
      }
      yields.send(blob(4, ONE_KIB)).await?;
      abandoned.notify_one();
      release.notified().await;
      Ok(())
    }
  })
}

fn waits_for(signal: Arc<Notify>) -> MethodEntry<Handler> {
  MethodEntry::call(Handler::new(0, move |_| {
    let signal = Arc::clone(&signal);
    async move {
      signal.notified().await;
      Value::Null
    }
  }))
}

fn methods() -> Arc<MethodRegistry<Handler>> {
  let release = Arc::new(Notify::new());
  let releasing = Arc::clone(&release);
  let abandoned = Arc::new(Notify::new());
  let mut methods = MethodRegistry::new();
  let entries = [
    ("feed/three", feed(three)),
    ("feed/fails", feed(fails)),
    ("feed/empty", feed(|_| async { Ok(()) })),
    ("feed/deep", feed(deep)),
    ("feed/large", feed(large)),
    ("feed/forever", feed(forever)),
    ("feed/sixteens", feed(sixteens)),
    ("feed/edges", feed(edges)),
    ("feed/impatient", impatient(Arc::clone(&release), Arc::clone(&abandoned))),
    ("feed/settles", settles_for_less(release, Arc::clone(&abandoned))),
    ("feed/retries", retries(Arc::clone(&abandoned))),
    ("feed/abandoned", waits_for(abandoned)),
    (
      "feed/release",
      MethodEntry::call(Handler::new(0, move |_| {
        releasing.notify_one();
        async { Value::Null }
      })),
    ),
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

fn null_result(stream: u64) -> serde_json::Value {
  json!({"expect": {"stream": stream, "type": 19, "header": null, "data": "null"}})
}

fn error(stream: u64, header: &str) -> serde_json::Value {
  json!({"expect": {"stream": stream, "type": 20, "header": header, "data": null}})
}

fn blob_item(stream: u64, marker: u8, length: usize) -> serde_json::Value {
  let Value::Bytes(bytes) = blob(marker, length) else {
    unreachable!("blob makes a byte string");
  };
  let mut data = Vec::new();
  ciborium::into_writer(&ciborium::Value::Bytes(bytes), &mut data).unwrap();
  let data_hex: String = data.iter().map(|byte| format!("{byte:02x}")).collect();
  json!({"expect": {"stream": stream, "type": 17, "header": null, "data": null, "data_hex": data_hex}})
}

fn credit(stream: u64, credit: u64) -> serde_json::Value {
  json!({"send": {"stream": stream, "type": 22, "header": format!("{{25: {credit}}}"), "data": null}})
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

#[test]
fn waits_for_credit_after_the_initial_window_and_sends_one_item_per_grant() {
  let mut steps = vec![call(2, "feed/sixteens", "cbor")];
  steps.extend((0..4).map(|marker| blob_item(2, marker, SIXTEEN_KIB)));
  steps.extend([
    nothing_more(),
    credit(2, 16_384),
    blob_item(2, 4, SIXTEEN_KIB),
    nothing_more(),
  ]);
  assert_eq!(run("cbor", 100, script("cbor", WINDOW_64_KIB, steps)), Verdict::Passed);
}

#[test]
fn sends_the_largest_framable_item_once_credit_covers_it_and_spends_none_on_one_too_large() {
  let steps = [
    call(2, "feed/edges", "cbor"),
    blob_item(2, 0, SIXTEEN_KIB),
    nothing_more(),
    credit(2, 16_384),
    blob_item(2, 1, LARGEST_FRAMABLE),
    nothing_more(),
    credit(2, 1_024),
    blob_item(2, 1, ONE_KIB),
    end(2),
    nothing_more(),
  ];
  assert_eq!(
    run("cbor", 100, script("cbor", ", 21: {40: 65536, 49: 131072}", steps)),
    Verdict::Passed
  );
}

#[test]
fn answers_a_cancel_while_an_item_waits_for_credit_with_cancelled_and_nothing_after() {
  let mut steps = vec![call(2, "feed/sixteens", "cbor")];
  steps.extend((0..4).map(|marker| blob_item(2, marker, SIXTEEN_KIB)));
  steps.extend([
    json!({"send": {"stream": 2, "type": 21, "header": null, "data": null}}),
    error(2, "{6: 1, 7: \"cancelled\"}"),
    nothing_more(),
  ]);
  assert_eq!(run("cbor", 100, script("cbor", WINDOW_64_KIB, steps)), Verdict::Passed);
}

#[test]
fn drops_an_item_whose_send_was_dropped_while_it_waited_for_credit() {
  let mut steps = vec![call(2, "feed/impatient", "cbor")];
  steps.extend((0..4).map(|marker| blob_item(2, marker, SIXTEEN_KIB)));
  steps.extend([
    shaped_call(4, "feed/abandoned", 0, "cbor"),
    null_result(4),
    credit(2, 16_384),
    nothing_more(),
    shaped_call(6, "feed/release", 0, "cbor"),
    null_result(6),
    end(2),
    nothing_more(),
  ]);
  assert_eq!(run("cbor", 100, script("cbor", WINDOW_64_KIB, steps)), Verdict::Passed);
}

#[test]
fn never_sends_an_abandoned_item_after_a_smaller_one_that_fit_the_credit_left() {
  let mut steps = vec![call(2, "feed/settles", "cbor")];
  steps.extend((0..3).map(|marker| blob_item(2, marker, SIXTEEN_KIB)));
  steps.extend([
    blob_item(2, 4, ONE_KIB),
    shaped_call(4, "feed/abandoned", 0, "cbor"),
    null_result(4),
    credit(2, 17_408),
    nothing_more(),
    shaped_call(6, "feed/release", 0, "cbor"),
    null_result(6),
    end(2),
    nothing_more(),
  ]);
  assert_eq!(run("cbor", 100, script("cbor", WINDOW_64_KIB, steps)), Verdict::Passed);
}

#[test]
fn sends_the_newer_item_of_a_handler_that_sent_again_while_its_first_waited_for_credit() {
  let mut steps = vec![call(2, "feed/retries", "cbor")];
  steps.extend((0..4).map(|marker| blob_item(2, marker, SIXTEEN_KIB)));
  steps.extend([
    shaped_call(4, "feed/abandoned", 0, "cbor"),
    null_result(4),
    credit(2, 16_384),
    blob_item(2, 5, SIXTEEN_KIB),
    end(2),
    nothing_more(),
  ]);
  assert_eq!(run("cbor", 100, script("cbor", WINDOW_64_KIB, steps)), Verdict::Passed);
}

#[test]
fn serves_other_streams_while_one_waits_for_credit() {
  let mut steps = vec![call(2, "feed/sixteens", "cbor")];
  steps.extend((0..4).map(|marker| blob_item(2, marker, SIXTEEN_KIB)));
  steps.extend([
    nothing_more(),
    call(4, "feed/three", "cbor"),
    item(4, "1", "cbor"),
    item(4, "2", "cbor"),
    item(4, "3", "cbor"),
    end(4),
    nothing_more(),
    credit(2, 16_384),
    blob_item(2, 4, SIXTEEN_KIB),
    nothing_more(),
  ]);
  assert_eq!(run("cbor", 100, script("cbor", WINDOW_64_KIB, steps)), Verdict::Passed);
}

#[test]
fn accepts_credit_up_to_the_window_cap_and_closes_with_protocol_error_past_it() {
  let steps = [
    call(2, "feed/forever", "cbor"),
    item(2, "1", "cbor"),
    credit(2, 2_146_435_073),
    nothing_more(),
    credit(2, 1),
    json!({"expect_close": {"code": "PROTOCOL_ERROR", "within_ms": 1000}}),
  ];
  assert_eq!(run("cbor", 100, script("cbor", "", steps)), Verdict::Passed);
}
