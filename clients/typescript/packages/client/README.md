# @pavia/client

The TypeScript runtime for the Pavia protocol, used by code that `pavia codegen ts` generates from a manifest. `connect()` opens a session over WebSocket. Calls and notifications go in both directions, with server, client and bidirectional streams as caller and callee, deadlines, cancellation, handlers and typed codecs.

Part of the [Pavia workspace](https://github.com/wolfware-labs/pavia); see the repository README for the layout.
