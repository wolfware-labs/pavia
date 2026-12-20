use proc_macro_crate::{Error, FoundCrate, crate_name};
use proc_macro2::Span;
use syn::{Ident, Path, parse_quote};

pub(super) fn server_path(explicit: Option<Path>) -> Path {
  let mut path = explicit.unwrap_or_else(|| match crate_name("pavia-server") {
    Ok(FoundCrate::Name(name)) => {
      let ident = dependency_ident(&name);
      parse_quote!(::#ident)
    }
    _ => parse_quote!(::pavia_server),
  });
  path.segments.push(Ident::new("__private", Span::call_site()).into());
  path
}

pub(super) fn contract_path(
  explicit: Option<&Path>,
  contract: Result<FoundCrate, Error>,
  server: Result<FoundCrate, Error>,
) -> Path {
  if let Some(path) = explicit {
    return path.clone();
  }
  match (contract, server) {
    (Ok(FoundCrate::Name(name)), _) => {
      let ident = dependency_ident(&name);
      parse_quote!(::#ident)
    }
    (Err(_), Ok(FoundCrate::Name(name))) => {
      let ident = dependency_ident(&name);
      parse_quote!(::#ident::contract)
    }
    _ => parse_quote!(::pavia_contract),
  }
}

fn dependency_ident(name: &str) -> Ident {
  syn::parse_str(name).unwrap_or_else(|_| Ident::new_raw(name, Span::call_site()))
}
