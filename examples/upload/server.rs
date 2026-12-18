//! Count an upload without keeping the file or trusting its name.

use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use pavia_contract::Bytes;
use pavia_proto::data::Value;
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::ValidConfig;
use pavia_proto::stream::Shape;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::manifest::manifest;
use pavia_server::methods::{Accepts, Handler, HandlerContext, HandlerError, MethodEntry, MethodRegistry, StatusError};
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::time::timeout;

const MAX_UPLOAD_BYTES: u64 = 8 * 1024 * 1024;
const UPLOAD_DEADLINE: Duration = Duration::from_secs(60);

fn refusal(code: StatusCode, message: &str) -> StatusError {
  StatusError::new(ErrorStatus::try_from(code).expect("an upload refusal cannot be OK"), message)
}

fn add_item(total: u64, item: Value) -> Result<u64, StatusError> {
  let Value::Bytes(bytes) = item else {
    return Err(refusal(StatusCode::InvalidArgument, "expected a chunk of bytes"));
  };
  let total = total + bytes.len() as u64;
  if total > MAX_UPLOAD_BYTES {
    return Err(refusal(StatusCode::ResourceExhausted, "upload exceeds 8 MiB"));
  }
  Ok(total)
}

async fn upload(_: HandlerContext, mut accepts: Accepts, _: Vec<Value>) -> Result<Value, HandlerError> {
  count(async move || accepts.next().await.map_err(HandlerError::from)).await
}

async fn count(mut next: impl AsyncFnMut() -> Result<Option<Value>, HandlerError>) -> Result<Value, HandlerError> {
  timeout(UPLOAD_DEADLINE, async {
    let mut total = 0;
    while let Some(item) = next().await? {
      total = add_item(total, item)?;
    }
    Ok(Value::Unsigned(total))
  })
  .await
  .map_err(|_| refusal(StatusCode::DeadlineExceeded, "upload took longer than 60 seconds"))?
}

fn methods() -> anyhow::Result<MethodRegistry<Handler>> {
  let mut methods = MethodRegistry::new();
  methods.register_server_method(
    "files/upload",
    MethodEntry::call(Handler::client_stream(0, upload))
      .with_shape(Shape::ClientStream)
      .accepts::<Bytes>()
      .returns::<u64>(),
  )?;
  Ok(methods)
}

type Session = Pin<Box<dyn Future<Output = ()> + Send>>;

fn endpoint() -> anyhow::Result<Endpoint<impl Fn(Transport) -> Session + Clone>> {
  let methods = Arc::new(methods()?);
  let config = Config::new("/rt", &ValidConfig::default()).with_manifest(&manifest("upload", &methods)?)?;
  let sessions = Registry::new();
  Ok(Endpoint::new(config, move |transport| -> Session {
    let methods = Arc::clone(&methods);
    let sessions = sessions.clone();
    Box::pin(async move {
      session::run(transport, &sessions, &methods, &Permissive, &Arc::new(AllowAll)).await;
    })
  }))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let dir = std::env::args_os()
    .nth(1)
    .context("pass the folder containing the built upload page")?;
  pavia_examples::run(endpoint()?, Path::new(&dir)).await
}

#[cfg(test)]
mod tests {
  use std::fs;
  use std::time::Duration;

  use pavia_examples::{Page, keep_current, serve};
  use pavia_proto::data::Value;
  use pavia_proto::registry::StatusCode;
  use tokio::io::{AsyncReadExt, AsyncWriteExt};
  use tokio::net::{TcpListener, TcpStream};
  use tokio::time::timeout;

  use super::{HandlerError, add_item, count, endpoint, methods};

  #[tokio::test(start_paused = true)]
  async fn counts_five_mib_in_browser_sized_items() {
    let mut items = (0..160).map(|_| Value::Bytes(vec![0; 32_768]));
    let result = count(async || Ok(items.next())).await.unwrap();
    assert_eq!(result, Value::Unsigned(5_242_880));
  }

  #[tokio::test(start_paused = true)]
  async fn stops_a_stalled_upload_at_sixty_seconds() {
    let start = tokio::time::Instant::now();
    let upload = count(async || std::future::pending().await);
    tokio::pin!(upload);
    assert!(timeout(Duration::from_millis(59_999), &mut upload).await.is_err());
    let result = timeout(Duration::from_secs(1), upload)
      .await
      .expect("upload exceeded the deadline");
    assert_eq!(start.elapsed(), Duration::from_secs(60));
    let Err(HandlerError::Status(error)) = result else {
      panic!("expected a deadline error, got {result:?}");
    };
    assert_eq!(StatusCode::from(error.code()), StatusCode::DeadlineExceeded);
  }

  #[test]
  fn accepts_the_limit_and_rejects_the_next_byte() {
    let total = add_item(8_388_607, Value::Bytes(vec![1])).unwrap();
    assert_eq!(total, 8_388_608);
    assert_eq!(add_item(total, Value::Bytes(vec![])).unwrap(), total);
    let error = add_item(total, Value::Bytes(vec![1])).unwrap_err();
    assert_eq!(StatusCode::from(error.code()), StatusCode::ResourceExhausted);
    assert_eq!(error.msg(), "upload exceeds 8 MiB");
  }

  #[test]
  fn rejects_non_byte_items() {
    let error = add_item(0, Value::Text("abc".into())).unwrap_err();
    assert_eq!(StatusCode::from(error.code()), StatusCode::InvalidArgument);
    assert_eq!(error.msg(), "expected a chunk of bytes");
  }

  #[test]
  fn keeps_the_committed_manifest_current() {
    keep_current("upload", &methods().unwrap());
  }

  #[tokio::test]
  async fn serves_the_upload_contract() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("index.html"), "upload").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve(listener, endpoint().unwrap(), Page::load(dir.path()).unwrap()));
    let response = timeout(Duration::from_secs(5), async {
      let mut socket = TcpStream::connect(address).await.unwrap();
      let request = format!("GET /rt/.well-known/pavia/contract HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
      socket.write_all(request.as_bytes()).await.unwrap();
      let mut response = String::new();
      socket.read_to_string(&mut response).await.unwrap();
      response
    })
    .await
    .unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    assert_eq!(body, pavia_server::manifest::render("upload", &methods().unwrap()).unwrap());
  }
}
