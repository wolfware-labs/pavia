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

use pavia_server::contract::Contract;
use pavia_server::proto::registry::StatusCode;
use pavia_server::service::ServiceError;

#[derive(Contract, ServiceError)]
#[pavia(open)]
enum SendError {
  #[service_error(msg = "{{limit}} {type} / {max} / {max}", status = INVALID_ARGUMENT)]
  TooLong {
    r#type: String,
    #[pavia(rename = "limit")]
    max: u32,
  },
  #[service_error(status = INVALID_ARGUMENT, msg = "{{missing}}")]
  Empty,
  #[service_error(status = NOT_FOUND, msg = "room {{unknown}}")]
  Missing(String),
  #[pavia(catch_all)]
  Other(String),
}

#[test]
fn derives_public_messages_with_only_the_server_dependency() {
  let error = SendError::TooLong {
    r#type: "text".into(),
    max: 5,
  }
  .into_status();
  assert_eq!(StatusCode::from(error.code()), StatusCode::InvalidArgument);
  assert_eq!(error.msg(), "{limit} text / 5 / 5");
  let empty = SendError::Empty.into_status();
  assert_eq!(StatusCode::from(empty.code()), StatusCode::InvalidArgument);
  assert_eq!(empty.msg(), "{missing}");
  let missing = SendError::Missing("private".into()).into_status();
  assert_eq!(StatusCode::from(missing.code()), StatusCode::NotFound);
  assert_eq!(missing.msg(), "room {unknown}");
  let other = SendError::Other("future".into());
  assert!(matches!(&other, SendError::Other(name) if name == "future"));
  let unknown = other.into_status();
  assert_eq!(StatusCode::from(unknown.code()), StatusCode::Internal);
  assert_eq!(unknown.msg(), "internal error");
}

#[test]
fn uses_both_explicit_paths() {
  use pavia_server as relay;
  #[derive(Contract, ServiceError)]
  #[pavia(crate = "relay::contract")]
  #[service_error(server = "relay")]
  enum Issue {
    #[service_error(status = NOT_FOUND, msg = "missing")]
    Missing,
  }
  let error = Issue::Missing.into_status();
  assert_eq!(StatusCode::from(error.code()), StatusCode::NotFound);
  assert_eq!(error.msg(), "missing");
}
