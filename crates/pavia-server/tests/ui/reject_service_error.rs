use pavia_server::contract::Contract;
use pavia_server::service::ServiceError;

#[derive(Contract, ServiceError)]
enum MissingStatus {
    #[service_error(msg = "missing")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum MissingMessage {
    #[service_error(status = NOT_FOUND)]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Success {
    #[service_error(status = OK, msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Numeric {
    #[service_error(status = 5, msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Qualified {
    #[service_error(status = ErrorStatus::NOT_FOUND, msg = "error")]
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
    #[service_error(status = INTERNAL, status = NOT_FOUND, msg = "error")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum DuplicateMessage {
    #[service_error(msg = "a", msg = "b")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum UnknownField {
    #[service_error(status = INVALID_ARGUMENT, msg = "{bad}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Position {
    #[service_error(status = INVALID_ARGUMENT, msg = "{0}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Empty {
    #[service_error(status = INVALID_ARGUMENT, msg = "{}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Specifier {
    #[service_error(status = INVALID_ARGUMENT, msg = "{max:?}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Access {
    #[service_error(status = INVALID_ARGUMENT, msg = "{max.len()}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Raw {
    #[service_error(status = INVALID_ARGUMENT, msg = "{r#type}")]
    Bad { r#type: u32 },
}

#[derive(Contract, ServiceError)]
enum Renamed {
    #[service_error(status = INVALID_ARGUMENT, msg = "{limit}")]
    Bad { #[pavia(rename = "limit")] max: u32 },
}

#[derive(Contract, ServiceError)]
enum Opening {
    #[service_error(status = INVALID_ARGUMENT, msg = "{max")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Closing {
    #[service_error(status = INVALID_ARGUMENT, msg = "max}")]
    Bad { max: u32 },
}

#[derive(Contract, ServiceError)]
enum Unit {
    #[service_error(status = INVALID_ARGUMENT, msg = "{max}")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum Tuple {
    #[service_error(status = INVALID_ARGUMENT, msg = "{max}")]
    Bad(u32),
}

#[derive(Contract, ServiceError)]
enum NotDisplay {
    #[service_error(status = INVALID_ARGUMENT, msg = "{items}")]
    Bad { items: Vec<String> },
}

#[derive(Contract, ServiceError)]
enum UnknownStatus {
    #[service_error(status = NOT_THERE, msg = "error")]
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
    #[service_error(status = INTERNAL, msg = "error")]
    Bad,
    #[pavia(catch_all)]
    #[service_error(status = INTERNAL, msg = "other")]
    Other(String),
}

#[derive(Contract, ServiceError)]
enum Inner {
    #[service_error(status = INTERNAL, msg = "bad")]
    Bad(#[service_error(from)] String),
}

#[derive(Contract, ServiceError)]
#[service_error(sever = "relay")]
enum UnknownEnumKey {
    #[service_error(status = NOT_FOUND, msg = "missing")]
    Bad,
}

#[derive(Contract, ServiceError)]
#[service_error(server = "relay", server = "relay")]
enum DuplicateServer {
    #[service_error(status = NOT_FOUND, msg = "missing")]
    Bad,
}

#[derive(Contract, ServiceError)]
#[service_error(server = relay)]
enum UnquotedServer {
    #[service_error(status = NOT_FOUND, msg = "missing")]
    Bad,
}

#[derive(Contract, ServiceError)]
enum ConversionFunction {
    #[service_error(status = try_from, msg = "missing")]
    Bad,
}

fn main() {}
