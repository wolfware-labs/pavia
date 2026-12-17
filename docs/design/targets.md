# Encoding a notification for a target

Decision record for roadmap C6.1 (#98). Status: accepted, 2026-12-15. Amended 2026-12-17 (#103). The [broker](broker.md) now provides `locate` and the envelope. Fan-out encoding now covers every distinct offered codec, including those with no local recipients.

## Problem

A handler may send a notification to a session owned by another node. The sender needs to know whether the arguments can be encoded before any recipient is queued (§12.3). A fan-out must give the handler the same answer whether a particular codec has local recipients or only remote ones.

## Decision

The sending node checks and encodes the notification. For a single `Session(id)`, the broker's `locate` operation returns the owning node and the negotiated codec. That codec stays fixed for the life of the session (§13.8), so the sender can encode for that session before forwarding. An unknown or ended session is a successful no-op (§13.1).

For every other target, including `Sessions([id])`, the sender checks the arguments against every codec offered by the endpoint. Failure returns an encoding error before anything enters a queue. The sender produces one shared data section for each distinct offered codec, even on a single node.

## Alternatives considered

- Let the owning node encode. The handler would need a round trip to learn that its notification was refused. An unreachable owner would also need its own outcome.
- Forward the dynamic `Value`. The broker would need a representation for dynamic values, and a codec refusal would occur after the notification had left the sending node.

## Broker envelope

The sender applies the entry rule before publishing. A fan-out envelope carries `Encoded`, with bytes for each distinct offered codec. A single-session envelope uses the codec obtained from the directory. The receiving node can enqueue the matching bytes without encoding the arguments again.
