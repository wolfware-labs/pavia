//! A server crate that depends on `pavia-server` alone reaches the protocol and contract crates through its
//! re-exports, and they are the same crates the server's own signatures name.

use std::any::TypeId;

#[test]
fn the_proto_reexport_is_the_proto_crate() {
  assert_eq!(
    TypeId::of::<pavia_server::proto::data::Value>(),
    TypeId::of::<pavia_proto::data::Value>()
  );
}

#[test]
fn reexports_the_protocol_user_id() {
  use pavia_server::sessions::{InvalidUserId, MAX_USER_ID_BYTES, UserId};

  assert_eq!(TypeId::of::<UserId>(), TypeId::of::<pavia_proto::user_id::UserId>());
  assert_eq!(
    TypeId::of::<InvalidUserId>(),
    TypeId::of::<pavia_proto::user_id::InvalidUserId>()
  );
  assert_eq!(MAX_USER_ID_BYTES, 255);
}

#[test]
fn the_contract_reexport_is_the_contract_crate() {
  assert_eq!(
    TypeId::of::<pavia_server::contract::Timestamp>(),
    TypeId::of::<pavia_contract::Timestamp>()
  );
}
