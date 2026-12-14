#[test]
fn reports_the_missing_contract_at_the_derive() {
  trybuild::TestCases::new().compile_fail("missing_contract.rs");
}
