use pavia_server::service::{client, service};
use pavia_server::service as streams;

struct Yields;
struct Missing;

#[service]
trait Server {
    async fn fake(&self, #[pavia(yields)] stream: Yields);
    async fn reversed(&self, #[pavia(yields)] stream: streams::Accepts<u8>);
    async fn item(&self, #[pavia(yields)] stream: streams::Yields<Missing>);
}

#[client]
trait Client {
    fn fake(#[pavia(yields)] stream: Yields);
    fn reversed(#[pavia(yields)] stream: streams::Accepts<u8>);
    fn item(#[pavia(yields)] stream: streams::Yields<Missing>);
}

fn main() {}
