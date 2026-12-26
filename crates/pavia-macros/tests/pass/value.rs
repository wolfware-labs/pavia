use pavia_contract::{Contract, ContractValue};

#[derive(Contract)]
struct Record<M, __PaviaModel, T>
where
  T: Clone,
{
  cx: M,
  value: __PaviaModel,
  r#type: T,
  next: Option<Box<Self>>,
}

#[derive(Contract)]
enum Event<Result, Option, Value> {
  Ok(Result),
  Err(Option, Value),
  Record { value: Result, cx: Value },
}

#[allow(non_upper_case_globals)]
mod constants {
  use super::Contract;

  const __PAVIA_SHAPE: u8 = 0;
  const value: u8 = 0;
  const cx: u8 = 1;
  const item: u8 = 2;
  const items: u8 = 3;
  const name: u8 = 4;
  const payload: u8 = 5;
  const inner: u8 = 6;
  const entries: u8 = 7;
  const key: u8 = 8;
  const table: u8 = 9;
  const optional: u8 = 10;

  #[derive(Contract)]
  struct Named<T> {
    value: T,
    #[pavia(optional)]
    item: Option<T>,
  }

  #[derive(Contract)]
  struct Alias(u32);

  #[derive(Contract)]
  struct Pair(u32, u32);

  #[derive(Contract)]
  #[pavia(open)]
  enum Open {
    Unit,
    Data(u32),
    #[pavia(catch_all)]
    Other(String),
  }
}

fn converted<T: ContractValue>() {}

fn main() {
  converted::<Record<u8, u16, u32>>();
  converted::<Event<u16, u32, u64>>();
}
