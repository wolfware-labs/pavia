# pavia-proto

The sans-IO core of the Pavia protocol: varints, frames, the WebSocket envelope, header CBOR, typed frames, the stream and call state machines, and a session state machine driven through `handle_input` and `poll_output` ([design](https://github.com/wolfware-labs/pavia/blob/main/docs/design/sans-io.md)). It also holds the data-section codecs, the capability set and negotiation.

Rules: Must not depend on tokio, hyper, axum or quinn, or on any other crate that performs IO or owns a runtime. Everything here is driven by a caller that feeds bytes, commands and clock readings.

Part of the [Pavia workspace](https://github.com/wolfware-labs/pavia); see the repository README for the layout and [`docs/design/sans-io.md`](https://github.com/wolfware-labs/pavia/blob/main/docs/design/sans-io.md) for the crate boundaries.
