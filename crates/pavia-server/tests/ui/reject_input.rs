use pavia_server::service::{client, service};
use pavia_server::service as streams;

struct Accepts;
struct Missing;

#[service]
trait Server {
    async fn fake(&self, #[pavia(accepts)] stream: Accepts);
    async fn reversed(&self, #[pavia(accepts)] stream: streams::Yields<u8>);
    async fn item(&self, #[pavia(accepts)] stream: streams::Accepts<Missing>);
}

#[client]
trait Client {
    fn fake(#[pavia(accepts)] stream: Accepts);
    fn reversed(#[pavia(accepts)] stream: streams::Yields<u8>);
    fn item(#[pavia(accepts)] stream: streams::Accepts<Missing>);
}

fn main() {}
