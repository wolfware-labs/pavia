use crate::schema::Primitive;
use crate::{Bytes, ContractValue, Node, Timestamp, Uuid, ValueContext, ValueError, ValueModel};

macro_rules! scalar {
  ($ty:ty, $name:ident, $pattern:pat => $read:expr, $value:ident => $write:expr) => {
    impl ContractValue for $ty {
      fn read<M: ValueModel>(value: M::Value, _: &mut ValueContext<M>) -> Result<Self, ValueError> {
        match M::split(value)? {
          $pattern => $read,
          _ => Err(ValueError::Expected(Primitive::$name.name())),
        }
      }

      fn write<M: ValueModel>(&self, _: &mut ValueContext<M>) -> Result<M::Value, ValueError> {
        let $value = self;
        M::join($write)
      }
    }
  };
}

macro_rules! primitive {
  ($ty:ty, Bool) => { scalar!($ty, Bool, Node::Bool(v) => Ok(v), value => Node::Bool(*value)); };
  ($ty:ty, String) => { scalar!($ty, String, Node::Text(v) => Ok(v), value => Node::Text(value.clone())); };
  ($ty:ty, Bytes) => { scalar!($ty, Bytes, Node::Bytes(v) => Ok(v), value => Node::Bytes(value.clone())); };
  ($ty:ty, Uuid) => { scalar!($ty, Uuid, Node::Uuid(v) => Ok(v), value => Node::Uuid(*value)); };
  ($ty:ty, Timestamp) => { scalar!($ty, Timestamp, Node::Timestamp(v) => Ok(v), value => Node::Timestamp(*value)); };
  ($ty:ty, F64) => { scalar!($ty, F64, Node::Float(v) => Ok(v), value => Node::Float(*value)); };
  ($ty:ty, F32) => {
    scalar!($ty, F32, Node::Float(v) => {
      let single = v as f32;
      if f64::from(single) == v || v.is_nan() {
        Ok(single)
      } else {
        Err(ValueError::OutOfRange("f32"))
      }
    }, value => Node::Float(f64::from(*value)));
  };
  ($ty:ty, $name:ident) => {
    scalar!($ty, $name, Node::Integer(v) =>
      Self::try_from(v).map_err(|_| ValueError::OutOfRange(Primitive::$name.name())),
      value => Node::Integer(i128::from(*value)));
  };
}

macro_rules! primitives {
  ($($rust:ty => $name:ident),* $(,)?) => {
    $(primitive!($rust, $name);)*
  };
}

crate::mapping::primitives_list!(primitives);
scalar!((), Unit, Node::Null => Ok(()), _value => Node::Null);
