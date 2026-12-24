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
  // A linked picture is a one-inch square Form. Excel normalizes
  // the two dimensions of the recorded EMF independently, then places
  // that square into the picture rectangle using a second PDF matrix.
  let inch = crate::units::POINTS_PER_INCH;
  let [width, height] = PageCoordinates::a4_recorded_extent([frame.width_pt, frame.height_pt]);
  let number = crate::units::office_pdf_matrix_number;
  let sx = number(inch / width);
  let sy = number(inch / height);
  let painted = PageItem::Group {
    mask: None,
    clip: Some(common_rect(0.0, 0.0, width * sx, height * sy).into()),
    transform: Some(common_transform_from_affine(Affine::scale_non_uniform(
      f64::from(sx),
      f64::from(sy),
    ))),
    blend_mode: common::BlendMode::Normal,
    opacity: 1.0,
    items: painted,
  };
  let page_height = output.page_size.height.0;
  let left = number(target.x_pt);
  let bottom = number(page_height - target.y_pt - target.height_pt);
  let top = page_height - bottom - number(target.height_pt / inch) * sy * height;
  // Translate from the PDF bottom-left to the top-left before replay.
  let cross_x = matrix_residual(left);
  let source_to_page = transform
    * Affine::new([
      f64::from(number(target.width_pt / inch)),
      matrix_residual(bottom),
      cross_x,
      f64::from(number(target.height_pt / inch)),
      f64::from(left) - cross_x * f64::from(height * sy),
      f64::from(top),
    ]);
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

// Excel's one-inch camera placements retain a small cross-axis term.
// Across the position sweep every nonzero sample is one FLOAT step on
// a nine-unit-per-point grid. Some positions round it away. Approximate
// the replay by the observed step in the local, y-down coordinate system.
fn matrix_residual(origin: f32) -> f64 {
  let coordinate = origin.abs() * 9.0;
  let step = f64::from(coordinate.next_up() - coordinate) / (9.0 * 72.0);
  (step * 1.0e9).round() / 1.0e9
}

// The camera records a continuous solid rail once, even beside double
// borders and bitmap dashes. Do not reorder different inks or sheared paths.
pub(super) fn coalesce_borders(items: &mut Vec<PageItem>, start: usize) {
  let mut ink = None;
  for item in &items[start..] {
    let color = match item {
      PageItem::Rect(rect) if rect.fill_opacity == 1.0 && rect.stroke.is_none() => {
        rect.fill_color.map(|rgb| common_rgb(rgb, 1.0))
      }
      PageItem::Path(path) if path.stroke.is_none() => match path.fill {
        common::Fill::Pattern(pattern) => Some(pattern.foreground),
        _ => None,
      },
      _ => None,
    };
    if color.is_none() || (ink.is_some() && ink != color) {
      return;
    }
    ink = color;
  }
  items[start..].sort_by_key(|item| !matches!(item, PageItem::Rect(_)));
  super::fixed_output_device::coalesce_solid_cell_borders(items, start);
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn camera_recovers_exclusive_frame_before_normalizing_each_axis() {
    for (size, expected) in [
      ([1232.4, 141.96], [0.058422, 0.50715]),
      ([205.92, 51.48], [0.34963, 1.3984]),
      ([336.48, 297.48], [0.21398, 0.24203]),
    ] {
      let recorded = PageCoordinates::a4_recorded_extent(size);
      assert_eq!(
        recorded.map(|n| crate::units::office_pdf_matrix_number(72.0 / n)),
        expected
      );
    }
    assert_eq!(matrix_residual(30.119), 0.000_000_047);
    assert_eq!(matrix_residual(128.82), 0.000_000_188);
    assert_eq!(matrix_residual(-527.04), 0.000_000_754);
  }
}
