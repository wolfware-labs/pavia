use pavia_contract::{Contract, TypeTable, schema::Type};

struct SchemaOnly;

impl Contract for SchemaOnly {
  fn name() -> String {
    String::from("SchemaOnly")
  }

  fn contract_type(table: &mut TypeTable) -> Type {
    table.add::<String>()
  }
}

#[derive(Contract)]
struct Message {
  text: SchemaOnly,
}

fn main() {}
