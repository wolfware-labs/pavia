use std::io::{self, Write};

use data_encoding::HEXLOWER;
use pavia_contract::manifest::{Change, Diff, Segment, escaped};
use pavia_contract::name;
use serde_json::json;

#[derive(Clone, Copy)]
pub enum Format {
  Text,
  Json,
}

pub fn write(report: &Diff<'_>, format: Format, out: &mut impl Write) -> io::Result<()> {
  match format {
    Format::Text => write_text(report, out)?,
    Format::Json => write_json(report, out)?,
  }
  out.flush()
}

fn verdict(change: &Change<'_>) -> &'static str {
  if change.is_breaking() { "breaking" } else { "compatible" }
}

fn write_text(report: &Diff<'_>, out: &mut impl Write) -> io::Result<()> {
  for change in report.changes() {
    write!(out, "{} ", verdict(change))?;
    if change.path().is_empty() {
      write!(out, "$")?;
    }
    for (position, step) in change.path().iter().enumerate() {
      match step {
        Segment::Index(index) => write!(out, "[{index}]")?,
        Segment::Key(key) if name::is_valid(key) => {
          if position > 0 {
            write!(out, ".")?;
          }
          write!(out, "{key}")?;
        }
        Segment::Key(key) => write!(out, "[\"{}\"]", escaped(key))?,
      }
    }
    writeln!(out, " {}", change.rule().id())?;
  }
  if report.omitted() > 0 {
    writeln!(out, "{} more changes not shown", report.omitted())?;
  }
  Ok(())
}

fn write_json(report: &Diff<'_>, out: &mut impl Write) -> io::Result<()> {
  let (old, new) = report.fingerprints();
  write!(
    out,
    r#"{{"format":1,"breaking":{},"omitted":{},"fingerprints":{{"old":"{}","new":"{}"}},"changes":["#,
    report.is_breaking(),
    report.omitted(),
    HEXLOWER.encode(&old),
    HEXLOWER.encode(&new)
  )?;
  for (position, change) in report.changes().iter().enumerate() {
    if position > 0 {
      write!(out, ",")?;
    }
    let path: Vec<_> = change
      .path()
      .iter()
      .map(|step| match step {
        Segment::Key(key) => json!(key),
        Segment::Index(index) => json!(index),
      })
      .collect();
    serde_json::to_writer(
      &mut *out,
      &json!({"path":path, "rule":change.rule().id(), "verdict":verdict(change)}),
    )?;
  }
  writeln!(out, "]}}")
}
