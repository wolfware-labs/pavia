use pavia_contract::schema::Type;
use pavia_contract::{Contract, ContractValue, TypeTable, ValueContext, ValueError, ValueModel};

pub struct CheckedItem(pub u32);

impl CheckedItem {
  fn check(&self) -> Result<(), ValueError> {
    match self.0 {
      0 => Err(ValueError::OutOfRange("item")),
      1 => Err(ValueError::TooDeep),
      2 => Err(ValueError::OverBudget),
      _ => Ok(()),
    }
  }
}

impl Contract for CheckedItem {
  fn name() -> String {
    u32::name()
  }

  fn contract_type(table: &mut TypeTable) -> Type {
    u32::contract_type(table)
  }
}

impl ContractValue for CheckedItem {
  fn read<M: ValueModel>(value: M::Value, context: &mut ValueContext<M>) -> Result<Self, ValueError> {
    let item = Self(context.read(value)?);
    item.check()?;
    Ok(item)
  }

  fn write<M: ValueModel>(&self, context: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
    self.check()?;
    context.write(&self.0)
  }
}
