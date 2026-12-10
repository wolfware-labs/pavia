//! The TypeScript back end (§12.4): one module for the `@pavia/client` runtime, holding the contract
//! fingerprint, a type per named type, a client class per service with server methods, a typed error
//! class per method with an error type, and, per service with client methods the server calls or
//! notifies, a handler interface and a function that registers an implementation of it.
//!
//! Class names are derived from manifest names (`chat` gives `ChatClient`, `chat/send` gives
//! `ChatSendError`). A [`Naming`] policy says what the code calls fields, params and methods: the
//! manifest's names as they are, or their camelCase form. Type, service and variant names stay as they
//! are under both, and so does every name on the wire (§12.3): the module's signatures carry the
//! manifest names, with each renamed field's code name as its `local`, and the proxies send the
//! manifest's method paths. A name the TypeScript code cannot carry, a keyword, a global the generated
//! code uses, or a member every object has, fails generation instead of being renamed, and so do two
//! names of one scope (the fields of a struct, the methods of one side of a service, the params of a
//! method) that the policy makes one.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt::Write as _;

use pavia_contract::fingerprint::jcs;
use pavia_contract::manifest::{Call, Manifest, Method, Param, Service, Shape};
use pavia_contract::schema::{Definition, Enum, Field, Primitive, Struct, Type};
use serde_json::Value;

use crate::GenerateError;
use crate::front::{Body, Form, Front, Names, body, camel, form, pascal, unsupported, walk};

/// `writeln!` into a `String`, which cannot fail.
macro_rules! emit {
  ($out:expr, $($format:tt)*) => {
    writeln!($out, $($format)*).expect("writing to a String")
  };
}

const TARGET: &str = "TypeScript";

/// The line length an import fits on before it takes one name per line, and a registered closure
/// before its call moves to a line of its own.
const WIDTH: usize = 120;

const KEYWORDS: &[&str] = &[
  "abstract",
  "any",
  "as",
  "asserts",
  "async",
  "await",
  "bigint",
  "boolean",
  "break",
  "case",
  "catch",
  "class",
  "const",
  "constructor",
  "continue",
  "debugger",
  "declare",
  "default",
  "delete",
  "do",
  "else",
  "enum",
  "export",
  "extends",
  "false",
  "finally",
  "for",
  "from",
  "function",
  "get",
  "if",
  "implements",
  "import",
  "in",
  "infer",
  "instanceof",
  "interface",
  "intrinsic",
  "is",
  "keyof",
  "let",
  "module",
  "namespace",
  "never",
  "new",
  "null",
  "number",
  "object",
  "of",
  "out",
  "override",
  "package",
  "private",
  "protected",
  "public",
  "readonly",
  "require",
  "return",
  "satisfies",
  "set",
  "static",
  "string",
  "super",
  "switch",
  "symbol",
  "this",
  "throw",
  "true",
  "try",
  "type",
  "typeof",
  "undefined",
  "unique",
  "unknown",
  "var",
  "void",
  "while",
  "with",
  "yield",
];

const GLOBALS: &[&str] = &[
  "Array",
  "AsyncIterable",
  "BigInt",
  "Boolean",
  "Date",
  "Error",
  "Function",
  "Map",
  "Number",
  "Object",
  "Promise",
  "Readonly",
  "Record",
  "String",
  "Symbol",
  "Uint8Array",
];

const RUNTIME: &[&str] = &[
  "BidiStreamSignature",
  "CallContext",
  "CallOptions",
  "CallSignature",
  "CborItem",
  "ClientStreamSignature",
  "Connection",
  "Handlers",
  "mapFailures",
  "NotifyContext",
  "NotifyOptions",
  "NotifySignature",
  "ServerStreamSignature",
  "StatusError",
  "Types",
];

const CONSTANTS: &[&str] = &[
  "BIDI_STREAMS",
  "CALLS",
  "CLIENT_BIDI_STREAMS",
  "CLIENT_CALLS",
  "CLIENT_NOTIFICATIONS",
  "CLIENT_REQUEST_STREAMS",
  "CLIENT_SERVER_STREAMS",
  "CONTRACT",
  "NOTIFICATIONS",
  "REQUEST_STREAMS",
  "SERVER_STREAMS",
  "TYPES",
];

/// Names a type, a method or a field cannot take: members every object has, `prototype`, and `then`,
/// which makes an object a thenable that `await` calls. A type named `__proto__` would set the
/// prototype of the types table instead of adding its entry.
const MEMBERS: &[&str] = &[
  "__defineGetter__",
  "__defineSetter__",
  "__lookupGetter__",
  "__lookupSetter__",
  "__proto__",
  "constructor",
  "hasOwnProperty",
  "isPrototypeOf",
  "propertyIsEnumerable",
  "prototype",
  "then",
  "toLocaleString",
  "toString",
  "valueOf",
];

/// The type of a struct without fields: an object without keys. TypeScript's `{}` would take any
/// value but null and undefined, `0` and `""` included.
const EMPTY: &str = "Record<string, never>";

const LOCALS: &[&str] = &["arguments", "error", "eval", "items", "options"];

/// The signature tables of the streaming calls: each table's name, the shape of the calls it holds,
/// and the runtime type each of its signatures satisfies.
const STREAM_TABLES: [(&str, Shape, &str); 3] = [
  ("SERVER_STREAMS", Shape::ServerStream, "ServerStreamSignature"),
  ("REQUEST_STREAMS", Shape::ClientStream, "ClientStreamSignature"),
  ("BIDI_STREAMS", Shape::Bidi, "BidiStreamSignature"),
];

/// The signature tables of the streaming client methods, as [`STREAM_TABLES`] holds the server's.
const CLIENT_STREAM_TABLES: [(&str, Shape, &str); 3] = [
  ("CLIENT_SERVER_STREAMS", Shape::ServerStream, "ServerStreamSignature"),
  ("CLIENT_REQUEST_STREAMS", Shape::ClientStream, "ClientStreamSignature"),
  ("CLIENT_BIDI_STREAMS", Shape::Bidi, "BidiStreamSignature"),
];

/// The two sides of a service (§8.8): the methods the client calls on the server, and the client
/// methods the server calls or notifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
  Server,
  Client,
}

impl Side {
  const fn name(self) -> &'static str {
    match self {
      Self::Server => "server",
      Self::Client => "client",
    }
  }

  fn methods(self, service: &Service) -> &[Method] {
    match self {
      Self::Server => service.server_methods(),
      Self::Client => service.client_methods(),
    }
  }

  /// Param names the methods of this side cannot take besides [`LOCALS`]: a handler of a client
  /// method takes its context after its params.
  const fn reserved_params(self) -> &'static [&'static str] {
    match self {
      Self::Server => &[],
      Self::Client => &["context"],
    }
  }
}

/// What the generated code calls struct fields, method params and methods (§12.3: generators may
/// expose idiomatic names, and map them back).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Naming {
  /// The manifest's names, byte for byte.
  #[default]
  Identity,
  /// The camelCase form of each name: `sent_at` gives `sentAt`, `_x` stays `_x`. The CLI's
  /// `--names camel`.
  Camel,
}

impl Naming {
  /// The name the generated code gives a field, a param or a method the manifest calls `name`.
  fn local(self, name: &str) -> String {
    match self {
      Self::Identity => name.to_owned(),
      Self::Camel => camel(name),
    }
  }
}

/// The TypeScript module for `manifest` under the [`Naming::Identity`] policy, for a file next to the
/// application's code.
///
/// # Errors
///
/// As [`generate_with`].
pub fn generate(manifest: &Manifest) -> Result<String, GenerateError> {
  generate_with(manifest, Naming::Identity)
}

/// The TypeScript module for `manifest`, naming fields, params and methods by `naming`.
///
/// # Errors
///
/// [`GenerateError::Invalid`] for a manifest [`Manifest::validate`] refuses,
/// [`GenerateError::Unsupported`] for a type or definition in a form this back end does not know,
/// [`GenerateError::OptionCycle`] for a named type that is an option of itself,
/// [`GenerateError::Reserved`] for a name TypeScript or the generated code reserves, and
/// [`GenerateError::Collision`] for two parts that would get one name.
pub fn generate_with(manifest: &Manifest, naming: Naming) -> Result<String, GenerateError> {
  let front = Front::new(manifest)?;
  check_option_cycles(manifest)?;
  let names = claim_names(&front)?;
  check_members(manifest, &names, naming)?;
  Writer::new(&front, naming).module()
}

fn reserved(what: impl Into<String>, name: &str) -> GenerateError {
  GenerateError::Reserved {
    what: what.into(),
    name: name.to_owned(),
    target: TARGET,
  }
}

/// [`reserved`] for `local`, the name a policy gave the manifest name `name`, which `what` then
/// names too when the two differ.
fn reserved_local(what: &str, name: &str, local: &str) -> GenerateError {
  if name == local {
    reserved(what, local)
  } else {
    reserved(format!("{what} (`{name}` in the manifest)"), local)
  }
}

fn claim_names(front: &Front<'_>) -> Result<Names, GenerateError> {
  let mut names = Names::default();
  for name in RUNTIME.iter().chain(CONSTANTS).chain(GLOBALS) {
    names.claim(name, "the generated code")?;
  }
  for name in front.manifest.type_table().keys() {
    if KEYWORDS.contains(&name.as_str()) || MEMBERS.contains(&name.as_str()) || names.contains(name) {
      return Err(reserved("type", name));
    }
    names.claim(name, format!("type `{name}`"))?;
  }
  for name in front.manifest.type_table().keys().filter(|name| front.has_input_form(name)) {
    names.claim(&input_name(name), format!("the input form of type `{name}`"))?;
  }
  for service in front.manifest.services() {
    if has_client_class(service) {
      names.claim(&client_class(service), format!("the client of service `{}`", service.name()))?;
    }
    if has_registration(service) {
      names.claim(
        &handlers_interface(service),
        format!("the handlers of service `{}`", service.name()),
      )?;
      names.claim(
        &registration_function(service),
        format!("the registration of the handlers of service `{}`", service.name()),
      )?;
    }
    for method in service.server_methods().iter().filter(|method| has_error_class(method)) {
      names.claim(
        &error_class(service, method),
        format!("the error of `{}`", method_path(service, method)),
      )?;
    }
  }
  Ok(names)
}

/// Refuses a named type that is an option of itself: `A = option<A>`, or a longer loop of aliases
/// with an option on it, gives a TypeScript alias that refers to itself. Each alias leads to at most
/// one other through its options, so one walk along each chain finds every loop.
fn check_option_cycles(manifest: &Manifest) -> Result<(), GenerateError> {
  let table = manifest.type_table();
  let mut done = BTreeSet::new();
  for start in table.keys() {
    let mut path = BTreeSet::new();
    let mut current = Some(start.as_str());
    while let Some(name) = current.filter(|name| !done.contains(name)) {
      if !path.insert(name) {
        return Err(GenerateError::OptionCycle {
          name: name.to_owned(),
          target: TARGET,
        });
      }
      current = table.get(name).map(optional_alias_of).transpose()?.flatten();
    }
    done.extend(path);
  }
  Ok(())
}

/// The named type an alias stands for once its options are taken off: `option<B>` gives `B`.
fn optional_alias_of(definition: &Definition) -> Result<Option<&str>, GenerateError> {
  let Body::Alias(mut ty) = body(definition)? else {
    return Ok(None);
  };
  while let Form::Option(inner) = form(ty)? {
    ty = inner;
  }
  Ok(match form(ty)? {
    Form::Ref(name) => Some(name),
    _ => None,
  })
}

/// Checks the fields of one struct under `naming`: no field name every object has, and no two fields
/// with one name.
fn check_fields(fields: &Struct, what: &str, naming: Naming) -> Result<(), GenerateError> {
  let mut scope = Names::default();
  for field in fields.fields() {
    let local = naming.local(field.name());
    if MEMBERS.contains(&local.as_str()) {
      return Err(reserved_local(&format!("field of {what}"), field.name(), &local));
    }
    scope.claim(&local, format!("field `{}` of {what}", field.name()))?;
  }
  Ok(())
}

/// Checks the fields of every struct `ty` holds, named types' fields aside.
fn check_inline_fields(ty: &Type, what: &str, naming: Naming) -> Result<(), GenerateError> {
  walk(ty, &mut |form| match form {
    Form::Struct(fields) => check_fields(fields, what, naming),
    _ => Ok(()),
  })
}

fn check_members(manifest: &Manifest, names: &Names, naming: Naming) -> Result<(), GenerateError> {
  for (name, definition) in manifest.type_table() {
    let what = format!("type `{name}`");
    let body = body(definition)?;
    if let Body::Struct(fields) = body {
      check_fields(fields, &what, naming)?;
    }
    for ty in body.types() {
      check_inline_fields(ty, &what, naming)?;
    }
  }
  for service in manifest.services() {
    for side in [Side::Server, Side::Client] {
      let what = format!("{} method of service `{}`", side.name(), service.name());
      let mut scope = Names::default();
      for method in side.methods(service) {
        let local = naming.local(method.name());
        if MEMBERS.contains(&local.as_str()) {
          return Err(reserved_local(&what, method.name(), &local));
        }
        scope.claim(
          &local,
          format!("{} method `{}` of service `{}`", side.name(), method.name(), service.name()),
        )?;
        let place = format!("{what} `{}`", method.name());
        let call_types = method
          .as_call()
          .map(|call| [call.accepts(), call.yields(), call.returns(), call.error_type()]);
        for ty in method
          .params()
          .iter()
          .map(Param::ty)
          .chain(call_types.into_iter().flatten().flatten())
        {
          check_inline_fields(ty, &place, naming)?;
        }
        let mut params = Names::default();
        for param in method.params() {
          let local = naming.local(param.name());
          if KEYWORDS.contains(&local.as_str())
            || LOCALS.contains(&local.as_str())
            || side.reserved_params().contains(&local.as_str())
            || names.contains(&local)
          {
            return Err(reserved_local(&format!("param of {place}"), param.name(), &local));
          }
          params.claim(&local, format!("param `{}` of {place}", param.name()))?;
        }
      }
    }
  }
  Ok(())
}

/// Whether `method` gets an error class: a call of any shape with an error type.
fn has_error_class(method: &Method) -> bool {
  method.as_call().is_some_and(|call| call.error_type().is_some())
}

/// The method's path (§8.1): `chat/send`.
fn method_path(service: &Service, method: &Method) -> String {
  format!("{}/{}", service.name(), method.name())
}

/// Whether `service` gets a client class: it has server methods, so the class reads its connection.
fn has_client_class(service: &Service) -> bool {
  !service.server_methods().is_empty()
}

/// The client methods of `service` the generated code registers: every one, of any shape.
fn registered(service: &Service) -> impl Iterator<Item = &Method> {
  service.client_methods().iter()
}

/// Whether `service` gets a handler interface and its registration function: it has client
/// methods the generated code registers.
fn has_registration(service: &Service) -> bool {
  registered(service).next().is_some()
}

/// The client class of `service`: `chat` gives `ChatClient`.
fn client_class(service: &Service) -> String {
  identifier(format!("{}Client", pascal(service.name())))
}

/// The handler interface of `service`: `chat` gives `ChatHandlers`.
fn handlers_interface(service: &Service) -> String {
  identifier(format!("{}Handlers", pascal(service.name())))
}

/// The function that registers an implementation of the handler interface of `service`: `chat`
/// gives `registerChatHandlers`.
fn registration_function(service: &Service) -> String {
  format!("register{}", handlers_interface(service))
}

/// The error class of a unary method with an error type: `chat/send` gives `ChatSendError`.
fn error_class(service: &Service, method: &Method) -> String {
  identifier(format!("{}{}Error", pascal(service.name()), pascal(method.name())))
}

/// `name` with an underscore before a leading digit, which [`pascal`] leaves when it drops the
/// underscores of a name such as `_2fa`.
fn identifier(name: String) -> String {
  if name.starts_with(|first: char| first.is_ascii_digit()) {
    format!("_{name}")
  } else {
    name
  }
}

/// The name of a handler method in its interface, from its `local` name: `new` quoted, since
/// `new(...)` there declares a construct signature.
fn handler_member(local: String) -> String {
  if local == "new" { quoted(&local) } else { local }
}

/// Adds `"local"` beside the `"name"` of each struct field in `value`, the manifest JSON of a type or
/// a definition, at every depth, whose name `naming` changes. The runtime codec reads a value's
/// fields by `local` and writes them by `name`. Every key in such JSON is a key of the manifest
/// format, never a name from the manifest, so the walk cannot mistake a user's name for a struct.
/// It recurses as deep as the type nests, which validation bounds (§12.2).
fn annotate(value: &mut Value, naming: Naming) {
  match value {
    Value::Array(items) => items.iter_mut().for_each(|item| annotate(item, naming)),
    Value::Object(object) => {
      if let Some(Value::Array(fields)) = object.get_mut("struct").and_then(|body| body.get_mut("fields")) {
        for field in fields.iter_mut().filter_map(Value::as_object_mut) {
          let Some(name) = field.get("name").and_then(Value::as_str) else {
            continue;
          };
          let local = naming.local(name);
          if local != name {
            field.insert("local".to_owned(), Value::from(local));
          }
        }
      }
      object.values_mut().for_each(|inner| annotate(inner, naming));
    }
    _ => {}
  }
}

/// The input form of the named type `name`: `Status` gives `StatusInput`.
fn input_name(name: &str) -> String {
  format!("{name}Input")
}

fn quoted(text: &str) -> String {
  jcs(&Value::from(text))
}

/// The lines of `text` for a block comment: split at every line terminator JavaScript knows, with
/// `*/` broken so the text cannot end the comment.
fn comment_lines(text: &str) -> Vec<String> {
  text
    .split("\r\n")
    .flat_map(|line| line.split(['\r', '\n', '\u{2028}', '\u{2029}']))
    .map(|line| line.replace("*/", "*\\/"))
    .collect()
}

/// Which signature tables a module holds; the types table comes with either.
#[derive(Debug, Clone, Copy)]
struct Tables {
  calls: bool,
  notifications: bool,
  server_streams: bool,
  request_streams: bool,
  bidi_streams: bool,
}

impl Tables {
  const fn any(self) -> bool {
    self.calls || self.notifications || self.server_streams || self.request_streams || self.bidi_streams
  }
}

/// The parts of a proxy method's call: its name, its parameter list, its signature's key and its arguments.
struct Invocation<'a> {
  name: &'a str,
  params: &'a str,
  key: &'a str,
  args: &'a str,
}

struct Writer<'f, 'm> {
  front: &'f Front<'m>,
  naming: Naming,
  out: String,
  /// Whether a type the module writes holds `any`, so the module imports `CborItem`.
  writes_any: Cell<bool>,
}

impl<'f, 'm> Writer<'f, 'm> {
  const fn new(front: &'f Front<'m>, naming: Naming) -> Self {
    Self {
      front,
      naming,
      out: String::new(),
      writes_any: Cell::new(false),
    }
  }

  /// The JSON text the module embeds for `value`, the manifest JSON of a type or a definition, with
  /// each renamed field's code name as its `local` ([`annotate`]).
  fn json(&self, mut value: Value) -> String {
    annotate(&mut value, self.naming);
    jcs(&value)
  }

  fn manifest(&self) -> &'m Manifest {
    self.front.manifest
  }

  /// The calls of `shape` among the methods of `side`, service by service.
  fn calls(&self, side: Side, shape: Shape) -> Vec<(&'m Service, &'m Method, &'m Call)> {
    self
      .manifest()
      .services()
      .iter()
      .flat_map(|service| side.methods(service).iter().map(move |method| (service, method)))
      .filter_map(|(service, method)| method.as_call().map(|call| (service, method, call)))
      .filter(|(_, _, call)| call.shape() == shape)
      .collect()
  }

  /// Whether either side of any service has a call of `shape`.
  fn has_calls(&self, shape: Shape) -> bool {
    [Side::Server, Side::Client]
      .into_iter()
      .any(|side| !self.calls(side, shape).is_empty())
  }

  fn notifications(&self, side: Side) -> Vec<(&'m Service, &'m Method)> {
    self
      .manifest()
      .services()
      .iter()
      .flat_map(|service| side.methods(service).iter().map(move |method| (service, method)))
      .filter(|(_, method)| method.as_call().is_none())
      .collect()
  }

  fn module(mut self) -> Result<String, GenerateError> {
    let flag = match self.naming {
      Naming::Identity => "",
      Naming::Camel => " --names camel",
    };
    emit!(self.out, "// Generated by `pavia codegen ts{flag}`. Do not edit.");
    let imports_at = self.out.len();
    self.out.push('\n');
    self.doc("", self.manifest().documentation());
    let rows: Vec<String> = self
      .front
      .fingerprint
      .chunks(16)
      .map(|row| row.iter().map(u8::to_string).collect::<Vec<_>>().join(", "))
      .collect();
    emit!(
      self.out,
      "export const CONTRACT: Uint8Array = Uint8Array.from([\n  {},\n]);",
      rows.join(",\n  ")
    );
    for (name, definition) in self.manifest().type_table() {
      self.out.push('\n');
      let definition = body(definition)?;
      self.definition(name, &definition, false)?;
      if self.front.has_input_form(name) {
        self.out.push('\n');
        self.definition(name, &definition, true)?;
      }
    }
    self.signatures();
    for service in self.manifest().services() {
      for method in service.server_methods().iter().filter(|method| has_error_class(method)) {
        let error = method
          .as_call()
          .and_then(Call::error_type)
          .expect("a method with an error class");
        self.out.push('\n');
        self.error_type_class(service, method, error)?;
      }
    }
    for service in self.manifest().services() {
      if has_client_class(service) {
        self.out.push('\n');
        self.client(service)?;
      }
      if has_registration(service) {
        self.out.push('\n');
        self.handlers(service)?;
      }
    }
    let imports = self.imports();
    self.out.insert_str(imports_at, &imports);
    Ok(self.out)
  }

  /// Which signature tables the module writes: [`signatures`](Self::signatures) writes them and
  /// [`imports`](Self::imports) imports their types.
  fn tables(&self) -> Tables {
    Tables {
      calls: !self.calls(Side::Server, Shape::Unary).is_empty() || !self.calls(Side::Client, Shape::Unary).is_empty(),
      notifications: !self.notifications(Side::Server).is_empty() || !self.notifications(Side::Client).is_empty(),
      server_streams: self.has_calls(Shape::ServerStream),
      request_streams: self.has_calls(Shape::ClientStream),
      bidi_streams: self.has_calls(Shape::Bidi),
    }
  }

  /// The module's import of the runtime names it uses, or nothing. It is built once the rest of
  /// the module is written, which tells whether a written type holds `any`.
  fn imports(&self) -> String {
    let services = self.manifest().services();
    let calls = services
      .iter()
      .flat_map(Service::server_methods)
      .any(|method| method.as_call().is_some());
    let errors = services.iter().flat_map(Service::server_methods).any(has_error_class);
    let mapped = [Shape::ServerStream, Shape::Bidi].into_iter().any(|shape| {
      self
        .calls(Side::Server, shape)
        .iter()
        .any(|(_, _, call)| call.error_type().is_some())
    });
    let tables = self.tables();
    let used = [
      ("type BidiStreamSignature", tables.bidi_streams),
      (
        "type CallContext",
        services
          .iter()
          .flat_map(Service::client_methods)
          .any(|method| method.as_call().is_some()),
      ),
      ("type CallOptions", calls),
      ("type CallSignature", tables.calls),
      ("type CborItem", self.writes_any.get()),
      ("type ClientStreamSignature", tables.request_streams),
      ("type Connection", services.iter().any(has_client_class)),
      ("Handlers", services.iter().any(has_registration)),
      ("mapFailures", mapped),
      ("type NotifyContext", !self.notifications(Side::Client).is_empty()),
      ("type NotifyOptions", !self.notifications(Side::Server).is_empty()),
      ("type NotifySignature", tables.notifications),
      ("type ServerStreamSignature", tables.server_streams),
      ("StatusError", errors),
      ("type Types", tables.any()),
    ];
    let names: Vec<&str> = used.iter().filter(|(_, used)| *used).map(|(name, _)| *name).collect();
    if names.is_empty() {
      return String::new();
    }
    let line = format!("import {{ {} }} from \"@pavia/client\";", names.join(", "));
    if line.len() <= WIDTH {
      format!("{line}\n")
    } else {
      format!("import {{\n  {},\n}} from \"@pavia/client\";\n", names.join(",\n  "))
    }
  }

  fn doc(&mut self, indent: &str, text: Option<&str>) {
    let Some(text) = text else { return };
    emit!(self.out, "{indent}/**");
    for line in comment_lines(text) {
      if line.is_empty() {
        emit!(self.out, "{indent} *");
      } else {
        emit!(self.out, "{indent} * {line}");
      }
    }
    emit!(self.out, "{indent} */");
  }

  fn definition(&mut self, name: &str, definition: &Body<'_>, input: bool) -> Result<(), GenerateError> {
    let declared = if input { input_name(name) } else { name.to_owned() };
    match definition {
      Body::Struct(fields) if fields.fields().is_empty() => {
        emit!(self.out, "export type {declared} = {EMPTY};");
      }
      Body::Struct(fields) => {
        emit!(self.out, "export interface {declared} {{");
        for field in fields.fields() {
          let field = self.field(field, input)?;
          emit!(self.out, "  {field};");
        }
        self.out.push_str("}\n");
      }
      Body::Enum(variants) => {
        let union = self.variants(variants, input)?;
        emit!(self.out, "export type {declared} = {union};");
      }
      Body::Alias(target) => {
        let ty = self.ty(target, input)?;
        emit!(self.out, "export type {declared} = {ty};");
      }
    }
    Ok(())
  }

  fn field(&self, field: &Field, input: bool) -> Result<String, GenerateError> {
    let mark = if field.is_optional() { "?" } else { "" };
    Ok(format!(
      "{}{mark}: {}",
      self.naming.local(field.name()),
      self.ty(field.ty(), input)?
    ))
  }

  fn variants(&self, variants: &Enum, input: bool) -> Result<String, GenerateError> {
    let mut members = Vec::new();
    for variant in variants.variants() {
      let kind = quoted(variant.name());
      members.push(match variant.ty() {
        None => format!("{{ kind: {kind} }}"),
        Some(ty) => format!("{{ kind: {kind}; value: {} }}", self.ty(ty, input)?),
      });
    }
    if variants.is_open() && !input {
      members.push("{ kind: \"Unknown\"; name: string }".to_owned());
    }
    Ok(if members.is_empty() {
      "never".to_owned()
    } else {
      members.join(" | ")
    })
  }

  /// The TypeScript type of the values of `ty`: as decoded, or, with `input`, as a sender writes them.
  /// Every type it is asked for is written, so it records in `writes_any` that the module holds
  /// `any`, which [`imports`](Self::imports) reads once the module is written.
  ///
  /// # Errors
  ///
  /// [`GenerateError::Unsupported`] for a form or a primitive this back end does not know.
  fn ty(&self, ty: &Type, input: bool) -> Result<String, GenerateError> {
    Ok(match form(ty)? {
      Form::Primitive(primitive) => {
        if primitive == Primitive::Any {
          self.writes_any.set(true);
        }
        primitive_ty(primitive)?.to_owned()
      }
      Form::Option(inner) => format!("{} | null", self.ty(inner, input)?),
      Form::List(inner) => {
        let item = self.ty(inner, input)?;
        if matches!(form(inner)?, Form::Option(_)) {
          format!("({item})[]")
        } else {
          format!("{item}[]")
        }
      }
      Form::Map(inner) => format!("Map<string, {}>", self.ty(inner, input)?),
      Form::Tuple(items) => {
        let mut written = Vec::new();
        for item in items {
          written.push(self.ty(item, input)?);
        }
        format!("[{}]", written.join(", "))
      }
      Form::Struct(fields) => self.inline_struct(fields, input)?,
      Form::Ref(name) if input && self.front.has_input_form(name) => input_name(name),
      Form::Ref(name) => name.to_owned(),
    })
  }

  fn inline_struct(&self, fields: &Struct, input: bool) -> Result<String, GenerateError> {
    if fields.fields().is_empty() {
      return Ok(EMPTY.to_owned());
    }
    let mut written = Vec::new();
    for field in fields.fields() {
      written.push(self.field(field, input)?);
    }
    Ok(format!("{{ {} }}", written.join("; ")))
  }

  /// Whether `ty` is `unit`, directly or through aliases, which a callee answers with as `void`.
  fn is_unit(&self, ty: &Type) -> bool {
    self.front.units.is_unit(ty)
  }

  /// The type of a value a callee answers with: `void` for `unit`, and the form `input` asks for.
  fn result(&self, ty: &Type, input: bool) -> Result<String, GenerateError> {
    if self.is_unit(ty) {
      Ok("void".to_owned())
    } else {
      self.ty(ty, input)
    }
  }

  fn signatures(&mut self) {
    if !self.tables().any() {
      return;
    }
    let entries: Vec<String> = self
      .manifest()
      .type_table()
      .iter()
      .map(|(name, definition)| format!("  {}: {},\n", quoted(name), self.json(definition.to_json())))
      .collect();
    if entries.is_empty() {
      self.out.push_str("\nconst TYPES: Types = {};\n");
    } else {
      emit!(self.out, "\nconst TYPES: Types = {{\n{}}};", entries.concat());
    }
    self.call_table("CALLS", Side::Server);
    self.notify_table("NOTIFICATIONS", Side::Server);
    self.call_table("CLIENT_CALLS", Side::Client);
    self.notify_table("CLIENT_NOTIFICATIONS", Side::Client);
    for (name, shape, signature) in STREAM_TABLES {
      self.stream_table(name, Side::Server, shape, signature);
    }
    for (name, shape, signature) in CLIENT_STREAM_TABLES {
      self.stream_table(name, Side::Client, shape, signature);
    }
  }

  /// The table `name` of the signatures of the calls of `side` with the streaming `shape`, each a
  /// `signature`, unless it has none. Beside the parameters, a signature holds the types its shape
  /// streams or returns.
  fn stream_table(&mut self, name: &str, side: Side, shape: Shape, signature: &str) {
    let calls = self.calls(side, shape);
    if calls.is_empty() {
      return;
    }
    emit!(self.out, "\nconst {name} = {{");
    for (service, method, call) in calls {
      self.signature_start(service, method);
      for (field, ty) in [
        ("accepts", call.accepts()),
        ("returns", call.returns()),
        ("yields", call.yields()),
      ] {
        if let Some(ty) = ty {
          emit!(self.out, "    {field}: {},", self.json(ty.to_json()));
        }
      }
      self.signature_end(call);
    }
    emit!(self.out, "}} satisfies Record<string, {signature}>;");
  }

  /// The end of a call's signature: its error type and idempotent flag when it has them.
  fn signature_end(&mut self, call: &Call) {
    if let Some(error) = call.error_type() {
      emit!(self.out, "    error: {},", self.json(error.to_json()));
    }
    if call.is_idempotent() {
      self.out.push_str("    idempotent: true,\n");
    }
    self.out.push_str("    types: TYPES,\n  },\n");
  }

  /// The table `name` of the signatures of the unary calls of `side`, unless it has none.
  fn call_table(&mut self, name: &str, side: Side) {
    let unary = self.calls(side, Shape::Unary);
    if unary.is_empty() {
      return;
    }
    emit!(self.out, "\nconst {name} = {{");
    for (service, method, call) in unary {
      let returns = call.returns().expect("a unary call has a result type");
      self.signature_start(service, method);
      emit!(self.out, "    returns: {},", self.json(returns.to_json()));
      self.signature_end(call);
    }
    self.out.push_str("} satisfies Record<string, CallSignature>;\n");
  }

  /// The table `name` of the signatures of the notifications of `side`, unless it has none.
  fn notify_table(&mut self, name: &str, side: Side) {
    let notifications = self.notifications(side);
    if notifications.is_empty() {
      return;
    }
    emit!(self.out, "\nconst {name} = {{");
    for (service, method) in notifications {
      self.signature_start(service, method);
      self.out.push_str("    types: TYPES,\n  },\n");
    }
    self.out.push_str("} satisfies Record<string, NotifySignature>;\n");
  }

  fn signature_start(&mut self, service: &Service, method: &Method) {
    let key = quoted(&method_path(service, method));
    let params: Vec<Value> = method.params().iter().map(|param| param.ty().to_json()).collect();
    emit!(
      self.out,
      "  {key}: {{\n    method: {key},\n    params: {},",
      self.json(Value::Array(params))
    );
  }

  fn error_type_class(&mut self, service: &Service, method: &Method, error: &Type) -> Result<(), GenerateError> {
    let class = error_class(service, method);
    let detail = self.ty(error, false)?;
    let path = method_path(service, method);
    emit!(
      self.out,
      "/** {path} failed, with the detail of the server's ERROR typed as the method's error type. */\n\
       export class {class} extends StatusError {{\n  override readonly name = {};\n  declare readonly detail: {detail} \
       | undefined;\n\n  static from(error: StatusError): {class} {{\n    return new {class}(error.code, error.message, \
       {{\n      detail: error.detail,\n      nx: error.nx,\n      meta: error.meta,\n      cause: error.cause,\n    \
       }});\n  }}\n}}",
      quoted(&class)
    );
    Ok(())
  }

  fn params(&self, params: &[Param], input: bool) -> Result<Vec<String>, GenerateError> {
    params
      .iter()
      .map(|param| {
        Ok(format!(
          "{}: {}",
          self.naming.local(param.name()),
          self.ty(param.ty(), input)?
        ))
      })
      .collect()
  }

  fn client(&mut self, service: &Service) -> Result<(), GenerateError> {
    self.doc("", service.documentation());
    let class = client_class(service);
    emit!(
      self.out,
      "export class {class} {{\n  readonly #connection: Connection;\n\n  constructor(connection: Connection) \
       {{\n    this.#connection = connection;\n  }}"
    );
    for method in service.server_methods() {
      self.out.push('\n');
      self.doc("  ", method.documentation());
      self.proxy(service, method)?;
    }
    self.out.push_str("}\n");
    Ok(())
  }

  fn proxy(&mut self, service: &Service, method: &Method) -> Result<(), GenerateError> {
    let path = method_path(service, method);
    let key = quoted(&path);
    let mut params = self.params(method.params(), true)?;
    let locals: Vec<String> = method.params().iter().map(|param| self.naming.local(param.name())).collect();
    let args = locals.join(", ");
    let name = self.naming.local(method.name());
    let Some(call) = method.as_call() else {
      params.push("options?: NotifyOptions".to_owned());
      emit!(
        self.out,
        "  {name}({}): void {{\n    this.#connection.notify(NOTIFICATIONS[{key}], [{args}], options);\n  }}",
        params.join(", ")
      );
      return Ok(());
    };
    if let Some(accepts) = call.accepts() {
      params.push(format!("items: AsyncIterable<{}>", self.ty(accepts, true)?));
    }
    params.push("options?: CallOptions".to_owned());
    let params = params.join(", ");
    let invocation = Invocation {
      name: &name,
      params: &params,
      key: &key,
      args: &args,
    };
    match call.shape() {
      Shape::Unary => self.unary_proxy(service, method, call, &invocation)?,
      Shape::ClientStream => self.client_stream_proxy(service, method, call, &invocation)?,
      Shape::ServerStream => self.server_stream_proxy(service, method, call, &invocation)?,
      Shape::Bidi => self.bidi_proxy(service, method, call, &invocation)?,
    }
    Ok(())
  }

  /// A server-stream proxy: the connection's lazy stream of the items the callee sends.
  fn server_stream_proxy(
    &mut self,
    service: &Service,
    method: &Method,
    call: &Call,
    invocation: &Invocation<'_>,
  ) -> Result<(), GenerateError> {
    let Invocation { key, args, .. } = invocation;
    let yields = self.ty(call.yields().expect("a server-stream call yields"), false)?;
    let stream = format!("this.#connection.serverStream<{yields}>(SERVER_STREAMS[{key}], [{args}], options)");
    self.iterable_proxy(service, method, call, invocation, &yields, &stream);
    Ok(())
  }

  /// A bidirectional-stream proxy: the connection's lazy stream of the items the callee sends, fed
  /// the caller's `items`.
  fn bidi_proxy(
    &mut self,
    service: &Service,
    method: &Method,
    call: &Call,
    invocation: &Invocation<'_>,
  ) -> Result<(), GenerateError> {
    let Invocation { key, args, .. } = invocation;
    let yields = self.ty(call.yields().expect("a bidi call yields"), false)?;
    let stream = format!("this.#connection.bidiStream<{yields}>(BIDI_STREAMS[{key}], [{args}], items, options)");
    self.iterable_proxy(service, method, call, invocation, &yields, &stream);
    Ok(())
  }

  /// A proxy that returns the `stream` of `yields` items: as it is, or, for a method with an error
  /// type, through `mapFailures`, which rethrows each failure as the method's error class and
  /// passes `return()` and `throw()` straight to the call. The wrapped form never fits on one line
  /// within [`WIDTH`], so it is always broken.
  fn iterable_proxy(
    &mut self,
    service: &Service,
    method: &Method,
    call: &Call,
    invocation: &Invocation<'_>,
    yields: &str,
    stream: &str,
  ) {
    let Invocation { name, params, .. } = invocation;
    if call.error_type().is_none() {
      emit!(
        self.out,
        "  {name}({params}): AsyncIterable<{yields}> {{\n    return {stream};\n  }}"
      );
      return;
    }
    let class = error_class(service, method);
    emit!(
      self.out,
      "  {name}({params}): AsyncIterable<{yields}> {{\n    return mapFailures(\n      {stream},\n      (error) => \
       {class}.from(error),\n    );\n  }}"
    );
  }

  fn unary_proxy(
    &mut self,
    service: &Service,
    method: &Method,
    call: &Call,
    invocation: &Invocation<'_>,
  ) -> Result<(), GenerateError> {
    let Invocation { key, args, .. } = invocation;
    let returns = call.returns().expect("a unary call has a result type");
    self.promise_proxy(service, method, call, invocation, returns, |generic| {
      format!("this.#connection.call{generic}(CALLS[{key}], [{args}], options)")
    })
  }

  /// A client-stream proxy: the connection's call that sends the caller's `items` and settles with
  /// the result.
  fn client_stream_proxy(
    &mut self,
    service: &Service,
    method: &Method,
    call: &Call,
    invocation: &Invocation<'_>,
  ) -> Result<(), GenerateError> {
    let Invocation { key, args, .. } = invocation;
    let returns = call.returns().expect("a client-stream call has a result type");
    self.promise_proxy(service, method, call, invocation, returns, |generic| {
      format!("this.#connection.clientStream{generic}(REQUEST_STREAMS[{key}], [{args}], items, options)")
    })
  }

  /// A proxy that returns a promise of the result of the connection call `start` writes, given the
  /// call's generic argument: none for a call that returns `unit`. A method with an error type
  /// rethrows a failure as the method's error class.
  fn promise_proxy(
    &mut self,
    service: &Service,
    method: &Method,
    call: &Call,
    invocation: &Invocation<'_>,
    returns: &Type,
    start: impl Fn(&str) -> String,
  ) -> Result<(), GenerateError> {
    let Invocation { name, params, .. } = invocation;
    let result = self.result(returns, false)?;
    let invoke = if self.is_unit(returns) {
      format!("await {};", start(""))
    } else if call.error_type().is_some() {
      format!("return await {};", start(&format!("<{result}>")))
    } else {
      format!("return {};", start(&format!("<{result}>")))
    };
    emit!(self.out, "  async {name}({params}): Promise<{result}> {{");
    if call.error_type().is_some() {
      let class = error_class(service, method);
      emit!(
        self.out,
        "    try {{\n      {invoke}\n    }} catch (error) {{\n      if (error instanceof StatusError) throw \
         {class}.from(error);\n      throw error;\n    }}"
      );
    } else {
      emit!(self.out, "    {invoke}");
    }
    self.out.push_str("  }\n");
    Ok(())
  }

  /// The handler interface of `service` and the function that registers an implementation of it,
  /// one closure per method that casts each argument to the type its param has in the interface.
  fn handlers(&mut self, service: &Service) -> Result<(), GenerateError> {
    let interface = handlers_interface(service);
    emit!(
      self.out,
      "/** The client methods of service `{}`: what the server may call on this client. */\nexport interface \
       {interface} {{",
      service.name()
    );
    let mut closures = Vec::new();
    for method in registered(service) {
      self.doc("  ", method.documentation());
      let mut params = Vec::new();
      let mut args = Vec::new();
      for (index, param) in method.params().iter().enumerate() {
        let ty = self.ty(param.ty(), false)?;
        params.push(format!("{}: {ty}", self.naming.local(param.name())));
        args.push(format!("args[{index}] as {ty}"));
      }
      let streams = method.as_call().filter(|call| call.shape() != Shape::Unary);
      if let Some(call) = streams.filter(|call| call.accepts().is_some()) {
        let accepts = self.ty(call.accepts().expect("a request stream accepts items"), false)?;
        params.push(format!("items: AsyncIterable<{accepts}>"));
        args.push(format!("items as AsyncIterable<{accepts}>"));
      }
      args.push("context".to_owned());
      let (context, returns, register, table) = match method.as_call() {
        None => (
          "NotifyContext",
          "void | Promise<void>".to_owned(),
          "notify",
          "CLIENT_NOTIFICATIONS",
        ),
        Some(call) => {
          let (returns, register, table) = match call.shape() {
            Shape::Unary => {
              let returns = self.result(call.returns().expect("a unary call has a result type"), true)?;
              (format!("{returns} | Promise<{returns}>"), "call", "CLIENT_CALLS")
            }
            Shape::ClientStream => {
              let returns = self.result(call.returns().expect("a client stream has a result type"), true)?;
              (
                format!("{returns} | Promise<{returns}>"),
                "clientStream",
                "CLIENT_REQUEST_STREAMS",
              )
            }
            shape => {
              let yields = self.ty(call.yields().expect("a server stream yields items"), true)?;
              let (register, table) = if shape == Shape::ServerStream {
                ("serverStream", "CLIENT_SERVER_STREAMS")
              } else {
                ("bidiStream", "CLIENT_BIDI_STREAMS")
              };
              (format!("AsyncIterable<{yields}> | Iterable<{yields}>"), register, table)
            }
          };
          ("CallContext", returns, register, table)
        }
      };
      params.push(format!("context: {context}"));
      let local = self.naming.local(method.name());
      let first = if method.params().is_empty() { "_args" } else { "args" };
      closures.push((
        format!(
          "    .{register}({table}[{}], ({first}, {}context) =>",
          quoted(&method_path(service, method)),
          if streams.is_some_and(|call| call.accepts().is_some()) {
            "items, "
          } else {
            ""
          }
        ),
        format!("impl.{local}({})", args.join(", ")),
      ));
      emit!(self.out, "  {}({}): {returns};", handler_member(local), params.join(", "));
    }
    let function = registration_function(service);
    emit!(
      self.out,
      "}}\n\n/** Registers the client methods of service `{}` with `impl`, in `handlers` or a new registry. */\n\
       export function {function}(impl: {interface}, handlers: Handlers = new Handlers()): Handlers {{\n  return \
       handlers",
      service.name()
    );
    let last = closures.len() - 1;
    for (index, (head, body)) in closures.into_iter().enumerate() {
      let end = if index == last { ";" } else { "" };
      let line = format!("{head} {body}){end}");
      if line.len() <= WIDTH {
        emit!(self.out, "{line}");
      } else {
        emit!(self.out, "{head}\n      {body},\n    ){end}");
      }
    }
    self.out.push_str("}\n");
    Ok(())
  }
}

const PRIMITIVES: [(Primitive, &str); 17] = [
  (Primitive::Unit, "null"),
  (Primitive::Bool, "boolean"),
  (Primitive::I8, "number"),
  (Primitive::I16, "number"),
  (Primitive::I32, "number"),
  (Primitive::I64, "bigint"),
  (Primitive::U8, "number"),
  (Primitive::U16, "number"),
  (Primitive::U32, "number"),
  (Primitive::U64, "bigint"),
  (Primitive::F32, "number"),
  (Primitive::F64, "number"),
  (Primitive::String, "string"),
  (Primitive::Bytes, "Uint8Array"),
  (Primitive::Timestamp, "Date"),
  (Primitive::Uuid, "string"),
  (Primitive::Any, "CborItem"),
];

/// The TypeScript type of a primitive's values, as the runtime's codec decodes them. `any` is the
/// `CborItem` the codec gives when it decodes and takes when it encodes, in both forms.
fn primitive_ty(primitive: Primitive) -> Result<&'static str, GenerateError> {
  PRIMITIVES
    .iter()
    .find(|(known, _)| *known == primitive)
    .map(|(_, ty)| *ty)
    .ok_or_else(|| unsupported(&Type::from(primitive).to_json()))
}

#[cfg(test)]
mod tests;
