# pavia-codec

Typed data sections for Pavia: a value of a contract type is checked against its type, encoded and decoded in the `cbor` and `json` codecs. It sits on the untyped data-section codec of [`pavia-proto`](https://crates.io/crates/pavia-proto) and the type system of [`pavia-contract`](https://crates.io/crates/pavia-contract), and performs no IO.

Use `to_value` before `encode` and `from_value` after `decode` to work with Rust types that implement `ContractValue`. The `Contract` derive requires `ContractValue` on every field. Match `Problem::Value` to handle the same `ValueError` from a typed codec or a Rust conversion.

## Install

```sh
cargo add pavia-codec pavia-contract pavia-proto
```

## Example

Encode a `u64` in the `json` codec. The codec writes 64-bit integers as decimal strings, so the whole range survives JavaScript numbers:

```rust
use pavia_codec::{decode, encode};
use pavia_contract::schema::{Primitive, Type, Types};
use pavia_proto::data::{Codec, DataLimits, Value};

fn main() {
  let ty = Type::from(Primitive::U64);
  let types = Types::new();
  let json = encode(&ty, &types, &Value::Unsigned(u64::MAX), Codec::Json).unwrap();
  println!("{}", String::from_utf8_lossy(&json));
  let back = decode(&ty, &types, &json, Codec::Json, &DataLimits::default()).unwrap();
  assert_eq!(back, Value::Unsigned(u64::MAX));
}
```

It prints `"18446744073709551615"`. `encode` refuses a value that does not fit its type, and `decode` refuses an encoding the type does not allow, such as an integer out of range or a duplicate key.

Use `TypedError::kind()` to distinguish codec failures, conversion limits and type mismatches. `to_value`, `from_value` and `encode` report excessive nesting as `ErrorKind::TooDeep`. A depth limit on incoming bytes produces `ErrorKind::Undecodable(DecodeError::TooDeep)`.

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
