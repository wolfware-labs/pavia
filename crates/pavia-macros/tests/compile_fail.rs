#[test]
fn refuses_rust_types_without_a_contract_type() {
  trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}

#[test]
fn rejects_inverted_declarations() {
  trybuild::TestCases::new().compile_fail("tests/ui/attributes/*.rs");
}
