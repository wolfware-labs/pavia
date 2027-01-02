use proc_macro_crate::{Error, FoundCrate};
use proc_macro2::Span;
use syn::{Ident, Path, parse_quote};

pub(super) struct ServerPaths {
  pub(super) hub: Path,
  pub(super) contract: Path,
}

pub(super) fn server_root(explicit: Option<&Path>, server: Result<FoundCrate, Error>) -> Path {
  explicit.cloned().unwrap_or_else(|| match server {
    Ok(FoundCrate::Name(name)) => root(&name),
    _ => parse_quote!(::pavia_server),
  })
}

pub(super) fn server_paths(explicit: Option<&Path>, server: Result<FoundCrate, Error>) -> ServerPaths {
  let path = server_root(explicit, server);
  ServerPaths {
    contract: parse_quote!(#path::contract),
    hub: private_path(path),
  }
}

pub(super) fn private_path(mut path: Path) -> Path {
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
    (Ok(FoundCrate::Name(name)), _) => root(&name),
    (Err(_), Ok(FoundCrate::Name(name))) => {
      let server = root(&name);
      parse_quote!(#server::contract)
    }
    _ => parse_quote!(::pavia_contract),
  }
}

fn root(name: &str) -> Path {
  let ident = syn::parse_str(name).unwrap_or_else(|_| Ident::new_raw(name, Span::call_site()));
  parse_quote!(::#ident)
}

#[cfg(test)]
mod tests;
