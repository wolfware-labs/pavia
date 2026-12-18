use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

/// The two browser origins allowed to upgrade on this listener.
#[derive(Clone)]
pub(crate) struct Origins([String; 2]);

impl Origins {
  /// Allows the numeric loopback address and localhost on the bound port.
  #[must_use]
  pub(crate) fn new(port: u16) -> Self {
    Self([format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}")])
  }
}

fn origin_allowed(headers: &HeaderMap, origins: &Origins) -> bool {
  let mut values = headers.get_all(header::ORIGIN).iter();
  match values.next() {
    None => true,
    Some(value) => values.next().is_none() && origins.0.iter().any(|origin| origin.as_bytes() == value.as_bytes()),
  }
}

pub(super) async fn allow_origins(
  State(origins): State<Origins>,
  request: Request,
  next: Next,
) -> Result<Response, StatusCode> {
  let headers = request.headers();
  if headers.contains_key(header::UPGRADE) && !headers.contains_key("early-data") && !origin_allowed(headers, &origins) {
    return Err(StatusCode::FORBIDDEN);
  }
  Ok(next.run(request).await)
}

#[cfg(test)]
mod tests;
