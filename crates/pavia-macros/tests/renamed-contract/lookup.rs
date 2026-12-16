#[test]
fn finds_contract_under_its_dependency_name() {
  let mut table = contracts::TypeTable::new();
  table.add::<derive_renamed_contract::Message>();
  assert!(table.finish().unwrap().contains_key("Message"));
}
