# Test vectors

Language-neutral test fixtures for the Pavia protocol ([spec 17.2](../spec/pavia-protocol.md#172-test-vectors)). The Rust and TypeScript suites, the conformance runners and the `pavia` CLI all read these files. Nothing here is sent on the wire.

```
vectors/
  README.md            this file: the formats, field by field
  schema/              JSON Schema (2020-12) for each kind, plus invalid/ fixtures CI must reject
  frames/<group>.json  frame vectors
  codecs/<group>.json  codec vectors
  varints/<group>.json varint vectors
  headers/<group>.json header section vectors
  upgrades/<group>.json      HTTP upgrade vectors
  scripts/<group>.json scripts and abuse scripts
  fingerprints/<group>.json  contract fingerprint vectors
  manifests/<group>.json     manifest reading vectors
```

## Common rules

- One JSON file per group. Each file has `group` (its file name without `.json`), an optional `note`, and `cases`. The `$schema` key points at the schema the file follows.
- Every case has `id` (kebab-case, unique within its kind), `spec` (the sections it covers, for example `["5.2", "7.1"]` or `["Appendix A"]`) and `note` (one or two sentences saying what the case shows).
- Hex is lowercase. Spaces between bytes are allowed and ignored; use them to separate fields so a reviewer can check a vector against [spec 5.2](../spec/pavia-protocol.md#52-frame-layout) by eye.
- Headers and data are strings in CBOR diagnostic notation ([RFC 8949 section 8](https://www.rfc-editor.org/rfc/rfc8949#section-8)), the notation the spec uses: integer map keys, `h'...'` for byte strings, `37(h'...')` for tags, `simple(n)` and `undefined` for simple values. Only the basic notation is used: no comments, no encoding indicators, no concatenated strings.
- `direction: both` means a decoder MUST turn the hex into the decoded form and an encoder MUST turn the decoded form into exactly the hex. `decode` means only the first: the hex is something a conforming encoder never produces (keys out of deterministic order, an invalid input), or the encoding is not unique.

## Frame vectors (`frames/`)

| Field | Required | Meaning |
|---|---|---|
| `binding` | yes | `ws` or `wt` |
| `direction` | yes | `both` or `decode` |
| `hex` | yes | The input bytes. For `ws`: one WebSocket binary message, a sequence of `WsFrame`s ([spec 5.4](../spec/pavia-protocol.md#54-frames-on-websocket)). For `wt`: bytes read from one stream, frames back to back ([spec 5.3](../spec/pavia-protocol.md#53-frames-on-webtransport-streams)) |
| `fin` | `wt` only | `true` if the stream ends (FIN) after these bytes. Absent means `false` |
| `frames` | one of | The frames the decoder yields, in order. An empty list means "valid so far, needs more bytes" |
| `error` | one of | `{code, reason?}`: the close code from [spec 15.1](../spec/pavia-protocol.md#151-session-close-codes) a receiver uses. Error cases are always `decode` |

Each element of `frames`:

| Field | Meaning |
|---|---|
| `stream` | Stream ID; present for `ws`, absent for `wt` (the WebTransport stream is outside the bytes) |
| `type` | Frame type as an integer ([spec 5.6](../spec/pavia-protocol.md#56-frame-type-registry)) |
| `name` | Frame name, for readers only |
| `flags` | Flags byte as an integer |
| `header` | Diagnostic notation, or `null` for an empty header (HeaderLength 0, [spec 5.2](../spec/pavia-protocol.md#52-frame-layout)) |
| `data` | Diagnostic notation for a `cbor` data section, the exact JSON text for a `json` one, or `null` when empty |
| `codec` | `cbor` or `json`; required when `data` is not `null` |
| `data_hex` | Raw data bytes for frames whose data is opaque rather than codec-encoded (PING, PONG); `data` is then `null` |

A `both` vector's header is in deterministic encoding ([spec 5.4.1](../spec/pavia-protocol.md#541-header-section-encoding)), so the header string must decode to exactly those bytes.

## Codec vectors (`codecs/`)

A file may define named types in `types`, in the form of the manifest's `types` object ([spec 12.2](../spec/pavia-protocol.md#122-manifest-format)). Each case:

| Field | Required | Meaning |
|---|---|---|
| `type` | yes | A contract type in manifest syntax: `"u64"`, `{"list": "string"}`, `{"ref": "Message"}` |
| `direction` | yes | `both`, `decode` or `encode`. `encode` means encoding `value` in `error.codec` MUST fail; such a case carries no `cbor` or `json` |
| `value` | one of, or with `error` in an `encode` case | The value in diagnostic notation |
| `cbor` | at least one of `cbor` and `json` with `value`, except in an `encode` case; with `error` in a `decode` case | The `cbor` encoding, as hex. A `both` case without it holds a value with no `cbor` form, which an `encode` case covers |
| `json` | at least one of `cbor` and `json` with `value`, except in an `encode` case; with `error` in a `decode` case | The `json` encoding as text, compared byte for byte: compact, no insignificant whitespace. A `both` case without it holds a value with no `json` form, which an `encode` case covers |
| `error` | one of, or with `value` in an `encode` case | `{codec, reason?}`. In a `decode` case, decoding the given `cbor` or `json` input MUST fail. In an `encode` case, encoding `value` in `codec` MUST fail, and the case carries no bytes. The `reason` of an `encode` case is required and says why, and the schema and the checkers refuse any other: `not json` (json only), `reserved simple value` and `duplicate key` (cbor only), `out of range` (a value outside its type), `unknown variant` and `too deep`. The value of an `encode` case has exactly one problem in `codec`, the one `reason` names, since an encoder may name any one of the problems a value has ([spec 12.3](../spec/pavia-protocol.md#123-codec-mapping)). The checkers refuse a case whose value also has another of these problems, except that they cannot tell whether a `json` case's value also lacks a `json` form |
| `normalizes` | no | `true` on a `decode` case whose input decodes to another form of the value than the untyped item, such as a whole-second timestamp written as a float or an optional field written as `null`. Untyped checkers skip comparing the item with `value`; typed decoders still return `value` |
| `max_depth` | no | The depth limit of the receiver that decodes the case ([spec 12.3](../spec/pavia-protocol.md#123-codec-mapping)): an integer of at least 16, the depth every receiver accepts. It bounds the nesting of arrays and maps and the tags on each path. Absent means 16. Decode cases only: an `encode` or `both` case never sets it, since encoders check against 16 whatever depth they accept |
| `max_decoded` | no | The decoded-size bound of the receiver that decodes the case ([spec 12.3](../spec/pavia-protocol.md#123-codec-mapping)), an integer of at least 1 in the protocol unit: 32 for each value, map key and tag, plus the UTF-8 bytes of each text string and the bytes of each byte string. Absent means the case sets none. Decode cases only, for the reason `max_depth` has. A `decode` case with an `error` and a `max_decoded` has the `reason` `over budget`, and that `reason` requires a `max_decoded`: the input costs one more than the bound, so the receiver refuses it at the first value that takes the total past the bound, and the checkers compute that cost themselves |

The `too deep` decode refusals `depth-17-cbor`, `depth-17-json` and `any-17-tags-on-a-path-cbor` set no `max_depth`, so they assume a receiver at the floor of 16. A receiver that accepts deeper data sections runs them with a limit of 16. `depth-17-decodes-at-max-depth-17` reads the same lists with `max_depth` 17.

The `decoded-size` group pairs each shape with one `decode` case accepted at exactly its cost and one refused at the cost less one, per codec where the shape exists. A cost vector uses only shapes whose cost no receiver raises: scalars, strings, tags, definite-length `cbor` arrays, and definite-length `cbor` maps of at most 16 keys that are integers, text or byte strings. A `json` array or object, an indefinite-length `cbor` one, a larger `cbor` map and a `cbor` map with a key of another kind are left out, since a receiver may charge more for the room its decoder reserves as they grow and for the structures it keeps to check their keys (spec 12.3), so two correct receivers could differ on them. The checkers refuse a `max_decoded` case whose input holds one of those maps. No vector holds more than one decode fault, since a receiver may report any one of them (spec 12.3), and the checkers cannot tell whether an input holds a second. Each `note` gives the cost and how it adds up. The limit is the decoder's own, not a session's: a receiver may not set it below the cost of a text string of `max_frame` less one byte, and a case with a bound under that floor runs the data decoder directly.

Every value has one encoding ([spec 12.3](../spec/pavia-protocol.md#123-codec-mapping), draft 0.9): struct fields in manifest declaration order, `map` keys sorted, shortest integer and float forms, compact `json`. Codec vectors are therefore `both` unless the input is one encoders never produce, such as fields out of order, or the value has no form in a codec (an `encode` case).

## Fingerprint vectors (`fingerprints/`)

Each case gives a manifest ([spec 12.2](../spec/pavia-protocol.md#122-manifest-format)) as a JSON value and either its canonical form and fingerprint, or why canonicalization refuses it ([spec 12.5](../spec/pavia-protocol.md#125-fingerprint)).

| Field | Required | Meaning |
|---|---|---|
| `manifest` | yes | The manifest, as JSON |
| `canonical` | one of | The manifest without its `docs` fields and its top-level `name`, written with RFC 8785, compared byte for byte |
| `fingerprint` | with `canonical` | The SHA-256 of `canonical`, as 64 lowercase hex digits |
| `error` | one of | The reason for refusal, one of `invalid`, `default`, `missing` or `unsorted` |

| Error | Meaning |
|---|---|
| `invalid` | The manifest fails the reader rules in [spec 12.2](../spec/pavia-protocol.md#122-manifest-format). |
| `default` | The source spells out a default such as `"optional": false` or an empty `params` list. |
| `missing` | The source omits a collection that the writer includes even when empty. |
| `unsorted` | A named list is out of byte order. |

For a readable input with several differences, report the first one in tree order. Visit object keys in byte order and list entries by index. Check a named list's order before descending into it. For example, unsorted methods with an explicit default give `unsorted` at the list. Once the methods are sorted, the same input gives `default` at the member.

For runners that use the earlier error names, draft 0.24 changes the mapping as follows.

| Earlier error | Current error |
|---|---|
| `null`, `not_an_array`, `not_an_object`, `not_a_double` | `invalid` |
| `unsorted` for a duplicate name | `invalid` |
| `default`, `missing`, `unsorted` for distinct names | Unchanged |

## Manifest vectors (`manifests/`)

Each case gives a manifest ([spec 12.2](../spec/pavia-protocol.md#122-manifest-format)) as a JSON value that a reader either takes or refuses. They cover the limits of 12.2: a type at the depth limit, and one level past it, for each form (`list`, `map`, `option`, `tuple`, inline `struct`, and the 1-deep `ref`, empty `tuple` and fieldless `struct`) and each place a type starts; and a name at the length limit of 255 bytes, and one byte past it, for each kind of name. Every vector nests less than 64 JSON levels, the depth below which 12.2 lets no reader refuse while parsing.

| Field | Required | Meaning |
|---|---|---|
| `manifest` | yes | The manifest, as JSON |
| `error` | no | Why a reader refuses the manifest: `too_deep` (a type nests more than 32 deep, counted as 12.2 says) or `name_too_long` (a name is longer than 255 bytes). Absent means a reader takes it, and an exporter writes it back as the same JSON value |

The size limit has no vector, since a case past it would be a file over 4 MiB.

The depth cases in `limits.json` come in pairs built from one template: the at-limit case wraps the type in enough of its form (or in `list`s, for a place) to reach depth 32, and the past-limit case reaches 33 with the same form. Each case's `note` gives the count, so a new pair follows the same pattern by hand.

## Varint vectors (`varints/`)

QUIC variable-length integers ([spec 5.1](../spec/pavia-protocol.md#51-variable-length-integers)), the prefix encoding inside frames and the WebSocket envelope. Values are decimal strings, because the largest ones do not fit a JSON number that every parser reads exactly. Each case is one of:

| Fields | `direction` | Meaning |
|---|---|---|
| `hex`, `value`, optional `max` | `both` or `decode` | `hex` decodes to `value` and uses every byte, also when the caller passes `max` as its limit; for `both`, encoding `value` gives exactly `hex`, the shortest form. `decode` marks a longer form that decoders accept and encoders never write |
| `hex`, `need_more: true` | `decode` | `hex` is the start of a varint whose prefix announces more bytes than are present: the decoder asks for more input and consumes nothing |
| `hex`, `max`, `error: "above_max"` | `decode` | `hex` is a complete varint whose value is above `max`, the limit the caller passes in: the decoder MUST refuse it without reading past the varint |
| `value`, `error: "out_of_range"` | `encode` | `value` is above 2^62-1, so it has no encoding and the encoder MUST refuse it |

## Header vectors (`headers/`)

Header sections on their own, without the frame around them ([spec 5.4.1](../spec/pavia-protocol.md#541-header-section-encoding)). Frame vectors cover headers inside frames; these cover the encoding rules and every reason a receiver rejects a header. Each case is one of:

| Fields | `direction` | Meaning |
|---|---|---|
| `hex`, `header` | `both` or `decode` | `hex` decodes to `header`, given in diagnostic notation. For `both`, encoding `header` gives exactly `hex`, in core deterministic encoding. `decode` marks an encoding receivers accept and senders never write: a longer integer or float form, or keys out of order |
| `hex`, `error` | `decode` | Decoding `hex` MUST fail, and the receiver closes the session with `PROTOCOL_ERROR`. `error` names the rule that fails: `not_a_map`, `trailing_bytes`, `malformed` (not well-formed CBOR), `indefinite_length`, `tag`, `duplicate_key`, `too_deep` or `too_large` |

Either shape may set `max_size` (bytes) or `max_depth`, the limits the receiver applies. When absent, they are the defaults from spec 5.4.1: 16384 bytes and depth 16.

## Upgrade vectors (`upgrades/`)

These cases cover HTTP responses before a session starts ([spec 4.1](../spec/pavia-protocol.md#41-common-requirements)). Start with a valid request to the endpoint. Run `ws` and `any` cases on WebSocket, and `wt` and `any` on WebTransport. The Rust WebSocket tests send the request and check the response headers.

| Field | Required | Meaning |
|---|---|---|
| `binding` | yes | `ws`, `wt` or `any` for a refusal common to both |
| `allowed` | yes | Exact origins configured on this endpoint |
| `development` | yes | Whether the loopback exception is enabled |
| `origins` | yes | One `Origin` field per string, in order. An empty array omits the field. Keep duplicates separate. |
| `offer` | no | Whether to offer `pavia.1`. Defaults to true. |
| `header_filler_bytes` | no | Add one `x-fill` field with this many ASCII `a` bytes. Check that the count is an integer from 1 through 65,536 before allocating the value. |
| `status` | yes | Expected HTTP status. A successful WebSocket upgrade returns 101 and selects `pavia.1`. |

## Scripts (`scripts/`)

A script is an exchange seen from the client's side ([spec 17.2](../spec/pavia-protocol.md#172-test-vectors)). The server conformance runner plays the script against a server under test; the client conformance runner plays the server's side against a client under test.

| Field | Required | Meaning |
|---|---|---|
| `levels` | yes | One or more distinct [conformance levels](../spec/pavia-protocol.md#171-conformance-levels) the case tests directly, in any order. A streaming server call lists both `Streaming` and `Server calls`. Setup alone adds no level. |
| `binding` | yes | `ws`, `wt`, or `any` (the scenario is the same on both) |
| `codec` | yes | The codec the client offers in HELLO |
| `requires` | no | Capabilities the server under test must be configured to grant, for example `["resume"]` |
| `steps` | yes | Ordered list; each step is an object with exactly one key, the verb |

Verbs:

| Verb | Value | Meaning |
|---|---|---|
| `send` | a frame, plus optional `repeat` | Send the frame (`repeat` times, default 1). A `send` after `close_transport` opens a new transport to the same endpoint |
| `expect` | a frame pattern, plus optional `capture` | The next frame received on that stream MUST match |
| `expect_nothing_within` | `{ms}` | No frame arrives for `ms` milliseconds |
| `wait` | `{ms}` | Advance time by `ms`. Runners on an in-memory driver advance the clock; runners on a real socket sleep |
| `close_transport` | `{}` | Drop the transport without CLOSE |
| `expect_close` | `{code, within_ms}` | The transport closes with that code ([spec 15.1](../spec/pavia-protocol.md#151-session-close-codes); on WebSocket `4000 + code`) within `within_ms`. Frames received before the close are ignored |

Frames in scripts use the same fields as frame vectors, with `stream` always present. `flags` defaults to 0. `codec` is optional: a frame without it uses the case's `codec`.

**Patterns.** In an `expect` header or data string:

- `*` matches any single value.
- A map written with `...` as its last entry matches a map that has at least the listed keys with matching values; without `...` the key sets must be equal. `{15: 1, 17: "cbor", ...}` matches any WELCOME with version 1 and codec `cbor`.
- An `expect` of ERROR gives the literal key 45 (`nx`) a value other than `*`. It may omit 45 to require its absence only if the header map has no `...`, wildcard key (`*`) or captured key (`$name`). The runner also rejects an `expect` of ERROR with no header or with `header: null`.
- `$name` matches only a value equal to a capture made earlier.

**Captures.** `"capture": {"token": "header.13"}` stores the value at that path of the matched frame under the name `token`. Paths are `header` or `data` followed by `.key` segments (map keys or array indexes). A later `send` or `expect` writes `$token` where the value goes; the runner substitutes the stored CBOR value. Referring to a name that was never captured is an error in the script, reported before it runs.

**Heartbeats.** The runner answers every PING from the peer with PONG on its own ([spec 7.4](../spec/pavia-protocol.md#74-heartbeat-ping-0x04-and-pong-0x05)) and does not pass PING or PONG frames to `expect`, unless the step expects that frame type.

**Write stalls.** A WebSocket write stall ([spec 4.3](../spec/pavia-protocol.md#43-websocket-binding), [13.5](../spec/pavia-protocol.md#135-backpressure-and-slow-consumers)) has no script because it needs a peer that stops reading. Even during `wait`, the runner reads its transport and answers every PING. The server tests write deadlines with a paused clock in [session/tests.rs](../crates/pavia-server/src/session/tests.rs). In [websocket/tests.rs](../crates/pavia-server/src/websocket/tests.rs), `check_stalled_pong` checks that reads stop while a PONG is pending, and `keeps_the_owed_pong_across_a_dropped_recv` checks that the transport still owes it after the caller drops `recv`.

**Server methods.** For scripts with no `runner` or with `"runner": "server"`, start each case with a fresh server that offers the following methods. A stream item is separate from the arguments in CALL.

| Path | Kind and parameters | Behavior |
|---|---|---|
| `abuse/hold` | Server stream, no arguments, u32 items | Keep the call open without sending an item until cancellation. |
| `probe/value` | Unary, one u32 | Return the argument. |
| `probe/tell` | Notification, one u32 | Save the number and signal its arrival without replying. |
| `probe/seen` | Unary, no arguments | Wait up to two seconds for the notification and return the saved u32. Fail the case on timeout. |
| `probe/pair` | Server stream, no arguments | Yield u32 values 1 and 2 in order and end. |
| `probe/upload` | Client stream, no arguments, u32 items | Read to END and return the u32 item count. |
| `probe/echo` | Bidirectional stream, no arguments, u32 items | Echo each item and end when the caller ends. |
| `probe/wait` | Unary, no arguments, u32 result | Stay pending until the call deadline. |
| `probe/ask` | Unary, one string | Send the prompt to `callback/confirm`. Return its boolean or map an error to INTERNAL with the message "internal error" and no details. |
| `callback/confirm` | Reverse unary, one string | The script answers the prompt on the same odd stream with a boolean or the specified error. |

**Client scripts.** A file with `"runner": "client"` at the top level (`scripts/client.json`) is for the client conformance runner only; the server runner skips it, except the cases a Rust test plays by name (below). A file without `runner` is for the server runner. The steps keep the client's point of view and the same verbs, with the roles of the patterns swapped:

- `send` is a frame the client under test MUST send. Its header and data may use `*` and `...`; the runner checks the frame it receives against them.
- `expect` is a frame the runner sends to the client. It is concrete: no `*`, `...` or `$name`.
- Client scripts capture nothing.
- The first step is a `send` of HELLO.
- A `send` of CALL is concrete, header and data.
- On each of its own streams (even ID) the client sends in one order: a `send` of CALL opens the next even ID of the transport, 2 first, then 4, 6 and so on, starting again after `close_transport`. [Spec 6.1](../spec/pavia-protocol.md#61-stream-identifiers-websocket) asks only for rising even IDs from 2; the steps of 2 are how a client numbers its calls, so a script that skips an ID describes no client. Then come `send`s of ITEM and at most one `send` of END, only after a CALL with shape 2 or 3 (key 5): a client sends ITEMs and END only on a stream it opened as a client stream or a bidirectional stream ([spec 8.3](../spec/pavia-protocol.md#83-item-0x11-and-end-0x12)). A `send` of CREDIT comes only after a CALL with shape 1 or 3: a client grants credit only where ITEMs come back to it ([spec 6.4](../spec/pavia-protocol.md#64-flow-control)). A `send` of CANCEL may follow END. Nothing follows CANCEL, nor an `expect` of the server's RESULT on a unary call or a client stream, its ERROR on any call, or its END on a stream opened with shape 1: the call has ended, and the client sends nothing more for it. On a bidirectional stream each side ends its own half with END: a `send` of CREDIT or CANCEL may follow the server's END only until the client's own END, and nothing follows once both ENDs are in, in either order. No other frame is sent on the stream. A `send` of ITEM is concrete like every `send` of a CALL, with no `*` or `...` in its data.
- A `send` of CALL, END or CANCEL, and the client's RESULT or ERROR on a server stream, has no `repeat` above 1: the client sends each of them once.
- A `send` on a server stream (odd ID) is the client answering an `expect` of CALL on that stream earlier in the script, and the CALL's shape (key 5, 0 when absent) says which frames it may send. A RESULT answers a unary call or a client stream, an ERROR any call. A server stream or a bidirectional stream also takes the client's ITEMs and at most one END, while the client's own half is open; a client stream or a bidirectional stream takes its CREDIT, while the call is open. A RESULT or ERROR, or the client's END on a server stream, ends the call; on a bidirectional stream the client's END ends its half, the server's END (an `expect` of END) the other, and nothing follows once both are in. Each such CALL gets at most one RESULT or ERROR, and only a CALL on a stream above every earlier server stream of the transport can be answered ([spec 6.1](../spec/pavia-protocol.md#61-stream-identifiers-websocket)); stream numbering starts again after `close_transport`, and a CALL still open there can no longer be answered. A `send` of ITEM is concrete, as on a client's own stream.
- `handlers`, `disclose_internal_errors` and `notify_queue` appear only in client scripts. Each `handlers` key is a `service/method` path ([spec 8.1](../spec/pavia-protocol.md#81-methods-and-shapes)), and a handler's `returns` and each of its `yields` are concrete.

A client script may also set up the client methods the client answers ([spec 8.8](../spec/pavia-protocol.md#88-server-initiated-calls-capability-server-calls), [9.1](../spec/pavia-protocol.md#91-notify-0x20)):

| Field | Meaning |
|---|---|
| `handlers` | Method path to handler. A handler has `kind` (`call`, `notify`, `server_stream`, `client_stream` or `bidi_stream`) and `params`, the contract types of its parameters. A `call` handler has exactly one of `returns` (a diagnostic value, returned as type `any`), `throws` (an unexpected exception with that text) or `hangs: true` (settles only when its signal aborts, by rejecting with the signal's reason). A `notify` handler settles at once, after `settles_after_ms`, or never with `hangs: true`. A `server_stream` handler has `yields`, a list of diagnostic values it yields as type `any`, one at a time, and then ends; or, after them, `throws` (it throws an unexpected exception with that text) or `hangs: true` (it waits until its signal aborts, then rejects with the signal's reason). A `client_stream` handler has `returns`, the value it returns once the caller's END has reached it, after taking every item; or, with `returns_after: N`, as soon as it has taken N items; or, with `stops_after: N`, after it has taken N items and stopped reading them (the rest is granted back, [spec 6.3](../spec/pavia-protocol.md#63-halves-and-completion)), at the caller's END. A `bidi_stream` handler has `echo: true`, which yields each item it reads, or `yields`, a list of values it yields without reading, and then ends |
| `disclose_internal_errors` | `true` configures the client to send an unexpected exception's text as the INTERNAL message ([spec 8.4](../spec/pavia-protocol.md#84-result-0x13-and-error-0x14)) |
| `notify_queue` | Bounds on the notifications waiting for their handler: `max_notifications`, counted only while a handler has started and not settled, and `max_bytes`, each notification counted as its method name, its data, its metadata names and values and 64 bytes for each metadata entry, plus 256 bytes for its entry, a positive integer. A notification that arrives while none waits is queued whatever its counted size, so any bound lets the largest NOTIFY through. Past either bound, the client closes with LIMIT_EXCEEDED |

The runner makes the client send each frame through its API. It configures the client so that its HELLO matches the first `send`: the concrete values of keys 16 (codecs), 18 (capabilities), 24 (contract fingerprint), and 40, 48 and 49 inside 21 (`limits.window`, `limits.max_calls` and `limits.max_frame`) become the client's options. A client with handlers requests `server-calls` on its own, so a script with `handlers` lists it in HELLO's key 18. A `send` of CLOSE asks the client to close with that frame's `code` and `msg`. A `send` of PING is a frame the client sends on its own; the runner waits for it, advancing the clock on an in-memory driver, for up to 5 s. A `send` of PONG answers the PING of the `expect` before it and must arrive before the clock moves, since a client answers PING from its receive path ([spec 7.4](../spec/pavia-protocol.md#74-heartbeat-ping-0x04-and-pong-0x05)). The heartbeat rule holds in this direction too: the runner answers every PING from the client with PONG and passes neither to a step that does not name that frame type. A `send` of CALL makes the client call the method of key 2 with the elements of the data array as arguments, each of contract type `any`, and with the frame's deadline (key 4) and metadata (key 3); the result and error detail are read as `any` too. A `send` of CANCEL aborts the call on that stream, unless its CALL carried a deadline: the client then cancels on its own when the deadline passes, and the runner waits for it as for PING. A `send` of CALL with shape 1 (key 5) makes the client call a server-stream method the same way and read its items in a loop, which takes the first item as it arrives and then waits after each item it takes; the client grants each item's data bytes back with CREDIT as the loop takes it. A `send` of CREDIT on that stream is that CREDIT: when the client has not sent it yet, the loop first takes its next item. A `send` of CANCEL on that stream makes the loop leave with `break`, or, while the loop waits for an item, aborts the call as above. A `send` of CALL with shape 2 (key 5) makes the client call a client-stream method, and with shape 3 a bidirectional-stream method, passing an iterable of the items it sends: it yields the data of each later `send` of ITEM on that stream, read as `any`, once for each `repeat`, in the order of the script, and finishes at the `send` of END on that stream. A script without that `send` of END leaves the iterable open. The client takes each item from the iterable only as the frame before it has left and the send window of the stream holds it, so an `expect_nothing_within` after the last ITEM that fits shows the next one waiting for the server's CREDIT. A shape 3 call also reads the server's items in the loop of shape 1, with the same CREDIT and CANCEL sends. A `send` of CANCEL, or an `expect` of RESULT or ERROR that answers the call early, makes the client stop pulling and call the iterable's `return()`. The runner drives CALL sends of shapes 0 to 3. An `expect` of CALL on a server stream is the server calling a client method, and an `expect` of NOTIFY on stream 0 a notification to one; the client dispatches both to the case's `handlers`. A `send` of RESULT or ERROR on a server stream is the client's answer: the runner waits for it as for PING. `close_transport` drops the client's transport, and `expect_close` waits for the client to close its transport with that code.

Checks a script cannot express on the wire, such as an event the client API raises, belong in the client's own test suite, which runs the script by its `id` and checks the API alongside. The runner records when each handler starts and settles and when its signal aborts, for checks such as the order of two notification handlers.

The Rust server suite plays the client-stream cases listed in `crates/pavia-server/tests/client_stream.rs` against the server. It reads each case from the client's side, as a server script, and changes three things: HELLO's top-level open map is sent closed with the listed keys, the expected WELCOME's session ID (key 19) is matched by `*`, and the server is configured from the case's expected WELCOME (`window`, `max_calls`, `max_frame`, `hb` and `idle`). It refuses a case with a `send` that holds `*`, `...` or `$name` beyond HELLO's open map, a `send` on a server stream, or any of `handlers`, `disclose_internal_errors` and `notify_queue`. Each run of consecutive `send` steps goes out as one WebSocket message, because a server grants CREDIT by its own policy, which a client script leaves out: the server applies every frame of one message before it takes an item, so an END in that message, or an ITEM the method has not taken, keeps the grant out of the exchange.

**Abuse scripts** (`scripts/abuse.json`) drive a limit from [spec 16](../spec/pavia-protocol.md#16-defaults) past its bound and end with `expect_close`.

## Validating

CI validates every file against its schema and checks that the fixtures in `schema/invalid/` are rejected. To run the same check locally:

```
uvx check-jsonschema --schemafile vectors/schema/frames.schema.json vectors/frames/*.json
uvx check-jsonschema --schemafile vectors/schema/codecs.schema.json vectors/codecs/*.json
uvx check-jsonschema --schemafile vectors/schema/varints.schema.json vectors/varints/*.json
uvx check-jsonschema --schemafile vectors/schema/headers.schema.json vectors/headers/*.json
uvx check-jsonschema --schemafile vectors/schema/upgrades.schema.json vectors/upgrades/*.json
uvx check-jsonschema --schemafile vectors/schema/scripts.schema.json vectors/scripts/*.json
uvx check-jsonschema --schemafile vectors/schema/fingerprints.schema.json vectors/fingerprints/*.json
uvx check-jsonschema --schemafile vectors/schema/manifests.schema.json vectors/manifests/*.json
```

Schema validation checks structure only. The content is checked twice, by independent implementations in each language: `crates/pavia-vectors` (Rust) and `clients/typescript/packages/vectors` (TypeScript) each parse the diagnostic notation, lay the decoded form out as a frame and compare it with `hex`, encode or decode every codec value, encode or decode every varint, and check that scripts parse and capture every `$name` before using it. Both run with the normal test commands:

```
cargo test -p pavia-vectors
cd clients/typescript && pnpm test
```

## Adding vectors

- A behavior change updates the spec and the vectors in the same pull request ([spec README](../spec/README.md)).
- Work bytes out by hand against the spec, or print them with `pavia decode` once the CLI exists (#6), and review them field by field.
- Prefer a new case in an existing group over a new file; add a file when a new area of the spec starts.
