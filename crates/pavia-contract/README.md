# pavia-contract

The contract type system of Pavia and its manifest. `#[derive(Contract)]` maps a Rust type to a contract type, a `TypeTable` collects the named types, and `manifest::Manifest` reads, validates and renders the manifest document and computes its fingerprint. The derive comes from [`pavia-macros`](https://crates.io/crates/pavia-macros) and is re-exported here. The typed `cbor` and `json` mappings live in [`pavia-codec`](https://crates.io/crates/pavia-codec).

It depends on neither `pavia-proto` nor any IO crate. [`pavia-codegen`](https://crates.io/crates/pavia-codegen) reads manifests through it, and [`pavia-server`](https://crates.io/crates/pavia-server) re-exports it as `pavia_server::contract`.

The derive also implements `ContractValue` for use with `pavia_codec::to_value` and `pavia_codec::from_value`. Each field must implement `ContractValue`. For a custom struct or enum, derive `Contract` on a separate representation type and convert between the two types in your `ContractValue` implementation.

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

## Check compatibility

Use `manifest::Document::read` for each published manifest and call `old.diff(&new)`. The result lists each change with its path and the rule from [spec 12.7](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md#127-compatibility-rules). Call `is_breaking()` on the result to check whether any change breaks compatibility. The report lists at most 1,000 changes and counts the rest in `Diff::omitted()` while including all changes in the verdict.

`Document::read` requires all collections, including empty ones. It rejects unsorted named entries and explicit defaults such as `"optional": false`. It compares the original JSON with the writer's output, ignoring documentation and the application name, then computes the fingerprint once. `Manifest::read` also accepts omitted collections, unsorted entries and explicit defaults.

Adding a named type is compatible, also in the same edit as the entry that uses it. The comparison checks each definition once and compares references by name, even in recursive types. When only documentation or the application name changes, the report contains one compatible change at the root. When the fingerprint changes, the report lists only changes to the contract.

## Migrating fingerprint calls from 0.2

Pass `fingerprint::fingerprint` and `fingerprint::canonical` a manifest that `Manifest::read` accepts, including its top-level `name`. Include the collections the writer emits, even when empty. Exported manifests keep their fingerprints.

Match `FingerprintError::NotAManifest(ReadError)` for a reader error and `FingerprintError::NotCanonical(Deviation)` for a difference from the writer's output. `ReadError::NotCanonical` also carries a `Deviation`. Its `at` path uses the source's indexes. Its `kind` is `DeviationKind::Default`, `Missing`, `Unsorted` or `Spelling`. Canonicalization reports the first difference in tree order. It visits object keys in byte order and list entries by index. If a named list is out of byte order, canonicalization reports `Unsorted` at the list before comparing its entries. Fix the order to see any differences inside them. `Spelling` is the fallback when no other kind applies.

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
