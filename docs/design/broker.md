# Routing notifications through a broker

Decision record for roadmap C6.6 (#103). Status: accepted, 2026-09-21. Updated 2026-12-17 for the single-node implementation. The roadmap now lists multi-node work under M16, formerly M15.

## Problem

A handler can target two groups that overlap. A session in both groups must get one notification (§13.1), even when the sender and the session run on different nodes. The sender must also report an encoding error before any recipient gets the notification (§12.3).

## Decision

Each node owns its sessions and their memberships. The registry subscribes when a topic gains its first local member and unsubscribes when the last leaves. The in-memory broker uses the registry's own indexes as its subscription table. Its session directory returns the local node and the negotiated codec for each live session.

A **broker topic** is an internal routing key between nodes. It is unrelated to channels (§10) and datagram topics (§11) and never appears on the wire.

The crate-private `Broker` trait exposes `node()`, `subscribe(topic)`, `unsubscribe(topic)`, `publish(envelope)` and `locate(session)`. Each send publishes one envelope. The broker delivers it at most once to each interested node across the union of these topics.

| Target | Topics |
| --- | --- |
| `All` | `all` |
| `Session(id)` | `session.<id>` |
| `Sessions(ids)` | One `session.<id>` per ID |
| `Groups(names)` | One `group.<name>` per name |
| `Users(ids)` | One `user.<id>` per ID |
| `Except` | No extra topic. Each receiver applies the exclusions after resolving the target. |

The envelope holds the origin node, a message ID unique to that origin, the target, the method and the [encoded data](targets.md). A single session uses the codec from `locate`. An excluded, unknown or ended single session receives nothing and needs no encoding. A fan-out encodes every distinct offered codec once. An endpoint offering CBOR and JSON pays for both even if every local recipient uses CBOR.

The receiving node takes a snapshot of the matching sessions under the registry lock, counts each session once and releases the lock before polling the queues. A recipient whose codec is missing gets nothing. Each session builds its own NOTIFY header, including its sequence number (§13.6).

## Multi-node requirements

- **C16.1 Distributed broker (#200).** Keep the topic kind separate from the name. Encode named subjects as `<kind>.<base64url(name)>` using the exact name bytes. A dot or wildcard in a name cannot change the subject structure. Only authenticated nodes may publish or forward. Check the envelope's origin against the authenticated sender. If the backplane can repeat a delivery, deduplicate by origin and message ID.
- **C16.2 Remote group operations (#201).** Add `forward(node, op)` with its first caller. The receiving node applies a join or leave only to a session it owns. It acknowledges the operation only after the interest change is visible.
- **C16.3 Session directory (#202).** Use `locate(session)` to find the owner and codec for a single-session send, the owner for remote group operations and server-initiated calls, and the current owner for resume takeover. Forward calls to that owner. Registry lookups, calls and group changes stay local in M6.

A successful group change must be visible to every send issued after it returns (§13.2). Queue interest changes in membership order under the registry lock. Use an unbounded or coalescing queue so the operation never blocks or silently drops a subscription. A broker must release any lock used by subscription changes before calling into the local registry. Await confirmation after releasing the registry lock. The in-memory broker confirms immediately.

Group operations remain synchronous in M6. The breaking change accepted on 2026-12-17 for M16 makes `Registry::add_to_group`, `Registry::remove_from_group`, `HandlerContext::join_group`, `HandlerContext::leave_group` and the corresponding handle operations (#102) asynchronous and fallible. An outage will return UNAVAILABLE (§13.8, #206). Until then, a broker lookup or publication failure delivers nothing, logs one warning and returns success.

## Alternatives considered

- Broadcasting to every node spends bandwidth on nodes without recipients and still needs a session directory for calls.
- Routing every send through a central membership directory puts a shared store on the path of every send and membership change.
