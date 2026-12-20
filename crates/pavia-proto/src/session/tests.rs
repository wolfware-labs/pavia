use bytes::{Bytes, BytesMut};

use std::time::{Duration, Instant};

use super::{
  Answer, AuthFailure, CallRefused, Command, Config, ConfigError, Ending, Input, ItemRefused, Output, Session, State, Taken,
  ValidConfig,
};
use crate::contract::{ContractPolicy, Fingerprint};
use crate::data::{Codec, DataLimits};
use crate::error::ErrorStatus;
use crate::frame::Reject;
use crate::frame::{
  AckMap, Auth, Call, CallError, CallResult, Cancel, Close, End, Frame, FrameType, Heartbeat, Hello, Item, Limits, Meta,
  MetaName, MetaValue, Notify, Resume, Sequencing, ServerLimits, Token, Welcome,
};
use crate::registry::{CloseCode, StatusCode};
use crate::session_id::SessionId;
use crate::stream::{Role, Side};
use crate::user_id::UserId;
use crate::wire::envelope::{self, MAX_FRAME_FLOOR};
use crate::wire::header::HeaderLimits;
use crate::wire::varint;

trait Feed {
  fn feed(&mut self, input: Input);
}

impl Feed for Session {
  fn feed(&mut self, input: Input) {
    self.handle_input(input, Instant::now());
  }
}

fn server() -> Session {
  Session::server(&ValidConfig::default(), Instant::now())
}

fn hello() -> Hello {
  Hello {
    versions: vec![1],
    codecs: vec!["cbor".into()],
    caps: None,
    limits: None,
    contract: None,
    auth: None,
    resume: None,
    client: None,
  }
}

const ANONYMOUS: [Output; 1] = [Output::Authenticate { auth: None }];

fn greeted() -> Session {
  let mut session = server();
  session.feed(Input::Message(message(&[(0, Frame::Hello(hello()))])));
  assert_eq!(drain(&mut session), ANONYMOUS);
  session
}

fn message(frames: &[(u64, Frame)]) -> Bytes {
  let mut out = BytesMut::new();
  for (stream, frame) in frames {
    varint::encode(*stream, &mut out).unwrap();
    frame.encode(&mut out).unwrap();
  }
  out.freeze()
}

fn close(code: u64, msg: Option<&str>) -> Frame {
  Frame::Close(Close {
    code,
    msg: msg.map(str::to_owned),
  })
}

fn drain(session: &mut Session) -> Vec<Output> {
  std::iter::from_fn(|| session.poll_output()).collect()
}

fn frames(message: &Bytes) -> Vec<(u64, Frame)> {
  envelope::decode_message(message.clone(), MAX_FRAME_FLOOR)
    .unwrap()
    .into_iter()
    .map(|ws_frame| {
      (
        ws_frame.stream_id,
        Frame::from_raw(&ws_frame.frame, &HeaderLimits::default()).unwrap(),
      )
    })
    .collect()
}

#[test]
fn validated_codecs_preserve_preference_order() {
  let config = Config {
    codecs: vec![Codec::Json, Codec::Cbor],
    ..Config::default()
  }
  .validate()
  .unwrap();
  assert_eq!(config.codecs(), &[Codec::Json, Codec::Cbor]);
}

#[test]
fn closes_with_every_code() {
  for code in CloseCode::ALL {
    let mut session = server();
    session.feed(Input::Command(Command::Close {
      code,
      msg: Some("bye".into()),
    }));
    let outputs = drain(&mut session);
    let [Output::Transmit(sent), close_transport, ended] = outputs.as_slice() else {
      panic!("{code:?}: {outputs:?}");
    };
    assert_eq!(frames(sent), [(0, close(u64::from(code), Some("bye")))], "{code:?}");
    assert_eq!(
      *close_transport,
      Output::CloseTransport {
        code,
        reason: "bye".into()
      }
    );
    assert_eq!(
      *ended,
      Output::Ended(Ending::Closed {
        code,
        msg: Some("bye".into()),
        by: Side::Server
      })
    );
  }
}

#[test]
fn mirrors_every_code_the_peer_closes_with() {
  for code in CloseCode::ALL {
    let mut session = greeted();
    session.feed(Input::Message(message(&[(0, close(u64::from(code), None))])));
    assert_eq!(drain(&mut session), mirrored_close(code));
  }
}

#[test]
fn peer_close_drops_a_pong_queued_by_the_same_message() {
  let (mut session, _) = welcomed(None);
  session.feed(Input::Message(message(&[(0, ping(&[1])), (0, close(0, None))])));
  assert_eq!(drain(&mut session), mirrored_close(CloseCode::Normal));
}

#[test]
fn peer_close_drops_a_call_refusal_queued_by_the_same_message() {
  let config = Config {
    max_calls: 1,
    ..Config::default()
  };
  let (mut session, _) = welcomed_with(config, None);
  called(&mut session, 2);
  session.feed(Input::Message(message(&[(4, call(7)), (0, close(0, None))])));
  assert_eq!(drain(&mut session), mirrored_close(CloseCode::Normal));
}

#[test]
fn peer_close_keeps_the_answer_received_in_the_same_message() {
  let mut session = welcomed_for_server_calls(None, None);
  let stream = confirm(&mut session).unwrap();
  drain(&mut session);
  session.feed(Input::Message(message(&[(stream, result(&[0xf5])), (0, close(0, None))])));
  let answer = Output::Answered {
    stream,
    answer: Answer::Result(CallResult {
      meta: None,
      data: Bytes::from_static(&[0xf5]),
    }),
  };
  let [close, ended] = mirrored_close(CloseCode::Normal);
  assert_eq!(drain(&mut session), [answer, close, ended]);
}

fn mirrored_close(code: CloseCode) -> [Output; 2] {
  [
    Output::CloseTransport {
      code,
      reason: String::new(),
    },
    Output::Ended(Ending::Closed {
      code,
      msg: None,
      by: Side::Client,
    }),
  ]
}

#[test]
fn records_an_unknown_received_code_as_internal() {
  for unknown in [14, 99, u64::from(u16::MAX) + 1] {
    let mut session = greeted();
    session.feed(Input::Message(message(&[(0, close(unknown, Some("later draft")))])));
    assert_eq!(
      drain(&mut session).last(),
      Some(&Output::Ended(Ending::Closed {
        code: CloseCode::Internal,
        msg: Some("later draft".into()),
        by: Side::Client
      })),
      "{unknown}"
    );
  }
}

#[test]
fn ends_on_transport_loss() {
  let mut session = server();
  session.feed(Input::TransportLost);
  assert_eq!(drain(&mut session), [Output::Ended(Ending::TransportLost)]);
  assert!(session.is_ended());
}

#[test]
fn forgets_every_open_call_when_the_session_ends() {
  for ending in [
    Input::TransportLost,
    Input::Message(message(&[(0, close(0, None))])),
    Input::Command(Command::Close {
      code: CloseCode::Normal,
      msg: None,
    }),
    Input::Timeout,
  ] {
    let mut session = welcomed_by(Hello {
      caps: Some(vec!["streams".into(), "server-calls".into()]),
      ..hello()
    });
    let now = Instant::now();
    for (stream, shape) in [(2, 1), (4, 2), (6, 3)] {
      called_shaped_at(&mut session, stream, shape, now);
    }
    session.handle_input(Input::Message(message(&[(4, item_frame()), (4, item_frame())])), now);
    assert_eq!(confirm(&mut session), Ok(1));
    assert_eq!(session.open_calls(), 4);

    session.handle_input(ending, now + DEFAULT_IDLE);
    assert!(session.is_ended());
    assert_eq!(session.open_calls(), 0);
    assert!(session.calls.dropped.is_empty());
    for stream in [1, 2, 4, 6] {
      assert!(!session.calls.ids.is_open(stream), "stream {stream} is still open");
    }
  }
}

#[test]
fn ends_once_when_close_and_transport_loss_arrive_together() {
  let mut session = greeted();
  session.feed(Input::Message(message(&[(0, close(0, None))])));
  session.feed(Input::TransportLost);
  let endings = drain(&mut session)
    .into_iter()
    .filter(|output| matches!(output, Output::Ended(_)))
    .count();
  assert_eq!(endings, 1);
}

#[test]
fn sends_nothing_after_close() {
  let mut session = server();
  session.feed(Input::Command(Command::Close {
    code: CloseCode::Normal,
    msg: None,
  }));
  drain(&mut session);
  session.feed(Input::Command(Command::Close {
    code: CloseCode::Internal,
    msg: None,
  }));
  session.feed(Input::Message(message(&[(0, close(0, None))])));
  session.feed(Input::TransportLost);
  assert_eq!(drain(&mut session), []);
}

#[test]
fn stops_at_close_inside_a_message() {
  let mut session = greeted();
  session.feed(Input::Message(message(&[
    (0, close(0, None)),
    (0, close(1, None)),
    (0, ping(b"")),
  ])));
  let outputs = drain(&mut session);
  assert_eq!(outputs.len(), 2);
  assert!(matches!(
    outputs[1],
    Output::Ended(Ending::Closed {
      code: CloseCode::Normal,
      ..
    })
  ));
}

#[test]
fn closes_with_protocol_error_on_a_malformed_message() {
  for bad in [&b""[..], b"\x00\x07", b"\x00\x7f\x00\x00", b"\x02\x07\x00\x03\x02\xa1\x06"] {
    let mut session = server();
    session.feed(Input::Message(Bytes::copy_from_slice(bad)));
    let outputs = drain(&mut session);
    let Some(Output::Transmit(sent)) = outputs.first() else {
      panic!("{bad:02x?}: {outputs:?}");
    };
    let [(0, Frame::Close(Close { code: 1, msg: None }))] = frames(sent).as_slice() else {
      panic!("{bad:02x?}: {outputs:?}");
    };
    assert!(matches!(
      outputs.last(),
      Some(Output::Ended(Ending::Closed {
        code: CloseCode::ProtocolError,
        by: Side::Server,
        ..
      }))
    ));
  }
}

#[test]
fn refuses_close_outside_the_control_stream() {
  let mut session = greeted();
  session.feed(Input::Message(message(&[(2, close(0, None))])));
  assert!(matches!(
    drain(&mut session).last(),
    Some(Output::Ended(Ending::Closed {
      code: CloseCode::ProtocolError,
      by: Side::Server,
      ..
    }))
  ));
}

#[test]
fn ignores_frames_pipelined_after_hello() {
  let mut session = greeted();
  session.feed(Input::Message(message(&[(0, ping(b""))])));
  assert_eq!(drain(&mut session), []);
  assert!(!session.is_ended());
}

#[test]
fn names_the_peer() {
  assert_eq!(Side::Client.peer(), Side::Server);
  assert_eq!(Side::Server.peer(), Side::Client);
  assert_eq!(Role::Caller.peer(), Role::Callee);
  assert_eq!(Role::Callee.peer(), Role::Caller);
}

#[test]
fn closes_with_protocol_error_on_a_text_message() {
  let mut session = server();
  session.feed(Input::TextMessage);
  let outputs = drain(&mut session);
  let [
    Output::Transmit(sent),
    Output::CloseTransport { code, .. },
    Output::Ended(ending),
  ] = outputs.as_slice()
  else {
    panic!("{outputs:?}");
  };
  let [(0, Frame::Close(Close { code: 1, msg: None }))] = frames(sent).as_slice() else {
    panic!("{outputs:?}");
  };
  assert_eq!(*code, CloseCode::ProtocolError);
  assert!(matches!(
    ending,
    Ending::Closed {
      code: CloseCode::ProtocolError,
      by: Side::Server,
      ..
    }
  ));
}

fn ended_with(session: &mut Session, code: CloseCode) -> bool {
  let outputs = drain(session);
  let sent_close = outputs.iter().any(|output| {
    matches!(output, Output::Transmit(sent) if matches!(frames(sent).as_slice(), [(0, Frame::Close(close))] if close.code == u64::from(code)))
  });
  sent_close
    && matches!(
      outputs.last(),
      Some(Output::Ended(Ending::Closed { code: ended, by: Side::Server, .. })) if *ended == code
    )
}

fn raw_hello(header: &[u8]) -> Bytes {
  let mut out = vec![0x00, 0x01, 0x00];
  let mut payload = Vec::new();
  varint::encode(header.len() as u64, &mut payload).unwrap();
  payload.extend_from_slice(header);
  varint::encode(payload.len() as u64, &mut out).unwrap();
  out.extend(payload);
  Bytes::from(out)
}

const CBOR: [u8; 5] = [0x64, b'c', b'b', b'o', b'r'];

const AUTH_REFRESH_WITHOUT_AUTH: [u8; 8] = [0x00, 0x08, 0x00, 0x04, 0x03, 0xa1, 0x01, 0x05];

fn hello_header(versions: &[u8], codecs: &[u8], limits: &[u8]) -> Vec<u8> {
  let mut entries = Vec::new();
  if !versions.is_empty() {
    entries.extend_from_slice(&[0x0e]);
    entries.extend_from_slice(versions);
  }
  if !codecs.is_empty() {
    entries.extend_from_slice(&[0x10]);
    entries.extend_from_slice(codecs);
  }
  if !limits.is_empty() {
    entries.extend_from_slice(&[0x15]);
    entries.extend_from_slice(limits);
  }
  let count = [versions, codecs, limits].iter().filter(|part| !part.is_empty()).count();
  let mut header = vec![0xa0 + count as u8];
  header.extend(entries);
  header
}

#[test]
fn times_out_with_no_bytes_from_accept() {
  let accepted = Instant::now();
  let config = Config {
    handshake_timeout: Duration::from_millis(200),
    ..Config::default()
  };
  let mut session = Session::server(&config.validate().unwrap(), accepted);
  let deadline = accepted + Duration::from_millis(200);
  assert_eq!(session.poll_timeout(), Some(deadline));
  session.handle_input(Input::Timeout, deadline - Duration::from_millis(1));
  assert_eq!(drain(&mut session), []);
  session.handle_input(Input::Timeout, deadline);
  assert!(ended_with(&mut session, CloseCode::HandshakeTimeout));
  assert_eq!(session.poll_timeout(), None);
}

#[test]
fn keeps_the_timer_running_after_hello() {
  let accepted = Instant::now();
  let mut session = Session::server(&ValidConfig::default(), accepted);
  session.handle_input(
    Input::Message(message(&[(0, Frame::Hello(hello()))])),
    accepted + Duration::from_millis(9_900),
  );
  assert_eq!(drain(&mut session), ANONYMOUS);
  assert_eq!(session.poll_timeout(), Some(accepted + Duration::from_secs(10)));
  session.handle_input(Input::Timeout, accepted + Duration::from_secs(10));
  assert!(ended_with(&mut session, CloseCode::HandshakeTimeout));
}

#[test]
fn times_out_a_hello_that_arrives_after_the_deadline() {
  let accepted = Instant::now();
  let mut session = Session::server(&ValidConfig::default(), accepted);
  session.handle_input(
    Input::Message(message(&[(0, Frame::Hello(hello()))])),
    accepted + Duration::from_millis(10_001),
  );
  assert!(ended_with(&mut session, CloseCode::HandshakeTimeout));
}

#[test]
fn reports_transport_loss_after_the_deadline_as_transport_loss() {
  let accepted = Instant::now();
  let mut session = Session::server(&ValidConfig::default(), accepted);
  session.handle_input(Input::TransportLost, accepted + Duration::from_secs(11));
  assert_eq!(drain(&mut session), [Output::Ended(Ending::TransportLost)]);
}

#[test]
fn refuses_a_first_frame_that_is_not_hello() {
  for first in [
    message(&[(0, ping(b""))]),
    message(&[(0, close(0, None))]),
    message(&[(2, Frame::Hello(hello()))]),
  ] {
    let mut session = server();
    session.feed(Input::Message(first.clone()));
    assert!(ended_with(&mut session, CloseCode::ProtocolError), "{first:02x?}");
  }
}

#[test]
fn refuses_a_second_hello() {
  let mut session = greeted();
  session.feed(Input::Message(message(&[(0, Frame::Hello(hello()))])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn checks_the_required_hello_fields_and_the_limit_floor() {
  let one = [0x81, 0x01];
  let cbor = [&[0x81][..], &CBOR].concat();
  let max_frame_32768 = [0xa1, 0x18, 0x31, 0x19, 0x80, 0x00];
  let window_65535 = [0xa1, 0x18, 0x28, 0x19, 0xff, 0xff];
  let invalid = [
    hello_header(&[], &cbor, &[]),
    hello_header(&one, &[], &[]),
    hello_header(&[0x80], &cbor, &[]),
    hello_header(&one, &[0x80], &[]),
    hello_header(&one, &cbor, &max_frame_32768),
    hello_header(&one, &cbor, &window_65535),
  ];
  for header in invalid {
    let mut session = server();
    session.feed(Input::Message(raw_hello(&header)));
    assert!(ended_with(&mut session, CloseCode::ProtocolError), "{header:02x?}");
  }
  let at_floor = [
    0xa2, 0x18, 0x28, 0x1a, 0x00, 0x01, 0x00, 0x00, 0x18, 0x31, 0x1a, 0x00, 0x01, 0x00, 0x00,
  ];
  let mut session = server();
  session.feed(Input::Message(raw_hello(&hello_header(&one, &cbor, &at_floor))));
  assert_eq!(drain(&mut session), ANONYMOUS);
  let limits = session.hello().and_then(|hello| hello.limits.clone());
  assert_eq!(
    limits,
    Some(Limits {
      max_frame: Some(65_536),
      window: Some(65_536),
      ..Limits::default()
    })
  );
}

fn hello_with_caps(caps: Option<&[&str]>) -> Session {
  let mut session = server();
  session.feed(Input::Message(message(&[(
    0,
    Frame::Hello(Hello {
      caps: caps.map(|names| names.iter().map(|&name| name.to_owned()).collect()),
      ..hello()
    }),
  )])));
  assert_eq!(drain(&mut session), ANONYMOUS);
  session
}

#[test]
fn grants_calls_and_only_implemented_requested_capabilities() {
  let requests: [Option<&[&str]>; 5] = [
    None,
    Some(&[]),
    Some(&["calls", "resume"]),
    Some(&["calls", "teleport"]),
    Some(&["channels", "presence"]),
  ];
  for caps in requests {
    let session = hello_with_caps(caps);
    let granted = &session.negotiated().unwrap().caps;
    assert_eq!(granted.names().collect::<Vec<_>>(), ["calls"], "{caps:?}");
  }
  let session = hello_with_caps(Some(&["streams", "channels"]));
  let granted = &session.negotiated().unwrap().caps;
  assert_eq!(granted.names().collect::<Vec<_>>(), ["calls", "streams"]);
}

#[test]
fn rejects_a_resume_while_resume_is_not_granted() {
  let resume = Resume {
    token: crate::frame::Token::Bytes(Bytes::from_static(b"\x00")),
    session: "s_x".into(),
    ack: [(0, 0)].into(),
    lost: None,
  };
  let mut session = server();
  session.feed(Input::Message(message(&[(
    0,
    Frame::Hello(Hello {
      versions: vec![9],
      caps: Some(vec!["resume".into()]),
      resume: Some(resume),
      ..hello()
    }),
  )])));
  let outputs = drain(&mut session);
  let [Output::Transmit(sent), close_transport, ended] = outputs.as_slice() else {
    panic!("{outputs:?}");
  };
  assert!(
    matches!(frames(sent).as_slice(), [(0, Frame::Reject(Reject { code: 11, .. }))]),
    "{sent:02x?}"
  );
  assert!(matches!(
    close_transport,
    Output::CloseTransport {
      code: CloseCode::ResumeFailed,
      ..
    }
  ));
  assert!(matches!(
    ended,
    Output::Ended(Ending::Rejected {
      code: CloseCode::ResumeFailed,
      ..
    })
  ));
}

#[test]
fn honors_a_close_command_or_text_message_after_the_deadline() {
  let accepted = Instant::now();
  let late = accepted + Duration::from_secs(11);
  let mut session = Session::server(&ValidConfig::default(), accepted);
  session.handle_input(
    Input::Command(Command::Close {
      code: CloseCode::GoingAway,
      msg: Some("draining".into()),
    }),
    late,
  );
  assert_eq!(
    drain(&mut session).last(),
    Some(&Output::Ended(Ending::Closed {
      code: CloseCode::GoingAway,
      msg: Some("draining".into()),
      by: Side::Server
    }))
  );
  let mut session = Session::server(&ValidConfig::default(), accepted);
  session.handle_input(Input::TextMessage, late);
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

fn negotiating(versions: Vec<u64>, codecs: &[&str]) -> Session {
  let config = Config {
    versions: vec![1, 2],
    codecs: vec![Codec::Cbor, Codec::Json],
    ..Config::default()
  };
  let mut session = Session::server(&config.validate().unwrap(), Instant::now());
  session.feed(Input::Message(message(&[(
    0,
    Frame::Hello(Hello {
      versions,
      codecs: codecs.iter().map(|&name| name.to_owned()).collect(),
      ..hello()
    }),
  )])));
  session
}

#[test]
fn negotiates_the_highest_version_and_the_client_codec_preference() {
  let mut session = negotiating(vec![1, 2, 3], &["msgpack", "json", "cbor"]);
  assert_eq!(drain(&mut session), ANONYMOUS);
  let negotiated = session.negotiated().unwrap();
  assert_eq!((negotiated.version, negotiated.codec), (2, Codec::Json));
}

#[test]
fn rejects_a_hello_with_no_common_version_or_codec() {
  for (versions, codecs) in [(vec![3], &["cbor"][..]), (vec![1], &["msgpack"][..])] {
    let mut session = negotiating(versions.clone(), codecs);
    let msg = "no common protocol version or codec";
    let outputs = drain(&mut session);
    let [Output::Transmit(sent), close_transport, ended] = outputs.as_slice() else {
      panic!("{versions:?} {codecs:?}: {outputs:?}");
    };
    assert_eq!(
      frames(sent),
      [(
        0,
        Frame::Reject(Reject {
          code: 2,
          msg: msg.into(),
          retry: None
        })
      )]
    );
    assert_eq!(
      *close_transport,
      Output::CloseTransport {
        code: CloseCode::UnsupportedVersion,
        reason: msg.into()
      }
    );
    assert_eq!(
      *ended,
      Output::Ended(Ending::Rejected {
        code: CloseCode::UnsupportedVersion,
        msg: msg.into()
      })
    );
    assert_eq!(session.negotiated(), None);
    assert_eq!(session.poll_timeout(), None);
    session.feed(Input::Message(message(&[(0, Frame::Hello(hello()))])));
    assert_eq!(drain(&mut session), []);
  }
}

#[test]
fn offers_only_cbor_by_default() {
  let mut session = server();
  session.feed(Input::Message(message(&[(
    0,
    Frame::Hello(Hello {
      codecs: vec!["json".into()],
      ..hello()
    }),
  )])));
  assert!(matches!(
    drain(&mut session).last(),
    Some(Output::Ended(Ending::Rejected {
      code: CloseCode::UnsupportedVersion,
      ..
    }))
  ));
  let mut session = greeted();
  let negotiated = session.negotiated().unwrap();
  assert_eq!((negotiated.version, negotiated.codec), (1, Codec::Cbor));
  assert_eq!(negotiated.caps.names().collect::<Vec<_>>(), ["calls"]);
  assert_eq!(drain(&mut session), []);
}

fn bearer(token: &str) -> Auth {
  Auth {
    scheme: "bearer".into(),
    token: Token::Text(token.into()),
  }
}

fn session_id() -> SessionId {
  SessionId::parse("s_test").unwrap()
}

fn authenticated(user: Option<&str>) -> Input {
  Input::Authenticated {
    session: session_id(),
    user: user.map(|text| UserId::parse(text).unwrap()),
  }
}

fn welcomed(user: Option<&str>) -> (Session, Welcome) {
  welcomed_with(Config::default(), user)
}

fn welcomed_under(config: Config, hello: Hello, user: Option<&str>) -> (Session, Vec<Output>) {
  let mut session = Session::server(&config.validate().unwrap(), Instant::now());
  session.feed(Input::Message(message(&[(0, Frame::Hello(hello))])));
  assert_eq!(drain(&mut session), ANONYMOUS);
  session.feed(authenticated(user));
  let outputs = drain(&mut session);
  (session, outputs)
}

fn welcomed_with(config: Config, user: Option<&str>) -> (Session, Welcome) {
  let (session, outputs) = welcomed_under(config, hello(), user);
  let [
    Output::Established {
      session: id,
      user: established_user,
    },
    Output::Transmit(sent),
  ] = outputs.as_slice()
  else {
    panic!("{outputs:?}");
  };
  assert_eq!(*id, session_id());
  let decoded = frames(sent);
  let [(0, Frame::Welcome(welcome))] = decoded.as_slice() else {
    panic!("{sent:02x?}");
  };
  assert_eq!(established_user.as_ref().map(UserId::as_str), welcome.user.as_deref());
  let welcome = welcome.clone();
  (session, welcome)
}

#[test]
fn hands_the_hello_credential_to_the_driver_and_drops_it() {
  let mut session = server();
  session.feed(Input::Message(message(&[(
    0,
    Frame::Hello(Hello {
      auth: Some(bearer("s3cret")),
      ..hello()
    }),
  )])));
  assert_eq!(
    drain(&mut session),
    [Output::Authenticate {
      auth: Some(bearer("s3cret"))
    }]
  );
  assert_eq!(session.hello().map(|hello| hello.auth.clone()), Some(None));
}

#[test]
fn rejects_with_the_code_the_authenticator_chose() {
  for (failure, code, msg) in [
    (AuthFailure::Unauthenticated, CloseCode::Unauthenticated, "unauthenticated"),
    (AuthFailure::Forbidden, CloseCode::Forbidden, "forbidden"),
  ] {
    let mut session = greeted();
    session.feed(Input::AuthFailed(failure));
    let outputs = drain(&mut session);
    let [Output::Transmit(sent), close_transport, ended] = outputs.as_slice() else {
      panic!("{failure:?}: {outputs:?}");
    };
    assert_eq!(
      frames(sent),
      [(
        0,
        Frame::Reject(Reject {
          code: u64::from(code),
          msg: msg.into(),
          retry: None
        })
      )]
    );
    assert_eq!(
      *close_transport,
      Output::CloseTransport {
        code,
        reason: msg.into()
      }
    );
    assert_eq!(*ended, Output::Ended(Ending::Rejected { code, msg: msg.into() }));
  }
}

#[test]
fn sends_welcome_with_every_required_field_after_authentication() {
  let (session, welcome) = welcomed(None);
  assert_eq!(
    welcome,
    Welcome {
      version: 1,
      codec: "cbor".into(),
      caps: vec!["calls".into()],
      session: "s_test".into(),
      token: None,
      limits: ServerLimits {
        max_calls: 100,
        max_frame: 1_048_576,
        max_subs: 256,
        max_dgram: 1_100,
        window: Some(262_144),
      },
      hb: 15_000,
      idle: 45_000,
      resume_window: None,
      contract: None,
      user: None,
      resumed: None,
      ack: None,
      lost: None,
      transports: None,
    }
  );
  assert!(!session.is_ended());
}

#[test]
fn echoes_the_user_id_only_when_the_principal_has_one() {
  let longest = "a".repeat(crate::user_id::MAX_USER_ID_BYTES);
  for user in ["ana", longest.as_str()] {
    assert_eq!(welcomed(Some(user)).1.user.as_deref(), Some(user));
  }
  assert_eq!(welcomed(None).1.user, None);
}

#[test]
fn keeps_notification_limits_local() {
  let config = Config {
    max_pending_notifications: 1,
    max_pending_notify_bytes: 700,
    ..Config::default()
  };
  let valid = config.clone().validate().unwrap();
  assert_eq!(valid.max_pending_notifications(), 1);
  assert_eq!(valid.max_pending_notify_bytes(), 700);
  assert_eq!(welcomed_with(config, None).1, welcomed_with(Config::default(), None).1);
}

#[test]
fn announces_the_configured_values() {
  let config = Config {
    heartbeat: Duration::from_secs(5),
    idle_timeout: Duration::from_millis(12_500),
    max_calls: 7,
    max_frame: 65_536,
    window: 65_536,
    ..Config::default()
  };
  let (_, welcome) = welcomed_with(config, None);
  assert_eq!((welcome.hb, welcome.idle), (5_000, 12_500));
  assert_eq!(
    (welcome.limits.max_calls, welcome.limits.max_frame, welcome.limits.window),
    (7, 65_536, Some(65_536))
  );
}

#[test]
fn ignores_an_answer_without_a_pending_authentication() {
  let mut session = server();
  session.feed(Input::AuthFailed(AuthFailure::Forbidden));
  session.feed(authenticated(None));
  assert_eq!(drain(&mut session), []);
  assert!(matches!(session.state, State::AwaitHello { .. }));
  let (mut session, _) = welcomed(Some("u-1"));
  session.feed(Input::AuthFailed(AuthFailure::Unauthenticated));
  session.feed(authenticated(Some("u-2")));
  assert_eq!(drain(&mut session), []);
  assert!(matches!(session.state, State::Established { .. }));
}

#[test]
fn times_out_an_authenticator_that_answers_after_the_deadline() {
  for answer in [authenticated(None), Input::AuthFailed(AuthFailure::Forbidden)] {
    let accepted = Instant::now();
    let mut session = Session::server(&ValidConfig::default(), accepted);
    session.handle_input(Input::Message(message(&[(0, Frame::Hello(hello()))])), accepted);
    assert_eq!(drain(&mut session), ANONYMOUS);
    session.handle_input(answer.clone(), accepted + Duration::from_secs(10));
    assert!(ended_with(&mut session, CloseCode::HandshakeTimeout), "{answer:?}");
  }
}

#[test]
fn stops_the_handshake_timer_at_welcome() {
  let (mut session, accepted) = welcomed_at(Duration::from_secs(9));
  called_shaped_at(&mut session, 2, 7, accepted + Duration::from_secs(9));
  let late = accepted + Duration::from_secs(11);
  session.handle_input(Input::Message(message(&[(2, item_frame())])), late);
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  assert!(!session.is_ended());
}

const DEFAULT_HB: Duration = Duration::from_secs(15);

const DEFAULT_IDLE: Duration = Duration::from_secs(45);

fn welcomed_at(after: Duration) -> (Session, Instant) {
  let accepted = Instant::now();
  let mut session = Session::server(&ValidConfig::default(), accepted);
  session.handle_input(Input::Message(message(&[(0, Frame::Hello(hello()))])), accepted);
  session.handle_input(authenticated(None), accepted + after);
  let outputs = drain(&mut session);
  let [Output::Authenticate { .. }, Output::Established { .. }, Output::Transmit(_)] = outputs.as_slice() else {
    panic!("{outputs:?}");
  };
  (session, accepted)
}

fn ping(data: &'static [u8]) -> Frame {
  Frame::Ping {
    data: Heartbeat::try_from(Bytes::from_static(data)).unwrap(),
  }
}

fn pong(data: &'static [u8]) -> Frame {
  Frame::Pong {
    data: Heartbeat::try_from(Bytes::from_static(data)).unwrap(),
  }
}

#[test]
fn sends_welcome_before_a_heartbeat_queued_behind_it() {
  let mut session = greeted();
  let welcome_sent = Instant::now();
  session.handle_input(authenticated(None), welcome_sent);
  assert_eq!(
    session.poll_output(),
    Some(Output::Established {
      session: session_id(),
      user: None
    })
  );
  session.handle_input(Input::Message(message(&[(0, ping(b"1"))])), welcome_sent);
  session.handle_input(Input::Timeout, welcome_sent + DEFAULT_HB + Duration::from_secs(1));
  let sent = sent_frames(&mut session);
  let types: Vec<_> = sent.iter().map(|(_, frame)| frame.frame_type()).collect();
  assert_eq!(
    types,
    [Some(FrameType::Welcome), Some(FrameType::Pong), Some(FrameType::Ping)]
  );
}

#[test]
fn keeps_welcome_ahead_of_a_close_sent_right_after_it() {
  let mut session = greeted();
  session.feed(authenticated(None));
  session.feed(Input::Message(message(&[(0, ping(b"1"))])));
  session.feed(Input::Command(Command::Close {
    code: CloseCode::Normal,
    msg: None,
  }));
  let types: Vec<_> = drain(&mut session)
    .iter()
    .filter_map(|output| match output {
      Output::Transmit(message) => frames(message).first().and_then(|(_, frame)| frame.frame_type()),
      _ => None,
    })
    .collect();
  assert_eq!(types, [FrameType::Welcome, FrameType::Pong, FrameType::Close]);
}

fn sent_frames(session: &mut Session) -> Vec<(u64, Frame)> {
  drain(session)
    .iter()
    .map(|output| match output {
      Output::Transmit(message) => frames(message),
      other => panic!("{other:?}"),
    })
    .collect::<Vec<_>>()
    .concat()
}

#[test]
fn pings_after_a_heartbeat_of_send_silence() {
  let (mut session, accepted) = welcomed_at(Duration::from_secs(1));
  let welcome_sent = accepted + Duration::from_secs(1);
  assert_eq!(session.poll_timeout(), Some(welcome_sent + DEFAULT_HB));
  session.handle_input(Input::Timeout, welcome_sent + DEFAULT_HB - Duration::from_millis(1));
  assert_eq!(drain(&mut session), []);
  session.handle_input(Input::Timeout, welcome_sent + DEFAULT_HB);
  assert_eq!(sent_frames(&mut session), [(0, ping(b""))]);
  assert_eq!(session.poll_timeout(), Some(welcome_sent + DEFAULT_HB + DEFAULT_HB));
  session.handle_input(
    Input::Timeout,
    welcome_sent + DEFAULT_HB + DEFAULT_HB + Duration::from_millis(5),
  );
  assert_eq!(sent_frames(&mut session), [(0, ping(b""))]);
  assert_eq!(session.poll_timeout(), Some(welcome_sent + DEFAULT_IDLE));
}

#[test]
fn closes_with_idle_timeout_after_idle_with_nothing_received() {
  let (mut session, accepted) = welcomed_at(Duration::ZERO);
  for after in [DEFAULT_HB, DEFAULT_HB + DEFAULT_HB] {
    session.handle_input(Input::Timeout, accepted + after);
    assert_eq!(sent_frames(&mut session), [(0, ping(b""))]);
  }
  assert_eq!(session.poll_timeout(), Some(accepted + DEFAULT_IDLE));
  session.handle_input(Input::Timeout, accepted + DEFAULT_IDLE - Duration::from_millis(1));
  assert!(!session.is_ended());
  session.handle_input(Input::Timeout, accepted + DEFAULT_IDLE);
  assert_eq!(
    drain(&mut session),
    [
      Output::Transmit(message(&[(0, close(5, None))])),
      Output::CloseTransport {
        code: CloseCode::IdleTimeout,
        reason: String::new(),
      },
      Output::Ended(Ending::Closed {
        code: CloseCode::IdleTimeout,
        msg: None,
        by: Side::Server,
      }),
    ]
  );
}

#[test]
fn moves_the_idle_deadline_on_a_message_on_any_stream() {
  for stream in [0, 2] {
    let (mut session, accepted) = welcomed_at(Duration::ZERO);
    called_shaped_at(&mut session, 2, 7, accepted);
    let heard = accepted + DEFAULT_IDLE - Duration::from_millis(1);
    let frame = if stream == 0 { pong(b"") } else { item_frame() };
    session.handle_input(Input::Message(message(&[(stream, frame)])), heard);
    session.handle_input(Input::Timeout, heard);
    let mut outputs = drain(&mut session);
    if stream == 2 {
      let readable = outputs.iter().position(|output| *output == Output::Readable { stream: 2 });
      outputs.remove(readable.expect("the item is readable"));
    }
    let [Output::Transmit(sent)] = outputs.as_slice() else {
      panic!("{outputs:?}");
    };
    assert_eq!(frames(sent), [(0, ping(b""))], "stream {stream}");
    assert_eq!(session.poll_timeout(), Some(heard + DEFAULT_HB), "stream {stream}");
    session.handle_input(Input::Timeout, heard + DEFAULT_IDLE - Duration::from_millis(1));
    assert_eq!(sent_frames(&mut session), [(0, ping(b""))], "stream {stream}");
    assert_eq!(session.poll_timeout(), Some(heard + DEFAULT_IDLE), "stream {stream}");
    session.handle_input(Input::Timeout, heard + DEFAULT_IDLE);
    assert!(ended_with(&mut session, CloseCode::IdleTimeout), "stream {stream}");
  }
}

#[test]
fn keeps_a_session_that_only_answers_pings() {
  let (mut session, accepted) = welcomed_at(Duration::ZERO);
  let mut at = accepted;
  for _ in 0..20 {
    at += DEFAULT_HB;
    session.handle_input(Input::Timeout, at);
    assert_eq!(sent_frames(&mut session), [(0, ping(b""))]);
    at += Duration::from_secs(1);
    session.handle_input(Input::Message(message(&[(0, pong(b""))])), at);
    assert_eq!(drain(&mut session), []);
  }
  assert!(!session.is_ended());
}

#[test]
fn reads_a_message_that_arrives_past_the_idle_deadline() {
  let (mut session, accepted) = welcomed_at(Duration::ZERO);
  let late = accepted + DEFAULT_IDLE + Duration::from_millis(5);
  session.handle_input(Input::Message(message(&[(0, ping(b"\x01"))])), late);
  assert_eq!(sent_frames(&mut session), [(0, pong(b"\x01"))]);
  session.handle_input(Input::Timeout, late + DEFAULT_IDLE - Duration::from_millis(1));
  assert_eq!(sent_frames(&mut session), [(0, ping(b""))]);
  session.handle_input(Input::Timeout, late + DEFAULT_IDLE);
  assert!(ended_with(&mut session, CloseCode::IdleTimeout));
}

#[test]
fn mirrors_a_close_that_arrives_past_the_idle_deadline() {
  let (mut session, accepted) = welcomed_at(Duration::ZERO);
  let late = accepted + DEFAULT_IDLE + Duration::from_millis(5);
  session.handle_input(Input::Message(message(&[(0, close(0, None))])), late);
  assert_eq!(drain(&mut session), mirrored_close(CloseCode::Normal));
}

#[test]
fn sends_the_due_ping_after_a_message_past_the_heartbeat() {
  let (mut session, accepted) = welcomed_at(Duration::ZERO);
  let mut at = accepted;
  for _ in 0..3 {
    at += DEFAULT_HB + Duration::from_millis(1);
    session.handle_input(Input::Message(message(&[(0, pong(b""))])), at);
    assert_eq!(sent_frames(&mut session), [(0, ping(b""))]);
    assert_eq!(session.poll_timeout(), Some(at + DEFAULT_HB));
  }
  at += DEFAULT_HB;
  session.handle_input(Input::Message(message(&[(0, ping(b"\x02"))])), at);
  assert_eq!(sent_frames(&mut session), [(0, pong(b"\x02"))]);
}

#[test]
fn answers_a_ping_with_the_same_data_and_restarts_the_timer() {
  let (mut session, accepted) = welcomed_at(Duration::ZERO);
  for (seconds, data) in [(3, &b""[..]), (6, b"\x01"), (9, b"\x01\x02\x03\x04\x05\x06\x07\x08")] {
    let at = accepted + Duration::from_secs(seconds);
    session.handle_input(Input::Message(message(&[(0, ping(data))])), at);
    assert_eq!(sent_frames(&mut session), [(0, pong(data))], "{data:02x?}");
    assert_eq!(session.poll_timeout(), Some(at + DEFAULT_HB));
  }
}

#[test]
fn keeps_the_ping_timer_when_only_receiving() {
  let (mut session, accepted) = welcomed_at(Duration::ZERO);
  called_shaped_at(&mut session, 2, 7, accepted);
  for seconds in [3, 6, 9] {
    session.handle_input(
      Input::Message(message(&[(0, pong(b"")), (2, item_frame())])),
      accepted + Duration::from_secs(seconds),
    );
    let readable = if seconds == 3 {
      vec![Output::Readable { stream: 2 }]
    } else {
      vec![]
    };
    assert_eq!(drain(&mut session), readable, "{seconds} s");
  }
  assert_eq!(session.poll_timeout(), Some(accepted + DEFAULT_HB));
}

#[test]
fn refuses_a_ping_with_nine_data_bytes_or_a_heartbeat_off_the_control_stream() {
  let nine = Bytes::from_static(b"\x00\x04\x00\x0a\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09");
  let off_control = message(&[(2, ping(b"\x01"))]);
  let stray_pong = message(&[(2, pong(b""))]);
  for bad in [nine, off_control, stray_pong] {
    let (mut session, _) = welcomed(None);
    session.feed(Input::Message(bad.clone()));
    assert!(ended_with(&mut session, CloseCode::ProtocolError), "{bad:02x?}");
  }
}

#[test]
fn closes_with_protocol_error_on_credit_on_the_control_stream() {
  let (mut session, _) = welcomed(None);
  session.feed(credit(0, 1024));
  assert_eq!(
    drain(&mut session),
    [
      Output::Transmit(message(&[(0, close(1, None))])),
      Output::CloseTransport {
        code: CloseCode::ProtocolError,
        reason: String::new(),
      },
      Output::Ended(Ending::Closed {
        code: CloseCode::ProtocolError,
        msg: None,
        by: Side::Server,
      }),
    ]
  );
}

#[test]
fn closes_once_on_credit_on_the_control_stream_before_a_credit_of_zero() {
  let (mut session, _) = welcomed(None);
  let credit = message(&[(0, Frame::Credit(crate::frame::Credit { credit: 1024 }))]);
  let credit_zero = Bytes::from_static(b"\x00\x16\x00\x05\x04\xa1\x18\x19\x00");
  session.feed(Input::Message(Bytes::from([&credit[..], &credit_zero[..]].concat())));
  assert_eq!(
    drain(&mut session),
    [
      Output::Transmit(message(&[(0, close(1, None))])),
      Output::CloseTransport {
        code: CloseCode::ProtocolError,
        reason: String::new(),
      },
      Output::Ended(Ending::Closed {
        code: CloseCode::ProtocolError,
        msg: None,
        by: Side::Server,
      }),
    ]
  );
}

#[test]
fn gates_frames_after_welcome_on_the_granted_capabilities() {
  let (mut session, _) = welcomed(None);
  session.feed(Input::Message(message(&[(0, Frame::Ack { ack: AckMap::new() })])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn refuses_hello_and_closes_on_close_after_welcome() {
  let (mut session, _) = welcomed(None);
  session.feed(Input::Message(message(&[(0, Frame::Hello(hello()))])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
  let (mut session, _) = welcomed(None);
  session.feed(Input::Message(message(&[(0, close(0, None))])));
  assert_eq!(
    drain(&mut session).last(),
    Some(&Output::Ended(Ending::Closed {
      code: CloseCode::Normal,
      msg: None,
      by: Side::Client
    }))
  );
}

#[test]
fn defaults_the_slow_consumer_grace_to_five_seconds() {
  assert_eq!(
    Config::default().validate().unwrap().slow_consumer_grace(),
    Duration::from_secs(5)
  );
}

#[test]
fn rejects_a_slow_consumer_grace_below_one_millisecond() {
  for grace in [Duration::ZERO, Duration::from_micros(500)] {
    let config = Config {
      slow_consumer_grace: grace,
      ..Config::default()
    };
    assert_eq!(config.validate(), Err(ConfigError::TooShort("slow_consumer_grace")));
  }
}

#[test]
fn caps_the_slow_consumer_grace_at_the_duration_limit() {
  let mut config = Config {
    slow_consumer_grace: Config::MAX_DURATION,
    ..Config::default()
  };
  assert_eq!(config.clone().validate().unwrap().slow_consumer_grace(), Config::MAX_DURATION);
  config.slow_consumer_grace += Duration::from_millis(1);
  assert_eq!(config.validate(), Err(ConfigError::TooLong("slow_consumer_grace")));
}

#[test]
fn public_defaults_bound_sessions() {
  let config = Config::default();
  assert_eq!(config.handshake_timeout, Duration::from_secs(10));
  assert_eq!(config.heartbeat, Duration::from_secs(15));
  assert_eq!(config.idle_timeout, Duration::from_secs(45));
  assert_eq!((config.max_calls, config.max_server_calls), (100, 100));
  assert_eq!(
    (config.max_frame, config.max_header, config.max_depth),
    (1 << 20, 16 << 10, 16)
  );
  assert_eq!((config.max_subs, config.max_dgram, config.window), (256, 1100, 256 << 10));
  let valid = config.validate().unwrap();
  assert_eq!(valid, ValidConfig::default());
  assert_eq!(valid.max_message(), 2 << 20);
}

#[test]
fn inbound_calls_have_a_finite_maximum_by_default() {
  let config = Config::default();
  assert_eq!(config.default_deadline, None);
  assert_eq!(config.max_deadline, Some(Duration::from_secs(60)));
}

#[test]
fn validates_both_inbound_deadline_settings() {
  for duration in [
    Duration::ZERO,
    Duration::from_micros(500),
    Duration::from_millis(1),
    Config::MAX_DURATION,
    Config::MAX_DURATION + Duration::from_millis(1),
    Duration::MAX,
  ] {
    let expected = |name| {
      if duration < Duration::from_millis(1) {
        Some(ConfigError::TooShort(name))
      } else if duration > Config::MAX_DURATION {
        Some(ConfigError::TooLong(name))
      } else {
        None
      }
    };
    let config = Config {
      default_deadline: Some(duration),
      ..Config::default()
    };
    assert_eq!(config.validate().err(), expected("default_deadline"), "{duration:?}");
    let config = Config {
      max_deadline: Some(duration),
      ..Config::default()
    };
    assert_eq!(config.validate().err(), expected("max_deadline"), "{duration:?}");
  }
}

#[test]
fn clamps_the_requested_or_default_deadline_before_adding_it_to_the_clock() {
  let one = Some(Duration::from_secs(1));
  let ten = Some(Duration::from_secs(10));
  let twenty = Some(Duration::from_secs(20));
  let zero = Some(Duration::ZERO);
  let short = Some(Duration::from_millis(100));
  let minute = Some(Duration::from_secs(60));
  let ceiling = Some(Config::MAX_DURATION);
  let requests = [
    None,
    Some(0),
    Some(100),
    Some(60_000),
    Some(4_611_686_018_427_387_903),
    Some(u64::MAX),
  ];
  for (default_deadline, max_deadline, expected) in [
    (None, None, [None, zero, short, minute, ceiling, ceiling]),
    (None, ten, [ten, zero, short, ten, ten, ten]),
    (one, ten, [one, zero, short, ten, ten, ten]),
    (twenty, ten, [ten, zero, short, ten, ten, ten]),
    (one, None, [one, zero, short, minute, ceiling, ceiling]),
  ] {
    let config = Config {
      default_deadline,
      max_deadline,
      ..Config::default()
    }
    .validate()
    .unwrap();
    for (requested, deadline) in requests.into_iter().zip(expected) {
      assert_eq!(
        config.call_deadline(requested),
        deadline,
        "{requested:?} {default_deadline:?} {max_deadline:?}"
      );
    }
  }
}

type Change = fn(&mut Config);

#[test]
fn validates_the_config() {
  let cases: [(Change, Option<ConfigError>); 21] = [
    (|_| {}, None),
    (
      |config| {
        (config.heartbeat, config.idle_timeout) = (Config::MAX_DURATION - Duration::from_millis(1), Config::MAX_DURATION);
      },
      None,
    ),
    (
      |config| config.handshake_timeout = Config::MAX_DURATION + Duration::from_millis(1),
      Some(ConfigError::TooLong("handshake_timeout")),
    ),
    (
      |config| config.handshake_timeout = Config::MAX_DURATION + Duration::from_micros(500),
      None,
    ),
    (
      |config| config.idle_timeout = Duration::MAX,
      Some(ConfigError::TooLong("idle_timeout")),
    ),
    (
      |config| config.idle_timeout = config.heartbeat,
      Some(ConfigError::IdleNotAboveHeartbeat),
    ),
    (
      |config| (config.heartbeat, config.idle_timeout) = (Duration::from_micros(1_500), Duration::from_micros(1_900)),
      Some(ConfigError::IdleNotAboveHeartbeat),
    ),
    (|config| config.max_frame = Limits::FLOOR, None),
    (|config| config.window = Limits::FLOOR, None),
    (|config| (config.window, config.max_frame) = (Limits::FLOOR, 1 << 20), None),
    (
      |config| config.max_frame = Limits::FLOOR - 1,
      Some(ConfigError::BelowFloor("max_frame")),
    ),
    (
      |config| config.window = Limits::FLOOR - 1,
      Some(ConfigError::BelowFloor("window")),
    ),
    (
      |config| config.heartbeat = Duration::ZERO,
      Some(ConfigError::TooShort("heartbeat")),
    ),
    (
      |config| config.idle_timeout = Duration::from_micros(999),
      Some(ConfigError::TooShort("idle_timeout")),
    ),
    (
      |config| config.handshake_timeout = Duration::ZERO,
      Some(ConfigError::TooShort("handshake_timeout")),
    ),
    (|config| config.max_calls = 0, Some(ConfigError::Zero("max_calls"))),
    (
      |config| config.max_pending_notifications = 0,
      Some(ConfigError::Zero("max_pending_notifications")),
    ),
    (
      |config| config.max_pending_notify_bytes = 0,
      Some(ConfigError::Zero("max_pending_notify_bytes")),
    ),
    (
      |config| config.max_server_calls = 0,
      Some(ConfigError::Zero("max_server_calls")),
    ),
    (|config| config.versions.clear(), Some(ConfigError::Empty("versions"))),
    (|config| config.codecs.clear(), Some(ConfigError::Empty("codecs"))),
  ];
  for (index, (change, expected)) in cases.into_iter().enumerate() {
    let mut config = Config::default();
    change(&mut config);
    assert_eq!(config.validate().err(), expected, "case {index}");
  }
  let mut config = Config::default();
  (config.max_subs, config.max_dgram) = (0, 0);
  assert_eq!(config.validate().err(), Some(ConfigError::Zero("max_subs")));
}

#[test]
fn caps_the_depth_limit_at_its_ceiling() {
  assert_eq!(Config::DEPTH_CEILING, 127);
  let mut config = Config {
    max_depth: Config::DEPTH_CEILING,
    ..Config::default()
  };
  assert_eq!(config.clone().validate().err(), None);
  config.max_depth = Config::DEPTH_CEILING + 1;
  let refused = ConfigError::AboveCeiling {
    setting: "max_depth",
    ceiling: Config::DEPTH_CEILING,
  };
  assert_eq!(config.validate().err(), Some(refused));
  assert_eq!(refused.to_string(), "max_depth must be at most 127");
}

#[test]
fn caps_window_and_max_frame_at_their_ceilings() {
  let at = Config {
    window: Limits::MAX_WINDOW,
    max_frame: Limits::MAX_FRAME,
    ..Config::default()
  };
  assert_eq!(at.validate().err(), None);
  let window = Config {
    window: Limits::MAX_WINDOW + 1,
    ..Config::default()
  };
  assert_eq!(
    window.validate().err(),
    Some(ConfigError::AboveCeiling {
      setting: "window",
      ceiling: 2_147_483_647,
    })
  );
  let max_frame = Config {
    max_frame: Limits::MAX_FRAME + 1,
    ..Config::default()
  };
  let refused = ConfigError::AboveCeiling {
    setting: "max_frame",
    ceiling: 2_147_483_648,
  };
  assert_eq!(max_frame.validate().err(), Some(refused));
  assert_eq!(refused.to_string(), "max_frame must be at most 2147483648");
}

#[test]
fn floors_the_header_and_depth_limits_at_the_protocol_defaults() {
  let defaults = Config::default();
  assert_eq!((defaults.max_header, defaults.max_depth), (16 * 1024, 16));
  assert_eq!(HeaderLimits::default().max_depth, DataLimits::default().max_depth);
  let cases: [(Change, Option<ConfigError>); 4] = [
    (
      |config| config.max_header = 16 * 1024 - 1,
      Some(ConfigError::BelowDefault {
        setting: "max_header",
        floor: 16 * 1024,
      }),
    ),
    (
      |config| config.max_depth = 15,
      Some(ConfigError::BelowDefault {
        setting: "max_depth",
        floor: 16,
      }),
    ),
    (|config| (config.max_header, config.max_depth) = (32 * 1024, 20), None),
    (|_| {}, None),
  ];
  for (index, (change, expected)) in cases.into_iter().enumerate() {
    let mut config = Config::default();
    change(&mut config);
    assert_eq!(config.validate().err(), expected, "case {index}");
  }
  let mut raised = Config::default();
  (raised.max_header, raised.max_depth) = (32 * 1024, 20);
  let valid = raised.validate().unwrap();
  assert_eq!(
    valid.header_limits(),
    HeaderLimits {
      max_size: 32 * 1024,
      max_depth: 20,
    }
  );
  assert_eq!(
    valid.data_limits(),
    DataLimits {
      max_depth: 20,
      ..DataLimits::default()
    }
  );
}

#[test]
fn defaults_the_decoded_size_to_eight_frames() {
  let default = Config::default();
  assert_eq!(default.max_decoded, None);
  let valid = default.validate().unwrap();
  assert_eq!(valid.data_limits().max_decoded, 8 << 20);
  assert_eq!(valid.data_limits(), DataLimits::default());
  let raised = Config {
    max_frame: 2 << 20,
    ..Config::default()
  };
  assert_eq!(raised.validate().unwrap().data_limits().max_decoded, 16 << 20);
  let set = Config {
    max_decoded: Some(3 << 20),
    max_frame: 2 << 20,
    ..Config::default()
  };
  assert_eq!(set.validate().unwrap().data_limits().max_decoded, 3 << 20);
}

#[test]
fn refuses_a_decoded_size_below_one_frame_of_text() {
  for max_frame in [Limits::FLOOR, 1 << 20, 3 << 19] {
    let floor = 32 + usize::try_from(max_frame).unwrap() - 1;
    let at = Config {
      max_frame,
      max_decoded: Some(floor),
      ..Config::default()
    };
    assert_eq!(at.validate().unwrap().data_limits().max_decoded, floor, "{max_frame}");
    let below = Config {
      max_frame,
      max_decoded: Some(floor - 1),
      ..Config::default()
    };
    let refused = ConfigError::BelowFrame {
      setting: "max_decoded",
      floor,
    };
    assert_eq!(below.validate().err(), Some(refused), "{max_frame}");
  }
  let refused = ConfigError::BelowFrame {
    setting: "max_decoded",
    floor: 64 * 1024,
  };
  assert_eq!(
    refused.to_string(),
    "max_decoded must be at least 65536 bytes, what decoding one frame of text takes"
  );
}

fn padded_hello(header_size: usize) -> Bytes {
  let one = [0x81, 0x01];
  let cbor = [&[0x81][..], &CBOR].concat();
  let mut header = hello_header(&one, &cbor, &[]);
  header[0] += 1;
  let padding = header_size - header.len() - 6;
  header.extend([0x19, 0x13, 0x88, 0x59]);
  header.extend(u16::try_from(padding).unwrap().to_be_bytes());
  header.resize(header_size, 0);
  raw_hello(&header)
}

#[test]
fn reads_headers_up_to_the_configured_max_header() {
  let hello = padded_hello(20 * 1024);
  let config = Config {
    max_header: 32 * 1024,
    ..Config::default()
  };
  let mut raised = Session::server(&config.validate().unwrap(), Instant::now());
  raised.feed(Input::Message(hello.clone()));
  assert_eq!(drain(&mut raised), ANONYMOUS);
  let mut session = server();
  session.feed(Input::Message(hello));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn keeps_reading_a_message_after_a_frame_that_only_fails_its_request() {
  let (mut session, _) = welcomed(None);
  let mut bytes = BytesMut::from(&AUTH_REFRESH_WITHOUT_AUTH[..]);
  bytes.extend_from_slice(&message(&[(0, close(0, None))]));
  session.feed(Input::Message(bytes.freeze()));
  assert_eq!(drain(&mut session), mirrored_close(CloseCode::Normal));
}

#[test]
fn refuses_a_hello_behind_a_malformed_first_frame() {
  let mut session = server();
  let mut bytes = BytesMut::from(&AUTH_REFRESH_WITHOUT_AUTH[..]);
  bytes.extend_from_slice(&message(&[(0, Frame::Hello(hello()))]));
  session.feed(Input::Message(bytes.freeze()));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn sends_the_default_welcome_vector() {
  let doc = pavia_vectors::load(&pavia_vectors::vectors_dir().join("frames/handshake.json"));
  let case = doc["cases"]
    .as_array()
    .unwrap()
    .iter()
    .find(|case| case["id"] == "welcome-defaults-ws")
    .unwrap();
  let expected = pavia_vectors::hex(case["hex"].as_str().unwrap());
  let mut session = greeted();
  session.feed(authenticated(None));
  assert_eq!(
    drain(&mut session),
    [
      Output::Established {
        session: session_id(),
        user: None
      },
      Output::Transmit(Bytes::from(expected))
    ]
  );
}

fn item(len: usize) -> Bytes {
  message(&[(2, yielded(&vec![0; len]))])
}

#[test]
fn takes_frames_up_to_the_configured_max_frame_before_and_after_welcome() {
  let mut session = greeted();
  session.feed(Input::Message(item(70_000)));
  assert_eq!(drain(&mut session), []);
  session.feed(Input::Message(item(1 << 20)));
  assert!(ended_with(&mut session, CloseCode::FrameTooLarge));
  let (mut session, _) = welcomed(None);
  called(&mut session, 2);
  session.feed(answer(2, &[0xf6]));
  drain(&mut session);
  session.feed(Input::Message(item(70_000)));
  assert_eq!(drain(&mut session), []);
  assert!(!session.is_ended());
  session.feed(Input::Message(item(1 << 20)));
  assert!(ended_with(&mut session, CloseCode::FrameTooLarge));
}

#[test]
fn puts_pong_ahead_of_frames_already_queued() {
  let (mut session, _) = welcomed(None);
  let queued = Frame::Cancel(Cancel { msg: None });
  session.transmit(&queued);
  session.transmit(&queued);
  session.feed(Input::Message(message(&[(0, ping(b"\x01")), (0, ping(b"\x02"))])));
  assert_eq!(
    sent_frames(&mut session),
    [
      (0, pong(b"\x01")),
      (0, pong(b"\x02")),
      (0, queued.clone()),
      (0, queued.clone())
    ]
  );
  session.transmit(&queued);
  session.feed(Input::Message(message(&[(0, ping(b"\x03"))])));
  assert_eq!(sent_frames(&mut session), [(0, pong(b"\x03")), (0, queued)]);
}

#[test]
fn sends_close_ahead_of_queued_frames_and_drops_them() {
  let queued = Frame::Cancel(Cancel { msg: None });
  let (mut session, _) = welcomed(None);
  session.transmit(&queued);
  session.feed(Input::Command(Command::Close {
    code: CloseCode::GoingAway,
    msg: None,
  }));
  let outputs = drain(&mut session);
  let [Output::Transmit(sent), Output::CloseTransport { .. }, Output::Ended(_)] = outputs.as_slice() else {
    panic!("{outputs:?}");
  };
  assert_eq!(frames(sent), [(0, close(7, None))]);
  let (mut session, _) = welcomed(None);
  session.transmit(&queued);
  session.feed(Input::Message(message(&[(0, ping(b"\x01")), (0, Frame::Hello(hello()))])));
  let outputs = drain(&mut session);
  let [
    Output::Transmit(first),
    Output::Transmit(second),
    Output::CloseTransport { .. },
    Output::Ended(_),
  ] = outputs.as_slice()
  else {
    panic!("{outputs:?}");
  };
  assert_eq!(frames(first), [(0, pong(b"\x01"))]);
  assert_eq!(frames(second), [(0, close(1, None))]);
}

fn floor_config() -> ValidConfig {
  Config {
    max_frame: MAX_FRAME_FLOOR,
    ..Config::default()
  }
  .validate()
  .unwrap()
}

fn prefix(stream: u64, frame_type: u8, length: u64) -> Vec<u8> {
  let mut out = Vec::new();
  varint::encode(stream, &mut out).unwrap();
  out.extend([frame_type, 0x00]);
  varint::encode(length, &mut out).unwrap();
  out
}

fn notify(stream: u64, payload_length: u64) -> Vec<u8> {
  let mut out = prefix(stream, 0x20, payload_length);
  let mut payload = vec![0x04, 0xa1, 0x02, 0x61, b'm'];
  payload.resize(usize::try_from(payload_length).unwrap(), 0);
  out.extend(payload);
  out
}

#[test]
fn accepts_a_max_frame_payload_pipelined_behind_hello_at_the_floor() {
  let mut session = Session::server(&floor_config(), Instant::now());
  let mut bytes = message(&[(0, Frame::Hello(hello()))]).to_vec();
  bytes.extend(notify(2, MAX_FRAME_FLOOR));
  session.feed(Input::Message(Bytes::from(bytes)));
  assert_eq!(drain(&mut session), ANONYMOUS);
}

#[test]
fn closes_with_frame_too_large_on_a_length_above_max_frame_from_the_prefix_alone() {
  let mut session = Session::server(&floor_config(), Instant::now());
  session.feed(Input::Message(Bytes::from(prefix(0, 0x04, MAX_FRAME_FLOOR + 1))));
  assert!(ended_with(&mut session, CloseCode::FrameTooLarge));
}

#[test]
fn closes_with_protocol_error_on_a_message_above_twice_max_frame() {
  let mut session = Session::server(&floor_config(), Instant::now());
  let length = usize::try_from(2 * MAX_FRAME_FLOOR + 1).unwrap();
  session.feed(Input::Message(Bytes::from(vec![0; length])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn closes_with_protocol_error_when_the_transport_refuses_a_message() {
  let mut session = server();
  session.feed(Input::MessageTooLarge);
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn allows_messages_of_twice_max_frame() {
  assert_eq!(floor_config().max_message(), 131_072);
  assert_eq!(ValidConfig::default().max_message(), 2 << 20);
}

fn call(shape: u64) -> Frame {
  call_within(shape, None)
}

fn call_within(shape: u64, deadline: Option<u64>) -> Frame {
  Frame::Call(Call {
    method: "chat/send".to_owned(),
    shape,
    deadline,
    meta: None,
    data: Bytes::from_static(&[0x80]),
  })
}

fn timed_call(deadline: Option<u64>) -> Input {
  Input::Message(message(&[(2, call_within(0, deadline))]))
}

#[test]
fn polls_the_unary_deadline_from_receipt() {
  let (mut session, accepted) = welcomed_at(Duration::ZERO);
  let at = accepted + Duration::from_secs(2);
  session.handle_input(timed_call(Some(100)), at);
  assert_eq!(session.poll_timeout(), Some(at + Duration::from_millis(100)));
}

#[test]
fn a_huge_deadline_without_a_configured_maximum_stops_at_the_duration_ceiling() {
  let config = Config {
    max_deadline: None,
    heartbeat: Config::MAX_DURATION - Duration::from_millis(1),
    idle_timeout: Config::MAX_DURATION,
    ..Config::default()
  };
  let (mut session, _) = welcomed_with(config, None);
  let at = Instant::now();
  session.handle_input(timed_call(Some(4_611_686_018_427_387_903)), at);
  assert!(matches!(drain(&mut session).as_slice(), [Output::Call { .. }]));
  session.handle_input(Input::Message(message(&[(0, ping(b""))])), at + Duration::from_secs(1));
  assert_eq!(sent_frames(&mut session), [(0, pong(b""))]);
  assert_eq!(session.poll_timeout(), Some(at + Config::MAX_DURATION));
}

#[test]
fn no_timer_without_deadlines_or_for_streams_or_outbound_calls() {
  let config = Config {
    max_deadline: None,
    ..Config::default()
  };
  let (mut session, _) = welcomed_with(config, None);
  called(&mut session, 2);
  let later = session.now + Duration::from_secs(61);
  session.handle_input(Input::Message(message(&[(0, ping(b""))])), later);
  assert_eq!(sent_frames(&mut session), [(0, pong(b""))]);

  let mut session = welcomed_for_streams(None);
  let ping_at = session.poll_timeout();
  session.feed(Input::Message(message(&[(2, call_within(1, Some(100)))])));
  assert!(matches!(drain(&mut session).as_slice(), [Output::Call { .. }]));
  assert_eq!(session.poll_timeout(), ping_at);

  let mut session = welcomed_for_server_calls(None, None);
  assert_eq!(
    session.call(
      "ui/confirm".into(),
      Bytes::from_static(&[0x80]),
      Some(Duration::from_millis(100))
    ),
    Ok(1)
  );
  assert_eq!(session.poll_timeout(), Some(session.now + DEFAULT_HB));
}

#[test]
fn an_expired_call_holds_its_slot_until_the_driver_answers() {
  let config = Config {
    max_calls: 1,
    ..Config::default()
  };
  let (mut session, _) = welcomed_with(config, None);
  let at = session.now;
  session.handle_input(timed_call(Some(100)), at);
  assert!(matches!(drain(&mut session).as_slice(), [Output::Call { stream: 2, .. }]));
  session.handle_input(Input::Timeout, at + Duration::from_millis(99));
  assert!(drain(&mut session).is_empty());
  let due = at + Duration::from_millis(100);
  session.handle_input(Input::Timeout, due);
  assert_eq!(drain(&mut session), [Output::DeadlineExceeded { stream: 2 }]);
  session.handle_input(Input::Timeout, due);
  assert!(drain(&mut session).is_empty());
  assert_eq!(session.open_calls(), 1);
  session.handle_input(Input::Message(message(&[(4, call_within(0, Some(1)))])), due);
  let sent = sent_frames(&mut session);
  let [(4, Frame::Error(error))] = sent.as_slice() else {
    panic!("{sent:?}")
  };
  assert_eq!((error.code, error.nx), (u64::from(StatusCode::ResourceExhausted), Some(true)));
  assert_eq!(session.poll_timeout(), Some(due + DEFAULT_HB));
  session.handle_input(
    Input::Command(Command::Error {
      stream: 2,
      code: StatusCode::DeadlineExceeded,
      msg: "deadline exceeded".into(),
      meta: None,
      detail: Bytes::new(),
    }),
    due,
  );
  assert_eq!(
    sent_frames(&mut session),
    [(
      2,
      Frame::Error(CallError {
        code: 4,
        msg: "deadline exceeded".into(),
        nx: None,
        meta: None,
        data: Bytes::new(),
      })
    )]
  );
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn applies_the_default_and_maximum_to_the_callee_timer() {
  let ten = Duration::from_secs(10);
  let one = Duration::from_secs(1);
  for (requested, default_deadline, expected) in [
    (None, None, ten),
    (None, Some(one), one),
    (Some(60_000), Some(one), ten),
    (Some(4_611_686_018_427_387_903), None, ten),
    (Some(u64::MAX), None, ten),
  ] {
    let config = Config {
      default_deadline,
      max_deadline: Some(ten),
      ..Config::default()
    };
    let (mut session, _) = welcomed_with(config, None);
    let at = session.now;
    session.handle_input(timed_call(requested), at);
    assert!(matches!(drain(&mut session).as_slice(), [Output::Call { .. }]));
    assert_eq!(session.poll_timeout(), Some(at + expected));
    session.handle_input(Input::Timeout, at + expected);
    assert_eq!(drain(&mut session), [Output::DeadlineExceeded { stream: 2 }]);
  }
}

#[test]
fn a_zero_deadline_expires_immediately_after_dispatch() {
  for max_deadline in [None, Some(Duration::from_secs(10))] {
    let (mut session, _) = welcomed_with(
      Config {
        max_deadline,
        ..Config::default()
      },
      None,
    );
    let ping_at = session.poll_timeout();
    session.feed(timed_call(Some(0)));
    assert!(matches!(
      drain(&mut session).as_slice(),
      [Output::Call { stream: 2, .. }, Output::DeadlineExceeded { stream: 2 }]
    ));
    assert_eq!(session.poll_timeout(), ping_at);
  }
}

#[test]
fn a_late_message_expires_all_due_calls_in_deadline_order() {
  let (mut session, at) = welcomed_at(Duration::ZERO);
  let calls = [(2, 200), (4, 100), (6, 100), (8, 300)].map(|(stream, ms)| (stream, call_within(0, Some(ms))));
  session.handle_input(Input::Message(message(&calls)), at);
  assert_eq!(drain(&mut session).len(), 4);
  assert_eq!(session.poll_timeout(), Some(at + Duration::from_millis(100)));
  session.handle_input(Input::Message(message(&[(0, pong(b""))])), at + Duration::from_millis(201));
  assert_eq!(
    drain(&mut session),
    [4, 6, 2].map(|stream| Output::DeadlineExceeded { stream })
  );
  assert_eq!(session.poll_timeout(), Some(at + Duration::from_millis(300)));
  session.handle_input(Input::TransportLost, at + Duration::from_millis(300));
  assert_eq!(drain(&mut session), [Output::Ended(Ending::TransportLost)]);
  assert_eq!(session.poll_timeout(), None);
  assert!(session.calls.deadlines.is_empty());
}

#[test]
fn an_answer_removes_the_timer_before_expiring_other_calls() {
  for elapsed in [99, 100, 101] {
    let (mut session, at) = welcomed_at(Duration::ZERO);
    session.handle_input(timed_call(Some(100)), at);
    assert!(matches!(drain(&mut session).as_slice(), [Output::Call { .. }]));
    let answered = at + Duration::from_millis(elapsed);
    session.handle_input(answer(2, &[0xf5]), answered);
    assert_eq!(sent_frames(&mut session), [(2, result(&[0xf5]))]);
    assert_eq!(session.poll_timeout(), Some(answered + DEFAULT_HB));
    session.handle_input(Input::Timeout, at + Duration::from_millis(100.max(elapsed)));
    assert!(drain(&mut session).is_empty());
  }
}

fn called(session: &mut Session, stream: u64) -> Call {
  called_at(session, stream, Instant::now())
}

fn called_at(session: &mut Session, stream: u64, at: Instant) -> Call {
  called_shaped_at(session, stream, 0, at)
}

fn called_shaped_at(session: &mut Session, stream: u64, shape: u64, at: Instant) -> Call {
  session.handle_input(Input::Message(message(&[(stream, call(shape))])), at);
  let (call, _) = next_call(session, stream);
  assert_eq!(session.poll_output(), None);
  call
}

fn cancel(msg: Option<&str>) -> Input {
  Input::Message(message(&[(
    2,
    Frame::Cancel(Cancel {
      msg: msg.map(str::to_owned),
    }),
  )]))
}

fn cancelled() -> Frame {
  Frame::Error(CallError {
    code: u64::from(StatusCode::Cancelled),
    msg: "cancelled".into(),
    nx: None,
    meta: None,
    data: Bytes::new(),
  })
}

fn answer_cancelled() -> Input {
  Input::Command(Command::Error {
    stream: 2,
    code: StatusCode::Cancelled,
    msg: "cancelled".into(),
    meta: None,
    detail: Bytes::new(),
  })
}

#[test]
fn tells_the_driver_to_stop_a_cancelled_call_and_holds_its_slot_until_the_answer() {
  for msg in [None, Some("user left")] {
    let config = Config {
      max_calls: 1,
      ..Config::default()
    };
    let (mut session, _) = welcomed_with(config, None);
    called(&mut session, 2);
    session.feed(cancel(msg));
    assert_eq!(drain(&mut session), [Output::Cancelled { stream: 2 }], "{msg:?}");
    assert_eq!(session.open_calls(), 1);
    session.feed(answer_cancelled());
    assert_eq!(sent_frames(&mut session), [(2, cancelled())]);
    assert_eq!(session.open_calls(), 0);
    called(&mut session, 4);
  }
}

#[test]
fn ignores_a_second_cancel_and_a_cancel_after_the_answer() {
  let (mut session, _) = welcomed(None);
  called(&mut session, 2);
  session.feed(cancel(None));
  assert_eq!(drain(&mut session), [Output::Cancelled { stream: 2 }]);
  session.feed(cancel(Some("again")));
  assert_eq!(drain(&mut session), []);
  session.feed(answer_cancelled());
  assert_eq!(sent_frames(&mut session), [(2, cancelled())]);
  session.feed(answer(2, &[0xf6]));
  session.feed(cancel(None));
  assert_eq!(drain(&mut session), []);
  assert!(!session.is_ended());
}

#[test]
fn tells_the_driver_to_stop_a_streaming_call_cancelled_before_its_request_ends() {
  let (mut session, _) = welcomed(None);
  called_shaped_at(&mut session, 2, 7, Instant::now());
  session.feed(Input::Message(message(&[(2, item_frame())])));
  session.feed(cancel(None));
  assert_eq!(
    drain(&mut session),
    [Output::Readable { stream: 2 }, Output::Cancelled { stream: 2 }]
  );
  session.feed(answer_cancelled());
  assert_eq!(sent_frames(&mut session), [(2, cancelled())]);
  assert!(!session.is_ended());
  assert_eq!(session.open_calls(), 0);
}

fn answer(stream: u64, data: &'static [u8]) -> Input {
  Input::Command(Command::Result {
    stream,
    data: Bytes::from_static(data),
  })
}

fn result(data: &'static [u8]) -> Frame {
  Frame::Result(CallResult {
    meta: None,
    data: Bytes::from_static(data),
  })
}

#[test]
fn hands_a_call_to_the_driver_and_sends_its_result() {
  let (mut session, _) = welcomed(None);
  let received = called(&mut session, 2);
  assert_eq!(received.method, "chat/send");
  assert_eq!(received.data, Bytes::from_static(&[0x80]));
  assert_eq!(session.open_calls(), 1);
  session.feed(answer(2, &[0xf6]));
  assert_eq!(sent_frames(&mut session), [(2, result(&[0xf6]))]);
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn sends_an_error_with_nx_only_when_the_handler_never_ran() {
  let (mut session, _) = welcomed(None);
  for (stream, sent) in [(2, Some(true)), (4, None)] {
    session.feed(Input::Message(message(&[(stream, call(0))])));
    let (_, admission) = next_call(&mut session, stream);
    let code = StatusCode::InvalidArgument;
    let msg = "expected 2 arguments, got 1".into();
    if sent.is_some() {
      session.refuse(admission, ErrorStatus::try_from(code).unwrap(), msg, Instant::now());
    } else {
      admission.dispatch();
      session.feed(Input::Command(Command::Error {
        stream,
        code,
        msg,
        meta: None,
        detail: Bytes::new(),
      }));
    }
    assert_eq!(
      sent_frames(&mut session),
      [(
        stream,
        Frame::Error(CallError {
          code: 3,
          msg: "expected 2 arguments, got 1".into(),
          nx: sent,
          meta: None,
          data: Bytes::new(),
        })
      )]
    );
    assert_eq!(session.open_calls(), 0);
  }
}

#[test]
fn answers_a_call_once_and_frees_its_stream() {
  let (mut session, _) = welcomed(None);
  called(&mut session, 2);
  session.feed(answer(2, &[0xf6]));
  drain(&mut session);
  session.feed(answer(2, &[0xf6]));
  assert_eq!(drain(&mut session), []);
  session.feed(Input::Message(message(&[(2, Frame::Cancel(Cancel { msg: None }))])));
  assert_eq!(drain(&mut session), []);
  assert!(!session.is_ended());
  called(&mut session, 4);
}

#[test]
fn ignores_an_answer_for_a_stream_without_a_call() {
  let (mut session, _) = welcomed(None);
  session.feed(answer(2, &[0xf6]));
  session.feed(answer(3, &[0xf6]));
  assert_eq!(drain(&mut session), []);
}

#[test]
fn hands_a_call_with_an_unknown_shape_to_the_driver_and_accepts_its_error() {
  let (mut session, _) = welcomed(None);
  session.feed(Input::Message(message(&[(2, call(7))])));
  let (call, admission) = next_call(&mut session, 2);
  assert_eq!(call.shape, 7);
  refuse_shape(&mut session, admission);
  assert!(matches!(sent_frames(&mut session).as_slice(), [(2, Frame::Error(error))] if error.code == 3));
  assert_eq!(session.open_calls(), 0);
}

fn next_call(session: &mut Session, stream: u64) -> (Call, super::Admission) {
  let Some(Output::Call {
    stream: called,
    call,
    admission,
  }) = session.poll_output()
  else {
    panic!("expected a call on stream {stream}");
  };
  assert_eq!(called, stream);
  (call, admission)
}

fn admitted_call(session: &mut Session) -> super::Admission {
  session.feed(Input::Message(message(&[(2, call(0))])));
  next_call(session, 2).1
}

#[test]
fn refuses_an_admitted_call_with_nx() {
  let (mut session, _) = welcomed(None);
  let admission = admitted_call(&mut session);
  assert_eq!(session.open_calls(), 1);
  let status = ErrorStatus::try_from(StatusCode::Unimplemented).unwrap();
  session.refuse(admission, status, "unknown method".into(), Instant::now());
  let expected = Frame::Error(CallError {
    code: u64::from(StatusCode::Unimplemented),
    msg: "unknown method".into(),
    nx: Some(true),
    meta: None,
    data: Bytes::new(),
  });
  assert_eq!(sent_frames(&mut session), [(2, expected)]);
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn keeps_nx_when_a_refusal_exceeds_the_header_or_frame_limit() {
  for length in [HeaderLimits::default().max_size, usize::try_from(MAX_FRAME_FLOOR).unwrap()] {
    let mut session = welcomed_by_a_client_with(MAX_FRAME_FLOOR);
    let admission = admitted_call(&mut session);
    let status = ErrorStatus::try_from(StatusCode::Internal).unwrap();
    session.refuse(admission, status, "m".repeat(length), Instant::now());
    let sent = sent_frames(&mut session);
    let [(2, Frame::Error(error))] = sent.as_slice() else {
      panic!("{sent:?}");
    };
    assert_eq!((error.code, error.nx), (u64::from(StatusCode::ResourceExhausted), Some(true)));
    assert_eq!(session.open_calls(), 0);
    assert!(!session.is_ended());
  }
}

#[test]
fn ignores_a_refusal_after_the_answer() {
  let (mut session, _) = welcomed(None);
  let admission = admitted_call(&mut session);
  session.feed(answer(2, &[0xf6]));
  assert_eq!(sent_frames(&mut session), [(2, result(&[0xf6]))]);
  let status = ErrorStatus::try_from(StatusCode::Unimplemented).unwrap();
  session.refuse(admission, status, "too late".into(), Instant::now());
  assert!(drain(&mut session).is_empty());
}

#[test]
fn refuses_a_call_beyond_max_calls_before_the_driver_sees_it() {
  let config = Config {
    max_calls: 1,
    ..Config::default()
  };
  let (mut session, _) = welcomed_with(config, None);
  called(&mut session, 2);
  session.feed(Input::Message(message(&[(4, call(7))])));
  let sent = sent_frames(&mut session);
  let [(4, Frame::Error(error))] = sent.as_slice() else {
    panic!("{sent:?}");
  };
  assert_eq!((error.code, error.nx), (u64::from(StatusCode::ResourceExhausted), Some(true)));
  assert_eq!(session.open_calls(), 1);
  session.feed(answer(2, &[0xf6]));
  drain(&mut session);
  called(&mut session, 6);
}

#[test]
fn closes_on_a_call_that_reuses_or_skips_back_to_an_old_stream() {
  let (mut session, _) = welcomed(None);
  called(&mut session, 4);
  session.feed(Input::Message(message(&[(2, call(0))])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn closes_on_a_call_on_a_server_stream_id() {
  let (mut session, _) = welcomed(None);
  session.feed(Input::Message(message(&[(3, call(0))])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn ignores_a_call_before_welcome() {
  let mut session = greeted();
  session.feed(Input::Message(message(&[(2, call(0))])));
  assert_eq!(drain(&mut session), []);
  session.feed(answer(2, &[0xf6]));
  assert_eq!(drain(&mut session), []);
}

#[test]
fn drops_an_extension_frame_on_any_stream() {
  let (mut session, _) = welcomed(None);
  for stream in [2, 9] {
    session.feed(Input::Message(Bytes::from(vec![stream, 0x80, 0x00, 0x01, 0x00])));
    assert_eq!(drain(&mut session), [], "stream {stream}");
  }
  assert!(!session.is_ended());
  called(&mut session, 2);
}

#[test]
fn ignores_a_call_frame_on_the_control_stream() {
  let (mut session, _) = welcomed(None);
  session.feed(Input::Message(message(&[(0, Frame::Cancel(Cancel { msg: None }))])));
  assert_eq!(drain(&mut session), []);
  assert!(!session.is_ended());
}

fn item_frame() -> Frame {
  yielded(&[0xf6])
}

#[test]
fn closes_on_an_item_from_the_caller_of_a_unary_call() {
  let (mut session, _) = welcomed(None);
  called(&mut session, 2);
  session.feed(Input::Message(message(&[(2, item_frame())])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

fn welcomed_by(hello: Hello) -> Session {
  welcomed_under(Config::default(), hello, None).0
}

fn welcomed_by_a_client_with(max_frame: u64) -> Session {
  welcomed_by(Hello {
    limits: Some(Limits {
      max_frame: Some(max_frame),
      ..Limits::default()
    }),
    ..hello()
  })
}

#[test]
fn refuses_an_answer_above_the_client_max_frame_and_keeps_the_session() {
  let mut session = welcomed_by_a_client_with(MAX_FRAME_FLOOR);
  let fitting = usize::try_from(MAX_FRAME_FLOOR).unwrap() - 1;
  for (stream, length, code) in [(2, fitting, 0x13), (4, fitting + 1, 0x14)] {
    called(&mut session, stream);
    session.feed(Input::Command(Command::Result {
      stream,
      data: Bytes::from(vec![0; length]),
    }));
    let sent = sent_frames(&mut session);
    let [(sent_stream, frame)] = sent.as_slice() else {
      panic!("{} frames", sent.len());
    };
    assert_eq!(
      (*sent_stream, frame.frame_type().map(u8::from)),
      (stream, Some(code)),
      "{length}"
    );
    if let Frame::Error(error) = frame {
      assert_eq!((error.code, error.nx), (8, None));
    }
  }
  assert_eq!(session.open_calls(), 0);
  assert!(!session.is_ended());
}

#[test]
fn bounds_answers_by_one_mebibyte_when_the_client_advertises_no_max_frame() {
  let (mut session, _) = welcomed(None);
  called(&mut session, 2);
  session.feed(Input::Command(Command::Result {
    stream: 2,
    data: Bytes::from(vec![0; 1 << 20]),
  }));
  let sent = sent_frames(&mut session);
  assert!(matches!(sent.as_slice(), [(2, Frame::Error(error))] if error.code == 8));
}

fn error_command(stream: u64, code: StatusCode) -> Input {
  Input::Command(Command::Error {
    stream,
    code,
    msg: "refused".into(),
    meta: None,
    detail: Bytes::new(),
  })
}

fn refuse_shape(session: &mut Session, admission: super::Admission) {
  let status = ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap();
  session.refuse(admission, status, "shape does not match the method".into(), Instant::now());
}

#[test]
fn never_sends_an_error_with_the_ok_code() {
  let (mut session, _) = welcomed(None);
  called(&mut session, 2);
  session.feed(error_command(2, StatusCode::Ok));
  let sent = sent_frames(&mut session);
  assert!(matches!(sent.as_slice(), [(2, Frame::Error(error))] if error.code == u64::from(StatusCode::Internal)));
}

#[test]
fn refuses_a_call_beyond_max_calls_without_reading_its_header() {
  let config = Config {
    max_calls: 1,
    ..Config::default()
  };
  let (mut session, _) = welcomed_with(config, None);
  called(&mut session, 2);
  let malformed_call = Bytes::from_static(&[0x04, 0x10, 0x00, 0x02, 0x01, 0xff]);
  session.feed(Input::Message(malformed_call));
  let sent = sent_frames(&mut session);
  let [(4, Frame::Error(error))] = sent.as_slice() else {
    panic!("{sent:?}");
  };
  assert_eq!((error.code, error.nx), (u64::from(StatusCode::ResourceExhausted), Some(true)));
  assert!(!session.is_ended());
  assert_eq!(session.open_calls(), 1);
  session.feed(Input::Message(Bytes::from_static(&[0x03, 0x10, 0x00, 0x02, 0x01, 0xff])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn hides_unexpected_errors_by_default_and_needs_a_generic_message() {
  let config = ValidConfig::default();
  assert!(!config.disclose_internal_errors());
  assert_eq!(config.internal_error_message(), "internal error");
  let silent = Config {
    internal_error_message: String::new(),
    ..Config::default()
  };
  assert_eq!(silent.validate(), Err(ConfigError::Empty("internal_error_message")));
  let development = Config {
    disclose_internal_errors: true,
    ..Config::default()
  };
  assert!(development.validate().unwrap().disclose_internal_errors());
  let longest = Config {
    internal_error_message: "m".repeat(Config::MAX_INTERNAL_ERROR_MESSAGE),
    ..Config::default()
  };
  assert!(longest.validate().is_ok());
  let too_long = Config {
    internal_error_message: "m".repeat(Config::MAX_INTERNAL_ERROR_MESSAGE + 1),
    ..Config::default()
  };
  let error = too_long.validate().unwrap_err();
  assert_eq!(error, ConfigError::TooLarge("internal_error_message"));
  assert_eq!(error.to_string(), "internal_error_message must be at most 1024 bytes");
}

#[test]
fn sends_a_deliberate_error_with_its_meta_and_detail() {
  let (mut session, _) = welcomed(None);
  called(&mut session, 2);
  let reason: Meta = [(MetaName::try_from("x-reason").unwrap(), MetaValue::Text("quota".into()))]
    .into_iter()
    .collect();
  session.feed(Input::Command(Command::Error {
    stream: 2,
    code: StatusCode::NotFound,
    msg: "no such user".into(),
    meta: Some(reason.clone()),
    detail: Bytes::from_static(&[0xf6]),
  }));
  assert_eq!(
    sent_frames(&mut session),
    [(
      2,
      Frame::Error(CallError {
        code: 5,
        msg: "no such user".into(),
        nx: None,
        meta: Some(reason),
        data: Bytes::from_static(&[0xf6]),
      })
    )]
  );
}

fn error_with_msg(length: usize) -> Command {
  Command::Error {
    stream: 2,
    code: StatusCode::NotFound,
    msg: "m".repeat(length),
    meta: None,
    detail: Bytes::new(),
  }
}

#[test]
fn sends_an_error_whose_header_is_exactly_the_header_limit() {
  let (mut session, _) = welcomed(None);
  called(&mut session, 2);
  session.feed(Input::Command(error_with_msg(16377)));
  let sent = sent_frames(&mut session);
  let [(2, frame @ Frame::Error(error))] = sent.as_slice() else {
    panic!("{sent:?}");
  };
  assert_eq!((frame.header_length(), error.code), (16384, 5));
}

#[test]
fn answers_resource_exhausted_for_an_error_header_above_the_limit() {
  let (mut session, _) = welcomed(None);
  called(&mut session, 2);
  session.feed(Input::Command(error_with_msg(16378)));
  let sent = sent_frames(&mut session);
  let [(2, Frame::Error(error))] = sent.as_slice() else {
    panic!("{sent:?}");
  };
  assert_eq!((error.code, error.nx), (u64::from(StatusCode::ResourceExhausted), None));
  assert!(!session.is_ended());
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn frees_a_streaming_call_at_its_error_and_ignores_the_frames_behind_it() {
  let config = Config {
    max_calls: 1,
    ..Config::default()
  };
  let (mut session, _) = welcomed_with(config, None);
  session.feed(Input::Message(message(&[(2, call(7)), (2, item_frame())])));
  let (_, admission) = next_call(&mut session, 2);
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  assert_eq!(session.open_calls(), 1);
  refuse_shape(&mut session, admission);
  let sent = sent_frames(&mut session);
  let [(2, Frame::Error(error))] = sent.as_slice() else {
    panic!("{sent:?}");
  };
  assert_eq!((error.code, error.nx), (u64::from(StatusCode::InvalidArgument), Some(true)));
  assert_eq!(session.open_calls(), 0);
  session.feed(Input::Message(message(&[(2, item_frame()), (2, end())])));
  assert!(drain(&mut session).is_empty());
  assert!(!session.is_ended());
  called(&mut session, 4);
}

#[test]
fn never_counts_a_streaming_call_refused_beyond_max_calls() {
  let config = Config {
    max_calls: 1,
    ..Config::default()
  };
  let (mut session, _) = welcomed_with(config, None);
  called(&mut session, 2);
  session.feed(Input::Message(message(&[(4, call(7)), (4, item_frame())])));
  let sent = sent_frames(&mut session);
  let [(4, Frame::Error(error))] = sent.as_slice() else {
    panic!("{sent:?}");
  };
  assert_eq!((error.code, error.nx), (u64::from(StatusCode::ResourceExhausted), Some(true)));
  assert_eq!(session.open_calls(), 1);
  session.feed(Input::Message(message(&[(4, item_frame()), (4, end())])));
  assert!(drain(&mut session).is_empty());
  assert!(!session.is_ended());
  assert_eq!(session.open_calls(), 1);
}

#[test]
fn frees_every_slot_once_its_call_is_answered_with_result_or_error() {
  let config = Config {
    max_calls: 4,
    ..Config::default()
  };
  let (mut session, _) = welcomed_with(config, None);
  for stream in [2, 4, 6, 8] {
    called(&mut session, stream);
  }
  assert_eq!(session.open_calls(), 4);
  session.feed(answer(2, &[0xf6]));
  session.feed(error_command(4, StatusCode::NotFound));
  session.feed(answer(6, &[0xf6]));
  session.feed(error_command(8, StatusCode::Internal));
  assert_eq!(sent_frames(&mut session).len(), 4);
  assert_eq!(session.open_calls(), 0);
  for stream in [10, 12, 14, 16] {
    called(&mut session, stream);
  }
  assert_eq!(session.open_calls(), 4);
}

fn notification(method: &str) -> Notify {
  Notify {
    method: method.to_owned(),
    meta: None,
    sequencing: Sequencing::default(),
    data: Bytes::from_static(&[0x81, 0x67, b'g', b'e', b'n', b'e', b'r', b'a', b'l']),
  }
}

#[test]
fn hands_each_notification_on_the_control_stream_to_the_driver_in_order() {
  let (mut session, _) = welcomed(None);
  session.feed(Input::Message(message(&[
    (0, Frame::Notify(notification("chat/typing"))),
    (0, Frame::Notify(notification("nope/nope"))),
  ])));
  assert_eq!(
    drain(&mut session),
    [
      Output::Notify {
        notify: notification("chat/typing")
      },
      Output::Notify {
        notify: notification("nope/nope")
      },
    ]
  );
  assert!(!session.is_ended());
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn drops_a_notification_that_arrives_before_welcome() {
  let mut session = greeted();
  session.feed(Input::Message(message(&[(0, Frame::Notify(notification("chat/typing")))])));
  assert_eq!(drain(&mut session), []);
  assert!(!session.is_ended());
}

fn notify_command(method: impl Into<String>, data: impl Into<Bytes>) -> Input {
  Input::Command(Command::Notify {
    method: method.into(),
    data: data.into(),
  })
}

#[test]
fn sends_each_notify_command_on_the_control_stream_in_order() {
  let (mut session, _) = welcomed(None);
  session.feed(notify_command("ui/progress", vec![0x81, 0x18, 50]));
  session.feed(notify_command("ui/progress", vec![0x81, 0x18, 100]));
  let sent = sent_frames(&mut session);
  let notified: Vec<_> = sent
    .iter()
    .map(|(stream, frame)| match frame {
      Frame::Notify(notify) => (*stream, notify.method.as_str(), notify.meta.clone(), notify.data.to_vec()),
      other => panic!("{other:?}"),
    })
    .collect();
  assert_eq!(
    notified,
    [
      (0, "ui/progress", None, vec![0x81, 0x18, 50]),
      (0, "ui/progress", None, vec![0x81, 0x18, 100]),
    ]
  );
  assert!(!session.is_ended());
}

#[test]
fn ignores_a_notify_command_before_welcome_and_after_the_end() {
  let mut session = greeted();
  session.feed(notify_command("ui/progress", vec![0x80]));
  assert_eq!(drain(&mut session), []);
  let (mut session, _) = welcomed(None);
  session.feed(Input::TransportLost);
  drain(&mut session);
  session.feed(notify_command("ui/progress", vec![0x80]));
  assert_eq!(drain(&mut session), []);
}

#[test]
fn drops_a_notify_command_above_the_client_max_frame_or_the_header_limit() {
  let mut session = welcomed_by_a_client_with(MAX_FRAME_FLOOR);
  let room = usize::try_from(MAX_FRAME_FLOOR).unwrap() - 15;
  for length in [room, room + 1] {
    session.feed(notify_command("ui/progress", vec![0; length]));
  }
  let outputs = drain(&mut session);
  let [Output::Transmit(sent), too_large] = outputs.as_slice() else {
    panic!("{outputs:?}");
  };
  assert!(matches!(frames(sent).as_slice(), [(0, Frame::Notify(notify))] if notify.data.len() == room));
  let limit = MAX_FRAME_FLOOR;
  assert_eq!(
    *too_large,
    Output::NotifyTooLarge {
      method: "ui/progress".to_owned(),
      length: limit + 1,
      limit,
    }
  );
  for method in ["a".repeat(16_379), "a".repeat(16_380)] {
    session.feed(notify_command(method, vec![0x80]));
  }
  let outputs = drain(&mut session);
  let [Output::Transmit(_), Output::NotifyTooLarge { length, limit, .. }] = outputs.as_slice() else {
    panic!("{outputs:?}");
  };
  assert_eq!((*length, *limit), (16_385, 16_384));
  assert!(!session.is_ended());
}

fn welcomed_for_server_calls(max_calls: Option<u64>, max_frame: Option<u64>) -> Session {
  welcomed_by(Hello {
    caps: Some(vec!["server-calls".into()]),
    limits: Some(Limits {
      max_calls,
      max_frame,
      ..Limits::default()
    }),
    ..hello()
  })
}

fn confirm(session: &mut Session) -> Result<u64, CallRefused> {
  session.call("ui/confirm".to_owned(), Bytes::from_static(&[0x80]), None)
}

fn client_result(stream: u64) -> Input {
  Input::Message(message(&[(stream, result(&[0xf5]))]))
}

fn client_error(code: StatusCode) -> CallError {
  CallError {
    code: u64::from(code),
    msg: "no handler".to_owned(),
    nx: Some(true),
    meta: None,
    data: Bytes::new(),
  }
}

#[test]
fn opens_server_calls_on_odd_streams_in_order_with_their_deadline() {
  let mut session = welcomed_for_server_calls(None, None);
  assert_eq!(confirm(&mut session), Ok(1));
  assert_eq!(
    session.call(
      "ui/pick".to_owned(),
      Bytes::from_static(&[0x81, 0x01]),
      Some(Duration::from_micros(200_999))
    ),
    Ok(3)
  );
  let sent = sent_frames(&mut session);
  let calls: Vec<_> = sent
    .iter()
    .map(|(stream, frame)| match frame {
      Frame::Call(call) => (*stream, call.method.as_str(), call.shape, call.deadline, call.data.to_vec()),
      other => panic!("{other:?}"),
    })
    .collect();
  assert_eq!(
    calls,
    [
      (1, "ui/confirm", 0, None, vec![0x80]),
      (3, "ui/pick", 0, Some(200), vec![0x81, 0x01]),
    ]
  );
  assert_eq!(session.open_calls(), 2);
}

#[test]
fn hands_the_client_answers_to_the_driver_and_completes_the_calls() {
  let mut session = welcomed_for_server_calls(None, None);
  confirm(&mut session).unwrap();
  confirm(&mut session).unwrap();
  drain(&mut session);
  session.feed(Input::Message(message(&[(
    1,
    Frame::Credit(crate::frame::Credit { credit: 64 }),
  )])));
  assert_eq!(drain(&mut session), []);
  session.feed(client_result(1));
  let unimplemented = client_error(StatusCode::Unimplemented);
  session.feed(Input::Message(message(&[(3, Frame::Error(unimplemented.clone()))])));
  assert_eq!(
    drain(&mut session),
    [
      Output::Answered {
        stream: 1,
        answer: Answer::Result(CallResult {
          meta: None,
          data: Bytes::from_static(&[0xf5]),
        }),
      },
      Output::Answered {
        stream: 3,
        answer: Answer::Error(unimplemented),
      },
    ]
  );
  assert_eq!(session.open_calls(), 0);
  assert!(!session.is_ended());
}

#[test]
fn refuses_a_server_call_outside_an_established_session_or_without_server_calls() {
  let mut session = greeted();
  assert_eq!(confirm(&mut session), Err(CallRefused::NotEstablished));
  let (mut session, _) = welcomed(None);
  assert_eq!(confirm(&mut session), Err(CallRefused::NotGranted));
  let mut session = welcomed_for_server_calls(None, None);
  session.feed(Input::TransportLost);
  drain(&mut session);
  assert_eq!(confirm(&mut session), Err(CallRefused::NotEstablished));
  assert_eq!(drain(&mut session), []);
  let refusals = [
    CallRefused::NotEstablished,
    CallRefused::NotGranted,
    CallRefused::TooManyCalls,
    CallRefused::TooLarge,
  ];
  assert_eq!(
    refusals.map(|refused| (refused.code(), refused.msg())),
    [
      (StatusCode::NotFound, "the session has ended"),
      (StatusCode::FailedPrecondition, "the client was not granted server-calls"),
      (
        StatusCode::ResourceExhausted,
        "the session has reached its limit on open server calls"
      ),
      (
        StatusCode::ResourceExhausted,
        "the CALL is above the client's max_frame or header limit"
      ),
    ]
  );
}

#[test]
fn bounds_server_calls_by_the_client_max_calls_apart_from_client_calls() {
  let mut session = welcomed_for_server_calls(Some(1), None);
  assert_eq!(confirm(&mut session), Ok(1));
  drain(&mut session);
  assert_eq!(confirm(&mut session), Err(CallRefused::TooManyCalls));
  assert_eq!(drain(&mut session), []);
  called(&mut session, 2);
  session.feed(client_result(1));
  drain(&mut session);
  assert_eq!(confirm(&mut session), Ok(3));
}

#[test]
fn bounds_server_calls_by_one_hundred_when_the_client_sets_no_max_calls() {
  let config = Config {
    max_server_calls: 101,
    ..Config::default()
  };
  let hello = Hello {
    caps: Some(vec!["server-calls".into()]),
    ..hello()
  };
  let (mut session, _) = welcomed_under(config, hello, None);
  for _ in 0..100 {
    confirm(&mut session).unwrap();
  }
  assert_eq!(confirm(&mut session), Err(CallRefused::TooManyCalls));
}

#[test]
fn bounds_open_server_calls_by_default_after_cancellation() {
  let mut session = welcomed_for_server_calls(Some(u64::MAX), None);
  for count in 1..=100 {
    let stream = session
      .call(
        "ui/confirm".to_owned(),
        Bytes::from_static(&[0x80]),
        Some(Duration::from_millis(1)),
      )
      .unwrap();
    session.feed(Input::Command(Command::Cancel { stream }));
    drain(&mut session);
    assert_eq!(session.open_calls(), count);
  }
  assert_eq!(confirm(&mut session), Err(CallRefused::TooManyCalls));
  assert_eq!(session.open_calls(), 100);
  assert_eq!(drain(&mut session), []);
  session.feed(client_result(1));
  drain(&mut session);
  assert_eq!(session.open_calls(), 99);
  assert_eq!(confirm(&mut session), Ok(201));
}

#[test]
fn refuses_a_server_call_above_the_client_max_frame() {
  let mut session = welcomed_for_server_calls(None, Some(MAX_FRAME_FLOOR));
  let data = Bytes::from(vec![0; usize::try_from(MAX_FRAME_FLOOR).unwrap()]);
  assert_eq!(session.call("ui/confirm".to_owned(), data, None), Err(CallRefused::TooLarge));
  assert_eq!(drain(&mut session), []);
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn cancels_a_server_call_once_and_only_while_it_waits_for_its_answer() {
  let mut session = welcomed_for_server_calls(None, None);
  confirm(&mut session).unwrap();
  drain(&mut session);
  called(&mut session, 2);
  session.feed(Input::Command(Command::Cancel { stream: 2 }));
  session.feed(Input::Command(Command::Cancel { stream: 5 }));
  assert_eq!(drain(&mut session), []);
  session.feed(Input::Command(Command::Cancel { stream: 1 }));
  session.feed(Input::Command(Command::Cancel { stream: 1 }));
  assert!(matches!(
    sent_frames(&mut session).as_slice(),
    [(1, Frame::Cancel(Cancel { msg: None }))]
  ));
  let cancelled = client_error(StatusCode::Cancelled);
  session.feed(Input::Message(message(&[(1, Frame::Error(cancelled.clone()))])));
  assert_eq!(
    drain(&mut session),
    [Output::Answered {
      stream: 1,
      answer: Answer::Error(cancelled),
    }]
  );
  session.feed(Input::Command(Command::Cancel { stream: 1 }));
  assert_eq!(drain(&mut session), []);
}

#[test]
fn refuses_an_end_from_the_client_on_a_unary_server_call() {
  let mut session = welcomed_for_server_calls(None, None);
  assert_eq!(confirm(&mut session), Ok(1));
  drain(&mut session);
  session.feed(Input::Message(message(&[(1, end())])));
  assert!(
    ended_with(&mut session, CloseCode::ProtocolError),
    "a callee END never reaches the item queue: the server opens unary calls only"
  );
}

#[test]
fn bounds_client_calls_by_the_server_max_calls_apart_from_server_calls() {
  let config = Config {
    max_calls: 1,
    ..Config::default()
  };
  let hello = Hello {
    caps: Some(vec!["server-calls".into()]),
    ..hello()
  };
  let (mut session, _) = welcomed_under(config, hello, None);
  assert_eq!(confirm(&mut session), Ok(1));
  drain(&mut session);
  called(&mut session, 2);
  session.feed(Input::Message(message(&[(4, call(0))])));
  assert!(matches!(sent_frames(&mut session).as_slice(), [(4, Frame::Error(error))] if error.code == 8));
}

#[test]
fn reads_the_configured_handshake_timeout() {
  assert_eq!(ValidConfig::default().handshake_timeout(), Duration::from_secs(10));
  let config = Config {
    handshake_timeout: Duration::from_secs(3),
    ..Config::default()
  };
  assert_eq!(config.validate().unwrap().handshake_timeout(), Duration::from_secs(3));
}

#[test]
fn reads_the_configured_contract() {
  assert_eq!(ValidConfig::default().contract(), None);
  let contract = Some(Fingerprint::new([42; 32]));
  let config = Config {
    contract,
    ..Config::default()
  };
  assert_eq!(config.validate().unwrap().contract(), contract);
}

fn handshake(contract: Option<[u8; 32]>, client: Option<[u8; 32]>) -> Vec<Output> {
  let config = Config {
    contract: contract.map(Fingerprint::new),
    ..Config::default()
  };
  let hello = Hello {
    contract: client,
    ..hello()
  };
  welcomed_under(config, hello, None).1
}

fn welcome_contract(outputs: &[Output]) -> Option<[u8; 32]> {
  let sent = outputs
    .iter()
    .find_map(|output| match output {
      Output::Transmit(sent) => Some(frames(sent)),
      _ => None,
    })
    .unwrap();
  let [(0, Frame::Welcome(welcome))] = sent.as_slice() else {
    panic!("{sent:?}");
  };
  welcome.contract
}

fn mismatches(outputs: &[Output]) -> Vec<&Output> {
  outputs
    .iter()
    .filter(|output| matches!(output, Output::ContractMismatch { .. }))
    .collect()
}

#[test]
fn reports_a_hello_fingerprint_other_than_the_server_one_and_welcomes_it() {
  let outputs = handshake(Some([0; 32]), Some([0xff; 32]));
  assert!(matches!(outputs.first(), Some(Output::Established { .. })));
  assert_eq!(
    outputs[1],
    Output::ContractMismatch {
      client: Some(Fingerprint::new([0xff; 32])),
      server: Fingerprint::new([0; 32]),
    }
  );
  assert_eq!(welcome_contract(&outputs), Some([0; 32]));
}

#[test]
fn reports_a_hello_without_a_fingerprint_to_a_server_with_one() {
  let outputs = handshake(Some([0; 32]), None);
  assert_eq!(
    mismatches(&outputs),
    [&Output::ContractMismatch {
      client: None,
      server: Fingerprint::new([0; 32]),
    }]
  );
}

#[test]
fn reports_nothing_when_the_fingerprints_match() {
  let outputs = handshake(Some([7; 32]), Some([7; 32]));
  assert!(mismatches(&outputs).is_empty());
  assert_eq!(welcome_contract(&outputs), Some([7; 32]));
}

#[test]
fn never_reports_a_mismatch_from_a_server_without_a_fingerprint() {
  for client in [None, Some([0xff; 32])] {
    let outputs = handshake(None, client);
    assert!(mismatches(&outputs).is_empty(), "{client:?}");
    assert_eq!(welcome_contract(&outputs), None);
  }
}

fn strict(contract: Option<[u8; 32]>) -> Config {
  Config {
    contract: contract.map(Fingerprint::new),
    contract_policy: ContractPolicy::Strict,
    ..Config::default()
  }
}

fn hello_with(client: Option<[u8; 32]>) -> Hello {
  Hello {
    contract: client,
    ..hello()
  }
}

#[test]
fn rejects_a_mismatching_or_missing_fingerprint_under_strict_before_authenticating() {
  for client in [Some([0xff; 32]), None] {
    let mut session = Session::server(&strict(Some([0; 32])).validate().unwrap(), Instant::now());
    session.feed(Input::Message(message(&[(0, Frame::Hello(hello_with(client)))])));
    let outputs = drain(&mut session);
    let [Output::Transmit(sent), close_transport, ended] = outputs.as_slice() else {
      panic!("{client:?}: {outputs:?}");
    };
    assert_eq!(
      frames(sent),
      [(
        0,
        Frame::Reject(Reject {
          code: 13,
          msg: "contract mismatch".into(),
          retry: None
        })
      )]
    );
    assert_eq!(
      *close_transport,
      Output::CloseTransport {
        code: CloseCode::ContractMismatch,
        reason: "contract mismatch".into()
      }
    );
    assert!(matches!(
      ended,
      Output::Ended(Ending::Rejected {
        code: CloseCode::ContractMismatch,
        ..
      })
    ));
  }
}

#[test]
fn welcomes_a_matching_fingerprint_under_strict() {
  let outputs = welcomed_under(strict(Some([7; 32])), hello_with(Some([7; 32])), None).1;
  assert!(mismatches(&outputs).is_empty());
  assert_eq!(welcome_contract(&outputs), Some([7; 32]));
}

#[test]
fn welcomes_any_fingerprint_under_strict_without_a_server_fingerprint() {
  for client in [None, Some([0xff; 32])] {
    let outputs = welcomed_under(strict(None), hello_with(client), None).1;
    assert!(mismatches(&outputs).is_empty(), "{client:?}");
    assert_eq!(welcome_contract(&outputs), None);
  }
}

fn welcomed_for_streams(max_frame: Option<u64>) -> Session {
  welcomed_by(Hello {
    caps: Some(vec!["streams".into()]),
    limits: max_frame.map(|max_frame| Limits {
      max_frame: Some(max_frame),
      ..Limits::default()
    }),
    ..hello()
  })
}

fn streaming(session: &mut Session, stream: u64) {
  called_shaped_at(session, stream, 1, Instant::now());
}

fn yielded(data: &[u8]) -> Frame {
  Frame::Item(Item {
    meta: None,
    data: Bytes::copy_from_slice(data),
  })
}

fn end() -> Frame {
  Frame::End(End { meta: None })
}

fn send_item(session: &mut Session, stream: u64, data: &[u8]) -> Result<(), ItemRefused> {
  session.send_item(stream, Bytes::copy_from_slice(data), Instant::now())
}

#[test]
fn closes_on_a_server_stream_call_without_streams_granted() {
  let (mut session, _) = welcomed(None);
  session.feed(Input::Message(message(&[(2, call(1))])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn sends_the_items_of_a_server_stream_call_then_its_end() {
  let mut session = welcomed_for_streams(None);
  streaming(&mut session, 2);
  for data in [[0x01], [0x02], [0x03]] {
    assert_eq!(send_item(&mut session, 2, &data), Ok(()));
  }
  assert_eq!(session.open_calls(), 1);
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(
    sent_frames(&mut session),
    [
      (2, yielded(&[0x01])),
      (2, yielded(&[0x02])),
      (2, yielded(&[0x03])),
      (2, end())
    ]
  );
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn ends_a_server_stream_call_with_an_error_after_its_items() {
  let mut session = welcomed_for_streams(None);
  streaming(&mut session, 2);
  for data in [[0x01], [0x02]] {
    assert_eq!(send_item(&mut session, 2, &data), Ok(()));
  }
  session.feed(error_command(2, StatusCode::NotFound));
  let sent = sent_frames(&mut session);
  let [(2, first), (2, second), (2, Frame::Error(error))] = sent.as_slice() else {
    panic!("{sent:?}");
  };
  assert_eq!((first, second), (&yielded(&[0x01]), &yielded(&[0x02])));
  assert_eq!((error.code, error.msg.as_str()), (5, "refused"));
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn ends_a_server_stream_call_with_no_items() {
  let mut session = welcomed_for_streams(None);
  streaming(&mut session, 2);
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(sent_frames(&mut session), [(2, end())]);
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn refuses_an_item_once_the_call_has_its_end_or_error() {
  let terminals = [
    Input::Command(Command::End { stream: 2 }),
    error_command(2, StatusCode::NotFound),
  ];
  for terminal in terminals {
    let mut session = welcomed_for_streams(None);
    streaming(&mut session, 2);
    session.feed(terminal.clone());
    drain(&mut session);
    assert_eq!(send_item(&mut session, 2, &[0x01]), Err(ItemRefused::Closed), "{terminal:?}");
    session.feed(Input::Command(Command::End { stream: 2 }));
    assert_eq!(drain(&mut session), [], "{terminal:?}");
  }
}

#[test]
fn refuses_an_item_once_the_caller_cancelled_and_still_answers_cancelled() {
  let mut session = welcomed_for_streams(None);
  streaming(&mut session, 2);
  assert_eq!(send_item(&mut session, 2, &[0x01]), Ok(()));
  assert_eq!(sent_frames(&mut session), [(2, yielded(&[0x01]))]);
  session.feed(Input::Message(message(&[(2, Frame::Cancel(Cancel { msg: None }))])));
  assert_eq!(drain(&mut session), [Output::Cancelled { stream: 2 }]);
  assert_eq!(send_item(&mut session, 2, &[0x02]), Err(ItemRefused::Closed));
  assert_eq!(sent_frames(&mut session), []);
  session.feed(error_command(2, StatusCode::Cancelled));
  let sent = sent_frames(&mut session);
  let [(2, Frame::Error(error))] = sent.as_slice() else {
    panic!("{sent:?}");
  };
  assert_eq!(error.code, u64::from(StatusCode::Cancelled));
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn refuses_an_item_on_a_unary_call_an_unknown_stream_or_before_welcome() {
  let mut session = welcomed_for_streams(None);
  called(&mut session, 2);
  for stream in [2, 4, 1] {
    assert_eq!(send_item(&mut session, stream, &[0x01]), Err(ItemRefused::Closed), "{stream}");
  }
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(drain(&mut session), []);
  assert_eq!(session.open_calls(), 1);
  let mut session = greeted();
  assert_eq!(send_item(&mut session, 2, &[0x01]), Err(ItemRefused::Closed));
  assert_eq!(drain(&mut session), []);
}

#[test]
fn refuses_an_item_after_the_session_ended() {
  let mut session = welcomed_for_streams(None);
  streaming(&mut session, 2);
  session.feed(Input::TransportLost);
  drain(&mut session);
  assert_eq!(send_item(&mut session, 2, &[0x01]), Err(ItemRefused::Closed));
  assert_eq!(drain(&mut session), []);
}

#[test]
fn refuses_an_item_above_the_client_max_frame_and_keeps_the_call_open() {
  let mut session = welcomed_for_streams(Some(MAX_FRAME_FLOOR));
  streaming(&mut session, 2);
  let fitting = usize::try_from(MAX_FRAME_FLOOR).unwrap() - 1;
  assert_eq!(
    send_item(&mut session, 2, &vec![0; fitting + 1]),
    Err(ItemRefused::TooLarge {
      length: MAX_FRAME_FLOOR + 1,
      limit: MAX_FRAME_FLOOR
    })
  );
  assert_eq!(drain(&mut session), []);
  assert_eq!(session.open_calls(), 1);
  assert_eq!(send_item(&mut session, 2, &vec![0; fitting]), Ok(()));
  assert_eq!(send_item(&mut session, 2, &[0x01]), Ok(()));
  let sent = sent_frames(&mut session);
  let lengths: Vec<_> = sent
    .iter()
    .map(|(stream, frame)| match frame {
      Frame::Item(item) => (*stream, item.data.len()),
      other => panic!("{other:?}"),
    })
    .collect();
  assert_eq!(lengths, [(2, fitting), (2, 1)]);
  assert!(!session.is_ended());
}

#[test]
fn moves_the_heartbeat_timer_when_it_sends_an_item() {
  let mut session = welcomed_for_streams(None);
  streaming(&mut session, 2);
  let later = Instant::now() + Duration::from_secs(10);
  assert_eq!(session.send_item(2, Bytes::from_static(&[0x01]), later), Ok(()));
  assert_eq!(session.poll_timeout(), Some(later + Config::default().heartbeat));
}

#[test]
fn sends_an_item_and_end_as_the_call_frame_vectors() {
  let doc = pavia_vectors::load(&pavia_vectors::vectors_dir().join("frames/calls.json"));
  let vector = |id: &str| {
    let case = doc["cases"].as_array().unwrap().iter().find(|case| case["id"] == id).unwrap();
    Bytes::from(pavia_vectors::hex(case["hex"].as_str().unwrap()))
  };
  let mut session = welcomed_for_streams(None);
  streaming(&mut session, 2);
  assert_eq!(send_item(&mut session, 2, b"\x65hello"), Ok(()));
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(
    drain(&mut session),
    [Output::Transmit(vector("item-ws")), Output::Transmit(vector("end-ws"))]
  );
}

const SIXTEEN_KIB: usize = 16 * 1024;

fn welcomed_for_streams_within(window: u64, max_frame: u64) -> Session {
  welcomed_by(Hello {
    caps: Some(vec!["streams".into()]),
    limits: Some(Limits {
      max_frame: Some(max_frame),
      window: Some(window),
      ..Limits::default()
    }),
    ..hello()
  })
}

fn credit(stream: u64, credit: u64) -> Input {
  Input::Message(message(&[(stream, Frame::Credit(crate::frame::Credit { credit }))]))
}

fn item_lengths(session: &mut Session) -> Vec<(u64, usize)> {
  sent_frames(session)
    .iter()
    .map(|(stream, frame)| match frame {
      Frame::Item(item) => (*stream, item.data.len()),
      other => panic!("{other:?}"),
    })
    .collect()
}

#[test]
fn waits_for_credit_after_four_sixteen_kib_items_and_sends_once_granted() {
  let mut session = welcomed_for_streams_within(65_536, 65_536);
  streaming(&mut session, 2);
  for item in 0..4 {
    assert_eq!(send_item(&mut session, 2, &[0; SIXTEEN_KIB]), Ok(()), "item {item}");
  }
  assert_eq!(
    send_item(&mut session, 2, &[0; SIXTEEN_KIB]),
    Err(ItemRefused::NoCredit {
      length: 16_384,
      limit: 0
    })
  );
  assert_eq!(item_lengths(&mut session), [(2, SIXTEEN_KIB); 4]);
  session.feed(credit(2, 16_384));
  assert_eq!(drain(&mut session), [Output::Unblocked { stream: 2 }]);
  assert_eq!(send_item(&mut session, 2, &[0; SIXTEEN_KIB]), Ok(()));
  assert_eq!(item_lengths(&mut session), [(2, SIXTEEN_KIB)]);
  assert_eq!(
    send_item(&mut session, 2, &[0x01]),
    Err(ItemRefused::NoCredit { length: 1, limit: 0 })
  );
}

#[test]
fn unblocks_once_over_a_flood_of_one_byte_credits() {
  let mut session = welcomed_for_streams_within(65_536, 65_536);
  streaming(&mut session, 2);
  assert_eq!(send_item(&mut session, 2, &vec![0; 65_536 - 1]), Ok(()));
  assert!(matches!(
    send_item(&mut session, 2, &[0; SIXTEEN_KIB]),
    Err(ItemRefused::NoCredit { .. })
  ));
  drain(&mut session);
  let ones: Vec<_> = (0..1_000)
    .map(|_| (2, Frame::Credit(crate::frame::Credit { credit: 1 })))
    .collect();
  let batch = message(&ones);
  let mut unblocked = 0;
  for _ in 0..100 {
    session.feed(Input::Message(batch.clone()));
    unblocked += drain(&mut session)
      .iter()
      .filter(|output| matches!(output, Output::Unblocked { stream: 2 }))
      .count();
  }
  assert_eq!(unblocked, 1);
  assert!(!session.is_ended());
}

#[test]
fn does_not_unblock_a_refused_item_once_a_smaller_one_was_sent_instead() {
  let mut session = welcomed_for_streams_within(65_536, 65_536);
  streaming(&mut session, 2);
  assert_eq!(send_item(&mut session, 2, &vec![0; 65_536 - 1_024]), Ok(()));
  assert_eq!(
    send_item(&mut session, 2, &[0; SIXTEEN_KIB]),
    Err(ItemRefused::NoCredit {
      length: 16_384,
      limit: 1_024
    })
  );
  assert_eq!(send_item(&mut session, 2, &[0; 1_024]), Ok(()));
  assert_eq!(item_lengths(&mut session), [(2, 65_536 - 1_024), (2, 1_024)]);
  session.feed(credit(2, 16_384));
  assert_eq!(drain(&mut session), []);
  assert_eq!(send_item(&mut session, 2, &[0; SIXTEEN_KIB]), Ok(()));
  assert!(!session.is_ended());
}

#[test]
fn does_not_unblock_a_refused_item_once_an_empty_one_was_sent_instead() {
  let mut session = welcomed_for_streams_within(65_536, 65_536);
  streaming(&mut session, 2);
  assert_eq!(send_item(&mut session, 2, &vec![0; 65_535]), Ok(()));
  assert_eq!(
    send_item(&mut session, 2, &[0; SIXTEEN_KIB]),
    Err(ItemRefused::NoCredit {
      length: 16_384,
      limit: 1
    })
  );
  assert_eq!(send_item(&mut session, 2, &[]), Ok(()));
  assert_eq!(item_lengths(&mut session), [(2, 65_535), (2, 0)]);
  session.feed(credit(2, 16_384));
  assert_eq!(drain(&mut session), []);
  assert_eq!(send_item(&mut session, 2, &[0; SIXTEEN_KIB]), Ok(()));
  assert!(!session.is_ended());
}

#[test]
fn does_not_unblock_a_refused_item_once_a_later_one_was_refused_as_too_large() {
  let mut session = welcomed_for_streams_within(65_536, 65_536);
  streaming(&mut session, 2);
  assert_eq!(send_item(&mut session, 2, &vec![0; 65_536 - 1_024]), Ok(()));
  assert_eq!(
    send_item(&mut session, 2, &[0; SIXTEEN_KIB]),
    Err(ItemRefused::NoCredit {
      length: 16_384,
      limit: 1_024
    })
  );
  assert_eq!(
    send_item(&mut session, 2, &vec![0; 65_536]),
    Err(ItemRefused::TooLarge {
      length: 65_537,
      limit: 65_536
    })
  );
  assert_eq!(item_lengths(&mut session), [(2, 65_536 - 1_024)]);
  session.feed(credit(2, 16_384));
  assert_eq!(drain(&mut session), []);
  assert_eq!(send_item(&mut session, 2, &[0; SIXTEEN_KIB]), Ok(()));
  assert!(!session.is_ended());
}

#[test]
fn unblocks_the_newest_refused_item_once_a_credit_covers_it() {
  let mut session = welcomed_for_streams_within(65_536, 65_536);
  streaming(&mut session, 2);
  assert_eq!(send_item(&mut session, 2, &vec![0; 65_536 - 1_024]), Ok(()));
  assert_eq!(
    send_item(&mut session, 2, &[0; SIXTEEN_KIB]),
    Err(ItemRefused::NoCredit {
      length: 16_384,
      limit: 1_024
    })
  );
  assert_eq!(
    send_item(&mut session, 2, &[0; 2_048]),
    Err(ItemRefused::NoCredit {
      length: 2_048,
      limit: 1_024
    })
  );
  drain(&mut session);
  session.feed(credit(2, 1_024));
  assert_eq!(drain(&mut session), [Output::Unblocked { stream: 2 }]);
  assert_eq!(send_item(&mut session, 2, &[0; 2_048]), Ok(()));
  assert!(!session.is_ended());
}

#[test]
fn starts_a_stream_at_the_largest_framable_item_when_hello_sets_no_limits() {
  let mut session = welcomed_for_streams(None);
  streaming(&mut session, 2);
  assert_eq!(send_item(&mut session, 2, &vec![0; 1_048_575]), Ok(()));
  assert_eq!(
    send_item(&mut session, 2, &[0x01]),
    Err(ItemRefused::NoCredit { length: 1, limit: 0 })
  );
}

#[test]
fn ignores_credit_on_a_call_where_the_server_sends_no_items() {
  for shape in [0, 2] {
    let mut session = welcomed_for_streams_within(65_536, 65_536);
    called_shaped_at(&mut session, 2, shape, Instant::now());
    for _ in 0..2 {
      session.feed(credit(2, varint::MAX));
    }
    assert_eq!(drain(&mut session), [], "shape {shape}");
    assert!(!session.is_ended(), "shape {shape}");
  }
}

#[test]
fn closes_on_credit_that_takes_the_window_past_its_ceiling() {
  let mut session = welcomed_for_streams_within(65_536, 65_536);
  streaming(&mut session, 2);
  session.feed(credit(2, Limits::MAX_WINDOW - 65_536));
  assert_eq!(drain(&mut session), []);
  session.feed(credit(2, 1));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn refuses_an_item_above_max_frame_as_too_large_even_with_no_credit_left() {
  let mut session = welcomed_for_streams_within(65_536, 65_536);
  streaming(&mut session, 2);
  for _ in 0..4 {
    assert_eq!(send_item(&mut session, 2, &[0; SIXTEEN_KIB]), Ok(()));
  }
  assert_eq!(item_lengths(&mut session), [(2, SIXTEEN_KIB); 4]);
  assert_eq!(
    send_item(&mut session, 2, &vec![0; 65_536]),
    Err(ItemRefused::TooLarge {
      length: 65_537,
      limit: 65_536
    })
  );
  session.feed(credit(2, 65_536));
  assert_eq!(drain(&mut session), [], "a refused oversized item waits for nothing");
  assert_eq!(send_item(&mut session, 2, &vec![0; 65_535]), Ok(()));
}

#[test]
fn spends_no_credit_on_an_item_above_max_frame_while_the_credit_covers_it() {
  let mut session = welcomed_for_streams_within(256 * 1024, 65_536);
  streaming(&mut session, 2);
  assert_eq!(
    send_item(&mut session, 2, &vec![0; 65_536]),
    Err(ItemRefused::TooLarge {
      length: 65_537,
      limit: 65_536
    })
  );
  for item in 0..4 {
    assert_eq!(send_item(&mut session, 2, &vec![0; 65_535]), Ok(()), "item {item}");
  }
  assert_eq!(send_item(&mut session, 2, &[0; 4]), Ok(()));
  assert_eq!(
    send_item(&mut session, 2, &[0x01]),
    Err(ItemRefused::NoCredit { length: 1, limit: 0 })
  );
}

fn welcomed_for_client_streams_within(window: u64, max_frame: u64) -> Session {
  let config = Config {
    window,
    max_frame,
    ..Config::default()
  };
  let streams = Hello {
    caps: Some(vec!["streams".into()]),
    ..hello()
  };
  welcomed_under(config, streams, None).0
}

fn client_streaming(session: &mut Session, stream: u64) {
  called_shaped_at(session, stream, 2, Instant::now());
}

fn credits_sent(session: &mut Session) -> Vec<(u64, u64)> {
  sent_frames(session)
    .iter()
    .map(|(stream, frame)| match frame {
      Frame::Credit(credit) => (*stream, credit.credit),
      other => panic!("{other:?}"),
    })
    .collect()
}

#[test]
fn closes_on_a_fifth_sixteen_kib_item_with_no_credit_granted() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  for item in 0..4 {
    session.feed(Input::Message(message(&[(2, yielded(&[0; SIXTEEN_KIB]))])));
    let readable = if item == 0 {
      vec![Output::Readable { stream: 2 }]
    } else {
      vec![]
    };
    assert_eq!(drain(&mut session), readable, "item {item}");
  }
  session.feed(Input::Message(message(&[(2, yielded(&[0; SIXTEEN_KIB]))])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn closes_on_five_sixteen_kib_items_behind_their_call_in_one_message() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  let mut frames = vec![(2, call(2))];
  frames.extend((0..5).map(|_| (2, yielded(&[0; SIXTEEN_KIB]))));
  session.feed(Input::Message(message(&frames)));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn keeps_accepting_items_once_the_credit_taken_at_half_the_window_is_granted_back() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  let four: Vec<_> = (0..4).map(|_| (2, yielded(&[0; SIXTEEN_KIB]))).collect();
  session.feed(Input::Message(message(&four)));
  drain(&mut session);
  take(&mut session, 2);
  take(&mut session, 2);
  assert_eq!(credits_sent(&mut session), [(2, 32_768)]);
  session.feed(Input::Message(message(&[(2, yielded(&[0; 2 * SIXTEEN_KIB]))])));
  assert_eq!(drain(&mut session), []);
  assert!(!session.is_ended());
}

#[test]
fn accepts_the_largest_framable_item_on_a_fresh_stream() {
  let mut session = welcomed_for_client_streams_within(65_536, 131_072);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, yielded(&vec![0; 131_071]))])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  assert!(!session.is_ended());
}

#[test]
fn closes_when_a_fresh_stream_passes_the_largest_framable_data_section_by_one_byte() {
  let mut session = welcomed_for_client_streams_within(65_536, 131_072);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, yielded(&[0x01]))])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  session.feed(Input::Message(message(&[(2, yielded(&vec![0; 131_071]))])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

#[test]
fn accepts_the_largest_framable_item_again_once_the_consumed_credit_is_granted_back() {
  let mut session = welcomed_for_client_streams_within(65_536, 131_072);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, yielded(&[0; 16_384]))])));
  drain(&mut session);
  assert!(matches!(take(&mut session, 2), Taken::Item(data) if data.len() == 16_384));
  assert_eq!(credits_sent(&mut session), [(2, 16_384)]);
  session.feed(Input::Message(message(&[(2, yielded(&vec![0; 131_071]))])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  assert!(!session.is_ended());
}

#[test]
fn grants_nothing_for_a_stream_that_takes_no_items_or_whose_client_ended() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  called(&mut session, 2);
  client_streaming(&mut session, 4);
  session.feed(Input::Message(message(&[(4, yielded(&[0; 10])), (4, end())])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 4 }]);
  for stream in [2, 6, 1] {
    assert_eq!(take(&mut session, stream), Taken::Closed, "{stream}");
    assert_eq!(drain(&mut session), [], "{stream}");
  }
  assert!(matches!(take(&mut session, 4), Taken::Item(data) if data.len() == 10));
  assert_eq!(take(&mut session, 4), Taken::Ended);
  assert_eq!(
    drain(&mut session),
    [],
    "the client sends no more items, so nothing is granted"
  );
}

#[test]
fn closes_on_the_sixth_item_that_passes_the_initial_credit_by_one_byte() {
  let initial = 65_536;
  let mut session = welcomed_for_client_streams_within(initial, initial);
  client_streaming(&mut session, 2);
  let lengths = [17_927, 10_034, 2_795, 13_916, 1_995, 18_870];
  assert_eq!(lengths.iter().sum::<usize>(), 65_537);
  let (last, fitting) = lengths.split_last().unwrap();
  for length in fitting {
    session.feed(Input::Message(message(&[(2, yielded(&vec![0; *length]))])));
    let readable = if *length == lengths[0] {
      vec![Output::Readable { stream: 2 }]
    } else {
      vec![]
    };
    assert_eq!(drain(&mut session), readable, "item of {length} bytes");
  }
  assert!(!session.is_ended());
  session.feed(Input::Message(message(&[(2, yielded(&vec![0; *last]))])));
  assert!(ended_with(&mut session, CloseCode::ProtocolError));
}

fn caller_cancel() -> Frame {
  Frame::Cancel(Cancel { msg: None })
}

fn take(session: &mut Session, stream: u64) -> Taken {
  session.take_item(stream, Instant::now())
}

fn called_with_items(session: &mut Session, stream: u64, frames: &[Frame]) -> Vec<Output> {
  let mut all = vec![(stream, call(2))];
  all.extend(frames.iter().cloned().map(|frame| (stream, frame)));
  session.feed(Input::Message(message(&all)));
  drain(session)
}

#[test]
fn makes_items_and_end_in_one_message_takeable_after_one_readable() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  let outputs = called_with_items(&mut session, 2, &[yielded(&[1]), yielded(&[2, 2]), end()]);
  assert!(matches!(
    outputs.as_slice(),
    [Output::Call { stream: 2, .. }, Output::Readable { stream: 2 }]
  ));
  assert_eq!(take(&mut session, 2), Taken::Item(Bytes::from_static(&[1])));
  assert_eq!(take(&mut session, 2), Taken::Item(Bytes::from_static(&[2, 2])));
  assert_eq!(take(&mut session, 2), Taken::Ended);
  assert_eq!(take(&mut session, 2), Taken::Ended);
  assert_eq!(drain(&mut session), [], "nothing is sent for items taken after END");
}

#[test]
fn raises_one_readable_for_a_thousand_one_byte_items_and_one_more_after_the_queue_ran_dry() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  let items: Vec<_> = (0..1000).map(|_| (2, yielded(&[7]))).collect();
  session.feed(Input::Message(message(&items)));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  for taken in 0..1000 {
    assert_eq!(take(&mut session, 2), Taken::Item(Bytes::from_static(&[7])), "item {taken}");
  }
  assert_eq!(credits_sent(&mut session), [(2, 1000)]);
  assert_eq!(take(&mut session, 2), Taken::Pending);
  session.feed(Input::Message(message(&[(2, yielded(&[8]))])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  assert_eq!(take(&mut session, 2), Taken::Item(Bytes::from_static(&[8])));
}

#[test]
fn raises_a_readable_when_end_meets_an_empty_queue() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, end())])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  assert_eq!(take(&mut session, 2), Taken::Ended);
}

#[test]
fn raises_no_readable_for_end_behind_an_item_that_already_did() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, yielded(&[1]))])));
  session.feed(Input::Message(message(&[(2, end())])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
}

#[test]
fn answers_pending_for_a_client_stream_with_nothing_yet_and_closed_for_what_takes_no_items() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  called(&mut session, 2);
  client_streaming(&mut session, 4);
  assert_eq!(take(&mut session, 4), Taken::Pending);
  assert_eq!(take(&mut session, 2), Taken::Closed, "a unary call takes no items");
  assert_eq!(take(&mut session, 6), Taken::Closed, "no call there");
  assert_eq!(take(&mut session, 1), Taken::Closed, "a stream the server opened");
}

#[test]
fn answers_closed_and_sends_nothing_for_item_end_and_cancel_in_one_message() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[
    (2, yielded(&[1])),
    (2, end()),
    (2, caller_cancel()),
  ])));
  assert_eq!(
    drain(&mut session),
    [Output::Readable { stream: 2 }, Output::Cancelled { stream: 2 }]
  );
  assert_eq!(take(&mut session, 2), Taken::Closed);
  assert_eq!(drain(&mut session), []);
}

#[test]
fn answers_closed_after_a_cancel_that_left_items_behind() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, yielded(&[1]))])));
  session.feed(Input::Message(message(&[(2, caller_cancel())])));
  assert_eq!(
    drain(&mut session),
    [Output::Readable { stream: 2 }, Output::Cancelled { stream: 2 }]
  );
  assert_eq!(take(&mut session, 2), Taken::Closed);
}

#[test]
fn forgets_a_bidirectional_call_the_clients_end_completes_after_the_servers() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  called_shaped_at(&mut session, 2, 3, Instant::now());
  session.feed(Input::Message(message(&[(2, yielded(&[1]))])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(sent_frames(&mut session), [(2, end())]);
  session.feed(Input::Message(message(&[(2, end())])));
  assert_eq!(drain(&mut session), [], "no Readable for a call that is gone");
  assert_eq!(session.open_calls(), 0);
  assert_eq!(take(&mut session, 2), Taken::Closed);
}

#[test]
fn reports_no_cancel_for_a_bidirectional_call_the_cancel_completes_after_the_servers_end() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  called_shaped_at(&mut session, 2, 3, Instant::now());
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(sent_frames(&mut session), [(2, end())]);
  session.feed(Input::Message(message(&[(2, caller_cancel())])));
  assert_eq!(
    drain(&mut session),
    [],
    "the call is complete, so the driver has nothing to stop"
  );
  assert_eq!(session.open_calls(), 0);
}

#[test]
fn takes_and_grants_items_after_its_own_end_on_a_bidirectional_call() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  called_shaped_at(&mut session, 2, 3, Instant::now());
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(sent_frames(&mut session), [(2, end())]);
  session.feed(Input::Message(message(&[(2, yielded(&[0; 100]))])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  assert!(matches!(take(&mut session, 2), Taken::Item(data) if data.len() == 100));
  assert_eq!(credits_sent(&mut session), [(2, 100)]);
  assert_eq!(take(&mut session, 2), Taken::Pending);
  assert_eq!(session.open_calls(), 1, "the call stays open until the caller's END");
}

#[test]
fn grants_the_credit_of_items_a_cut_drops_after_its_own_end_once_per_message() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  for stream in [2, 4] {
    called_shaped_at(&mut session, stream, 3, Instant::now());
  }
  for stream in [2, 4] {
    session.feed(Input::Command(Command::End { stream }));
  }
  assert_eq!(sent_frames(&mut session), [(2, end()), (4, end())]);
  session.feed(Input::Message(message(&[
    (2, yielded(&[])),
    (4, yielded(&[])),
    (2, yielded(&[0; 100])),
    (4, yielded(&[0; 7])),
    (2, yielded(&[0; 50])),
    (2, yielded(&[0; 1])),
    (4, yielded(&[0; 3])),
  ])));
  let outputs = drain(&mut session);
  let [Output::Readable { stream: 2 }, Output::Readable { stream: 4 }, credits @ ..] = &outputs[..] else {
    panic!("expected two Readable then the CREDITs: {outputs:?}");
  };
  let credits: Vec<_> = credits
    .iter()
    .flat_map(|output| match output {
      Output::Transmit(message) => frames(message),
      other => panic!("{other:?}"),
    })
    .collect();
  assert_eq!(
    credits,
    [
      (2, Frame::Credit(crate::frame::Credit { credit: 151 })),
      (4, Frame::Credit(crate::frame::Credit { credit: 10 }))
    ],
    "one CREDIT per call for every item of the message behind its cut"
  );
  for stream in [2, 4] {
    assert_eq!(take(&mut session, stream), Taken::Item(Bytes::new()));
    assert_eq!(take(&mut session, stream), Taken::Pending);
  }
  assert_eq!(drain(&mut session), []);
  session.feed(Input::Message(message(&[(2, yielded(&[0; 9]))])));
  assert_eq!(credits_sent(&mut session), [(2, 9)], "a later message gets its own CREDIT");
}

#[test]
fn records_each_call_once_however_many_items_its_cut_drops_in_a_message() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  let streams = [2, 4, 6];
  for stream in streams {
    called_shaped_at(&mut session, stream, 3, Instant::now());
  }
  for stream in streams {
    session.feed(Input::Command(Command::End { stream }));
  }
  drain(&mut session);
  let cuts = streams.map(|stream| (stream, yielded(&[])));
  let flood = (0..300).flat_map(|round| {
    let data: &[u8] = if round % 2 == 0 { &[0] } else { &[] };
    streams.map(|stream| (stream, yielded(data)))
  });
  let items: Vec<_> = cuts.into_iter().chain(flood).collect();
  session.feed(Input::Message(message(&items)));
  assert!(
    session.calls.dropped.capacity() <= 4,
    "the record held a stream more than once: capacity {}",
    session.calls.dropped.capacity()
  );
  assert!(session.calls.dropped.is_empty());
  let credits: Vec<_> = drain(&mut session)
    .iter()
    .filter_map(|output| match output {
      Output::Transmit(message) => Some(frames(message)),
      _ => None,
    })
    .flatten()
    .collect();
  assert_eq!(
    credits,
    streams.map(|stream| (stream, Frame::Credit(crate::frame::Credit { credit: 150 }))),
    "one CREDIT per call for its 150 one-byte items, the 150 empty ones earning nothing"
  );
  session.feed(Input::Message(message(&[(4, yielded(&[0; 2])), (4, yielded(&[]))])));
  assert_eq!(
    credits_sent(&mut session),
    [(4, 2)],
    "each call is recorded again in a later message"
  );
}

#[test]
fn grants_nothing_for_items_a_cut_drops_in_the_message_that_completes_the_call() {
  for closing in [end(), caller_cancel()] {
    let mut session = welcomed_for_client_streams_within(65_536, 65_536);
    called_shaped_at(&mut session, 2, 3, Instant::now());
    session.feed(Input::Command(Command::End { stream: 2 }));
    assert_eq!(sent_frames(&mut session), [(2, end())]);
    session.feed(Input::Message(message(&[
      (2, yielded(&[])),
      (2, yielded(&[0; 100])),
      (2, closing.clone()),
    ])));
    let outputs = drain(&mut session);
    assert!(
      !outputs.iter().any(|output| matches!(output, Output::Transmit(_))),
      "{closing:?}: {outputs:?}"
    );
    assert_eq!(session.open_calls(), 0, "{closing:?}");
  }
}

#[test]
fn closes_before_any_credit_for_items_past_the_window_behind_a_cut_after_its_own_end() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  called_shaped_at(&mut session, 2, 3, Instant::now());
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(sent_frames(&mut session), [(2, end())]);
  let mut items = vec![(2, yielded(&[])), (2, yielded(&[0; 100]))];
  items.extend((0..5).map(|_| (2, yielded(&[0; SIXTEEN_KIB]))));
  session.feed(Input::Message(message(&items)));
  let outputs = drain(&mut session);
  let sent: Vec<_> = outputs
    .iter()
    .filter_map(|output| match output {
      Output::Transmit(message) => Some(frames(message)),
      _ => None,
    })
    .flatten()
    .collect();
  assert!(
    matches!(sent.as_slice(), [(0, Frame::Close(close))] if close.code == u64::from(CloseCode::ProtocolError)),
    "only the CLOSE goes out, no CREDIT: {sent:?}"
  );
  assert!(matches!(
    outputs.last(),
    Some(Output::Ended(Ending::Closed {
      code: CloseCode::ProtocolError,
      by: Side::Server,
      ..
    }))
  ));
}

#[test]
fn grants_the_credit_of_items_a_cut_dropped_before_its_own_end_ahead_of_the_end() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  called_shaped_at(&mut session, 2, 3, Instant::now());
  session.feed(Input::Message(message(&[(2, yielded(&[])), (2, yielded(&[0; 100]))])));
  assert_eq!(
    drain(&mut session),
    [Output::Readable { stream: 2 }],
    "no grant while the response half is open"
  );
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(
    sent_frames(&mut session),
    [(2, Frame::Credit(crate::frame::Credit { credit: 100 })), (2, end())]
  );
}

#[test]
fn grants_items_drained_at_its_end_and_items_its_cut_dropped_in_one_credit_ahead_of_the_end() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  called_shaped_at(&mut session, 2, 3, Instant::now());
  session.feed(Input::Message(message(&[
    (2, yielded(&[0; 10])),
    (2, yielded(&[0; 20])),
    (2, yielded(&[])),
    (2, yielded(&[0; 30])),
    (2, yielded(&[0; 40])),
  ])));
  assert_eq!(
    drain(&mut session),
    [Output::Readable { stream: 2 }],
    "the handler is still running"
  );
  assert!(matches!(take(&mut session, 2), Taken::Item(data) if data.len() == 10));
  assert!(matches!(take(&mut session, 2), Taken::Item(data) if data.len() == 20));
  assert_eq!(take(&mut session, 2), Taken::Item(Bytes::new()));
  assert_eq!(take(&mut session, 2), Taken::Pending);
  assert_eq!(drain(&mut session), [], "the dropped 70 bytes keep the drained 30 owed");
  session.feed(Input::Command(Command::End { stream: 2 }));
  assert_eq!(
    sent_frames(&mut session),
    [(2, Frame::Credit(crate::frame::Credit { credit: 100 })), (2, end())],
    "END closes the response half before the dropped bytes are granted, and their CREDIT leaves first"
  );
}

#[test]
fn grants_nothing_for_items_a_cut_drops_on_a_client_stream() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, yielded(&[])), (2, yielded(&[0; 100]))])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  session.feed(answer(2, &[0xf6]));
  assert_eq!(
    sent_frames(&mut session),
    [(2, result(&[0xf6]))],
    "a RESULT grants nothing either"
  );
}

#[test]
fn takes_an_item_and_grants_credit_at_half_the_initial_credit() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  let four: Vec<_> = (0..4).map(|_| (2, yielded(&[0; SIXTEEN_KIB]))).collect();
  session.feed(Input::Message(message(&four)));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  assert!(matches!(take(&mut session, 2), Taken::Item(data) if data.len() == SIXTEEN_KIB));
  assert_eq!(drain(&mut session), []);
  assert!(matches!(take(&mut session, 2), Taken::Item(data) if data.len() == SIXTEEN_KIB));
  assert_eq!(credits_sent(&mut session), [(2, 32_768)]);
}

#[test]
fn grants_what_is_owed_when_the_last_item_is_taken() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, yielded(&[0; 100]))])));
  drain(&mut session);
  assert!(matches!(take(&mut session, 2), Taken::Item(data) if data.len() == 100));
  assert_eq!(credits_sent(&mut session), [(2, 100)]);
  assert_eq!(take(&mut session, 2), Taken::Pending);
  assert_eq!(drain(&mut session), []);
}

#[test]
fn takes_nothing_once_the_session_has_ended() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, yielded(&[1]))])));
  session.feed(Input::Message(message(&[(0, close(0, None))])));
  drain(&mut session);
  assert!(session.is_ended());
  assert_eq!(take(&mut session, 2), Taken::Closed);
}

#[test]
fn frees_the_call_and_its_items_on_an_early_error_and_ignores_what_follows() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  session.feed(Input::Message(message(&[(2, yielded(&[1]))])));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  session.feed(error_command(2, StatusCode::OutOfRange));
  let sent = sent_frames(&mut session);
  assert!(matches!(sent.as_slice(), [(2, Frame::Error(_))]), "{sent:?}");
  assert_eq!(session.open_calls(), 0, "no END was needed");
  session.feed(Input::Message(message(&[(2, yielded(&[2])), (2, end())])));
  assert_eq!(drain(&mut session), []);
  assert_eq!(take(&mut session, 2), Taken::Closed);
}

#[test]
fn stores_one_empty_item_and_drops_the_ten_thousand_after_it() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  client_streaming(&mut session, 2);
  let mut frames = vec![(2, yielded(&[]))];
  frames.extend((0..10_000).map(|_| (2, yielded(&[]))));
  session.feed(Input::Message(message(&frames)));
  assert_eq!(drain(&mut session), [Output::Readable { stream: 2 }]);
  assert_eq!(session.calls.open[&2].queue.stored(), 1);
  assert_eq!(take(&mut session, 2), Taken::Item(Bytes::new()));
  assert_eq!(take(&mut session, 2), Taken::Pending);
  assert_eq!(drain(&mut session), []);
}

#[test]
fn frees_the_items_of_a_call_of_unknown_shape_when_the_driver_refuses_it() {
  let mut session = welcomed_for_client_streams_within(65_536, 65_536);
  let unknown = Frame::Call(Call {
    shape: 9,
    ..match call(0) {
      Frame::Call(call) => call,
      other => panic!("{other:?}"),
    }
  });
  session.feed(Input::Message(message(&[(2, unknown), (2, yielded(&[1])), (2, end())])));
  let (_, admission) = next_call(&mut session, 2);
  drain(&mut session);
  refuse_shape(&mut session, admission);
  drain(&mut session);
  assert_eq!(session.open_calls(), 0);
  assert_eq!(take(&mut session, 2), Taken::Closed);
}

#[derive(Debug, Clone, Copy)]
enum Flow {
  Item(usize),
  Take,
}

fn any_flow() -> impl proptest::strategy::Strategy<Value = Flow> {
  use proptest::prelude::*;
  prop_oneof![(1usize..24_000).prop_map(Flow::Item), Just(Flow::Take)]
}

proptest::proptest! {
  #[test]
  fn never_lets_received_minus_granted_pass_the_initial_credit_and_grants_it_all_back(
    flows in proptest::collection::vec(any_flow(), 1..40),
  ) {
    let initial = 65_536;
    let mut session = welcomed_for_client_streams_within(initial, initial);
    client_streaming(&mut session, 2);
    let mut queued = std::collections::VecDeque::new();
    let mut outstanding = 0u64;
    let credits = |session: &mut Session| -> u64 {
      drain(session)
        .iter()
        .filter_map(|output| match output {
          Output::Transmit(message) => Some(frames(message)),
          _ => None,
        })
        .flatten()
        .map(|(_, frame)| match frame {
          Frame::Credit(credit) => credit.credit,
          other => panic!("{other:?}"),
        })
        .sum()
    };
    for flow in flows {
      match flow {
        Flow::Item(length) => {
          session.feed(Input::Message(message(&[(2, yielded(&vec![0; length]))])));
          let length = length as u64;
          if outstanding + length > initial {
            proptest::prop_assert!(ended_with(&mut session, CloseCode::ProtocolError));
            return Ok(());
          }
          drain(&mut session);
          outstanding += length;
          queued.push_back(length);
        }
        Flow::Take => {
          let taken = take(&mut session, 2);
          match queued.pop_front() {
            Some(length) => proptest::prop_assert!(matches!(&taken, Taken::Item(data) if data.len() as u64 == length)),
            None => proptest::prop_assert_eq!(taken, Taken::Pending),
          }
          outstanding -= credits(&mut session);
        }
      }
      proptest::prop_assert!(outstanding <= initial);
      proptest::prop_assert!(queued.iter().sum::<u64>() <= outstanding);
    }
    while !queued.is_empty() {
      take(&mut session, 2);
      queued.pop_front();
      outstanding -= credits(&mut session);
    }
    proptest::prop_assert_eq!(outstanding, 0);
  }
}
