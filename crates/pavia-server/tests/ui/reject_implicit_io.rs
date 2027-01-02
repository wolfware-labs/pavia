use pavia_server::contract::Contract;
use pavia_server::service::ServiceError;
use pavia_server::methods::HandlerError;

#[derive(Contract, ServiceError)]
enum SendError {
    #[service_error(status = NOT_FOUND, msg = "missing")]
    Missing,
}

fn load() -> std::io::Result<()> {
    Ok(())
}

fn declared() -> Result<(), SendError> {
    load()?;
    Ok(())
}

fn mixed() -> Result<(), HandlerError<SendError>> {
    load()?;
    Ok(())
}

fn main() {}
