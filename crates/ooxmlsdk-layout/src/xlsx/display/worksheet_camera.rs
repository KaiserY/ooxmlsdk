use kurbo::Affine;

use super::{
  CalcPrintPage, CalcSheet, CellAreaRenderLayout, CellRange, CellRect, ExcelImport,
  XLSX_GRID_DOT_PT, XLSX_MAX_COLUMN, XLSX_MAX_ROW, XlsxDrawingOutputProfile, cell_background_path,
  common_transform_from_affine, drawing_object_path_transform, drawing_rect_bounds,
  intersect_cell_paint_rect, local_worksheet_reference, monochrome, push_xlsx_picture_outline,
  render_cell_area,
};
use crate::common;
use crate::common::fixed_output_device::PageCoordinates;
use crate::model::{ImageCrop, PageItem, RgbColor, common_rect, common_rgb};
use crate::text_metrics::TextMetrics;
use crate::xlsx::drawing::DrawingObjectModel;

pub(super) fn push_items(
  items: &mut Vec<PageItem>,
  import: &ExcelImport,
  sheet: &CalcSheet,
  object: &DrawingObjectModel,
  target: CellRect,
  output: XlsxDrawingOutputProfile,
  text_metrics: &mut TextMetrics,
) -> bool {
  let Some(reference) = object
    .camera_tool
    .as_ref()
    .and_then(|camera| camera.cell_range.as_deref())
    .filter(|_| object.image_crop == ImageCrop::default())
  else {
    return false;
  };
  let (sheet, area) = if reference.contains('!') {
    let Some((name, area)) = local_worksheet_reference(reference) else {
      return false;
    };
    let Some(sheet) = import
      .sheets
      .iter()
      .find(|sheet| sheet.name.eq_ignore_ascii_case(&name))
    else {
      return false;
    };
    (sheet, area)
  } else {
    let Some(area) = CellRange::parse_a1_range(reference) else {
      return false;
    };
    (sheet, area)
  };
  if area.end.col > XLSX_MAX_COLUMN || area.end.row > XLSX_MAX_ROW {
    return false;
  }
  let area = if area.start == area.end {
    // A camera reference to one merged cell captures the entire merge.
    sheet.merged_range_for_cell(area.start).unwrap_or(area)
  } else {
    area
  };
  let size = sheet.fixed_output_range_rect(area, 1.0);
  if size.width_pt <= 0.0 || size.height_pt <= 0.0 {
    return false;
  }
  let transform = drawing_object_path_transform(target, object);
  let bounds = drawing_rect_bounds(target, transform);
  let clip = intersect_cell_paint_rect(
    CellRect {
      x_pt: bounds.origin.x.0,
      y_pt: bounds.origin.y.0,
      width_pt: bounds.size.width.0,
      height_pt: bounds.size.height.0,
    },
    output.clip,
  );
  if clip.width_pt <= 0.0 || clip.height_pt <= 0.0 {
    return true;
  }
  let source = CalcPrintPage::linked_picture_source(import, sheet, area);
  let canvas = CellRect {
    x_pt: 0.0,
    y_pt: 0.0,
    ..size
  };
  // The camera metafile reserves eight printer dots outside the grid and
  // includes the final sample at the far edge in its captured viewport.
  let frame = CellRect {
    width_pt: canvas.width_pt + 9.0 * XLSX_GRID_DOT_PT,
    height_pt: canvas.height_pt + 9.0 * XLSX_GRID_DOT_PT,
    ..canvas
  };
  let mut painted = vec![cell_background_path(
    frame,
    common::Fill::Solid(common_rgb(
      RgbColor {
        r: 255,
        g: 255,
        b: 255,
      },
      1.0,
    )),
  )];
  render_cell_area(
    &mut painted,
    import,
    &source,
    &source.cells,
    area,
    CellAreaRenderLayout {
      origin_x_pt: 0.0,
      origin_y_pt: 0.0,
      zoom_scale: 1.0,
      printable_width_pt: canvas.width_pt,
      physical_page: canvas,
      camera_device: PageCoordinates::for_a4_reference_viewport(frame.width_pt, frame.height_pt),
      fill_page: canvas,
    },
    text_metrics,
  );
  if output.black_and_white {
    monochrome::paint_drawing(&mut painted, monochrome::Drawing::Picture);
  }
  // Keep the complete camera picture in a compact Form coordinate system.
  // Native metapictures use a 72-point frame and reuse it across page cuts.
  // Normalize inside the Form so the text objects retain local bounds.
  let normalization = crate::units::POINTS_PER_INCH / frame.width_pt.max(frame.height_pt);
  let normalized_width = frame.width_pt * normalization;
  let normalized_height = frame.height_pt * normalization;
  let painted = PageItem::Group {
    mask: None,
    clip: Some(common_rect(0.0, 0.0, normalized_width, normalized_height).into()),
    transform: Some(common_transform_from_affine(Affine::scale(f64::from(
      normalization,
    )))),
    blend_mode: common::BlendMode::Normal,
    opacity: 1.0,
    items: painted,
  };
  let source_to_page = transform
    * Affine::translate((f64::from(target.x_pt), f64::from(target.y_pt)))
    * Affine::scale_non_uniform(
      f64::from(target.width_pt / normalized_width),
      f64::from(target.height_pt / normalized_height),
    );
  items.push(PageItem::Group {
    mask: None,
    clip: Some(common_rect(clip.x_pt, clip.y_pt, clip.width_pt, clip.height_pt).into()),
    transform: Some(common_transform_from_affine(source_to_page)),
    blend_mode: common::BlendMode::Normal,
    opacity: 1.0,
    items: vec![painted],
  });
  push_xlsx_picture_outline(import, items, object, target, transform, output.zoom_scale);
  true
}
