use std::sync::Arc;

use criterion::Criterion;
use futures_util::StreamExt;
use pavia_contract::Contract;
use pavia_proto::data::{Codec, Value};
use pavia_proto::registry::StatusCode;
use pavia_server::__private::{Handler, MethodEntry, register_client_method, register_server_method};
use pavia_server::manifest;
use pavia_server::methods::{HandlerContext, MethodName};
use pavia_server::service::{NotifyError, Services, client};
use pavia_server::sessions::{CallOptions, Registry};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::super::{CALL, CANCEL, Client, ERROR, NOTIFY, RESULT, client_with_hello, frame, hello_calls, split};

#[derive(Contract)]
struct Chain {
  #[pavia(optional)]
  next: Option<Box<Chain>>,
}

#[client(rename = "ui")]
trait Dialog {
  fn confirm(number: u64, text: String) -> Result<u64, u64>;
  #[pavia(notify)]
  fn notice(number: u64, text: String);
  fn walk(chain: Chain);
}

#[derive(Clone, Copy)]
enum Api {
  Raw,
  Generated,
}

impl Api {
  fn register(self) -> Services {
    let mut methods = Services::new();
    match self {
      Self::Generated => {
        methods.add(DialogClient).unwrap();
      }
      Self::Raw => {
        let args = |entry: MethodEntry<()>| entry.param::<u64>("number").param::<String>("text");
        register_client_method(
          &mut methods,
          "ui/confirm",
          args(MethodEntry::call(())).returns::<u64>().error::<u64>(),
        )
        .unwrap();
        register_client_method(&mut methods, "ui/notice", args(MethodEntry::notify(()))).unwrap();
        register_client_method(
          &mut methods,
          "ui/walk",
          MethodEntry::call(()).param::<Chain>("chain").returns::<()>(),
        )
        .unwrap();
      }
    }
    methods
  }

  fn bench(self, c: &mut Criterion) {
    let api = match self {
      Self::Raw => "raw",
      Self::Generated => "generated",
    };
    c.bench_function(&format!("proxy/{api}/register"), |b| b.iter(|| self.register()));
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    for codec in [Codec::Cbor, Codec::Json] {
      let mut group = c.benchmark_group(format!("proxy/{api}/{}", codec.name()));
      let (mut peer, caller, registry) = Caller::connect(&runtime, self.register(), codec, self);
      for (name, reply) in [
        ("call", Reply::Result),
        ("error", Reply::Error),
        ("malformed", Reply::Malformed),
      ] {
        group.bench_function(name, |b| {
          b.iter(|| {
            runtime.block_on(async {
              tokio::join!(caller.call(reply), caller.answer(&mut peer, reply));
            })
          })
        });
      }
      group.bench_function("notify", |b| {
        b.iter(|| {
          runtime.block_on(async {
            caller.notify(true).await;
            assert_eq!(caller.request(&mut peer, NOTIFY).await, 0);
          })
        })
      });
      group.bench_function("refused", |b| b.iter(|| runtime.block_on(caller.refused())));
      group.bench_function("abandoned", |b| b.iter(|| runtime.block_on(caller.abandon(&mut peer))));
      runtime.block_on(peer.close(&registry));
      group.bench_function("ended", |b| {
        b.iter(|| runtime.block_on(caller.call(Reply::Local(StatusCode::NotFound))))
      });
      let (peer, missing, registry) = Caller::connect(&runtime, Services::new(), codec, self);
      group.bench_function("missing_call", |b| {
        b.iter(|| runtime.block_on(missing.call(Reply::Local(StatusCode::Unimplemented))))
      });
      group.bench_function("missing_notify", |b| b.iter(|| runtime.block_on(missing.notify(false))));
      runtime.block_on(peer.close(&registry));
    }
  }
}

#[derive(Clone, Copy)]
enum Reply {
  Result,
  Error,
  Malformed,
  Local(StatusCode),
}

struct Caller {
  api: Api,
  codec: Codec,
  context: HandlerContext,
  confirm: MethodName,
  notice: MethodName,
  walk: MethodName,
}

impl Caller {
  fn connect(runtime: &Runtime, mut methods: Services, codec: Codec, api: Api) -> (Client, Self, Registry) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let capture = Handler::with_context(0, move |context, _| {
      tx.send(context).unwrap();
      async { Ok(Value::Null) }
    });
    register_server_method(&mut methods, "bench/capture", MethodEntry::call(capture)).unwrap();
    let (mut peer, registry) = client_with_hello(runtime, Arc::new(methods), codec, hello_calls(codec, None));
    let empty: &[u8] = match codec {
      Codec::Cbor => &[0x80],
      Codec::Json => b"[]",
    };
    let frames = runtime.block_on(peer.call("bench/capture", empty, None));
    assert!(matches!(frames.as_slice(), [(2, RESULT, _)]));
    let caller = Self {
      api,
      codec,
      context: rx.try_recv().unwrap(),
      confirm: "ui/confirm".parse().unwrap(),
      notice: "ui/notice".parse().unwrap(),
      walk: "ui/walk".parse().unwrap(),
    };
    (peer, caller, registry)
  }

  async fn request(&self, peer: &mut Client, kind: u8) -> u64 {
    let Some(Ok(Message::Binary(bytes))) = peer.socket.next().await else {
      panic!("expected a callback")
    };
    let (stream, received, header, data) = split(&bytes);
    assert_eq!(received, kind);
    let method = if kind == CALL { &self.confirm } else { &self.notice };
    let fields: ciborium::Value = ciborium::from_reader(header).unwrap();
    assert!(fields.as_map().unwrap().contains(&(2.into(), method.as_str().into())));
    let args: &[u8] = match self.codec {
      Codec::Cbor => &[0x82, 7, 0x62, b'h', b'i'],
      Codec::Json => br#"["7","hi"]"#,
    };
    assert_eq!(data, args);
    stream
  }

  async fn answer(&self, peer: &mut Client, reply: Reply) {
    let id = self.request(peer, CALL).await;
    let data: &[u8] = match self.codec {
      Codec::Cbor => &[9],
      Codec::Json => br#""9""#,
    };
    let response = match reply {
      Reply::Result => frame(id, RESULT, &[], data),
      Reply::Error => frame(id, ERROR, &[0xa2, 6, 3, 7, 0x62, b'n', b'o'], data),
      Reply::Malformed => frame(id, RESULT, &[], &[0xff]),
      Reply::Local(_) => unreachable!(),
    };
    peer.send(response).await;
  }

  fn number(&self, n: u64) -> Value {
    match self.codec {
      Codec::Cbor => Value::Unsigned(n),
      Codec::Json => Value::Text(n.to_string()),
    }
  }

  async fn call(&self, reply: Reply) {
    let options = CallOptions::default();
    let (code, nx) = match self.api {
      Api::Generated => {
        let client = DialogClient::to(self.context.calling_session());
        let result = client.confirm(7, "hi".into(), options).await;
        if matches!(reply, Reply::Result) {
          assert_eq!(result, Ok(9));
          return;
        }
        let error = result.unwrap_err();
        if matches!(reply, Reply::Error) {
          assert_eq!((error.msg(), error.detail()), ("no", Some(&9)));
        }
        (error.code(), error.nx())
      }
      Api::Raw => {
        let args = vec![self.number(7), Value::Text("hi".into())];
        let result = self.context.call(&self.confirm, args, options).await;
        if matches!(reply, Reply::Result) {
          assert_eq!(result, Ok(self.number(9)));
          return;
        }
        let error = result.unwrap_err();
        if matches!(reply, Reply::Error) {
          assert_eq!((error.msg(), error.detail()), ("no", Some(&self.number(9))));
        }
        (error.code(), error.nx())
      }
    };
    let expected = match reply {
      Reply::Error => (StatusCode::InvalidArgument, false),
      Reply::Malformed => (StatusCode::Internal, false),
      Reply::Local(status) => (status, true),
      Reply::Result => unreachable!(),
    };
    assert_eq!((code, nx), expected);
  }

  async fn notify(&self, declared: bool) {
    match self.api {
      Api::Generated => {
        let client = DialogClient::to(self.context.calling_session());
        let result = client.notice(7, "hi".into()).await;
        if declared {
          assert!(result.unwrap());
        } else {
          assert!(matches!(result, Err(NotifyError::Unregistered)));
        }
      }
      Api::Raw => {
        let args = vec![self.number(7), Value::Text("hi".into())];
        assert_eq!(self.context.notify(&self.notice, args).await, Ok(declared));
      }
    }
  }

  async fn refused(&self) {
    let options = CallOptions::default();
    let code = match self.api {
      Api::Generated => {
        let client = DialogClient::to(self.context.calling_session());
        let deep = (0..15).fold(Chain { next: None }, |child, _| Chain {
          next: Some(Box::new(child)),
        });
        client.walk(deep, options).await.unwrap_err().code()
      }
      Api::Raw => {
        let deep = (0..15).fold(Value::Map(vec![]), |child, _| {
          Value::Map(vec![(Value::Text("next".into()), child)])
        });
        self.context.call(&self.walk, vec![deep], options).await.unwrap_err().code()
      }
    };
    assert_eq!(code, StatusCode::InvalidArgument);
  }

  async fn abandon(&self, peer: &mut Client) {
    let id = tokio::select! {
      () = self.call(Reply::Result) => panic!("call completed before the answer"),
      id = self.request(peer, CALL) => id,
    };
    let (stream, kind, _) = peer.next().await;
    assert_eq!((stream, kind), (id, CANCEL));
  }
}

pub(crate) fn proxy_loopback(c: &mut Criterion) {
  assert_eq!(
    manifest::render("bench", &Api::Raw.register()).unwrap(),
    manifest::render("bench", &Api::Generated.register()).unwrap()
  );
  for api in [Api::Raw, Api::Generated] {
    api.bench(c);
  }
}
