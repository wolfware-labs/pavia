//! Shared loopback host for the Pavia examples.

mod origin;
mod page;

use std::net::SocketAddr;
use std::path::Path;
use std::{env, fs};

use axum::Router;
use axum::middleware::from_fn_with_state;
use pavia_server::manifest;
use pavia_server::methods::{Handler, MethodRegistry};
use pavia_server::websocket::{Endpoint, Transport};
use tokio::net::TcpListener;

pub(crate) use origin::Origins;
pub use page::Page;

/// Combines one mounted endpoint with its page and upgrade policy.
pub(crate) fn app(pavia: Router, page: Page, origins: &Origins) -> Router {
  pavia
    .merge(page.router())
    .layer(from_fn_with_state(origins.clone(), origin::allow_origins))
}

/// Serves the built page and endpoint on an ephemeral loopback port.
///
/// # Errors
///
/// Returns a page loading, binding or listener error.
pub async fn run<H, F>(endpoint: Endpoint<H>, page_dir: &Path) -> anyhow::Result<()>
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let page = Page::load(page_dir)?;
  serve(bind().await?, endpoint, page).await
}

async fn bind() -> std::io::Result<TcpListener> {
  TcpListener::bind("127.0.0.1:0").await
}

fn loopback(address: SocketAddr) -> anyhow::Result<()> {
  anyhow::ensure!(address.ip().is_loopback(), "expected a loopback listener, got {address}");
  Ok(())
}

/// Serves a page and its endpoint on a loopback listener supplied by the caller.
/// The endpoint's request head timeout applies to every route.
///
/// # Errors
///
/// Returns an error if the listener address is unavailable or outside loopback,
/// or if the listener fails.
pub async fn serve<H, F>(listener: TcpListener, endpoint: Endpoint<H>, page: Page) -> anyhow::Result<()>
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let address = listener.local_addr()?;
  loopback(address)?;
  let head_timeout = endpoint.config().header_read_timeout;
  let router = app(pavia_axum::router(endpoint), page, &Origins::new(address.port()));
  println!("listening http://{address}/");
  pavia_axum::serve(listener, router, head_timeout).await.map_err(Into::into)
}

/// Checks an example's committed manifest, updating it when `PAVIA_UPDATE_MANIFEST` is set.
///
/// # Panics
///
/// Panics if exporting fails or the committed manifest differs from the registered methods.
pub fn keep_current(name: &str, methods: &MethodRegistry<Handler>) {
  let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(name).join("manifest.json");
  check_manifest(name, methods, &path, env::var_os("PAVIA_UPDATE_MANIFEST").is_some());
}

fn check_manifest(name: &str, methods: &MethodRegistry<Handler>, path: &Path, update: bool) {
  if update {
    manifest::export(name, methods, path).unwrap();
  }
  let committed = fs::read_to_string(path).unwrap_or_default();
  assert!(
    manifest::render(name, methods).unwrap() == committed,
    "{} is out of date. Run PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-examples --example {name}",
    path.display()
  );
}

#[cfg(test)]
mod tests;
