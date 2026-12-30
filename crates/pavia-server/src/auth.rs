//! Authentication (§7.5): the hook that turns HELLO `auth` and the upgrade request into a
//! principal before WELCOME.
//!
//! The application implements [`Authenticator`]. The [endpoint](crate::websocket::Endpoint::serving) calls it
//! once per session, after HELLO is validated, while the handshake timer keeps running (§7.1). A
//! refusal is answered with REJECT UNAUTHENTICATED or FORBIDDEN and the transport closes.
//!
//! Credentials are secrets (§14): the HELLO token prints as redacted, and [`RequestContext`]
//! prints header names but no values.

use std::fmt;
use std::future::{self, Future};
use std::net::SocketAddr;

use hyper::HeaderMap;
use hyper::header::{HeaderName, HeaderValue};
use hyper::http::Extensions;
use pavia_proto::frame::Auth;
pub use pavia_proto::session::AuthFailure;

use crate::methods::MethodName;

/// Decides who a client is.
pub trait Authenticator: Send + Sync {
  /// The credential schemes this authenticator accepts, such as `bearer`. A later AUTH_REFRESH
  /// with another scheme is malformed (§7.5).
  fn schemes(&self) -> &[String];

  /// The principal for HELLO `auth` (`None` when HELLO has none) and the upgrade request, or
  /// why the client is refused. The session releases the context when authentication
  /// ends, before it sends WELCOME or REJECT. Copy only the values you need later.
  fn authenticate(
    &self,
    auth: Option<&Auth>,
    context: &RequestContext,
  ) -> impl Future<Output = Result<Principal, AuthFailure>> + Send;
}

/// Accepts every client as an anonymous session and ignores credentials. For examples and tests
/// only: a server with it has no authentication at all.
#[derive(Debug, Clone, Copy, Default)]
pub struct Permissive;

impl Authenticator for Permissive {
  fn schemes(&self) -> &[String] {
    &[]
  }

  fn authenticate(&self, _: Option<&Auth>, _: &RequestContext) -> impl Future<Output = Result<Principal, AuthFailure>> + Send {
    future::ready(Ok(Principal::anonymous()))
  }
}

/// Decides whether a session may call a method: step 5 of the callee checks of §8.2, after the
/// arguments are known to decode. A refusal is answered UNAUTHENTICATED for an anonymous session
/// and PERMISSION_DENIED otherwise. A panic in `authorize` answers the call with INTERNAL.
/// Both outcomes set `nx` because the handler never runs. The authorizer runs on the call's
/// own task, so a slow decision holds up no other call. Per-method policies with metadata and the
/// decoded arguments come with #165.
pub trait Authorizer: Send + Sync {
  /// Whether `principal` may call `method`.
  fn authorize(&self, principal: &Principal, method: &MethodName) -> impl Future<Output = bool> + Send;
}

/// Lets every session call every method.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllowAll;

impl Authorizer for AllowAll {
  fn authorize(&self, _: &Principal, _: &MethodName) -> impl Future<Output = bool> + Send {
    future::ready(true)
  }
}

/// The authenticated identity of a session, fixed for its life (§7.5).
///
/// Two principals are equal when both their stable IDs and their user IDs are equal (§7.5,
/// §13.3). The user ID is also the default stable ID. A principal without a user ID makes an
/// anonymous session (§2).
///
/// ```
/// use pavia_server::auth::Principal;
///
/// assert_eq!(Principal::for_user("u-42"), Principal::for_user("u-42"));
/// assert_ne!(Principal::for_user("u-42"), Principal::anonymous());
/// assert_ne!(Principal::for_user("u-42").with_id("key-7"), Principal::for_user("u-9").with_id("key-7"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
  id: Option<String>,
  user: Option<String>,
}

impl Principal {
  /// A principal with no user ID, for an anonymous session.
  #[must_use]
  pub const fn anonymous() -> Self {
    Self { id: None, user: None }
  }

  /// The principal of user `user`, whose stable principal ID defaults to the user ID.
  ///
  /// An authenticator calls this constructor to set the session's user ID. Supply a unique,
  /// stable ID for each account. IDs compare byte for byte, including case. An empty ID or one
  /// longer than [`MAX_USER_ID_BYTES`](crate::sessions::MAX_USER_ID_BYTES) UTF-8 bytes causes
  /// the session to close with INTERNAL before WELCOME.
  #[must_use]
  pub fn for_user(user: impl Into<String>) -> Self {
    let user = user.into();
    Self {
      id: Some(user.clone()),
      user: Some(user),
    }
  }

  /// The same principal with `id` as its stable ID instead of the user ID.
  #[must_use]
  pub fn with_id(self, id: impl Into<String>) -> Self {
    Self {
      id: Some(id.into()),
      ..self
    }
  }

  /// The stable principal ID. Equality compares this ID and the user ID.
  #[must_use]
  pub fn id(&self) -> Option<&str> {
    self.id.as_deref()
  }

  /// The user ID set by [`Self::for_user`], or `None` for an anonymous principal (§13.3).
  /// After WELCOME, look up the user's sessions with [`Registry::user_sessions`](crate::sessions::Registry::user_sessions)
  /// on [`EndpointContext::sessions`](crate::methods::EndpointContext::sessions). Get the context from
  /// [`Endpoint::context`](crate::websocket::Endpoint::context) or
  /// [`HandlerContext::endpoint`](crate::methods::HandlerContext::endpoint).
  #[must_use]
  pub fn user(&self) -> Option<&str> {
    self.user.as_deref()
  }

  /// Whether the session is anonymous: the principal has no user ID (§2).
  #[must_use]
  pub const fn is_anonymous(&self) -> bool {
    self.user.is_none()
  }
}

/// Maximum size of the upgrade headers (§14). Each occurrence costs its name and value
/// lengths in bytes plus 32 bytes, including repeated and empty fields. The HTTP host
/// may impose a smaller limit before Pavia sees the request.
pub const MAX_REQUEST_HEADER_BYTES: usize = 64 * 1024;

pub(crate) fn headers_fit<'a>(mut fields: impl Iterator<Item = (&'a HeaderName, &'a HeaderValue)>) -> bool {
  fields
    .try_fold(MAX_REQUEST_HEADER_BYTES, |left, (name, value)| {
      left
        .checked_sub(32)?
        .checked_sub(name.as_str().len())?
        .checked_sub(value.as_bytes().len())
    })
    .is_some()
}

fn copy_headers(headers: &HeaderMap) -> HeaderMap {
  let mut copy = HeaderMap::with_capacity(headers.keys_len());
  for (name, value) in headers {
    let mut owned = HeaderValue::from_bytes(value.as_bytes()).expect("unchanged header bytes are valid");
    owned.set_sensitive(value.is_sensitive());
    copy.append(name.clone(), owned);
  }
  copy
}

/// The headers, typed extensions and peer address of the upgrade request.
/// The context lasts through authentication. An application that copies an individual
/// value owns that copy.
///
/// ```compile_fail,E0277
/// use pavia_server::auth::RequestContext;
///
/// fn needs_clone<T: Clone>() {}
/// needs_clone::<RequestContext>();
/// ```
pub struct RequestContext {
  headers: HeaderMap,
  extensions: Extensions,
  peer: Option<SocketAddr>,
}

impl RequestContext {
  pub(crate) fn new(headers: &HeaderMap, extensions: Extensions, peer: Option<SocketAddr>) -> Self {
    Self {
      headers: copy_headers(headers),
      extensions,
      peer,
    }
  }

  /// Borrows a value the HTTP host or middleware attached to the request.
  /// Middleware must bound what it inserts. The header limit does not cover extensions.
  /// A value that shares the request's bytes, such as a clone of a request `HeaderValue`,
  /// `Uri` or `HeaderMap`, keeps the host's whole HTTP read buffer alive until authentication
  /// ends. If you need data from the request, insert an owned value derived from it.
  /// Destructors must not panic. A panic can skip other extension destructors.
  #[must_use]
  pub fn extension<T: Send + Sync + 'static>(&self) -> Option<&T> {
    self.extensions.get()
  }

  /// The first value of header `name`, compared without case.
  #[must_use]
  pub fn header(&self, name: &str) -> Option<&[u8]> {
    self.headers.get(name).map(|value| value.as_bytes())
  }

  /// The first cookie named `name` across all `Cookie` fields, skipping each field
  /// that fails [`HeaderValue::to_str`]. A sibling subdomain's cookie may appear first.
  #[must_use]
  pub fn cookie(&self, name: &str) -> Option<&str> {
    self
      .headers
      .get_all(hyper::header::COOKIE)
      .iter()
      .filter_map(|value| value.to_str().ok())
      .flat_map(|value| value.split(';'))
      .filter_map(|pair| pair.trim().split_once('='))
      .find_map(|(cookie, value)| (cookie == name).then_some(value))
  }

  /// The socket peer supplied by the driver, when available. Forwarding headers
  /// from a client cannot change this address.
  #[must_use]
  pub const fn peer(&self) -> Option<SocketAddr> {
    self.peer
  }
}

impl fmt::Debug for RequestContext {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("RequestContext")
      .field("headers", &self.headers.keys().collect::<Vec<_>>())
      .field("peer", &self.peer)
      .finish_non_exhaustive()
  }
}

#[cfg(test)]
mod tests;
