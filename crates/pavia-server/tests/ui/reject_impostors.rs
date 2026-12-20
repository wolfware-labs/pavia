use pavia_server::service::{client, service};

struct Accepts;
struct Yields;

#[service]
trait Fake {
    async fn read(&self, #[pavia(accepts)] src: Accepts);
}
#[client]
trait FakeClientSide {
    fn write(#[pavia(yields)] sink: Yields);
}

fn main() {}
