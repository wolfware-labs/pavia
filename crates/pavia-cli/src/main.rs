//! The `pavia` command-line tool.
//!
//! `pavia codegen ts <manifest.json> --out <dir> [--names identity|camel]` reads a manifest file
//! (§12.2) and writes the TypeScript module for it to `<dir>/contract.ts`, creating `<dir>` when it
//! is missing. `--names` picks the naming policy for fields, params and methods: the manifest's
//! names as they are (`identity`, the default), or their camelCase form (`camel`), which the module
//! maps back to the manifest's names on the wire (§12.3).
//!
//! `pavia contract diff OLD NEW [--json]` checks two files against §12.7.

mod report;

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use pavia_codegen::typescript::Naming;
use pavia_contract::manifest::{Document, MAX_MANIFEST_BYTES, Manifest, escaped};

use crate::report::Format;

const USAGE: &str =
  "usage: pavia codegen ts <manifest.json> --out <dir> [--names identity|camel]\n       pavia contract diff OLD NEW [--json]";

/// Why a command did not run: the command line is wrong, or the work failed.
enum Failure {
  Usage,
  Failed(String),
  NotRun(String),
}

enum Outcome {
  Success,
  Breaking,
}

fn main() -> ExitCode {
  let args: Vec<OsString> = std::env::args_os().skip(1).collect();
  match run(&args) {
    Ok(Outcome::Success) => ExitCode::SUCCESS,
    Ok(Outcome::Breaking) => ExitCode::FAILURE,
    Err(Failure::Usage) => {
      eprintln!("{USAGE}");
      ExitCode::from(2)
    }
    Err(Failure::Failed(message)) => {
      eprintln!("pavia: {}", printable(&message));
      ExitCode::FAILURE
    }
    Err(Failure::NotRun(message)) => {
      eprintln!("pavia: {}", printable(&message));
      ExitCode::from(3)
    }
  }
}

/// The most of a message [`printable`] keeps, in bytes, so a manifest with many long errors still
/// prints a bounded message.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// `message` as the terminal may show it: [`escaped`], and cut after [`MAX_MESSAGE_BYTES`] with a
/// count of the bytes left out. Manifest errors already arrive escaped; this also covers the paths
/// and system errors a message carries.
fn printable(message: &str) -> String {
  let (kept, rest) = message.split_at(message.floor_char_boundary(MAX_MESSAGE_BYTES));
  match rest.len() {
    0 => escaped(kept).to_string(),
    1 => format!("{}… (1 more byte)", escaped(kept)),
    left => format!("{}… ({left} more bytes)", escaped(kept)),
  }
}

fn run(args: &[OsString]) -> Result<Outcome, Failure> {
  match parse(args).ok_or(Failure::Usage)? {
    Command::Codegen(args) => {
      let written = codegen(&args).map_err(Failure::Failed)?;
      println!("pavia: wrote {}", printable(&written.display().to_string()));
      Ok(Outcome::Success)
    }
    Command::Diff { old, new, format } => diff(old, new, format).map_err(Failure::NotRun),
  }
}

enum Command<'a> {
  Codegen(CodegenArgs<'a>),
  Diff { old: &'a Path, new: &'a Path, format: Format },
}

struct CodegenArgs<'a> {
  manifest: &'a Path,
  out: &'a Path,
  naming: Naming,
}

fn parse(args: &[OsString]) -> Option<Command<'_>> {
  let [command, target, rest @ ..] = args else { return None };
  match (command.to_str()?, target.to_str()?) {
    ("codegen", "ts") => codegen_args(rest),
    ("contract", "diff") => diff_args(rest),
    _ => None,
  }
}

fn codegen_args(args: &[OsString]) -> Option<Command<'_>> {
  let mut manifest = None;
  let mut out = None;
  let mut naming = None;
  let mut args = args.iter();
  while let Some(arg) = args.next() {
    match arg.to_str() {
      Some("--out") if out.is_none() => out = Some(Path::new(args.next()?)),
      Some("--names") if naming.is_none() => naming = Some(naming_of(args.next()?)?),
      _ if manifest.is_none() => manifest = Some(positional_path(arg)?),
      _ => return None,
    }
  }
  Some(Command::Codegen(CodegenArgs {
    manifest: manifest?,
    out: out?,
    naming: naming.unwrap_or_default(),
  }))
}

fn diff_args(args: &[OsString]) -> Option<Command<'_>> {
  let mut old = None;
  let mut new = None;
  let mut format = Format::Text;
  for arg in args {
    match arg.to_str() {
      Some("--json") if matches!(format, Format::Text) => format = Format::Json,
      _ if old.is_none() => old = Some(positional_path(arg)?),
      _ if new.is_none() => new = Some(positional_path(arg)?),
      _ => return None,
    }
  }
  Some(Command::Diff {
    old: old?,
    new: new?,
    format,
  })
}

fn positional_path(arg: &OsStr) -> Option<&Path> {
  (!arg.as_encoded_bytes().starts_with(b"--")).then(|| Path::new(arg))
}

fn diff(old: &Path, new: &Path, format: Format) -> Result<Outcome, String> {
  let read = |path: &Path| Document::read(&read_file(path)?).map_err(|error| format!("{}: {error}", path.display()));
  let old = read(old)?;
  let new = read(new)?;
  let changes = old.diff(&new).map_err(|error| error.to_string())?;
  report::write(&changes, format, &mut io::BufWriter::new(io::stdout().lock()))
    .map_err(|error| format!("cannot write report: {error}"))?;
  Ok(if changes.is_breaking() {
    Outcome::Breaking
  } else {
    Outcome::Success
  })
}

fn read_file(path: &Path) -> Result<String, String> {
  read_bounded(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
}

/// The naming policy a `--names` value names.
fn naming_of(value: &OsStr) -> Option<Naming> {
  match value.to_str()? {
    "identity" => Some(Naming::Identity),
    "camel" => Some(Naming::Camel),
    _ => None,
  }
}

fn codegen(args: &CodegenArgs<'_>) -> Result<PathBuf, String> {
  let CodegenArgs { manifest, out, naming } = args;
  let text = read_file(manifest)?;
  let manifest = Manifest::read(&text).map_err(|error| format!("{}: {error}", manifest.display()))?;
  let code = pavia_codegen::typescript::generate_with(&manifest, *naming).map_err(|error| error.to_string())?;
  fs::create_dir_all(out).map_err(|error| format!("cannot create {}: {error}", out.display()))?;
  let path = out.join("contract.ts");
  fs::write(&path, code).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
  Ok(path)
}

/// The file's text, reading at most one byte past [`MAX_MANIFEST_BYTES`]: enough for
/// [`Manifest::read`] to refuse a file that is too long without reading all of it. Bytes past the
/// bound are read with lossy UTF-8, since the bound may cut a character, and stay past it.
fn read_bounded(path: &Path) -> io::Result<String> {
  let limit = u64::try_from(MAX_MANIFEST_BYTES).expect("the bound fits a u64") + 1;
  let mut bytes = Vec::new();
  File::open(path)?.take(limit).read_to_end(&mut bytes)?;
  if bytes.len() > MAX_MANIFEST_BYTES {
    return Ok(String::from_utf8_lossy(&bytes).into_owned());
  }
  String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests;
