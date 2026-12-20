//! Shared loopback host for the Pavia examples.

mod origin;
mod page;

use std::net::SocketAddr;
use std::path::Path;
use std::{env, fs};

use pavia_proto::session::ValidConfig;
use pavia_server::auth::{AllowAll, Authenticator};
use pavia_server::manifest;
use pavia_server::service::Services;
use pavia_server::websocket::{Accept, Config, Endpoint, Serving};
use tokio::net::TcpListener;

pub use page::Page;

/// Builds an example endpoint at `/rt` with the registered contract and an allow-all authorizer.
/// `name` is the service name in the manifest written by [`keep_current`] and the page's generated client.
/// Clone [`Endpoint::context`] to send notifications from a background task.
///
/// # Errors
///
/// Returns an error if the contract cannot be built or published.
pub fn endpoint<A: Authenticator + 'static>(
  name: &str,
  services: Services,
  authenticator: A,
) -> anyhow::Result<Endpoint<Serving>> {
  let config = Config::new("/rt", &ValidConfig::default()).with_manifest(&manifest::manifest(name, &services)?)?;
  Ok(Endpoint::serving(config, services, authenticator, AllowAll))
}

/// Serves the built page and endpoint on an ephemeral loopback port.
///
/// # Errors
///
/// Returns a page loading, binding or listener error.
pub async fn run<H: Accept>(endpoint: Endpoint<H>, page_dir: &Path) -> anyhow::Result<()> {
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
pub async fn serve<H: Accept>(listener: TcpListener, endpoint: Endpoint<H>, page: Page) -> anyhow::Result<()> {
  let address = listener.local_addr()?;
  loopback(address)?;
  let head_timeout = endpoint.config().header_read_timeout;
  let endpoint = endpoint.with_origins(origin::for_listener(address));
  let router = pavia_axum::router(endpoint).merge(page.router());
  println!("listening http://{address}/");
  pavia_axum::serve(listener, router, head_timeout).await.map_err(Into::into)
}

/// Checks an example's committed manifest, updating it when `PAVIA_UPDATE_MANIFEST` is set.
///
/// # Panics
///
/// Panics if exporting fails or the committed manifest differs from the registered methods.
pub fn keep_current(name: &str, services: &Services) {
  let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(name).join("manifest.json");
  check_manifest(name, services, &path, env::var_os("PAVIA_UPDATE_MANIFEST").is_some());
}

fn check_manifest(name: &str, services: &Services, path: &Path, update: bool) {
  if update {
    manifest::export(name, services, path).unwrap();
  }
  let committed = fs::read_to_string(path).unwrap_or_default();
  assert!(
    manifest::render(name, services).unwrap() == committed,
    "{} is out of date. Run PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-examples --example {name}",
    path.display()
  );
}

#[cfg(test)]
mod tests;
