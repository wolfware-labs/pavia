//! Plays scripts against `session::run` with the methods and access policies supplied by each test.

use std::sync::Arc;

use pavia_proto::data::Value;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::__private::Handler;
use pavia_server::__private::run as run_session;
use pavia_server::auth::{AllowAll, Authenticator, Authorizer, Permissive};
use pavia_server::service::Services;
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::sync::Notify;

use super::{Failure, Script, Verdict, run_in_both_modes};

/// Plays `script` in both runner modes against an endpoint whose sessions run with `config` and
/// serve `methods`, each session with a registry of its own.
pub fn play(script: &Script, config: SessionConfig, methods: Arc<Services>) -> Result<Verdict, Failure> {
  play_with(script, config, methods, Permissive, Arc::new(AllowAll))
}

/// Plays the script in both modes with the supplied authentication and authorization policies.
pub fn play_with<A: Authenticator + 'static, Z: Authorizer + 'static>(
  script: &Script,
  config: SessionConfig,
  methods: Arc<Services>,
  authenticator: A,
  authorizer: Arc<Z>,
) -> Result<Verdict, Failure> {
  let authenticator = Arc::new(authenticator);
  let config = config.validate().unwrap();
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let methods = Arc::clone(&methods);
    let authenticator = Arc::clone(&authenticator);
    let authorizer = Arc::clone(&authorizer);
    async move {
      run_session(
        transport,
        &pavia_server::__private::registry(),
        &methods,
        &*authenticator,
        &authorizer,
      )
      .await;
    }
  });
  run_in_both_modes(script, endpoint)
}

/// A unary handler with no parameters that wakes the task waiting on `signal` and returns null:
/// a script calls it, or notifies it, to let a handler go on.
pub fn releases(signal: Arc<Notify>) -> Handler {
  Handler::new(0, move |_| {
    signal.notify_one();
    async { Value::Null }
  })
}
