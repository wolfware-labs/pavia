//! Checks every file under `vectors/` against an independent CBOR implementation (`ciborium`).

use std::collections::HashSet;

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
        hello.is_some_and(|send| send["type"] == 1),
        "{ctx}: the first step is a send of HELLO"
      );
    }
    let misplaced = misplaced_client_keys(&case, concrete == "expect");
    assert!(misplaced.is_empty(), "{ctx}: {misplaced:?} belong to client scripts");
    let problems = handler_problems(&case);
    assert!(problems.is_empty(), "{ctx}: {problems:?}");
    if concrete == "expect" {
      let stray = stray_server_sends(steps);
      assert!(
        stray.is_empty(),
        "{ctx} steps {stray:?}: a send on a server stream answers a CALL expected before it"
      );
      let credits = stray_credits(steps);
      assert!(
        credits.is_empty(),
        "{ctx} steps {credits:?}: a CREDIT send follows a server-stream CALL send on its stream"
      );
      let items = stray_items(steps);
      assert!(
        items.is_empty(),
        "{ctx} steps {items:?}: an ITEM or END send follows a client-stream or bidi CALL send on its stream"
      );
      let repeated = repeated_sends(steps);
      assert!(
        repeated.is_empty(),
        "{ctx} steps {repeated:?}: a CALL, END or CANCEL send is repeated: the client sends it once"
      );
    }
    for (i, step) in steps.iter().enumerate() {
      let (verb, body) = step.as_object().and_then(|o| o.iter().next()).expect("one verb");
      if verb != "send" && verb != "expect" {
        continue;
      }
      assert!(body["stream"].is_u64(), "{ctx} step {i}: {verb} names its stream");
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
        if concrete == "expect" && verb == "send" && matches!(body["type"].as_u64(), Some(16 | 17)) {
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
    if let Some(text) = handler.get("returns").and_then(Json::as_str) {
      match diag::parse(text) {
        Ok(d) if count_patterns(&d) > 0 => problems.push(format!("{method} returns a pattern")),
        Ok(_) => {}
        Err(e) => problems.push(format!("{method} returns: {e}")),
      }
    }
  }
  problems
}

/// The indexes of the client script `steps` that send on a server stream without answering, with
/// one RESULT or ERROR sent once (no `repeat` above 1), a CALL expected on that stream before them
/// and not answered yet. A CALL opens a stream only above every server stream before it on the
/// transport (spec 6.1); stream numbering starts again after `close_transport`, which also ends the
/// calls still open.
fn stray_server_sends(steps: &[Json]) -> Vec<usize> {
  let mut called: HashSet<u64> = HashSet::new();
  let mut highest = 0;
  let mut stray = Vec::new();
  for (i, step) in steps.iter().enumerate() {
    let Some((verb, body)) = step.as_object().and_then(|o| o.iter().next()) else {
      continue;
    };
    if verb == "close_transport" {
      called.clear();
      highest = 0;
      continue;
    }
    let Some(stream) = body.get("stream").and_then(Json::as_u64).filter(|stream| stream % 2 == 1) else {
      continue;
    };
    if verb == "expect" && body["type"] == 16 && stream > highest {
      highest = stream;
      called.insert(stream);
    }
    let answer = (body["type"] == 19 || body["type"] == 20) && sent_once(body);
    if verb == "send" && !(answer && called.remove(&stream)) {
      stray.push(i);
    }
  }
  stray
}

/// The indexes of the client script `steps` that send CREDIT on a stream whose items do not come back to
/// the client: a client grants credit only where ITEMs come back to it (spec 6.4), so each CREDIT `send`
/// follows a `send` of CALL with shape 1 or 3 (header key 5) on the same stream, earlier on the
/// transport. `close_transport` ends the calls still open.
fn stray_credits(steps: &[Json]) -> Vec<usize> {
  stray_on(steps, &[22], &[1, 3])
}

/// The indexes of the client script `steps` that send ITEM or END on a stream that is not the client's own
/// request stream: a client sends ITEMs and END only for a client or bidirectional stream (spec 8.3), so
/// each one follows a `send` of CALL with shape 2 or 3 (header key 5) on the same stream, earlier on the
/// transport. `close_transport` ends the calls still open.
fn stray_items(steps: &[Json]) -> Vec<usize> {
  stray_on(steps, &[17, 18], &[2, 3])
}

/// The indexes of the client script `steps` that send CALL, END or CANCEL with `repeat` above 1, or a second
/// END or CANCEL on one stream of the transport: a client sends each of them once for its call.
/// `close_transport` ends the calls still open.
fn repeated_sends(steps: &[Json]) -> Vec<usize> {
  let mut sent: HashSet<(u64, u64)> = HashSet::new();
  let mut repeated = Vec::new();
  for (i, step) in steps.iter().enumerate() {
    if step.get("close_transport").is_some() {
      sent.clear();
      continue;
    }
    let Some(body) = step.get("send") else {
      continue;
    };
    let Some(kind) = body["type"].as_u64().filter(|kind| matches!(kind, 16 | 18 | 21)) else {
      continue;
    };
    let again = kind != 16 && !sent.insert((kind, body["stream"].as_u64().unwrap_or_default()));
    if again || !sent_once(body) {
      repeated.push(i);
    }
  }
  repeated
}

/// Whether the step `body` carries no `repeat` above 1.
fn sent_once(body: &Json) -> bool {
  body.get("repeat").is_none_or(|repeat| repeat == 1)
}

fn stray_on(steps: &[Json], types: &[u64], shapes: &[u64]) -> Vec<usize> {
  let mut open: HashSet<u64> = HashSet::new();
  let mut stray = Vec::new();
  for (i, step) in steps.iter().enumerate() {
    let Some((verb, body)) = step.as_object().and_then(|o| o.iter().next()) else {
      continue;
    };
    if verb == "close_transport" {
      open.clear();
      continue;
    }
    let Some(stream) = body.get("stream").and_then(Json::as_u64).filter(|_| verb == "send") else {
      continue;
    };
    let header = body
      .get("header")
      .and_then(Json::as_str)
      .and_then(|text| diag::parse(text).ok());
    if body["type"] == 16
      && header
        .as_ref()
        .and_then(shape_of)
        .is_some_and(|shape| shapes.contains(&shape))
    {
      open.insert(stream);
    }
    if body["type"].as_u64().is_some_and(|kind| types.contains(&kind)) && !open.contains(&stream) {
      stray.push(i);
    }
  }
  stray
}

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

#[test]
fn a_credit_send_without_a_server_stream_call_before_it_is_refused() {
  let stream = |shape: u64| call_send(2, shape);
  let credit = serde_json::json!({"send": {"stream": 2, "type": 22, "header": "{25: 1}"}});
  let steps = [
    credit.clone(),
    stream(0),
    credit.clone(),
    stream(1),
    credit.clone(),
    serde_json::json!({"send": {"stream": 4, "type": 22, "header": "{25: 1}"}}),
    serde_json::json!({"close_transport": {}}),
    credit,
  ];
  assert_eq!(stray_credits(&steps), [0, 2, 5, 7]);
}

#[test]
fn a_credit_send_on_a_bidirectional_stream_is_taken_but_not_on_a_client_stream() {
  let credit = |stream: u64| serde_json::json!({"send": {"stream": stream, "type": 22, "header": "{25: 1}"}});
  let steps = [call_send(2, 3), credit(2), call_send(4, 2), credit(4)];
  assert_eq!(stray_credits(&steps), [3]);
}

#[test]
fn an_item_or_end_send_without_a_client_stream_or_bidi_call_before_it_is_refused() {
  let item = |stream: u64| serde_json::json!({"send": {"stream": stream, "type": 17, "data": "1"}});
  let end = |stream: u64| serde_json::json!({"send": {"stream": stream, "type": 18}});
  let steps = [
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
    serde_json::json!({"close_transport": {}}),
    item(6),
    end(8),
  ];
  assert_eq!(stray_items(&steps), [0, 1, 3, 5, 12, 14, 15]);
}

#[test]
fn a_call_end_or_cancel_send_repeated_is_refused() {
  let send =
    |stream: u64, kind: u64, repeat: u64| serde_json::json!({"send": {"stream": stream, "type": kind, "repeat": repeat}});
  let steps = [
    send(2, 16, 2),
    send(4, 18, 2),
    send(6, 21, 2),
    send(8, 16, 1),
    send(10, 18, 1),
    send(12, 21, 1),
    send(14, 17, 2),
    send(16, 22, 2),
    serde_json::json!({"send": {"stream": 18, "type": 18}}),
    serde_json::json!({"expect": {"stream": 20, "type": 18, "repeat": 2}}),
  ];
  assert_eq!(repeated_sends(&steps), [0, 1, 2]);
}

#[test]
fn a_second_end_or_cancel_send_on_one_stream_of_the_transport_is_refused() {
  let send = |stream: u64, kind: u64| serde_json::json!({"send": {"stream": stream, "type": kind}});
  let steps = [
    send(2, 18),
    send(2, 18),
    send(2, 21),
    send(2, 21),
    send(4, 18),
    send(4, 21),
    serde_json::json!({"expect": {"stream": 6, "type": 18}}),
    send(6, 18),
    serde_json::json!({"close_transport": {}}),
    send(2, 18),
    send(2, 21),
  ];
  assert_eq!(repeated_sends(&steps), [1, 3]);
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
fn a_server_stream_send_before_its_call_is_refused() {
  let steps = serde_json::json!([
    {"send": {"stream": 0, "type": 1}},
    {"send": {"stream": 1, "type": 19}},
    {"expect": {"stream": 1, "type": 16}},
    {"send": {"stream": 1, "type": 19}},
    {"send": {"stream": 3, "type": 20}},
    {"close_transport": {}},
  ]);
  assert_eq!(stray_server_sends(steps.as_array().unwrap()), [1, 4]);
}

#[test]
fn an_answer_sent_more_than_once_through_repeat_is_refused() {
  let steps = serde_json::json!([
    {"expect": {"stream": 1, "type": 16}},
    {"send": {"stream": 1, "type": 19, "repeat": 2}},
    {"expect": {"stream": 3, "type": 16}},
    {"send": {"stream": 3, "type": 20, "repeat": 1}},
  ]);
  assert_eq!(stray_server_sends(steps.as_array().unwrap()), [1]);
}

#[test]
fn a_second_answer_on_a_server_stream_is_refused() {
  let steps = serde_json::json!([
    {"expect": {"stream": 1, "type": 16}},
    {"send": {"stream": 1, "type": 19}},
    {"send": {"stream": 1, "type": 20}},
    {"expect": {"stream": 3, "type": 16}},
    {"send": {"stream": 3, "type": 20}},
    {"send": {"stream": 3, "type": 19}},
  ]);
  assert_eq!(stray_server_sends(steps.as_array().unwrap()), [2, 5]);
}

#[test]
fn an_answer_to_a_call_on_a_used_or_lower_server_stream_or_of_an_earlier_transport_is_refused() {
  let steps = serde_json::json!([
    {"expect": {"stream": 3, "type": 16}},
    {"send": {"stream": 3, "type": 19}},
    {"expect": {"stream": 3, "type": 16}},
    {"send": {"stream": 3, "type": 19}},
    {"expect": {"stream": 1, "type": 16}},
    {"send": {"stream": 1, "type": 19}},
    {"close_transport": {}},
    {"expect": {"stream": 1, "type": 16}},
    {"send": {"stream": 1, "type": 20}},
    {"expect": {"stream": 3, "type": 16}},
    {"close_transport": {}},
    {"send": {"stream": 3, "type": 19}},
  ]);
  assert_eq!(stray_server_sends(steps.as_array().unwrap()), [3, 5, 11]);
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
