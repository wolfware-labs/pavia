#[test]
fn derives_through_the_crate_attribute() {
  trybuild::TestCases::new().pass("tests/pass/*.rs");
}
