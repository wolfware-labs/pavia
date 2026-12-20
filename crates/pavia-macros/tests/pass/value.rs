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

fn converted<T: ContractValue>() {}

fn main() {
  converted::<Record<u8, u16, u32>>();
  converted::<Event<u16, u32, u64>>();
}
