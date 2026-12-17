//! Builders of script steps (`vectors/README.md`) for the test binaries that write their scripts in
//! code: a frame to send or expect is one call, its header in diagnostic notation, and its data in
//! the case's codec unless the builder takes hex.

use serde_json::{Value as Json, json};

/// HELLO limits that leave one call open at a time, for [`script`].
pub const MAX_CALLS_ONE: &str = ", 21: {48: 1}";
/// HELLO limits that set `window` and `max_frame` to the 64 KiB floor, for [`script`].
pub const WINDOW_64_KIB: &str = ", 21: {40: 65536, 49: 65536}";
/// The data bytes of the byte string [`big_item_hex`] encodes.
pub const BIG_ITEM_BYTES: usize = 40_000;

/// The cbor data section of an ITEM holding [`BIG_ITEM_BYTES`] zero bytes, its three-byte head
/// included, in hex for [`send_item_hex`].
pub fn big_item_hex() -> String {
  let mut item = vec![0x59, 0x9c, 0x40];
  item.extend(vec![0; BIG_ITEM_BYTES]);
  item.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn handshake(codec: &str, caps: &[&str], limits: &str) -> Vec<Json> {
  let caps = caps.iter().map(|cap| format!("\"{cap}\"")).collect::<Vec<_>>().join(", ");
  let header = format!("{{14: [1], 16: [\"{codec}\"], 18: [{caps}]{limits}}}");
  vec![
    json!({"send": {"stream": 0, "type": 1, "header": header, "data": null}}),
    json!({"expect": {"stream": 0, "type": 2, "header": "{...}", "data": null}}),
  ]
}

pub fn script(codec: &str, limits: &str, steps: impl IntoIterator<Item = Json>) -> Vec<Json> {
  let mut all = handshake(codec, &["calls", "streams"], limits);
  all.extend(steps);
  all
}

pub fn send_call(stream: u64, method: &str, arguments: &str, shape: u64, codec: &str) -> Json {
  json!({"send": {
    "stream": stream, "type": 16, "header": format!("{{2: \"{method}\", 5: {shape}}}"), "data": arguments, "codec": codec,
  }})
}

pub fn send_call_within(stream: u64, method: &str, ms: u64, codec: &str) -> Json {
  json!({"send": {
    "stream": stream, "type": 16, "header": format!("{{2: \"{method}\", 4: {ms}, 5: 0}}"), "data": "[]", "codec": codec,
  }})
}

pub fn send_notify(method: &str, arguments: &str, codec: &str) -> Json {
  json!({"send": {
    "stream": 0, "type": 32, "header": format!("{{2: \"{method}\"}}"), "data": arguments, "codec": codec,
  }})
}

pub fn send_item(stream: u64, data: &str, codec: &str) -> Json {
  send_items(stream, data, 1, codec)
}

pub fn send_items(stream: u64, data: &str, repeat: u64, codec: &str) -> Json {
  json!({"send": {"stream": stream, "type": 17, "header": null, "data": data, "codec": codec, "repeat": repeat}})
}

pub fn send_item_hex(stream: u64, data_hex: &str) -> Json {
  json!({"send": {"stream": stream, "type": 17, "header": null, "data": null, "data_hex": data_hex}})
}

pub fn send_end(stream: u64) -> Json {
  json!({"send": {"stream": stream, "type": 18, "header": null, "data": null}})
}

pub fn send_cancel(stream: u64) -> Json {
  json!({"send": {"stream": stream, "type": 21, "header": null, "data": null}})
}

pub fn send_credit(stream: u64, credit: u64) -> Json {
  json!({"send": {"stream": stream, "type": 22, "header": format!("{{25: {credit}}}"), "data": null}})
}

pub fn expect_item(stream: u64, data: &str, codec: &str) -> Json {
  json!({"expect": {"stream": stream, "type": 17, "header": null, "data": data, "codec": codec}})
}

pub fn expect_end(stream: u64) -> Json {
  json!({"expect": {"stream": stream, "type": 18, "header": null, "data": null}})
}

pub fn expect_result(stream: u64, data: &str, codec: &str) -> Json {
  json!({"expect": {"stream": stream, "type": 19, "header": null, "data": data, "codec": codec}})
}

pub fn expect_error(stream: u64, header: &str) -> Json {
  json!({"expect": {"stream": stream, "type": 20, "header": header, "data": null}})
}

pub fn expect_credit(stream: u64, credit: u64) -> Json {
  json!({"expect": {"stream": stream, "type": 22, "header": format!("{{25: {credit}}}"), "data": null}})
}

pub fn nothing_more() -> Json {
  json!({"expect_nothing_within": {"ms": 200}})
}
