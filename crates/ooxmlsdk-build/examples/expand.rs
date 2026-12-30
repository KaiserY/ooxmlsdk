//! Inspect the actual SDK derives without requiring nightly rustc or expanding unrelated code.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use ooxmlsdk_build::Result;
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::{DeriveInput, Item, Token, UseTree, punctuated::Punctuated};

#[path = "../../ooxmlsdk-derive/src/lib.rs"]
mod derive;

fn expand(kind: &str, input: &DeriveInput) -> syn::Result<TokenStream> {
  use derive::*;
  match kind {
    "SdkEnum" => sdk_enum::expand_sdk_enum(input),
    "SdkType" => sdk_type::expand_sdk_type(input),
    "SdkPart" => sdk_part::expand_sdk_part(input),
    "SdkPartRef" => sdk_part_ref::expand_sdk_part_ref(input),
    "SdkPackage" => sdk_package::expand_sdk_package(input),
    "SdkXmlNamespace" => sdk_xml_namespace::expand_sdk_xml_namespace(input),
    _ => Err(syn::Error::new_spanned(
      input,
      format!("unknown derive {kind}"),
    )),
  }
}

// Match the pre-rustc expansion counts used for SDK size comparisons.
fn token_count(tokens: TokenStream) -> usize {
  tokens
    .into_iter()
    .map(|t| match t {
      TokenTree::Group(group) => 2 + token_count(group.stream()),
      _ => 1,
    })
    .sum()
}

fn module_file(src: &Path, module: &str) -> Result<PathBuf> {
  let dir = src.join("schemas");
  let direct = dir.join(format!("{module}.rs"));
  if direct.is_file() {
    return Ok(direct);
  }
  let modules = syn::parse_file(&fs::read_to_string(src.join("schemas.rs"))?)?;
  for item in modules.items {
    if let Item::Mod(m) = item
      && m.ident == module
      && let Some((_, items)) = m.content
      && let [Item::Use(import)] = &items[..]
      && let UseTree::Path(path) = &import.tree
      && let UseTree::Path(target) = &*path.tree
    {
      return Ok(dir.join(format!("{}.rs", target.ident)));
    }
  }
  Err(format!("unknown schema module {module}").into())
}

fn sources(src: &Path, file: Option<String>, module: Option<String>) -> Result<Vec<PathBuf>> {
  match (file, module) {
    (Some(_), Some(_)) => Err("choose --module or --file".into()),
    (Some(name), None) => Ok(vec![src.join(name)]),
    (None, Some(module)) => Ok(vec![module_file(src, &module)?]),
    (None, None) => {
      let mut files = Vec::new();
      for dir in ["", "schemas", "parts"] {
        for entry in fs::read_dir(src.join(dir))? {
          let path = entry?.path();
          if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
          }
        }
      }
      files.sort();
      Ok(files)
    }
  }
}

fn run(src: &Path, mut args: impl Iterator<Item = String>) -> Result<()> {
  let (mut module, mut file, mut ty, mut stats) = (None, None, None, false);
  while let Some(arg) = args.next() {
    match arg.as_str() {
      "--module" if module.is_none() => module = Some(args.next().ok_or("missing module")?),
      "--file" if file.is_none() => file = Some(args.next().ok_or("missing file")?),
      "--type" if ty.is_none() => ty = Some(args.next().ok_or("missing type")?),
      "--stats" if !stats => stats = true,
      _ => return Err(format!("unexpected expand argument {arg}").into()),
    }
  }
  if !stats && ty.is_none() {
    return Err("expand requires --type or --stats".into());
  }
  let mut counts = BTreeMap::<String, (usize, usize)>::new();
  let mut output = None;
  for path in sources(src, file, module)? {
    let source = fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    if !source.contains("ooxmlsdk_derive::") {
      continue;
    }
    for item in syn::parse_file(&source)?.items {
      let (attrs, name) = match &item {
        Item::Struct(s) => (&s.attrs, &s.ident),
        Item::Enum(e) => (&e.attrs, &e.ident),
        _ => continue,
      };
      if ty.as_ref().is_some_and(|target| name != target) {
        continue;
      }
      for attr in attrs.iter().filter(|a| a.path().is_ident("derive")) {
        for path in attr.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)? {
          if path.segments.len() != 2 || path.segments[0].ident != "ooxmlsdk_derive" {
            continue;
          }
          let kind = path.segments[1].ident.to_string();
          let input = syn::parse2(item.to_token_stream())?;
          let tokens = expand(&kind, &input)?;
          if stats {
            let (items, size) = counts.entry(kind).or_default();
            *items += 1;
            *size += token_count(tokens);
          } else {
            if output.is_some() {
              return Err(format!("ambiguous type {name}, specify --module or --file").into());
            }
            output = Some(format!(
              "// ===== {kind}: {name} =====\n{}\n",
              prettyplease::unparse(&syn::parse2(tokens)?)
            ));
          }
        }
      }
    }
  }
  if let Some(output) = output {
    println!("{output}");
  } else if !counts.is_empty() {
    let mut total = 0;
    for (kind, (items, tokens)) in counts {
      println!("{kind} {items} items, {tokens} tokens");
      total += tokens;
    }
    println!("Total {total} tokens");
  } else {
    return Err("no matching SDK derive found".into());
  }
  Ok(())
}

fn main() -> Result<()> {
  run(
    &ooxmlsdk_build::workspace().join("crates/ooxmlsdk/src"),
    std::env::args().skip(1),
  )
}
