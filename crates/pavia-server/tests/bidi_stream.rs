//! Bidirectional calls (§8.3) played as scripts against `session::run_session`, in the cbor and json codecs:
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
use pavia_server::__private::{Accepts, Handler, MethodEntry, Yields, register_server_method, register_typed};
use pavia_server::methods::{HandlerError, ItemError, StatusError};
use pavia_server::service::Services;
use runner::served::{self, releases};
use runner::steps::{
  self, BIG_ITEM_BYTES, MAX_CALLS_ONE, WINDOW_64_KIB, big_item_hex, expect_credit, expect_end, expect_error, expect_item,
  nothing_more, send_call, send_cancel, send_end, send_item, send_item_hex, send_notify,
};
use runner::{Script, Verdict};
use serde_json::json;
use tokio::sync::Notify;

const NESTED_PAST_THE_LIMIT: usize = 17;
/// `max(window, max_frame - 1)` of the default limits, 256 KiB and 1 MiB (§6.4, §16).
const DEFAULT_INITIAL_CREDIT: u64 = 1_048_575;

fn bidi_entry(handler: Handler) -> MethodEntry<Handler> {
  MethodEntry::call(handler)
    .with_shape(Shape::Bidirectional)
    .accepts::<u64>()
    .yields::<u64>()
}

async fn echo_all(yields: &mut Yields, accepts: &mut Accepts) -> Result<(), HandlerError<Value>> {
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
      Err(StatusError::new(code, "enough").without_detail().into())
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

fn holds_accepts(gate: Arc<Notify>) -> MethodEntry<Handler> {
  bidi_entry(Handler::bidi(0, move |_, _: Yields, accepts: Accepts, _| {
    let gate = Arc::clone(&gate);
    async move {
      gate.notified().await;
      drop(accepts);
      Ok(())
    }
  }))
}

fn echo_then_wait() -> MethodEntry<Handler> {
  bidi_entry(Handler::bidi(
    0,
    |_, mut yields: Yields, mut accepts: Accepts, _| async move {
      echo_all(&mut yields, &mut accepts).await?;
      std::future::pending::<()>().await;
      Ok(())
    },
  ))
}

fn fail_at_the_callers_end() -> MethodEntry<Handler> {
  bidi_entry(Handler::bidi(
    0,
    |_, mut yields: Yields, mut accepts: Accepts, _| async move {
      echo_all(&mut yields, &mut accepts).await?;
      let code = ErrorStatus::try_from(StatusCode::OutOfRange).unwrap();
      Err(StatusError::new(code, "enough").without_detail().into())
    },
  ))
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

fn methods() -> Arc<Services> {
  let mut methods = Services::new();
  let (gate, hold) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
  register_typed(&mut methods, "peer/typed", echo()).unwrap();
  let entries = [
    ("peer/echo", echo()),
    ("peer/holds_accepts", holds_accepts(Arc::clone(&hold))),
    ("peer/release_hold", MethodEntry::notify(releases(hold))),
    ("peer/echo_then_wait", echo_then_wait()),
    ("peer/fail_at_the_callers_end", fail_at_the_callers_end()),
    ("peer/end_after_first", end_after_first()),
    ("peer/drops_accepts", drops_accepts(Arc::clone(&gate))),
    ("peer/open_gate", MethodEntry::notify(releases(gate))),
    ("peer/three_after_end", three_after_end()),
    ("peer/fail_after_two", fail_after_two()),
    ("peer/refuses_then_echoes", refuses_then_echoes()),
  ];
  for (name, entry) in entries {
    register_server_method(&mut methods, name, entry).unwrap();
  }
  Arc::new(methods)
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
  served::play(&script, config, methods()).unwrap()
}

/// A `peer/echo` call on `stream` served to its end: proof that a `max_calls` slot was free.
fn echo_served(stream: u64, codec: &str) -> Vec<serde_json::Value> {
  vec![
    send_call(stream, "peer/echo", "[]", 3, codec),
    send_item(stream, "1", codec),
    expect_credit(stream, 1),
    expect_item(stream, "1", codec),
    send_end(stream),
    expect_end(stream),
  ]
}

#[test]
fn echoes_each_item_before_the_callers_end() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "peer/echo", "[]", 3, codec),
        send_item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_item(2, "2", codec),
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
        send_item(2, "1", codec),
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
        send_item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_item(2, "2", codec),
        expect_credit(2, 1),
        expect_item(2, "2", codec),
        expect_error(2, "{6: 11, 7: \"enough\"}"),
        send_item(2, "3", codec),
        send_call(4, "peer/echo", "[]", 3, codec),
        send_item(4, "1", codec),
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
        send_item(2, "1", codec),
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
        send_item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_item_hex(2, "ff"),
        expect_credit(2, 1),
        expect_error(2, "{6: 3, 7: \"item does not decode\"}"),
        nothing_more(),
      ]
      .into_iter()
      .chain(echo_served(4, codec))
      .chain([nothing_more()]),
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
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
        send_item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_cancel(2),
        expect_error(2, "{6: 1, 7: \"cancelled\"}"),
        nothing_more(),
      ]
      .into_iter()
      .chain(echo_served(4, codec))
      .chain([nothing_more()]),
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn answers_a_cancel_after_the_callers_end_with_cancelled_while_it_still_sends() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      MAX_CALLS_ONE,
      [
        send_call(2, "peer/echo_then_wait", "[]", 3, codec),
        send_item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_end(2),
        nothing_more(),
        send_cancel(2),
        expect_error(2, "{6: 1, 7: \"cancelled\"}"),
        nothing_more(),
      ]
      .into_iter()
      .chain(echo_served(4, codec))
      .chain([nothing_more()]),
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn answers_the_handlers_error_after_the_callers_end_and_frees_the_slot() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      MAX_CALLS_ONE,
      [
        send_call(2, "peer/fail_at_the_callers_end", "[]", 3, codec),
        send_item(2, "1", codec),
        expect_credit(2, 1),
        expect_item(2, "1", codec),
        send_end(2),
        expect_error(2, "{6: 11, 7: \"enough\"}"),
        nothing_more(),
      ]
      .into_iter()
      .chain(echo_served(4, codec))
      .chain([nothing_more()]),
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

fn held_slot_steps(codec: &str, then: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
  let mut steps = vec![
    send_call(2, "peer/end_after_first", "[]", 3, codec),
    send_item(2, "1", codec),
    expect_credit(2, 1),
    expect_end(2),
    send_item(2, "2", codec),
    expect_credit(2, 1),
    send_item(2, "3", codec),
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
      [vec![send_end(2)], echo_served(6, codec), vec![nothing_more()]].concat(),
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn frees_the_slot_at_a_cancel_after_its_own_end() {
  for codec in ["cbor", "json"] {
    let steps = held_slot_steps(
      codec,
      [
        vec![send_cancel(2), nothing_more()],
        echo_served(6, codec),
        vec![nothing_more()],
      ]
      .concat(),
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn grants_the_credit_of_an_undecodable_item_after_its_own_end_and_answers_no_error() {
  for codec in ["cbor", "json"] {
    let steps = held_slot_steps(
      codec,
      [
        vec![send_item_hex(2, "ff"), expect_credit(2, 1), nothing_more(), send_end(2)],
        echo_served(6, codec),
        vec![nothing_more()],
      ]
      .concat(),
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn grants_the_credit_of_items_behind_an_empty_item_after_its_own_end() {
  for codec in ["cbor", "json"] {
    let steps = held_slot_steps(
      codec,
      [
        vec![
          send_item_hex(2, ""),
          nothing_more(),
          send_item(2, "2", codec),
          expect_credit(2, 1),
          send_end(2),
        ],
        echo_served(6, codec),
        vec![nothing_more()],
      ]
      .concat(),
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

/// With the default limits the initial credit is 1048575 bytes, odd, so half of it is 524287: the
/// items taken after the handler's end earn a CREDIT at each half and one for the rest, three in
/// all, the most one drain sends.
#[test]
fn grants_what_a_handler_held_untaken_in_at_most_three_credits_at_its_end() {
  let half = DEFAULT_INITIAL_CREDIT / 2;
  let zeros = |bytes: u64| "00".repeat(usize::try_from(bytes).unwrap());
  let steps = steps::script(
    "cbor",
    "",
    [
      send_call(2, "peer/holds_accepts", "[]", 3, "cbor"),
      send_item_hex(2, &zeros(half)),
      send_item_hex(2, &zeros(half)),
      send_item_hex(2, &zeros(1)),
      nothing_more(),
      send_notify("peer/release_hold", "[]", "cbor"),
      expect_credit(2, half),
      expect_credit(2, half),
      expect_credit(2, 1),
      expect_end(2),
      send_end(2),
      nothing_more(),
    ],
  );
  assert_eq!(run("cbor", 1, steps), Verdict::Passed);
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
        expect_credit(2, BIG_ITEM_BYTES as u64 + 3),
        expect_end(2),
        send_end(2),
      ]
      .into_iter()
      .chain(echo_served(4, codec))
      .chain([nothing_more()]),
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

#[test]
fn plays_the_shared_bidi_cases() {
  for id in ["client-bidi-echo", "client-bidi-credit-after-end"] {
    let (script, config) = runner::client::shared_case(id);
    assert_eq!(served::play(&script, config, methods()), Ok(Verdict::Passed), "{id}");
  }
}

#[test]
fn rejects_an_item_outside_the_contract_after_dispatch() {
  for (codec, item, size, credit) in [("cbor", "1", 1, 1), ("json", "\"1\"", 3, 4)] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "peer/typed", "[]", 3, codec),
        send_item(2, item, codec),
        expect_credit(2, size),
        expect_item(2, item, codec),
        send_item(2, "true", codec),
        expect_credit(2, credit),
        expect_error(2, "{6: 3, 7: \"item does not decode\"}"),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}
