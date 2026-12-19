//! Native OfficeArt fills and pen styles shared by slides and masters.
use super::{PropertyMap, SlideContext, number};
use crate::common;
use crate::pptx::drawingml::color::{Color, ColorTransformation, ColorTransformationKind};
use crate::pptx::drawingml::fill::FillKind;
use crate::pptx::drawingml::shape_properties::EffectProperties;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

// MS-ODRAW §2.3.7.2 and §2.3.8.1. A background shape has the same
// white default as any other shape. A scheme color needs a COLORREF.
pub(super) fn fill_rgb(properties: &PropertyMap<'_>, context: &SlideContext<'_>) -> Option<u32> {
  context.shape_rgb(number(properties, 0x0181).unwrap_or(0x00ff_ffff))
}

pub(super) fn solid_fill(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
) -> Option<Color> {
  solid(properties, context, 0x0181, 0x00ff_ffff)
}

pub(super) fn solid_line(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
) -> Option<Color> {
  solid(properties, context, 0x01c0, 0)
}

fn solid(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
  id: u16,
  default: u32,
) -> Option<Color> {
  let value = context.shape_rgb(number(properties, id).unwrap_or(default))?;
  let mut color = super::rgb_hex(value);
  // MS-ODRAW fillOpacity and lineOpacity follow their foreground colors
  // and use 16.16 fractions. Keep the alpha on the paint until compositing.
  if let Some(opacity) = opacity_percent(properties, id + 1)
    && let Color::RgbHex(rgb) = &mut color
  {
    rgb.transformations.push(ColorTransformation {
      kind: ColorTransformationKind::Alpha,
      value: Some(opacity),
    });
  }
  Some(color)
}

fn opacity_percent(properties: &PropertyMap<'_>, id: u16) -> Option<i32> {
  let opacity = number(properties, id).filter(|&v| v < 0x10000)?;
  Some(((u64::from(opacity) * 100_000 + 0x8000) >> 16) as i32)
}

// MS-ODRAW §2.3.13. An offset shadow is translated in drawing space.
// Keep the signed EMUs until converting to the shared polar representation.
pub(super) fn offset_shadow(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
) -> Option<EffectProperties> {
  use ooxmlsdk::simple_type::{CoordinateValue, DrawingmlPercentageValue};
  if number(properties, 0x0200).unwrap_or_default() != 0 {
    return None;
  }
  let offset = |id| f64::from(number(properties, id).unwrap_or(25_400) as i32);
  let (x, y) = (offset(0x0205), offset(0x0206));
  let angle = (y.atan2(x).to_degrees() * 60_000.).round() as i32;
  let color = context.shape_rgb(number(properties, 0x0201).unwrap_or(0x0080_8080))?;
  let alpha = opacity_percent(properties, 0x0204).map(|value| {
    a::RgbColorModelHexChoice::Alpha(a::Alpha {
      val: DrawingmlPercentageValue::Decimal(value),
    })
  });
  let blur = number(properties, 0x021c).filter(|&v| v <= 0x0011_70d8);
  Some(EffectProperties::from_direct_effect_list(&a::EffectList {
    outer_shadow: Some(Box::new(a::OuterShadow {
      distance: Some(CoordinateValue::Emu(x.hypot(y).round() as i64)),
      direction: Some(angle.rem_euclid(21_600_000)),
      blur_radius: blur.map(|v| CoordinateValue::Emu(i64::from(v))),
      rotate_with_shape: Some(false.into()),
      alignment: Some(a::RectangleAlignmentValues::TopLeft),
      outer_shadow_choice: Some(a::OuterShadowChoice::RgbColorModelHex(Box::new(
        a::RgbColorModelHex {
          val: super::rgb_string(color),
          rgb_color_model_hex_choice: alpha.into_iter().collect(),
          ..Default::default()
        },
      ))),
      ..Default::default()
    })),
    ..Default::default()
  }))
}

pub(super) fn brush(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
  position: super::Point,
  table_origin: Option<super::Point>,
) -> Option<FillKind> {
  match number(properties, 0x0180)? {
    1 => {
      if !properties.contains_key(&0x0186) || number(properties, 0x0186) == Some(0) {
        return None;
      }
      let foreground = color(properties, context, 0x0181)?;
      let background = color(properties, context, 0x0183)?;
      let image = super::media::blip(properties, 0x0186, context.pictures);
      let resolved = if let Some(rows) = image
        .as_ref()
        .and_then(|i| common::drawingml_pattern::office_pattern_rows(&i.data))
      {
        common::Fill::Pattern(common::drawingml_pattern::office_art_pattern(
          rows, foreground, background,
        ))
      } else {
        bitmap_pattern(image.as_ref(), foreground, background)?
      };
      Some(FillKind::ResolvedBrush(Box::new(resolved)))
    }
    2 | 3 => super::media::bitmap_fill(properties, context.pictures, position, table_origin),
    _ => gradient(properties, context),
  }
}

// PowerPoint recolors the brightness of each source sample at 192 dpi.
// A missing nonzero BStore reference uses the one-inch error tile.
fn bitmap_pattern(
  source: Option<&super::ImageResource>,
  foreground: common::Color,
  background: common::Color,
) -> Option<common::Fill<'static>> {
  use common::{
    Fill, Pt, Size, TextureFill,
    drawingml_image_effects::{duotone_component, encode_effect_png, srgb_luminance},
  };
  let mut tile = match source {
    Some(image) => image::load_from_memory(&image.data).ok()?.into_rgba8(),
    None => image::RgbaImage::from_fn(192, 192, |x, y| {
      let value = if x == 0 || x == 191 || y == 0 || y == 191 {
        0
      } else if (53..142).contains(&x) && (53..142).contains(&y) {
        255 - missing_pattern_cross(x as i32, y as i32) as u8
      } else {
        255
      };
      image::Rgba([value, value, value, 255])
    }),
  };
  for pixel in tile.pixels_mut() {
    let [r, g, b, a] = pixel.0;
    let luma = srgb_luminance(r, g, b);
    *pixel = image::Rgba([
      duotone_component(luma, background.r, foreground.r),
      duotone_component(luma, background.g, foreground.g),
      duotone_component(luma, background.b, foreground.b),
      a,
    ]);
  }
  let pitch = crate::units::POINTS_PER_INCH / 192.;
  Some(Fill::Texture(Box::new(TextureFill {
    bytes: encode_effect_png(&tile)?.into(),
    content_type: Some("image/png".to_owned()),
    tile_size: Size {
      width: Pt(tile.width() as f32 * pitch),
      height: Pt(tile.height() as f32 * pitch),
    },
    raster_sample_size: None,
    origin: Default::default(),
    transform: Default::default(),
    alt_text: None,
    blip_compression_state: Default::default(),
  })))
}

fn missing_pattern_cross(x: i32, y: i32) -> u32 {
  // The 8×4 GDI+ lattice resolves the two strokes independently. In
  // sixteenths of a sample their center is (96+2/16, 96+3/16), with
  // a projected half width of 8+5/16 along either axis.
  let (dx, dy) = ((x - 96) * 16 - 2, (y - 96) * 16 - 3);
  let coverage = |distance: i32| {
    const HALF_WIDTH: i32 = 8 * 16 + 5;
    const SAMPLE_RADIUS: i32 = 7 + 6;
    if distance.abs() < HALF_WIDTH - SAMPLE_RADIUS {
      return 32;
    }
    if distance.abs() > HALF_WIDTH + SAMPLE_RADIUS {
      return 0;
    }
    let mut pixels = 0;
    for y in [-6, -2, 2, 6] {
      for x in [-7, -5, -3, -1, 1, 3, 5, 7] {
        pixels += u32::from((distance + x + y).abs() < HALF_WIDTH);
      }
    }
    pixels
  };
  // The second diagonal composites onto the first one's 8-bit result.
  // The solid cross has inverse luminance 197 on this white error tile.
  let over = |previous: u32, hits: u32| (197 * hits + previous * (32 - hits) + 16) / 32;
  over(over(0, coverage(dx - dy)), coverage(dx + dy))
}

/// The 8×8 monochrome BLIP selects the same brush for lines and fills.
pub(super) fn line_pattern(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
) -> Option<common::PatternFill> {
  let media = super::media::blip(properties, 0x01c5, context.pictures)?;
  let rows = common::drawingml_pattern::office_pattern_rows(&media.data)?;
  Some(common::drawingml_pattern::office_art_pattern(
    rows,
    color(properties, context, 0x01c0)?,
    color(properties, context, 0x01c2)?,
  ))
}

fn color(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
  id: u16,
) -> Option<common::Color> {
  let [r, g, b, _] = context.shape_rgb(number(properties, id)?)?.to_le_bytes();
  Some(common::Color { r, g, b, a: 255 })
}

// MS-ODRAW §2.2.2. The system index F0 refers back to the fill color.
// PowerPoint applies shade and tint to its resolved sRGB channels before
// sampling the ramp (gamma, shade/tint, inverse gamma in DrawingML).
fn relative_fill_color(fill: u32, procedure: u8, amount: u8) -> Option<u32> {
  let target = match procedure {
    0 => return Some(fill),
    1 => 0,
    2 => 255,
    _ => return None,
  };
  let amount = u32::from(amount);
  let mut channels = fill.to_le_bytes();
  for component in &mut channels[..3] {
    *component = ((u32::from(*component) * amount + target * (255 - amount) + 127) / 255) as u8;
  }
  Some(u32::from_le_bytes(channels))
}

// Keep the MSOSHADECOLOR table in its authored order. The full ramp
// participates in direction reversal and focus reflection.
fn shade_colors(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
  front_alpha: u8,
  back_alpha: u8,
) -> Option<Vec<common::GradientStop<'static>>> {
  use olecfsdk::office_art::{OfficeArtArrayData, OfficeArtPropertyValue};
  let OfficeArtPropertyValue::Array { value, .. } = &properties.get(&0x197)?.value else {
    return None;
  };
  let OfficeArtArrayData::ShadeColors(colors) = &value.data else {
    return None;
  };
  if colors.len() < 2 {
    return None;
  }
  colors
    .iter()
    .map(|stop| {
      let position = (stop.position as f32 / 65536.).min(1.);
      let [r, g, b, _] = context.shape_rgb(stop.color)?.to_le_bytes();
      let a =
        (f32::from(front_alpha) * (1. - position) + f32::from(back_alpha) * position).round() as u8;
      Some(common::GradientStop {
        position,
        color: common::Color { r, g, b, a },
        scheme: None,
      })
    })
    .collect()
}

// MS-ODRAW fillTo* stores coordinates from the upper left. DrawingML
// measures the far two edges inward from the lower right.
fn gradient_focus(properties: &PropertyMap<'_>) -> a::FillToRectangle {
  use ooxmlsdk::simple_type::DrawingmlPercentageValue;
  let offset = |id, far| {
    let value = i64::from(number(properties, id).unwrap_or(0) as i32);
    let fixed = if far { 65536 - value } else { value };
    let percent = (fixed * 100_000 + 32768).div_euclid(65536);
    i32::try_from(percent)
      .ok()
      .map(DrawingmlPercentageValue::Decimal)
  };
  a::FillToRectangle {
    left: offset(0x18d, false),
    top: offset(0x18e, false),
    right: offset(0x18f, true),
    bottom: offset(0x190, true),
  }
}

// MS-ODRAW fillFocus is the position of the last color. In a concentric
// two-color fill the return ramp ends at the outline. A negative focus
// measures the turn from the far side and reverses the endpoint colors.
fn path_stops(
  primary: common::Color,
  secondary: common::Color,
  focus: f32,
) -> Vec<common::GradientStop<'static>> {
  let stop = |position, color| common::GradientStop {
    position,
    color,
    scheme: None,
  };
  if focus.abs() >= 1.0 {
    vec![stop(0., primary), stop(1., secondary)]
  } else if focus == 0.0 {
    vec![stop(0., secondary), stop(1., primary)]
  } else {
    let (start, middle, position) = if focus < 0.0 {
      (secondary, primary, 1.0 + focus)
    } else {
      (primary, secondary, focus)
    };
    vec![stop(0., start), stop(position, middle), stop(1., start)]
  }
}

fn gradient(properties: &PropertyMap<'_>, context: &SlideContext<'_>) -> Option<FillKind> {
  use ooxmlsdk::simple_type::DrawingmlPercentageValue;
  let kind = number(properties, 0x0180)?;
  if !matches!(kind, 4..=7) {
    return None;
  }
  // MS-ODRAW fillColor and fillBackColor both default to white.
  let primary = fill_rgb(properties, context)?;
  let background = number(properties, 0x0183).unwrap_or(0x00ff_ffff);
  let secondary = match background.to_le_bytes() {
    [0xf0, procedure, amount, 0x10] => relative_fill_color(primary, procedure, amount)?,
    _ => context.shape_rgb(background)?,
  };
  let endpoint = |id: u16, rgb: u32| {
    let [r, g, b, _] = rgb.to_le_bytes();
    // The two OfficeArt opacities travel with the stops through
    // direction reversal and axial reflection.
    let opacity = number(properties, id + 1).unwrap_or(65536).min(65536);
    let a = ((opacity * 255 + 32768) >> 16) as u8;
    common::Color { r, g, b, a }
  };
  let angle = number(properties, 0x018b).unwrap_or(0) as i32 as f32 / 65536.;
  let focus = number(properties, 0x018c).unwrap_or(0) as i32 as f32 / 100.;
  let primary = endpoint(0x0181, primary);
  let secondary = endpoint(0x0183, secondary);
  let ramp = shade_colors(properties, context, primary.a, secondary.a);
  let mut stops;
  let geometry = if matches!(kind, 5 | 6) {
    // Concentric fills run from the focus to the outline.
    stops = ramp.unwrap_or_else(|| path_stops(primary, secondary, focus));
    a::GradientFillChoice::PathGradientFill(Box::new(a::PathGradientFill {
      // MS-ODRAW msofillShadeShape follows the authored outline.
      // Only msofillShadeCenter uses the bounding rectangle.
      path: Some(if kind == 6 {
        a::PathShadeValues::Shape
      } else {
        a::PathShadeValues::Rectangle
      }),
      fill_to_rectangle: Some(gradient_focus(properties)),
    }))
  } else {
    stops = match ramp {
      Some(stops) => common::drawingml_gradient::legacy_linear_ramp(stops, angle, focus),
      None => common::drawingml_gradient::legacy_linear_stops(primary, secondary, angle, focus),
    };
    // In a reflected axial fill PowerPoint selects the direction in the
    // first half-turn. The two orientations sample the same mirrored ramp
    // at different PDF shading coordinates.
    let period = if common::drawingml_gradient::normalize_mirrored_linear_stops(&mut stops) {
      180.0
    } else {
      360.0
    };
    a::GradientFillChoice::LinearGradientFill(a::LinearGradientFill {
      angle: Some(((90.0 - angle).rem_euclid(period) * 60_000.).round() as i32),
      scaled: Some((kind == 7).into()),
    })
  };
  let gradient_stop = stops
    .into_iter()
    .map(|stop| {
      let common::Color { r, g, b, a } = stop.color;
      let alpha = (a < 255).then(|| {
        a::RgbColorModelHexChoice::Alpha(a::Alpha {
          val: DrawingmlPercentageValue::Decimal((i32::from(a) * 100_000 + 127) / 255),
        })
      });
      a::GradientStop {
        position: DrawingmlPercentageValue::Decimal((stop.position * 100_000.0).round() as i32),
        gradient_stop_choice: Some(a::GradientStopChoice::RgbColorModelHex(Box::new(
          a::RgbColorModelHex {
            val: format!("{r:02X}{g:02X}{b:02X}"),
            rgb_color_model_hex_choice: alpha.into_iter().collect(),
            ..Default::default()
          },
        ))),
      }
    })
    .collect();
  Some(FillKind::Gradient(Box::new(a::GradientFill {
    rotate_with_shape: Some(
      super::on_off_property(properties, 0x01bf, 0x20)
        .unwrap_or(false)
        .into(),
    ),
    gradient_stop_list: Some(a::GradientStopList { gradient_stop }),
    gradient_fill_choice: Some(geometry),
    ..Default::default()
  })))
}

// PowerPoint uses the complete cap width when computing a legacy dash.
// In particular a round system dot is a zero-length centerline. Resolve
// the pattern in multiples of the pen width before group placement.
fn dash_pattern(
  properties: &PropertyMap<'_>,
  cap: Option<a::LineCapValues>,
) -> Option<a::OutlineChoice2> {
  use ooxmlsdk::simple_type::DrawingmlPercentageValue;
  let preset = common::StrokeDashPreset::from_office_art(number(properties, 0x01ce)?)?;
  let pen = common::Stroke {
    width: common::Pt(1.0),
    cap: cap.map(|value| match value {
      a::LineCapValues::Round => common::StrokeCap::Round,
      a::LineCapValues::Square => common::StrokeCap::Square,
      a::LineCapValues::Flat => common::StrokeCap::Flat,
    }),
    ..Default::default()
  };
  let percentage =
    |value: common::Pt| DrawingmlPercentageValue::Decimal((value.0 * 100_000.) as i32);
  let lengths = pen.preset_dash_lengths(preset, 1.0)?;
  Some(a::OutlineChoice2::CustomDash(a::CustomDash {
    dash_stop: lengths
      .as_chunks::<2>()
      .0
      .iter()
      .map(|&[dash, space]| a::DashStop {
        dash_length: percentage(dash),
        space_length: percentage(space),
      })
      .collect(),
  }))
}

const BEVEL_EMU: u32 = 13_500;

pub(super) fn shape_extrusion(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
) -> Option<(a::Scene3DType, a::Shape3DType)> {
  let (scene, mut surface) = extrusion(properties, context)?;
  let size = Some(ooxmlsdk::simple_type::CoordinateValue::Emu(i64::from(
    BEVEL_EMU,
  )));
  let preset = Some(a::BevelPresetValues::Angle);
  surface.bevel_top = Some(a::BevelTop {
    width: size,
    height: size,
    preset,
  });
  surface.bevel_bottom = Some(a::BevelBottom {
    width: size,
    height: size,
    preset,
  });
  Some((scene, surface))
}

// MS-ODRAW 2.3.15–16. The parallel projection uses the signs of the
// viewpoint coordinates. The shared renderer has the same nine cameras.
pub(super) fn extrusion(
  properties: &PropertyMap<'_>,
  context: &SlideContext<'_>,
) -> Option<(a::Scene3DType, a::Shape3DType)> {
  use a::PresetCameraValues as Camera;
  if super::on_off_property(properties, 0x02bf, 8) != Some(true)
    || super::on_off_property(properties, 0x02ff, 4) == Some(false)
  {
    return None;
  }
  let x = number(properties, 0x02cb).map_or(1_250_000, |v| v as i32);
  let y = number(properties, 0x02cc).map_or(-1_250_000, |v| v as i32);
  let preset = match (x.signum(), y.signum()) {
    (0, 0) => Camera::LegacyObliqueFront,
    (1, 0) => Camera::LegacyObliqueRight,
    (-1, 0) => Camera::LegacyObliqueLeft,
    (0, 1) => Camera::LegacyObliqueBottom,
    (0, -1) => Camera::LegacyObliqueTop,
    (1, 1) => Camera::LegacyObliqueBottomRight,
    (1, -1) => Camera::LegacyObliqueTopRight,
    (-1, 1) => Camera::LegacyObliqueBottomLeft,
    _ => Camera::LegacyObliqueTopLeft,
  };
  // MS-ODRAW 2.3.16.1–2 constrains rotation to Y followed by X.
  // The camera latitude has the opposite sign from c3DXRotationAngle.
  let angle = |id| f64::from(number(properties, id).unwrap_or_default() as i32) / 65_536.;
  let units = |degrees: f64| ((degrees * 60_000.).round() as i32).rem_euclid(21_600_000);
  let latitude = units(-angle(0x02c1));
  let longitude = units(angle(0x02c0));
  let rotation = (latitude != 0 || longitude != 0).then_some(a::Rotation {
    latitude,
    longitude,
    revolution: 0,
  });
  let key = number(properties, 0x02d3).map_or(50_000, |v| v as i32);
  let ambient = number(properties, 0x02d2).unwrap_or(20_000);
  // Legacy rig ambient intensities in 16.16 fixed point.
  use a::LightRigValues as Rig;
  let lighting = [
    (4_000, Rig::LegacyHarsh1, Rig::LegacyHarsh3),
    (10_000, Rig::LegacyNormal1, Rig::LegacyNormal3),
    (20_000, Rig::LegacyFlat1, Rig::LegacyFlat3),
  ];
  let (_, front, side) = lighting
    .into_iter()
    .min_by_key(|(v, _, _)| ambient.abs_diff(*v))
    .unwrap();
  let rig = if key == 0 { front } else { side };
  let scene = a::Scene3DType {
    camera: Box::new(a::Camera {
      preset,
      rotation,
      ..Default::default()
    }),
    light_rig: Box::new(a::LightRig {
      rig,
      direction: if key > 0 {
        a::LightRigDirectionValues::Bottom
      } else {
        a::LightRigDirectionValues::Top
      },
      ..Default::default()
    }),
    ..Default::default()
  };
  // PowerPoint reserves both bevels from the back depth even on
  // WordArt, which does not paint the bevels.
  let depth = number(properties, 0x0285)
    .unwrap_or(457_200)
    .saturating_sub(2 * BEVEL_EMU);
  let surface = a::Shape3DType {
    extrusion_height: Some(ooxmlsdk::simple_type::CoordinateValue::Emu(i64::from(
      depth,
    ))),
    preset_material: Some(
      if super::on_off_property(properties, 0x02bf, 4) == Some(true) {
        a::PresetMaterialTypeValues::LegacyMetal
      } else {
        a::PresetMaterialTypeValues::LegacyMatte
      },
    ),
    extrusion_color: number(properties, 0x0287)
      .and_then(|value| context.shape_rgb(value))
      .or_else(|| fill_rgb(properties, context))
      .map(|color| {
        Box::new(a::ExtrusionColor {
          extrusion_color_choice: Some(a::ExtrusionColorChoice::RgbColorModelHex(Box::new(
            a::RgbColorModelHex {
              val: super::rgb_string(color),
              ..Default::default()
            },
          ))),
        })
      }),
    ..Default::default()
  };
  Some((scene, surface))
}

pub(super) fn outline(properties: &PropertyMap<'_>) -> Option<Box<a::Outline>> {
  let mut outline = common::drawingml_preset_geometry::office_art_line_ends(
    [0x01d0, 0x01d1].map(|id| number(properties, id).unwrap_or(0)),
    [0x01d2, 0x01d4].map(|id| number(properties, id).unwrap_or(1)),
    [0x01d3, 0x01d5].map(|id| number(properties, id).unwrap_or(1)),
  );
  let cap = number(properties, 0x01d7).and_then(|v| match v {
    0 => Some(a::LineCapValues::Round),
    1 => Some(a::LineCapValues::Square),
    2 => Some(a::LineCapValues::Flat),
    _ => None,
  });
  let dash = dash_pattern(properties, cap);
  let join = number(properties, 0x01d6).and_then(|v| match v {
    0 => Some(a::OutlineChoice3::LineJoinBevel),
    1 => Some(a::OutlineChoice3::Miter(a::Miter::default())),
    2 => Some(a::OutlineChoice3::Round),
    _ => None,
  });
  if dash.is_some() || cap.is_some() || join.is_some() {
    let style = outline.get_or_insert_with(Default::default);
    style.cap_type = cap;
    style.outline_choice2 = dash;
    style.outline_choice3 = join;
  }
  outline
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn concentric_focus_turns_at_the_authored_position() {
    let front = common::Color {
      r: 42,
      ..Default::default()
    };
    let back = common::Color {
      r: 99,
      ..Default::default()
    };
    let samples = |focus| {
      path_stops(front, back, focus)
        .into_iter()
        .map(|s| (s.position, s.color.r))
        .collect::<Vec<_>>()
    };
    assert_eq!(samples(0.), [(0., 99), (1., 42)]);
    assert_eq!(samples(-1.), samples(1.));
    assert_eq!(samples(1.), [(0., 42), (1., 99)]);
    assert_eq!(samples(0.25), [(0., 42), (0.25, 99), (1., 42)]);
    assert_eq!(samples(-0.25), [(0., 99), (0.75, 42), (1., 99)]);
  }

  #[test]
  fn missing_pattern_uses_a_single_page_aligned_duotone_tile() {
    let dark = common::Color {
      r: 0,
      g: 0,
      b: 0,
      a: 255,
    };
    let light = common::Color {
      r: 255,
      g: 255,
      b: 255,
      a: 255,
    };
    let common::Fill::Texture(fill) = bitmap_pattern(None, dark, light).unwrap() else {
      panic!("missing pattern brush");
    };
    assert_eq!(fill.tile_size.width.0, 72.);
    assert_eq!(fill.tile_size.height.0, 72.);
    let tile = image::load_from_memory(&fill.bytes).unwrap().to_luma8();
    assert_eq!(tile.dimensions(), (192, 192));
    assert_eq!(tile.get_pixel(0, 1)[0], 255);
    assert_eq!(tile.get_pixel(1, 1)[0], 0);
    assert_eq!(tile.get_pixel(53, 53)[0], 197);
    assert_eq!(tile.get_pixel(72, 64)[0], 142);
    assert_eq!(tile.get_pixel(96, 88)[0], 170);
  }
}
