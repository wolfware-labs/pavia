use pavia_server::methods::HandlerError;
use pavia_server::service::service;

#[service]
trait MissingError {
    async fn read(&self) -> Result<(), HandlerError<String>>;
    async fn plain(&self) -> Result<u8, String>;
}

fn main() {}
