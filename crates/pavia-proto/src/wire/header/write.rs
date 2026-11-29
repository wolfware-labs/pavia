//! Writing CBOR items straight to an output, without building a [`Value`](super::Value) first.
//!
//! The caller writes the items of a header in core deterministic order itself (spec §5.4.1): map
//! sizes up front, keys sorted. [`Measure`] counts the bytes a header takes, so a frame can write
//! its Length prefix before the header without buffering it.

use bytes::BufMut;
use half::f16;

/// Major type 0, an unsigned integer (RFC 8949 §3.1).
pub(crate) const UNSIGNED: u8 = 0;
/// Major type 1, a negative integer.
pub(crate) const NEGATIVE: u8 = 1;
/// Major type 2, a byte string.
pub(crate) const BYTES: u8 = 2;
/// Major type 3, a text string.
pub(crate) const TEXT: u8 = 3;
/// Major type 4, an array.
pub(crate) const ARRAY: u8 = 4;
/// Major type 5, a map.
pub(crate) const MAP: u8 = 5;
/// Major type 6, a tagged item.
pub(crate) const TAG: u8 = 6;
/// Major type 7, a simple value or a float.
pub(crate) const SIMPLE: u8 = 7;

/// Where CBOR items go. Every method but [`Sink::put`] writes one item head or one whole item.
pub trait Sink {
  /// Appends raw bytes.
  fn put(&mut self, bytes: &[u8]);

  /// Writes an item head with the shortest argument (RFC 8949 §4.2.1).
  fn head(&mut self, major_type: u8, argument: u64) {
    let major_type = major_type << 5;
    match argument {
      0..24 => self.put(&[major_type | argument as u8]),
      24..0x100 => self.put(&[major_type | 24, argument as u8]),
      0x100..0x1_0000 => {
        self.put(&[major_type | 25]);
        self.put(&(argument as u16).to_be_bytes());
      }
      0x1_0000..0x1_0000_0000 => {
        self.put(&[major_type | 26]);
        self.put(&(argument as u32).to_be_bytes());
      }
      _ => {
        self.put(&[major_type | 27]);
        self.put(&argument.to_be_bytes());
      }
    }
  }

  /// Writes an unsigned integer.
  fn uint(&mut self, n: u64) {
    self.head(UNSIGNED, n);
  }

  /// Writes a text string.
  fn text(&mut self, text: &str) {
    self.head(TEXT, text.len() as u64);
    self.put(text.as_bytes());
  }

  /// Writes a byte string.
  fn bytes(&mut self, bytes: &[u8]) {
    self.head(BYTES, bytes.len() as u64);
    self.put(bytes);
  }

  /// Writes `false` or `true`.
  fn bool(&mut self, b: bool) {
    self.put(&[if b { 0xf5 } else { 0xf4 }]);
  }

  /// Writes null, simple value 22 (RFC 8949 §3.3).
  fn null(&mut self) {
    self.put(&[0xf6]);
  }

  /// Writes undefined, simple value 23 (RFC 8949 §3.3).
  fn undefined(&mut self) {
    self.put(&[0xf7]);
  }

  /// Writes the head of an array of `len` items; the items follow.
  fn array(&mut self, len: u64) {
    self.head(ARRAY, len);
  }

  /// Writes the head of a map of `len` entries; the keys and values follow, keys sorted.
  fn map(&mut self, len: u64) {
    self.head(MAP, len);
  }

  /// Writes the shortest of half, single and double precision that keeps `x` exactly, and NaN as
  /// the half-precision `f9 7e 00` (RFC 8949 §4.2.1, §4.2.2).
  fn float(&mut self, x: f64) {
    if x.is_nan() {
      self.put(&[0xf9, 0x7e, 0x00]);
      return;
    }
    let half = f16::from_f64(x);
    if half.to_f64().to_bits() == x.to_bits() {
      self.put(&[0xf9]);
      self.put(&half.to_bits().to_be_bytes());
      return;
    }
    let single = x as f32;
    if f64::from(single).to_bits() == x.to_bits() {
      self.put(&[0xfa]);
      self.put(&single.to_bits().to_be_bytes());
      return;
    }
    self.put(&[0xfb]);
    self.put(&x.to_bits().to_be_bytes());
  }
}

/// A sink that only counts the bytes written to it.
#[derive(Debug, Default)]
pub struct Measure(pub usize);

impl Sink for Measure {
  fn put(&mut self, bytes: &[u8]) {
    self.0 += bytes.len();
  }
}

/// A sink that writes to a [`BufMut`].
pub struct Out<'b, B: BufMut>(pub &'b mut B);

impl<B: BufMut> Sink for Out<'_, B> {
  fn put(&mut self, bytes: &[u8]) {
    self.0.put_slice(bytes);
  }
}

#[cfg(test)]
mod tests {
  use super::{Measure, Out, Sink};

  #[test]
  fn writes_null_and_undefined_as_simple_values_22_and_23() {
    let mut written = Vec::new();
    Out(&mut written).null();
    Out(&mut written).undefined();
    assert_eq!(written, [0xf6, 0xf7]);
  }

  #[test]
  fn counts_one_byte_for_null_and_for_undefined() {
    let mut measure = Measure::default();
    measure.null();
    measure.undefined();
    assert_eq!(measure.0, 2);
  }
}
