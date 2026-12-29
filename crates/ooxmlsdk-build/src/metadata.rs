//! Read and write the source model, preserving the upstream JSON spelling.
mod keys;
pub(crate) mod open_xml;

use self::keys::check_keys;
use self::open_xml::*;
use crate::Result;
use heck::ToSnakeCase;
use serde::{Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn files(dir: &Path, extension: &str) -> Result<Vec<PathBuf>> {
  let mut files = Vec::new();
  for entry in fs::read_dir(dir).map_err(|err| format!("{}: {err}", dir.display()))? {
    let entry = entry?;
    if !entry.file_name().as_encoded_bytes().starts_with(b".")
      && entry.file_type()?.is_file()
      && entry.path().extension().is_some_and(|ext| ext == extension)
    {
      files.push(entry.path());
    }
  }
  files.sort();
  Ok(files)
}

pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
  let bytes = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
  check_keys(path, &bytes)?;
  serde_json::from_slice(&bytes).map_err(|err| format!("{}: {err}", path.display()).into())
}

/// Upstream metadata can acquire fields before the generator understands
/// them. Retain these on their original record, including nested validators.
/// Local rules reuse a few of the same records, but typos there are errors.
pub(crate) trait Metadata {
  fn collect_extra(&self, fields: &mut BTreeSet<String>);
}

impl<T: Metadata> Metadata for Vec<T> {
  fn collect_extra(&self, fields: &mut BTreeSet<String>) {
    for entry in self {
      entry.collect_extra(fields);
    }
  }
}

macro_rules! record {
  ($ty:ident $(, $child:ident)*) => {
    impl Metadata for $ty {
      fn collect_extra(&self, fields: &mut BTreeSet<String>) {
        for key in self.extra.keys() {
          fields.insert(format!("{}.{key}", stringify!($ty)));
        }
        $(self.$child.collect_extra(fields);)*
      }
    }
  }
}
record!(OpenXmlPart, paths, children);
record!(OpenXmlPartPaths);
record!(OpenXmlPartChild);
record!(OpenXmlNamespace);
record!(TypedNamespace);
record!(TypedSchema);
record!(OpenXmlSchema, types, enums);
record!(OpenXmlSchemaEnum, facets);
record!(OpenXmlSchemaEnumFacet);
record!(
  OpenXmlSchemaType,
  attributes,
  validators,
  children,
  particle
);
record!(OpenXmlSchemaTypeAttribute, validators);
record!(OpenXmlSchemaTypeAttributeValidator, arguments);
record!(OpenXmlSchemaTypeAttributeValidatorArgument);
record!(OpenXmlSchemaTypeChild);
record!(OpenXmlSchemaTypeParticle, items, occurs);
record!(OpenXmlSchemaTypeParticleOccur);

/// Keep the original spelling of noncanonical upstream files if no local
/// rule changes their content. Ordinary SDK files need no extra storage.
#[derive(Default)]
pub(crate) struct Originals {
  files: Vec<(PathBuf, Vec<u8>, String)>,
}

impl Originals {
  pub fn restore(self, upstream: &Path, stage: &Path) -> Result<()> {
    for (path, raw, canonical) in self.files {
      let dest = stage.join(path.strip_prefix(upstream)?);
      if fs::read(&dest)? == canonical.as_bytes() {
        fs::write(dest, raw)?;
      }
    }
    Ok(())
  }
}

enum Source<'a> {
  Upstream(&'a mut Originals),
  Merged,
}

impl Source<'_> {
  fn read<T: DeserializeOwned + Serialize + Metadata>(&mut self, path: &Path) -> Result<T> {
    let bytes = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let value: T =
      serde_json::from_slice(&bytes).map_err(|err| format!("{}: {err}", path.display()))?;
    let mut fields = BTreeSet::new();
    value.collect_extra(&mut fields);
    if !fields.is_empty() {
      check_keys(path, &bytes)?;
      for name in fields {
        eprintln!("{}: preserving unrecognized {name}", path.display());
      }
    }
    // Explicit false, empty strings and missing fields may be distinct.
    if let Self::Upstream(originals) = self {
      let canonical = encode(&value)?;
      if canonical.as_bytes() != bytes {
        if serde_json::to_value(&value)? != serde_json::from_slice::<serde_json::Value>(&bytes)? {
          return Err(
            format!(
              "{}: the metadata model cannot preserve this upstream record",
              path.display()
            )
            .into(),
          );
        }
        originals.files.push((path.to_owned(), bytes, canonical));
      }
    }
    Ok(value)
  }
}

pub(crate) fn declared<'de, D, T>(input: D) -> std::result::Result<T, D::Error>
where
  D: serde::Deserializer<'de>,
  T: serde::Deserialize<'de> + Metadata,
{
  let value = T::deserialize(input)?;
  let mut fields = BTreeSet::new();
  value.collect_extra(&mut fields);
  if let Some(name) = fields.first() {
    return Err(serde::de::Error::custom(format!(
      "unknown local field {name}"
    )));
  }
  Ok(value)
}

pub(crate) fn encode<T: Serialize + ?Sized>(value: &T) -> Result<String> {
  let json = serde_json::to_string_pretty(value)?;
  let mut output = String::with_capacity(json.len());
  let mut start = 0;
  for (pos, ch) in json.match_indices(['<', '>', '+', '\'']) {
    output.push_str(&json[start..pos]);
    output.push_str(match ch {
      "<" => r"\u003C",
      ">" => r"\u003E",
      "+" => r"\u002B",
      _ => r"\u0027",
    });
    start = pos + 1;
  }
  output.push_str(&json[start..]);
  Ok(output)
}

/// Keyed by the original file stem. Converting the stem to a Rust identifier
/// is deliberately separate from spelling the path in a regenerated tree.
#[derive(Default)]
pub(crate) struct Data {
  pub schemas: BTreeMap<String, OpenXmlSchema>,
  pub parts: BTreeMap<String, OpenXmlPart>,
  pub typed: BTreeMap<String, Vec<TypedSchema>>,
  pub namespaces: Vec<OpenXmlNamespace>,
  pub typed_namespaces: Vec<TypedNamespace>,
}

pub(crate) fn stem(path: &Path) -> Result<&str> {
  path
    .file_stem()
    .and_then(|n| n.to_str())
    .ok_or_else(|| format!("invalid path {}", path.display()).into())
}

impl Data {
  pub fn read(root: &Path) -> Result<Self> {
    Self::load(root, Source::Merged)
  }

  pub fn import(root: &Path) -> Result<(Self, Originals)> {
    let mut originals = Originals::default();
    let data = Self::load(root, Source::Upstream(&mut originals))?;
    Ok((data, originals))
  }

  fn load(root: &Path, mut source: Source<'_>) -> Result<Self> {
    let mut data = Self {
      namespaces: source.read(&root.join("namespaces.json"))?,
      typed_namespaces: source.read(&root.join("typed/namespaces.json"))?,
      ..Default::default()
    };
    for file in files(&root.join("schemas"), "json")? {
      let key = stem(&file)?;
      let mut schema: OpenXmlSchema = source.read(&file)?;
      schema.module_name = key.to_snake_case();
      data.schemas.insert(key.to_owned(), schema);
    }
    for file in files(&root.join("parts"), "json")? {
      let key = stem(&file)?;
      let mut part: OpenXmlPart = source.read(&file)?;
      if part.name != key {
        return Err(
          format!(
            "{}: expected part {key}, found {}",
            file.display(),
            part.name
          )
          .into(),
        );
      }
      part.module_name = key.to_snake_case();
      data.parts.insert(key.to_owned(), part);
    }
    for file in files(&root.join("typed"), "json")? {
      let key = stem(&file)?;
      if key != "namespaces" {
        data.typed.insert(key.to_owned(), source.read(&file)?);
      }
    }
    Ok(data)
  }
}
#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn nested_unknown_metadata_survives_edits() {
    let mut record: OpenXmlSchema = serde_json::from_str(
      r#"{
      "TargetNamespace":"urn:test","NewFlag":false,
      "Types":[{"Name":"ex:CT/x:root","Attributes":[{"QName":":v",
        "Validators":[{"Name":"Other","NewRule":{"Only":42}}]}]}]
    }"#,
    )
    .unwrap();
    let mut fields = BTreeSet::new();
    record.collect_extra(&mut fields);
    assert_eq!(fields.len(), 2);
    record.types[0].class_name = "Root".into();
    let json = serde_json::to_value(&record).unwrap();
    assert_eq!(json["NewFlag"], false);
    assert_eq!(
      json["Types"][0]["Attributes"][0]["Validators"][0]["NewRule"]["Only"],
      42
    );
  }

  #[test]
  fn sync_detects_loss_of_explicit_values_even_on_unedited_upstream_files() -> Result<()> {
    let tmp = crate::output::Stage::new()?;
    let path = tmp.0.join("input.json");
    fs::write(&path, r#"{"Prefix":"v","Uri":"urn:test","NewFlag":false}"#)?;
    let mut originals = Originals::default();
    let mut input = Source::Upstream(&mut originals);
    let ns: OpenXmlNamespace = input.read(&path)?;
    assert_eq!(ns.extra["NewFlag"], false);
    fs::write(&path, r#"{"Prefix":"v","Uri":"urn:test","Version":""}"#)?;
    assert!(input.read::<OpenXmlNamespace>(&path).is_err());
    Ok(())
  }

  #[test]
  fn noncanonical_input_is_kept_only_when_unchanged() -> Result<()> {
    let input = crate::output::Stage::new()?;
    let output = crate::output::Stage::new()?;
    let json = r#"{"Uri":"urn:test","Prefix":"v"}"#;
    let mut originals = Originals::default();
    for (file, edited) in [("unchanged.json", false), ("edited.json", true)] {
      let path = input.0.join(file);
      fs::write(&path, json)?;
      let mut record: OpenXmlNamespace = Source::Upstream(&mut originals).read(&path)?;
      record.default_namespace = edited;
      fs::write(output.0.join(file), encode(&record)?)?;
    }
    originals.restore(&input.0, &output.0)?;
    assert_eq!(fs::read_to_string(output.0.join("unchanged.json"))?, json);
    assert!(read::<OpenXmlNamespace>(&output.0.join("edited.json"))?.default_namespace);
    Ok(())
  }

  #[test]
  fn local_maps_and_unknown_upstream_keys_must_be_distinct() -> Result<()> {
    let input = crate::output::Stage::new()?;
    let path = input.0.join("namespaces.json");
    fs::write(&path, r#"{"w":[],"w":["other"]}"#)?;
    let err = read::<BTreeMap<String, Vec<String>>>(&path).unwrap_err();
    assert!(err.to_string().contains("duplicate key"), "{err}");
    fs::write(
      &path,
      r#"{"Prefix":"p","Uri":"u","Extra":[{"ID":null,"\u0049D":1}]}"#,
    )?;
    let err = Source::Merged.read::<OpenXmlNamespace>(&path).unwrap_err();
    assert!(err.to_string().contains("duplicate key"), "{err}");
    Ok(())
  }

  #[test]
  fn checked_in_json_roundtrips_without_losing_metadata() -> Result<()> {
    // Run the same losslessness check as sync over every merged record,
    // including local schemas, optional fields and extension validators.
    Data::import(&crate::workspace().join("data"))?;
    Ok(())
  }
}
