use pavia_server::service::{client, service};

#[service]
trait Mirror {
    async fn other(&self, value: Self);
    async fn copy(&self) -> Self;
    async fn read(&self) -> Result<Self, pavia_server::methods::HandlerError>;
    async fn many(&self, values: Vec<Self>);
    async fn pair(&self) -> (u32, Self);
    async fn stream(&self, #[pavia(yields)] out: pavia_server::service::Yields<Self>);
}

#[client]
trait Callback {
    fn get() -> Result<u8, Self>;
    fn named(value: Self::Value);
    fn alias() -> Self::Result<u8, String>;
}

fn main() {}
