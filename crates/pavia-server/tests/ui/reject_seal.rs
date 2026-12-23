use pavia_server::__private::{Accepts, Context, Failure, Input, MethodEntry, Output, Settle, Yields};
use pavia_server::methods::{HandlerContext, HandlerError};
use pavia_server::proto::data::Value;

struct Local;

impl Settle<(), ()> for Local {
    fn into_result(self) -> Result<(), ()> {
        Ok(())
    }
}

impl Context for Local {
    fn from_context(_: HandlerContext) -> Self {
        Self
    }
}

impl Failure for Local {
    type Detail = ();

    fn declare<H>(entry: MethodEntry<H>) -> MethodEntry<H> {
        entry
    }

    fn into_handler_error(self) -> HandlerError<Value> {
        HandlerError::Closed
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
