use quote::quote;

use super::{Side, expand_trait};

#[test]
fn settles_a_server_result_without_calling_methods_on_it() {
  let input = quote! {
    trait Counter {
      async fn count(&self) -> Result<u8, HandlerError>;
    }
  };
  let output = expand_trait(quote!(crate = "relay"), input, Side::Server)
    .unwrap()
    .to_string();
  let settle = quote!(relay::__private::settle::<u8, HandlerError>(__pavia_result)).to_string();
  assert!(output.contains(&settle), "{output}");
  assert!(!output.contains("__pavia_result ."), "{output}");
}
