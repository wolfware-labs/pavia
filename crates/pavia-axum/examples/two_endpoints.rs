//! Two public loopback endpoints with different methods and published contracts.
//!
//! Each mount owns a fresh [`Registry`]. Cloning a registry across endpoints would let
//! a notification to all sessions on one reach clients on the other. The example accepts
//! anonymous clients on both paths, including the one named `/admin/rt`.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use pavia_axum::{router, serve};
use pavia_proto::data::Value;
use pavia_proto::session::ValidConfig;
use pavia_server::__private::{Handler, MethodEntry, register_server_method};
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::manifest::manifest;
use pavia_server::service::Services;
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint};
use tokio::net::TcpListener;

fn mount(path: &str, name: &str, methods: Services) -> Result<Router, Box<dyn Error>> {
  let config = Config::new(path, &ValidConfig::default()).with_manifest(&manifest(name, &methods)?)?;
  let methods = Arc::new(methods);
  let sessions = Registry::new();
  let endpoint = Endpoint::new(config, move |transport| {
    let methods = Arc::clone(&methods);
    let sessions = sessions.clone();
    async move {
      session::run(transport, &sessions, &methods, &Permissive, &Arc::new(AllowAll)).await;
    }
  });
  Ok(router(endpoint))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
  let mut chat = Services::new();
  let echo = Handler::new(1, |mut arguments| async move { arguments.remove(0) });
  register_server_method(
    &mut chat,
    "chat/echo",
    MethodEntry::call(echo).param::<String>("text").returns::<String>(),
  )?;

  let mut admin = Services::new();
  let status = Handler::new(0, |_| async { Value::Text("ready".into()) });
  register_server_method(&mut admin, "admin/status", MethodEntry::call(status).returns::<String>())?;

  let app = Router::new()
    .route("/health", get(|| async { "ok" }))
    .merge(mount("/rt", "chat", chat)?)
    .merge(mount("/admin/rt", "admin", admin)?);
  let listener = TcpListener::bind("127.0.0.1:0").await?;
  println!("listening http://{}", listener.local_addr()?);
  serve(listener, app, Duration::from_secs(10)).await?;
  Ok(())
}
