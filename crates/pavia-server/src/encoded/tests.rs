use pavia_proto::data::{Codec, EncodeError, Value};

use crate::encoded::admit;
use crate::methods::encode;
use crate::test_support::nested;

#[test]
fn admit_refuses_a_value_one_codec_cannot_encode() {
  let value = Value::Array(vec![Value::Bytes(vec![1])]);
  assert_eq!(
    admit(&value, &[Codec::Cbor, Codec::Json], 0).unwrap_err(),
    EncodeError::NotJson
  );
}

#[test]
fn admit_encodes_each_codec_and_accounts_for_parent_depth() {
  let codecs = [Codec::Cbor, Codec::Json];
  let boundary = nested(16);
  let encoded = admit(&boundary, &codecs, 0).unwrap();
  for codec in codecs {
    assert_eq!(encoded.get(codec), Some(&encode(&boundary, codec, 0).unwrap()));
  }
  assert_eq!(admit(&boundary, &codecs, 1).unwrap_err(), EncodeError::TooDeep);
  assert_eq!(admit(&boundary, &[Codec::Cbor], 1).unwrap_err(), EncodeError::TooDeep);
  let too_deep = Value::Array(vec![boundary]);
  assert_eq!(admit(&too_deep, &codecs, 0).unwrap_err(), EncodeError::TooDeep);
}
