use proc_macro2::TokenStream;
use quote::quote;
use syn::{Ident, Type, parse_str};

use crate::Result;
use crate::sdk_code::part_codegen_ir::{PartChildCardinality, PartModuleDecl};

pub fn gen_part_module(part: &PartModuleDecl) -> Result<TokenStream> {
  let name: Ident = parse_str(&part.struct_name)?;
  let mut fields = Vec::new();
  if let Some(root) = &part.root_element_type {
    let root_ty: Type = parse_str(root)?;
    fields.push(quote! {
      pub(crate) root_element: crate::sdk::PartRoot<#root_ty>,
    });
  }

  for field in &part.fields {
    let accessor = field.rust_name.as_str();
    let ident: Ident = parse_str(accessor)?;
    let ty = part_child_field_type(field.cardinality, &parse_str(&field.rust_type)?);
    let main = (part.main_part_accessor_name.as_deref() == Some(accessor))
      .then(|| quote! { #[sdk(package_main(accessor = #accessor))] });
    let kind = (field.cardinality == PartChildCardinality::RequiredRepeated
      || (part.is_package && field.cardinality != PartChildCardinality::Optional))
      .then(|| {
        let kind = part_child_kind_value(field.cardinality);
        quote! { #[sdk(part_child(kind = #kind))] }
      });
    fields.push(quote! {
      #main
      #kind
      pub(crate) #ident: #ty,
    });
  }

  if part.is_package {
    return Ok(quote! {
      #[derive(Debug, ooxmlsdk_derive::SdkPackage)]
      pub struct #name {
        pub(crate) storage: crate::common::SdkPackageStorage,
        pub(crate) open_settings: crate::sdk::OpenSettings,
        pub(crate) root_elements: crate::sdk::PartRootCache,
        #( #fields )*
      }
    });
  }

  let spec: Ident = parse_str(&format!("{}Spec", part.struct_name))?;
  Ok(quote! {
    #[doc(hidden)]
    #[derive(ooxmlsdk_derive::SdkPart)]
    #[sdk(part_handle_spec)]
    pub struct #spec {
      #( #fields )*
    }
    pub type #name = crate::sdk::PartHandle<#spec>;
  })
}

fn part_child_field_type(cardinality: PartChildCardinality, part_ty: &Type) -> TokenStream {
  match cardinality {
    PartChildCardinality::Optional => quote! { crate::sdk::OptionalPart<#part_ty> },
    PartChildCardinality::Required => quote! { crate::sdk::RequiredPart<#part_ty> },
    PartChildCardinality::Repeated | PartChildCardinality::RequiredRepeated => {
      quote! { crate::sdk::RepeatedPart<#part_ty> }
    }
  }
}

fn part_child_kind_value(cardinality: PartChildCardinality) -> &'static str {
  match cardinality {
    PartChildCardinality::Optional => "optional",
    PartChildCardinality::Required => "required",
    PartChildCardinality::Repeated => "repeated",
    PartChildCardinality::RequiredRepeated => "required_repeated",
  }
}

pub fn gen_parts_mod(parts: &[PartModuleDecl]) -> Result<TokenStream> {
  let mut mod_list = Vec::new();
  let mut part_ref_variants: Vec<TokenStream> = vec![];

  for part in parts {
    let mod_ident: Ident = parse_str(&part.module_name)?;
    let struct_ident: Ident = parse_str(&part.struct_name)?;
    mod_list.push(quote! { pub mod #mod_ident; });
    if part.is_package {
      continue;
    }
    let part_ty = quote! { crate::parts::#mod_ident::#struct_ident };

    let relationship_type = part.relationship_type.as_str();
    let path_prefix = part.path_prefix.as_str();
    let content_type = part.content_type.as_str();
    let target_name = part.target_name.as_str();
    let extension = part.extension.as_str();
    let path_prefix_attr = if path_prefix == "." {
      quote! {}
    } else {
      quote! { , path_prefix = #path_prefix }
    };
    let content_type_attr = if content_type.is_empty() {
      quote! {}
    } else {
      quote! { , content_type = #content_type }
    };
    let extension_attr = if extension.is_empty() {
      quote! {}
    } else {
      quote! { , extension = #extension }
    };
    let root_attr = if let Some(root_type) = &part.root_element_type {
      let root_ty: Type = parse_str(root_type)?;
      let root_content_type = root_part_content_type(part);
      let root_content_type_attr = if root_content_type == content_type {
        quote! {}
      } else {
        quote! { , content_type = #root_content_type }
      };
      quote! {
        , root(
          element = #root_ty
          #root_content_type_attr
        )
      }
    } else {
      quote! {}
    };
    part_ref_variants.push(quote! {

      #[sdk(
        relationship_type = #relationship_type,
        target_name = #target_name
        #path_prefix_attr
        #content_type_attr
        #extension_attr
        #root_attr
      )]
      #struct_ident(#part_ty),
    });
  }

  Ok(quote! {
    #( #mod_list )*
    pub mod extended_part;
    #[path = "part_graph.rs"]
    pub mod graph;

    #[derive(Clone, Debug, Eq, Hash, PartialEq, ooxmlsdk_derive::SdkPartRef)]
    pub enum PartRef {
      #( #part_ref_variants )*
      ExtendedPart(crate::parts::extended_part::ExtendedPart),
    }

    #[derive(Clone, Debug)]
    pub struct IdPartPair<'a> {
      pub relationship_id: &'a str,
      pub part: PartRef,
    }

    impl<'a> IdPartPair<'a> {
      pub const fn new(relationship_id: &'a str, part: PartRef) -> Self {
        Self {
          relationship_id,
          part,
        }
      }
    }

    pub(crate) fn initialize_root_elements(
      storage: &mut crate::common::SdkPackageStorage,
      open_settings: &crate::sdk::OpenSettings,
    ) -> Result<crate::sdk::PartRootCache, crate::common::SdkError> {
      let root_elements = crate::sdk::PartRootCache::with_len(storage.parts().len());
      if matches!(
        open_settings.open_mode,
        crate::common::PackageOpenMode::Eager
      ) {
        for index in 0..storage.parts().len() {
          let part_slot = crate::common::PartSlot::from_index(index);
          if let Some(root_element) =
            crate::parts::PartRootElement::from_part_slot(storage, part_slot, open_settings)?
          {
            let _ = root_elements.cache_loaded(part_slot, root_element);
          }
        }
      }
      Ok(root_elements)
    }

    pub(crate) fn load_all_part_roots<P>(
      package: &mut P,
    ) -> Result<(), crate::common::SdkError>
    where
      P: crate::sdk::SdkPackage,
    {
      validate_missing_internal_relationships(package)?;
      load_part_roots(package)
    }

    pub(crate) fn load_part_roots<P: crate::sdk::SdkPackage>(package:&P) -> Result<(),crate::common::SdkError> {
      let part_count = crate::sdk::SdkPackage::storage(package).parts().len();
      for index in 0..part_count {
        let part_slot = crate::common::PartSlot::from_index(index);
        if crate::sdk::SdkPackage::storage(package).part(part_slot).is_none()
          || crate::sdk::SdkPackage::is_root_element_loaded(package, part_slot)
        {
          continue;
        }

        let root_element = crate::parts::PartRootElement::from_part_slot(
          crate::sdk::SdkPackage::storage(package),
          part_slot,
          crate::sdk::SdkPackage::open_settings(package),
        )?;
        if let Some(root_element) = root_element {
          let _ = crate::sdk::SdkPackage::cache_root_element(
            package,
            part_slot,
            root_element,
          );
        }
      }

      Ok(())
    }

    fn validate_missing_internal_relationships<P>(
      package: &P,
    ) -> Result<(), crate::common::SdkError>
    where
      P: crate::sdk::SdkPackage,
    {
      let storage = crate::sdk::SdkPackage::storage(package);
      let open_settings = crate::sdk::SdkPackage::open_settings(package);

      for relationship in storage.package_relationships().iter() {
        validate_missing_internal_relationship(open_settings, relationship)?;
      }

      for part in storage.parts().iter().filter(|part| !part.is_deleted()) {
        for relationship in part.relationships().iter() {
          validate_missing_internal_relationship(open_settings, relationship)?;
        }
      }

      Ok(())
    }

    fn validate_missing_internal_relationship(
      open_settings: &crate::sdk::OpenSettings,
      relationship: &crate::common::RelationshipInfo,
    ) -> Result<(), crate::common::SdkError>
    {
      if !matches!(
        relationship.target_kind(),
        crate::common::RelationshipTargetKind::Missing
      ) || should_ignore_missing_relationship(open_settings, relationship)
      {
        return Ok(());
      }

      Err(crate::common::SdkError::CommonError(format!(
        "relationship {} targets missing part {}",
        relationship.id(),
        relationship.target()
      )))
    }

    fn should_ignore_missing_relationship(
      open_settings: &crate::sdk::OpenSettings,
      relationship: &crate::common::RelationshipInfo,
    ) -> bool
    {
      if relationship.reference_kind() == Some(crate::common::ReferenceRelationshipKind::Hyperlink) {
        return relationship.target().strip_prefix('#').is_some_and(|fragment| !fragment.is_empty());
      }

      open_settings.ignore_calculation_chain_part_relationship
        && relationship.relationship_type_bytes()
          == b"http://schemas.openxmlformats.org/officeDocument/2006/relationships/calcChain"
    }

    pub fn save_package<P, W>(
      package: &P,
      writer: W,
    ) -> Result<(), crate::common::SdkError>
    where
      P: crate::sdk::SdkPackage,
      W: std::io::Write + std::io::Seek,
    {
      use std::io::Write as _;

      crate::sdk::prepare_part_roots_for_save(package)?;
      let mut zip = zip::ZipWriter::new(writer);
      let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o755);
      let storage = crate::sdk::SdkPackage::storage(package);
      storage.configure_zip_writer(&mut zip)?;

      let mut xml = Vec::with_capacity(crate::sdk::XML_PART_CAPACITY);
      for entry in storage.package_save_entries() {
        match entry {
          crate::common::PackageSaveEntry::ArchivedExtra(entry_index) => {
            storage.raw_copy_archived_extra(entry_index, &mut zip)?;
          }
          crate::common::PackageSaveEntry::ContentTypes => {
            xml.clear();
            crate::sdk::SdkType::write_to(storage.content_types(), &mut xml)?;
            zip.start_file("[Content_Types].xml", options)?;
            zip.write_all(&xml)?;
          }
          crate::common::PackageSaveEntry::PackageRelationships => {
            let relationships = storage.package_relationships();
            if let Some(entry_index) = relationships.raw_archive_entry_index() {
              storage.raw_copy_archive_entry(entry_index, "_rels/.rels", &mut zip)?;
            } else {
              let bytes = relationships.bytes_in(&mut xml)?;
              zip.start_file("_rels/.rels", options)?;
              zip.write_all(bytes)?;
            }
          }
          crate::common::PackageSaveEntry::PartRelationships(part_id) => {
            let part = storage.part(part_id).ok_or_else(|| {
              crate::common::SdkError::CommonError(format!(
                "part id {part_id:?} is not present in package storage"
              ))
            })?;
            let relationships = storage.relationships(part_id).ok_or_else(|| {
              crate::common::SdkError::CommonError(format!(
                "part id {part_id:?} has no relationship set"
              ))
            })?;
            let rels_path = crate::common::part_relationships_path(part.path());
            if let Some(entry_index) = relationships.raw_archive_entry_index() {
              storage.raw_copy_archive_entry(entry_index, &rels_path, &mut zip)?;
            } else {
              let bytes = relationships.bytes_in(&mut xml)?;
              zip.start_file(&rels_path, options)?;
              zip.write_all(bytes)?;
            }
          }
          crate::common::PackageSaveEntry::Part(part_id) => {
            let part = storage.part(part_id).ok_or_else(|| {
              crate::common::SdkError::CommonError(format!(
                "part id {part_id:?} is not present in package storage"
              ))
            })?;
            if crate::sdk::SdkPackage::root_element_requires_serialization(package, part_id) {
              xml.clear();
              crate::sdk::SdkPackage::root_element(package, part_id)
                .ok_or(crate::common::SdkError::StalePart)?
                .write_to(&mut xml)?;
              zip.start_file(part.path(), options)?;
              zip.write_all(&xml)?;
            } else if !storage.raw_copy_part(part_id, &mut zip)? {
              zip.start_file(part.path(), options)?;
              zip.write_all(storage.part_bytes(part_id)?)?;
            }
          }
        }
      }

      zip.finish()?;
      Ok(())
    }

    pub fn save_package_to_file<P>(
      package: &P,
      path: &std::path::Path,
    ) -> Result<(), crate::common::SdkError>
    where
      P: crate::sdk::SdkPackage,
    {
      use std::io::Write as _;

      let (temporary_path, mut file) = crate::common::create_package_temp_file(path)?;
      let write_result = (|| {
        let mut writer = std::io::BufWriter::new(&mut file);
        save_package(package, &mut writer)?;
        writer.flush()?;
        drop(writer);
        Ok::<(), crate::common::SdkError>(())
      })();
      if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temporary_path);
        return Err(error);
      }
      drop(file);

      if let Err(error) = crate::common::replace_package_file(&temporary_path, path) {
        let _ = std::fs::remove_file(&temporary_path);
        return Err(error);
      }
      Ok(())
    }
  })
}

fn root_part_content_type(part: &PartModuleDecl) -> &str {
  if !part.content_type.is_empty() {
    return part.content_type.as_str();
  }

  match part.struct_name.as_str() {
    "MainDocumentPart" => {
      "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"
    }
    "WorkbookPart" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
    "PresentationPart" => {
      "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"
    }
    _ => "",
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::sdk_code::part_codegen_ir::{PartChildCardinality, PartFieldDecl, PartModuleDecl};

  #[test]
  fn generates_part_handle_from_codegen_ir() {
    let part = PartModuleDecl {
      module_name: "main_document_part".to_string(),
      struct_name: "MainDocumentPart".to_string(),
      relationship_type: "rel".to_string(),
      path_prefix: "word".to_string(),
      ..Default::default()
    };

    let rendered = gen_part_module(&part).unwrap().to_string();
    assert!(rendered.contains("pub struct MainDocumentPartSpec"));
    assert!(
      rendered.contains(
        "pub type MainDocumentPart = crate :: sdk :: PartHandle < MainDocumentPartSpec >"
      )
    );
    assert!(rendered.contains("ooxmlsdk_derive :: SdkPart"));
    assert!(!rendered.contains("impl crate :: sdk :: SdkPart for MainDocumentPart"));
    assert!(!rendered.contains("pub fn relationships"));
  }

  #[test]
  fn generates_root_element_marker_for_xml_part() {
    let part = PartModuleDecl {
      module_name: "main_document_part".to_string(),
      struct_name: "MainDocumentPart".to_string(),
      relationship_type:
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument"
          .to_string(),
      root_element_type: Some(
        "crate::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main::Document"
          .to_string(),
      ),
      ..Default::default()
    };

    let rendered = gen_part_module(&part).unwrap().to_string();
    assert!(rendered.contains("PartRoot"));
    assert!(rendered.contains("MainDocumentPart"));
    assert!(!rendered.contains("as_main_document_part"));
  }

  #[test]
  fn generates_child_part_markers() {
    let part = PartModuleDecl {
      module_name: "main_document_part".to_string(),
      struct_name: "MainDocumentPart".to_string(),
      relationship_type: "rel".to_string(),
      fields: vec![
        PartFieldDecl {
          rust_name: "theme_part".to_string(),
          rust_type: "crate::parts::theme_part::ThemePart".to_string(),
          cardinality: PartChildCardinality::Optional,
        },
        PartFieldDecl {
          rust_name: "custom_xml_parts".to_string(),
          rust_type: "crate::parts::custom_xml_part::CustomXmlPart".to_string(),
          cardinality: PartChildCardinality::Repeated,
        },
      ],
      ..Default::default()
    };

    let rendered = gen_part_module(&part).unwrap().to_string();
    assert!(rendered.contains("OptionalPart < crate :: parts :: theme_part :: ThemePart >"));
    assert!(
      rendered.contains("RepeatedPart < crate :: parts :: custom_xml_part :: CustomXmlPart >")
    );
    assert!(!rendered.contains("child_part_by_relationship_type"));
    assert!(!rendered.contains("child_parts_by_relationship_type"));
  }

  #[test]
  fn generates_part_ref_enum_from_codegen_ir() {
    let part = PartModuleDecl {
      module_name: "main_document_part".to_string(),
      struct_name: "MainDocumentPart".to_string(),
      relationship_type:
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument"
          .to_string(),
      root_element_type: Some(
        "crate::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main::Document"
          .to_string(),
      ),
      ..Default::default()
    };

    let rendered = gen_parts_mod(&[part]).unwrap().to_string();
    assert!(rendered.contains("pub enum PartRef"));
    assert!(rendered.contains("ooxmlsdk_derive :: SdkPartRef"));
    assert!(
      rendered.contains(
        "relationship_type = \"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\""
      )
    );
    assert!(rendered.contains("root ("));
    assert!(rendered.contains("pub mod extended_part"));
    assert!(
      rendered
        .contains("MainDocumentPart (crate :: parts :: main_document_part :: MainDocumentPart)")
    );
    assert!(rendered.contains("ExtendedPart (crate :: parts :: extended_part :: ExtendedPart)"));
    assert!(!rendered.contains("PartRefDowncast"));
    assert!(!rendered.contains("pub fn downcast"));
    assert!(rendered.contains("pub struct IdPartPair < 'a >"));
    assert!(!rendered.contains("define_part_root_element"));
    assert!(!rendered.contains("pub trait PartRootCache"));
    assert!(rendered.contains("pub (crate) fn initialize_root_elements"));
    assert!(rendered.contains("PackageOpenMode :: Eager"));
    assert!(rendered.contains(
      "element = crate :: schemas :: schemas_openxmlformats_org_wordprocessingml_2006_main :: Document"
    ));
    assert!(!rendered.contains("as_main_document_part"));
  }

  #[test]
  fn generates_package_module_with_storage_fields() {
    let part = PartModuleDecl {
      module_name: "wordprocessing_document".to_string(),
      struct_name: "WordprocessingDocument".to_string(),
      is_package: true,
      main_part_accessor_name: Some("main_document_part".to_string()),
      fields: vec![PartFieldDecl {
        rust_name: "main_document_part".to_string(),
        rust_type: "crate::parts::main_document_part::MainDocumentPart".to_string(),
        cardinality: PartChildCardinality::Required,
      }],
      ..Default::default()
    };

    let rendered = gen_part_module(&part).unwrap().to_string();
    assert!(rendered.contains("ooxmlsdk_derive :: SdkPackage"));
    assert!(rendered.contains("storage : crate :: common :: SdkPackageStorage"));
    assert!(!rendered.contains("main_part_id"));
    assert!(rendered.contains("root_elements : crate :: sdk :: PartRootCache"));
    assert!(rendered.contains("package_main"));
    assert!(rendered.contains(
      "main_document_part : crate :: sdk :: RequiredPart < crate :: parts :: main_document_part :: MainDocumentPart >"
    ));
    assert!(!rendered.contains("fallback_parts"));
    assert!(!rendered.contains("relationship_order"));
    assert!(!rendered.contains("modeled_relationships"));
    assert!(!rendered.contains("ooxmlsdk_derive :: SdkPart"));
  }

  #[test]
  fn excludes_packages_from_part_ref_enum() {
    let package = PartModuleDecl {
      module_name: "wordprocessing_document".to_string(),
      struct_name: "WordprocessingDocument".to_string(),
      is_package: true,
      ..Default::default()
    };
    let part = PartModuleDecl {
      module_name: "main_document_part".to_string(),
      struct_name: "MainDocumentPart".to_string(),
      relationship_type:
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument"
          .to_string(),
      ..Default::default()
    };

    let rendered = gen_parts_mod(&[package, part]).unwrap().to_string();
    assert!(rendered.contains("pub mod wordprocessing_document"));
    assert!(!rendered.contains("WordprocessingDocument (& 'a"));
    assert!(rendered.contains("MainDocumentPart (crate :: parts"));
    assert!(!rendered.contains("impl crate :: parts :: PartRootCache"));
  }
}
