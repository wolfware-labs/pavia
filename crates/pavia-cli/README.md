# pavia-cli

The `pavia` command-line tool. Its one command generates a TypeScript client from a contract manifest, using [`pavia-codegen`](https://crates.io/crates/pavia-codegen). The generated module runs on [`@pavia/client`](https://www.npmjs.com/package/@pavia/client).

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
  ]
}
```

Generate the client:

```sh
pavia codegen ts manifest.json --out src
```

It prints `pavia: wrote src/contract.ts`, creating `src` when it is missing. The module exports a `GreetingClient` with a typed `hello` method. `--names camel` writes field, param and method names in camelCase; the default, `identity`, keeps the manifest's names.

Exit status 2 means a wrong command line, 1 a failure such as an unreadable or invalid manifest. A server written with [`pavia-server`](https://crates.io/crates/pavia-server) exports its manifest from its registered methods.

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
