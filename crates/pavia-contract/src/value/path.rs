use std::fmt;

use crate::manifest::shown;

/// One step from a parent value to the child that failed conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step<'a> {
  /// A declared field or variant.
  Field(&'a str),
  /// A list or tuple position.
  Index(usize),
  /// A map key, bounded and quoted when formatted.
  Key(&'a str),
}

impl fmt::Display for Step<'_> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::Field(name) => write!(f, ".{name}"),
      Self::Index(index) => write!(f, "[{index}]"),
      Self::Key(key) => write!(f, "[{:?}]", shown(key)),
    }
  }
}
