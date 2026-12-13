# pavia-contract-derive

`#[derive(Contract)]` for structs and enums, with the `rename`, `optional`, `open` and `crate` attributes. `crate = "path"` names the path the generated code reaches `pavia-contract` by. The macro lives in its own crate because proc macros must; most code reaches it through `pavia-contract`.

Rules: Depends on `syn`, `quote` and `proc-macro2` only; generates code against `pavia-contract`.

Part of the [Pavia workspace](https://github.com/wolfware-labs/pavia); see the repository README for the layout and [`docs/design/sans-io.md`](https://github.com/wolfware-labs/pavia/blob/main/docs/design/sans-io.md) for the crate boundaries.
