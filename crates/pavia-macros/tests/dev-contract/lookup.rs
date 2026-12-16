#[test]
fn derives_in_a_library_with_a_dev_only_contract() {
  trybuild::TestCases::new().pass("use_library.rs");
}
