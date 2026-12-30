use ooxmlsdk::common::SdkError;
use ooxmlsdk::schemas::schemas_microsoft_com_office_visio_2012_main::{
  Cell, Master, Masters, Page, PageSheet, PageSheetChoice, Pages, RowUnion, RowUnionChoice,
  Section, SectionChoice, Shape, ShapeChoice, Shapes, StyleSheet,
};
use ooxmlsdk::simple_type::BooleanValue;

use crate::cells::{
  CellAddress, is_deleted_at, read_direct_cell, read_section_cell, read_style_direct_cell,
  read_style_section_cell, shape_sections, style_sections,
};

/// Stored ShapeSheet fields. `formula` is the `F` attribute, not a computed result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellRecord<'a> {
  pub value: Option<&'a str>,
  pub formula: Option<&'a str>,
  pub unit: Option<&'a str>,
  pub error: Option<&'a str>,
}

pub fn page_by_id(pages: &Pages, id: u32) -> Option<&Page> {
  pages.page.iter().find(|page| page.id == id)
}

pub fn master_by_id(masters: &Masters, id: u32) -> Option<&Master> {
  masters.master.iter().find(|master| master.id == id)
}

pub fn shape_by_id(shapes: &Shapes, id: u32) -> Option<&Shape> {
  for shape in &shapes.shape {
    if shape.id == id {
      return Some(shape);
    }
    if let Some(nested) = &shape.shapes
      && let Some(found) = shape_by_id(nested, id)
    {
      return Some(found);
    }
  }
  None
}

pub fn shape_by_id_mut(shapes: &mut Shapes, id: u32) -> Option<&mut Shape> {
  shapes.shape.iter_mut().find_map(|shape| {
    if shape.id == id {
      Some(shape)
    } else {
      shape
        .shapes
        .as_mut()
        .and_then(|nested| shape_by_id_mut(nested, id))
    }
  })
}

/// Replace the first matching entry and remove duplicates. The group lives
/// outside the vector, so each removal before it also moves its insertion slot.
pub(crate) fn replace_shape_child(
  shape: &mut Shape,
  matches: impl Fn(&ShapeChoice) -> bool,
  mut replacement: Option<ShapeChoice>,
) {
  let mut kept = 0;
  shape.shape_choice.retain_mut(|item| {
    if matches(item) {
      let Some(new) = replacement.take() else {
        if let Some(position) = &mut shape.shapes_position
          && kept < *position
        {
          *position -= 1;
        }
        return false;
      };
      *item = new;
    }
    kept += 1;
    true
  });
  if let Some(new) = replacement {
    shape.shape_choice.push(new);
  }
  shape.shapes_position = shape
    .shapes_position
    .filter(|&i| i < shape.shape_choice.len());
}

/// Append a shape and take its id from `ids`.
pub fn append_shape(shapes: &mut Shapes, ids: &mut crate::ids::Ids) -> Result<u32, SdkError> {
  let id = ids.shape()?;
  push_shape(shapes, id);
  Ok(id)
}

fn push_shape(shapes: &mut Shapes, id: u32) {
  shapes.shape.push(Shape {
    id,
    ..Default::default()
  });
}

/// Append a child shape and take its id from `ids`. The caller sets `Type`
/// when the parent is a group.
pub fn append_child_shape(parent: &mut Shape, ids: &mut crate::ids::Ids) -> Result<u32, SdkError> {
  let id = ids.shape()?;
  push_shape(parent.shapes.get_or_insert_with(Shapes::default), id);
  Ok(id)
}

/// Make `shape` an instance of a master. `MasterShape` is unused next to
/// `Master`, so it is cleared. Local cells still override the master.
pub fn set_master_instance(shape: &mut Shape, master_id: u32) {
  shape.master = Some(master_id);
  shape.master_shape = None;
}

pub fn shape_cell<'a>(shape: &'a Shape, section: &str, cell: &str) -> Option<CellRecord<'a>> {
  cell_in_sections(shape_sections(shape), section, cell)
}

/// Shapes that belong to one master, keyed by the master's id.
pub struct MasterShapes<'a> {
  pub id: u32,
  pub shapes: &'a Shapes,
}

/// The master shape that the page shape `shape_id` inherits from.
///
/// The master is named by `Master` on the shape or on its nearest ancestor. A
/// shape with its own `Master` inherits from the master's top-level shape, if
/// the master has exactly one. A subshape names its master shape with
/// `MasterShape`.
pub fn master_shape<'a>(
  shapes: &Shapes,
  shape_id: u32,
  masters: &[MasterShapes<'a>],
) -> Option<&'a Shape> {
  let (shape, master_id) = shape_and_master(shapes, shape_id, None)?;
  let master_id = master_id?;
  let master_shapes = masters.iter().find(|master| master.id == master_id)?.shapes;
  if shape.master.is_none() {
    return shape_by_id(master_shapes, shape.master_shape?);
  }
  match master_shapes.shape.as_slice() {
    [top] => Some(top),
    _ => None,
  }
}

/// A shape and the id of the master in effect for it.
fn shape_and_master(
  shapes: &Shapes,
  id: u32,
  inherited: Option<u32>,
) -> Option<(&Shape, Option<u32>)> {
  shapes.shape.iter().find_map(|shape| {
    let master = shape.master.or(inherited);
    if shape.id == id {
      Some((shape, master))
    } else {
      shape_and_master(shape.shapes.as_ref()?, id, master)
    }
  })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StyleSlot {
  Line,
  Fill,
  Text,
}

impl StyleSlot {
  fn style_of(self, shape: &Shape) -> Option<u32> {
    match self {
      Self::Line => shape.line_style,
      Self::Fill => shape.fill_style,
      Self::Text => shape.text_style,
    }
  }

  fn parent_of(self, style: &StyleSheet) -> Option<u32> {
    match self {
      Self::Line => style.line_style,
      Self::Fill => style.fill_style,
      Self::Text => style.text_style,
    }
  }
}

/// The stored cell that applies to `shape`: its own, then the master shape's,
/// then one from the style sheet chain of the slot.
///
/// The style id comes from the shape, or from the master shape when the shape
/// has none. `Del="1"` on a section or row ends the search. `F` and `V` are
/// returned as stored; formulas are not evaluated.
pub fn effective_cell<'a>(
  shape: &'a Shape,
  master_shape: Option<&'a Shape>,
  style: Option<(StyleSlot, &'a [StyleSheet])>,
  address: CellAddress<'_>,
) -> Option<CellRecord<'a>> {
  for source in [Some(shape), master_shape].into_iter().flatten() {
    let found = match address {
      CellAddress::Direct(name) => read_direct_cell(source, name),
      CellAddress::Section { section, row, cell } => read_section_cell(source, section, row, cell),
    };
    if found.is_some() || is_deleted_at(shape_sections(source), address) {
      return found;
    }
  }
  let (slot, styles) = style?;
  let mut id = slot
    .style_of(shape)
    .or_else(|| slot.style_of(master_shape?))?;
  // One step per style sheet at most, so a cycle of parents ends.
  for _ in styles {
    let sheet = styles.iter().find(|sheet| sheet.id == id)?;
    let found = match address {
      CellAddress::Direct(name) => read_style_direct_cell(sheet, name),
      CellAddress::Section { section, row, cell } => {
        read_style_section_cell(sheet, section, row, cell)
      }
    };
    if found.is_some() || is_deleted_at(style_sections(sheet), address) {
      return found;
    }
    id = slot.parent_of(sheet)?;
  }
  None
}

pub fn page_sheet_cell<'a>(
  sheet: &'a PageSheet,
  section: &str,
  cell: &str,
) -> Option<CellRecord<'a>> {
  let sections = sheet
    .page_sheet_choice
    .iter()
    .filter_map(|choice| match choice {
      PageSheetChoice::Section(section) => Some(section),
      _ => None,
    });
  cell_in_sections(sections, section, cell)
}

fn cell_in_sections<'a>(
  sections: impl Iterator<Item = &'a Section>,
  section_name: &str,
  cell_name: &str,
) -> Option<CellRecord<'a>> {
  for section in sections {
    if section.n != section_name || is_deleted(section.del) {
      continue;
    }
    for item in &section.section_choice {
      match item {
        SectionChoice::Cell(cell) if cell.n == cell_name => return Some(record(cell)),
        SectionChoice::RowUnion(row) if !is_deleted(row.del) => {
          if let Some(found) = cell_in_row(row, cell_name) {
            return Some(found);
          }
        }
        _ => {}
      }
    }
  }
  None
}

fn cell_in_row<'a>(row: &'a RowUnion, cell_name: &str) -> Option<CellRecord<'a>> {
  for choice in &row.row_union_choice {
    if let RowUnionChoice::Cell(cell) = choice
      && cell.n == cell_name
    {
      return Some(record(cell));
    }
  }
  None
}

pub(crate) fn record(cell: &Cell) -> CellRecord<'_> {
  CellRecord {
    // Some values, such as multi-line ones, are stored as text without `V`.
    value: cell.v.as_deref().or(cell.xml_content.as_deref()),
    formula: cell.f.as_deref(),
    unit: cell.u.as_deref(),
    error: cell.e.as_deref(),
  }
}

pub(crate) fn is_deleted(flag: Option<BooleanValue>) -> bool {
  flag.is_some_and(BooleanValue::as_bool)
}
