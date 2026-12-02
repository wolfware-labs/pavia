//! Map keys written in alternative encodings, for the oracles that check the duplicate-key rule
//! (§12.3) against the bytes the `cbor` encoder writes. [`key_pair`] writes one key twice, each
//! time with its own choice at every node: the head width of integers, lengths and tag numbers,
//! the float width among those that hold the value exactly, the payload and sign of a NaN, and,
//! where allowed, an indefinite length and the chunks of a string. Half of the pairs differ in
//! one leaf.

use proptest::prelude::*;

/// One CBOR item, written by [`write`] in any of its encodings.
#[derive(Debug, Clone)]
pub(crate) enum Shape {
  Unsigned(u64),
  Negative(u64),
  Float(f64),
  Text(String),
  Bytes(Vec<u8>),
  Bool(bool),
  Null,
  Undefined,
  Simple(u8),
  Array(Vec<Shape>),
  Map(Vec<(Shape, Shape)>),
  Tag(u64, Box<Shape>),
}

/// What a header allows besides a data section's items: tags and indefinite lengths, or neither.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rules {
  pub(crate) tags_and_indefinite: bool,
}

/// Two encodings of one key, or of two keys that differ in one leaf.
pub(crate) fn key_pair(rules: Rules) -> impl Strategy<Value = (Vec<u8>, Vec<u8>)> {
  (any_key(rules), any::<u64>(), any::<u64>(), any::<bool>(), any::<usize>()).prop_map(
    move |(key, first, second, near, leaf)| {
      let other = if near { nudged(&key, leaf) } else { key.clone() };
      (written(&key, Some(first), rules), written(&other, Some(second), rules))
    },
  )
}

fn any_leaf() -> impl Strategy<Value = Shape> {
  let integer = prop_oneof![0_u64..30, Just(255), Just(256), Just(65_536), Just(1 << 32), any::<u64>()];
  let float = prop_oneof![
    Just(0.0),
    Just(-0.0),
    Just(1.0),
    Just(1.5),
    Just(65_504.0),
    Just(100_000.0),
    Just(1.1),
    Just(5.960_464_477_539_063e-8),
    Just(f64::INFINITY),
    Just(f64::NEG_INFINITY),
    Just(f64::NAN),
    any::<f32>().prop_map(f64::from),
    any::<f64>(),
  ];
  prop_oneof![
    integer.clone().prop_map(Shape::Unsigned),
    integer.prop_map(Shape::Negative),
    float.prop_map(Shape::Float),
    "[ab\u{e9}]{0,4}".prop_map(Shape::Text),
    prop::collection::vec(0_u8..3, 0..4).prop_map(Shape::Bytes),
    any::<bool>().prop_map(Shape::Bool),
    Just(Shape::Null),
    Just(Shape::Undefined),
    prop_oneof![0_u8..20, 32_u8..=255].prop_map(Shape::Simple),
  ]
}

/// A map key: a leaf, or arrays, maps and (where `rules` allow) tags around leaves, three levels
/// deep at most; the keys of each map are distinct under the rule.
pub(crate) fn any_key(rules: Rules) -> impl Strategy<Value = Shape> {
  any_leaf().prop_recursive(3, 16, 3, move |inner| {
    let tags = if rules.tags_and_indefinite { 1 } else { 0 };
    prop_oneof![
      2 => prop::collection::vec(inner.clone(), 0..3).prop_map(Shape::Array),
      2 => prop::collection::vec((inner.clone(), inner.clone()), 0..3).prop_map(move |entries| {
        let mut seen = Vec::new();
        Shape::Map(
          entries
            .into_iter()
            .filter(|(key, _)| {
              let canonical = written(key, None, rules);
              let fresh = !seen.contains(&canonical);
              seen.push(canonical);
              fresh
            })
            .collect(),
        )
      }),
      tags => (prop_oneof![0_u64..30, any::<u64>()], inner).prop_map(|(tag, item)| Shape::Tag(tag, Box::new(item))),
    ]
  })
}

/// `key` with its leaf number `leaf` (counted modulo the leaves) changed to a near value.
fn nudged(key: &Shape, leaf: usize) -> Shape {
  let mut key = key.clone();
  let count = leaves(&key);
  nudge(&mut key, &mut (leaf % count.max(1)));
  key
}

fn leaves(key: &Shape) -> usize {
  match key {
    Shape::Array(items) => items.iter().map(leaves).sum(),
    Shape::Map(entries) => entries.iter().map(|(key, value)| leaves(key) + leaves(value)).sum(),
    Shape::Tag(_, item) => leaves(item),
    _ => 1,
  }
}

fn nudge(key: &mut Shape, skip: &mut usize) -> bool {
  match key {
    Shape::Array(items) => items.iter_mut().any(|item| nudge(item, skip)),
    Shape::Map(entries) => entries.iter_mut().any(|(key, value)| nudge(key, skip) || nudge(value, skip)),
    Shape::Tag(_, item) => nudge(item, skip),
    _ if *skip > 0 => {
      *skip -= 1;
      false
    }
    leaf => {
      *leaf = match &*leaf {
        Shape::Unsigned(n) => Shape::Unsigned(*n ^ 1),
        Shape::Negative(n) => Shape::Negative(*n ^ 1),
        Shape::Float(x) => Shape::Float(-*x),
        Shape::Text(text) => Shape::Text(format!("{text}a")),
        Shape::Bytes(bytes) => Shape::Bytes([bytes.as_slice(), &[0]].concat()),
        Shape::Bool(b) => Shape::Bool(!*b),
        Shape::Null => Shape::Undefined,
        Shape::Undefined => Shape::Null,
        Shape::Simple(n) => Shape::Simple(*n ^ 1),
        composite => composite.clone(),
      };
      true
    }
  }
}

/// `key` in the encoding `seed` picks, or, with no seed, in the shortest definite one, as the
/// `cbor` encoder writes it.
pub(crate) fn written(key: &Shape, seed: Option<u64>, rules: Rules) -> Vec<u8> {
  let mut out = Vec::new();
  write(key, &mut Picker(seed), rules, &mut out);
  out
}

struct Picker(Option<u64>);

impl Picker {
  fn pick(&mut self, choices: usize) -> usize {
    let Some(state) = &mut self.0 else {
      return 0;
    };
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((z ^ (z >> 31)) % choices as u64) as usize
  }

  fn indefinite(&mut self, rules: Rules) -> bool {
    rules.tags_and_indefinite && self.pick(2) == 1
  }
}

fn head(major: u8, n: u64, picker: &mut Picker, out: &mut Vec<u8>) {
  let shortest = match n {
    0..24 => 0,
    24..0x100 => 1,
    0x100..0x1_0000 => 2,
    0x1_0000..0x1_0000_0000 => 3,
    _ => 4,
  };
  let width = shortest + picker.pick(5 - shortest);
  let bytes = n.to_be_bytes();
  match width {
    0 => out.push(major << 5 | n as u8),
    1 => out.extend([major << 5 | 24, bytes[7]]),
    2 => out.extend([&[major << 5 | 25], &bytes[6..]].concat()),
    3 => out.extend([&[major << 5 | 26], &bytes[4..]].concat()),
    _ => out.extend([&[major << 5 | 27], &bytes[..]].concat()),
  }
}

fn string(major: u8, bytes: &[u8], cuts: &[usize], picker: &mut Picker, rules: Rules, out: &mut Vec<u8>) {
  if !picker.indefinite(rules) {
    head(major, bytes.len() as u64, picker, out);
    out.extend_from_slice(bytes);
    return;
  }
  out.push(major << 5 | 31);
  let mut start = 0;
  for &cut in cuts.iter().chain([&bytes.len()]) {
    if cut == bytes.len() || picker.pick(2) == 1 {
      head(major, (cut - start) as u64, picker, out);
      out.extend_from_slice(&bytes[start..cut]);
      start = cut;
    }
  }
  out.push(0xff);
}

fn float(x: f64, picker: &mut Picker, out: &mut Vec<u8>) {
  if x.is_nan() {
    if picker.0.is_none() {
      out.extend([0xf9, 0x7e, 0x00]);
      return;
    }
    let sign = picker.pick(2) as u64;
    match picker.pick(3) {
      0 => {
        let bits = (sign << 15 | 0x7c00 | (1 + picker.pick(0x3ff) as u64)) as u16;
        out.extend([&[0xf9], &bits.to_be_bytes()[..]].concat());
      }
      1 => {
        let bits = (sign << 31 | 0x7f80_0000 | (1 + picker.pick(0x7f_ffff) as u64)) as u32;
        out.extend([&[0xfa], &bits.to_be_bytes()[..]].concat());
      }
      _ => {
        let bits = sign << 63 | 0x7ff0_0000_0000_0000 | (1 + picker.pick(0xf_ffff_ffff_ffff) as u64);
        out.extend([&[0xfb], &bits.to_be_bytes()[..]].concat());
      }
    }
    return;
  }
  let half = half::f16::from_f64(x);
  let single = x as f32;
  let mut widths = Vec::new();
  if half.to_f64().to_bits() == x.to_bits() {
    widths.push([&[0xf9], &half.to_bits().to_be_bytes()[..]].concat());
  }
  if f64::from(single).to_bits() == x.to_bits() {
    widths.push([&[0xfa], &single.to_bits().to_be_bytes()[..]].concat());
  }
  widths.push([&[0xfb], &x.to_bits().to_be_bytes()[..]].concat());
  let pick = picker.pick(widths.len());
  out.extend_from_slice(&widths[pick]);
}

fn write(key: &Shape, picker: &mut Picker, rules: Rules, out: &mut Vec<u8>) {
  match key {
    Shape::Unsigned(n) => head(0, *n, picker, out),
    Shape::Negative(n) => head(1, *n, picker, out),
    Shape::Float(x) => float(*x, picker, out),
    Shape::Text(text) => {
      let cuts: Vec<usize> = text.char_indices().map(|(index, _)| index).skip(1).collect();
      string(3, text.as_bytes(), &cuts, picker, rules, out);
    }
    Shape::Bytes(bytes) => {
      let cuts: Vec<usize> = (1..bytes.len()).collect();
      string(2, bytes, &cuts, picker, rules, out);
    }
    Shape::Bool(b) => out.push(if *b { 0xf5 } else { 0xf4 }),
    Shape::Null => out.push(0xf6),
    Shape::Undefined => out.push(0xf7),
    Shape::Simple(n) if *n < 24 => out.push(0xe0 | n),
    Shape::Simple(n) => out.extend([0xf8, *n]),
    Shape::Array(items) => {
      let indefinite = picker.indefinite(rules);
      if indefinite {
        out.push(0x9f);
      } else {
        head(4, items.len() as u64, picker, out);
      }
      for item in items {
        write(item, picker, rules, out);
      }
      if indefinite {
        out.push(0xff);
      }
    }
    Shape::Map(entries) => {
      let indefinite = picker.indefinite(rules);
      if indefinite {
        out.push(0xbf);
      } else {
        head(5, entries.len() as u64, picker, out);
      }
      for (key, value) in entries {
        write(key, picker, rules, out);
        write(value, picker, rules, out);
      }
      if indefinite {
        out.push(0xff);
      }
    }
    Shape::Tag(tag, item) => {
      head(6, *tag, picker, out);
      write(item, picker, rules, out);
    }
  }
}
