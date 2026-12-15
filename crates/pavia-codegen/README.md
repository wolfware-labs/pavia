# pavia-codegen

Client code generation from a Pavia manifest. A front end validates the manifest and computes its fingerprint, and a TypeScript back end writes one module for the [`@pavia/client`](https://www.npmjs.com/package/@pavia/client) runtime. It depends on [`pavia-contract`](https://crates.io/crates/pavia-contract) only. Most people run it through the [`pavia-cli`](https://crates.io/crates/pavia-cli) command-line tool.

## Install

```sh
cargo add pavia-codegen pavia-contract
```

## Example

Read a manifest file and print the TypeScript module for it:

```rust
use pavia_codegen::typescript::generate;
use pavia_contract::manifest::Manifest;

fn main() {
  let text = std::fs::read_to_string("manifest.json").unwrap();
  let manifest = Manifest::read(&text).unwrap();
  println!("{}", generate(&manifest).unwrap());
}
```

For a manifest with one service `greeting` and one call `hello(name: string) -> string`, the module holds the contract fingerprint and a `GreetingClient` class with `hello(name: string, options?: CallOptions): Promise<string>`. `generate_with` takes a `Naming` policy, `Identity` or camelCase, for field, param and method names.

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
