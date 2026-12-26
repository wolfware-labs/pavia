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
}

/// A checked record field, including the original key when present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue<E> {
  /// The entry of a required field.
  Required(E),
  /// The entry of an optional field, if present.
  Optional(Option<E>),
}

pub(super) type FieldSlot<E> = Option<FieldValue<E>>;

/// An enum value checked against a variant table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Variant<V> {
  /// A declared variant with its original name.
  Declared {
    /// Position in the declaration table.
    index: usize,
    /// Name from the input.
    name: String,
    /// The value of a data variant.
    payload: Option<V>,
  },
  /// A name admitted by an open enum.
  Undeclared(String),
}

/// A borrowed view of one layer.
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

/// One layer that can move its contents into a checked value.
pub enum OwnedForm<M: ValueModel> {
  /// A text value.
  Text(String),
  /// The elements of a list or tuple.
  Array(Vec<M::Value>),
  /// The entries of a map, record or data variant.
  Map(Vec<(M::Value, M::Value)>),
  /// Any other value, including a value the model refused.
  Other,
}

enum Parts<L: Layer> {
  Text(L::Name),
  Array(L::Items),
  Map(L::Entries),
  Other,
}

type Raw<M> = <M as ValueModel>::Value;

trait Layer: Sized {
  type Model: ValueModel;
  type Value;
  type Name: AsRef<str>;
  type Items: AsRef<[Raw<Self::Model>]>;
  type Entries: AsRef<[(Raw<Self::Model>, Raw<Self::Model>)]>;

  fn parts(self) -> Parts<Self>;
  fn name(key: Self::Value) -> Option<Self::Name>;
  fn entries(entries: Self::Entries) -> impl ExactSizeIterator<Item = (Self::Value, Self::Value)>;
  fn sort_record(_entries: &mut Self::Entries) {}
}

impl<M: ValueModel> Layer for OwnedForm<M> {
  type Model = M;
  type Value = M::Value;
  type Name = String;
  type Items = Vec<M::Value>;
  type Entries = Vec<(M::Value, M::Value)>;

  fn parts(self) -> Parts<Self> {
    match self {
      Self::Text(name) => Parts::Text(name),
      Self::Array(items) => Parts::Array(items),
      Self::Map(entries) => Parts::Map(entries),
      Self::Other => Parts::Other,
    }
  }

  fn name(key: M::Value) -> Option<String> {
    match M::split(key) {
      Ok(Node::Text(name)) => Some(name),
      _ => None,
    }
  }

  fn entries(entries: Self::Entries) -> impl ExactSizeIterator<Item = (M::Value, M::Value)> {
    entries.into_iter()
  }

  fn sort_record(entries: &mut Self::Entries) {
    entries.sort_unstable_by(|a, b| M::text(&a.0).cmp(&M::text(&b.0)));
  }
}

impl<'a, M: ValueModel> Layer for &Form<'a, M> {
  type Model = M;
  type Value = &'a M::Value;
  type Name = &'a str;
  type Items = &'a [M::Value];
  type Entries = &'a [(M::Value, M::Value)];

  fn parts(self) -> Parts<Self> {
    match *self {
      Form::Text(name) => Parts::Text(name),
      Form::Array(items) => Parts::Array(items),
      Form::Map(entries) => Parts::Map(entries),
      Form::Other => Parts::Other,
    }
  }

  fn name(key: &'a M::Value) -> Option<&'a str> {
    M::text(key)
  }

  fn entries(entries: Self::Entries) -> impl ExactSizeIterator<Item = (Self::Value, Self::Value)> {
    entries.iter().map(|(key, value)| (key, value))
  }
}

fn list_rule<L: Layer>(layer: L) -> Result<L::Items, ValueError> {
  match layer.parts() {
    Parts::Array(items) => Ok(items),
    _ => Err(ValueError::Expected("an array")),
  }
}

fn tuple_rule<L: Layer>(layer: L, expected: usize) -> Result<L::Items, ValueError> {
  let items = list_rule(layer)?;
  let found = items.as_ref().len();
  if expected != found {
    return Err(ValueError::TupleLength { expected, found });
  }
  Ok(items)
}

type Entry<L> = (<L as Layer>::Name, <L as Layer>::Value);
const TEXT_KEYS: ValueError = ValueError::Expected("text keys");

fn map_entries<L: Layer>(layer: L) -> Result<L::Entries, ValueError> {
  match layer.parts() {
    Parts::Map(entries) => Ok(entries),
    _ => Err(ValueError::Expected("a map")),
  }
}

fn named_entries<L: Layer>(entries: L::Entries) -> impl Iterator<Item = Result<Entry<L>, ValueError>> {
  L::entries(entries).map(|(key, item)| Ok((L::name(key).ok_or(TEXT_KEYS)?, item)))
}

fn check_repeats(mut names: Vec<&str>) -> Result<(), ValueError> {
  names.sort_unstable();
  if let Some(pair) = names.windows(2).find(|pair| pair[0] == pair[1]) {
    return Err(duplicate_key(pair[0]));
  }
  Ok(())
}

fn map_rule<L: Layer>(layer: L, keys: Keys) -> Result<Vec<Entry<L>>, ValueError> {
  let entries = named_entries::<L>(map_entries(layer)?).collect::<Result<Vec<_>, _>>()?;
  match keys {
    Keys::Unique => {}
    Keys::Any => check_repeats(entries.iter().map(|(name, _)| name.as_ref()).collect())?,
    Keys::Sorted => {
      if let Some(pair) = entries.windows(2).rfind(|pair| pair[0].0.as_ref() == pair[1].0.as_ref()) {
        return Err(duplicate_key(pair[0].0.as_ref()));
      }
    }
  }
  Ok(entries)
}

fn record_rule<L: Layer>(
  layer: L,
  table: &impl FieldTable,
  keys: Keys,
  extras: Extras,
  slots: &mut [FieldSlot<Entry<L>>],
) -> Result<(), ValueError> {
  assert_eq!(table.field_shapes().len(), slots.len());
  let mut entries = map_entries(layer)?;
  match keys {
    Keys::Unique => {}
    Keys::Sorted => L::sort_record(&mut entries),
    Keys::Any => {
      let names = entries.as_ref().iter().map(|(key, _)| L::Model::text(key).ok_or(TEXT_KEYS));
      check_repeats(names.collect::<Result<_, _>>()?)?;
    }
  }
  slots.fill_with(|| None);
  let mut repeated = None;
  let mut unknown = None;
  let mut entries = named_entries::<L>(entries).peekable();
  while let Some(entry) = entries.next() {
    let (key, item) = entry?;
    if matches!(keys, Keys::Sorted) && matches!(entries.peek(), Some(Ok((next, _))) if key.as_ref() == next.as_ref()) {
      repeated = Some(key);
      continue;
    }
    if let Some((index, (_, optional))) = table.field_shapes().enumerate().find(|(_, (name, _))| *name == key.as_ref()) {
      slots[index] = Some(if optional {
        FieldValue::Optional(Some((key, item)))
      } else {
        FieldValue::Required((key, item))
      });
    } else if matches!(extras, Extras::Refuse) && unknown.is_none() {
      unknown = Some(key);
    }
  }
  if let Some(key) = repeated {
    return Err(duplicate_key(key.as_ref()));
  }
  if let Some(key) = unknown {
    return Err(ValueError::UnknownField(shown(key.as_ref()).to_string()));
  }
  for ((name, optional), slot) in table.field_shapes().zip(slots) {
    if slot.is_none() {
      if !optional {
        return Err(ValueError::MissingField(name.to_owned()));
      }
      *slot = Some(FieldValue::Optional(None));
    }
  }
  Ok(())
}

struct Selection<L: Layer> {
  index: Option<usize>,
  name: L::Name,
  payload: Option<L::Value>,
}

fn variant_rule<L: Layer>(layer: L, table: &impl VariantTable) -> Result<Selection<L>, ValueError> {
  const EXPECTED: ValueError = ValueError::Expected("a variant name or a one-entry map");
  let (name, payload) = match layer.parts() {
    Parts::Text(name) => (name, None),
    Parts::Map(entries) => {
      let mut entries = L::entries(entries);
      let (key, item) = entries.next().filter(|_| entries.len() == 0).ok_or(EXPECTED)?;
      (L::name(key).ok_or(EXPECTED)?, Some(item))
    }
    _ => return Err(EXPECTED),
  };
  let declared = table
    .variant_shapes()
    .enumerate()
    .find(|(_, (variant, _))| *variant == name.as_ref());
  if let Some((_, (_, data))) = declared
    && data != payload.is_some()
  {
    return Err(unknown_variant(name.as_ref()));
  }
  Ok(Selection {
    index: declared.map(|(index, _)| index),
    name,
    payload,
  })
}

fn unknown_variant(name: &str) -> ValueError {
  ValueError::UnknownVariant(shown(name).to_string())
}

impl<M: ValueModel> OwnedForm<M> {
  /// Takes one layer. A value the model refused has no container shape.
  #[must_use]
  pub fn of_split(node: Result<Node<M::Value>, ValueError>) -> Self {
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

  /// Returns the list items.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-array.
  pub fn list(self) -> Result<Vec<M::Value>, ValueError> {
    list_rule(self)
  }

  /// Returns exactly `expected` tuple items.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-array or [`ValueError::TupleLength`] for the wrong length.
  pub fn tuple(self, expected: usize) -> Result<Vec<M::Value>, ValueError> {
    tuple_rule(self, expected)
  }

  /// Returns the entries after checking all keys for text before looking for repeats.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-map or non-text key and
  /// [`ValueError::DuplicateKey`] for a repeat detected under the chosen policy.
  pub fn map(self, keys: Keys) -> Result<Vec<(String, M::Value)>, ValueError> {
    map_rule(self, keys)
  }

  /// Fills the slots in declaration order with the checked entries.
  /// With [`Keys::Sorted`], sorts the input in place before checking adjacent keys.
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
    self,
    table: &impl FieldTable,
    keys: Keys,
    extras: Extras,
    slots: &mut [FieldSlot<(String, M::Value)>],
  ) -> Result<(), ValueError> {
    record_rule(self, table, keys, extras, slots)
  }

  /// Returns the checked variant, discarding undeclared payloads on wire decode.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a malformed variant and [`ValueError::UnknownVariant`]
  /// for a name or payload the table does not admit.
  pub fn variant(self, table: &impl VariantTable, reading: Reading) -> Result<Variant<M::Value>, ValueError> {
    let Selection { index, name, payload } = variant_rule(self, table)?;
    if let Some(index) = index {
      return Ok(Variant::Declared { index, name, payload });
    }
    if table.is_open() && is_valid_manifest_name(&name) && (reading == Reading::WireDecode || payload.is_none()) {
      return Ok(Variant::Undeclared(name));
    }
    Err(unknown_variant(&name))
  }
}

impl<'a, M: ValueModel> Form<'a, M> {
  /// Returns the list items.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-array.
  pub fn list(&self) -> Result<&'a [M::Value], ValueError> {
    list_rule(self)
  }

  /// Returns exactly `expected` tuple items.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-array or [`ValueError::TupleLength`] for the wrong length.
  pub fn tuple(&self, expected: usize) -> Result<&'a [M::Value], ValueError> {
    tuple_rule(self, expected)
  }

  /// Returns the entries after checking all keys for text before looking for repeats.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-map or non-text key and
  /// [`ValueError::DuplicateKey`] for a repeat detected under the chosen policy.
  pub fn map(&self, keys: Keys) -> Result<Vec<(&'a str, &'a M::Value)>, ValueError> {
    map_rule(self, keys)
  }

  /// Fills the slots in declaration order with the checked entries.
  /// With [`Keys::Sorted`], the input must already be sorted by key.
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
    slots: &mut [FieldSlot<(&'a str, &'a M::Value)>],
  ) -> Result<(), ValueError> {
    record_rule(self, table, keys, extras, slots)
  }

  /// Returns a declared variant's index and payload for encoding.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a malformed variant and [`ValueError::UnknownVariant`]
  /// for an undeclared name or a payload that disagrees with the declaration.
  pub fn declared(&self, table: &impl VariantTable) -> Result<(usize, Option<&'a M::Value>), ValueError> {
    let Selection { index, name, payload } = variant_rule(self, table)?;
    Ok((index.ok_or_else(|| unknown_variant(name))?, payload))
  }
}
