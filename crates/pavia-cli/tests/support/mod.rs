use std::ffi::OsStr;
use std::process::{Command, Output};

pub fn pavia(args: &[impl AsRef<OsStr>]) -> Output {
  Command::new(env!("CARGO_BIN_EXE_pavia"))
    .args(args)
    .output()
    .expect("the pavia binary runs")
}

pub fn stderr(output: &Output) -> String {
  String::from_utf8_lossy(&output.stderr).into_owned()
}
