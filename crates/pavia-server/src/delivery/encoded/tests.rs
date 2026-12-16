use pavia_proto::data::{Codec, EncodeError, Value};

use crate::delivery::admit;
use crate::methods::encode;
use crate::test_support::nested;

#[test]
fn admit_checks_offered_codecs_even_when_only_cbor_is_needed() {
  let value = Value::Array(vec![Value::Bytes(vec![1])]);
  for needed in [&[Codec::Cbor][..], &[]] {
    assert_eq!(
      admit(&value, &[Codec::Cbor, Codec::Json], needed, 0).unwrap_err(),
      EncodeError::NotJson
    );
  }
}

#[test]
fn admit_returns_only_the_requested_encoding_and_accounts_for_parent_depth() {
  let offered = [Codec::Cbor, Codec::Json];
  let needed = [Codec::Cbor];
  let boundary = nested(16);
  let encoded = admit(&boundary, &offered, &needed, 0).unwrap();
  assert_eq!(encoded.get(Codec::Cbor), Some(&encode(&boundary, Codec::Cbor, 0).unwrap()));
  assert_eq!(encoded.get(Codec::Json), None);
  assert_eq!(admit(&boundary, &offered, &needed, 1).unwrap_err(), EncodeError::TooDeep);
  assert_eq!(admit(&boundary, &offered, &[], 1).unwrap_err(), EncodeError::TooDeep);
  assert_eq!(admit(&boundary, &needed, &needed, 1).unwrap_err(), EncodeError::TooDeep);
  let too_deep = Value::Array(vec![boundary]);
  assert_eq!(admit(&too_deep, &offered, &needed, 0).unwrap_err(), EncodeError::TooDeep);
}
