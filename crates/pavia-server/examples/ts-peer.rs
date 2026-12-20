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
//! back each `bytes` item it takes, and ends when the caller does (§8.3).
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
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

mod browser;

use anyhow::Context;
use pavia_contract::Bytes;
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{HandlerContext, HandlerError, StatusError};
use pavia_server::service::{Accepts, Services, Yields, client, service};
use pavia_server::sessions::CallOptions;
use pavia_server::websocket::{Config, Endpoint};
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

#[service(rename = "peer")]
trait Peer {
  async fn ask(&self, #[pavia(context)] context: HandlerContext, prompt: String) -> Result<bool, HandlerError>;
  async fn count(&self, #[pavia(yields)] items: Yields<u64>, to: u64) -> Result<(), HandlerError>;
  async fn flood(&self, #[pavia(yields)] items: Yields<Bytes>, tag: String, count: u64, size: u64) -> Result<(), HandlerError>;
  async fn admitted(&self, tag: String) -> Result<u64, HandlerError>;
  async fn upload(&self, #[pavia(accepts)] items: Accepts<Bytes>) -> Result<u64, HandlerError>;
  async fn echo(
    &self,
    #[pavia(accepts)] items: Accepts<Bytes>,
    #[pavia(yields)] replies: Yields<Bytes>,
  ) -> Result<(), HandlerError>;
}

#[client(rename = "peer")]
trait Peer {
  fn confirm(prompt: String) -> bool;
  #[pavia(notify)]
  fn told(text: String);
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

  fn admitted_count(&self, tag: &str) -> Option<u64> {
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

impl Peer for Floods {
  async fn ask(&self, context: HandlerContext, prompt: String) -> Result<bool, HandlerError> {
    let client = PeerClient::to(context.calling_session());
    let queued = client.told(prompt.clone()).await.map_err(HandlerError::unexpected)?;
    if !queued {
      return Err(HandlerError::unexpected("peer/told was not queued"));
    }
    client
      .confirm(prompt, CallOptions::default())
      .await
      .map_err(HandlerError::unexpected)
  }

  async fn count(&self, mut items: Yields<u64>, to: u64) -> Result<(), HandlerError> {
    for item in 1..=to {
      items.send(item).await?;
    }
    Ok(())
  }

  async fn flood(&self, mut items: Yields<Bytes>, tag: String, count: u64, size: u64) -> Result<(), HandlerError> {
    let size = admit_flood(self, &tag, count, size)?;
    for _ in 0..count {
      items.send(Bytes::new(vec![0; size])).await?;
      self.record(&tag);
    }
    Ok(())
  }

  async fn admitted(&self, tag: String) -> Result<u64, HandlerError> {
    self.admitted_count(&tag).ok_or_else(|| {
      let not_found = ErrorStatus::try_from(StatusCode::NotFound).expect("NOT_FOUND is an error status");
      StatusError::new(not_found, "no flood started with that tag, or the server has forgotten it").into()
    })
  }

  async fn upload(&self, mut items: Accepts<Bytes>) -> Result<u64, HandlerError> {
    let mut taken = 0;
    while items.next().await?.is_some() {
      taken += 1;
    }
    Ok(taken)
  }

  async fn echo(&self, mut items: Accepts<Bytes>, mut replies: Yields<Bytes>) -> Result<(), HandlerError> {
    while let Some(item) = items.next().await? {
      replies.send(item).await?;
    }
    Ok(())
  }
}

fn methods() -> anyhow::Result<Services> {
  let mut methods = Services::new();
  methods.add(PeerService::new(Floods::default()))?.add(PeerClient)?;
  Ok(methods)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let mut config = SessionConfig::default();
  config.heartbeat = HEARTBEAT;
  config.idle_timeout = idle_from(std::env::var("PAVIA_IDLE_MS").ok().as_deref())?;
  let config = config.validate()?;
  let addr = std::env::var("PAVIA_ADDR").unwrap_or_else(|_| "127.0.0.1:0".to_owned());
  let listener = TcpListener::bind(&addr).await?;
  let address = listener.local_addr()?;
  let config = Config::new("/rt", &config).with_origins(browser::origins(address));
  let endpoint = Endpoint::serving(config, methods()?, Permissive, AllowAll);
  println!("listening ws://{address}/rt");
  endpoint.serve(listener).await?;
  Ok(())
}

#[cfg(test)]
#[allow(dead_code, reason = "the example uses the runner's frame codec and wait bound")]
#[path = "../tests/runner/mod.rs"]
mod runner;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests {
  use std::path::PathBuf;
  use std::time::Duration;
  use std::{env, fs};

  use pavia_proto::data::{self, Codec, Value};
  use pavia_proto::error::ErrorStatus;
  use pavia_proto::frame::Limits;
  use pavia_proto::registry::StatusCode;
  use pavia_server::manifest;
  use pavia_server::methods::{HandlerError, StatusError};

  use super::{Floods, IDLE, Peer, admit_flood, idle_from, methods};

  #[tokio::test]
  async fn refuses_a_different_client_with_the_same_wire_names() {
    #[pavia_server::service::client(rename = "peer")]
    trait Other {
      fn confirm(prompt: String) -> bool;
      #[pavia(notify)]
      fn told(text: String);
    }

    let mut services = super::Services::new();
    services
      .add(super::PeerService::new(Floods::default()))
      .unwrap()
      .add(OtherClient)
      .unwrap();
    let response = super::support::invoke(services, "peer/ask", vec!["hi".into()]).await;
    assert_eq!((response.stream, response.frame_type), (2, 0x14));
    assert!(response.header.unwrap().as_map().unwrap().contains(&(6.into(), 13.into())));
  }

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
    assert_eq!(floods.admitted_count("a"), Some(0));
  }

  #[test]
  fn counts_each_admitted_item_of_its_own_flood() {
    let floods = Floods::default();
    floods.start("a");
    floods.start("b");
    floods.record("a");
    floods.record("a");
    floods.record("b");
    assert_eq!([floods.admitted_count("a"), floods.admitted_count("b")], [Some(2), Some(1)]);
  }

  #[test]
  fn knows_no_flood_nobody_started() {
    let floods = Floods::default();
    assert_eq!(floods.admitted_count("a"), None);
    floods.record("a");
    assert_eq!(floods.admitted_count("a"), None);
  }

  #[test]
  fn restarts_a_flood_at_zero() {
    let floods = Floods::default();
    floods.start("a");
    floods.record("a");
    floods.start("a");
    assert_eq!(floods.admitted_count("a"), Some(0));
  }

  #[tokio::test]
  async fn answers_how_many_items_a_flood_has_had_admitted() {
    let floods = Floods::default();
    floods.start("a");
    floods.record("a");
    assert_eq!(floods.admitted("a".into()).await.unwrap(), 1);
  }

  #[tokio::test]
  async fn answers_not_found_for_a_tag_no_flood_started_or_forgotten() {
    let floods = Floods::default();
    floods.start("a");
    for other in 0..64 {
      floods.start(&other.to_string());
    }
    let not_found = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
    let expected = StatusError::new(not_found, "no flood started with that tag, or the server has forgotten it");
    for unknown in ["a", "b"] {
      let Err(HandlerError::Status(error)) = floods.admitted(unknown.into()).await else {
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
    assert_eq!(floods.admitted_count("a"), Some(0));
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
    assert_eq!(floods.admitted_count("a"), None);
  }

  #[test]
  fn refuses_a_count_above_a_thousand() {
    let floods = Floods::default();
    for count in [1_001, u64::MAX] {
      let error = refusal(admit_flood(&floods, "a", count, 1));
      assert_eq!(error, invalid_argument("peer/flood count is above 1000"), "{count}");
    }
    assert_eq!(floods.admitted_count("a"), None);
  }

  #[test]
  fn admits_a_sixty_fifth_tag_and_forgets_the_oldest() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    admit_flood(&floods, "extra", 1, 1).unwrap();
    assert_eq!(floods.admitted_count("extra"), Some(0));
    assert_eq!(floods.admitted_count("0"), None);
    assert_eq!(floods.admitted_count("1"), Some(0));
  }

  #[test]
  fn restarts_a_known_tag_when_the_tags_are_full() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    floods.record("0");
    admit_flood(&floods, "0", 1, 1).unwrap();
    assert_eq!(floods.admitted_count("0"), Some(0));
    assert_eq!(floods.admitted_count("1"), Some(0));
  }

  #[test]
  fn a_restarted_tag_keeps_its_place_in_the_order() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    admit_flood(&floods, "0", 1, 1).unwrap();
    admit_flood(&floods, "extra", 1, 1).unwrap();
    assert_eq!(floods.admitted_count("0"), None);
    assert_eq!(floods.admitted_count("1"), Some(0));
  }

  #[test]
  fn never_holds_more_than_sixty_four_tags() {
    let floods = Floods::default();
    for tag in 0..200 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    let held = (0..200)
      .filter(|tag| floods.admitted_count(&tag.to_string()).is_some())
      .count();
    assert_eq!(held, 64);
    assert_eq!(floods.admitted_count("199"), Some(0));
    assert_eq!(floods.admitted_count("135"), None);
    assert_eq!(floods.admitted_count("136"), Some(0));
  }

  #[test]
  fn refuses_a_bad_size_before_taking_a_tag() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    let error = refusal(admit_flood(&floods, "extra", 1, u64::MAX));
    assert_eq!(error, invalid_argument("peer/flood size is above 65532"));
    assert_eq!(floods.admitted_count("extra"), None);
    assert_eq!(floods.admitted_count("0"), Some(0));
  }

  #[test]
  fn admits_a_tag_of_sixty_four_bytes_and_refuses_one_of_sixty_five() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    let longest = "t".repeat(64);
    admit_flood(&floods, &longest, 1, 1).unwrap();
    assert_eq!(floods.admitted_count(&longest), Some(0));
    assert_eq!(floods.admitted_count("0"), None);
    let too_long = "u".repeat(65);
    let error = refusal(admit_flood(&floods, &too_long, 1, 1));
    assert_eq!(error, invalid_argument("peer/flood tag is longer than 64 bytes"));
    assert_eq!(floods.admitted_count(&too_long), None);
    assert_eq!(floods.admitted_count("1"), Some(0));
    for multi_byte in ["é".repeat(32), "😀".repeat(16)] {
      assert_eq!(multi_byte.len(), 64);
      admit_flood(&floods, &multi_byte, 1, 1).unwrap();
      assert_eq!(floods.admitted_count(&multi_byte), Some(0), "{multi_byte:?}");
    }
    for multi_byte in ["é".repeat(33), format!("{}€", "t".repeat(62))] {
      assert!(multi_byte.len() > 64);
      let error = refusal(admit_flood(&floods, &multi_byte, 1, 1));
      assert_eq!(
        error,
        invalid_argument("peer/flood tag is longer than 64 bytes"),
        "{multi_byte:?}"
      );
      assert_eq!(floods.admitted_count(&multi_byte), None, "{multi_byte:?}");
    }
  }

  #[test]
  fn a_forgotten_tag_started_again_comes_back_at_zero_at_the_back() {
    let floods = Floods::default();
    for tag in 0..64 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    floods.record("0");
    assert_eq!(floods.admitted_count("0"), Some(1));
    admit_flood(&floods, "extra", 1, 1).unwrap();
    assert_eq!(floods.admitted_count("0"), None);
    admit_flood(&floods, "0", 1, 1).unwrap();
    assert_eq!(floods.admitted_count("0"), Some(0));
    assert_eq!(floods.admitted_count("1"), None);
    for tag in 100..163 {
      admit_flood(&floods, &tag.to_string(), 1, 1).unwrap();
    }
    assert_eq!(floods.admitted_count("0"), Some(0));
  }

  fn committed() -> PathBuf {
    PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/manifest/ts-peer.json")
  }

  #[test]
  fn keeps_the_committed_manifest_current() {
    let methods = methods().unwrap();
    let mut declarations = super::Services::new();
    declarations.add(super::PeerService::new(Floods::default())).unwrap();
    declarations.add(super::PeerClient).unwrap();
    if env::var_os("PAVIA_UPDATE_MANIFEST").is_some() {
      manifest::export("ts-peer", &methods, committed()).unwrap();
    }
    let committed = fs::read_to_string(committed()).unwrap_or_default();
    assert_eq!(manifest::render("ts-peer", &declarations).unwrap(), committed);
    assert_eq!(
      pavia_contract::manifest::Manifest::read(&committed)
        .unwrap()
        .fingerprint()
        .unwrap(),
      manifest::fingerprint("ts-peer", &methods).unwrap().bytes()
    );
    assert!(
      manifest::render("ts-peer", &methods).unwrap() == committed,
      "tests/manifest/ts-peer.json is out of date: run PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-server --example ts-peer"
    );
  }
}
