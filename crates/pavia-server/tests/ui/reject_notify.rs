use pavia_server::service::{client, service};

#[service]
trait Notices {
    #[pavia(notify)]
    async fn explicit(&self) -> ();
    #[pavia(notify)]
    async fn value(&self) -> u64;
    #[pavia(notify)]
    async fn fallible(&self) -> Result<(), String>;
    #[pavia(notify)]
    async fn input(&self, #[pavia(accepts)] stream: Accepts<u64>);
    #[pavia(notify)]
    async fn output(&self, #[pavia(yields)] stream: Yields<u64>);
    #[pavia(notify, idempotent)]
    async fn retry(&self);
}
#[client]
trait More {
    #[pavia(notify)]
    fn fallible() -> Result<(), String>;
    #[pavia(notify)]
    fn output(#[pavia(yields)] stream: Yields<u64>);
    #[pavia(idempotent, notify)]
    fn retry();
}

fn main() {}
