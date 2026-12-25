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
    assert!(output.contains("read_record"), "{output}");
    assert!(output.contains("write_record"), "{output}");
    assert!(output.contains("relay :: Record"), "{output}");
    assert!(!output.contains("__pavia_key"), "{output}");
  }
  assert!(record.contains("FieldShape :: optional"), "{record}");
  for operation in [
    "read_variant",
    "write_unit",
    "write_payload",
    "write_catch_all",
    "read_record",
    "relay :: Choice",
    "relay :: Chosen",
  ] {
    assert!(choice.contains(operation), "{operation} missing in {choice}");
  }
  for output in [&tuple, &choice] {
    for operation in ["read_tuple", "read_next", "write_tuple"] {
      assert!(output.contains(operation), "{operation} missing in {output}");
    }
  }
  for output in [&record, &unit, &tuple, &choice] {
    assert!(!output.contains("container ("), "{output}");
    assert!(!output.contains("ValueError ::"), "{output}");
  }
}

#[test]
fn reaches_the_contract_crate_only_through_the_given_path() {
  for input in &inputs() {
    let output = expand(input).unwrap().to_string();
    assert!(output.contains("relay :: Contract"), "{output}");
    assert!(!output.contains("pavia_contract"), "{output}");
  }
}
