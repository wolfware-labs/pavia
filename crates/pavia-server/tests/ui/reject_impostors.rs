use pavia_server::service::{client, service};

struct HandlerContext;
struct Accepts;
struct Yields;
struct Result<T, E>(T, E);

#[service]
trait Fake {
    async fn ctx(&self, #[pavia(context)] ctx: HandlerContext);
    async fn read(&self, #[pavia(accepts)] src: Accepts);
    async fn fake(&self) -> Result<u8, pavia_server::methods::HandlerError>;
}
#[client]
trait FakeClientSide {
    fn write(#[pavia(yields)] sink: Yields);
    fn fake() -> Result<u8, String>;
}

fn main() {}
