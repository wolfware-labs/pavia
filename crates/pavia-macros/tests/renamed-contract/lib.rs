#[derive(contracts::Contract)]
pub struct Message;

#[derive(contracts::Contract)]
pub struct Page {
  pub count: u32,
  #[pavia(optional)]
  pub next: Option<String>,
}

#[derive(contracts::Contract)]
pub struct Pair(pub u32, pub String);

#[derive(contracts::Contract)]
#[pavia(open)]
pub enum Event {
  Empty,
  Text(String),
  Pair(u32, u32),
  Moved {
    from: u32,
    to: u32,
  },
  #[pavia(catch_all)]
  Other(String),
}
