//! The server of the demo page (`clients/typescript/packages/demo`, started by `scripts/demo.sh`): a WebSocket
//! endpoint at `/rt`, one service for each panel of the page, read from the top down.
//!
//! `greeting/hello(name: string) -> string` answers `Hello, <name>!`. It refuses an empty name and a name of more
//! than 40 characters with INVALID_ARGUMENT, and carries the reason as the typed detail `NameError` (§8.4, §12.3),
//! which the generated client turns into an error a page can read.
//!
//! `dashboard/readings() -> stream Reading` is a server stream: it yields one `Reading { tick, value }` every
//! 300 ms, `value` a triangle wave between 10 and 90 that repeats every 40 ticks, and ends by itself after 1000
//! readings (5 minutes). The client's CANCEL stops it, and the server answers the call ERROR CANCELLED (§8.5).
//!
//! `chat/echo(stream string) -> stream string` is a bidirectional stream: it sends back each line it takes and
//! ends when the caller does. A line of more than 500 characters ends the call with INVALID_ARGUMENT.
//!
//! `callback/request() -> bool` is the flow of server calls and notifications, on the caller's own session. The server
//! calls the caller's client method `callback/confirm(question: string) -> bool` and waits up to 30 seconds. On `true`
//! it sends the caller the notification `callback/notice(text: string)`, which says how long the answer took, and
//! answers `true` when the notification was queued. It answers `false`, and sends nothing, when the caller answers
//! `false`, when the confirm fails, and when it times out.
//!
//! The wait for the confirm is 30 seconds unless `PAVIA_DEMO_CONFIRM_MS` holds another number of milliseconds, which
//! the page's browser specs use to test the timeout without waiting for it.
//! The wait must be a whole number of milliseconds above 0. The server requires at least one second between
//! the wait and its `max_deadline` (60,000 milliseconds by default) so the confirm can time out before the enclosing call.
//!
//! It listens on `PAVIA_ADDR` (default `127.0.0.1:0`) and prints `listening ws://<addr>/rt` once it accepts
//! connections.
//!
//! ```sh
//! cargo run -p pavia-server --example demo
//! ```

use std::time::{Duration, Instant};

mod browser;

use anyhow::Context;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::contract::Contract;
use pavia_server::methods::{HandlerContext, HandlerError, StatusError};
use pavia_server::proto::error::ErrorStatus;
use pavia_server::proto::registry::StatusCode;
use pavia_server::proto::session::Config as SessionConfig;
use pavia_server::service::{Accepts, ServiceError, Services, Yields, client, service};
use pavia_server::sessions::CallOptions;
use pavia_server::websocket::{Config, Endpoint};
use tokio::net::TcpListener;

const MAX_NAME_CHARS: u32 = 40;

#[derive(Debug, PartialEq, Eq, Contract, ServiceError)]
enum NameError {
  #[service_error(status = InvalidArgument, msg = "the name is empty")]
  Empty,
  #[service_error(status = InvalidArgument, msg = "the name is longer than {max} characters")]
  TooLong { max: u32 },
}

fn check_name(name: &str) -> Result<&str, NameError> {
  let name = name.trim();
  if name.is_empty() {
    return Err(NameError::Empty);
  }
  if name.chars().nth(MAX_NAME_CHARS as usize).is_some() {
    return Err(NameError::TooLong { max: MAX_NAME_CHARS });
  }
  Ok(name)
}

fn invalid_argument(message: String) -> StatusError {
  let invalid = ErrorStatus::try_from(StatusCode::InvalidArgument).expect("INVALID_ARGUMENT is an error status");
  StatusError::new(invalid, message)
}

#[service(rename = "greeting")]
trait Greeting {
  async fn hello(&self, name: String) -> Result<String, NameError>;
}

struct Greeter;

impl Greeting for Greeter {
  async fn hello(&self, name: String) -> Result<String, NameError> {
    let name = check_name(&name)?;
    Ok(format!("Hello, {name}!"))
  }
}

const TICK: Duration = Duration::from_millis(300);
const MAX_READINGS: u32 = 1000;
const WAVE_PERIOD: u32 = 40;
const WAVE_FLOOR: u32 = 10;
const WAVE_STEP: u32 = 4;

#[derive(Debug, Contract)]
struct Reading {
  tick: u32,
  value: u32,
}

fn reading(tick: u32) -> Reading {
  let phase = tick % WAVE_PERIOD;
  let height = phase.min(WAVE_PERIOD - phase);
  Reading {
    tick,
    value: WAVE_FLOOR + height * WAVE_STEP,
  }
}

#[service(rename = "dashboard")]
trait Dashboard {
  async fn readings(&self, #[pavia(yields)] samples: Yields<Reading>) -> Result<(), HandlerError>;
}

struct Wave;

impl Dashboard for Wave {
  async fn readings(&self, mut samples: Yields<Reading>) -> Result<(), HandlerError> {
    let mut ticker = tokio::time::interval(TICK);
    for tick in 0..MAX_READINGS {
      ticker.tick().await;
      samples.send(reading(tick)).await?;
    }
    Ok(())
  }
}

const MAX_LINE_CHARS: usize = 500;

fn check_line(line: &str) -> Result<(), HandlerError> {
  if line.chars().nth(MAX_LINE_CHARS).is_some() {
    return Err(invalid_argument(format!("the line is longer than {MAX_LINE_CHARS} characters")).into());
  }
  Ok(())
}

#[service(rename = "chat")]
trait Chat {
  async fn echo(
    &self,
    #[pavia(accepts)] lines: Accepts<String>,
    #[pavia(yields)] replies: Yields<String>,
  ) -> Result<(), HandlerError>;
}

struct Echo;

impl Chat for Echo {
  async fn echo(&self, mut lines: Accepts<String>, mut replies: Yields<String>) -> Result<(), HandlerError> {
    while let Some(line) = lines.next().await? {
      check_line(&line)?;
      replies.send(line).await?;
    }
    Ok(())
  }
}

const CONFIRM_DEADLINE: Duration = Duration::from_secs(30);
const CONFIRM_DEADLINE_ENV: &str = "PAVIA_DEMO_CONFIRM_MS";
const QUESTION: &str = "May I send you a notification?";

fn confirm_deadline(setting: Option<&str>, max: Option<Duration>) -> anyhow::Result<Duration> {
  let wait = match setting {
    None => CONFIRM_DEADLINE,
    Some(text) => {
      let milliseconds: u64 = text
        .trim()
        .parse()
        .with_context(|| format!("{CONFIRM_DEADLINE_ENV} is {text:?}, not a whole number of milliseconds"))?;
      anyhow::ensure!(
        milliseconds > 0,
        "{CONFIRM_DEADLINE_ENV} is {text:?}, not above 0 milliseconds"
      );
      Duration::from_millis(milliseconds)
    }
  };
  if let Some(max) = max {
    anyhow::ensure!(
      wait + Duration::from_secs(1) <= max,
      "{CONFIRM_DEADLINE_ENV} ({} ms) must leave at least 1000 ms before the server's max_deadline of {} ms",
      wait.as_millis(),
      max.as_millis()
    );
  }
  Ok(wait)
}

fn notice(waited: Duration) -> String {
  format!("You answered yes after {} ms.", waited.as_millis())
}

#[client(rename = "callback")]
trait Dialog {
  fn confirm(question: String) -> bool;
  #[pavia(notify)]
  fn notice(text: String);
}

#[service(rename = "callback")]
trait Callback {
  async fn request(&self, #[pavia(context)] context: HandlerContext) -> bool;
}

struct Callbacks {
  confirm_within: Duration,
}

impl Callback for Callbacks {
  async fn request(&self, context: HandlerContext) -> bool {
    let asked = Instant::now();
    let client = DialogClient::to(context.calling_session());
    let options = CallOptions::default().with_deadline(self.confirm_within);
    let answer = client.confirm(QUESTION.to_owned(), options).await;
    if !matches!(answer, Ok(true)) {
      return false;
    }
    matches!(client.notice(notice(asked.elapsed())).await, Ok(true))
  }
}

fn methods(confirm_within: Duration) -> anyhow::Result<Services> {
  let mut methods = Services::new();
  methods
    .add(GreetingService::new(Greeter))?
    .add(DashboardService::new(Wave))?
    .add(ChatService::new(Echo))?
    .add(CallbackService::new(Callbacks { confirm_within }))?
    .add(DialogClient)?;
  Ok(methods)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let config = SessionConfig::default();
  let confirm_within = confirm_deadline(std::env::var(CONFIRM_DEADLINE_ENV).ok().as_deref(), config.max_deadline)?;
  let config = config.validate()?;
  let addr = std::env::var("PAVIA_ADDR").unwrap_or_else(|_| "127.0.0.1:0".to_owned());
  let listener = TcpListener::bind(&addr).await?;
  let address = listener.local_addr()?;
  let config = Config::new("/rt", &config).with_origins(browser::origins(address));
  let endpoint = Endpoint::serving(config, methods(confirm_within)?, Permissive, AllowAll);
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
  use std::num::{IntErrorKind, ParseIntError};
  use std::path::PathBuf;
  use std::time::Duration;
  use std::{env, fs};

  use pavia_server::codec::to_value;
  use pavia_server::manifest;
  use pavia_server::methods::{HandlerError, StatusError};
  use pavia_server::proto::data::Value;
  use pavia_server::service::ServiceError;

  use super::{
    CONFIRM_DEADLINE, Greeter, Greeting, MAX_READINGS, NameError, Reading, check_line, check_name, confirm_deadline,
    invalid_argument, methods, notice, reading,
  };

  #[tokio::test]
  async fn refuses_a_different_client_with_the_same_wire_names() {
    #[pavia_server::service::client(rename = "callback")]
    trait Other {
      fn confirm(question: String) -> bool;
      #[pavia(notify)]
      fn notice(text: String);
    }

    let mut services = super::Services::new();
    services
      .add(super::CallbackService::new(super::Callbacks {
        confirm_within: super::CONFIRM_DEADLINE,
      }))
      .unwrap()
      .add(OtherClient)
      .unwrap();
    let response = super::support::invoke(services, "callback/request", vec![]).await;
    assert_eq!((response.stream, response.frame_type), (2, 0x13));
    assert_eq!(response.data, [0xf4]);
  }

  #[test]
  fn trims_a_name() {
    assert_eq!(check_name("  Ana ").unwrap(), "Ana");
  }

  #[test]
  fn refuses_a_name_of_only_whitespace() {
    for name in ["", " ", "\t \n"] {
      assert!(matches!(check_name(name), Err(NameError::Empty)), "{name:?}");
    }
  }

  #[test]
  fn admits_forty_characters_and_refuses_forty_one() {
    for character in ["a", "é"] {
      assert_eq!(
        check_name(&character.repeat(40)).unwrap(),
        character.repeat(40),
        "{character}"
      );
      assert!(
        matches!(check_name(&character.repeat(41)), Err(NameError::TooLong { max: 40 })),
        "{character}"
      );
    }
  }

  #[test]
  fn counts_the_characters_of_the_trimmed_name() {
    assert!(check_name(&format!("  {}  ", "é".repeat(40))).is_ok());
  }

  fn status<D>(error: HandlerError<D>) -> StatusError<D> {
    let HandlerError::Status(error) = error else {
      panic!("expected a deliberate error");
    };
    error
  }

  fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
  }

  #[test]
  fn writes_a_unit_variant_as_its_name() {
    assert_eq!(to_value(&NameError::Empty).unwrap(), text("Empty"));
  }

  #[test]
  fn writes_a_struct_variant_as_a_single_entry_map() {
    let expected = Value::Map(vec![(text("TooLong"), Value::Map(vec![(text("max"), Value::Unsigned(40))]))]);
    assert_eq!(to_value(&NameError::TooLong { max: 40 }).unwrap(), expected);
  }

  #[test]
  fn refuses_an_empty_name_with_its_variant_as_the_detail() {
    assert_eq!(
      NameError::Empty.into_status(),
      invalid_argument("the name is empty".to_owned()).with_detail(NameError::Empty)
    );
  }

  #[test]
  fn refuses_a_long_name_with_the_limit_as_the_detail() {
    assert_eq!(
      NameError::TooLong { max: 40 }.into_status(),
      invalid_argument("the name is longer than 40 characters".to_owned()).with_detail(NameError::TooLong { max: 40 })
    );
  }

  #[tokio::test]
  async fn greets_a_name() {
    assert_eq!(Greeter.hello("Ana".into()).await.unwrap(), "Hello, Ana!");
  }

  #[tokio::test]
  async fn greets_the_trimmed_name() {
    assert_eq!(Greeter.hello("  Ana ".into()).await.unwrap(), "Hello, Ana!");
  }

  #[tokio::test]
  async fn refuses_to_greet_nobody() {
    let result: Result<String, NameError> = Greeter.hello(" ".into()).await;
    assert_eq!(result, Err(NameError::Empty));
  }

  #[tokio::test]
  async fn rejects_long_names_with_the_declared_limit() {
    let error = Greeter.hello("x".repeat(41)).await.unwrap_err();
    assert_eq!(error, NameError::TooLong { max: 40 });
  }

  #[test]
  fn registers_both_directions_of_the_callback_service() {
    let confirm_within = Duration::from_millis(125);
    let callback = super::Callbacks { confirm_within };
    let mut services = super::Services::new();
    services
      .add(super::CallbackService::new(callback))
      .unwrap()
      .add(super::DialogClient)
      .unwrap();
    let manifest = manifest::manifest("demo", &services).unwrap();
    let [callback] = manifest.services() else { panic!() };
    assert_eq!(callback.server_methods().len(), 1);
    assert_eq!(callback.client_methods().len(), 2);
  }

  fn wire_reading(tick: u32) -> Value {
    let sample: Reading = reading(tick);
    to_value(&sample).unwrap()
  }

  fn expected_reading(tick: u64, value: u64) -> Value {
    Value::Map(vec![
      (text("tick"), Value::Unsigned(tick)),
      (text("value"), Value::Unsigned(value)),
    ])
  }

  #[test]
  fn starts_the_wave_at_its_floor() {
    assert_eq!(wire_reading(0), expected_reading(0, 10));
  }

  #[test]
  fn raises_the_wave_with_each_tick() {
    assert_eq!(wire_reading(1), expected_reading(1, 14));
    assert_eq!(wire_reading(20), expected_reading(20, 90));
  }

  #[test]
  fn brings_the_wave_back_down_after_its_peak() {
    assert_eq!(wire_reading(21), expected_reading(21, 86));
    assert_eq!(wire_reading(40), expected_reading(40, 10));
  }

  #[test]
  fn keeps_every_reading_between_ten_and_ninety() {
    for tick in 0..MAX_READINGS {
      let sample = reading(tick);
      assert_eq!(sample.tick, tick);
      assert!((10..=90).contains(&sample.value), "tick {tick}: {}", sample.value);
    }
  }

  #[test]
  fn ends_after_a_thousand_readings() {
    assert_eq!(MAX_READINGS, 1000);
    assert_eq!(wire_reading(MAX_READINGS - 1), expected_reading(999, 14));
  }

  #[test]
  fn admits_a_line_of_five_hundred_characters() {
    for character in ["a", "é"] {
      assert!(check_line(&character.repeat(500)).is_ok(), "{character}");
    }
  }

  #[test]
  fn refuses_a_line_of_five_hundred_and_one_characters() {
    for character in ["a", "é"] {
      let error = status(check_line(&character.repeat(501)).unwrap_err());
      assert_eq!(
        error,
        invalid_argument("the line is longer than 500 characters".to_owned()),
        "{character}"
      );
    }
  }

  #[test]
  fn admits_an_empty_line() {
    assert!(check_line("").is_ok());
  }

  #[test]
  fn waits_thirty_seconds_for_the_confirm_unless_told_otherwise() {
    assert_eq!(
      confirm_deadline(None, Some(Duration::from_secs(60))).unwrap(),
      Duration::from_secs(30)
    );
    assert!(confirm_deadline(None, Some(Duration::from_secs(31))).is_ok());
    assert!(confirm_deadline(None, Some(Duration::from_millis(30_999))).is_err());
  }

  #[test]
  fn reads_the_confirm_deadline_in_milliseconds() {
    assert_eq!(
      confirm_deadline(Some("2000"), Some(Duration::from_secs(60))).unwrap(),
      Duration::from_secs(2)
    );
    assert_eq!(
      confirm_deadline(Some(" 250 "), Some(Duration::from_secs(60))).unwrap(),
      Duration::from_millis(250)
    );
  }

  #[test]
  fn refuses_a_confirm_deadline_that_is_not_a_number() {
    for (text, kind) in [
      ("soon", IntErrorKind::InvalidDigit),
      ("", IntErrorKind::Empty),
      ("-5", IntErrorKind::InvalidDigit),
    ] {
      let error = confirm_deadline(Some(text), Some(Duration::from_secs(60))).unwrap_err();
      assert_eq!(
        error.to_string(),
        format!("PAVIA_DEMO_CONFIRM_MS is {text:?}, not a whole number of milliseconds"),
        "{text:?}"
      );
      let cause = error.downcast_ref::<ParseIntError>().expect("the cause is a ParseIntError");
      assert_eq!(cause.kind(), &kind, "{text:?}");
    }
  }

  #[test]
  fn refuses_a_confirm_deadline_of_zero() {
    for text in ["0", " 0 "] {
      let error = confirm_deadline(Some(text), Some(Duration::from_secs(60))).unwrap_err();
      assert_eq!(
        format!("{error:#}"),
        format!("PAVIA_DEMO_CONFIRM_MS is {text:?}, not above 0 milliseconds"),
        "{text:?}"
      );
    }
  }

  #[test]
  fn refuses_a_confirm_wait_too_close_to_the_inbound_maximum() {
    let max = Some(Duration::from_secs(60));
    for text in ["59999", "60000", "60001"] {
      let error = confirm_deadline(Some(text), max).unwrap_err();
      assert_eq!(
        error.to_string(),
        format!("PAVIA_DEMO_CONFIRM_MS ({text} ms) must leave at least 1000 ms before the server's max_deadline of 60000 ms")
      );
    }
    assert_eq!(confirm_deadline(Some("60000"), None).unwrap(), Duration::from_secs(60));
    assert!(confirm_deadline(Some("100"), Some(Duration::from_millis(100))).is_err());
  }

  #[test]
  fn leaves_one_second_between_the_confirm_and_call_deadlines() {
    let max = Some(Duration::from_secs(60));
    assert_eq!(confirm_deadline(Some("59000"), max).unwrap(), Duration::from_secs(59));
    assert!(confirm_deadline(Some("59001"), max).is_err());
  }

  #[test]
  fn tells_the_visitor_how_long_the_answer_took() {
    assert_eq!(notice(Duration::from_millis(1234)), "You answered yes after 1234 ms.");
  }

  fn committed() -> PathBuf {
    PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/manifest/demo.json")
  }

  #[test]
  fn keeps_the_committed_manifest_current() {
    let methods = methods(CONFIRM_DEADLINE).unwrap();
    if env::var_os("PAVIA_UPDATE_MANIFEST").is_some() {
      manifest::export("demo", &methods, committed()).unwrap();
    }
    let committed = fs::read_to_string(committed()).unwrap_or_default();
    let expected = pavia_server::contract::manifest::Manifest::read(&committed).unwrap();
    assert_eq!(
      manifest::fingerprint("demo", &methods).unwrap().bytes(),
      expected.fingerprint().unwrap()
    );
    assert!(
      manifest::render("demo", &methods).unwrap() == committed,
      "tests/manifest/demo.json is out of date: run PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-server --example demo"
    );
  }
}
