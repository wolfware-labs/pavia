use pavia_server::service::service;

#[service]
trait Wrong {
    async fn café(&self);
    #[pavia(rename = "bad/name")]
    async fn bad(&self);
    async fn generic<T>(&self, value: T);
    #[pavia(notify)]
    async fn value(&self) -> u64;
}

fn main() {}
