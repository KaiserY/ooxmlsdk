//! The only entry point which reads external upstream data or local XSD files.
use crate::{
  Result,
  metadata::open_xml::*,
  metadata::{self, Data},
  model,
  output::{Stage, publish},
  workspace,
};
use sha2::{Digest, Sha256};
use std::{
  collections::{BTreeMap, BTreeSet, HashMap},
  fs,
  path::{Path, PathBuf},
};

mod extensions;
mod mce;
mod opc;
#[cfg(test)]
mod oracle;
mod transitional;
mod visio;
mod xsd;
mod xsd_schema_gen;

const COLLECTIONS: [&str; 3] = ["schemas", "typed", "parts"];

/// Keep the entire upstream directory in the review, including supplementary
/// metadata we don't consume. A new collection needs an explicit import rule.
fn paths(root: &Path) -> Result<BTreeSet<PathBuf>> {
  let mut result = BTreeSet::new();
  let mut dirs = vec![root.to_path_buf()];
  while let Some(dir) = dirs.pop() {
    for entry in fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
      let entry = entry?;
      let absolute = entry.path();
      let path = absolute.strip_prefix(root)?;
      let name = entry.file_name();
      let name = name
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 path {}", path.display()))?;
      if name.starts_with('.') {
        continue;
      }
      let kind = entry.file_type()?;
      if kind.is_dir() && dir == root && COLLECTIONS.contains(&name) {
        dirs.push(absolute);
      } else if kind.is_file() {
        result.insert(path.to_owned());
      } else {
        return Err(format!("unsupported data entry {}", absolute.display()).into());
      }
    }
  }
  Ok(result)
}

fn auxiliary(path: &Path) -> bool {
  if path == Path::new("namespaces.json") {
    return false;
  }
  !(path.extension().is_some_and(|ext| ext == "json")
    && COLLECTIONS.iter().any(|dir| path.starts_with(dir)))
}

/// Include names and lengths so the digest describes the directory, not a
/// concatenation of file bodies. No dependency on Git or a particular checkout.
fn fingerprint(upstream: &Path, files: &BTreeSet<PathBuf>) -> Result<String> {
  let mut hash = Sha256::new();
  for path in files {
    let bytes = fs::read(upstream.join(path))?;
    let path = path.to_string_lossy().replace('\\', "/");
    hash.update(path.as_bytes());
    hash.update([0]);
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
  }
  use std::fmt::Write;
  let mut out = String::with_capacity(65);
  for b in hash.finalize() {
    write!(out, "{b:02x}")?;
  }
  out.push('\n');
  Ok(out)
}

fn add_schema(data: &mut Data, schema: OpenXmlSchema) -> Result<()> {
  let name = schema.module_name.clone();
  if data
    .schemas
    .values()
    .any(|s| s.target_namespace == schema.target_namespace || s.module_name == name)
  {
    return Err(format!("upstream already defines {name}").into());
  }
  data.schemas.insert(name, schema);
  Ok(())
}

fn merge(data: &mut Data, dir: &Path) -> Result<()> {
  let xsd = transitional::load(&dir.join("OfficeOpenXML-XMLSchema-Transitional"))?;
  let mut renamed = HashMap::new();
  let mut refined = 0;
  for schema in data.schemas.values_mut() {
    if let Some(ns) = data
      .namespaces
      .iter()
      .find(|ns| ns.uri == schema.target_namespace)
      && let Some(source) = xsd.get(&schema.target_namespace)
    {
      transitional::refine(schema, &ns.prefix, source, &mut renamed)?;
      refined += 1;
    }
  }
  if refined == 0 {
    return Err("no matching Transitional XSDs".into());
  }
  let edits = dir.join("extensions");
  let rules: NamespaceEdits = metadata::read(&edits.join("namespaces.json"))?;
  rules.bind_element_prefixes(data, &mut renamed)?;
  for schema in data.schemas.values_mut() {
    transitional::resolve(schema, &renamed)
  }
  for ty in data.typed.values_mut().flatten() {
    transitional::rename(&mut ty.name, &renamed)
  }

  add_schema(data, mce::gen_mc_schema_from_xsd(&dir.join("mce"))?)?;
  for schema in opc::read(&dir.join("OpenPackagingConventions-XMLSchema"))? {
    if schema.module_name == "opc_content_types" {
      let pos = data
        .namespaces
        .partition_point(|n| n.prefix.as_str() < "pct");
      data.namespaces.insert(
        pos,
        OpenXmlNamespace {
          prefix: "pct".into(),
          uri: schema.target_namespace.clone(),
          ..Default::default()
        },
      );
    }
    add_schema(data, schema)?;
  }
  visio::project(data, dir)?;
  rules.apply(&mut data.namespaces)?;
  bind_roots(data, &edits.join("roots.json"))?;
  for file in metadata::files(&edits.join("schemas"), "json")? {
    let module = metadata::stem(&file)?;
    if module == visio::MODULE {
      continue;
    }
    let schema = data
      .schemas
      .values_mut()
      .find(|s| s.module_name == module)
      .ok_or_else(|| format!("{}: missing schema {module}", file.display()))?;
    let rules: extensions::Extensions = metadata::read(&file)?;
    rules
      .apply(schema)
      .map_err(|e| format!("{}: {e}", file.display()))?;
  }
  Ok(())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct NamespaceEdits {
  default_namespace: Vec<String>,
  element_prefixes: BTreeMap<String, String>,
  read_aliases: BTreeMap<String, Vec<String>>,
  #[serde(deserialize_with = "crate::metadata::declared")]
  additional: Vec<OpenXmlNamespace>,
}

impl NamespaceEdits {
  // A local type can describe an element in a different namespace. Change
  // the element name before resolving children, particles and typed entries.
  fn bind_element_prefixes(
    &self,
    data: &mut Data,
    renamed: &mut HashMap<String, String>,
  ) -> Result<()> {
    for (name, prefix) in &self.element_prefixes {
      let (ty, tag) = name
        .split_once('/')
        .ok_or_else(|| format!("invalid type {name}"))?;
      let (_, local) = tag
        .split_once(':')
        .ok_or_else(|| format!("invalid element {tag}"))?;
      let replacement = format!("{ty}/{prefix}:{local}");
      if !data.namespaces.iter().any(|n| n.prefix == *prefix) {
        return Err(format!("unknown element prefix {prefix}").into());
      }
      if data
        .schemas
        .values()
        .flat_map(|s| &s.types)
        .any(|t| t.name == replacement)
      {
        return Err(format!("element already declared: {replacement}").into());
      }
      let mut matches = data
        .schemas
        .values_mut()
        .flat_map(|s| &mut s.types)
        .filter(|t| &t.name == name);
      let (Some(item), None) = (matches.next(), matches.next()) else {
        return Err(format!("expected one declaration for {name}").into());
      };
      item.name.clone_from(&replacement);
      // XSD refinement may already have changed the type portion. Both
      // upstream and refined references are resolved in a single lookup.
      for target in renamed.values_mut() {
        if target == name {
          target.clone_from(&replacement);
        }
      }
      renamed.insert(name.clone(), replacement);
    }
    Ok(())
  }

  fn apply(self, namespaces: &mut Vec<OpenXmlNamespace>) -> Result<()> {
    fn primary<'a>(
      items: &'a mut [OpenXmlNamespace],
      prefix: &str,
    ) -> Result<&'a mut OpenXmlNamespace> {
      items
        .iter_mut()
        .find(|n| n.prefix == prefix)
        .ok_or_else(|| format!("unknown namespace prefix {prefix}").into())
    }
    for prefix in self.default_namespace {
      let ns = primary(namespaces, &prefix)?;
      if ns.default_namespace {
        return Err(format!("{prefix} is already a default namespace").into());
      }
      ns.default_namespace = true;
    }
    for (prefix, aliases) in self.read_aliases {
      primary(namespaces, &prefix)?.read_aliases.extend(aliases);
    }
    for mut ns in self.additional {
      ns.supplemental = true;
      namespaces.push(ns);
    }
    Ok(())
  }
}

/// Some upstream root bindings are implicit (styles), or only present in
/// OPC XSDs (core properties). Resolve both to ordinary typed entries.
fn bind_roots(data: &mut Data, file: &Path) -> Result<()> {
  let roots: BTreeMap<String, Vec<String>> = metadata::read(file)?;
  for (name, mut parts) in roots {
    let mut matches = data
      .schemas
      .iter()
      .flat_map(|(module, schema)| schema.types.iter().map(move |ty| (module, ty)))
      .filter(|(_, ty)| ty.name == name);
    let (module, ty) = matches
      .next()
      .ok_or_else(|| format!("missing root {name}"))?;
    if matches.next().is_some() || parts.is_empty() {
      return Err(format!("ambiguous or empty root binding {name}").into());
    }
    let entries = data.typed.entry(module.clone()).or_default();
    let entry = if let Some(item) = entries.iter_mut().find(|t| t.name == name) {
      if !item.part_class_name.is_empty() || !item.shared_parts.is_empty() {
        return Err(format!("already bound root {name}").into());
      }
      item
    } else {
      entries.push(TypedSchema {
        name,
        class_name: ty.class_name.clone(),
        ..Default::default()
      });
      entries.last_mut().unwrap()
    };
    if parts.len() == 1 {
      entry.part_class_name = parts.pop().unwrap()
    } else {
      entry.shared_parts = parts
    }
  }
  Ok(())
}

fn write_map<T: serde::Serialize>(dir: &Path, values: &BTreeMap<String, T>) -> Result<()> {
  fs::create_dir(dir)?;
  for (key, v) in values {
    if key.is_empty() || key.contains(['/', '\\', ':']) {
      return Err(format!("invalid data key {key}").into());
    }
    fs::write(dir.join(format!("{key}.json")), metadata::encode(v)?)?;
  }
  Ok(())
}

fn stage(upstream: &Path, stage: &Path) -> Result<()> {
  let files = paths(upstream)?;
  let digest = fingerprint(upstream, &files)?;
  eprintln!("{} upstream files, SHA-256 {}", files.len(), digest.trim());
  let (mut data, originals) = Data::import(upstream)?;
  merge(&mut data, &workspace().join("schemas"))?;
  fs::create_dir(stage)?;
  write_map(&stage.join("schemas"), &data.schemas)?;
  write_map(&stage.join("typed"), &data.typed)?;
  write_map(&stage.join("parts"), &data.parts)?;
  fs::write(
    stage.join("namespaces.json"),
    metadata::encode(&data.namespaces)?,
  )?;
  fs::write(
    stage.join("typed/namespaces.json"),
    metadata::encode(&data.typed_namespaces)?,
  )?;
  originals.restore(upstream, stage)?;
  for path in files.iter().filter(|p| auxiliary(p)) {
    fs::copy(upstream.join(path), stage.join(path))?;
  }
  fs::write(stage.join("upstream.sha256"), digest)?;
  eprintln!(
    "{} schemas, {} parts, {} typed files",
    data.schemas.len(),
    data.parts.len(),
    data.typed.len()
  );
  Ok(())
}

pub fn sync(upstream: &Path, write: bool) -> Result<usize> {
  let root = workspace().join("data");
  if upstream.join("upstream.sha256").exists()
    || (root.exists() && upstream.canonicalize()? == root.canonicalize()?)
  {
    return Err("pass the upstream Open XML SDK data directory, not generated data".into());
  }
  let tmp = Stage::new()?;
  let next = tmp.0.join("data");
  stage(upstream, &next)?;
  // Reject broken references, ambiguous choices and invalid bindings before
  // changing any checked-in file.
  model::load(&tmp.0)?;
  let old = if root.exists() {
    paths(&root)?
  } else {
    BTreeSet::new()
  };
  let new = paths(&next)?;
  if let Some(path) = old.difference(&new).next() {
    return Err(
      format!(
        "{} is no longer produced, review its removal before syncing",
        root.join(path).display()
      )
      .into(),
    );
  }
  let count = publish(&root, &next, &old, &new, write)?;
  eprintln!(
    "{} data files, {count} {}",
    new.len(),
    if write { "changed" } else { "would change" }
  );
  Ok(count)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn element_prefix_edits_follow_refined_names_and_reject_collisions() -> Result<()> {
    let original = "d:Generic/d:ext";
    let refined = "d:Extension/d:ext";
    let actual = "d:Extension/a:ext";
    let rules = NamespaceEdits {
      element_prefixes: BTreeMap::from([(refined.into(), "a".into())]),
      default_namespace: vec![],
      read_aliases: BTreeMap::new(),
      additional: vec![],
    };
    let mut data = Data::default();
    let declaration = |name: &str| OpenXmlSchemaType {
      name: name.into(),
      ..Default::default()
    };
    let mut names = HashMap::from([(original.into(), refined.into())]);
    data
      .schemas
      .entry("d".into())
      .or_default()
      .types
      .push(declaration(refined));
    assert!(rules.bind_element_prefixes(&mut data, &mut names).is_err());
    data.namespaces.push(OpenXmlNamespace {
      prefix: "a".into(),
      ..Default::default()
    });
    data
      .schemas
      .entry("a".into())
      .or_default()
      .types
      .push(declaration(actual));
    assert!(rules.bind_element_prefixes(&mut data, &mut names).is_err());
    data.schemas.remove("a");
    rules.bind_element_prefixes(&mut data, &mut names)?;
    assert_eq!(data.schemas["d"].types[0].name, actual);
    assert_eq!(names[original], actual);
    assert_eq!(names[refined], actual);
    Ok(())
  }

  #[test]
  fn source_identity_covers_paths_and_uninterpreted_metadata() -> Result<()> {
    let source = Stage::new()?;
    let root = &source.0;
    fs::create_dir(root.join("schemas"))?;
    fs::write(root.join("schemas/types.json"), "{}")?;
    let digest = |root| fingerprint(root, &paths(root)?);
    let initial = digest(root)?;
    fs::write(root.join("schemas/.editor.json"), "not metadata")?;
    assert_eq!(initial, digest(root)?);
    assert_eq!(
      metadata::files(&root.join("schemas"), "json")?,
      [root.join("schemas/types.json")]
    );
    fs::write(root.join("notes.txt"), "a")?;
    let added = digest(root)?;
    assert_ne!(initial, added);
    fs::write(root.join("notes.txt"), "b")?;
    let edited = digest(root)?;
    assert_ne!(added, edited);
    fs::rename(root.join("notes.txt"), root.join("notes.md"))?;
    assert_ne!(edited, digest(root)?);
    assert_eq!(
      paths(root)?
        .into_iter()
        .filter(|path| auxiliary(path))
        .collect::<Vec<_>>(),
      [PathBuf::from("notes.md")]
    );
    fs::create_dir(root.join("another-collection"))?;
    assert!(paths(root).is_err());
    Ok(())
  }
}
