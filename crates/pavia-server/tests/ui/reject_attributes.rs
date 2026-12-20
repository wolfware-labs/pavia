use pavia_server::service::{client, service};

#[service]
trait Wrong {
    #[pavia(authorization = "admin")]
    async fn policy(&self);
    #[pavia(optional)]
    async fn optional(&self);
    #[pavia(rename = "bad/name")]
    async fn bad(&self);
    #[pavia(idempotent, idempotent)]
    async fn twice(&self);
    #[cfg(any())]
    async fn conditional(&self);
    async fn conditional_arg(&self, #[cfg_attr(any(), allow(unused))] arg: u8);
    #[doc = concat!("one", "two")]
    async fn computed(&self);
    #[pavia(docs)]
    #[pavia(docs)]
    async fn repeated(&self);
}
#[client]
trait More {
    #[cfg_attr(any(), allow(unused))]
    fn flag();
    fn arg(#[cfg(any())] n: u8);
    #[pavia(notify, notify)]
    fn twice();
    #[pavia(autherize)]
    fn policy();
    #[deprecated]
    fn old();
    fn wrong(#[pavia(rename = "n")] arg: u32);
}

fn main() {}
