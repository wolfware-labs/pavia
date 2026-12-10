use serde_json::{Value as Json, json};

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

pub fn send_notify(method: &str, arguments: &str, codec: &str) -> Json {
  json!({"send": {
    "stream": 0, "type": 32, "header": format!("{{2: \"{method}\"}}"), "data": arguments, "codec": codec,
  }})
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
