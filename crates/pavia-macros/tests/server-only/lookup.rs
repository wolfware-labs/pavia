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
  table.add::<derive_server_only::Message>();
  assert!(table.finish().unwrap().contains_key("Message"));
}
