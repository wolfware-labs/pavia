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
