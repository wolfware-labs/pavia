use std::sync::Arc;

use pavia_server::__private::{Batch, Handler, MethodEntry, register_client_method, register_server_method};
use pavia_server::manifest;
use pavia_server::methods::RegisterError;
use pavia_server::proto::data::Value;
use pavia_server::service::{Service, Services};

trait Greeting: Send + Sync + 'static {
  fn greet(&self) -> impl Future<Output = ()> + Send;
}

struct Greeter;

impl Greeting for Greeter {
  async fn greet(&self) {}
}

struct GreetingService<T>(Arc<T>);

impl<T: Greeting> GreetingService<T> {
  fn new(value: T) -> Self {
    Self(Arc::new(value))
  }
}

impl<T: Greeting> From<Arc<T>> for GreetingService<T> {
  fn from(value: Arc<T>) -> Self {
    Self(value)
  }
}

impl<T: Greeting> Service for GreetingService<T> {
  fn into_batch(self) -> Batch<'static> {
    let handler = Handler::new(0, move |_| {
      let this = Arc::clone(&self.0);
      async move {
        <T as Greeting>::greet(&*this).await;
        Value::Null
      }
    });
    Batch::Server(vec![("hello/greet", MethodEntry::call(handler))])
  }
}

struct CallbackClient;

impl Service for CallbackClient {
  fn into_batch(self) -> Batch<'static> {
    Batch::Client(vec![("hello/greet", MethodEntry::notify(()))])
  }
}

#[test]
fn companions_share_a_name_across_sides_and_accept_owned_or_shared_state() {
  let shared = Arc::new(Greeter);
  let from = GreetingService::from(Arc::clone(&shared));
  assert!(Arc::ptr_eq(&shared, &from.0));
  let service: GreetingService<_> = shared.into();
  for companion in [GreetingService::new(Greeter), from, service] {
    let mut services = Services::new();
    services.add(companion).unwrap().add(CallbackClient).unwrap();
    let manifest = manifest::manifest("app", &services).unwrap();
    let [hello] = manifest.services() else { panic!() };
    assert_eq!(hello.server_methods().len(), 1);
    assert_eq!(hello.client_methods().len(), 1);
  }
}

fn call() -> MethodEntry<Handler> {
  MethodEntry::call(Handler::new(0, |_| async { Value::Null }))
}

struct Declarations(Batch<'static>);

impl Service for Declarations {
  fn into_batch(self) -> Batch<'static> {
    self.0
  }
}

fn rejected(batch: Batch<'static>) -> RegisterError {
  let mut services = Services::new();
  register_server_method(&mut services, "hello/manual", call().idempotent()).unwrap();
  register_client_method(&mut services, "hello/manual", MethodEntry::notify(())).unwrap();
  let before = manifest::render("app", &services).unwrap();
  let error = services.add(Declarations(batch)).unwrap_err();
  assert_eq!(manifest::render("app", &services).unwrap(), before);
  error
}

#[test]
fn duplicate_in_a_batch_or_against_a_manual_method_leaves_both_sides_unchanged() {
  for duplicate in ["hello/one", "hello/manual"] {
    let names = ["hello/one", "hello/two", duplicate];
    for batch in [
      Batch::Server(names.map(|name| (name, call())).into()),
      Batch::Client(names.map(|name| (name, MethodEntry::call(()))).into()),
    ] {
      assert_eq!(rejected(batch), RegisterError::Duplicate(duplicate.parse().unwrap()));
    }
  }
}

#[test]
fn invalid_signatures_leave_both_sides_unchanged() {
  for batch in [
    Batch::Server(vec![("hello/one", call()), ("hello/two", call().param::<bool>("extra"))]),
    Batch::Client(vec![
      ("hello/one", MethodEntry::call(())),
      ("hello/two", MethodEntry::notify(()).returns::<bool>()),
    ]),
  ] {
    assert!(matches!(rejected(batch), RegisterError::Signatures(_)));
  }
}

#[test]
fn invalid_names_leave_both_sides_unchanged() {
  for batch in [
    Batch::Server(vec![("hello/one", call()), ("bad", call())]),
    Batch::Client(vec![("hello/one", MethodEntry::call(())), ("bad", MethodEntry::call(()))]),
  ] {
    assert!(matches!(rejected(batch), RegisterError::InvalidName(_)));
  }
}
