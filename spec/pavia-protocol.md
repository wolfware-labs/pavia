# Pavia Wire Protocol Specification

**Version:** 1 (draft 0.25; see the Changelog at the end)
**Status:** Working draft. Nothing here is frozen until the 1.0 milestone.

---

## 0. Conventions

- The key words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as in RFC 2119 / RFC 8174.
- "Peer" means either endpoint. "Client" initiates the session; "server" accepts it.
- Byte values are hexadecimal (`0x10`). Sizes use KiB/MiB (1024-based).
- CBOR examples use CBOR diagnostic notation (RFC 8949 §8).
- **[open]** marks a design decision that is deliberately unresolved and listed in §18.
- **[verify]** marks a statement about third-party behavior (browsers, libraries, drafts) that must be confirmed during implementation.

---

## 1. Overview

Pavia is a real-time RPC and messaging protocol between browsers/apps and servers. One persistent session carries calls in both directions and lets the server target sessions, users and groups. On top of that:

- **Typed contracts** in both directions, described by a machine-readable manifest (§12) so clients can be generated.
- **Multiplexed calls** with four shapes (unary, server stream, client stream, bidirectional), cancellation, deadlines, metadata and structured errors.
- **Modern transports:** WebTransport over HTTP/3 as the preferred binding, WebSocket as the universal fallback, with one logical protocol over both.
- **Datagrams** for lossy, latest-value data.
- **Channels** with durable history, gapless recovery and presence.
- **Session resumption** across transport loss.

### 1.1 Goals
1. One logical protocol, two bindings (WebTransport, WebSocket), with identical application semantics except where §4 states otherwise.
2. Binary, compact and cheap to route: envelopes are parseable without decoding user payloads, so fan-out serializes each payload once.
3. Evolvable: unknown extension frames and unknown header keys can be ignored; versions and capabilities are negotiated.
4. Implementable by third parties from this document plus the test vectors (§17).

### 1.2 Non-goals (v1)
- Compatibility with the wire formats of other real-time or RPC frameworks.
- SSE or long-polling transports.
- Client-to-client messaging without a server hop.
- Payload compression (a flag bit is reserved, §5.2).
- Media delivery (see Media over QUIC for that problem space).

---

## 2. Terminology

| Term | Meaning |
|---|---|
| **Session** | A logical connection between one client and one server, identified by a session ID. Survives transport replacement via resumption (§7.8). |
| **Anonymous session** | A session whose principal has no user ID, including sessions accepted without credentials (§13.3). |
| **Transport** | The underlying WebTransport session or WebSocket connection carrying a session. |
| **Stream** | An independent, ordered, bidirectional sequence of frames. On WebTransport, a QUIC stream; on WebSocket, a logical stream multiplexed by stream ID. |
| **Control stream** | Stream 0. Carries session, notification, channel and (on WebSocket) datagram frames. |
| **Call stream** | A stream carrying exactly one call (§8). |
| **Frame** | The protocol's unit of transmission (§5). |
| **Header section** | A CBOR map inside a frame carrying protocol fields. |
| **Data section** | Opaque bytes inside a frame carrying the user payload, encoded with the session codec. |
| **Codec** | The encoding of data sections: `cbor` or `json` (§5.5). |
| **Service** | A named set of methods, e.g. `chat`. |
| **Server method** | A method implemented by the server and invoked by clients. |
| **Client method** | A method implemented by the client and invoked by the server. |
| **Notification** | A fire-and-forget method invocation (§9). |
| **Group** | A server-side, non-durable set of sessions used for targeting. Invisible to the protocol. |
| **Channel** | A client-visible subscription topic with optional history and presence (§10). |
| **Lane** | An ordering domain for notifications (§9.2). |
| **Contract** | The set of services, client methods, channels and datagram topics an endpoint exposes, described by a manifest (§12). |

### 2.1 Layering

```
+-------------------------------------------------------------+
| Contract (manifest, types, codegen)                    §12   |
+------------------+------------------+-----------+-----------+
| Calls        §8  | Notifications §9 | Channels  | Datagrams |
|                  | + lanes          | §10       | §11       |
+------------------+------------------+-----------+-----------+
| Session: handshake, heartbeat, auth, resumption, close  §7  |
+-------------------------------------------------------------+
| Streams: IDs, lifecycle, flow control, limits           §6  |
+-------------------------------------------------------------+
| Framing: varints, frames, header/data sections          §5  |
+------------------------------+------------------------------+
| WebTransport binding    §4.2 | WebSocket binding       §4.3 |
+------------------------------+------------------------------+
```

---

## 3. Endpoints

A Pavia **endpoint** is a single URL path (e.g. `https://example.com/rt`). One session on an endpoint can reach every service registered there; services never require separate connections.

- The same path MUST be usable for both bindings: WebTransport via HTTP/3 extended CONNECT, WebSocket via upgrade.
- An endpoint MAY publish its contract manifest at `GET {path}/.well-known/pavia/contract` (§12.6).

---

## 4. Transport bindings

### 4.1 Common requirements
- Both bindings MUST run over TLS (`https`/`wss`), except `ws://` on loopback for development.
- On WebSocket upgrades and WebTransport CONNECT requests the server MUST check `Origin` against a configured allow-list (§14). A request without `Origin` bypasses this check. Otherwise the request MUST carry exactly one `Origin` field. Its value MUST match a listed origin or the development exception below. An empty list allows no origin by default.
  - An allowed origin is `null` or the [ASCII serialization](https://www.rfc-editor.org/rfc/rfc6454#section-6.2) of an HTTP or HTTPS origin. Compare the whole field value without repair, ignoring ASCII case. The default port (`:80` for HTTP or `:443` for HTTPS) may be explicit or omitted. Only a listed `null` permits `null`. A server MAY refuse to list an origin if its host name has an empty label (including a trailing dot), a label longer than 63 bytes, or more than 253 bytes in total. A server MAY also refuse to list an origin if the final label of its domain name consists entirely of digits or of `0x` or `0X` followed by zero or more hexadecimal digits.
  - The server MUST refuse multiple fields or any other value with 403, including an empty field, a list, a path, userinfo, whitespace or non-ASCII text.
  - A server MAY offer a development setting that allows HTTP and HTTPS origins on `localhost`, IPv4 addresses in `127.0.0.0/8` or `[::1]` on any valid port. This setting MUST be off by default.
- Authentication credentials MUST NOT be sent in the URL. They are sent in HELLO (§7.1). Cookies attached by the browser to the upgrade/CONNECT request MAY also be used.
- Exactly one session runs on one transport. Before HELLO a transport carries no frames except a server CLOSE; after CLOSE it carries none.
- **TLS early data (0-RTT):** servers MUST NOT process HELLO or any other frame received in TLS 1.3 / QUIC 0-RTT early data, because early data can be replayed. Servers either disable 0-RTT or defer reading until the handshake completes.
- **Pre-WELCOME pipelining:** after sending HELLO, a client MAY send further frames without waiting for WELCOME (this saves one round trip on every connect and resume). Before WELCOME a client MUST NOT send more than 64 KiB of frames after HELLO. The server MUST NOT process them before authentication succeeds; it buffers them subject to a **pre-authentication buffer limit** (default and minimum 64 KiB) and closes with LIMIT_EXCEEDED if it is exceeded. Servers MUST accept at least 64 KiB of pipelined frames. The 64 KiB floor on `max_frame` and `window` binds both peers: a server MUST NOT advertise either below 64 KiB in WELCOME, so a client that knows no server limits yet can always pipeline within them, and a client MUST NOT advertise either below 64 KiB in HELLO; a HELLO that does is malformed (§7.1). Pipelined frames carry `seq` when the client requested `resume` (§7.8); a server that does not grant `resume` ignores `seq`. On REJECT, or CLOSE received before WELCOME, everything pipelined is discarded and the client library fails pending calls locally with UNAVAILABLE (§8.4, `nx: true`). A transport loss before WELCOME arrives is not proof of that (the server may already have sent WELCOME and processed the frames). Servers MUST NOT send anything but WELCOME, REJECT or CLOSE before WELCOME.

**HTTP refusals.** A server that refuses an upgrade or CONNECT request answers with these statuses on HTTP/1.1, HTTP/2 and HTTP/3, for both bindings:

| Condition | Status |
|---|---|
| `pavia.1` not offered (§4.2, §4.3) | 400 Bad Request |
| `Origin` present and not allowed, or more than one `Origin` field | 403 Forbidden |
| Per-address rate limit (§14) | 429 Too Many Requests, with `Retry-After` |
| Request headers exceed 65,536 bytes (§14) and no other refusal in §4.1 or §4.3 applies | 431 Request Header Fields Too Large ([RFC 6585 §5](https://www.rfc-editor.org/rfc/rfc6585#section-5)) |

**Early data.** A request on the endpoint path, other than the well-known sub-path (§12.6), that carries an `Early-Data` header field (RFC 8470 §5.1) is answered `425 Too Early` on HTTP/1.1, HTTP/2 and HTTP/3, for both bindings, whatever its method and whether or not it is an upgrade or CONNECT. This answer takes precedence over every other refusal on the endpoint path: the statuses in the table above and the `426` and `405` rules of §4.3.

**Origin refusal.** For an upgrade or CONNECT request, 403 takes precedence over the other handshake refusals in §4.1 and §4.3 except 425. In particular, it precedes 426 for an unsupported `Sec-WebSocket-Version`, 400 for an invalid WebSocket key and 400 for a missing `pavia.1` offer. The 405 and 426 rules for requests that are neither upgrades nor CONNECT requests still apply (§4.3). This rule leaves the order of rate limiting relative to origin validation unspecified.

### 4.2 WebTransport binding
- The client establishes a WebTransport session to `https://host{path}` (HTTP/3 extended CONNECT, `:protocol = webtransport`).
- **Draft divergence [verify]:** as of 2026, browsers do not all speak the same WebTransport draft (Chromium and Firefox have used an early draft; Safari and the current IETF draft a later one). A conforming server MUST accept every draft version used by the browsers it claims to support. This is a transport-library concern; the Pavia protocol is identical across drafts.
- **Control stream:** the client MUST open one client-initiated bidirectional stream immediately after the session is established. This is stream 0: the client-initiated bidirectional stream with the lowest stream ID in the WebTransport session. Its first frame MUST be HELLO. The client MAY open further streams before receiving WELCOME (pipelining, §4.1); the server MUST NOT read or act on them until it has sent WELCOME, and MUST reset them on REJECT. To bound pre-authentication memory, the server SHOULD keep QUIC connection and stream flow-control windows small (e.g. 64 KiB total) until WELCOME and raise them afterwards. A server that receives a higher-numbered stream before the control stream MUST park it until the control stream arrives (up to the handshake timeout) rather than treating it as an error.
- **One session per connection:** a server MUST NOT accept more than one WebTransport session per QUIC connection: it advertises a maximum of one session and refuses further CONNECT requests on the connection. Connection-level QUIC limits are then session limits. The QUIC `MAX_STREAMS` limit for client-initiated bidirectional streams allows `max_calls` concurrent call streams plus one for the control stream.
- **Subprotocol:** clients SHOULD request `pavia.1` via the WebTransport `protocols` option where the browser supports it, and servers select it [verify browser support]. A CONNECT without a protocol list is accepted; only a list that does not contain `pavia.1` is a mismatch, refused with 400 (§4.1).
- **Idle alignment:** each endpoint advertises a QUIC `max_idle_timeout` greater than Pavia `idle` (§7.4), otherwise QUIC ends the session before Pavia can decide whether it is a transport loss. Recommended: `idle` + 15 s. The effective QUIC idle timeout is the smaller of both endpoints' values (RFC 9000 §10.1), and a browser chooses its own. A server whose client advertises a value that leaves less than 15 s of margin MUST lower WELCOME `idle` and `hb`. When the effective QUIC idle timeout is above 30 s, `idle` is at least 15 s below it. When it is 30 s or less, `idle` is half the effective timeout, so `idle` never reaches zero. In both cases `hb` is at most `idle` / 3.
- **Send order:** where the runtime exposes stream priorities (the WebTransport `sendOrder` option), the control stream MUST have the highest priority, followed by lane streams, then call streams (§6.6) [verify support].
- **Call streams:** each call uses a new bidirectional QUIC stream opened by the caller (client or server). Stream IDs are QUIC's; no Pavia stream ID appears on the wire.
- **Lane streams:** each non-zero lane uses a unidirectional stream opened by the sender (§9.2).
- **Datagrams:** use WebTransport datagrams (§11.3).
- **Flow control and stream limits** are QUIC's. The server SHOULD configure its QUIC `MAX_STREAMS` limits to match the `max_calls` it advertises in WELCOME (see above for the control stream).
- **Framing on a stream:** frames are concatenated without stream ID prefix (§5.3).
- **Closing:** a session is closed with a WebTransport session close carrying the Pavia close code (§15.1) as the application error code and a UTF-8 reason.
- **Local development:** browsers accept self-signed certificates for WebTransport only via the `serverCertificateHashes` option, which imposes certificate constraints (short validity, specific key types) [verify current constraints]. Server tooling SHOULD provide a development mode that generates a compliant certificate and prints its hash.

### 4.3 WebSocket binding
- The client connects to `wss://host{path}` with `Sec-WebSocket-Protocol: pavia.1`. The server MUST select `pavia.1` or refuse the upgrade with 400 (§4.1).
- HTTP/1.1 upgrade MUST be supported by servers. WebSockets over HTTP/2 (RFC 8441) and HTTP/3 (RFC 9220) MAY be supported.
- The subprotocol name identifies the **framing** version (§5); protocol semantics within that framing are negotiated by `versions` in HELLO (§7.1). A new framing would be `pavia.2`.
- An HTTP/1.1 request on the endpoint path that is not a WebSocket upgrade MUST be answered `426 Upgrade Required` (with `Upgrade: websocket`). Over HTTP/2 and HTTP/3, a request on the path that is not an extended CONNECT MUST be answered `405 Method Not Allowed` (with `Allow: CONNECT`). The well-known sub-path (§12.6) is exempt from both rules. A request on the endpoint path that carries an `Early-Data` header field is answered `425 Too Early` instead, whatever its version or method (§4.1); the well-known sub-path is exempt from this rule too.
- Servers MUST NOT negotiate `permessage-deflate` in v1 (compression of credential-bearing frames alongside attacker-influenced data enables CRIME/BREACH-class attacks; see §18 for future compression).
- Only **binary** WebSocket messages are allowed. A text message is a PROTOCOL_ERROR.
- A WebSocket message contains **one or more complete frames**, each prefixed by its stream ID (§5.4). A frame MUST NOT be split across WebSocket messages. Senders MAY batch frames of different streams into one message. A WebSocket message MUST NOT exceed `2 × max_frame` bytes; receivers enforce this before buffering (PROTOCOL_ERROR).
- **Client send backpressure:** the browser `WebSocket` API has no send backpressure. A client runtime MUST watch `bufferedAmount` (or use `WebSocketStream` where available) and treat a high-water mark (default 1 MiB) as "no credit": until the buffer drains it holds frames of scheduling classes 3 to 5 (§6.6: new CALLs and ITEMs, NOTIFY, control requests, datagrams, with the datagram coalescing rules of §11.4); frames of classes 1 and 2 (PING, PONG, CLOSE, CANCEL, CREDIT, RESULT, ERROR, END, ACK) are always written.
- All streams, including stream 0, are multiplexed by stream ID (§6.1).
- Per-stream flow control uses CREDIT frames (§6.4).
- Datagrams are emulated with DATAGRAM frames on stream 0 (§11.4).
- Lane streams are multiplexed like call streams and provide no independence on WebSocket, because TCP delivers everything in order (§9.2).
- **Closing:** send CLOSE (§7.7), then a WebSocket close with code `4000 + pavia_close_code` (§15.1).
- **Inbound backpressure:** a server whose unprocessed inbound bytes for a session exceed a limit (default 1 MiB) stops reading the socket, letting TCP apply backpressure. While it is not reading it MUST pause its own idle timer for that session (it cannot see PONGs), and it MUST resume reading within the slow-consumer grace period (§13.5) or close with SLOW_CONSUMER.
- **Write stall:** if a write to the WebSocket does not complete within the slow-consumer grace period (§13.5), the server MUST close the session with SLOW_CONSUMER (no resumption). This includes the PONG owed for a WebSocket PING. The server attempts to send CLOSE for a short, bounded time, then drops the transport. The handshake timeout bounds all writes through WELCOME instead (§7.1).

### 4.4 Transport selection (client behavior)

Clients that support both bindings SHOULD use this algorithm:

1. If WebTransport is available in the runtime and the origin is not in the client's **WebTransport failure cache**, start a WebTransport attempt.
2. Start a WebSocket attempt either when the WebTransport attempt fails or after a **head-start delay** (default 250 ms), whichever comes first.
3. The first attempt to receive WELCOME wins. The loser is closed with close code NORMAL (or abandoned if not yet established). While more than one attempt is in flight, a client sends only HELLO on each; it pipelines further frames (§4.1) only on an attempt that is the only one in flight, so the same frame is never processed by two sessions.
4. If WebTransport failed or lost the race, record the origin in the failure cache for a configurable period (default 24 h), so future sessions go straight to WebSocket.
5. Resumption (§7.8) MAY switch bindings: a session started on WebTransport can resume on WebSocket and vice versa.
6. WELCOME MAY carry `transports` (key 46), the bindings the server offers on this endpoint. A client that connected over WebSocket and sees `webtransport` listed SHOULD shorten the failure-cache entry for the origin so that it expires 1 h after the failure was recorded (the hint never extends an entry); a lost race is not proof that WebTransport is blocked.

Rationale: some networks block UDP, and a failed QUIC handshake can take seconds to time out. Racing hides that delay.

### 4.5 Binding differences (normative summary)

| Aspect | WebTransport | WebSocket |
|---|---|---|
| Head-of-line blocking between calls | None | Present (TCP) |
| Flow control | QUIC native | CREDIT frames |
| Datagrams | Real, unreliable | Emulated, reliable, coalesced |
| Lanes | Independent streams | Accepted, no independence |
| Network migration (Wi-Fi ↔ cellular) | QUIC connection migration [verify browser support] | Requires resumption |
| Stream IDs on wire | No | Yes |

---

## 5. Framing

### 5.1 Variable-length integers
All integers in frame prefixes use the QUIC variable-length integer encoding (RFC 9000 §16): the two most significant bits of the first byte give the length (1, 2, 4 or 8 bytes); values range up to 2^62−1. Encoders MUST use the shortest encoding. Decoders MUST accept any valid encoding in length fields but MUST reject values exceeding configured limits before allocating.

### 5.2 Frame layout

```
Frame {
  Type          (8 bits),
  Flags         (8 bits),
  Length        (varint),       // length of Payload in bytes
  Payload {
    HeaderLength (varint),      // length of Header in bytes; may be 0
    Header       (HeaderLength bytes, CBOR map),
    Data         (Length - size(HeaderLength) - HeaderLength bytes)
  }
}
```

- **Type:** see the registry (§5.6).
- **Flags:** all bits reserved in v1. Senders MUST set them to 0. Receivers MUST ignore unknown flag bits. Bit 0 is the least significant bit (mask 0x01). Bit 0 is reserved for a future "data compressed" flag (§18, item 1, deferred).
- **Header:** a CBOR map (§5.4.1). An empty header is encoded as HeaderLength = 0 (not as an empty map).
- **Data:** opaque bytes interpreted per frame type and the session codec. May be empty.
- **`max_frame`** (§7.1, §7.2) bounds the Length field, that is the payload bytes: the HeaderLength varint, the header and the data. The Type, Flags and Length prefix and, on WebSocket, the stream ID (§5.4) are not counted. A receiver checks Length against `max_frame` before buffering the payload.

### 5.3 Frames on WebTransport streams
Frames are written back-to-back on the stream. A receiver reads Type, Flags, Length, then Length bytes. A stream ending (FIN) in the middle of a frame is a PROTOCOL_ERROR.

### 5.4 Frames on WebSocket

```
WsFrame {
  StreamId (varint),
  Frame    (as §5.2)
}
```

A WebSocket binary message is a sequence of one or more `WsFrame`s. Leftover bytes that don't form a complete WsFrame are a PROTOCOL_ERROR.

#### 5.4.1 Header section encoding
- The header is a CBOR map with **unsigned integer keys** from the key registry (§5.7), except where a field is defined as a nested map with text keys.
- Senders MUST use CBOR core deterministic encoding (RFC 8949 §4.2.1): definite lengths, shortest integer forms, sorted keys. This makes golden test vectors byte-exact.
- Receivers MUST reject indefinite-length items in headers, MUST enforce a maximum header size (default 16 KiB) and nesting depth (default 16), and MUST ignore unknown keys.
- Depth counts nested arrays and maps; the outermost item has depth 1; tags do not add depth. The same counting applies to data sections (§12.3), which also bound the tags along each path separately.
- A header whose HeaderLength exceeds the remaining payload, that is not exactly one CBOR map, or that contains duplicate keys, indefinite-length items or tags, or that exceeds the size or depth limit, is a PROTOCOL_ERROR. Two keys of one map are duplicates when the rule of §12.3 makes them one key, so 1.0 written as a half and as a single float is one key in a header too.
- Receivers SHOULD accept non-deterministic but otherwise valid encodings.

### 5.5 Data section and codecs
The codec is negotiated in the handshake (§7.1-7.2) and applies to every data section in the session.

| Codec | Requirement | Data section |
|---|---|---|
| `cbor` | MUST be supported by all implementations; default | One CBOR data item |
| `json` | SHOULD be supported; intended for debugging | One JSON value, UTF-8 text |

The mapping of contract types to each codec is defined in §12.3, including the encoding order that makes data sections byte-exact across implementations. The header section is **always CBOR** regardless of codec, so routers, backplanes and logs can parse envelopes without decoding payloads.

### 5.6 Frame type registry

Types `0x00-0x7F` are **must-understand**: an unknown type in this range is a PROTOCOL_ERROR. Types `0x80-0xFF` are **extensions**: unknown ones MUST be ignored (the frame is skipped using Length). Type 0x80 is reserved for a future METHOD_BIND extension frame (§18, item 2).

| Type | Name | Stream | Direction | Section |
|---|---|---|---|---|
| 0x01 | HELLO | 0 | C→S | §7.1 |
| 0x02 | WELCOME | 0 | S→C | §7.2 |
| 0x03 | REJECT | 0 | S→C | §7.3 |
| 0x04 | PING | 0 | both | §7.4 |
| 0x05 | PONG | 0 | both | §7.4 |
| 0x06 | GOAWAY | 0 | S→C | §7.6 |
| 0x07 | CLOSE | 0 | both | §7.7 |
| 0x08 | AUTH_REFRESH | 0 | C→S | §7.5 |
| 0x09 | AUTH_RESULT | 0 | S→C | §7.5 |
| 0x0A | ACK | 0 | both | §7.8 (also piggybacked via key 44) |
| 0x0B | AUTH_EXPIRING | 0 | S→C | §7.5 |
| 0x0C | REQUEST_ERROR | 0 | S→C | §7.9 |
| 0x10 | CALL | call | both | §8.2 |
| 0x11 | ITEM | call | both | §8.3 |
| 0x12 | END | call | both | §8.3 |
| 0x13 | RESULT | call | callee→caller | §8.4 |
| 0x14 | ERROR | call | callee→caller | §8.4 |
| 0x15 | CANCEL | call | caller→callee | §8.5 |
| 0x16 | CREDIT | call (WS only) | both | §6.4 |
| 0x20 | NOTIFY | 0 or lane | both | §9 |
| 0x21 | LANE_OPEN | lane | both | §9.2 |
| 0x30 | SUBSCRIBE | 0 | C→S | §10.2 |
| 0x31 | SUBSCRIBED | 0 | S→C | §10.2 |
| 0x32 | UNSUBSCRIBE | 0 | C→S | §10.3 |
| 0x33 | UNSUBSCRIBED | 0 | S→C | §10.3 |
| 0x34 | PUBLICATION | 0 | S→C | §10.4 |
| 0x35 | PRESENCE | 0 | S→C | §10.6 |
| 0x40 | DATAGRAM | 0 (WS) / datagram (WT) | both | §11 |
| 0x41 | DGRAM_BIND | 0 | both | §11.2 |

A frame received on the wrong kind of stream, or in the wrong direction, is a PROTOCOL_ERROR.

### 5.7 Header key registry

| Key | Name | CBOR type | Used in |
|---|---|---|---|
| 1 | `rid` | uint | Control requests/responses (§7.9) |
| 2 | `method` | text | CALL, NOTIFY |
| 3 | `meta` | map text → (text / bytes) | CALL, RESULT, ERROR, END, NOTIFY, SUBSCRIBE |
| 4 | `deadline` | uint (ms, relative) | CALL |
| 5 | `shape` | uint (§8.1) | CALL |
| 6 | `code` | uint | REJECT, ERROR, CLOSE, GOAWAY, REQUEST_ERROR, UNSUBSCRIBED, AUTH_RESULT |
| 7 | `msg` | text | same as `code` |
| 8 | `lane` | uint | LANE_OPEN |
| 9 | `channel` | text | channel frames |
| 10 | `epoch` | text | SUBSCRIBED, SUBSCRIBE `since` |
| 11 | `offset` | uint | SUBSCRIBED, PUBLICATION, SUBSCRIBE `since` |
| 12 | `seq` | uint | Sequenced frames (§7.8; per lane, per direction), DATAGRAM (per key) |
| 13 | `token` | bytes or text | auth, resume |
| 14 | `versions` | array of uint | HELLO |
| 15 | `version` | uint | WELCOME |
| 16 | `codecs` | array of text | HELLO |
| 17 | `codec` | text | WELCOME |
| 18 | `caps` | array of text | HELLO, WELCOME |
| 19 | `session` | text | WELCOME, `resume` map, presence entries |
| 20 | `resume` | map {13: token, 19: session, 44: ack, 53: lost?} | HELLO |
| 21 | `limits` | map uint → uint: {48: max_calls, 49: max_frame, 50: max_subs, 51: max_dgram, 40: window} (§7.2) | HELLO, WELCOME |
| 22 | `hb` | uint (ms) | WELCOME |
| 23 | `idle` | uint (ms) | WELCOME |
| 24 | `contract` | bytes (32) | HELLO, WELCOME |
| 25 | `credit` | uint (bytes) | CREDIT |
| 26 | `recovered` | bool | SUBSCRIBED |
| 27 | `presence` | bool | SUBSCRIBE |
| 28 | `kind` | uint | PRESENCE |
| 29 | `key` | uint | DGRAM_BIND, DATAGRAM (WS) |
| 30 | `name` | text | DGRAM_BIND, `client` map |
| 31 | `retry` | uint (ms) | REJECT, GOAWAY |
| 32 | `url` | text | GOAWAY |
| 33 | `auth` | map {35: scheme, 13: token} | HELLO, AUTH_REFRESH |
| 34 | `client` | map {30: name, 52: version} | HELLO (e.g. `{30: "pavia-ts", 52: "0.3.0"}`) |
| 35 | `scheme` | text | inside `auth` (§7.1), e.g. `"bearer"` |
| 36 | `user` | text | WELCOME (optional echo of authenticated user ID) |
| 37 | `resume_window` | uint (ms) | WELCOME |
| 38 | `expires` | uint (ms until expiry) | AUTH_RESULT, AUTH_EXPIRING |
| 39 | (unassigned) | | Was `last_stream`; removed in draft 0.3 |
| 40 | `window` | uint (bytes) | inside `limits` (§6.4) |
| 41 | `since` | map {10: epoch, 11: offset} | SUBSCRIBE |
| 43 | `resumed` | bool | WELCOME |
| 44 | `ack` | map uint → uint (lane → highest contiguous seq received) | ACK; MAY be piggybacked on any sequenced frame (§7.8) |
| 45 | `nx` | bool | ERROR: `true` means the callee guarantees the handler never ran (§8.4) |
| 46 | `transports` | array of text (`"websocket"`, `"webtransport"`) | WELCOME (§4.4) |
| 48 | `max_calls` | uint | inside `limits` |
| 49 | `max_frame` | uint (bytes) | inside `limits` |
| 50 | `max_subs` | uint | inside `limits` |
| 51 | `max_dgram` | uint (bytes) | inside `limits` |
| 52 | `version` (text) | text | inside `client` |
| 53 | `lost` | array of uint (lane numbers) | WELCOME, `resume` map (§7.8) |

Keys 1-1023 are reserved for this specification. Keys ≥ 1024 are available for extensions and MUST be ignored if unknown. Keys 39 and 42 are unassigned; unassigned keys below 1024 MUST NOT be used by extensions.

---

## 6. Streams

### 6.1 Stream identifiers (WebSocket)
- Stream **0** is the control stream. It exists from the start of the transport and is never closed independently of the session.
- Client-initiated call and lane streams use **even** IDs ≥ 2; server-initiated ones use **odd** IDs ≥ 1.
- Each initiator's IDs MUST be strictly increasing. IDs MUST NOT be reused within a transport.
- A stream is opened by the first frame carrying a new ID. That frame MUST be CALL (call stream) or LANE_OPEN (lane stream).
- A non-opening frame for a stream ID at or below the initiator's highest opened ID that is not currently open MUST be ignored (to tolerate races); an opening frame for such an ID is a PROTOCOL_ERROR. Receivers therefore need only the highest opened ID per initiator, not a set of closed IDs. Frames for a stream ID above that, other than an opening frame, are a PROTOCOL_ERROR.
- On resumption over a new transport, stream ID numbering restarts; streams do not survive transport loss (§7.8).

### 6.2 Control stream rules
- The first frame from the client MUST be HELLO; the first frame from the server MUST be WELCOME, REJECT or CLOSE.
- The server sends no frame other than WELCOME, REJECT or CLOSE before the handshake completes. The client MAY pipeline frames after HELLO (§4.1); they are processed only after WELCOME, in order.
- On WebTransport, a FIN or reset of the control stream that was not preceded by CLOSE is a transport loss (§7.7): the session detaches if resumption is enabled and ends otherwise. Only CLOSE ends a session with no possibility of resumption.

### 6.3 Call stream lifecycle

Each call stream has two halves: **caller → callee** (request half) and **callee → caller** (response half).

| Shape | Request half | Response half |
|---|---|---|
| Unary (0) | CALL (half closed by CALL itself) | RESULT or ERROR |
| Server stream (1) | CALL (half closed by CALL itself) | ITEM* then END, or ERROR at any point |
| Client stream (2) | CALL, ITEM*, END | RESULT or ERROR |
| Bidirectional (3) | CALL, ITEM*, END | ITEM* then END, or ERROR at any point |

- **Terminal frames:** RESULT, ERROR and callee-side END close the response half. END and CANCEL close the request half. For unary and server-stream calls CALL itself closes the request half, so CALL counts as the request half's terminal frame for the FIN rule below.
- A call is **complete** when both halves are closed, or when the callee sends RESULT or ERROR before the request half closed. On WebTransport, each side also FINs its QUIC send side after its terminal frame.
- On a bidirectional call, a callee END sent while the request half is open closes only the response half. The call completes when the caller closes the request half with END or cancels it (CANCEL, or a reset on WebTransport). Only RESULT or ERROR completes a call before the request half closes.
- A callee that has sent END on a bidirectional call and takes no more of the caller's ITEMs SHOULD discard every ITEM it has not taken, both those queued when it sent END and those that arrive later, and grant their credit back (§6.4), so a caller that is still sending is never stalled.
- A callee whose application has stopped taking the caller's ITEMs on a client-stream or bidirectional call before the call completes MAY discard them in the same way, every ITEM it has not taken and those that arrive later, granting their credit back; it still answers the call.
- The callee MAY close the response half (RESULT/ERROR) before the request half is closed, e.g. rejecting a client stream early. The request half is then closed implicitly: the callee frees the stream when it sends the terminal frame, the caller MUST stop sending ITEMs, and ITEMs or END already in flight are handled as frames on a closed stream (§6.1). On WebTransport the callee SHOULD send STOP_SENDING and the caller resets its send side.
- Any frame after a terminal frame in the same half is a PROTOCOL_ERROR while the stream is open, except CANCEL, which the caller MAY send after END until the response half closes (§8.5). Once the call is complete, §6.1 applies.
- On WebTransport, a QUIC stream reset (RESET_STREAM) by the caller MUST be treated as CANCEL; by the callee, as ERROR with code UNAVAILABLE unless a Pavia terminal frame was already received. A FIN on a half before its terminal frame (at a frame boundary, §5.3) is handled like RESET_STREAM on that half. A reset or FIN that arrives after the call is complete is ignored.

### 6.4 Flow control

**WebTransport:** QUIC stream and connection flow control apply. Pavia adds nothing.

**WebSocket:** per-stream credit applies to **call streams only**.
- Each call stream starts with a send window in each direction, its **initial credit**: `max(window, max_frame - 1)` of the receiver's advertised values. Frames sent **to the server** use the server's `window` and `max_frame` (WELCOME `limits`), frames sent **to the client** use the client's (HELLO `limits`, defaults 256 KiB and 1 MiB, §16). The same rule applies to `max_frame` itself: each side's advertised value bounds frames sent to it. `max_frame - 1` is the largest data section whose frame fits in `max_frame` (an ITEM with an empty header has a payload one byte larger than its data section, §5.2), so the initial credit admits any ITEM that can be framed. Both peers compute the same initial credit from HELLO and WELCOME. With the defaults it is 1,048,575 bytes.
- Only **ITEM data sections** consume credit. CALL, RESULT, ERROR, END, CANCEL and CREDIT do not.
- A sender MUST NOT send an ITEM whose data section exceeds its remaining window. It waits for CREDIT.
- A receiver grants more window with `CREDIT {25: increment}` on the same stream ID. Receivers SHOULD grant credit as the application consumes items, or as a callee discards them (§6.3), not as bytes arrive, so that backpressure reaches the sender.
- An ITEM larger than the sender's current window waits for CREDIT like any other. A receiver MUST eventually grant back, as the application consumes items, the credit those items used. Since the initial credit covers the largest data section whose frame fits in `max_frame`, a blocked stream then always regains enough credit for any ITEM that can be framed. An ITEM whose frame payload (Length, §5.2) would exceed the receiver's `max_frame` is rejected locally with RESOURCE_EXHAUSTED and never sent. The rejection is reported only to the producing code; the call stays open.
- A CREDIT increment of 0 is a PROTOCOL_ERROR.
- A send window above 2^31 - 1 bytes is a PROTOCOL_ERROR, whether CREDIT frames raise it there or HELLO or WELCOME advertise a `window` above it (§7.1, §7.2). The peer receiving CREDIT adds each increment without overflow and closes with PROTOCOL_ERROR once its window passes the ceiling.
- A CREDIT on an open call stream on which the peer receiving it sends no more ITEMs (a unary call, a direction the shape gives no ITEMs, a half that has ended or been cancelled) is ignored, with no change of state. A CREDIT on a closed stream ID follows §6.1.
- The ITEM bytes in flight toward a peer are bounded by `max_calls × max(window, max_frame - 1)` of that peer's values; there is no session-level credit (§18, item 7). With the defaults that is 100 × (1 MiB - 1) = 104,857,500 bytes.
- Exceeding the window is a PROTOCOL_ERROR.
- Stream 0 has no credit. Its backpressure is governed by the slow-consumer policy (§13.5).

### 6.5 Concurrency limits
- WELCOME `limits.max_calls` is the maximum number of concurrently open call streams the **client** may initiate. HELLO `limits.max_calls` is the same for server-initiated calls.
- Client-initiated calls on WebTransport: enforced by QUIC `MAX_STREAMS` (§4.2); the advertised value is informational.
- Client-initiated calls on WebSocket: a CALL exceeding the limit MUST be answered immediately with ERROR RESOURCE_EXHAUSTED (`nx: true`); the stream then closes normally for every shape (§6.3).
- Server-initiated calls: the server MUST NOT exceed the client's `max_calls` on either binding, because a browser client cannot set its own QUIC limits. A server-initiated call beyond it fails locally with RESOURCE_EXHAUSTED and `nx: true`.
- **Open/cancel rate:** independent of concurrency, servers MUST rate-limit stream opens (CALL and LANE_OPEN on WebSocket, peer-opened QUIC streams on WebTransport) and CANCELs per session (default 1,000 per 10 s combined, as a token bucket, §16). A CALL immediately followed by CANCEL is cheap for the attacker and not for the server (the HTTP/2 "rapid reset" pattern). Exceeding the rate → CLOSE LIMIT_EXCEEDED.

### 6.6 Sender scheduling
A transport has one writer; without rules, a bulk stream starves the frames that keep the session healthy.
- Priority classes, highest first: (1) PING, PONG, CLOSE; (2) CANCEL, CREDIT, RESULT, ERROR, END, ACK; (3) all other control-stream and lane-stream frames (HELLO, WELCOME, REJECT, GOAWAY, AUTH_*, REQUEST_ERROR, NOTIFY, LANE_OPEN, channel frames, DGRAM_BIND); (4) ITEM and CALL data, round-robin across streams; (5) emulated datagrams (§11.4).
- On WebSocket the sender MUST apply this ordering when choosing the next frame to write. On WebTransport the classes are approximated by stream priorities (control, then lanes, then calls; §4.2): terminal frames on call streams share their stream's priority, and only class 1, which travels on the control stream, keeps strict precedence.
- **Write batching:** senders SHOULD flush when the queue drains rather than per frame, so that bursts of small frames are batched into one WebSocket message or QUIC packet without adding latency.

---

## 7. Session

### 7.1 HELLO (0x01, C→S)

First frame on the control stream. Header fields:

| Key | Field | Req. | Notes |
|---|---|---|---|
| 14 | `versions` | MUST | Protocol major versions the client supports, e.g. `[1]` |
| 16 | `codecs` | MUST | In preference order, e.g. `["cbor", "json"]` |
| 18 | `caps` | SHOULD | Capabilities requested (§7.10) |
| 21 | `limits` | SHOULD | Client-side limits applying to frames sent to the client, same keys as in WELCOME (§7.2): `max_calls` (server-initiated calls), `max_frame`, `window` (WS credit), `max_dgram` |
| 24 | `contract` | SHOULD | SHA-256 fingerprint of the manifest the client was generated from (§12.5) |
| 33 | `auth` | MAY | `{35: "bearer", 13: "<token>"}` |
| 20 | `resume` | MAY | `{13: resume_token, 19: session_id, 44: ack_map, 53: lost?}` to resume a session (§7.8) |
| 34 | `client` | SHOULD | Client library name and version |

Data section: empty in v1.

`versions` lists protocol major versions. Compatible revisions (1.x) do not change it; their additions are negotiated as capabilities (§7.10).

A HELLO whose `limits` advertise `max_frame` or `window` below 64 KiB violates the floor of §4.1. It is a malformed frame, handled like any other malformed frame as a PROTOCOL_ERROR (§5.4.1, §15.1). So is a HELLO whose `limits` advertise `window` above 2^31 - 1 or `max_frame` above 2^31: the ceiling keeps every send window, `max_frame - 1` included, within 2^31 - 1 (§6.4).

The server MUST end the handshake by sending WELCOME, REJECT or CLOSE within the **handshake timeout** (default 10 s) from transport establishment. If the timeout expires first, the server MUST close with HANDSHAKE_TIMEOUT. A CLOSE with INTERNAL for an out-of-bounds user ID (§13.3) ends the handshake. The timeout covers receiving HELLO, authentication and the on-connect hook (§13.4), and so bounds the lifetime of all pre-authentication state (§4.1).

### 7.2 WELCOME (0x02, S→C)

| Key | Field | Req. | Notes |
|---|---|---|---|
| 15 | `version` | MUST | Highest version present in both sides' lists |
| 17 | `codec` | MUST | First codec in the client's list the server supports |
| 18 | `caps` | MUST | Capabilities granted (§7.10); on resumption, the original grant (§7.8) |
| 19 | `session` | MUST | Session ID: public, stable across resumption, unique per endpoint across all nodes (≥ 96 bits of randomness or a node-prefixed counter), text, URL-safe `[A-Za-z0-9_-]`, ≤ 64 chars. Never a credential. |
| 13 | `token` | MUST if `resume` cap granted | Resume token: secret, ≥128 bits random, rotated on every WELCOME |
| 21 | `limits` | MUST | Server limits, a map with integer keys: `max_calls` (48), `max_frame` (49), `max_subs` (50), `max_dgram` (51), and on WebSocket `window` (40, initial per-stream credit, §6.4). Prose in this document writes them as `limits.max_frame` and so on |
| 22 | `hb` | MUST | Heartbeat interval in ms |
| 23 | `idle` | MUST | Idle timeout in ms |
| 37 | `resume_window` | MUST if `resume` granted | How long the server keeps a detached session |
| 24 | `contract` | SHOULD | Server's manifest fingerprint |
| 36 | `user` | MAY | Authenticated user ID, if any: text, 1 to 255 bytes (§13.3) |
| 43 | `resumed` | MUST when resuming | `true` if HELLO.resume succeeded |
| 44 | `ack` | MUST when resumed | Per-lane highest contiguous seq the server received from the client (§7.8) |
| 53 | `lost` | MUST when resumed and a gap was recorded for frames toward the client | Lanes with a gap (§7.8) |
| 46 | `transports` | MAY | Bindings offered on this endpoint (§4.4) |

- The server MUST NOT send WELCOME before authentication (if required) has succeeded.
- WELCOME `limits` follow the same floor and ceilings as HELLO's (§4.1, §7.1): `max_frame` and `window` at least 64 KiB, `window` at most 2^31 - 1 and `max_frame` at most 2^31. A WELCOME outside them is a malformed frame, a PROTOCOL_ERROR.
- After WELCOME, both sides may open streams and send any frame permitted by the granted capabilities.
- **Contract mismatch:** if fingerprints differ, the server applies its policy: `warn` (default; proceed) or `strict` (REJECT with CONTRACT_MISMATCH). Under `strict`, a HELLO without `contract` is treated as a mismatch; under `warn` it is logged. A server without a manifest omits key 24 and never rejects on fingerprints. Clients SHOULD surface a mismatch warning to developers.

### 7.3 REJECT (0x03, S→C)
Sent instead of WELCOME. Fields: `code` (§15.1), `msg`, optional `retry` (minimum ms before retrying, with the jitter of §7.6). The server closes the transport after sending REJECT. Typical codes: UNSUPPORTED_VERSION, UNAUTHENTICATED, FORBIDDEN, RESUME_FAILED, CONTRACT_MISMATCH, LIMIT_EXCEEDED (e.g. server at capacity, with `retry`).

A client receiving REJECT with RESUME_FAILED MUST start a new session (HELLO without `resume`); all session-scoped state is lost, and channels must be recovered via §10.5.

### 7.4 Heartbeat: PING (0x04) and PONG (0x05)
- Each peer MUST send PING if it has sent nothing on the transport for `hb` ms (default 15,000).
- PING's data section MAY carry up to 8 opaque bytes; PONG MUST echo them. This allows RTT measurement. A PING whose data section exceeds 8 bytes is a PROTOCOL_ERROR.
- A peer MUST answer every PING with PONG promptly, even under backpressure.
- On WebTransport the server may advertise lower `idle` and `hb` values to fit the client's QUIC idle timeout (§4.2).
- If a peer receives nothing at all for `idle` ms (default 45,000), it MUST close with IDLE_TIMEOUT (or, if resumption is enabled, treat the transport as lost, §7.8).
- Any received frame, on any stream, resets the idle timer.
- **Server-driven liveness for browsers:** browsers throttle timers in background tabs (to as little as once per minute), so a client's own PING timer is unreliable. A client MUST answer PING from its receive path (never from a timer), and a browser client SHOULD NOT declare the server dead purely on a timer: after a suspected gap it sends PING and waits one `hb` for PONG before treating the transport as lost. Servers therefore drive liveness: they PING on schedule and judge the client by PONGs. Server implementations SHOULD tolerate late PONGs from clients that report a browser user agent by using the full `idle` window rather than a shorter PONG deadline.
- **PING rate limit:** a peer receiving more than 10 PINGs in `hb` ms without any other traffic SHOULD close with LIMIT_EXCEEDED (the gRPC "too many pings" lesson). As a token bucket (§16): capacity 10, refilled at 10 per `hb`, one token per received PING; any other received frame refills the bucket to capacity. A PING that finds the bucket empty exceeds the limit.

### 7.5 Authentication
- **Initial:** credentials in HELLO `auth`, or cookies on the upgrade request. The server validates them before WELCOME. Failure → REJECT UNAUTHENTICATED or FORBIDDEN.
- **Principal:** the authenticated principal is fixed for the session. On resumption, the resumed transport's credentials (if any) MUST resolve to the same principal, or the server MUST REJECT with RESUME_FAILED. Two principals are the same when their stable principal IDs (by default the user IDs) are equal and their user IDs are equal (§13.3). An anonymous session can be resumed only by an anonymous HELLO.
- **Expiry notice:** the server MAY send `AUTH_EXPIRING {38: ms_until_expiry}` before the credential expires.
- **Refresh:** `AUTH_REFRESH {1: rid, 33: auth}` replaces the credential in-band. The server answers `AUTH_RESULT {1: rid, 6: code, 38: expires?}` where code 0 = accepted. A malformed AUTH_REFRESH (missing or ill-typed fields, or a scheme the server's authenticator does not accept) is answered with REQUEST_ERROR INVALID_ARGUMENT (§7.9); the authenticator declares the schemes it accepts, and unknown header keys are ignored (§5.4.1). A credential the authenticator evaluated and refused is answered with AUTH_RESULT carrying UNAUTHENTICATED (invalid or expired) or PERMISSION_DENIED (a **different** principal); in both cases the session continues with the old credential until it expires.
- **Expiry without refresh:** the server MUST close the session with UNAUTHENTICATED. Servers MAY allow a grace period; the default is 0 s (§16). An AUTH_REFRESH received before the session is closed is processed first, and if it is accepted the session continues. A detached session (§7.8) runs no expiry timer; its credential is checked at resume: if it has expired and HELLO carries no fresh `auth`, the server answers REJECT RESUME_FAILED.
- **Re-evaluation:** authorization decisions are not permanent. After a successful AUTH_REFRESH and after every resumption, the server MUST re-evaluate the authorization of every active channel subscription (UNSUBSCRIBED code 1 on failure). Servers SHOULD also re-check on a configurable interval or when their policy source signals a change.

### 7.6 GOAWAY (0x06, S→C)
Announces server draining (deploys, rebalancing).
- Fields: `code` (usually GOING_AWAY), `msg`, optional `url` (endpoint to reconnect to), optional `retry`.
- After GOAWAY the server MUST answer every new client-initiated CALL, on either binding, with ERROR UNAVAILABLE (`nx: true`) and MUST let calls in progress finish until a drain deadline (default 5 min, §16). The client learns per call which requests were not processed; no stream-ID watermark is needed.
- The client SHOULD open a new session (to `url` if given), move new traffic to it, and close the old session once its calls complete.
- When draining ends, the server sends CLOSE GOING_AWAY.
- GOAWAY does not use resumption: the new session is a new session. Servers that want state continuity SHOULD rely on channel recovery (§10.5) and the backplane.
- **Staggered draining:** when draining many sessions (deploy, scale-in), a server MUST spread GOAWAYs over a drain window (default 60 s, §16) and SHOULD set `retry` with per-session jitter, so reconnects do not arrive as a thundering herd. `retry` is a floor: clients MUST wait at least `retry` and add their own jitter of up to +20 % on top (a delay of `retry` × U(1.0, 1.2)).
- **Maximum session age:** servers SHOULD send GOAWAY after a configurable maximum session age (default 4 h ± 10 % jitter) so that long-lived sessions rebalance across nodes after scale-outs (the gRPC `MAX_CONNECTION_AGE` lesson). Clients treat this like any other GOAWAY.

### 7.7 CLOSE (0x07, both)
- Fields: `code` (§15.1), optional `msg`.
- The sender closes the transport after CLOSE (WebSocket close code `4000 + code`; WebTransport session close with `code`).
- The transport-level close reason is the CLOSE `msg`, truncated on a UTF-8 character boundary to the transport's limit (1024 bytes for the WebTransport close capsule, 123 bytes for a WebSocket close frame).
- A session closed with CLOSE is **not** resumable, whatever the code.
- A transport that drops without CLOSE is a **transport loss**: the session becomes detached and resumable if resumption is enabled (§7.8); otherwise it ends.

### 7.8 Session resumption (capability `resume`)

Resumption preserves session identity and server-side session state across a transport loss.

**Preserved:** session ID, authenticated principal, granted capabilities, group memberships, channel subscriptions, datagram key-to-name bindings (not datagram seq counters, §11.3), and all **sequenced** frames not yet acknowledged.
**Not preserved:** call streams. Every call in progress at transport loss is terminated: the caller's library completes it locally with UNAVAILABLE, and the callee's handler is cancelled. Clients MAY retry calls marked idempotent in the contract (§12.2), on the resumed session or on a new one.

**Sequenced frames:** every frame on the control stream and on lane streams **except** HELLO, WELCOME, REJECT, PING, PONG, ACK, GOAWAY, CLOSE, LANE_OPEN and DATAGRAM. That is: NOTIFY, AUTH_REFRESH, AUTH_RESULT, AUTH_EXPIRING, REQUEST_ERROR, SUBSCRIBE, SUBSCRIBED, UNSUBSCRIBE, UNSUBSCRIBED, PUBLICATION, PRESENCE and DGRAM_BIND, in both directions. (Client control requests must be sequenced too; otherwise a SUBSCRIBE lost in a transport drop leaves the client waiting forever, and DGRAM_BIND state could be "preserved" without ever having arrived.) LANE_OPEN only maps a stream to a lane on the current transport (§9.2).

When `resume` is granted, each sequenced frame MUST carry `seq` (key 12), assigned when the frame is first written to a transport: frames waiting in the outbound queue (§13.5) or buffered while detached have no seq yet and get one when they are sent or replayed. Counters are **per lane, per direction**: lane 0 (the control stream) and each lane stream have their own counter starting at 1 and incrementing by 1 per sequenced frame written. Per-lane counters are required because on WebTransport lanes are delivered independently, so a single counter across lanes could never be acknowledged contiguously.

**Receiving:** a receiver processes a sequenced frame whose seq is one more than its receive position on the lane and discards one whose seq it has already processed. A sequenced frame without `seq` is a PROTOCOL_ERROR, and so is one with any other seq, except on a lane listed in `lost` (below).

**Acknowledgment:**
- Each peer acknowledges with an `ack` map (key 44): lane → highest seq n such that all frames 1..n on that lane have been received. It is sent either as an `ACK` frame on stream 0 or piggybacked as key 44 on any sequenced frame the peer is sending anyway (receivers MUST accept both forms). Lanes omitted from the map are unchanged.
- A peer SHOULD acknowledge at least every 1 s while it has unacknowledged receipts, or after every 64 sequenced frames, whichever comes first.
- Senders keep sequenced frames in a **replay buffer** until acknowledged: frames sent and not yet acknowledged and, while the session is detached, frames not yet sent (including those still queued for writing when the transport was lost). The buffer is bounded (default 1 MiB per session per direction).
- **Buffer pressure:** a sequenced send never blocks and the bound is never exceeded. When a frame would not fit, the sender evicts buffered frames in this order until it does: (1) PUBLICATION frames for channels with history, oldest first; the sender drops that subscription and queues one `UNSUBSCRIBED {code: 2}` (§10.3) for the channel in their place, so the client re-syncs from history with `since`. (2) PRESENCE frames, oldest first; the sender drops that subscription and queues one `UNSUBSCRIBED {code: 2}` for the channel as in (1), so the client resubscribes and receives a fresh snapshot. (3) Any other sequenced frame, oldest first. These frames are never evicted: control requests (AUTH_REFRESH, SUBSCRIBE, UNSUBSCRIBE), their replies (SUBSCRIBED, REQUEST_ERROR, AUTH_RESULT, and an UNSUBSCRIBED that answers an UNSUBSCRIBE), DGRAM_BIND in both directions, and the replacement UNSUBSCRIBED frames. Evicting a reply would leave a `rid` without an answer, and evicting a DGRAM_BIND would leave a key unbound for the rest of the session, because keys are never rebound (§11.2). A replacement UNSUBSCRIBED is added only after enough bytes have been freed for it.
- A recoverable eviction (steps 1 and 2) of a frame that was never sent leaves no gap: no seq was assigned, and the resubscribe covers the lost data. If such a frame had been sent and is unacknowledged, its lane records a **gap**. Every eviction in step 3, sent or unsent, records a gap on the frame's lane, so the application learns of a dropped notification even when it was buffered while detached.
- A sequenced frame that does not fit after every evictable frame is gone, including one larger than an empty replay buffer, is rejected locally with RESOURCE_EXHAUSTED and never sent. This applies to the never-evicted frames too. For a control request the rejection precedes any send, so no `rid` is left without a reply.
- **Gaps:** the resuming WELCOME carries `lost` (key 53), the lanes on which a gap was recorded for frames toward the client; the client's `resume` map carries `lost` for the other direction. On each listed lane, for the rest of the new transport, the receiver accepts a frame whose seq is greater than its receive position even when it is not contiguous, and sets its receive position to that seq (on a lane where no seq was skipped this changes nothing). Client libraries surface a gap event per listed lane; applications decide what a missed notification means for them.

**Resuming:**
1. The client detects transport loss (error, close without CLOSE, or idle timeout).
2. It opens a new transport (any binding, §4.4) and sends HELLO with `resume {13: token, 19: session_id, 44: ack_map, 53: lost?}`, where `ack_map` is the client's per-lane receive position and `lost` lists the lanes on which the client recorded a gap. The HELLO MUST offer the same protocol version and codec as the original session (the replay buffer is already encoded) and MUST request at least the capabilities granted to the original session; the server MUST REJECT RESUME_FAILED otherwise. The client SHOULD append the session ID to the endpoint URL as the query parameter `session` (for example `wss://host/rt?session=s_7Qm2`) so that load balancers can route the resume to the node that holds the session; the session ID is public (§7.2) and this does not relax the rule that credentials never appear in the URL (§4.1). Servers ignore the parameter otherwise. For WebTransport this requires a balancer that terminates HTTP/3; layer-4 QUIC balancers cannot see the parameter, and the resume falls back to takeover (§13.8).
3. If the session exists, is within `resume_window` (default 30 s), the principal matches and its credential is valid (§7.5), the server replies WELCOME with the **same** session ID, a **new** resume token, the **same** granted capabilities, `resumed: true`, and `ack` = its per-lane receive position for frames from the client.
4. Both peers retransmit, per lane and in original order with original seq values, every buffered frame with seq greater than the peer's acknowledged value for that lane, followed by buffered frames that were never sent, which get their seq as they are written. Lane streams are reopened on the new transport with LANE_OPEN, which is not sequenced, before the lane's buffered frames are replayed. A resuming client MAY replay from its last known acknowledgment before WELCOME arrives, within the pipelining budget of §4.1; the server discards duplicates. Receivers discard any frame whose seq they have already processed; on a lane listed in `lost` they re-anchor as described above.
5. The server re-evaluates authorization (§7.5). Normal operation continues.

If the session is unknown or expired, the principal differs, the credential expired and HELLO carries no fresh `auth` (§7.5), the codec or version differs, or the requested capabilities do not include the original grant: REJECT RESUME_FAILED. A server that does not grant `resume` answers a HELLO carrying `resume` with REJECT RESUME_FAILED (the session is unknown to it); this is not a capability violation (§7.10).

**Server behavior while detached:** notifications and channel frames targeted at the session are appended to the replay buffer without seq, evicting under pressure as described above; datagrams are dropped (§13.1). The session still counts toward its groups and channel subscriptions. Server-initiated **calls** to a detached session fail locally with UNAVAILABLE and `nx: true` (there is no transport to carry them; callers may retry after the session resumes, §8.8). On `resume_window` expiry the session ends: groups are left, subscriptions dropped, presence leave events emitted.

**Limits:** servers MUST cap detached sessions per principal (default 8) and in total (default 10,000); both caps apply per node. Anonymous sessions are grouped by source address for the per-principal cap. When a cap is exceeded, the oldest detached session ends early. Resume attempts are rate-limited per source address like handshakes (§14).

**Resume token security:** single-use (rotated on every WELCOME), bound to the principal, never logged, and compared in constant time. A token is spent only by a successful resume; a failed attempt changes no server state except rate-limit counters.

### 7.9 Control requests and REQUEST_ERROR
Control-stream operations that expect a reply (AUTH_REFRESH, SUBSCRIBE, UNSUBSCRIBE) carry a request ID `rid`, unique among the sender's outstanding requests. Under resumption, control requests and their replies (SUBSCRIBED, REQUEST_ERROR, AUTH_RESULT, and an UNSUBSCRIBED carrying a `rid`) are never evicted from the replay buffer (§7.8). The reply carries the same `rid`. A failed request is answered with `REQUEST_ERROR {1: rid, 6: status_code, 7: msg}` using call status codes (§15.2).

### 7.10 Capabilities
Capabilities are negotiated in HELLO/WELCOME `caps`. `calls` is always granted, whether or not HELLO lists it; every other granted capability is in the requested set. A HELLO without `caps` requests only `calls`.

| Capability | Meaning |
|---|---|
| `calls` | Calls and notifications (always granted in v1) |
| `server-calls` | The server may call client methods |
| `streams` | Stream shapes 1-3 |
| `resume` | Session resumption (§7.8) |
| `channels` | Channels (§10) |
| `history` | Channel history and recovery (§10.5) |
| `presence` | Presence (§10.6) |
| `datagrams` | Datagrams (§11) |
| `lanes` | Lanes (§9.2) |
| `idempotency` | Server honors `pavia-idempotency-key` (§8.7) |

Using a feature whose capability was not granted is a PROTOCOL_ERROR. Two cases are not such a use: `pavia-idempotency-key` without `idempotency` is ordinary metadata (§8.7), and a HELLO carrying `resume` to a server that does not grant it is answered as in §7.8.

---

## 8. Calls

### 8.1 Methods and shapes
- A method is addressed as `"<service>/<method>"`, e.g. `"chat/send"`. Names match `[A-Za-z_][A-Za-z0-9_]*` per segment and are **case-sensitive**.
- Server methods and client methods are separate namespaces: a CALL from the client is resolved among server methods, and a CALL from the server among client methods.
- Shapes: `0` unary, `1` server stream, `2` client stream, `3` bidirectional. "Server" and "client" here mean callee and caller: shape 1 means the **callee** streams to the **caller**, whichever side is the server.

### 8.2 CALL (0x10)
Opens a call stream. Header:

| Key | Field | Req. | Notes |
|---|---|---|---|
| 2 | `method` | MUST | |
| 5 | `shape` | MUST | Must match the contract's shape for this method |
| 4 | `deadline` | MAY | Milliseconds from the moment the callee receives CALL |
| 3 | `meta` | MAY | Call metadata (§8.7) |

Data section: the call's **arguments**, encoded as one codec array whose elements are the parameters in contract order. A method without parameters uses an empty array.

Callee checks, in order (each failure answers with ERROR and closes the call):
1. Concurrency limit exceeded (WS, §6.5) → RESOURCE_EXHAUSTED. This check runs before the frame's header and data are inspected any further.
2. Unknown method → UNIMPLEMENTED.
3. Shape mismatch, or the method is a notification → INVALID_ARGUMENT.
4. Arguments fail to decode (arguments past the receiver's decoded-size bound included, §12.3) or have the wrong count, or capability `idempotency` is granted and the `pavia-idempotency-key` exceeds 128 bytes (§8.7) → INVALID_ARGUMENT.
5. Authorization fails → PERMISSION_DENIED (or UNAUTHENTICATED for an anonymous session).

### 8.3 ITEM (0x11) and END (0x12)
- ITEM: header empty (or `meta` on the first item, reserved); data section = one stream element, encoded per the contract's item type for that direction.
- END: closes the sender's half **successfully**. Header MAY carry `meta` as trailers. Data section empty.
- For client streams and bidirectional calls, the caller sends END to signal "no more items".
- For server streams and bidirectional calls, the callee sends END to signal successful completion.

### 8.4 RESULT (0x13) and ERROR (0x14)
- RESULT (callee → caller, shapes 0 and 2): data section = the return value. A method returning unit encodes the codec's unit value (§12.3). Header MAY carry `meta` as trailers.
- ERROR (callee → caller, any shape, at any point): header `code` (§15.2, never 0) and `msg`; MAY carry `meta`. Data section MAY carry a **typed error detail**, encoded per the method's declared error type (§12.2). If the method declares none, the data section MUST be empty.
- **`nx` (key 45):** an ERROR with `nx: true` guarantees that the method handler was never invoked, so the caller may retry even a non-idempotent call transparently. Callees MUST set it for UNIMPLEMENTED, INVALID_ARGUMENT, PERMISSION_DENIED, UNAUTHENTICATED and RESOURCE_EXHAUSTED raised before dispatch, and for UNAVAILABLE raised after GOAWAY. Caller libraries (client or server) set it on locally generated errors that provably preceded any send, including a call to a detached, unknown or ended session (§8.8). An ERROR without `nx` means the outcome is unknown; only calls marked `idempotent` (§12.2), or carrying an idempotency key on a session where capability `idempotency` was granted (§8.7), may be retried automatically.
- **Error disclosure:** callees (server or client) MUST NOT put internal error text in `msg` for unexpected failures unless configured for development; they use code INTERNAL with a generic message. Errors the application raises deliberately (typed errors or explicit status codes) are sent as given.

### 8.5 CANCEL (0x15)
- Caller → callee, at any time before the response half closes. Header MAY carry `msg`.
- The callee MUST stop work promptly and MUST reply with ERROR CANCELLED unless it has already sent a terminal frame.
- After sending CANCEL, the caller MUST ignore everything on the stream except the terminal frame, which completes cleanup.
- A callee that receives CANCEL after it has already sent its terminal frame MUST ignore it (the two crossed in flight). A second CANCEL on the same stream is ignored likewise.
- On WebTransport, the caller MAY also reset the stream; the callee treats a reset as CANCEL (§6.3). A caller that has already finished its send side (END and FIN) cancels by sending STOP_SENDING on the stream instead; the callee treats STOP_SENDING as CANCEL and resets its send side, so no ERROR CANCELLED reaches the caller, which completes the call locally with CANCELLED.

### 8.6 Deadlines
- The callee starts a timer when it receives CALL with `deadline`. At expiry it cancels the handler and replies ERROR DEADLINE_EXCEEDED.
- The caller's library SHOULD also enforce the deadline locally (send CANCEL, complete with DEADLINE_EXCEEDED) to cover lost responses.
- Servers MAY enforce a maximum deadline and a default deadline for calls without one.
- For streaming shapes, the deadline covers the whole call, not individual items.
- On a bidirectional call whose callee has already sent END, expiry sends nothing, since no frame may follow a terminal frame (§6.3); the callee MAY then treat the stream as closed (§6.1), which frees its place under `max_calls`.

### 8.7 Metadata
- `meta` maps names to text or bytes. Names are lowercase ASCII `[a-z0-9-]`. Total encoded size counts toward the header limit. A name that violates this grammar makes the header malformed (PROTOCOL_ERROR, §5.4.1).
- Reserved names:
  - `traceparent`, `tracestate`: W3C Trace Context. Implementations SHOULD propagate them into their tracing systems.
  - `pavia-idempotency-key`: an opaque caller-chosen key (≤ 128 bytes). A server that supports it MUST return the stored outcome of an earlier call with the same key instead of executing again, for a retention window it documents (default 5 min), and MUST answer with the stored RESULT/ERROR. This lets clients retry non-idempotent calls after transport loss. Servers advertise support with capability `idempotency`. Without that capability the key is ordinary metadata and is not an error. With it:
    - A key over 128 bytes is answered ERROR INVALID_ARGUMENT with `nx: true` (§8.2, check 4).
    - Entries are scoped by (principal, or session ID for an anonymous session; method; key). The same key on another method is a different entry.
    - Only RESULT and ERRORs raised by the handler are stored, never CANCELLED, DEADLINE_EXCEEDED or an ERROR with `nx: true`.
    - A call whose key matches a call still in progress is answered ERROR ABORTED with `nx: true`; the client backs off and retries.
  - `pavia-*`: reserved for this specification. Receivers ignore `pavia-*` names they do not implement.
- Metadata is available to handlers and filters. It is never interpreted by the protocol otherwise.

### 8.8 Server-initiated calls (capability `server-calls`)
- The server opens a call stream to the client with CALL naming a **client method**. The same shapes and rules apply with roles reversed.
- The client library dispatches to the handler registered for that method. No handler → ERROR UNIMPLEMENTED.
- The client advertises in HELLO `limits.max_calls` how many concurrent server-initiated calls it accepts; the server enforces it on both bindings (§6.5).
- A server-initiated call to an unknown or ended session fails locally with NOT_FOUND and `nx: true`; to a detached session, with UNAVAILABLE and `nx: true` (§7.8).

### 8.9 Ordering guarantees
- Frames within one stream are delivered in order.
- There is **no ordering between streams**, including between a call's RESULT and notifications on the control stream. (Frameworks that run everything over one ordered connection behave differently.) An application that needs "notify after result" ordering must enforce it itself, e.g. by awaiting the result before notifying.
- On WebSocket, cross-stream order happens to be preserved in practice; applications MUST NOT rely on it, because the same code must work on WebTransport.

### 8.10 Undecodable data sections
A data section that fails to decode against its contract type is usually contract skew (§7.2), so its outcome is scoped to the call or message; the session and every other call continue.
- A data section past the receiver's decoded-size bound (§12.3) is undecodable here, whatever its encoded length: an ITEM, a CALL's arguments, a NOTIFY's arguments, a RESULT or an ERROR detail follow the rules of this section like any other.
- A callee that cannot decode an ITEM answers ERROR INVALID_ARGUMENT without `nx` (the handler is already running).
- A caller that cannot decode a RESULT, an ITEM or an ERROR detail completes the call locally with INTERNAL and sends CANCEL if the call is still open.
- An undecodable PUBLICATION, PRESENCE entry, SUBSCRIBED snapshot or DATAGRAM value is dropped and surfaced to the application as a local error event.
- CALL arguments follow §8.2 (check 4) and NOTIFY arguments §9.1.

---

## 9. Notifications

### 9.1 NOTIFY (0x20)
A fire-and-forget method invocation, in either direction.
- Header: `method` (MUST), `meta` (MAY), `seq` (MUST when `resume` is granted). The lane is implied by the stream the frame travels on (§9.2).
- Data section: arguments as a codec array, as in CALL. Each argument sits inside the array, so it nests at most 15 deep, and since the array holds no tags, an argument may hold up to 16 tags on a path, counted over the whole data section (§12.3).
- The receiver never replies. Errors (unknown method, bad arguments, handler failure) are logged by the receiver and otherwise ignored. A NOTIFY naming a `call` method is handled like a NOTIFY to an unknown method; undecodable arguments, arguments past the receiver's decoded-size bound (§12.3) included, follow §8.10.
- The server authorizes each client NOTIFY like a CALL (§8.2, check 5); an unauthorized NOTIFY is dropped and logged.
- **Delivery:** at-most-once without resumption; with resumption, in-order and exactly-once within a lane for the lifetime of the session.
- Server → client notifications are the result of server-side targeting (§13). Client → server notifications invoke server methods declared with notification semantics in the contract.

### 9.2 Lanes (capability `lanes`)
A lane is an ordering domain for notifications. Notifications on the same lane are delivered in send order; different lanes are independent.
- Lane 0 is the control stream and is always available.
- **WebTransport:** a sender opens a unidirectional stream for lane N (N ≥ 1) the first time it uses it; the first frame is `LANE_OPEN {8: N}`, followed by NOTIFY frames without a `lane` key. Lane streams stay open for the transport's lifetime and are reopened after resumption (§7.8). A FIN or reset of a lane stream is a transport loss (§7.7), as for the control stream (§6.2).
- **WebSocket:** a sender opens a lane stream for lane N with a new stream ID (§6.1) whose first frame is `LANE_OPEN {8: N}`, followed by NOTIFY frames, exactly as on WebTransport. Lane streams are accepted for compatibility but give no independence, because TCP delivers everything in order.
- Lane numbers are 1 to 16, a fixed protocol value; senders choose them (typically by hashing a key such as a document ID into 1 to 16). Each sender has its own lanes: a lane the client opens and a lane the server opens are different lanes even when they have the same number, and each direction has up to 16 (§16). A LANE_OPEN for lane 0 or a lane above 16, or a second LANE_OPEN from the same sender for a lane it already opened on the current transport, is a PROTOCOL_ERROR. A LANE_OPEN for a number the other side opened is not.
- Sequence numbers (§7.8) are per lane. LANE_OPEN is not sequenced; it is sent first on every lane stream, including streams reopened after resumption. The first NOTIFY on a lane has seq 1.
- Within a lane, the receiver runs notification handlers one at a time in delivery order: a handler starts after the previous one on the same lane has completed, including its asynchronous completion. Applications that need parallelism spread notifications over lanes.

---

## 10. Channels (capability `channels`)

### 10.1 Model
- A channel is named by a UTF-8 string of 1 to 255 bytes, characters `[A-Za-z0-9:_\-./@]`. Its **namespace** is the part before the first `:`, or the whole name if it has none (a singleton channel such as `announcements`); the namespace maps to a channel declaration in the contract (§12.2), fixing the publication type and presence info type. An empty namespace, or an empty part after a `:`, is invalid.
- Clients subscribe; the server authorizes each subscription.
- Publications are produced by the server (typically from a server method handler or a background job). Clients do not publish to channels directly in v1 **[open]**.
- Channels are distinct from groups: groups are server-side targeting sets with no client visibility, history or presence.

### 10.2 SUBSCRIBE (0x30) and SUBSCRIBED (0x31)
SUBSCRIBE header: `rid` (MUST), `channel` (MUST), `since` (MAY, requires `history`), `presence` (MAY, requires `presence`), `meta` (MAY). Data section: optional subscription parameters, one value of the channel declaration's `subscribe` type (§12.2), empty if the declaration has none.

Server processing:
1. Validate name and namespace → REQUEST_ERROR INVALID_ARGUMENT.
2. Decode the subscription parameters → REQUEST_ERROR INVALID_ARGUMENT.
3. Already subscribed on this session → REQUEST_ERROR ALREADY_EXISTS.
4. Subscription limit (`max_subs`) → REQUEST_ERROR RESOURCE_EXHAUSTED.
5. Authorization → REQUEST_ERROR PERMISSION_DENIED (or UNAUTHENTICATED for an anonymous session).
6. `presence: true` that cannot be served → REQUEST_ERROR RESOURCE_EXHAUSTED or FAILED_PRECONDITION (§10.6).
7. Encode the snapshot and check the presence info (§12.3), then register the subscription and reply SUBSCRIBED. A snapshot that does not encode, or presence info that the entry rule refuses, is answered REQUEST_ERROR INTERNAL: the subscription is not registered and no join is emitted (§12.3).

SUBSCRIBED header: `rid`, `channel`, `seq` (if resuming enabled), `epoch` (text), `offset`, and `recovered` (only if `since` was given). `offset` is the offset the client's state corresponds to after SUBSCRIBED: the snapshot's offset when a snapshot is included, otherwise the channel's current top offset.

SUBSCRIBED data section: if the channel namespace declares a `snapshot` type (§12.2), the state of the channel **exactly as of `offset`**, encoded with the session codec; otherwise empty. The snapshot's offset MAY be older than the current top (for example when the snapshot is read from an application database that lags slightly); the server then sends the publications above it from history. Snapshot-on-subscribe removes the "fetch state, then subscribe" race: the client applies the snapshot and then every publication with offset > SUBSCRIBED `offset`. When `since` was given and recovery succeeds, the server MAY omit the snapshot (the replay suffices); when recovery fails (`recovered: false`) a server that supports snapshots MUST include one, which makes the failure self-healing. When a snapshot is included, no `since` replay is sent; the snapshot supersedes it. If the snapshot's offset is older than the retained history, the server MAY retry the snapshot provider; otherwise it answers REQUEST_ERROR UNAVAILABLE instead of SUBSCRIBED.

Frames that follow, in this order:
1. If presence was requested: a PRESENCE snapshot (§10.6).
2. If `since` was given, recovery succeeded and no snapshot was included: replayed PUBLICATION frames with offsets from `since.offset + 1` up to SUBSCRIBED `offset`, in order.
3. Every PUBLICATION with an offset greater than SUBSCRIBED `offset`, from history or live, in order and without gaps.

The server MUST ensure no publication is lost or duplicated between the replay and live phases (e.g. by buffering live publications for this subscriber until the replay has been written).

### 10.3 UNSUBSCRIBE (0x32) and UNSUBSCRIBED (0x33)
- Client: `UNSUBSCRIBE {1: rid, 9: channel}`. Server replies `UNSUBSCRIBED {1: rid, 9: channel}`. Unsubscribing a channel that isn't subscribed is not an error.
- Server-initiated: `UNSUBSCRIBED {9: channel, 6: code, 7: msg}` without `rid`. Codes (unsubscribe reasons, separate registry, §15.3): `0` normal, `1` permission revoked, `2` resubscribe required, `3` channel closed.
- On code 2 the client SHOULD resubscribe immediately, using `since` if it has a position.
- After UNSUBSCRIBED the server MUST NOT send further PUBLICATION or PRESENCE frames for that channel on this session.

### 10.4 PUBLICATION (0x34)
- Header: `channel`, `offset`, and `seq` when resumption is enabled.
- Data section: the publication value, typed by the channel declaration.
- Offsets are unsigned integers, strictly increasing by exactly 1 per publication within an epoch. The first publication in an epoch has offset 1; a channel with no publications in its current epoch reports top offset 0.
- An undecodable publication value is handled per §8.10.
- A publication value that a codec the endpoint offers (§13.8) cannot encode is refused to the publishing code when it enters the server, and the offset does not advance (§12.3).

### 10.5 History and recovery (capability `history`)
- Every channel has an epoch and an offset counter whether or not it retains history; `history` controls only how far back `since` can reach. A channel without history answers every `since` with `recovered: false`.
- A channel with history keeps its most recent publications, bounded by count and/or age (server configuration).
- An **epoch** identifies a continuous history. It changes whenever history continuity is broken (history store lost, channel reset). Clients compare epochs as opaque strings.
- **Recovery:** a client that saw publications up to `(epoch E, offset N)` subscribes with `since {10: E, 11: N}`.
  - If the server still has epoch E and publications N+1 onward: `recovered: true` and those publications are replayed.
  - A `since` whose offset is above the channel's current top offset in the same epoch is answered `recovered: false`.
  - Otherwise: `recovered: false`, no replay. The client MUST treat its local state for that channel as stale and re-fetch it by other means (typically a server method returning a snapshot plus the offset it corresponds to).
- Clients SHOULD track `(epoch, offset)` per subscribed channel from every SUBSCRIBED and PUBLICATION they process.
- Recovery works across session loss, node failure and server restarts, provided the history store survives. This is its purpose; session resumption (§7.8) covers only short transport interruptions.
- If a server loses continuity for a live channel, it MUST send UNSUBSCRIBED code 2 (resubscribe) to its subscribers.
- **Sequencing constraint:** because offsets increase by exactly 1, every channel, with or without history, needs a single sequencer (one owner assigning offsets) at any moment, even in multi-node deployments. Implementations choose the mechanism (channel ownership, a store that assigns offsets atomically such as an append-only log); the protocol only requires the result. An offset gap observed by a client is a server bug, not a recoverable condition.

### 10.6 Presence (capability `presence`)
- PRESENCE header: `channel`, `kind` (`0` snapshot, `1` join, `2` leave, `3` update), `seq` when resumption is enabled. `update` carries entries whose `info` changed (e.g. a display name) without leaving.
- Data section: a codec array of entries, each `{session: text, user: text | null, info: <presence info type> | null}`.
- Snapshot: all current members. Join/leave: the entries that joined or left. A subscriber's own join is reported only in its snapshot. Servers MAY drop a join and a leave of the same session that fall in the same batch (presence is eventually consistent).
- Clients ignore a leave for an unknown member and treat a join for a present member as an update. An undecodable entry is handled per §8.10.
- A SUBSCRIBE with `presence: true` on a channel above the server's presence cap is answered REQUEST_ERROR RESOURCE_EXHAUSTED; on a namespace without presence, REQUEST_ERROR FAILED_PRECONDITION. The client MAY subscribe again without presence.
- A session is a member while subscribed with or without `presence: true`; `presence: true` only controls whether it **receives** presence frames. **[open]** whether to allow "invisible" subscriptions.
- Presence info is supplied by the server when the subscription is authorized (e.g. display name). Clients cannot set it directly in v1. Presence info that a codec the endpoint offers (§13.8) cannot encode is refused at join or update as §12.3 says. Each entry of a PRESENCE data section sits inside the array and an entry map, so the entry rule checks the nesting of presence info against a depth of 14, and a PRESENCE data section never nests deeper than 16. The array and the entry map hold no tags, so presence info may hold up to 16 tags on a path, counted over the whole data section. Leave events and the presence snapshot are built from admitted info and are never refused by the entry rule.
- Multiple sessions of the same user appear as separate entries; clients group by `user` if they want per-user presence.
- On multi-node deployments, presence is eventually consistent. Implementations MUST ensure that a session that leaves (or whose node dies) eventually produces a leave event.

---

## 11. Datagrams (capability `datagrams`)

### 11.1 Model
Datagrams carry small, frequent, disposable values: cursors, typing indicators, positions, telemetry. They are declared in the contract as **datagram topics** (§12.2) with a payload type, a direction and a mode:
- `latest`: only the newest value per key matters; older ones may be dropped.
- `all`: every value matters, but loss is tolerated (best effort).

### 11.2 Keys and DGRAM_BIND (0x41)
To keep datagrams small, each side maps topic names to small integer **keys** in its own sending key space.
- Before using a key, the sender sends `DGRAM_BIND {29: key, 30: name}` on stream 0. `name` is a topic name, optionally followed by `:` and an instance identifier, e.g. `"cursor:doc-42"`; the topic is the part before the first `:`. Names use the characters of §10.1 and are at most 255 bytes.
- A DGRAM_BIND whose `name` does not match this syntax, whose topic is not declared in the contract, or whose `direction` (§12.2) does not allow that sender, is ignored and its key stays unbound, so its datagrams are dropped like those of any unbound key.
- Keys MUST NOT be rebound within a session. A sender MUST NOT bind more than 256 keys per direction, a fixed protocol value. A DGRAM_BIND for an already bound key, or beyond 256 keys, is a PROTOCOL_ERROR.
- DGRAM_BIND is reliable and precedes use; a datagram with an unbound key MUST be dropped silently (it may have raced ahead of its binding on WebTransport, so this is not an error).

### 11.3 WebTransport encoding
A WebTransport datagram payload is:

```
Datagram {
  Type (8 bits) = 0x40,
  Key  (varint),
  Seq  (varint),
  Data (remaining bytes, session codec)
}
```

- `Seq` starts at 1 per key per direction and increases by 1 per datagram sent for that key. On resumption both peers reset datagram seq: senders restart every key at 1 and receivers clear their highest-delivered values (datagrams are never replayed, so their sequence space does not outlive a transport).
- Receivers for `latest` topics MUST drop a datagram whose seq is ≤ the highest seq already delivered for that key.
- The total size MUST NOT exceed the smaller of `limits.max_dgram` and the transport's current maximum datagram size (browsers expose it as `maxDatagramSize`). Oversized values are rejected locally; they are never fragmented.
- A receiver drops, without error, a datagram that fails to decode (wrong type byte, truncated varint) or exceeds its own `max_dgram`; it still counts toward the datagram rate limit (§14).

### 11.4 WebSocket emulation
- Datagrams are sent as DATAGRAM frames on stream 0 with header `{29: key, 12: seq}` and the value as data section.
- They are reliable and ordered (TCP), so senders MUST emulate the latency behavior of unreliable delivery:
  - For `latest` topics, a sender keeps at most **one pending unsent datagram per key**, replacing it when a newer value arrives (coalescing).
  - Senders send DATAGRAM frames in scheduling class 5 (§6.6), and MAY drop `all`-mode datagrams when their outbound buffer exceeds a threshold.
- The same `max_dgram` limit applies, so applications behave identically on both bindings. It applies to the size the datagram would have as a WebTransport payload (§11.3: type, key, seq and data). A DATAGRAM frame whose value exceeds the receiver's `max_dgram` is a PROTOCOL_ERROR, because it came through the reliable framed path.
- `seq` follows §11.3 and is assigned when the frame is written; a value replaced by coalescing consumes no seq.

### 11.5 Routing
- Client → server datagrams are delivered to the server's handler for that topic. The server decides whether to fan them out (e.g. relaying a cursor to other subscribers of a document channel).
- Server → client datagrams are produced by server-side targeting (§13). A datagram whose payload does not encode is refused to the code that sends it, as §12.3 says.
- Datagrams are **not** sequenced frames: they are never replayed on resumption and never stored in history.
- An undecodable datagram value is handled per §8.10.

---

## 12. Contract

The contract is the single source of truth for everything typed: server methods, client methods, channels and datagram topics. Implementations derive it from their native definitions (e.g. Rust traits) and export it as a **manifest**. Client generators consume the manifest, never the server's source code.

### 12.1 Type system

| Type | Meaning |
|---|---|
| `unit` | No value |
| `bool` | Boolean |
| `i8` `i16` `i32` `i64` `u8` `u16` `u32` `u64` | Integers |
| `f32` `f64` | IEEE 754 floats |
| `string` | UTF-8 text |
| `bytes` | Byte string |
| `timestamp` | An instant, millisecond precision |
| `uuid` | 128-bit UUID |
| `{"option": T}` | T or absent/null. `{"option": "unit"}` is not allowed |
| `{"list": T}` | Sequence |
| `{"map": T}` | Map with **string** keys and T values |
| `{"tuple": [T...]}` | Fixed-length heterogeneous sequence |
| `{"ref": "Name"}` | Reference to a named type |
| `"any"` | An untyped item of the CBOR data model (RFC 8949 §2), passed through as received. Codegen emits the runtime's own type for such an item, so a value of another shape is a compile error |

Named types (in the manifest's `types` table):
- **Struct:** `{"struct": {"fields": [{"name": "...", "type": T, "optional": bool}]}}`. `optional` is only valid on fields whose type is `{"option": T}`; it means the field may be omitted on the wire. A missing key for an `optional` field decodes as absent (`null`); a missing key for any other field is a decode error (INVALID_ARGUMENT).
- **Enum:** `{"enum": {"variants": [{"name": "...", "type": T?}], "open": bool?}}`. A variant without `type` is a unit variant. An **open** enum (`open: true`, default false) tells decoders to map an unknown variant to a generated catch-all (`Unknown` carrying the raw variant name) instead of failing, which makes adding variants a compatible change (§12.7). Application code MUST handle the catch-all. In an open enum a variant MUST NOT be named `Unknown` (manifest validation error). The catch-all keeps only a name that follows the name grammar and is at most 255 bytes, the manifest's name limit (§12.2); any other unknown name is a decode error. The catch-all is decode-only; encoding it is a local error (§12.3). Closed enums stay strict.
- **Alias:** `{"alias": T}`

Generics are not supported in the manifest. Implementations monomorphize each instantiation into a distinct named type: the outer type name, followed for each type argument in order by an underscore and the argument's name as it appears in the type table, or the primitive name (`Page_Message`, `Page_u32`, `Page_List_Message` for a nested instantiation). A collision with a user-defined name is a manifest validation error.

### 12.2 Manifest format
A JSON document:

```json
{
  "pavia": 1,
  "name": "example-app",
  "services": [
    {
      "name": "chat",
      "server_methods": [
        {
          "name": "history",
          "kind": "call",
          "shape": "server_stream",
          "params": [{"name": "room", "type": {"ref": "RoomId"}}],
          "yields": {"ref": "Message"}
        },
        {
          "name": "send",
          "kind": "call",
          "shape": "unary",
          "params": [
            {"name": "room", "type": {"ref": "RoomId"}},
            {"name": "text", "type": "string"}
          ],
          "returns": {"ref": "MessageId"},
          "error": {"ref": "SendError"}
        },
        {
          "name": "typing",
          "kind": "notify",
          "params": [{"name": "room", "type": {"ref": "RoomId"}}]
        },
        {
          "name": "upload",
          "kind": "call",
          "shape": "client_stream",
          "accepts": "bytes",
          "returns": "u64"
        }
      ],
      "client_methods": [
        {
          "name": "confirm",
          "kind": "call",
          "shape": "unary",
          "params": [{"name": "prompt", "type": "string"}],
          "returns": "bool"
        },
        {
          "name": "systemNotice",
          "kind": "notify",
          "params": [{"name": "text", "type": "string"}]
        }
      ]
    }
  ],
  "channels": [
    {
      "namespace": "room",
      "publication": {"ref": "Message"},
      "presence_info": {"ref": "Member"},
      "subscribe": {"ref": "RoomOptions"},
      "history": true
    }
  ],
  "datagrams": [
    {
      "topic": "cursor",
      "direction": "both",
      "mode": "latest",
      "payload": {"ref": "CursorPos"}
    }
  ],
  "types": {
    "RoomId": {"alias": "string"},
    "MessageId": {"alias": "uuid"},
    "Message": {"struct": {"fields": [
      {"name": "id", "type": {"ref": "MessageId"}},
      {"name": "author", "type": "string"},
      {"name": "text", "type": "string"},
      {"name": "sent_at", "type": "timestamp"}
    ]}},
    "SendError": {"enum": {"variants": [
      {"name": "RoomNotFound"},
      {"name": "TooLong", "type": {"struct": {"fields": [{"name": "max", "type": "u32"}]}}}
    ]}},
    "Member": {"struct": {"fields": [{"name": "display_name", "type": "string"}]}},
    "RoomOptions": {"struct": {"fields": [
      {"name": "lang", "type": {"option": "string"}, "optional": true}
    ]}},
    "CursorPos": {"struct": {"fields": [
      {"name": "x", "type": "f32"},
      {"name": "y", "type": "f32"}
    ]}}
  }
}
```

Field rules:
- **Order:** arrays of named entries, whose elements carry a name and whose position carries no meaning, are sorted by that name in byte order: `services`, `server_methods` and `client_methods` by `name`, `channels` by `namespace`, `datagrams` by `topic`, and any later array of the same kind by its name field. `types` is an object, whose keys JSON Canonicalization already orders (§12.5). `params`, struct `fields` and enum `variants` keep declaration order, because position matters for encoding: arguments are encoded in `params` order (§8.2), and the packed codec of §18 encodes structs in field order. Exporters sort; canonicalization rejects unsorted input (§12.5).
- `docs`: any object in the manifest except the `types` table MAY carry a `docs` string (documentation for generators). It is excluded from the fingerprint (§12.5).
- Writers MUST include `services`, `channels`, `datagrams` and `types` at the root, `server_methods` and `client_methods` in every service, `fields` in every struct and `variants` in every enum, even when empty.
- Writers MUST omit absent optional fields and MUST NOT write `null`. The default for `returns` is `unit`. The default for `idempotent`, `open`, `history` and a struct field's `optional` flag is false. The remaining optional fields (`docs`, `params`, `presence_info`, `snapshot`, `subscribe`, `error`, `accepts` and `yields`) default to none. Writers MUST omit default values, including an empty `params` list.
- Names: service, method, param, type, field, variant and datagram topic names match `[A-Za-z_][A-Za-z0-9_]*` and are 1 to 255 bytes; channel namespaces use the characters of §10.1 except `:`. A violation is a manifest validation error.
- `snapshot` (channels): optional type carried in SUBSCRIBED's data section (§10.2).
- `subscribe` (channels): optional type of the SUBSCRIBE data section, the subscription parameters (§10.2). Usually a struct, so adding an `optional` field later is compatible (§12.7).
- `kind`: `call` or `notify`. Notifications have no `shape`, `returns`, `yields`, `accepts` or `error`.
- `shape`: `unary`, `server_stream`, `client_stream`, `bidi` (wire values 0-3).
- `accepts`: item type the caller streams (shapes `client_stream`, `bidi`).
- `yields`: item type the callee streams (shapes `server_stream`, `bidi`).
- `returns`: result type (shapes `unary`, `client_stream`); defaults to `unit`.
- `error`: optional typed error detail (§8.4).
- `idempotent`: executing the call more than once has the same effect as executing it once. Clients may retry it automatically after a failure whose outcome is unknown (§8.4), on the same session or a new one; which failures they retry is client policy (by default UNAVAILABLE and transport loss).
- `direction` for datagrams: `to_server`, `to_client`, `both`.
- **Limits:** a manifest's text is at most 4 MiB: 4,194,304 bytes of UTF-8 as written or received (after any content decoding), whitespace included. Its types nest at most 32 deep, counted form by form: a primitive such as `"u8"` and a `ref` are 1 deep; an `option`, `list` or `map` is 1 deeper than its inner type; a `tuple` is 2 deeper than its deepest item, and an inline `struct` 4 deeper than its deepest field type (the JSON levels between them, `{"tuple": [t]}` and `{"struct": {"fields": [{"type": t}]}}`); a `tuple` with no items and a `struct` with no fields are 1 deep. Each type the manifest names starts at depth 1: a `params` type, `accepts`, `yields`, `returns`, `error`, a channel's `publication`, `presence_info`, `snapshot` and `subscribe`, a datagram topic's `payload`, an alias, and the field and variant types of a named struct or enum. Names are at most 255 bytes (see Names above), so a name a reader repeats per entry, in an error or in generated code, costs a bounded amount. Exporters MUST NOT write text past the size limit, a type past the depth limit or a name past the length limit. Readers MUST refuse all three, checking the size before parsing and the type depth while descending, so a hostile manifest cannot make a reader recurse or allocate without bound. A manifest within these limits nests at most 41 JSON levels, counted as §5.4.1 counts depth (objects and arrays; the outermost object is level 1); a reader MAY refuse a document nested deeper than 64 levels while parsing, with any error. The size counts formatting, so a reader may take compact text that its own exporter, writing with indentation, could not write; the fingerprint (§12.5) does not depend on formatting. This depth is a property of the contract and separate from the depth limit of data sections (§12.3), which counts arrays and maps in encoded values. The three limits are fixed protocol values (§16).

**Readers.** A reader MUST accept a manifest that follows the rules below and the limits above. A reader MUST reject a duplicate object key, an unknown member, a missing required member, a value of the wrong JSON kind or a `null` anywhere. Each object in the table MAY also carry a `docs` string. In the `types` table itself every key names a type, including a key spelled `docs`.

| Object | Required members | Optional members |
|---|---|---|
| Manifest | `pavia`, `name` | `services`, `channels`, `datagrams`, `types` |
| Service | `name` | `server_methods`, `client_methods` |
| Notification | `name`, `kind` equal to `notify` | `params` |
| Unary call | `name`, `kind` equal to `call`, `shape` equal to `unary` | `params`, `returns`, `error`, `idempotent` |
| Server stream | `name`, `kind` equal to `call`, `shape` equal to `server_stream`, `yields` | `params`, `error`, `idempotent` |
| Client stream | `name`, `kind` equal to `call`, `shape` equal to `client_stream`, `accepts` | `params`, `returns`, `error`, `idempotent` |
| Bidirectional stream | `name`, `kind` equal to `call`, `shape` equal to `bidi`, `accepts`, `yields` | `params`, `error`, `idempotent` |
| Parameter | `name`, `type` | None |
| Channel | `namespace`, `publication` | `presence_info`, `snapshot`, `subscribe`, `history` |
| Datagram | `topic`, `direction`, `mode`, `payload` | None |
| Named definition | Exactly one of `struct`, `enum`, `alias` | None |
| Struct body, named or inline | None | `fields` |
| Field | `name`, `type` | `optional` |
| Enum body | None | `variants`, `open` |
| Variant | `name` | `type` |
| Type object | Exactly one of `option`, `list`, `map`, `tuple`, `struct`, `ref` | None |

- The version `pavia` MUST be the JSON number token `1`. Readers MUST reject `1.0`, `1e0`, `-0`, `2` and `"1"`. The manifest's own `name` is a string. Readers MUST reject an entry name outside the grammar above or a namespace outside §10.1. Names, namespaces and topics MUST be unique within their respective lists. Server and client methods have separate lists.
- The collections are arrays of the corresponding objects, except for `types`, which maps names to definitions. Readers MUST accept omitted collections as empty, explicit defaults (including empty `params`) and omitted optional members with their defaults. Readers MUST accept named entries in any order and preserve the order of parameters, fields and variants. A reader can therefore accept a manifest that canonicalization rejects (§12.5).
- Datagram `mode` is `latest` or `all`. Readers MUST reject values outside the listed choices for `kind`, `shape`, `direction` and `mode`. These choices and names are strings. The flags `idempotent`, `history`, `optional` and `open` are booleans.
- Each type position takes a primitive name from §12.1 as a string or a type object from the table. The members `alias`, `option`, `list` and `map` each take one type. A `tuple` takes an array of types. A `ref` takes a string naming a definition in `types`. The members `struct` and `enum` take their respective bodies.
- Readers MUST reject an unknown primitive or reference, a cycle of aliases alone, an `option` of `unit` (including through aliases), `"optional": true` on a field whose type is not an `option`, and an open enum with a variant named `Unknown`.

### 12.3 Codec mapping

| Type | `cbor` | `json` |
|---|---|---|
| `unit` | `null` | `null` |
| `bool` | bool | bool |
| 8-32-bit integers | int | number |
| `i64`, `u64` | int | **string** (decimal), to avoid JavaScript precision loss |
| `f32`, `f64` | float; encoders emit the shortest of half, single and double precision that represents the value exactly; decoders MUST accept all three widths, and round a double to the nearest single-precision value for `f32`; a finite value that rounds to infinity in single precision is a decode error | number; NaN/±Infinity are not allowed; for `f32`, decoders read the number as a double and round it to the nearest single-precision value; a finite value that rounds to infinity in single precision is a decode error |
| `string` | text | string |
| `bytes` | byte string | base64url string without padding; decoders reject padded input |
| `timestamp`, from 0000-01-01T00:00:00.000Z to 9999-12-31T23:59:59.999Z | tag 1 (epoch seconds); encoders emit an integer for whole seconds and otherwise the shortest float that preserves millisecond precision; decoders accept integer or float | RFC 3339 string in UTC with milliseconds |
| `uuid` | tag 37 with 16-byte byte string | lowercase hyphenated string |
| `option` | value, or `null` | value, or `null` |
| `list`, `tuple` | array | array |
| `map` | map with text keys | object |
| struct | map with text keys = field names; `optional` fields that are absent are omitted | object |
| unit enum variant | text = variant name | string |
| data enum variant | single-entry map `{variant_name: value}` | single-key object |
| `any` | the item as held, with map entries in the order held | its JSON form, with map entries in the order held and integers written with every digit, an exception to RFC 8785 §3.2.2 |

- **Encoding order:** encoders MUST produce one encoding per value, so test vectors are byte-exact and equal values encode to equal bytes. `cbor`: definite lengths and the shortest form of every integer and length (RFC 8949 §4.2.1, except key order); struct fields in the declaration order of the manifest (§12.2); `map` keys sorted by the bytewise order of their encodings (RFC 8949 §4.2.1). `json`: no insignificant whitespace; strings and numbers serialized as RFC 8785 §3.2.2 specifies; struct members in declaration order; `map` members sorted by the bytewise order of their UTF-8 keys. A value of type `any` keeps its map entries in the order held, and in `json` its integers keep every digit (table above); the other rules apply to it as to any value. Decoders MUST accept struct fields and map keys in any order and any valid encoding.
- Field and variant names on the wire are **exactly** the manifest names. Generators MAY expose idiomatic names in the target language but MUST map them back.
- Decoders MUST ignore unknown struct fields (forward compatibility). Unknown variants of a closed enum are a decode error; open enums map them to the catch-all (§12.1), which keeps the name and drops the payload of a data variant. The key of an unknown field is still a struct key: a struct map with a key that is not text is a decode error.
- **Ignored values:** the value of an unknown struct field and the payload of an unknown variant of an open enum are ignored values. An ignored value has no contract type, so a decoder holds it to the rules that apply anywhere in a data section and to no rule of a type: it MUST be well-formed, within the depth limit, the limit on tags along a path and the decoded-size bound, with valid UTF-8 and no map that holds a key twice, as an `any` value must. In `cbor` it MAY hold any tag at any place, a map key included. A decoder MUST NOT refuse an ignored value for a tag it holds or for the item a tag wraps, and MUST NOT interpret either: tag 1 around a map is as acceptable there as tag 1 around a number. The decoder drops the value once the data section is read, and nothing of it reaches the application. A field or payload that a newer contract adds may be a `timestamp` (tag 1), a `uuid` (tag 37) or an `any` value with tags of its own, and a receiver built from the older contract cannot know which; this rule keeps those additions compatible (§12.7). A data section that breaks one of these rules inside an ignored value is undecodable as a whole, as one that breaks it anywhere else.
- JSON decoders MUST reject NaN/Infinity, duplicate object keys, and invalid UTF-8. For a value read against a contract type, CBOR decoders MUST accept only the tag that type declares (1 for `timestamp`, 37 for `uuid`); any other tag there is a decode error. `any` values pass tags through untouched, and ignored values (above) may hold any tag. Data sections are subject to a depth limit and to `max_frame`. Every receiver MUST accept data sections nested 16 deep, and MAY accept deeper ones for its own reads. Encoders check against 16, whatever depth they accept themselves: a value nested deeper than 16, or with more than 16 tags along a path, does not encode, since a receiver may refuse it. Tags count separately from that nesting: the path from the root of a data section to any item holds at most as many tags as the depth limit, in one run or spread between arrays and maps, and a decoder MUST refuse a data section past it as one nested too deep.
- **Decoded size:** a receiver MUST bound the memory a data section takes once decoded, whatever its encoded length: a `cbor` array of a million one-byte items or a `json` array of a million zeros is a megabyte on the wire and many times that as values in memory. The receiver counts as it decodes, adds each value to a running total, a map key as a value of its own, and refuses the data section at the first value that would take the total past its bound, before it allocates for that value, never after it has decoded the whole. The measure is the protocol unit: every value costs 32, a map key counts as a value, each tag costs 32 beside the value it wraps, and a text string adds its length in UTF-8 bytes and a byte string its length. A scalar, a string, an array or a map costs 32 whatever it holds; the items an array or a map holds are charged as values of their own. So `[1, "ab"]` costs 32 + 32 + 32 + 2 = 98, `{"a": 1}` costs 32 + 32 + 1 + 32 = 97 and `1(5)` costs 32 + 32 = 64. This is the least a receiver charges: a receiver MAY charge more for memory its decoder reserves beyond the values themselves, such as room reserved for an array or map whose length is not given in advance (any `json` array or object, an indefinite-length `cbor` one), the old and the new room while such a container grows, and structures it keeps while decoding, such as the records that find a repeated map key, so it may refuse such a section earlier than its protocol cost alone says. The cost of a scalar, a string, a tag, a definite-length `cbor` array and a definite-length `cbor` map of at most 16 keys that are integers, text or byte strings is exactly the unit for every receiver. A larger map, and a map with a key of any other kind, join the containers above: the structures a receiver keeps to check their keys may be charged beyond the unit. The budget counts the bytes a decoder requests, not the bytes an allocator reserves for them, so an allocator's own overhead for each allocation can add up to about twice the charge for a data section of very many tiny strings. When a data section holds more than one decode fault, which of them a receiver reports is not specified. The bound is a local setting, not advertised in HELLO or WELCOME. Its default is 8 × the receiver's `max_frame`, 8 MiB at the default `max_frame` (§16), and a receiver MUST NOT set it so low that one text string a frame can carry, `max_frame` less one byte, does not decode: its cost is 32 + `max_frame` - 1. A data section past the bound is undecodable (§8.10, §8.2 check 4, §9.1), as one nested too deep is. A sender cannot read the bound, so an application that sends values of very many small items MAY find a receiver refuses them.
- CBOR decoders MUST reject invalid UTF-8 in text strings (RFC 8949 §5.3.1) and a map that holds a key twice (RFC 8949 §5.6), anywhere in a data section, `any` values included. Encoders of either codec MUST NOT write a map that holds a key twice. Two integer keys, two text keys or two byte-string keys are one key when their values are equal; two keys of any other kind are one key when a `cbor` encoder writes the same bytes for them, in the forms given under Encoding order, with map entries in the order held and a NaN as `f9 7e 00`. So 1.0 written as a half or a single float is one key, two NaN keys are one key, and 0.0 and -0.0 are two keys.
- When the session codec is `json`, encoding an `any` value that has no JSON form is a local error. Such a value holds a byte string; a tag; a simple value other than `true`, `false` and `null`, `undefined` included; a NaN or infinite float; a map key that is not text; or a map that holds a key twice. An `any` value that holds a simple value from 20 to 31 has no form in either codec: 20 to 23 are the encodings of `false`, `true`, `null` and `undefined`, and 24 to 31 are reserved (RFC 8949 §3.3).
- **Values that do not encode:** a value does not encode in a codec when it is not a value of its contract type (§12.1), or when the rules of this section give it no form there: the codec table, the rule on repeated map keys, the depth limit, or the CBOR data model. For example: an integer outside its type; an `f32` with no exact single-precision form, such as 0.1; an `any` value with no form in that codec; the catch-all of an open enum (§12.1); a simple value from 20 to 31; a NaN or infinite `f32` or `f64` in `json`; a map that holds a key twice; a value nested deeper than 16; a timestamp outside the range the codec table gives. A value with more than one of these problems does not encode either, and which of them an implementation reports is not specified. Such a value is never sent. Frames without a data section, and PING and PONG, are outside this rule and the table below.
- **Entry rule:** when data enters the server, the server refuses it unless every codec the endpoint offers (§13.8) can encode it, before the data is queued for any session or given an offset. The depth is checked against the data section the value travels in, against 16 as for any encoder. Framing uses up nesting room only: presence info sits inside the array and an entry map of a PRESENCE data section and nests at most 14 (§10.6), and the arguments of a NOTIFY sit inside its array and nest at most 15 each (§9.1). Framing holds no tags, so the tags on each path are counted over the whole data section, against 16, as for any value. This covers a NOTIFY or a datagram sent to any target but Session(id) (§13.1), a publication, and presence info, whatever codecs the recipients use. A send to one known session, Session(id), is encoded in that session's codec and has the outcome the table gives. Refusing at entry keeps replays and recovery (§10.2, §10.5) gapless and exactly-once (§13.7) for subscribers that join later. A snapshot is still encoded and checked before the subscription is registered (§10.2 step 7).

The outcome of a value that does not encode, by frame or data:

| Frame or data | Outcome |
|---|---|
| CALL arguments | The caller fails the call locally with INVALID_ARGUMENT and `nx: true`. Nothing is sent. |
| SUBSCRIBE parameters | The client fails the subscription locally, with no `nx`. Nothing is sent. |
| NOTIFY or datagram sent by a client, sent to Session(id), or refused by the entry rule | Refused to the sending code. Nothing is sent, and no status is defined: each runtime uses its own error type. |
| RESULT, or a typed error detail | The callee answers ERROR INTERNAL, under the disclosure rule of §8.4. |
| SUBSCRIBED snapshot | REQUEST_ERROR INTERNAL, and the subscription is not registered (§10.2 step 7). |
| Presence info at join | REQUEST_ERROR INTERNAL, the subscription is not registered, and no join is emitted (§10.2 step 7). |
| Presence info at update | Refused to the code that supplies it. |
| Publication | Refused to the publishing code. Nothing is published and the offset does not advance. |
| Streamed ITEM (either direction) | Rejected to the producing code, and the call stays open, as for an oversized ITEM (§6.4); no status is defined. |

### 12.4 Code generation requirements (TypeScript reference client)
A conforming generator MUST produce:
- Types for every named type. `i64`/`u64` map to `bigint`; `timestamp` to `Date`; `bytes` to `Uint8Array`; `any` to the runtime's item type (`CborItem` in the reference client).
- A typed proxy per service for server methods:
  - unary → `(args..., opts?) => Promise<R>`
  - server stream → `AsyncIterable<Y>`
  - client stream → accepts an `AsyncIterable<A>` and returns `Promise<R>`
  - bidi → accepts an `AsyncIterable<A>` and returns `AsyncIterable<Y>`
  - notify → `(args...) => void`
  - options include `signal: AbortSignal` (→ CANCEL), `deadline`, `meta`.
- A typed registration surface for client methods (handlers for calls and notifications).
- Typed channel subscriptions exposing the snapshot (§10.2), publications, presence and the recovery position.
- Typed datagram send/receive per topic.
- Typed errors: `ERROR` frames surface as an error class carrying the status code, message and typed detail.
- The manifest fingerprint embedded in the generated code and sent in HELLO.

### 12.5 Fingerprint
The canonical form of a manifest is the output of the writer rules in §12.2 for the contract it describes. Canonicalization MUST reject any manifest that fails the reader rules in §12.2. It MUST also reject a manifest whose parsed JSON differs from that output after ignoring documentation fields and the top-level `name`. Whitespace, string escapes and object member order do not matter. An explicit default (including empty `params` or `"optional": false`), an omitted collection that the writer must include, or an array of named entries out of byte order is a difference.

The fingerprint is SHA-256 over the writer's output serialized with the JSON Canonicalization Scheme (RFC 8785) **after removing every documentation field and the top-level `name`**. A type named `docs` remains in the `types` table. Only normative content (services, methods, channels, datagram topics, types) affects the fingerprint, so editing documentation never invalidates generated clients. The fingerprint identifies an exact contract version. Compatibility is defined in §12.7.

### 12.6 Publication
Servers MAY serve the manifest at `GET {path}/.well-known/pavia/contract` (JSON, with the fingerprint in an `ETag`). The path and the suffix join with one slash: an endpoint at `/` publishes at `/.well-known/pavia/contract`, and one at `/rt/` at `/rt/.well-known/pavia/contract`. The `ETag` is the fingerprint in lowercase hex as a strong entity tag (in double quotes). Servers SHOULD allow disabling this in production; when publication is disabled the server answers 404 Not Found on every HTTP version.

### 12.7 Compatibility rules
| Change | Compatible? |
|---|---|
| Add a service, method, channel namespace or datagram topic | Yes |
| Add a named type | Yes |
| Add an `optional` struct field | Yes |
| Add a required struct field | **No** (old senders omit it) |
| Remove or rename anything | **No** |
| Add a variant to an **open** enum | Yes |
| Add a variant to a closed enum | **No** |
| Change a type, shape or kind | **No** |
| Add a method parameter | **No** |
| Edit only `docs` or the top-level `name` (outside the fingerprint, §12.5) | Yes |
| Closed enum to open enum | Yes |
| Open enum to closed enum | **No** |
| `idempotent` false to true | Yes |
| `idempotent` true to false | **No** |
| Enable `history` on a channel namespace | Yes |
| Change a datagram topic's `mode` or `direction` | **No** |
| Add `snapshot`, `presence_info`, `subscribe` or `error` (old peers expect an empty data section) | **No** |
| Any change not listed above | **No** |

These verdicts hold in both codecs and for every type an addition carries. A receiver built from the older contract ignores the value of an added field and the payload of an added variant without reading it against a type (§12.3, Ignored values), so an added `timestamp`, `uuid` or `any` is as compatible in `cbor` as in `json`.

A named type changes nothing on the wire by itself; the entries that refer to it do, and each is judged by its own row. So adding a named type is compatible, whether or not the same edit adds an entry that refers to it, and removing one is a removal. A `ref` is compared by the name it holds: a `ref` that names another type is a changed type, even when the two definitions are equal, and a change inside a named type is one change, judged once at that type, for every place that refers to it. The row for `docs` and `name` applies when nothing else changed, which is when the two fingerprints are equal (§12.5).

---

## 13. Server semantics

These rules are not wire format, but conforming server implementations MUST follow them, because clients depend on them.

### 13.1 Targets
Servers MUST support sending notifications (NOTIFY) and datagrams to:

| Target | Recipients |
|---|---|
| All | Every session on the endpoint |
| Session(id) / Sessions(ids) | Specific sessions |
| User(id) / Users(ids) | Every session whose principal has that user ID |
| Group(name) / Groups(names) | Every session in the group(s) |
| Any of the above with Except(session ids) | Minus the listed sessions |

- A session matching a target through several routes receives the message **once**.
- Unknown session IDs, users or groups are silently skipped.
- Notifications sent to detached sessions (§7.8) are buffered for replay; datagrams sent to detached sessions, or to sessions without capability `datagrams`, are dropped; sends to ended sessions are no-ops.
- Server-initiated **calls** (§8.8) target exactly one session; a call to an unknown or ended session fails with NOT_FOUND (§8.8). Servers MAY offer a fan-out helper that issues one call per session and aggregates results; on the wire these are independent calls.

### 13.2 Groups
- A group name MUST contain 1 to 255 bytes from the channel name character set (§10.1), including `:`. Servers MUST compare names byte for byte.
- Add/remove a session to/from a named group; both idempotent. A successful add or remove is visible to every send issued after it returns.
- A server MUST bound the number of groups each session belongs to (§16). If adding a new membership would exceed that bound, the server MUST report the refusal to the calling application and leave the session's memberships unchanged.
- Membership is per session, non-durable, and cleared when the session ends (not when it detaches).
- Group operations MUST work for sessions on other nodes in multi-node deployments.

### 13.3 Sessions and users
- A session has at most one user ID, derived from its principal. Anonymous sessions have none and are never matched by User targets.
- A user ID is 1 to 255 bytes of UTF-8 and is compared byte for byte. If authentication yields a user ID outside that bound, the server MUST close the session with INTERNAL before sending WELCOME.
- Two principals that are the same (§7.5) have the same user ID. Credentials that yield a different user ID on refresh or resumption yield a different principal.
- A user may have any number of sessions.

### 13.4 Lifecycle hooks
- **On connect** runs after authentication and before WELCOME is sent, within the handshake timeout (§7.1). It may reject the session (REJECT with FORBIDDEN or another code). It may join groups; those joins take effect when WELCOME is sent, together with the session's registration, and never take effect if the session is rejected. Sends issued before WELCOME do not reach the session.
- **On disconnect** runs exactly once, when the session **ends** (CLOSE in either direction, transport loss or idle timeout without resumption, `resume_window` expiry, or early eviction under the detached-session cap, §7.8), not on transport loss that is later resumed.
- Hooks do not run on resumption.

### 13.5 Backpressure and slow consumers
- Each session has a bounded outbound queue for stream 0 (default 1 MiB), including notifications, channel frames and emulated datagrams. The queue's threshold is its bound.
- Frames in the queue have not been written to the transport, so under resumption they carry no seq yet (§7.8) and dropping one leaves no seq hole.
- Datagrams are dropped first when the queue is over its bound.
- **Lossy-with-recovery for history channels:** when the queue is over its bound, the server SHOULD next drop the session's pending PUBLICATION frames for channels with history and send `UNSUBSCRIBED {code: 2}` for those channels (§10.3); the client resubscribes with `since` and catches up from history at its own pace.
- Frames without a recovery path (notifications, publications on channels without history, other control-stream frames) are never dropped from the queue: while it is over its bound they are still queued, up to a hard cap (default 2 × the bound). Reaching the hard cap, or staying over the bound beyond a configurable grace period (default 5 s), closes the session with SLOW_CONSUMER (no resumption).
- On WebSocket, a write that does not complete within the grace period closes the session the same way (§4.3).
- The replay buffer under resumption applies the recoverable-first order of §7.8.
- A slow session MUST NOT delay delivery to other sessions.
- PING/PONG and CLOSE bypass the queue limit.

### 13.6 Fan-out efficiency
A message sent to many sessions SHOULD be encoded once per codec, with only the per-session header fields (`seq`) differing. This is why data sections are separate from headers (§5.2). A NOTIFY to any target but Session(id) whose arguments a codec the endpoint offers (§13.8) cannot encode is refused by the entry rule of §12.3, even when every recipient uses `cbor`.

### 13.7 Delivery guarantees summary

| Kind | Guarantee |
|---|---|
| Call | Exactly one terminal outcome per call (RESULT/END or ERROR), or local UNAVAILABLE on transport loss |
| Notification | At-most-once; with resumption, exactly-once and ordered per lane within the session lifetime |
| Publication | As notification, plus gapless recovery by `(epoch, offset)` when history is enabled |
| Presence | Eventually consistent; snapshot + deltas |
| Datagram | Best effort; may be lost or reordered (WT); never replayed; `latest` topics deliver monotonically increasing seq |

---

### 13.8 Multi-node deployments

- **Ownership.** A session is owned by the node that accepted its transport. Ownership moves only by takeover: when a resume (§7.8) arrives at a node that does not own the session, that node locates the owner by the session ID in the `resume` map and asks the owner for it. The owner MUST either hand over the complete detached state (principal, granted capabilities, groups, subscriptions, datagram key-to-name bindings, sequence positions and replay buffer) and stop acting for the session, forwarding anything that still arrives to the new owner, or refuse, in which case the resume is answered REJECT RESUME_FAILED. A node MUST NOT act for a session it has handed over. If the owner cannot be reached within the takeover timeout (default 2 s, §16), the resume is answered REJECT RESUME_FAILED and the client starts a new session; channel recovery (§10.5) covers what resumption could not.
- **Backplane outage.** While a node cannot reach the backplane it MUST keep serving the sessions it owns and MUST fail what it cannot complete instead of queuing it:
  - A send whose target may include sessions on other nodes fails with UNAVAILABLE and is delivered to no session, local ones included, so a retry never duplicates a delivery.
  - Publications on channels whose sequencer (§10.5) is on another node fail with UNAVAILABLE, because no offset can be assigned.
  - Server-initiated calls to sessions on other nodes fail with UNAVAILABLE and `nx: true`.
  - Group operations on sessions owned by other nodes fail with UNAVAILABLE.
  - Calls carrying `pavia-idempotency-key` on a session with capability `idempotency` fail with ERROR UNAVAILABLE and `nx: true` when the idempotency store is unreachable; the handler never runs without the duplicate check (§8.7).
  - SUBSCRIBE with `since` fails with REQUEST_ERROR UNAVAILABLE when history cannot be read.
  - SUBSCRIBE without `since` to a channel whose sequencer is on another node fails with REQUEST_ERROR UNAVAILABLE, because SUBSCRIBED needs the channel's current offset (§10.2).

  When the backplane is reachable again the node MUST send `UNSUBSCRIBED {code: 2}` (§10.3) to every local subscriber of a channel whose sequencer is on another node and MUST re-announce presence for its sessions. Notifications published by other nodes during the outage are not recovered (§13.7). If an outage outlasts the presence lease, other nodes report the node's members as left and the re-announce reports them as joined again; presence converges (§10.6).
- **Codecs.** All nodes of one endpoint MUST offer the same codecs, because a resumed or taken-over session keeps the codec it negotiated (§7.8), whichever node serves it next. The entry rule (§12.3) then checks data against every codec the endpoint offers, so a value one node admits encodes on all of them.

---

## 14. Security considerations
- **Transport security:** TLS required outside loopback development.
- **Origin validation:** servers MUST check `Origin` on WebSocket upgrades and WebTransport CONNECT requests to prevent cross-site hijacking, especially when cookies authenticate. A request without `Origin` comes from a non-browser client and is not subject to the allow-list (§4.1); refusals use the statuses of §4.1.
- **Credentials:** only in HELLO/AUTH_REFRESH or cookies; never in URLs, never logged. Resume tokens are secrets with the same handling.
- **Unauthenticated exposure:** before WELCOME the server sends nothing but WELCOME, REJECT or CLOSE. The handshake timeout, which runs until WELCOME, REJECT or CLOSE (§7.1), bounds resource use.
- **Request headers:** for a WebSocket upgrade or WebTransport CONNECT, the server MUST count each decoded header field separately, including repeated fields and fields with empty values. Add the byte lengths of the name and uncompressed value plus 32 bytes per field ([RFC 9113 §6.5.2](https://www.rfc-editor.org/rfc/rfc9113#section-6.5.2), [RFC 9114 §4.2.2](https://www.rfc-editor.org/rfc/rfc9114#section-4.2.2)). If the total exceeds 65,536 bytes, the server MUST refuse the request before starting a session. Use 431 unless another refusal takes precedence (§4.1). An HTTP parser can reject the request before it reaches the endpoint.
- **Resource limits:** servers MUST bound header size, header nesting depth, frame size (`max_frame`), the memory a decoded data section takes (§12.3), concurrent calls, lanes, datagram bindings, subscriptions, group memberships per session, replay buffers and outbound queues, and MUST check lengths before allocating. Manifest readers, such as code generators reading a published manifest, MUST enforce the manifest's size, type depth and name length limits (§12.2).
- **Parsers:** varint, frame, CBOR and JSON decoders MUST be fuzzed (§17).
- **Channel and method authorization** is per request; authorization at connect time alone is insufficient for channels and methods with finer-grained rules.
- **Error disclosure:** internal error details are not sent to clients by default (§8.4).
- **Presence privacy:** presence reveals who is subscribed; channel authorization must account for it. Session IDs appear in presence entries; they are public identifiers, never credentials (§7.2), and cannot be used to target or resume a session from the client side.
- **Rate limits (normative):** per source address: handshakes and resume attempts. Per session: stream opens and CANCELs (§6.5), PINGs (§7.4), notifications, datagrams, control requests. Defaults in §16; every rate is a token bucket (§16). Every inbound datagram counts, including datagrams dropped as unbound or malformed (§11.2, §11.3). Frames retransmitted after resumption (§7.8) do not count against per-session rate limits. Exceeding a per-session limit closes with LIMIT_EXCEEDED; per-address limits reject at the transport layer with 429 (§4.1).
- **Replay:** no frame from TLS/QUIC 0-RTT early data is processed (§4.1); resume tokens are single-use (§7.8). Except on the well-known sub-path (§12.6), a server MUST answer a request on the endpoint path that carries `Early-Data` with 425 Too Early, before any other refusal and before it starts a session (§4.1, §4.3).
- **Compression:** none in v1 and `permessage-deflate` is not negotiated (§4.3). Any future compression MUST never compress credential-bearing frames (HELLO, AUTH_REFRESH) together with attacker-influenced data.
- **CBOR:** headers contain no tags and MUST be rejected if they do; a value read against a contract type accepts only the tag its type declares, and a value no type is read against (an `any` value, an ignored value) may hold any tag, which decoders bound along each path and do not interpret (§12.3). Depth, size and length checks precede allocation everywhere.

---

## 15. Registries

Receivers MUST treat an unknown close code as INTERNAL, an unknown call status code as UNKNOWN (2), and an unknown unsubscribe reason as 2 (resubscribe required), so that codes added later do not break older receivers.

### 15.1 Session close codes
Used by REJECT, GOAWAY and CLOSE. On WebSocket, the close code is `4000 + code`.

| Code | Name | Meaning |
|---|---|---|
| 0 | NORMAL | Normal closure |
| 1 | PROTOCOL_ERROR | Malformed or disallowed frame |
| 2 | UNSUPPORTED_VERSION | No common protocol version or codec |
| 3 | UNAUTHENTICATED | Missing, invalid or expired credentials |
| 4 | FORBIDDEN | Authenticated but not allowed |
| 5 | IDLE_TIMEOUT | Nothing received for `idle` ms |
| 6 | SLOW_CONSUMER | Outbound queue full too long or WebSocket write stalled too long (§4.3, §13.5) |
| 7 | GOING_AWAY | Server draining |
| 8 | INTERNAL | Unexpected server failure |
| 9 | FRAME_TOO_LARGE | Frame exceeds `max_frame` |
| 10 | LIMIT_EXCEEDED | Server capacity or a session limit exceeded |
| 11 | RESUME_FAILED | Resumption not possible |
| 12 | HANDSHAKE_TIMEOUT | Handshake not completed in time (§7.1) |
| 13 | CONTRACT_MISMATCH | Strict contract policy rejected the client |

### 15.2 Call status codes
Used by ERROR, REQUEST_ERROR and AUTH_RESULT. Values and meanings follow gRPC status codes so that tooling and intuition transfer.

| Code | Name | Typical use |
|---|---|---|
| 0 | OK | Success (never in ERROR) |
| 1 | CANCELLED | Caller cancelled |
| 2 | UNKNOWN | Unknown error |
| 3 | INVALID_ARGUMENT | Bad arguments, shape mismatch, invalid channel name |
| 4 | DEADLINE_EXCEEDED | Deadline expired |
| 5 | NOT_FOUND | Application-level "not found" |
| 6 | ALREADY_EXISTS | Duplicate subscription, application conflicts |
| 7 | PERMISSION_DENIED | Authorization failed |
| 8 | RESOURCE_EXHAUSTED | Limits (concurrency, subscriptions, sizes) |
| 9 | FAILED_PRECONDITION | Application precondition not met |
| 10 | ABORTED | Concurrency conflict |
| 11 | OUT_OF_RANGE | Application range errors |
| 12 | UNIMPLEMENTED | Unknown method |
| 13 | INTERNAL | Unexpected failure |
| 14 | UNAVAILABLE | Draining server, transport loss |
| 15 | DATA_LOSS | Unrecoverable data loss |
| 16 | UNAUTHENTICATED | Session has no valid credentials for this operation |

### 15.3 Unsubscribe reasons
`0` normal, `1` permission revoked, `2` resubscribe required, `3` channel closed.

### 15.4 Presence kinds
`0` snapshot, `1` join, `2` leave, `3` update.

---

## 16. Defaults

| Parameter | Default | Where |
|---|---|---|
| Handshake timeout (transport accept to WELCOME, REJECT or CLOSE) | 10 s | §7.1 |
| Heartbeat `hb` | 15 s | §7.4 |
| Idle timeout `idle` | 45 s | §7.4 |
| `max_frame` | 1 MiB (minimum 64 KiB, maximum 2^31, binds both peers) | §5, §7.1, §7.2, §4.1 |
| Header size limit | 16 KiB | §5.4.1 |
| Header and data-section nesting depth; tags on a data-section path | 16 (data sections: every receiver accepts at least 16, and encoders check against 16) | §5.4.1, §12.3 |
| Decoded size of a data section | 8 × `max_frame`, 8 MiB at the default `max_frame` (a local setting of the receiver, not advertised; at least 32 + `max_frame` - 1, the cost of one text string of `max_frame` less one byte) | §12.3, §14 |
| Manifest size | 4 MiB (fixed protocol value) | §12.2 |
| Manifest type depth | 32 (fixed protocol value) | §12.2 |
| Manifest name length | 255 bytes (fixed protocol value) | §12.2 |
| Initial stream credit `window` (WS) | 256 KiB (minimum 64 KiB, maximum 2^31 - 1, binds both peers); a stream's initial credit is `max(window, max_frame - 1)` | §6.4, §7.1, §4.1 |
| `max_calls` (each direction) | 100 | §6.5 |
| `max_subs` | 256 | §10.2 |
| Groups per session | 256 | §13.2 |
| `max_dgram` | 1,100 bytes | §11.3 |
| Datagram bindings per direction | 256 (fixed protocol value) | §11.2 |
| Lanes per direction | 16, lane numbers 1 to 16 (fixed protocol value) | §9.2 |
| `resume_window` | 30 s | §7.8 |
| Replay buffer (per direction) | 1 MiB | §7.8 |
| ACK interval | 1 s or 64 frames | §7.8 |
| Outbound queue (stream 0) | 1 MiB | §13.5 |
| Outbound queue hard cap | 2 × outbound queue | §13.5 |
| Slow-consumer grace | 5 s | §13.5 |
| Pre-authentication buffer | 64 KiB (minimum) | §4.1 |
| WebSocket message size | 2 × `max_frame` | §4.3 |
| Client send high-water mark (WS) | 1 MiB | §4.3 |
| Server inbound unprocessed bytes | 1 MiB | §4.3 |
| Stream open + CANCEL rate | 1,000 / 10 s | §6.5 |
| PING rate | 10 / `hb` (capacity 10, refill 10 per `hb`; any other received frame refills the bucket to capacity) | §7.4 |
| Notification rate (inbound) | 500 / s | §14 |
| Datagram rate (inbound) | 2,000 / s | §14 |
| Control request rate | 100 / s | §14 |
| Handshake + resume attempts per address | 60 / min | §14 |
| Detached sessions per principal (per node; anonymous: per source address) | 8 | §7.8 |
| Detached sessions in total (per node) | 10,000 | §7.8 |
| Maximum session age | 4 h ± 10 % | §7.6 |
| Drain window | 60 s | §7.6 |
| Drain deadline | 5 min | §7.6 |
| Credential expiry grace | 0 s | §7.5 |
| Idempotency retention | 5 min | §8.7 |
| Takeover timeout | 2 s | §13.8 |
| Transport race head-start | 250 ms | §4.4 |
| WebTransport failure cache | 24 h (1 h when WELCOME lists `webtransport`) | §4.4 |

Rates are token buckets: capacity is the stated count and refill is the count divided by the period (1,000 tokens refilled at 100 per second for stream opens). An event that finds the bucket empty exceeds the limit.

---

## 17. Conformance

### 17.1 Conformance levels
| Level | Includes |
|---|---|
| **Core** | Framing, session (§7.1-7.4, initial authentication from §7.5, §7.6, §7.7, §7.10), unary calls, notifications |
| **Streaming** | Core + stream shapes 1-3, CANCEL, deadlines, WS credit |
| **Server calls** | Core + §8.8 |
| **Auth lifecycle** | Core + AUTH_EXPIRING, AUTH_REFRESH, expiry and re-evaluation from §7.5, and §7.9 |
| **Lanes** | Core + §9.2 |
| **Datagrams** | §11 |
| **Resumption** | §7.8 |
| **Channels** | §7.9, §10.1-10.4 |
| **History** | §10.5 |
| **Presence** | §10.6 |

Levels describe features; bindings (§4) and codecs (§5.5) are separate axes. An implementation states which levels it supports on which bindings and codecs, and every claimed level is tested on each binding and codec it lists; `cbor` is mandatory (§5.5). Clients and servers negotiate the rest via capabilities.

### 17.2 Test vectors
The project maintains machine-readable test vectors (`vectors/`):
- **Frame vectors:** hex bytes ↔ decoded frame (type, flags, header in diagnostic notation, data in diagnostic notation), for both bindings. Includes invalid vectors with the expected error.
- **Codec vectors:** contract type + value ↔ `cbor` hex ↔ `json` text.
- **Manifest vectors:** manifests at and past the type depth and name length limits of §12.2, and whether a reader takes them.
- **Scripts:** ordered exchanges (`send`/`expect`/`expect_nothing_within`/`wait`/`close_transport`, where `wait` advances time, with captures and wildcards for values the peer chooses, as defined by the vector format) describing a scenario from the client's perspective. A server conformance runner replays scripts against a server under test; a client conformance runner plays the server side against a client under test.

- **Abuse scripts:** scripts that exercise every session limit in §16 (rapid reset, ping flood, handshake flood, slow HELLO, oversized varints, CBOR depth bombs, datagram floods) and assert the specified close code within a bounded time.

Every normative MUST in this document should be covered by at least one vector or script. Changes to this specification MUST update vectors in the same change.

---

## 18. Open questions
1. **Compression:** per-frame zstd/deflate with a shared-dictionary scheme that never mixes credentials and untrusted data. `permessage-deflate` is excluded (§4.3). Flag bit 0 is reserved. **Decision (draft 0.3):** deferred. Flag bit 0 stays reserved; nothing else is reserved.
2. **Method name interning:** strings in every CALL/NOTIFY are simple but wasteful at high rates. A binding table (like DGRAM_BIND) is a candidate for v1.1; measure first, since CBOR short strings are cheap. **Decision (draft 0.3):** deferred to v1.1. The addition is compatible: a METHOD_BIND extension frame (type 0x80, reserved in §5.6) plus a new header key, negotiated by a capability.
2a. **`cbor-packed` codec (v1.1):** encode structs as arrays in manifest field order, allowed only when both fingerprints match (§12.5). Removes field names from every payload; the fingerprint already guarantees agreement.
2b. **Delta publications (post-1.0):** for large, frequently updated channel values, publish diffs against the previous offset (as Centrifugo does), with a full value at recovery boundaries.
3. **Client-published channel messages** with server-side authorization, versus always going through a server method.
4. **Invisible channel members** (subscribe without appearing in presence).
5. **Generics** in the type system. **Decision (draft 0.3):** not in the manifest; the monomorphization naming rule in §12.1 is normative.
6. **WebTransport over HTTP/2** (IETF draft) as a third binding once browsers ship it; it would replace WebSocket where UDP is blocked.
7. **Session-level flow control on WebSocket** in addition to per-stream credit. **Decision (draft 0.3):** deferred. In-flight ITEM bytes are bounded by `max_calls × max(window, max_frame - 1)` (§6.4; 104,857,500 bytes at the defaults, draft 0.14), stream 0 by the outbound queue (§13.5) and the inbound limit (§4.3).
8. **Priorities** between call streams. **Decision (draft 0.3):** deferred. v1 uses round-robin across call streams (§6.6) and the QUIC stack's defaults; a per-call priority can be added later as a new header key under a capability.
9. **Resumable calls** (surviving transport loss), currently deliberately excluded for simplicity.

---

## Appendix A. Example exchange (WebSocket, resumption granted)

```
C→S  sid=0  HELLO     {14: [1], 16: ["cbor","json"], 18: ["calls","streams","resume","channels","history"],
                       24: h'9f86...', 33: {35: "bearer", 13: "eyJ..."}, 34: {30: "pavia-ts", 52: "0.1.0"}}
S→C  sid=0  WELCOME   {15: 1, 17: "cbor", 18: ["calls","streams","resume","channels","history"],
                       19: "s_7Qm2", 13: h'a1...', 21: {40: 262144, 48: 100, 49: 1048576, 50: 256, 51: 1100},
                       22: 15000, 23: 45000, 37: 30000, 24: h'9f86...'}
C→S  sid=0  SUBSCRIBE {1: 1, 9: "room:general", 41: {10: "e1", 11: 41}, 12: 1}     ← pipelined before WELCOME; seq because resume was requested
S→C  sid=0  SUBSCRIBED{1: 1, 9: "room:general", 10: "e1", 11: 43, 26: true, 12: 1}
S→C  sid=0  PUBLICATION {9: "room:general", 11: 42, 12: 2}  data: {"id": 37(h'...'), "author": "ana", "text": "hi", "sent_at": 1(1758499200.123)}
S→C  sid=0  PUBLICATION {9: "room:general", 11: 43, 12: 3}  data: {...}
C→S  sid=2  CALL      {2: "chat/send", 5: 0, 4: 5000}       data: ["general", "hello"]
S→C  sid=2  RESULT    {}                                     data: 37(h'...')
S→C  sid=0  PUBLICATION {9: "room:general", 11: 44, 12: 4, 44: {0: 1}}  data: {...}   ← ack piggybacked
C→S  sid=0  ACK       {44: {0: 4}}
C→S  sid=4  CALL      {2: "chat/history", 5: 1}              data: ["general"]
S→C  sid=4  ITEM      {}                                     data: {...}
S→C  sid=4  ITEM      {}                                     data: {...}
C→S  sid=4  CANCEL    {}
S→C  sid=4  ERROR     {6: 1, 7: "cancelled"}
             ... transport drops ...
C→S  sid=0  HELLO     {14: [1], 16: ["cbor"], 18: [...], 20: {13: h'a1...', 19: "s_7Qm2", 44: {0: 4}}, 33: {...}}
S→C  sid=0  WELCOME   {..., 19: "s_7Qm2", 13: h'b7...', 43: true, 44: {0: 1}}
S→C  sid=0  PUBLICATION {9: "room:general", 11: 45, 12: 5}  data: {...}   ← buffered while detached; seq assigned when sent
```

---

## Changelog

### draft 0.25
- Both bindings refuse an otherwise valid upgrade or CONNECT with 431 when its request headers exceed 65,536 bytes (§4.1, §14).

### draft 0.24
- The reader rules specify which manifests are valid. The writer defines canonical form, including all required collections and omitting default values (§12.2, §12.5).
- Adding a named type is compatible; a `ref` is compared by name and a named type is judged once; the `docs` and `name` row applies when the fingerprints are equal (§12.7).

### draft 0.23
- Both bindings check a single `Origin` field against exact origins. The rules cover default ports, `null`, an opt-in development exception for loopback and the order of HTTP refusals (§4.1).

### draft 0.22
- The value of an unknown struct field and the payload of an unknown variant of an open enum are ignored values: held to the rules of every data section (well-formed, depth, tags along a path, decoded size, UTF-8, repeated keys) and to no rule of a type, so they may hold any CBOR tag, and a decoder neither refuses nor interprets it. Adding an optional field or a variant of an open enum is compatible in both codecs whatever type it carries (§12.3, §12.7, §14).
- A struct map with a key that is not text is a decode error (§12.3).

### draft 0.21
- After WELCOME, a WebSocket write that exceeds the slow-consumer grace period closes the session with SLOW_CONSUMER without resumption (§4.3, §13.5, §15.1). This includes the PONG owed for a WebSocket PING. The handshake timeout bounds all writes through WELCOME (§7.1).

### draft 0.20
- User IDs are 1 to 255 bytes of UTF-8 and compare byte for byte. An out-of-bounds user ID closes the session with INTERNAL before WELCOME (§13.3).
- Credentials that yield a different user ID on refresh or resumption yield a different principal (§13.3).
- Principal equality requires equal user IDs as well as equal stable principal IDs (§7.5).
- The WELCOME `user` field states the user ID bound (§7.2).
- The server's first frame may be WELCOME, REJECT or CLOSE (§6.2).
- The handshake ends when the server sends WELCOME, REJECT or CLOSE, and the handshake timeout runs until then (§7.1, §14, §16).

### draft 0.19
- Group names follow the channel name grammar and compare byte for byte (§13.2).
- Servers bound group memberships per session and report an add that would exceed the bound without changing membership (§13.2, §14).
- The default limit is 256 groups per session (§16).

### draft 0.18
- A request on the endpoint path that carries `Early-Data`, other than the well-known sub-path, is answered 425 Too Early on either transport binding, before any other refusal on the endpoint path (§4.1, §4.3, §14).
- The well-known contract path joins the endpoint path and `/.well-known/pavia/contract` with one slash, so a root endpoint publishes at `/.well-known/pavia/contract` (§12.6).

### draft 0.17
- A callee whose application has stopped taking the caller's ITEMs on a client-stream or bidirectional call before the call completes MAY discard them, every ITEM it has not taken and those that arrive later, and grant their credit back, and it still answers the call (§6.3, §6.4).
- On a bidirectional call whose callee has already sent END, the deadline's expiry sends nothing, and the callee MAY treat the stream as closed, freeing its `max_calls` place (§8.6).

### draft 0.16
- A callee that has sent END on a bidirectional call and takes no more of the caller's ITEMs SHOULD discard every ITEM it has not taken, both those queued when it sent END and those that arrive later, and grant their credit back, so a caller that is still sending is never stalled (§6.3, §6.4).

### draft 0.15
- A receiver bounds the memory a data section takes once decoded, counting values as it decodes and refusing at the first value that would take the total past its bound, before it allocates for it. The bound is a local setting, not advertised, defaulting to 8 × the receiver's `max_frame`, and never below the cost of one text string of `max_frame` less one byte, 32 + `max_frame` - 1. The cost is the protocol unit of §12.3, 32 per value, map key and tag plus the bytes of each string, which a receiver may exceed for memory its decoder reserves beyond the values; the cost is exactly the unit for scalars, strings, tags, definite-length `cbor` arrays and definite-length `cbor` maps of at most 16 integer, text or byte-string keys (§12.3, §14, §16).
- A data section past the bound is undecodable: an ITEM is answered ERROR INVALID_ARGUMENT without `nx`, CALL arguments with `nx`, NOTIFY arguments are dropped, and a RESULT or an ERROR detail fails the call INTERNAL (§8.2, §8.10, §9.1).

### draft 0.14
- Each call stream's initial credit toward a receiver is `max(window, max_frame - 1)` of that receiver's values, so the initial credit admits any ITEM that can be framed, and a receiver meets the grant obligation by granting back the credit of the items the application consumes (§6.4, §16).
- A CREDIT increment of 0 is a PROTOCOL_ERROR; a send window above 2^31 - 1 is a PROTOCOL_ERROR; a CREDIT on an open call stream on which its receiver sends no more ITEMs is ignored (§6.4).
- HELLO and WELCOME `limits` advertise `window` at most 2^31 - 1 and `max_frame` at most 2^31; above either is a malformed frame (§7.1, §7.2, §16).
- In-flight ITEM bytes toward a peer are bounded by `max_calls × max(window, max_frame - 1)`, 104,857,500 bytes at the defaults (§6.4, §18 item 7).

### draft 0.13
- Lane numbers are per sender: a client lane and a server lane with the same number are different lanes, and the rule against a second LANE_OPEN applies to the lanes of the same sender (§9.2).

### draft 0.12
- `any` is an untyped item of the CBOR data model, which generated code types as the runtime's item type, and encoding an `any` value with no JSON form when the session codec is `json` is a local error (§12.1, §12.3, §12.4).
- `any` has a row in the codec table: map entries in the order held, and in `json` integers with every digit (§12.3).
- A simple value from 20 to 31 has no form in either codec (§12.3).
- CBOR decoders reject invalid UTF-8 and a map that holds a key twice anywhere in a data section, and no encoder writes such a map; the section states when two keys are one, and header maps follow the same rule (§5.4.1, §12.3).
- A value does not encode in a codec when it is not a value of its contract type (§12.1), or when the rules of §12.3 give it no form there: the codec table, the rule on repeated map keys, the depth limit or the CBOR data model. The section lists examples, among them an integer outside its type, a NaN or infinite `f32` or `f64` in `json` and a timestamp outside the range the codec table now states, 0000-01-01T00:00:00.000Z to 9999-12-31T23:59:59.999Z. Which problem an implementation reports for a value with more than one is not specified (§12.3).
- One table gives the outcome of a value that does not encode: a CALL fails locally with INVALID_ARGUMENT and `nx`; SUBSCRIBE parameters fail locally; a NOTIFY, a datagram, a publication or updated presence info is refused to the code that supplies it; a streamed ITEM, in either direction, is rejected to the code that produces it and the call stays open, with no status; a RESULT or error detail becomes ERROR INTERNAL; a snapshot or presence info at join becomes REQUEST_ERROR INTERNAL and the subscription is not registered, since the server encodes the snapshot and checks the presence info before it registers the subscription (§10.2, §10.6, §12.3).
- The entry rule: the server refuses a publication, presence info, and a NOTIFY or datagram to any target but Session(id) when it enters the server, unless every codec the endpoint offers can encode it (§10.4, §10.6, §11.5, §12.3, §13.6).
- All nodes of one endpoint offer the same codecs, since a resumed or taken-over session keeps its codec, and the entry rule checks every codec the endpoint offers (§12.3, §13.8).
- Every receiver accepts data sections nested 16 deep and may accept deeper ones for its own reads; encoders and the entry rule check the data section a value travels in against 16; framing uses up only nesting room, so presence info nests at most 14 and each NOTIFY argument at most 15, and a PRESENCE data section never nests deeper than 16, while the tags on each path are counted over the whole data section against 16 (§9.1, §10.6, §12.3, §16).
- An `f32` with no exact single-precision form, such as 0.1, is outside its type and does not encode; decoders still round a double, or a `json` number read as a double, to the nearest single-precision value for `f32`, and a finite value that rounds to infinity in single precision is a decode error (§12.3).

### draft 0.11
- Tags in a data section count along each path from the root against the depth limit, separately from array and map nesting, and a data section past it is refused as one nested too deep (§5.4.1, §12.3, §16).

### draft 0.10
- Manifest limits: at most 4 MiB of UTF-8 text, types at most 32 deep, depth counted form by form, and names at most 255 bytes; exporters do not write past them and readers refuse past them; abuse scripts cover the session limits of §16, manifest vectors the manifest limits (§12.2, §14, §16, §17.2).
- An open enum's catch-all keeps an unknown variant name of at most 255 bytes, the manifest's name limit, so a variant a newer contract adds always decodes (§12.1).

### draft 0.9
- Data sections have one encoding per value: struct fields in declaration order, `map` keys sorted, shortest integer and float forms, compact `json` with RFC 8785 strings and numbers; decoders accept any order (§5.5, §12.3).

### draft 0.8
Decisions and consistency fixes from the 2026-10-04 issue consistency review.
- Anonymous session defined (§2).
- Requests without `Origin` bypass the allow-list; HTTP refusal statuses 400, 403 and 429 for both bindings (§4.1, §4.2, §4.3, §14).
- Pre-WELCOME budget: clients pipeline at most 64 KiB; the pre-authentication buffer, `max_frame` and `window` have a 64 KiB floor; the floor on `max_frame` and `window` binds both peers and a HELLO below it is malformed (§4.1, §7.1, §16).
- Pipelined frames carry `seq` when `resume` was requested; CLOSE before WELCOME fails pipelined calls like REJECT; a server CLOSE is the only frame allowed before HELLO (§4.1).
- One WebTransport session per QUIC connection; `MAX_STREAMS` covers the control stream (§4.2).
- Control stream is the lowest-numbered client bidirectional stream; a CONNECT without a protocol list is accepted (§4.2).
- Server lowers `idle` and `hb` when the client's QUIC idle timeout leaves less than 15 s of margin; at an effective timeout of 30 s or less `idle` is half of it (§4.2, §7.4).
- Client `bufferedAmount` backpressure holds scheduling classes 3 to 5 only (§4.3).
- During a transport race only HELLO is sent; failure-cache shortening measured from the recorded failure (§4.4).
- Flag bit 0 is the least significant bit (§5.2).
- Malformed headers (bad HeaderLength, not one map, duplicate keys, tags, size or depth) are PROTOCOL_ERROR; nesting depth counting defined (§5.4.1).
- Key 19 `session` added to the `resume` map (§5.7, §7.1, §7.8).
- Opening frame on a closed stream ID is a PROTOCOL_ERROR; only the highest opened ID is tracked (§6.1).
- An early RESULT or ERROR completes the call; CANCEL allowed after END, sent as STOP_SENDING on WebTransport once the send side is finished; a FIN before the terminal frame is handled like a reset; CALL is the request half's terminal frame for unary and server-stream calls; a callee END on a bidirectional call completes it only once the request half closes (§6.3, §6.5, §8.5).
- Oversized ITEMs measured against the frame payload; the rejection stays local and the call continues (§6.4).
- The server enforces the client's `max_calls` on both bindings; LANE_OPEN counts as a stream open (§6.5, §8.8).
- Every frame assigned to a scheduling class; WebTransport priorities approximate the classes; "coalescing" renamed write batching (§6.6).
- `versions` carries major versions only; the handshake timeout runs until WELCOME or REJECT and covers authentication and on-connect (§7.1, §13.4, §15.1, §16).
- `strict` contract policy rejects a HELLO without `contract`; a server without a manifest never rejects (§7.2).
- `retry` is a floor with up to +20 % jitter on top (§7.3, §7.6).
- PING data over 8 bytes is a PROTOCOL_ERROR; the PING rate limit is stated as a token bucket (§7.4, §16).
- Principal equality defined; malformed AUTH_REFRESH redefined; credential expiry grace 0 s, in-flight refresh honored, expiry checked at resume (§7.5, §7.8, §16).
- Drain window and drain deadline defaults (§7.6, §16).
- Close reason truncated to the transport's limit (§7.7).
- Resumption: seq assigned at first write; strict seq check on receive; LANE_OPEN no longer sequenced; capabilities fixed for the session; early replay before WELCOME; datagram seq not preserved (§7.8, §9.2, §11.3).
- Replay buffer: an unsent recoverable eviction leaves no gap, every other eviction lists its lane in `lost`; PRESENCE eviction triggers a resubscribe; control requests, their replies (SUBSCRIBED, REQUEST_ERROR, AUTH_RESULT and UNSUBSCRIBED with a `rid`), DGRAM_BIND in both directions and replacement UNSUBSCRIBED frames are never evicted; frames that cannot fit are rejected locally; re-anchoring accepts skips for the rest of the transport (§7.8, §7.9).
- Resume to a server without `resume` is RESUME_FAILED; resume tokens spent only on success; detached-session caps per node with a 10,000 total default and anonymous sessions grouped by address; WebTransport routing hint needs an HTTP/3-terminating balancer (§7.8, §16).
- `calls` always granted; ungranted-capability exceptions for the idempotency key and `resume` (§7.10).
- A CALL to a notification method is INVALID_ARGUMENT; oversized idempotency keys rejected at check 4 (§8.2).
- `nx` on caller-side local errors for client and server callers; error disclosure applies to every callee (§8.4).
- Idempotency key scope, stored outcomes and in-flight duplicates defined; ordinary metadata without the capability; invalid `meta` names are PROTOCOL_ERROR; unknown `pavia-*` names ignored (§8.7).
- Server-initiated call to an unknown or ended session fails with NOT_FOUND (§8.8, §13.1).
- New §8.10: outcomes for undecodable data sections outside CALL and NOTIFY (§8.10, §9.1, §10.4, §10.6, §11.5).
- Client NOTIFYs are authorized; NOTIFY to a `call` method handled as unknown (§9.1).
- Lane numbers fixed at 1 to 16; lane handlers run one at a time; FIN or reset of a lane stream is a transport loss (§9.2, §16).
- Channel names 1 to 255 bytes, bare names are their own namespace, empty parts invalid (§10.1).
- SUBSCRIBE decodes parameters before authorization; `offset` is the client's state position; a snapshot replaces the `since` replay (§10.2).
- First offset in an epoch is 1; a `since` above the top is not recovered; one sequencer for every channel (§10.4, §10.5, §13.8).
- Presence cap and disabled presence refused with REQUEST_ERROR; own join, merged join and leave, and unknown members defined (§10.6).
- DGRAM_BIND name syntax; binds with an invalid name or for undeclared or forbidden topics ignored; 256 bindings fixed (§11.2, §16).
- Malformed or oversized datagrams dropped on WebTransport and PROTOCOL_ERROR on WebSocket; `max_dgram` measured as a WebTransport payload; DATAGRAM frames in class 5 (§11.3, §11.4).
- Open enums reserve `Unknown`; the catch-all is decode-only (§12.1).
- Manifest: defaults omitted; one identifier grammar for names; new channel field `subscribe`; `idempotent` redefined as a method property; an empty `params` is omitted; arrays of named entries sorted by name, canonicalization rejects unsorted input (§12.2, §12.5).
- SDKs expose the subscription snapshot (§12.4).
- Contract endpoint `ETag` is lowercase hex; 404 when disabled (§12.6).
- More compatibility verdicts and a catch-all row (§12.7).
- Datagrams to detached sessions or sessions without `datagrams` are dropped (§13.1).
- Group changes are visible to later sends; on-connect group joins take effect at WELCOME; on-disconnect covers every way a session ends (§13.2, §13.4).
- Outbound queue: threshold equals the bound, non-recoverable frames queue up to a 2 × hard cap, dropped frames consume no seq (§13.5, §16).
- Resume lookup by session ID; backplane outage rules for sends, group operations, keyed calls, `since` and SUBSCRIBE to a channel sequenced on another node; presence flap after a long partition documented (§13.8).
- Datagram flood bullet removed; rates are token buckets; every inbound datagram counts; retransmitted frames do not (§14, §16).
- Receivers map unknown close codes, status codes and unsubscribe reasons (§15).
- Conformance levels describe features only; new Auth lifecycle and Lanes levels; WebTransport level removed; bindings and codecs are test axes (§17.1).
- Script verb `wait`, captures and wildcards (§17.2).
- Appendix A: `ack` piggybacked on a sequenced frame; session ID in the `resume` map.

### draft 0.7
- Editorial: framework comparisons removed from §1, §1.2, §3 and §8.9; no normative change.

### draft 0.6
- Resume routing hint `?session=<id>` (§7.8). New §13.8 on multi-node deployments: session ownership and takeover, backplane outage behavior; takeover timeout default (§16). Decisions #203 and #206.

### draft 0.5
- Replay buffer pressure: recoverable-first eviction instead of backpressure or loss of resumability; gaps reported per lane with the new key 53 `lost` in WELCOME and in the `resume` map; receivers re-anchor on listed lanes (§5.7, §7.1, §7.2, §7.8, §13.5). Decision #152.

### draft 0.4
- `limits` and `client` maps use integer keys; new keys 48 to 52; key 40 is `window` inside `limits` (§5.7, §7.1, §7.2).

### draft 0.3
Editorial and consistency pass from the C0.1 review (issues #229 to #248). No new features.
- `max_frame` defined as a bound on the Length field (§5.2).
- The `window >= max_frame` rule is replaced by a credit-grant obligation; total in-flight bound stated (§6.4).
- Key 20 `resume` is `{13: token, 44: ack}` (§5.7).
- Lanes on WebSocket use lane streams with LANE_OPEN like WebTransport; the `lane` key on NOTIFY is gone (§4.3, §5.7, §9.1, §9.2).
- AUTH_RESULT uses call status codes; malformed AUTH_REFRESH gets REQUEST_ERROR (§7.5).
- `auth` map uses integer keys; new key 35 `scheme` (§5.7, §7.1).
- Server `window` moves into WELCOME `limits`; key 40 unassigned (§7.2).
- Concurrency check is the first callee check (§8.2).
- Every channel carries `epoch` and `offset`; history only bounds `since` (§10.2, §10.4, §10.5).
- Manifest optional fields are absent, never `null`; defaults listed; canonicalization rejects `null` (§12.2, §12.5).
- GOAWAY `last_stream` removed; key 39 unassigned (§5.7, §7.6).
- 426 only on HTTP/1.1; 405 on HTTP/2 and HTTP/3 (§4.3).
- Control stream FIN or reset without CLOSE is a transport loss (§6.2).
- Registry gaps 39, 40, 42 marked unassigned (§5.7).
- Codec rules pinned: `optional` semantics, `option<unit>` forbidden, timestamp int or float, float widths, base64url padding (§12.1, §12.3).
- Generics: normative monomorphization naming (§12.1).
- Section 18 items 1, 2, 5, 7 and 8 carry explicit decisions; type 0x80 reserved for METHOD_BIND (§5.6, §18).

### draft 0.2
- Pre-WELCOME pipelining with a pre-auth buffer bound; small QUIC windows before authentication (§4.1, §4.2, §6.2).
- 0-RTT early data never processed; `permessage-deflate` excluded; `426` for non-upgrade requests; WebSocket message size cap; client `bufferedAmount` backpressure; server inbound backpressure with idle-timer pause (§4.1, §4.3).
- `transports` hint in WELCOME and a shorter failure cache (§4.4).
- Client `window`, `max_frame`, `max_dgram` in HELLO; each side's limits bound frames sent to it (§6.4, §7.1).
- Stream open/cancel rate limit; sender scheduling classes and coalescing (§6.5, §6.6).
- Session ID format and uniqueness; session IDs are never credentials (§7.2, §14).
- Server-driven liveness for throttled browser tabs; PING rate limit (§7.4).
- Authorization re-evaluation on refresh and resume (§7.5).
- Staggered draining and maximum session age (§7.6).
- Resumption: per-lane sequence counters; all control-stream frames sequenced; `ack` maps, piggybackable; codec/version fixed on resume; detached-session calls fail with `nx`; detached-session limits (§7.8).
- `nx` flag on ERROR and `pavia-idempotency-key` metadata with capability `idempotency` (§8.4, §8.7, §7.10).
- CANCEL/terminal race defined (§8.5).
- Snapshot-on-subscribe (§10.2, §12.2); single-sequencer constraint for history (§10.5); presence `update` kind (§10.6).
- Open enums; `docs` fields excluded from the fingerprint; JSON and CBOR decoder strictness (§12.1, §12.3, §12.5, §12.7).
- Lossy-with-recovery for history channels before SLOW_CONSUMER (§13.5).
- Normative rate limits and abuse scripts (§14, §16, §17.2).
- New open questions: `cbor-packed`, delta publications (§18).
