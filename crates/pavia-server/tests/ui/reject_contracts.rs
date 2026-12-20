use pavia_server::service::{client, service};

use pavia_server::methods::HandlerError;
struct Missing;

#[service]
trait MissingError {
    async fn read(&self) -> Result<(), HandlerError<String>>;
    async fn g(&self) -> Result<u8, String>;
}
#[client]
trait BadTypes {
    fn send(value: Missing);
    fn read() -> Result<(), HandlerError>;
}

fn main() {}
