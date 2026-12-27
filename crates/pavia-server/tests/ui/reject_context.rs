use pavia_server::service::service;

struct HandlerContext;

#[service]
trait Fake {
    async fn ctx(&self, #[pavia(context)] ctx: HandlerContext);
}

fn main() {}
