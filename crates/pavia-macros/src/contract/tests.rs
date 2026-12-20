use std::path::PathBuf;

use proc_macro_crate::{Error, FoundCrate};
use quote::ToTokens;
use syn::{DeriveInput, Path, parse_quote};

use super::{contract_path, expand};

#[test]
fn reaches_the_contract_crate_only_through_the_given_path() {
  let inputs: [DeriveInput; 4] = [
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
  ];
  for input in &inputs {
    let output = expand(input).unwrap().to_string();
    assert!(output.contains("relay :: Contract"), "{output}");
    assert!(!output.contains("pavia_contract"), "{output}");
  }
}

fn shown(path: &Path) -> String {
  path.to_token_stream().to_string()
}

fn found(name: &str) -> Result<FoundCrate, Error> {
  Ok(FoundCrate::Name(name.to_owned()))
}

fn itself() -> Result<FoundCrate, Error> {
  Ok(FoundCrate::Itself)
}

fn not_found() -> Result<FoundCrate, Error> {
  Err(Error::NotFound(PathBuf::new()))
}

#[test]
fn a_crate_attribute_wins_over_both_lookups() {
  let explicit: Path = parse_quote!(relay::facade);
  let path = contract_path(Some(&explicit), found("contracts"), found("app_server"));
  assert_eq!(shown(&path), "relay :: facade");
}

#[test]
fn a_renamed_contract_dependency_is_reached_by_its_name() {
  let path = contract_path(None, found("contracts"), not_found());
  assert_eq!(shown(&path), ":: contracts");
}

#[test]
fn the_contract_crate_itself_is_reached_as_pavia_contract_and_never_as_crate() {
  let path = contract_path(None, itself(), found("app_server"));
  assert_eq!(shown(&path), ":: pavia_contract");
}

#[test]
fn a_server_dependency_alone_is_reached_through_its_contract_reexport() {
  let path = contract_path(None, not_found(), found("app_server"));
  assert_eq!(shown(&path), ":: app_server :: contract");
}

#[test]
fn a_dependency_named_with_a_rust_keyword_uses_a_raw_identifier() {
  let path = contract_path(None, found("type"), not_found());
  assert_eq!(shown(&path), ":: r#type");
}

#[test]
fn the_server_package_without_a_contract_dependency_uses_the_default_path() {
  let path = contract_path(None, not_found(), itself());
  assert_eq!(shown(&path), ":: pavia_contract");
}

#[test]
fn the_contract_crate_wins_when_both_are_found() {
  let path = contract_path(None, found("contracts"), found("app_server"));
  assert_eq!(shown(&path), ":: contracts");
}

#[test]
fn a_failed_lookup_of_both_falls_back_to_pavia_contract_without_panicking() {
  let path = contract_path(None, not_found(), not_found());
  assert_eq!(shown(&path), ":: pavia_contract");
  let path = contract_path(
    None,
    Err(Error::CargoManifestDirNotSet),
    Err(Error::FailedGettingWorkspaceManifestPath),
  );
  assert_eq!(shown(&path), ":: pavia_contract");
}
