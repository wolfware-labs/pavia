use pavia_contract::Contract;

mod facade {
  pub use pavia_contract as contract;
}

#[derive(Contract)]
#[pavia(crate = "facade::contract")]
struct Relayed {
  text: String,
  #[pavia(optional)]
  note: Option<String>,
}

fn main() {
  let mut table = facade::contract::TypeTable::new();
  table.add::<Relayed>();
}
