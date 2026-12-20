//! Procedural macros for Pavia.
//!
//! `#[derive(Contract)]` implements `pavia_contract::Contract` for a struct or an enum (§12.1):
//!
//! - a struct with named fields is a `struct`, a tuple struct with one field an `alias` of that field's
//!   type, one with several an `alias` of a `tuple`, and a unit struct a `struct` without fields;
//! - an enum is an `enum`: a unit variant has no type, a one-field variant that field's type, a tuple
//!   variant a `tuple`, and a variant with named fields a `struct` written in place.
//!
//! Attributes, under `#[pavia(...)]`, each given at most once:
//!
//! - `rename = "name"` on the type, a field or a variant: the name in the manifest;
//! - `optional` on a named field of type `Option<T>`: the key may be missing on the wire;
//! - `open` on an enum accepts unknown variants and requires exactly one `catch_all` variant (§12.1);
//! - `catch_all` marks a tuple variant with one `String` field for the unknown name. It has no wire name;
//! - `crate = "path"` on the type selects the path used in the generated code.
//!
//! Every name, after any rename, must match `[A-Za-z_][A-Za-z0-9_]*` (§12.2). A generic type's name is
//! monomorphized: `Page<Message>` is `Page_Message` (§12.1).
//!
//! An explicit `#[pavia(crate = "path")]` takes precedence. Otherwise the derive looks for a
//! `pavia-contract` dependency and uses its local name, including a Cargo rename. Next it looks for
//! `pavia-server` and uses that dependency's `contract` re-export. If neither lookup succeeds,
//! the generated path is `::pavia_contract`.
//!
//! Set `crate` to the public path when a facade re-exports the contract crate. The lookup also reads
//! `[dev-dependencies]`. If a library depends on `pavia-server` and lists `pavia-contract` only under
//! `[dev-dependencies]`, Cargo makes the latter available to tests but the library build fails with E0433.
//! Use `#[pavia(crate = "pavia_server::contract")]` on the type so both builds use the server's re-export.
//!
//! See the crate README for its place in the workspace.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod contract;
mod name;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Implements `Contract`, `OptionValue` and `ContractValue` for a struct or enum.
///
/// Every field needs a `ContractValue` conversion. A generic type keeps its schema even when
/// a type argument has only a contract. Its value conversion requires the additional bound.
/// A marked catch-all receives the unknown name on read and always fails on write.
#[proc_macro_derive(Contract, attributes(pavia))]
pub fn derive_contract(input: TokenStream) -> TokenStream {
  let input = parse_macro_input!(input as DeriveInput);
  contract::expand(&input).unwrap_or_else(syn::Error::into_compile_error).into()
}
