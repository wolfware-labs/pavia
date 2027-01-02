//! Server calls to the client (§8.8): each one waits here, by stream, until the client answers,
//! the caller abandons it, or the session ends.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use pavia_proto::data::{self, Codec, DataLimits, Value};
use pavia_proto::registry::StatusCode;
use pavia_proto::session::{Answer, Session};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::methods::{Handler, MethodRegistry, Typing, Undeclared};
use crate::sessions::{CallError, Calling};

struct Reply {
  token: u64,
  sender: oneshot::Sender<Result<Value, CallError<Value>>>,
  typing: Option<Arc<Typing>>,
}

#[derive(Default)]
pub(super) struct Outgoing {
  waiting: HashMap<u64, Reply>,
  streams: HashMap<u64, u64>,
}

impl Outgoing {
  pub(super) fn open(&mut self, session: &mut Session, calling: Calling, codec: Codec, methods: &MethodRegistry<Handler>) {
    let Calling {
      token,
      method,
      arguments,
      typing,
      deadline,
      claim,
      reply,
    } = calling;
    if let Err(undeclared) = Undeclared::check_call(methods.client_declarations(), method.as_str(), arguments.len()) {
      let code = match undeclared {
        Undeclared::Method | Undeclared::OtherDeclaration | Undeclared::NotUnary { .. } => StatusCode::Unimplemented,
        Undeclared::NotACall | Undeclared::NotANotification | Undeclared::Count { .. } => StatusCode::InvalidArgument,
      };
      let _ = reply.send(Err(CallError::new(code, undeclared.to_string(), true, None)));
      return;
    }
    let params = typing.as_ref().map(|t| (&t.params, t.types.as_ref()));
    let data = match super::encode_data(&Value::Array(arguments), codec, params) {
      Ok(data) => data,
      Err(error) => {
        let refusal = CallError::new(
          StatusCode::InvalidArgument,
          format!("arguments not sent: {error}"),
          true,
          None,
        );
        let _ = reply.send(Err(refusal));
        return;
      }
    };
    let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
    if left.is_some_and(|left| left < Duration::from_millis(1)) {
      let _ = reply.send(Err(CallError::deadline_exceeded(true)));
      return;
    }
    if !claim.open() {
      return;
    }
    match session.call(method.as_str().to_owned(), data, left) {
      Ok(stream) => {
        self.waiting.insert(
          stream,
          Reply {
            token,
            sender: reply,
            typing,
          },
        );
        self.streams.insert(token, stream);
      }
      Err(refused) => {
        let _ = reply.send(Err(CallError::refused(refused)));
      }
    }
  }

  pub(super) fn abandon(&mut self, token: u64) -> Option<u64> {
    let stream = self.streams.remove(&token)?;
    self.waiting.remove(&stream);
    Some(stream)
  }

  pub(super) fn answered(&mut self, stream: u64, answer: Answer, codec: Codec, limits: &DataLimits) {
    if let Some(reply) = self.waiting.remove(&stream) {
      self.streams.remove(&reply.token);
      let _ = reply.sender.send(decoded(answer, codec, limits, reply.typing.as_deref()));
    }
  }

  #[cfg(test)]
  pub(super) fn sizes(&self) -> (usize, usize) {
    (self.waiting.len(), self.streams.len())
  }
}

fn decoded(answer: Answer, codec: Codec, limits: &DataLimits, typing: Option<&Typing>) -> Result<Value, CallError<Value>> {
  let decode = |data: &[u8], section: &str, select: fn(&Typing) -> Option<&pavia_contract::schema::Type>| {
    let failed = || CallError::undecodable(section);
    if let Some(typing) = typing {
      let ty = select(typing).ok_or_else(failed)?;
      pavia_codec::decode(ty, &typing.types, data, codec, limits).map_err(|_| failed())
    } else {
      data::decode(data, codec, limits).map_err(|_| failed())
    }
  };
  match answer {
    Answer::Result(result) => decode(&result.data, "RESULT", |t| Some(t.returns())),
    Answer::Error(error) => {
      let detail = if error.data.is_empty() {
        None
      } else {
        Some(decode(&error.data, "ERROR detail", Typing::detail)?)
      };
      let code = match StatusCode::from_u64_lossy(error.code) {
        StatusCode::Ok => StatusCode::Unknown,
        code => code,
      };
      Err(CallError::new(code, error.msg, error.nx == Some(true), detail))
    }
  }
}
