use pavia_contract::Contract;

#[derive(Contract)]
#[pavia(open)]
struct Closed {
  value: u32,
}

#[derive(Contract)]
enum Choice {
  #[pavia(optional)]
  One,
}

#[derive(Contract)]
struct Wrapped(#[pavia(rename = "inner")] u32);

#[derive(Contract)]
struct Located {
  #[pavia(crate = "pavia_contract")]
  value: u32,
}

#[derive(Contract)]
enum Routed {
  #[pavia(crate = "pavia_contract")]
  One,
}

#[derive(Contract)]
struct Carried(#[pavia(crate = "pavia_contract")] u32);

#[derive(Contract)]
#[pavia(sorted)]
struct Unknown {
  value: u32,
}

#[derive(Contract)]
#[pavia(catch_all)]
struct Misplaced;

#[derive(Contract)]
struct Named {
  #[pavia(catch_all)]
  name: String,
}

#[derive(Contract)]
struct Tuple(#[pavia(catch_all)] String);

fn main() {}
