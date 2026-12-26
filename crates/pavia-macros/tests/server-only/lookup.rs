use derive_server_only::{Inbox, InboxService, Message, OutboxClient};

struct Mailbox;

impl Inbox for Mailbox {
  async fn post(&self, _: Message, priority: u32) -> bool {
    priority > 0
  }

  async fn forward(
    &self,
    mut source: pavia_server::service::Accepts<Message>,
    mut sink: pavia_server::service::Yields<Message>,
  ) -> Result<(), pavia_server::methods::HandlerError> {
    while let Some(message) = source.next().await? {
      sink.send(message).await?;
    }
    Ok(())
  }
}

#[test]
fn registers_both_directions_with_only_the_server_dependency() {
  let mut services = pavia_server::service::Services::new();
  services.add(InboxService::new(Mailbox)).unwrap().add(OutboxClient).unwrap();
  let manifest = pavia_server::manifest::manifest("app", &services).unwrap();
  let [mail] = manifest.services() else { panic!() };
  assert_eq!(mail.server_methods().len(), 2);
  assert_eq!(mail.client_methods().len(), 1);
}

#[test]
fn assembles_services_with_only_the_server_dependency() {
  let services: pavia_server::service::Services = Default::default();
  assert_eq!(
    format!("{services:?}"),
    format!("{:?}", pavia_server::service::Services::new())
  );
}

#[test]
fn finds_contract_through_the_server_reexport() {
  let mut table = pavia_server::contract::TypeTable::new();
  let ty = table.add::<derive_server_only::Message>();
  let types = table.finish().unwrap();
  assert!(types.contains_key("Message"));
  let empty = pavia_server::proto::data::Value::Map(Vec::new());
  let encoded = pavia_server::codec::encode(&ty, &types, &empty, pavia_server::proto::data::Codec::Cbor).unwrap();
  assert_eq!(encoded, [0xa0]);
}
