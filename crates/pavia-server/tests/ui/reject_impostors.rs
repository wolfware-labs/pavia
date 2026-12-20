use pavia_server::service::{client, service};

struct HandlerContext;
struct Accepts;
struct Yields;

#[service]
trait Fake {
    async fn ctx(&self, #[pavia(context)] ctx: HandlerContext);
    async fn read(&self, #[pavia(accepts)] src: Accepts);
}
#[client]
trait FakeClientSide {
    fn write(#[pavia(yields)] sink: Yields);
}

fn main() {}
