# Reviewing the public Rust and TypeScript APIs

The [crate boundaries](sans-io.md) apply to every public signature, including trait bounds, aliases and
re-exports. Only the adapter may expose axum types. Each library denies missing documentation. Review
the [listings](../public-api/) with the change that produced them. Explain each change in the pull
request, including how a caller migrates when a path or signature changes.

## R1. Reachability

Start at a crate root and follow public paths, including re-exports through private modules. A `pub`
item that has no public path is internal. A supported item must have documentation and be reachable
from the root through public modules and re-exports without passing through a hidden item. Check
the public fields, variants, associated items, bounds and implementations too.

## R2. Macro support

Each crate may have one hidden module, `__private`, at its root. Give every re-export an explicit
name. Compare that set with the names used by expanded macros, the owning crate's internal tests
and benchmarks, and the lockstep sibling in R3. A missing export breaks downstream code. An unused
export has no reason to be public.
Exercise each new macro shape in a library fixture under `crates/pavia-macros/tests/`. The check
expands each fixture and uses Cargo's dependency names and renames to identify the library that
owns each export. Test-only packages have no library to expand. The check ignores comments and
string, raw string and character literals when counting uses, but R3 still applies to doc comments
and doc attributes. Derive output reached through the server facade may name
`<server>::contract::__private`, where `<server>` is the application's dependency on pavia-server
under any name; the check charges it to pavia-contract.

Amended 2026-12-27 (#541). Count the codec's imports when checking the contract's hidden
exports. The codec and generated code share the contract's conversion helpers.

Amended 2026-12-20 (#218). Mark the server traits `Settle`, `Context`, `Failure`, `Input` and
`Output` with `#[doc(hidden)]`. Keep `MapKey` and `OptionField` visible to callers.

Without that attribute, rustdoc lists the server traits' implementations on public types
even though callers can reach the traits only through the hidden module. The check verifies
the identity of each named re-export, its private seal and the absence of any other public
path. Hiding individual implementations could conceal a public guarantee such as `Default`,
so the check rejects that use.

Required methods of the sealed and macro-implemented traits listed in R4 may also use
`#[doc(hidden)]`. Each such signature may name only `Self` and types exported by the hidden module.
At least one of those types must have no other public path. Keep the method free of generic
parameters, where clauses and type arguments, including lifetimes.

Every local item a public item refers to must have a public path, except the seals in R4. This
includes types, trait bounds, `dyn` trait objects and `impl` trait types. The check accounts for
the compiler's derived `Eq` and `TrivialClone` items.

## R3. Callers

Never import the hidden module in application code, examples, README files or documentation examples.
Direct references are limited to the owning library's tests and benchmarks, with one exception
for the lockstep sibling below. Name each import explicitly.
The same rule applies to function values and type paths. Keep downstream tests of the
public paths separate from tests of the underlying registration functions.

Amended 2026-12-27 (#541). The only lockstep sibling is pavia-codec. It may import
the `__private` module of pavia-contract in files under its own `src/` and `tests/`. This excludes
benchmarks, examples and fuzz targets. The workspace shares one version. The root manifest pins sibling
dependencies to that release, so the published codec gets the contract it was built against.
The check requires every dependency entry for pavia-contract in pavia-codec to specify `=`
followed by the contract's full version. A partial requirement such as `=0.3` admits a range.

The check enforces this rule only inside the workspace. Rust lets an outside crate name the
hidden module, but `#[doc(hidden)]` keeps it out of rustdoc and the API listings we review and
support. A caller that names it gives up the compatibility guarantee. Any release may change it.

Allowing every exactly pinned sibling would let another crate depend on these exports without
reviewing the pair here and in the check. Keeping the 14 helpers public would commit us to their
current design before direct decoding (#536) and typed `any` (#514) reshape it.

Keep `ValueModel` open to implementations and `Node` public. Every handwritten `ContractValue`
implementation names `ValueModel`, whose methods take or return `Node`. Sealing the model would
require exporting a seal for the codec through the hidden module. That would add a third kind
of restriction to R4 and still leave those callers exposed to signature changes in #536 and #514.

## R4. Implementation rights

Callers may name `pavia_contract::MapKey` and `pavia_contract::OptionField`. Each trait requires
`mapping::sealed::Sealed`, which has no public path. Keep that restriction when changing the traits
or re-exporting their bounds. Callers can implement `Contract`, `ContractValue` and `ValueModel`
for their own types.

Amended 2026-12-27 (#541). pavia-contract exposes `FieldTable` and `VariantTable` only through
its `__private` module, alongside `Record`, `Choice` and the other shape types. Both traits
require the private `value::shape::sealed::Sealed` bound. Mark them with `#[doc(hidden)]` so
rustdoc omits their implementations on public schema types. The check verifies the same
restrictions as for the sealed server traits in R2. As R3 records, `ValueModel` remains open
to implementations as the conversion design evolves in #536 and #514.

Amended 2026-12-20 (#218). The service and client macros implement `Service` in the application
crate. A private supertrait would prevent those implementations. Rust gives generated code the
same access as handwritten code, so the check distinguishes two cases.

- **Macro-implemented.** Keep `pavia_server::service::Service` public as the bound on
  `Services::add`. Re-export the same trait under its own name in the hidden module. Require
  at least one required method. Every required item must be a hidden method that satisfies R2.
- **Sealed.** The server implements `Settle`, `Context`, `Failure`, `Input` and `Output` behind
  a private `sealed::Sealed` bound. The seal on `Settle` covers both result arguments so a
  caller cannot substitute a local type for either one. The server implements
  `service::NotifyTarget` and `service::CallTarget` for the calling session. Their private
  bounds in `service::proxy` are `sealed::Notify<Self::Sent>` and `sealed::Call`. The first
  requires `send_notification` and the second requires `send_call`.

Amended 2026-12-27 (#111).
The public `pavia_server::websocket::Accept` trait requires the private
`websocket::sealed::Sealed` bound. Only `Serving` and compatible closures implement it.

Applications can implement `ServiceError`. The blanket implementation of `Failure` uses
`sealed::Sealed<sealed::Failing>` so a local error cannot also implement `Context`, `Input`
or `Output`.

Add each new restricted trait to the check when it lands. A blanket implementation over a
hidden trait would move the same implementation requirement to that trait. A wrapper would
change the bound on `Services::add`. Exempting `Service` by name would let new required items
escape review.

## R5. Server re-exports

`pavia_server` exposes the whole `proto`, `contract` and `codec` crates. Review each definition in
its own library. The server-only derive fixture exercises all three paths with one dependency.

## R6. Library index

| Crate | Surface |
| --- | --- |
| [pavia-proto](../public-api/pavia-proto.txt) | Frames, data and sessions |
| [pavia-contract](../public-api/pavia-contract.txt) | Contract types and manifests |
| [pavia-macros](../public-api/pavia-macros.txt) | Procedural macros |
| [pavia-codec](../public-api/pavia-codec.txt) | Typed encoding and decoding |
| [pavia-server](../public-api/pavia-server.txt) | Server runtime and WebSocket transport |
| [pavia-codegen](../public-api/pavia-codegen.txt) | Client generation |
| [pavia-axum](../public-api/pavia-axum.txt) | Adapter, reviewed ahead of publication in 0.2.0 |
| pavia-cli | Binary only, no Rust library API |

## Reproduce the listings

Run these commands from the repository root on x86-64 Linux with stable Cargo, Node.js 24 and jq.

```sh
rustup toolchain install nightly-2026-10-01 --profile minimal --no-self-update
cargo install --locked --version 0.53.0 cargo-public-api
node --test scripts/public-api.test.mjs
bash scripts/check-public-api.sh
```

The script selects libraries from Cargo metadata. It uses the pinned nightly for rustdoc JSON
(format 61) and macro expansion. It checks hidden items first, then renders the ordinary public
API with cargo-public-api. The required Rust job compares the sorted files byte for byte.

For an intentional change, update the index if necessary and regenerate all listings locally.
Regenerate after a rebase too. Review the resulting diff before committing.

```sh
PAVIA_UPDATE_PUBLIC_API=1 bash scripts/check-public-api.sh
git diff -- docs/public-api
```

## TypeScript client

Review each supported import against its own [listing](../typescript-api/).

| Import | Consumers | Listing |
|---|---|---|
| `@pavia/client` | Applications | [index.txt](../typescript-api/index.txt) |
| `@pavia/client/generated` | Generated clients | [generated.txt](../typescript-api/generated.txt) |
| `@pavia/client/wire` | Protocol tools | [wire.txt](../typescript-api/wire.txt) |

Client maintainers own the package paths, export conditions, types and runtime names. Codegen
maintainers also check that generated callers work against the packed client. For each changed
entry, explain what callers observe and how they can migrate. Compile an affected caller when a
signature changes. A text comparison alone cannot decide compatibility.

The first lines show runtime exports and the type and value roles of each public name. References
such as `generated.CallSignature` point to the declaration's public entry. A private brand records
that instances have a private member even if its name changes.
[files.txt](../typescript-api/files.txt) records condition order, targets and the entries that reach
each declaration file. An entry reaches a file when it re-exports from it or when its listing prints
a declaration from it, including a private helper such as `Hidden$1`. A file marked `internal` is
reached by no entry, so none of its declarations appear in a listing. Review that inventory when
adding, moving or removing an entry. Update the package checks and README import lists with it.

### Compare and refresh

From `clients/typescript`, use Node.js 24.2 or later and the pinned pnpm 12.24.0. The workspace uses native
`tsc` 7.0.2 to emit declarations and the TypeScript 6.0.3 compiler API to read them. The latter
comes from `@typescript/typescript6` 6.0.2. The checker reads the target and libraries from
`tsconfig.base.json`.

```sh
corepack pnpm install --frozen-lockfile
node --test typescript-api.test.mjs
node check-typescript-api.mjs
```

The checker counts the manifest, files under `dist` and any workspace source targets before
reading them. The 0.2.0 package contained 77 files totaling 1,192,093 bytes. The 256-file limit
allows more than three times that file count. The 8 MiB limit allows more than seven times
that size. Both limits bound the input to the compiler.

The checker and its tests run on Linux and Windows. CI runs them on both: the `typescript` job on
Linux and the `typescript-api-windows` job on Windows.

The default command builds the client into a fresh directory with the native `tsc` itself, so it
needs no package manager. The required `typescript` job uses `--built` after a clean build. The
`package` job runs `--packed DIR` on the extracted package. That mode checks declarations and
JavaScript without requiring workspace sources. The import smoke tests run separately. For a
read-only copy of all listings, append `--print`.

For an intentional change, regenerate locally, review every changed entry and commit the listings
with the source. Refresh again after a rebase. CI rejects updates.

```sh
PAVIA_UPDATE_PUBLIC_API=1 node check-typescript-api.mjs
git diff -- ../../docs/typescript-api
git status --short -- ../../docs/typescript-api
node check-typescript-api.mjs
```

When a Dependabot group updates either compiler, check both reported versions and update the
version checks and this guide in that PR. Compare the same client with both toolchains. Review
the emitted declarations and the printed diff before refreshing locally. Use “tool change, no
API change” only if the exposed contract is unchanged. Describe any API changes separately.

### First comparison with 0.2.0

On 2026-12-26 the committed listings were compared with the published `@pavia/client` 0.2.0
package. `DIR` stands for the absolute path of a new, empty local folder. Run the commands from the
repository root.

```sh
mkdir -p DIR/npm DIR/extract
(cd DIR/npm && npm pack @pavia/client@0.2.0 --ignore-scripts --json)
npm view @pavia/client@0.2.0 dist.integrity
node -e 'const c=require("node:crypto"),b=require("node:fs").readFileSync(process.argv[1]);console.log("sha512-"+c.createHash("sha512").update(b).digest("base64"));console.log(c.createHash("sha256").update(b).digest("hex"))' DIR/npm/pavia-client-0.2.0.tgz
tar -xzf DIR/npm/pavia-client-0.2.0.tgz -C DIR/extract
cd clients/typescript
node check-typescript-api.mjs --packed DIR/extract/package
```

The registry reports this integrity value:

```text
sha512-zj4D2sAviTvtgtJlyjtUjhljdrty2p+jd1QDqzOoAkiBwCBZDlNoieJTi2ryuwh3kQVFE1wYELKk1mEGmcOV5w==
```

The `node -e` command prints the SHA-512 of `pavia-client-0.2.0.tgz` in that form, then its SHA-256.
The SHA-512 matched it. The SHA-256 of the tarball is
`f19ca2b61e4df2e4f4bd92092a19228ffb93c77a72d48ecce4656d5a3d3e1e1c`. The checker printed
`check-typescript-api: 4 listings match`. The committed listings differ from the package in nothing.
The extracted package holds 77 files totaling 1,192,093 bytes, as counted above.

## R7. Review a release candidate

Compare the TypeScript listings with the last published package. Verify the archive against the
registry's SHA-512 integrity before extracting it. Run `node check-typescript-api.mjs --packed DIR --print`
on its extracted package and on the candidate. Record the reviewed commit and the SHA-256 of
each file in `docs/typescript-api`, including the inventory. Link each subsequent change to its
reviewed diff and record both hashes. Rebuild from the release tag and check the packed client
against those listings. Investigate any difference before relying on the review.
