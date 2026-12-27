use std::collections::BTreeMap;

use thiserror::Error;

use super::{Call, Channel, Datagram, Document, Manifest, Method, Param, Service, Streams};
use crate::schema::{Definition, Enum, Field, Struct, Type, Variant};

/// One component of a change location. A namespace containing punctuation stays a single key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Segment<'a> {
  /// A manifest key or a name in a collection.
  Key(&'a str),
  /// A zero-based argument or tuple position.
  Index(usize),
}

use Segment::{Index, Key};

/// A change at one location in a pair of documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change<'a> {
  path: Vec<Segment<'a>>,
  rule: Rule,
}

impl<'a> Change<'a> {
  /// The location from the root, or an empty slice for the whole document.
  #[must_use]
  pub fn path(&self) -> &[Segment<'a>] {
    &self.path
  }

  /// The applicable §12.7 rule.
  #[must_use]
  pub const fn rule(&self) -> Rule {
    self.rule
  }

  /// Whether this change alone breaks compatibility.
  #[must_use]
  pub const fn is_breaking(&self) -> bool {
    self.rule.is_breaking()
  }
}

/// A compatibility rule from §12.7. Each new rule needs a fixture triple, an entry in the
/// CLI README and a case in the property test catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Rule {
  /// A service, method, channel namespace or datagram topic was added.
  EntryAdded,
  /// A named type was added. The change is reported once at `types.<Name>`, not at each use.
  TypeAdded,
  /// A struct gained an optional field that older senders can omit.
  OptionalFieldAdded,
  /// An enum that was already open gained a variant.
  OpenEnumVariantAdded,
  /// Only documentation or the top-level application name changed. The fingerprint is unchanged.
  DocsOrNameEdited,
  /// A closed enum now accepts unknown variants.
  EnumOpened,
  /// A method now declares that it is idempotent.
  IdempotentEnabled,
  /// A channel namespace now supports history.
  HistoryEnabled,
  /// A struct gained a required field that older senders omit.
  RequiredFieldAdded,
  /// An item was removed or renamed. A rename removes the old name.
  Removed,
  /// An enum that was previously closed gained a variant.
  ClosedEnumVariantAdded,
  /// A type, shape or kind changed. This includes a reference to a different named type.
  TypeShapeOrKindChanged,
  /// A method gained a parameter.
  ParameterAdded,
  /// An open enum now rejects unknown variants.
  EnumClosed,
  /// A method no longer declares that it is idempotent.
  IdempotentDisabled,
  /// A datagram topic changed its mode or direction.
  DatagramModeOrDirectionChanged,
  /// A new `snapshot`, `presence_info`, `subscribe` or `error` replaces an empty data section.
  DataSectionAdded,
  /// No other rule covers the change, so the checker treats it as breaking.
  Unlisted,
}

impl Rule {
  /// The stable rule identifier in compatibility reports.
  #[must_use]
  pub const fn id(self) -> &'static str {
    match self {
      Self::EntryAdded => "entry_added",
      Self::TypeAdded => "type_added",
      Self::OptionalFieldAdded => "optional_field_added",
      Self::OpenEnumVariantAdded => "open_enum_variant_added",
      Self::DocsOrNameEdited => "docs_or_name_edited",
      Self::EnumOpened => "enum_opened",
      Self::IdempotentEnabled => "idempotent_enabled",
      Self::HistoryEnabled => "history_enabled",
      Self::RequiredFieldAdded => "required_field_added",
      Self::Removed => "removed",
      Self::ClosedEnumVariantAdded => "closed_enum_variant_added",
      Self::TypeShapeOrKindChanged => "type_shape_or_kind_changed",
      Self::ParameterAdded => "parameter_added",
      Self::EnumClosed => "enum_closed",
      Self::IdempotentDisabled => "idempotent_disabled",
      Self::DatagramModeOrDirectionChanged => "datagram_mode_or_direction_changed",
      Self::DataSectionAdded => "data_section_added",
      Self::Unlisted => "unlisted",
    }
  }

  /// Whether this rule breaks compatibility with the previous contract.
  #[must_use]
  pub const fn is_breaking(self) -> bool {
    match self {
      Self::EntryAdded
      | Self::TypeAdded
      | Self::OptionalFieldAdded
      | Self::OpenEnumVariantAdded
      | Self::DocsOrNameEdited
      | Self::EnumOpened
      | Self::IdempotentEnabled
      | Self::HistoryEnabled => false,
      Self::RequiredFieldAdded
      | Self::Removed
      | Self::ClosedEnumVariantAdded
      | Self::TypeShapeOrKindChanged
      | Self::ParameterAdded
      | Self::EnumClosed
      | Self::IdempotentDisabled
      | Self::DatagramModeOrDirectionChanged
      | Self::DataSectionAdded
      | Self::Unlisted => true,
    }
  }
}

/// The most changes kept in a report. This keeps CI output readable and bounds report memory
/// and output by the limit times the longest path. Every change counts toward the verdict.
pub const MAX_REPORTED_CHANGES: usize = 1000;

/// The result of checking whether the new document is compatible with the old one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff<'a> {
  changes: Vec<Change<'a>>,
  breaking: bool,
  omitted: usize,
  old: [u8; 32],
  new: [u8; 32],
}

impl<'a> Diff<'a> {
  /// Up to [`MAX_REPORTED_CHANGES`] in deterministic order. If the first breaking change
  /// occurs later, it replaces the last entry.
  #[must_use]
  pub fn changes(&self) -> &[Change<'a>] {
    &self.changes
  }

  /// Whether at least one change breaks compatibility.
  #[must_use]
  pub const fn is_breaking(&self) -> bool {
    self.breaking
  }

  /// The number of changes beyond the report limit.
  #[must_use]
  pub const fn omitted(&self) -> usize {
    self.omitted
  }

  /// The verified fingerprints in old, new order.
  #[must_use]
  pub const fn fingerprints(&self) -> ([u8; 32], [u8; 32]) {
    (self.old, self.new)
  }
}

/// A normative difference contradicts the fingerprints of the two documents.
#[derive(Debug, Error)]
#[error("different contracts have the same fingerprint")]
pub struct DiffError;

impl Document {
  /// Compares this contract with a proposed replacement (§12.7).
  ///
  /// Names match within their own collections. Arguments and tuple items match by position.
  /// A reference compares by target name. Each definition is visited once, even for recursive
  /// types. Documentation and application name edits appear only when the contract is unchanged.
  ///
  /// # Errors
  ///
  /// Returns [`DiffError`] when a typed change contradicts equal fingerprints.
  pub fn diff<'a>(&'a self, new: &'a Self) -> Result<Diff<'a>, DiffError> {
    let mut walk = Walk::default();
    walk.manifest(&self.manifest, &new.manifest);
    if self.fingerprint == new.fingerprint {
      if walk.total > 0 {
        return Err(DiffError);
      }
      if self.source != new.source {
        walk.emit(Rule::DocsOrNameEdited);
      }
    } else if walk.total == 0 {
      walk.emit(Rule::Unlisted);
    }
    Ok(Diff {
      breaking: walk.breaking,
      omitted: walk.total - walk.changes.len(),
      changes: walk.changes,
      old: self.fingerprint,
      new: new.fingerprint,
    })
  }
}

#[derive(Default)]
struct Walk<'a> {
  total: usize,
  breaking: bool,
  path: Vec<Segment<'a>>,
  changes: Vec<Change<'a>>,
}

impl<'a> Walk<'a> {
  fn at(&mut self, step: Segment<'a>, visit: impl FnOnce(&mut Self)) {
    self.path.push(step);
    visit(self);
    self.path.pop();
  }

  fn emit(&mut self, rule: Rule) {
    self.total += 1;
    let first_breaking = !self.breaking && rule.is_breaking();
    self.breaking |= rule.is_breaking();
    if self.changes.len() == MAX_REPORTED_CHANGES {
      if !first_breaking {
        return;
      }
      self.changes.pop();
    }
    self.changes.push(Change {
      path: self.path.clone(),
      rule,
    });
  }

  fn mark(&mut self, key: &'a str, rule: Rule) {
    self.at(Key(key), |walk| walk.emit(rule));
  }

  fn named<T: 'a>(
    &mut self,
    key: &'static str,
    old: impl IntoIterator<Item = (&'a str, &'a T)>,
    new: impl IntoIterator<Item = (&'a str, &'a T)>,
    added: impl Fn(&T) -> Rule,
    compare: fn(&mut Self, &'a T, &'a T),
  ) {
    let mut pairs = BTreeMap::new();
    for (name, item) in old {
      pairs.insert(name, (Some(item), None));
    }
    for (name, item) in new {
      pairs.entry(name).or_default().1 = Some(item);
    }
    self.at(Key(key), |walk| {
      for (name, pair) in pairs {
        walk.at(Key(name), |walk| match pair {
          (Some(before), Some(after)) => compare(walk, before, after),
          (None, Some(after)) => walk.emit(added(after)),
          (Some(_), None) => walk.emit(Rule::Removed),
          (None, None) => unreachable!(),
        });
      }
    });
  }

  fn manifest(&mut self, old: &'a Manifest, new: &'a Manifest) {
    let Manifest {
      name: _,
      docs: _,
      services,
      channels,
      datagrams,
      types,
    } = old;
    self.named(
      "services",
      services.iter().map(|s| (s.name.as_str(), s)),
      new.services.iter().map(|s| (s.name.as_str(), s)),
      |_| Rule::EntryAdded,
      Self::service,
    );
    self.named(
      "channels",
      channels.iter().map(|c| (c.namespace.as_str(), c)),
      new.channels.iter().map(|c| (c.namespace.as_str(), c)),
      |_| Rule::EntryAdded,
      Self::channel,
    );
    self.named(
      "datagrams",
      datagrams.iter().map(|d| (d.topic.as_str(), d)),
      new.datagrams.iter().map(|d| (d.topic.as_str(), d)),
      |_| Rule::EntryAdded,
      Self::datagram,
    );
    self.named(
      "types",
      types.iter().map(|(k, v)| (k.as_str(), v)),
      new.types.iter().map(|(k, v)| (k.as_str(), v)),
      |_| Rule::TypeAdded,
      Self::definition,
    );
  }

  fn service(&mut self, old: &'a Service, new: &'a Service) {
    let Service {
      name: _,
      docs: _,
      server_methods,
      client_methods,
    } = old;
    for (key, before, after) in [
      ("server_methods", server_methods, &new.server_methods),
      ("client_methods", client_methods, &new.client_methods),
    ] {
      self.named(
        key,
        before.iter().map(|m| (m.name.as_str(), m)),
        after.iter().map(|m| (m.name.as_str(), m)),
        |_| Rule::EntryAdded,
        Self::method,
      );
    }
  }

  fn method(&mut self, old: &'a Method, new: &'a Method) {
    let Method {
      name: _,
      docs: _,
      params,
      call,
    } = old;
    match (call, &new.call) {
      (Some(before), Some(after)) => self.call(before, after),
      (None, None) => (),
      (None, Some(_)) | (Some(_), None) => self.mark("kind", Rule::TypeShapeOrKindChanged),
    }
    self.at(Key("params"), |walk| {
      for index in 0..params.len().max(new.params.len()) {
        walk.at(Index(index), |walk| match (params.get(index), new.params.get(index)) {
          (Some(Param { name, ty, docs: _ }), Some(after)) => {
            if name != &after.name {
              walk.mark("name", Rule::Removed);
            }
            walk.at(Key("type"), |walk| walk.ty(ty, &after.ty));
          }
          (None, Some(_)) => walk.emit(Rule::ParameterAdded),
          (Some(_), None) => walk.emit(Rule::Removed),
          (None, None) => unreachable!(),
        });
      }
    });
  }

  fn call(&mut self, old: &'a Call, new: &'a Call) {
    let Call {
      streams,
      error,
      idempotent,
    } = old;
    if old.shape() != new.shape() {
      self.mark("shape", Rule::TypeShapeOrKindChanged);
    }
    let inputs = |walk: &mut Self, key, before: &'a Type, after: Option<&'a Type>| {
      if let Some(after) = after {
        walk.at(Key(key), |walk| walk.ty(before, after));
      }
    };
    match streams {
      Streams::Unary { returns } => inputs(self, "returns", returns, new.returns()),
      Streams::ServerStream { yields } => inputs(self, "yields", yields, new.yields()),
      Streams::ClientStream { accepts, returns } => {
        inputs(self, "accepts", accepts, new.accepts());
        inputs(self, "returns", returns, new.returns());
      }
      Streams::Bidi { accepts, yields } => {
        inputs(self, "accepts", accepts, new.accepts());
        inputs(self, "yields", yields, new.yields());
      }
    }
    self.optional_type("error", error, &new.error, Rule::DataSectionAdded, Rule::Removed);
    if *idempotent != new.idempotent {
      self.mark(
        "idempotent",
        if *idempotent {
          Rule::IdempotentDisabled
        } else {
          Rule::IdempotentEnabled
        },
      );
    }
  }

  fn optional_type(&mut self, key: &'static str, old: &'a Option<Type>, new: &'a Option<Type>, added: Rule, removed: Rule) {
    self.at(Key(key), |walk| match (old, new) {
      (Some(before), Some(after)) => walk.ty(before, after),
      (None, Some(_)) => walk.emit(added),
      (Some(_), None) => walk.emit(removed),
      (None, None) => (),
    });
  }

  fn channel(&mut self, old: &'a Channel, new: &'a Channel) {
    let Channel {
      namespace: _,
      docs: _,
      publication,
      presence_info,
      snapshot,
      subscribe,
      history,
    } = old;
    self.at(Key("publication"), |walk| walk.ty(publication, &new.publication));
    self.optional_type(
      "presence_info",
      presence_info,
      &new.presence_info,
      Rule::DataSectionAdded,
      Rule::Removed,
    );
    self.optional_type("snapshot", snapshot, &new.snapshot, Rule::DataSectionAdded, Rule::Removed);
    self.optional_type("subscribe", subscribe, &new.subscribe, Rule::DataSectionAdded, Rule::Removed);
    if *history != new.history {
      self.mark("history", if *history { Rule::Unlisted } else { Rule::HistoryEnabled });
    }
  }

  fn datagram(&mut self, old: &'a Datagram, new: &'a Datagram) {
    let Datagram {
      topic: _,
      docs: _,
      direction,
      mode,
      payload,
    } = old;
    if *direction != new.direction {
      self.mark("direction", Rule::DatagramModeOrDirectionChanged);
    }
    if *mode != new.mode {
      self.mark("mode", Rule::DatagramModeOrDirectionChanged);
    }
    self.at(Key("payload"), |walk| walk.ty(payload, &new.payload));
  }

  fn definition(&mut self, old: &'a Definition, new: &'a Definition) {
    match (old, new) {
      (Definition::Struct(a), Definition::Struct(b)) => self.at(Key("struct"), |walk| walk.structure(a, b)),
      (Definition::Enum(a), Definition::Enum(b)) => self.at(Key("enum"), |walk| walk.enumeration(a, b)),
      (Definition::Alias(a), Definition::Alias(b)) => self.at(Key("alias"), |walk| walk.ty(a, b)),
      (
        Definition::Struct(_) | Definition::Enum(_) | Definition::Alias(_),
        Definition::Struct(_) | Definition::Enum(_) | Definition::Alias(_),
      ) => self.emit(Rule::TypeShapeOrKindChanged),
    }
  }

  fn ty(&mut self, old: &'a Type, new: &'a Type) {
    match (old, new) {
      (Type::Primitive(a), Type::Primitive(b)) => {
        if a != b {
          self.emit(Rule::TypeShapeOrKindChanged);
        }
      }
      (Type::Ref(a), Type::Ref(b)) => {
        if a != b {
          self.mark("ref", Rule::TypeShapeOrKindChanged);
        }
      }
      (Type::Option(a), Type::Option(b)) => self.at(Key("option"), |walk| walk.ty(a, b)),
      (Type::List(a), Type::List(b)) => self.at(Key("list"), |walk| walk.ty(a, b)),
      (Type::Map(a), Type::Map(b)) => self.at(Key("map"), |walk| walk.ty(a, b)),
      (Type::Struct(a), Type::Struct(b)) => self.at(Key("struct"), |walk| walk.structure(a, b)),
      (Type::Tuple(a), Type::Tuple(b)) => self.at(Key("tuple"), |walk| {
        if a.len() != b.len() {
          walk.emit(Rule::TypeShapeOrKindChanged);
        }
        for (index, (before, after)) in a.iter().zip(b).enumerate() {
          walk.at(Index(index), |walk| walk.ty(before, after));
        }
      }),
      (
        Type::Primitive(_) | Type::Ref(_) | Type::Option(_) | Type::List(_) | Type::Map(_) | Type::Struct(_) | Type::Tuple(_),
        Type::Primitive(_) | Type::Ref(_) | Type::Option(_) | Type::List(_) | Type::Map(_) | Type::Struct(_) | Type::Tuple(_),
      ) => self.emit(Rule::TypeShapeOrKindChanged),
    }
  }

  fn structure(&mut self, old: &'a Struct, new: &'a Struct) {
    let Struct { fields } = old;
    if reordered(fields, &new.fields, Field::name) {
      self.mark("fields", Rule::Unlisted);
    }
    self.named(
      "fields",
      fields.iter().map(|f| (f.name(), f)),
      new.fields.iter().map(|f| (f.name(), f)),
      |field| {
        if field.optional {
          Rule::OptionalFieldAdded
        } else {
          Rule::RequiredFieldAdded
        }
      },
      Self::field,
    );
  }

  fn field(&mut self, old: &'a Field, new: &'a Field) {
    let Field { name: _, ty, optional } = old;
    if *optional != new.optional {
      self.mark("optional", Rule::Unlisted);
    }
    self.at(Key("type"), |walk| walk.ty(ty, &new.ty));
  }

  fn enumeration(&mut self, old: &'a Enum, new: &'a Enum) {
    let Enum { variants, open } = old;
    if *open != new.open {
      self.mark("open", if *open { Rule::EnumClosed } else { Rule::EnumOpened });
    }
    if reordered(variants, &new.variants, Variant::name) {
      self.mark("variants", Rule::Unlisted);
    }
    self.named(
      "variants",
      variants.iter().map(|v| (v.name(), v)),
      new.variants.iter().map(|v| (v.name(), v)),
      |_| {
        if *open {
          Rule::OpenEnumVariantAdded
        } else {
          Rule::ClosedEnumVariantAdded
        }
      },
      Self::variant,
    );
  }

  fn variant(&mut self, old: &'a Variant, new: &'a Variant) {
    let Variant { name: _, ty } = old;
    self.optional_type(
      "type",
      ty,
      &new.ty,
      Rule::TypeShapeOrKindChanged,
      Rule::TypeShapeOrKindChanged,
    );
  }
}

fn reordered<T>(old: &[T], new: &[T], name: fn(&T) -> &str) -> bool {
  let positions: BTreeMap<_, _> = old.iter().enumerate().map(|(index, item)| (name(item), index)).collect();
  !new.iter().filter_map(|item| positions.get(name(item))).is_sorted()
}
