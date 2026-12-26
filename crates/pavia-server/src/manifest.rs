//! Exporting the contract manifest (§12.2) from the methods an application registers.
//!
//! The application writes its manifest: only its binary has the method registry and the Rust types
//! behind each signature, and the `pavia` CLI never links application code. Call [`check_committed`] in a
//! test to keep `manifest.json` current for `pavia codegen ts`, even when publication is off (the default).
//! With the same registry and name, [`Config::with_manifest`](crate::websocket::Config::with_manifest)
//! serves the same bytes at `{path}/.well-known/pavia/contract` (§12.6). The ETag is the quoted
//! fingerprint (§12.5), so changing only the name or documentation changes the bytes but keeps the tag.
//!
//! ```text
//!  MethodRegistry ─▶ signatures checked against shapes and handlers ─▶ types collected in a TypeTable
//!                 ─▶ Manifest, grouped by service ─▶ validated and rendered ─▶ manifest.json
//! ```
//!
//! ```
//! use pavia_proto::data::Value;
//! use pavia_server::manifest;
//! use pavia_server::methods::{Handler, MethodEntry, MethodRegistry};
//!
//! let mut methods = MethodRegistry::new();
//! let echo = Handler::new(1, |mut arguments| async move { arguments.remove(0) });
//! methods
//!   .register_server_method("chat/echo", MethodEntry::call(echo).param::<String>("text").returns::<String>())
//!   .unwrap();
//! methods
//!   .register_client_method("chat/notice", MethodEntry::notify(()).param::<String>("text"))
//!   .unwrap();
//! let text = manifest::render("example-app", &methods).unwrap();
//! assert!(text.contains("\"returns\": \"string\""));
//! assert!(text.contains("\"name\": \"notice\""));
//! ```

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use pavia_contract::manifest::{self as contract, Call, Manifest, ManifestError, Method, Param, Service};
use pavia_contract::schema::{Primitive, Type};
use pavia_contract::{TypeError, TypeTable};
use pavia_proto::contract::Fingerprint;
use pavia_proto::stream::{Shape, Side};
use thiserror::Error;

use crate::methods::{ContractType, Handler, Kind, MethodEntry, MethodName, MethodRegistry, Signature};

/// The manifest of the endpoint named `name` whose methods are `methods`, with no channels or datagram
/// topics: declaring those from Rust arrives with #171 and #138.
///
/// # Errors
///
/// [`ExportError::Signatures`] when a method's signature does not fit its kind, shape or handler, and
/// [`ExportError::Types`] when the Rust types of the signatures do not make a valid `types` table. The
/// manifest itself is checked when it is rendered.
pub fn manifest(name: &str, methods: &MethodRegistry<Handler>) -> Result<Manifest, ExportError> {
  let mut table = TypeTable::new();
  let mut problems = Vec::new();
  let mut services: BTreeMap<&str, Service> = BTreeMap::new();
  for (name, entry) in sorted(methods.server_methods()) {
    match resolve_server_method(name, entry, &mut table) {
      Ok(method) => add(&mut services, name, |service| service.server_method(method)),
      Err(errors) => problems.extend(errors),
    }
  }
  for (name, entry) in sorted(methods.client_methods()) {
    match method(Side::Client, name, entry, Vec::new(), &mut table) {
      Ok(method) => add(&mut services, name, |service| service.client_method(method)),
      Err(errors) => problems.extend(errors),
    }
  }
  if !problems.is_empty() {
    return Err(ExportError::Signatures(problems));
  }
  let types = table.finish().map_err(ExportError::Types)?;
  Ok(
    services
      .into_values()
      .fold(Manifest::new(name), Manifest::service)
      .types(types),
  )
}

/// The manifest of [`manifest`] as JSON text, the same bytes for the same methods.
///
/// # Errors
///
/// The errors of [`manifest`], and [`ExportError::Manifest`] for what the manifest's validation finds.
pub fn render(name: &str, methods: &MethodRegistry<Handler>) -> Result<String, ExportError> {
  manifest(name, methods)?.render().map_err(ExportError::Manifest)
}

/// The contract fingerprint (§12.5) of the manifest of [`manifest`], for
/// [`Config::contract`](pavia_proto::session::Config::contract) and the WELCOME of every session.
///
/// Unlike [`Manifest::fingerprint`](pavia_contract::manifest::Manifest::fingerprint), it renders the
/// manifest first: a server fingerprints only a contract whose manifest it can write, size bound included.
///
/// # Errors
///
/// The errors of [`render`].
pub fn fingerprint(name: &str, methods: &MethodRegistry<Handler>) -> Result<Fingerprint, ExportError> {
  let manifest = manifest(name, methods)?;
  manifest.render().map_err(ExportError::Manifest)?;
  manifest.fingerprint().map(Fingerprint::new).map_err(ExportError::Manifest)
}

/// Writes the manifest of [`render`] to `writer`.
///
/// # Errors
///
/// The errors of [`render`], and [`ExportError::Io`] when writing fails. Nothing is written unless the
/// manifest is valid.
pub fn write(name: &str, methods: &MethodRegistry<Handler>, writer: &mut impl io::Write) -> Result<(), ExportError> {
  let text = render(name, methods)?;
  writer.write_all(text.as_bytes())?;
  Ok(())
}

/// Writes the manifest of [`render`] to the file at `path`, replacing it.
///
/// # Errors
///
/// The errors of [`render`], and [`ExportError::Io`] when the file cannot be written. The file is left as
/// it was unless the manifest is valid.
pub fn export(name: &str, methods: &MethodRegistry<Handler>, path: impl AsRef<Path>) -> Result<(), ExportError> {
  let text = render(name, methods)?;
  fs::write(path, text)?;
  Ok(())
}

/// Checks that `path` contains the exact bytes of [`render`] (§12.2). Set `PAVIA_UPDATE_MANIFEST=1` to
/// write those bytes before checking. Any other value, including an empty or non-UTF-8 value,
/// only checks the file. A failed render leaves the file untouched.
///
/// For the same registry and name, the endpoint serves these bytes at
/// `{path}/.well-known/pavia/contract` when publication is enabled (§12.6). Its ETag is the quoted
/// fingerprint, which excludes the name and documentation (§12.5). The committed file supplies
/// `pavia codegen ts` whether or not the endpoint publishes it.
///
/// ```no_run
/// use pavia_server::manifest::check_committed;
/// use pavia_server::methods::MethodRegistry;
///
/// let methods = MethodRegistry::new();
/// check_committed("example", &methods, "manifest.json").unwrap();
/// ```
///
/// # Errors
///
/// [`CheckError::Stale`] if the file is missing or differs, [`CheckError::Read`] for other read
/// failures, and [`CheckError::Export`] if rendering or writing fails.
pub fn check_committed(name: &str, methods: &MethodRegistry<Handler>, path: impl AsRef<Path>) -> Result<(), CheckError> {
  let update = update_requested(env::var_os("PAVIA_UPDATE_MANIFEST").as_deref());
  check_or_update(name, methods, path.as_ref(), update)
}

/// Why [`check_committed`] failed. `Debug` uses the `Display` message so a test's `.unwrap()`
/// shows the file and how to update it when it is out of date.
#[derive(Error)]
#[non_exhaustive]
pub enum CheckError {
  /// Rendering or writing the manifest failed.
  #[error(transparent)]
  Export(#[from] ExportError),
  /// The committed manifest could not be read.
  #[error("cannot read {path}: {source}")]
  Read {
    /// The file to check.
    path: PathBuf,
    /// The underlying I/O error.
    source: io::Error,
  },
  /// The committed manifest is missing or differs from the rendered bytes.
  #[error("{path} is out of date: rerun this test with PAVIA_UPDATE_MANIFEST=1")]
  Stale {
    /// The file to update.
    path: PathBuf,
  },
}

impl fmt::Debug for CheckError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(self, f)
  }
}

/// Why a manifest could not be exported.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ExportError {
  /// Method signatures that do not fit their method.
  #[error("{}", lines(.0))]
  Signatures(Vec<SignatureError>),
  /// The Rust types of the signatures do not make a valid `types` table (§12.1).
  #[error("{}", lines(.0))]
  Types(Vec<TypeError>),
  /// The manifest breaks a rule of §12.2.
  #[error("{}", lines(.0))]
  Manifest(Vec<ManifestError>),
  /// Writing the manifest failed.
  #[error("cannot write the manifest: {0}")]
  Io(#[from] io::Error),
}

/// A method signature that does not fit its method.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{} method {method}: {problem}", side_name(*.side))]
pub struct SignatureError {
  side: Side,
  method: MethodName,
  problem: Problem,
}

impl SignatureError {
  /// The method.
  #[must_use]
  pub const fn method(&self) -> &MethodName {
    &self.method
  }

  /// What does not fit.
  #[must_use]
  pub const fn problem(&self) -> &Problem {
    &self.problem
  }
}

/// What in a method's signature does not fit the method.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum Problem {
  /// The signature of a server method declares a different number of parameters than its handler
  /// takes. A client method has no handler, so its signature alone sets the count.
  #[error("the signature declares {declared} params, the handler takes {handler}")]
  ParamCount {
    /// Parameters declared with `param`.
    declared: usize,
    /// Arguments the handler takes.
    handler: usize,
  },
  /// The handler of a server method does not serve the method's shape: a unary handler on a
  /// server-stream method, or a server-stream handler on a unary, client-stream or bidi one.
  #[error("the handler does not serve {shape} calls")]
  Shape {
    /// The method's shape, as the manifest names it.
    shape: &'static str,
  },
  /// A notify method's handler is not unary: a notification has no call to stream on, so its
  /// handler must be unary (§9.1).
  #[error("a notify method takes a unary handler")]
  NotifyBody,
  /// The shape streams items whose type the signature does not declare.
  #[error("a {shape} call needs `{key}`")]
  Missing {
    /// The shape, as the manifest names it.
    shape: &'static str,
    /// `"yields"` or `"accepts"`.
    key: &'static str,
  },
  /// The signature declares a type the method's kind or shape does not carry.
  #[error("a {what} has no `{key}`")]
  Unused {
    /// `"notification"`, or the shape of the call: `"server_stream call"`.
    what: String,
    /// `"returns"`, `"yields"`, `"accepts"` or `"error"`.
    key: &'static str,
  },
}

/// The word for the side that exposes a method, as error messages name it.
const fn side_name(side: Side) -> &'static str {
  match side {
    Side::Server => "server",
    Side::Client => "client",
  }
}

fn update_requested(value: Option<&OsStr>) -> bool {
  value == Some(OsStr::new("1"))
}

fn check_or_update(name: &str, methods: &MethodRegistry<Handler>, path: &Path, update: bool) -> Result<(), CheckError> {
  let text = render(name, methods)?;
  if update {
    fs::write(path, &text).map_err(ExportError::Io)?;
  }
  let limit = text.len() as u64 + 1;
  let mut bytes = Vec::with_capacity(text.len() + 1);
  match fs::File::open(path).and_then(|file| file.take(limit).read_to_end(&mut bytes)) {
    Ok(_) if bytes == text.as_bytes() => Ok(()),
    Ok(_) => Err(CheckError::Stale { path: path.to_owned() }),
    Err(error) if error.kind() == io::ErrorKind::NotFound => Err(CheckError::Stale { path: path.to_owned() }),
    Err(source) => Err(CheckError::Read {
      path: path.to_owned(),
      source,
    }),
  }
}

fn sorted<'a, E>(methods: impl Iterator<Item = (&'a MethodName, &'a E)>) -> Vec<(&'a MethodName, &'a E)> {
  let mut methods: Vec<_> = methods.collect();
  methods.sort_by_key(|(name, _)| *name);
  methods
}

/// Puts the method `name` into its service with `add`, creating the service on its first method.
fn add<'a>(services: &mut BTreeMap<&'a str, Service>, name: &'a MethodName, add: impl FnOnce(Service) -> Service) {
  let service = services
    .remove(name.service())
    .unwrap_or_else(|| Service::new(name.service()));
  services.insert(name.service(), add(service));
}

/// [`Problem::ParamCount`] when the signature of a server method and its handler disagree.
fn param_count(entry: &MethodEntry<Handler>) -> Option<Problem> {
  let (declared, handler) = (entry.signature().params.len(), entry.handler.params());
  (declared != handler).then_some(Problem::ParamCount { declared, handler })
}

/// [`Problem::Shape`] when the handler of a server method does not serve the method's shape: a
/// method whose handler has another body. [`Problem::NotifyBody`] when a notify method's handler
/// is not unary.
fn handler_shape(entry: &MethodEntry<Handler>) -> Option<Problem> {
  match entry.kind {
    Kind::Call { shape, .. } if !entry.handler.serves(shape) => Some(Problem::Shape {
      shape: manifest_shape(shape).name(),
    }),
    Kind::Notify if !entry.handler.serves(Shape::Unary) => Some(Problem::NotifyBody),
    Kind::Call { .. } | Kind::Notify => None,
  }
}

/// Resolves a server signature against its handler, kind and shape for export and typed registration.
pub(crate) fn resolve_server_method(
  name: &MethodName,
  entry: &MethodEntry<Handler>,
  table: &mut TypeTable,
) -> Result<Method, Vec<SignatureError>> {
  let found = param_count(entry).into_iter().chain(handler_shape(entry)).collect();
  method(Side::Server, name, entry, found, table)
}

/// Builds the manifest entry for `name` or reports the problems already in `found` together with
/// any signature problems the method's kind and shape reveal.
fn method<H>(
  side: Side,
  name: &MethodName,
  entry: &MethodEntry<H>,
  mut found: Vec<Problem>,
  table: &mut TypeTable,
) -> Result<Method, Vec<SignatureError>> {
  let signature = entry.signature();
  let call = match entry.kind {
    Kind::Call { shape, idempotent } => call(shape, idempotent, signature, table, &mut found),
    Kind::Notify => {
      unused("notification", signature, &[], &mut found);
      None
    }
  };
  if !found.is_empty() {
    return Err(
      found
        .into_iter()
        .map(|problem| SignatureError {
          side,
          method: name.clone(),
          problem,
        })
        .collect(),
    );
  }
  let mut method = call.map_or_else(|| Method::notify(name.method()), |call| Method::call(name.method(), call));
  for (param, ty) in &signature.params {
    method = method.param(Param::new(param.as_str(), ty.add(table)));
  }
  if let Some(docs) = &signature.docs {
    method = method.docs(docs.as_str());
  }
  Ok(method)
}

/// The manifest's form of `shape` (§8.1, §12.2), whose [`name`](contract::Shape::name) the manifest
/// and the server's messages use.
pub(crate) const fn manifest_shape(shape: Shape) -> contract::Shape {
  match shape {
    Shape::Unary => contract::Shape::Unary,
    Shape::ServerStream => contract::Shape::ServerStream,
    Shape::ClientStream => contract::Shape::ClientStream,
    Shape::Bidirectional => contract::Shape::Bidi,
  }
}

fn call(
  shape: Shape,
  idempotent: bool,
  signature: &Signature,
  table: &mut TypeTable,
  found: &mut Vec<Problem>,
) -> Option<Call> {
  let carried: &[&str] = match shape {
    Shape::Unary => &["returns", "error"],
    Shape::ServerStream => &["yields", "error"],
    Shape::ClientStream => &["accepts", "returns", "error"],
    Shape::Bidirectional => &["accepts", "yields", "error"],
  };
  let name = manifest_shape(shape).name();
  unused(&format!("{name} call"), signature, carried, found);
  let mut needed = |key: &'static str, ty: Option<ContractType>| {
    if ty.is_none() {
      found.push(Problem::Missing { shape: name, key });
    }
    ty
  };
  let returns = signature.returns.map_or(Type::Primitive(Primitive::Unit), |ty| ty.add(table));
  let streams = match shape {
    Shape::Unary => Some(Call::unary(returns)),
    Shape::ServerStream => needed("yields", signature.yields).map(|yields| Call::server_stream(yields.add(table))),
    Shape::ClientStream => needed("accepts", signature.accepts).map(|accepts| Call::client_stream(accepts.add(table), returns)),
    Shape::Bidirectional => {
      let accepts = needed("accepts", signature.accepts);
      let yields = needed("yields", signature.yields);
      accepts
        .zip(yields)
        .map(|(accepts, yields)| Call::bidi(accepts.add(table), yields.add(table)))
    }
  }?;
  let call = match signature.error {
    Some(error) => streams.error(error.add(table)),
    None => streams,
  };
  Some(if idempotent { call.idempotent() } else { call })
}

/// Reports each type `signature` declares that is not one of the `carried` keys.
fn unused(what: &str, signature: &Signature, carried: &[&str], found: &mut Vec<Problem>) {
  let declared = [
    ("returns", signature.returns.is_some()),
    ("yields", signature.yields.is_some()),
    ("accepts", signature.accepts.is_some()),
    ("error", signature.error.is_some()),
  ];
  for (key, _) in declared.into_iter().filter(|(key, is)| *is && !carried.contains(key)) {
    found.push(Problem::Unused {
      what: what.to_owned(),
      key,
    });
  }
}

pub(crate) fn lines(errors: &[impl fmt::Display]) -> String {
  errors.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests;
