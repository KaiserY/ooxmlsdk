use ooxmlsdk_build::{Result, generate, sync};
use std::{path::PathBuf, process::Command};

const HELP: &str = "\
cargo run -p ooxmlsdk-build -- <command>

  sync --upstream DIR [--write]          Preview or write the merged data/ tree
  generate                               Write changed Rust files
  check [--upstream DIR]                 Check generated Rust and optionally data/
  expand [--module NAME | --file PATH] --type NAME
  expand [--module NAME | --file PATH] --stats
";

fn run() -> Result<()> {
  let mut args = std::env::args().skip(1);
  match args.next().as_deref() {
    Some("generate") if args.len() == 0 => generate(true),
    Some(command @ ("check" | "sync")) => {
      let mut upstream = None;
      let mut write = false;
      while let Some(arg) = args.next() {
        match arg.as_str() {
          "--upstream" if upstream.is_none() => {
            upstream = Some(PathBuf::from(args.next().ok_or(HELP)?))
          }
          "--write" if command == "sync" && !write => write = true,
          _ => return Err(HELP.into()),
        }
      }
      if command == "sync" {
        sync(&upstream.ok_or(HELP)?, write)?;
        Ok(())
      } else {
        if let Some(dir) = upstream
          && sync(&dir, false)? != 0
        {
          return Err("data is out of date, run sync --upstream DIR --write".into());
        }
        generate(false)
      }
    }
    // Only this example compiles the derive sources. The generator itself
    // must build even when the two generated derive modules are missing.
    Some("expand") => {
      let mut cargo = Command::new(env!("CARGO"));
      cargo.args([
        "run",
        "--quiet",
        "-p",
        "ooxmlsdk-build",
        "--example",
        "expand",
      ]);
      if cfg!(feature = "validators") {
        cargo.args(["--features", "validators"]);
      }
      let status = cargo.arg("--").args(args).status()?;
      if !status.success() {
        return Err(format!("derive expansion failed ({status})").into());
      }
      Ok(())
    }
    None | Some("-h" | "--help") => {
      print!("{HELP}");
      Ok(())
    }
    _ => Err(HELP.into()),
  }
}

fn main() -> std::process::ExitCode {
  match run() {
    Ok(()) => std::process::ExitCode::SUCCESS,
    Err(e) => {
      eprintln!("error: {e}");
      std::process::ExitCode::FAILURE
    }
  }
}
