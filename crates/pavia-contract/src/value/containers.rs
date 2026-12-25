use std::collections::{BTreeMap, HashMap, btree_map, hash_map};
use std::hash::BuildHasher;

use crate::{ContractValue, Node, OptionValue, ValueContext, ValueError, ValueModel};

#[cfg(test)]
mod tests;

const MAP_ENTRY_OVERHEAD: usize = 64;

impl<T: ContractValue + OptionValue> ContractValue for Option<T> {
  fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
    if M::is_null(&value) {
      Ok(None)
    } else {
      cx.read(value).map(Some)
    }
  }

  fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
    match self {
      Some(value) => cx.write(value),
      None => M::join(Node::Null),
    }
  }
}

impl<T: ContractValue> ContractValue for Box<T> {
  fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
    cx.charge(1, size_of::<T>())?;
    cx.read(value).map(Box::new)
  }

  fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
    cx.write(self.as_ref())
  }
}

impl<T: ContractValue> ContractValue for Vec<T> {
  fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
    cx.container(|cx| {
      let Node::Array(items) = M::split(value)? else {
        return Err(ValueError::Expected("an array"));
      };
      cx.charge(items.len(), size_of::<T>())?;
      let mut values = Vec::new();
      values.try_reserve_exact(items.len()).map_err(|_| ValueError::OverBudget)?;
      for (index, item) in items.into_iter().enumerate() {
        values.push(cx.index(index, |cx| cx.read(item))?);
      }
      Ok(values)
    })
  }

  fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
    cx.container(|cx| {
      let items = self
        .iter()
        .enumerate()
        .map(|(index, item)| cx.index(index, |cx| cx.write(item)))
        .collect::<Result<_, _>>()?;
      M::join(Node::Array(items))
    })
  }
}

fn read_map<M: ValueModel, T: ContractValue, D>(
  value: M::Value,
  cx: &mut ValueContext<M>,
  allocate: impl FnOnce(&mut ValueContext<M>, usize, usize) -> Result<D, ValueError>,
  insert: impl Fn(&mut D, String, T) -> Result<(), ValueError>,
) -> Result<D, ValueError> {
  cx.container(|cx| {
    let Node::Map(entries) = M::split(value)? else {
      return Err(ValueError::Expected("a map"));
    };
    let size = size_of::<(String, T)>()
      .checked_add(MAP_ENTRY_OVERHEAD)
      .ok_or(ValueError::OverBudget)?;
    let mut map = allocate(cx, entries.len(), size)?;
    for (key, item) in entries {
      let Node::Text(key) = M::split(key)? else {
        return Err(ValueError::Expected("text keys"));
      };
      let value = cx.key(&key, |cx| cx.read(item))?;
      insert(&mut map, key, value)?;
    }
    Ok(map)
  })
}

fn write_map<'a, M: ValueModel, T: ContractValue>(
  entries: impl IntoIterator<Item = (&'a String, &'a T)>,
  cx: &mut ValueContext<M>,
) -> Result<M::Value, ValueError> {
  cx.container(|cx| {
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

fn hash_slots(count: usize) -> Result<usize, ValueError> {
  if count == 0 {
    return Ok(0);
  }
  let slots = count
    .checked_add(count.div_ceil(7))
    .and_then(usize::checked_next_power_of_two)
    .ok_or(ValueError::OverBudget)?;
  Ok(slots.max(4))
}

fn tree_bytes(count: usize, slot: usize) -> Result<usize, ValueError> {
  const MIN_ENTRIES: usize = 5;
  const MIN_CHILDREN: usize = 6;
  const MAX_ENTRIES: usize = 11;
  const CHILDREN_BYTES: usize = 12 * size_of::<usize>();

  if count == 0 {
    return Ok(0);
  }
  let leaf = slot.checked_mul(MAX_ENTRIES).ok_or(ValueError::OverBudget)?;
  let mut nodes = count.div_ceil(MIN_ENTRIES);
  let mut bytes = nodes.checked_mul(leaf).ok_or(ValueError::OverBudget)?;
  while nodes > 1 {
    nodes = nodes.div_ceil(MIN_CHILDREN);
    let branch = leaf.checked_add(CHILDREN_BYTES).ok_or(ValueError::OverBudget)?;
    let level = nodes.checked_mul(branch).ok_or(ValueError::OverBudget)?;
    bytes = bytes.checked_add(level).ok_or(ValueError::OverBudget)?;
  }
  Ok(bytes)
}

impl<T: ContractValue> ContractValue for BTreeMap<String, T> {
  fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
    read_map(
      value,
      cx,
      |cx, count, size| {
        cx.charge(1, tree_bytes(count, size)?)?;
        Ok(Self::new())
      },
      |map, key, value| match map.entry(key) {
        btree_map::Entry::Vacant(entry) => {
          entry.insert(value);
          Ok(())
        }
        btree_map::Entry::Occupied(entry) => Err(ValueError::DuplicateKey(crate::manifest::shown(entry.key()).to_string())),
      },
    )
  }

  fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
    write_map(self, cx)
  }
}

impl<T: ContractValue, S: BuildHasher + Default + 'static> ContractValue for HashMap<String, T, S> {
  fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
    read_map(
      value,
      cx,
      |cx, count, size| {
        cx.charge(hash_slots(count)?, size)?;
        let mut map = Self::default();
        map.try_reserve(count).map_err(|_| ValueError::OverBudget)?;
        Ok(map)
      },
      |map, key, value| match map.entry(key) {
        hash_map::Entry::Vacant(entry) => {
          entry.insert(value);
          Ok(())
        }
        hash_map::Entry::Occupied(entry) => Err(ValueError::DuplicateKey(crate::manifest::shown(entry.key()).to_string())),
      },
    )
  }

  fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
    let mut entries: Vec<_> = self.iter().collect();
    entries.sort_unstable_by_key(|&(key, _)| key);
    write_map(entries, cx)
  }
}

macro_rules! tuples {
  ($(($($item:ident:$index:tt:$value:ident),+)),* $(,)?) => {
    $(
      impl<$($item: ContractValue),+> ContractValue for ($($item,)+) {
        fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
          cx.tuple::<{ [$($index),+].len() }, _>(value, |cx, [$($value),+]| {
            Ok(($(cx.index($index, |cx| cx.read::<$item>($value))?,)+))
          })
        }

        fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
          cx.container(|cx| {
            M::join(Node::Array(vec![$(cx.index($index, |cx| cx.write(&self.$index))?),+]))
          })
        }
      }
    )*
  };
}

crate::mapping::tuples_list!(tuples);
