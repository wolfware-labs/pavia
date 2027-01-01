# Sans-IO core and crate layout

Decision record for roadmap C0.7 (#2). Status: accepted, 2026-09-21. Amended 2026-11-01 (#36): `poll_output` returns `None` when drained, and the next deadline comes from `poll_timeout`. Amended 2026-11-01 (#27): `now` is a `handle_input` argument, not a field of each input. Amended 2026-11-01 (#30): authentication is `Output::Authenticate` and its answer an input, because the authenticator is async application code that runs in the driver. Amended 2026-11-01 (#31): the driver supplies the session ID with `Authenticated`, since generating it needs OS randomness. Amended 2026-11-08 (#34): when the timer fires with a message already readable, the driver feeds the message, and the session handles input that arrives past a deadline itself. Amended 2026-11-09 (#35): the transport refuses a WebSocket message above `2 x max_frame` from its frame headers and reports it as `Input::MessageTooLarge`, and the driver lingers on the connection after the session ends. Amended 2026-11-10 (#37): the session reports `Output::Established { session }` right before it queues WELCOME, and the server driver registers the session once that WELCOME is written, never earlier. Amended 2026-11-11 (#47): a CALL reaches the driver as `Output::Call { stream, call }`, and the driver answers with `Command::Result` or `Command::Error`; the session keeps the stream IDs and the call state machine. Amended 2026-11-20 (#66): the typed codecs leave `pavia-contract` for a new crate, `pavia-codec`, on top of `pavia-proto` and `pavia-contract`, so `pavia-contract`, and with it codegen and the CLI, stays free of `pavia-proto`. Amended 2026-11-27 (#6): the `pavia` CLI may depend on `pavia-proto` for its frame commands; only `pavia-contract` and `pavia-codegen` stay free of it, and #6 adds a narrow public decode entry point instead of making `wire` public. Amended 2026-12-04 (#85): a callee ITEM leaves through `Session::send_item(stream, data, now)`, a direct method like `Session::call` that refuses synchronously with `ItemRefused` and queues nothing then, and END is `Command::End`. Amended 2026-12-09 (#86): a call's received ITEM data stays in the session, packed per call beside its receive window; the session raises `Output::Readable { stream }` when a call has something to take, and the driver takes it with `Session::take_item`, which also grants the credit back, so no event per ITEM frame leaves the core. Amended 2026-12-16 (#101): the driver passes the checked user ID in `Input::Authenticated { user: Option<UserId> }` (`pavia_proto::user_id`, bounded by §13.3). The session returns it in `Output::Established { session, user }` so the driver can register the user without keeping its own copy. Amended 2026-12-16 (C4.1): all procedural macros share one crate, `pavia-macros`. `pavia-contract` re-exports `#[derive(Contract)]` and `pavia-server` re-exports `#[service]` and `#[client]` (#218). The 2026-10-04 decision in #218 kept server macros out of the derive crate to limit which APIs generated code could name. Each macro keeps that boundary by generating code against the API of its re-exporting crate. Both re-exporters depend directly on `pavia-macros`. `scripts/check-deps.sh` forbids normal dependencies from `pavia-macros` to other workspace crates. We rejected one procedural macro crate per re-exporter because it would require a third copy of the §12.2 name check and duplicate the contract crate lookup. The 0.1.x releases of `pavia-contract-derive` stay on crates.io, and we will publish no new versions of that crate. Amended 2026-12-16 (#342): the WebSocket server driver bounds each transport write and reports a missed deadline as a close until #105 moves that responsibility into the session. Amended 2026-12-17 (#475): while the driver wrote closing frames for up to one second, a detached task holding a `HandlerContext` could still get `true` from `is_in_group` for an ended session. Target resolution could still select it. Whatever ends the session, the driver now removes it from the registry after ending its calls and before writing any closing frame. We rejected keeping the session registered through those writes because its closed inbox already refuses sends. Registration would only let reads and targets see a session that cannot receive messages. Amended 2026-12-17 (#110): `pavia-server` fills `RequestContext` from the upgrade request for both HTTP/1.1 entry points, `Endpoint::serve_connection` and `Endpoint::respond`. `pavia-axum` routes requests and supplies `Peer`. On a mounted connection, `HttpWrites` and `Handover` apply each endpoint's grace only to its own responses. Only `serve_connection` ends the HTTP phase at the handshake deadline. Amended 2026-12-18 (#52): at or past a unary call's deadline, the session applies the input before expiring the call, so an answer in that input still goes out. Amended 2026-12-17 (#60): `Output::Call` carries an `Admission`, which the driver hands to `Session::refuse` to answer with `nx` or consumes with `Admission::dispatch` before running the handler. `Command::Error` carries no `nx`. Amended 2026-12-20 (#112): both HTTP/1.1 entry points check the 64 KiB header limit after other upgrade refusals and before starting a session. The axum adapter removes axum's `OriginalUri`, so the context holds no request URI. The server copies accepted header values so a small field cannot keep the entire HTTP read buffer alive. It moves the remaining extensions into one `RequestContext`. The session takes it from the transport, lends it to the authenticator and releases it before WELCOME or REJECT. The transport never needs it while draining a closed session. A new transport in M10 supplies a new context. Resume (#163) cannot depend on the old request. Amended 2026-12-31 (#218): `scripts/check-deps.sh` now checks `pavia-macros` across all features and targets. Cargo reports identical metadata for a path with `version = "*"` and a path with no version. Neither `scripts/check-deps.sh` nor `scripts/check-package.sh` can distinguish them. A bare wildcard that reaches crates.io fails publication.

## Decisions

1. The protocol crate is sans-IO and exposes one driver loop: `handle_input(input, now)` then `poll_output()` until it returns `None`.
2. The Rust workspace has one procedural macro crate, `pavia-macros`. Cargo and CI enforce the crate boundaries.
3. The TypeScript generator is a Rust crate, driven from the `pavia` binary.

## Why sans-IO

Everything that parses bytes or holds protocol state lives in a crate with no sockets, no timers and no async runtime. Time is an input. The consequences:

- The server, the Rust client, the load generator and both conformance runners run the same code. A disagreement between client and server about the wire is a bug in one place.
- Fuzz targets and script tests drive the exact production code path. A timeout bug reproduces from a script because the clock is a parameter.
- Drivers are thin: a WebSocket driver and a WebTransport driver differ in how they move bytes, not in what the protocol does.

## Crates

```
pavia-proto            wire, streams, session state machine, sequencing      no tokio, hyper, axum, quinn
pavia-contract         type system, manifest, fingerprint, compatibility     no pavia-proto, no IO
pavia-codec            typed codecs: contract values in cbor and json        pavia-proto + pavia-contract; no IO
pavia-macros           Contract derive, service and client attributes      no normal or build dependencies on workspace crates
pavia-server           tokio session tasks, registry, targeting, hooks,      no axum
                       RequestContext (headers, cookies, extensions, peer)
pavia-axum             mounting, routing, Peer, tower coexistence            axum + pavia-server
pavia-client           tokio Rust client, WS and WT drivers                  no pavia-server
pavia-webtransport     HTTP/3 subset and WebTransport session layer on quinn   tokio + quinn; no pavia-proto
pavia-codegen          TypeScript generator over a manifest                 pavia-contract only
pavia-cli              `pavia` binary: contract diff/fetch, codegen          reads manifests, never links app code
pavia-vectors          test support: checks the files under vectors/           not published; test-only
```

Rules:

- `pavia-proto`, `pavia-contract` and `pavia-codec` carry `#![forbid(unsafe_code)]`.
- Across all features and targets, `pavia-macros` must have no direct or transitive normal or build dependencies on other workspace crates. Its only permitted workspace dev dependencies are direct paths without versions to `pavia-contract` and `pavia-server`, which re-export its macros. Cargo drops these dev dependencies when packaging the crate. Keeping the tests in `pavia-macros` lets mutation runs for that package exercise them.
- For the other crates, `scripts/check-deps.sh` checks the normal dependency tree (`cargo tree -p <crate> -e normal`). `pavia-proto` holds no `tokio`, `hyper`, `axum`, `quinn` or `h3`; `pavia-contract` no `pavia-proto`, `tokio`, `hyper`, `axum` or `quinn`; `pavia-codec` no `tokio`, `hyper`, `axum` or `quinn`; `pavia-webtransport` no `pavia-proto`; `pavia-codegen` no `pavia-proto`, `pavia-server` or `tokio`; `pavia-server` no `axum`; `pavia-client` no `pavia-server` or `axum`; `pavia-cli` no `pavia-server`, `pavia-axum` or `axum`. A crate the script names that is not in the workspace fails the check, and `scripts/test-check-deps.sh` shows on a throwaway workspace that a forbidden edge of each kind fails it.
- `pavia-contract` re-exports `#[derive(Contract)]` from `pavia-macros`. The derive generates code against the contract API only. `pavia_server::service` re-exports `#[service]` and `#[client]` from the same crate. Both generate code against the server API.
- One workspace version; all crates release together.
- `pavia-server` depends on `pavia-proto`, `pavia-contract`, `pavia-codec` and `pavia-macros`. For a method registered with contract checks (#218), the server driver checks CALL and NOTIFY arguments before dispatch and encodes results and error details against their declared types. `Yields` checks outgoing items and `Accepts` checks incoming items. The session in `pavia-proto` stays untyped.
- Each registered service keeps its implementation in an `Arc`. Handlers borrow it through `&self`, so each service can choose its own state type. The session needs neither a type map nor a shared state type parameter. The driver still authorizes each request by principal and wire method before dispatch.
- `pavia-codec` holds the typed codecs (#66): a contract type from `pavia-contract` drives the untyped data-section codec of `pavia-proto`. It is its own crate so `pavia-contract`, and with it `pavia-codegen`, stays free of `pavia-proto`.
- `pavia-webtransport` is a transport, not protocol: it knows nothing about Pavia frames. `pavia-server` and `pavia-client` drive `pavia-proto` over it (decision #120: own HTTP/3 layer so the port also serves ordinary HTTP/3).

Rejected: four crates (contract types inside proto; client inside server) because the CLI and the client would link the server, and splitting after 1.0 is a breaking reshuffle. One crate with feature flags because additive features cannot enforce "no runtime in the core".

## Rust contract values

Amended 2026-12-25 (#499). A hand-written `Contract` can describe a schema without converting
values. The derive emits both `Contract` and `ContractValue` from one set of attributes.
Both traits live in `pavia-contract`, which can implement them for standard library types.

Amended 2026-12-27 (#541). The public conversion API consists of `ContractValue`, `ValueContext`,
`ValueModel`, `Node` and `ValueError`. The derive's operations and its `Record` and `Choice` tables
are hidden. The typed codec takes its tables from the schema. It shares `Form`, `OwnedForm` and
`Step` with the derive through the contract's hidden module under [R3](public-api.md#r3-callers).
The first two check one layer of a borrowed or owned value. Each `Step` formats one part of an error path.
The codec carries the contract's `ValueError` in `Problem::Value`.
A wire decoder can discard an unknown open-enum payload. The normalized conversion accepts
only the remaining name, and the encoder refuses the catch-all.

Hand-written conversions use the public list and map operations on `ValueContext` for
collections. For a struct or enum, they convert through a representation type that derives
`Contract`. Use the same context to read or write the representation so that every child
shares the depth and storage limits.

The caller chooses a `ValueModel` for each conversion. The model takes apart or builds one
`Node` at a time, moving child buffers without translating a second tree. The adapter in
`pavia-codec` uses `pavia_proto::data::Value`. Only the codec handles tags 1 and 37 and the JSON
spellings of timestamps, UUIDs and 64-bit integers.

A dependency from `pavia-contract` to `pavia-proto` would bring the protocol implementation into
code generation. Moving `Value` to a shared leaf crate would remove the generic model but add
another crate and expose wire tags to the contract layer. We rejected both options.

An untyped `data::Value` never implements `ContractValue`. Its concrete representation cannot
stand for every model's associated value in a derived field. The typed `any` carrier belongs
to #514. The untyped API remains available.

## Layers inside `pavia-proto`

```
session   handshake, heartbeat, close, GOAWAY, capabilities, seq/ack and replay,
          calls, notifications, lanes, channels, datagrams, scheduling classes (spec 6.6)
stream    call stream state machine (6.3), stream IDs (6.1), credit (6.4), lane streams
wire      varints (5.1), frames (5.2), WS envelope (5.4), header CBOR (5.4.1), datagram encoding (11.3)
```

Each layer is usable alone: the `pavia` decoder uses `wire` only; the state-machine table tests use `stream` only.

## Driver interface

One type, `Session`, for both roles and both bindings. Sketch, not final signatures:

```rust
pub struct Session { /* role, binding, config, state, output queue */ }

pub enum Input<'a> {
    Bytes { stream: StreamId, data: &'a [u8], fin: bool },
    StreamReset { stream: StreamId },                         // WebTransport RESET_STREAM / STOP_SENDING
    Datagram { data: &'a [u8] },
    TransportLost,
    Timeout,
    Authenticated { session: SessionId, user: Option<UserId> }, // the authenticator's answer; WELCOME follows
    AuthFailed(AuthFailure),
    Command(Command),                                         // from the application
}

pub enum Output {
    Transmit { stream: StreamId, data: Bytes, fin: bool },    // WS: one message; WT: bytes for that QUIC stream
    OpenStream { stream: StreamId, kind: StreamKind },        // WT only; WS streams are implicit
    ResetStream { stream: StreamId, code: u64 },
    StopSending { stream: StreamId, code: u64 },
    Datagram(Bytes),
    CloseTransport { code: CloseCode, reason: String },
    Authenticate { auth: Option<Auth> },                      // run the authenticator on HELLO auth (7.5)
    Established { session: SessionId, user: Option<UserId> }, // right before WELCOME; reachable once WELCOME is written (13.4)
    Event(Event),                                             // to the application
    Ended(Ending),                                            // last output, exactly once (§13.4)
}

impl Session {
    pub fn handle_input(&mut self, input: Input, now: Instant);
    pub fn poll_output(&mut self) -> Option<Output>;          // None: nothing more until new input
    pub fn poll_timeout(&self) -> Option<Instant>;            // the next deadline, if any
}

pub enum Command {
    OpenCall { .. }, SendItem { .. }, EndCall { .. }, Cancel { .. },
    Notify { .. }, Subscribe { .. }, SendDatagram { .. }, Close { .. },
    RefreshAuth { .. }, ..
}

pub enum Event {
    Established { .. }, Rejected { .. }, Resumed { .. },
    CallOpened { .. }, Item { .. }, CallEnded { .. },
    Notification { .. }, Publication { .. }, Presence { .. }, Datagram { .. },
    GoAway { .. }, Closed { .. }, TransportDetached, ..
}
```

Rules the driver must keep:

- Drain `poll_output` until `None` after every input. A debug assertion fires if input arrives with outputs still queued.
- Deliver inputs for one stream in order. Streams are independent.
- Arm one session timer for `poll_timeout()` read after draining, and feed `Input::Timeout` when it fires. `Session` computes the earliest of heartbeat, idle, handshake, deadlines and ack cadence. The WebSocket server driver uses a second timer for each transport write. The session's writer half will take over that timer in #105.
- When that timer fires while a whole message is already readable, feed the message instead of `Input::Timeout`. A late poll is the driver's delay, not the peer's silence. `Session` handles input that arrives at or past a deadline itself:
  - past the handshake deadline, any input closes with HANDSHAKE_TIMEOUT;
  - a message past the idle deadline is read and moves the deadline. Only `Input::Timeout` closes with IDLE_TIMEOUT, so a waiting CLOSE is mirrored;
  - a message at or past the heartbeat deadline also sends the due PING, so a peer that keeps the driver busy still gets one every `hb` (spec 7.4).
  - at or past a unary call's deadline, the session applies the input before expiring the call, so an answer in that input still goes out (spec 8.6).
- On WebSocket, one `Transmit` is one binary message: the session already applied the `WsFrame` envelope, batched frames across streams, and respected the `2 x max_frame` cap. The driver never splits or merges.
- On WebSocket, the transport reads at most `2 x max_frame` bytes per message (`ValidConfig::max_message`, spec 4.3), checked against each WebSocket frame header before its payload is buffered. A fragmented message is checked as each fragment arrives whole, so at most `2 x max_message` is buffered before the refusal. A longer message is fed as `Input::MessageTooLarge`, and the session closes with PROTOCOL_ERROR. The session checks every frame's Length against `max_frame` itself, from the first message.
- After `Output::Established`, the server driver makes the session reachable (the session registry, spec 13.4) once it has written the WELCOME that follows; before that nothing outside the session task can reach it (spec 14), and a session whose WELCOME write fails never becomes reachable. The driver removes the session from the registry after ending its calls and before writing any final frames, whatever ended the session.
- At the handshake deadline counted from accept, `Endpoint::serve_connection` stops reading new HTTP requests. It finishes any response in progress and then closes the connection. `pavia_axum::serve` keeps the connection available to the host. Each endpoint applies its own `slow_consumer_grace` to the contract, refusals and the 101 response, from the first blocked write through flush. The handshake deadline also caps the 101. If the 101 is still blocked then, the endpoint drops the connection before a WebSocket exists to carry HANDSHAKE_TIMEOUT. Application routes keep hyper's write behavior. The host can set its own write timeout by wrapping the accepted stream in a custom accept loop. Pipelined responses that share a flush with a Pavia response share its bound. With pipelining, middleware that collects a Pavia response body and then awaits can lose the bound while an earlier pipelined response is still flushing. The client can then stall that one response on its own connection, no longer than it can already stall a host route.
- The WebSocket server driver uses the handshake deadline until it finishes writing WELCOME. Each subsequent live write gets its own `slow_consumer_grace` period, including the PONG owed for a WebSocket PING. The driver flushes the PONG in the same turn it reads the PING. Once the session ends, the final frames and WebSocket close share a separate deadline.
- After `Output::Ended`, the driver shuts down the connection's write side and reads and drops what the peer still sends, for a bounded time. Dropping a connection with unread bytes resets it, and the peer can lose the close frame.
- On WebTransport, `Transmit.stream` names a QUIC stream the driver opened on `OpenStream`; the session never writes to a stream before asking for it.

Ordering and priority (spec 6.6) are decided inside `Session` when outputs are queued, so the starvation test is a unit test over `poll_output` order.

## Backpressure

- Outbound: the session keeps bounded queues (stream 0 queue, per-stream credit, replay buffer). When a bound is hit it emits the spec-mandated behavior (drop datagrams, `UNSUBSCRIBED` code 2, `SLOW_CONSUMER`) rather than growing. Until #105, the WebSocket server driver detects stalled writes and sends the session `Command::Close` with `SLOW_CONSUMER` after WELCOME or `HANDSHAKE_TIMEOUT` before WELCOME finishes. A sender that waits one grace period for room in a session's command or call queue requests a `SLOW_CONSUMER` close. The driver handles the request when it next polls the inbox, at most one more grace period if a write is in progress.
- Inbound: the driver decides when to stop reading a socket (spec 4.3). It tells the session with `Command::PauseIdle` / `ResumeIdle` so the idle timer follows the reader.

## Where multi-session concerns live

`pavia-proto` knows one session. Registry, users, groups, fan-out, broker, hooks and interceptors are `pavia-server`. Encode-once fan-out (spec 13.6) is a server concern that passes pre-encoded `Bytes` into each session through `Command::Notify { data: Bytes }`.

The [target encoding decision](targets.md) records where a notification is checked and what the broker envelope carries.
The [broker decision](broker.md) describes how nodes track local interest and route each envelope.

## Testing plan tied to this layout

- `wire`: vectors in both directions, byte-by-byte chunking, fuzz targets for varint, frame, header, datagram.
- `stream`: exhaustive table tests (C1.8, C1.9).
- `session`: script runner as an in-memory driver; the same scripts later run over real sockets in `pavia-server` and `pavia-client`.

## Follow-ups

- C0.2 lays out the workspace with these crates and the CI graph assertions.
- C0.4 defines the script format the in-memory driver consumes.
