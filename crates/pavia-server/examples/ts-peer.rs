//! A server for the TypeScript client's integration test and browser specs (`clients/typescript`,
//! the `ts-integration` and `ts-e2e` CI jobs): a WebSocket endpoint at `/rt` with a short heartbeat (`hb` 200 ms,
//! `idle` 600 ms), so a session that stays open for a second has lived on PING and PONG alone.
//!
//! It has these server methods. `peer/ask(prompt: string) -> bool` sends the client the notification
//! `peer/told(text: string)` with the prompt, then calls the client method
//! `peer/confirm(prompt: string) -> bool` and answers with what the client answered (§8.8, §9.1).
//! Nothing orders the notification against the server call on the wire. `peer/count(to: u64)` is a
//! server stream: it yields the numbers from 1 to `to` as `u64` items, then ends (§8.3).
//! `peer/upload() -> u64` is a client stream: it takes the caller's `bytes` items until the caller
//! ends them and answers with how many it took (§8.4). `peer/echo` is a bidirectional stream: it sends
//! back each `bytes` item it takes, and ends when the caller does (§8.3). Its registry entry differs on
//! purpose from the `u64` `peer/echo` of `tests/bidi_stream.rs`: the handler bodies are the same untyped
//! echo, and each registry declares the items its own suite sends, which here are the byte strings of
//! `clients/typescript/packages/client/test/integration.test.ts`.
//! `peer/flood(tag: string, count: u64, size: u64)` is a server stream that yields `count` byte strings
//! of `size` bytes as fast as the client's credit lets it, and counts under `tag` each item the session
//! admitted; `peer/admitted(tag: string) -> u64` answers that count, or NOT_FOUND for a tag no flood
//! started or the server has forgotten. Together they let a spec that pulls slowly read how far the
//! server ran ahead of it. The server keeps the 64 newest tags: a 65th tag makes it forget the oldest,
//! and a tag it knows restarts at 0 and keeps its place. A flood is refused INVALID_ARGUMENT before the
//! stream starts when its tag is longer than 64 bytes, when it has more than 1,000 items, or when its
//! items are above 65,532 bytes (the largest that frames as one ITEM at the 64 KiB `max_frame` floor).
//!
//! It listens on `PAVIA_ADDR` (default `127.0.0.1:0`) and prints `listening ws://<addr>/rt`
//! once it accepts connections. `PAVIA_IDLE_MS` replaces the 600 ms idle timeout, for runs on a
//! loaded machine (the browser specs of `clients/typescript/packages/e2e`); it must stay above the
//! 200 ms heartbeat.
//!
//! ```sh
//! cargo run -p pavia-server --example ts-peer
//! ```

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

mod browser;

use anyhow::Context;
use pavia_contract::Bytes;
use pavia_proto::data::Value;
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::stream::Shape;
use pavia_server::__private::{Accepts, Handler, MethodEntry, Yields, register_client_method, register_server_method};
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{HandlerContext, HandlerError, MethodName, StatusError};
use pavia_server::service::Services;
use pavia_server::session;
use pavia_server::sessions::{CallOptions, Registry};
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::net::TcpListener;

const HEARTBEAT: Duration = Duration::from_millis(200);
const IDLE: Duration = Duration::from_millis(600);
const MAX_FLOOD_COUNT: u64 = 1_000;
const MAX_FLOOD_ITEM_BYTES: u64 = 65_532;
const MAX_FLOOD_TAGS: usize = 64;
const MAX_FLOOD_TAG_BYTES: usize = 64;

fn idle_from(value: Option<&str>) -> anyhow::Result<Duration> {
  match value {
    None => Ok(IDLE),
    Some(text) => {
      let millis = text
        .parse()
        .with_context(|| format!("PAVIA_IDLE_MS is {text:?}, not a whole number of milliseconds"))?;
      Ok(Duration::from_millis(millis))
    }
  }
}

fn method(name: &str) -> MethodName {
  MethodName::parse(name).expect("a valid method name")
}

async fn ask(context: HandlerContext, mut arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let prompt = arguments.pop().expect("the session checks the argument count");
  let queued = context
    .notify(&method("peer/told"), vec![prompt.clone()])
    .await
    .map_err(HandlerError::unexpected)?;
  if !queued {
    return Err(HandlerError::unexpected("peer/told was not queued"));
  }
  context
    .call(&method("peer/confirm"), vec![prompt], CallOptions::default())
    .await
    .map_err(HandlerError::unexpected)
}

async fn count(_: HandlerContext, mut yields: Yields, arguments: Vec<Value>) -> Result<(), HandlerError> {
  let Some(Value::Unsigned(to)) = arguments.first() else {
    return Err(HandlerError::unexpected("peer/count takes one u64"));
  };
  for item in 1..=*to {
    yields.send(Value::Unsigned(item)).await?;
  }
  Ok(())
}

#[derive(Default)]
struct FloodCounts {
  admitted: HashMap<String, u64>,
  oldest_first: VecDeque<String>,
}

#[derive(Default)]
struct Floods(Mutex<FloodCounts>);

impl Floods {
  fn start(&self, tag: &str) {
    let mut floods = self.lock();
    if floods.admitted.insert(tag.to_owned(), 0).is_some() {
      return;
    }
    floods.oldest_first.push_back(tag.to_owned());
    if floods.oldest_first.len() > MAX_FLOOD_TAGS
      && let Some(forgotten) = floods.oldest_first.pop_front()
    {
      floods.admitted.remove(&forgotten);
    }
  }

  fn record(&self, tag: &str) {
    if let Some(admitted) = self.lock().admitted.get_mut(tag) {
      *admitted += 1;
    }
  }

  fn admitted(&self, tag: &str) -> Option<u64> {
    self.lock().admitted.get(tag).copied()
  }

  fn lock(&self) -> MutexGuard<'_, FloodCounts> {
    self.0.lock().unwrap_or_else(PoisonError::into_inner)
  }
}

fn invalid_argument(message: &'static str) -> HandlerError {
  let invalid = ErrorStatus::try_from(StatusCode::InvalidArgument).expect("INVALID_ARGUMENT is an error status");
  StatusError::new(invalid, message).into()
}

fn admit_flood(floods: &Floods, tag: &str, count: u64, size: u64) -> Result<usize, HandlerError> {
  if count > MAX_FLOOD_COUNT {
    return Err(invalid_argument("peer/flood count is above 1000"));
  }
  if size > MAX_FLOOD_ITEM_BYTES {
    return Err(invalid_argument("peer/flood size is above 65532"));
  }
  if tag.len() > MAX_FLOOD_TAG_BYTES {
    return Err(invalid_argument("peer/flood tag is longer than 64 bytes"));
  }
  let size = usize::try_from(size).map_err(HandlerError::unexpected)?;
  floods.start(tag);
  Ok(size)
}

async fn flood(floods: Arc<Floods>, mut yields: Yields, arguments: Vec<Value>) -> Result<(), HandlerError> {
  let [Value::Text(tag), Value::Unsigned(count), Value::Unsigned(size)] = arguments.as_slice() else {
    return Err(HandlerError::unexpected("peer/flood takes a string and two u64"));
  };
  let size = admit_flood(&floods, tag, *count, *size)?;
  for _ in 0..*count {
    yields.send(Value::Bytes(vec![0; size])).await?;
    floods.record(tag);
  }
  Ok(())
}

async fn admitted(floods: Arc<Floods>, arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let [Value::Text(tag)] = arguments.as_slice() else {
    return Err(HandlerError::unexpected("peer/admitted takes one string"));
  };
  match floods.admitted(tag) {
    Some(admitted) => Ok(Value::Unsigned(admitted)),
    None => {
      let not_found = ErrorStatus::try_from(StatusCode::NotFound).expect("NOT_FOUND is an error status");
      Err(StatusError::new(not_found, "no flood started with that tag, or the server has forgotten it").into())
    }
  }
}

async fn upload(_: HandlerContext, mut accepts: Accepts, _: Vec<Value>) -> Result<Value, HandlerError> {
  let mut taken = 0_u64;
  while accepts.next().await?.is_some() {
    taken += 1;
  }
  Ok(Value::Unsigned(taken))
}

async fn echo(_: HandlerContext, mut yields: Yields, mut accepts: Accepts, _: Vec<Value>) -> Result<(), HandlerError> {
  while let Some(item) = accepts.next().await? {
    yields.send(item).await?;
  }
  Ok(())
}

fn methods() -> anyhow::Result<Services> {
  let floods = Arc::new(Floods::default());
  let mut methods = Services::new();
  register_server_method(
    &mut methods,
    "peer/ask",
    MethodEntry::call(Handler::with_context(1, ask))
      .param::<String>("prompt")
      .returns::<bool>(),
  )?;
  register_server_method(
    &mut methods,
    "peer/count",
    MethodEntry::call(Handler::server_stream(1, count))
      .with_shape(Shape::ServerStream)
      .param::<u64>("to")
      .yields::<u64>(),
  )?;
  let flooding = Arc::clone(&floods);
  register_server_method(
    &mut methods,
    "peer/flood",
    MethodEntry::call(Handler::server_stream(3, move |_, yields, arguments| {
      flood(Arc::clone(&flooding), yields, arguments)
    }))
    .with_shape(Shape::ServerStream)
    .param::<String>("tag")
    .param::<u64>("count")
    .param::<u64>("size")
    .yields::<Bytes>(),
  )?;
  register_server_method(
    &mut methods,
    "peer/admitted",
    MethodEntry::call(Handler::fallible(1, move |arguments| {
      admitted(Arc::clone(&floods), arguments)
    }))
    .param::<String>("tag")
    .returns::<u64>(),
  )?;
  register_server_method(
    &mut methods,
    "peer/upload",
    MethodEntry::call(Handler::client_stream(0, upload))
      .with_shape(Shape::ClientStream)
      .accepts::<Bytes>()
      .returns::<u64>(),
  )?;
  register_server_method(
    &mut methods,
    "peer/echo",
    MethodEntry::call(Handler::bidi(0, echo))
      .with_shape(Shape::Bidirectional)
      .accepts::<Bytes>()
      .yields::<Bytes>(),
  )?;
  register_client_method(
    &mut methods,
    "peer/confirm",
    MethodEntry::call(()).param::<String>("prompt").returns::<bool>(),
  )?;
  register_client_method(&mut methods, "peer/told", MethodEntry::notify(()).param::<String>("text"))?;
  Ok(methods)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let mut config = SessionConfig::default();
  config.heartbeat = HEARTBEAT;
  config.idle_timeout = idle_from(std::env::var("PAVIA_IDLE_MS").ok().as_deref())?;
  let config = config.validate()?;
  let methods = Arc::new(methods()?);
  let sessions = Arc::new(Registry::new());
  let addr = std::env::var("PAVIA_ADDR").unwrap_or_else(|_| "127.0.0.1:0".to_owned());
  let listener = TcpListener::bind(&addr).await?;
  let address = listener.local_addr()?;
  let config = Config::new("/rt", &config).with_origins(browser::origins(address));
  let endpoint = Endpoint::new(config, move |transport: Transport| {
    let methods = Arc::clone(&methods);
    let sessions = Arc::clone(&sessions);
    async move {
      session::run(transport, &sessions, &methods, &Permissive, &Arc::new(AllowAll)).await;
    }
  });
  println!("listening ws://{address}/rt");
  endpoint.serve(listener).await?;
  Ok(())
}

#[cfg(test)]
mod tests {
  use std::path::PathBuf;
  use std::sync::Arc;
  use std::time::Duration;
  use std::{env, fs};

  use pavia_proto::data::{self, Codec, Value};
  use pavia_proto::error::ErrorStatus;
  use pavia_proto::frame::Limits;
  use pavia_proto::registry::StatusCode;
  use pavia_server::manifest;
  use pavia_server::methods::{HandlerError, StatusError};

  use super::{Floods, IDLE, admit_flood, admitted, idle_from, methods};

  #[test]
  fn idle_defaults_when_unset() {
    assert_eq!(idle_from(None).unwrap(), IDLE);
  }

  #[test]
  fn idle_reads_milliseconds() {
    assert_eq!(idle_from(Some("5000")).unwrap(), Duration::from_millis(5000));
  }

  #[test]
  fn idle_refuses_what_is_not_a_number() {
    for text in ["soon", ""] {
      let error = idle_from(Some(text)).unwrap_err();
      assert_eq!(
        error.to_string(),
        format!("PAVIA_IDLE_MS is {text:?}, not a whole number of milliseconds"),
        "{text:?}"
      );
    }
  }

  #[test]
  fn starts_a_flood_at_zero() {
    let floods = Floods::default();
    floods.start("a");
    assert_eq!(floods.admitted("a"), Some(0));
  }

  #[test]
  fn counts_each_admitted_item_of_its_own_flood() {
    let floods = Floods::default();
    floods.start("a");
    floods.start("b");
    floods.record("a");
    floods.record("a");
    floods.record("b");
    assert_eq!([floods.admitted("a"), floods.admitted("b")], [Some(2), Some(1)]);
  }

  #[test]
  fn knows_no_flood_nobody_started() {
    let floods = Floods::default();
    assert_eq!(floods.admitted("a"), None);
    floods.record("a");
    assert_eq!(floods.admitted("a"), None);
  }

  #[test]
  fn restarts_a_flood_at_zero() {
    let floods = Floods::default();
    floods.start("a");
    floods.record("a");
    floods.start("a");
    assert_eq!(floods.admitted("a"), Some(0));
  }

  fn tag(text: &str) -> Vec<Value> {
    vec![Value::Text(text.to_owned())]
  }

  #[tokio::test]
  async fn answers_how_many_items_a_flood_has_had_admitted() {
    let floods = Arc::new(Floods::default());
    floods.start("a");
    floods.record("a");
    assert_eq!(admitted(floods, tag("a")).await.unwrap(), Value::Unsigned(1));
  }

  #[tokio::test]
  async fn answers_not_found_for_a_tag_no_flood_started_or_forgotten() {
    let floods = Arc::new(Floods::default());
    floods.start("a");
    for other in 0..64 {
      floods.start(&other.to_string());
    }
    let not_found = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
    let expected = StatusError::new(not_found, "no flood started with that tag, or the server has forgotten it");
    for unknown in ["a", "b"] {
      let Err(HandlerError::Status(error)) = admitted(Arc::clone(&floods), tag(unknown)).await else {
        panic!("expected a deliberate error for {unknown:?}");
      };
      assert_eq!(error, expected, "{unknown:?}");
    }
  }

  fn invalid_argument(message: &str) -> StatusError {
    let invalid = ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap();
    StatusError::new(invalid, message)
  }

  fn refusal(result: Result<usize, HandlerError>) -> StatusError {
    let Err(HandlerError::Status(error)) = result else {
      panic!("expected a deliberate error");
    };
    error
  }

  #[test]
  fn admits_the_flood_the_specs_run() {
    let floods = Floods::default();
    assert_eq!(admit_flood(&floods, "a", 40, 16_381).unwrap(), 16_381);
    assert_eq!(floods.admitted("a"), Some(0));
  }

  #[test]
  fn admits_the_largest_flood() {
    let floods = Floods::default();
    assert_eq!(admit_flood(&floods, "a", 1_000, 65_532).unwrap(), 65_532);
  }

  #[test]
  fn the_largest_flood_item_is_the_largest_that_frames_at_the_floor() {
    let encoded = |size: usize| {
      let mut out = Vec::new();
      data::encode(&Value::Bytes(vec![0; size]), Codec::Cbor, &mut out).unwrap();
      u64::try_from(out.len()).unwrap() + 1
    };
    assert_eq!(encoded(65_532), Limits::FLOOR);
    assert_eq!(encoded(65_533), Limits::FLOOR + 1);
  }

  #[test]
  fn refuses_a_size_above_one_frame_at_the_floor() {
    let floods = Floods::default();
    for size in [65_533, 65_536, 1 << 46, u64::MAX] {
      let error = refusal(admit_flood(&floods, "a", 1, size));
      assert_eq!(error, invalid_argument("peer/flood size is above 65532"), "{size}");
    }
    assert_eq!(floods.admitted("a"), None);
  }

  #[test]
  fn refuses_a_count_above_a_thousand() {
    let floods = Floods::default();
    for count in [1_001, u64::MAX] {
      let error = refusal(admit_flood(&floods, "a", count, 1));
      assert_eq!(error, invalid_argument("peer/flood count is above 1000"), "{count}");
    }
    assert_eq!(floods.admitted("a"), None);
  }

  #[test]
  fn admits_a_sixty_fifth_tag_and_forgets_the_oldest() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    admit_flood(&floods, "extra", 1, 1).unwrap();
    assert_eq!(floods.admitted("extra"), Some(0));
    assert_eq!(floods.admitted("0"), None);
    assert_eq!(floods.admitted("1"), Some(0));
  }

  #[test]
  fn restarts_a_known_tag_when_the_tags_are_full() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    floods.record("0");
    admit_flood(&floods, "0", 1, 1).unwrap();
    assert_eq!(floods.admitted("0"), Some(0));
    assert_eq!(floods.admitted("1"), Some(0));
  }

  #[test]
  fn a_restarted_tag_keeps_its_place_in_the_order() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    admit_flood(&floods, "0", 1, 1).unwrap();
    admit_flood(&floods, "extra", 1, 1).unwrap();
    assert_eq!(floods.admitted("0"), None);
    assert_eq!(floods.admitted("1"), Some(0));
  }

  #[test]
  fn never_holds_more_than_sixty_four_tags() {
    let floods = Floods::default();
    for tag in 0..200 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    let held = (0..200).filter(|tag| floods.admitted(&tag.to_string()).is_some()).count();
    assert_eq!(held, 64);
    assert_eq!(floods.admitted("199"), Some(0));
    assert_eq!(floods.admitted("135"), None);
    assert_eq!(floods.admitted("136"), Some(0));
  }

  #[test]
  fn refuses_a_bad_size_before_taking_a_tag() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    let error = refusal(admit_flood(&floods, "extra", 1, u64::MAX));
    assert_eq!(error, invalid_argument("peer/flood size is above 65532"));
    assert_eq!(floods.admitted("extra"), None);
    assert_eq!(floods.admitted("0"), Some(0));
  }

  #[test]
  fn admits_a_tag_of_sixty_four_bytes_and_refuses_one_of_sixty_five() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    let longest = "t".repeat(64);
    admit_flood(&floods, &longest, 1, 1).unwrap();
    assert_eq!(floods.admitted(&longest), Some(0));
    assert_eq!(floods.admitted("0"), None);
    let too_long = "u".repeat(65);
    let error = refusal(admit_flood(&floods, &too_long, 1, 1));
    assert_eq!(error, invalid_argument("peer/flood tag is longer than 64 bytes"));
    assert_eq!(floods.admitted(&too_long), None);
    assert_eq!(floods.admitted("1"), Some(0));
    for multi_byte in ["é".repeat(32), "😀".repeat(16)] {
      assert_eq!(multi_byte.len(), 64);
      admit_flood(&floods, &multi_byte, 1, 1).unwrap();
      assert_eq!(floods.admitted(&multi_byte), Some(0), "{multi_byte:?}");
    }
    for multi_byte in ["é".repeat(33), format!("{}€", "t".repeat(62))] {
      assert!(multi_byte.len() > 64);
      let error = refusal(admit_flood(&floods, &multi_byte, 1, 1));
      assert_eq!(
        error,
        invalid_argument("peer/flood tag is longer than 64 bytes"),
        "{multi_byte:?}"
      );
      assert_eq!(floods.admitted(&multi_byte), None, "{multi_byte:?}");
    }
  }

  #[test]
  fn a_forgotten_tag_started_again_comes_back_at_zero_at_the_back() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    floods.record("0");
    assert_eq!(floods.admitted("0"), Some(1));
    admit_flood(&floods, "extra", 1, 1).unwrap();
    assert_eq!(floods.admitted("0"), None);
    admit_flood(&floods, "0", 1, 1).unwrap();
    assert_eq!(floods.admitted("0"), Some(0));
    assert_eq!(floods.admitted("1"), None);
    for tag in 100..163 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    assert_eq!(floods.admitted("0"), Some(0));
  }

  fn committed() -> PathBuf {
    PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/manifest/ts-peer.json")
  }

  #[test]
  fn keeps_the_committed_manifest_current() {
    let methods = methods().unwrap();
    if env::var_os("PAVIA_UPDATE_MANIFEST").is_some() {
      manifest::export("ts-peer", &methods, committed()).unwrap();
    }
    let committed = fs::read_to_string(committed()).unwrap_or_default();
    assert!(
      manifest::render("ts-peer", &methods).unwrap() == committed,
      "tests/manifest/ts-peer.json is out of date: run PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-server --example ts-peer"
    );
  }
}
