use std::sync::atomic::{AtomicU32, Ordering};

use pavia_proto::data::Value;
use pavia_server::methods::{HandlerContext, HandlerError, MethodName};
use pavia_server::service::{Accepts, Services, Yields, client, service};
use pavia_server::sessions::CallOptions;
use tokio::sync::Notify;
use tokio::time::{Duration, timeout};

#[service(rename = "abuse")]
trait Abuse {
  async fn hold(&self, #[pavia(yields)] stream: Yields<u32>);
}

#[service(rename = "probe")]
trait Probe {
  async fn value(&self, number: u32) -> u32;
  #[pavia(notify)]
  async fn tell(&self, number: u32);
  async fn seen(&self) -> Result<u32, HandlerError>;
  async fn pair(&self, #[pavia(yields)] items: Yields<u32>) -> Result<(), HandlerError>;
  async fn upload(&self, #[pavia(accepts)] items: Accepts<u32>) -> Result<u32, HandlerError>;
  async fn echo(
    &self,
    #[pavia(accepts)] items: Accepts<u32>,
    #[pavia(yields)] replies: Yields<u32>,
  ) -> Result<(), HandlerError>;
  async fn wait(&self) -> u32;
  async fn ask(&self, #[pavia(context)] context: HandlerContext, prompt: String) -> Result<bool, HandlerError>;
}

#[client(rename = "callback")]
trait Callback {
  fn confirm(prompt: String) -> bool;
}

#[derive(Default)]
struct Fixture {
  number: AtomicU32,
  arrived: Notify,
}

impl Probe for Fixture {
  async fn value(&self, number: u32) -> u32 {
    number
  }

  async fn tell(&self, number: u32) {
    self.number.store(number, Ordering::Release);
    self.arrived.notify_one();
  }

  async fn seen(&self) -> Result<u32, HandlerError> {
    timeout(Duration::from_secs(2), self.arrived.notified())
      .await
      .map_err(|_| HandlerError::unexpected("notification did not arrive"))?;
    Ok(self.number.load(Ordering::Acquire))
  }

  async fn pair(&self, mut items: Yields<u32>) -> Result<(), HandlerError> {
    items.send(1).await?;
    items.send(2).await?;
    Ok(())
  }

  async fn upload(&self, mut items: Accepts<u32>) -> Result<u32, HandlerError> {
    let mut count = 0;
    while items.next().await?.is_some() {
      count += 1;
    }
    Ok(count)
  }

  async fn echo(&self, mut items: Accepts<u32>, mut replies: Yields<u32>) -> Result<(), HandlerError> {
    while let Some(item) = items.next().await? {
      replies.send(item).await?;
    }
    Ok(())
  }

  async fn wait(&self) -> u32 {
    std::future::pending().await
  }

  async fn ask(&self, context: HandlerContext, prompt: String) -> Result<bool, HandlerError> {
    let method = MethodName::parse("callback/confirm").unwrap();
    let answer = context
      .call(&method, vec![Value::Text(prompt)], CallOptions::default())
      .await
      .map_err(HandlerError::unexpected)?;
    match answer {
      Value::Bool(value) => Ok(value),
      _ => Err(HandlerError::unexpected("expected a boolean confirmation")),
    }
  }
}

impl Abuse for Fixture {
  async fn hold(&self, _stream: Yields<u32>) {
    std::future::pending().await
  }
}

pub fn services() -> Services {
  let mut methods = Services::new();
  methods.add(AbuseService::new(Fixture::default())).unwrap();
  methods.add(ProbeService::new(Fixture::default())).unwrap();
  methods.add(CallbackClient).unwrap();
  methods
}
