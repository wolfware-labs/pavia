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

  /// The stable identifier for the applicable §12.7 rule.
  #[must_use]
  pub const fn rule(&self) -> &'static str {
    self.rule.label
  }

  /// Whether this change alone breaks compatibility.
  #[must_use]
  pub const fn is_breaking(&self) -> bool {
    self.rule.breaking
  }

  /// The verdict written by the command-line tool.
  #[must_use]
  pub const fn verdict(&self) -> &'static str {
    if self.is_breaking() { "breaking" } else { "compatible" }
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rule {
  label: &'static str,
  breaking: bool,
}

const fn compatible(label: &'static str) -> Rule {
  Rule { label, breaking: false }
}

const fn breaking(label: &'static str) -> Rule {
  Rule { label, breaking: true }
}

const ENTRY: Rule = compatible("entry_added");
const TYPE: Rule = compatible("type_added");
const OPTIONAL: Rule = compatible("optional_field_added");
const OPEN_VARIANT: Rule = compatible("open_enum_variant_added");
const METADATA: Rule = compatible("docs_or_name_edited");
const OPENED: Rule = compatible("enum_opened");
const IDEMPOTENT: Rule = compatible("idempotent_enabled");
const HISTORY: Rule = compatible("history_enabled");
const REQUIRED: Rule = breaking("required_field_added");
const REMOVED: Rule = breaking("removed");
const CLOSED_VARIANT: Rule = breaking("closed_enum_variant_added");
const CHANGED: Rule = breaking("type_shape_or_kind_changed");
const PARAMETER: Rule = breaking("parameter_added");
const CLOSED: Rule = breaking("enum_closed");
const NO_LONGER_IDEMPOTENT: Rule = breaking("idempotent_disabled");
const DATAGRAM: Rule = breaking("datagram_mode_or_direction_changed");
const DATA: Rule = breaking("data_section_added");
const UNLISTED: Rule = breaking("unlisted");

/// The result of checking whether the new document is compatible with the old one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff<'a> {
  changes: Vec<Change<'a>>,
  old: [u8; 32],
  new: [u8; 32],
}

impl<'a> Diff<'a> {
  /// Changes in deterministic order, including compatible additions.
  #[must_use]
  pub fn changes(&self) -> &[Change<'a>] {
    &self.changes
  }

  /// Whether at least one change breaks compatibility.
  #[must_use]
  pub fn is_breaking(&self) -> bool {
    self.changes.iter().any(Change::is_breaking)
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
      if !walk.changes.is_empty() {
        return Err(DiffError);
      }
      if self.source != new.source {
        walk.emit(METADATA);
      }
    } else if walk.changes.is_empty() {
      walk.emit(UNLISTED);
    }
    Ok(Diff {
      changes: walk.changes,
      old: self.fingerprint,
      new: new.fingerprint,
    })
  }
}

#[derive(Default)]
struct Walk<'a> {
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
          (Some(_), None) => walk.emit(REMOVED),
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
      |_| ENTRY,
      Self::service,
    );
    self.named(
      "channels",
      channels.iter().map(|c| (c.namespace.as_str(), c)),
      new.channels.iter().map(|c| (c.namespace.as_str(), c)),
      |_| ENTRY,
      Self::channel,
    );
    self.named(
      "datagrams",
      datagrams.iter().map(|d| (d.topic.as_str(), d)),
      new.datagrams.iter().map(|d| (d.topic.as_str(), d)),
      |_| ENTRY,
      Self::datagram,
    );
    self.named(
      "types",
      types.iter().map(|(k, v)| (k.as_str(), v)),
      new.types.iter().map(|(k, v)| (k.as_str(), v)),
      |_| TYPE,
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
        |_| ENTRY,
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
      (None, Some(_)) | (Some(_), None) => self.mark("kind", CHANGED),
    }
    self.at(Key("params"), |walk| {
      for index in 0..params.len().max(new.params.len()) {
        walk.at(Index(index), |walk| match (params.get(index), new.params.get(index)) {
          (Some(Param { name, ty, docs: _ }), Some(after)) => {
            if name != &after.name {
              walk.at(Key("name"), |walk| {
                walk.mark(name, REMOVED);
                walk.mark(&after.name, PARAMETER);
              });
            }
            walk.at(Key("type"), |walk| walk.ty(ty, &after.ty));
          }
          (None, Some(_)) => walk.emit(PARAMETER),
          (Some(_), None) => walk.emit(REMOVED),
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
      self.mark("shape", CHANGED);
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
    self.optional_type("error", error, &new.error, DATA);
    if *idempotent != new.idempotent {
      self.mark("idempotent", if *idempotent { NO_LONGER_IDEMPOTENT } else { IDEMPOTENT });
    }
  }

  fn optional_type(&mut self, key: &'static str, old: &'a Option<Type>, new: &'a Option<Type>, added: Rule) {
    self.at(Key(key), |walk| match (old, new) {
      (Some(before), Some(after)) => walk.ty(before, after),
      (None, Some(_)) => walk.emit(added),
      (Some(_), None) => walk.emit(REMOVED),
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
    self.optional_type("presence_info", presence_info, &new.presence_info, DATA);
    self.optional_type("snapshot", snapshot, &new.snapshot, DATA);
    self.optional_type("subscribe", subscribe, &new.subscribe, DATA);
    if *history != new.history {
      self.mark("history", if *history { UNLISTED } else { HISTORY });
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
      self.mark("direction", DATAGRAM);
    }
    if *mode != new.mode {
      self.mark("mode", DATAGRAM);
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
      ) => self.emit(CHANGED),
    }
  }

  fn ty(&mut self, old: &'a Type, new: &'a Type) {
    match (old, new) {
      (Type::Primitive(a), Type::Primitive(b)) => {
        if a != b {
          self.emit(CHANGED);
        }
      }
      (Type::Ref(a), Type::Ref(b)) => {
        if a != b {
          self.mark("ref", CHANGED);
        }
      }
      (Type::Option(a), Type::Option(b)) => self.at(Key("option"), |walk| walk.ty(a, b)),
      (Type::List(a), Type::List(b)) => self.at(Key("list"), |walk| walk.ty(a, b)),
      (Type::Map(a), Type::Map(b)) => self.at(Key("map"), |walk| walk.ty(a, b)),
      (Type::Struct(a), Type::Struct(b)) => self.at(Key("struct"), |walk| walk.structure(a, b)),
      (Type::Tuple(a), Type::Tuple(b)) => self.at(Key("tuple"), |walk| {
        for index in 0..a.len().max(b.len()) {
          walk.at(Index(index), |walk| match (a.get(index), b.get(index)) {
            (Some(before), Some(after)) => walk.ty(before, after),
            (Some(_), None) => walk.emit(REMOVED),
            (None, Some(_)) => walk.emit(CHANGED),
            (None, None) => unreachable!(),
          });
        }
      }),
      (
        Type::Primitive(_) | Type::Ref(_) | Type::Option(_) | Type::List(_) | Type::Map(_) | Type::Struct(_) | Type::Tuple(_),
        Type::Primitive(_) | Type::Ref(_) | Type::Option(_) | Type::List(_) | Type::Map(_) | Type::Struct(_) | Type::Tuple(_),
      ) => self.emit(CHANGED),
    }
  }

  fn structure(&mut self, old: &'a Struct, new: &'a Struct) {
    let Struct { fields } = old;
    if reordered(fields, &new.fields, Field::name) {
      self.mark("fields", UNLISTED);
    }
    self.named(
      "fields",
      fields.iter().map(|f| (f.name(), f)),
      new.fields.iter().map(|f| (f.name(), f)),
      |field| if field.optional { OPTIONAL } else { REQUIRED },
      Self::field,
    );
  }

  fn field(&mut self, old: &'a Field, new: &'a Field) {
    let Field { name: _, ty, optional } = old;
    if *optional != new.optional {
      self.mark("optional", UNLISTED);
    }
    self.at(Key("type"), |walk| walk.ty(ty, &new.ty));
  }

  fn enumeration(&mut self, old: &'a Enum, new: &'a Enum) {
    let Enum { variants, open } = old;
    if *open != new.open {
      self.mark("open", if *open { CLOSED } else { OPENED });
    }
    if reordered(variants, &new.variants, Variant::name) {
      self.mark("variants", UNLISTED);
    }
    self.named(
      "variants",
      variants.iter().map(|v| (v.name(), v)),
      new.variants.iter().map(|v| (v.name(), v)),
      |_| if *open { OPEN_VARIANT } else { CLOSED_VARIANT },
      Self::variant,
    );
  }

  fn variant(&mut self, old: &'a Variant, new: &'a Variant) {
    let Variant { name: _, ty } = old;
    self.optional_type("type", ty, &new.ty, CHANGED);
  }
}

fn reordered<T>(old: &[T], new: &[T], name: fn(&T) -> &str) -> bool {
  let positions: BTreeMap<_, _> = old.iter().enumerate().map(|(index, item)| (name(item), index)).collect();
  !new.iter().filter_map(|item| positions.get(name(item))).is_sorted()
}
