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

use std::sync::Arc;
use std::time::{Duration, Instant};

mod browser;

use anyhow::Context;
use pavia_server::__private::{Accepts, Handler, MethodEntry, Yields, register_client_method, register_server_method};
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::codec::to_value;
use pavia_server::contract::{Contract, ContractValue};
use pavia_server::methods::{HandlerContext, HandlerError, MethodName, StatusError};
use pavia_server::proto::data::Value;
use pavia_server::proto::error::ErrorStatus;
use pavia_server::proto::registry::StatusCode;
use pavia_server::proto::session::Config as SessionConfig;
use pavia_server::proto::stream::Shape;
use pavia_server::service::Services;
use pavia_server::session;
use pavia_server::sessions::{CallOptions, Registry};
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::net::TcpListener;

const MAX_NAME_CHARS: u32 = 40;

#[derive(Debug, Contract)]
enum NameError {
  Empty,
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

fn output(value: &impl ContractValue) -> Result<Value, HandlerError> {
  to_value(value).map_err(HandlerError::unexpected)
}

fn refusal(error: NameError) -> HandlerError {
  let message = match error {
    NameError::Empty => "the name is empty".to_owned(),
    NameError::TooLong { max } => format!("the name is longer than {max} characters"),
  };
  match output(&error) {
    Ok(detail) => invalid_argument(message).with_detail(detail).into(),
    Err(failure) => failure,
  }
}

fn invalid_argument(message: String) -> StatusError {
  let invalid = ErrorStatus::try_from(StatusCode::InvalidArgument).expect("INVALID_ARGUMENT is an error status");
  StatusError::new(invalid, message)
}

async fn hello(arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let [Value::Text(name)] = arguments.as_slice() else {
    return Err(HandlerError::unexpected("greeting/hello takes one string"));
  };
  let name = check_name(name).map_err(refusal)?;
  Ok(Value::Text(format!("Hello, {name}!")))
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

async fn readings(_: HandlerContext, mut yields: Yields, _: Vec<Value>) -> Result<(), HandlerError> {
  let mut ticker = tokio::time::interval(TICK);
  for tick in 0..MAX_READINGS {
    ticker.tick().await;
    yields.send(output(&reading(tick))?).await?;
  }
  Ok(())
}

const MAX_LINE_CHARS: usize = 500;

fn check_line(line: &str) -> Result<(), HandlerError> {
  if line.chars().nth(MAX_LINE_CHARS).is_some() {
    return Err(invalid_argument(format!("the line is longer than {MAX_LINE_CHARS} characters")).into());
  }
  Ok(())
}

async fn echo(_: HandlerContext, mut yields: Yields, mut accepts: Accepts, _: Vec<Value>) -> Result<(), HandlerError> {
  while let Some(item) = accepts.next().await? {
    let Value::Text(line) = &item else {
      return Err(HandlerError::unexpected("chat/echo takes strings"));
    };
    check_line(line)?;
    yields.send(item).await?;
  }
  Ok(())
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

fn method(name: &str) -> MethodName {
  MethodName::parse(name).expect("a valid method name")
}

async fn request(confirm_within: Duration, context: HandlerContext, _: Vec<Value>) -> Result<Value, HandlerError> {
  let asked = Instant::now();
  let question = vec![Value::Text(QUESTION.to_owned())];
  let options = CallOptions::default().with_deadline(confirm_within);
  let answer = context.call(&method("callback/confirm"), question, options).await;
  if !matches!(answer, Ok(Value::Bool(true))) {
    return Ok(Value::Bool(false));
  }
  let told = vec![Value::Text(notice(asked.elapsed()))];
  let sent = context.notify(&method("callback/notice"), told).await;
  Ok(Value::Bool(matches!(sent, Ok(true))))
}

fn methods(confirm_within: Duration) -> anyhow::Result<Services> {
  let mut methods = Services::new();
  register_server_method(
    &mut methods,
    "greeting/hello",
    MethodEntry::call(Handler::fallible(1, hello))
      .param::<String>("name")
      .returns::<String>()
      .error::<NameError>(),
  )?;
  register_server_method(
    &mut methods,
    "dashboard/readings",
    MethodEntry::call(Handler::server_stream(0, readings))
      .with_shape(Shape::ServerStream)
      .yields::<Reading>(),
  )?;
  register_server_method(
    &mut methods,
    "chat/echo",
    MethodEntry::call(Handler::bidi(0, echo))
      .with_shape(Shape::Bidirectional)
      .accepts::<String>()
      .yields::<String>(),
  )?;
  register_server_method(
    &mut methods,
    "callback/request",
    MethodEntry::call(Handler::with_context(0, move |context, arguments| {
      request(confirm_within, context, arguments)
    }))
    .returns::<bool>(),
  )?;
  register_client_method(
    &mut methods,
    "callback/confirm",
    MethodEntry::call(()).param::<String>("question").returns::<bool>(),
  )?;
  register_client_method(
    &mut methods,
    "callback/notice",
    MethodEntry::notify(()).param::<String>("text"),
  )?;
  Ok(methods)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let config = SessionConfig::default();
  let confirm_within = confirm_deadline(std::env::var(CONFIRM_DEADLINE_ENV).ok().as_deref(), config.max_deadline)?;
  let config = config.validate()?;
  let methods = Arc::new(methods(confirm_within)?);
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
  use std::num::{IntErrorKind, ParseIntError};
  use std::path::PathBuf;
  use std::time::Duration;
  use std::{env, fs};

  use pavia_server::contract::Timestamp;
  use pavia_server::manifest;
  use pavia_server::methods::{HandlerError, StatusError};
  use pavia_server::proto::data::Value;

  use super::{
    CONFIRM_DEADLINE, MAX_READINGS, NameError, Reading, check_line, check_name, confirm_deadline, hello, invalid_argument,
    methods, notice, output, reading, refusal,
  };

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

  fn status(error: HandlerError) -> StatusError {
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
    assert_eq!(output(&NameError::Empty).unwrap(), text("Empty"));
  }

  #[test]
  fn writes_a_struct_variant_as_a_single_entry_map() {
    let expected = Value::Map(vec![(text("TooLong"), Value::Map(vec![(text("max"), Value::Unsigned(40))]))]);
    assert_eq!(output(&NameError::TooLong { max: 40 }).unwrap(), expected);
  }

  #[test]
  fn refuses_an_empty_name_with_its_variant_as_the_detail() {
    assert_eq!(
      status(refusal(NameError::Empty)),
      invalid_argument("the name is empty".to_owned()).with_detail(text("Empty"))
    );
  }

  #[test]
  fn refuses_a_long_name_with_the_limit_as_the_detail() {
    let detail = Value::Map(vec![(text("TooLong"), Value::Map(vec![(text("max"), Value::Unsigned(40))]))]);
    assert_eq!(
      status(refusal(NameError::TooLong { max: 40 })),
      invalid_argument("the name is longer than 40 characters".to_owned()).with_detail(detail)
    );
  }

  #[tokio::test]
  async fn greets_a_name() {
    assert_eq!(hello(vec![text("Ana")]).await.unwrap(), text("Hello, Ana!"));
  }

  #[tokio::test]
  async fn greets_the_trimmed_name() {
    assert_eq!(hello(vec![text("  Ana ")]).await.unwrap(), text("Hello, Ana!"));
  }

  #[tokio::test]
  async fn refuses_to_greet_nobody() {
    let error = status(hello(vec![text(" ")]).await.unwrap_err());
    assert_eq!(error, status(refusal(NameError::Empty)));
  }

  #[tokio::test]
  async fn malformed_greeting_arguments_are_unexpected() {
    assert!(matches!(hello(vec![Value::Null]).await, Err(HandlerError::Unexpected(_))));
  }

  #[test]
  fn conversion_errors_are_unexpected() {
    let invalid = Timestamp::from_unix_millis(i64::MAX);
    assert!(matches!(output(&invalid), Err(HandlerError::Unexpected(_))));
  }

  fn wire_reading(tick: u32) -> Value {
    let sample: Reading = reading(tick);
    output(&sample).unwrap()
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
    assert!(
      manifest::render("demo", &methods).unwrap() == committed,
      "tests/manifest/demo.json is out of date: run PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-server --example demo"
    );
  }
}
