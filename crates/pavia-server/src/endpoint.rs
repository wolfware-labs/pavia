//! Routes HTTP requests to the endpoint or its contract path and serves the published contract
//! (§12.6), including conditional requests (RFC 9110 §13.1.2). On the endpoint path, the server
//! checks early data, the HTTP method and Origin (§4.1) before the binding completes the handshake.

use std::fmt;

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode, Version};
use pavia_proto::contract::Fingerprint;

use crate::origin::AllowedOrigins;

const EARLY_DATA: HeaderName = HeaderName::from_static("early-data");
const CONTRACT_PATH: &str = "/.well-known/pavia/contract";

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Published {
  body: Bytes,
  etag: HeaderValue,
}

impl Published {
  pub(crate) fn new(body: String, fingerprint: Fingerprint) -> Self {
    let etag = HeaderValue::from_str(&format!("\"{fingerprint}\"")).expect("a quoted hex fingerprint is a valid header value");
    Self {
      body: Bytes::from(body),
      etag,
    }
  }
}

impl fmt::Debug for Published {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("Published")
      .field("etag", &self.etag)
      .field("bytes", &self.body.len())
      .finish()
  }
}

fn contract_base(path: &str) -> &str {
  path.strip_suffix('/').unwrap_or(path)
}

pub(crate) fn contract_path(path: &str) -> String {
  format!("{}{CONTRACT_PATH}", contract_base(path))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Route {
  /// The configured endpoint path itself.
  Endpoint,
  /// The manifest path (§12.6) joins the configured endpoint path and `/.well-known/pavia/contract` with one slash.
  /// It returns 404 while publication is disabled.
  Contract,
}

pub(crate) fn route(endpoint: &str, path: &str) -> Option<Route> {
  if path == endpoint {
    return Some(Route::Endpoint);
  }
  (path.strip_prefix(contract_base(endpoint)) == Some(CONTRACT_PATH)).then_some(Route::Contract)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Handshake {
  None,
  Upgrade,
  Connect,
}

pub(crate) fn handshake<B>(
  request: &Request<B>,
  origins: &AllowedOrigins,
  is_upgrade: impl FnOnce(&Request<B>) -> bool,
) -> Result<Handshake, Response<()>> {
  let headers = request.headers();
  if headers.contains_key(EARLY_DATA) {
    return Err(status(StatusCode::TOO_EARLY));
  }
  let kind = if matches!(request.version(), Version::HTTP_2 | Version::HTTP_3) {
    if request.method() != Method::CONNECT {
      return Err(status_with(StatusCode::METHOD_NOT_ALLOWED, header::ALLOW, "CONNECT"));
    }
    Handshake::Connect
  } else if is_upgrade(request) {
    Handshake::Upgrade
  } else {
    return Ok(Handshake::None);
  };
  if !origins.allows(headers.get_all(header::ORIGIN).iter().map(HeaderValue::as_bytes)) {
    return Err(if kind == Handshake::Upgrade {
      status_with(StatusCode::FORBIDDEN, header::CONNECTION, "close")
    } else {
      status(StatusCode::FORBIDDEN)
    });
  }
  Ok(kind)
}

pub(crate) fn contract_response<B>(published: Option<&Published>, request: &Request<B>) -> Response<Full<Bytes>> {
  let Some(published) = published else {
    return status(StatusCode::NOT_FOUND);
  };
  if !matches!(*request.method(), Method::GET | Method::HEAD) {
    return status_with(StatusCode::METHOD_NOT_ALLOWED, header::ALLOW, "GET, HEAD");
  }
  let mut response = if not_modified(request.headers(), &published.etag) {
    status(StatusCode::NOT_MODIFIED)
  } else {
    let mut response = status_with(StatusCode::OK, header::CONTENT_TYPE, "application/json");
    *response.body_mut() = Full::new(published.body.clone());
    response
  };
  response.headers_mut().insert(header::ETAG, published.etag.clone());
  response
}

/// Matches a lone wildcard or weakly compares tags across all If-None-Match lines (RFC 9110 §5.3, §13.1.2).
/// Empty list elements are ignored, but a malformed tag invalidates the field (§5.6.1.2, §8.8.3).
fn not_modified(headers: &HeaderMap, etag: &HeaderValue) -> bool {
  let mut lines = headers.get_all(header::IF_NONE_MATCH).iter().enumerate();
  let mut matched = false;
  while let Some((index, value)) = lines.next() {
    let line = skip_ows(value.as_bytes());
    if let Some(rest) = line.strip_prefix(b"*") {
      return index == 0 && lines.next().is_none() && skip_ows(rest).is_empty();
    }
    let Some(found) = entity_tags_match(line, etag.as_bytes()) else {
      return false;
    };
    matched |= found;
  }
  matched
}

fn skip_ows(mut bytes: &[u8]) -> &[u8] {
  while let [b' ' | b'\t', rest @ ..] = bytes {
    bytes = rest;
  }
  bytes
}

fn entity_tags_match(mut line: &[u8], etag: &[u8]) -> Option<bool> {
  let mut matched = false;
  while !line.is_empty() {
    if !line.starts_with(b",") {
      let tag = line.strip_prefix(b"W/").unwrap_or(line);
      let opaque = tag.strip_prefix(b"\"")?;
      let end = opaque
        .iter()
        .position(|byte| !matches!(byte, b'!' | b'#'..=b'~' | 0x80..=0xff))?;
      let rest = opaque[end..].strip_prefix(b"\"")?;
      matched |= &tag[..end + 2] == etag;
      line = skip_ows(rest);
      if line.is_empty() {
        break;
      }
    }
    line = skip_ows(line.strip_prefix(b",")?);
  }
  Some(matched)
}

pub(crate) fn status<B: Default>(code: StatusCode) -> Response<B> {
  let mut response = Response::new(B::default());
  *response.status_mut() = code;
  response
}

pub(crate) fn status_with<B: Default>(code: StatusCode, name: HeaderName, value: &'static str) -> Response<B> {
  let mut response = status(code);
  response.headers_mut().insert(name, HeaderValue::from_static(value));
  response
}

#[cfg(test)]
mod tests;
