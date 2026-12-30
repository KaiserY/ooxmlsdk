//! Stage complete output before changing the checkout. Formatting is part of the
//! comparison so a clean generation does not touch any checked-in Rust file.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::{Result, model, sdk_code, workspace};

pub(crate) struct Stage(pub PathBuf);

impl Stage {
  pub fn new() -> Result<Self> {
    let dir = workspace().join("target");
    fs::create_dir_all(&dir)?;
    let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = dir.join(format!("ooxmlsdk-build-{}-{id}", std::process::id()));
    fs::create_dir(&path)?;
    Ok(Self(path))
  }
}

impl Drop for Stage {
  fn drop(&mut self) {
    if let Err(err) = fs::remove_dir_all(&self.0) {
      eprintln!("could not remove {}: {err}", self.0.display());
    }
  }
}

fn generated_paths(root: &Path) -> Result<BTreeSet<PathBuf>> {
  let mut paths = BTreeSet::new();
  for subdir in [
    "crates/ooxmlsdk/src",
    "crates/ooxmlsdk/src/schemas",
    "crates/ooxmlsdk/src/parts",
    "crates/ooxmlsdk-derive/src",
  ] {
    if !root.join(subdir).exists() {
      continue;
    }
    for entry in fs::read_dir(root.join(subdir))? {
      let entry = entry?;
      let path = Path::new(subdir).join(entry.file_name());
      if path.extension().is_some_and(|ext| ext == "rs")
        && entry.file_type()?.is_file()
        && fs::read(entry.path())?.starts_with(sdk_code::FILE_HEADER.as_bytes())
      {
        paths.insert(path);
      }
    }
  }
  Ok(paths)
}

pub(crate) fn publish(
  root: &Path,
  stage: &Path,
  previous: &BTreeSet<PathBuf>,
  next: &BTreeSet<PathBuf>,
  write: bool,
) -> Result<usize> {
  let mut changed = Vec::new();
  for path in previous.union(next) {
    let current = root.join(path);
    if current.exists() && !previous.contains(path) {
      return Err(format!("refusing to replace unowned file {}", current.display()).into());
    }
    if previous.contains(path)
      && next.contains(path)
      && fs::read(&current)? == fs::read(stage.join(path))?
    {
      continue;
    }
    let op = if !previous.contains(path) {
      '+'
    } else if !next.contains(path) {
      '-'
    } else {
      '~'
    };
    eprintln!("{op} {}", path.display());
    changed.push(path);
  }
  if write {
    for path in &changed {
      let dest = root.join(path);
      if next.contains(*path) {
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::rename(stage.join(path), dest)?;
      } else {
        fs::remove_file(dest)?;
      }
    }
  }
  Ok(changed.len())
}

// Use cargo fmt and the repository's rustfmt configuration on a temporary
// workspace containing only generated modules. Even check leaves src/ untouched.
fn format(stage: &Path) -> Result<()> {
  // parts.rs also declares one handwritten module outside the generated directory.
  let graph = "crates/ooxmlsdk/src/part_graph.rs";
  fs::copy(workspace().join(graph), stage.join(graph))?;
  fs::write(
    stage.join("Cargo.toml"),
    "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n",
  )?;
  for (name, modules) in [
    ("ooxmlsdk", "mod namespaces; mod schemas; mod parts;"),
    (
      "ooxmlsdk-derive",
      "mod namespaces; mod simple_type_mapping;",
    ),
  ] {
    let dir = stage.join("crates").join(name);
    fs::write(
      dir.join("Cargo.toml"),
      format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n"),
    )?;
    fs::write(dir.join("src/lib.rs"), modules)?;
  }
  let status = Command::new(env!("CARGO"))
    .args(["fmt", "--all", "--manifest-path"])
    .arg(stage.join("Cargo.toml"))
    .status()?;
  if !status.success() {
    return Err(format!("formatting generated modules failed ({status})").into());
  }
  Ok(())
}

pub fn generate(write: bool) -> Result<()> {
  let root = workspace();
  let stage = Stage::new()?;
  let runtime = stage.0.join("crates/ooxmlsdk/src");
  let derive = stage.0.join("crates/ooxmlsdk-derive/src");
  fs::create_dir_all(&derive)?;
  let start = Instant::now();
  let model = model::load(root)?;
  sdk_code::write(&model, &runtime, &derive)?;
  let elapsed = start.elapsed();
  format(&stage.0)?;
  let next = generated_paths(&stage.0)?;
  let changed = publish(root, &stage.0, &generated_paths(root)?, &next, write)?;
  eprintln!(
    "{} Rust files in {:.2?} before formatting, {changed} changed",
    next.len(),
    elapsed
  );
  if !write && changed > 0 {
    return Err("generated Rust is out of date, run generate".into());
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn preview_and_publish_distinguish_stale_output_from_handwritten_code() -> Result<()> {
    let root = Stage::new()?;
    let stage = Stage::new()?;
    let dir = Path::new("crates/ooxmlsdk/src/parts");
    let old = dir.join("old.rs");
    let new = dir.join("new.rs");
    let manual = dir.join("manual.rs");
    let changed = dir.join("edited.rs");
    for path in [&root, &stage] {
      fs::create_dir_all(path.0.join(dir))?;
    }
    let header = sdk_code::FILE_HEADER;
    fs::write(root.0.join(&old), header)?;
    fs::write(root.0.join(&manual), "// handwritten")?;
    fs::write(root.0.join(&changed), header)?;
    fs::write(stage.0.join(&changed), format!("{header}\n// updated"))?;
    fs::write(stage.0.join(&new), header)?;
    let previous = generated_paths(&root.0)?;
    let next = generated_paths(&stage.0)?;
    assert_eq!(publish(&root.0, &stage.0, &previous, &next, false)?, 3);
    assert_eq!(generated_paths(&root.0)?, previous);
    assert_eq!(fs::read_to_string(root.0.join(&changed))?, header);

    let mut collision = next.clone();
    collision.insert(manual.clone());
    assert!(publish(&root.0, &stage.0, &previous, &collision, true).is_err());
    assert_eq!(generated_paths(&root.0)?, previous);

    assert_eq!(publish(&root.0, &stage.0, &previous, &next, true)?, 3);
    assert_eq!(generated_paths(&root.0)?, next);
    assert!(!root.0.join(old).exists());
    assert_eq!(fs::read_to_string(root.0.join(manual))?, "// handwritten");
    assert!(fs::read_to_string(root.0.join(changed))?.ends_with("// updated"));
    Ok(())
  }
}
