# pavia-contract

The contract type system ([spec](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md) section 12.1), and the manifest: reading, validating, rendering and its fingerprint. `#[derive(Contract)]` is re-exported from `pavia-contract-derive`. The typed `cbor` and `json` mappings live in `pavia-codec`.

Rules: Must not depend on `pavia-proto` or on any IO crate.

Part of the [Pavia workspace](https://github.com/wolfware-labs/pavia); see the repository README for the layout and [`docs/design/sans-io.md`](https://github.com/wolfware-labs/pavia/blob/main/docs/design/sans-io.md) for the crate boundaries.
