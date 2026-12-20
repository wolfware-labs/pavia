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
  rejected_by(&mut services, batch)
}

fn rejected_by(services: &mut Services, batch: Batch<'static>) -> RegisterError {
  let before = manifest::render("app", services).unwrap();
  let error = services.add(Declarations(batch)).unwrap_err();
  assert_eq!(manifest::render("app", services).unwrap(), before);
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

mod other {
  #[derive(pavia_contract::Contract)]
  pub struct Shared(pub ());
}

#[derive(pavia_contract::Contract)]
struct Shared(u64);

#[test]
fn rejects_conflicting_server_types_in_one_batch() {
  let batch = Batch::Server(vec![
    ("hello/a", call().returns::<Shared>()),
    ("hello/b", call().returns::<other::Shared>()),
  ]);
  assert!(matches!(rejected(batch), RegisterError::Types(_)));
}

#[test]
fn rejects_conflicting_client_types_in_one_batch() {
  let batch = Batch::Client(vec![
    ("hello/a", MethodEntry::call(()).returns::<Shared>()),
    ("hello/b", MethodEntry::call(()).returns::<other::Shared>()),
  ]);
  assert!(matches!(rejected(batch), RegisterError::Types(_)));
}

#[test]
fn rejects_types_conflicting_with_a_previous_registration_on_either_side() {
  let server = || Batch::Server(vec![("hello/a", call().returns::<Shared>())]);
  let client = || Batch::Client(vec![("hello/b", MethodEntry::call(()).returns::<other::Shared>())]);
  for (first, second) in [(server(), client()), (client(), server())] {
    let mut services = Services::new();
    services.add(Declarations(first)).unwrap();
    assert!(matches!(rejected_by(&mut services, second), RegisterError::Types(_)));
  }
}

fn batches(names: [&'static str; 2]) -> [Batch<'static>; 2] {
  [
    Batch::Server(names.map(|name| (name, call())).into()),
    Batch::Client(names.map(|name| (name, MethodEntry::call(()))).into()),
  ]
}

#[test]
fn reports_invalid_names_and_duplicates_in_batch_order() {
  for batch in batches(["bad", "hello/manual"]) {
    assert!(matches!(rejected(batch), RegisterError::InvalidName(_)));
  }
  for batch in batches(["hello/manual", "bad"]) {
    assert_eq!(rejected(batch), RegisterError::Duplicate("hello/manual".parse().unwrap()));
  }
}

#[test]
fn reports_bad_signatures_before_later_duplicates() {
  for batch in [
    Batch::Server(vec![("hello/a", call().param::<bool>("extra")), ("hello/manual", call())]),
    Batch::Client(vec![
      ("hello/a", MethodEntry::notify(()).returns::<bool>()),
      ("hello/manual", MethodEntry::notify(())),
    ]),
  ] {
    assert!(matches!(rejected(batch), RegisterError::Signatures(_)));
  }
}

fn batches_with_conflicting_entry(later: &'static str) -> [Batch<'static>; 2] {
  [
    Batch::Server(vec![
      ("hello/a", call().returns::<Shared>().error::<other::Shared>()),
      (later, call()),
    ]),
    Batch::Client(vec![
      ("hello/a", MethodEntry::call(()).returns::<Shared>().error::<other::Shared>()),
      (later, MethodEntry::call(())),
    ]),
  ]
}

#[test]
fn reports_an_entry_type_conflict_before_a_later_invalid_name() {
  for batch in batches_with_conflicting_entry("bad") {
    assert!(matches!(rejected(batch), RegisterError::Types(_)));
  }
}

#[test]
fn reports_an_entry_type_conflict_before_a_later_duplicate() {
  for batch in batches_with_conflicting_entry("hello/manual") {
    assert!(matches!(rejected(batch), RegisterError::Types(_)));
  }
}

#[test]
fn checks_names_before_cross_entry_type_conflicts() {
  for batch in [
    Batch::Server(vec![
      ("hello/a", call().returns::<Shared>()),
      ("hello/b", call().returns::<other::Shared>()),
      ("bad", call()),
    ]),
    Batch::Client(vec![
      ("hello/a", MethodEntry::call(()).returns::<Shared>()),
      ("hello/b", MethodEntry::call(()).returns::<other::Shared>()),
      ("bad", MethodEntry::call(())),
    ]),
  ] {
    assert!(matches!(rejected(batch), RegisterError::InvalidName(_)));
  }
}

#[test]
fn reports_a_staged_duplicate_before_its_invalid_signature() {
  let name = "hello/one";
  for batch in [
    Batch::Server(vec![(name, call()), (name, call().param::<bool>("extra"))]),
    Batch::Client(vec![
      (name, MethodEntry::notify(())),
      (name, MethodEntry::notify(()).returns::<bool>()),
    ]),
  ] {
    assert_eq!(rejected(batch), RegisterError::Duplicate(name.parse().unwrap()));
  }
}

#[test]
fn rechecks_a_bad_manual_signature_on_each_add() {
  let mut services = Services::new();
  register_server_method(&mut services, "hello/manual", call().param::<bool>("extra")).unwrap();
  for batch in batches(["hello/one", "hello/two"]) {
    let RegisterError::Signatures(errors) = services.add(Declarations(batch)).unwrap_err() else {
      panic!("expected the manual signature error");
    };
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].method().as_str(), "hello/manual");
    assert_eq!(
      errors[0].problem(),
      &manifest::Problem::ParamCount { declared: 1, handler: 0 }
    );
  }
}

#[test]
fn reports_the_first_of_two_registered_names() {
  let mut services = Services::new();
  let names = ["hello/a", "hello/b"];
  for batch in batches(names) {
    services.add(Declarations(batch)).unwrap();
  }
  for order in [names, [names[1], names[0]]] {
    for batch in batches(order) {
      assert_eq!(
        rejected_by(&mut services, batch),
        RegisterError::Duplicate(order[0].parse().unwrap())
      );
    }
  }
}
