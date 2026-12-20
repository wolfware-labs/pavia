use pavia_server::contract::Contract;
use pavia_server::service::ServiceError;

#[derive(Contract, ServiceError)]
enum MissingStatus {
    #[service_error(msg = "missing")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum MissingMessage {
    #[service_error(status = NotFound)]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Success {
    #[service_error(status = Ok, msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Numeric {
    #[service_error(status = 5, msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Qualified {
    #[service_error(status = StatusCode::NotFound, msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Expression {
    #[service_error(status = 1 + 2, msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Computed {
    #[service_error(status = status(), msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Conversion {
    #[service_error(from = "std::io::Error", msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Duplicate {
    #[service_error(status = Internal, status = NotFound, msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum DuplicateMessage {
    #[service_error(msg = "a", msg = "b")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum UnknownField {
    #[service_error(status = InvalidArgument, msg = "{bad}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Position {
    #[service_error(status = InvalidArgument, msg = "{0}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Empty {
    #[service_error(status = InvalidArgument, msg = "{}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Specifier {
    #[service_error(status = InvalidArgument, msg = "{max:?}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Access {
    #[service_error(status = InvalidArgument, msg = "{max.len()}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Raw {
    #[service_error(status = InvalidArgument, msg = "{r#type}")]
    Bad { r#type: u32 },
}

#[derive(Contract, ServiceError)]
enum Renamed {
    #[service_error(status = InvalidArgument, msg = "{limit}")]
    Bad { #[pavia(rename = "limit")] max: u32 },
}

#[derive(Contract, ServiceError)]
enum Opening {
    #[service_error(status = InvalidArgument, msg = "{max")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Closing {
    #[service_error(status = InvalidArgument, msg = "max}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Unit {
    #[service_error(status = InvalidArgument, msg = "{max}")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Tuple {
    #[service_error(status = InvalidArgument, msg = "{max}")]
    Bad(u32),
}

#[derive(Contract, ServiceError)]
enum NotDisplay {
    #[service_error(status = InvalidArgument, msg = "{items}")]
    Bad { items: Vec<String> },
}

#[derive(Contract, ServiceError)]
enum UnknownStatus {
    #[service_error(status = Wrong, msg = "error")]
    Bad,
}

#[derive(ServiceError)]
struct NotAnEnum;

#[derive(ServiceError)]
enum Generic<T> {
    Bad(T),
}

#[derive(Contract, ServiceError)]
#[pavia(open)]
enum Open {
    #[service_error(status = Internal, msg = "error")]
    Bad,
    #[pavia(catch_all)]
    #[service_error(status = Internal, msg = "other")]
    Other(String),
}

#[derive(Contract, ServiceError)]
enum Inner {
    #[service_error(status = Internal, msg = "bad")]
    Bad(#[service_error(from)] String),
}

fn main() {}
