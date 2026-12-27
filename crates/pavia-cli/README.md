# pavia-cli

The `pavia` command-line tool checks whether two contract files are compatible. It also generates a TypeScript client from a manifest using [`pavia-codegen`](https://crates.io/crates/pavia-codegen). The generated module runs on [`@pavia/client`](https://www.npmjs.com/package/@pavia/client).

## Install

```sh
cargo install pavia-cli
```

## Example

Save a manifest as `manifest.json`. This one has one service, `greeting`, with one call:

```json
{
  "channels": [],
  "datagrams": [],
  "name": "hello-app",
  "pavia": 1,
  "services": [
    {
      "client_methods": [],
      "name": "greeting",
      "server_methods": [
        {
          "kind": "call",
          "name": "hello",
          "params": [{ "name": "name", "type": "string" }],
          "returns": "string",
          "shape": "unary"
        }
      ]
    }
  ],
  "types": {}
}
```

Generate the client:

```sh
pavia codegen ts manifest.json --out src
```

It prints `pavia: wrote src/contract.ts`, creating `src` when it is missing. The module exports a `GreetingClient` with a typed `hello` method. `--names camel` writes field, param and method names in camelCase; the default, `identity`, keeps the manifest's names.

Exit status 2 means a wrong command line, 1 a failure such as an unreadable or invalid manifest. A server written with [`pavia-server`](https://crates.io/crates/pavia-server) exports its manifest from its registered methods.

## Compare two contracts

Save the last released manifest as `old.json` and the proposed replacement as `new.json`. Run the check in this order because adding a service is compatible and removing one is breaking.

```sh
pavia contract diff old.json new.json
```

For example, changing the type of the first argument of `greeting/hello` from `string` to `bytes` produces one line and exits with status 1.

```text
breaking services.greeting.server_methods.hello.params[0].type type_shape_or_kind_changed
```

The checker applies [the compatibility table](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md#127-compatibility-rules). It compares parameters and tuple items by position, starting at zero. Renaming a named entry reports a removal and an addition; renaming a parameter reports one removal at its `name`. Adding a named type is compatible, also in the same edit as the entry that uses it. The checker visits each definition once at `types.Name` and compares references by target name. It treats unlisted changes as breaking. If only documentation or the application name changed, it prints `compatible $ docs_or_name_edited`. Identical documents print nothing.

Both inputs must be valid UTF-8 manifests of at most 4 MiB each. Types can nest up to 32 levels. Include empty collections, omit defaults and sort services, methods, channels and datagrams by name in byte order. The checker rejects duplicate keys and verifies that each source fingerprint matches the model. File code generation also accepts unsorted lists and explicit defaults.

### Use the exit status in CI

```sh
result=0
pavia contract diff old.json new.json --json > report.json || result=$?
case "$result" in
  0) echo "Compatible" ;;
  1) echo "Breaking changes in report.json" >&2 ;;
  2) echo "Check the command arguments" >&2 ;;
  3) echo "The comparison failed" >&2 ;;
esac
exit "$result"
```

The JSON report has `format` 1, a Boolean `breaking`, an `omitted` count, `fingerprints` with lowercase hexadecimal `old` and `new` values, and a `changes` array. Each change has a `path`, a `rule` and a `verdict` of `compatible` or `breaking`. Path elements are string keys or integer positions. A namespace such as `team.ops/1@eu` stays one key. An empty path means the document root. An empty array of changes means the documents match. Reports list at most 1,000 changes. The exit status and `breaking` count every change. A breaking report always shows at least one breaking change. JSON includes `omitted` even when the count is zero. When changes are omitted, the text report ends with `<n> more changes not shown` on standard output. Invalid input leaves standard output empty. Diagnostics go to standard error.

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
