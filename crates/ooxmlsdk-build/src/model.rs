//! Resolve the merged metadata into Rust declarations in memory.
mod bindings;
pub(crate) mod context;
pub(crate) mod schemas;
pub(crate) mod types;

use crate::Result;
use crate::model::{context::Context, schemas::gen_schemas};
use crate::sdk_code::codegen_ir::annotate_estimated_type_sizes;
use crate::sdk_code::codegen_ir_builder::build_codegen_ir;
use crate::sdk_code::schemas::CodegenContext;
use std::path::Path;

pub struct Model {
  pub schemas: Vec<crate::sdk_code::codegen_ir::SchemaModuleDecl>,
  pub parts: Vec<crate::sdk_code::part_codegen_ir::PartModuleDecl>,
  pub namespaces: Vec<types::Namespace>,
}

pub fn load(root: &Path) -> Result<Model> {
  // Once the normalized schemas carry their bindings, the source particles
  // and validator metadata can be released before constructing the Rust IR.
  let (parts, schemas, namespaces) = {
    let source = Context::new(&root.join("data"))?;
    let schemas = gen_schemas(&source)?;
    (
      source.parts,
      schemas,
      schemas::gen_namespaces(source.namespaces),
    )
  };
  let codegen_context = CodegenContext::new_with_namespaces(&schemas, &namespaces);

  let mut modules = Vec::with_capacity(schemas.len());
  for schema in &schemas {
    let mut ir = build_codegen_ir(schema, &codegen_context).map_err(|err| {
      format!(
        "failed to build codegen IR for {}: {err}",
        schema.module_name
      )
    })?;
    bindings::apply(&codegen_context, schema, &mut ir)?;
    annotate_estimated_type_sizes(&mut ir);
    modules.push(ir);
  }

  Ok(Model {
    schemas: modules,
    parts,
    namespaces,
  })
}
