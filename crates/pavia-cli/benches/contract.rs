use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use pavia_contract::manifest::{Diff, Document};

#[path = "../../pavia-contract/tests/support/large_diff.rs"]
mod large_diff;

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
  formats(c, "contract/diff", &diff);

  let (before, after) = large_diff::manifests(1001);
  let old = Document::read(&before).unwrap();
  let new = Document::read(&after).unwrap();
  let capped = old.diff(&new).unwrap();
  assert!(capped.is_breaking());
  assert_eq!(capped.changes().len(), 1000);
  assert_eq!(capped.omitted(), 2);
  formats(c, "contract/diff/over_cap", &capped);
}

fn formats(c: &mut Criterion, group: &str, diff: &Diff<'_>) {
  for (name, format) in [("text", report::Format::Text), ("json", report::Format::Json)] {
    let mut out = Vec::new();
    report::write(diff, format, &mut out).unwrap();
    assert!(!out.is_empty());
    c.bench_function(&format!("{group}/{name}"), |b| {
      b.iter(|| {
        out.clear();
        report::write(black_box(diff), format, &mut out).unwrap();
        black_box(&out);
      });
    });
  }
}

criterion_group!(benches, render);
criterion_main!(benches);
