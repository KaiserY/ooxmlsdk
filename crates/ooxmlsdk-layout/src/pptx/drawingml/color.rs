use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_diagram as dgm;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::schemas::schemas_openxmlformats_org_presentationml_2006_main as p;

use crate::common::color_math;

const COLOR_PERCENT_MAX: i32 = 100_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Color {
  RgbHex(RgbHexColor),
  RgbPercent(RgbPercentColor),
  Hsl(HslColor),
  Scheme(SchemeColor),
  Preset(PresetColor),
  System(SystemColor),
}

impl Color {
  pub(crate) fn from_solid_fill_choice(choice: &a::SolidFillChoice) -> Option<Self> {
    match choice {
      a::SolidFillChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::SolidFillChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::SolidFillChoice::HslColor(color) => Some(hsl_color(color)),
      a::SolidFillChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::SolidFillChoice::PresetColor(color) => Some(preset_color(color)),
      a::SolidFillChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_highlight_choice(choice: &a::HighlightChoice) -> Option<Self> {
    match choice {
      a::HighlightChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::HighlightChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::HighlightChoice::HslColor(color) => Some(hsl_color(color)),
      a::HighlightChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::HighlightChoice::PresetColor(color) => Some(preset_color(color)),
      a::HighlightChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_bullet_color_choice(choice: &a::BulletColorChoice) -> Option<Self> {
    match choice {
      a::BulletColorChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::BulletColorChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::BulletColorChoice::HslColor(color) => Some(hsl_color(color)),
      a::BulletColorChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::BulletColorChoice::PresetColor(color) => Some(preset_color(color)),
      a::BulletColorChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_extrusion_color_choice(choice: &a::ExtrusionColorChoice) -> Option<Self> {
    match choice {
      a::ExtrusionColorChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::ExtrusionColorChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::ExtrusionColorChoice::HslColor(color) => Some(hsl_color(color)),
      a::ExtrusionColorChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::ExtrusionColorChoice::PresetColor(color) => Some(preset_color(color)),
      a::ExtrusionColorChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_contour_color_choice(choice: &a::ContourColorChoice) -> Option<Self> {
    match choice {
      a::ContourColorChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::ContourColorChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::ContourColorChoice::HslColor(color) => Some(hsl_color(color)),
      a::ContourColorChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::ContourColorChoice::PresetColor(color) => Some(preset_color(color)),
      a::ContourColorChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_underline_fill_choice(choice: &a::UnderlineFillChoice) -> Option<Self> {
    match choice {
      a::UnderlineFillChoice::SolidFill(fill) => fill
        .solid_fill_choice
        .as_ref()
        .and_then(Self::from_solid_fill_choice),
      a::UnderlineFillChoice::GradientFill(fill) => best_solid_gradient_color(fill),
      a::UnderlineFillChoice::PatternFill(fill) => best_solid_pattern_color(fill),
      a::UnderlineFillChoice::NoFill(_)
      | a::UnderlineFillChoice::BlipFill(_)
      | a::UnderlineFillChoice::GroupFill => None,
    }
  }

  pub(crate) fn from_gradient_stop_choice(choice: &a::GradientStopChoice) -> Option<Self> {
    match choice {
      a::GradientStopChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::GradientStopChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::GradientStopChoice::HslColor(color) => Some(hsl_color(color)),
      a::GradientStopChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::GradientStopChoice::PresetColor(color) => Some(preset_color(color)),
      a::GradientStopChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_preset_shadow_choice(choice: &a::PresetShadowChoice) -> Option<Self> {
    match choice {
      a::PresetShadowChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::PresetShadowChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::PresetShadowChoice::HslColor(color) => Some(hsl_color(color)),
      a::PresetShadowChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::PresetShadowChoice::PresetColor(color) => Some(preset_color(color)),
      a::PresetShadowChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_color_replacement_choice(choice: &a::ColorReplacementChoice) -> Option<Self> {
    match choice {
      a::ColorReplacementChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::ColorReplacementChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::ColorReplacementChoice::HslColor(color) => Some(hsl_color(color)),
      a::ColorReplacementChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::ColorReplacementChoice::PresetColor(color) => Some(preset_color(color)),
      a::ColorReplacementChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_duotone_choice(choice: &a::DuotoneChoice) -> Option<Self> {
    match choice {
      a::DuotoneChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::DuotoneChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::DuotoneChoice::HslColor(color) => Some(hsl_color(color)),
      a::DuotoneChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::DuotoneChoice::PresetColor(color) => Some(preset_color(color)),
      a::DuotoneChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_alpha_inverse_choice(choice: &a::AlphaInverseChoice) -> Option<Self> {
    match choice {
      a::AlphaInverseChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::AlphaInverseChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::AlphaInverseChoice::HslColor(color) => Some(hsl_color(color)),
      a::AlphaInverseChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::AlphaInverseChoice::PresetColor(color) => Some(preset_color(color)),
      a::AlphaInverseChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_foreground_color_choice(choice: &a::ForegroundColorChoice) -> Option<Self> {
    match choice {
      a::ForegroundColorChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::ForegroundColorChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::ForegroundColorChoice::HslColor(color) => Some(hsl_color(color)),
      a::ForegroundColorChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::ForegroundColorChoice::PresetColor(color) => Some(preset_color(color)),
      a::ForegroundColorChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_background_color_choice(choice: &a::BackgroundColorChoice) -> Option<Self> {
    match choice {
      a::BackgroundColorChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::BackgroundColorChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::BackgroundColorChoice::HslColor(color) => Some(hsl_color(color)),
      a::BackgroundColorChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::BackgroundColorChoice::PresetColor(color) => Some(preset_color(color)),
      a::BackgroundColorChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_diagram_fill_color_choice(choice: &dgm::FillColorListChoice) -> Option<Self> {
    match choice {
      dgm::FillColorListChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      dgm::FillColorListChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      dgm::FillColorListChoice::HslColor(color) => Some(hsl_color(color)),
      dgm::FillColorListChoice::SchemeColor(color) => Some(scheme_color(color)),
      dgm::FillColorListChoice::PresetColor(color) => Some(preset_color(color)),
      dgm::FillColorListChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_diagram_line_color_choice(choice: &dgm::LineColorListChoice) -> Option<Self> {
    match choice {
      dgm::LineColorListChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      dgm::LineColorListChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      dgm::LineColorListChoice::HslColor(color) => Some(hsl_color(color)),
      dgm::LineColorListChoice::SchemeColor(color) => Some(scheme_color(color)),
      dgm::LineColorListChoice::PresetColor(color) => Some(preset_color(color)),
      dgm::LineColorListChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_diagram_effect_color_choice(choice: &dgm::EffectColorListChoice) -> Self {
    match choice {
      dgm::EffectColorListChoice::RgbColorModelPercentage(color) => rgb_percent_color(color),
      dgm::EffectColorListChoice::RgbColorModelHex(color) => rgb_hex_color(color),
      dgm::EffectColorListChoice::HslColor(color) => hsl_color(color),
      dgm::EffectColorListChoice::SchemeColor(color) => scheme_color(color),
      dgm::EffectColorListChoice::PresetColor(color) => preset_color(color),
      dgm::EffectColorListChoice::SystemColor(color) => system_color(color),
    }
  }

  pub(crate) fn from_diagram_text_fill_color_choice(
    choice: &dgm::TextFillColorListChoice,
  ) -> Option<Self> {
    match choice {
      dgm::TextFillColorListChoice::RgbColorModelPercentage(color) => {
        Some(rgb_percent_color(color))
      }
      dgm::TextFillColorListChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      dgm::TextFillColorListChoice::HslColor(color) => Some(hsl_color(color)),
      dgm::TextFillColorListChoice::SchemeColor(color) => Some(scheme_color(color)),
      dgm::TextFillColorListChoice::PresetColor(color) => Some(preset_color(color)),
      dgm::TextFillColorListChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_fill_reference_choice(choice: &a::FillReferenceChoice) -> Option<Self> {
    match choice {
      a::FillReferenceChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::FillReferenceChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::FillReferenceChoice::HslColor(color) => Some(hsl_color(color)),
      a::FillReferenceChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::FillReferenceChoice::PresetColor(color) => Some(preset_color(color)),
      a::FillReferenceChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_line_reference_choice(choice: &a::LineReferenceChoice) -> Option<Self> {
    match choice {
      a::LineReferenceChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::LineReferenceChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::LineReferenceChoice::HslColor(color) => Some(hsl_color(color)),
      a::LineReferenceChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::LineReferenceChoice::PresetColor(color) => Some(preset_color(color)),
      a::LineReferenceChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_effect_reference_choice(choice: &a::EffectReferenceChoice) -> Option<Self> {
    match choice {
      a::EffectReferenceChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::EffectReferenceChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::EffectReferenceChoice::HslColor(color) => Some(hsl_color(color)),
      a::EffectReferenceChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::EffectReferenceChoice::PresetColor(color) => Some(preset_color(color)),
      a::EffectReferenceChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_font_reference_choice(choice: &a::FontReferenceChoice) -> Option<Self> {
    match choice {
      a::FontReferenceChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::FontReferenceChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::FontReferenceChoice::HslColor(color) => Some(hsl_color(color)),
      a::FontReferenceChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::FontReferenceChoice::PresetColor(color) => Some(preset_color(color)),
      a::FontReferenceChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_table_cell_text_style_choice(
    choice: &a::TableCellTextStyleChoice2,
  ) -> Option<Self> {
    match choice {
      a::TableCellTextStyleChoice2::RgbColorModelPercentage(color) => {
        Some(rgb_percent_color(color))
      }
      a::TableCellTextStyleChoice2::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::TableCellTextStyleChoice2::HslColor(color) => Some(hsl_color(color)),
      a::TableCellTextStyleChoice2::SchemeColor(color) => Some(scheme_color(color)),
      a::TableCellTextStyleChoice2::PresetColor(color) => Some(preset_color(color)),
      a::TableCellTextStyleChoice2::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_background_style_reference_choice(
    choice: &p::BackgroundStyleReferenceChoice,
  ) -> Option<Self> {
    match choice {
      p::BackgroundStyleReferenceChoice::RgbColorModelPercentage(color) => {
        Some(rgb_percent_color(color))
      }
      p::BackgroundStyleReferenceChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      p::BackgroundStyleReferenceChoice::HslColor(color) => Some(hsl_color(color)),
      p::BackgroundStyleReferenceChoice::SchemeColor(color) => Some(scheme_color(color)),
      p::BackgroundStyleReferenceChoice::PresetColor(color) => Some(preset_color(color)),
      p::BackgroundStyleReferenceChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_color_from_choice(choice: &a::ColorFromChoice) -> Option<Self> {
    match choice {
      a::ColorFromChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::ColorFromChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::ColorFromChoice::HslColor(color) => Some(hsl_color(color)),
      a::ColorFromChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::ColorFromChoice::PresetColor(color) => Some(preset_color(color)),
      a::ColorFromChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_color_to_choice(choice: &a::ColorToChoice) -> Option<Self> {
    match choice {
      a::ColorToChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::ColorToChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::ColorToChoice::HslColor(color) => Some(hsl_color(color)),
      a::ColorToChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::ColorToChoice::PresetColor(color) => Some(preset_color(color)),
      a::ColorToChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_glow_choice(choice: &a::GlowChoice) -> Option<Self> {
    match choice {
      a::GlowChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::GlowChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::GlowChoice::HslColor(color) => Some(hsl_color(color)),
      a::GlowChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::GlowChoice::PresetColor(color) => Some(preset_color(color)),
      a::GlowChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_inner_shadow_choice(choice: &a::InnerShadowChoice) -> Option<Self> {
    match choice {
      a::InnerShadowChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::InnerShadowChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::InnerShadowChoice::HslColor(color) => Some(hsl_color(color)),
      a::InnerShadowChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::InnerShadowChoice::PresetColor(color) => Some(preset_color(color)),
      a::InnerShadowChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn from_outer_shadow_choice(choice: &a::OuterShadowChoice) -> Option<Self> {
    match choice {
      a::OuterShadowChoice::RgbColorModelPercentage(color) => Some(rgb_percent_color(color)),
      a::OuterShadowChoice::RgbColorModelHex(color) => Some(rgb_hex_color(color)),
      a::OuterShadowChoice::HslColor(color) => Some(hsl_color(color)),
      a::OuterShadowChoice::SchemeColor(color) => Some(scheme_color(color)),
      a::OuterShadowChoice::PresetColor(color) => Some(preset_color(color)),
      a::OuterShadowChoice::SystemColor(color) => Some(system_color(color)),
    }
  }

  pub(crate) fn resolve_rgb<F>(
    &self,
    scheme_resolver: &mut F,
    placeholder_color: Option<&Color>,
  ) -> Option<ResolvedColor>
  where
    F: FnMut(a::SchemeColorValues) -> Option<Color>,
  {
    self.resolve_rgb_standard(scheme_resolver, placeholder_color)
  }

  /// Resolves ordered DrawingML color transformations without quantizing to
  /// 8-bit sRGB between steps. Office keeps that precision across direct and
  /// inherited `shade`/`tint` and HSL transforms, and permits `satMod` to
  /// exceed 100% before clipping the final sRGB channels.
  pub(crate) fn resolve_rgb_preserving_transform_precision<F>(
    &self,
    scheme_resolver: &mut F,
    placeholder_color: Option<&Color>,
  ) -> Option<ResolvedColor>
  where
    F: FnMut(a::SchemeColorValues) -> Option<Color>,
  {
    self
      .resolve_precise_color(
        scheme_resolver,
        placeholder_color,
        TransformPrecision::Continuous,
      )
      .map(PreciseResolvedColor::into_resolved)
  }

  /// Resolves the same precise transform graph but uses Word's fixed-output
  /// device-surface truncation for the final sRGB byte boundary. This is not
  /// the general DrawingML quantizer: direct and inherited paints retain the
  /// nearest-byte contract exposed by `resolve_rgb_preserving_transform_precision`.
  pub(crate) fn resolve_rgb_for_word_fixed_output_effect<F>(
    &self,
    scheme_resolver: &mut F,
    placeholder_color: Option<&Color>,
  ) -> Option<ResolvedColor>
  where
    F: FnMut(a::SchemeColorValues) -> Option<Color>,
  {
    self
      .resolve_precise_color(
        scheme_resolver,
        placeholder_color,
        TransformPrecision::Continuous,
      )
      .map(PreciseResolvedColor::into_word_fixed_output_effect)
  }

  fn resolve_rgb_standard<F>(
    &self,
    scheme_resolver: &mut F,
    placeholder_color: Option<&Color>,
  ) -> Option<ResolvedColor>
  where
    F: FnMut(a::SchemeColorValues) -> Option<Color>,
  {
    let (mut color, transformations) = match self {
      Self::RgbHex(color) => (
        ResolvedColor::from_hex(&color.value)?,
        color.transformations.as_slice(),
      ),
      Self::RgbPercent(color) => (
        ResolvedColor::new(
          crgb_percent_to_channel(color.red),
          crgb_percent_to_channel(color.green),
          crgb_percent_to_channel(color.blue),
        ),
        color.transformations.as_slice(),
      ),
      Self::Hsl(color) => (
        drawingml_hsl_to_rgb(color.hue, color.saturation, color.luminance),
        color.transformations.as_slice(),
      ),
      Self::System(color) => (
        ResolvedColor::from_hex(color.last_color.as_deref()?)?,
        color.transformations.as_slice(),
      ),
      Self::Preset(color) => (
        preset_color_rgb(color.value)?,
        color.transformations.as_slice(),
      ),
      Self::Scheme(color) => {
        let base = if color.value == a::SchemeColorValues::PhColor {
          match placeholder_color {
            Some(Self::Scheme(placeholder))
              if placeholder.value == a::SchemeColorValues::PhColor =>
            {
              None
            }
            _ => placeholder_color.cloned(),
          }
        } else {
          scheme_resolver(color.value)
        }?;
        let mut resolved = base.resolve_rgb_standard(scheme_resolver, placeholder_color)?;
        apply_transformations(&mut resolved, &color.transformations);
        return Some(resolved);
      }
    };
    apply_transformations(&mut color, transformations);
    Some(color)
  }

  pub(crate) fn resolve_text_rgb<F>(&self, scheme_resolver: &mut F) -> Option<ResolvedColor>
  where
    F: FnMut(a::SchemeColorValues) -> Option<Color>,
  {
    self
      .resolve_precise_color(scheme_resolver, None, TransformPrecision::ScRgbPercentage)
      .map(PreciseResolvedColor::into_resolved)
  }

  fn resolve_precise_color<F>(
    &self,
    scheme_resolver: &mut F,
    placeholder_color: Option<&Color>,
    precision: TransformPrecision,
  ) -> Option<PreciseResolvedColor>
  where
    F: FnMut(a::SchemeColorValues) -> Option<Color>,
  {
    let (mut color, transformations) = match self {
      Self::RgbHex(color) => (
        PreciseResolvedColor::from_hex(&color.value)?,
        color.transformations.as_slice(),
      ),
      Self::RgbPercent(color) => (
        PreciseResolvedColor::from_scrgb_percent(color.red, color.green, color.blue),
        color.transformations.as_slice(),
      ),
      Self::Hsl(color) => (
        PreciseResolvedColor::from_hsl(color.hue, color.saturation, color.luminance),
        color.transformations.as_slice(),
      ),
      Self::System(color) => (
        PreciseResolvedColor::from_hex(color.last_color.as_deref()?)?,
        color.transformations.as_slice(),
      ),
      Self::Preset(color) => (
        PreciseResolvedColor::from_resolved(preset_color_rgb(color.value)?),
        color.transformations.as_slice(),
      ),
      Self::Scheme(color) => {
        let base = if color.value == a::SchemeColorValues::PhColor {
          match placeholder_color {
            Some(Self::Scheme(placeholder))
              if placeholder.value == a::SchemeColorValues::PhColor =>
            {
              None
            }
            _ => placeholder_color.cloned(),
          }
        } else {
          scheme_resolver(color.value)
        }?;
        let mut resolved =
          base.resolve_precise_color(scheme_resolver, placeholder_color, precision)?;
        resolved.apply_color_record(&color.transformations, precision);
        return Some(resolved);
      }
    };
    color.apply_color_record(transformations, precision);
    Some(color)
  }
}

fn best_solid_gradient_color(fill: &a::GradientFill) -> Option<Color> {
  // FillProperties::getBestSolidColor() uses the first gradient stop, or the
  // second stop when there are more than two stops.
  let stops = &fill.gradient_stop_list.as_ref()?.gradient_stop;
  let index = usize::from(stops.len() > 2);
  stops
    .get(index)?
    .gradient_stop_choice
    .as_ref()
    .and_then(Color::from_gradient_stop_choice)
}

fn best_solid_pattern_color(fill: &a::PatternFill) -> Option<Color> {
  // prefers used pattern background color, otherwise foreground color.
  fill
    .background_color
    .as_ref()
    .and_then(|color| color.background_color_choice.as_ref())
    .and_then(Color::from_background_color_choice)
    .or_else(|| {
      fill
        .foreground_color
        .as_ref()
        .and_then(|color| color.foreground_color_choice.as_ref())
        .and_then(Color::from_foreground_color_choice)
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RgbHexColor {
  pub(crate) value: String,
  pub(crate) transformations: Vec<ColorTransformation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RgbPercentColor {
  pub(crate) red: i32,
  pub(crate) green: i32,
  pub(crate) blue: i32,
  pub(crate) transformations: Vec<ColorTransformation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HslColor {
  pub(crate) hue: i32,
  pub(crate) saturation: i32,
  pub(crate) luminance: i32,
  pub(crate) transformations: Vec<ColorTransformation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SchemeColor {
  pub(crate) value: a::SchemeColorValues,
  pub(crate) transformations: Vec<ColorTransformation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PresetColor {
  pub(crate) value: a::PresetColorValues,
  pub(crate) transformations: Vec<ColorTransformation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SystemColor {
  pub(crate) value: a::SystemColorValues,
  pub(crate) last_color: Option<String>,
  pub(crate) transformations: Vec<ColorTransformation>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResolvedColor {
  pub(crate) r: u8,
  pub(crate) g: u8,
  pub(crate) b: u8,
  pub(crate) alpha: i32,
}

impl ResolvedColor {
  pub(crate) fn new(r: u8, g: u8, b: u8) -> Self {
    Self {
      r,
      g,
      b,
      alpha: COLOR_PERCENT_MAX,
    }
  }

  pub(crate) fn from_hex(hex: &str) -> Option<Self> {
    if hex.len() != 6 {
      return None;
    }
    Some(Self::new(
      u8::from_str_radix(&hex[0..2], 16).ok()?,
      u8::from_str_radix(&hex[2..4], 16).ok()?,
      u8::from_str_radix(&hex[4..6], 16).ok()?,
    ))
  }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TransformPrecision {
  Continuous,
  ScRgbPercentage,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PreciseColorSpace {
  Srgb([f64; 3]),
  ScRgb([f64; 3]),
  Hsl {
    hue_degrees: f64,
    saturation: f64,
    luminance: f64,
  },
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PreciseResolvedColor {
  space: PreciseColorSpace,
  alpha: i32,
}

impl PreciseResolvedColor {
  fn from_resolved(color: ResolvedColor) -> Self {
    Self {
      space: PreciseColorSpace::Srgb([
        f64::from(color.r) / 255.0,
        f64::from(color.g) / 255.0,
        f64::from(color.b) / 255.0,
      ]),
      alpha: color.alpha,
    }
  }

  fn from_hex(hex: &str) -> Option<Self> {
    ResolvedColor::from_hex(hex).map(Self::from_resolved)
  }

  fn from_scrgb_percent(red: i32, green: i32, blue: i32) -> Self {
    Self {
      space: PreciseColorSpace::ScRgb([
        drawingml_ratio(red),
        drawingml_ratio(green),
        drawingml_ratio(blue),
      ]),
      alpha: COLOR_PERCENT_MAX,
    }
  }

  fn from_hsl(hue: i32, saturation: i32, luminance: i32) -> Self {
    Self {
      space: PreciseColorSpace::Hsl {
        hue_degrees: f64::from(hue.rem_euclid(360 * 60_000)) / 60_000.0,
        saturation: drawingml_ratio(saturation),
        luminance: drawingml_ratio(luminance),
      },
      alpha: COLOR_PERCENT_MAX,
    }
  }

  fn into_resolved(mut self) -> ResolvedColor {
    self.ensure_srgb();
    let PreciseColorSpace::Srgb(channels) = self.space else {
      unreachable!("color conversion must finish in sRGB")
    };
    let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    ResolvedColor {
      r: channel(channels[0]),
      g: channel(channels[1]),
      b: channel(channels[2]),
      alpha: self.alpha.clamp(0, COLOR_PERCENT_MAX),
    }
  }

  fn into_word_fixed_output_effect(mut self) -> ResolvedColor {
    self.ensure_srgb();
    let PreciseColorSpace::Srgb(channels) = self.space else {
      unreachable!("color conversion must finish in sRGB")
    };
    ResolvedColor {
      r: color_math::drawingml_srgb_unit_to_u8(channels[0]),
      g: color_math::drawingml_srgb_unit_to_u8(channels[1]),
      b: color_math::drawingml_srgb_unit_to_u8(channels[2]),
      alpha: self.alpha.clamp(0, COLOR_PERCENT_MAX),
    }
  }

  fn apply_color_record(
    &mut self,
    transforms: &[ColorTransformation],
    precision: TransformPrecision,
  ) {
    if transforms.is_empty() {
      return;
    }
    // PowerPoint stores the input and flattened result of a solid text color
    // in integer scRGB percentages. The transform list itself retains precision.
    if precision == TransformPrecision::ScRgbPercentage {
      self.quantize_scrgb_percentage();
    }
    self.apply_transformations(transforms);
    if precision == TransformPrecision::ScRgbPercentage {
      self.quantize_scrgb_percentage();
    }
  }

  fn quantize_scrgb_percentage(&mut self) {
    let scale = f64::from(COLOR_PERCENT_MAX);
    for channel in self.scrgb_components() {
      *channel = (*channel * scale).round() / scale;
    }
  }

  fn apply_transformations(&mut self, transformations: &[ColorTransformation]) {
    for &transformation in transformations {
      self.apply_transformation(transformation);
    }
  }

  fn apply_transformation(&mut self, transformation: ColorTransformation) {
    let value = transformation.value.unwrap_or(0);
    match transformation.kind {
      ColorTransformationKind::Red => self.set_scrgb_component(0, drawingml_ratio(value)),
      ColorTransformationKind::RedMod => self.mod_scrgb_component(0, value),
      ColorTransformationKind::RedOff => self.offset_scrgb_component(0, value),
      ColorTransformationKind::Green => self.set_scrgb_component(1, drawingml_ratio(value)),
      ColorTransformationKind::GreenMod => self.mod_scrgb_component(1, value),
      ColorTransformationKind::GreenOff => self.offset_scrgb_component(1, value),
      ColorTransformationKind::Blue => self.set_scrgb_component(2, drawingml_ratio(value)),
      ColorTransformationKind::BlueMod => self.mod_scrgb_component(2, value),
      ColorTransformationKind::BlueOff => self.offset_scrgb_component(2, value),
      ColorTransformationKind::Alpha => self.alpha = clamp_percent(value),
      ColorTransformationKind::AlphaMod => {
        self.alpha = mod_value(self.alpha, value, COLOR_PERCENT_MAX);
      }
      ColorTransformationKind::AlphaOff => {
        self.alpha = offset_value(self.alpha, value, COLOR_PERCENT_MAX);
      }
      ColorTransformationKind::Shade => self.apply_scrgb_shade(value),
      ColorTransformationKind::Tint => self.apply_scrgb_tint(value),
      ColorTransformationKind::Gray => self.apply_gray(),
      ColorTransformationKind::Comp => self.apply_complement(),
      ColorTransformationKind::Inv => self.apply_scrgb_inverse(),
      ColorTransformationKind::Gamma => self.apply_scrgb_gamma(false),
      ColorTransformationKind::InvGamma => self.apply_scrgb_gamma(true),
      ColorTransformationKind::Hue
      | ColorTransformationKind::HueMod
      | ColorTransformationKind::HueOff
      | ColorTransformationKind::Sat
      | ColorTransformationKind::SatMod
      | ColorTransformationKind::SatOff
      | ColorTransformationKind::Lum
      | ColorTransformationKind::LumMod
      | ColorTransformationKind::LumOff => self.apply_hsl_transform(transformation.kind, value),
    }
  }

  fn ensure_srgb(&mut self) {
    self.space = match self.space {
      PreciseColorSpace::Srgb(channels) => PreciseColorSpace::Srgb(channels),
      PreciseColorSpace::ScRgb(channels) => {
        PreciseColorSpace::Srgb(channels.map(linear_to_srgb_f64))
      }
      PreciseColorSpace::Hsl {
        hue_degrees,
        saturation,
        luminance,
      } => PreciseColorSpace::Srgb(hsl_to_srgb_f64(hue_degrees, saturation, luminance)),
    };
  }

  fn ensure_scrgb(&mut self) {
    if matches!(self.space, PreciseColorSpace::ScRgb(_)) {
      return;
    }
    self.ensure_srgb();
    let PreciseColorSpace::Srgb(channels) = self.space else {
      unreachable!("sRGB conversion must produce sRGB components")
    };
    self.space = PreciseColorSpace::ScRgb(channels.map(srgb_to_linear_f64));
  }

  fn ensure_hsl(&mut self) {
    if matches!(self.space, PreciseColorSpace::Hsl { .. }) {
      return;
    }
    self.ensure_srgb();
    let PreciseColorSpace::Srgb(channels) = self.space else {
      unreachable!("sRGB conversion must produce sRGB components")
    };
    let [hue_degrees, saturation, luminance] = srgb_to_hsl_f64(channels);
    self.space = PreciseColorSpace::Hsl {
      hue_degrees,
      saturation,
      luminance,
    };
  }

  fn scrgb_components(&mut self) -> &mut [f64; 3] {
    self.ensure_scrgb();
    let PreciseColorSpace::ScRgb(channels) = &mut self.space else {
      unreachable!("scRGB conversion must produce scRGB components")
    };
    channels
  }

  fn set_scrgb_component(&mut self, index: usize, value: f64) {
    self.scrgb_components()[index] = value.clamp(0.0, 1.0);
  }

  fn mod_scrgb_component(&mut self, index: usize, value: i32) {
    let factor = f64::from(value.max(0)) / f64::from(COLOR_PERCENT_MAX);
    let channels = self.scrgb_components();
    channels[index] = (channels[index] * factor).clamp(0.0, 1.0);
  }

  fn offset_scrgb_component(&mut self, index: usize, value: i32) {
    let offset = f64::from(value) / f64::from(COLOR_PERCENT_MAX);
    let channels = self.scrgb_components();
    channels[index] = (channels[index] + offset).clamp(0.0, 1.0);
  }

  fn apply_scrgb_shade(&mut self, value: i32) {
    let retention = drawingml_ratio(value);
    for channel in self.scrgb_components() {
      *channel = (*channel * retention).clamp(0.0, 1.0);
    }
  }

  fn apply_scrgb_tint(&mut self, value: i32) {
    let retention = drawingml_ratio(value);
    for channel in self.scrgb_components() {
      *channel = (1.0 - (1.0 - *channel) * retention).clamp(0.0, 1.0);
    }
  }

  fn apply_gray(&mut self) {
    self.ensure_srgb();
    let PreciseColorSpace::Srgb(channels) = &mut self.space else {
      unreachable!("sRGB conversion must produce sRGB components")
    };
    let gray = channels[0] * 0.22 + channels[1] * 0.72 + channels[2] * 0.06;
    *channels = [gray; 3];
  }

  fn apply_complement(&mut self) {
    self.ensure_hsl();
    let PreciseColorSpace::Hsl { hue_degrees, .. } = &mut self.space else {
      unreachable!("HSL conversion must produce HSL components")
    };
    *hue_degrees = (*hue_degrees + 180.0).rem_euclid(360.0);
  }

  fn apply_scrgb_inverse(&mut self) {
    for channel in self.scrgb_components() {
      *channel = 1.0 - *channel;
    }
  }

  fn apply_scrgb_gamma(&mut self, inverse: bool) {
    for channel in self.scrgb_components() {
      *channel = if inverse {
        srgb_to_linear_f64(*channel)
      } else {
        linear_to_srgb_f64(*channel)
      };
    }
  }

  fn apply_hsl_transform(&mut self, kind: ColorTransformationKind, value: i32) {
    self.ensure_hsl();
    let PreciseColorSpace::Hsl {
      hue_degrees,
      saturation,
      luminance,
    } = &mut self.space
    else {
      unreachable!("HSL conversion must produce HSL components")
    };
    match kind {
      ColorTransformationKind::Hue => {
        *hue_degrees = f64::from(value.rem_euclid(360 * 60_000)) / 60_000.0;
      }
      ColorTransformationKind::HueMod => {
        *hue_degrees =
          (*hue_degrees * f64::from(value.max(0)) / f64::from(COLOR_PERCENT_MAX)).clamp(0.0, 360.0);
      }
      ColorTransformationKind::HueOff => {
        *hue_degrees = (*hue_degrees + f64::from(value) / 60_000.0).rem_euclid(360.0);
      }
      ColorTransformationKind::Sat => *saturation = drawingml_ratio(value),
      ColorTransformationKind::SatMod => {
        *saturation =
          (*saturation * f64::from(value.max(0)) / f64::from(COLOR_PERCENT_MAX)).max(0.0);
      }
      ColorTransformationKind::SatOff => {
        *saturation =
          (*saturation + f64::from(value) / f64::from(COLOR_PERCENT_MAX)).clamp(0.0, 1.0);
      }
      ColorTransformationKind::Lum => *luminance = drawingml_ratio(value),
      ColorTransformationKind::LumMod => {
        *luminance =
          (*luminance * f64::from(value.max(0)) / f64::from(COLOR_PERCENT_MAX)).clamp(0.0, 1.0);
      }
      ColorTransformationKind::LumOff => {
        *luminance = (*luminance + f64::from(value) / f64::from(COLOR_PERCENT_MAX)).clamp(0.0, 1.0);
      }
      _ => unreachable!("non-HSL transform routed to HSL handler"),
    }
    if *luminance == 0.0 || *luminance == 1.0 {
      *saturation = 0.0;
    }
  }
}

/// Applies a fixed-output effect color graph to an already resolved sRGB
/// base without an intermediate 8-bit boundary. This adapter is shared by
/// DrawingML and Word 2010 effect hosts; opacity remains the responsibility of
/// the host because W14 assigns different semantics to its `alpha` child.
pub(crate) fn resolve_word_fixed_output_effect_rgb(
  rgb: [u8; 3],
  transformations: impl IntoIterator<Item = ColorTransformation>,
) -> [u8; 3] {
  let resolved = resolve_rgb_color_graph(rgb, transformations).into_word_fixed_output_effect();
  [resolved.r, resolved.g, resolved.b]
}

/// W14 solid text shares the precise effect color graph, but ordinary and
/// shadowed text colors select nearest final bytes rather than the truncated
/// texture samples used by fixed-output effects.
pub(crate) fn resolve_word_text_fill_rgb(
  rgb: [u8; 3],
  transformations: impl IntoIterator<Item = ColorTransformation>,
) -> [u8; 3] {
  let resolved = resolve_rgb_color_graph(rgb, transformations).into_resolved();
  [resolved.r, resolved.g, resolved.b]
}

fn resolve_rgb_color_graph(
  rgb: [u8; 3],
  transformations: impl IntoIterator<Item = ColorTransformation>,
) -> PreciseResolvedColor {
  let mut color = PreciseResolvedColor::from_resolved(ResolvedColor::new(rgb[0], rgb[1], rgb[2]));
  for transformation in transformations {
    color.apply_transformation(transformation);
  }
  color
}

fn drawingml_ratio(value: i32) -> f64 {
  f64::from(value.clamp(0, COLOR_PERCENT_MAX)) / f64::from(COLOR_PERCENT_MAX)
}

fn srgb_to_linear_f64(value: f64) -> f64 {
  let value = value.clamp(0.0, 1.0);
  if value <= 0.040_45 {
    value / 12.92
  } else {
    ((value + 0.055) / 1.055).powf(2.4)
  }
}

fn linear_to_srgb_f64(value: f64) -> f64 {
  let value = value.clamp(0.0, 1.0);
  if value <= 0.003_130_8 {
    value * 12.92
  } else {
    1.055 * value.powf(1.0 / 2.4) - 0.055
  }
}

fn srgb_to_hsl_f64([red, green, blue]: [f64; 3]) -> [f64; 3] {
  let maximum = red.max(green).max(blue);
  let minimum = red.min(green).min(blue);
  let spread = maximum - minimum;
  let luminance = (maximum + minimum) * 0.5;
  if spread <= f64::EPSILON {
    return [0.0, 0.0, luminance];
  }
  let mut hue_degrees = if maximum == red {
    60.0 * ((green - blue) / spread).rem_euclid(6.0)
  } else if maximum == green {
    60.0 * ((blue - red) / spread + 2.0)
  } else {
    60.0 * ((red - green) / spread + 4.0)
  };
  hue_degrees = hue_degrees.rem_euclid(360.0);
  let saturation = spread / (1.0 - (2.0 * luminance - 1.0).abs()).max(f64::EPSILON);
  [hue_degrees, saturation, luminance]
}

fn hsl_to_srgb_f64(hue_degrees: f64, saturation: f64, luminance: f64) -> [f64; 3] {
  let hue_degrees = hue_degrees.rem_euclid(360.0);
  let luminance = luminance.clamp(0.0, 1.0);
  let saturation = saturation.max(0.0);
  let chroma = (1.0 - (2.0 * luminance - 1.0).abs()) * saturation;
  let secondary = chroma * (1.0 - ((hue_degrees / 60.0).rem_euclid(2.0) - 1.0).abs());
  let offset = luminance - chroma * 0.5;
  let channels = match hue_degrees {
    value if value < 60.0 => [chroma, secondary, 0.0],
    value if value < 120.0 => [secondary, chroma, 0.0],
    value if value < 180.0 => [0.0, chroma, secondary],
    value if value < 240.0 => [0.0, secondary, chroma],
    value if value < 300.0 => [secondary, 0.0, chroma],
    _ => [chroma, 0.0, secondary],
  };
  channels.map(|channel| (channel + offset).clamp(0.0, 1.0))
}

pub(crate) fn apply_excel_tint(mut color: ResolvedColor, tint: f64) -> ResolvedColor {
  // MS-XLSB XFPropColor stores tint on a signed scale from -32767 to 32767.
  let scale = i32::from(i16::MAX);
  let tint = (tint.clamp(-1.0, 1.0) * f64::from(scale)) as i32;
  if tint == 0 {
    return color;
  }

  // ECMA-376 Part 1, 18.3.1.15 defines SpreadsheetML tint in HLS
  // luminance. Office output follows the integral RGB/HLS conversion from
  // Microsoft KB Q29240 with the legacy 0..240 HLS range. That integer
  // boundary is observable in Office PDFs and differs by a few channels from
  // DrawingML's 0..100000 transformations and a floating-point HSL round trip.
  let (hue, luminance, saturation) = excel_rgb_to_hls(color);
  let retained = scale - tint.abs();
  let mut luminance = luminance * retained / scale;
  if tint > 0 {
    // The retained luminance and retained white each truncate to an HLS unit.
    luminance += EXCEL_HLS_MAX - EXCEL_HLS_MAX * retained / scale;
  }
  let resolved = excel_hls_to_rgb(hue, luminance, saturation);
  set_rgb_preserve_alpha(&mut color, resolved);
  color
}

const EXCEL_HLS_MAX: i32 = 240;
const EXCEL_RGB_MAX: i32 = 255;

fn excel_rgb_to_hls(color: ResolvedColor) -> (i32, i32, i32) {
  let red = i32::from(color.r);
  let green = i32::from(color.g);
  let blue = i32::from(color.b);
  let maximum = red.max(green).max(blue);
  let minimum = red.min(green).min(blue);
  let luminance = ((maximum + minimum) * EXCEL_HLS_MAX + EXCEL_RGB_MAX) / (2 * EXCEL_RGB_MAX);
  if maximum == minimum {
    return (EXCEL_HLS_MAX * 2 / 3, luminance, 0);
  }

  let spread = maximum - minimum;
  let saturation = if luminance <= EXCEL_HLS_MAX / 2 {
    (spread * EXCEL_HLS_MAX + (maximum + minimum) / 2) / (maximum + minimum)
  } else {
    (spread * EXCEL_HLS_MAX + (2 * EXCEL_RGB_MAX - maximum - minimum) / 2)
      / (2 * EXCEL_RGB_MAX - maximum - minimum)
  };
  let hue_sector = EXCEL_HLS_MAX / 6;
  let red_delta = ((maximum - red) * hue_sector + spread / 2) / spread;
  let green_delta = ((maximum - green) * hue_sector + spread / 2) / spread;
  let blue_delta = ((maximum - blue) * hue_sector + spread / 2) / spread;
  let hue = if red == maximum {
    blue_delta - green_delta
  } else if green == maximum {
    EXCEL_HLS_MAX / 3 + red_delta - blue_delta
  } else {
    EXCEL_HLS_MAX * 2 / 3 + green_delta - red_delta
  }
  .rem_euclid(EXCEL_HLS_MAX);
  (hue, luminance, saturation)
}

fn excel_hls_to_rgb(hue: i32, luminance: i32, saturation: i32) -> ResolvedColor {
  if saturation == 0 {
    let channel = ((luminance * EXCEL_RGB_MAX + EXCEL_HLS_MAX / 2) / EXCEL_HLS_MAX) as u8;
    return ResolvedColor::new(channel, channel, channel);
  }

  let magic_2 = if luminance <= EXCEL_HLS_MAX / 2 {
    (luminance * (EXCEL_HLS_MAX + saturation) + EXCEL_HLS_MAX / 2) / EXCEL_HLS_MAX
  } else {
    luminance + saturation - (luminance * saturation + EXCEL_HLS_MAX / 2) / EXCEL_HLS_MAX
  };
  let magic_1 = 2 * luminance - magic_2;
  let channel = |channel_hue| {
    ((excel_hue_to_rgb(magic_1, magic_2, channel_hue) * EXCEL_RGB_MAX + EXCEL_HLS_MAX / 2)
      / EXCEL_HLS_MAX) as u8
  };
  ResolvedColor::new(
    channel(hue + EXCEL_HLS_MAX / 3),
    channel(hue),
    channel(hue - EXCEL_HLS_MAX / 3),
  )
}

fn excel_hue_to_rgb(magic_1: i32, magic_2: i32, hue: i32) -> i32 {
  let hue = hue.rem_euclid(EXCEL_HLS_MAX);
  if hue < EXCEL_HLS_MAX / 6 {
    magic_1 + ((magic_2 - magic_1) * hue + EXCEL_HLS_MAX / 12) / (EXCEL_HLS_MAX / 6)
  } else if hue < EXCEL_HLS_MAX / 2 {
    magic_2
  } else if hue < EXCEL_HLS_MAX * 2 / 3 {
    magic_1
      + ((magic_2 - magic_1) * (EXCEL_HLS_MAX * 2 / 3 - hue) + EXCEL_HLS_MAX / 12)
        / (EXCEL_HLS_MAX / 6)
  } else {
    magic_1
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ColorTransformation {
  pub(crate) kind: ColorTransformationKind,
  pub(crate) value: Option<i32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ColorTransformationKind {
  Red,
  RedMod,
  RedOff,
  Green,
  GreenMod,
  GreenOff,
  Blue,
  BlueMod,
  BlueOff,
  Alpha,
  AlphaMod,
  AlphaOff,
  Hue,
  HueMod,
  HueOff,
  Sat,
  SatMod,
  SatOff,
  Lum,
  LumMod,
  LumOff,
  Shade,
  Tint,
  Gray,
  Comp,
  Inv,
  Gamma,
  InvGamma,
}

pub(crate) fn rgb_hex_color(color: &a::RgbColorModelHex) -> Color {
  Color::RgbHex(RgbHexColor {
    value: color.val.clone(),
    transformations: transformations_from_rgb_color_model_hex_choices(
      &color.rgb_color_model_hex_choice,
    ),
  })
}

pub(crate) fn rgb_percent_color(color: &a::RgbColorModelPercentage) -> Color {
  Color::RgbPercent(RgbPercentColor {
    red: percent_value(color.red_portion),
    green: percent_value(color.green_portion),
    blue: percent_value(color.blue_portion),
    transformations: transformations_from_rgb_color_model_percentage_choices(
      &color.rgb_color_model_percentage_choice,
    ),
  })
}

pub(crate) fn hsl_color(color: &a::HslColor) -> Color {
  Color::Hsl(HslColor {
    hue: color.hue_value,
    saturation: percent_value(color.sat_value),
    luminance: percent_value(color.lum_value),
    transformations: transformations_from_hsl_color_choices(&color.hsl_color_choice),
  })
}

pub(crate) fn scheme_color(color: &a::SchemeColor) -> Color {
  Color::Scheme(SchemeColor {
    value: color.val,
    transformations: transformations_from_scheme_color_choices(&color.scheme_color_choice),
  })
}

pub(crate) fn preset_color(color: &a::PresetColor) -> Color {
  Color::Preset(PresetColor {
    value: color.val,
    transformations: transformations_from_preset_color_choices(&color.preset_color_choice),
  })
}

pub(crate) fn system_color(color: &a::SystemColor) -> Color {
  Color::System(SystemColor {
    value: color.val,
    last_color: color.last_color.clone(),
    transformations: transformations_from_system_color_choices(&color.system_color_choice),
  })
}

fn percent_value(value: ooxmlsdk::simple_type::DrawingmlPercentageValue) -> i32 {
  value.as_drawingml_percent()
}

macro_rules! color_transformations_from_choices {
  ($fn_name:ident, $choice_ty:ident) => {
    fn $fn_name(choices: &[a::$choice_ty]) -> Vec<ColorTransformation> {
      choices
        .iter()
        .map(|choice| match choice {
          a::$choice_ty::Tint(value) => {
            valued_transform(ColorTransformationKind::Tint, percent_value(value.val))
          }
          a::$choice_ty::Shade(value) => {
            valued_transform(ColorTransformationKind::Shade, percent_value(value.val))
          }
          a::$choice_ty::Complement => empty_transform(ColorTransformationKind::Comp),
          a::$choice_ty::Inverse => empty_transform(ColorTransformationKind::Inv),
          a::$choice_ty::Gray => empty_transform(ColorTransformationKind::Gray),
          a::$choice_ty::Alpha(value) => {
            valued_transform(ColorTransformationKind::Alpha, percent_value(value.val))
          }
          a::$choice_ty::AlphaOffset(value) => {
            valued_transform(ColorTransformationKind::AlphaOff, percent_value(value.val))
          }
          a::$choice_ty::AlphaModulation(value) => {
            valued_transform(ColorTransformationKind::AlphaMod, percent_value(value.val))
          }
          a::$choice_ty::Hue(value) => valued_transform(ColorTransformationKind::Hue, value.val),
          a::$choice_ty::HueOffset(value) => {
            valued_transform(ColorTransformationKind::HueOff, value.val)
          }
          a::$choice_ty::HueModulation(value) => {
            valued_transform(ColorTransformationKind::HueMod, percent_value(value.val))
          }
          a::$choice_ty::Saturation(value) => {
            valued_transform(ColorTransformationKind::Sat, percent_value(value.val))
          }
          a::$choice_ty::SaturationOffset(value) => {
            valued_transform(ColorTransformationKind::SatOff, percent_value(value.val))
          }
          a::$choice_ty::SaturationModulation(value) => {
            valued_transform(ColorTransformationKind::SatMod, percent_value(value.val))
          }
          a::$choice_ty::Luminance(value) => {
            valued_transform(ColorTransformationKind::Lum, percent_value(value.val))
          }
          a::$choice_ty::LuminanceOffset(value) => {
            valued_transform(ColorTransformationKind::LumOff, percent_value(value.val))
          }
          a::$choice_ty::LuminanceModulation(value) => {
            valued_transform(ColorTransformationKind::LumMod, percent_value(value.val))
          }
          a::$choice_ty::Red(value) => {
            valued_transform(ColorTransformationKind::Red, percent_value(value.val))
          }
          a::$choice_ty::RedOffset(value) => {
            valued_transform(ColorTransformationKind::RedOff, percent_value(value.val))
          }
          a::$choice_ty::RedModulation(value) => {
            valued_transform(ColorTransformationKind::RedMod, percent_value(value.val))
          }
          a::$choice_ty::Green(value) => {
            valued_transform(ColorTransformationKind::Green, percent_value(value.val))
          }
          a::$choice_ty::GreenOffset(value) => {
            valued_transform(ColorTransformationKind::GreenOff, percent_value(value.val))
          }
          a::$choice_ty::GreenModulation(value) => {
            valued_transform(ColorTransformationKind::GreenMod, percent_value(value.val))
          }
          a::$choice_ty::Blue(value) => {
            valued_transform(ColorTransformationKind::Blue, percent_value(value.val))
          }
          a::$choice_ty::BlueOffset(value) => {
            valued_transform(ColorTransformationKind::BlueOff, percent_value(value.val))
          }
          a::$choice_ty::BlueModulation(value) => {
            valued_transform(ColorTransformationKind::BlueMod, percent_value(value.val))
          }
          a::$choice_ty::Gamma => empty_transform(ColorTransformationKind::Gamma),
          a::$choice_ty::InverseGamma => empty_transform(ColorTransformationKind::InvGamma),
        })
        .collect()
    }
  };
}

fn valued_transform(kind: ColorTransformationKind, value: i32) -> ColorTransformation {
  ColorTransformation {
    kind,
    value: Some(value),
  }
}

fn empty_transform(kind: ColorTransformationKind) -> ColorTransformation {
  ColorTransformation { kind, value: None }
}

color_transformations_from_choices!(
  transformations_from_rgb_color_model_hex_choices,
  RgbColorModelHexChoice
);
color_transformations_from_choices!(
  transformations_from_rgb_color_model_percentage_choices,
  RgbColorModelPercentageChoice
);
color_transformations_from_choices!(transformations_from_hsl_color_choices, HslColorChoice);
color_transformations_from_choices!(transformations_from_system_color_choices, SystemColorChoice);
color_transformations_from_choices!(transformations_from_scheme_color_choices, SchemeColorChoice);
color_transformations_from_choices!(transformations_from_preset_color_choices, PresetColorChoice);

fn preset_color_rgb(value: a::PresetColorValues) -> Option<ResolvedColor> {
  let hex = match value {
    a::PresetColorValues::AliceBlue => "F0F8FF",
    a::PresetColorValues::AntiqueWhite => "FAEBD7",
    a::PresetColorValues::Aqua => "00FFFF",
    a::PresetColorValues::Aquamarine => "7FFFD4",
    a::PresetColorValues::Azure => "F0FFFF",
    a::PresetColorValues::Beige => "F5F5DC",
    a::PresetColorValues::Bisque => "FFE4C4",
    a::PresetColorValues::Black => "000000",
    a::PresetColorValues::BlanchedAlmond => "FFEBCD",
    a::PresetColorValues::Blue => "0000FF",
    a::PresetColorValues::BlueViolet => "8A2BE2",
    a::PresetColorValues::Brown => "A52A2A",
    a::PresetColorValues::BurlyWood => "DEB887",
    a::PresetColorValues::CadetBlue => "5F9EA0",
    a::PresetColorValues::Chartreuse => "7FFF00",
    a::PresetColorValues::Chocolate => "D2691E",
    a::PresetColorValues::Coral => "FF7F50",
    a::PresetColorValues::CornflowerBlue => "6495ED",
    a::PresetColorValues::Cornsilk => "FFF8DC",
    a::PresetColorValues::Crimson => "DC143C",
    a::PresetColorValues::Cyan => "00FFFF",
    a::PresetColorValues::DarkBlue | a::PresetColorValues::DarkBlue2010 => "00008B",
    a::PresetColorValues::DarkCyan | a::PresetColorValues::DarkCyan2010 => "008B8B",
    a::PresetColorValues::DarkGoldenrod | a::PresetColorValues::DarkGoldenrod2010 => "B8860B",
    a::PresetColorValues::DarkGray
    | a::PresetColorValues::DarkGray2010
    | a::PresetColorValues::DarkGrey
    | a::PresetColorValues::DarkGrey2010 => "A9A9A9",
    a::PresetColorValues::DarkGreen | a::PresetColorValues::DarkGreen2010 => "006400",
    a::PresetColorValues::DarkKhaki | a::PresetColorValues::DarkKhaki2010 => "BDB76B",
    a::PresetColorValues::DarkMagenta | a::PresetColorValues::DarkMagenta2010 => "8B008B",
    a::PresetColorValues::DarkOliveGreen | a::PresetColorValues::DarkOliveGreen2010 => "556B2F",
    a::PresetColorValues::DarkOrange | a::PresetColorValues::DarkOrange2010 => "FF8C00",
    a::PresetColorValues::DarkOrchid | a::PresetColorValues::DarkOrchid2010 => "9932CC",
    a::PresetColorValues::DarkRed | a::PresetColorValues::DarkRed2010 => "8B0000",
    a::PresetColorValues::DarkSalmon | a::PresetColorValues::DarkSalmon2010 => "E9967A",
    a::PresetColorValues::DarkSeaGreen | a::PresetColorValues::DarkSeaGreen2010 => "8FBC8F",
    a::PresetColorValues::DarkSlateBlue | a::PresetColorValues::DarkSlateBlue2010 => "483D8B",
    a::PresetColorValues::DarkSlateGray
    | a::PresetColorValues::DarkSlateGray2010
    | a::PresetColorValues::DarkSlateGrey
    | a::PresetColorValues::DarkSlateGrey2010 => "2F4F4F",
    a::PresetColorValues::DarkTurquoise | a::PresetColorValues::DarkTurquoise2010 => "00CED1",
    a::PresetColorValues::DarkViolet | a::PresetColorValues::DarkViolet2010 => "9400D3",
    a::PresetColorValues::DeepPink => "FF1493",
    a::PresetColorValues::DeepSkyBlue => "00BFFF",
    a::PresetColorValues::DimGray | a::PresetColorValues::DimGrey => "696969",
    a::PresetColorValues::DodgerBlue => "1E90FF",
    a::PresetColorValues::Firebrick => "B22222",
    a::PresetColorValues::FloralWhite => "FFFAF0",
    a::PresetColorValues::ForestGreen => "228B22",
    a::PresetColorValues::Fuchsia => "FF00FF",
    a::PresetColorValues::Gainsboro => "DCDCDC",
    a::PresetColorValues::GhostWhite => "F8F8FF",
    a::PresetColorValues::Gold => "FFD700",
    a::PresetColorValues::Goldenrod => "DAA520",
    a::PresetColorValues::Gray | a::PresetColorValues::Grey => "808080",
    a::PresetColorValues::Green => "008000",
    a::PresetColorValues::GreenYellow => "ADFF2F",
    a::PresetColorValues::Honeydew => "F0FFF0",
    a::PresetColorValues::HotPink => "FF69B4",
    a::PresetColorValues::IndianRed => "CD5C5C",
    a::PresetColorValues::Indigo => "4B0082",
    a::PresetColorValues::Ivory => "FFFFF0",
    a::PresetColorValues::Khaki => "F0E68C",
    a::PresetColorValues::Lavender => "E6E6FA",
    a::PresetColorValues::LavenderBlush => "FFF0F5",
    a::PresetColorValues::LawnGreen => "7CFC00",
    a::PresetColorValues::LemonChiffon => "FFFACD",
    a::PresetColorValues::LightBlue | a::PresetColorValues::LightBlue2010 => "ADD8E6",
    a::PresetColorValues::LightCoral | a::PresetColorValues::LightCoral2010 => "F08080",
    a::PresetColorValues::LightCyan | a::PresetColorValues::LightCyan2010 => "E0FFFF",
    a::PresetColorValues::LightGoldenrodYellow | a::PresetColorValues::LightGoldenrodYellow2010 => {
      "FAFAD2"
    }
    a::PresetColorValues::LightGray
    | a::PresetColorValues::LightGray2010
    | a::PresetColorValues::LightGrey
    | a::PresetColorValues::LightGrey2010 => "D3D3D3",
    a::PresetColorValues::LightGreen | a::PresetColorValues::LightGreen2010 => "90EE90",
    a::PresetColorValues::LightPink | a::PresetColorValues::LightPink2010 => "FFB6C1",
    a::PresetColorValues::LightSalmon | a::PresetColorValues::LightSalmon2010 => "FFA07A",
    a::PresetColorValues::LightSeaGreen | a::PresetColorValues::LightSeaGreen2010 => "20B2AA",
    a::PresetColorValues::LightSkyBlue | a::PresetColorValues::LightSkyBlue2010 => "87CEFA",
    a::PresetColorValues::LightSlateGray
    | a::PresetColorValues::LightSlateGray2010
    | a::PresetColorValues::LightSlateGrey
    | a::PresetColorValues::LightSlateGrey2010 => "778899",
    a::PresetColorValues::LightSteelBlue | a::PresetColorValues::LightSteelBlue2010 => "B0C4DE",
    a::PresetColorValues::LightYellow | a::PresetColorValues::LightYellow2010 => "FFFFE0",
    a::PresetColorValues::Lime => "00FF00",
    a::PresetColorValues::LimeGreen => "32CD32",
    a::PresetColorValues::Linen => "FAF0E6",
    a::PresetColorValues::Magenta => "FF00FF",
    a::PresetColorValues::Maroon => "800000",
    a::PresetColorValues::MedAquamarine | a::PresetColorValues::MediumAquamarine2010 => "66CDAA",
    a::PresetColorValues::MediumBlue | a::PresetColorValues::MediumBlue2010 => "0000CD",
    a::PresetColorValues::MediumOrchid | a::PresetColorValues::MediumOrchid2010 => "BA55D3",
    a::PresetColorValues::MediumPurple | a::PresetColorValues::MediumPurple2010 => "9370DB",
    a::PresetColorValues::MediumSeaGreen | a::PresetColorValues::MediumSeaGreen2010 => "3CB371",
    a::PresetColorValues::MediumSlateBlue | a::PresetColorValues::MediumSlateBlue2010 => "7B68EE",
    a::PresetColorValues::MediumSpringGreen | a::PresetColorValues::MediumSpringGreen2010 => {
      "00FA9A"
    }
    a::PresetColorValues::MediumTurquoise | a::PresetColorValues::MediumTurquoise2010 => "48D1CC",
    a::PresetColorValues::MediumVioletRed | a::PresetColorValues::MediumVioletRed2010 => "C71585",
    a::PresetColorValues::MidnightBlue => "191970",
    a::PresetColorValues::MintCream => "F5FFFA",
    a::PresetColorValues::MistyRose => "FFE4E1",
    a::PresetColorValues::Moccasin => "FFE4B5",
    a::PresetColorValues::NavajoWhite => "FFDEAD",
    a::PresetColorValues::Navy => "000080",
    a::PresetColorValues::OldLace => "FDF5E6",
    a::PresetColorValues::Olive => "808000",
    a::PresetColorValues::OliveDrab => "6B8E23",
    a::PresetColorValues::Orange => "FFA500",
    a::PresetColorValues::OrangeRed => "FF4500",
    a::PresetColorValues::Orchid => "DA70D6",
    a::PresetColorValues::PaleGoldenrod => "EEE8AA",
    a::PresetColorValues::PaleGreen => "98FB98",
    a::PresetColorValues::PaleTurquoise => "AFEEEE",
    a::PresetColorValues::PaleVioletRed => "DB7093",
    a::PresetColorValues::PapayaWhip => "FFEFD5",
    a::PresetColorValues::PeachPuff => "FFDAB9",
    a::PresetColorValues::Peru => "CD853F",
    a::PresetColorValues::Pink => "FFC0CB",
    a::PresetColorValues::Plum => "DDA0DD",
    a::PresetColorValues::PowderBlue => "B0E0E6",
    a::PresetColorValues::Purple => "800080",
    a::PresetColorValues::Red => "FF0000",
    a::PresetColorValues::RosyBrown => "BC8F8F",
    a::PresetColorValues::RoyalBlue => "4169E1",
    a::PresetColorValues::SaddleBrown => "8B4513",
    a::PresetColorValues::Salmon => "FA8072",
    a::PresetColorValues::SandyBrown => "F4A460",
    a::PresetColorValues::SeaGreen => "2E8B57",
    a::PresetColorValues::SeaShell => "FFF5EE",
    a::PresetColorValues::Sienna => "A0522D",
    a::PresetColorValues::Silver => "C0C0C0",
    a::PresetColorValues::SkyBlue => "87CEEB",
    a::PresetColorValues::SlateBlue => "6A5ACD",
    a::PresetColorValues::SlateGray | a::PresetColorValues::SlateGrey => "708090",
    a::PresetColorValues::Snow => "FFFAFA",
    a::PresetColorValues::SpringGreen => "00FF7F",
    a::PresetColorValues::SteelBlue => "4682B4",
    a::PresetColorValues::Tan => "D2B48C",
    a::PresetColorValues::Teal => "008080",
    a::PresetColorValues::Thistle => "D8BFD8",
    a::PresetColorValues::Tomato => "FF6347",
    a::PresetColorValues::Turquoise => "40E0D0",
    a::PresetColorValues::Violet => "EE82EE",
    a::PresetColorValues::Wheat => "F5DEB3",
    a::PresetColorValues::White => "FFFFFF",
    a::PresetColorValues::WhiteSmoke => "F5F5F5",
    a::PresetColorValues::Yellow => "FFFF00",
    a::PresetColorValues::YellowGreen => "9ACD32",
  };
  ResolvedColor::from_hex(hex)
}

pub(crate) fn apply_transformations(
  color: &mut ResolvedColor,
  transformations: &[ColorTransformation],
) {
  for transformation in transformations {
    let value = transformation.value.unwrap_or(0);
    match transformation.kind {
      ColorTransformationKind::Red => color.r = crgb_percent_to_channel(value),
      ColorTransformationKind::RedMod => color.r = mod_crgb_channel(color.r, value),
      ColorTransformationKind::RedOff => color.r = off_crgb_channel(color.r, value),
      ColorTransformationKind::Green => color.g = crgb_percent_to_channel(value),
      ColorTransformationKind::GreenMod => color.g = mod_crgb_channel(color.g, value),
      ColorTransformationKind::GreenOff => color.g = off_crgb_channel(color.g, value),
      ColorTransformationKind::Blue => color.b = crgb_percent_to_channel(value),
      ColorTransformationKind::BlueMod => color.b = mod_crgb_channel(color.b, value),
      ColorTransformationKind::BlueOff => color.b = off_crgb_channel(color.b, value),
      ColorTransformationKind::Alpha => color.alpha = clamp_percent(value),
      ColorTransformationKind::AlphaMod => {
        color.alpha = mod_value(color.alpha, value, COLOR_PERCENT_MAX);
      }
      ColorTransformationKind::AlphaOff => {
        color.alpha = offset_value(color.alpha, value, COLOR_PERCENT_MAX)
      }
      ColorTransformationKind::Shade => apply_shade(color, value),
      ColorTransformationKind::Tint => apply_tint(color, value),
      ColorTransformationKind::Gray => apply_gray(color),
      ColorTransformationKind::Comp => {
        let (h, s, l) = drawingml_rgb_to_hsl(*color);
        set_rgb_preserve_alpha(color, drawingml_hsl_to_rgb(wrap_hue(h, 180 * 60_000), s, l));
      }
      ColorTransformationKind::Inv => {
        apply_inverse(color);
      }
      ColorTransformationKind::Gamma => apply_gamma(color, false),
      ColorTransformationKind::InvGamma => apply_gamma(color, true),
      ColorTransformationKind::Hue
      | ColorTransformationKind::HueMod
      | ColorTransformationKind::HueOff
      | ColorTransformationKind::Sat
      | ColorTransformationKind::SatMod
      | ColorTransformationKind::SatOff
      | ColorTransformationKind::Lum
      | ColorTransformationKind::LumMod
      | ColorTransformationKind::LumOff => apply_hsl_transform(color, transformation.kind, value),
    }
    color.alpha = clamp_percent(color.alpha);
  }
}

fn apply_hsl_transform(color: &mut ResolvedColor, kind: ColorTransformationKind, value: i32) {
  let (mut h, mut s, mut l) = drawingml_rgb_to_hsl(*color);
  match kind {
    ColorTransformationKind::Hue => h = value.rem_euclid(360 * 60_000),
    ColorTransformationKind::HueMod => h = mod_value(h, value, 360 * 60_000),
    ColorTransformationKind::HueOff => h = wrap_hue(h, value),
    ColorTransformationKind::Sat => s = clamp_percent(value),
    ColorTransformationKind::SatMod => s = mod_value(s, value, COLOR_PERCENT_MAX),
    ColorTransformationKind::SatOff => s = offset_value(s, value, COLOR_PERCENT_MAX),
    ColorTransformationKind::Lum => l = clamp_percent(value),
    ColorTransformationKind::LumMod => l = mod_value(l, value, COLOR_PERCENT_MAX),
    ColorTransformationKind::LumOff => l = offset_value(l, value, COLOR_PERCENT_MAX),
    _ => {}
  }
  if l == 0 || l == COLOR_PERCENT_MAX {
    s = 0;
  }
  set_rgb_preserve_alpha(color, drawingml_hsl_to_rgb(h, s, l));
}

fn apply_shade(color: &mut ResolvedColor, value: i32) {
  let [r, g, b] = color_math::drawingml_shade_srgb8([color.r, color.g, color.b], value);
  color.r = r;
  color.g = g;
  color.b = b;
}

fn apply_tint(color: &mut ResolvedColor, value: i32) {
  let [r, g, b] = color_math::drawingml_tint_srgb8([color.r, color.g, color.b], value);
  color.r = r;
  color.g = g;
  color.b = b;
}

fn apply_gray(color: &mut ResolvedColor) {
  let gray = (u32::from(color.r) * 22 + u32::from(color.g) * 72 + u32::from(color.b) * 6) / 100;
  color.r = gray as u8;
  color.g = gray as u8;
  color.b = gray as u8;
}

fn apply_gamma(color: &mut ResolvedColor, inverse: bool) {
  color.r = gamma_channel(color.r, inverse);
  color.g = gamma_channel(color.g, inverse);
  color.b = gamma_channel(color.b, inverse);
}

fn apply_inverse(color: &mut ResolvedColor) {
  color.r = crgb_percent_to_channel(COLOR_PERCENT_MAX - channel_to_crgb_percent(color.r));
  color.g = crgb_percent_to_channel(COLOR_PERCENT_MAX - channel_to_crgb_percent(color.g));
  color.b = crgb_percent_to_channel(COLOR_PERCENT_MAX - channel_to_crgb_percent(color.b));
}

fn set_rgb_preserve_alpha(color: &mut ResolvedColor, rgb: ResolvedColor) {
  color.r = rgb.r;
  color.g = rgb.g;
  color.b = rgb.b;
}

fn gamma_channel(value: u8, inverse: bool) -> u8 {
  let linear = channel_to_crgb_percent(value);
  let transformed = if inverse {
    srgb_to_linear_percent(linear)
  } else {
    linear_to_srgb_percent(linear)
  };
  crgb_percent_to_channel(transformed)
}

fn crgb_percent_to_channel(value: i32) -> u8 {
  // ECMA-376 Part 1, 20.1.2.3.30 and 20.1.2.3.32 distinguish linear
  // scRGB from sRGB. `color` owns the IEC 61966-2-1 transfer function; this
  // adapter retains DrawingML's integer fixed-point boundary and rounding.
  color_math::drawingml_scrgb_to_srgb8(value)
}

fn channel_to_crgb_percent(value: u8) -> i32 {
  color_math::drawingml_srgb8_to_scrgb(value)
}

fn linear_to_srgb_percent(value: i32) -> i32 {
  color_math::drawingml_linear_to_srgb_percent(value)
}

fn srgb_to_linear_percent(value: i32) -> i32 {
  color_math::drawingml_srgb_to_linear_percent(value)
}

fn mod_crgb_channel(channel: u8, value: i32) -> u8 {
  crgb_percent_to_channel(mod_value(
    channel_to_crgb_percent(channel),
    value,
    COLOR_PERCENT_MAX,
  ))
}

fn off_crgb_channel(channel: u8, value: i32) -> u8 {
  crgb_percent_to_channel(offset_value(
    channel_to_crgb_percent(channel),
    value,
    COLOR_PERCENT_MAX,
  ))
}

fn mod_value(value: i32, modifier: i32, max: i32) -> i32 {
  (i64::from(value) * i64::from(modifier) / i64::from(COLOR_PERCENT_MAX)).clamp(0, i64::from(max))
    as i32
}

fn offset_value(value: i32, offset: i32, max: i32) -> i32 {
  (i64::from(value) + i64::from(offset)).clamp(0, i64::from(max)) as i32
}

fn wrap_hue(value: i32, offset: i32) -> i32 {
  (i64::from(value) + i64::from(offset)).rem_euclid(i64::from(360 * 60_000)) as i32
}

fn clamp_percent(value: i32) -> i32 {
  value.clamp(0, COLOR_PERCENT_MAX)
}

fn drawingml_rgb_to_hsl(color: ResolvedColor) -> (i32, i32, i32) {
  let hsl = color_math::HslColor::from_srgb8([color.r, color.g, color.b]);
  (
    (hsl.hue_degrees * 60_000.0).round() as i32,
    (hsl.saturation * COLOR_PERCENT_MAX as f32).round() as i32,
    (hsl.lightness * COLOR_PERCENT_MAX as f32).round() as i32,
  )
}

fn drawingml_hsl_to_rgb(hue: i32, saturation: i32, luminance: i32) -> ResolvedColor {
  let [r, g, b] = color_math::HslColor {
    hue_degrees: hue.rem_euclid(360 * 60_000) as f32 / 60_000.0,
    saturation: clamp_percent(saturation) as f32 / COLOR_PERCENT_MAX as f32,
    lightness: clamp_percent(luminance) as f32 / COLOR_PERCENT_MAX as f32,
  }
  .to_srgb8();
  ResolvedColor::new(r, g, b)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn solid_text_luminance_uses_scrgb_percentage_boundaries() {
    for (base, factor, expected) in [
      ("EA157A", 75_000, [176, 16, 92]),
      ("738AC8", 75_000, [67, 95, 170]),
      ("DE215A", 75_000, [167, 25, 67]),
      ("FF0000", 50_000, [127, 0, 0]),
    ] {
      let color = Color::RgbHex(RgbHexColor {
        value: base.into(),
        transformations: vec![ColorTransformation {
          kind: ColorTransformationKind::LumMod,
          value: Some(factor),
        }],
      });
      let resolved = color.resolve_text_rgb(&mut |_| None).unwrap();
      assert_eq!([resolved.r, resolved.g, resolved.b], expected);
    }
  }

  #[test]
  fn scrgb_conversion_matches_ecma_examples() {
    assert_eq!(crgb_percent_to_channel(50_000), 0xbc);

    let mut tint = ResolvedColor::new(0, 255, 0);
    apply_tint(&mut tint, 50_000);
    assert_eq!(tint, ResolvedColor::new(0xbc, 255, 0xbc));

    let mut shade = ResolvedColor::new(0, 255, 0);
    apply_shade(&mut shade, 50_000);
    assert_eq!(shade, ResolvedColor::new(0, 0xbc, 0));
  }

  #[test]
  fn srgb_linear_conversion_round_trips_every_channel() {
    for channel in 0..=u8::MAX {
      assert_eq!(
        crgb_percent_to_channel(channel_to_crgb_percent(channel)),
        channel
      );
    }
  }

  #[test]
  fn tint_uses_linear_srgb_components() {
    let mut color = ResolvedColor::new(0, 0, 0);
    apply_tint(&mut color, 75_000);
    assert_eq!(color, ResolvedColor::new(0x89, 0x89, 0x89));
  }

  #[test]
  fn ordered_transforms_keep_precision_between_scrgb_shade_and_hsl_saturation() {
    let themed = Color::Scheme(SchemeColor {
      value: a::SchemeColorValues::PhColor,
      transformations: vec![
        ColorTransformation {
          kind: ColorTransformationKind::Shade,
          value: Some(51_000),
        },
        ColorTransformation {
          kind: ColorTransformationKind::SatMod,
          value: Some(130_000),
        },
      ],
    });
    let placeholder = Color::RgbHex(RgbHexColor {
      value: "4F81BD".to_string(),
      transformations: Vec::new(),
    });
    let resolved = themed
      .resolve_rgb_preserving_transform_precision(&mut |_| None, Some(&placeholder))
      .expect("resolved phClr theme style");

    // Office applies the shade in linear scRGB and does not quantize to u8
    // before converting the retained value to HSL for satMod.
    assert_eq!(resolved, ResolvedColor::new(0x2C, 0x5D, 0x98));
  }

  #[test]
  fn powerpoint_gradient_tint_retains_saturation_overflow_until_rgb() {
    let transformations = vec![
      valued_transform(ColorTransformationKind::HueOff, 0),
      valued_transform(ColorTransformationKind::SatOff, 0),
      valued_transform(ColorTransformationKind::LumOff, 0),
      valued_transform(ColorTransformationKind::AlphaOff, 0),
      valued_transform(ColorTransformationKind::Tint, 50_000),
      valued_transform(ColorTransformationKind::Shade, 100_000),
      valued_transform(ColorTransformationKind::SatMod, 350_000),
    ];
    let transformed = Color::RgbHex(RgbHexColor {
      value: "4F81BD".to_string(),
      transformations: transformations.clone(),
    });
    // tdf125551's native Office sampled gradient starts/ends at these bytes.
    // Clipping HSL saturation instead yields [164, 196, 255]. The source
    // theme indirection must not introduce an intermediate RGB quantization.
    let expected = ResolvedColor::new(155, 193, 255);
    assert_eq!(
      transformed.resolve_rgb_preserving_transform_precision(&mut |_| None, None),
      Some(expected)
    );
    let themed = Color::Scheme(SchemeColor {
      value: a::SchemeColorValues::Accent1,
      transformations,
    });
    assert_eq!(
      themed.resolve_rgb_preserving_transform_precision(
        &mut |_| Some(Color::RgbHex(RgbHexColor {
          value: "4F81BD".to_string(),
          transformations: Vec::new(),
        })),
        None,
      ),
      Some(expected)
    );
  }

  #[test]
  fn word_fixed_output_effect_truncates_only_the_final_fractional_srgb_channel() {
    let transformed = Color::RgbHex(RgbHexColor {
      value: "FFFFFF".to_string(),
      transformations: vec![ColorTransformation {
        kind: ColorTransformationKind::LumMod,
        value: Some(50_000),
      }],
    })
    .resolve_rgb_for_word_fixed_output_effect(&mut |_| None, None)
    .expect("resolved luminance modulation");
    let authored = Color::RgbHex(RgbHexColor {
      value: "808080".to_string(),
      transformations: Vec::new(),
    })
    .resolve_rgb_for_word_fixed_output_effect(&mut |_| None, None)
    .expect("resolved explicit sRGB bytes");

    assert_eq!(transformed, ResolvedColor::new(0x7f, 0x7f, 0x7f));
    assert_eq!(authored, ResolvedColor::new(0x80, 0x80, 0x80));
  }

  #[test]
  fn saturation_modulation_clips_after_the_transformed_rgb_is_resolved() {
    let effect_color = Color::Scheme(SchemeColor {
      value: a::SchemeColorValues::Accent4,
      transformations: vec![
        ColorTransformation {
          kind: ColorTransformationKind::SatMod,
          value: Some(175_000),
        },
        ColorTransformation {
          kind: ColorTransformationKind::Alpha,
          value: Some(40_000),
        },
      ],
    });
    let resolved = effect_color
      .resolve_rgb_preserving_transform_precision(
        &mut |token| {
          (token == a::SchemeColorValues::Accent4).then(|| {
            Color::RgbHex(RgbHexColor {
              value: "FFC000".to_string(),
              transformations: Vec::new(),
            })
          })
        },
        None,
      )
      .expect("resolved effect color");

    // Office stores this exact shape-glow color as black-matte RGB
    // [102, 96, 0] with alpha 102, which unpremultiplies to [255, 240, 0].
    assert_eq!(
      resolved,
      ResolvedColor {
        r: 255,
        g: 240,
        b: 0,
        alpha: 40_000,
      }
    );
  }

  #[test]
  fn excel_tint_keeps_luminance_transformations_in_hsl_space() {
    let color = ResolvedColor::from_hex("1CC5D5").expect("valid theme color");
    assert_eq!(
      apply_excel_tint(color, -0.499984740745262),
      ResolvedColor::from_hex("0E6369").expect("valid Office result")
    );
    assert_eq!(
      apply_excel_tint(color, -0.249_946_592_608_417),
      ResolvedColor::from_hex("15939D").expect("valid Office result")
    );
    let accent = ResolvedColor::from_hex("9BBB59").unwrap();
    assert_eq!(
      apply_excel_tint(accent, 0.799_981_688_894_314_4),
      ResolvedColor::from_hex("EBF1DE").unwrap()
    );
    let gray = ResolvedColor::from_hex("404040").unwrap();
    assert_eq!(
      apply_excel_tint(gray, -0.499_984_740_745_262),
      ResolvedColor::from_hex("202020").unwrap()
    );
  }
}
