use std::sync::Arc;

use pavia_server::service::{Services, client, service};

type __PaviaArgs = String;
type __PaviaService = u32;

#[service(rename = "nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn")]
trait AtLimit {
  async fn ping(&self);
}

#[service(rename = "auth")]
trait Auth {
  async fn register(&self, name: String) -> bool;
  async fn ping(&self);
  async fn many(&self, a: __PaviaArgs, b: __PaviaService, c: u8, d: u8, e: u8, f: u8, g: u8, h: u8, i: u8);
}

struct Account;

impl Auth for Account {
  async fn register(&self, name: String) -> bool {
    !name.is_empty()
  }
  async fn ping(&self) {}
  async fn many(&self, _: String, _: u32, _: u8, _: u8, _: u8, _: u8, _: u8, _: u8, _: u8) {}
}

trait Shadow {
  fn register(&self);
}

impl Shadow for Account {
  fn register(&self) {}
}

#[client(crate = "::pavia_server", rename = "auth")]
trait Notice {
  fn confirm(name: String) -> bool;
}

fn main() {
  let shared = Arc::new(Account);
  let service: AuthService<_> = shared.clone().into();
  for auth in [service, AuthService::from(shared), AuthService::new(Account)] {
    Services::new().add(auth).unwrap().add(NoticeClient).unwrap();
  }
}
