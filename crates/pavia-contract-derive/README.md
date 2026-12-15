# pavia-contract-derive

`#[derive(Contract)]` for structs and enums, with the `rename`, `optional`, `open` and `crate` attributes. It is the derive macro behind [`pavia-contract`](https://crates.io/crates/pavia-contract), which re-exports it, so most code imports it from there or from [`pavia-server`](https://crates.io/crates/pavia-server).

## Install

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

It prints the contract type of each name, in the manifest's JSON form. `Message` becomes a struct with the fields `author`, `sentAt` and an optional `reply_to`, and `Status` an enum that decoders accept unknown variants of:

```text
Message: {"struct":{"fields":[{"name":"author","type":"string"},{"name":"sentAt","type":"timestamp"},{"name":"reply_to","optional":true,"type":{"option":"string"}}]}}
Status: {"enum":{"open":true,"variants":[{"name":"Online"},{"name":"Away","type":{"struct":{"fields":[{"name":"minutes","type":"u32"}]}}}]}}
```

## How the derive finds the contract crate

An explicit `#[pavia(crate = "path")]` takes precedence. Otherwise the derive looks for a
`pavia-contract` dependency and uses its local name, including a Cargo rename. Next it looks for
`pavia-server` and uses that dependency's `contract` re-export. If neither lookup succeeds,
the generated path is `::pavia_contract`.

Set `crate` to the public path when a facade re-exports the contract crate. The lookup also reads
`[dev-dependencies]`. If a library depends on `pavia-server` and lists `pavia-contract` only under
`[dev-dependencies]`, Cargo makes the latter available to tests but the library build fails with E0433.
Use `#[pavia(crate = "pavia_server::contract")]` on the type so both builds use the server's re-export.

It depends on `syn`, `quote`, `proc-macro2` and `proc-macro-crate` only, and generates code against [`pavia-contract`](https://crates.io/crates/pavia-contract).

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
