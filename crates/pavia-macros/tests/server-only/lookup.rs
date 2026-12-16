#[test]
fn finds_contract_through_the_server_reexport() {
  let mut table = pavia_server::contract::TypeTable::new();
  table.add::<derive_server_only::Message>();
  assert!(table.finish().unwrap().contains_key("Message"));
}
