use super::{
  LO_SUBSCRIPT_BASELINE_SHIFT_SCALE, LO_SUPERSCRIPT_BASELINE_SHIFT_SCALE, LegacyTextRelief,
  MIN_ESCAPEMENT_FONT_SIZE_PT, MIN_WORD_FONT_SIZE_PT, ParagraphFormat, ParagraphProps, RunProps,
  RunStyleOverrides, StylesCatalog, TextStyle, ThemeColors, ThemeFonts,
  WORD_DEFAULT_ESCAPEMENT_HEIGHT_PERCENT, apply_w14_rgb_effect_transforms,
  apply_w14_scheme_effect_transforms, automatic_run_color, drawingml_text_effect_common_fill,
  drawingml_text_outline_effect_common_fill, merge_paragraph_format_with_theme,
  opacity_from_w14_rgb_transforms, opacity_from_w14_scheme_transforms, parse_hex_color,
  resolve_run_color, resolve_text_fill, resolve_text_outline, text_background_shading_fill,
  wordprocessing_text_outline_common_stroke,
};
use crate::common;
use crate::units;
use ooxmlsdk::schemas::schemas_microsoft_com_office_word_2010_wordml as w14;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main as w;
use ooxmlsdk::sdk::SdkEnum;
use ooxmlsdk::units::CoordinateValue;
use std::sync::Arc;

pub(super) fn set_symbol_character_font(
  style: &mut TextStyle,
  family: Arc<str>,
  alternate: Option<Arc<str>>,
) {
  style.font_family = Some(family.clone());
  style.high_ansi_font_family = Some(family.clone());
  style.east_asia_font_family = Some(family.clone());
  style.complex_font_family = Some(family.clone());
  style.symbol_font_family = Some(family);
  style.explicit_symbol_character = true;
  style.fallback_font_family = alternate.clone();
  style.high_ansi_fallback_font_family = alternate.clone();
  style.east_asia_fallback_font_family = alternate.clone();
  style.complex_fallback_font_family = alternate;
  style.font_family_class = None;
  style.high_ansi_font_family_class = None;
  style.east_asia_font_family_class = None;
  style.complex_font_family_class = None;
  style.font_charset = None;
  style.high_ansi_font_charset = None;
  style.east_asia_font_charset = None;
  style.complex_font_charset = None;
  style.font_pitch = None;
  style.high_ansi_font_pitch = None;
  style.east_asia_font_pitch = None;
  style.complex_font_pitch = None;
  style.wordprocessingml_font_slots = false;
}

fn ordinary_run_color_identity(
  color: &w::Color,
  theme_colors: &ThemeColors,
) -> Option<crate::model::WordprocessingRunColor> {
  use crate::model::WordprocessingRunColor;
  if let Some(slot) = color.theme_color
    && theme_colors.resolve_wordprocessing(slot).is_some()
  {
    let tint = color
      .theme_tint
      .as_deref()
      .and_then(|v| u8::from_str_radix(v, 16).ok());
    let shade = color
      .theme_tint
      .is_none()
      .then(|| {
        color
          .theme_shade
          .as_deref()
          .and_then(|v| u8::from_str_radix(v, 16).ok())
      })
      .flatten();
    return Some(WordprocessingRunColor::Theme { slot, tint, shade });
  }
  let value = color.val.as_deref()?;
  if value.eq_ignore_ascii_case("auto") {
    Some(WordprocessingRunColor::Automatic)
  } else {
    parse_hex_color(value).map(WordprocessingRunColor::Rgb)
  }
}

pub(super) fn header_layout(
  format: &ParagraphFormat,
  recovered_defaults: bool,
) -> impl PartialEq + use<> {
  let mut justification = format.justification;
  justification.adjust = match justification.adjust {
    super::ParagraphAdjust::Start => super::ParagraphAdjust::Left,
    super::ParagraphAdjust::End => super::ParagraphAdjust::Right,
    value => value,
  };
  justification.logical_start = false;
  justification.physical_left = false;
  (
    (
      format.bidi,
      format.alignment,
      justification,
      format.keep_with_next,
      format.keep_lines,
      format.widow_control.unwrap_or(true),
      format.contextual_spacing,
    ),
    (
      format.spacing_before_pt,
      format.spacing_before_lines.unwrap_or(0.0),
      format.spacing_before_auto.unwrap_or(false),
      format.spacing_before_auto_pt.unwrap_or(0.0),
      if recovered_defaults && !format.spacing_after_set {
        super::OFFICE_RECOVERED_PARAGRAPH_AFTER_PT
      } else {
        format.spacing_after_pt
      },
      format.spacing_after_lines.unwrap_or(0.0),
      format.spacing_after_auto.unwrap_or(false),
      format.spacing_after_auto_pt.unwrap_or(0.0),
    ),
    (
      format.line_height_rule,
      format.line_height_pt.unwrap_or(if recovered_defaults {
        super::OFFICE_RECOVERED_LINE_HEIGHT_MULTIPLE
      } else {
        1.0
      }),
    ),
    (
      format.indent_left_pt,
      format.indent_right_pt,
      format.first_line_indent_pt,
      format.indent_left_character_units,
      format.indent_right_character_units,
      format.first_line_indent_character_units,
    ),
    (
      format.tab_stops.clone(),
      format.tab_stop_clear_positions_pt.clone(),
    ),
    format.borders,
  )
}

pub(super) fn apply_direct_paragraph_format(
  styles: &StylesCatalog,
  mut format: ParagraphFormat,
  direct_properties: Option<ParagraphProps<'_>>,
) -> ParagraphFormat {
  // In later sections a layout change can activate a style-owned empty
  // line. Import handles the separate reservation of first-section stories.
  // Compare resolved values before source-presence flags obscure inheritance.
  let recovered_defaults = styles.uses_office_recovered_paragraph_defaults();
  let inherited_header_layout = header_layout(&format, recovered_defaults);
  if direct_properties
    .and_then(|properties| properties.numbering_properties())
    .and_then(|properties| properties.numbering_id.as_ref())
    .is_some_and(|id| id.val == 0)
  {
    super::reset_numbering_indents(&mut format);
  }
  merge_paragraph_format_with_theme(
    &mut format,
    direct_properties,
    styles.import_settings,
    &styles.theme_colors,
  );
  format.reserves_empty_story_line =
    header_layout(&format, recovered_defaults) != inherited_header_layout;
  format
}

pub(super) fn paragraph_run_style(
  styles: &StylesCatalog,
  style_id: Option<&str>,
  base_style: TextStyle,
  base_overrides: RunStyleOverrides,
) -> TextStyle {
  let mut style = styles.run_style_with_base(style_id, base_style, base_overrides);
  styles.automatic_escapement_fonts.resolve(&mut style);
  style
}

pub(super) fn run_style(
  properties: Option<&w::RunProperties>,
  base_style: TextStyle,
  styles: &StylesCatalog,
) -> TextStyle {
  run_style_with_character_style_policy(properties, base_style, styles, true)
}

pub(super) fn cached_toc_run_style(
  properties: Option<&w::RunProperties>,
  base_style: TextStyle,
  styles: &StylesCatalog,
) -> TextStyle {
  run_style_with_character_style_policy(properties, base_style, styles, false)
}

fn run_style_with_character_style_policy(
  properties: Option<&w::RunProperties>,
  base_style: TextStyle,
  styles: &StylesCatalog,
  apply_hyperlink_character_style: bool,
) -> TextStyle {
  let mut style = base_style;
  if let Some(properties) = properties {
    let character_style_id =
      super::run_properties_run_style(properties).map(|run_style| run_style.val.as_str());
    if !apply_hyperlink_character_style
      && let Some(id) = character_style_id.filter(|id| styles.is_hyperlink_character_style(id))
    {
      // Word prints cached TOC link text with the character style's rFonts.
      // The TOC paragraph supplies size, emphasis and decoration. Direct run
      // properties still take precedence, including an explicit font override.
      for entry in styles.style_chain(Some(id)) {
        if matches!(entry.style_type, Some(w::StyleValues::Character)) {
          super::merge_style_font_faces(&mut style, &entry.run_style);
        }
      }
      styles.apply_font_substitution(&mut style);
    } else {
      style = styles.character_run_style(character_style_id, style);
    }
    merge_run_style(
      &mut style,
      Some(RunProps::Direct(properties)),
      &styles.theme_fonts,
      &styles.theme_colors,
      styles.import_settings.compatibility_mode,
    );
    styles.apply_word_font_table_mappings(&mut style, RunProps::Direct(properties).run_fonts());
  }
  style.hidden &= !styles.import_settings.print_hidden_text;
  styles.automatic_escapement_fonts.resolve(&mut style);
  style
}

pub(super) fn paragraph_mark_run_style(
  properties: Option<&w::ParagraphMarkRunProperties>,
  base_style: TextStyle,
  styles: &StylesCatalog,
) -> TextStyle {
  let mut style = base_style;
  let Some(properties) = properties else {
    styles.automatic_escapement_fonts.resolve(&mut style);
    return style;
  };

  style = styles.character_run_style(
    super::paragraph_mark_run_properties_run_style(properties)
      .map(|run_style| run_style.val.as_str()),
    style,
  );
  merge_run_style(
    &mut style,
    Some(RunProps::ParagraphMark(properties)),
    &styles.theme_fonts,
    &styles.theme_colors,
    styles.import_settings.compatibility_mode,
  );
  styles
    .apply_word_font_table_mappings(&mut style, RunProps::ParagraphMark(properties).run_fonts());
  styles.automatic_escapement_fonts.resolve(&mut style);
  style
}

pub(super) fn paragraph_mark_run_style_for_numbering(
  properties: Option<&w::ParagraphMarkRunProperties>,
  base_style: TextStyle,
  styles: &StylesCatalog,
) -> TextStyle {
  let mut style = base_style;
  let Some(properties) = properties else {
    return style;
  };

  // ECMA-376 Part 1 §17.3.1.29 describes these properties as formatting
  // for the paragraph-mark glyph. Word additionally applies a filtered
  // subset to its synthesized numbering portion. LibreOffice mirrors that
  // compatibility rule in checkApplyParagraphMarkFormatToNumbering(): run
  // shading, underline, and escapement are excluded, while highlight and
  // the remaining character properties are retained. A referenced character
  // style is subject to the same exclusions.
  style = styles.character_run_style_for_numbering(
    super::paragraph_mark_run_properties_run_style(properties)
      .map(|run_style| run_style.val.as_str()),
    style,
  );
  merge_run_style_with_policy(
    &mut style,
    Some(RunProps::ParagraphMark(properties)),
    &styles.theme_fonts,
    &styles.theme_colors,
    RunStyleMergePolicy::NUMBERING_PARAGRAPH_MARK,
    styles.import_settings.compatibility_mode,
  );
  styles
    .apply_word_font_table_mappings(&mut style, RunProps::ParagraphMark(properties).run_fonts());
  styles.automatic_escapement_fonts.resolve(&mut style);
  style
}

#[derive(Clone, Copy)]
struct RunStyleMergePolicy {
  shading: bool,
  underline: bool,
  escapement: bool,
}

impl RunStyleMergePolicy {
  const ALL: Self = Self {
    shading: true,
    underline: true,
    escapement: true,
  };

  const NUMBERING_PARAGRAPH_MARK: Self = Self {
    shading: false,
    underline: false,
    escapement: false,
  };
}

pub(super) fn merge_run_style(
  style: &mut TextStyle,
  properties: Option<RunProps<'_>>,
  theme_fonts: &ThemeFonts,
  theme_colors: &ThemeColors,
  compatibility_mode: u16,
) {
  merge_run_style_with_policy(
    style,
    properties,
    theme_fonts,
    theme_colors,
    RunStyleMergePolicy::ALL,
    compatibility_mode,
  );
}

pub(super) fn toc_numbering_run_style(
  base: &TextStyle,
  properties: &w::NumberingSymbolRunProperties,
  styles: &StylesCatalog,
) -> TextStyle {
  // ECMA-376 §17.9.24 gives numbering its own direct run properties. Word's
  // TOC reconstruction copies active direct font/character effects onto the
  // number only; its size, color and underline still belong to the TOC style.
  // Native Word XML controls distinguish positive toggles from explicit false
  // resets, inherited heading effects, neutral W14 defaults, and follow tabs.
  let enabled =
    |value: Option<ooxmlsdk::simple_type::OnOffValue>| value.is_none_or(|value| value.as_bool());
  let selected = w::NumberingSymbolRunProperties {
    run_fonts: properties.run_fonts.clone(),
    bold: properties.bold.as_ref().filter(|p| enabled(p.val)).cloned(),
    bold_complex_script: properties
      .bold_complex_script
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    italic: properties
      .italic
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    italic_complex_script: properties
      .italic_complex_script
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    caps: properties.caps.as_ref().filter(|p| enabled(p.val)).cloned(),
    small_caps: properties
      .small_caps
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    strike: properties
      .strike
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    double_strike: properties
      .double_strike
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    outline: properties
      .outline
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    shadow: properties
      .shadow
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    emboss: properties
      .emboss
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    imprint: properties
      .imprint
      .as_ref()
      .filter(|p| enabled(p.val))
      .cloned(),
    spacing: properties.spacing.as_ref().filter(|p| p.val != 0).cloned(),
    character_scale: properties
      .character_scale
      .as_ref()
      .filter(|p| p.val.is_some_and(|v| v != 100))
      .cloned(),
    kern: properties.kern.as_ref().filter(|p| p.val != 0).cloned(),
    position: properties
      .position
      .as_ref()
      .filter(|p| p.val.to_points() != 0.0)
      .cloned(),
    vertical_text_alignment: properties
      .vertical_text_alignment
      .as_ref()
      .filter(|p| p.val != w::VerticalPositionValues::Baseline)
      .cloned(),
    glow: properties
      .glow
      .as_ref()
      .filter(|p| p.glow_radius.unwrap_or_default() > 0)
      .cloned(),
    shadow14: properties
      .shadow14
      .as_ref()
      .filter(|p| {
        p.blur_radius.unwrap_or_default() != 0
          || p.distance_from_text.unwrap_or_default() != 0
          || p.horizontal_scaling_factor.unwrap_or(100_000) != 0
          || p.vertical_scaling_factor.unwrap_or(100_000) != 0
      })
      .cloned(),
    reflection: properties
      .reflection
      .as_ref()
      .filter(|p| {
        p.starting_opacity.unwrap_or(100_000) != 0 || p.ending_opacity.unwrap_or_default() != 0
      })
      .cloned(),
    text_outline_effect: properties
      .text_outline_effect
      .as_ref()
      .filter(|p| p.line_width.unwrap_or_default() > 0)
      .cloned(),
    scene3_d: properties.scene3_d.clone(),
    properties3_d: properties
      .properties3_d
      .as_ref()
      .filter(|p| {
        let (shape, _, _) = wordprocessing_text_shape_3d(p, &styles.theme_colors);
        common::drawingml_3d::wordprocessing_text_shape_has_effective_3d_geometry(&shape)
          || shape.preset_material.is_some()
      })
      .cloned(),
    ..w::NumberingSymbolRunProperties::default()
  };
  let mut style = base.clone();
  merge_run_style(
    &mut style,
    Some(RunProps::Numbering(&selected)),
    &styles.theme_fonts,
    &styles.theme_colors,
    styles.import_settings.compatibility_mode,
  );
  styles.apply_word_font_table_mappings(&mut style, selected.run_fonts.first());
  styles.automatic_escapement_fonts.resolve(&mut style);
  style
}

fn merge_run_style_with_policy(
  style: &mut TextStyle,
  properties: Option<RunProps<'_>>,
  theme_fonts: &ThemeFonts,
  theme_colors: &ThemeColors,
  policy: RunStyleMergePolicy,
  compatibility_mode: u16,
) {
  // This merger is WordprocessingML-specific. Preserve the rFonts slot
  // classifier even for styles constructed outside the document-default
  // style chain (for example cached field-result runs).
  style.wordprocessingml_font_slots = true;
  style.wordprocessingml_han_fallback = true;
  style.wordprocessingml_symbol_fallback = true;
  let Some(properties) = properties else {
    return;
  };
  let records_field_formatting = matches!(
    &properties,
    RunProps::Direct(_) | RunProps::ParagraphMark(_)
  );

  if let Some(fonts) = properties.run_fonts() {
    // [MS-OI29500] section 2.1.88 preserves four independent effective font
    // slots. A theme attribute overrides its direct counterpart only within
    // this rFonts element; inheritance has already supplied earlier values.
    if let Some(font_family) =
      resolve_word_run_font(fonts.ascii.as_deref(), fonts.ascii_theme, theme_fonts)
    {
      style.font_family = Some(font_family);
      style.fallback_font_family = None;
      style.font_family_class = None;
      style.font_charset = None;
      style.font_pitch = None;
    }
    if let Some(font_family) = resolve_word_run_font(
      fonts.high_ansi.as_deref(),
      fonts.high_ansi_theme,
      theme_fonts,
    ) {
      style.high_ansi_font_family = Some(font_family);
      style.high_ansi_fallback_font_family = None;
      style.high_ansi_font_family_class = None;
      style.high_ansi_font_charset = None;
      style.high_ansi_font_pitch = None;
    }
    // Keep source identity independent of the ordinary paint-font resolver.
    // An authored theme can use the configured document language later even
    // when the paint resolver recovers a fallback at this import stage.
    if fonts.east_asia_theme.is_some()
      || fonts
        .east_asia
        .as_deref()
        .is_some_and(|family| !family.trim().is_empty())
    {
      style.wordprocessingml_balance_reference_theme = fonts.east_asia_theme;
      style.wordprocessingml_balance_reference_font_family = if fonts.east_asia_theme.is_some() {
        None
      } else {
        fonts
          .east_asia
          .as_deref()
          .map(word_run_face_name)
          .map(Arc::from)
      };
    }
    if let Some(font_family) = resolve_word_run_font(
      fonts.east_asia.as_deref(),
      fonts.east_asia_theme,
      theme_fonts,
    ) {
      style.east_asia_font_family = Some(font_family);
      style.east_asia_fallback_font_family = None;
      style.east_asia_font_family_class = None;
      style.east_asia_font_charset = None;
      style.east_asia_font_pitch = None;
    }
    if let Some(font_family) = resolve_word_run_font(
      fonts.complex_script.as_deref(),
      fonts.complex_script_theme,
      theme_fonts,
    ) {
      style.complex_font_family = Some(font_family);
      style.complex_fallback_font_family = None;
      style.complex_font_family_class = None;
      style.complex_font_charset = None;
      style.complex_font_pitch = None;
    }
    if let Some(hint) = fonts.hint {
      style.wordprocessingml_font_hint = Some(match hint {
        w::FontTypeHintValues::Default => ooxmlsdk_fonts::WordprocessingFontTypeHint::Default,
        w::FontTypeHintValues::Ascii => ooxmlsdk_fonts::WordprocessingFontTypeHint::Ascii,
        w::FontTypeHintValues::EastAsia => ooxmlsdk_fonts::WordprocessingFontTypeHint::EastAsia,
        w::FontTypeHintValues::ComplexScript => {
          ooxmlsdk_fonts::WordprocessingFontTypeHint::ComplexScript
        }
      });
    }
  }
  if let Some(languages) = properties.languages() {
    if let Some(language) = languages.val.as_deref() {
      style.language = Some(Arc::<str>::from(language));
    }
    if let Some(language) = languages.east_asia.as_deref() {
      style.east_asia_language = Some(Arc::<str>::from(language));
    }
    if let Some(language) = languages.bidi.as_deref() {
      style.bidi_language = Some(Arc::<str>::from(language));
    }
  }
  if let Some(layout) = properties.east_asian_layout()
    && !matches!(properties, RunProps::Numbering(_))
  {
    // An authored complex property replaces its inherited value. A vert-only
    // or id-only element does not retain the style's combine setting.
    style.wordprocessingml_two_lines =
      layout.combine.filter(|combine| combine.as_bool()).map(|_| {
        crate::model::WordprocessingTwoLines {
          id: layout.id,
          brackets: layout.combine_brackets.unwrap_or_default(),
        }
      });
  }
  if let Some(vertical) = properties
    .east_asian_layout()
    .and_then(|layout| layout.vertical)
  {
    // Word and Writer import this as GDI/CharRotation 900. Our page coordinates
    // point downward, so the same counterclockwise glyph matrix is -90 degrees.
    style.wordprocessingml_vertical_run = vertical.as_bool();
    style.rotation_deg = if vertical.as_bool() { -90.0 } else { 0.0 };
  }
  if style.wordprocessingml_two_lines.is_some() {
    // MS-OI29500 §2.1.75: combine takes precedence over vert. Numbering
    // definitions do not participate in these East Asian layout settings.
    style.wordprocessingml_vertical_run = false;
    style.rotation_deg = 0.0;
  }
  if let Some(bold) = properties.bold() {
    let bold = bold.val.is_none_or(|value| value.as_bool());
    style.bold = bold;
    if records_field_formatting {
      style.wordprocessingml_field_bold_override = Some(bold);
    }
  }
  if let Some(bold) = properties.bold_complex_script() {
    style.complex_bold = Some(bold.val.is_none_or(|value| value.as_bool()));
  }
  if let Some(italic) = properties.italic() {
    style.italic = italic.val.is_none_or(|value| value.as_bool());
  }
  if let Some(italic) = properties.italic_complex_script() {
    style.complex_italic = Some(italic.val.is_none_or(|value| value.as_bool()));
  }
  if let Some(outline) = properties.outline() {
    style.legacy_outline = outline.val.is_none_or(|value| value.as_bool());
  }
  if let Some(shadow) = properties.shadow() {
    style.legacy_shadow = shadow.val.is_none_or(|value| value.as_bool());
  }
  if let Some(emboss) = properties.emboss() {
    let enabled = emboss.val.is_none_or(|value| value.as_bool());
    style
      .legacy_relief
      .set_effect(LegacyTextRelief::Embossed, enabled);
  }
  if let Some(imprint) = properties.imprint() {
    let enabled = imprint.val.is_none_or(|value| value.as_bool());
    style
      .legacy_relief
      .set_effect(LegacyTextRelief::Engraved, enabled);
  }
  if let Some(complex_script) = properties.complex_script() {
    style.complex_script = Some(complex_script.val.is_none_or(|value| value.as_bool()));
  }
  if let Some(right_to_left) = properties.right_to_left_text() {
    style.right_to_left = Some(right_to_left.val.is_none_or(|value| value.as_bool()));
  }
  if let Some(font_size) = properties.font_size() {
    let size = font_size.val;
    set_font_size_preserving_automatic_escapement(
      style,
      (size.to_points() as f32).max(MIN_WORD_FONT_SIZE_PT),
    );
  }
  if let Some(font_size) = properties.complex_script_font_size() {
    let size = font_size.val;
    // imports w:szCs as CharHeightComplex. Keep it separate from Western
    // CharHeight so Latin shaping width remains source-backed, while layout
    // line height can still see the complex-script font height.
    set_complex_font_size_preserving_automatic_escapement(
      style,
      (size.to_points() as f32).max(MIN_WORD_FONT_SIZE_PT),
    );
  }
  if let Some(color) = properties.color() {
    if let Some(identity) = ordinary_run_color_identity(color, theme_colors) {
      style.wordprocessing_run_color = Some(identity);
    }
    if let Some(rgb) = resolve_run_color(color, theme_colors) {
      style.color = rgb;
      style.color_is_automatic = false;
    } else if color
      .val
      .as_deref()
      .is_some_and(|value| value.eq_ignore_ascii_case("auto"))
    {
      // ECMA-376 Part 1 §17.3.2.6 leaves `auto` for the consumer to
      // resolve. This is equally true for w:lvl/w:rPr: LibreOffice's
      // 0xffffffff layout-dump value is COL_AUTO, not an authored white.
      style.color_is_automatic = true;
    }
  }
  let shading = if policy.shading {
    properties
      .shading()
      .and_then(|shading| text_background_shading_fill(shading, theme_colors).solid_color())
  } else {
    None
  };
  let highlight = properties
    .highlight()
    .map(|value| highlight_color(value.val, compatibility_mode));
  merge_run_background(style, shading, highlight);
  if let Some(border) = properties.border() {
    style.word_run_border = Some(super::run_border_style(border, theme_colors));
  }
  let has_solid_text_fill = properties.text_fill().is_some_and(|fill_effect| {
    matches!(
      fill_effect.fill_text_effect_choice.as_ref(),
      Some(w14::FillTextEffectChoice::SolidColorFillProperties(_))
    )
  });
  if let Some(fill_effect) = properties.text_fill() {
    let fill_has_authored_transparency =
      super::wordprocessing_text_fill_has_authored_transparency(fill_effect);
    match drawingml_text_effect_common_fill(fill_effect, theme_colors) {
      Some(common::Fill::None) => {
        // w14:textFill supersedes w:color. Keep the run for layout and for an
        // independently authored outline, but do not paint its interior.
        style.opacity = 0.0;
        style.color_is_automatic = false;
        let mut options = style
          .pdf_glyph_outline_options
          .as_deref()
          .cloned()
          .unwrap_or_default();
        options.definition_width_basis = common::PdfGlyphDefinitionWidthBasis::TextAdvance;
        options.fill = Some(common::Fill::None);
        options.fill_has_authored_transparency = false;
        style.pdf_glyph_outline_options = Some(Arc::new(options));
      }
      Some(fill @ common::Fill::Gradient(_)) => {
        // Word's fixed-format writer clips the authored gradient to glyph
        // outlines and retains a separate searchable text layer.
        style.pdf_glyph_outlines = true;
        style.color_is_automatic = false;
        style.opacity = 1.0;
        let mut options = style
          .pdf_glyph_outline_options
          .as_deref()
          .cloned()
          .unwrap_or_default();
        options.semantic_text_overlay = true;
        // Word binds an unresolved w14 text-fill definition to the run's
        // shaped advance. The generic DrawingML one-em floor is not part of
        // this WordprocessingML coordinate space.
        options.definition_width_basis = common::PdfGlyphDefinitionWidthBasis::TextAdvance;
        options.fill = Some(fill);
        options.fill_has_authored_transparency = fill_has_authored_transparency;
        style.pdf_glyph_outline_options = Some(Arc::new(options));
      }
      Some(fill @ common::Fill::Solid(_)) => {
        if let Some(resolved) = resolve_text_fill(fill_effect, theme_colors) {
          style.color = resolved.color;
          style.color_is_automatic = false;
          style.opacity = resolved.opacity;
        }
        let mut options = style
          .pdf_glyph_outline_options
          .as_deref()
          .cloned()
          .unwrap_or_default();
        options.definition_width_basis = common::PdfGlyphDefinitionWidthBasis::TextAdvance;
        options.fill = Some(fill);
        options.fill_has_authored_transparency = fill_has_authored_transparency;
        style.pdf_glyph_outline_options = Some(Arc::new(options));
      }
      None => {}
      Some(common::Fill::Pattern(_))
      | Some(common::Fill::Theme(_))
      | Some(common::Fill::Image { .. })
      | Some(common::Fill::Texture(_)) => {
        // The Word 2010 text-effect schema cannot produce these variants.
      }
    }
  }
  if let Some(outline_effect) = properties.text_outline() {
    let outline_has_authored_transparency =
      super::wordprocessing_text_outline_has_authored_transparency(outline_effect);
    style.outline_width_pt = outline_effect
      .line_width
      .map(|width| units::emu_to_points(width as i64))
      .unwrap_or(style.outline_width_pt);
    match drawingml_text_outline_effect_common_fill(outline_effect, theme_colors) {
      Some(common::Fill::None) => {
        style.outline_color = None;
        style.outline_width_pt = 0.0;
        if let Some(options) = style.pdf_glyph_outline_options.as_deref() {
          let mut options = options.clone();
          options.outline_fill = None;
          options.outline_stroke = None;
          options.outline_has_authored_transparency = false;
          style.pdf_glyph_outline_options = Some(Arc::new(options));
        }
      }
      Some(fill @ common::Fill::Gradient(_)) => {
        style.pdf_glyph_outlines = true;
        let mut options = style
          .pdf_glyph_outline_options
          .as_deref()
          .cloned()
          .unwrap_or_default();
        // Word fixed output emits a painted w14:textOutline as glyph paths.
        // It keeps a separate semantic layer only when w14:textFill removes
        // the interior, as in fdo80897's outlined warped text.
        options.semantic_text_overlay = style.opacity <= f32::EPSILON;
        options.wordprocessing_outline = true;
        options.outline_fill = Some(fill);
        options.outline_stroke =
          wordprocessing_text_outline_common_stroke(outline_effect, theme_colors);
        options.outline_has_authored_transparency = outline_has_authored_transparency;
        style.pdf_glyph_outline_options = Some(Arc::new(options));
      }
      Some(fill @ common::Fill::Solid(_)) => {
        if let Some(resolved) = resolve_text_outline(outline_effect, theme_colors) {
          style.outline_color = Some(resolved.color);
          style.outline_opacity = resolved.opacity;
          style.pdf_glyph_outlines = true;
          let mut options = style
            .pdf_glyph_outline_options
            .as_deref()
            .cloned()
            .unwrap_or_default();
          // Word fixed output paints a solid text fill plus a solid outline
          // as glyph paths, then retains a clipped transparent text object for
          // search and extraction (tdf166325 and fdo79062). An implicit or
          // gradient fill does not get that object (TextEffects_TextOutline
          // and TextEffects_Groupshapes), while noFill still needs it for the
          // independently painted outline (fdo80897).
          options.semantic_text_overlay = has_solid_text_fill || style.opacity <= f32::EPSILON;
          options.wordprocessing_outline = true;
          options.outline_fill = Some(fill);
          options.outline_stroke =
            wordprocessing_text_outline_common_stroke(outline_effect, theme_colors);
          options.outline_has_authored_transparency = outline_has_authored_transparency;
          style.pdf_glyph_outline_options = Some(Arc::new(options));
        }
      }
      None => {}
      Some(common::Fill::Pattern(_))
      | Some(common::Fill::Theme(_))
      | Some(common::Fill::Image { .. })
      | Some(common::Fill::Texture(_)) => {}
    }
  }
  if let Some(glow) = properties.text_glow()
    && let Some(color) = glow
      .glow_choice
      .as_ref()
      .and_then(|choice| resolve_w14_glow_color(choice, theme_colors))
  {
    style.text_glow = Some(common::drawingml_image_effects::WordprocessingTextGlow {
      radius_px: glow.glow_radius.unwrap_or_default() as f32 / 9_525.0,
      raster_length_scale: 1.0,
      geometry_length_scale: 1.0,
      color,
    });
  }
  if let Some(shadow) = properties.text_shadow()
    && let Some(color) = shadow
      .shadow_choice
      .as_ref()
      .and_then(|choice| resolve_w14_shadow_color(choice, theme_colors))
  {
    style.text_shadow = Some(common::drawingml_image_effects::WordprocessingTextShadow {
      blur_radius_px: shadow.blur_radius.unwrap_or_default() as f32 / 9_525.0,
      distance_px: shadow.distance_from_text.unwrap_or_default() as f32 / 9_525.0,
      raster_length_scale: 1.0,
      geometry_length_scale: 1.0,
      direction_degrees: shadow.direction_angle.unwrap_or_default() as f32 / 60_000.0,
      scale_x: shadow.horizontal_scaling_factor.unwrap_or(100_000) as f32 / 100_000.0,
      scale_y: shadow.vertical_scaling_factor.unwrap_or(100_000) as f32 / 100_000.0,
      skew_x_degrees: shadow.horizontal_skew_angle.unwrap_or_default() as f32 / 60_000.0,
      skew_y_degrees: shadow.vertical_skew_angle.unwrap_or_default() as f32 / 60_000.0,
      alignment: w14_effect_alignment(shadow.alignment),
      color,
    });
  }
  if let Some(reflection) = properties.text_reflection() {
    style.text_reflection = Some(
      common::drawingml_image_effects::WordprocessingTextReflection {
        blur_radius_px: reflection.blur_radius.unwrap_or_default() as f32 / 9_525.0,
        raster_length_scale: 1.0,
        geometry_length_scale: 1.0,
        start_opacity: reflection.starting_opacity.unwrap_or(100_000) as f32 / 100_000.0,
        start_position: reflection.start_position.unwrap_or_default() as f32 / 100_000.0,
        end_opacity: reflection.ending_opacity.unwrap_or_default() as f32 / 100_000.0,
        end_position: reflection.end_position.unwrap_or(100_000) as f32 / 100_000.0,
        distance_px: reflection.distance_from_text.unwrap_or_default() as f32 / 9_525.0,
        distance_length_scale: 1.0,
        direction_degrees: reflection.direction_angle.unwrap_or_default() as f32 / 60_000.0,
        fade_direction_degrees: reflection.fade_direction.unwrap_or_default() as f32 / 60_000.0,
        scale_x: reflection.horizontal_scaling_factor.unwrap_or(100_000) as f32 / 100_000.0,
        scale_y: reflection.vertical_scaling_factor.unwrap_or(100_000) as f32 / 100_000.0,
        skew_x_degrees: reflection.horizontal_skew_angle.unwrap_or_default() as f32 / 60_000.0,
        skew_y_degrees: reflection.vertical_skew_angle.unwrap_or_default() as f32 / 60_000.0,
        alignment: w14_effect_alignment(reflection.alignment),
      },
    );
  }
  if let Some(scene) = properties.text_scene_3d()
    && let Some(scene) = wordprocessing_text_scene_3d(scene)
  {
    style
      .wordprocessing_text_3d_parts
      .get_or_insert_default()
      .scene = Some(Box::new(scene));
  }
  if let Some(properties) = properties.text_properties_3d() {
    let (shape, extrusion_color, contour_color) =
      wordprocessing_text_shape_3d(properties, theme_colors);
    let parts = style.wordprocessing_text_3d_parts.get_or_insert_default();
    parts.shape = Some(Box::new(shape));
    parts.extrusion_color = Some(extrusion_color);
    parts.contour_color = Some(contour_color);
  }
  if let Some(fit) = properties.fit_text()
    && let Some(width_pt) = super::twips_measure_to_points(&fit.val)
  {
    style.wordprocessing_fit_text = Some(crate::model::WordprocessingFitText {
      // MS-OE376 §2.1.79: Word links omitted IDs as ID zero.
      id: fit.id.unwrap_or(0),
      width_pt: width_pt.clamp(0.0, 1584.0),
    });
  }
  if let Some(spacing) = properties.spacing() {
    style.character_spacing_pt = units::twips_to_points(spacing.val as f32);
  }
  if let Some(scale) = properties.character_scale() {
    // ECMA-376 Part 1 §17.3.2.43 scales the character outlines and advances,
    // unlike w:spacing, which only adds pitch. LibreOffice accepts 1..=600
    // and resets an omitted/out-of-range value to 100%.
    let percentage = scale
      .val
      .filter(|percentage| (1..=600).contains(percentage))
      .unwrap_or(100);
    style.horizontal_scale = Some(percentage as f32 / 100.0);
    style.wordprocessing_font_width_percent = Some(percentage as u16);
  }
  if let Some(kern) = properties.kern() {
    // Word uses zero to disable kerning, including an inherited positive
    // threshold. Positive values specify the minimum size in half-points.
    style.kerning_minimum_size_pt = Some(if kern.val == 0 {
      f32::INFINITY
    } else {
      kern.val as f32 / 2.0
    });
  }
  if let Some(ligatures) = properties.ligatures() {
    use w14::LigaturesValues as Value;

    style.ligatures = Some(common::OpenTypeLigatures {
      standard: matches!(
        ligatures.val,
        Value::Standard
          | Value::StandardContextual
          | Value::StandardHistorical
          | Value::StandardDiscretional
          | Value::StandardContextualHistorical
          | Value::StandardContextualDiscretional
          | Value::StandardHistoricalDiscretional
          | Value::All
      ),
      contextual: matches!(
        ligatures.val,
        Value::Contextual
          | Value::StandardContextual
          | Value::ContextualHistorical
          | Value::ContextualDiscretional
          | Value::StandardContextualHistorical
          | Value::StandardContextualDiscretional
          | Value::ContextualHistoricalDiscretional
          | Value::All
      ),
      historical: matches!(
        ligatures.val,
        Value::Historical
          | Value::StandardHistorical
          | Value::ContextualHistorical
          | Value::HistoricalDiscretional
          | Value::StandardContextualHistorical
          | Value::StandardHistoricalDiscretional
          | Value::ContextualHistoricalDiscretional
          | Value::All
      ),
      discretionary: matches!(
        ligatures.val,
        Value::Discretional
          | Value::StandardDiscretional
          | Value::ContextualDiscretional
          | Value::HistoricalDiscretional
          | Value::StandardContextualDiscretional
          | Value::StandardHistoricalDiscretional
          | Value::ContextualHistoricalDiscretional
          | Value::All
      ),
    });
  }
  if let Some(numbering_format) = properties.numbering_format() {
    style.open_type_features.number_form = Some(match numbering_format.val {
      w14::NumberFormValues::Default => common::OpenTypeNumberForm::Default,
      w14::NumberFormValues::Lining => common::OpenTypeNumberForm::Lining,
      w14::NumberFormValues::OldStyle => common::OpenTypeNumberForm::OldStyle,
    });
  }
  if let Some(number_spacing) = properties.number_spacing() {
    style.open_type_features.number_spacing = Some(match number_spacing.val {
      w14::NumberSpacingValues::Default => common::OpenTypeNumberSpacing::Default,
      w14::NumberSpacingValues::Proportional => common::OpenTypeNumberSpacing::Proportional,
      w14::NumberSpacingValues::Tabular => common::OpenTypeNumberSpacing::Tabular,
    });
  }
  if let Some(contextual_alternatives) = properties.contextual_alternatives() {
    style.open_type_features.contextual_alternates = Some(
      contextual_alternatives
        .val
        .is_none_or(wordprocessing_2010_on_off),
    );
  }
  if let Some(stylistic_sets) = properties.stylistic_sets() {
    let mut enabled = common::OpenTypeStylisticSets::default();
    for style_set in &stylistic_sets.style_set {
      // [MS-DOCX] CT_StyleSet limits ids to 1..=20, defaults an omitted
      // `val` to true, and requires false entries to be ignored.
      if style_set.val.is_none_or(wordprocessing_2010_on_off) {
        enabled.enable(style_set.id);
      }
    }
    style.open_type_features.stylistic_sets = Some(enabled);
  }
  if policy.escapement
    && let Some(position) = properties.position()
  {
    // ECMA-376 Part 1 §17.3.2.24 defines w:position as a signed half-point
    // displacement from the surrounding text baseline without resizing the
    // font. LibreOffice defers this property until the final run size is
    // known, then imports the same physical displacement as CharEscapement.
    set_run_position(style, position.val.to_points() as f32);
  }
  if policy.underline
    && let Some(underline) = properties.underline()
  {
    style.underline = !matches!(underline.val, Some(w::UnderlineValues::None));
    style.wordprocessing_underline = underline.val.unwrap_or_default();
    if underline.color.is_some() || underline.theme_color.is_some() {
      style.wordprocessing_underline_color_set = true;
      style.underline_color = super::resolve_word_color(
        underline.color.as_deref(),
        underline.theme_color,
        underline.theme_tint.as_deref(),
        underline.theme_shade.as_deref(),
        theme_colors,
      );
    }
  }
  if let Some(emphasis) = properties.emphasis() {
    style.wordprocessing_emphasis_mark = Some(emphasis.val);
  }
  if let Some(strike) = properties.strike() {
    style.strikethrough = strike.val.is_none_or(|value| value.as_bool());
    style.wordprocessing_double_strike = false;
  }
  if let Some(double_strike) = properties.double_strike() {
    style.strikethrough = double_strike.val.is_none_or(|value| value.as_bool());
    style.wordprocessing_double_strike = style.strikethrough;
  }
  if let Some(caps) = properties.caps() {
    style.uppercase = caps.val.is_none_or(|value| value.as_bool());
  }
  if let Some(small_caps) = properties.small_caps() {
    style.small_caps = small_caps.val.is_none_or(|value| value.as_bool());
  }
  if let Some(value) = properties.spec_vanish() {
    style.wordprocessingml_spec_vanish = Some(value.val.is_none_or(|v| v.as_bool()));
  }
  if let Some(vanish) = properties.vanish() {
    style.hidden = vanish.val.is_none_or(|value| value.as_bool());
  }
  if let Some(no_proof) = properties.no_proof() {
    style.wordprocessingml_no_proof = no_proof.val.is_none_or(|value| value.as_bool());
  }
  if policy.escapement
    && let Some(vertical_alignment) = properties.vertical_text_alignment()
  {
    apply_vertical_text_alignment(style, vertical_alignment.val);
  }
  if style.color_is_automatic && properties.color().is_some() {
    style.color = automatic_run_color(style.wordprocessing_run_shading);
  }
}

fn wordprocessing_2010_on_off(value: w14::OnOffValues) -> bool {
  matches!(value, w14::OnOffValues::True | w14::OnOffValues::One)
}

pub(super) fn apply_vertical_text_alignment(
  style: &mut TextStyle,
  vertical_alignment: w::VerticalPositionValues,
) {
  match vertical_alignment {
    w::VerticalPositionValues::Superscript => {
      apply_automatic_escapement(style, LO_SUPERSCRIPT_BASELINE_SHIFT_SCALE);
    }
    w::VerticalPositionValues::Subscript => {
      apply_automatic_escapement(style, LO_SUBSCRIPT_BASELINE_SHIFT_SCALE);
    }
    w::VerticalPositionValues::Baseline => {
      // Baseline cancels the inherited automatic escapement, including its
      // glyph-size reduction. Direct sz/szCs overrides have already updated
      // these original sizes through the preserving setters above.
      if let Some(original_size) = style.automatic_escapement_font_size_pt {
        style.font_size_pt = original_size;
        style.complex_font_size_pt = style.automatic_escapement_complex_font_size_pt;
      }
      style.baseline_shift_pt = style.wordprocessingml_position_pt.unwrap_or(0.0);
      style.automatic_escapement_font_size_pt = None;
      style.automatic_escapement_complex_font_size_pt = None;
      style.automatic_escapement_is_subscript = false;
      style.automatic_escapement_baseline_normalized = false;
    }
  }
}

fn apply_automatic_escapement(style: &mut TextStyle, baseline_shift_scale: f32) {
  // LibreOffice's SwSubFont stores the unscaled height/ascent separately:
  // automatic escapement reduces the glyph, but CalcEscHeight returns the
  // original height for line formatting. Reapplying an inherited
  // w:vertAlign must likewise start from that original size, not shrink it a
  // second time.
  let original_font_size = style
    .automatic_escapement_font_size_pt
    .unwrap_or(style.font_size_pt);
  let original_complex_font_size = if style.automatic_escapement_font_size_pt.is_some() {
    style.automatic_escapement_complex_font_size_pt
  } else {
    style.complex_font_size_pt
  };
  let effective_original_size =
    if style.complex_script == Some(true) || style.right_to_left == Some(true) {
      original_complex_font_size.unwrap_or(original_font_size)
    } else {
      original_font_size
    };

  style.automatic_escapement_font_size_pt = Some(original_font_size);
  style.automatic_escapement_complex_font_size_pt = original_complex_font_size;
  style.automatic_escapement_is_subscript = baseline_shift_scale < 0.0;
  style.automatic_escapement_baseline_normalized = false;
  style.baseline_shift_pt = effective_original_size * baseline_shift_scale
    + style.wordprocessingml_position_pt.unwrap_or(0.0);
  let legacy_rounding = style.wordprocessingml_legacy_escapement_rounding;
  style.font_size_pt = automatic_escapement_glyph_size(
    original_font_size,
    WORD_DEFAULT_ESCAPEMENT_HEIGHT_PERCENT,
    legacy_rounding,
  );
  style.complex_font_size_pt = original_complex_font_size.map(|size| {
    automatic_escapement_glyph_size(
      size,
      WORD_DEFAULT_ESCAPEMENT_HEIGHT_PERCENT,
      legacy_rounding,
    )
  });
}

pub(super) fn automatic_escapement_glyph_size(
  original_size: f32,
  height_percent: u32,
  legacy_rounding: bool,
) -> f32 {
  // Word first realizes the reduced size in half points; this owns layout
  // advances as well as the later PDF em. Native controls across four fonts,
  // both vertical alignments and 35 sizes resolve exact half-point ties down
  // (5pt -> 3pt, 12pt -> 8pt, 15pt -> 9.5pt). Word's useWord97LineBreakRules
  // path instead rounds ties up (5pt -> 3.5pt, 15pt -> 10pt, 25pt -> 16.5pt).
  // Single-setting Office controls and native LOGFONT captures establish
  // this additional compatibility behavior; mode 15 ignores that switch.
  // Keep the percentage arithmetic exact for authored half-point sizes.
  let half_points = f64::from(original_size) * 2.0 * f64::from(height_percent) / 100.0;
  let realized_half_points = if legacy_rounding {
    half_points.round()
  } else {
    (half_points - 0.5).ceil()
  };
  ((realized_half_points * 0.5) as f32).max(MIN_ESCAPEMENT_FONT_SIZE_PT)
}

pub(super) fn set_run_position(style: &mut TextStyle, position_pt: f32) {
  let previous = style.wordprocessingml_position_pt.replace(position_pt);
  if style.automatic_escapement_font_size_pt.is_some() {
    style.baseline_shift_pt += position_pt - previous.unwrap_or(0.0);
  } else {
    style.baseline_shift_pt = position_pt;
  }
}

pub(super) fn set_font_size_preserving_automatic_escapement(
  style: &mut TextStyle,
  font_size_pt: f32,
) {
  if style.automatic_escapement_font_size_pt.is_none() {
    style.font_size_pt = font_size_pt;
    return;
  }
  style.automatic_escapement_font_size_pt = Some(font_size_pt);
  reapply_automatic_escapement(style);
}

pub(super) fn set_complex_font_size_preserving_automatic_escapement(
  style: &mut TextStyle,
  font_size_pt: f32,
) {
  if style.automatic_escapement_font_size_pt.is_none() {
    style.complex_font_size_pt = Some(font_size_pt);
    return;
  }
  style.automatic_escapement_complex_font_size_pt = Some(font_size_pt);
  reapply_automatic_escapement(style);
}

fn reapply_automatic_escapement(style: &mut TextStyle) {
  let shift_scale = if style.automatic_escapement_is_subscript {
    LO_SUBSCRIPT_BASELINE_SHIFT_SCALE
  } else {
    LO_SUPERSCRIPT_BASELINE_SHIFT_SCALE
  };
  // Restore the unscaled values before calling the common transform; this
  // covers a direct w:sz/w:szCs override layered on an inherited character-
  // style w:vertAlign (tdf82173_endnoteStyle).
  style.font_size_pt = style
    .automatic_escapement_font_size_pt
    .unwrap_or(style.font_size_pt);
  style.complex_font_size_pt = style.automatic_escapement_complex_font_size_pt;
  style.automatic_escapement_font_size_pt = None;
  style.automatic_escapement_complex_font_size_pt = None;
  apply_automatic_escapement(style, shift_scale);
}

pub(super) fn merge_doc_default_run_style(
  style: &mut TextStyle,
  properties: Option<&w::RunPropertiesBaseStyle>,
  theme_fonts: &ThemeFonts,
  theme_colors: &ThemeColors,
  compatibility_mode: u16,
) {
  let Some(properties) = properties else {
    return;
  };
  // A shared w:position can enlarge the line while the first glyph stays
  // at its normal baseline. Keep the displacement through the style cascade.
  merge_run_style(
    style,
    Some(RunProps::BaseStyle(properties)),
    theme_fonts,
    theme_colors,
    compatibility_mode,
  );
  if properties.run_fonts.as_ref().is_some_and(|fonts| {
    fonts.east_asia_theme.is_none()
      && fonts
        .east_asia
        .as_deref()
        .is_some_and(|family| family.trim().eq_ignore_ascii_case("Times New Roman"))
  }) {
    // Native WordOpenXML readback recovers this docDefaults EA sentinel as
    // minorEastAsia. Normal/direct TNR and a non-TNR docDefault remain named
    // references. Keep this observed recovery confined to space balancing;
    // the ordinary character-slot font inheritance is unchanged.
    style.wordprocessingml_balance_reference_font_family = None;
    style.wordprocessingml_balance_reference_theme = Some(w::ThemeFontValues::MinorEastAsia);
  }
}

fn resolve_w14_glow_color(
  choice: &w14::GlowChoice,
  theme_colors: &ThemeColors,
) -> Option<common::drawingml_image_effects::ResolvedEffectColor> {
  match choice {
    w14::GlowChoice::RgbColorModelHex(color) => resolve_w14_rgb_effect_color(color),
    w14::GlowChoice::SchemeColor(color) => resolve_w14_scheme_effect_color(color, theme_colors),
  }
}

fn resolve_w14_shadow_color(
  choice: &w14::ShadowChoice,
  theme_colors: &ThemeColors,
) -> Option<common::drawingml_image_effects::ResolvedEffectColor> {
  match choice {
    w14::ShadowChoice::RgbColorModelHex(color) => resolve_w14_rgb_effect_color(color),
    w14::ShadowChoice::SchemeColor(color) => resolve_w14_scheme_effect_color(color, theme_colors),
  }
}

fn cast_sdk_enum<S: SdkEnum, T: SdkEnum>(value: &S) -> Option<T> {
  T::try_from_xml_bytes(value.as_xml_bytes())
}

fn wordprocessing_text_scene_3d(scene: &w14::Scene3D) -> Option<a::Scene3DType> {
  Some(a::Scene3DType {
    xmlns: Vec::new(),
    camera: Box::new(a::Camera {
      // MS-DOCX2.6.3.2, product behavior51: Word ignores w14:camera/@prst
      // on input and writes orthographicFront. Native inherited/direct run
      // controls agree. DrawingML a:camera has its separate full semantics.
      preset: a::PresetCameraValues::OrthographicFront,
      field_of_view: None,
      zoom: None,
      rotation: None,
    }),
    light_rig: Box::new(a::LightRig {
      rig: cast_sdk_enum(&scene.light_rig.light_rig_type)?,
      direction: cast_sdk_enum(&scene.light_rig.light_direction_type)?,
      rotation: scene
        .light_rig
        .sphere_coordinates
        .as_ref()
        .map(|rotation| a::Rotation {
          latitude: rotation.lattitude,
          longitude: rotation.longitude,
          revolution: rotation.revolution,
        }),
    }),
    backdrop: None,
    extension_list: None,
  })
}

fn wordprocessing_text_shape_3d(
  properties: &w14::Properties3D,
  theme_colors: &ThemeColors,
) -> (
  a::Shape3DType,
  common::drawingml_3d::Static3dColor,
  common::drawingml_3d::Static3dColor,
) {
  let default_color = common::drawingml_3d::Static3dColor {
    color: super::RgbColor { r: 0, g: 0, b: 0 },
    alpha: u8::MAX,
  };
  let extrusion_color = properties
    .extrusion_color
    .as_deref()
    .and_then(|color| color.extrusion_color_choice.as_ref())
    .and_then(|choice| match choice {
      w14::ExtrusionColorChoice::RgbColorModelHex(color) => resolve_w14_rgb_effect_color(color),
      w14::ExtrusionColorChoice::SchemeColor(color) => {
        resolve_w14_scheme_effect_color(color, theme_colors)
      }
    })
    .map(|color| common::drawingml_3d::Static3dColor {
      color: color.color,
      alpha: color.alpha,
    })
    // [MS-DOCX] §2.6.3.23 specifies black when extrusionClr is absent.
    .unwrap_or(default_color);
  let contour_color = properties
    .contour_color
    .as_deref()
    .and_then(|color| color.contour_color_choice.as_ref())
    .and_then(|choice| match choice {
      w14::ContourColorChoice::RgbColorModelHex(color) => resolve_w14_rgb_effect_color(color),
      w14::ContourColorChoice::SchemeColor(color) => {
        resolve_w14_scheme_effect_color(color, theme_colors)
      }
    })
    .map(|color| common::drawingml_3d::Static3dColor {
      color: color.color,
      alpha: color.alpha,
    })
    // [MS-DOCX] §2.6.3.23 specifies black when contourClr is absent.
    .unwrap_or(default_color);
  let bevel_top = properties.bevel_top.as_ref().map(|bevel| a::BevelTop {
    // [MS-DOCX] CT_Bevel defaults both coordinates to zero. Materialize those
    // W14 defaults before adapting to DrawingML, whose CT_Bevel instead
    // defaults omitted coordinates to 76200 EMU.
    width: Some(CoordinateValue::Emu(bevel.width.unwrap_or_default())),
    height: Some(CoordinateValue::Emu(bevel.height.unwrap_or_default())),
    preset: bevel.preset_profile_type.as_ref().and_then(cast_sdk_enum),
  });
  let bevel_bottom = properties
    .bevel_bottom
    .as_ref()
    .map(|bevel| a::BevelBottom {
      width: Some(CoordinateValue::Emu(bevel.width.unwrap_or_default())),
      height: Some(CoordinateValue::Emu(bevel.height.unwrap_or_default())),
      preset: bevel.preset_profile_type.as_ref().and_then(cast_sdk_enum),
    });
  (
    a::Shape3DType {
      xmlns: Vec::new(),
      z: None,
      extrusion_height: properties.extrusion_height.map(CoordinateValue::Emu),
      contour_width: properties.contour_width.map(CoordinateValue::Emu),
      preset_material: properties
        .preset_material_type
        .as_ref()
        .and_then(cast_sdk_enum),
      bevel_top,
      bevel_bottom,
      extrusion_color: None,
      contour_color: None,
      extension_list: None,
    },
    extrusion_color,
    contour_color,
  )
}

fn resolve_w14_rgb_effect_color(
  color: &w14::RgbColorModelHex,
) -> Option<common::drawingml_image_effects::ResolvedEffectColor> {
  Some(common::drawingml_image_effects::ResolvedEffectColor {
    color: apply_w14_rgb_effect_transforms(
      parse_hex_color(color.val.as_str())?,
      &color.rgb_color_model_hex_choice,
    ),
    alpha: (opacity_from_w14_rgb_transforms(&color.rgb_color_model_hex_choice) * 255.0)
      .round()
      .clamp(0.0, 255.0) as u8,
  })
}

fn resolve_w14_scheme_effect_color(
  color: &w14::SchemeColor,
  theme_colors: &ThemeColors,
) -> Option<common::drawingml_image_effects::ResolvedEffectColor> {
  Some(common::drawingml_image_effects::ResolvedEffectColor {
    color: apply_w14_scheme_effect_transforms(
      theme_colors.resolve_word2010(color.val)?,
      &color.scheme_color_choice,
    ),
    alpha: (opacity_from_w14_scheme_transforms(&color.scheme_color_choice) * 255.0)
      .round()
      .clamp(0.0, 255.0) as u8,
  })
}

fn w14_effect_alignment(alignment: Option<w14::RectangleAlignmentValues>) -> (f32, f32) {
  match alignment.unwrap_or(w14::RectangleAlignmentValues::None) {
    w14::RectangleAlignmentValues::TopLeft => (0.0, 0.0),
    w14::RectangleAlignmentValues::Top => (0.5, 0.0),
    w14::RectangleAlignmentValues::TopRight => (1.0, 0.0),
    w14::RectangleAlignmentValues::Left => (0.0, 0.5),
    w14::RectangleAlignmentValues::Center | w14::RectangleAlignmentValues::None => (0.5, 0.5),
    w14::RectangleAlignmentValues::Right => (1.0, 0.5),
    w14::RectangleAlignmentValues::BottomLeft => (0.0, 1.0),
    w14::RectangleAlignmentValues::Bottom => (0.5, 1.0),
    w14::RectangleAlignmentValues::BottomRight => (1.0, 1.0),
  }
}

// [MS-OI29500] §17.3.2.26 limits a run face name to 31 UTF-16 code
// units. Word looks up this prefix against the original font-table keys.
fn word_run_face_name(name: &str) -> &str {
  if name.len() <= 31 {
    return name;
  }
  let mut units = 0;
  for (index, ch) in name.char_indices() {
    units += ch.len_utf16();
    if units > 31 {
      return &name[..index];
    }
  }
  name
}

fn resolve_word_run_font(
  direct: Option<&str>,
  theme: Option<w::ThemeFontValues>,
  theme_fonts: &ThemeFonts,
) -> Option<Arc<str>> {
  if theme.is_some() {
    return theme_fonts
      .resolve_wordprocessingml(theme)
      // [MS-OI29500] section 2.1.88(c) applies Times New Roman only after an
      // actual Theme part or the recovered Office application theme cannot
      // resolve the authored token. It must not replace that missing-package-
      // theme recovery itself.
      .or_else(|| Some(Arc::from("Times New Roman")));
  }
  // ECMA-376 Part 1 §17.3.2.26 supplies a font name (ST_String), not a CSS
  // value. Only an absent name inherits: native Word retains "inherit" and
  // "default" as explicit missing faces, then applies its font mapper.
  direct
    .map(word_run_face_name)
    .filter(|value| !value.trim().is_empty())
    .map(Arc::from)
}

// ECMA-376 §17.3.2.15. Cascade the two properties independently before
// selecting the visible paint. A direct shading change cannot displace
// paragraph highlighting, even when the inherited colors are identical.
pub(super) fn merge_run_background(
  style: &mut TextStyle,
  shading: Option<super::RgbColor>,
  highlight: Option<Option<super::RgbColor>>,
) {
  if shading.is_none() && highlight.is_none() {
    return;
  }
  style.wordprocessing_run_shading = shading.or(style.wordprocessing_run_shading);
  if style.color_is_automatic && shading.is_some() {
    style.color = automatic_run_color(shading);
  }
  style.wordprocessing_run_highlight = highlight.or(style.wordprocessing_run_highlight);
  style.highlight = style
    .wordprocessing_run_highlight
    .flatten()
    .or(style.wordprocessing_run_shading);
}

pub(super) fn highlight_color(
  value: w::HighlightColorValues,
  compatibility_mode: u16,
) -> Option<super::RgbColor> {
  // Word 2007 and earlier retain the indexed palette. Word 2010 and later
  // use ECMA-376 §17.18.40's explicit RGB values. Native modes11/12/14/15
  // distinguish all17 tokens in ordinary text and both legacy form fields.
  if compatibility_mode < 14 {
    let rgb = match value {
      w::HighlightColorValues::DarkBlue => Some([0, 0, 128]),
      w::HighlightColorValues::DarkCyan => Some([0, 128, 128]),
      w::HighlightColorValues::DarkGreen => Some([0, 128, 0]),
      w::HighlightColorValues::DarkRed => Some([128, 0, 0]),
      w::HighlightColorValues::DarkGray => Some([128, 128, 128]),
      w::HighlightColorValues::LightGray => Some([192, 192, 192]),
      _ => None,
    };
    if let Some([r, g, b]) = rgb {
      return Some(super::RgbColor { r, g, b });
    }
  }
  Some(match value {
    w::HighlightColorValues::Black => super::RgbColor { r: 0, g: 0, b: 0 },
    w::HighlightColorValues::Blue => super::RgbColor { r: 0, g: 0, b: 255 },
    w::HighlightColorValues::Cyan => super::RgbColor {
      r: 0,
      g: 255,
      b: 255,
    },
    w::HighlightColorValues::Green => super::RgbColor { r: 0, g: 255, b: 0 },
    w::HighlightColorValues::Magenta => super::RgbColor {
      r: 255,
      g: 0,
      b: 255,
    },
    w::HighlightColorValues::Red => super::RgbColor { r: 255, g: 0, b: 0 },
    w::HighlightColorValues::Yellow => super::RgbColor {
      r: 255,
      g: 255,
      b: 0,
    },
    w::HighlightColorValues::White => super::RgbColor {
      r: 255,
      g: 255,
      b: 255,
    },
    w::HighlightColorValues::DarkBlue => super::RgbColor { r: 0, g: 0, b: 139 },
    w::HighlightColorValues::DarkCyan => super::RgbColor {
      r: 0,
      g: 139,
      b: 139,
    },
    w::HighlightColorValues::DarkGreen => super::RgbColor { r: 0, g: 100, b: 0 },
    w::HighlightColorValues::DarkMagenta => super::RgbColor {
      r: 128,
      g: 0,
      b: 128,
    },
    w::HighlightColorValues::DarkRed => super::RgbColor { r: 139, g: 0, b: 0 },
    w::HighlightColorValues::DarkYellow => super::RgbColor {
      r: 128,
      g: 128,
      b: 0,
    },
    w::HighlightColorValues::DarkGray => super::RgbColor {
      r: 169,
      g: 169,
      b: 169,
    },
    w::HighlightColorValues::LightGray => super::RgbColor {
      r: 211,
      g: 211,
      b: 211,
    },
    w::HighlightColorValues::None => return None,
  })
}

#[cfg(test)]
mod tests {
  use super::*;
  use ooxmlsdk::sdk::SdkType;

  #[test]
  fn word_run_face_names_use_the_native_utf16_key() {
    let prefix = "A".repeat(29);
    let full = format!("{prefix}𝒳");
    assert_eq!(word_run_face_name(&format!("{full}Z")), full);
    let prefix = "A".repeat(30);
    assert_eq!(word_run_face_name(&format!("{prefix}𝒳")), prefix);
    let cjk = "明".repeat(31);
    assert_eq!(word_run_face_name(&format!("{cjk}朝")), cjk);
  }

  #[test]
  fn east_asian_vertical_run_keeps_source_ownership_and_explicit_false() {
    let styles = StylesCatalog::default();
    let vertical = w::RunProperties::from_bytes(
      br#"<w:rPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:eastAsianLayout w:vert="1"/></w:rPr>"#,
    )
    .unwrap();
    let horizontal = w::RunProperties::from_bytes(
      br#"<w:rPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:eastAsianLayout w:vert="0"/></w:rPr>"#,
    )
    .unwrap();
    let inherited = run_style(Some(&vertical), TextStyle::default(), &styles);
    assert!(inherited.wordprocessingml_vertical_run);
    assert_eq!(inherited.rotation_deg, -90.0);
    let unchanged = run_style(None, inherited.clone(), &styles);
    assert!(unchanged.wordprocessingml_vertical_run);
    let cleared = run_style(Some(&horizontal), inherited, &styles);
    assert!(!cleared.wordprocessingml_vertical_run);
    assert_eq!(cleared.rotation_deg, 0.0);
  }

  #[test]
  fn authored_half_point_run_and_paragraph_mark_keep_independent_script_sizes() {
    let styles = StylesCatalog::default();
    for complex_half_points in [1, 24] {
      let xml = format!(
        r#"<w:rPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:sz w:val="1"/><w:szCs w:val="{complex_half_points}"/></w:rPr>"#
      );
      let run = w::RunProperties::from_bytes(xml.as_bytes()).unwrap();
      let mark = w::ParagraphMarkRunProperties::from_bytes(xml.as_bytes()).unwrap();
      let overrides = super::super::run_style_overrides(Some(RunProps::Direct(&run)));
      let expected_complex_size = complex_half_points as f32 / 2.0;
      assert_eq!(overrides.font_size_pt, Some(0.5));
      assert_eq!(overrides.complex_font_size_pt, Some(expected_complex_size));
      for actual in [
        run_style(Some(&run), TextStyle::default(), &styles),
        paragraph_mark_run_style(Some(&mark), TextStyle::default(), &styles),
      ] {
        assert_eq!(actual.font_size_pt, 0.5);
        assert_eq!(actual.complex_font_size_pt, Some(expected_complex_size));
      }
    }
  }

  #[test]
  fn toc_numbering_keeps_style_size_and_paint_while_copying_direct_font_and_effects() {
    let raw = w::NumberingSymbolRunProperties::from_bytes(
      br#"
      <w:rPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
        <w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/>
        <w:b w:val="0"/><w:i w:val="0"/><w:caps w:val="0"/>
        <w:color w:val="FF0000"/><w:spacing w:val="0"/><w:position w:val="0"/>
        <w:sz w:val="40"/><w:u w:val="single"/><w:vertAlign w:val="baseline"/>
        <w14:glow w14:rad="0"><w14:srgbClr w14:val="000000"/></w14:glow>
        <w14:shadow w14:blurRad="0" w14:dist="0" w14:sx="0" w14:sy="0"/>
        <w14:reflection w14:stA="0" w14:endA="0" w14:sx="0" w14:sy="0"/>
        <w14:textOutline w14:w="0"><w14:noFill/></w14:textOutline>
        <w14:scene3d><w14:camera w14:prst="orthographicFront"/>
          <w14:lightRig w14:rig="threePt" w14:dir="t"/></w14:scene3d>
        <w14:props3d w14:extrusionH="0" w14:contourW="0" w14:prstMaterial="none"/>
      </w:rPr>"#,
    )
    .unwrap();
    let base = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 9.0,
      bold: true,
      italic: true,
      uppercase: true,
      ..TextStyle::default()
    };
    let style = toc_numbering_run_style(&base, &raw, &StylesCatalog::default());
    assert_eq!(style.font_family.as_deref(), Some("Courier New"));
    assert_eq!(style.font_size_pt, 9.0);
    assert!(style.bold && style.italic && style.uppercase);
    assert_eq!(style.color, base.color);
    assert_eq!(style.underline, base.underline);
    assert_eq!(style.baseline_shift_pt, base.baseline_shift_pt);
    assert!(
      style.text_glow.is_none() && style.text_shadow.is_none() && style.text_reflection.is_none()
    );
    let parts = style.wordprocessing_text_3d_parts.unwrap();
    assert!(parts.scene.is_some() && parts.shape.is_none());

    let active = w::NumberingSymbolRunProperties::from_bytes(
      br#"
      <w:rPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
        <w:b/><w:i/><w:spacing w:val="40"/><w:kern w:val="24"/>
        <w14:glow w14:rad="12700"><w14:srgbClr w14:val="000000"/></w14:glow>
        <w14:shadow w14:dist="12700" w14:sx="100000" w14:sy="100000">
          <w14:srgbClr w14:val="000000"/></w14:shadow>
        <w14:reflection w14:stA="70000" w14:endA="0"/>
        <w14:props3d w14:extrusionH="12700"/>
      </w:rPr>"#,
    )
    .unwrap();
    let style = toc_numbering_run_style(&TextStyle::default(), &active, &StylesCatalog::default());
    assert!(style.bold && style.italic);
    assert_eq!(style.character_spacing_pt, 2.0);
    assert_eq!(style.kerning_minimum_size_pt, Some(12.0));
    assert!(
      style.text_glow.is_some() && style.text_shadow.is_some() && style.text_reflection.is_some()
    );
    assert!(style.wordprocessing_text_3d_parts.unwrap().shape.is_some());
  }

  #[test]
  fn word_font_names_do_not_use_css_inheritance_keywords() {
    for name in ["inherit", "default", "InHerIt", "DEFAULT"] {
      let xml = format!(
        r#"<w:rPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:rFonts w:ascii="{name}" w:hAnsi="{name}" w:eastAsia="{name}" w:cs="{name}"/></w:rPr>"#
      );
      let direct = w::RunProperties::from_bytes(xml.as_bytes()).unwrap();
      let mut style = TextStyle {
        font_family: Some(Arc::from("Aptos")),
        high_ansi_font_family: Some(Arc::from("Arial")),
        east_asia_font_family: Some(Arc::from("SimSun")),
        complex_font_family: Some(Arc::from("Times New Roman")),
        ..TextStyle::default()
      };
      merge_run_style(
        &mut style,
        Some(RunProps::Direct(&direct)),
        &ThemeFonts::default(),
        &ThemeColors::default(),
        15,
      );
      assert_eq!(style.font_family.as_deref(), Some(name));
      assert_eq!(style.high_ansi_font_family.as_deref(), Some(name));
      assert_eq!(style.east_asia_font_family.as_deref(), Some(name));
      assert_eq!(style.complex_font_family.as_deref(), Some(name));
    }
  }

  #[test]
  fn literal_word_font_names_keep_same_element_theme_precedence() {
    let theme = ThemeFonts {
      minor_ascii: Some(Arc::from("Aptos")),
      ..ThemeFonts::default()
    };
    for name in ["inherit", "default"] {
      assert_eq!(
        resolve_word_run_font(Some(name), Some(w::ThemeFontValues::MinorAscii), &theme).as_deref(),
        Some("Aptos")
      );
    }
    assert_eq!(resolve_word_run_font(None, None, &theme), None);
    assert_eq!(resolve_word_run_font(Some(" "), None, &theme), None);
  }

  #[test]
  fn empty_header_layout_compares_effective_paragraph_properties() {
    let styles = StylesCatalog {
      has_styles_part: true,
      has_default_paragraph_properties: true,
      doc_default_paragraph: ParagraphFormat {
        spacing_after_pt: 10.0,
        line_height_pt: Some(1.15),
        ..ParagraphFormat::default()
      },
      ..StylesCatalog::default()
    };
    for (properties, changed) in [
      ("", false),
      (r#"<w:jc w:val="left"/>"#, false),
      (r#"<w:jc w:val="center"/>"#, true),
      (r#"<w:jc w:val="right"/>"#, true),
      (r#"<w:bidi w:val="0"/>"#, false),
      (r#"<w:bidi/>"#, true),
      (r#"<w:widowControl/>"#, false),
      (r#"<w:widowControl w:val="0"/>"#, true),
      (
        r#"<w:spacing w:before="0" w:after="200" w:line="276" w:lineRule="auto"/>"#,
        false,
      ),
      (r#"<w:spacing w:before="200"/>"#, true),
      (r#"<w:spacing w:after="0"/>"#, true),
      (r#"<w:spacing w:line="480" w:lineRule="exact"/>"#, true),
      (r#"<w:keepNext w:val="0"/>"#, false),
      (r#"<w:keepNext/>"#, true),
      (r#"<w:keepLines/>"#, true),
      (r#"<w:contextualSpacing w:val="0"/>"#, false),
      (r#"<w:contextualSpacing/>"#, true),
      (r#"<w:ind w:left="720"/>"#, true),
      (
        r#"<w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs>"#,
        true,
      ),
      (
        r#"<w:rPr><w:rFonts w:ascii="Calibri"/><w:sz w:val="48"/><w:lang w:val="en-AU"/></w:rPr>"#,
        false,
      ),
    ] {
      let xml = format!(
        r#"<w:pPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{properties}</w:pPr>"#
      );
      let direct = w::ParagraphProperties::from_bytes(xml.as_bytes()).unwrap();
      let got = apply_direct_paragraph_format(
        &styles,
        styles.paragraph_format_with_base(None, ParagraphFormat::default()),
        Some(ParagraphProps::Direct(&direct)),
      );
      assert_eq!(got.reserves_empty_story_line, changed, "{properties}");
    }
  }

  #[test]
  fn empty_header_layout_keeps_identical_style_overrides_inactive() {
    let styles = StylesCatalog {
      has_styles_part: true,
      has_default_paragraph_properties: true,
      doc_default_paragraph: ParagraphFormat {
        alignment: super::super::ParagraphAlignment::Center,
        justification: super::super::ParagraphJustification {
          adjust: super::super::ParagraphAdjust::Center,
          ..Default::default()
        },
        widow_control: Some(false),
        ..ParagraphFormat::default()
      },
      ..StylesCatalog::default()
    };
    for (alignment, changed) in [("center", false), ("left", true)] {
      let xml = format!(
        r#"<w:pPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:widowControl w:val="0"/><w:jc w:val="{alignment}"/></w:pPr>"#
      );
      let direct = w::ParagraphProperties::from_bytes(xml.as_bytes()).unwrap();
      let got = apply_direct_paragraph_format(
        &styles,
        styles.paragraph_format_with_base(None, ParagraphFormat::default()),
        Some(ParagraphProps::Direct(&direct)),
      );
      assert_eq!(got.reserves_empty_story_line, changed);
    }
  }

  #[test]
  fn empty_header_activation_compares_recovered_spacing_and_resolved_borders() {
    let mut styles = StylesCatalog {
      has_styles_part: true,
      ..Default::default()
    };
    let border =
      r#"<w:pBdr><w:bottom w:val="single" w:sz="6" w:space="1" w:color="000000"/></w:pBdr>"#;
    let xml = format!(
      r#"<w:pPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{border}</w:pPr>"#
    );
    let inherited = w::ParagraphProperties::from_bytes(xml.as_bytes()).unwrap();
    styles.doc_default_paragraph = apply_direct_paragraph_format(
      &styles,
      styles.paragraph_format_with_base(None, ParagraphFormat::default()),
      Some(ParagraphProps::Direct(&inherited)),
    );
    for (properties, changed) in [
      (String::new(), false),
      (border.to_string(), false),
      (border.replace("000000", "FF0000"), true),
      (
        r#"<w:spacing w:after="160" w:line="278" w:lineRule="auto"/>"#.to_string(),
        false,
      ),
      (r#"<w:spacing w:after="0"/>"#.to_string(), true),
      (
        r#"<w:spacing w:line="240" w:lineRule="auto"/>"#.to_string(),
        true,
      ),
    ] {
      let xml = format!(
        r#"<w:pPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{properties}</w:pPr>"#
      );
      let direct = w::ParagraphProperties::from_bytes(xml.as_bytes()).unwrap();
      let actual = apply_direct_paragraph_format(
        &styles,
        styles.paragraph_format_with_base(None, ParagraphFormat::default()),
        Some(ParagraphProps::Direct(&direct)),
      );
      assert_eq!(actual.reserves_empty_story_line, changed, "{properties}");
    }
  }

  #[test]
  fn word_highlight_palette_tracks_compatibility_in_runs_and_paragraph_marks() {
    use w::HighlightColorValues as H;
    for mode in [11, 12, 14, 15] {
      let styles = StylesCatalog {
        import_settings: super::super::ImportSettings {
          compatibility_mode: mode,
          ..Default::default()
        },
        ..Default::default()
      };
      for (token, legacy, modern) in [
        (H::DarkBlue, [0, 0, 128], [0, 0, 139]),
        (H::DarkCyan, [0, 128, 128], [0, 139, 139]),
        (H::DarkGreen, [0, 128, 0], [0, 100, 0]),
        (H::DarkRed, [128, 0, 0], [139, 0, 0]),
        (H::DarkGray, [128, 128, 128], [169, 169, 169]),
        (H::LightGray, [192, 192, 192], [211, 211, 211]),
      ] {
        let [r, g, b] = if mode < 14 { legacy } else { modern };
        let expected = Some(super::super::RgbColor { r, g, b });
        let direct = w::RunProperties {
          run_properties_choice: vec![w::RunPropertiesChoice::Highlight(w::Highlight {
            val: token,
          })],
          ..Default::default()
        };
        assert_eq!(
          run_style(Some(&direct), TextStyle::default(), &styles).highlight,
          expected,
          "direct run, mode={mode}, token={token:?}",
        );
        let mark = w::ParagraphMarkRunProperties {
          paragraph_mark_run_properties_choice2: vec![
            w::ParagraphMarkRunPropertiesChoice2::Highlight(w::Highlight { val: token }),
          ],
          ..Default::default()
        };
        assert_eq!(
          paragraph_mark_run_style(Some(&mark), TextStyle::default(), &styles).highlight,
          expected,
          "paragraph mark, mode={mode}, token={token:?}",
        );
      }
    }
  }

  #[test]
  fn word_highlight_palette_matches_ecma_and_office() {
    use w::HighlightColorValues as H;

    // Complete §17.18.40 table, including unchanged colors and explicit none.
    // Exercise the importing merger, not just the color helper.
    for (token, rgb) in [
      (H::Black, Some([0, 0, 0])),
      (H::Blue, Some([0, 0, 255])),
      (H::Cyan, Some([0, 255, 255])),
      (H::DarkBlue, Some([0, 0, 139])),
      (H::DarkCyan, Some([0, 139, 139])),
      (H::DarkGray, Some([169, 169, 169])),
      (H::DarkGreen, Some([0, 100, 0])),
      (H::DarkMagenta, Some([128, 0, 128])),
      (H::DarkRed, Some([139, 0, 0])),
      (H::DarkYellow, Some([128, 128, 0])),
      (H::Green, Some([0, 255, 0])),
      (H::LightGray, Some([211, 211, 211])),
      (H::Magenta, Some([255, 0, 255])),
      (H::None, None),
      (H::Red, Some([255, 0, 0])),
      (H::White, Some([255, 255, 255])),
      (H::Yellow, Some([255, 255, 0])),
    ] {
      let inherited = Some(crate::model::RgbColor { r: 1, g: 2, b: 3 });
      let mut style = TextStyle {
        highlight: inherited,
        ..TextStyle::default()
      };
      let empty = w::RunProperties::default();
      merge_run_style(
        &mut style,
        Some(RunProps::Direct(&empty)),
        &ThemeFonts::default(),
        &ThemeColors::default(),
        15,
      );
      assert_eq!(style.highlight, inherited);
      let properties = w::RunProperties {
        run_properties_choice: vec![w::RunPropertiesChoice::Highlight(w::Highlight {
          val: token,
        })],
        ..w::RunProperties::default()
      };
      merge_run_style(
        &mut style,
        Some(RunProps::Direct(&properties)),
        &ThemeFonts::default(),
        &ThemeColors::default(),
        15,
      );
      assert_eq!(
        style.highlight,
        rgb.map(|[r, g, b]| crate::model::RgbColor { r, g, b }),
        "{token:?}"
      );
    }
  }

  #[test]
  fn word_2010_effect_alignment_defaults_none_to_center() {
    assert_eq!(w14_effect_alignment(None), (0.5, 0.5));
    assert_eq!(
      w14_effect_alignment(Some(w14::RectangleAlignmentValues::None)),
      (0.5, 0.5)
    );
    assert_eq!(
      w14_effect_alignment(Some(w14::RectangleAlignmentValues::Bottom)),
      (0.5, 1.0)
    );
  }
}
