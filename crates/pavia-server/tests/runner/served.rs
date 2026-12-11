//! Plays a script against `session::run` serving a method registry, with `Permissive` and
//! `AllowAll`, as the test binaries of calls and handshakes do, and the handlers they share.

use std::sync::Arc;

use pavia_proto::data::Value;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{Handler, MethodRegistry};
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::sync::Notify;

use super::{Failure, Script, Verdict, run_in_both_modes};

/// Plays `script` in both runner modes against an endpoint whose sessions run with `config` and
/// serve `methods`, each session with a registry of its own.
pub fn play(script: &Script, config: SessionConfig, methods: Arc<MethodRegistry<Handler>>) -> Result<Verdict, Failure> {
  let config = config.validate().unwrap();
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let methods = Arc::clone(&methods);
    async move {
      session::run(transport, &Registry::new(), &methods, &Permissive, &Arc::new(AllowAll)).await;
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
