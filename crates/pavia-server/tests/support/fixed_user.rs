//! An authenticator that returns a fixed application principal for a loopback client.

use pavia_proto::frame::Auth;
use pavia_server::auth::{AuthFailure, Authenticator, Principal, RequestContext};

/// Welcomes each connection as the same account.
#[derive(Clone)]
pub(crate) struct FixedUser(pub(crate) Principal);

impl Authenticator for FixedUser {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, _: &RequestContext) -> Result<Principal, AuthFailure> {
    Ok(self.0.clone())
  }
}
