# Pavia

[![CI](https://img.shields.io/github/actions/workflow/status/wolfware-labs/pavia/ci.yml?branch=main&logo=github&label=ci)](https://github.com/wolfware-labs/pavia/actions/workflows/ci.yml?query=branch%3Amain)
[![Coverage](https://img.shields.io/codecov/c/github/wolfware-labs/pavia?logo=codecov&label=coverage)](https://codecov.io/gh/wolfware-labs/pavia)
[![MSRV](https://img.shields.io/badge/rust-1.96%2B-orange?logo=rust)](Cargo.toml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)

Pavia is a real-time RPC and messaging protocol between browsers or apps and servers, with a Rust server implementation and generated clients. One persistent session carries calls in both directions and lets the server target sessions, users and groups. On top of that:

- Typed contracts in both directions, described by a machine-readable manifest that client generators consume.
- Multiplexed calls in four shapes (unary, server stream, client stream, bidirectional) with cancellation, deadlines, metadata and structured errors.
- WebTransport over HTTP/3 as the preferred binding and WebSocket as the universal fallback, with one logical protocol over both.
- Datagrams for lossy, latest-value data such as cursors and telemetry.
- Channels with durable history, gapless recovery and presence.
- Session resumption across transport loss.

The wire format is binary CBOR framed so that routers and backplanes can read envelopes without decoding payloads, which lets a broadcast be encoded once per codec.

## Install

Pavia is at 0.x: any release can change anything, so pin an exact version. The first release is 0.1.0.

```sh
cargo add pavia-server@=0.1.0
cargo install pavia-cli --version 0.1.0
npm install @pavia/client@0.1.0
```

`pavia-server` re-exports `pavia-proto` and `pavia-contract` as `pavia_server::proto` and `pavia_server::contract`, so a server needs that one dependency line. Releases and how they are made are in [CONTRIBUTING.md](CONTRIBUTING.md#releasing).

## Features

A checked item is implemented and covered by the conformance suite; the rest is planned, in roadmap order. Under an item, a checked sub-item is a part that already works on `main`, an unchecked one a part still open, and the milestone linked on the item tracks everything else.

Protocol

- [ ] Session over WebSocket: handshake, capabilities, heartbeat, close codes, rate limits ([M2](https://github.com/wolfware-labs/pavia/milestone/3))
  - [x] The WebSocket endpoint with the `pavia.1` subprotocol, and HELLO and WELCOME with version, codec and capability negotiation
  - [x] The authentication hook
  - [x] PING and PONG, the idle timeout and the frame size limit
  - [x] CLOSE in both directions and the session registry
  - [x] Origin validation
  - [ ] Rate limits
  - [ ] The REJECT of a server at capacity
  - [ ] Inbound backpressure and pipelining before WELCOME
- [ ] Unary calls and notifications in both directions, deadlines, cancellation, structured errors ([M3](https://github.com/wolfware-labs/pavia/milestone/4))
  - [x] Unary calls and notifications in both directions
  - [x] CANCEL and `max_calls`, with a separate `max_server_calls` limit in the Rust server (100 by default)
  - [x] Structured errors with typed detail
  - [x] The Rust server sets `nx` only on calls refused before their handler runs
  - [x] Deadlines on every call the TypeScript client makes or answers, and a 30-second default deadline on calls the Rust server makes. Even with `CallOptions::without_deadline`, the server waits at most one slow-consumer grace period for room in the call queue
  - [x] A panicking call or notification handler in the Rust server leaves its session serving: the call is answered INTERNAL, the notification logged
  - [x] The Rust server stops unary handlers at their deadline, with a 60-second maximum by default even when the client omits the deadline
  - [x] Panic isolation around the authenticator
  - [ ] Panic isolation around the on-connect hook
  - [ ] Call metadata, CANCEL races and idempotency keys
- [ ] Typed contracts: manifest export, fingerprint, `cbor` and `json` codecs, compatibility checker ([M4](https://github.com/wolfware-labs/pavia/milestone/5))
  - [x] Contract types mapped from Rust and manifest export
  - [x] The fingerprint with its warn and strict policies
  - [x] Typed `cbor` and `json` codecs
  - [x] [Contract compatibility checks on files](crates/pavia-cli/README.md#compare-two-contracts) with `pavia contract diff old.json new.json`
  - [ ] Fetch a published manifest and accept URL inputs
  - [x] The well-known contract endpoint
  - [x] The rules for unknown fields and open enums
- [ ] Streaming calls: server stream, client stream, bidirectional, with flow control on WebSocket ([M5](https://github.com/wolfware-labs/pavia/milestone/6))
  - [x] Server-stream calls in the Rust server and the TypeScript client, with per-stream credit on WebSocket
  - [x] Client streams and bidirectional streams in the TypeScript client, as caller
  - [x] Client streams in the Rust server
  - [x] Bidirectional streams in the Rust server
  - [x] Server, client and bidi streams in the TypeScript client, as callee
  - [x] Session end cancels every call in both directions in the Rust server, with UNAVAILABLE for its pending server calls
  - [ ] Streaming server-initiated calls in the Rust server
  - [ ] Stream cancellation and deadlines that cover a whole stream
- [ ] Targeting: sessions, users, groups, lifecycle hooks, slow-consumer handling
  - [x] Targets in the Rust server: All, sessions, users, groups, with Except
  - [x] Groups in the Rust server: idempotent add and remove, case-sensitive names, cleared at session end
  - [x] Users in the Rust server: user ID from the principal, bounded, indexed, cleared at session end
  - [x] Write deadlines in the Rust server: HANDSHAKE_TIMEOUT through WELCOME, then SLOW_CONSUMER after one grace period for a stalled write, an unwritten PONG or a sender waiting on a full command or call queue
  - [x] Handler context in the Rust server: the caller's principal, and whether its own session is in a group
  - [x] Context handle in the Rust server: notify any target, add and remove group members, and call one session from any task
- [ ] WebTransport over HTTP/3 with automatic WebSocket fallback
- [ ] Datagrams and notification lanes
- [ ] Session resumption across transport loss
- [ ] Authentication lifecycle, per-method and per-channel authorization, interceptors
- [ ] Channels with history, gapless recovery and snapshots
- [ ] Presence

Implementations

- [ ] Rust server with an axum adapter ([M7](https://github.com/wolfware-labs/pavia/milestone/8))
  - [x] `pavia-server` with its own WebSocket endpoint
  - [ ] The axum adapter
    - [x] [Mount WebSocket endpoints and serve their contracts](crates/pavia-axum/README.md)
    - [x] [Application state from the service values the app mounts](crates/pavia-axum/README.md#share-application-state)
    - [x] [Read upgrade headers, cookies, typed extensions and the peer during authentication](crates/pavia-server/README.md#upgrade-request-context)
    - [ ] Tower middleware
  - [ ] GOAWAY with graceful drain, and tracing spans per session and per call
- [ ] Typed Rust API: service and client macros, typed values, error mapping, and `pavia new` project templates ([M8](https://github.com/wolfware-labs/pavia/milestone/20))
  - [x] [`#[service]` and `#[client]` declare services and client methods on Rust traits, with `pavia-server` as the only Pavia dependency](crates/pavia-server/README.md#example)
  - [x] Typed arguments, results, stream items and error details, converted from Rust values with `#[derive(Contract)]`
  - [x] One call in a test checks the committed manifest against the services, and rewrites it when `PAVIA_UPDATE_MANIFEST=1` is set
  - [x] Mapping application error types to status codes with `?`
  - [x] Typed client proxies for the current session
  - [ ] `pavia new server` and `pavia new client` project templates
- [ ] TypeScript client generated from the manifest, tested in Chromium, Firefox and WebKit ([M4](https://github.com/wolfware-labs/pavia/milestone/5))
  - [x] `pavia codegen ts` and the `@pavia/client` runtime for unary calls, server-stream, client-stream and bidirectional calls, notifications and server-initiated calls
  - [x] Tested in Node against the Rust server
  - [x] [One import path per audience: `@pavia/client` for apps, `@pavia/client/generated` for generated code and `@pavia/client/wire` for the wire layer](clients/typescript/packages/client/README.md#entry-points)
  - [ ] Browser tests
  - [ ] Reconnect and retry policies, and a bundle size budget
- [ ] Rust client
- [ ] Multi-node deployment over NATS with JetStream
- [ ] Metrics, tracing and OpenTelemetry
- [ ] Public conformance suite for third-party implementations ([M19](https://github.com/wolfware-labs/pavia/milestone/19))
  - [x] Test vectors and scripts under `vectors/`, checked by the Rust and TypeScript test suites
  - [x] [Recorded WebSocket cases for the Rust server and TypeScript client](#conformance)
  - [ ] Packaging them for third parties and a published compatibility matrix

## Non-goals

- Compatibility with the wire formats of other real-time or RPC frameworks.
- SSE or long-polling transports.
- Client-to-client messaging without a server hop.
- Media delivery.

## Documents

- [Specification](spec/pavia-protocol.md). Every published version is kept, unchanged, under `spec/versions/`; see the [versioning policy and index](spec/README.md).
- [Roadmap](ROADMAP.md): milestones, capability IDs (`C4.7`), tests and exit criteria. Each capability is a GitHub issue and each milestone a GitHub milestone.
- [Design records](docs/design/): decisions that shape more than one issue, including the crate layout ([`sans-io.md`](docs/design/sans-io.md)) and the protocol decisions of drafts 0.8 and 0.9 ([`spec-review-2026-10.md`](docs/design/spec-review-2026-10.md)).
- [Test vectors](vectors/README.md): the frame, codec, varint and script formats every implementation is checked against.
- [Contributing](CONTRIBUTING.md) and the [review guide](.github/copilot-instructions.md): how issues, pull requests and reviews work.

## Conformance

The matrix reports recorded cases for each implementation, level, binding and codec. The [specification](spec/pavia-protocol.md#171-conformance-levels) defines levels by feature. Bindings and codecs are separate axes.

**Pass** means that at least one applicable [script](vectors/README.md#scripts-scripts) ran and every applicable case passed. Streaming and Server calls also require Core on the same binding and codec. The TypeScript client needs matching browser cases in Chromium, Firefox and WebKit. A cell without Pass makes no claim. The reason links to the issue for a failed case or names the missing evidence.

**Uncovered** lists the numbered sections in the level's definition that none of its scripts cite. A citation alone does not prove coverage of a whole section. Read Core's gaps alongside both higher levels. Some requirements have no explicit section number in the table, including framing, unary calls and notifications in Core, and stream shapes 1-3, cancellation, deadlines and WebSocket credit in Streaming.

**Updating the report.** Run `bash scripts/check-conformance.sh` with a new absolute output directory after installing the TypeScript workspace and [browser dependencies](clients/typescript/packages/e2e/README.md#run-it). Build and test from the repository root. Review `run.json`, then compare the proposed `claims.json` and `matrix.md` with the committed file and the Recorded cases subsection. Update them together and rerun in a fresh directory. CI compares both directions and never updates either file.

- [Claims](conformance/claims.json) use `version` 1 followed by `cells`. Each passing cell has four keys in order. Sort by `implementation` (`rust-server`, `typescript-client`), `level` (spec order), `binding` (`ws`) and `codec` (`cbor`, `json`). Include each tuple once.
- [Known server failures](conformance/known-failures.json) use `version` 1 followed by `failures`. Sort by unique full script `id` in ASCII order. Follow it with `step` (one-based), `verb`, `cause` (the exact runner message) and `issue` (the owning issue number). Check each difference against the case and issue before review. A listed failure still blocks Pass. A new or changed failure or an unexpected pass fails the check. After a fix, remove the reviewed entry and rerun before updating claims. Use an empty array when none remain.
- Write both files as UTF-8 JSON with the keys in the order above, two spaces per indent and one final LF. The [section list](conformance/sections.json) tracks the numbered references and their issues separately.

### Recorded cases

| Implementation | Level | WS/cbor | WS/json |
|---|---|---|---|
| Rust server | Core | [#43](https://github.com/wolfware-labs/pavia/issues/43)<br>Uncovered §7.3 [#28](https://github.com/wolfware-labs/pavia/issues/28), §7.5 [#30](https://github.com/wolfware-labs/pavia/issues/30), §7.6 [#114](https://github.com/wolfware-labs/pavia/issues/114), §7.10 [#29](https://github.com/wolfware-labs/pavia/issues/29) | Needs scripts<br>Uncovered §7.1 [#27](https://github.com/wolfware-labs/pavia/issues/27), §7.2 [#31](https://github.com/wolfware-labs/pavia/issues/31), §7.3 [#28](https://github.com/wolfware-labs/pavia/issues/28), §7.4 [#33](https://github.com/wolfware-labs/pavia/issues/33), §7.5 [#30](https://github.com/wolfware-labs/pavia/issues/30), §7.6 [#114](https://github.com/wolfware-labs/pavia/issues/114), §7.7 [#36](https://github.com/wolfware-labs/pavia/issues/36), §7.10 [#29](https://github.com/wolfware-labs/pavia/issues/29) |
| Rust server | Streaming | Needs Core<br>No direct numbered references | Needs scripts, Core<br>No direct numbered references |
| Rust server | Server calls | Needs Core<br>All numbered references cited | Needs scripts, Core<br>Uncovered §8.8 [#57](https://github.com/wolfware-labs/pavia/issues/57) |
| TypeScript client | Core | Pass<br>Uncovered §7.3 [#28](https://github.com/wolfware-labs/pavia/issues/28), §7.5 [#30](https://github.com/wolfware-labs/pavia/issues/30), §7.6 [#114](https://github.com/wolfware-labs/pavia/issues/114), §7.10 [#29](https://github.com/wolfware-labs/pavia/issues/29) | Needs browser cases<br>Uncovered §7.1 [#27](https://github.com/wolfware-labs/pavia/issues/27), §7.2 [#31](https://github.com/wolfware-labs/pavia/issues/31), §7.3 [#28](https://github.com/wolfware-labs/pavia/issues/28), §7.4 [#33](https://github.com/wolfware-labs/pavia/issues/33), §7.5 [#30](https://github.com/wolfware-labs/pavia/issues/30), §7.6 [#114](https://github.com/wolfware-labs/pavia/issues/114), §7.7 [#36](https://github.com/wolfware-labs/pavia/issues/36), §7.10 [#29](https://github.com/wolfware-labs/pavia/issues/29) |
| TypeScript client | Streaming | Pass<br>No direct numbered references | Needs scripts, browser cases, Core<br>No direct numbered references |
| TypeScript client | Server calls | Pass<br>All numbered references cited | Needs scripts, browser cases, Core<br>Uncovered §8.8 [#57](https://github.com/wolfware-labs/pavia/issues/57) |

## Repository layout

```
spec/                 the specification: editor's draft and every frozen version
vectors/              test vectors and conformance scripts shared by all implementations
docs/design/          decision records that shape more than one issue
crates/               Rust workspace members
  pavia-proto/          sans-IO core: framing, streams, session state
  pavia-contract/       type system, manifest, fingerprint
  pavia-codec/          typed codecs: contract values in the cbor and json data sections
  pavia-macros/         procedural macros, including #[derive(Contract)]
  pavia-server/         tokio runtime: session tasks, registries, auth hooks
  pavia-axum/           axum adapter
  pavia-webtransport/   HTTP/3 subset and WebTransport session layer on quinn
  pavia-codegen/        client code generation from a manifest
  pavia-cli/            the `pavia` binary
  pavia-vectors/        test support: checks the files under vectors/ (not published)
clients/              one directory per client platform, each with its own tooling
  rust/                 the `pavia-client` crate (a workspace member)
  typescript/           pnpm workspace with `@pavia/client`, the test-only `@pavia/vectors` and `@pavia/e2e`
                        (browser specs), the private example app `@pavia/example-chat`, and the private
                        demo page `@pavia/demo` (`bash scripts/demo.sh`)
examples/             loopback apps with generated TypeScript clients
  chat/                 join rooms and whisper to users (`bash examples/run.sh chat`)
  dashboard/            plot readings from a background task (`bash examples/run.sh dashboard`)
  upload/               stream a file and count bytes (`bash examples/run.sh upload`)
scripts/              repository checks used by CI
```

The Rust workspace is defined at the root and includes `crates/*`, `clients/rust` and `examples`. Crate boundaries and the rules each crate must keep are in `docs/design/sans-io.md` and in every crate's README; `scripts/check-deps.sh` verifies them.

## Working on the spec

Any edit to `spec/pavia-protocol.md` is a new spec version and lands together with the matching test vectors. See [spec/README.md](spec/README.md) before opening a PR; CI enforces the rules.

## License

Copyright (c) 2026 Wolfware LLC. Licensed under either of the Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE)) or the MIT license ([LICENSE-MIT](LICENSE-MIT)), at your option; see [NOTICE](NOTICE). Contributions are accepted under the same terms.
