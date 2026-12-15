# pavia-proto

The sans-IO core of the Pavia protocol: varints, frames, the WebSocket envelope, header CBOR, typed frames, the stream and call state machines, and a session state machine that a caller drives through `handle_input` and `poll_output`. It also holds the data-section codecs, the capability set and negotiation. It performs no IO and owns no runtime: the caller feeds it bytes, commands and clock readings. The design is in [docs/design/sans-io.md](https://github.com/wolfware-labs/pavia/blob/main/docs/design/sans-io.md).

Most servers use it through [`pavia-server`](https://crates.io/crates/pavia-server), which re-exports it as `pavia_server::proto`. [`pavia-codec`](https://crates.io/crates/pavia-codec) builds the typed `cbor` and `json` codecs on top of it.

## Install

```sh
cargo add pavia-proto
```

## Example

Encode a data-section value in the `cbor` codec and read it back:

```rust
use pavia_proto::data::{Codec, DataLimits, Value, decode, encode};

fn main() {
  let value = Value::Map(vec![(Value::Text("name".to_owned()), Value::Unsigned(7))]);
  let mut cbor = Vec::new();
  encode(&value, Codec::Cbor, &mut cbor).unwrap();
  println!("{cbor:02x?}");
  assert_eq!(decode(&cbor, Codec::Cbor, &DataLimits::default()).unwrap(), value);
}
```

The bytes it prints are `[a1, 64, 6e, 61, 6d, 65, 07]`: a one-entry map, the text `name`, the integer 7. Use `Codec::Json` for the `json` form.

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
