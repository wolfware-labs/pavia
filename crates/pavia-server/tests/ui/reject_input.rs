use pavia_server::service::{client, service};
use pavia_server::service as streams;

struct Accepts;
struct Missing;

#[service]
trait Server {
    async fn fake(&self, #[pavia(accepts)] stream: Accepts);
    async fn item(&self, #[pavia(accepts)] stream: streams::Accepts<Missing>);
}

#[client]
trait Client {
    fn fake(#[pavia(accepts)] stream: Accepts);
    fn item(#[pavia(accepts)] stream: streams::Accepts<Missing>);
}

fn main() {}
