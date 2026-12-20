#[test]
fn raw_registration_is_outside_the_public_methods_api() {
  trybuild::TestCases::new().compile_fail("tests/ui/raw_items.rs");
}
