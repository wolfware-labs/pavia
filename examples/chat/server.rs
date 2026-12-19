//! Send room messages to a group and whispers to every session of a user.

use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};

use anyhow::Context;
use pavia_contract::Contract;
use pavia_proto::data::Value;
use pavia_proto::error::ErrorStatus;
use pavia_proto::frame::{Auth, Token};
use pavia_proto::registry::StatusCode;
use pavia_proto::session::ValidConfig;
use pavia_server::auth::{AllowAll, AuthFailure, Authenticator, Principal, RequestContext};
use pavia_server::manifest::manifest;
use pavia_server::methods::{Handler, HandlerContext, HandlerError, MethodEntry, MethodName, MethodRegistry, StatusError};
use pavia_server::session;
use pavia_server::sessions::{GroupName, Registry, Target, UserId};
use pavia_server::websocket::{Config, Endpoint, Transport};

const ROOMS: [&str; 2] = ["general", "random"];
const MAX_TEXT_CHARS: usize = 500;

/// A toy lookup for three public example credentials. Anyone can use any of them.
fn user_for(auth: Option<&Auth>) -> Result<&'static str, AuthFailure> {
  let Some(Auth {
    scheme,
    token: Token::Text(token),
  }) = auth
  else {
    return Err(AuthFailure::Unauthenticated);
  };
  match (scheme.as_str(), token.as_str()) {
    ("bearer", "demo-amber") => Ok("ana"),
    ("bearer", "demo-blue") => Ok("ben"),
    ("bearer", "demo-coral") => Ok("cy"),
    _ => Err(AuthFailure::Unauthenticated),
  }
}

/// Toy authenticator for loopback use. Replace it before deploying a real service.
struct ExampleAuthenticator;

impl Authenticator for ExampleAuthenticator {
  fn schemes(&self) -> &[String] {
    static BEARER: LazyLock<[String; 1]> = LazyLock::new(|| ["bearer".to_owned()]);
    &*BEARER
  }

  async fn authenticate(&self, auth: Option<&Auth>, _: &RequestContext) -> Result<Principal, AuthFailure> {
    user_for(auth).map(Principal::for_user)
  }
}

#[derive(Debug, Contract)]
struct ChatMessage {
  room: String,
  from: String,
  text: String,
}

impl From<ChatMessage> for Value {
  fn from(message: ChatMessage) -> Self {
    Self::Map(vec![
      (Self::Text("room".into()), Self::Text(message.room)),
      (Self::Text("from".into()), Self::Text(message.from)),
      (Self::Text("text".into()), Self::Text(message.text)),
    ])
  }
}

#[derive(Debug, Contract)]
struct DirectMessage {
  from: String,
  text: String,
}

impl From<DirectMessage> for Value {
  fn from(message: DirectMessage) -> Self {
    Self::Map(vec![
      (Self::Text("from".into()), Self::Text(message.from)),
      (Self::Text("text".into()), Self::Text(message.text)),
    ])
  }
}

fn refusal(code: StatusCode, message: impl Into<String>) -> StatusError {
  StatusError::new(ErrorStatus::try_from(code).expect("a chat refusal cannot be OK"), message)
}

fn text_argument(value: Option<Value>) -> Result<String, StatusError> {
  match value {
    Some(Value::Text(text)) => Ok(text),
    _ => Err(refusal(StatusCode::InvalidArgument, "expected a text argument")),
  }
}

fn sender(context: &HandlerContext) -> Result<String, StatusError> {
  context
    .principal()
    .user()
    .map(str::to_owned)
    .ok_or_else(|| refusal(StatusCode::Unauthenticated, "sign in to send a message"))
}

fn room(name: &str) -> Result<GroupName, StatusError> {
  if !ROOMS.contains(&name) {
    return Err(refusal(StatusCode::InvalidArgument, "unknown room"));
  }
  Ok(GroupName::parse(name).expect("each listed room is a valid group name"))
}

fn check_text(text: &str) -> Result<(), StatusError> {
  if text.chars().nth(MAX_TEXT_CHARS).is_some() {
    return Err(refusal(
      StatusCode::InvalidArgument,
      format!("message exceeds {MAX_TEXT_CHARS} characters"),
    ));
  }
  if text.chars().any(|ch| {
    ch.is_control() || matches!(ch, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
  }) {
    return Err(refusal(
      StatusCode::InvalidArgument,
      "message contains a control or bidirectional formatting character",
    ));
  }
  Ok(())
}

async fn join(context: HandlerContext, arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let group = room(&text_argument(arguments.into_iter().next())?)?;
  let joined = context
    .join_group(&group)
    .map_err(|_| refusal(StatusCode::ResourceExhausted, "too many rooms"))?;
  Ok(Value::Bool(joined))
}

async fn leave(context: HandlerContext, arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let group = room(&text_argument(arguments.into_iter().next())?)?;
  Ok(Value::Bool(context.leave_group(group.as_str())))
}

async fn say(context: HandlerContext, arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let mut arguments = arguments.into_iter();
  let name = text_argument(arguments.next())?;
  let group = room(&name)?;
  if !context.is_in_group(&group) {
    return Err(refusal(StatusCode::PermissionDenied, "join the room before sending").into());
  }
  let text = text_argument(arguments.next())?;
  check_text(&text)?;
  let message = ChatMessage {
    room: name,
    from: sender(&context)?,
    text,
  };
  let method = MethodName::parse("chat/message").expect("a valid method name");
  context
    .notify_target(&Target::group(group), &method, vec![message.into()])
    .await
    .map_err(HandlerError::unexpected)?;
  Ok(Value::Null)
}

async fn whisper(context: HandlerContext, arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let mut arguments = arguments.into_iter();
  let to = text_argument(arguments.next())?;
  let user = UserId::parse(&to).map_err(|_| refusal(StatusCode::InvalidArgument, "invalid user ID"))?;
  let text = text_argument(arguments.next())?;
  check_text(&text)?;
  let message = DirectMessage {
    from: sender(&context)?,
    text,
  };
  let method = MethodName::parse("chat/direct").expect("a valid method name");
  context
    .notify_target(&Target::user(user), &method, vec![message.into()])
    .await
    .map_err(HandlerError::unexpected)?;
  Ok(Value::Null)
}

fn methods() -> anyhow::Result<MethodRegistry<Handler>> {
  let mut methods = MethodRegistry::new();
  methods.register_server_method(
    "chat/join",
    MethodEntry::call(Handler::with_context(1, join))
      .param::<String>("room")
      .returns::<bool>(),
  )?;
  methods.register_server_method(
    "chat/leave",
    MethodEntry::call(Handler::with_context(1, leave))
      .param::<String>("room")
      .returns::<bool>(),
  )?;
  methods.register_server_method(
    "chat/say",
    MethodEntry::call(Handler::with_context(2, say))
      .param::<String>("room")
      .param::<String>("text")
      .returns::<()>(),
  )?;
  methods.register_server_method(
    "chat/whisper",
    MethodEntry::call(Handler::with_context(2, whisper))
      .param::<String>("to")
      .param::<String>("text")
      .returns::<()>(),
  )?;
  methods.register_client_method("chat/message", MethodEntry::notify(()).param::<ChatMessage>("message"))?;
  methods.register_client_method("chat/direct", MethodEntry::notify(()).param::<DirectMessage>("message"))?;
  Ok(methods)
}

type Session = Pin<Box<dyn Future<Output = ()> + Send>>;

fn endpoint() -> anyhow::Result<Endpoint<impl Fn(Transport) -> Session + Clone>> {
  let methods = Arc::new(methods()?);
  let config = Config::new("/rt", &ValidConfig::default()).with_manifest(&manifest("chat", &methods)?)?;
  let sessions = Registry::new();
  Ok(Endpoint::new(config, move |transport| -> Session {
    let methods = Arc::clone(&methods);
    let sessions = sessions.clone();
    Box::pin(async move {
      session::run(transport, &sessions, &methods, &ExampleAuthenticator, &Arc::new(AllowAll)).await;
    })
  }))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let dir = std::env::args_os()
    .nth(1)
    .context("pass the folder containing the built chat page")?;
  pavia_examples::run(endpoint()?, Path::new(&dir)).await
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests {
  use pavia_examples::keep_current;
  use pavia_proto::data::Value;
  use pavia_proto::frame::{Auth, Token};
  use pavia_proto::registry::StatusCode;
  use pavia_server::auth::AuthFailure;

  use super::{ChatMessage, DirectMessage, check_text, endpoint, methods, room, text_argument, user_for};

  fn credential(scheme: &str, token: &str) -> Auth {
    Auth {
      scheme: scheme.into(),
      token: Token::Text(token.into()),
    }
  }

  #[test]
  fn maps_each_example_credential_to_one_user() {
    for (token, user) in [("demo-amber", "ana"), ("demo-blue", "ben"), ("demo-coral", "cy")] {
      assert_eq!(user_for(Some(&credential("bearer", token))), Ok(user));
    }
  }

  #[test]
  fn rejects_missing_or_unrecognized_credentials() {
    assert_eq!(user_for(None), Err(AuthFailure::Unauthenticated));
    for auth in [
      credential("other", "demo-blue"),
      credential("bearer", ""),
      credential("bearer", "ben"),
      credential("bearer", "unknown"),
      Auth {
        scheme: "bearer".into(),
        token: Token::Bytes("demo-blue".into()),
      },
    ] {
      assert_eq!(user_for(Some(&auth)), Err(AuthFailure::Unauthenticated));
    }
  }

  #[test]
  fn refuses_missing_or_non_text_arguments() {
    for argument in [None, Some(Value::Bool(false)), Some(Value::Bytes(vec![65]))] {
      let error = text_argument(argument).unwrap_err();
      assert_eq!(StatusCode::from(error.code()), StatusCode::InvalidArgument);
      assert_eq!(error.msg(), "expected a text argument");
    }
    assert_eq!(text_argument(Some(Value::Text("Hi".into()))).unwrap(), "Hi");
  }

  #[test]
  fn accepts_only_the_two_room_names() {
    for name in ["general", "random"] {
      assert_eq!(room(name).unwrap().as_str(), name);
    }
    for name in ["other", "General", "random ", ""] {
      let error = room(name).unwrap_err();
      assert_eq!(StatusCode::from(error.code()), StatusCode::InvalidArgument);
      assert_eq!(error.msg(), "unknown room");
    }
  }

  #[test]
  fn limits_messages_to_five_hundred_characters() {
    check_text("").unwrap();
    check_text(&"é".repeat(500)).unwrap();
    let error = check_text(&"é".repeat(501)).unwrap_err();
    assert_eq!(StatusCode::from(error.code()), StatusCode::InvalidArgument);
    assert_eq!(error.msg(), "message exceeds 500 characters");
  }

  #[test]
  fn refuses_controls_and_bidirectional_formatting_in_messages() {
    for range in [
      '\0'..='\u{1f}',
      '\u{7f}'..='\u{9f}',
      '\u{061c}'..='\u{061c}',
      '\u{200e}'..='\u{200f}',
      '\u{2028}'..='\u{202e}',
      '\u{2066}'..='\u{2069}',
    ] {
      for character in range {
        let error = check_text(&format!("before{character}after")).unwrap_err();
        assert_eq!(StatusCode::from(error.code()), StatusCode::InvalidArgument);
        assert_eq!(
          error.msg(),
          "message contains a control or bidirectional formatting character"
        );
      }
    }
    check_text("こんにちは 👋 مرحبا").unwrap();
  }

  #[test]
  fn includes_the_room_only_in_room_messages() {
    let message = ChatMessage {
      room: "general".into(),
      from: "ana".into(),
      text: "Hello".into(),
    };
    let direct = DirectMessage {
      from: "ben".into(),
      text: "Hi".into(),
    };
    let text = |s: &str| Value::Text(s.into());
    assert_eq!(
      Value::from(message),
      Value::Map(vec![
        (text("room"), text("general")),
        (text("from"), text("ana")),
        (text("text"), text("Hello")),
      ])
    );
    assert_eq!(
      Value::from(direct),
      Value::Map(vec![(text("from"), text("ben")), (text("text"), text("Hi"))])
    );
  }

  #[test]
  fn keeps_the_committed_manifest_current() {
    keep_current("chat", &methods().unwrap());
  }

  #[tokio::test]
  async fn serves_the_chat_contract() {
    super::support::assert_contract("chat", endpoint().unwrap(), &methods().unwrap()).await;
  }
}
