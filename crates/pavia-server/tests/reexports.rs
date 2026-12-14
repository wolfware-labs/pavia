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
fn the_contract_reexport_is_the_contract_crate() {
  assert_eq!(
    TypeId::of::<pavia_server::contract::Timestamp>(),
    TypeId::of::<pavia_contract::Timestamp>()
  );
}
