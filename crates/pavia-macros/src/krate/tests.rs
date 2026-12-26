use std::path::PathBuf;

use proc_macro_crate::{Error, FoundCrate};
use quote::ToTokens;
use syn::{Path, parse_quote};

use super::{contract_path, server_paths};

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

#[test]
fn a_renamed_server_dependency_uses_its_private_module() {
  let paths = server_paths(None, found("app_server"));
  assert_eq!(shown(&paths.hub), ":: app_server :: __private");
  assert_eq!(shown(&paths.contract), ":: app_server :: contract");
}

#[test]
fn the_server_package_uses_its_absolute_path() {
  let paths = server_paths(None, itself());
  assert_eq!(shown(&paths.hub), ":: pavia_server :: __private");
  assert_eq!(shown(&paths.contract), ":: pavia_server :: contract");
}

#[test]
fn a_failed_server_lookup_uses_the_default_path() {
  let paths = server_paths(None, not_found());
  assert_eq!(shown(&paths.hub), ":: pavia_server :: __private");
  assert_eq!(shown(&paths.contract), ":: pavia_server :: contract");
}

#[test]
fn an_explicit_server_path_wins_over_the_dependency_name() {
  let explicit: Path = parse_quote!(relay::facade);
  let paths = server_paths(Some(&explicit), found("app_server"));
  assert_eq!(shown(&paths.hub), "relay :: facade :: __private");
  assert_eq!(shown(&paths.contract), "relay :: facade :: contract");
}
