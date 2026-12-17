use std::any::Any;

pub(super) fn panic_message(payload: &(dyn Any + Send)) -> &str {
  if let Some(text) = payload.downcast_ref::<&str>() {
    text
  } else if let Some(text) = payload.downcast_ref::<String>() {
    text
  } else {
    "the panic payload is not text"
  }
}
