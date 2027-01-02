#[derive(pavia_macros::ServiceError)]
struct Trouble;

fn main() {
  let _ = Trouble;
}
