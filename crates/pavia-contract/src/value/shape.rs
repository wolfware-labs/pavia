use super::{Node, ValueError, ValueModel};
use crate::manifest::shown;
use crate::name::is_valid_manifest_name;
use crate::schema::{Enum, Struct};

pub(super) fn duplicate_key(key: &str) -> ValueError {
  ValueError::DuplicateKey(shown(key).to_string())
}

mod sealed {
  pub trait Sealed {}
}

/// A field's name and presence rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldShape {
  pub(super) name: &'static str,
  pub(super) optional: bool,
}

impl FieldShape {
  /// A field whose key must be present even if the value can be null.
  #[must_use]
  pub const fn required(name: &'static str) -> Self {
    Self { name, optional: false }
  }

  /// A field whose key can be omitted.
  #[must_use]
  pub const fn optional(name: &'static str) -> Self {
    Self { name, optional: true }
  }
}

/// A struct or named variant's fields in declaration order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record<const N: usize>(pub(super) [FieldShape; N]);

impl<const N: usize> Record<N> {
  /// Describes the fields in the order used by the conversion.
  #[must_use]
  pub const fn new(fields: [FieldShape; N]) -> Self {
    Self(fields)
  }
}

/// The field rules of a schema or a Rust record.
pub trait FieldTable: sealed::Sealed {
  /// Each field name and whether its key may be omitted, in declaration order.
  fn field_shapes(&self) -> impl ExactSizeIterator<Item = (&str, bool)>;
}

impl sealed::Sealed for Struct {}
impl FieldTable for Struct {
  fn field_shapes(&self) -> impl ExactSizeIterator<Item = (&str, bool)> {
    self.fields().iter().map(|field| (field.name(), field.is_optional()))
  }
}

impl<const N: usize> sealed::Sealed for Record<N> {}
impl<const N: usize> FieldTable for Record<N> {
  fn field_shapes(&self) -> impl ExactSizeIterator<Item = (&str, bool)> {
    self.0.iter().map(|field| (field.name, field.optional))
  }
}

/// A variant's name and payload rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantShape {
  pub(super) name: &'static str,
  pub(super) data: bool,
}

impl VariantShape {
  /// A variant represented by its name alone.
  #[must_use]
  pub const fn unit(name: &'static str) -> Self {
    Self { name, data: false }
  }

  /// A variant with a payload.
  #[must_use]
  pub const fn data(name: &'static str) -> Self {
    Self { name, data: true }
  }
}

/// An enum's declared variants, excluding the catch-all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice<const N: usize> {
  pub(super) variants: [VariantShape; N],
  open: bool,
}

impl<const N: usize> Choice<N> {
  /// Describes a closed enum in declaration order.
  #[must_use]
  pub const fn new(variants: [VariantShape; N]) -> Self {
    Self { variants, open: false }
  }

  /// Allows undeclared names on read.
  #[must_use]
  pub const fn open(mut self) -> Self {
    self.open = true;
    self
  }
}

/// The variant rules of a schema or a Rust enum.
pub trait VariantTable: sealed::Sealed {
  /// Each name and whether it requires a payload, in declaration order.
  fn variant_shapes(&self) -> impl Iterator<Item = (&str, bool)>;

  /// Whether the enum accepts undeclared names on read.
  fn is_open(&self) -> bool;
}

impl sealed::Sealed for Enum {}
impl VariantTable for Enum {
  fn variant_shapes(&self) -> impl Iterator<Item = (&str, bool)> {
    self.variants().iter().map(|variant| (variant.name(), variant.ty().is_some()))
  }

  fn is_open(&self) -> bool {
    self.is_open()
  }
}

impl<const N: usize> sealed::Sealed for Choice<N> {}
impl<const N: usize> VariantTable for Choice<N> {
  fn variant_shapes(&self) -> impl Iterator<Item = (&str, bool)> {
    self.variants.iter().map(|variant| (variant.name, variant.data))
  }

  fn is_open(&self) -> bool {
    self.open
  }
}

/// How a map's keys are checked for repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keys {
  /// The decoder already checked, or the destination rejects duplicate keys.
  Unique,
  /// Entries are sorted by text key. Check adjacent entries.
  Sorted,
  /// Entries can arrive in any order. Sort borrowed keys before checking.
  Any,
}

/// How to handle undeclared fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extras {
  /// Skip extra fields when reading.
  Ignore,
  /// Reject extra fields when writing.
  Refuse,
}

/// Which representations of an undeclared variant an open enum admits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
  /// Read its name and discard any payload.
  WireDecode,
  /// Read only a name with no payload.
  Normalized,
  /// Reject undeclared names.
  Encode,
}

/// The result of looking up a variant name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matched {
  /// Index in the declaration table.
  Declared(usize),
  /// A name admitted by an open enum.
  Undeclared,
}

/// A borrowed view of one layer. Entry indices refer to this exact slice.
pub enum Form<'a, M: ValueModel> {
  /// A text value.
  Text(&'a str),
  /// The elements of a list or tuple.
  Array(&'a [M::Value]),
  /// The entries of a map, record or data variant.
  Map(&'a [(M::Value, M::Value)]),
  /// Any other value.
  Other,
}

impl<'a, M: ValueModel> Form<'a, M> {
  /// Borrows one layer. A value the model refused has no container shape.
  #[must_use]
  pub fn of_split(node: &'a Result<Node<M::Value>, ValueError>) -> Self {
    match node {
      Ok(Node::Text(text)) => Self::Text(text),
      Ok(Node::Array(items)) => Self::Array(items),
      Ok(Node::Map(entries)) => Self::Map(entries),
      Ok(
        Node::Null | Node::Bool(_) | Node::Integer(_) | Node::Float(_) | Node::Bytes(_) | Node::Timestamp(_) | Node::Uuid(_),
      )
      | Err(_) => Self::Other,
    }
  }

  /// Returns the list length.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-array.
  pub fn list(&self) -> Result<usize, ValueError> {
    match self {
      Self::Array(items) => Ok(items.len()),
      _ => Err(ValueError::Expected("an array")),
    }
  }

  /// Checks a tuple's length.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-array or [`ValueError::TupleLength`] for the wrong length.
  pub fn tuple(&self, expected: usize) -> Result<(), ValueError> {
    let found = self.list()?;
    if expected != found {
      return Err(ValueError::TupleLength { expected, found });
    }
    Ok(())
  }

  const TEXT_KEYS: ValueError = ValueError::Expected("text keys");

  fn key(key: &M::Value) -> Result<&str, ValueError> {
    M::text(key).ok_or(Self::TEXT_KEYS)
  }

  pub(super) fn into_key(key: M::Value) -> Result<String, ValueError> {
    match M::split(key)? {
      Node::Text(name) => Ok(name),
      _ => Err(Self::TEXT_KEYS),
    }
  }

  /// Checks every key's type before looking for repeats.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-map or non-text key and
  /// [`ValueError::DuplicateKey`] for a repeat detected under the chosen policy.
  pub fn map(&self, keys: Keys) -> Result<(), ValueError> {
    let Self::Map(entries) = self else {
      return Err(ValueError::Expected("a map"));
    };
    let names = entries.iter().map(|(key, _)| Self::key(key));
    let repeated = match keys {
      Keys::Any => {
        let mut names = names.collect::<Result<Vec<_>, _>>()?;
        names.sort_unstable();
        names.windows(2).find(|pair| pair[0] == pair[1]).map(|pair| pair[0])
      }
      Keys::Sorted | Keys::Unique => {
        let mut previous = None;
        let mut repeated = None;
        for name in names {
          let name = name?;
          if matches!(keys, Keys::Sorted) && previous == Some(name) {
            repeated = Some(name);
          }
          previous = Some(name);
        }
        repeated
      }
    };
    match repeated {
      Some(key) => Err(duplicate_key(key)),
      None => Ok(()),
    }
  }

  /// Sets each declared field's slot to its entry index, or None for an absent optional field.
  ///
  /// # Errors
  ///
  /// Returns the errors of [`Self::map`], [`ValueError::UnknownField`] for a refused extra
  /// field or [`ValueError::MissingField`] for an absent required field.
  ///
  /// # Panics
  ///
  /// Panics if the slot count differs from the number of declared fields.
  pub fn record(
    &self,
    table: &impl FieldTable,
    keys: Keys,
    extras: Extras,
    slots: &mut [Option<usize>],
  ) -> Result<(), ValueError> {
    assert_eq!(table.field_shapes().len(), slots.len());
    self.map(keys)?;
    let Self::Map(entries) = self else {
      unreachable!("record requires a map")
    };
    slots.fill(None);
    for (index, (key, _)) in entries.iter().enumerate() {
      let key = Self::key(key)?;
      if let Some(field) = table.field_shapes().position(|(name, _)| name == key) {
        slots[field] = Some(index);
      } else if matches!(extras, Extras::Refuse) {
        return Err(ValueError::UnknownField(shown(key).to_string()));
      }
    }
    for ((name, optional), slot) in table.field_shapes().zip(slots) {
      if !optional && slot.is_none() {
        return Err(ValueError::MissingField(name.to_owned()));
      }
    }
    Ok(())
  }

  fn variant_parts(&self) -> Result<(&'a str, Option<usize>), ValueError> {
    let expected = ValueError::Expected("a variant name or a one-entry map");
    match self {
      Self::Text(name) => Ok((name, None)),
      Self::Map([(key, _)]) => Ok((M::text(key).ok_or(expected)?, Some(0))),
      _ => Err(expected),
    }
  }

  /// Returns the declared variant or catch-all and the payload's entry index, if present.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a malformed variant and [`ValueError::UnknownVariant`]
  /// for a name or payload the table does not admit.
  pub fn variant(&self, table: &impl VariantTable, reading: Reading) -> Result<(Matched, Option<usize>), ValueError> {
    let (name, payload) = self.variant_parts()?;
    if let Some((index, (_, data))) = table.variant_shapes().enumerate().find(|(_, (variant, _))| *variant == name) {
      if data == payload.is_some() {
        return Ok((Matched::Declared(index), payload));
      }
    } else if table.is_open()
      && is_valid_manifest_name(name)
      && match reading {
        Reading::WireDecode => true,
        Reading::Normalized => payload.is_none(),
        Reading::Encode => false,
      }
    {
      return Ok((Matched::Undeclared, payload));
    }
    Err(ValueError::UnknownVariant(shown(name).to_string()))
  }
}
