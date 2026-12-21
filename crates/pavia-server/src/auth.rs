//! Session authentication (§7.5) and method authorization (§8.2, §9.1).
//!
//! The application implements [`Authenticator`]. [`session::run`](crate::session::run) calls it
//! once per session, after HELLO is validated, while the handshake timer keeps running (§7.1). A
//! refusal is answered with REJECT UNAUTHENTICATED or FORBIDDEN and the transport closes.
//!
//! The [`Authorizer`] checks each validated CALL and NOTIFY against that session's principal.
//! The policy borrows the [`MethodRequest`] for the duration of its decision.
//!
//! The HELLO token prints as redacted (§14), and [`RequestContext`] prints header names only.

use std::error::Error;
use std::fmt;
use std::future::{self, Future};
use std::net::SocketAddr;

use hyper::HeaderMap;
use pavia_proto::data::Value;
use pavia_proto::frame::{Auth, Meta};
pub use pavia_proto::session::AuthFailure;

use crate::methods::MethodName;

/// Decides who a client is.
pub trait Authenticator: Send + Sync {
  /// The credential schemes this authenticator accepts, such as `bearer`. A later AUTH_REFRESH
  /// with another scheme is malformed (§7.5).
  fn schemes(&self) -> &[String];

  /// The principal for HELLO `auth` (`None` when HELLO has none) and the upgrade request, or
  /// why the client is refused.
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

/// A method policy's decision for a single call or notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
  /// Run the registered handler.
  Allow,
  /// Refuse the call or drop the notification.
  Deny,
}

/// The validated inputs to one authorization decision. The session supplies the principal.
/// A caller can supply arbitrary metadata and arguments, including claims about roles.
pub struct MethodRequest<'a> {
  principal: &'a Principal,
  method: &'a MethodName,
  meta: Option<&'a Meta>,
  arguments: &'a [Value],
}

impl<'a> MethodRequest<'a> {
  pub(crate) const fn new(
    principal: &'a Principal,
    method: &'a MethodName,
    meta: Option<&'a Meta>,
    arguments: &'a [Value],
  ) -> Self {
    Self {
      principal,
      method,
      meta,
      arguments,
    }
  }

  /// The identity established for the session at authentication.
  #[must_use]
  pub const fn principal(&self) -> &Principal {
    self.principal
  }

  /// The registered wire name, including any service or method rename.
  #[must_use]
  pub const fn method(&self) -> &MethodName {
    self.method
  }

  /// The caller's metadata. An omitted map is `None` and an empty map is `Some`.
  /// Text and byte strings retain their distinct types.
  #[must_use]
  pub const fn meta(&self) -> Option<&Meta> {
    self.meta
  }

  /// Decoded start arguments in declaration order. Injected context, stream handles and
  /// subsequent stream items are absent.
  ///
  /// Typed services use the contract's CBOR representation for both JSON and CBOR.
  /// Structs are maps keyed by wire field names, including renames. The decoder discards
  /// extra fields and keeps only the name of an unknown open enum variant as [`Value::Text`].
  /// Deny any variant your policy does not recognize.
  ///
  /// Borrow a field directly or convert a single argument with
  /// `pavia_server::codec::from_value::<DocumentTarget>(value.clone(), limits)`.
  /// Take `limits` from [`ValidConfig::data_limits`](pavia_proto::session::ValidConfig::data_limits)
  /// at setup. Conversion consumes the copy and budgets its destination separately.
  /// Deny missing arguments and failed conversions.
  ///
  /// Untyped methods retain the session codec's representation. JSON text and CBOR bytes
  /// can produce different values.
  #[must_use]
  pub const fn arguments(&self) -> &[Value] {
    self.arguments
  }
}

/// Decides whether a session may invoke a method after argument validation (§8.2, §9.1).
/// Use `request.method().service()` to select a service policy and deny unknown services.
/// The decision runs on the call's task or at the head of the ordered notification queue.
///
/// Only [`Decision::Allow`] permits dispatch. A denial answers UNAUTHENTICATED for an anonymous
/// caller and PERMISSION_DENIED otherwise. An error or panic answers INTERNAL. Both refusals
/// set `nx`. A refused notification is logged and dropped without a reply.
///
/// Keep sensitive data out of errors, panic payloads and application logs. The session logs
/// bounded, escaped fault text and can disclose it to the caller in development mode.
///
/// To migrate an existing two-input policy, call
/// `self.allowed(request.principal(), request.method()).await` inside `authorize`.
/// Return `Ok(Decision::Allow)` for true and `Ok(Decision::Deny)` for false.
///
/// # Checking an editor's access
///
/// This service stores documents by user ID. Only an editor may edit their own document.
/// The first argument identifies the owner. The service expects `rev` to be the text `"1"`.
/// The application supplies the set of editors. A caller cannot grant access by sending
/// a role in metadata. If the role lookup fails, `members` is `None`.
///
/// ```
/// use std::collections::HashSet;
/// use std::error::Error;
/// use pavia_server::auth::{Authorizer, Decision, MethodRequest};
/// use pavia_server::proto::data::Value;
/// use pavia_server::proto::frame::{Meta, MetaName, MetaValue};
///
/// type Outcome = Result<Decision, Box<dyn Error + Send + Sync>>;
///
/// struct Editors {
///     members: Option<HashSet<String>>,
/// }
///
/// impl Editors {
///     fn decide(&self, user: Option<&str>, method: &str, args: &[Value], meta: Option<&Meta>) -> Outcome {
///         let Some(user) = user else { return Ok(Decision::Deny) };
///         let members = self.members.as_ref().ok_or("role lookup unavailable")?;
///         let owner = matches!(args, [Value::Text(owner)] if owner == user);
///         let rev = MetaName::try_from("rev")?;
///         let current = matches!(meta.and_then(|m| m.get(&rev)), Some(MetaValue::Text(v)) if v == "1");
///         if method == "docs/edit" && members.contains(user) && owner && current {
///             return Ok(Decision::Allow);
///         }
///         Ok(Decision::Deny)
///     }
/// }
///
/// impl Authorizer for Editors {
///     async fn authorize(&self, request: &MethodRequest<'_>) -> Outcome {
///         self.decide(
///             request.principal().user(),
///             request.method().as_str(),
///             request.arguments(),
///             request.meta(),
///         )
///     }
/// }
///
/// let editors = Editors { members: Some(HashSet::from(["alice".to_owned()])) };
/// let mut meta = Meta::new();
/// meta.insert(MetaName::try_from("rev")?, MetaValue::Text("1".into()));
/// let alice = [Value::Text("alice".into())];
/// assert_eq!(editors.decide(Some("alice"), "docs/edit", &alice, Some(&meta))?, Decision::Allow);
///
/// meta.insert(MetaName::try_from("role")?, MetaValue::Text("editor".into()));
/// let bob = [Value::Text("bob".into())];
/// assert_eq!(editors.decide(Some("bob"), "docs/edit", &bob, Some(&meta))?, Decision::Deny);
/// # assert_eq!(editors.decide(None, "docs/edit", &alice, Some(&meta))?, Decision::Deny);
/// # assert_eq!(editors.decide(Some("alice"), "docs/delete", &alice, Some(&meta))?, Decision::Deny);
/// # assert_eq!(editors.decide(Some("alice"), "docs/edit", &bob, Some(&meta))?, Decision::Deny);
/// # assert_eq!(editors.decide(Some("alice"), "docs/edit", &[], Some(&meta))?, Decision::Deny);
/// # assert_eq!(editors.decide(Some("alice"), "docs/edit", &alice, None)?, Decision::Deny);
/// # meta.insert(MetaName::try_from("rev")?, MetaValue::Text("2".into()));
/// # assert_eq!(editors.decide(Some("alice"), "docs/edit", &alice, Some(&meta))?, Decision::Deny);
/// # meta.insert(MetaName::try_from("rev")?, MetaValue::Bytes(vec![b'1'].into()));
/// # assert_eq!(editors.decide(Some("alice"), "docs/edit", &alice, Some(&meta))?, Decision::Deny);
/// # assert!(Editors { members: None }.decide(Some("alice"), "docs/edit", &alice, Some(&meta)).is_err());
/// # Ok::<(), Box<dyn Error + Send + Sync>>(())
/// ```
pub trait Authorizer: Send + Sync {
  /// Return a decision, or an error if the policy could not evaluate the request.
  fn authorize(
    &self,
    request: &MethodRequest<'_>,
  ) -> impl Future<Output = Result<Decision, Box<dyn Error + Send + Sync>>> + Send;
}

/// Lets every session invoke every method.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllowAll;

impl Authorizer for AllowAll {
  fn authorize(&self, _: &MethodRequest<'_>) -> impl Future<Output = Result<Decision, Box<dyn Error + Send + Sync>>> + Send {
    future::ready(Ok(Decision::Allow))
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
  /// After WELCOME, [`Registry::user_sessions`](crate::sessions::Registry::user_sessions) can look it up.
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

/// The WebSocket upgrade request a session arrived on: its headers, cookies and peer address.
#[derive(Clone)]
pub struct RequestContext {
  headers: HeaderMap,
  peer: Option<SocketAddr>,
}

impl RequestContext {
  pub(crate) const fn new(headers: HeaderMap, peer: Option<SocketAddr>) -> Self {
    Self { headers, peer }
  }

  /// The first value of header `name`, compared without case.
  #[must_use]
  pub fn header(&self, name: &str) -> Option<&[u8]> {
    self.headers.get(name).map(|value| value.as_bytes())
  }

  /// The value of cookie `name`, from every `Cookie` header of the request.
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

  /// The address of the peer that opened the connection, when the transport has one.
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
      .finish()
  }
}

#[cfg(test)]
mod tests;
