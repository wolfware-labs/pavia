//! Two public loopback endpoints with different methods and published contracts.
//!
//! Each mount owns its sessions. The HTTP health check and admin service share
//! application state. Both endpoints accept anonymous clients, including `/admin/rt`.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::routing::get;
use pavia_axum::{router, serve};
use pavia_proto::session::ValidConfig;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::manifest::manifest;
use pavia_server::service::{Services, service};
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

struct AppState {
  health: String,
  status: String,
}

impl Default for AppState {
  fn default() -> Self {
    Self {
      health: "ok".into(),
      status: "ready".into(),
    }
  }
}

struct Health {
  state: Arc<AppState>,
}

impl Admin for Health {
  async fn status(&self) -> String {
    self.state.status.clone()
  }
}

fn mount(path: &str, name: &str, methods: Services) -> Result<Router<Arc<AppState>>, Box<dyn Error>> {
  let config = Config::new(path, &ValidConfig::default()).with_manifest(&manifest(name, &methods)?)?;
  Ok(router(Endpoint::serving(config, methods, Permissive, AllowAll)))
}

fn app(state: Arc<AppState>) -> Result<Router, Box<dyn Error>> {
  let mut chat = Services::new();
  chat.add(ChatService::new(Echo))?;
  let mut admin = Services::new();
  admin.add(AdminService::new(Health {
    state: Arc::clone(&state),
  }))?;

  Ok(
    Router::new()
      .route(
        "/health",
        get(async |State(state): State<Arc<AppState>>| state.health.clone()),
      )
      .merge(mount("/rt", "chat", chat)?)
      .merge(mount("/admin/rt", "admin", admin)?)
      .with_state(state),
  )
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
  let app = app(Arc::new(AppState::default()))?;
  let listener = TcpListener::bind("127.0.0.1:0").await?;
  println!("listening http://{}", listener.local_addr()?);
  serve(listener, app, Duration::from_secs(10)).await?;
  Ok(())
}

#[cfg(test)]
#[allow(dead_code, reason = "the example only uses the wire codec and timeout")]
#[path = "../../pavia-server/tests/runner/mod.rs"]
mod runner;
#[cfg(test)]
#[allow(dead_code, reason = "the example only needs HTTP and RPC requests")]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests {
  use super::*;
  use crate::support::{call, get, listen, receive, welcomed};

  #[tokio::test]
  async fn each_mount_publishes_only_its_own_methods() {
    assert_eq!(Echo.echo("hello".into()).await, "hello");
    let address = listen(app(Arc::new(AppState::default())).unwrap()).await;
    for (path, present, absent) in [("/rt", "echo", "status"), ("/admin/rt", "status", "echo")] {
      let (code, text) = get(address, &format!("{path}/.well-known/pavia/contract")).await;
      assert_eq!(code, 200);
      assert!(text.contains(present));
      assert!(!text.contains(absent));
    }
  }

  #[tokio::test]
  async fn http_and_rpc_use_the_supplied_state() {
    for (state, health, status) in [
      (AppState::default(), "ok", "ready"),
      (
        AppState {
          health: "degraded".into(),
          status: "draining".into(),
        },
        "degraded",
        "draining",
      ),
    ] {
      let address = listen(app(Arc::new(state)).unwrap()).await;
      assert_eq!(get(address, "/health").await, (200, health.to_owned()));
      let mut socket = welcomed(address, "/admin/rt").await;
      call(&mut socket, 2, "admin/status").await;
      let frames = receive(&mut socket).await;
      let [result] = frames.as_slice() else {
        panic!("expected one RESULT, got {frames:?}");
      };
      assert_eq!((result.stream, result.frame_type), (2, 0x13));
      assert_eq!(ciborium::from_reader::<String, _>(result.data.as_slice()).unwrap(), status);
    }
  }
}
