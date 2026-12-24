use std::borrow::Cow;

use ooxmlsdk::schemas::{
  schemas_microsoft_com_office_drawing_2008_diagram as dsp,
  schemas_microsoft_com_office_drawing_2010_main as a14,
  schemas_openxmlformats_org_drawingml_2006_main as a,
  schemas_openxmlformats_org_presentationml_2006_main as p,
};

use crate::render::math::text_math_text;

use super::text_list_style::{TextListParagraphStyle, TextListParagraphStyleRef, TextListStyle};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum ParagraphLineSpacing {
  #[default]
  Default,
  Percent(f32),
  Points(f32),
}

pub(crate) fn paragraph_line_spacing(line_spacing: &a::LineSpacing) -> ParagraphLineSpacing {
  match line_spacing.line_spacing_choice.as_ref() {
    Some(a::LineSpacingChoice::SpacingPercent(spacing)) => {
      ParagraphLineSpacing::Percent(spacing.val.as_ratio() as f32)
    }
    Some(a::LineSpacingChoice::SpacingPoints(spacing)) => {
      ParagraphLineSpacing::Points(ooxmlsdk::units::points100_to_points(spacing.val) as f32)
    }
    None => ParagraphLineSpacing::Default,
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TextBody {
  pub(crate) has_body_properties: bool,
  pub(crate) has_noninherited_body_properties: bool,
  pub(crate) body_properties: Option<Box<a::BodyProperties>>,
  pub(crate) display_properties: TextBodyDisplayProperties,
  pub(crate) has_list_style: bool,
  pub(crate) list_style: Option<TextListStyle>,
  pub(crate) paragraphs: Vec<TextParagraph>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextBodyDisplayProperties {
  pub(crate) word_wrap: bool,
  pub(crate) use_first_last_paragraph_spacing: bool,
  pub(crate) compatible_line_spacing: bool,
  pub(crate) horizontal_overflow: Option<a::TextHorizontalOverflowValues>,
  pub(crate) vertical_overflow: Option<a::TextVerticalOverflowValues>,
  pub(crate) column_count: usize,
  pub(crate) column_spacing_emu: i64,
  pub(crate) right_to_left_columns: bool,
  pub(crate) text_area_rotation: Option<i32>,
  pub(crate) text_camera_z_rotation: Option<i32>,
  pub(crate) vertical: Option<a::TextVerticalValues>,
  pub(crate) anchor: a::TextAnchoringTypeValues,
  pub(crate) anchor_center: bool,
  pub(crate) from_word_art: bool,
  pub(crate) preset_text_warp: Option<a::TextShapeValues>,
  pub(crate) preset_text_warp_geometry: Option<Box<a::PresetTextWarp>>,
  pub(crate) upright: bool,
  pub(crate) auto_fit: TextAutoFit,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TextAutoFit {
  #[default]
  Unspecified,
  NoAutoFit,
  Normal {
    font_scale: i32,
    line_space_reduction: i32,
  },
  Shape,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TextParagraph {
  pub(crate) diagram_source_order: Option<usize>,
  pub(crate) diagram_font_based_bullet_indent: bool,
  pub(crate) diagram_synthesized_bullet_left_margin: bool,
  pub(crate) diagram_synthesized_bullet_indent: bool,
  pub(crate) level: Option<u8>,
  pub(crate) default_left_margin_emu: i32,
  /// The matching placeholder's sample paragraph for this outline level.
  /// PowerPoint layouts use these paragraphs to supply inherited bullet
  /// properties even when their a:lstStyle does not contain a bullet.
  pub(crate) placeholder_paragraph_properties: Option<Box<a::ParagraphProperties>>,
  pub(crate) paragraph_properties: Option<Box<a::ParagraphProperties>>,
  pub(crate) end_paragraph_run_properties: Option<Box<a::EndParagraphRunProperties>>,
  pub(crate) master_paragraph_style: Option<TextListParagraphStyle>,
  pub(crate) text_paragraph_style: Option<TextListParagraphStyle>,
  pub(crate) runs: Vec<TextRun>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TextRun {
  pub(crate) text: String,
  pub(crate) kind: TextRunKind,
  /// Retain the native OMML tree: its 2D geometry cannot be reconstructed
  /// from the flattened text used by presentation summaries.
  pub(crate) math_source: Option<Box<a14::TextMath>>,
  pub(crate) hyperlink_url: Option<String>,
  pub(crate) field_type: Option<String>,
  pub(crate) run_properties: Option<Box<a::RunProperties>>,
  pub(crate) field_paragraph_properties: Option<Box<a::ParagraphProperties>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TextRunKind {
  #[default]
  Run,
  Break,
  Field,
  Math,
  /// Editor-only prompt carried by an empty presentation placeholder.
  Placeholder,
}

impl TextBody {
  pub(crate) fn layout_paragraphs(&self) -> Cow<'_, [TextParagraph]> {
    if !self.paragraphs.iter().any(|paragraph| {
      paragraph
        .runs
        .iter()
        .any(|run| run.kind == TextRunKind::Run && run.text.contains(['\r', '\n']))
    }) {
      return Cow::Borrowed(&self.paragraphs);
    }
    let mut paragraphs = Vec::with_capacity(self.paragraphs.len());
    for paragraph in self.paragraphs.iter().cloned() {
      paragraph.split_literal_paragraphs(&mut paragraphs);
    }
    Cow::Owned(paragraphs)
  }

  pub(crate) fn from_dml(source: &a::TextBody) -> Self {
    // TextBodyContext owns bodyPr, lstStyle, and paragraph import for both
    // shape text and DrawingML table cell text.
    Self::from_parts(
      &source.body_properties,
      source.list_style.as_deref(),
      &source.paragraph,
    )
  }

  pub(crate) fn from_pml(source: &p::TextBody) -> Self {
    // PresentationML p:txBody carries DrawingML bodyPr/lstStyle/a:p
    // children; import it through the same typed DrawingML paragraph path.
    Self::from_parts(
      &source.body_properties,
      source.list_style.as_deref(),
      &source.paragraph,
    )
  }

  pub(crate) fn from_chart_drawing(source: &ooxmlsdk::schemas::cdr::TextBody) -> Self {
    Self::from_parts(
      &source.body_properties,
      source.list_style.as_deref(),
      &source.paragraph,
    )
  }

  pub(crate) fn from_diagram_drawing(source: &dsp::TextBody) -> Self {
    // Diagram drawing text bodies are regular DrawingML text bodies inside
    // dsp:sp. Import them through the same text body model as p:txBody.
    Self::from_parts(
      &source.body_properties,
      source.list_style.as_deref(),
      &source.paragraph,
    )
  }

  pub(crate) fn inherit_diagram_text(&mut self, node: &crate::render::diagram::CachedTextNode<'_>) {
    let Some(source) = node.body else { return };
    if self.paragraphs.len() == source.paragraph.len() {
      let base_level = self
        .paragraphs
        .iter()
        .filter_map(|p| p.level)
        .min()
        .unwrap_or_default();
      for (fitted, authored) in self.paragraphs.iter_mut().zip(&source.paragraph) {
        // A saved drawing retains the fitted font sizes. PowerPoint resolves
        // line spacing from the semantic paragraph and the layout's tx rule.
        let spacing = authored
          .paragraph_properties
          .as_deref()
          .and_then(|p| p.line_spacing.as_deref())
          .cloned()
          .or_else(|| node.line_spacing(fitted.level.is_some_and(|level| level > base_level)));
        if let Some(spacing) = spacing {
          fitted
            .paragraph_properties
            .get_or_insert_with(Default::default)
            .line_spacing = Some(Box::new(spacing));
        }
        fitted.inherit_diagram_text_fills(authored);
      }
    }
  }

  pub(crate) fn from_theme_object_defaults(source: Option<&a::ObjectDefaults>) -> Option<Self> {
    let source = source?;
    // MS-OE376 2.1.1300 resolves missing bodyPr attributes through txDef,
    // then lnDef, then spDef. Build that same precedence from low to high;
    // lstStyle uses the parallel DrawingML paragraph-property cascade.
    let definitions = [
      source.shape_default.as_deref().map(|definition| {
        (
          definition.body_properties.as_ref(),
          definition.list_style.as_ref(),
        )
      }),
      source.line_default.as_deref().map(|definition| {
        (
          definition.body_properties.as_ref(),
          definition.list_style.as_ref(),
        )
      }),
      source.text_default.as_deref().map(|definition| {
        (
          definition.body_properties.as_ref(),
          definition.list_style.as_ref(),
        )
      }),
    ];
    let mut merged: Option<Self> = None;
    for (body_properties, list_style) in definitions.into_iter().flatten() {
      let mut overlay = Self::from_parts(body_properties, Some(list_style), &[]);
      if let Some(inherited) = merged.as_ref() {
        overlay.inherit_body_properties(inherited, true);
        if let Some(source_style) = overlay.list_style.take() {
          let mut merged_style = inherited.list_style.clone().unwrap_or_default();
          merged_style.merge_from(&source_style);
          overlay.list_style = Some(merged_style);
        }
      }
      merged = Some(overlay);
    }
    merged
  }

  fn from_parts(
    body_properties: &a::BodyProperties,
    list_style: Option<&a::ListStyle>,
    paragraphs: &[a::Paragraph],
  ) -> Self {
    Self {
      has_body_properties: true,
      has_noninherited_body_properties: has_noninherited_body_properties(body_properties),
      body_properties: Some(Box::new(body_properties.clone())),
      display_properties: TextBodyDisplayProperties::from_body_properties(body_properties),
      has_list_style: list_style.is_some(),
      list_style: list_style.map(TextListStyle::from_dml_list_style),
      paragraphs: paragraphs.iter().map(TextParagraph::from_dml).collect(),
    }
  }

  pub(crate) fn apply_text_styles(
    &mut self,
    master_text_list_style: Option<&TextListStyle>,
    placeholder_text_body: Option<&TextBody>,
  ) {
    for paragraph in &mut self.paragraphs {
      let placeholder_paragraph_properties = placeholder_text_body
        .and_then(|text_body| {
          text_body
            .paragraphs
            .get(usize::from(paragraph.level.unwrap_or(0).min(8)))
        })
        .and_then(|paragraph| paragraph.paragraph_properties.as_deref());
      paragraph.apply_text_styles(
        master_text_list_style,
        self.list_style.as_ref(),
        placeholder_paragraph_properties,
      );
    }
  }

  pub(crate) fn inherit_placeholder_body_properties(&mut self, inherited: &Self) {
    // Presentation slides inherit layout information and only local values
    // override it (ECMA-376 Part 1, Annex L.3.2.3). LibreOffice implements
    // this by cloning the placeholder TextBody before parsing the local
    // p:txBody; its TextBodyPropertiesContext replaces insets only when the
    // corresponding a:bodyPr attribute is present.
    self.inherit_body_properties(inherited, true);
    if !self.has_list_style {
      self.list_style.clone_from(&inherited.list_style);
    }
  }

  pub(crate) fn inherit_theme_body_properties(&mut self, inherited: &Self) {
    // Theme lstStyle is merged below the presentation/master/placeholder
    // styles by PptShape. Only missing bodyPr attributes participate in this
    // second fallback (MS-OI29500, 2.1.1379). PowerPoint resolves wrap and
    // anchor on the presentation shape or its placeholder chain. Even explicit
    // txDef/lnDef/spDef values leave an ordinary shape at square/top.
    self.inherit_body_properties(inherited, false);
  }

  fn inherit_body_properties(&mut self, inherited: &Self, inherit_wrap_and_anchor: bool) {
    let direct_anchor = self
      .body_properties
      .as_deref()
      .and_then(|properties| properties.anchor);
    // A synthesized placeholder can have a resolved anchor without a bodyPr.
    let anchor = if inherit_wrap_and_anchor {
      direct_anchor.unwrap_or(inherited.display_properties.anchor)
    } else {
      self.display_properties.anchor
    };
    if let (Some(properties), Some(inherited_properties)) = (
      self.body_properties.as_deref_mut(),
      inherited.body_properties.as_deref(),
    ) {
      properties.rotation = properties.rotation.or(inherited_properties.rotation);
      properties.use_paragraph_spacing = properties
        .use_paragraph_spacing
        .or(inherited_properties.use_paragraph_spacing);
      properties.vertical_overflow = properties
        .vertical_overflow
        .or(inherited_properties.vertical_overflow);
      properties.horizontal_overflow = properties
        .horizontal_overflow
        .or(inherited_properties.horizontal_overflow);
      properties.vertical = properties.vertical.or(inherited_properties.vertical);
      if inherit_wrap_and_anchor {
        properties.wrap = properties.wrap.or(inherited_properties.wrap);
        properties.anchor = properties.anchor.or(inherited_properties.anchor);
      }
      properties.left_inset = properties.left_inset.or(inherited_properties.left_inset);
      properties.top_inset = properties.top_inset.or(inherited_properties.top_inset);
      properties.right_inset = properties.right_inset.or(inherited_properties.right_inset);
      properties.bottom_inset = properties
        .bottom_inset
        .or(inherited_properties.bottom_inset);
      properties.column_count = properties
        .column_count
        .or(inherited_properties.column_count);
      properties.column_spacing = properties
        .column_spacing
        .or(inherited_properties.column_spacing);
      properties.right_to_left_columns = properties
        .right_to_left_columns
        .or(inherited_properties.right_to_left_columns);
      properties.from_word_art = properties
        .from_word_art
        .or(inherited_properties.from_word_art);
      properties.anchor_center = properties
        .anchor_center
        .or(inherited_properties.anchor_center);
      properties.force_anti_alias = properties
        .force_anti_alias
        .or(inherited_properties.force_anti_alias);
      properties.up_right = properties.up_right.or(inherited_properties.up_right);
      properties.compatible_line_spacing = properties
        .compatible_line_spacing
        .or(inherited_properties.compatible_line_spacing);
      // Presentation placeholders carry text 3-D as bodyPr children. A slide
      // placeholder with an otherwise empty bodyPr still inherits the layout
      // scene and its sp3d/flatTx choice, just as it inherits bodyPr
      // attributes above. Keeping these typed children is also what selects
      // PowerPoint's non-semantic glyph-outline path during fixed output.
      if properties.scene3_d_type.is_none() {
        properties
          .scene3_d_type
          .clone_from(&inherited_properties.scene3_d_type);
      }
      if properties.body_properties_choice2.is_none() {
        properties
          .body_properties_choice2
          .clone_from(&inherited_properties.body_properties_choice2);
      }
    }
    if let Some(properties) = self.body_properties.as_deref() {
      self.display_properties = TextBodyDisplayProperties::from_body_properties(properties);
    }
    self.display_properties.anchor = anchor;
  }
}

impl Default for TextBodyDisplayProperties {
  fn default() -> Self {
    Self {
      word_wrap: true,
      use_first_last_paragraph_spacing: false,
      // ECMA-376 describes omitted bodyPr@compatLnSpc as false, but
      // PowerPoint fixed output retains the legacy line-height contract when
      // the attribute is absent. Exact Office 16 controls across direct and
      // master spcPct at 10%, 20%, and 30% all make absent identical to true;
      // an explicit false is the standard text-size branch.
      compatible_line_spacing: true,
      horizontal_overflow: None,
      vertical_overflow: None,
      column_count: 1,
      column_spacing_emu: 0,
      right_to_left_columns: false,
      text_area_rotation: None,
      text_camera_z_rotation: None,
      vertical: None,
      anchor: a::TextAnchoringTypeValues::Top,
      anchor_center: false,
      from_word_art: false,
      preset_text_warp: None,
      preset_text_warp_geometry: None,
      upright: false,
      auto_fit: TextAutoFit::Unspecified,
    }
  }
}

impl TextBodyDisplayProperties {
  pub(crate) fn from_body_properties(properties: &a::BodyProperties) -> Self {
    // TextBodyPropertiesContext maps CT_TextBodyProperties into a stable text
    // property bag before any shape is created. Keep these as typed PPTX text
    // semantics; display lowering may consume only a subset.
    let mut result = Self {
      word_wrap: properties
        .wrap
        .is_none_or(|wrap| wrap == a::TextWrappingValues::Square),
      use_first_last_paragraph_spacing: properties
        .use_paragraph_spacing
        .is_some_and(|value| value.as_bool()),
      compatible_line_spacing: properties
        .compatible_line_spacing
        .as_ref()
        .is_none_or(|value| value.as_bool()),
      horizontal_overflow: properties.horizontal_overflow,
      vertical_overflow: properties.vertical_overflow,
      column_count: properties
        .column_count
        .and_then(|count| usize::try_from(count).ok())
        .filter(|count| *count > 0)
        .unwrap_or(1),
      column_spacing_emu: properties
        .column_spacing
        .map(|spacing| spacing.to_emu())
        .unwrap_or_default(),
      right_to_left_columns: properties
        .right_to_left_columns
        .is_some_and(|value| value.as_bool()),
      text_area_rotation: properties.rotation,
      text_camera_z_rotation: properties
        .scene3_d_type
        .as_deref()
        .and_then(|scene| scene.camera.rotation.as_ref())
        .map(|rotation| rotation.revolution),
      vertical: properties.vertical,
      anchor: properties.anchor.unwrap_or(a::TextAnchoringTypeValues::Top),
      anchor_center: properties
        .anchor_center
        .is_some_and(|value| value.as_bool()),
      from_word_art: properties
        .from_word_art
        .is_some_and(|value| value.as_bool()),
      preset_text_warp: properties
        .preset_text_warp
        .as_deref()
        .map(|warp| warp.preset),
      preset_text_warp_geometry: properties.preset_text_warp.clone(),
      upright: properties.up_right.is_some_and(|value| value.as_bool()),
      auto_fit: TextAutoFit::Unspecified,
    };

    match properties.body_properties_choice1.as_ref() {
      Some(a::BodyPropertiesChoice::NoAutoFit) => {
        result.auto_fit = TextAutoFit::NoAutoFit;
      }
      Some(a::BodyPropertiesChoice::NormalAutoFit(auto_fit)) => {
        result.auto_fit = TextAutoFit::Normal {
          font_scale: auto_fit
            .font_scale
            .map(|scale| scale.as_drawingml_percent())
            .unwrap_or(100_000),
          line_space_reduction: auto_fit
            .line_space_reduction
            .map(|scale| scale.as_drawingml_percent())
            // ECMA-376 dml-main.xsd declares lnSpcReduction with a 0%
            // default. An empty a:normAutofit therefore keeps normal line
            // spacing; only an explicit positive value reduces it.
            .unwrap_or(0),
        };
      }
      Some(a::BodyPropertiesChoice::ShapeAutoFit)
        if !matches!(
          result.vertical,
          Some(
            a::TextVerticalValues::Vertical
              | a::TextVerticalValues::EastAsianVetical
              | a::TextVerticalValues::Vertical270
              | a::TextVerticalValues::MongolianVertical
          )
        ) =>
      {
        result.auto_fit = TextAutoFit::Shape;
      }
      Some(a::BodyPropertiesChoice::ShapeAutoFit) | None => {}
    }
    result
  }

  pub(crate) fn font_scale(&self) -> f32 {
    match self.auto_fit {
      TextAutoFit::Normal { font_scale, .. } => font_scale as f32 / 100_000.0,
      TextAutoFit::Unspecified | TextAutoFit::NoAutoFit | TextAutoFit::Shape => 1.0,
    }
  }

  pub(crate) fn line_height_scale(&self) -> f32 {
    match self.auto_fit {
      TextAutoFit::Normal {
        line_space_reduction,
        ..
      } => 1.0 - line_space_reduction as f32 / 100_000.0,
      TextAutoFit::Unspecified | TextAutoFit::NoAutoFit | TextAutoFit::Shape => 1.0,
    }
  }

  pub(crate) fn rotation_degrees(&self) -> f32 {
    let body_rotation = self
      .text_area_rotation
      .map(|rotation| rotation as f32 / 60_000.0)
      .unwrap_or_default();
    let vertical_rotation = match self.vertical {
      Some(
        a::TextVerticalValues::Vertical
        | a::TextVerticalValues::EastAsianVetical
        | a::TextVerticalValues::MongolianVertical,
      ) => 90.0,
      Some(a::TextVerticalValues::Vertical270) => 270.0,
      _ => 0.0,
    };
    // upright cancels the owner's orientation. The body keeps its own
    // rotation and the writing direction supplied by vert/vert270.
    body_rotation + vertical_rotation
  }

  pub(crate) fn camera_z_rotation_degrees(&self) -> f32 {
    // bodyPr/scene3d camera rot@rev as TextCameraZRotateAngle, and
    // svx/source/svdraw/svdotextdecomposition.cxx applies it as
    // 360 - GetCameraZRotation() during text decomposition.
    self
      .text_camera_z_rotation
      .map(|rotation| (360.0 - rotation as f32 / 60_000.0).rem_euclid(360.0))
      .unwrap_or_default()
  }
}

impl TextParagraph {
  fn inherit_diagram_text_fills(&mut self, source: &a::Paragraph) {
    let default_fill = source
      .paragraph_properties
      .as_deref()
      .and_then(|p| p.default_run_properties.as_deref())
      .and_then(|p| p.default_run_properties_choice1.as_ref());
    let authored: Vec<_> = source
      .paragraph_choice
      .iter()
      .filter_map(TextRun::from_dml)
      .collect();
    let has_run_fills = authored.iter().any(|run| run.diagram_fill().is_some());
    if !has_run_fills && default_fill.is_none() {
      return;
    }
    // Keep the cache's fit and its explicit paint. Apply authored fills at
    // matching text positions, even when the cache coalesced adjacent runs.
    if self.runs.len() == authored.len()
      && self
        .runs
        .iter()
        .zip(&authored)
        .all(|(a, b)| a.kind == b.kind && a.text == b.text)
    {
      for (fitted, source) in self.runs.iter_mut().zip(&authored) {
        fitted.inherit_diagram_fill(source);
      }
    } else if let [fitted] = self.runs.as_slice()
      && fitted.kind == TextRunKind::Run
      && authored.iter().all(|run| run.kind == TextRunKind::Run)
      && fitted.text
        == authored
          .iter()
          .map(|run| run.text.as_str())
          .collect::<String>()
    {
      if has_run_fills && fitted.diagram_fill().is_none() {
        self.runs = authored
          .into_iter()
          .map(|source| {
            let mut run = fitted.clone();
            run.inherit_diagram_fill(&source);
            run.text = source.text;
            run
          })
          .collect();
      }
    } else {
      return;
    }
    if let Some(fill) = default_fill {
      self
        .paragraph_properties
        .get_or_insert_with(Default::default)
        .default_run_properties
        .get_or_insert_with(Default::default)
        .default_run_properties_choice1
        .get_or_insert_with(|| fill.clone());
    }
  }

  /// PowerPoint lays out each CR or LF from a:t as a paragraph boundary.
  /// An a:br stays in the current paragraph with its own run properties.
  fn split_literal_paragraphs(mut self, paragraphs: &mut Vec<Self>) {
    let end_properties = self.end_paragraph_run_properties.take();
    let mut last_break_properties = None;
    for mut run in std::mem::take(&mut self.runs) {
      if run.kind != TextRunKind::Run || !run.text.contains(['\r', '\n']) {
        self.runs.push(run);
        continue;
      }
      let text = std::mem::take(&mut run.text);
      // The terminating character supplies the insertion style, including
      // the font size of a leading or consecutive empty paragraph.
      let break_properties = run.run_properties.as_deref().map(|properties| {
        Box::new(a::EndParagraphRunProperties {
          font_size: properties.font_size,
          language: properties.language.clone(),
          latin_font: properties.latin_font.clone(),
          ..Default::default()
        })
      });
      for (index, part) in text.split(['\r', '\n']).enumerate() {
        if index != 0 {
          let runs = std::mem::take(&mut self.runs);
          paragraphs.push(Self {
            runs,
            end_paragraph_run_properties: break_properties.clone(),
            ..self.clone()
          });
        }
        if !part.is_empty() {
          self.runs.push(TextRun {
            text: part.to_owned(),
            ..run.clone()
          });
        }
      }
      last_break_properties = break_properties;
    }
    self.end_paragraph_run_properties = if self.runs.is_empty() {
      end_properties.or(last_break_properties)
    } else {
      end_properties
    };
    paragraphs.push(self);
  }

  pub(crate) fn from_dml(source: &a::Paragraph) -> Self {
    let level = source
      .paragraph_properties
      .as_ref()
      .and_then(|properties| properties.level)
      .map(|level| level as u8);
    let runs = source
      .paragraph_choice
      .iter()
      .filter_map(TextRun::from_dml)
      .collect();
    Self {
      diagram_source_order: None,
      diagram_font_based_bullet_indent: false,
      diagram_synthesized_bullet_left_margin: false,
      diagram_synthesized_bullet_indent: false,
      level,
      default_left_margin_emu: 0,
      placeholder_paragraph_properties: None,
      paragraph_properties: source.paragraph_properties.clone(),
      end_paragraph_run_properties: source.end_paragraph_run_properties.clone(),
      master_paragraph_style: None,
      text_paragraph_style: None,
      runs,
    }
  }

  pub(crate) fn apply_text_styles(
    &mut self,
    master_text_list_style: Option<&TextListStyle>,
    text_list_style: Option<&TextListStyle>,
    placeholder_paragraph_properties: Option<&a::ParagraphProperties>,
  ) {
    self.default_left_margin_emu =
      master_text_list_style.map_or(0, |style| style.default_left_margin_emu(self.level));
    self.master_paragraph_style = master_text_list_style
      .and_then(|style| self.get_paragraph_style(style))
      .map(TextListParagraphStyleRef::to_owned_style);
    self.text_paragraph_style = text_list_style
      .and_then(|style| self.get_paragraph_style(style))
      .map(TextListParagraphStyleRef::to_owned_style);
    self.placeholder_paragraph_properties = placeholder_paragraph_properties.cloned().map(Box::new);
  }

  pub(crate) fn get_paragraph_style<'a>(
    &self,
    text_list_style: &'a TextListStyle,
  ) -> Option<TextListParagraphStyleRef<'a>> {
    text_list_style.paragraph_style_for_level(self.level)
  }
}

impl TextRun {
  fn diagram_fill(&self) -> Option<&a::RunPropertiesChoice> {
    self
      .run_properties
      .as_deref()?
      .run_properties_choice1
      .as_ref()
  }

  fn inherit_diagram_fill(&mut self, source: &Self) {
    if let Some(fill) = source.diagram_fill() {
      self
        .run_properties
        .get_or_insert_with(Default::default)
        .run_properties_choice1
        .get_or_insert_with(|| fill.clone());
    }
  }

  fn from_dml(choice: &a::ParagraphChoice) -> Option<Self> {
    match choice {
      a::ParagraphChoice::Run(run) => Some(Self {
        text: run.text.clone(),
        kind: TextRunKind::Run,
        math_source: None,
        hyperlink_url: None,
        field_type: None,
        run_properties: run.run_properties.clone(),
        field_paragraph_properties: None,
      }),
      a::ParagraphChoice::Break(line_break) => Some(Self {
        text: "\n".to_string(),
        kind: TextRunKind::Break,
        math_source: None,
        hyperlink_url: None,
        field_type: None,
        run_properties: line_break.run_properties.clone(),
        field_paragraph_properties: None,
      }),
      a::ParagraphChoice::Field(field) => field.text.as_ref().map(|text| Self {
        text: text.clone(),
        kind: TextRunKind::Field,
        math_source: None,
        hyperlink_url: None,
        field_type: field.r#type.clone(),
        run_properties: field.run_properties.clone(),
        field_paragraph_properties: field.paragraph_properties.clone(),
      }),
      a::ParagraphChoice::TextMath(math) => Some(Self {
        text: text_math_text(math),
        kind: TextRunKind::Math,
        math_source: Some(Box::new(math.clone())),
        hyperlink_url: None,
        field_type: None,
        run_properties: None,
        field_paragraph_properties: None,
      }),
      a::ParagraphChoice::AlternateContent(_) => None,
    }
  }
}

pub(crate) fn has_noninherited_body_properties(properties: &a::BodyProperties) -> bool {
  properties.rotation.is_some()
    || properties.use_paragraph_spacing.is_some()
    || properties.vertical_overflow.is_some()
    || properties.horizontal_overflow.is_some()
    || properties.vertical.is_some()
    || properties.wrap.is_some()
    || properties.left_inset.is_some()
    || properties.top_inset.is_some()
    || properties.right_inset.is_some()
    || properties.bottom_inset.is_some()
    || properties.column_count.is_some()
    || properties.column_spacing.is_some()
    || properties.right_to_left_columns.is_some()
    || properties.from_word_art.is_some()
    || properties.anchor.is_some()
    || properties.anchor_center.is_some()
    || properties.force_anti_alias.is_some()
    || properties.up_right.is_some()
    || properties.compatible_line_spacing.is_some()
    || properties.preset_text_warp.is_some()
    || properties.body_properties_choice1.is_some()
    || properties.scene3_d_type.is_some()
    || properties.body_properties_choice2.is_some()
    || properties.extension_list.is_some()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn omitted_autofit_is_distinct_from_explicit_no_autofit() {
    let omitted = TextBodyDisplayProperties::from_body_properties(&a::BodyProperties::default());
    let explicit = TextBodyDisplayProperties::from_body_properties(&a::BodyProperties {
      body_properties_choice1: Some(a::BodyPropertiesChoice::NoAutoFit),
      ..a::BodyProperties::default()
    });

    assert_eq!(omitted.auto_fit, TextAutoFit::Unspecified);
    assert_eq!(explicit.auto_fit, TextAutoFit::NoAutoFit);
  }

  #[test]
  fn empty_normal_autofit_keeps_full_line_height() {
    let properties = a::BodyProperties {
      body_properties_choice1: Some(a::BodyPropertiesChoice::NormalAutoFit(
        a::NormalAutoFit::default(),
      )),
      ..a::BodyProperties::default()
    };

    let display = TextBodyDisplayProperties::from_body_properties(&properties);

    assert_eq!(display.font_scale(), 1.0);
    assert_eq!(display.line_height_scale(), 1.0);
  }

  #[test]
  fn preset_text_warp_preserves_its_kind() {
    let properties = a::BodyProperties {
      preset_text_warp: Some(Box::new(a::PresetTextWarp {
        preset: a::TextShapeValues::TextPlain,
        ..a::PresetTextWarp::default()
      })),
      ..a::BodyProperties::default()
    };

    let display = TextBodyDisplayProperties::from_body_properties(&properties);

    assert_eq!(
      display.preset_text_warp,
      Some(a::TextShapeValues::TextPlain)
    );
  }

  #[test]
  fn legacy_word_art_flag_is_independent_of_the_preset() {
    use ooxmlsdk::simple_type::BooleanValue;
    // textNoShape explicitly disables a warp; its mere presence does not
    // turn an ordinary DrawingML body into WordArt. Keep an authored
    // fromWordArt flag independent from the preset geometry.
    for (preset, explicit_word_art, expected) in [
      (None, None, false),
      (Some(a::TextShapeValues::TextNoShape), None, false),
      (Some(a::TextShapeValues::TextPlain), None, false),
      (
        Some(a::TextShapeValues::TextPlain),
        Some(BooleanValue::False),
        false,
      ),
      (
        Some(a::TextShapeValues::TextNoShape),
        Some(BooleanValue::True),
        true,
      ),
      (
        Some(a::TextShapeValues::TextNoShape),
        Some(BooleanValue::False),
        false,
      ),
    ] {
      let properties = a::BodyProperties {
        from_word_art: explicit_word_art,
        preset_text_warp: preset.map(|preset| {
          Box::new(a::PresetTextWarp {
            preset,
            ..a::PresetTextWarp::default()
          })
        }),
        ..a::BodyProperties::default()
      };
      let display = TextBodyDisplayProperties::from_body_properties(&properties);
      assert_eq!(display.from_word_art, expected);
      assert_eq!(display.preset_text_warp, preset);
    }
  }

  #[test]
  fn empty_placeholder_body_properties_inherit_vertical_anchor() {
    let mut inherited = TextBody::default();
    inherited.display_properties.anchor = a::TextAnchoringTypeValues::Center;
    let mut direct = TextBody::from_parts(&a::BodyProperties::default(), None, &[]);

    direct.inherit_placeholder_body_properties(&inherited);

    assert_eq!(
      direct.display_properties.anchor,
      a::TextAnchoringTypeValues::Center
    );
  }

  #[test]
  fn theme_anchor_preserves_local_or_placeholder_alignment() {
    use a::TextAnchoringTypeValues::{Bottom, Center, Top};

    let theme = TextBody::from_parts(
      &a::BodyProperties {
        anchor: Some(Bottom),
        ..Default::default()
      },
      None,
      &[],
    );
    for (authored, placeholder, expected) in [
      (None, None, Top),
      (None, Some(Center), Center),
      (Some(Top), Some(Center), Top),
      (Some(Bottom), None, Bottom),
    ] {
      let mut direct = TextBody::from_parts(
        &a::BodyProperties {
          anchor: authored,
          ..Default::default()
        },
        None,
        &[],
      );
      if let Some(anchor) = placeholder {
        let mut inherited = TextBody::default();
        inherited.display_properties.anchor = anchor;
        direct.inherit_placeholder_body_properties(&inherited);
      }
      direct.inherit_theme_body_properties(&theme);
      assert_eq!(direct.display_properties.anchor, expected);
      assert_eq!(direct.body_properties.as_ref().unwrap().anchor, authored);
    }
  }

  #[test]
  fn empty_placeholder_body_properties_inherit_layout_insets() {
    let inherited_properties = a::BodyProperties {
      left_inset: Some(ooxmlsdk::simple_type::Coordinate32Value::Emu(0)),
      top_inset: Some(ooxmlsdk::simple_type::Coordinate32Value::Emu(1)),
      right_inset: Some(ooxmlsdk::simple_type::Coordinate32Value::Emu(2)),
      bottom_inset: Some(ooxmlsdk::simple_type::Coordinate32Value::Emu(3)),
      ..a::BodyProperties::default()
    };
    let inherited = TextBody::from_parts(&inherited_properties, None, &[]);
    let mut direct = TextBody::from_parts(&a::BodyProperties::default(), None, &[]);

    direct.inherit_placeholder_body_properties(&inherited);

    let properties = direct
      .body_properties
      .as_deref()
      .expect("direct text body should retain body properties");
    assert_eq!(properties.left_inset, inherited_properties.left_inset);
    assert_eq!(properties.top_inset, inherited_properties.top_inset);
    assert_eq!(properties.right_inset, inherited_properties.right_inset);
    assert_eq!(properties.bottom_inset, inherited_properties.bottom_inset);
  }

  #[test]
  fn compatible_line_spacing_is_resolved_after_placeholder_inheritance() {
    let inherited_properties = a::BodyProperties {
      compatible_line_spacing: Some(ooxmlsdk::simple_type::BooleanValue::True),
      ..a::BodyProperties::default()
    };
    let inherited = TextBody::from_parts(&inherited_properties, None, &[]);
    let mut direct = TextBody::from_parts(&a::BodyProperties::default(), None, &[]);

    direct.inherit_placeholder_body_properties(&inherited);

    assert!(direct.display_properties.compatible_line_spacing);
  }

  #[test]
  fn empty_placeholder_body_properties_inherit_text_3d() {
    let inherited_properties = a::BodyProperties {
      scene3_d_type: Some(Box::new(a::Scene3DType::default())),
      body_properties_choice2: Some(a::BodyPropertiesChoice2::Shape3DType(Box::default())),
      ..a::BodyProperties::default()
    };
    let inherited = TextBody::from_parts(&inherited_properties, None, &[]);
    let mut direct = TextBody::from_parts(&a::BodyProperties::default(), None, &[]);

    direct.inherit_placeholder_body_properties(&inherited);

    let properties = direct
      .body_properties
      .as_deref()
      .expect("direct text body should retain body properties");
    assert_eq!(properties.scene3_d_type, inherited_properties.scene3_d_type);
    assert_eq!(
      properties.body_properties_choice2,
      inherited_properties.body_properties_choice2
    );
  }

  #[test]
  fn missing_compatible_line_spacing_keeps_powerpoint_legacy_spacing() {
    use ooxmlsdk::simple_type::BooleanValue;

    for (authored, expected) in [
      (None, true),
      (Some(BooleanValue::False), false),
      (Some(BooleanValue::True), true),
    ] {
      let display = TextBodyDisplayProperties::from_body_properties(&a::BodyProperties {
        compatible_line_spacing: authored,
        ..a::BodyProperties::default()
      });

      assert_eq!(
        display.compatible_line_spacing, expected,
        "authored compatLnSpc {authored:?}"
      );
    }
  }

  #[test]
  fn theme_wrap_does_not_override_the_local_body_property_default() {
    let theme = TextBody::from_parts(
      &a::BodyProperties {
        wrap: Some(a::TextWrappingValues::None),
        ..a::BodyProperties::default()
      },
      None,
      &[],
    );

    for (local_wrap, expected_word_wrap) in [
      (None, true),
      (Some(a::TextWrappingValues::None), false),
      (Some(a::TextWrappingValues::Square), true),
    ] {
      let mut direct = TextBody::from_parts(
        &a::BodyProperties {
          wrap: local_wrap,
          ..a::BodyProperties::default()
        },
        None,
        &[],
      );

      direct.inherit_theme_body_properties(&theme);

      assert_eq!(
        direct.body_properties.as_deref().and_then(|body| body.wrap),
        local_wrap
      );
      assert_eq!(
        direct.display_properties.word_wrap, expected_word_wrap,
        "local wrap {local_wrap:?}"
      );
    }
  }

  #[test]
  fn placeholder_wrap_still_participates_in_the_presentation_cascade() {
    let inherited = TextBody::from_parts(
      &a::BodyProperties {
        wrap: Some(a::TextWrappingValues::None),
        ..a::BodyProperties::default()
      },
      None,
      &[],
    );
    let mut direct = TextBody::from_parts(&a::BodyProperties::default(), None, &[]);

    direct.inherit_placeholder_body_properties(&inherited);

    assert!(!direct.display_properties.word_wrap);
  }

  #[test]
  fn placeholder_sample_paragraph_tracks_the_outline_level() {
    let bullet_properties = a::ParagraphProperties {
      paragraph_properties_choice4: Some(a::ParagraphPropertiesChoice4::CharacterBullet(
        a::CharacterBullet { char: "§".into() },
      )),
      ..a::ParagraphProperties::default()
    };
    let placeholder = TextBody {
      paragraphs: vec![
        TextParagraph::default(),
        TextParagraph {
          paragraph_properties: Some(Box::new(bullet_properties.clone())),
          ..TextParagraph::default()
        },
      ],
      ..TextBody::default()
    };
    let mut direct = TextBody {
      paragraphs: vec![TextParagraph {
        level: Some(1),
        ..TextParagraph::default()
      }],
      ..TextBody::default()
    };

    direct.apply_text_styles(None, Some(&placeholder));

    assert_eq!(
      direct.paragraphs[0]
        .placeholder_paragraph_properties
        .as_deref(),
      Some(&bullet_properties)
    );
  }

  #[test]
  fn upright_text_retains_its_body_and_vertical_flow_rotations() {
    let display = TextBodyDisplayProperties {
      upright: true,
      vertical: Some(a::TextVerticalValues::Vertical270),
      text_area_rotation: Some(600_000),
      ..TextBodyDisplayProperties::default()
    };

    assert_eq!(display.rotation_degrees(), 280.0);
  }

  #[test]
  fn literal_paragraphs_keep_empty_paragraphs_and_explicit_line_breaks() {
    use ooxmlsdk::sdk::SdkType;

    let source = a::TextBody::from_bytes(
      b"<a:txBody xmlns:a='http://schemas.openxmlformats.org/drawingml/2006/main'>\
        <a:bodyPr/><a:p><a:pPr lvl='2'/>\
        <a:r><a:rPr sz='2800'/><a:t>one&#13;\ntwo</a:t></a:r>\
        <a:br/><a:r><a:t>three\n</a:t></a:r><a:endParaRPr sz='2600'/></a:p></a:txBody>",
    )
    .unwrap();
    let body = TextBody::from_dml(&source);
    let paragraphs = body.layout_paragraphs();

    assert_eq!(body.paragraphs.len(), 1);
    assert_eq!(paragraphs.len(), 4);
    assert!(
      paragraphs
        .iter()
        .all(|paragraph| paragraph.level == Some(2))
    );
    assert_eq!(paragraphs[0].runs[0].text, "one");
    assert!(paragraphs[1].runs.is_empty());
    assert_eq!(
      paragraphs[1]
        .end_paragraph_run_properties
        .as_ref()
        .unwrap()
        .font_size,
      Some(2800)
    );
    assert_eq!(paragraphs[2].runs[0].text, "two");
    assert_eq!(paragraphs[2].runs[1].kind, TextRunKind::Break);
    assert_eq!(paragraphs[2].runs[2].text, "three");
    assert!(paragraphs[3].runs.is_empty());
    assert_eq!(
      paragraphs[3]
        .end_paragraph_run_properties
        .as_ref()
        .unwrap()
        .font_size,
      Some(2600)
    );
  }
}
