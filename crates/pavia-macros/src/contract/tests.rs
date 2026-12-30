use syn::{DeriveInput, parse_quote};

use super::expand;

fn inputs() -> [DeriveInput; 4] {
  [
    parse_quote! {
      #[pavia(crate = "relay")]
      struct Page<T> {
        items: Vec<T>,
        #[pavia(optional)]
        next: Option<String>,
      }
    },
    parse_quote! {
      #[pavia(crate = "relay", open)]
      enum Event {
        Empty,
        Text(String),
        Pair(u32, u32),
        Moved { from: u32, to: u32 },
        #[pavia(catch_all)]
        Other(String),
      }
    },
    parse_quote! {
      #[pavia(crate = "relay")]
      struct Pair(u32, String);
    },
    parse_quote! {
      #[pavia(crate = "relay")]
      struct Nothing;
    },
  ]
}

#[test]
fn expansion_reads_through_shape_operations() {
  let [record, choice, tuple, unit] = inputs().map(|input| expand(&input).unwrap().to_string());
  for output in [&record, &unit] {
    assert!(output.contains("relay :: __private :: read_record"), "{output}");
    assert!(output.contains("relay :: __private :: write_record"), "{output}");
    assert!(output.contains("relay :: __private :: Record"), "{output}");
    assert!(!output.contains("__pavia_key"), "{output}");
  }
  assert!(record.contains("relay :: __private :: FieldShape :: optional"), "{record}");
  for operation in [
    "relay :: __private :: read_variant",
    "relay :: __private :: write_unit",
    "relay :: __private :: write_payload",
    "relay :: __private :: write_catch_all",
    "relay :: __private :: Choice",
    "relay :: __private :: Chosen",
    r#"relay :: __private :: VariantShape :: unit ("Empty")"#,
    r#"relay :: __private :: VariantShape :: data ("Text")"#,
    "__pavia_payload . read_record",
    "__pavia_payload . read_tuple",
  ] {
    assert!(choice.contains(operation), "{operation} missing in {choice}");
  }
  assert!(tuple.contains("relay :: __private :: read_tuple"), "{tuple}");
  for output in [&tuple, &choice] {
    assert!(output.contains("relay :: __private :: write_tuple"), "{output}");
    assert!(output.contains("__pavia_items . read_next"), "{output}");
  }
  for output in [&record, &unit, &tuple, &choice] {
    for path in [
      "relay :: Record",
      "relay :: Choice",
      "relay :: FieldShape",
      "relay :: VariantShape",
    ] {
      assert!(!output.contains(path), "{path} in {output}");
    }
    assert!(!output.contains("container ("), "{output}");
    assert!(!output.contains("ValueError ::"), "{output}");
  }
}

#[test]
fn writes_an_empty_enum_with_an_empty_match() {
  let input = parse_quote! { enum Never {} };
  let output = expand(&input).unwrap().to_string();
  assert!(output.contains("match * self { }"), "{output}");
}

#[test]
fn reaches_the_contract_crate_only_through_the_given_path() {
  for input in &inputs() {
    let output = expand(input).unwrap().to_string();
    assert!(output.contains("relay :: Contract"), "{output}");
    assert!(output.contains("relay :: __private ::"), "{output}");
    assert!(!output.contains("pavia_contract"), "{output}");
  }
}
