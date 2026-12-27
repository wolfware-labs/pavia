#[derive(pavia_server::contract::Contract)]
pub struct Message;

#[derive(pavia_server::contract::Contract)]
pub struct Page {
  pub count: u32,
  #[pavia(optional)]
  pub next: Option<String>,
}

#[derive(pavia_server::contract::Contract)]
pub struct Pair(pub u32, pub String);

#[derive(pavia_server::contract::Contract)]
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

#[pavia_server::service::service(rename = "mail")]
pub trait Inbox {
  async fn post(&self, message: Message, priority: u32) -> bool;
  async fn forward(
    &self,
    #[pavia(accepts)] source: pavia_server::service::Accepts<Message>,
    #[pavia(yields)] sink: pavia_server::service::Yields<Message>,
  ) -> Result<(), pavia_server::methods::HandlerError>;
}

#[pavia_server::service::client(rename = "mail")]
pub trait Outbox {
  fn receive(message: Message) -> bool;
}
