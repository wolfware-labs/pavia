#[derive(pavia_server::contract::Contract)]
pub struct Message;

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
