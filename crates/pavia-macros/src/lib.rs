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

mod attr;
mod contract;
mod krate;
mod name;
mod service;
mod service_error;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Declare a server trait and its registration companion.
///
/// An async method takes `&self` and owned contract values. The generated trait requires
/// sendable futures. For `trait Greeting`, register `GreetingService::new(value)` or
/// `GreetingService::from(shared)` for an existing `Arc`.
///
/// Mark an optional first `HandlerContext` with `#[pavia(context)]`. Before the wire
/// parameters, mark an `Accepts<T>` with `#[pavia(accepts)]` or a `Yields<T>` with
/// `#[pavia(yields)]`, or supply both in either order. A method that yields returns
/// unit on success. Others return an owned value or unit. For a declared error `E` that
/// implements `ServiceError`, return `Result<T, E>` or `Result<T, HandlerError<E>>`.
/// Use `Result<T, HandlerError>` when the method declares no detail.
/// Keep application validation in the handler. A custom `ContractValue::read` failure
/// other than a depth or allocation limit is a server fault and produces INTERNAL.
///
/// By default, `#[service]` and `#[client]` use the Rust trait name for the service and
/// each Rust method name for its manifest entry. They keep case and underscores and
/// strip the `r#` prefix from raw identifiers. Every service, method and parameter name,
/// default or renamed, must match `[A-Za-z_][A-Za-z0-9_]*` and be at most 255 bytes, so
/// rename any Rust identifier outside those limits. Parameters have no rename attribute,
/// so rename the Rust parameter to change its wire name (the identifier without `r#`).
/// Use `#[service(rename = "chat")]` or `#[client(rename = "chat")]` to set the service
/// name. A method named `system_notice` keeps that name unless you override it, for
/// example with `#[pavia(rename = "systemNotice")]`.
///
/// Use `#[pavia(idempotent)]` for a retryable call or `#[pavia(notify)]` for a
/// notification without a return type or streams. Use `crate = "facade"` on the
/// attribute to override the crate path.
///
/// Method documentation is private by default. `#[pavia(docs)]` on a method publishes
/// its literal docs in the served manifest. On a trait it publishes all methods' docs,
/// excluding the trait text.
#[proc_macro_attribute]
pub fn service(args: TokenStream, input: TokenStream) -> TokenStream {
  service::expand_trait(args.into(), input.into(), service::Side::Server)
    .unwrap_or_else(syn::Error::into_compile_error)
    .into()
}

/// Declare client methods without an implementation.
///
/// For `trait Callback`, add `CallbackClient` to the endpoint's services. Methods are
/// synchronous declarations with no receiver or context. A client consumes `Accepts<T>`
/// and sends `Yields<T>`. Declare an error detail directly as `Result<T, D>`, where
/// `D` implements `ContractValue`. See [`macro@service`] for default manifest names,
/// rename attributes, crate paths and public method documentation.
#[proc_macro_attribute]
pub fn client(args: TokenStream, input: TokenStream) -> TokenStream {
  service::expand_trait(args.into(), input.into(), service::Side::Client)
    .unwrap_or_else(syn::Error::into_compile_error)
    .into()
}

/// Map a contract enum to public error statuses and messages.
///
/// Derive alongside `Contract`. Give each declared variant a mapping such as
/// `#[service_error(status = NOT_FOUND, msg = "missing room {id}")]`.
/// Use the bare name of an `ErrorStatus` constant. A decode-only catch-all takes no mapping.
/// It yields INTERNAL without detail. Set `#[service_error(server = "relay")]` on
/// the enum to override the server path independently of `#[pavia(crate = "...")]`.
///
/// Messages support literal text, doubled braces and named fields with `Display`.
/// Use the Rust name without `r#`, even when the wire name differs. Keep client text
/// in the detail. An oversized header changes the status to RESOURCE_EXHAUSTED.
///
/// The derive generates no logging or conversions from inner errors. Write
/// `From<Inner> for E` to choose a safe variant. Since `?` converts once, use
/// `.map_err(E::from)?` in a handler returning `Result<T, HandlerError<E>>`.
#[proc_macro_derive(ServiceError, attributes(service_error))]
pub fn derive_service_error(input: TokenStream) -> TokenStream {
  let input = parse_macro_input!(input as DeriveInput);
  service_error::expand(&input)
    .unwrap_or_else(syn::Error::into_compile_error)
    .into()
}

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
