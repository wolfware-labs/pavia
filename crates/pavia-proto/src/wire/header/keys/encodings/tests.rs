use std::collections::BTreeSet;

use super::{Rules, Shape, written};

#[test]
fn writes_a_nan_key_as_a_nan_of_every_float_width() {
  let rules = Rules {
    tags_and_indefinite: false,
  };
  let nan = Shape::Float(f64::NAN);
  assert_eq!(written(&nan, None, rules), [0xf9, 0x7e, 0x00]);
  let mut widths = BTreeSet::new();
  for seed in 0..64 {
    let bytes = written(&nan, Some(seed), rules);
    let is_nan = match bytes.as_slice() {
      [0xf9, payload @ ..] => half::f16::from_be_bytes(payload.try_into().expect("two bytes")).is_nan(),
      [0xfa, payload @ ..] => f32::from_be_bytes(payload.try_into().expect("four bytes")).is_nan(),
      [0xfb, payload @ ..] => f64::from_be_bytes(payload.try_into().expect("eight bytes")).is_nan(),
      _ => false,
    };
    assert!(is_nan, "seed {seed}: {bytes:02x?}");
    widths.insert(bytes[0]);
  }
  assert_eq!(widths, BTreeSet::from([0xf9, 0xfa, 0xfb]));
}
