//! Every codec vector under `vectors/codecs/` (§17.2), run through the typed codecs: a `both` case
//! encodes its value to exactly its `cbor` and `json` and decodes both back to the value; a `decode`
//! case decodes its input to the value, or fails when it carries an `error`, with the case's
//! `max_depth` as its depth limit (16 when absent) and its `max_decoded` as its decoded-size limit
//! (the default when absent); an `encode` case fails to encode its value in
//! the codec its `error` names, with the problem its `reason` names.

mod common;

use common::{Case, cases, same};
use pavia_codec::{Problem, decode, encode};
use pavia_contract::ValueError;
use pavia_contract::schema::Types;
use pavia_proto::data::{Codec, EncodeError, Value};

fn decoded(case: &Case, types: &Types, codec: Codec, input: &[u8]) -> Result<Value, pavia_codec::TypedError> {
  decode(&case.ty, types, input, codec, &case.limits)
}

#[test]
fn runs_every_codec_vector() {
  let all = cases();
  assert_eq!(all.len(), 292, "codec vectors");
  for (types, case) in &all {
    let id = &case.id;
    let bytes = case.cbor.is_some() || case.json.is_some();
    match (case.direction.as_str(), &case.value, case.error) {
      ("encode", Some(value), Some(codec)) if !bytes => {
        let Err(error) = encode(&case.ty, types, value, codec) else {
          panic!("{id}: encoding in {} must fail", codec.name());
        };
        assert_eq!(encode_reason(error.problem()), case.reason.as_deref(), "{id}: {error}");
        continue;
      }
      ("decode", None, Some(_)) | ("both" | "decode", Some(_), None) if bytes => {}
      _ => panic!("{id}: unknown case shape"),
    }
    if let Some(codec) = case.error {
      let input = match codec {
        Codec::Cbor => case.cbor.clone().expect("cbor input"),
        Codec::Json => case.json.clone().expect("json input").into_bytes(),
      };
      assert!(decoded(case, types, codec, &input).is_err(), "{id}: decoding must fail");
      continue;
    }
    let value = case.value.as_ref().unwrap_or_else(|| panic!("{id}: no value"));
    for (codec, input) in [
      (Codec::Cbor, case.cbor.clone()),
      (Codec::Json, case.json.clone().map(String::into_bytes)),
    ] {
      let Some(input) = input else {
        continue;
      };
      if case.direction == "both" {
        let encoded = encode(&case.ty, types, value, codec).unwrap_or_else(|error| panic!("{id}: {error}"));
        assert_eq!(encoded, input, "{id}: {} encoding", codec.name());
      }
      let back = decoded(case, types, codec, &input).unwrap_or_else(|error| panic!("{id}: {} {error}", codec.name()));
      assert!(same(&back, value), "{id}: {} decodes to {back:?}", codec.name());
    }
  }
}

fn encode_reason(problem: &Problem) -> Option<&'static str> {
  match problem {
    Problem::Encode(EncodeError::NotJson) => Some("not json"),
    Problem::Encode(EncodeError::ReservedSimpleValue) => Some("reserved simple value"),
    Problem::Encode(EncodeError::DuplicateKey) => Some("duplicate key"),
    Problem::Value(ValueError::OutOfRange(_)) => Some("out of range"),
    Problem::Value(ValueError::UnknownVariant(_)) => Some("unknown variant"),
    Problem::Value(ValueError::TooDeep) => Some("too deep"),
    _ => None,
  }
}
