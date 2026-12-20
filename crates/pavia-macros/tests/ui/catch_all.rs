use pavia_contract::Contract;

#[derive(Contract)]
enum Closed {
  #[pavia(catch_all)]
  Other(String),
}

#[derive(Contract)]
#[pavia(open)]
enum Twice {
  #[pavia(catch_all)]
  First(String),
  #[pavia(catch_all)]
  Second(String),
}

#[derive(Contract)]
#[pavia(open)]
enum Unit {
  #[pavia(catch_all)]
  Other,
}

#[derive(Contract)]
#[pavia(open)]
enum Named {
  #[pavia(catch_all)]
  Other { name: String },
}

#[derive(Contract)]
#[pavia(open)]
enum Pair {
  #[pavia(catch_all)]
  Other(String, String),
}

#[derive(Contract)]
#[pavia(open)]
enum Wrong {
  #[pavia(catch_all)]
  Other(u32),
}

#[derive(Contract)]
#[pavia(open)]
enum Renamed {
  #[pavia(catch_all, rename = "Other")]
  Unknown(String),
}

#[derive(Contract)]
#[pavia(open)]
enum Field {
  #[pavia(catch_all)]
  Unknown(#[pavia(optional)] String),
}

fn main() {}
