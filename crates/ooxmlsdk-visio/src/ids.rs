use ooxmlsdk::common::SdkError;
use ooxmlsdk::parts::visio_document::VisioDocument as VisioPackage;
use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::Shapes;

use crate::package::read_root;
use crate::sheet::is_deleted;

/// Separate counters for pages, masters, and shapes. Each sequence starts at 1.
#[derive(Clone, Debug)]
pub struct Ids {
  next_page: u32,
  next_master: u32,
  next_shape: u32,
}

impl Default for Ids {
  fn default() -> Self {
    Self::new()
  }
}

impl Ids {
  pub fn new() -> Self {
    Self {
      next_page: 1,
      next_master: 1,
      next_shape: 1,
    }
  }

  /// Continue after the largest page, master, and shape id in the package.
  /// Master shortcuts share the master ids.
  ///
  /// Shape ids are read from page and master contents, grouped shapes included.
  /// Shapes with `Del="1"` are not counted. A counted id of `u32::MAX` is an
  /// error.
  pub fn from_package(package: &VisioPackage) -> Result<Self, SdkError> {
    let mut ids = Self::new();
    let document = package.visio_document_part()?;
    if let Some(pages_part) = document.visio_pages_part(package) {
      for page in &read_root!(pages_part, package)?.page {
        ids.next_page = ids.next_page.max(after(page.id)?);
      }
      for part in pages_part.visio_page_parts(package) {
        ids.count_shapes(read_root!(part, package)?.shapes.as_ref())?;
      }
    }
    if let Some(masters_part) = document.visio_masters_part(package) {
      let masters = read_root!(masters_part, package)?;
      let shortcuts = masters.master_shortcut.iter().map(|shortcut| shortcut.id);
      for id in masters
        .master
        .iter()
        .map(|master| master.id)
        .chain(shortcuts)
      {
        ids.next_master = ids.next_master.max(after(id)?);
      }
      for part in masters_part.visio_master_parts(package) {
        ids.count_shapes(read_root!(part, package)?.shapes.as_ref())?;
      }
    }
    Ok(ids)
  }

  pub fn page(&mut self) -> u32 {
    let id = self.next_page;
    self.next_page += 1;
    id
  }

  pub fn master(&mut self) -> u32 {
    let id = self.next_master;
    self.next_master += 1;
    id
  }

  pub fn shape(&mut self) -> u32 {
    let id = self.next_shape;
    self.next_shape += 1;
    id
  }

  fn count_shapes(&mut self, shapes: Option<&Shapes>) -> Result<(), SdkError> {
    for shape in shapes.into_iter().flat_map(|shapes| &shapes.shape) {
      if !is_deleted(shape.del) {
        self.next_shape = self.next_shape.max(after(shape.id)?);
      }
      self.count_shapes(shape.shapes.as_ref())?;
    }
    Ok(())
  }
}

/// The id after a stored one.
fn after(id: u32) -> Result<u32, SdkError> {
  id.checked_add(1)
    .ok_or_else(|| SdkError::CommonError("no id follows u32::MAX".to_string()))
}
