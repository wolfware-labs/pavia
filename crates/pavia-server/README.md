# pavia-server

The tokio runtime around `pavia-proto`: a WebSocket endpoint, one task per session, the session and method registries, authentication hooks, calls and notifications the server sends to a session, and the export of the contract manifest from the registered methods. It re-exports `pavia-proto` as `pavia_server::proto` and `pavia-contract` as `pavia_server::contract`, so a server depends on this crate alone.

Rules: Must not depend on axum.

Part of the [Pavia workspace](https://github.com/wolfware-labs/pavia); see the repository README for the layout and [`docs/design/sans-io.md`](https://github.com/wolfware-labs/pavia/blob/main/docs/design/sans-io.md) for the crate boundaries.
