use std::collections::{BTreeMap, HashMap, btree_map, hash_map};
use std::hash::BuildHasher;

use crate::{ContractValue, Node, OptionValue, ValueContext, ValueError, ValueModel};

#[cfg(test)]
mod tests;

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
    cx.read_list(value)
  }

  fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
    cx.write_list(self)
  }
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
    cx.read_map(
      value,
      tree_bytes,
      |_| Ok(Self::new()),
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
    cx.write_map(self)
  }
}

impl<T: ContractValue, S: BuildHasher + Default + 'static> ContractValue for HashMap<String, T, S> {
  fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
    cx.read_map(
      value,
      |count, size| hash_slots(count)?.checked_mul(size).ok_or(ValueError::OverBudget),
      |count| {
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
    cx.write_map(entries)
  }
}

macro_rules! tuples {
  ($(($($item:ident:$index:tt:$value:ident),+)),* $(,)?) => {
    $(
      impl<$($item: ContractValue),+> ContractValue for ($($item,)+) {
        fn read<M: ValueModel>(value: M::Value, cx: &mut ValueContext<M>) -> Result<Self, ValueError> {
          cx.read_tuple::<{ [$($index),+].len() }, _>(value, |items| {
            Ok(($(items.read_next::<$item>()?,)+))
          })
        }

        fn write<M: ValueModel>(&self, cx: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
          cx.write_tuple::<{ [$($index),+].len() }>(|items| {
            $(items.put(&self.$index)?;)+
            Ok(())
          })
        }
      }
    )*
  };
}

crate::mapping::tuples_list!(tuples);
