use pavia_server::service::{client, service};

#[service]
trait Shop {
    async fn café(&self);
}

#[client]
trait Menu {
    fn f(café: u8);
}

fn main() {}
