use pavia_server::methods::HandlerContext;
use pavia_server::service::{NotifyError, NotifyTarget, client};
use pavia_server::sessions::{CallError, CallOptions};

type __PaviaTarget = String;

#[client(rename = "callback")]
trait Callback {
  fn confirm(options: __PaviaTarget) -> bool;
  fn number(input: u64) -> Result<u64, u64>;
  #[pavia(notify, rename = "systemNotice")]
  fn system_notice(text: String);
}

fn send<T: Send>(_: T) {}

async fn handler(context: HandlerContext) {
  let proxy = CallbackClient::to(context.calling_session());
  let _: Result<bool, CallError> = proxy.confirm("hi".into(), CallOptions::default()).await;
  let _: Result<u64, CallError<u64>> = proxy.number(7, CallOptions::default()).await;
  let _: Result<bool, NotifyError> = proxy.system_notice("hi".into()).await;
}

async fn notice<T: NotifyTarget>(proxy: CallbackProxy<T>) -> Result<T::Sent, NotifyError> {
  proxy.system_notice("hi".into()).await
}

fn main() {
  send(|context: HandlerContext| send(handler(context)));
}
