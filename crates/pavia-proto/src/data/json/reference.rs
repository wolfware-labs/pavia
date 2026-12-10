//! The `json` decoder as it read data sections through serde_json, kept for tests only: the
//! differential test below holds the reader of [`super::decode`] to the same result, error class
//! and least decoded-size budget on a seeded corpus.

use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

use crate::data::budget::{Budget, ENTRY_COST, OverBudget, VALUE_COST, repeats_a_plain_key};
use crate::data::{DecodeError, Value};

const DUPLICATE_KEY: &str = "duplicate object key";
const TOO_DEEP: &str = "nested deeper than the depth limit";
const OVER_BUDGET: &str = "decoded past the size limit";

pub(super) fn decode(data: &[u8], max_depth: usize, max_decoded: usize) -> Result<Value, DecodeError> {
  let text = std::str::from_utf8(data).map_err(|_| DecodeError::InvalidUtf8)?;
  let mut deserializer = serde_json::Deserializer::from_str(text);
  let budget = Budget::new(max_decoded);
  let seed = Seed {
    parent: 0,
    max_depth,
    budget: &budget,
  };
  let value = seed.deserialize(&mut deserializer).map_err(|error| {
    let message = error.to_string();
    if message.starts_with(DUPLICATE_KEY) {
      DecodeError::DuplicateKey
    } else if message.starts_with(TOO_DEEP) {
      DecodeError::TooDeep
    } else if message.starts_with(OVER_BUDGET) {
      DecodeError::OverBudget
    } else {
      DecodeError::Malformed
    }
  })?;
  deserializer.end().map_err(|_| DecodeError::TrailingBytes)?;
  Ok(value)
}

#[derive(Clone, Copy)]
struct Seed<'a> {
  parent: usize,
  max_depth: usize,
  budget: &'a Budget,
}

impl Seed<'_> {
  fn nested<E: de::Error>(self) -> Result<Self, E> {
    let depth = self.parent + 1;
    if depth > self.max_depth {
      Err(E::custom(TOO_DEEP))
    } else {
      Ok(Self { parent: depth, ..self })
    }
  }

  fn charge<E: de::Error>(self, bytes: usize) -> Result<(), E> {
    self.budget.charge(bytes).map_err(over_budget)
  }

  fn before<T>(self, items: &Vec<T>, size: usize) -> bool {
    let spare = items.len() < items.capacity();
    if spare {
      self.budget.release(size);
    }
    spare
  }

  fn after<T, E: de::Error>(self, items: &mut Vec<T>, spare: bool, found: bool, size: usize) -> Result<(), E> {
    match (found, spare) {
      (false, true) => self.charge(size),
      (true, false) => {
        self.budget.release(size);
        self.budget.grow_slots(items, size).map_err(over_budget)
      }
      _ => Ok(()),
    }
  }
}

fn over_budget<E: de::Error>(_: OverBudget) -> E {
  E::custom(OVER_BUDGET)
}

impl<'de> DeserializeSeed<'de> for Seed<'_> {
  type Value = Value;

  fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
    deserializer.deserialize_any(JsonVisitor(self))
  }
}

struct JsonVisitor<'a>(Seed<'a>);

impl<'de> Visitor<'de> for JsonVisitor<'_> {
  type Value = Value;

  fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str("a JSON value")
  }

  fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(Value::Null)
  }

  fn visit_bool<E: de::Error>(self, b: bool) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(Value::Bool(b))
  }

  fn visit_u64<E: de::Error>(self, n: u64) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(Value::Unsigned(n))
  }

  fn visit_i64<E: de::Error>(self, n: i64) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(u64::try_from(n).map_or(Value::Negative(!n as u64), Value::Unsigned))
  }

  fn visit_f64<E: de::Error>(self, x: f64) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    Ok(Value::Float(x))
  }

  fn visit_str<E: de::Error>(self, text: &str) -> Result<Value, E> {
    self.0.charge(VALUE_COST)?;
    self.0.charge(text.len())?;
    Ok(Value::Text(text.to_owned()))
  }

  fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
    let seed = self.0.nested()?;
    self.0.charge(VALUE_COST)?;
    let mut items = Vec::new();
    loop {
      let spare = seed.before(&items, VALUE_COST);
      let next = seq.next_element_seed(seed)?;
      seed.after(&mut items, spare, next.is_some(), VALUE_COST)?;
      let Some(item) = next else {
        break;
      };
      items.push(item);
    }
    Ok(Value::Array(items))
  }

  fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
    let seed = self.0.nested()?;
    self.0.charge(VALUE_COST)?;
    let mut entries = Vec::new();
    loop {
      let spare = seed.before(&entries, ENTRY_COST);
      let Some(key) = map.next_key_seed(seed)? else {
        seed.after(&mut entries, spare, false, ENTRY_COST)?;
        break;
      };
      let value = map.next_value_seed(seed)?;
      seed.after(&mut entries, spare, true, ENTRY_COST)?;
      entries.push((key, value));
    }
    let repeats = seed
      .budget
      .check_keys(entries.len(), || repeats_a_plain_key(&entries))
      .map_err(over_budget)?;
    if repeats {
      return Err(de::Error::custom(DUPLICATE_KEY));
    }
    Ok(Value::Map(entries))
  }
}

#[cfg(test)]
mod tests {
  use crate::data::{DEPTH_CEILING, DecodeError, Value};

  struct Corpus(u64);

  impl Corpus {
    fn next(&mut self) -> u64 {
      self.0 ^= self.0 << 13;
      self.0 ^= self.0 >> 7;
      self.0 ^= self.0 << 17;
      self.0
    }

    fn below(&mut self, n: usize) -> usize {
      usize::try_from(self.next() % n as u64).expect("an index")
    }

    fn pick<'t>(&mut self, items: &[&'t str]) -> &'t str {
      items[self.below(items.len())]
    }

    fn space(&mut self, out: &mut String) {
      if self.below(4) == 0 {
        out.push_str(self.pick(&[" ", "\n", "\t", "\r", "  \n "]));
      }
    }

    fn text(&mut self, out: &mut String) {
      const PIECES: &[&str] = &[
        "a",
        "key",
        "é",
        "€",
        "😀",
        "\u{7f}",
        "\\n",
        "\\\"",
        "\\\\",
        "\\/",
        "\\b",
        "\\f",
        "\\r",
        "\\t",
        "\\u0061",
        "\\u00e9",
        "\\u20ac",
        "\\uD83D\\uDE00",
        "\\ud83d\\ude00",
        "\\u0000",
        "\\uffff",
        "\\ud800",
        "\\udc00",
        "\\ud800\\u0041",
        "\\ud800x",
        "\\x",
        "\\u12",
        "\\u12g4",
        "\u{1}",
        "\u{1f}",
      ];
      out.push('"');
      for _ in 0..self.below(6) {
        out.push_str(self.pick(PIECES));
      }
      if self.below(40) != 0 {
        out.push('"');
      }
    }

    fn number(&mut self, out: &mut String) {
      const NUMBERS: &[&str] = &[
        "0",
        "-0",
        "1",
        "-1",
        "01",
        "-01",
        "1.",
        "1.5",
        ".5",
        "-",
        "1e",
        "1e+",
        "1e5",
        "1E-5",
        "1.5e+3",
        "-0.0",
        "18446744073709551615",
        "18446744073709551616",
        "-9223372036854775808",
        "-9223372036854775809",
        "99999999999999999999999",
        "1e308",
        "1e309",
        "-1e400",
        "1e-400",
        "4.9e-324",
        "2.2250738585072014e-308",
        "0.1",
        "123456789012345678901234567890e-10",
        "1e99999999999999999999",
        "0e99999999999999999999",
        "+1",
        "0x10",
        "1.0e",
        "9007199254740993",
      ];
      if self.below(3) == 0 {
        let digits = 1 + self.below(25);
        for index in 0..digits {
          let digit = self.below(10);
          out.push(char::from(
            b'0' + u8::try_from(if index == 0 { digit.max(1) } else { digit }).expect("a digit"),
          ));
        }
        if self.below(2) == 0 {
          out.push('.');
          out.push(char::from(b'0' + u8::try_from(self.below(10)).expect("a digit")));
        }
      } else {
        out.push_str(self.pick(NUMBERS));
      }
    }

    fn value(&mut self, out: &mut String, depth: usize) {
      self.space(out);
      match self.below(if depth > 5 { 6 } else { 9 }) {
        0 => out.push_str(self.pick(&["null", "true", "false", "nul", "tru", "falsey", "nulll"])),
        1 | 2 => self.number(out),
        3..=5 => self.text(out),
        6 | 7 => {
          out.push('[');
          let items = self.below(7);
          for index in 0..items {
            if index > 0 {
              out.push(',');
            }
            self.value(out, depth + 1);
          }
          if self.below(30) == 0 {
            out.push(',');
          }
          self.space(out);
          out.push(']');
        }
        _ => {
          out.push('{');
          let entries = self.below(20);
          for index in 0..entries {
            if index > 0 {
              out.push(',');
            }
            self.space(out);
            if self.below(30) == 0 {
              self.number(out);
            } else {
              self.text(out);
            }
            self.space(out);
            out.push(':');
            self.value(out, depth + 1);
          }
          self.space(out);
          out.push('}');
        }
      }
      self.space(out);
    }

    fn input(&mut self) -> Vec<u8> {
      let mut out = String::new();
      self.value(&mut out, 0);
      let mut bytes = out.into_bytes();
      match self.below(8) {
        0 if !bytes.is_empty() => bytes.truncate(self.below(bytes.len())),
        1 => {
          let at = self.below(bytes.len() + 1);
          let inserted = *self
            .pick(&[",", "]", "}", ":", "\"", "\\", " ", "x", "0", "-", ".", "e", "[", "{"])
            .as_bytes()
            .first()
            .expect("a byte");
          bytes.insert(at, inserted);
        }
        2 if !bytes.is_empty() => {
          let at = self.below(bytes.len());
          bytes.remove(at);
        }
        3 => bytes.extend_from_slice(self.pick(&[" 1", "x", " ", "\n", "]", "{}"]).as_bytes()),
        _ => {}
      }
      bytes
    }
  }

  type Decode = fn(&[u8], usize, usize) -> Result<Value, DecodeError>;

  fn outcome(decode: Decode, data: &[u8], max_depth: usize, max_decoded: usize) -> String {
    format!("{:?}", decode(data, max_depth, max_decoded))
  }

  fn least_budget(decode: Decode, data: &[u8], max_depth: usize) -> usize {
    let (mut refused, mut accepted) = (0, data.len() * 64 + 4096);
    if decode(data, max_depth, 0) != Err(DecodeError::OverBudget) {
      return 0;
    }
    while accepted - refused > 1 {
      let middle = usize::midpoint(refused, accepted);
      if decode(data, max_depth, middle) == Err(DecodeError::OverBudget) {
        refused = middle;
      } else {
        accepted = middle;
      }
    }
    accepted
  }

  fn nested(depth: usize, open: &str, close: &str) -> Vec<u8> {
    format!("{}{}", open.repeat(depth), close.repeat(depth)).into_bytes()
  }

  #[test]
  fn reads_a_seeded_corpus_as_serde_json_did_with_the_same_least_budget() {
    let mut corpus = Corpus(0x9e37_79b9_7f4a_7c15);
    let mut inputs: Vec<(Vec<u8>, usize)> = (0..6000).map(|index| (corpus.input(), [16, 4, 1][index % 3])).collect();
    for depth in [DEPTH_CEILING, DEPTH_CEILING + 1, DEPTH_CEILING + 2] {
      inputs.push((nested(depth, "[", "]"), DEPTH_CEILING));
      inputs.push((nested(depth, "{\"a\":", "}"), DEPTH_CEILING));
    }
    inputs.extend(
      [
        &b""[..],
        b" ",
        b"\xef\xbb\xbf1",
        b"\xff",
        b"[1,]",
        b"{\"a\":1,}",
        b"{,}",
        b"[,1]",
        b"{\"a\" 1}",
        b"1 2",
        b"{\"a\":1,\"a\":2}",
        b"[0,{\"x\":{\"k\":0,\"k\":[1]}}]",
        b"{\"1\":0,\"\\u0031\":1}",
        b"{\"a\":[1,2],\"b\":{\"c\":0},\"a\":{\"d\":0}}",
      ]
      .into_iter()
      .map(|input| (input.to_vec(), 16)),
    );
    let sorted = (0..20)
      .map(|key| format!("\"k{key:02}\":{key}"))
      .collect::<Vec<_>>()
      .join(",");
    inputs.push((format!("{{{sorted},\"k07\":0}}").into_bytes(), 16));
    let mut errors = 0;
    let mut repeats = 0;
    for (data, max_depth) in &inputs {
      let label = String::from_utf8_lossy(data);
      let full = data.len() * 64 + 4096;
      let old = outcome(super::decode, data, *max_depth, full);
      assert_eq!(outcome(crate::data::json::decode, data, *max_depth, full), old, "{label}");
      errors += usize::from(old.starts_with("Err"));
      repeats += usize::from(old == "Err(DuplicateKey)");
      let least = least_budget(super::decode, data, *max_depth);
      assert_eq!(least_budget(crate::data::json::decode, data, *max_depth), least, "{label}");
      for budget in [least.saturating_sub(1), least] {
        assert_eq!(
          outcome(crate::data::json::decode, data, *max_depth, budget),
          outcome(super::decode, data, *max_depth, budget),
          "{label} at {budget}"
        );
      }
    }
    println!("{} inputs, {errors} refused, {repeats} for a repeated key", inputs.len());
    assert!(repeats >= 5, "{repeats} repeated keys");
    assert!(
      errors > inputs.len() / 10 && errors < inputs.len() * 9 / 10,
      "{errors} of {}",
      inputs.len()
    );
  }

  #[test]
  fn names_what_it_expects_when_serde_reports_a_wrong_type() {
    use serde::de::Error as _;

    let budget = crate::data::budget::Budget::new(0);
    let seed = super::Seed {
      parent: 0,
      max_depth: 16,
      budget: &budget,
    };
    let error = serde_json::Error::invalid_type(serde::de::Unexpected::Bytes(b"a"), &super::JsonVisitor(seed));
    assert!(error.to_string().contains("a JSON value"), "{error}");
  }
}
