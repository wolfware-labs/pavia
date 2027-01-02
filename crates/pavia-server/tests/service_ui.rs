#[test]
fn raw_registration_is_outside_the_public_methods_api() {
  trybuild::TestCases::new().compile_fail("tests/ui/raw_items.rs");
}

#[test]
fn declares_services_and_clients() {
  let cases = trybuild::TestCases::new();
  cases.pass("tests/ui/unary.rs");
  cases.pass("tests/ui/shapes.rs");
  cases.pass("tests/ui/proxy.rs");
  cases.pass("tests/ui/service_error.rs");
}

#[test]
fn rejects_invalid_declarations() {
  trybuild::TestCases::new().compile_fail("tests/ui/reject_*.rs");
}
