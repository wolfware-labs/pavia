//! Bidirectional calls (§8.3) played as scripts against `session::run`, in the cbor and json codecs:
//! a handler takes the caller's items through its `Accepts` and sends its own through its `Yields`,
//! in any interleaving, and the call completes only when both halves have closed, or at once with an
//! ERROR.
//!
//! Items are the integers 1 to 9, one data byte each in both codecs, so the CREDIT the server grants
//! for each item it takes is `{25: 1}`. `peer/echo` is declared with `u64` items for those integers.
//! `peer/end_after_first` is declared with `String` items, which the shared case
//! `client-bidi-credit-after-end` of `vectors/scripts/client.json` sends; its handler is untyped and
//! never decodes past its first item, so the tests that send it integers match it as well. Each
//! registry declares the items its own suite sends, the TypeScript peer's `peer/echo` in
//! `examples/ts-peer.rs` being declared with byte strings for the same reason.

mod runner;
mod support;

use std::sync::Arc;

use pavia_proto::data::{Codec, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::stream::Shape;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{Accepts, Handler, HandlerError, ItemError, MethodEntry, MethodRegistry, StatusError, Yields};
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
use runner::steps::{
  self, expect_credit, expect_end, expect_error, expect_item, nothing_more, send_call, send_cancel, send_end, send_item_hex,
  send_items, send_notify,
};
use runner::{Failure, Script, Verdict};
use serde_json::json;
use tokio::sync::Notify;

const MAX_CALLS_ONE: &str = ", 21: {48: 1}";
const WINDOW_64_KIB: &str = ", 21: {40: 65536, 49: 65536}";
const ITEM_BYTES: usize = 40_000;
const NESTED_PAST_THE_LIMIT: usize = 17;

fn bidi_entry(handler: Handler) -> MethodEntry<Handler> {
  MethodEntry::call(handler)
    .with_shape(Shape::Bidirectional)
    .accepts::<u64>()
    .yields::<u64>()
}

async fn echo_all(yields: &mut Yields, accepts: &mut Accepts) -> Result<(), HandlerError> {
  while let Some(item) = accepts.next().await? {
    yields.send(item).await?;
  }
  Ok(())
}

fn echo() -> MethodEntry<Handler> {
  bidi_entry(Handler::bidi(
    0,
    |_, mut yields: Yields, mut accepts: Accepts, _| async move { echo_all(&mut yields, &mut accepts).await },
  ))
}

fn three_after_end() -> MethodEntry<Handler> {
  bidi_entry(Handler::bidi(
    0,
    |_, mut yields: Yields, mut accepts: Accepts, _| async move {
      echo_all(&mut yields, &mut accepts).await?;
      for item in [7, 8, 9] {
        yields.send(Value::Unsigned(item)).await?;
      }
      Ok(())
    },
  ))
}

fn fail_after_two() -> MethodEntry<Handler> {
  bidi_entry(Handler::bidi(
    0,
    |_, mut yields: Yields, mut accepts: Accepts, _| async move {
      for _ in 0..2 {
        let Some(item) = accepts.next().await? else {
          return Ok(());
        };
        yields.send(item).await?;
      }
      let code = ErrorStatus::try_from(StatusCode::OutOfRange).unwrap();
      Err(StatusError::new(code, "enough").into())
    },
  ))
}

fn end_after_first() -> MethodEntry<Handler> {
  MethodEntry::call(Handler::bidi(0, |_, _: Yields, mut accepts: Accepts, _| async move {
    accepts.next().await?;
    Ok(())
  }))
  .with_shape(Shape::Bidirectional)
  .accepts::<String>()
  .yields::<String>()
}

fn drops_accepts(gate: Arc<Notify>) -> MethodEntry<Handler> {
  bidi_entry(Handler::bidi(0, move |_, _: Yields, accepts: Accepts, _| {
    let gate = Arc::clone(&gate);
    async move {
      drop(accepts);
      gate.notified().await;
      Ok(())
    }
  }))
}

fn releases(signal: Arc<Notify>) -> Handler {
  Handler::new(0, move |_| {
    signal.notify_one();
    async { Value::Null }
  })
}

fn big_item_hex() -> String {
  let mut item = vec![0x59, 0x9c, 0x40];
  item.extend(vec![0; ITEM_BYTES]);
  item.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn nested(depth: usize) -> Value {
  (0..depth).fold(Value::Unsigned(0), |inner, _| Value::Array(vec![inner]))
}

fn refuses_then_echoes() -> MethodEntry<Handler> {
  bidi_entry(Handler::bidi(
    0,
    |_, mut yields: Yields, mut accepts: Accepts, _| async move {
      while let Some(item) = accepts.next().await? {
        let refused = yields.send(nested(NESTED_PAST_THE_LIMIT)).await;
        if !matches!(refused, Err(ItemError::Encode(_))) {
          return Err(HandlerError::unexpected("a value nested past the limit was not refused"));
        }
        yields.send(item).await?;
      }
      Ok(())
    },
  ))
}

fn methods() -> Arc<MethodRegistry<Handler>> {
  let mut methods = MethodRegistry::new();
  let gate = Arc::new(Notify::new());
  let entries = [
    ("peer/echo", echo()),
    ("peer/end_after_first", end_after_first()),
    ("peer/drops_accepts", drops_accepts(Arc::clone(&gate))),
    ("peer/open_gate", MethodEntry::notify(releases(gate))),
    ("peer/three_after_end", three_after_end()),
    ("peer/fail_after_two", fail_after_two()),
    ("peer/refuses_then_echoes", refuses_then_echoes()),
  ];
  for (name, entry) in entries {
    methods.register_server_method(name, entry).unwrap();
  }
  Arc::new(methods)
}

fn play(script: &Script, config: SessionConfig) -> Result<Verdict, Failure> {
  let config = config.validate().unwrap();
  let methods = methods();
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let methods = Arc::clone(&methods);
    async move {
      session::run(transport, &Registry::new(), &methods, &Permissive, &Arc::new(AllowAll)).await;
    }
  });
  runner::run_in_both_modes(script, endpoint)
}

fn run(codec: &str, max_calls: u64, steps: Vec<serde_json::Value>) -> Verdict {
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  config.max_calls = max_calls;
  let script = Script::parse(&json!({
    "id": format!("bidi-stream-{codec}"), "spec": ["8.3"], "note": "", "binding": "ws", "codec": codec,
    "steps": steps,
  }))
  .unwrap();
  play(&script, config).unwrap()
}

fn item(stream: u64, number: &str, codec: &str) -> serde_json::Value {
  send_items(stream, number, 1, codec)
}

#[test]
fn echoes_each_item_before_the_callers_end() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "peer/echo", "[]", 3, codec),
        item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        item(2, "2", codec),
        expect_credit(2, 1),
        expect_item(2, "2", codec),
        send_end(2),
        expect_end(2),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn goes_on_sending_after_the_callers_end() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "peer/three_after_end", "[]", 3, codec),
        item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_end(2),
        expect_item(2, "7", codec),
        expect_item(2, "8", codec),
        expect_item(2, "9", codec),
        expect_end(2),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn frees_the_slot_at_an_error_while_the_caller_still_sends() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      MAX_CALLS_ONE,
      [
        send_call(2, "peer/fail_after_two", "[]", 3, codec),
        item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        item(2, "2", codec),
        expect_credit(2, 1),
        expect_item(2, "2", codec),
        expect_error(2, "{6: 11, 7: \"enough\"}"),
        item(2, "3", codec),
        send_call(4, "peer/echo", "[]", 3, codec),
        item(4, "1", codec),
        expect_credit(4, 1),
        expect_item(4, "1", codec),
        send_end(2),
        send_end(4),
        expect_end(4),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn sends_nothing_for_an_item_that_does_not_encode_and_goes_on() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "peer/refuses_then_echoes", "[]", 3, codec),
        item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        nothing_more(),
        send_end(2),
        expect_end(2),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn answers_an_item_that_does_not_decode_invalid_argument_after_its_echoes() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "peer/echo", "[]", 3, codec),
        item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_item_hex(2, "ff"),
        expect_credit(2, 1),
        expect_error(2, "{6: 3, 7: \"item does not decode\"}"),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn answers_a_cancel_before_its_own_end_with_cancelled() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "peer/echo", "[]", 3, codec),
        item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_cancel(2),
        expect_error(2, "{6: 1, 7: \"cancelled\"}"),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

fn held_slot_steps(codec: &str, then: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
  let mut steps = vec![
    send_call(2, "peer/end_after_first", "[]", 3, codec),
    item(2, "1", codec),
    expect_credit(2, 1),
    expect_end(2),
    item(2, "2", codec),
    expect_credit(2, 1),
    item(2, "3", codec),
    expect_credit(2, 1),
    send_call(4, "peer/echo", "[]", 3, codec),
    expect_error(4, "{6: 8, 45: true, ...}"),
  ];
  steps.extend(then);
  steps::script(codec, MAX_CALLS_ONE, steps)
}

#[test]
fn keeps_the_call_until_the_callers_end_after_its_own() {
  for codec in ["cbor", "json"] {
    let steps = held_slot_steps(
      codec,
      vec![
        send_end(2),
        send_call(6, "peer/echo", "[]", 3, codec),
        item(6, "1", codec),
        expect_credit(6, 1),
        expect_item(6, "1", codec),
        send_end(6),
        expect_end(6),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn frees_the_slot_at_a_cancel_after_its_own_end() {
  for codec in ["cbor", "json"] {
    let steps = held_slot_steps(
      codec,
      vec![
        send_cancel(2),
        nothing_more(),
        send_call(6, "peer/echo", "[]", 3, codec),
        item(6, "1", codec),
        expect_credit(6, 1),
        expect_item(6, "1", codec),
        send_end(6),
        expect_end(6),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn stalls_the_caller_while_a_running_handler_holds_no_accepts() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      WINDOW_64_KIB,
      [
        send_call(2, "peer/drops_accepts", "[]", 3, codec),
        send_item_hex(2, &big_item_hex()),
        nothing_more(),
        send_notify("peer/open_gate", "[]", codec),
        expect_credit(2, ITEM_BYTES as u64 + 3),
        expect_end(2),
        send_end(2),
        send_call(4, "peer/echo", "[]", 3, codec),
        item(4, "1", codec),
        expect_credit(4, 1),
        expect_item(4, "1", codec),
        send_end(4),
        expect_end(4),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn plays_the_shared_bidi_cases() {
  for id in ["client-bidi-echo", "client-bidi-credit-after-end"] {
    let (script, config) = runner::client::shared_case(id);
    assert_eq!(play(&script, config), Ok(Verdict::Passed), "{id}");
  }
}
