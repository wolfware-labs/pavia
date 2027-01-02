use pavia_server::methods::HandlerContext;
use pavia_server::proto::session_id::SessionId;
use pavia_server::service::{CallingSession, NotifyTarget, Yields, client};
use pavia_server::sessions::CallOptions;

#[client]
trait Callback {
  fn confirm(text: String) -> bool;
  fn stream(#[pavia(yields)] items: Yields<u8>);
}

async fn invalid(context: HandlerContext, id: SessionId) {
  let client = CallbackClient::to(context.calling_session());
  client.confrm("hi".into(), CallOptions::default()).await;
  client.confirm(42, CallOptions::default()).await;
  client.confirm(CallOptions::default()).await;
  client.stream(CallOptions::default()).await;
  let _ = CallbackClient::to(id);
  let _ = CallingSession(&context);
}

async fn many<T: NotifyTarget>(proxy: CallbackProxy<T>) {
  proxy.confirm(String::new(), CallOptions::default()).await;
}

fn main() {}
