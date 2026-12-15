//! Simulated account identities for loopback clients.

use std::sync::LazyLock;

use pavia_proto::frame::{Auth, Token};
use pavia_server::auth::{AuthFailure, Authenticator, Principal, RequestContext};

/// The test account supplied by the endpoint or selected by the client's HELLO.
#[allow(dead_code, reason = "each integration binary uses the identity source it exercises")]
#[derive(Clone)]
pub(crate) enum TestUser {
  /// Welcomes every connection as the same principal.
  Fixed(Principal),
  /// Uses a text bearer token as a simulated user ID and allows anonymous clients.
  Bearer,
}

impl Authenticator for TestUser {
  fn schemes(&self) -> &[String] {
    static BEARER: LazyLock<[String; 1]> = LazyLock::new(|| ["bearer".to_owned()]);
    match self {
      Self::Fixed(_) => &[],
      Self::Bearer => &*BEARER,
    }
  }

  async fn authenticate(&self, auth: Option<&Auth>, _: &RequestContext) -> Result<Principal, AuthFailure> {
    match (self, auth) {
      (Self::Fixed(principal), _) => Ok(principal.clone()),
      (Self::Bearer, None) => Ok(Principal::anonymous()),
      (
        Self::Bearer,
        Some(Auth {
          scheme,
          token: Token::Text(id),
        }),
      ) if scheme == "bearer" => Ok(Principal::for_user(id)),
      (Self::Bearer, Some(_)) => Err(AuthFailure::Unauthenticated),
    }
  }
}
