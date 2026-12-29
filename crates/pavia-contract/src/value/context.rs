use std::marker::PhantomData;

use super::shape::FieldSlot;
use super::{
  Choice, ContractValue, Extras, FieldValue, Keys, Node, OwnedForm, Reading, Record, Step, ValueError, ValueModel, Variant,
};

const MAP_ENTRY_OVERHEAD: usize = 64;

/// Limits shared by all conversions of one value, including transparent wrappers.
pub struct ValueContext<M> {
  remaining: usize,
  depth: usize,
  budget: usize,
  path: String,
  model: PhantomData<M>,
}

impl<M: ValueModel> ValueContext<M> {
  /// Limits conversion steps per path, nested containers and destination storage in bytes.
  #[must_use]
  pub fn new(steps: usize, depth: usize, budget: usize) -> Self {
    Self {
      remaining: steps,
      depth,
      budget,
      path: String::new(),
      model: PhantomData,
    }
  }

  /// Reads a child, counting this conversion even if it consumes no container.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::TooDeep`] at the step limit or propagates the errors listed
  /// by [`ContractValue::read`].
  pub fn read<T: ContractValue>(&mut self, value: M::Value) -> Result<T, ValueError> {
    self.nested(|cx| T::read(value, cx))
  }

  /// Writes a child, counting this conversion even if it produces no container.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::TooDeep`] at the step limit or propagates the errors listed
  /// by [`ContractValue::write`].
  pub fn write<T: ContractValue>(&mut self, value: &T) -> Result<M::Value, ValueError> {
    self.nested(|cx| value.write(cx))
  }

  /// The path from the root to a failed conversion, excluding the root marker.
  #[must_use]
  pub fn path(&self) -> &str {
    &self.path
  }

  /// Reads a list after charging for its destination storage.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] for a non-array, [`ValueError::TooDeep`] at the container limit,
  /// [`ValueError::OverBudget`] if storage cannot be reserved, or a model or item error.
  pub fn read_list<T: ContractValue>(&mut self, value: M::Value) -> Result<Vec<T>, ValueError> {
    self.container(|cx| {
      let items = OwnedForm::<M>::of_split(M::split(value)).list()?;
      let len = items.len();
      cx.charge(len, size_of::<T>())?;
      let mut values = Vec::new();
      values.try_reserve_exact(len).map_err(|_| ValueError::OverBudget)?;
      for (index, item) in items.into_iter().enumerate() {
        values.push(cx.index(index, |cx| cx.read(item))?);
      }
      Ok(values)
    })
  }

  /// Writes a list in order.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::TooDeep`] at the container limit or a model or item error.
  pub fn write_list<T: ContractValue>(&mut self, values: &[T]) -> Result<M::Value, ValueError> {
    self.container(|cx| {
      let items = values
        .iter()
        .enumerate()
        .map(|(index, item)| cx.index(index, |cx| cx.write(item)))
        .collect::<Result<_, _>>()?;
      M::join(Node::Array(items))
    })
  }

  /// Reads a map with text keys. `storage` computes the byte charge from the entry count
  /// and slot size before `allocate` reserves space. `insert` returns `Err(key)` on a repeat.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::Expected`] if the value is not a map or a key is not text,
  /// [`ValueError::DuplicateKey`] for a repeat, [`ValueError::TooDeep`] at the container limit,
  /// or [`ValueError::OverBudget`] if storage exceeds the budget. Propagates errors from the
  /// model, child conversions, `storage` and `allocate`.
  pub fn read_map<T: ContractValue, D>(
    &mut self,
    value: M::Value,
    storage: impl FnOnce(usize, usize) -> Result<usize, ValueError>,
    allocate: impl FnOnce(usize) -> Result<D, ValueError>,
    mut insert: impl FnMut(&mut D, String, T) -> Result<(), String>,
  ) -> Result<D, ValueError> {
    self.container(|cx| {
      let entries = OwnedForm::<M>::of_split(M::split(value)).map(Keys::Unique)?;
      let size = size_of::<(String, T)>()
        .checked_add(MAP_ENTRY_OVERHEAD)
        .ok_or(ValueError::OverBudget)?;
      cx.charge(1, storage(entries.len(), size)?)?;
      let mut map = allocate(entries.len())?;
      for entry in entries {
        let (key, item) = entry?;
        let value = cx.key(&key, |cx| cx.read(item))?;
        insert(&mut map, key, value).map_err(|key| super::shape::duplicate_key(&key))?;
      }
      Ok(map)
    })
  }

  /// Writes the distinct keys of a map in the supplied order.
  ///
  /// # Errors
  ///
  /// Returns [`ValueError::TooDeep`] at the container limit or a model or item error.
  pub fn write_map<'a, T: ContractValue>(
    &mut self,
    entries: impl IntoIterator<Item = (&'a String, &'a T)>,
  ) -> Result<M::Value, ValueError> {
    self.container(|cx| {
      let items = entries
        .into_iter()
        .map(|(key, value)| {
          let item = cx.key(key, |cx| cx.write(value))?;
          Ok((M::join(Node::Text(key.clone()))?, item))
        })
        .collect::<Result<_, ValueError>>()?;
      M::join(Node::Map(items))
    })
  }

  fn container<T>(&mut self, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    self.depth = self.depth.checked_sub(1).ok_or(ValueError::TooDeep)?;
    let result = convert(self);
    self.depth += 1;
    result
  }

  fn index<T>(&mut self, index: usize, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    convert(self).inspect_err(|_| self.path.insert_str(0, &Step::Index(index).to_string()))
  }

  fn field<T>(
    &mut self,
    name: &'static str,
    convert: impl FnOnce(&mut Self) -> Result<T, ValueError>,
  ) -> Result<T, ValueError> {
    convert(self).inspect_err(|_| self.path.insert_str(0, &Step::Field(name).to_string()))
  }

  fn key<T>(&mut self, key: &str, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    convert(self).inspect_err(|_| {
      self.path.insert_str(0, &Step::Key(key).to_string());
    })
  }

  pub(super) fn charge(&mut self, slots: usize, size: usize) -> Result<(), ValueError> {
    let bytes = slots.checked_mul(size).ok_or(ValueError::OverBudget)?;
    self.budget = self.budget.checked_sub(bytes).ok_or(ValueError::OverBudget)?;
    Ok(())
  }

  fn nested<T>(&mut self, convert: impl FnOnce(&mut Self) -> Result<T, ValueError>) -> Result<T, ValueError> {
    self.remaining = self.remaining.checked_sub(1).ok_or(ValueError::TooDeep)?;
    let result = convert(self);
    self.remaining += 1;
    result
  }
}

/// Reads one map in declaration order, ignoring undeclared fields.
///
/// # Errors
///
/// Returns [`ValueError::MissingField`] for a missing required field, the other errors of
/// [`OwnedForm::record`], [`ValueError::TooDeep`] at the container limit or the error from the model or `build`.
pub fn read_record<M: ValueModel, const N: usize, T>(
  cx: &mut ValueContext<M>,
  value: M::Value,
  table: &Record<N>,
  build: impl FnOnce(&mut FieldReader<'_, M, N>) -> Result<T, ValueError>,
) -> Result<T, ValueError> {
  cx.container(|cx| {
    let mut values = [const { None }; N];
    OwnedForm::<M>::of_split(M::split(value)).record(table, Keys::Sorted, Extras::Ignore, &mut values)?;
    build(&mut FieldReader { cx, table, values })
  })
}

/// Writes the fields in declaration order, omitting optional nulls.
///
/// # Errors
///
/// Returns [`ValueError::TooDeep`] at the container limit or the error from the model or `write`.
///
/// # Panics
///
/// Panics if `write` succeeds without writing every required field.
pub fn write_record<M: ValueModel, const N: usize>(
  cx: &mut ValueContext<M>,
  table: &Record<N>,
  write: impl FnOnce(&mut FieldWriter<'_, M, N>) -> Result<(), ValueError>,
) -> Result<M::Value, ValueError> {
  cx.container(|cx| {
    let mut fields = FieldWriter {
      cx,
      table,
      values: [const { None }; N],
    };
    write(&mut fields)?;
    let mut entries = Vec::with_capacity(N);
    for (field, item) in table.0.iter().zip(fields.values) {
      if let Some(item) = item {
        entries.push((M::join(Node::Text(field.name.to_owned()))?, item));
      } else {
        assert!(field.optional, "required field {} was not written", field.name);
      }
    }
    M::join(Node::Map(entries))
  })
}

/// Reads a normalized variant, counting a container only for a data variant.
///
/// # Errors
///
/// Returns the errors of [`OwnedForm::variant`], [`ValueError::TooDeep`] at the container limit,
/// or the error from the model or `build`.
pub fn read_variant<M: ValueModel, const N: usize, T>(
  cx: &mut ValueContext<M>,
  value: M::Value,
  table: &Choice<N>,
  build: impl FnOnce(Chosen<'_, M>) -> Result<T, ValueError>,
) -> Result<T, ValueError> {
  match OwnedForm::<M>::of_split(M::split(value)).variant(table, Reading::Normalized)? {
    Variant::Declared {
      index, payload: None, ..
    } => build(Chosen::Unit(index)),
    Variant::Declared {
      index,
      payload: Some(value),
      ..
    } => {
      let name = table.variants[index].name;
      cx.container(|cx| build(Chosen::Data(index, Payload { cx, name, value })))
    }
    Variant::Undeclared(name) => build(Chosen::CatchAll(name)),
  }
}

/// Writes the declared name of a unit variant.
///
/// # Errors
///
/// Propagates errors from [`ValueModel::join`].
///
/// # Panics
///
/// Panics if `index` does not identify a unit variant in `table`.
pub fn write_unit<M: ValueModel, const N: usize>(
  _cx: &mut ValueContext<M>,
  table: &Choice<N>,
  index: usize,
) -> Result<M::Value, ValueError> {
  let variant = &table.variants[index];
  assert!(!variant.data, "variant {} requires a payload", variant.name);
  M::join(Node::Text(variant.name.to_owned()))
}

/// Writes one data variant, adding its name to the path on a payload error.
///
/// # Errors
///
/// Returns [`ValueError::TooDeep`] at the container limit or the error from the model or `write`.
///
/// # Panics
///
/// Panics if `index` does not identify a data variant in `table`.
pub fn write_payload<M: ValueModel, const N: usize>(
  cx: &mut ValueContext<M>,
  table: &Choice<N>,
  index: usize,
  write: impl FnOnce(&mut ValueContext<M>) -> Result<M::Value, ValueError>,
) -> Result<M::Value, ValueError> {
  let variant = &table.variants[index];
  assert!(variant.data, "variant {} has no payload", variant.name);
  cx.container(|cx| {
    let value = cx.field(variant.name, write)?;
    M::join(Node::Map(vec![(M::join(Node::Text(variant.name.to_owned()))?, value)]))
  })
}

/// Refuses a catch-all, whose original payload is no longer available.
///
/// # Errors
///
/// Always returns [`ValueError::CatchAllNotEncodable`].
pub fn write_catch_all<M: ValueModel>(_cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
  Err(ValueError::CatchAllNotEncodable)
}

/// Reads exactly `N` tuple items in order.
///
/// # Errors
///
/// Returns the errors of [`OwnedForm::tuple`], [`ValueError::TooDeep`] at the container limit,
/// or the error from the model or `build`.
///
/// # Panics
///
/// Panics if `build` succeeds without reading all `N` items.
pub fn read_tuple<const N: usize, M: ValueModel, T>(
  cx: &mut ValueContext<M>,
  value: M::Value,
  build: impl FnOnce(&mut ItemReader<'_, M>) -> Result<T, ValueError>,
) -> Result<T, ValueError> {
  cx.container(|cx| {
    let items = OwnedForm::<M>::of_split(M::split(value)).tuple(N)?;
    let mut reader = ItemReader {
      cx,
      items: items.into_iter().enumerate(),
    };
    let result = build(&mut reader)?;
    assert_eq!(reader.items.len(), 0, "unread tuple items");
    Ok(result)
  })
}

/// Writes exactly `N` tuple items in order.
///
/// # Errors
///
/// Returns [`ValueError::TooDeep`] at the container limit or the error from the model or `write`.
///
/// # Panics
///
/// Panics if `write` succeeds with a different item count.
pub fn write_tuple<const N: usize, M: ValueModel>(
  cx: &mut ValueContext<M>,
  write: impl FnOnce(&mut ItemWriter<'_, M>) -> Result<(), ValueError>,
) -> Result<M::Value, ValueError> {
  cx.container(|cx| {
    let mut writer = ItemWriter {
      cx,
      items: Vec::with_capacity(N),
    };
    write(&mut writer)?;
    assert_eq!(writer.items.len(), N, "wrong number of tuple items");
    M::join(Node::Array(writer.items))
  })
}

/// Fields of a checked record, indexed in declaration order.
pub struct FieldReader<'a, M: ValueModel, const N: usize> {
  cx: &'a mut ValueContext<M>,
  table: &'a Record<N>,
  values: [FieldSlot<(String, M::Value)>; N],
}

impl<M: ValueModel, const N: usize> FieldReader<'_, M, N> {
  fn take(&mut self, index: usize) -> FieldValue<(String, M::Value)> {
    self.values[index]
      .take()
      .unwrap_or_else(|| panic!("field {} read twice", self.table.0[index].name))
  }

  /// Takes a required field, even if its type accepts null.
  ///
  /// # Errors
  ///
  /// Propagates errors from the child conversion.
  ///
  /// # Panics
  ///
  /// Panics if `index` is outside the table, the field is optional or the field was already read.
  pub fn required<T: ContractValue>(&mut self, index: usize) -> Result<T, ValueError> {
    let name = self.table.0[index].name;
    let FieldValue::Required((_, item)) = self.take(index) else {
      panic!("field {name} is optional. Use FieldReader::optional");
    };
    self.cx.field(name, |cx| cx.read(item))
  }

  /// Takes an optional field, using its default for absence or null.
  ///
  /// # Errors
  ///
  /// Propagates errors from the child conversion.
  ///
  /// # Panics
  ///
  /// Panics if `index` is outside the table or the field was already read.
  pub fn optional<T: ContractValue + Default>(&mut self, index: usize) -> Result<T, ValueError> {
    let name = self.table.0[index].name;
    let entry = match self.take(index) {
      FieldValue::Required(entry) => Some(entry),
      FieldValue::Optional(entry) => entry,
    };
    match entry {
      Some((_, item)) if !M::is_null(&item) => self.cx.field(name, |cx| cx.read(item)),
      _ => Ok(T::default()),
    }
  }
}

/// Collects fields for a record in declaration order.
pub struct FieldWriter<'a, M: ValueModel, const N: usize> {
  cx: &'a mut ValueContext<M>,
  table: &'a Record<N>,
  values: [Option<M::Value>; N],
}

impl<M: ValueModel, const N: usize> FieldWriter<'_, M, N> {
  /// Writes one field, omitting a null if the table marks it optional.
  ///
  /// # Errors
  ///
  /// Propagates errors from the child conversion.
  ///
  /// # Panics
  ///
  /// Panics if `index` is outside the table.
  pub fn put<T: ContractValue>(&mut self, index: usize, value: &T) -> Result<(), ValueError> {
    let field = &self.table.0[index];
    let item = self.cx.field(field.name, |cx| cx.write(value))?;
    self.values[index] = (!field.optional || !M::is_null(&item)).then_some(item);
    Ok(())
  }
}

/// A checked variant. Declared variants carry their index in the choice table.
pub enum Chosen<'a, M: ValueModel> {
  /// A declared name without a payload.
  Unit(usize),
  /// A declared name with its payload.
  Data(usize, Payload<'a, M>),
  /// An undeclared name admitted by an open enum.
  CatchAll(String),
}

/// A data variant's owned payload, read under the variant's name.
pub struct Payload<'a, M: ValueModel> {
  cx: &'a mut ValueContext<M>,
  name: &'static str,
  value: M::Value,
}

impl<M: ValueModel> Payload<'_, M> {
  /// Reads a single unnamed field.
  ///
  /// # Errors
  ///
  /// Propagates errors from [`ValueContext::read`].
  pub fn read<T: ContractValue>(self) -> Result<T, ValueError> {
    self.cx.field(self.name, |cx| cx.read(self.value))
  }

  /// Reads a variant with named fields.
  ///
  /// # Errors
  ///
  /// Propagates errors from [`read_record`].
  pub fn read_record<const N: usize, T>(
    self,
    table: &Record<N>,
    build: impl FnOnce(&mut FieldReader<'_, M, N>) -> Result<T, ValueError>,
  ) -> Result<T, ValueError> {
    self.cx.field(self.name, |cx| read_record(cx, self.value, table, build))
  }

  /// Reads a tuple variant.
  ///
  /// # Errors
  ///
  /// Propagates errors from [`read_tuple`].
  ///
  /// # Panics
  ///
  /// Panics if `build` succeeds without reading all `N` items.
  pub fn read_tuple<const N: usize, T>(
    self,
    build: impl FnOnce(&mut ItemReader<'_, M>) -> Result<T, ValueError>,
  ) -> Result<T, ValueError> {
    self.cx.field(self.name, |cx| read_tuple::<N, M, T>(cx, self.value, build))
  }
}

/// Reads tuple items in order, allowing each position to have its own type.
pub struct ItemReader<'a, M: ValueModel> {
  cx: &'a mut ValueContext<M>,
  items: std::iter::Enumerate<std::vec::IntoIter<M::Value>>,
}

impl<M: ValueModel> ItemReader<'_, M> {
  /// Reads the next item and adds its index to the path on failure.
  ///
  /// # Errors
  ///
  /// Propagates errors from the child conversion.
  ///
  /// # Panics
  ///
  /// Panics if all tuple items have already been read.
  pub fn read_next<T: ContractValue>(&mut self) -> Result<T, ValueError> {
    let (index, item) = self.items.next().expect("tuple has no more items");
    self.cx.index(index, |cx| cx.read(item))
  }
}

/// Writes tuple items in order.
pub struct ItemWriter<'a, M: ValueModel> {
  cx: &'a mut ValueContext<M>,
  items: Vec<M::Value>,
}

impl<M: ValueModel> ItemWriter<'_, M> {
  /// Writes the next item and adds its index to the path on failure.
  ///
  /// # Errors
  ///
  /// Propagates errors from the child conversion.
  pub fn put<T: ContractValue>(&mut self, value: &T) -> Result<(), ValueError> {
    let item = self.cx.index(self.items.len(), |cx| cx.write(value))?;
    self.items.push(item);
    Ok(())
  }
}
