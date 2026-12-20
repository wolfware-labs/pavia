use pavia_server::service::{client, service};

#[service]
trait Wrong {
    fn sync(&self);
    async fn owned(self);
    async fn mutable(&mut self);
    async fn typed(self: &Self);
    async fn generic<T>(&self, value: T);
    async fn default(&self) {}
    async fn pattern(&self, (a, b): (u8, u8));
    async fn future(&self) -> impl Future<Output = ()>;
}
#[client]
trait Callback {
    async fn delayed();
    fn receiver(&self);
    fn borrowed(text: &str);
    fn unnamed(_: u8);
    fn duplicate(a: u8, a: u8);
    fn result() -> Result<String>;
    fn wildcard(value: impl Send);
    fn bytes(value: pavia_server::proto::data::Value);
}
#[service]
trait More {
    async fn wrong(&self, mut n: u64);
    async fn unknown(&self, x: u64) -> Result<u64>;
    async fn bytes(&self, value: pavia_server::proto::data::Value);
    async fn broken(&self) where Self: Copy;
    async unsafe fn unchecked(&self);
}

fn main() {}
