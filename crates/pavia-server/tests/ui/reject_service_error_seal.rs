use pavia_server::__private::{Accepts, Context, Input, Output, Yields};
use pavia_server::contract::Contract;
use pavia_server::methods::{HandlerContext, StatusError};
use pavia_server::proto::error::ErrorStatus;
use pavia_server::proto::registry::StatusCode;
use pavia_server::service::ServiceError;

#[derive(Contract)]
struct Local;

impl ServiceError for Local {
    fn into_status(self) -> StatusError<Self> {
        StatusError::new(ErrorStatus::try_from(StatusCode::NotFound).unwrap(), "missing").with_detail(self)
    }
}

impl Context for Local {
    fn from_context(_: HandlerContext) -> Self {
        Self
    }
}

impl Input for Local {
    type Item = u8;

    fn from_stream(_: Accepts) -> Self {
        Self
    }
}

impl Output for Local {
    type Item = u8;

    fn from_stream(_: Yields) -> Self {
        Self
    }
}

fn main() {}
