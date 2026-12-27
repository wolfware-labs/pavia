use pavia_server::service::Services;

struct Plain;

fn main() {
    Services::new().add(Plain).unwrap();
}
