use pavia_server::service::{client, service};

#[service]
trait Wrong {
    async fn late(&self, value: u8, #[pavia(context)] ctx: Context);
    async fn after(&self, #[pavia(yields)] a: A, #[pavia(context)] ctx: Context);
    async fn twice(&self, #[pavia(context)] a: A, #[pavia(context)] b: B);
    async fn args(&self, #[pavia(context, accepts)] a: A);
    async fn repeated(&self, #[pavia(accepts)] a: A, #[pavia(accepts)] b: B);
    async fn output(&self, #[pavia(yields)] y: Y) -> Result<String, Error>;
    async fn extra(&self, value: u8, #[pavia(yields)] y: Y);
}
#[client]
trait More {
    fn ctx(#[pavia(context)] a: A);
    fn repeated(#[pavia(yields)] a: A, #[pavia(yields)] b: B);
    fn output(#[pavia(yields)] y: Y) -> u64;
    fn late(n: u32, #[pavia(accepts)] a: A);
}

fn main() {}
