use syn::{Variant, parse_quote};

use super::{expand, mapping, placeholders};

#[test]
fn expands_mappings_in_either_order_through_the_selected_server() {
  let input = parse_quote! {
    #[service_error(server = "relay")]
    enum Trouble {
      #[service_error(status = NOT_FOUND, msg = "missing {id}")]
      Missing { id: u64 },
      #[service_error(msg = "busy", status = UNAVAILABLE)]
      Busy,
    }
  };
  let output = expand(&input).unwrap().to_string();
  for fragment in [
    "impl relay :: service :: ServiceError for Trouble",
    "Self :: Missing",
    "relay :: proto :: error :: ErrorStatus :: NOT_FOUND",
    "Self :: Busy",
    "relay :: proto :: error :: ErrorStatus :: UNAVAILABLE",
  ] {
    assert!(output.contains(fragment), "{fragment} missing from {output}");
  }
}

#[test]
fn rejects_a_qualified_status_at_the_mapping() {
  let variant = parse_quote! {
    #[service_error(status = Code::NOT_FOUND, msg = "missing")]
    Missing
  };
  let Err(error) = mapping(&variant) else {
    panic!("accepted a qualified status")
  };
  assert_eq!(error.to_string(), "expected a bare status identifier");
}

#[test]
fn binds_only_named_placeholders_and_skips_literal_braces() {
  let variant: Variant = parse_quote! { Missing { other: u32, r#type: String } };
  let message = parse_quote! { "{{other}} {type} {type}" };
  let fields = placeholders(&message, &variant.fields).unwrap();
  assert_eq!(fields.len(), 1);
  assert_eq!(fields["type"], "r#type");
}

#[test]
fn distinguishes_an_unknown_field_from_an_invalid_name() {
  let variant: Variant = parse_quote! { Missing { id: u64 } };
  for (message, expected) in [
    ("{other}", "unknown field in public message"),
    ("{not a name}", "expected a field name in public message"),
  ] {
    let error = placeholders(&parse_quote!(#message), &variant.fields).unwrap_err();
    assert_eq!(error.to_string(), expected, "{message}");
  }
}
