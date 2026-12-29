//
// -----------------------------------------------------------------------------
//  THIS FILE WAS @generated AUTOMATICALLY. DO NOT MODIFY THIS FILE MANUALLY.
// -----------------------------------------------------------------------------
//

#[doc(hidden)]
#[derive(ooxmlsdk_derive::SdkPart)]
#[sdk(part_handle_spec)]
pub struct VisioSolutionsPartSpec {
  pub(crate) root_element:
    crate::sdk::PartRoot<crate::schemas::schemas_microsoft_com_office_visio_2012_main::Solutions>,
  pub(crate) visio_solution_parts:
    crate::sdk::RepeatedPart<crate::parts::visio_solution_part::VisioSolutionPart>,
}
pub type VisioSolutionsPart = crate::sdk::PartHandle<VisioSolutionsPartSpec>;
