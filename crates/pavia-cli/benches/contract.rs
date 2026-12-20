use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use pavia_contract::manifest::Document;

#[path = "../src/report.rs"]
mod report;

fn render(c: &mut Criterion) {
  let old = Document::read(include_str!(
    "../../pavia-contract/tests/compatibility/mixed-breaking/old.json"
  ))
  .unwrap();
  let new = Document::read(include_str!(
    "../../pavia-contract/tests/compatibility/mixed-breaking/new.json"
  ))
  .unwrap();
  let diff = old.diff(&new).unwrap();
  assert!(diff.is_breaking());
  assert_eq!(diff.changes().len(), 2);
  for (name, format) in [("text", report::Format::Text), ("json", report::Format::Json)] {
    let mut out = Vec::new();
    report::write(&diff, format, &mut out).unwrap();
    assert!(!out.is_empty());
    c.bench_function(&format!("contract/diff/{name}"), |b| {
      b.iter(|| {
        out.clear();
        report::write(black_box(&diff), format, &mut out).unwrap();
        black_box(&out);
      });
    });
  }
}

criterion_group!(benches, render);
criterion_main!(benches);
