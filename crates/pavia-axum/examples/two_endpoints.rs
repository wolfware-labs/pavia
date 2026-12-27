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
use pavia_proto::session::ValidConfig;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::manifest::manifest;
use pavia_server::service::{Services, service};
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint};
use tokio::net::TcpListener;

#[service(rename = "chat")]
trait Chat {
  async fn echo(&self, text: String) -> String;
}

struct Echo;

impl Chat for Echo {
  async fn echo(&self, text: String) -> String {
    text
  }
}

#[service(rename = "admin")]
trait Admin {
  async fn status(&self) -> String;
}

struct Health;

impl Admin for Health {
  async fn status(&self) -> String {
    "ready".into()
  }
}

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

#[tokio::test]
async fn each_mount_publishes_only_its_own_methods() {
  assert_eq!(Echo.echo("hello".into()).await, "hello");
  assert_eq!(Health.status().await, "ready");
  let mut chat = Services::new();
  chat.add(ChatService::new(Echo)).unwrap();
  let mut admin = Services::new();
  admin.add(AdminService::new(Health)).unwrap();
  for (services, present, absent) in [(chat, "echo", "status"), (admin, "status", "echo")] {
    let text = pavia_server::manifest::render("example", &services).unwrap();
    assert!(text.contains(present));
    assert!(!text.contains(absent));
  }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
  let mut chat = Services::new();
  chat.add(ChatService::new(Echo))?;

  let mut admin = Services::new();
  admin.add(AdminService::new(Health))?;

  let app = Router::new()
    .route("/health", get(|| async { "ok" }))
    .merge(mount("/rt", "chat", chat)?)
    .merge(mount("/admin/rt", "admin", admin)?);
  let listener = TcpListener::bind("127.0.0.1:0").await?;
  println!("listening http://{}", listener.local_addr()?);
  serve(listener, app, Duration::from_secs(10)).await?;
  Ok(())
}
