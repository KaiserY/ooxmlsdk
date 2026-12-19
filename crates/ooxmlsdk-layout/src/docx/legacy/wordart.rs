use super::super::vml_textpath::{Rows, Source};
use super::super::{
  model::{Block, ImagePlacement, InlineItem, InlineShapeGeometry, ParagraphAlignment, TextStyle},
  plain_shape_frame, simple_text_block, vml_fontwork_preset,
};
use super::drawing::rgb;
use crate::{common, model::common_rgb};
use olecfsdk::doc::{DocOfficeArtFill, DocOfficeArtLine, DocOfficeArtTextPath};
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use std::sync::Arc;

pub(super) fn import(
  path: DocOfficeArtTextPath<'_>,
  width: f32,
  height: f32,
  placement: ImagePlacement,
) -> Option<InlineItem> {
  let preset = vml_fontwork_preset(i32::from(path.shape_type))?;
  let mut host = plain_shape_frame(width, height, InlineShapeGeometry::Rectangle, placement);
  if path.size_fixed == 0 {
    return Some(InlineItem::Shape(host));
  }
  (host.rotation_deg, host.flip_horizontal, host.flip_vertical) =
    super::drawing::orientation(path.flags, path.rotation_fixed);
  // The envelope adjustment is a guide in the OfficeArt 21600-unit
  // coordinate system. Its DrawingML equivalent is in hundred-thousandths.
  let adjust_value_list = path
    .adjustment
    .filter(|_| {
      matches!(
        preset,
        a::TextShapeValues::TextDeflateBottom | a::TextShapeValues::TextDeflateInflateDeflate
      )
    })
    .map(|adj| a::AdjustValueList {
      shape_guide: vec![a::ShapeGuide {
        name: "adj".into(),
        formula: format!(
          "val {}",
          (f64::from(adj) * 100000.0 / 21600.0).round() as i32
        ),
      }],
    });
  host.text_warp = Some(Box::new(a::PresetTextWarp {
    preset,
    adjust_value_list,
  }));
  host.vml_text_fit_shape = path.stretch;
  // MS-ODRAW Geometry Text Boolean Properties. BestFit applies only
  // without Stretch, while ShrinkFit trims a stretched envelope.
  host.vml_text_fit_path = !path.stretch && path.best_fit;
  host.vml_text_trim = path.stretch && path.shrink_fit;
  host.text_box_word_wrap = false;
  host.text_fill = Some(Box::new(fill(&path)));
  host.office_art_extrusion = path.extrusion.map(Box::new);
  let mut style = TextStyle {
    font_family: path
      .font
      .map(|font| Arc::from(String::from_utf16_lossy(font))),
    font_size_pt: (path.size_fixed as f32 / 65536.0).clamp(1.0, 1638.0),
    kerning_minimum_size_pt: Some(if path.kern { 0.0 } else { f32::INFINITY }),
    bold: path.bold,
    italic: path.italic,
    ..Default::default()
  };
  if let DocOfficeArtLine::Solid {
    color, width_emu, ..
  } = path.line
    && let Some(color) = rgb(color)
  {
    style.outline_color = Some(color);
    style.outline_width_pt = crate::units::emu_to_points(i64::from(width_emu));
  }
  let text = String::from_utf16_lossy(path.text).replace("\r\n", "\n");
  let rows = match preset {
    a::TextShapeValues::TextButton => {
      Rows::button(&text, path.adjustment, path.best_fit, path.alignment)
    }
    a::TextShapeValues::TextPlain if !path.stretch => {
      Some(Rows::plain(&text, path.best_fit, path.alignment))
    }
    _ => None,
  };
  if let Some(rows) = rows {
    // BestFit changes the scale, not the choice of centerlines.
    host.vml_text_fit_path = true;
    host.vml_text_path_source = Some(Arc::new(Source::Rows(rows)));
  }
  let mut block = simple_text_block(text, style);
  let Block::Paragraph(paragraph) = &mut block else {
    return None;
  };
  paragraph.format.alignment = match path.alignment {
    2 => ParagraphAlignment::Left,
    3 => ParagraphAlignment::Right,
    _ => ParagraphAlignment::Center,
  };
  paragraph.format.vml_text_path = true;
  host.text_box_blocks.push(block);
  Some(InlineItem::Shape(host))
}

fn fill(path: &DocOfficeArtTextPath<'_>) -> common::Fill<'static> {
  let paint = |color, opacity: i32| common_rgb(color, opacity as f32 / 65_536.0);
  let Some(front) = rgb(path.foreground).map(|color| paint(color, path.fill_opacity_fixed)) else {
    return common::Fill::None;
  };
  match path.fill {
    DocOfficeArtFill::None => common::Fill::None,
    DocOfficeArtFill::Other { fill_type: 4 | 7 } if let Some(back) = rgb(path.background) => {
      let back = paint(back, path.fill_back_opacity_fixed);
      let stop = |position, color| common::GradientStop {
        position,
        color,
        scheme: None,
      };
      let focus = path.focus.clamp(-100, 100) as f32 / 100.0;
      let (outer, inner) = if focus >= 0.0 {
        (back, front)
      } else {
        (front, back)
      };
      let stops = if focus.abs() > 0.0 && focus.abs() < 1.0 {
        vec![stop(0.0, outer), stop(focus.abs(), inner), stop(1.0, outer)]
      } else {
        vec![stop(0.0, front), stop(1.0, back)]
      };
      common::Fill::Gradient(common::GradientFill {
        interpolation: common::GradientInterpolation::PowerPointGammaSigma,
        angle_degrees: Some(-90.0 - path.fill_angle_fixed as f32 / 65536.0),
        stops,
        ..Default::default()
      })
    }
    _ => common::Fill::Solid(front),
  }
}
