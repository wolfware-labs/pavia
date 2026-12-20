use std::collections::HashMap;
use std::sync::Arc;

use pavia_proto::stream::Shape;

use super::{Body, ClientMethods, MethodName, Signature, Typing};

/// Whether a method answers CALL or takes NOTIFY. A CALL naming a `Notify` method is answered
/// INVALID_ARGUMENT (§8.2 check 3, #48), and a NOTIFY naming a `Call` method is handled like one to
/// an unknown method (§9.1, #55); the registry only records the kind. Only a CALL method has a
/// shape and can be idempotent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Kind {
  /// Invoked with CALL; the callee answers.
  Call {
    /// Who streams in the call (§8.1).
    shape: Shape,
    /// Whether a caller may retry the call (§12.2).
    idempotent: bool,
  },
  /// Invoked with NOTIFY; nothing answers.
  Notify,
}

/// One registered method: its handler, the facts about it the session reads, and its signature, the
/// contract types the manifest lists for it (§12.2). A client method, which the client runs, is a
/// declaration without a handler, a `MethodEntry<()>`
/// ([`register_client_method`](MethodRegistry::register_client_method)).
///
/// A signature is declared with [`param`](Self::param), [`returns`](Self::returns),
/// [`yields`](Self::yields), [`accepts`](Self::accepts) and [`error`](Self::error);
/// [`manifest::render`](crate::manifest::render) checks it against the kind, the shape and, for a server
/// method, the handler.
/// [`register_server_method`](MethodRegistry::register_server_method) leaves values untyped.
/// The internal typed registration path resolves the signature once so the session driver can
/// check arguments, results, error details and stream items with [`crate::codec`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MethodEntry<H> {
  /// What runs when the method is invoked.
  pub handler: H,
  /// CALL, with its shape and idempotence, or NOTIFY.
  pub kind: Kind,
  pub(super) signature: Signature,
  pub(super) typing: Option<Arc<Typing>>,
}

/// The code behind a method: it takes the CALL arguments as dynamic values (§8.2, §12.3) and
/// returns the RESULT value, or with [`fallible`](Self::fallible) a [`HandlerError`](super::HandlerError). A method
/// with no return value returns [`Value::Null`](pavia_proto::data::Value::Null), the codec's unit value. A handler made with
/// [`with_context`](Self::with_context) also gets the [`HandlerContext`](super::HandlerContext) of the session that
/// called it. A handler made with [`server_stream`](Self::server_stream) serves a server-stream
/// method instead: it sends its items and returns no value. A handler made with
/// [`client_stream`](Self::client_stream) serves a client-stream method: it takes the caller's items
/// and returns the RESULT value. A handler made with [`bidi`](Self::bidi) serves a bidirectional
/// method: it takes the caller's items and sends its own. A handler serves the shape of its body
/// only. A CALL of another shape is answered UNIMPLEMENTED with `nx`.
///
/// Both registration paths pass [`Value`](pavia_proto::data::Value)s to the handler. With typed registration the driver
/// converts each argument to its contract representation. For example, a `u64` sent as a JSON
/// decimal string reaches the handler as [`Value::Unsigned`](pavia_proto::data::Value::Unsigned).
#[derive(Clone)]
pub struct Handler {
  pub(super) params: usize,
  pub(super) body: Body,
}

/// The methods of both sides, built once when the application starts and then only read. A server
/// method carries the handler `H` that runs it; a client method is only declared, since the client
/// runs it (§8.8).
#[derive(Debug, Clone)]
pub struct MethodRegistry<H> {
  pub(super) server: HashMap<MethodName, MethodEntry<H>>,
  pub(super) client: Arc<ClientMethods>,
}
