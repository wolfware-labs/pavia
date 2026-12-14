# pavia-contract-derive

`#[derive(Contract)]` for structs and enums, with the `rename`, `optional`, `open` and `crate` attributes.
Most code imports the derive through `pavia-contract` or `pavia-server`.

## How the derive finds the contract crate

An explicit `#[pavia(crate = "path")]` takes precedence. Otherwise the derive looks for a
`pavia-contract` dependency and uses its local name, including a Cargo rename. Next it looks for
`pavia-server` and uses that dependency’s `contract` re-export. If neither lookup succeeds,
the generated path is `::pavia_contract`.

Set `crate` to the public path when a facade re-exports the contract crate. The lookup also reads
`[dev-dependencies]`. If a library depends on `pavia-server` and lists `pavia-contract` only under
`[dev-dependencies]`, Cargo makes the latter available to tests but the library build fails with E0433.
Use `#[pavia(crate = "pavia_server::contract")]` on the type so both builds use the server’s re-export.

The macro uses `syn`, `quote` and `proc-macro2` to generate Rust code. It uses `proc-macro-crate` to look up dependency names.

Part of the [Pavia workspace](https://github.com/wolfware-labs/pavia); see the repository README for the layout and [`docs/design/sans-io.md`](https://github.com/wolfware-labs/pavia/blob/main/docs/design/sans-io.md) for the crate boundaries.
