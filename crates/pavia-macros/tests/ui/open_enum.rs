use pavia_contract::Contract;

#[derive(Contract)]
#[pavia(open)]
enum Missing {
  Idle,
}

#[derive(Contract)]
#[pavia(open)]
enum Reserved {
  Unknown,
}

#[derive(Contract)]
#[pavia(open)]
enum Raw {
  r#Unknown,
}

#[derive(Contract)]
#[pavia(open)]
enum Renamed {
  #[pavia(rename = "Unknown")]
  Other,
}

fn main() {}
