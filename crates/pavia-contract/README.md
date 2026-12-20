# pavia-contract

The contract type system of Pavia and its manifest. `#[derive(Contract)]` maps a Rust type to a contract type, a `TypeTable` collects the named types, and `manifest::Manifest` reads, validates and renders the manifest document and computes its fingerprint. The derive comes from [`pavia-macros`](https://crates.io/crates/pavia-macros) and is re-exported here. The typed `cbor` and `json` mappings live in [`pavia-codec`](https://crates.io/crates/pavia-codec).

It depends on neither `pavia-proto` nor any IO crate. [`pavia-codegen`](https://crates.io/crates/pavia-codegen) reads manifests through it, and [`pavia-server`](https://crates.io/crates/pavia-server) re-exports it as `pavia_server::contract`.

The derive also implements `ContractValue` for use with `pavia_codec::to_value` and `pavia_codec::from_value`. Each field must implement `ContractValue`.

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
  sent_at: Timestamp,
}

fn main() {
  let mut table = TypeTable::new();
  println!("{}", table.add::<Vec<Message>>().to_json());
  for (name, definition) in table.finish().unwrap() {
    println!("{name}: {}", definition.to_json());
  }
}
```

Output:

```text
{"list":{"ref":"Message"}}
Message: {"struct":{"fields":[{"name":"author","type":"string"},{"name":"sent_at","type":"timestamp"}]}}
```

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
