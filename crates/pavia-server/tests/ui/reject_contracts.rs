use pavia_server::methods::HandlerError;
use pavia_server::service::client;

struct Missing;

#[client]
trait BadTypes {
    fn send(value: Missing);
    fn read() -> Result<(), HandlerError>;
}

fn main() {}
