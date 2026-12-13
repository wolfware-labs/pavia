# pavia-cli

The `pavia` binary. Its one command is `pavia codegen ts <manifest.json> --out <dir> [--names identity|camel]`, which reads a manifest file and writes the TypeScript module for it to `<dir>/contract.ts`. Exit status 2 means a wrong command line, 1 a failure.

Rules: Must not pull a runtime into `pavia-proto` or `pavia-contract`; it links them as libraries.

Part of the [Pavia workspace](https://github.com/wolfware-labs/pavia); see the repository README for the layout and [`docs/design/sans-io.md`](https://github.com/wolfware-labs/pavia/blob/main/docs/design/sans-io.md) for the crate boundaries.
