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
    unit_scale(unit, scene.dpi[1])? / scene.state.page.as_coeffs()[3]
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
  // Word preserves DrawDriverString as searchable text even for a
  // translucent shadow. Apply its opacity to the positioned run as a
  // whole so it does not enter the DrawingML glyph-outline path.
  let opacity = f32::from(ink.alpha) / 255.0;
  let color = common::Color {
    a: 255,
    ..color(ink)
  };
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
    items.push(label(character.to_string(), origin, style.clone(), None));
  }
  if glyph_matrix == Affine::IDENTITY && ink.alpha == 255 {
    Some(items)
  } else {
    Some(vec![group(items, glyph_matrix, None, opacity)])
  }
}

fn label(
  text: String,
  origin: Point,
  style: common::TextStyle<'static>,
  paint_clip: Option<common::Rect>,
) -> DisplayItem<'static> {
  DisplayItem::Text(Box::new(common::TextRun {
    text: text.into(),
    origin: common_point(origin.x as f32, origin.y as f32),
    origin_is_baseline: true,
    line_height: style.font_size,
    wordprocessing_line_metrics: None,
    line_metrics_participant: false,
    paint_clip,
    page_culling_bounds: None,
    color: style.color,
    style,
    font_id: None,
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
  }))
}

/// GetDC brackets classic GDI text. The SDK resolves font selection, mapping,
/// clipping and character advances over the complete, continuous DC stream.
/// Consume one verified run at each paint position, leaving order intact.
#[derive(Default)]
pub(super) struct DeviceContext {
  transparent: bool,
  saved: Vec<bool>,
  runs: Option<std::vec::IntoIter<crate::render::emf_wmf::MetafileTextRun>>,
}

impl DeviceContext {
  pub(super) fn complete(&self) -> bool {
    self.saved.is_empty() && self.runs.as_ref().is_none_or(|runs| runs.len() == 0)
  }

  pub(super) fn record(
    &mut self,
    scene: &mut Scene,
    bytes: &[u8],
    record: EmfRecordData,
  ) -> Option<()> {
    use crate::render::emf_wmf;
    use emfsdk::emf::{EmfRecordData as R, EmrBackgroundMode, ExtTextOutOptions};
    match record {
      R::SaveDc => self.saved.push(self.transparent),
      R::RestoreDc(r) if r.saved_dc == -1 => self.transparent = self.saved.pop()?,
      R::SetBkMode(b) => {
        self.transparent = b.background_mode_kind()? == EmrBackgroundMode::Transparent
      }
      // Word brackets a nested Dual recording with a default GDI setup.
      // None of these settings draws or affects transparent text.
      R::SetLayout(layout) if layout.layout_mode == 0 => {}
      R::SetRop2(mode)
        if mode.binary_raster_operation_kind()
          == Some(emfsdk::wmf::WmfBinaryRasterOperation::CopyPen) => {}
      R::SetBkColor(_)
      | R::SetPolyFillMode(_)
      | R::SetStretchBltMode(_)
      | R::SetBrushOrgEx(_)
      | R::SetMiterLimit(_)
      | R::MoveToEx(_)
      | R::SetTextAlign(_)
      | R::SetWindowOrgEx(_)
      | R::SetWindowExtEx(_)
      | R::SetViewportOrgEx(_)
      | R::SetViewportExtEx(_)
      | R::SetWorldTransform(_)
      | R::ModifyWorldTransform(_)
      | R::SetMetaRgn
      | R::ExtSelectClipRgn(_)
      | R::SelectObject(_)
      | R::SetTextColor(_)
      | R::ExtCreateFontIndirectW(_)
      | R::IntersectClipRect(_)
      | R::DeleteObject(_) => {}
      R::ExtTextOutW(v)
        if self.transparent && (v.text.options - ExtTextOutOptions::CLIPPED).is_empty() =>
      {
        let text = v.text.text.as_str().ok()?;
        if text.trim().is_empty() {
          return Some(());
        }
        let runs = self.runs.get_or_insert_with(|| {
          emf_wmf::extract_metafile_text_runs_with_options(
            bytes,
            Some("image/x-emf"),
            true,
            emf_wmf::RenderOptions {
              office: emfsdk_render::OfficePlayback {
                word_logical_font_metrics: true,
                emf_text_advance_quantization:
                  emf_wmf::EmfTextAdvanceQuantization::CumulativeOrigins,
                ..Default::default()
              },
              ..Default::default()
            },
          )
          .into_iter()
        });
        let run = runs.next()?;
        if text != run.text || run.rotation_degrees != 0.0 {
          return None;
        }
        scene.items.push(classic_label(scene.frame, run)?);
      }
      _ => return None,
    }
    Some(())
  }
}

fn classic_label(
  frame: Rect,
  run: crate::render::emf_wmf::MetafileTextRun,
) -> Option<DisplayItem<'static>> {
  let origin = |x: f32, y: f32| {
    Point::new(
      frame.x0 + f64::from(x) * frame.width(),
      frame.y0 + f64::from(y) * frame.height(),
    )
  };
  let clip = run
    .clip
    .map(|[x0, y0, x1, y1]| bounds(Rect::from_points(origin(x0, y0), origin(x1, y1))));
  let [r, g, b] = run.color;
  let style = common::TextStyle {
    font_family: run.font_family.map(Cow::Owned),
    font_size: Pt(run.font_size? * frame.height() as f32),
    bold: run.bold,
    italic: run.italic,
    color: common::Color { r, g, b, a: 255 },
    ligatures: Some(common::OpenTypeLigatures::default()),
    semantic_character_advances_pt: Some(
      run
        .advances?
        .into_iter()
        .map(|advance| advance * frame.width() as f32)
        .collect(),
    ),
    ..Default::default()
  };
  Some(label(run.text, origin(run.x, run.y), style, clip))
}
