use pavia_server::methods::HandlerError;
use pavia_server::service::{client, service};

struct Result<S, E>(S, E);

mod success {
    pub type Result<S, E> = std::result::Result<Option<S>, E>;
}

mod error {
    pub type Result<S, E> = std::result::Result<S, Option<E>>;
}

#[service]
trait Server {
    async fn local(&self) -> Result<u8, HandlerError>;
    async fn changed_success(&self) -> success::Result<u8, HandlerError>;
    async fn changed_error(&self) -> error::Result<u8, HandlerError>;
}

#[client]
trait Client {
    fn local() -> Result<u8, u16>;
    fn changed_success() -> success::Result<u8, u16>;
    fn changed_error() -> error::Result<u8, u16>;
}

fn main() {}
