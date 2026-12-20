# Pavia specification

This directory holds the protocol specification and every published version of it.

## Layout

```
spec/
  README.md                          this file: policy and version index
  pavia-protocol.md                  editor's draft (the current text, stable path for links)
  versions/
    draft-0.2/pavia-protocol.md      frozen snapshot
    draft-0.3/pavia-protocol.md      frozen snapshot
    1.0/pavia-protocol.md            frozen snapshot, first stable release
```

`pavia-protocol.md` is the file you read and link to. `versions/` is the record: one directory per published version, never edited after it lands.

## How versions work

The model is the one W3C uses for its technical reports and that the OpenAPI and LSP specs use in git: a mutable editor's draft plus dated, immutable snapshots. IETF drafts work the same way (`draft-foo-00`, `-01`, ...), and each draft stays available forever.

Rules:

1. **Every change to the spec is a new version.** A pull request that edits `spec/pavia-protocol.md` must also add `spec/versions/<version>/pavia-protocol.md` with byte-identical content. There is no "small fix" exception; a typo fix is a new draft number.
2. **Snapshots are immutable.** Nothing under `spec/versions/` is modified, renamed or deleted once merged. CI rejects the PR otherwise (`scripts/spec-guard.sh`).
3. **The editor's draft always equals the newest snapshot.** Reviewers diff `spec/pavia-protocol.md` in the PR; the snapshot is a copy.
4. **Version names** come from the `**Version:**` line at the top of the document. While protocol version 1 is unfrozen, snapshots are `draft-0.N`. When the roadmap reaches M19 the text is frozen as `1.0`. Later compatible revisions are `1.1`, `1.2`, and so on.
5. **The changelog lives inside the document** (last section). Each new version adds an entry there, so a snapshot carries its own history.
6. **Test vectors move with the spec.** A change to normative text lands in the same PR as the matching changes under `vectors/` (roadmap, spec-first rule). Vectors are not snapshotted per version; the git tag is the link.
7. **Tags.** Each merged snapshot gets an annotated, signed tag `spec/<version>` on the merge commit (for example `spec/draft-0.3`). The tag is how an implementation states which spec text it was tested against.

Why not the GitHub wiki: wiki pages are outside pull requests and CI, cannot be protected, and cannot change together with `vectors/` in one commit. The spec-first rule needs all three.

## Reviewing a spec change

- Read the diff of `spec/pavia-protocol.md`.
- Check the new snapshot directory name matches the `**Version:**` line.
- Check the changelog entry lists every section touched.
- If the change is normative (a MUST, SHOULD, value, registry entry or wire layout), confirm `vectors/` changed too, or the PR says why not.

## Versions

| Version | Date | Status | Notes |
|---|---|---|---|
| [draft-0.2](versions/draft-0.2/pavia-protocol.md) | 2026-09-21 | Working draft | First version tracked in this repository. |
| [draft-0.3](versions/draft-0.3/pavia-protocol.md) | 2026-09-21 | Working draft | Consistency pass from the C0.1 spec review (#229 to #248). |
| [draft-0.4](versions/draft-0.4/pavia-protocol.md) | 2026-09-21 | Working draft | Integer keys in `limits` and `client` maps. |
| [draft-0.5](versions/draft-0.5/pavia-protocol.md) | 2026-09-21 | Working draft | Replay buffer eviction order and per-lane gap reporting (`lost`). |
| [draft-0.6](versions/draft-0.6/pavia-protocol.md) | 2026-09-21 | Working draft | Resume routing hint; multi-node ownership, takeover and backplane outage (13.8). |
| [draft-0.7](versions/draft-0.7/pavia-protocol.md) | 2026-09-21 | Working draft | Editorial: framework comparisons removed. |
| [draft-0.8](versions/draft-0.8/pavia-protocol.md) | 2026-10-04 | Working draft | Decisions from the issue consistency review: sequencing and replay, early call completion, pre-WELCOME limits, conformance levels by feature, and more (`docs/design/spec-review-2026-10.md`). |
| [draft-0.9](versions/draft-0.9/pavia-protocol.md) | 2026-10-04 | Working draft | One encoding per value for data sections (byte-exact codec vectors). |
| [draft-0.10](versions/draft-0.10/pavia-protocol.md) | 2026-11-24 | Working draft | Manifest size, type depth and name length limits (12.2); open-enum catch-all names up to 255 bytes (12.1). |
| [draft-0.11](versions/draft-0.11/pavia-protocol.md) | 2026-11-28 | Working draft | Tags along a data-section path count against the depth limit (5.4.1, 12.3, 16). |
| [draft-0.12](versions/draft-0.12/pavia-protocol.md) | 2026-12-01 | Working draft | any is an untyped item, typed as the runtime's item type; json encode errors for items with no JSON form; no repeated map keys; every receiver accepts data sections 16 deep, and encoders and the entry rule check against 16; one entry rule and one outcome table for values that do not encode (5.4.1, 9.1, 10.2, 10.4, 10.6, 11.5, 12.1, 12.3, 12.4, 13.6, 13.8, 16). |
| [draft-0.13](versions/draft-0.13/pavia-protocol.md) | 2026-12-05 | Working draft | Lane numbers are per sender: a client lane and a server lane with the same number are different lanes (9.2). |
| [draft-0.14](versions/draft-0.14/pavia-protocol.md) | 2026-12-05 | Working draft | Initial credit max(window, max_frame - 1); CREDIT 0 and windows above 2^31 - 1 are PROTOCOL_ERROR; ceilings on advertised window and max_frame; the in-flight bound restated (6.4, 7.1, 7.2, 16, 18). |
| [draft-0.15](versions/draft-0.15/pavia-protocol.md) | 2026-12-09 | Working draft | A receiver bounds the memory a decoded data section takes, a local setting defaulting to 8 × `max_frame`; a data section past it is undecodable (8.2, 8.10, 9.1, 12.3, 14, 16). |
| [draft-0.16](versions/draft-0.16/pavia-protocol.md) | 2026-12-10 | Working draft | A callee that has sent END on a bidirectional call and takes no more of the caller's ITEMs SHOULD discard every ITEM it has not taken, queued or arriving later, and grant their credit back (6.3, 6.4). |
| [draft-0.17](versions/draft-0.17/pavia-protocol.md) | 2026-12-10 | Working draft | A callee whose application has stopped taking the caller's ITEMs on a client-stream or bidirectional call MAY discard the ones it has not taken and those that arrive later, granting their credit back, and still answers the call (6.3, 6.4). On a bidirectional call whose callee has sent END, the deadline's expiry sends nothing and the callee MAY treat the stream as closed (8.6). |
| [draft-0.18](versions/draft-0.18/pavia-protocol.md) | 2026-12-14 | Working draft | Both transport bindings answer a request on the endpoint path that carries `Early-Data` with 425 Too Early, before any other refusal. The well-known sub-path is exempt (4.1, 4.3, 12.6, 14). The well-known contract path joins the endpoint path with one slash (12.6). |
| [draft-0.19](versions/draft-0.19/pavia-protocol.md) | 2026-12-14 | Working draft | Group names follow the channel name grammar, and each session has a group limit that defaults to 256 (13.2, 14, 16). |
| [draft-0.20](versions/draft-0.20/pavia-protocol.md) | 2026-12-15 | Working draft | User IDs have a byte-length bound and take part in principal equality. CLOSE can be the first server frame (6.2, 7.2, 7.5, 13.3). |
| [draft-0.21](versions/draft-0.21/pavia-protocol.md) | 2026-12-16 | Working draft | After WELCOME, a WebSocket write that exceeds the slow-consumer grace period closes the session with SLOW_CONSUMER without resumption (4.3, 13.5, 15.1). This includes the PONG owed for a WebSocket PING. The handshake timeout bounds all writes through WELCOME (7.1). |
| [draft-0.22](versions/draft-0.22/pavia-protocol.md) | 2026-12-20 | Working draft | Ignored values (unknown struct fields, unknown open-enum payloads) follow the data-section rules only and may hold any tag; compatible additions hold in both codecs for every type (12.3, 12.7, 14). |
| [draft-0.23](versions/draft-0.23/pavia-protocol.md) | 2026-12-20 | Working draft | Origin matching, the development loopback exception and HTTP refusal order for both bindings (4.1). |
| [draft-0.24](versions/draft-0.24/pavia-protocol.md) | 2026-12-20 | Working draft | Reader rules define valid manifests. Writer output defines canonical form. Compatibility checks compare named types once and references by name (12.2, 12.5, 12.7). |
| [draft-0.25](versions/draft-0.25/pavia-protocol.md) | 2026-12-20 | Working draft | Request header accounting and HTTP 431 for oversized upgrades and CONNECT requests (4.1, 14). |
