use endpoint::service::{ServiceError, client, service};

#[derive(endpoint::contract::Contract, ServiceError)]
pub enum DeliveryError {
  #[service_error(status = NOT_FOUND, msg = "unknown recipient")]
  Missing,
}

#[test]
fn derives_errors_through_a_renamed_dependency() {
  let error = DeliveryError::Missing.into_status();
  assert_eq!(
    endpoint::proto::registry::StatusCode::from(error.code()),
    endpoint::proto::registry::StatusCode::NotFound
  );
  assert_eq!(error.msg(), "unknown recipient");
}

#[derive(endpoint::contract::Contract)]
pub struct Message(String);

#[derive(endpoint::contract::Contract)]
pub struct Page {
  pub count: u32,
  #[pavia(optional)]
  pub next: Option<String>,
}

#[derive(endpoint::contract::Contract)]
pub struct Pair(pub u32, pub String);

#[derive(endpoint::contract::Contract)]
#[pavia(open)]
pub enum Event {
  Empty,
  Text(String),
  Pair(u32, u32),
  Moved {
    from: u32,
    to: u32,
  },
  #[pavia(catch_all)]
  Other(String),
}

#[service]
pub trait Relay {
  async fn send(&self, message: Message, urgent: bool) -> Result<(), endpoint::methods::HandlerError>;
}

#[client]
pub trait Callback {
  #[pavia(notify)]
  fn receive(message: Message);
  fn lookup(id: u64) -> Result<Message, String>;
}

#[test]
fn registers_both_sides_through_a_renamed_dependency() {
  struct Server;

  impl Relay for Server {
    async fn send(&self, _: Message, _: bool) -> Result<(), endpoint::methods::HandlerError> {
      Ok(())
    }
  }

  let mut services = endpoint::service::Services::new();
  services.add(RelayService::new(Server)).unwrap().add(CallbackClient).unwrap();
  endpoint::manifest::render("relay", &services).unwrap();
}
