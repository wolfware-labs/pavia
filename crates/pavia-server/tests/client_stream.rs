//! Client-stream calls (§8.3) played as scripts against `session::run`, in the cbor and json codecs:
//! a handler takes the caller's items through its `Accepts`, its return answers the call, and an item
//! that does not decode answers ERROR INVALID_ARGUMENT whatever the handler does (§8.10).
//!
//! The runner writes each send, and each `repeat` of one, as a WebSocket message of its own, and the
//! session grants CREDIT as soon as the handler has taken every item it holds, so a handler that
//! runs while ITEMs still arrive earns a CREDIT at a moment no script can fix. A script that expects
//! RESULT or ERROR after ITEMs therefore keeps CREDIT out in one of four ways, named on each test:
//! the handler takes nothing until a NOTIFY `peer/open_gate` behind the last ITEM, after which END
//! has come or an untaken ITEM stays behind the failing one (no CREDIT is granted after END), it uses
//! `peer/hold`, which takes nothing, it sends no ITEM, or it expects the CREDIT the one item taken
//! earns. The shared cases of `vectors/scripts/client.json` need none of these: `from_client_case`
//! sends a run of consecutive sends as one message, so their END or their untaken ITEM keeps CREDIT
//! out, and `plays_the_shared_client_stream_cases` plays them.

mod runner;
mod support;

use std::sync::Arc;

use pavia_proto::data::{Codec, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::stream::Shape;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{AcceptError, Accepts, Handler, HandlerError, MethodEntry, MethodRegistry, StatusError};
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
use runner::steps::{
  self, expect_credit, expect_error, expect_result, nothing_more, send_call, send_cancel, send_end, send_item_hex, send_items,
  send_notify,
};
use runner::{Failure, Script, Verdict};
use serde_json::json;
use tokio::sync::Notify;

const WINDOW_64_KIB: &str = ", 21: {40: 65536, 49: 65536}";
const MAX_CALLS_ONE: &str = ", 21: {48: 1}";
const ITEM_BYTES: usize = 40_000;

fn upload_entry(handler: Handler) -> MethodEntry<Handler> {
  MethodEntry::call(handler)
    .with_shape(Shape::ClientStream)
    .accepts::<u64>()
    .returns::<u64>()
}

async fn count(accepts: &mut Accepts) -> Result<u64, AcceptError> {
  let mut count = 0;
  while accepts.next().await?.is_some() {
    count += 1;
  }
  Ok(count)
}

fn upload() -> MethodEntry<Handler> {
  upload_entry(Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
    Ok(Value::Unsigned(count(&mut accepts).await?))
  }))
}

fn upload_at_most(gate: Option<Arc<Notify>>) -> MethodEntry<Handler> {
  let handler = Handler::client_stream(1, move |_, mut accepts: Accepts, arguments| {
    let gate = gate.clone();
    async move {
      let Some(Value::Unsigned(max)) = arguments.first() else {
        return Err(HandlerError::unexpected("max is not a number"));
      };
      if let Some(gate) = gate {
        gate.notified().await;
      }
      let mut count = 0;
      while accepts.next().await?.is_some() {
        if count == *max {
          let code = ErrorStatus::try_from(StatusCode::OutOfRange).unwrap();
          return Err(StatusError::new(code, "more items than allowed").into());
        }
        count += 1;
      }
      Ok(Value::Unsigned(count))
    }
  });
  upload_entry(handler).param::<u64>("max")
}

fn gated(gate: Arc<Notify>) -> MethodEntry<Handler> {
  upload_entry(Handler::client_stream(0, move |_, mut accepts: Accepts, _| {
    let gate = Arc::clone(&gate);
    async move {
      gate.notified().await;
      Ok(Value::Unsigned(count(&mut accepts).await?))
    }
  }))
}

fn hold(release: Arc<Notify>) -> MethodEntry<Handler> {
  upload_entry(Handler::client_stream(0, move |_, _accepts: Accepts, _| {
    let release = Arc::clone(&release);
    async move {
      release.notified().await;
      Ok(Value::Null)
    }
  }))
}

fn question() -> MethodEntry<Handler> {
  upload_entry(Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
    Ok(Value::Unsigned(count(&mut accepts).await?))
  }))
}

fn swallows() -> MethodEntry<Handler> {
  upload_entry(Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
    Ok(Value::Unsigned(count(&mut accepts).await.unwrap_or(0)))
  }))
}

fn carries_on() -> MethodEntry<Handler> {
  upload_entry(Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
    if count(&mut accepts).await.is_err() {
      std::future::pending::<()>().await;
    }
    Ok(Value::Null)
  }))
}

fn panics_on_an_undecodable_item() -> MethodEntry<Handler> {
  upload_entry(Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
    while accepts.next().await.expect("a decodable item").is_some() {}
    Ok(Value::Null)
  }))
}

fn releases(signal: Arc<Notify>) -> Handler {
  Handler::new(0, move |_| {
    signal.notify_one();
    async { Value::Null }
  })
}

fn methods() -> Arc<MethodRegistry<Handler>> {
  let (gate, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
  let mut methods = MethodRegistry::new();
  let entries = [
    ("peer/upload", upload()),
    ("peer/upload_at_most", upload_at_most(None)),
    ("peer/upload_at_most_gated", upload_at_most(Some(Arc::clone(&gate)))),
    ("peer/upload_gated", gated(Arc::clone(&gate))),
    ("peer/open_gate", MethodEntry::notify(releases(gate))),
    ("peer/hold", hold(Arc::clone(&release))),
    ("peer/release", MethodEntry::call(releases(release))),
    ("peer/upload_question", question()),
    ("peer/upload_swallows", swallows()),
    ("peer/upload_carries_on", carries_on()),
    ("peer/upload_panics", panics_on_an_undecodable_item()),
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
  run_with(codec, SessionConfig::default(), max_calls, steps)
}

fn run_with(codec: &str, mut config: SessionConfig, max_calls: u64, steps: Vec<serde_json::Value>) -> Verdict {
  config.codecs = vec![Codec::Cbor, Codec::Json];
  config.max_calls = max_calls;
  let script = Script::parse(&json!({
    "id": format!("client-stream-{codec}"), "spec": ["8.3"], "note": "", "binding": "ws", "codec": codec,
    "steps": steps,
  }))
  .unwrap();
  play(&script, config).unwrap()
}

fn upload_call(stream: u64, method: &str, codec: &str) -> serde_json::Value {
  send_call(stream, method, "[]", 2, codec)
}

fn open_gate(codec: &str) -> serde_json::Value {
  send_notify("peer/open_gate", "[]", codec)
}

fn text_hex(text: &str) -> String {
  text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

fn big_item_hex() -> String {
  let mut item = vec![0x59, 0x9c, 0x40];
  item.extend(vec![0; ITEM_BYTES]);
  item.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A hundred ITEMs and END reach `peer/upload_gated` before it takes any, because its gate opens
/// only after END, and no CREDIT is granted after END.
#[test]
fn counts_a_hundred_items_then_end() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        upload_call(2, "peer/upload_gated", codec),
        send_items(2, "1", 100, codec),
        send_end(2),
        open_gate(codec),
        expect_result(2, "100", codec),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

/// No ITEM is sent, so there is nothing to grant CREDIT for.
#[test]
fn answers_an_empty_upload_with_zero() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        upload_call(2, "peer/upload", codec),
        send_end(2),
        expect_result(2, "0", codec),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

/// All ten ITEMs and END arrive before the gate opens, so no CREDIT is granted. The ITEM and END
/// sent after the ERROR reach a completed call and are ignored, and the next call runs.
#[test]
fn answers_an_early_error_and_ignores_the_items_and_end_behind_it() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        send_call(2, "peer/upload_at_most_gated", "[4]", 2, codec),
        send_items(2, "1", 10, codec),
        send_end(2),
        open_gate(codec),
        expect_error(2, "{6: 11, 7: \"more items than allowed\"}"),
        send_items(2, "1", 1, codec),
        send_end(2),
        nothing_more(),
        upload_call(4, "peer/upload", codec),
        send_end(4),
        expect_result(4, "0", codec),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

/// The sixth ITEM stays untaken behind the failing fifth, so no CREDIT is owed. The gate is a NOTIFY,
/// which takes no call slot, and the early ERROR frees the only one, so the next CALL is not refused.
#[test]
fn frees_the_call_slot_at_an_early_error() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      MAX_CALLS_ONE,
      [
        send_call(2, "peer/upload_at_most_gated", "[4]", 2, codec),
        send_items(2, "1", 6, codec),
        open_gate(codec),
        expect_error(2, "{6: 11, 7: \"more items than allowed\"}"),
        upload_call(4, "peer/upload", codec),
        send_end(4),
        expect_result(4, "0", codec),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 1, steps), Verdict::Passed, "{codec}");
  }
}

const VALUE_COST: usize = 32;

/// An array of one-byte zeros, one more than the default `max_decoded`, 8 MiB, holds in 32 bytes
/// each, and short of the 1 MiB `max_frame`.
fn past_the_decoded_size(codec: &str) -> (String, u64) {
  zeros_item(codec, (8 << 20) / VALUE_COST)
}

/// An ITEM of `items` one-byte zeros in `codec`, as hex, and the length of its data.
fn zeros_item(codec: &str, items: usize) -> (String, u64) {
  let bytes = if codec == "cbor" {
    let count = u32::try_from(items).unwrap().to_be_bytes();
    [&[0x9a][..], &count, &vec![0x00; items]].concat()
  } else {
    format!("[{}]", vec!["0"; items].join(",")).into_bytes()
  };
  let length = bytes.len() as u64;
  (bytes.iter().map(|byte| format!("{byte:02x}")).collect(), length)
}

fn undecodable_items(codec: &str) -> Vec<(&'static str, serde_json::Value, u64)> {
  let (deep, length) = if codec == "cbor" {
    let hex = format!("{}00", "81".repeat(17));
    let length = hex.len() as u64 / 2;
    (hex, length)
  } else {
    let hex = text_hex(&format!("{}0{}", "[".repeat(17), "]".repeat(17)));
    let length = hex.len() as u64 / 2;
    (hex, length)
  };
  let (wide, wide_length) = past_the_decoded_size(codec);
  vec![
    ("truncated", send_item_hex(2, "ff"), 1),
    ("too deep", send_item_hex(2, &deep), length),
    ("past the decoded size", send_item_hex(2, &wide), wide_length),
    (
      "empty",
      json!({"send": {"stream": 2, "type": 17, "header": null, "data": null}}),
      0,
    ),
  ]
}

/// The single ITEM is taken at once, which earns the CREDIT the script expects before the ERROR; a
/// zero-byte ITEM earns none.
#[test]
fn answers_an_item_that_does_not_decode_invalid_argument_without_nx_for_every_handler() {
  for codec in ["cbor", "json"] {
    for (name, bad, owed) in undecodable_items(codec) {
      for method in ["peer/upload_question", "peer/upload_swallows", "peer/upload_carries_on"] {
        let mut steps = vec![upload_call(2, method, codec), bad.clone()];
        if owed > 0 {
          steps.push(expect_credit(2, owed));
        }
        steps.extend([
          expect_error(2, "{6: 3, 7: \"item does not decode\"}"),
          nothing_more(),
          upload_call(4, "peer/upload", codec),
          send_end(4),
          expect_result(4, "0", codec),
          nothing_more(),
        ]);
        assert_eq!(
          run(codec, 100, steps::script(codec, "", steps)),
          Verdict::Passed,
          "{codec} {name} {method}"
        );
      }
    }
  }
}

/// A server that sets `max_decoded` below the default holds ITEMs to it: an array of 2^15 items
/// decodes to exactly the limit and is taken and counted, the limit of a `json` array adding the
/// old block of its last growth, 2^14 slots, to the 2^15 it reserves, and one item more, which a
/// definite `cbor` array adds to the limit and a `json` one doubles its slots for, is answered
/// INVALID_ARGUMENT without `nx`.
#[test]
fn holds_an_item_to_the_max_decoded_the_server_sets() {
  let at_the_limit = 1 << 15;
  for codec in ["cbor", "json"] {
    let overlap = if codec == "json" { at_the_limit / 2 } else { 0 };
    let limit = VALUE_COST * (1 + at_the_limit + overlap);
    let mut config = SessionConfig::default();
    config.max_decoded = Some(limit);
    let (fits, fits_length) = zeros_item(codec, at_the_limit);
    let taken = steps::script(
      codec,
      "",
      [
        upload_call(2, "peer/upload", codec),
        send_item_hex(2, &fits),
        expect_credit(2, fits_length),
        send_end(2),
        expect_result(2, "1", codec),
        nothing_more(),
      ],
    );
    assert_eq!(
      run_with(codec, config.clone(), 100, taken),
      Verdict::Passed,
      "{codec} at the limit"
    );
    let (over, over_length) = zeros_item(codec, at_the_limit + 1);
    let refused = steps::script(
      codec,
      "",
      [
        upload_call(2, "peer/upload", codec),
        send_item_hex(2, &over),
        expect_credit(2, over_length),
        expect_error(2, "{6: 3, 7: \"item does not decode\"}"),
        nothing_more(),
        upload_call(4, "peer/upload", codec),
        send_end(4),
        expect_result(4, "0", codec),
        nothing_more(),
      ],
    );
    assert_eq!(
      run_with(codec, config, 100, refused),
      Verdict::Passed,
      "{codec} one value over"
    );
  }
}

/// A handler that panics on the decode error is still answered INVALID_ARGUMENT, in every round: the
/// panic and the request to stop reach the session at the same moment, and neither may win.
#[test]
fn answers_an_item_that_does_not_decode_invalid_argument_when_the_handler_panics_on_it() {
  let codec = "cbor";
  for round in 0..50 {
    let steps = steps::script(
      codec,
      "",
      [
        upload_call(2, "peer/upload_panics", codec),
        send_item_hex(2, "ff"),
        expect_credit(2, 1),
        expect_error(2, "{6: 3, 7: \"item does not decode\"}"),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "round {round}");
  }
}

/// `peer/hold` takes nothing, so no CREDIT is granted for the two ITEMs before the CANCEL.
#[test]
fn answers_a_cancel_in_the_middle_of_an_upload_with_cancelled() {
  for codec in ["cbor", "json"] {
    let steps = steps::script(
      codec,
      "",
      [
        upload_call(2, "peer/hold", codec),
        send_items(2, "1", 2, codec),
        send_cancel(2),
        expect_error(2, "{6: 1, 7: \"cancelled\"}"),
        nothing_more(),
        upload_call(4, "peer/upload", codec),
        send_end(4),
        expect_result(4, "0", codec),
        nothing_more(),
      ],
    );
    assert_eq!(run(codec, 100, steps), Verdict::Passed, "{codec}");
  }
}

/// The handler takes the one ITEM at once, so the session grants its data length back as CREDIT.
#[test]
fn grants_credit_for_an_item_the_handler_takes() {
  let steps = [
    upload_call(2, "peer/upload", "cbor"),
    send_item_hex(2, &big_item_hex()),
    expect_credit(2, ITEM_BYTES as u64 + 3),
    nothing_more(),
  ];
  assert_eq!(run("cbor", 100, steps::script("cbor", WINDOW_64_KIB, steps)), Verdict::Passed);
}

/// `peer/hold` takes nothing, so the same ITEM earns no CREDIT.
#[test]
fn grants_no_credit_for_an_item_the_handler_does_not_take() {
  let steps = [
    upload_call(2, "peer/hold", "cbor"),
    send_item_hex(2, &big_item_hex()),
    nothing_more(),
  ];
  assert_eq!(run("cbor", 100, steps::script("cbor", WINDOW_64_KIB, steps)), Verdict::Passed);
}

const PLAYED: [&str; 5] = [
  "client-stream-result",
  "client-stream-hundred",
  "client-stream-empty",
  "client-stream-fails-at-fifth",
  "client-stream-frees-its-slot",
];

/// Plays the client-stream cases of `vectors/scripts/client.json` that `PLAYED` lists, the ones the
/// TypeScript client conformance runner plays too, through `Script::from_client_case`. Each case's
/// endpoint is configured from its own expected WELCOME (`window`, `max_calls`, `max_frame`, `hb` and
/// `idle`), so the WELCOME the server sends is checked against it. The test fails when a listed id is
/// not in the file.
///
/// Two client-stream cases of the file are not played. `client-stream-early-error` sends two ITEMs
/// and no END: a server that takes the second ITEM has nothing buffered and grants CREDIT 2 before
/// its ERROR (`stream/credit.rs`), a frame the client script leaves out. `client-stream-waits-for-credit`
/// expects nothing within 100 ms after its first ITEM, which the server's CREDIT breaks; the server's
/// side of it is `grants_credit_for_an_item_the_handler_takes`.
#[test]
fn plays_the_shared_client_stream_cases() {
  for id in PLAYED {
    let (script, config) = runner::client::shared_case(id);
    assert_eq!(play(&script, config), Ok(Verdict::Passed), "{id}");
  }
}
