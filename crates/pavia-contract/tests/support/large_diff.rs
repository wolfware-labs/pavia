use pavia_contract::manifest::{Manifest, Service};
use pavia_contract::schema::{Definition, Primitive, Types};

pub fn manifests(services: usize) -> (String, String) {
  let types = Types::from([("T".into(), Definition::Alias(Primitive::U8.into()))]);
  let old = Manifest::new("app").types(types);
  let new = (0..services).fold(Manifest::new("app"), |manifest, index| {
    manifest.service(Service::new(format!("s{index:04}")))
  });
  (old.render().unwrap(), new.render().unwrap())
}
