use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

/// The browser origins allowed to upgrade on this listener.
#[derive(Clone)]
pub(super) struct Origins(Arc<[String]>);

impl Origins {
  /// Allows the bound address and port, with localhost as an alias for 127.0.0.1 and ::1.
  #[must_use]
  pub(super) fn new(address: SocketAddr) -> Self {
    let ip = address.ip();
    let host = match ip {
      IpAddr::V4(ip) => ip.to_string(),
      IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let mut origins = vec![http_origin(&host, address.port())];
    if ip == Ipv4Addr::LOCALHOST || ip == Ipv6Addr::LOCALHOST {
      origins.push(http_origin("localhost", address.port()));
    }
    Self(origins.into())
  }
}

fn http_origin(host: &str, port: u16) -> String {
  let mut origin = format!("http://{host}");
  if port != 80 {
    origin.push(':');
    origin.push_str(&port.to_string());
  }
  origin
}

fn websocket_upgrade(headers: &HeaderMap) -> bool {
  has_token(headers, &header::CONNECTION, "upgrade") && has_token(headers, &header::UPGRADE, "websocket")
}

fn has_token(headers: &HeaderMap, name: &HeaderName, token: &str) -> bool {
  headers
    .get_all(name)
    .iter()
    .filter_map(|value| value.to_str().ok())
    .flat_map(|value| value.split(','))
    .any(|value| value.trim().eq_ignore_ascii_case(token))
}

fn origin_allowed(headers: &HeaderMap, origins: &Origins) -> bool {
  let mut values = headers.get_all(header::ORIGIN).iter();
  match values.next() {
    None => true,
    Some(value) => values.next().is_none() && origins.0.iter().any(|origin| origin.as_bytes() == value.as_bytes()),
  }
}

/// Checks Origin only when `Upgrade` lists `websocket` and `Connection` lists `upgrade`.
/// Passes `Early-Data` through for the endpoint's 425 response and leaves other requests alone.
pub(super) async fn allow_origins(
  State(origins): State<Origins>,
  request: Request,
  next: Next,
) -> Result<Response, StatusCode> {
  let headers = request.headers();
  if websocket_upgrade(headers) && !headers.contains_key("early-data") && !origin_allowed(headers, &origins) {
    return Err(StatusCode::FORBIDDEN);
  }
  Ok(next.run(request).await)
}

#[cfg(test)]
mod tests;
