//! Checks every file under `vectors/` against an independent CBOR implementation (`ciborium`).

use std::collections::{HashMap, HashSet};

use ciborium::Value;
use pavia_vectors::diag::{self, Diag};
use pavia_vectors::{files, hex, load};
use serde_json::Value as Json;

/// QUIC variable-length integer (RFC 9000 section 16), shortest form.
fn varint(n: u64) -> Vec<u8> {
  match n {
    0..=0x3f => vec![n as u8],
    0x40..=0x3fff => ((n as u16) | 0x4000).to_be_bytes().to_vec(),
    0x4000..=0x3fff_ffff => ((n as u32) | 0x8000_0000).to_be_bytes().to_vec(),
    _ => (n | 0xc000_0000_0000_0000).to_be_bytes().to_vec(),
  }
}

/// Reads a varint at `pos`, returning the value and the position after it.
fn read_varint(buf: &[u8], pos: usize) -> (u64, usize) {
  let len = 1 << (buf[pos] >> 6);
  let mut v = u64::from(buf[pos] & 0x3f);
  for b in &buf[pos + 1..pos + len] {
    v = (v << 8) | u64::from(*b);
  }
  (v, pos + len)
}

fn encode(value: &Value) -> Vec<u8> {
  let mut out = Vec::new();
  ciborium::into_writer(value, &mut out).expect("ciborium encodes any Value");
  out
}

fn decode(bytes: &[u8]) -> Value {
  ciborium::from_reader(bytes).expect("valid CBOR")
}

/// Equality that ignores map key order, for `decode` cases whose input is not in canonical order.
fn same(a: &Value, b: &Value) -> bool {
  match (a, b) {
    (Value::Map(x), Value::Map(y)) => {
      x.len() == y.len() && x.iter().all(|(k, v)| y.iter().any(|(k2, v2)| same(k, k2) && same(v, v2)))
    }
    (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
    (Value::Tag(t, x), Value::Tag(u, y)) => t == u && same(x, y),
    (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits() || x == y,
    _ => a == b,
  }
}

fn plain(text: &str, ctx: &str) -> Value {
  let d = diag::parse(text).unwrap_or_else(|e| panic!("{ctx}: {e} in {text:?}"));
  d.to_cbor().unwrap_or_else(|e| panic!("{ctx}: {e}"))
}

/// The one `cbor` encoding of the diagnostic `text`: by [`simple_bytes`] when it holds a simple
/// value or `undefined`, and by `ciborium` otherwise.
fn plain_bytes(text: &str, ctx: &str) -> Vec<u8> {
  diag_bytes(&diag::parse(text).unwrap_or_else(|e| panic!("{ctx}: {e} in {text:?}")))
}

/// The one `cbor` encoding of `d`: by [`simple_bytes`] when it holds a simple value or
/// `undefined`, and by `ciborium` otherwise.
fn diag_bytes(d: &Diag) -> Vec<u8> {
  simple_bytes(d).unwrap_or_else(|| encode(&d.to_cbor().unwrap_or_else(|e| panic!("{d:?}: {e}"))))
}

/// Whether the `cbor` item `bytes` decodes to the diagnostic `text`, map entries in any order, as
/// [`decodes_to`] reads it when `text` holds a simple value or `undefined`.
fn decodes_to_text(bytes: &[u8], text: &str, ctx: &str) -> bool {
  let d = diag::parse(text).unwrap_or_else(|e| panic!("{ctx}: {e} in {text:?}"));
  item_end(bytes, 0) == bytes.len() && decodes_to(bytes, 0, &d)
}

fn str_field<'a>(case: &'a Json, key: &str) -> &'a str {
  case[key].as_str().unwrap_or_else(|| panic!("{key} missing in {case}"))
}

/// Builds the bytes of one frame from its decoded form (spec 5.2, and 5.4 for the stream ID).
fn frame_bytes(frame: &Json, binding: &str, ctx: &str) -> Vec<u8> {
  let header = match frame["header"].as_str() {
    Some(h) => plain_bytes(h, ctx),
    None => Vec::new(),
  };
  let data = match (frame["data"].as_str(), frame["data_hex"].as_str()) {
    (Some(d), _) if frame["codec"] == "json" => d.as_bytes().to_vec(),
    (Some(d), _) => plain_bytes(d, ctx),
    (None, Some(h)) => hex(h),
    (None, None) => Vec::new(),
  };
  let mut payload = varint(header.len() as u64);
  payload.extend(&header);
  payload.extend(&data);
  let mut out = Vec::new();
  if binding == "ws" {
    out.extend(varint(frame["stream"].as_u64().expect("ws frames carry stream")));
  }
  out.push(frame["type"].as_u64().expect("type") as u8);
  out.push(frame["flags"].as_u64().expect("flags") as u8);
  out.extend(varint(payload.len() as u64));
  out.extend(payload);
  out
}

/// Splits `buf` into (stream, header bytes) per frame, for decode-only cases.
fn frame_headers(buf: &[u8], binding: &str) -> Vec<Vec<u8>> {
  let mut pos = 0;
  let mut out = Vec::new();
  while pos < buf.len() {
    if binding == "ws" {
      pos = read_varint(buf, pos).1;
    }
    let (len, start) = read_varint(buf, pos + 2);
    let (hlen, hstart) = read_varint(buf, start);
    out.push(buf[hstart..hstart + hlen as usize].to_vec());
    pos = start + len as usize;
  }
  out
}

/// Names one vector case in assertion messages: `<kind>/<file>.json#<id>`.
fn case_ctx(kind: &str, name: &str, id: &str) -> String {
  format!("{kind}/{name}.json#{id}")
}

fn unique_ids(kind: &str) -> Vec<(String, Json)> {
  let mut seen = HashSet::new();
  let mut cases = Vec::new();
  for path in files(kind) {
    let doc = load(&path);
    let name = path.file_stem().unwrap().to_string_lossy().into_owned();
    assert_eq!(doc["group"], name.as_str(), "{}: group must match file name", path.display());
    for case in doc["cases"].as_array().expect("cases") {
      let id = str_field(case, "id").to_owned();
      assert!(seen.insert(id.clone()), "{kind}: duplicate id {id}");
      cases.push((case_ctx(kind, &name, &id), case.clone()));
    }
  }
  assert!(!cases.is_empty(), "no {kind} vectors found");
  cases
}

#[test]
fn checks_that_upgrade_vectors_have_unique_ids() {
  unique_ids("upgrades");
}

#[test]
fn frame_vectors_match_their_hex() {
  for (ctx, case) in unique_ids("frames") {
    let Some(frames) = case["frames"].as_array() else {
      continue;
    }; // error cases
    let binding = str_field(&case, "binding");
    let bytes = hex(str_field(&case, "hex"));
    if case["direction"] == "both" {
      let built: Vec<u8> = frames.iter().flat_map(|f| frame_bytes(f, binding, &ctx)).collect();
      assert_eq!(built, bytes, "{ctx}: decoded form does not encode to hex");
    } else if !frames.is_empty() {
      let headers = frame_headers(&bytes, binding);
      assert_eq!(headers.len(), frames.len(), "{ctx}: frame count");
      for (raw, frame) in headers.iter().zip(frames) {
        if let Some(h) = frame["header"].as_str() {
          assert!(decodes_to_text(raw, h, &ctx), "{ctx}: header differs");
        }
      }
    }
  }
}

#[test]
fn codec_vectors_match_their_cbor_and_json() {
  let cases = unique_ids("codecs");
  for path in files("codecs") {
    let doc = load(&path);
    let empty = serde_json::Map::new();
    let types = doc["types"].as_object().unwrap_or(&empty);
    for case in doc["cases"].as_array().expect("cases") {
      let ctx = format!("{}#{}", path.display(), str_field(case, "id"));
      if let (Some(json), None) = (case["json"].as_str(), case.get("error")) {
        serde_json::from_str::<Json>(json).unwrap_or_else(|e| panic!("{ctx}: json {e}"));
      }
      let has = |key: &str| case.get(key).is_some();
      let bytes = has("cbor") || has("json");
      assert_decoded_budget(case, &ctx);
      let max_depth = case["max_depth"].as_u64().map_or(DATA_DEPTH, |n| n as usize);
      match (str_field(case, "direction"), has("value"), has("error")) {
        ("encode", true, true) if !bytes => {
          let value = str_field(case, "value");
          let reason = case["error"]["reason"].as_str();
          match case["error"]["codec"].as_str() {
            Some(codec @ ("cbor" | "json")) => assert_no_form(codec, reason, &case["type"], value, types, &ctx),
            other => panic!("{ctx}: unknown encode codec {other:?}"),
          }
          continue;
        }
        ("decode", false, true) if bytes => {
          if case["error"]["reason"] == "too deep" {
            assert!(refused_as_too_deep(case, max_depth, &ctx), "{ctx}: input is within max_depth");
          }
          continue;
        }
        ("both" | "decode", true, false) if bytes => {}
        _ => panic!("{ctx}: unknown case shape"),
      }
      let text = str_field(case, "value");
      let d = diag::parse(text).unwrap_or_else(|e| panic!("{ctx}: {e} in {text:?}"));
      assert!(!nests_past(&d, max_depth), "{ctx}: value is above max_depth");
      if let Some(written) = simple_bytes(&d) {
        assert!(!has("json"), "{ctx}: a simple value or undefined has no json form");
        let bytes = hex(str_field(case, "cbor"));
        if case["direction"] == "both" {
          assert_eq!(written, bytes, "{ctx}: value does not encode to cbor");
        }
        assert_eq!(item_end(&bytes, 0), bytes.len(), "{ctx}: cbor is not one item");
        assert!(decodes_to(&bytes, 0, &d), "{ctx}: cbor does not decode to value");
        continue;
      }
      let expected = plain(text, &ctx);
      let Some(cbor) = case["cbor"].as_str() else {
        continue;
      };
      let bytes = hex(cbor);
      if case["direction"] == "both" {
        assert_eq!(encode(&expected), bytes, "{ctx}: value does not encode to cbor");
        if let Some(json) = case["json"].as_str() {
          let rendered = pavia_vectors::json::render(&case["type"], &expected, types).unwrap_or_else(|e| panic!("{ctx}: {e}"));
          assert_eq!(rendered, json, "{ctx}: json is not the canonical form of value");
        }
      }
      if case["normalizes"] != true {
        assert!(
          item_end(&bytes, 0) == bytes.len() && decodes_to(&bytes, 0, &d),
          "{ctx}: cbor does not decode to value"
        );
      }
    }
  }
  assert!(!cases.is_empty());
}

/// What a decoder charges for a `cbor` item at least, by the protocol unit of §12.3: 32 for each
/// value, map key and tag, plus the bytes of each text or byte string.
fn cbor_cost(item: &Value) -> u64 {
  const UNIT: u64 = 32;
  match item {
    Value::Text(text) => UNIT + text.len() as u64,
    Value::Bytes(bytes) => UNIT + bytes.len() as u64,
    Value::Array(items) => UNIT + items.iter().map(cbor_cost).sum::<u64>(),
    Value::Map(entries) => {
      UNIT
        + entries
          .iter()
          .map(|(key, item)| cbor_cost(key) + cbor_cost(item))
          .sum::<u64>()
    }
    Value::Tag(_, inner) => UNIT + cbor_cost(inner),
    Value::Integer(_) | Value::Float(_) | Value::Bool(_) | Value::Null => UNIT,
    other => panic!("{other:?} has no cost here"),
  }
}

/// What a decoder charges for a `json` value at least, by the same unit: an object key is a value.
fn json_cost(item: &Json) -> u64 {
  const UNIT: u64 = 32;
  match item {
    Json::String(text) => UNIT + text.len() as u64,
    Json::Array(items) => UNIT + items.iter().map(json_cost).sum::<u64>(),
    Json::Object(entries) => {
      UNIT
        + entries
          .iter()
          .map(|(key, item)| UNIT + key.len() as u64 + json_cost(item))
          .sum::<u64>()
    }
    Json::Null | Json::Bool(_) | Json::Number(_) => UNIT,
  }
}

/// How many keys a `cbor` map may have, with integer, text or byte-string keys, to cost exactly the
/// protocol unit in every receiver (spec 12.3).
const EXACT_MAP_KEYS: usize = 16;

/// Whether every map in `item`, at any depth, has at most [`EXACT_MAP_KEYS`] keys, all integers,
/// text or byte strings, so its cost is the protocol unit whatever a receiver keeps to check keys.
fn exact_maps(item: &Value) -> bool {
  match item {
    Value::Array(items) => items.iter().all(exact_maps),
    Value::Map(entries) => {
      entries.len() <= EXACT_MAP_KEYS
        && entries
          .iter()
          .all(|(key, item)| matches!(key, Value::Integer(_) | Value::Text(_) | Value::Bytes(_)) && exact_maps(item))
    }
    Value::Tag(_, inner) => exact_maps(inner),
    _ => true,
  }
}

#[test]
fn exact_maps_stop_at_16_keys_and_at_a_composite_key() {
  let map = |keys: Vec<Value>| Value::Map(keys.into_iter().map(|key| (key, Value::Null)).collect());
  let integers = |count: u64| (0..count).map(|key| Value::Integer(key.into())).collect::<Vec<_>>();
  assert!(exact_maps(&map(integers(16))));
  assert!(!exact_maps(&map(integers(17))));
  assert!(!exact_maps(&map(vec![Value::Array(vec![Value::Null])])));
  assert!(!exact_maps(&map(vec![Value::Float(1.5)])));
  assert!(exact_maps(&map(vec![Value::Text("a".into()), Value::Bytes(vec![1])])));
  let nested = Value::Array(vec![Value::Tag(1, Box::new(map(integers(17))))]);
  assert!(!exact_maps(&nested));
}

/// A case with `max_decoded` is accepted at exactly the cost of its value and of each input it
/// gives, and a refusal is for going one unit over: its input costs `max_decoded` plus one. The
/// cost is computed here from the diagnostic value and from the inputs, not by `pavia-proto`.
fn assert_decoded_budget(case: &Json, ctx: &str) {
  let reason = case["error"]["reason"].as_str();
  let Some(budget) = case["max_decoded"].as_u64() else {
    assert_ne!(
      reason,
      Some("over budget"),
      "{ctx}: a refusal for the budget sets max_decoded"
    );
    return;
  };
  assert_eq!(case["direction"], "decode", "{ctx}: max_decoded is on decode cases only");
  if let Some(text) = case["cbor"].as_str() {
    assert!(
      exact_maps(&decode(&hex(text))),
      "{ctx}: a max_decoded case has no map past {EXACT_MAP_KEYS} keys or with a key that is not an integer, text or bytes"
    );
  }
  if let Some(text) = case["value"].as_str() {
    assert!(
      exact_maps(&plain(text, ctx)),
      "{ctx}: the value of a max_decoded case has a map outside the exact class"
    );
  }
  let cbor_input = case["cbor"].as_str().map(|text| cbor_cost(&decode(&hex(text))));
  let json_input = case["json"]
    .as_str()
    .map(|text| json_cost(&serde_json::from_str::<Json>(text).unwrap_or_else(|e| panic!("{ctx}: json {e}"))));
  if case.get("error").is_some() {
    assert_eq!(reason, Some("over budget"), "{ctx}: the refusal is for the budget");
    let cost = match case["error"]["codec"].as_str() {
      Some("cbor") => cbor_input,
      _ => json_input,
    };
    assert_eq!(
      cost,
      Some(budget + 1),
      "{ctx}: the refused input costs one more than max_decoded"
    );
    return;
  }
  let value = cbor_cost(&plain(str_field(case, "value"), ctx));
  assert_eq!(value, budget, "{ctx}: the value costs max_decoded");
  for cost in [cbor_input, json_input].into_iter().flatten() {
    assert_eq!(cost, budget, "{ctx}: an input costs max_decoded");
  }
}

/// The one encoding of a value that holds a simple value or `undefined` at any depth, which
/// `ciborium` has no form for: their major type 7 heads (RFC 8949 §3.3, `undefined` is simple value
/// 23) and the heads of the arrays, maps and tags around them are written here, and every other
/// item by `ciborium`. `None` for a value that holds neither, which `ciborium` writes whole.
fn simple_bytes(d: &Diag) -> Option<Vec<u8>> {
  if !holds_simple(d) {
    return None;
  }
  let mut out = Vec::new();
  write_holding_simple(d, &mut out);
  Some(out)
}

/// Whether `d` holds a simple value or `undefined` at any depth.
fn holds_simple(d: &Diag) -> bool {
  match d {
    Diag::Simple(_) | Diag::Undefined => true,
    Diag::Array(items) => items.iter().any(holds_simple),
    Diag::Map { entries, .. } => entries.iter().any(|(k, v)| holds_simple(k) || holds_simple(v)),
    Diag::Tag(_, inner) => holds_simple(inner),
    _ => false,
  }
}

/// Appends `d` to `out` as [`simple_bytes`] writes it. A simple value from 20 to 31 has no form of
/// its own (20 to 23 are false, true, null and undefined, and 24 to 31 are reserved).
fn write_holding_simple(d: &Diag, out: &mut Vec<u8>) {
  match d {
    Diag::Undefined => out.extend(cbor_head_bytes(7, 23)),
    Diag::Simple(n) if (20..=31).contains(n) => panic!("simple({n}) has no cbor form"),
    Diag::Simple(n) => out.extend(cbor_head_bytes(7, u64::from(*n))),
    Diag::Array(items) => {
      out.extend(cbor_head_bytes(4, items.len() as u64));
      items.iter().for_each(|item| write_holding_simple(item, out));
    }
    Diag::Map { entries, .. } => {
      out.extend(cbor_head_bytes(5, entries.len() as u64));
      for (key, value) in entries {
        write_holding_simple(key, out);
        write_holding_simple(value, out);
      }
    }
    Diag::Tag(tag, inner) => {
      out.extend(cbor_head_bytes(6, *tag));
      write_holding_simple(inner, out);
    }
    other => out.extend(encode(&other.to_cbor().unwrap_or_else(|e| panic!("{e}")))),
  }
}

/// The argument of the item head at `pos` in `bytes`, as [`cbor_head`] reads it, and the position
/// after the head; 0 for an indefinite length.
fn head_argument(bytes: &[u8], pos: usize) -> (u64, usize) {
  let mut at = pos;
  let (_, _, argument) = cbor_head(bytes, &mut at).unwrap_or_else(|e| panic!("head at {pos}: {e}"));
  (argument, at)
}

/// Where each item inside the array, map or tag at `pos` starts, in any valid encoding, indefinite
/// lengths included, and where the container ends.
fn children(bytes: &[u8], pos: usize) -> (Vec<usize>, usize) {
  let (argument, mut at) = head_argument(bytes, pos);
  let count = match bytes[pos] >> 5 {
    _ if bytes[pos] & 0x1f == 31 => None,
    4 => Some(argument),
    5 => Some(argument * 2),
    6 => Some(1),
    _ => Some(0),
  };
  let mut starts = Vec::new();
  while count.map_or_else(|| bytes[at] != 0xff, |count| starts.len() as u64 != count) {
    starts.push(at);
    at = item_end(bytes, at);
  }
  (starts, if count.is_none() { at + 1 } else { at })
}

/// The end of the CBOR item at `pos` in `bytes`, in any valid encoding.
fn item_end(bytes: &[u8], pos: usize) -> usize {
  let (argument, at) = head_argument(bytes, pos);
  match (bytes[pos] >> 5, bytes[pos] & 0x1f) {
    (2..=6, 31) | (4..=6, _) => children(bytes, pos).1,
    (2 | 3, _) => at + argument as usize,
    _ => at,
  }
}

/// Whether the CBOR item at `pos` in `bytes` holds a simple value other than `false`, `true` and
/// `null`, `undefined` included, which `ciborium` reads as `null` or refuses.
fn bytes_hold_simple(bytes: &[u8], pos: usize) -> bool {
  match (bytes[pos] >> 5, bytes[pos] & 0x1f) {
    (7, info) => info < 20 || info == 23 || info == 24,
    (4..=6, _) => children(bytes, pos).0.into_iter().any(|at| bytes_hold_simple(bytes, at)),
    _ => false,
  }
}

/// Whether the CBOR item at `pos` in `bytes` decodes to `expected`, a value [`simple_bytes`]
/// writes: simple values, `undefined` and the arrays, maps and tags around them are read here, map
/// entries in any order, and every other item by `ciborium`.
fn decodes_to(bytes: &[u8], pos: usize, expected: &Diag) -> bool {
  if !holds_simple(expected) {
    let value = expected.to_cbor().unwrap_or_else(|e| panic!("{e}"));
    return !bytes_hold_simple(bytes, pos) && same(&decode(&bytes[pos..item_end(bytes, pos)]), &value);
  }
  let (starts, _) = children(bytes, pos);
  match (bytes[pos] >> 5, expected) {
    (7, Diag::Undefined) => bytes[pos] == 0xf7,
    (7, Diag::Simple(n)) => bytes[pos..item_end(bytes, pos)] == cbor_head_bytes(7, u64::from(*n)),
    (6, Diag::Tag(tag, inner)) => head_argument(bytes, pos).0 == *tag && decodes_to(bytes, starts[0], inner),
    (4, Diag::Array(items)) => {
      starts.len() == items.len() && starts.iter().zip(items).all(|(at, item)| decodes_to(bytes, *at, item))
    }
    (5, Diag::Map { entries, .. }) => {
      starts.len() == entries.len() * 2
        && entries.iter().all(|(key, value)| {
          starts
            .chunks(2)
            .any(|pair| decodes_to(bytes, pair[0], key) && decodes_to(bytes, pair[1], value))
        })
    }
    _ => false,
  }
}

/// An `encode` case: its value has no `json` form, so the oracle refuses to write it. A value that
/// holds a simple value or `undefined` at any depth has no `json` form (§12.3) and no `ciborium`
/// form either, and never reaches the oracle.
fn assert_no_json_form(ty: &Json, text: &str, types: &serde_json::Map<String, Json>, ctx: &str) {
  let d = diag::parse(text).unwrap_or_else(|e| panic!("{ctx}: {e} in {text:?}"));
  if holds_simple(&d) {
    return;
  }
  let value = d.to_cbor().unwrap_or_else(|e| panic!("{ctx}: {e}"));
  assert!(
    pavia_vectors::json::render(ty, &value, types).is_err(),
    "{ctx}: the json oracle writes a value that has no json form"
  );
}

/// The depth limit encoders check against, and the least depth every receiver accepts (§12.3).
const DATA_DEPTH: usize = 16;

/// Whether a value nests past a depth limit of `limit` as §12.3 counts it: arrays and maps more
/// than `limit` deep, or more than `limit` tags along one path from the root.
fn nests_past(d: &Diag, limit: usize) -> bool {
  depth(d) > limit || tags_on_a_path(d) > limit
}

/// The most tags on one path from the root of a value to an item, in one run or spread between
/// arrays and maps (§12.3).
fn tags_on_a_path(d: &Diag) -> usize {
  match d {
    Diag::Tag(_, inner) => 1 + tags_on_a_path(inner),
    Diag::Array(items) => items.iter().map(tags_on_a_path).max().unwrap_or(0),
    Diag::Map { entries, .. } => entries
      .iter()
      .map(|(k, v)| tags_on_a_path(k).max(tags_on_a_path(v)))
      .max()
      .unwrap_or(0),
    _ => 0,
  }
}

/// How deep the CBOR item at `pos` in `bytes` nests in arrays and maps, and the most tags on one
/// path from it, in any valid encoding, read with no limit (§5.4.1, §12.3).
fn nesting(bytes: &[u8], pos: usize) -> (usize, usize) {
  let inner = || children(bytes, pos).0.into_iter().map(|at| nesting(bytes, at));
  match bytes[pos] >> 5 {
    4 | 5 => inner().fold((1, 0), |(depth, tags), (d, t)| (depth.max(d + 1), tags.max(t))),
    6 => inner().fold((0, 1), |(depth, tags), (d, t)| (depth.max(d), tags.max(t + 1))),
    _ => (0, 0),
  }
}

/// A `too deep` decode case: its `cbor` or `json` input, read with no limit, nests past `limit`.
fn refused_as_too_deep(case: &Json, limit: usize, ctx: &str) -> bool {
  match case["error"]["codec"].as_str() {
    Some("cbor") => {
      let (depth, tags) = nesting(&hex(str_field(case, "cbor")), 0);
      depth > limit || tags > limit
    }
    Some("json") => {
      let input: Json = serde_json::from_str(str_field(case, "json")).unwrap_or_else(|e| panic!("{ctx}: json {e}"));
      json_levels(&input) > limit
    }
    other => panic!("{ctx}: unknown decode codec {other:?}"),
  }
}

/// The first instant RFC 3339 writes, 0000-01-01T00:00:00.000Z, in milliseconds since the epoch.
const MIN_MILLIS: i128 = -62_167_219_200_000;

/// The last instant RFC 3339 writes, 9999-12-31T23:59:59.999Z, in milliseconds since the epoch.
const MAX_MILLIS: i128 = 253_402_300_799_999;

/// An `encode` case: by its `reason`, its value has no form in `codec`. In `json`, `not json` is a
/// value the json oracle refuses to write. In `cbor`, `reserved simple value` is a simple value from
/// 20 to 31, which has no CBOR form of its own (20 to 23 are false, true, null and undefined, and 24
/// to 31 are reserved), and `duplicate key` a map with one key twice, which no CBOR encoder writes
/// (RFC 8949 §5.6). In either codec, `out of range` is a value outside its type and `unknown
/// variant` a variant name its enum does not declare. `too deep` is, in either codec, arrays and
/// maps nested past 16 or more than 16 tags along a path, though a json encoder stops at the first
/// tag with `not json`. The value has none of the other problems [`ENCODE_REASONS`] names, since an
/// encoder may report any one of a value's problems (§12.3).
fn assert_no_form(codec: &str, reason: Option<&str>, ty: &Json, text: &str, types: &serde_json::Map<String, Json>, ctx: &str) {
  let d = diag::parse(text).unwrap_or_else(|e| panic!("{ctx}: {e} in {text:?}"));
  for other in ENCODE_REASONS {
    if Some(other) != reason && refused_for(codec, other, ty, &d, types) == Some(true) {
      panic!("{ctx}: the value is also {other} in {codec}");
    }
  }
  if (codec, reason) == ("json", Some("not json")) {
    return assert_no_json_form(ty, text, types, ctx);
  }
  let holds = reason
    .and_then(|reason| refused_for(codec, reason, ty, &d, types))
    .unwrap_or_else(|| panic!("{ctx}: unknown {codec} encode reason {reason:?}"));
  assert!(holds, "{ctx}: the value has a {codec} form");
}

/// The reasons of an `encode` case that the oracle judges on the value, every one but `not json`.
const ENCODE_REASONS: [&str; 5] = [
  "reserved simple value",
  "duplicate key",
  "out of range",
  "unknown variant",
  "too deep",
];

/// Whether `d`, of type `ty`, has the problem `reason` names in `codec`, or `None` when `reason` is
/// not an `encode` reason of `codec` that [`assert_no_form`] judges on the value.
fn refused_for(codec: &str, reason: &str, ty: &Json, d: &Diag, types: &serde_json::Map<String, Json>) -> Option<bool> {
  Some(match (codec, reason) {
    ("cbor", "reserved simple value") => holds_simple_without_cbor_form(d),
    ("cbor", "duplicate key") => holds_duplicate_key(d),
    (_, "out of range") => outside_its_type(resolved(ty, types), d),
    (_, "unknown variant") => names_an_undeclared_variant(resolved(ty, types), d),
    (_, "too deep") => nests_past(d, DATA_DEPTH),
    _ => return None,
  })
}

/// `ty` with every `ref` and `alias` followed.
fn resolved<'t>(ty: &'t Json, types: &'t serde_json::Map<String, Json>) -> &'t Json {
  if let Some(name) = ty.get("ref").and_then(Json::as_str) {
    return resolved(types.get(name).unwrap_or_else(|| panic!("unknown type {name}")), types);
  }
  ty.get("alias").map_or(ty, |inner| resolved(inner, types))
}

/// Whether `d` lies outside the primitive `ty`: an integer past its range, a float with no exact
/// binary32 form for `f32`, or a timestamp outside 0000-01-01 to 9999-12-31.
fn outside_its_type(ty: &Json, d: &Diag) -> bool {
  let integer = |d: &Diag| match d {
    Diag::Uint(n) => Some(i128::from(*n)),
    Diag::Nint(n) => Some(-1 - i128::from(*n)),
    _ => None,
  };
  let range = |name: &str| match name {
    "u8" => Some((0, i128::from(u8::MAX))),
    "u16" => Some((0, i128::from(u16::MAX))),
    "u32" => Some((0, i128::from(u32::MAX))),
    "u64" => Some((0, i128::from(u64::MAX))),
    "i8" => Some((i128::from(i8::MIN), i128::from(i8::MAX))),
    "i16" => Some((i128::from(i16::MIN), i128::from(i16::MAX))),
    "i32" => Some((i128::from(i32::MIN), i128::from(i32::MAX))),
    "i64" => Some((i128::from(i64::MIN), i128::from(i64::MAX))),
    _ => None,
  };
  match (ty.as_str(), d) {
    (Some("f32"), Diag::Float(x)) => x.is_finite() && f64::from(*x as f32) != *x,
    (Some("timestamp"), Diag::Tag(1, content)) => {
      let millis = match content.as_ref() {
        Diag::Float(seconds) if seconds.is_finite() => Some((seconds * 1000.0).round() as i128),
        Diag::Float(_) => None,
        other => integer(other).map(|seconds| seconds * 1000),
      };
      millis.is_none_or(|millis| !(MIN_MILLIS..=MAX_MILLIS).contains(&millis))
    }
    (Some(name), _) => range(name)
      .zip(integer(d))
      .is_some_and(|((low, high), n)| !(low..=high).contains(&n)),
    _ => false,
  }
}

/// Whether `d` is a variant of the enum `ty`, as a name or a one-entry map, that `ty` does not declare.
fn names_an_undeclared_variant(ty: &Json, d: &Diag) -> bool {
  let Some(variants) = ty.get("enum").and_then(|e| e["variants"].as_array()) else {
    return false;
  };
  let name = match d {
    Diag::Text(name) => name,
    Diag::Map { entries, .. } if entries.len() == 1 => match &entries[0].0 {
      Diag::Text(name) => name,
      _ => return false,
    },
    _ => return false,
  };
  variants.iter().all(|variant| variant["name"] != name.as_str())
}

fn holds_duplicate_key(d: &Diag) -> bool {
  match d {
    Diag::Array(items) => items.iter().any(holds_duplicate_key),
    Diag::Map { entries, .. } => {
      entries
        .iter()
        .enumerate()
        .any(|(i, (key, _))| entries[..i].iter().any(|(earlier, _)| same_key(earlier, key)))
        || entries.iter().any(|(k, v)| holds_duplicate_key(k) || holds_duplicate_key(v))
    }
    Diag::Tag(_, item) => holds_duplicate_key(item),
    _ => false,
  }
}

/// Whether two map keys are one key by spec 12.3: integers, text and byte strings by value, and any
/// other key by its canonical CBOR bytes with every NaN written as `f9 7e 00`.
fn same_key(a: &Diag, b: &Diag) -> bool {
  let by_value = |d: &Diag| {
    matches!(
      d,
      Diag::Uint(_) | Diag::Nint(_) | Diag::Text(_) | Diag::Bytes(_) | Diag::Simple(_) | Diag::Undefined
    )
  };
  if by_value(a) || by_value(b) {
    return a == b;
  }
  key_bytes(a) == key_bytes(b)
}

fn key_bytes(key: &Diag) -> Vec<u8> {
  diag_bytes(&fold_nan(key))
}

fn fold_nan(d: &Diag) -> Diag {
  match d {
    Diag::Float(f) if f.is_nan() => Diag::Float(f64::NAN),
    Diag::Array(items) => Diag::Array(items.iter().map(fold_nan).collect()),
    Diag::Map { entries, open } => Diag::Map {
      entries: entries.iter().map(|(k, v)| (fold_nan(k), fold_nan(v))).collect(),
      open: *open,
    },
    Diag::Tag(tag, inner) => Diag::Tag(*tag, Box::new(fold_nan(inner))),
    other => other.clone(),
  }
}

fn holds_simple_without_cbor_form(d: &Diag) -> bool {
  match d {
    Diag::Simple(20..=31) => true,
    Diag::Array(items) => items.iter().any(holds_simple_without_cbor_form),
    Diag::Map { entries, .. } => entries
      .iter()
      .any(|(k, v)| holds_simple_without_cbor_form(k) || holds_simple_without_cbor_form(v)),
    Diag::Tag(_, item) => holds_simple_without_cbor_form(item),
    _ => false,
  }
}

#[test]
fn a_cbor_encode_case_whose_value_has_a_cbor_form_fails() {
  for (reason, text) in [
    ("reserved simple value", "false"),
    ("reserved simple value", "simple(19)"),
    ("reserved simple value", "[simple(32)]"),
    ("reserved simple value", "undefined"),
    ("reserved simple value", "{\"a\": 1, \"a\": 2}"),
    ("duplicate key", "{\"a\": 1, \"b\": 1}"),
    ("duplicate key", "{1: 2, \"1\": 2}"),
    ("duplicate key", "simple(20)"),
    ("unknown", "simple(20)"),
    ("not json", "simple(20)"),
  ] {
    let taken = std::panic::catch_unwind(|| assert_no_cbor_form(reason, text));
    assert!(taken.is_err(), "{text} passes as a value with no cbor form for {reason}");
  }
  assert_no_cbor_form("reserved simple value", "[1, {2: 32(simple(20))}]");
  assert_no_cbor_form("duplicate key", "[1, {2: 32({[3]: 1, [3]: 2})}]");
}

#[test]
fn an_encode_case_whose_value_has_a_second_problem_fails() {
  let deep = |item: &str| in_arrays(17, item);
  for (reason, text) in [
    ("too deep", deep("simple(20)")),
    ("reserved simple value", deep("simple(20)")),
    ("duplicate key", deep("{\"a\": 1, \"a\": 2}")),
    ("reserved simple value", "{\"a\": simple(20), \"a\": 2}".to_owned()),
  ] {
    let taken = std::panic::catch_unwind(|| assert_no_cbor_form(reason, &text));
    assert!(taken.is_err(), "{text} passes as a value with one problem for {reason}");
  }
}

#[test]
fn a_not_json_case_whose_value_is_also_too_deep_inside_a_tag_fails() {
  let types = serde_json::Map::new();
  for text in [in_tags(17, "0"), in_tags(1, &in_arrays(17, "1"))] {
    let taken = std::panic::catch_unwind(|| assert_no_form("json", Some("not json"), &Json::from("any"), &text, &types, &text));
    assert!(taken.is_err(), "{text} passes as a json value with one problem");
  }
  for text in [in_tags(16, "0"), in_tags(1, &in_arrays(16, "1"))] {
    assert_no_form("json", Some("not json"), &Json::from("any"), &text, &types, &text);
  }
}

fn assert_no_cbor_form(reason: &str, text: &str) {
  assert_no_form("cbor", Some(reason), &Json::from("any"), text, &serde_json::Map::new(), text);
}

/// The diagnostic text of `item` inside `levels` arrays, one in the other.
fn in_arrays(levels: usize, item: &str) -> String {
  format!("{}{item}{}", "[".repeat(levels), "]".repeat(levels))
}

/// The diagnostic text of `item` inside a run of `count` tags 1.
fn in_tags(count: usize, item: &str) -> String {
  format!("{}{item}{}", "1(".repeat(count), ")".repeat(count))
}

#[test]
fn a_typed_encode_case_whose_value_fits_its_type_fails() {
  let types: serde_json::Map<String, Json> = serde_json::from_str(
    r#"{"Mode": {"enum": {"variants": [{"name": "Idle"}, {"name": "Busy", "type": "u8"}], "open": true}},
        "Small": {"alias": "u8"}}"#,
  )
  .expect("types");
  let deep = |levels: usize| in_arrays(levels, "1");
  let tags = |count: usize| in_tags(count, "0");
  let mode = serde_json::json!({"ref": "Mode"});
  let small = serde_json::json!({"ref": "Small"});
  let check = |codec: &str, reason: &str, ty: &Json, text: &str| {
    std::panic::catch_unwind(|| assert_no_form(codec, Some(reason), ty, text, &types, text)).is_ok()
  };
  for codec in ["cbor", "json"] {
    for (reason, ty, text, outside) in [
      ("out of range", Json::from("u8"), "255".to_owned(), false),
      ("out of range", Json::from("u8"), "256".to_owned(), true),
      ("out of range", small.clone(), "256".to_owned(), true),
      ("out of range", Json::from("i8"), "-128".to_owned(), false),
      ("out of range", Json::from("i8"), "-129".to_owned(), true),
      ("out of range", Json::from("u32"), "4294967296".to_owned(), true),
      ("out of range", Json::from("u64"), "18446744073709551615".to_owned(), false),
      ("out of range", Json::from("u64"), "-1".to_owned(), true),
      ("out of range", Json::from("i64"), "-9223372036854775808".to_owned(), false),
      ("out of range", Json::from("i64"), "-9223372036854775809".to_owned(), true),
      ("out of range", Json::from("i64"), "9223372036854775808".to_owned(), true),
      ("out of range", Json::from("f32"), "0.5".to_owned(), false),
      ("out of range", Json::from("f32"), "NaN".to_owned(), false),
      ("out of range", Json::from("f32"), "0.1".to_owned(), true),
      ("out of range", Json::from("f64"), "0.1".to_owned(), false),
      (
        "out of range",
        Json::from("timestamp"),
        "1(253402300799.999)".to_owned(),
        false,
      ),
      ("out of range", Json::from("timestamp"), "1(253402300800)".to_owned(), true),
      ("out of range", Json::from("timestamp"), "1(-62167219200)".to_owned(), false),
      (
        "out of range",
        Json::from("timestamp"),
        "1(-62167219200.001)".to_owned(),
        true,
      ),
      ("unknown variant", mode.clone(), "\"Idle\"".to_owned(), false),
      ("unknown variant", mode.clone(), "{\"Busy\": 1}".to_owned(), false),
      ("unknown variant", mode.clone(), "\"Gone\"".to_owned(), true),
      ("unknown variant", mode.clone(), "{\"Gone\": 1}".to_owned(), true),
      ("unknown variant", Json::from("string"), "\"Gone\"".to_owned(), false),
      ("too deep", Json::from("any"), deep(16), false),
      ("too deep", Json::from("any"), deep(17), true),
      ("too deep", Json::from("any"), tags(16), false),
      ("too deep", Json::from("any"), tags(17), true),
      ("too deep", Json::from("any"), in_tags(1, &deep(17)), true),
      ("too deep", Json::from("any"), in_arrays(17, "1(0)"), true),
    ] {
      assert_eq!(check(codec, reason, &ty, &text), outside, "{codec} {reason} {ty} {text}");
    }
  }
  assert!(
    !check("cbor", "not json", &Json::from("any"), "h'01'"),
    "not json is a json reason"
  );
  assert!(
    !check("json", "duplicate key", &Json::from("any"), "{\"a\": 1, \"a\": 2}"),
    "a cbor reason"
  );
}

#[test]
fn float_keys_are_one_key_when_their_canonical_bytes_match() {
  let holds = |text: &str| holds_duplicate_key(&diag::parse(text).unwrap_or_else(|e| panic!("{text}: {e}")));
  assert!(holds("{NaN: 1, NaN: 2}"), "every NaN is one key");
  assert!(holds("{[NaN]: 1, [NaN]: 2}"), "a NaN inside a key folds too");
  assert!(!holds("{0.0: 1, -0.0: 2}"), "0.0 and -0.0 are two keys");
  assert!(!holds("{1: 1, 1.0: 2}"), "an integer and a float are two keys");
  assert_eq!(
    key_bytes(&Diag::Float(-f64::NAN)),
    [0xf9, 0x7e, 0x00],
    "a NaN key is written as f9 7e 00"
  );
}

#[test]
fn the_oracle_never_reads_undefined_as_null() {
  let reads = |bytes: &str, text: &str| decodes_to(&hex(bytes), 0, &diag::parse(text).unwrap());
  assert!(reads("f6", "null"));
  assert!(reads("81 f6", "[null]"));
  assert!(!reads("f7", "null"), "undefined read as null");
  assert!(!reads("81 f7", "[null]"), "undefined in a list read as null");
  assert!(!reads("a1 61 78 f7", "{\"x\": null}"), "undefined in a map read as null");
}

#[test]
fn an_encode_case_whose_value_has_a_json_form_fails() {
  let types = serde_json::Map::new();
  let taken = std::panic::catch_unwind(|| assert_no_json_form(&Json::from("any"), "1", &types, "1"));
  assert!(taken.is_err(), "1 passes as a value with no json form");
  for text in ["[simple(16)]", "{\"x\": undefined}"] {
    assert_no_json_form(&Json::from("any"), text, &types, text);
  }
}

fn client_script_cases() -> HashSet<String> {
  let mut cases = HashSet::new();
  for path in files("scripts") {
    let doc = load(&path);
    if doc["runner"] != "client" {
      continue;
    }
    let name = path.file_stem().unwrap().to_string_lossy().into_owned();
    for case in doc["cases"].as_array().expect("cases") {
      cases.insert(case_ctx("scripts", &name, str_field(case, "id")));
    }
  }
  cases
}

#[test]
fn scripts_parse_and_captures_resolve() {
  let client = client_script_cases();
  assert!(!client.is_empty(), "no client scripts found");
  for (ctx, case) in unique_ids("scripts") {
    let concrete = if client.contains(&ctx) { "expect" } else { "send" };
    let mut captured: HashSet<String> = HashSet::new();
    let steps = case["steps"].as_array().expect("steps");
    if concrete == "expect" {
      let hello = steps.first().and_then(|step| step.get("send"));
      assert!(
        hello.is_some_and(|send| uint(&send["type"]) == Some(1)),
        "{ctx}: the first step is a send of HELLO"
      );
    }
    let misplaced = misplaced_client_keys(&case, concrete == "expect");
    assert!(misplaced.is_empty(), "{ctx}: {misplaced:?} belong to client scripts");
    let problems = handler_problems(&case);
    assert!(problems.is_empty(), "{ctx}: {problems:?}");
    for (i, step) in steps.iter().enumerate() {
      let (verb, body) = step.as_object().and_then(|o| o.iter().next()).expect("one verb");
      if verb != "send" && verb != "expect" {
        continue;
      }
      assert!(uint(&body["stream"]).is_some(), "{ctx} step {i}: {verb} names its stream");
      if concrete == "expect" {
        assert!(
          body.get("capture").is_none(),
          "{ctx} step {i}: a client script captures nothing"
        );
      }
      for key in ["header", "data"] {
        let Some(text) = body[key].as_str() else {
          continue;
        };
        let d = diag::parse(text).unwrap_or_else(|e| panic!("{ctx} step {i}: {e}"));
        if verb == concrete {
          assert_eq!(
            count_patterns(&d),
            d.refs().len(),
            "{ctx} step {i}: {verb} may use $name but not * or ..."
          );
        }
        if concrete == "expect" && verb == "send" && matches!(uint(&body["type"]), Some(16 | 17)) {
          assert_eq!(count_patterns(&d), 0, "{ctx} step {i}: a CALL or ITEM send is concrete");
        }
        if concrete == "expect" {
          assert!(d.refs().is_empty(), "{ctx} step {i}: a client script uses no $name");
        }
        for name in d.refs() {
          assert!(captured.contains(name), "{ctx} step {i}: ${name} used before capture");
        }
      }
      if let Some(capture) = body["capture"].as_object() {
        captured.extend(capture.keys().cloned());
      }
    }
    if concrete == "expect" {
      let problems = send_problems(steps);
      assert!(problems.is_empty(), "{ctx}: the client's send rule: {problems:?}");
    }
    if ctx.contains("abuse") {
      let last = steps.last().and_then(|s| s.as_object()).expect("steps");
      assert!(
        last.contains_key("expect_close"),
        "{ctx}: abuse script must end with expect_close"
      );
    }
  }
}

/// The keys of `case` that only a client script may carry, when `case` is not one.
fn misplaced_client_keys(case: &Json, client: bool) -> Vec<&'static str> {
  ["handlers", "disclose_internal_errors", "notify_queue"]
    .into_iter()
    .filter(|key| !client && case.get(key).is_some())
    .collect()
}

/// What is wrong with the `handlers` of `case`: a key that is not a `service/method` path, or a
/// `returns` that does not parse or holds a pattern.
fn handler_problems(case: &Json) -> Vec<String> {
  let mut problems = Vec::new();
  for (method, handler) in case.get("handlers").and_then(Json::as_object).into_iter().flatten() {
    if !is_method_path(method) {
      problems.push(format!("handler {method} is not a service/method path"));
    }
    let returns = handler.get("returns").and_then(Json::as_str).map(|text| ("returns", text));
    let yields = handler
      .get("yields")
      .and_then(Json::as_array)
      .into_iter()
      .flatten()
      .filter_map(Json::as_str)
      .map(|text| ("yields", text));
    for (field, text) in returns.into_iter().chain(yields) {
      match diag::parse(text) {
        Ok(d) if count_patterns(&d) > 0 => problems.push(format!("{method} {field} a pattern")),
        Ok(_) => {}
        Err(e) => problems.push(format!("{method} {field}: {e}")),
      }
    }
  }
  problems
}

/// The two halves of a call: the client's request items, open on a client or bidirectional stream until its
/// END, and the server's answer, open until its END on a server or bidirectional stream, its RESULT on a unary
/// call or a client stream, or its ERROR. The call is done when both have ended.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Half {
  Client,
  Server,
}

/// What a client send needs still open: its client half, or the call (either half).
#[derive(Clone, Copy)]
enum Needs {
  Half(Half),
  Call,
}

const BOTH: &[Half] = &[Half::Client, Half::Server];

/// A frame a client sends on an open stream: the CALL shapes (header key 5) that allow it, what must still be
/// open for it, the halves it ends, and whether it goes only once.
struct Send {
  name: &'static str,
  opener: &'static str,
  shapes: Option<&'static [u64]>,
  needs: Needs,
  ends: &'static [Half],
  once: bool,
}

const UPLOADS: &[u64] = &[2, 3];
const DOWNLOADS: &[u64] = &[1, 3];
const UPLOAD_CALL: &str = "client-stream or bidi CALL send";
const DOWNLOAD_CALL: &str = "server-stream or bidi CALL send";

/// The frames a client sends on its own (even) stream after its CALL; the TypeScript suite holds the same
/// tables.
const CLIENT_SENDS: [(u64, Send); 4] = [
  (
    17,
    Send {
      name: "an ITEM",
      opener: UPLOAD_CALL,
      shapes: Some(UPLOADS),
      needs: Needs::Half(Half::Client),
      ends: &[],
      once: false,
    },
  ),
  (
    18,
    Send {
      name: "an END",
      opener: UPLOAD_CALL,
      shapes: Some(UPLOADS),
      needs: Needs::Half(Half::Client),
      ends: &[Half::Client],
      once: true,
    },
  ),
  (
    21,
    Send {
      name: "a CANCEL",
      opener: "CALL send",
      shapes: None,
      needs: Needs::Call,
      ends: BOTH,
      once: true,
    },
  ),
  (
    22,
    Send {
      name: "a CREDIT",
      opener: DOWNLOAD_CALL,
      shapes: Some(DOWNLOADS),
      needs: Needs::Call,
      ends: &[],
      once: false,
    },
  ),
];

const EXPECTED_CALL: &str = "CALL expected on it";
const EXPECTED_DOWNLOAD: &str = "server-stream or bidi CALL expected on it";
const EXPECTED_UPLOAD: &str = "client-stream or bidi CALL expected on it";

/// The frames a client sends on a server (odd) stream after the server's CALL, where it is the callee: its ITEMs
/// and END on a server or bidirectional stream, its CREDIT where the server's ITEMs come (client-stream and
/// bidirectional), its RESULT on a unary call or a client stream, and its ERROR on any call. Its own half of the
/// call is the client half here, the server's request items the server half.
const ANSWERS: [(u64, Send); 5] = [
  (
    17,
    Send {
      name: "an ITEM",
      opener: EXPECTED_DOWNLOAD,
      shapes: Some(DOWNLOADS),
      needs: Needs::Half(Half::Client),
      ends: &[],
      once: false,
    },
  ),
  (
    18,
    Send {
      name: "an END",
      opener: EXPECTED_DOWNLOAD,
      shapes: Some(DOWNLOADS),
      needs: Needs::Half(Half::Client),
      ends: &[Half::Client],
      once: true,
    },
  ),
  (
    22,
    Send {
      name: "a CREDIT",
      opener: EXPECTED_UPLOAD,
      shapes: Some(UPLOADS),
      needs: Needs::Call,
      ends: &[],
      once: false,
    },
  ),
  (
    19,
    Send {
      name: "a RESULT",
      opener: EXPECTED_CALL,
      shapes: Some(&[0, 2]),
      needs: Needs::Call,
      ends: BOTH,
      once: true,
    },
  ),
  (
    20,
    Send {
      name: "an ERROR",
      opener: EXPECTED_CALL,
      shapes: None,
      needs: Needs::Call,
      ends: BOTH,
      once: true,
    },
  ),
];

/// A server frame that ends halves of a client's call: its name, the CALL shapes it does so on, and the halves.
struct Ending {
  name: &'static str,
  shapes: Option<&'static [u64]>,
  ends: &'static [Half],
}

/// The server's frames on a client's stream that end halves of its call, each with the CALL shapes it does so
/// on (all when none are named): RESULT answers a unary call or a client stream, END a server or bidirectional
/// stream, and ERROR any call.
const ENDINGS: [(u64, Ending); 3] = [
  (
    19,
    Ending {
      name: "the server's RESULT",
      shapes: Some(&[0, 2]),
      ends: BOTH,
    },
  ),
  (
    20,
    Ending {
      name: "the server's ERROR",
      shapes: None,
      ends: BOTH,
    },
  ),
  (
    18,
    Ending {
      name: "the server's END",
      shapes: Some(DOWNLOADS),
      ends: &[Half::Server],
    },
  ),
];

/// A call on a stream: its shape, the halves still open, what ended each half, and what ended one last.
struct Stream {
  shape: Option<u64>,
  open: HashSet<Half>,
  ended_by: HashMap<Half, String>,
  last: String,
}

impl Stream {
  /// A call the server made with `shape`, which the client answers: its own half is open, and the server's
  /// request half too when the server sends items (client-stream and bidirectional).
  fn answering(shape: u64) -> Self {
    let halves: &[Half] = if UPLOADS.contains(&shape) { BOTH } else { &[Half::Client] };
    Self {
      shape: Some(shape),
      open: halves.iter().copied().collect(),
      ended_by: HashMap::new(),
      last: String::new(),
    }
  }

  /// A call opened with `shape`: a client half only when the client sends items on it.
  fn opened(shape: Option<u64>) -> Self {
    let halves: &[Half] = if shape.is_some_and(|shape| UPLOADS.contains(&shape)) {
      BOTH
    } else {
      &[Half::Server]
    };
    Self {
      shape,
      open: halves.iter().copied().collect(),
      ended_by: HashMap::new(),
      last: String::new(),
    }
  }

  /// Ends the `halves` of this call still open, by `what`.
  fn end(&mut self, halves: &[Half], what: &str) {
    for half in halves {
      if self.open.remove(half) {
        self.ended_by.insert(*half, what.to_owned());
        self.last = what.to_owned();
      }
    }
  }

  /// What ended what a send `needs`, if it has ended: its client half, or the whole call.
  fn ended_for(&self, needs: Needs) -> Option<&str> {
    match needs {
      Needs::Half(half) if !self.open.contains(&half) => self.ended_by.get(&half).map(String::as_str),
      Needs::Call if self.open.is_empty() => Some(&self.last),
      _ => None,
    }
  }
}

struct Transport {
  streams: HashMap<u64, Stream>,
  next_call: u64,
  highest_server: u64,
}

impl Transport {
  fn new() -> Self {
    Self {
      streams: HashMap::new(),
      next_call: 2,
      highest_server: 0,
    }
  }
}

/// The client script `steps` that break the client's send rule, per stream of a transport, each with the rule it
/// breaks: a `send` of CALL opens the next even stream, 2 and then 2 above the last, as the client numbers them
/// (spec 6.1 asks only for rising even IDs). Each call has a server half and, on a client or bidirectional
/// stream, a client half: ITEMs and at most one END go while the client half is open, and END ends it
/// (spec 8.3); the server's END ends the server half of a server or bidirectional stream, and its RESULT on a unary
/// call or a client stream, its ERROR on any call, or the client's CANCEL, ends both. CREDIT (on a server or
/// bidirectional stream, spec 6.4) and CANCEL go while either half is open. An `expect` of CALL opens a server
/// stream only above every server stream before it, and the client answers it with one RESULT or ERROR. A CALL,
/// END, CANCEL, RESULT or ERROR with `repeat` above 1 is sent twice. `close_transport` ends the calls still open
/// and starts the numbering again.
fn send_problems(steps: &[Json]) -> Vec<(usize, String)> {
  let mut transport = Transport::new();
  let mut problems = Vec::new();
  for (i, step) in steps.iter().enumerate() {
    let Some((verb, body)) = step.as_object().and_then(|o| o.iter().next()) else {
      continue;
    };
    if verb == "close_transport" {
      transport = Transport::new();
      continue;
    }
    let Some(stream) = uint(&body["stream"]).filter(|&stream| stream != 0) else {
      continue;
    };
    let call = uint(&body["type"]) == Some(16);
    if verb == "expect" && call && !stream.is_multiple_of(2) && stream > transport.highest_server {
      transport.highest_server = stream;
      let header = body
        .get("header")
        .and_then(Json::as_str)
        .and_then(|text| diag::parse(text).ok());
      let shape = header.as_ref().and_then(shape_of).unwrap_or(0);
      transport.streams.insert(stream, Stream::answering(shape));
    }
    if verb == "expect"
      && uint(&body["type"]) == Some(18)
      && !stream.is_multiple_of(2)
      && let Some(call) = transport.streams.get_mut(&stream)
      && call.shape.is_some_and(|shape| UPLOADS.contains(&shape))
    {
      call.end(&[Half::Server], "the server's END");
    }
    if verb == "expect" && stream.is_multiple_of(2) {
      end_call(body, transport.streams.get_mut(&stream));
    }
    if verb == "send"
      && let Some(problem) = judge(body, stream, &mut transport)
    {
      problems.push((i, problem));
    }
  }
  problems
}

/// Why the `send` of `body` on `stream` breaks the send rule, if it does; ends the halves it ends.
fn judge(body: &Json, stream: u64, transport: &mut Transport) -> Option<String> {
  let repeated = body.get("repeat").is_some_and(|times| uint(times) != Some(1));
  let kind = uint(&body["type"]);
  if kind == Some(16) {
    if stream != transport.next_call {
      return Some(format!(
        "a CALL send opens stream {stream}, not the next client stream {}",
        transport.next_call
      ));
    }
    transport.next_call += 2;
    let header = body
      .get("header")
      .and_then(Json::as_str)
      .and_then(|text| diag::parse(text).ok());
    transport
      .streams
      .insert(stream, Stream::opened(header.as_ref().and_then(shape_of)));
    return repeated.then(|| format!("a CALL send on stream {stream} is repeated: the client sends it once"));
  }
  let table: &[(u64, Send)] = if stream.is_multiple_of(2) { &CLIENT_SENDS } else { &ANSWERS };
  let Some((_, send)) = table.iter().find(|(code, _)| Some(*code) == kind) else {
    let kind = kind.map_or_else(|| body["type"].to_string(), |kind| kind.to_string());
    return Some(format!("a client sends no frame type {kind} on stream {stream}"));
  };
  let place = format!("{} send on stream {stream}", send.name);
  let call = transport.streams.get_mut(&stream).filter(|call| {
    send
      .shapes
      .is_none_or(|shapes| call.shape.is_some_and(|shape| shapes.contains(&shape)))
  });
  let Some(call) = call else {
    return Some(format!("{place} follows no {}", send.opener));
  };
  if let Some(closed) = call.ended_for(send.needs) {
    return Some(format!("{place} comes after {closed}"));
  }
  call.end(send.ends, &format!("{} send", send.name));
  (send.once && repeated).then(|| format!("{place} is repeated: the client sends it once"))
}

/// Ends the halves of the client's `call` that the server's frame in the `expect` of `body` ends.
fn end_call(body: &Json, call: Option<&mut Stream>) {
  let kind = uint(&body["type"]);
  let Some((_, ending)) = ENDINGS.iter().find(|(code, _)| Some(*code) == kind) else {
    return;
  };
  let Some(call) = call else {
    return;
  };
  if ending
    .shapes
    .is_none_or(|shapes| call.shape.is_some_and(|shape| shapes.contains(&shape)))
  {
    call.end(ending.ends, ending.name);
  }
}

/// `value` as an unsigned integer, an integral float included: JSON does not tell `2.0` from `2`, and the
/// schema and the TypeScript suite read both as the integer.
fn uint(value: &Json) -> Option<u64> {
  value.as_u64().or_else(|| {
    let float = value.as_f64()?;
    let integral = float.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&float);
    integral.then_some(float as u64)
  })
}

/// The largest integer a JSON number holds exactly, as JavaScript's `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The shape (key 5) of a CALL header, when it is an unsigned integer.
fn shape_of(header: &Diag) -> Option<u64> {
  let Diag::Map { entries, .. } = header else {
    return None;
  };
  entries.iter().find_map(|(key, value)| match (key, value) {
    (Diag::Uint(5), Diag::Uint(shape)) => Some(*shape),
    _ => None,
  })
}

/// A client script's `send` of a CALL of method `a/b` with `shape` on `stream`.
fn call_send(stream: u64, shape: u64) -> Json {
  serde_json::json!({"send": {"stream": stream, "type": 16, "header": format!("{{2: \"a/b\", 5: {shape}}}")}})
}

/// A client script's `send` of frame `kind` on `stream`.
fn send(stream: u64, kind: u64) -> Json {
  serde_json::json!({"send": {"stream": stream, "type": kind}})
}

/// `step` with `repeat` set to `times`.
fn repeat(mut step: Json, times: u64) -> Json {
  step["send"]["repeat"] = times.into();
  step
}

/// A client script's `expect` of frame `kind` on `stream`.
fn expect(stream: u64, kind: u64) -> Json {
  serde_json::json!({"expect": {"stream": stream, "type": kind}})
}

/// A client script's `expect` of a CALL on server stream `stream`.
fn expect_call(stream: u64) -> Json {
  expect(stream, 16)
}

/// A client script's `expect` of a CALL of shape `shape` on server stream `stream`.
fn expect_shaped(stream: u64, shape: u64) -> Json {
  serde_json::json!({"expect": {"stream": stream, "type": 16, "header": format!("{{2: \"a/b\", 5: {shape}}}")}})
}

/// The client-script cases of the send rule, each with the indexes of the steps it refuses; the TypeScript
/// suite holds the same list.
fn send_cases() -> Vec<(&'static str, Vec<Json>, Vec<usize>)> {
  let close = || serde_json::json!({"close_transport": {}});
  let item = |stream| send(stream, 17);
  let end = |stream| send(stream, 18);
  let cancel = |stream| send(stream, 21);
  let credit = |stream| send(stream, 22);
  vec![
    (
      "a CREDIT send without a server-stream or bidi CALL before it",
      vec![
        credit(2),
        call_send(2, 0),
        credit(2),
        call_send(4, 1),
        credit(4),
        credit(6),
        close(),
        credit(2),
      ],
      vec![0, 2, 5, 7],
    ),
    (
      "a CREDIT send on a bidi stream but not on a client stream",
      vec![call_send(2, 3), credit(2), call_send(4, 2), credit(4)],
      vec![3],
    ),
    (
      "an ITEM or END send without a client-stream or bidi CALL before it",
      vec![
        item(2),
        end(2),
        call_send(2, 0),
        item(2),
        call_send(4, 1),
        end(4),
        call_send(6, 2),
        item(6),
        end(6),
        call_send(8, 3),
        item(8),
        end(8),
        item(10),
        close(),
        item(6),
        end(8),
      ],
      vec![0, 1, 3, 5, 12, 14, 15],
    ),
    (
      "a CALL, END or CANCEL send with repeat above 1",
      vec![
        repeat(call_send(2, 3), 2),
        repeat(item(2), 2),
        repeat(credit(2), 2),
        repeat(end(2), 2),
        repeat(cancel(2), 2),
        repeat(call_send(4, 2), 1),
        repeat(end(4), 1),
        repeat(cancel(4), 1),
        serde_json::json!({"expect": {"stream": 6, "type": 18, "repeat": 2}}),
      ],
      vec![0, 3, 4],
    ),
    (
      "a second END or CANCEL send on one stream of the transport",
      vec![
        call_send(2, 2),
        end(2),
        end(2),
        cancel(2),
        cancel(2),
        call_send(4, 3),
        end(4),
        cancel(4),
        serde_json::json!({"expect": {"stream": 6, "type": 18}}),
        close(),
        call_send(2, 2),
        end(2),
        cancel(2),
      ],
      vec![2, 4],
    ),
    (
      "a send after the CANCEL on its stream",
      vec![call_send(2, 3), cancel(2), end(2), item(2), credit(2)],
      vec![2, 3, 4],
    ),
    (
      "a CALL send on a stream other than the next client stream of the transport",
      vec![
        call_send(2, 0),
        call_send(2, 0),
        call_send(6, 0),
        call_send(4, 0),
        close(),
        call_send(2, 0),
        call_send(4, 0),
        call_send(3, 0),
      ],
      vec![1, 2, 7],
    ),
    (
      "a send after the server ended the call",
      vec![
        call_send(2, 0),
        expect(2, 19),
        cancel(2),
        call_send(4, 0),
        expect(4, 20),
        cancel(4),
        call_send(6, 1),
        expect(6, 18),
        cancel(6),
        call_send(8, 1),
        expect(8, 18),
        credit(8),
        call_send(10, 2),
        expect(10, 19),
        item(10),
      ],
      vec![2, 5, 8, 11, 14],
    ),
    (
      "a CREDIT or CANCEL send after a bidi callee's END",
      vec![call_send(2, 3), expect(2, 18), credit(2), cancel(2)],
      vec![],
    ),
    (
      "a CREDIT or CANCEL send once both ENDs of a bidi stream are in, in either order",
      vec![
        call_send(2, 3),
        end(2),
        expect(2, 18),
        cancel(2),
        call_send(4, 3),
        item(4),
        expect(4, 18),
        end(4),
        credit(4),
        cancel(4),
      ],
      vec![3, 8, 9],
    ),
    (
      "a frame a client does not send on the stream",
      vec![call_send(2, 0), send(2, 19), expect_call(1), send(1, 21)],
      vec![1, 3],
    ),
    (
      "a server-stream send before its CALL",
      vec![send(0, 1), send(1, 19), expect_call(1), send(1, 19), send(3, 20), close()],
      vec![1, 4],
    ),
    (
      "an answer sent more than once through repeat",
      vec![expect_call(1), repeat(send(1, 19), 2), expect_call(3), repeat(send(3, 20), 1)],
      vec![1],
    ),
    (
      "a second answer on a server stream",
      vec![
        expect_call(1),
        send(1, 19),
        send(1, 20),
        expect_call(3),
        send(3, 20),
        send(3, 19),
      ],
      vec![2, 5],
    ),
    (
      "an answer to a CALL on a used or lower server stream or of an earlier transport",
      vec![
        expect_call(3),
        send(3, 19),
        expect_call(3),
        send(3, 19),
        expect_call(1),
        send(1, 19),
        close(),
        expect_call(1),
        send(1, 20),
        expect_call(3),
        close(),
        send(3, 19),
      ],
      vec![3, 5, 11],
    ),
    (
      "an ITEM, END or CREDIT send on a server stream whose shape does not take it, or a RESULT on a server stream",
      vec![
        expect_shaped(1, 0),
        item(1),
        end(1),
        credit(1),
        expect_shaped(3, 1),
        credit(3),
        send(3, 19),
        expect_shaped(5, 2),
        item(5),
        end(5),
      ],
      vec![1, 2, 3, 5, 6, 8, 9],
    ),
    (
      "the callee's ITEMs and END on a server stream, then nothing",
      vec![expect_shaped(1, 1), item(1), item(1), end(1), item(1), send(1, 20)],
      vec![4, 5],
    ),
    (
      "a callee's CREDITs on a client-stream call until its RESULT",
      vec![expect_shaped(1, 2), credit(1), credit(1), send(1, 19), credit(1), send(1, 19)],
      vec![4, 5],
    ),
    (
      "a bidi callee's ITEM, CREDIT and END, and its ERROR, ended by both ENDs or the answer",
      vec![
        expect_shaped(1, 3),
        item(1),
        credit(1),
        end(1),
        credit(1),
        expect(1, 18),
        credit(1),
        item(1),
        expect_shaped(3, 3),
        item(3),
        send(3, 20),
        item(3),
      ],
      vec![6, 7, 11],
    ),
    (
      "integral floats read as integers",
      vec![
        serde_json::json!({"send": {"stream": 2.0, "type": 16.0, "header": "{2: \"a/b\", 5: 2}", "repeat": 1.0}}),
        serde_json::json!({"send": {"stream": 2.0, "type": 18.0, "repeat": 1.0}}),
      ],
      vec![],
    ),
  ]
}

#[test]
fn each_send_case_is_refused_at_its_steps() {
  for (name, steps, refused) in send_cases() {
    let got: Vec<usize> = send_problems(&steps).into_iter().map(|(i, _)| i).collect();
    assert_eq!(got, refused, "{name}");
  }
}

#[test]
fn a_server_script_carrying_handlers_is_refused() {
  let case = serde_json::json!({
    "id": "server-with-handlers",
    "handlers": {"chat/confirm": {"kind": "call", "params": [], "returns": "true"}},
    "steps": [],
  });
  assert_eq!(misplaced_client_keys(&case, false), ["handlers"]);
  assert!(misplaced_client_keys(&case, true).is_empty());
}

#[test]
fn a_method_path_is_one_service_and_one_method() {
  assert!(is_method_path("chat/confirm"));
  for path in ["chat", "a/b/c", "1a/b", "chat/", "/confirm", "chat/con-firm"] {
    assert!(!is_method_path(path), "{path}");
  }
}

#[test]
fn a_method_path_segment_holds_at_most_255_bytes() {
  let fits = format!("a{}", "b".repeat(254));
  let long = format!("a{}", "b".repeat(255));
  assert!(is_method_path(&format!("{fits}/{fits}")));
  assert!(!is_method_path(&format!("{long}/confirm")));
  assert!(!is_method_path(&format!("chat/{long}")));
}

#[test]
fn a_handler_with_a_bad_path_or_a_pattern_return_is_refused() {
  let case = serde_json::json!({
    "handlers": {
      "chat": {"kind": "call", "params": [], "returns": "true"},
      "chat/confirm": {"kind": "call", "params": [], "returns": "*"},
      "chat/ok": {"kind": "call", "params": [], "returns": "[1, 2]"},
    },
  });
  assert_eq!(
    handler_problems(&case),
    ["handler chat is not a service/method path", "chat/confirm returns a pattern"]
  );
}

#[test]
fn a_stream_handler_that_yields_a_pattern_is_refused() {
  let case = serde_json::json!({
    "handlers": {
      "chat/feed": {"kind": "server_stream", "params": [], "yields": ["1", "*", "{1: 2, ...}"]},
      "chat/talk": {"kind": "bidi_stream", "params": [], "yields": ["3"]},
    },
  });
  assert_eq!(
    handler_problems(&case),
    ["chat/feed yields a pattern", "chat/feed yields a pattern"]
  );
}

/// The longest service or method name, in bytes (spec 8.1, 12.2).
const MAX_NAME_BYTES: usize = 255;

/// Whether `path` is `service/method` of two names of at most [`MAX_NAME_BYTES`] each.
fn is_method_path(path: &str) -> bool {
  let name = |part: &str| {
    let mut chars = part.chars();
    part.len() <= MAX_NAME_BYTES
      && chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
      && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
  };
  path
    .split_once('/')
    .is_some_and(|(service, method)| name(service) && name(method))
}

#[test]
fn varint_vectors_match_their_hex() {
  const MAX: u64 = (1 << 62) - 1;
  for (ctx, case) in unique_ids("varints") {
    let number = |key: &str| {
      case[key]
        .as_str()
        .map(|v| v.parse::<u64>().unwrap_or_else(|e| panic!("{ctx}: {key}: {e}")))
    };
    match (case["hex"].as_str().map(hex), number("value"), number("max")) {
      (Some(bytes), None, None) if case["need_more"] == true => {
        assert!(bytes.len() < 1 << (bytes[0] >> 6), "{ctx}: input is not truncated");
      }
      (Some(bytes), None, Some(max)) => {
        let (value, end) = read_varint(&bytes, 0);
        assert_eq!(end, bytes.len(), "{ctx}: hex is one complete varint");
        assert!(value > max, "{ctx}: value is within max");
      }
      (Some(bytes), Some(value), max) => {
        assert_eq!(read_varint(&bytes, 0), (value, bytes.len()), "{ctx}: decode");
        assert!(max.is_none_or(|max| value <= max), "{ctx}: value is above max");
        if str_field(&case, "direction") == "both" {
          assert_eq!(varint(value), bytes, "{ctx}: encode");
        } else {
          assert_ne!(varint(value), bytes, "{ctx}: a decode-only case is not the shortest form");
        }
      }
      (None, Some(value), None) => assert!(value > MAX, "{ctx}: value has an encoding"),
      _ => panic!("{ctx}: unknown case shape"),
    }
  }
}

#[test]
fn header_vectors_match_their_hex() {
  for (ctx, case) in unique_ids("headers") {
    let bytes = hex(str_field(&case, "hex"));
    let max_size = case["max_size"].as_u64().map_or(16 * 1024, |n| n as usize);
    let max_depth = case["max_depth"].as_u64().map_or(16, |n| n as usize);
    let Some(header) = case["header"].as_str() else {
      match str_field(&case, "error") {
        "too_large" => assert!(bytes.len() > max_size, "{ctx}: header is within max_size"),
        "too_deep" => assert!(nesting(&bytes, 0).0 > max_depth, "{ctx}: header is within max_depth"),
        rule => assert_eq!(header_error(&bytes), Err(rule), "{ctx}: rule the header breaks"),
      }
      continue;
    };
    assert_eq!(header_error(&bytes), Ok(()), "{ctx}: header breaks a rule");
    let expected = diag::parse(header).unwrap_or_else(|e| panic!("{ctx}: {e} in {header:?}"));
    assert!(
      matches!(expected, Diag::Map { open: false, .. }),
      "{ctx}: header is not a map"
    );
    assert!(decodes_to_text(&bytes, header, &ctx), "{ctx}: hex does not decode to header");
    assert!(bytes.len() <= max_size, "{ctx}: hex is above max_size");
    assert!(depth(&expected) <= max_depth, "{ctx}: header is above max_depth");
    let deterministic = diag_bytes(&sorted(&expected));
    if case["direction"] == "both" {
      assert_eq!(diag_bytes(&expected), bytes, "{ctx}: header does not encode to hex");
      assert_eq!(deterministic, bytes, "{ctx}: hex is not in deterministic encoding");
    } else {
      assert_ne!(deterministic, bytes, "{ctx}: a decode-only case is in deterministic encoding");
    }
  }
}

#[test]
fn the_header_walker_ids_float_keys_by_their_canonical_bytes() {
  let key = |text: &str| cbor_item(&hex(text), &mut 0).unwrap_or_else(|e| panic!("{text}: {e}"));
  for (input, canonical) in [
    ("fa 3f 80 00 00", "f9 3c 00"),
    ("fb 3f f0 00 00 00 00 00 00", "f9 3c 00"),
    ("f9 7c 01", "f9 7e 00"),
    ("fa 7f c0 00 00", "f9 7e 00"),
    ("fb 7f f8 00 00 00 00 00 01", "f9 7e 00"),
    ("fb 80 00 00 00 00 00 00 00", "f9 80 00"),
    ("fa 33 80 00 00", "f9 00 01"),
    ("fa 7f 80 00 00", "f9 7c 00"),
    ("fb 3f f1 99 99 a0 00 00 00", "fa 3f 8c cc cd"),
    ("fb 3f b9 99 99 99 99 99 9a", "fb 3f b9 99 99 99 99 99 9a"),
    ("82 fa 3f 80 00 00 18 01", "82 f9 3c 00 01"),
    ("a1 19 00 01 f9 7c 01", "a1 01 f9 7e 00"),
    ("f8 20", "f8 20"),
  ] {
    assert_eq!(key(input), (u8::MAX, 0, hex(canonical)), "{input}");
  }
  assert_eq!(key("18 01"), key("01"), "an integer key is its value");
}

/// The first spec 5.4.1 rule a header breaks, apart from the size and depth limits. A walk over
/// the item heads (RFC 8949 section 3) that uses no CBOR library, so it checks the error vectors
/// independently of both `ciborium` and `pavia-proto`.
fn header_error(bytes: &[u8]) -> Result<(), &'static str> {
  match bytes.first().map(|b| (b >> 5, b & 0x1f)) {
    Some((5, 31)) => return Err("indefinite_length"),
    Some((5, _)) => {}
    Some(_) => return Err("not_a_map"),
    None => return Err("malformed"),
  }
  let mut pos = 0;
  cbor_item(bytes, &mut pos)?;
  if pos < bytes.len() { Err("trailing_bytes") } else { Ok(()) }
}

/// Reads one head: major type, additional information and argument.
fn cbor_head(bytes: &[u8], pos: &mut usize) -> Result<(u8, u8, u64), &'static str> {
  let byte = *bytes.get(*pos).ok_or("malformed")?;
  *pos += 1;
  let (major, info) = (byte >> 5, byte & 0x1f);
  let width = match info {
    0..=23 => return Ok((major, info, u64::from(info))),
    24..=27 => 1 << (info - 24),
    31 => return Ok((major, info, 0)),
    _ => return Err("malformed"),
  };
  let argument = bytes.get(*pos..*pos + width).ok_or("malformed")?;
  *pos += width;
  Ok((major, info, argument.iter().fold(0, |n, b| (n << 8) | u64::from(*b))))
}

/// Walks one item and returns how a decoder identifies it as a map key (spec 12.3): integers by
/// value, text and byte strings by content, anything else by its canonical bytes, with shortest
/// heads, each float in its shortest exact width and every NaN as `f9 7e 00`.
fn cbor_item(bytes: &[u8], pos: &mut usize) -> Result<(u8, u64, Vec<u8>), &'static str> {
  let (major, info, argument) = cbor_head(bytes, pos)?;
  match (major, info) {
    (2..=5, 31) => return Err("indefinite_length"),
    (_, 31) => return Err("malformed"),
    (6, _) => return Err("tag"),
    (7, 24) if argument < 32 => return Err("malformed"),
    _ => {}
  }
  match major {
    0 | 1 => return Ok((major, argument, Vec::new())),
    2 | 3 => {
      let end = usize::try_from(argument).ok().and_then(|n| pos.checked_add(n));
      let content = end.and_then(|end| bytes.get(*pos..end)).ok_or("malformed")?;
      if major == 3 && std::str::from_utf8(content).is_err() {
        return Err("malformed");
      }
      *pos += content.len();
      return Ok((major, 0, content.to_vec()));
    }
    _ => {}
  }
  let mut canonical = Vec::new();
  match major {
    4 => {
      canonical.extend(cbor_head_bytes(4, argument));
      for _ in 0..argument {
        canonical.extend(canonical_bytes(cbor_item(bytes, pos)?));
      }
    }
    5 => {
      canonical.extend(cbor_head_bytes(5, argument));
      let mut keys = HashSet::new();
      for _ in 0..argument {
        let key = cbor_item(bytes, pos)?;
        canonical.extend(canonical_bytes(key.clone()));
        if !keys.insert(key) {
          return Err("duplicate_key");
        }
        canonical.extend(canonical_bytes(cbor_item(bytes, pos)?));
      }
    }
    _ => match info {
      25 => canonical.extend(canonical_float(half_to_f64(argument as u16))),
      26 => canonical.extend(canonical_float(f64::from(f32::from_bits(argument as u32)))),
      27 => canonical.extend(canonical_float(f64::from_bits(argument))),
      _ => canonical.extend(cbor_head_bytes(7, argument)),
    },
  }
  Ok((u8::MAX, 0, canonical))
}

/// The canonical bytes of an item from the key id [`cbor_item`] returns for it.
fn canonical_bytes((major, argument, content): (u8, u64, Vec<u8>)) -> Vec<u8> {
  match major {
    0 | 1 => cbor_head_bytes(major, argument),
    2 | 3 => [cbor_head_bytes(major, content.len() as u64), content].concat(),
    _ => content,
  }
}

/// A head in its shortest form (RFC 8949 section 4.2.1).
fn cbor_head_bytes(major: u8, argument: u64) -> Vec<u8> {
  let (info, width) = match argument {
    0..=23 => (argument as u8, 0),
    24..=0xff => (24, 1),
    0x100..=0xffff => (25, 2),
    0x1_0000..=0xffff_ffff => (26, 4),
    _ => (27, 8),
  };
  let mut out = vec![(major << 5) | info];
  out.extend(&argument.to_be_bytes()[8 - width..]);
  out
}

/// A float in the shortest width that holds it exactly, and every NaN as `f9 7e 00`.
fn canonical_float(x: f64) -> Vec<u8> {
  if x.is_nan() {
    return vec![0xf9, 0x7e, 0x00];
  }
  let single = x as f32;
  if f64::from(single).to_bits() != x.to_bits() {
    return [&[0xfb][..], &x.to_bits().to_be_bytes()].concat();
  }
  match exact_half(single.to_bits()) {
    Some(half) => [&[0xf9][..], &half.to_be_bytes()].concat(),
    None => [&[0xfa][..], &single.to_bits().to_be_bytes()].concat(),
  }
}

/// The half with the same value as the single (not NaN) with bits `bits`, if one holds it exactly.
fn exact_half(bits: u32) -> Option<u16> {
  let sign = ((bits >> 16) & 0x8000) as u16;
  let exponent = ((bits >> 23) & 0xff) as i32;
  let mantissa = bits & 0x7f_ffff;
  if exponent == 0xff {
    return Some(sign | 0x7c00);
  }
  if exponent == 0 {
    return (mantissa == 0).then_some(sign);
  }
  let unbiased = exponent - 127;
  let full = mantissa | 0x80_0000;
  let shift = match unbiased {
    -14..=15 => 13,
    -24..=-15 => (-1 - unbiased) as u32,
    _ => return None,
  };
  if full & ((1 << shift) - 1) != 0 {
    return None;
  }
  match unbiased {
    -14..=15 => Some(sign | (((unbiased + 15) as u16) << 10) | ((mantissa >> 13) as u16)),
    _ => Some(sign | (full >> shift) as u16),
  }
}

/// The value of an IEEE 754 half with bits `half`.
fn half_to_f64(half: u16) -> f64 {
  let sign = if half & 0x8000 == 0 { 1.0 } else { -1.0 };
  let exponent = i32::from((half >> 10) & 0x1f);
  let mantissa = f64::from(half & 0x3ff);
  sign
    * match exponent {
      0 => mantissa * 2f64.powi(-24),
      31 if mantissa == 0.0 => f64::INFINITY,
      31 => f64::NAN,
      _ => (1024.0 + mantissa) * 2f64.powi(exponent - 25),
    }
}

/// Nesting depth as spec 5.4.1 counts it: arrays and maps add one level, tags add none.
fn depth(d: &Diag) -> usize {
  match d {
    Diag::Map { entries, .. } => 1 + entries.iter().map(|(k, v)| depth(k).max(depth(v))).max().unwrap_or(0),
    Diag::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
    Diag::Tag(_, inner) => depth(inner),
    _ => 0,
  }
}

/// The same value with the keys of every map sorted by their encoded bytes (RFC 8949 section 4.2.1).
fn sorted(d: &Diag) -> Diag {
  match d {
    Diag::Map { entries, open } => {
      let mut entries: Vec<(Diag, Diag)> = entries.iter().map(|(k, v)| (sorted(k), sorted(v))).collect();
      entries.sort_by_cached_key(|(k, _)| diag_bytes(k));
      Diag::Map { entries, open: *open }
    }
    Diag::Array(items) => Diag::Array(items.iter().map(sorted).collect()),
    Diag::Tag(tag, inner) => Diag::Tag(*tag, Box::new(sorted(inner))),
    other => other.clone(),
  }
}

/// Number of pattern elements (`*`, `$name`, open maps) in an item.
fn count_patterns(d: &Diag) -> usize {
  match d {
    Diag::Any | Diag::Ref(_) => 1,
    Diag::Map { entries, open } => {
      usize::from(*open)
        + entries
          .iter()
          .map(|(k, v)| count_patterns(k) + count_patterns(v))
          .sum::<usize>()
    }
    Diag::Array(items) => items.iter().map(count_patterns).sum(),
    Diag::Tag(_, inner) => count_patterns(inner),
    _ => 0,
  }
}

/// The oracle relies on `ciborium` choosing the shortest exact float width (spec 12.3), as the
/// float codec vectors require. Pinned here so a dependency update that changes it fails loudly.
#[test]
fn ciborium_writes_shortest_float_width() {
  for (x, expected) in [
    (1.5_f64, &[0xf9, 0x3e, 0x00][..]),
    (100000.0, &[0xfa, 0x47, 0xc3, 0x50, 0x00][..]),
    (0.1, &[0xfb, 0x3f, 0xb9, 0x99, 0x99, 0x99, 0x99, 0x99, 0x9a][..]),
  ] {
    assert_eq!(encode(&Value::Float(x)), expected, "{x}");
  }
}

#[test]
fn fingerprint_vectors_have_unique_ids_and_hex_of_their_canonical_text() {
  for (ctx, case) in unique_ids("fingerprints") {
    if let Some(fingerprint) = case["fingerprint"].as_str() {
      assert!(
        case["canonical"].is_string(),
        "{ctx}: a fingerprint comes with its canonical text"
      );
      assert_eq!(fingerprint.len(), 64, "{ctx}");
    }
  }
}

/// How deeply a JSON value nests, counted as spec 5.4.1 counts depth: arrays and objects, the outermost
/// one at level 1.
fn json_levels(value: &Json) -> usize {
  match value {
    Json::Array(items) => 1 + items.iter().map(json_levels).max().unwrap_or(0),
    Json::Object(members) => 1 + members.values().map(json_levels).max().unwrap_or(0),
    _ => 0,
  }
}

/// Spec 12.2: a manifest within the limits nests at most 41 JSON levels, and no reader may refuse one
/// under 64 while parsing, so every vector stays under 64 and the deepest one a reader takes reaches 41.
#[test]
fn manifest_vectors_have_unique_ids_and_nest_under_64_json_levels() {
  let mut deepest_taken = 0;
  for (ctx, case) in unique_ids("manifests") {
    let levels = json_levels(&case["manifest"]);
    assert!(levels < 64, "{ctx}: nests {levels} JSON levels");
    if case.get("error").is_none() {
      deepest_taken = deepest_taken.max(levels);
    }
  }
  assert_eq!(deepest_taken, 41, "the deepest manifest a reader takes");
}
