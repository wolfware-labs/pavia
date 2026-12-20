use endpoint::service::{client, service};

#[derive(endpoint::contract::Contract)]
pub struct Message(String);

#[service]
pub trait Relay {
  async fn send(&self, message: Message, urgent: bool) -> Result<(), endpoint::methods::HandlerError>;
}

#[client]
pub trait Callback {
  #[pavia(notify)]
  fn receive(message: Message);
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
