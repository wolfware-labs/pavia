use pavia_server::contract::Contract;
use pavia_server::service::ServiceError;

#[derive(Contract, ServiceError)]
enum SendError {
  #[service_error(status = NOT_FOUND, msg = "missing")]
  Missing,
  #[service_error(status = INVALID_ARGUMENT, msg = "{name} has limit {max}")]
  Invalid { name: String, max: u32 },
}

impl From<std::io::Error> for SendError {
  fn from(_: std::io::Error) -> Self {
    Self::Missing
  }
}

fn mixed() -> Result<(), pavia_server::methods::HandlerError<SendError>> {
  std::io::Result::<()>::Ok(()).map_err(SendError::from)?;
  Err(SendError::Invalid { name: "body".into(), max: 128 }.into())
}

fn main() {
  assert!(mixed().is_err());
}
