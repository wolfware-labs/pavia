//! Benchmarks of the manifest (§12.2): reading, writing and fingerprinting the example application's
//! manifest, validating a chain of aliases and 256 channel namespaces, checking a 255-byte routing name,
//! and formatting the first 1024 bytes of long or control-heavy log text with `escaped_within`.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use pavia_contract::fingerprint::{Deviation, DeviationKind, FingerprintError, fingerprint};
use pavia_contract::manifest::{Channel, Document, Manifest, Method, Service, escaped_within};
use pavia_contract::name::{is_valid_manifest_name, is_valid_routing_name};
use pavia_contract::schema::{Definition, Primitive, Type, Types};

#[path = "../tests/support/large_diff.rs"]
mod large_diff;

const EXAMPLE: &str = include_str!("../../pavia-server/tests/manifest/example.json");

fn alias_chain(length: usize) -> Manifest {
  let types: Types = (0..length)
    .map(|index| {
      let target = if index + 1 == length {
        Type::from(Primitive::U8)
      } else {
        Type::Ref(format!("A{:05}", index + 1))
      };
      (format!("A{index:05}"), Definition::Alias(target))
    })
    .collect();
  Manifest::new("chain").types(types)
}

fn example(c: &mut Criterion) {
  c.bench_function("manifest/read", |b| {
    b.iter(|| Manifest::read(black_box(EXAMPLE)).expect("the example manifest reads"));
  });
  let manifest = Manifest::read(EXAMPLE).expect("the example manifest reads");
  c.bench_function("manifest/render", |b| {
    b.iter(|| black_box(&manifest).render().expect("the example manifest renders"));
  });
  c.bench_function("manifest/fingerprint", |b| {
    b.iter(|| {
      black_box(&manifest)
        .fingerprint()
        .expect("the example manifest has a fingerprint")
    });
  });
}

fn fingerprints(c: &mut Criterion) {
  let example = serde_json::from_str(EXAMPLE).unwrap();
  assert_eq!(fingerprint(&example).unwrap(), Document::read(EXAMPLE).unwrap().fingerprint());
  c.bench_function("manifest/fingerprint/json", |b| {
    b.iter(|| fingerprint(black_box(&example)).unwrap());
  });

  let mut manifest = Manifest::new("large");
  for index in 0..10_000 {
    manifest = manifest.service(Service::new(format!("S{index:04}")).server_method(Method::notify("send")));
  }
  let mut refused: serde_json::Value = serde_json::from_str(&manifest.render().unwrap()).unwrap();
  let services = refused["services"].as_array_mut().unwrap();
  let last = services.len() - 1;
  services.swap(last - 1, last);
  services[0]["server_methods"][0]["params"] = serde_json::json!([]);
  assert!(services[..last].is_sorted_by_key(|service| service["name"].as_str().unwrap()));
  assert_eq!(
    fingerprint(&refused),
    Err(FingerprintError::NotCanonical(Deviation {
      at: "$.services".into(),
      kind: DeviationKind::Unsorted,
    }))
  );
  c.bench_function("manifest/fingerprint/refused", |b| {
    b.iter(|| fingerprint(black_box(&refused)));
  });
}

fn compatibility(c: &mut Criterion) {
  c.bench_function("manifest/document/read", |b| {
    b.iter(|| Document::read(black_box(EXAMPLE)).unwrap());
  });
  let identity = Document::read(EXAMPLE).unwrap();
  let mixed = (
    Document::read(include_str!("../tests/compatibility/mixed-breaking/old.json")).unwrap(),
    Document::read(include_str!("../tests/compatibility/mixed-breaking/new.json")).unwrap(),
  );
  let branching = (
    Document::read(include_str!("../tests/compatibility/branching/old.json")).unwrap(),
    Document::read(include_str!("../tests/compatibility/branching/new.json")).unwrap(),
  );
  let (before, after) = large_diff::manifests(1001);
  let capped = (Document::read(&before).unwrap(), Document::read(&after).unwrap());
  assert_eq!(capped.0.diff(&capped.1).unwrap().omitted(), 2);
  for (name, before, after, changes) in [
    ("over_cap", &capped.0, &capped.1, 1000),
    ("identity", &identity, &identity, 0),
    ("mixed", &mixed.0, &mixed.1, 2),
    ("branching", &branching.0, &branching.1, 1),
  ] {
    assert_eq!(before.diff(after).unwrap().changes().len(), changes);
    c.bench_function(&format!("manifest/diff/{name}"), |b| {
      b.iter(|| black_box(before).diff(black_box(after)).unwrap());
    });
  }
}

fn chain(c: &mut Criterion) {
  let manifest = alias_chain(1_000);
  c.bench_function("manifest/validate/alias_chain_1000", |b| {
    b.iter(|| black_box(&manifest).validate().expect("the chain is valid"));
  });
}

fn names(c: &mut Criterion) {
  let mut manifest = Manifest::new("channels");
  for index in 0..256 {
    manifest = manifest.channel(Channel::new(format!("{index:0255}"), Type::from(Primitive::U8)));
  }
  manifest.validate().expect("the channel namespaces are valid");
  c.bench_function("manifest/validate/channels_256", |b| {
    b.iter(|| black_box(&manifest).validate().expect("the channel namespaces are valid"));
  });

  for (length, expected) in [(255, true), (256, false)] {
    let name = "a".repeat(length);
    assert_eq!(is_valid_manifest_name(&name), expected);
    c.bench_function(&format!("name/manifest_{length}"), |b| {
      b.iter(|| is_valid_manifest_name(black_box(&name)));
    });
  }

  let name = format!("room:{}", "a".repeat(250));
  assert!(is_valid_routing_name(&name));
  c.bench_function("name/routing_255", |b| {
    b.iter(|| is_valid_routing_name(black_box(&name)));
  });
}

fn log_text(c: &mut Criterion) {
  let mut group = c.benchmark_group("manifest/escaped_within");
  for (name, text) in [("esc_1100", "\u{1b}".repeat(1100)), ("text_1_mib", "x".repeat(1024 * 1024))] {
    group.bench_function(name, |b| {
      b.iter(|| escaped_within(black_box(&text), 1024).to_string());
    });
  }
  group.finish();
}

criterion_group!(benches, example, fingerprints, compatibility, chain, names, log_text);
criterion_main!(benches);
