# pavia-macros

Pavia’s procedural macros live here. `#[derive(Contract)]` describes structs and enums in the contract manifest. It accepts the `rename`, `optional`, `open`, `catch_all` and `crate` attributes.

`#[derive(Contract)]` also generates the `ContractValue` implementation that `pavia_codec::to_value` and `pavia_codec::from_value` use. Every field must implement `ContractValue`.

Import `#[service]` and `#[client]` from `pavia_server::service`. They turn method declarations into registrations for `Services::add`. See the [server example](https://github.com/wolfware-labs/pavia/blob/main/crates/pavia-server/README.md#example).

## Install

Starting with 0.2.0, `pavia-contract` uses `pavia-macros` in place of `pavia-contract-derive`, whose final release is 0.1.1.

Use the re-export from [`pavia-contract`](https://crates.io/crates/pavia-contract) or [`pavia-server`](https://crates.io/crates/pavia-server). Existing imports of `pavia_contract::Contract` and `pavia_server::contract::Contract` still work. If you depend on the macro crate directly, use `pavia-macros` in `Cargo.toml` and `pavia_macros::Contract` in Rust.

```sh
cargo add pavia-contract
```

## Example

```rust
use pavia_contract::{Contract, Timestamp, TypeTable};

#[derive(Contract)]
struct Message {
  author: String,
  #[pavia(rename = "sentAt")]
  sent_at: Timestamp,
  #[pavia(optional)]
  reply_to: Option<String>,
}

#[derive(Contract)]
#[pavia(open)]
enum Status {
  Online,
  Away { minutes: u32 },
  #[pavia(catch_all)]
  Unknown(String),
}

fn main() {
  let mut table = TypeTable::new();
  table.add::<Message>();
  table.add::<Status>();
  for (name, definition) in table.finish().unwrap() {
    println!("{name}: {}", definition.to_json());
  }
}
```

It prints the contract type of each name, in the manifest's JSON form. `Message` becomes a struct with the fields `author`, `sentAt` and an optional `reply_to`, and `Status` an enum that the manifest marks `open`:

```text
Message: {"struct":{"fields":[{"name":"author","type":"string"},{"name":"sentAt","type":"timestamp"},{"name":"reply_to","optional":true,"type":{"option":"string"}}]}}
Status: {"enum":{"open":true,"variants":[{"name":"Online"},{"name":"Away","type":{"struct":{"fields":[{"name":"minutes","type":"u32"}]}}}]}}
```

In 0.2.0, add exactly one `#[pavia(catch_all)]` variant to each existing open enum. It takes one unnamed `String` field for the unknown name. Decoders discard any payload. The variant is decode-only, so it has no wire name and cannot take `rename`. Adding it leaves the manifest and fingerprint unchanged. Open enums reserve the wire name `Unknown`. Closed enums can still declare it.

## How the derive finds the contract crate

An explicit `#[pavia(crate = "path")]` takes precedence. Otherwise the derive looks for a
`pavia-contract` dependency and uses its local name, including a Cargo rename. Next it looks for
`pavia-server` and uses that dependency's `contract` re-export. If neither lookup succeeds,
the generated path is `::pavia_contract`.

Set `crate` to the public path when a facade re-exports the contract crate. The lookup also reads
`[dev-dependencies]`. If a library depends on `pavia-server` and lists `pavia-contract` only under
`[dev-dependencies]`, Cargo makes the latter available to tests but the library build fails with E0433.
Use `#[pavia(crate = "pavia_server::contract")]` on the type so both builds use the server's re-export.

The service and client attributes look up `pavia-server` by its local dependency name. Set `crate = "path"` on either attribute to override that lookup. The derive generates code against the contract API. The two attributes generate code against the server API. The macro crate itself depends only on `syn`, `quote`, `proc-macro2` and `proc-macro-crate`.

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
