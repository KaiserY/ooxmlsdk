use std::borrow::Cow;

use emfsdk::emfplus::{
  EmfPlusDrawDriverStringData, EmfPlusDriverStringOptionsFlags, EmfPlusFontStyleFlags,
};
use kurbo::Point;

use super::*;

pub(super) fn driver_string(
  scene: &Scene,
  d: &EmfPlusDrawDriverStringData,
) -> Option<Vec<DisplayItem<'static>>> {
  // Positioned CMAP values are individual glyph selectors. Shaping the
  // whole string again could create ligatures, kern it or reorder it.
  if d.driver_string_options() != EmfPlusDriverStringOptionsFlags::CMAP_LOOKUP
    || d.glyph_positions.len() != d.glyphs.len()
  {
    return None;
  }
  let EmfPlusObjectData::Font(font) = scene.objects.get(&d.font_id)? else {
    return None;
  };
  let EmfPlusBrushRef::Color(ink) = d.brush else {
    return None;
  };
  let family = font
    .family_name
    .as_str()
    .ok()?
    .trim_end_matches('\0')
    .to_owned();
  let flags = font.font_style();
  if !(EmfPlusFontStyleFlags::BOLD | EmfPlusFontStyleFlags::ITALIC).contains(flags) {
    return None;
  }
  let unit = font.size_unit_kind()?;
  let font_scale = if matches!(unit, EmfPlusUnitType::World | EmfPlusUnitType::Pixel) {
    1.0
  } else {
    unit_scale(unit, scene.dpi[1])? / scene.page.as_coeffs()[3]
  };
  let em = f64::from(font.em_size) * font_scale;
  if !em.is_finite() || em <= 0.0 {
    return None;
  }
  // Keep the face at one full em in picture pixels while the group carries
  // rotation, shear and each axis' scale. The driver matrix translates each
  // supplied origin separately from its transform of the glyph outline.
  let driver = d.transform_matrix.map_or(Affine::IDENTITY, affine);
  let [a, b, c, e, dx, dy] = driver.as_coeffs();
  let matrix = scene.matrix() * Affine::new([a, b, c, e, 0.0, 0.0]) * Affine::scale(em);
  let coeff = matrix.as_coeffs();
  let size = coeff[2].hypot(coeff[3]);
  if !size.is_finite() || size <= 0.0 {
    return None;
  }
  let glyph_matrix = Affine::new([
    coeff[0] / size,
    coeff[1] / size,
    coeff[2] / size,
    coeff[3] / size,
    0.0,
    0.0,
  ]);
  if glyph_matrix.determinant().abs() <= f64::EPSILON {
    return None;
  }
  let inv = glyph_matrix.inverse();
  let color = color(ink);
  let style = common::TextStyle {
    font_family: Some(Cow::Owned(family)),
    font_size: Pt(size as f32),
    bold: flags.contains(EmfPlusFontStyleFlags::BOLD),
    italic: flags.contains(EmfPlusFontStyleFlags::ITALIC),
    color,
    ..Default::default()
  };
  let mut items = Vec::with_capacity(d.glyphs.len());
  for (&glyph, p) in d.glyphs.iter().zip(&d.glyph_positions) {
    let character = char::from_u32(u32::from(glyph))?;
    let origin = inv * scene.matrix() * Point::new(f64::from(p.x) + dx, f64::from(p.y) + dy);
    items.push(DisplayItem::Text(Box::new(common::TextRun {
      text: character.to_string().into(),
      origin: common_point(origin.x as f32, origin.y as f32),
      origin_is_baseline: true,
      line_height: Pt(size as f32),
      wordprocessing_line_metrics: None,
      line_metrics_participant: false,
      paint_clip: None,
      page_culling_bounds: None,
      style: style.clone(),
      font_id: None,
      color,
      rotation_center: None,
      hyperlink_url: None,
      dynamic_field: None,
      form_widget_id: None,
      paragraph_bidi: false,
      word_spacing_pt: 0.0,
      preserve_text_portion: true,
      decoration_span_start_x: None,
      pdf_text_segmentation: common::PdfTextSegmentation::Line,
      source: None,
    })));
  }
  if glyph_matrix == Affine::IDENTITY {
    Some(items)
  } else {
    Some(vec![group(items, glyph_matrix, None)])
  }
}
