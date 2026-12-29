//! Send room messages to a group and whispers to every session of a user.

use std::path::Path;
use std::sync::{Arc, LazyLock};

use anyhow::Context;
use pavia_contract::Contract;
use pavia_examples::{EndpointParts, Session};
use pavia_proto::error::ErrorStatus;
use pavia_proto::frame::{Auth, Token};
use pavia_server::auth::{AuthFailure, Authenticator, Principal, RequestContext};
use pavia_server::codec::to_value;
use pavia_server::methods::{HandlerContext, HandlerError, MethodName, StatusError};
use pavia_server::service::{Services, client, service};
use pavia_server::sessions::{GroupName, Registry, Target, UserId};
use pavia_server::websocket::Transport;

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

#[derive(Debug, Contract)]
struct DirectMessage {
  from: String,
  text: String,
}

fn sender(context: &HandlerContext) -> Result<String, StatusError> {
  context
    .principal()
    .user()
    .map(str::to_owned)
    .ok_or_else(|| StatusError::new(ErrorStatus::UNAUTHENTICATED, "sign in to send a message"))
}

fn room(name: &str) -> Result<GroupName, StatusError> {
  if !ROOMS.contains(&name) {
    return Err(StatusError::new(ErrorStatus::INVALID_ARGUMENT, "unknown room"));
  }
  Ok(GroupName::parse(name).expect("each listed room is a valid group name"))
}

fn check_text(text: &str) -> Result<(), StatusError> {
  if text.chars().nth(MAX_TEXT_CHARS).is_some() {
    return Err(StatusError::new(
      ErrorStatus::INVALID_ARGUMENT,
      format!("message exceeds {MAX_TEXT_CHARS} characters"),
    ));
  }
  if text.chars().any(|ch| {
    ch.is_control() || matches!(ch, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
  }) {
    return Err(StatusError::new(
      ErrorStatus::INVALID_ARGUMENT,
      "message contains a control or bidirectional formatting character",
    ));
  }
  Ok(())
}

#[service(rename = "chat")]
trait Chat {
  async fn join(&self, #[pavia(context)] context: HandlerContext, room: String) -> Result<bool, HandlerError>;
  async fn leave(&self, #[pavia(context)] context: HandlerContext, room: String) -> Result<bool, HandlerError>;
  async fn say(&self, #[pavia(context)] context: HandlerContext, room: String, text: String) -> Result<(), HandlerError>;
  async fn whisper(&self, #[pavia(context)] context: HandlerContext, to: String, text: String) -> Result<(), HandlerError>;
}

#[client(rename = "chat")]
trait Notifications {
  #[pavia(notify)]
  fn message(message: ChatMessage);
  #[pavia(notify)]
  fn direct(message: DirectMessage);
}

struct Rooms;

impl Chat for Rooms {
  async fn join(&self, context: HandlerContext, name: String) -> Result<bool, HandlerError> {
    let group = room(&name)?;
    let joined = context
      .join_group(&group)
      .map_err(|_| StatusError::new(ErrorStatus::RESOURCE_EXHAUSTED, "too many rooms"))?;
    Ok(joined)
  }

  async fn leave(&self, context: HandlerContext, name: String) -> Result<bool, HandlerError> {
    Ok(context.leave_group(room(&name)?.as_str()))
  }

  async fn say(&self, context: HandlerContext, name: String, text: String) -> Result<(), HandlerError> {
    let group = room(&name)?;
    if !context.is_in_group(&group) {
      return Err(StatusError::new(ErrorStatus::PERMISSION_DENIED, "join the room before sending").into());
    }
    check_text(&text)?;
    let message = ChatMessage {
      room: name,
      from: sender(&context)?,
      text,
    };
    let method = MethodName::parse("chat/message").expect("a valid method name");
    context
      .notify_target(
        &Target::group(group),
        &method,
        vec![to_value(&message).map_err(HandlerError::unexpected)?],
      )
      .await
      .map_err(HandlerError::unexpected)?;
    Ok(())
  }

  async fn whisper(&self, context: HandlerContext, to: String, text: String) -> Result<(), HandlerError> {
    let user = UserId::parse(&to).map_err(|_| StatusError::new(ErrorStatus::INVALID_ARGUMENT, "invalid user ID"))?;
    check_text(&text)?;
    let message = DirectMessage {
      from: sender(&context)?,
      text,
    };
    let method = MethodName::parse("chat/direct").expect("a valid method name");
    context
      .notify_target(
        &Target::user(user),
        &method,
        vec![to_value(&message).map_err(HandlerError::unexpected)?],
      )
      .await
      .map_err(HandlerError::unexpected)?;
    Ok(())
  }
}

fn methods() -> anyhow::Result<Services> {
  let mut methods = Services::new();
  methods.add(ChatService::new(Rooms))?.add(NotificationsClient)?;
  Ok(methods)
}

fn endpoint() -> anyhow::Result<EndpointParts<impl Fn(Transport) -> Session + Clone>> {
  pavia_examples::endpoint("chat", Registry::new(), Arc::new(methods()?), ExampleAuthenticator)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let dir = std::env::args_os()
    .nth(1)
    .context("pass the folder containing the built chat page")?;
  pavia_examples::run(endpoint()?, Path::new(&dir)).await
}

#[cfg(test)]
#[path = "../../crates/pavia-server/tests/runner/mod.rs"]
mod runner;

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
  use serde_json::json;

  use super::runner::steps::{expect_error, expect_result, handshake, send_call};
  use super::runner::{self, Script, Verdict};
  use super::{ChatMessage, DirectMessage, check_text, endpoint, methods, room, to_value, user_for};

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

  #[tokio::test]
  async fn refuses_missing_or_non_text_arguments() {
    let mut steps = handshake("cbor", &["calls"], r#", 33: {13: "demo-amber", 35: "bearer"}"#);
    let refusal = r#"{6: 3, 7: "arguments do not match the method signature", 45: true}"#;
    let mut stream = 2;
    for arguments in ["[]", "[false]", "[h'41']"] {
      steps.push(send_call(stream, "chat/join", arguments, 0, "cbor"));
      steps.push(expect_error(stream, refusal));
      stream += 2;
      for room in super::ROOMS {
        steps.push(send_call(stream, "chat/leave", &format!(r#"["{room}"]"#), 0, "cbor"));
        steps.push(expect_result(stream, "false", "cbor"));
        stream += 2;
      }
    }
    steps.push(send_call(stream, "chat/join", r#"["general"]"#, 0, "cbor"));
    steps.push(expect_result(stream, "true", "cbor"));
    let script = Script::parse(&json!({
      "id": "chat-join", "spec": ["8.4"], "note": "", "binding": "ws", "codec": "cbor", "steps": steps,
    }))
    .unwrap();
    let address = super::support::listen("chat", endpoint().unwrap()).await;
    let verdict = tokio::task::spawn_blocking(move || runner::run_at(&script, address, "/rt", &["calls"]))
      .await
      .unwrap();
    assert_eq!(verdict, Ok(Verdict::Passed));
  }

  #[tokio::test]
  async fn refuses_say_before_join_and_whisper_to_an_invalid_user() {
    let mut steps = handshake("cbor", &["calls"], r#", 33: {13: "demo-amber", 35: "bearer"}"#);
    steps.push(send_call(2, "chat/say", r#"["general", "hi"]"#, 0, "cbor"));
    steps.push(expect_error(2, r#"{6: 7, 7: "join the room before sending"}"#));
    steps.push(send_call(4, "chat/whisper", r#"["", "hi"]"#, 0, "cbor"));
    steps.push(expect_error(4, r#"{6: 3, 7: "invalid user ID"}"#));
    let script = Script::parse(&json!({
      "id": "chat-refusals", "spec": ["8.4"], "note": "", "binding": "ws", "codec": "cbor", "steps": steps,
    }))
    .unwrap();
    let address = super::support::listen("chat", endpoint().unwrap()).await;
    let verdict = tokio::task::spawn_blocking(move || runner::run_at(&script, address, "/rt", &["calls"]))
      .await
      .unwrap();
    assert_eq!(verdict, Ok(Verdict::Passed));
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
      to_value(&message).unwrap(),
      Value::Map(vec![
        (text("room"), text("general")),
        (text("from"), text("ana")),
        (text("text"), text("Hello")),
      ])
    );
    assert_eq!(
      to_value(&direct).unwrap(),
      Value::Map(vec![(text("from"), text("ben")), (text("text"), text("Hi"))])
    );
  }

  #[test]
  fn keeps_the_committed_manifest_current() {
    let mut declarations = super::Services::new();
    declarations.add(super::ChatService::new(super::Rooms)).unwrap();
    declarations.add(super::NotificationsClient).unwrap();
    keep_current("chat", &declarations);
  }

  #[tokio::test]
  async fn serves_the_chat_contract() {
    super::support::assert_contract("chat", endpoint().unwrap(), &methods().unwrap()).await;
  }
}
