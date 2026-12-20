//! Publish readings to every tab from a background task.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use pavia_contract::Contract;
use pavia_examples::{EndpointParts, Session};
use pavia_proto::data::Value;
use pavia_server::__private::{MethodEntry, register_client_method};
use pavia_server::auth::Permissive;
use pavia_server::methods::{EndpointContext, MethodName};
use pavia_server::service::Services;
use pavia_server::sessions::{Registry, Target};
use pavia_server::websocket::Transport;

const TICK: Duration = Duration::from_millis(500);
const METHOD: &str = "dashboard/reading";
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

impl From<Reading> for Value {
  fn from(reading: Reading) -> Self {
    Self::Map(vec![
      (Self::Text("tick".into()), Self::Unsigned(reading.tick.into())),
      (Self::Text("value".into()), Self::Unsigned(reading.value.into())),
    ])
  }
}

async fn publish_readings(context: EndpointContext) -> anyhow::Result<()> {
  let method = MethodName::parse(METHOD)?;
  let all = Target::all();
  publish(async move |sample| {
    context.notify(&all, &method, vec![sample.into()]).await?;
    Ok(())
  })
  .await
}

async fn publish(mut send: impl AsyncFnMut(Reading) -> anyhow::Result<()>) -> anyhow::Result<()> {
  let mut interval = tokio::time::interval(TICK);
  let mut tick = 0;
  loop {
    let scheduled = interval.tick().await;
    send(reading(tick)).await?;
    if scheduled.elapsed() >= TICK {
      interval.reset();
    }
    tick = tick.wrapping_add(1);
  }
}

fn methods() -> anyhow::Result<Services> {
  let mut methods = Services::new();
  register_client_method(&mut methods, METHOD, MethodEntry::notify(()).param::<Reading>("reading"))?;
  Ok(methods)
}

fn endpoint(
  sessions: Registry,
  methods: Arc<Services>,
) -> anyhow::Result<EndpointParts<impl Fn(Transport) -> Session + Clone>> {
  pavia_examples::endpoint("dashboard", sessions, methods, Permissive)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let dir = std::env::args_os()
    .nth(1)
    .context("pass the folder containing the built dashboard page")?;
  let sessions = Registry::new();
  let methods = Arc::new(methods()?);
  let (config, handler) = endpoint(sessions.clone(), Arc::clone(&methods))?;
  let context = EndpointContext::new(sessions, &methods, &config);
  let publisher = tokio::spawn(publish_readings(context));
  tokio::select! {
    result = publisher => result?,
    result = pavia_examples::run((config, handler), Path::new(&dir)) => result,
  }
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests {
  use std::sync::Arc;
  use std::time::Duration;

  use pavia_examples::keep_current;
  use pavia_proto::data::Value;
  use pavia_server::sessions::Registry;
  use tokio::time::{Instant, advance, timeout};

  use super::{endpoint, methods, publish, reading};

  #[tokio::test(start_paused = true)]
  async fn waits_a_full_tick_after_a_stalled_send() {
    for (send_ms, next_ms) in [(0, 500), (300, 500), (500, 1000), (5000, 5500)] {
      let start = Instant::now();
      let mut sent = Vec::new();
      let result = timeout(
        Duration::from_millis(next_ms + 250),
        publish(async |sample| {
          sent.push((sample.tick, start.elapsed()));
          if sample.tick == 0 {
            advance(Duration::from_millis(send_ms)).await;
          }
          Ok(())
        }),
      )
      .await;
      assert!(result.is_err());
      assert_eq!(
        sent,
        [(0, Duration::ZERO), (1, Duration::from_millis(next_ms))],
        "first send took {send_ms} ms"
      );
    }
  }

  #[test]
  fn turns_at_the_peak_and_returns_to_the_floor() {
    for (tick, value) in [(0, 10), (20, 90), (21, 86), (39, 14), (40, 10)] {
      let sample = reading(tick);
      assert_eq!((sample.tick, sample.value), (tick, value));
    }
  }

  #[test]
  fn keeps_the_tick_and_bounds_each_value_across_periods() {
    for tick in (0..120).chain([u32::MAX]) {
      let sample = reading(tick);
      assert_eq!(sample.tick, tick);
      assert!((10..=90).contains(&sample.value));
    }
  }

  #[test]
  fn sends_the_tick_and_value_under_their_contract_names() {
    assert_eq!(
      Value::from(reading(21)),
      Value::Map(vec![
        (Value::Text("tick".into()), Value::Unsigned(21)),
        (Value::Text("value".into()), Value::Unsigned(86)),
      ])
    );
  }

  #[test]
  fn keeps_the_committed_manifest_current() {
    keep_current("dashboard", &methods().unwrap());
  }

  #[tokio::test]
  async fn serves_the_dashboard_contract() {
    let methods = Arc::new(methods().unwrap());
    let server = endpoint(Registry::new(), Arc::clone(&methods)).unwrap();
    super::support::assert_contract("dashboard", server, &methods).await;
  }
}
