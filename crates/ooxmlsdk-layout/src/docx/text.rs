use ooxmlsdk::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main as w;
use std::sync::Arc;
use unicode_script::{Script, UnicodeScript};

use crate::{fonts::effective_font_size_pt, units};

use super::{
  ComplexFieldImportState, CustomXmlBindings, FormWidgetIdAllocator, HyperlinkCatalog,
  ImageCatalog, LineHeightRule, ListLabelImage, NumberingCatalog, NumberingFormatMergeContext,
  NumberingReference, Paragraph, ParagraphFormat, ParagraphInlineImport, ParagraphProps,
  RunStyleOverrides, StylesCatalog, TextRun, TextStyle, paragraph_field_events,
  paragraph_inlines_with_policy, paragraph_note_reference_ids, properties,
  select_paragraph_numbering,
};

#[derive(Clone, Debug, Default)]
pub(super) struct ParagraphImportBase<'a> {
  pub(super) format: ParagraphFormat,
  pub(super) run_style: TextStyle,
  pub(super) run_overrides: RunStyleOverrides,
  pub(super) custom_xml_bindings: Option<&'a CustomXmlBindings>,
}

pub(super) struct ParagraphImportState<'a> {
  pub(super) form_widget_ids: &'a mut FormWidgetIdAllocator,
  pub(super) complex_fields: Option<&'a mut ComplexFieldImportState>,
  pub(super) table_depth: usize,
  /// A deleted terminal cell mark supplies default run formatting, but does
  /// not import the Normal paragraph's spacing, line height or numbering.
  pub(super) implicit_cell_end: bool,
}

impl<'a> ParagraphImportState<'a> {
  #[cfg(test)]
  fn isolated(form_widget_ids: &'a mut FormWidgetIdAllocator) -> Self {
    Self {
      form_widget_ids,
      complex_fields: None,
      table_depth: 0,
      implicit_cell_end: false,
    }
  }

  pub(super) fn in_story(
    form_widget_ids: &'a mut FormWidgetIdAllocator,
    complex_fields: &'a mut ComplexFieldImportState,
    table_depth: usize,
  ) -> Self {
    Self {
      form_widget_ids,
      complex_fields: Some(complex_fields),
      table_depth,
      implicit_cell_end: false,
    }
  }
}

#[cfg(test)]
pub(super) fn paragraph_model(
  paragraph: &w::Paragraph,
  styles: &StylesCatalog,
  numbering: &mut NumberingCatalog,
  images: &ImageCatalog,
  hyperlinks: &HyperlinkCatalog,
  custom_xml_bindings: &CustomXmlBindings,
  form_widget_ids: &mut FormWidgetIdAllocator,
) -> Paragraph {
  paragraph_model_with_base(
    paragraph,
    styles,
    numbering,
    images,
    hyperlinks,
    form_widget_ids,
    ParagraphImportBase {
      custom_xml_bindings: Some(custom_xml_bindings),
      ..Default::default()
    },
  )
}

pub(super) fn paragraph_model_in_story(
  paragraph: &w::Paragraph,
  styles: &StylesCatalog,
  numbering: &mut NumberingCatalog,
  images: &ImageCatalog,
  hyperlinks: &HyperlinkCatalog,
  custom_xml_bindings: &CustomXmlBindings,
  state: ParagraphImportState<'_>,
) -> Paragraph {
  paragraph_model_with_base_in_story(
    paragraph,
    styles,
    numbering,
    images,
    hyperlinks,
    ParagraphImportBase {
      custom_xml_bindings: Some(custom_xml_bindings),
      ..Default::default()
    },
    state,
  )
}

#[cfg(test)]
pub(super) fn paragraph_model_with_base<'a>(
  paragraph: &w::Paragraph,
  styles: &StylesCatalog,
  numbering: &mut NumberingCatalog,
  images: &ImageCatalog,
  hyperlinks: &HyperlinkCatalog,
  form_widget_ids: &mut FormWidgetIdAllocator,
  base: ParagraphImportBase<'a>,
) -> Paragraph {
  paragraph_model_with_base_impl(
    paragraph,
    styles,
    numbering,
    images,
    hyperlinks,
    base,
    ParagraphImportState::isolated(form_widget_ids),
  )
}

pub(super) fn paragraph_model_with_base_in_story<'a>(
  paragraph: &w::Paragraph,
  styles: &StylesCatalog,
  numbering: &mut NumberingCatalog,
  images: &ImageCatalog,
  hyperlinks: &HyperlinkCatalog,
  base: ParagraphImportBase<'a>,
  state: ParagraphImportState<'_>,
) -> Paragraph {
  paragraph_model_with_base_impl(
    paragraph, styles, numbering, images, hyperlinks, base, state,
  )
}

fn paragraph_model_with_base_impl<'a>(
  paragraph: &w::Paragraph,
  styles: &StylesCatalog,
  numbering: &mut NumberingCatalog,
  images: &ImageCatalog,
  hyperlinks: &HyperlinkCatalog,
  base: ParagraphImportBase<'a>,
  state: ParagraphImportState<'_>,
) -> Paragraph {
  let ParagraphImportState {
    form_widget_ids,
    mut complex_fields,
    table_depth,
    implicit_cell_end,
  } = state;
  let default_custom_xml_bindings;
  let custom_xml_bindings = if let Some(custom_xml_bindings) = base.custom_xml_bindings {
    custom_xml_bindings
  } else {
    default_custom_xml_bindings = CustomXmlBindings::default();
    &default_custom_xml_bindings
  };
  let paragraph_properties = paragraph.paragraph_properties.as_deref();
  let previous_paragraph_properties = paragraph_properties
    .and_then(|properties| properties.paragraph_properties_change.as_deref())
    .and_then(|change| change.paragraph_properties_extended.as_deref());
  let use_previous_paragraph_properties =
    paragraph_mark_is_deleted(paragraph) && previous_paragraph_properties.is_some();
  let effective_style_id = if use_previous_paragraph_properties {
    previous_paragraph_properties.and_then(|properties| properties.paragraph_style_id.as_ref())
  } else {
    paragraph_properties.and_then(|properties| properties.paragraph_style_id.as_ref())
  };
  // Word drops an unresolved or non-paragraph pStyle and uses the document's
  // paragraph default, including its run formatting. Native controls also
  // reject linked character styles here. Resolve only this reference: a valid
  // independent style or a missing basedOn must keep its own inheritance.
  let style_id = effective_style_id
    .map(|style| style.val.as_str())
    .filter(|id| {
      styles.styles.get(*id).is_some_and(|entry| {
        entry
          .style_type
          .is_none_or(|kind| kind == w::StyleValues::Paragraph)
      })
    });
  let direct_paragraph_properties = if use_previous_paragraph_properties {
    previous_paragraph_properties.map(ParagraphProps::Extended)
  } else {
    paragraph_properties.map(ParagraphProps::Direct)
  };
  let numbering_format_context = NumberingFormatMergeContext {
    direct_tab_stops: direct_paragraph_properties
      .as_ref()
      .is_some_and(|properties| properties.tabs().is_some()),
    ..NumberingFormatMergeContext::from_direct_properties(direct_paragraph_properties)
  };
  let has_direct_line_height = direct_paragraph_properties
    .as_ref()
    .and_then(|properties| properties.spacing_between_lines())
    .is_some_and(|spacing| spacing.line.is_some());
  let has_direct_justification = direct_paragraph_properties
    .as_ref()
    .is_some_and(|properties| properties.justification().is_some());
  let direct_numbering = direct_paragraph_properties
    .as_ref()
    .and_then(|properties| properties.numbering_properties())
    .map(NumberingReference::from_properties);
  let style_numbering = if implicit_cell_end {
    None
  } else {
    styles.paragraph_numbering_properties(style_id)
  };
  let (numbering_reference, style_numbering_applies) =
    select_paragraph_numbering(direct_numbering, style_numbering);
  let mut cell_frames = smallvec::SmallVec::<[&w::FrameProperties; 4]>::new();
  let inherited_format = if implicit_cell_end {
    base.format
  } else {
    styles.paragraph_format_with_frame_sources(style_id, base.format, |frame| {
      if table_depth > 0 {
        cell_frames.push(frame);
      }
    })
  };
  let style_outline_level = inherited_format.outline_level;
  let inherited_tabs = if numbering_reference.is_some() {
    inherited_format.tab_stops.clone()
  } else {
    Vec::new()
  };
  let numbering_format_context = NumberingFormatMergeContext {
    inherited_indents: (&inherited_format).into(),
    ..numbering_format_context
  };
  let mut format = if implicit_cell_end {
    inherited_format
  } else {
    properties::apply_direct_paragraph_format(styles, inherited_format, direct_paragraph_properties)
  };
  if table_depth > 0 && !implicit_cell_end {
    cell_frames
      .extend(direct_paragraph_properties.and_then(|properties| properties.frame_properties()));
    if !cell_frames.is_empty() {
      format.cell_frame_spacing = super::cell_frame_has_independent_spacing(&cell_frames);
    }
  }
  let division = match direct_paragraph_properties {
    Some(ParagraphProps::Direct(pr)) => pr.div_id.as_ref(),
    Some(ParagraphProps::Extended(pr)) => pr.div_id.as_ref(),
    _ => None,
  };
  (format.html_division_left_pt, format.html_division_right_pt) = styles
    .html_divisions
    .paragraph_margins(division, table_depth);
  if format.outline_level != style_outline_level
    && let Some(level) = styles.builtin_heading_outline_level(style_id)
  {
    // Word fixes a builtin heading's applied level too. A custom style
    // based on that heading may still override its paragraph level; source
    // name/identity, not the inherited numerical value, owns this exception.
    format.outline_level = Some(level);
  }
  format.suppress_trailing_space_underlines = !styles.import_settings.underline_trailing_spaces;
  format.list_label_default_tab_stop_pt = styles.default_tab_stop_pt;
  format.list_label_ignores_indent_tab_stop = styles
    .import_settings
    .do_not_use_indent_as_numbering_tab_stop;
  format.additive_paragraph_spacing = styles.import_settings.fixed_html_paragraph_auto_spacing;
  format.suppress_spacing_before_after_page_break = styles
    .import_settings
    .suppress_spacing_before_after_page_break;
  // The Word-compatible proportional-gap path is driven by the paragraph's
  // directly authored line spacing. A line value inherited from a style still
  // determines total line height, but does not move the first-line baseline.
  format.line_height_set = has_direct_line_height;
  format.justification_set = has_direct_justification;
  format.legacy_cell_autofit_indents =
    table_depth > 0 && styles.import_settings.compatibility_mode < 15;
  format.style_id = style_id.map(Arc::<str>::from);
  format.style_outline_level = style_outline_level;
  if [
    format.indent_left_character_units,
    format.indent_right_character_units,
    format.first_line_indent_character_units,
  ]
  .into_iter()
  .flatten()
  .any(|value| value != 0.0)
  {
    // Word uses the default paragraph style's character size for leftChars
    // and rightChars, even when the paragraph or its text has another size.
    // In its absence the document run default supplies the unit.
    format.character_indent_unit_pt = Some(
      styles
        .style_chain(styles.default_paragraph_style_id.as_deref())
        .into_iter()
        .filter_map(|entry| entry.run_overrides.font_size_pt)
        .last()
        .unwrap_or_else(|| effective_font_size_pt(&styles.doc_default_run, None)),
    );
  }
  let run_style =
    properties::paragraph_run_style(styles, style_id, base.run_style.clone(), base.run_overrides);
  format.numbering_id = numbering_reference.map(NumberingReference::num_id);
  let style_indent_overrides_numbering = style_numbering_applies && format.indent_left_set;
  let paragraph_mark_run_properties = paragraph
    .paragraph_properties
    .as_deref()
    .and_then(|properties| properties.paragraph_mark_run_properties.as_deref());
  format.paragraph_mark_style_keys = paragraph_mark_run_properties
    .and_then(super::paragraph_mark_run_properties_run_style)
    .filter(|_| !paragraph_mark_is_deleted(paragraph))
    .map(|style| styles.style_ref_keys(style.val.as_str()).into());
  format.paragraph_mark_font_size_set = paragraph_mark_run_properties.is_some_and(|properties| {
    super::RunProps::ParagraphMark(properties)
      .font_size()
      .is_some()
      || super::RunProps::ParagraphMark(properties)
        .font_size_complex_script()
        .is_some()
  });
  format.numbered_paragraph_mark_background = format.numbering_id.is_some()
    && paragraph_mark_run_properties.is_some_and(|properties| {
      properties
        .paragraph_mark_run_properties_choice2
        .iter()
        .any(|property| {
          matches!(
            property,
            w::ParagraphMarkRunPropertiesChoice2::Highlight(_)
              | w::ParagraphMarkRunPropertiesChoice2::Shading(_)
          )
        })
    });
  let mut paragraph_mark_style =
    properties::paragraph_mark_run_style(paragraph_mark_run_properties, run_style.clone(), styles);
  if format.bidi
    && let Some(size) = paragraph_mark_style
      .automatic_escapement_complex_font_size_pt
      .or(paragraph_mark_style.complex_font_size_pt)
  {
    // The paragraph mark has the paragraph's base direction. Native Word
    // empty-paragraph controls use szCs for its size in a bidi paragraph,
    // even with explicit rtl=0/cs=0. Those run flags still own the font face:
    // a Latin mark keeps its Latin metrics at the complex-script size.
    // Keep this on the mark layer; ordinary runs retain their own sz/szCs.
    properties::set_font_size_preserving_automatic_escapement(&mut paragraph_mark_style, size);
  }
  let has_direct_indentation = numbering_format_context.has_direct_indentation();
  // ECMA-376 Part 1 §17.9.24 makes w:lvl/w:rPr an overlay for numbering
  // text. Word/Writer start the number portion from the paragraph font, then
  // apply w:pPr/w:rPr separately to the synthesized number. Keep that
  // paragraph-mark layer unresolved here: NumberingCatalog applies it once
  // after the numbering-level overlay and restores explicit level properties.
  // Passing paragraph_mark_style would apply a referenced character style
  // twice, incorrectly reversing its toggle properties on the second pass.
  let numbering_base_style = run_style.clone();
  let style_tab_stop_pt = format.tab_stops.last().map(|stop| stop.position_pt);
  format.list_label_suffix_tab_stops = inherited_tabs;
  let numbering_label = numbering_reference.and_then(|reference| {
    let matched_style_indent_context = styles.numbering_matched_style_indent_context(style_id);
    numbering.next_label(
      reference,
      &mut format,
      styles,
      numbering_base_style,
      paragraph_mark_run_properties,
      NumberingFormatMergeContext {
        style_numbering: style_numbering_applies,
        matched_style_indent_left: matched_style_indent_context.matched_style_indent_left,
        matched_style_indent_right: matched_style_indent_context.matched_style_indent_right,
        matched_style_first_line_indent: matched_style_indent_context
          .matched_style_first_line_indent,
        ..numbering_format_context
      },
    )
  });
  let (
    mut list_label,
    style_ref_numbering_text,
    numbering_image,
    numbering_image_replacement_text,
    numbering_image_follow,
    mut list_label_style,
    list_label_justification,
    numbering_list_tab_stop_pt,
  ) = numbering_label.map_or_else(
    || {
      (
        None,
        None,
        None,
        None,
        None,
        TextStyle::default(),
        w::LevelJustificationValues::Left,
        None,
      )
    },
    |label| {
      (
        label.text,
        label.suppressed_non_numerical_text,
        label.image,
        label.image_replacement_text,
        label.image_follow,
        label.style,
        label.justification,
        label.list_tab_stop_pt,
      )
    },
  );
  format.list_label_justification = list_label_justification;
  let has_numbering_label = list_label.is_some() || numbering_image.is_some();
  if has_numbering_label
    && let Some(tabs) = direct_paragraph_properties
      .as_ref()
      .and_then(|properties| properties.tabs())
  {
    super::apply_numbering_suffix_tabs(
      &mut format.list_label_suffix_tab_stops,
      tabs,
      styles.import_settings.decimal_tab_symbols,
    );
  }
  format.list_label_uses_explicit_tab_stop = style_indent_overrides_numbering
    && numbering_list_tab_stop_pt.is_some_and(|position| {
      // RTL retains its existing logical-ruler path. The LTR suffix must not
      // revive a level stop removed by a higher-priority paragraph clear.
      format.bidi
        || format.list_label_suffix_tab_stops.iter().any(|stop| {
          stop.position_pt == position && matches!(stop.alignment, super::TabStopAlignment::Left)
        })
    });
  let blank_numbering_label = list_label
    .as_deref()
    .is_some_and(|label| label.chars().all(char::is_whitespace));
  let mut list_label_tab_stop_pt = has_numbering_label
    .then(|| {
      // A direct paragraph indent is Word's persisted result of opening and
      // accepting the paragraph dialog for pseudo-numbering. In that state
      // the numbering-level num tab remains authoritative and the paragraph
      // style's ordinary tab must not revive the old large pseudo-numbering
      // gap (tdf153042_noTab). Without direct indentation, the style tab is
      // the legacy large-tab behavior retained by Word 2019.
      (if has_direct_indentation {
        numbering_list_tab_stop_pt
      } else {
        style_tab_stop_pt.or(numbering_list_tab_stop_pt)
      })
      .or_else(|| {
        // An empty w:lvlText with the default tab suffix is a real TabLeft
        // portion, not visible pseudo-numbering. Writer's tdf#148360 layout
        // and Word fixed output both place the following text at the
        // numbering level's left indent.
        (blank_numbering_label && format.indent_left_pt > 0.0).then_some(format.indent_left_pt)
      })
      .or_else(|| {
        // The legacy large-tab fallback models text pseudo-numbering. A
        // picture bullet is a fixed numbering-margin portion; when the level
        // has no authored num tab its body starts at the ordinary left
        // indent, not four indents beyond it.
        (!has_direct_indentation && numbering_image.is_none() && format.indent_left_pt > 0.0)
          .then_some(
            format.indent_left_pt + format.first_line_indent_pt.max(format.indent_left_pt) * 4.0,
          )
      })
    })
    .flatten();
  if list_label.as_deref() == Some("\t") && style_tab_stop_pt.is_some() && !has_direct_indentation {
    list_label = Some(" \t".to_string());
  }
  if has_numbering_label && let Some(fields) = complex_fields.as_deref_mut() {
    fields.listnum_fields.numbered_paragraph();
  }
  let mut inlines = paragraph_inlines_with_policy(
    paragraph,
    run_style.clone(),
    styles,
    images,
    hyperlinks,
    ParagraphInlineImport {
      custom_xml_bindings,
      form_widget_ids,
      suppress_toc_hyperlink_style: styles.is_toc_entry_paragraph_style(style_id),
      complex_fields: complex_fields.as_deref_mut(),
      table_depth,
      style_outline_level: format.style_outline_level,
    },
  );
  // A style separator requires both effective vanish and specVanish. With
  // hidden printing enabled, Word still joins the next paragraph here unless
  // the last content is an explicit page break, which owns a new paragraph
  // on the following page. Resolve visibility after run/style inheritance.
  if styles.import_settings.print_hidden_text {
    paragraph_mark_style.hidden &= paragraph_mark_style.wordprocessingml_spec_vanish == Some(true)
      && !matches!(inlines.last(), Some(super::InlineItem::PageBreak));
  }
  format.hidden_separator = paragraph_mark_style.hidden;
  let mut field_events = paragraph_field_events(paragraph);
  if let Some(complex_fields) = complex_fields {
    complex_fields.finish_paragraph(&mut inlines, &mut field_events, styles);
    complex_fields
      .note_reference_order
      .collect_paragraph(paragraph);
  }
  if let Some(bold_override) = paragraph_mark_style.wordprocessingml_field_bold_override {
    for inline in &mut inlines {
      let super::InlineItem::Text(run) = inline else {
        continue;
      };
      if run.dynamic_field.is_some() && run.style.wordprocessingml_field_bold_override.is_none() {
        // Word applies direct paragraph-mark formatting to application-
        // generated field diagnostics, while ordinary persisted result text
        // continues to use its own run/style cascade.
        run.style.wordprocessingml_field_bold_override = Some(bold_override);
      }
    }
  }
  fill_character_style_ref_texts(&mut inlines);
  let style_ref_keys = style_id
    .or(styles.default_paragraph_style_id.as_deref())
    .map(|style_id| styles.style_ref_keys(style_id))
    .unwrap_or_default();
  let style_ref_text = paragraph_style_ref_text(&inlines);
  if inlines.is_empty() && paragraph_requires_placeholder_run(paragraph) {
    inlines.push(super::InlineItem::Text(TextRun {
      text: String::new(),
      style: paragraph_mark_style.clone(),
      hyperlink_url: None,
      dynamic_field: None,
      style_ref_keys: Vec::new(),
      style_ref_text: None,
      style_ref_numbering_text: None,
      preserve_text_portion: false,
    }));
  }
  let line_vertical_alignment = format.line_vertical_alignment.unwrap_or_default();
  let use_windows_font_metrics = paragraph_uses_windows_font_metrics(
    &format,
    paragraph_text_owns_line_metrics(&inlines, has_numbering_label),
  );
  paragraph_mark_style.line_vertical_alignment = line_vertical_alignment;
  paragraph_mark_style.use_windows_font_metrics = use_windows_font_metrics;
  list_label_style.line_vertical_alignment = line_vertical_alignment;
  list_label_style.use_windows_font_metrics = use_windows_font_metrics;
  for inline in &mut inlines {
    match inline {
      super::InlineItem::Text(run) => {
        run.style.line_vertical_alignment = line_vertical_alignment;
        run.style.use_windows_font_metrics = use_windows_font_metrics;
        apply_wordprocessingml_cjk_text_metrics(&run.text, &mut run.style);
      }
      super::InlineItem::PositionalTab(tab) => {
        tab.style.line_vertical_alignment = line_vertical_alignment;
        tab.style.use_windows_font_metrics = use_windows_font_metrics;
      }
      super::InlineItem::Ruby(ruby) => {
        for run in ruby.base.iter_mut().chain(&mut ruby.guide) {
          run.style.line_vertical_alignment = line_vertical_alignment;
          run.style.use_windows_font_metrics = use_windows_font_metrics;
          apply_wordprocessingml_cjk_text_metrics(&run.text, &mut run.style);
        }
      }
      super::InlineItem::Overstrike(overstrike) => {
        for run in overstrike.operands.iter_mut().flatten() {
          run.style.line_vertical_alignment = line_vertical_alignment;
          run.style.use_windows_font_metrics = use_windows_font_metrics;
          apply_wordprocessingml_cjk_text_metrics(&run.text, &mut run.style);
        }
      }
      super::InlineItem::EqArray(array) => {
        array.style.line_vertical_alignment = line_vertical_alignment;
        array.style.use_windows_font_metrics = use_windows_font_metrics;
        for run in array.cells.iter_mut().flatten() {
          run.style.line_vertical_alignment = line_vertical_alignment;
          run.style.use_windows_font_metrics = use_windows_font_metrics;
          apply_wordprocessingml_cjk_text_metrics(&run.text, &mut run.style);
        }
      }
      super::InlineItem::LegacyEquation(equation) => {
        equation.style.line_vertical_alignment = line_vertical_alignment;
        equation.style.use_windows_font_metrics = use_windows_font_metrics;
        for run in &mut equation.runs {
          run.style.line_vertical_alignment = line_vertical_alignment;
          run.style.use_windows_font_metrics = use_windows_font_metrics;
          apply_wordprocessingml_cjk_text_metrics(&run.text, &mut run.style);
        }
      }
      super::InlineItem::TwoLines(combined) => {
        for run in &mut combined.runs {
          run.style.line_vertical_alignment = line_vertical_alignment;
          run.style.use_windows_font_metrics = use_windows_font_metrics;
          apply_wordprocessingml_cjk_text_metrics(&run.text, &mut run.style);
        }
      }
      super::InlineItem::NoteReferenceMark(mark) => {
        mark.style.use_windows_font_metrics = use_windows_font_metrics;
      }
      super::InlineItem::NoteSeparatorMark(mark) => {
        mark.style.use_windows_font_metrics = use_windows_font_metrics;
      }
      super::InlineItem::LegacyFormControl(control) => {
        control.style.line_vertical_alignment = line_vertical_alignment;
        control.style.use_windows_font_metrics = use_windows_font_metrics;
      }
      _ => {}
    }
  }
  let (footnote_reference_ids, endnote_reference_ids) = paragraph_note_reference_ids(paragraph);
  let mut list_label_image = numbering_image.and_then(|image| {
    let replacement_text = numbering_image_replacement_text?;
    let intrinsic_height_pt = super::picture_bullet::intrinsic_height_pt(&image.data);
    (!replacement_text.is_empty()).then_some(ListLabelImage {
      image,
      replacement_text,
      intrinsic_height_pt,
      follow: numbering_image_follow,
    })
  });
  let page_break_only_paragraph = inlines.iter().any(|inline| {
    matches!(
      inline,
      super::InlineItem::PageBreak | super::InlineItem::ColumnBreak
    )
  }) && inlines.iter().all(|inline| {
    matches!(
      inline,
      super::InlineItem::PageBreak
        | super::InlineItem::ColumnBreak
        | super::InlineItem::BookmarkStart(_)
        | super::InlineItem::LastRenderedPageBreak
    )
  });
  if page_break_only_paragraph {
    // A list paragraph whose only body content is an authored page/column
    // break carries the break, not a visible inherited numbering label. This
    // is the final empty list paragraph in the Open-XML-SDK style/1.docx
    // control; Word leaves its page empty instead of painting the level-1
    // label (`o`).
    list_label = None;
    list_label_image = None;
    list_label_tab_stop_pt = None;
  }
  let starts_after_last_rendered_page_break =
    super::paragraph_starts_after_last_rendered_page_break(&inlines);
  if let Some(background) = format
    .frame
    .and(format.shading)
    .and_then(super::ShadingPaint::solid_color)
  {
    // ECMA-376 Part 1 §17.3.2.6 makes automatic run color dependent on
    // its display background. Writer's fixed-output path asks the text frame
    // for its effective background brush and chooses white for a dark brush
    // (fntcache.cxx). Keep that lookup scoped to an actual w:framePr:
    // fdo76979's dark shaded header frame paints white text, while Office's
    // para-shading fixed output keeps omitted body text black. A direct run
    // color remains authoritative through the shared automatic-only helper.
    super::apply_automatic_text_color_to_paragraph_parts(
      &mut paragraph_mark_style,
      &mut list_label_style,
      &mut inlines,
      super::AutomaticTextColor::ShadedText(super::automatic_text_color_for_background(background)),
    );
  }
  if !format.bidi
    && format
      .first_line_indent_character_units
      .is_some_and(|units| units != 0.0)
  {
    // Native Word uses the initial text's character unit for firstLineChars/hangingChars,
    // unlike leftChars/rightChars. A leading space owns this size too; the
    // paragraph mark and a later larger run do not replace it. Native inline
    // picture and VML shape controls use the owning drawing run's unit for
    // positive indents. A floating VML line/rectangle retains that owner;
    // its following text and painted extent do not replace the source unit.
    let first = inlines.iter().find(|inline| match inline {
      super::InlineItem::BookmarkStart(_) | super::InlineItem::LastRenderedPageBreak => false,
      super::InlineItem::Text(run) => !run.text.is_empty(),
      _ => true,
    });
    if let Some(super::InlineItem::Text(run)) = first {
      format.first_line_character_indent_unit_pt = Some(
        crate::fonts::wordprocessingml_character_indent_unit_pt(&run.style),
      );
    } else if let Some(super::InlineItem::Image(image)) = first
      && matches!(image.placement, super::ImagePlacement::Inline)
      && format
        .first_line_indent_character_units
        .is_some_and(|units| units > 0.0)
    {
      format.first_line_character_indent_unit_pt = image.source_run_character_indent_unit_pt;
    } else if let Some(super::InlineItem::Shape(shape)) = first
      && format
        .first_line_indent_character_units
        .is_some_and(|units| units > 0.0)
    {
      format.first_line_character_indent_unit_pt = shape.source_run_character_indent_unit_pt;
    }
  }
  super::fit_text::resolve(&mut inlines, &mut field_events);
  styles
    .automatic_escapement_fonts
    .resolve_inlines(&mut inlines, &mut field_events);
  merge_adjacent_continuous_text_runs(&mut inlines, &mut field_events);
  resolve_wordprocessingml_rtl_font_portions(&mut inlines, &mut field_events);
  preserve_interior_direction_control_metrics(&mut inlines, &mut field_events);
  if format.bidi {
    inherit_scoped_rtl_controls(&mut inlines);
  }
  // Group the authored runs before ordinary blank qualification can split
  // one no-ID source run or lose an adjacent-space neighbour. The miniature
  // formatter owns that source context inside the atomic two-line box.
  super::two_lines::resolve(
    &mut inlines,
    &mut field_events,
    &format,
    styles.import_settings.compatibility_mode,
  );
  if !format.bidi {
    resolve_balanced_space_portions(&mut inlines, &mut field_events);
    resolve_cross_run_punctuation(&mut inlines, &mut field_events);
  }
  attach_arabic_leading_mark_context(&mut inlines);
  // Ordinary equal-format runs still share their shaping context. Word's
  // recovery of repeated sz can retain source-fetch boundaries independently
  // of that context; retain the offsets before the source paragraph is lost.
  // Always replace this import-only state, including inherited empty values.
  format.complex_source_restarts = complex_source_restarts(paragraph, &inlines);
  if let Some(background) = format.shading.and_then(super::ShadingPaint::solid_color) {
    super::apply_legacy_text_effect_background_to_paragraph_parts(
      &mut paragraph_mark_style,
      &mut list_label_style,
      &mut inlines,
      background,
    );
  }
  #[cfg(test)]
  let runs = inlines
    .iter()
    .filter_map(|item| match item {
      super::InlineItem::SequenceCounter(_) => None,
      super::InlineItem::Text(run) => Some(run.clone()),
      super::InlineItem::NoteReferenceMark(_) => None,
      super::InlineItem::NoteSeparatorMark(_) => None,
      super::InlineItem::PositionalTab(_) => None,
      super::InlineItem::Ruby(_)
      | super::InlineItem::Overstrike(_)
      | super::InlineItem::EqArray(_)
      | super::InlineItem::LegacyEquation(_)
      | super::InlineItem::TwoLines(_) => None,
      super::InlineItem::LegacyFormControl(_) => None,
      super::InlineItem::Image(_) => None,
      super::InlineItem::Shape(_) => None,
      super::InlineItem::BookmarkStart(_) => None,
      super::InlineItem::FormWidgetStart(_) | super::InlineItem::FormWidgetEnd(_) => None,
      super::InlineItem::DrawingGroupStart(_) | super::InlineItem::DrawingGroupEnd => None,
      super::InlineItem::LastRenderedPageBreak => None,
      super::InlineItem::ClearLineBreak(_) => None,
      super::InlineItem::PageBreak | super::InlineItem::ColumnBreak => None,
    })
    .collect();

  Paragraph {
    inlines,
    field_events,
    footnote_reference_ids,
    endnote_reference_ids,
    starts_after_last_rendered_page_break,
    base_style: paragraph_mark_style,
    #[cfg(test)]
    runs,
    format: Box::new(format),
    style_ref_keys,
    style_ref_text,
    style_ref_numbering_text: style_ref_numbering_text.map(Arc::<str>::from),
    list_label,
    list_label_image,
    list_label_style,
    list_label_hyperlink_url: None,
    list_label_tab_stop_pt,
  }
}

pub(super) fn resolve_balanced_space_portions(
  inlines: &mut Vec<super::InlineItem>,
  field_events: &mut [super::ParagraphFieldEvent],
) {
  use super::InlineItem;

  #[derive(Clone, Copy, PartialEq, Eq)]
  enum Neighbor {
    Ordinary,
    Wide,
    BalancedField,
  }

  fn eligible(run: &TextRun) -> bool {
    run
      .style
      .wordprocessingml_balance_single_byte_double_byte_width
      && run.style.wordprocessingml_font_slots
      && !run.style.wordprocessingml_math_run
      && run.style.right_to_left != Some(true)
      && run.style.wordprocessing_bidi_scopes.is_none()
      && run.style.shaping_context.is_none()
      && (!run.style.wordprocessingml_field_group || run.style.wordprocessingml_button_label)
      && !run.preserve_text_portion
      && run.dynamic_field.is_none()
  }
  fn beside_wide_character(text: &str, offset: usize, style: &TextStyle) -> bool {
    text[..offset]
      .chars()
      .next_back()
      .is_some_and(|ch| crate::fonts::wordprocessingml_balanced_space_neighbor(ch, style))
      || text[offset + 1..]
        .chars()
        .next()
        .is_some_and(|ch| crate::fonts::wordprocessingml_balanced_space_neighbor(ch, style))
  }
  // Preserve source context before script/line fitting splits a Latin token
  // such as "15 年". An authored blank beside a wide character balances even
  // when neither source neighbor is another blank. No storage on the ordinary
  // path; already adjacent blanks retain their shaping-time owner.
  if !inlines.iter().any(|item| {
    matches!(item, InlineItem::Text(run) if eligible(run)
      && ((run.text.starts_with(' ') && !run.text.starts_with("  "))
        || (run.text.ends_with(' ') && !run.text.ends_with("  "))
        || run.text.char_indices().any(|(offset, character)|
          character == ' ' && beside_wide_character(&run.text, offset, &run.style))))
  }) {
    return;
  }

  // Walk the authored neighbors before line fitting splits their text. An
  // inline drawing or equation qualifies the adjacent blank. Floating
  // anchors and bookmarks leave the two surrounding text edges adjacent.
  fn scan_edge(item: &InlineItem, neighbor: &mut Option<Neighbor>, leading: bool) -> Neighbor {
    let InlineItem::Text(run) = item else {
      match item {
        InlineItem::NoteReferenceMark(_) => *neighbor = Some(Neighbor::Wide),
        InlineItem::Image(_) | InlineItem::Shape(_) | InlineItem::DrawingGroupStart(_) => {
          if !item.leaves_host_line_metrics_text_owned() {
            *neighbor = Some(Neighbor::Wide);
          }
        }
        InlineItem::DrawingGroupEnd
        | InlineItem::BookmarkStart(_)
        | InlineItem::LastRenderedPageBreak => {}
        _ => *neighbor = Some(Neighbor::Ordinary),
      }
      return Neighbor::Ordinary;
    };
    // A generated note number acts as an inline object on both sides.
    // Its eventual decimal or Roman label does not determine blank width.
    if super::is_note_mark(run.hyperlink_url.as_deref()) {
      *neighbor = Some(Neighbor::Wide);
      return Neighbor::Ordinary;
    }
    if !eligible(run) || run.style.wordprocessingml_button_label {
      use crate::model::DynamicFieldKind::{NumPages, Page};
      // With Word's width balancing enabled, an ordinary blank adjoining
      // a page number or button label forms its own measured portion.
      // A trailing blank inside a literal button label also borders the
      // field delimiter. Interior single spaces keep their ordinary width.
      *neighbor = Some(
        if (run.style.wordprocessingml_button_label
          || matches!(run.dynamic_field, Some(Page { .. } | NumPages { .. })))
          && !run.text.trim().is_empty()
        {
          Neighbor::BalancedField
        } else if run.style.wordprocessingml_math_run {
          Neighbor::Wide
        } else {
          Neighbor::Ordinary
        },
      );
      return if !leading && run.style.wordprocessingml_button_label && run.text.ends_with(' ') {
        Neighbor::BalancedField
      } else {
        Neighbor::Ordinary
      };
    }
    let (single_blank, far_character) = if leading {
      (
        run.text.starts_with(' ') && !run.text.starts_with("  "),
        run.text.chars().next_back(),
      )
    } else {
      (
        run.text.ends_with(' ') && !run.text.ends_with("  "),
        run.text.chars().next(),
      )
    };
    let qualifies = if single_blank {
      neighbor.unwrap_or(if leading {
        Neighbor::Wide
      } else {
        Neighbor::Ordinary
      })
    } else {
      Neighbor::Ordinary
    };
    if let Some(ch) = far_character {
      *neighbor = Some(
        if ch == ' ' || crate::fonts::wordprocessingml_balanced_space_neighbor(ch, &run.style) {
          Neighbor::Wide
        } else {
          Neighbor::Ordinary
        },
      );
    }
    qualifies
  }

  let mut edges = vec![(Neighbor::Ordinary, Neighbor::Ordinary); inlines.len()];
  let mut previous = None;
  for (item, edge) in inlines.iter().zip(&mut edges) {
    edge.0 = scan_edge(item, &mut previous, true);
  }
  let mut next = None;
  for (item, edge) in inlines.iter().zip(&mut edges).rev() {
    edge.1 = scan_edge(item, &mut next, false);
  }
  if edges
    .iter()
    .all(|&(leading, trailing)| leading == Neighbor::Ordinary && trailing == Neighbor::Ordinary)
    && !inlines.iter().any(|item| {
      matches!(item, InlineItem::Text(run) if eligible(run)
        && run.text.char_indices().any(|(offset, character)|
          character == ' ' && beside_wide_character(&run.text, offset, &run.style)))
    })
  {
    return;
  }

  let mut output = Vec::with_capacity(inlines.len());
  let mut offsets = Vec::with_capacity(inlines.len() + 1);
  for (item, (leading, trailing)) in inlines.drain(..).zip(edges) {
    offsets.push(output.len());
    let InlineItem::Text(run) = &item else {
      output.push(item);
      continue;
    };
    if !eligible(run) {
      output.push(item);
      continue;
    }
    let mut start = 0;
    let mut spaces = run.text.match_indices(' ').peekable();
    while let Some((offset, _)) = spaces.next() {
      // Adjacent source blanks share the balanced reference width. Isolating
      // just the blank touching Han would turn its neighbor into a lone
      // Western space when the prefix is shaped.
      let mut end = offset + 1;
      while spaces.next_if(|&(next, _)| next == end).is_some() {
        end += 1;
      }
      let field_adjacent = (offset == 0 && leading == Neighbor::BalancedField)
        || (end == run.text.len() && trailing == Neighbor::BalancedField);
      if !((leading != Neighbor::Ordinary && offset == 0)
        || (trailing != Neighbor::Ordinary && end == run.text.len())
        || beside_wide_character(&run.text, offset, &run.style)
        || (end > offset + 1 && beside_wide_character(&run.text, end - 1, &run.style)))
      {
        continue;
      }
      if start < offset {
        let mut prefix = run.clone();
        prefix.text = run.text[start..offset].to_owned();
        output.push(InlineItem::Text(prefix));
      }
      let mut blank = run.clone();
      blank.text = run.text[offset..end].to_owned();
      blank.style.wordprocessingml_balanced_space_portion = true;
      if field_adjacent {
        blank.style.wordprocessingml_balance_with_run_average = true;
      }
      output.push(InlineItem::Text(blank));
      start = end;
    }
    if start == 0 {
      output.push(item);
    } else if start < run.text.len() {
      let mut tail = run.clone();
      tail.text = run.text[start..].to_owned();
      output.push(InlineItem::Text(tail));
    }
  }
  offsets.push(output.len());
  for event in field_events {
    event.remap_inline_offsets(|index| offsets[index]);
  }
  *inlines = output;
}

fn paragraph_field_boundaries(len: usize, events: &[super::ParagraphFieldEvent]) -> Vec<bool> {
  use super::ParagraphFieldEvent;
  let mut boundaries = vec![false; len + 1];
  for event in events {
    match event {
      ParagraphFieldEvent::DeferredParagraphBreak { inline_offset }
      | ParagraphFieldEvent::DeferredReferenceParagraphBreak { inline_offset, .. }
      | ParagraphFieldEvent::GeneratedParagraphBreak { inline_offset, .. }
      | ParagraphFieldEvent::PageReferenceResultStyle { inline_offset, .. } => {
        if let Some(boundary) = boundaries.get_mut(*inline_offset) {
          *boundary = true;
        }
      }
      ParagraphFieldEvent::ReferenceResultSpan {
        inline_start,
        inline_end,
        ..
      }
      | ParagraphFieldEvent::FormulaResultSpan {
        inline_start,
        inline_end,
        ..
      }
      | ParagraphFieldEvent::ConditionalResultSpan {
        inline_start,
        inline_end,
        ..
      } => {
        for offset in [*inline_start, *inline_end] {
          if let Some(boundary) = boundaries.get_mut(offset) {
            *boundary = true;
          }
        }
      }
      _ => {}
    }
  }
  boundaries
}

fn resolve_cross_run_punctuation(
  inlines: &mut Vec<super::InlineItem>,
  field_events: &mut [super::ParagraphFieldEvent],
) {
  use super::InlineItem;
  let mut reductions = Vec::new();
  let mut metrics = None;
  for (index, pair) in inlines.windows(2).enumerate() {
    let [InlineItem::Text(left), InlineItem::Text(right)] = pair else {
      continue;
    };
    let (Some(last), Some(first)) = (left.text.chars().next_back(), right.text.chars().next())
    else {
      continue;
    };
    if left.dynamic_field.is_some()
      || right.dynamic_field.is_some()
      || left.preserve_text_portion
      || right.preserve_text_portion
      || left.style.right_to_left == Some(true)
      || right.style.right_to_left == Some(true)
      || left.style.wordprocessingml_math_run
      || right.style.wordprocessingml_math_run
    {
      continue;
    }
    let Some(mut amount) = crate::fonts::wordprocessingml_cross_run_punctuation(
      last,
      &left.style,
      first,
      &right.style,
      &mut metrics,
    ) else {
      continue;
    };
    // Isolate only the trailing cells that own a reduction. If splitting
    // exposes another natural pair, preserve it before removing that context.
    let mut end = left.text.len();
    let begin = reductions.len();
    for (byte, ch) in left.text.char_indices().rev() {
      reductions.push((index, byte, end, amount));
      end = byte;
      let Some(prev) = left.text[..byte].chars().next_back() else {
        break;
      };
      let Some(previous) = crate::fonts::wordprocessingml_cross_run_punctuation(
        prev,
        &left.style,
        ch,
        &left.style,
        &mut metrics,
      ) else {
        break;
      };
      amount = previous;
    }
    reductions[begin..].reverse();
  }
  if !reductions.is_empty() && !field_events.is_empty() {
    let boundaries = paragraph_field_boundaries(inlines.len(), field_events);
    reductions.retain(|&(index, _, _, _)| !boundaries[index + 1]);
  }
  if reductions.is_empty() {
    return;
  }
  let mut ranges = reductions.into_iter().peekable();
  let mut output = Vec::with_capacity(inlines.len() + ranges.len());
  let mut offsets = Vec::with_capacity(inlines.len() + 1);
  for (index, item) in inlines.drain(..).enumerate() {
    offsets.push(output.len());
    if ranges.peek().is_none_or(|r| r.0 != index) {
      output.push(item);
      continue;
    }
    let InlineItem::Text(mut run) = item else {
      unreachable!()
    };
    let source = std::mem::take(&mut run.text);
    let start = ranges.peek().unwrap().1;
    if start > 0 {
      let mut prefix = run.clone();
      prefix.text = source[..start].to_owned();
      output.push(InlineItem::Text(prefix));
    }
    while let Some((_, start, end, amount)) = ranges.next_if(|r| r.0 == index) {
      let mut cell = run.clone();
      cell.text = source[start..end].to_owned();
      cell.style.wordprocessing_paired_punctuation_em = amount;
      output.push(InlineItem::Text(cell));
    }
  }
  offsets.push(output.len());
  for event in field_events {
    event.remap_inline_offsets(|index| offsets[index]);
  }
  *inlines = output;
}

fn attach_arabic_leading_mark_context(inlines: &mut [super::InlineItem]) {
  use super::InlineItem;

  for index in 1..inlines.len() {
    let (preceding, following) = inlines.split_at_mut(index);
    let (InlineItem::Text(left), InlineItem::Text(right)) =
      (&preceding[index - 1], &mut following[0])
    else {
      continue;
    };
    if !right
      .text
      .chars()
      .next()
      .is_some_and(crate::fonts::arabic_nonspacing_mark)
      || !crate::fonts::arabic_shaping_properties_match(&left.style, &right.style)
      || left.dynamic_field.is_some()
      || right.dynamic_field.is_some()
    {
      continue;
    }
    // Native Word keeps a colored leading mark attached to its preceding
    // base. A marks-only portion with a different bidi language is an
    // independent shaping boundary and receives a dotted circle instead.
    // A following base in the same portion preserves joining across a
    // language boundary, as ordinary Arabic text already does.
    if right.text.chars().all(crate::fonts::arabic_nonspacing_mark)
      && left.style.bidi_language != right.style.bidi_language
    {
      continue;
    }
    let base = left
      .text
      .chars()
      .rev()
      .find(|&character| !crate::fonts::arabic_nonspacing_mark(character));
    if base.is_none_or(|character| character.script() != Script::Arabic) {
      continue;
    }
    right.style.shaping_context = Some(Arc::new(crate::common::TextShapingContext {
      before: Arc::from(left.text.as_str()),
      after: Arc::from(""),
      leading_marks_only: true,
    }));
  }
}

fn preserve_interior_direction_control_metrics(
  inlines: &mut Vec<super::InlineItem>,
  field_events: &mut [super::ParagraphFieldEvent],
) {
  use super::InlineItem;

  if !inlines.iter().any(|item| {
    matches!(item, InlineItem::Text(run) if run.text.contains('\u{202c}')
      || (run.style.wordprocessing_bidi_scopes.is_some() && run.text.contains('\t')))
  }) {
    return;
  }
  // Native Word's itemization measures an interior sequence of two or more
  // literal PDFs through the font's nominal glyphs. A single PDF and a
  // paragraph's leading/trailing PDFs remain zero-width. XML w:dir boundaries
  // are metadata and never participate. Preserve source bytes, and classify
  // across equivalent w:r boundaries before assigning the measurement owner.
  // Separate native Arabic/Latin, font, count and boundary controls establish
  // this distinction; the width is a font metric, not a synthetic space.
  let mut text = String::new();
  for item in inlines.iter() {
    if let InlineItem::Text(run) = item {
      text.push_str(&run.text);
    } else {
      text.push('\0');
    }
  }
  let control = |ch| matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
  let visible = |ch: char| !ch.is_whitespace() && !control(ch);
  let mut ranges = Vec::new();
  let mut chars = text.char_indices().peekable();
  while let Some((start, ch)) = chars.next() {
    if ch != '\u{202c}' {
      continue;
    }
    let mut end = start + ch.len_utf8();
    let mut count = 1;
    while let Some(&(index, '\u{202c}')) = chars.peek() {
      chars.next();
      end = index + ch.len_utf8();
      count += 1;
    }
    let before = text[..start].rsplit('\0').next().unwrap_or_default();
    let after = text[end..].split('\0').next().unwrap_or_default();
    if count >= 2
      && before.chars().any(visible)
      && after.chars().any(visible)
      && !before.chars().next_back().is_some_and(control)
      && !after.chars().next().is_some_and(control)
    {
      ranges.push(start..end);
    }
  }
  let scoped_controls = inlines.iter().any(|item| {
    matches!(item, InlineItem::Text(run) if run.style.wordprocessing_bidi_scopes.is_some()
      && run.text.chars().any(|ch| matches!(ch, '\t' | '\u{202a}'..='\u{202e}')))
  });
  if ranges.is_empty() && !scoped_controls {
    return;
  }
  let mut output = Vec::with_capacity(inlines.len() + ranges.len() * 2);
  let mut offsets = Vec::with_capacity(inlines.len() + 1);
  let mut position = 0;
  for item in inlines.drain(..) {
    offsets.push(output.len());
    let InlineItem::Text(run) = &item else {
      position += 1;
      output.push(item);
      continue;
    };
    let end = position + run.text.len();
    let mut cuts = vec![position, end];
    if run.style.wordprocessing_bidi_scopes.is_some() {
      // Retain the consumed control prefix at a source boundary, so line
      // splitting cannot resurrect an embedding closed on an earlier line.
      let mut was_control = false;
      for (offset, ch) in run.text.char_indices() {
        let is_control = matches!(ch, '\t' | '\u{202a}'..='\u{202e}');
        if is_control != was_control {
          cuts.push(position + offset);
        }
        was_control = is_control;
      }
    }
    for range in &ranges {
      if range.start < end && range.end > position {
        cuts.extend([range.start.max(position), range.end.min(end)]);
      }
    }
    cuts.sort_unstable();
    cuts.dedup();
    if cuts.len() == 1 {
      output.push(item);
    } else {
      for part in cuts.windows(2) {
        let mut portion = run.clone();
        portion.text = run.text[(part[0] - position)..(part[1] - position)].to_owned();
        portion.style.wordprocessing_nominal_control_metrics = run.style.right_to_left
          == Some(true)
          && ranges
            .iter()
            .any(|range| range.start <= part[0] && part[1] <= range.end);
        output.push(InlineItem::Text(portion));
      }
    }
    position = end;
  }
  offsets.push(output.len());
  for event in field_events {
    event.remap_inline_offsets(|index| offsets[index]);
  }
  let mut region = None;
  let mut prefix = String::new();
  for item in &mut output {
    let InlineItem::Text(run) = item else {
      continue;
    };
    let current = (
      run.style.wordprocessing_bidi_scopes.clone(),
      run.style.right_to_left,
    );
    if region.as_ref() != Some(&current) {
      prefix.clear();
      region = Some(current);
    }
    if run.style.wordprocessing_bidi_scopes.is_some() {
      run.style.wordprocessing_bidi_prefix =
        (!prefix.is_empty()).then(|| Arc::from(prefix.as_str()));
      prefix.extend(
        run
          .text
          .chars()
          .filter(|ch| matches!(ch, '\u{202a}'..='\u{202e}')),
      );
    }
  }
  *inlines = output;
}

// A literal control in an RTL property region changes the embedding inherited
// by subsequent regions. A control in an LTR region is local to that region.
// Native Word AnalyzeBidi inputs distinguish the two even when the control's
// XML w:dir path is identical. Preserve this consumed state across line wraps.
fn inherit_scoped_rtl_controls(inlines: &mut [super::InlineItem]) {
  use super::InlineItem;
  if !inlines.iter().any(|item| {
    matches!(item, InlineItem::Text(run) if run.style.wordprocessing_bidi_scopes.is_some()
      && run.text.chars().any(|ch| matches!(ch, '\t' | '\u{202a}'..='\u{202e}')))
  }) {
    return;
  }
  let mut scopes = None;
  let mut previous_rtl = None;
  let mut inherited = String::new();
  let mut local = String::new();
  for item in inlines {
    let InlineItem::Text(run) = item else {
      continue;
    };
    if scopes != run.style.wordprocessing_bidi_scopes {
      scopes = run.style.wordprocessing_bidi_scopes.clone();
      inherited.clear();
      local.clear();
      previous_rtl = None;
    }
    if !scopes.as_deref().is_some_and(|scopes| {
      !scopes.is_empty() && scopes.iter().all(|scope| !scope.override_direction)
    }) {
      continue;
    }
    let rtl = run.style.right_to_left == Some(true);
    if previous_rtl != Some(rtl) {
      local.clone_from(&inherited);
      previous_rtl = Some(rtl);
    }
    run.style.wordprocessing_bidi_prefix = (!local.is_empty()).then(|| Arc::from(local.as_str()));
    for ch in run.text.chars() {
      if ch == '\t' {
        // Word's native AnalyzeBidi input after a tab loses the inherited
        // LRE/RLE in either direction. Preserve XML ownership, but replay
        // its closed state for subsequent portions and wrapped lines.
        local.clear();
        local.extend(std::iter::repeat_n(
          '\u{202c}',
          scopes.as_deref().unwrap().len(),
        ));
        inherited.clone_from(&local);
      } else if matches!(ch, '\u{202a}'..='\u{202e}') {
        local.push(ch);
      }
    }
    if rtl {
      inherited.clone_from(&local);
    }
  }
}

fn complex_source_restarts(paragraph: &w::Paragraph, inlines: &[super::InlineItem]) -> Vec<usize> {
  if !inlines.iter().any(|inline| {
    matches!(inline, super::InlineItem::Text(run)
      if run.style.right_to_left == Some(true) && run.hyperlink_url.is_none())
  }) {
    return Vec::new();
  }
  let mut restarts = Vec::new();
  let mut inline_index = 0;
  let mut byte_offset = 0;
  let mut character_offset = 0;
  for choice in &paragraph.paragraph_choice {
    let w::ParagraphChoice::WRun(run) = choice else {
      return Vec::new();
    };
    for choice in &run.run_choice {
      if let w::RunChoice::RunProperties(properties) = choice {
        let mut sizes = properties
          .run_properties_choice
          .iter()
          .filter_map(|property| {
            if let w::RunPropertiesChoice::FontSize(size) = property {
              Some(size.val)
            } else {
              None
            }
          });
        if let Some(first) = sizes.next()
          && sizes.next().is_some_and(|next| next == first)
          && sizes.all(|next| next == first)
          && character_offset != 0
        {
          restarts.push(character_offset);
        }
        continue;
      }
      let Some(super::InlineItem::Text(visible)) = inlines.get(inline_index) else {
        return Vec::new();
      };
      match choice {
        w::RunChoice::Text(text) => {
          let text = text.xml_content.as_deref().unwrap_or_default();
          let end = byte_offset + text.len();
          if visible.style.right_to_left != Some(true)
            || visible.hyperlink_url.is_some()
            || visible.text.get(byte_offset..end) != Some(text)
          {
            return Vec::new();
          }
          byte_offset = end;
          character_offset += text.chars().count();
          if byte_offset == visible.text.len() {
            inline_index += 1;
            byte_offset = 0;
          }
        }
        _ => {
          let (kind, id) = match choice {
            w::RunChoice::FootnoteReference(reference) => ("footnote", reference.id),
            w::RunChoice::EndnoteReference(reference) => ("endnote", reference.id),
            _ => return Vec::new(),
          };
          if byte_offset != 0
            || visible.hyperlink_url.as_deref()
              != Some(super::note_reference_url(kind, id).as_str())
          {
            return Vec::new();
          }
          // The generated label may have several printed characters. The
          // source reference, and therefore every following fetch offset,
          // still occupies exactly one CP.
          character_offset += 1;
          inline_index += 1;
        }
      }
    }
  }
  if inline_index == inlines.len() && byte_offset == 0 {
    restarts
  } else {
    Vec::new()
  }
}

fn merge_adjacent_continuous_text_runs(
  inlines: &mut Vec<super::InlineItem>,
  field_events: &mut [super::ParagraphFieldEvent],
) {
  use super::InlineItem;

  // Equivalent w:r boundaries inside a word are not shaping or word-break
  // boundaries. Word keeps a word (including ZWNJ and its suffix) together
  // when edits split it into otherwise identical RTL runs. It also fills
  // overlong underscore form lines across otherwise identical runs: splitting
  // those runs independently leaves premature breaks at their boundaries.
  // Shape and fit one continuous portion while preserving semantic and
  // formatting boundaries.
  let same_style =
    |left: &TextStyle, right: &TextStyle, allow_arabic_regions: bool, punctuation_pair: bool| {
      if left == right {
        return true;
      }
      if punctuation_pair {
        // This bit is inferred from the portion's characters, not authored
        // formatting. A punctuation-only portion lacks it while the adjacent
        // CJK text has it; joining that pair takes the union of their metrics.
        let mut right = right.clone();
        right.wordprocessingml_cjk_line_metrics = left.wordprocessingml_cjk_line_metrics;
        if *left == right {
          return true;
        }
      }
      // MS-OI29500 §2.1.88: Arabic w:rtl text selects the complex-script font
      // independently of rFonts@hint. A hint-only edit inside a word must therefore
      // not break its joining context. Other style differences remain real
      // boundaries, including the selected font families and run direction.
      if left.right_to_left != Some(true) || right.right_to_left != Some(true) {
        return false;
      }
      let mut right = right.clone();
      right.wordprocessingml_font_hint = left.wordprocessingml_font_hint;
      // CJK line metrics are inferred from the characters of each XML run.
      // They must not separate otherwise identical RTL source portions:
      // native split 中/1 controls select the same CS digit face as 中1.
      // The merged portion takes the union of these metrics below.
      right.wordprocessingml_cjk_line_metrics = left.wordprocessingml_cjk_line_metrics;
      if left.bidi_language != right.bidi_language {
        if !allow_arabic_regions {
          return false;
        }
        let arabic = |language: Option<&str>| {
          language
            .and_then(|language| language.split(['-', '_']).next())
            .is_some_and(|primary| primary.eq_ignore_ascii_case("ar"))
        };
        if !arabic(left.bidi_language.as_deref()) || !arabic(right.bidi_language.as_deref()) {
          return false;
        }
        // Native Word retains Arabic ligatures across ar-SA/ar-JO and other
        // Arabic region changes. They share the Arabic shaping language and
        // numeric policy; other language families remain separate owners.
        right.bidi_language = left.bidi_language.clone();
      }
      *left == right
    };
  // Compact identical-language portions first: a leading mark followed by
  // a base in the same portion has valid joining context. Only then can
  // ordinary text cross an Arabic region boundary without changing which
  // marks are independent. The native three-portion controls distinguish
  // this from merging greedily across the first region change.
  for allow_arabic_regions in [false, true] {
    let compatible = |left: &TextRun, right: &TextRun| {
      (left.style.right_to_left == Some(true)
      || (left.text.ends_with('_') && right.text.starts_with('_'))
      // Identical-format XML runs must not hide an adjacent punctuation pair
      // from shaping/line fit. Keep real style, field and semantic boundaries.
      || crate::fonts::wordprocessingml_punctuation_pair_tightens(
        left.text.chars().next_back(), right.text.chars().next(), &left.style)
      // Native F/o/cal controls retain automatic hyphenation and identical
      // painted glyphs when these otherwise identical Latin runs are joined.
      || (left.text.chars().next_back().is_some_and(|c| c.is_ascii_alphabetic())
        && right.text.chars().next().is_some_and(|c| c.is_ascii_alphabetic())))
      && !left.text.is_empty()
      && !right.text.is_empty()
      // Without a shared ID, identical source runs own separate boxes.
      && left.style.wordprocessingml_two_lines.is_none_or(|settings| settings.id.is_some())
      && !left.preserve_text_portion
      && !right.preserve_text_portion
      && !left.style.wordprocessingml_field_group
      && left.dynamic_field.is_none()
      && right.dynamic_field.is_none()
      // Unlike ordinary Arabic text, separately tagged marks and whitespace
      // retain their native shaping boundaries. A foreign-region blank must
      // not acquire cross-boundary GPOS adjustments from its neighboring text.
      // Keep both edges, including the existing dotted-circle mark owner.
      && (left.style.bidi_language == right.style.bidi_language
        || (!left.text.chars().all(crate::fonts::arabic_nonspacing_mark)
          && !right.text.chars().all(crate::fonts::arabic_nonspacing_mark)
          && !left.text.chars().all(char::is_whitespace)
          && !right.text.chars().all(char::is_whitespace)))
      && same_style(&left.style, &right.style, allow_arabic_regions, crate::fonts::wordprocessingml_punctuation_pair_tightens(left.text.chars().next_back(), right.text.chars().next(), &left.style))
      && left.hyperlink_url == right.hyperlink_url
      && left.style_ref_keys == right.style_ref_keys
      && left.style_ref_text == right.style_ref_text
      && left.style_ref_numbering_text == right.style_ref_numbering_text
    };
    if !inlines.windows(2).any(|pair| {
    matches!(&pair, [InlineItem::Text(left), InlineItem::Text(right)] if compatible(left, right))
  }) {
    continue;
  }
    let boundaries = paragraph_field_boundaries(inlines.len(), field_events);
    let mut merged = Vec::with_capacity(inlines.len());
    let mut offsets = Vec::with_capacity(inlines.len() + 1);
    for (index, item) in inlines.drain(..).enumerate() {
      offsets.push(merged.len());
      if !boundaries[index]
        && let InlineItem::Text(right) = &item
        && let Some(InlineItem::Text(left)) = merged.last_mut()
        && compatible(left, right)
      {
        left.text.push_str(&right.text);
        left.style.wordprocessingml_cjk_line_metrics |=
          right.style.wordprocessingml_cjk_line_metrics;
        // Arabic regions share the ordinary text behavior, but the next
        // leading-mark boundary belongs to this portion's final source run.
        left.style.bidi_language = right.style.bidi_language.clone();
      } else {
        merged.push(item);
      }
    }
    offsets.push(merged.len());
    for event in field_events.iter_mut() {
      event.remap_inline_offsets(|index| offsets[index]);
    }
    *inlines = merged;
  }
}

fn resolve_wordprocessingml_rtl_font_portions(
  inlines: &mut Vec<super::InlineItem>,
  field_events: &mut [super::ParagraphFieldEvent],
) {
  use super::InlineItem;
  use ooxmlsdk_fonts::{FontSize, script_direction_runs_with_options};

  // Native Word selects the font from the complete RTL source portion. A
  // later automatic-spacing or line-break boundary must not turn the `1` in
  // A1 or 中1 into an independent ASCII number. Keep the painted slot separate
  // from cs/rtl, which still owns the complex run properties and line metrics.
  if !inlines.iter().any(|item| {
    matches!(item, InlineItem::Text(run) if run.style.wordprocessingml_font_slots
      && run.style.right_to_left == Some(true) && run.dynamic_field.is_none())
  }) {
    return;
  }
  let mut output = Vec::with_capacity(inlines.len());
  let mut offsets = Vec::with_capacity(inlines.len() + 1);
  for item in inlines.drain(..) {
    offsets.push(output.len());
    let InlineItem::Text(run) = &item else {
      output.push(item);
      continue;
    };
    if !run.style.wordprocessingml_font_slots
      || run.style.right_to_left != Some(true)
      || run.dynamic_field.is_some()
      || run.text.is_empty()
    {
      output.push(item);
      continue;
    }
    let script_runs = script_direction_runs_with_options(
      &run.text,
      FontSize(run.style.font_size_pt),
      crate::fonts::script_scan_options(&run.style, false),
    );
    let mut portions: Vec<(
      std::ops::Range<usize>,
      ooxmlsdk_fonts::WordprocessingFontSlot,
    )> = Vec::with_capacity(script_runs.len());
    for script_run in script_runs {
      let Some(slot) = script_run.wordprocessingml_font_slot else {
        continue;
      };
      if let Some((range, previous_slot)) = portions.last_mut()
        && *previous_slot == slot
        && range.end == script_run.text_range.start
      {
        range.end = script_run.text_range.end;
      } else {
        portions.push((script_run.text_range, slot));
      }
    }
    for (range, slot) in portions {
      let mut portion = run.clone();
      portion.text = run.text[range].to_owned();
      portion.style.wordprocessingml_resolved_font_slot = Some(slot);
      output.push(InlineItem::Text(portion));
    }
  }
  offsets.push(output.len());
  for event in field_events {
    event.remap_inline_offsets(|index| offsets[index]);
  }
  *inlines = output;
}

fn wordprocessingml_cjk_text_metrics(text: &str, style: &TextStyle) -> bool {
  // Word applies its CJK-capable font-height adjustment to visible East Asian
  // text even when `w:noLeading` is absent. Keep the document-level
  // compatibility flag for the independent Latin-text path, and opt ordinary
  // runs in from their statically classified Unicode script. A generated
  // Office UI resource with an explicit line box already owns these metrics;
  // applying the font adjustment again would move its baseline inside that
  // box. Numbering labels retain their independent ownership in
  // include_numbering_label_height.
  style.line_height_override_pt.is_none()
    && text.chars().any(|character| {
      matches!(
        character.script(),
        Script::Bopomofo | Script::Han | Script::Hangul | Script::Hiragana | Script::Katakana
      )
    })
}

pub(super) fn apply_wordprocessingml_cjk_text_metrics(text: &str, style: &mut TextStyle) {
  if wordprocessingml_cjk_text_metrics(text, style) {
    style.wordprocessingml_cjk_line_metrics = true;
  }
}

fn paragraph_text_owns_line_metrics(
  inlines: &[super::InlineItem],
  has_numbering_label: bool,
) -> bool {
  !has_numbering_label
    && inlines
      .iter()
      .all(super::InlineItem::leaves_host_line_metrics_text_owned)
}

fn paragraph_uses_windows_font_metrics(
  format: &ParagraphFormat,
  text_owns_line_metrics: bool,
) -> bool {
  const WORD_COMPACT_AUTO_LINE_MULTIPLE: f32 = 259.0 / units::WORD_LINE_HEIGHT_UNITS_PER_LINE;

  // A text-only Word line is positioned on its Windows alignment baseline;
  // proportional excess remains the independent TextFrame gap below it. The
  // font resolver still honors OS/2 USE_TYPO_METRICS. When numbering or an
  // inline object participates in the line, however, that shared owner sets
  // the common baseline. Preserve the established compact/physical-line
  // boundary instead of applying usWinAscent a second time to the text run.
  // Native mixed-font controls retain the same alignment baseline for left
  // and block justification, including automatic sub/superscript portions.
  // Justification changes horizontal advances, not the font boxes combined
  // into a text-owned line. Switching to centered hhea boxes here fabricated
  // extra height when Times New Roman and Calibri shared a proportional line.
  text_owns_line_metrics
    || !matches!(format.line_height_rule, LineHeightRule::Auto)
    || !format
      .line_height_pt
      .is_some_and(|multiple| multiple > WORD_COMPACT_AUTO_LINE_MULTIPLE)
}

pub(super) fn paragraph_style_ref_text(inlines: &[super::InlineItem]) -> Option<Arc<str>> {
  let mut text = String::new();
  // A plain STYLEREF field returns only the referenced paragraph text. Its
  // list number is a separate result selected by \n/\r/\t/\w. Keeping the
  // visible label here makes adjacent number-only and text-only fields repeat
  // the label ("Appendix A A. Comment-Based Help" in tdf95495.docx).
  for item in inlines {
    if let super::InlineItem::Text(run) = item
      && run.dynamic_field.is_none()
      && !run.style.hidden
    {
      // Character-style metadata describes the complete formatting range
      // and is repeated on its portions. The paragraph result owns each
      // visible source portion once, including any unstyled remainder.
      text.push_str(&run.text);
    }
  }
  let text = text.trim();
  (!text.is_empty()).then(|| Arc::<str>::from(text))
}

fn fill_character_style_ref_texts(inlines: &mut [super::InlineItem]) {
  let mut index = 0;
  while index < inlines.len() {
    let Some(keys) = text_run_style_ref_keys(&inlines[index]) else {
      index += 1;
      continue;
    };
    let start = index;
    let mut text = String::new();
    let mut has_hidden_portion = false;
    while index < inlines.len()
      && text_run_style_ref_keys(&inlines[index]).is_some_and(|run_keys| run_keys == keys)
    {
      if let super::InlineItem::Text(run) = &inlines[index] {
        has_hidden_portion |= run.style.hidden;
        if !run.style.hidden {
          text.push_str(&run.text);
        }
      }
      index += 1;
    }
    let text = text.trim();
    if text.is_empty() && !has_hidden_portion {
      continue;
    }
    // Word still finds an entirely vanished character-style range and can
    // return its paragraph number, but its text result is empty. Keep that
    // candidate instead of searching through to a later visible range.
    let text = Arc::<str>::from(text);
    for item in &mut inlines[start..index] {
      if let super::InlineItem::Text(run) = item {
        run.style_ref_text = Some(text.clone());
      }
    }
  }
}

fn text_run_style_ref_keys(item: &super::InlineItem) -> Option<&[Arc<str>]> {
  let super::InlineItem::Text(run) = item else {
    return None;
  };
  (!run.style_ref_keys.is_empty() && run.dynamic_field.is_none()).then_some(&run.style_ref_keys)
}

pub(super) fn paragraph_mark_is_deleted(paragraph: &w::Paragraph) -> bool {
  paragraph
    .paragraph_properties
    .as_deref()
    .and_then(|properties| properties.paragraph_mark_run_properties.as_deref())
    .is_some_and(|properties| properties.deleted.is_some() || properties.move_from.is_some())
}

fn paragraph_requires_placeholder_run(paragraph: &w::Paragraph) -> bool {
  let Some(properties) = paragraph.paragraph_properties.as_deref() else {
    return false;
  };
  let Some(run_properties) = properties.paragraph_mark_run_properties.as_deref() else {
    return false;
  };

  super::RunProps::ParagraphMark(run_properties)
    .font_size()
    .map(|size| size.val)
    .or_else(|| {
      super::RunProps::ParagraphMark(run_properties)
        .font_size_complex_script()
        .map(|size| size.val)
    })
    .map(|size| size.to_half_points() <= 9)
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::docx::{
    FloatingImagePlacement, FloatingPaintOrder, HorizontalImageReference, ImagePlacement,
    ImageWrapMode, ImageWrapSide, ParagraphAdjust, ParagraphJustification, VerticalImageReference,
  };

  #[test]
  fn recovered_size_source_offsets_do_not_separate_arabic_joining() {
    use ooxmlsdk::sdk::SdkType;

    for (sizes, expected) in [
      (r#"<w:sz w:val="30"/>"#, Vec::new()),
      (r#"<w:sz w:val="30"/><w:sz w:val="30"/>"#, vec![2]),
    ] {
      let source = w::Paragraph::from_bytes(
        format!(
          r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:r><w:rPr><w:sz w:val="30"/></w:rPr><w:t>اب</w:t></w:r><w:r><w:rPr>{sizes}</w:rPr><w:t>جد</w:t></w:r></w:p>"#
        )
        .as_bytes(),
      )
      .unwrap();
      let mut inlines = super::super::paragraph_inlines(
        &source,
        TextStyle {
          font_size_pt: 15.0,
          right_to_left: Some(true),
          wordprocessingml_font_slots: true,
          ..Default::default()
        },
        &StylesCatalog::default(),
        &ImageCatalog::default(),
        &HyperlinkCatalog::default(),
        &CustomXmlBindings::default(),
        &mut FormWidgetIdAllocator::default(),
      );
      merge_adjacent_continuous_text_runs(&mut inlines, &mut []);
      let [super::super::InlineItem::Text(run)] = &inlines[..] else {
        panic!("equal-format Arabic source must keep one joining context");
      };
      assert_eq!(run.text, "ابجد");
      assert_eq!(complex_source_restarts(&source, &inlines), expected);
      // A field or another import adapter may have replaced visible text.
      // Source offsets must not be applied to that different stream.
      let super::super::InlineItem::Text(run) = &mut inlines[0] else {
        unreachable!();
      };
      run.text.push('ه');
      assert!(complex_source_restarts(&source, &inlines).is_empty());
    }
  }

  #[test]
  fn recovered_size_offsets_count_a_generated_note_once() {
    use ooxmlsdk::sdk::SdkType;

    let source = w::Paragraph::from_bytes(
      r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:r><w:t>اب</w:t></w:r><w:r><w:footnoteReference w:id="9"/></w:r><w:r><w:rPr><w:sz w:val="30"/><w:sz w:val="30"/></w:rPr><w:t>جد</w:t></w:r></w:p>"#.as_bytes(),
    )
    .unwrap();
    let mut inlines = super::super::paragraph_inlines(
      &source,
      TextStyle {
        font_size_pt: 15.0,
        right_to_left: Some(true),
        wordprocessingml_font_slots: true,
        ..Default::default()
      },
      &StylesCatalog::default(),
      &ImageCatalog::default(),
      &HyperlinkCatalog::default(),
      &CustomXmlBindings::default(),
      &mut FormWidgetIdAllocator::default(),
    );
    for label in ["1", "17", "101"] {
      let super::super::InlineItem::Text(mark) = &mut inlines[1] else {
        panic!("generated reference must retain its typed text owner");
      };
      mark.text = label.into();
      assert_eq!(complex_source_restarts(&source, &inlines), [3]);
    }
    let super::super::InlineItem::Text(mark) = &mut inlines[1] else {
      unreachable!();
    };
    mark.hyperlink_url = Some(super::super::note_reference_url("footnote", 8));
    assert!(complex_source_restarts(&source, &inlines).is_empty());
  }

  #[test]
  fn variable_font_bitmap_portions_follow_effective_run_revisions() {
    use ooxmlsdk::sdk::SdkType;

    let styles = StylesCatalog::default();
    let variable = TextStyle {
      font_family: Some(Arc::from("Bahnschrift Light")),
      wordprocessingml_font_slots: true,
      ..Default::default()
    };
    if !styles
      .automatic_escapement_fonts
      .is_variable_face(&variable)
    {
      return;
    }
    for (attribute, portions) in [
      ("", 2),
      (r#"w:rsidR="00000001""#, 2),
      (r#"w:rsidR="00000002""#, 3),
      (r#"w:rsidRPr="00000002""#, 3),
      (r#"w:rsidDel="00000002""#, 3),
    ] {
      let paragraph = w::Paragraph::from_bytes(format!(r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" w:rsidRDefault="00000001"><w:r><w:t>N</w:t></w:r><w:r {attribute}><w:t>umbering</w:t></w:r><w:r><w:t xml:space="preserve"> by default</w:t></w:r></w:p>"#).as_bytes()).unwrap();
      for (family, expected) in [("Bahnschrift Light", portions), ("Calibri", 2)] {
        let style = TextStyle {
          font_family: Some(Arc::from(family)),
          ..variable.clone()
        };
        let mut inlines = super::super::paragraph_inlines(
          &paragraph,
          style,
          &styles,
          &ImageCatalog::default(),
          &HyperlinkCatalog::default(),
          &CustomXmlBindings::default(),
          &mut FormWidgetIdAllocator::default(),
        );
        merge_adjacent_continuous_text_runs(&mut inlines, &mut []);
        let texts = inlines
          .iter()
          .filter_map(|item| {
            if let super::super::InlineItem::Text(run) = item {
              Some(run.text.as_str())
            } else {
              None
            }
          })
          .collect::<Vec<_>>();
        assert_eq!(texts.len(), expected, "{family}: {attribute}");
        assert_eq!(texts.concat(), "Numbering by default");
      }
    }
  }

  #[test]
  fn initial_inline_picture_character_indent_preserves_its_source_run_em() {
    use ooxmlsdk::sdk::SdkType;

    for default_size in [11.0, 16.0] {
      let mut styles = StylesCatalog::default();
      styles.doc_default_run.font_size_pt = default_size;
      for size in [6.0, 10.5, 14.0, 24.0] {
        for units in [0.0, 2.0] {
          let xml = format!(
            r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><w:pPr><w:ind w:firstLineChars="{}" w:firstLine="420"/></w:pPr><w:r><w:rPr><w:sz w:val="{}"/></w:rPr><w:drawing><wp:inline><wp:extent cx="2285365" cy="219075"/><wp:docPr id="1" name="Picture"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="1" name="Picture"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip/></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="2285365" cy="219075"/></a:xfrm></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r><w:r><w:rPr><w:sz w:val="14"/></w:rPr><w:t>LABEL</w:t></w:r></w:p>"#,
            (units * 100.0) as i32,
            (size * 2.0) as i32,
          );
          let source = w::Paragraph::from_bytes(xml.as_bytes()).expect("picture paragraph");
          let paragraph = paragraph_model(
            &source,
            &styles,
            &mut NumberingCatalog::default(),
            &ImageCatalog::default(),
            &HyperlinkCatalog::default(),
            &CustomXmlBindings::default(),
            &mut FormWidgetIdAllocator::default(),
          );
          let super::super::InlineItem::Image(image) = &paragraph.inlines[0] else {
            panic!("leading picture")
          };
          assert_eq!(image.source_run_character_indent_unit_pt, Some(size));
          assert_eq!(
            paragraph.format.first_line_character_indent_unit_pt,
            (units > 0.0).then_some(size)
          );
          assert_eq!(
            paragraph.format.character_indent_unit_pt,
            (units != 0.0).then_some(default_size)
          );
        }
      }
    }
  }

  #[test]
  fn initial_vml_shape_character_indent_preserves_its_source_run_em() {
    use ooxmlsdk::sdk::SdkType;

    for default_size in [10.0, 16.0] {
      let mut styles = StylesCatalog::default();
      styles.doc_default_run.font_size_pt = default_size;
      for drawing_size in [6.0, 24.0] {
        for following_size in [10.0, 18.0] {
          for (shape, positioning) in [
            ("line", "position:absolute;left:0"),
            ("line", ""),
            ("rect", "position:absolute;left:0"),
          ] {
            let geometry = if shape == "line" {
              format!(
                r#"<v:line id="shape" style="{positioning}" from="300pt,0pt" to="310pt,0pt"/>"#
              )
            } else {
              format!(r#"<v:rect id="shape" style="{positioning};width:10pt;height:10pt"/>"#)
            };
            let xml = format!(
              r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:v="urn:schemas-microsoft-com:vml"><w:pPr><w:ind w:firstLineChars="300" w:firstLine="600"/></w:pPr><w:r><w:rPr><w:sz w:val="{}"/></w:rPr><w:pict>{geometry}</w:pict></w:r><w:r><w:rPr><w:sz w:val="{}"/></w:rPr><w:t>XYZ</w:t></w:r></w:p>"#,
              (drawing_size * 2.0) as i32,
              (following_size * 2.0) as i32,
            );
            let source = w::Paragraph::from_bytes(xml.as_bytes()).expect("VML paragraph");
            let paragraph = paragraph_model(
              &source,
              &styles,
              &mut NumberingCatalog::default(),
              &ImageCatalog::default(),
              &HyperlinkCatalog::default(),
              &CustomXmlBindings::default(),
              &mut FormWidgetIdAllocator::default(),
            );
            assert_eq!(
              paragraph.format.first_line_character_indent_unit_pt,
              Some(drawing_size),
              "{shape}, drawing {drawing_size}, following {following_size}, default {default_size}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn balanced_spaces_follow_authored_inline_objects_and_transparent_anchors() {
    use crate::docx::InlineItem;
    use ooxmlsdk::sdk::SdkType;
    let objects = [
      (r#"<w:r><w:tab/></w:r>"#, [0, 1, 1, 2]),
      (r#"<w:r><w:endnoteRef/></w:r>"#, [0, 1, 1, 2]),
      (r#"<w:r><w:footnoteRef/></w:r>"#, [0, 1, 1, 2]),
      (
        r#"<w:r><w:footnoteReference w:id="1"/></w:r>"#,
        [0, 1, 1, 2],
      ),
      (r#"<w:r><w:t>i</w:t></w:r>"#, [0, 0, 0, 0]),
      (
        r#"<m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>"#,
        [0, 1, 1, 2],
      ),
      (
        r#"<m:oMath><m:sSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath>"#,
        [0, 1, 1, 2],
      ),
      (
        r#"<w:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><w:t>x</w:t></w:r>"#,
        [0, 0, 0, 0],
      ),
      (
        r#"<w:r><w:pict><v:rect style="width:24pt;height:24pt"/></w:pict></w:r>"#,
        [0, 1, 1, 2],
      ),
      (
        r#"<w:r><w:pict><v:rect style="position:absolute;width:24pt;height:24pt"/></w:pict></w:r>"#,
        [0, 0, 0, 2],
      ),
    ];
    for (object, expected) in objects {
      for balance in [false, true] {
        for ((before, after), count) in [("", ""), (" ", ""), ("", " "), (" ", " ")]
          .into_iter()
          .zip(expected)
        {
          let xml = format!(
            r#"<w:p xmlns:v="urn:schemas-microsoft-com:vml" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:r><w:t xml:space="preserve">Prefix{before}</w:t></w:r><w:bookmarkStart w:id="0" w:name="before"/>{object}<w:bookmarkStart w:id="1" w:name="after"/><w:r><w:t xml:space="preserve">{after}suffix</w:t></w:r></w:p>"#
          );
          let source = w::Paragraph::from_bytes(xml.as_bytes()).unwrap();
          let style = TextStyle {
            wordprocessingml_font_slots: true,
            wordprocessingml_balance_single_byte_double_byte_width: balance,
            ..Default::default()
          };
          let mut inlines = super::super::paragraph_inlines(
            &source,
            style,
            &StylesCatalog::default(),
            &ImageCatalog::default(),
            &HyperlinkCatalog::default(),
            &CustomXmlBindings::default(),
            &mut FormWidgetIdAllocator::default(),
          );
          let source_text = |items: &[InlineItem]| {
            items
              .iter()
              .filter_map(|item| match item {
                InlineItem::Text(run) => Some(run.text.as_str()),
                _ => None,
              })
              .collect::<String>()
          };
          let before = source_text(&inlines);
          resolve_balanced_space_portions(&mut inlines, &mut []);
          assert_eq!(source_text(&inlines), before);
          let balanced = inlines
            .iter()
            .filter(|item| {
              matches!(item, InlineItem::Text(run) if run.style.wordprocessingml_balanced_space_portion)
            })
            .count();
          assert_eq!(balanced, if balance { count } else { 0 }, "{object}");
        }
      }
    }
  }

  #[test]
  fn balanced_source_spaces_use_the_ambiguous_neighbors_own_font_slot() {
    use crate::docx::InlineItem;
    let run = |text: &str, hint: bool, language: &str| {
      InlineItem::Text(TextRun {
        text: text.into(),
        style: TextStyle {
          font_family: Some("Calibri".into()),
          east_asia_font_family: Some("宋体".into()),
          east_asia_language: Some(language.into()),
          wordprocessingml_font_slots: true,
          wordprocessingml_font_hint: hint
            .then_some(ooxmlsdk_fonts::WordprocessingFontTypeHint::EastAsia),
          wordprocessingml_balance_single_byte_double_byte_width: true,
          ..Default::default()
        },
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    for ch in ['“', 'Ω', '•', 'é'] {
      for language in ["en-US", "zh-CN"] {
        for hint in [false, true] {
          let qualifies = hint && (ch != 'é' || language == "zh-CN");
          for split in [false, true] {
            for before in [false, true] {
              let text = if before {
                format!("A {ch}B")
              } else {
                format!("A{ch} B")
              };
              let mut inlines = if !split {
                vec![run(&text, hint, language)]
              } else if before {
                vec![
                  run("A ", !hint, language),
                  InlineItem::BookmarkStart("edge".into()),
                  run(&format!("{ch}B"), hint, language),
                ]
              } else {
                vec![
                  run(&format!("A{ch}"), hint, language),
                  InlineItem::BookmarkStart("edge".into()),
                  run(" B", !hint, language),
                ]
              };
              resolve_balanced_space_portions(&mut inlines, &mut []);
              let actual = inlines
                .iter()
                .filter_map(|item| match item {
                  InlineItem::Text(run) => Some(run),
                  _ => None,
                })
                .collect::<Vec<_>>();
              assert_eq!(
                actual
                  .iter()
                  .map(|run| run.text.as_str())
                  .collect::<String>(),
                text
              );
              assert_eq!(
                actual
                  .iter()
                  .any(|run| run.style.wordprocessingml_balanced_space_portion),
                qualifies,
                "{ch}/{language}/{hint}/{split}/{before}"
              );
            }
          }
        }
      }
    }
  }

  #[test]
  fn balanced_source_spaces_keep_text_bookmarks_and_field_offsets() {
    use crate::docx::{InlineItem, ParagraphFieldEvent};
    let run = |text: &str| {
      InlineItem::Text(TextRun {
        text: text.into(),
        style: TextStyle {
          wordprocessingml_font_slots: true,
          wordprocessingml_balance_single_byte_double_byte_width: true,
          ..Default::default()
        },
        hyperlink_url: Some("https://example.com/".into()),
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    for (parts, expected) in [
      (vec![" A B "], vec![(" ", true), ("A B ", false)]),
      (
        vec!["15 年"],
        vec![("15", false), (" ", true), ("年", false)],
      ),
      (
        vec!["15 ", "年"],
        vec![("15", false), (" ", true), ("年", false)],
      ),
      (vec!["甲 A"], vec![("甲", false), (" ", true), ("A", false)]),
      (vec!["Ａ B"], vec![("Ａ", false), (" ", true), ("B", false)]),
      (vec!["甲\u{00a0}A"], vec![("甲\u{00a0}A", false)]),
      (
        vec!["A ", " B"],
        vec![("A", false), (" ", true), (" ", true), ("B", false)],
      ),
      (
        vec!["A", " ", "B"],
        vec![("A", false), (" ", false), ("B", false)],
      ),
      (
        vec![" ", " ", " B"],
        vec![(" ", true), (" ", true), (" ", true), ("B", false)],
      ),
      (vec!["A\n", " B"], vec![("A\n", false), (" B", false)]),
      // Word balances the first source blank after an authored tab,
      // even across a bookmark. A line break above ends that context.
      (
        vec!["A\t", " B"],
        vec![("A\t", false), (" ", true), ("B", false)],
      ),
    ] {
      for bookmarked in [false, true] {
        let original = parts.concat();
        let mut inlines = Vec::new();
        for part in &parts {
          if bookmarked {
            inlines.push(InlineItem::BookmarkStart("anchor".into()));
          }
          inlines.push(run(part));
        }
        let old_end = inlines.len();
        let mut events = vec![
          ParagraphFieldEvent::DeferredParagraphBreak {
            inline_offset: old_end,
          },
          ParagraphFieldEvent::ReferenceResultSpan {
            reference_kind: crate::docx::field_reference::Kind::Explicit,
            field_id: 7,
            bookmark_name: "target".into(),
            inline_start: 0,
            inline_end: old_end,
            merge_format: false,
            copy_text: true,
            numbering_only: false,
            separator_style: None,
          },
        ];
        resolve_balanced_space_portions(&mut inlines, &mut events);
        let actual = inlines
          .iter()
          .filter_map(|item| match item {
            InlineItem::Text(run) => {
              assert_eq!(run.hyperlink_url.as_deref(), Some("https://example.com/"));
              Some((
                run.text.as_str(),
                run.style.wordprocessingml_balanced_space_portion,
              ))
            }
            _ => None,
          })
          .collect::<Vec<_>>();
        assert_eq!(actual, expected);
        assert_eq!(
          actual.iter().map(|(text, _)| *text).collect::<String>(),
          original
        );
        assert_eq!(
          inlines
            .iter()
            .filter(|item| matches!(item, InlineItem::BookmarkStart(_)))
            .count(),
          if bookmarked { parts.len() } else { 0 }
        );
        assert!(
          matches!(events[0], ParagraphFieldEvent::DeferredParagraphBreak { inline_offset } if inline_offset == inlines.len())
        );
        assert!(
          matches!(events[1], ParagraphFieldEvent::ReferenceResultSpan { inline_start: 0, inline_end, .. } if inline_end == inlines.len())
        );
      }
    }
    // A source boundary inside an existing reference span moves with its
    // owned text; splitting a leading blank must not pull in the next run.
    let mut inlines = vec![
      run(" A"),
      InlineItem::BookmarkStart("anchor".into()),
      run("B"),
    ];
    let mut events = vec![
      ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 1 },
      ParagraphFieldEvent::ReferenceResultSpan {
        reference_kind: crate::docx::field_reference::Kind::Explicit,
        field_id: 3,
        bookmark_name: "anchor".into(),
        inline_start: 1,
        inline_end: 2,
        merge_format: false,
        copy_text: true,
        numbering_only: false,
        separator_style: None,
      },
    ];
    resolve_balanced_space_portions(&mut inlines, &mut events);
    assert!(matches!(
      events[0],
      ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 2 }
    ));
    assert!(matches!(
      events[1],
      ParagraphFieldEvent::ReferenceResultSpan {
        inline_start: 2,
        inline_end: 3,
        ..
      }
    ));
    assert!(matches!(&inlines[2], InlineItem::BookmarkStart(name) if name == "anchor"));

    let mut unbalanced = vec![run("A\t"), run(" B")];
    for item in &mut unbalanced {
      let InlineItem::Text(text) = item else {
        unreachable!()
      };
      text
        .style
        .wordprocessingml_balance_single_byte_double_byte_width = false;
    }
    resolve_balanced_space_portions(&mut unbalanced, &mut []);
    assert_eq!(unbalanced.len(), 2);
    assert!(
      matches!(&unbalanced[1], InlineItem::Text(text) if text.text == " B"
      && !text.style.wordprocessingml_balanced_space_portion)
    );

    for variant in 0..5 {
      let mut item = run(" AB");
      let InlineItem::Text(text) = &mut item else {
        unreachable!()
      };
      match variant {
        0 => {
          text
            .style
            .wordprocessingml_balance_single_byte_double_byte_width = false
        }
        1 => text.style.right_to_left = Some(true),
        2 => text.style.wordprocessingml_field_group = true,
        3 => text.preserve_text_portion = true,
        _ => {
          text.dynamic_field = Some(crate::model::DynamicFieldKind::Page {
            number_format: crate::model::FieldNumberFormat::Decimal,
          })
        }
      }
      let mut inlines = vec![item];
      let address = inlines.as_ptr();
      resolve_balanced_space_portions(&mut inlines, &mut []);
      assert_eq!(inlines.as_ptr(), address);
      let InlineItem::Text(text) = &inlines[0] else {
        unreachable!()
      };
      assert_eq!(text.text, " AB");
      assert!(!text.style.wordprocessingml_balanced_space_portion);

      // Unproved RTL/field/semantic neighbors are barriers. Their blanks
      // cannot qualify a different ordinary portion on either side.
      let mut barrier = inlines.pop().unwrap();
      let InlineItem::Text(text) = &mut barrier else {
        unreachable!()
      };
      text.text = " ".into();
      let mut inlines = vec![run("A "), barrier, run(" B")];
      resolve_balanced_space_portions(&mut inlines, &mut []);
      assert_eq!(inlines.len(), 3);
      assert!(inlines.iter().all(|item| matches!(item, InlineItem::Text(text) if !text.style.wordprocessingml_balanced_space_portion)));
    }
  }

  #[test]
  fn rtl_font_portions_preserve_source_context_and_field_boundaries() {
    use crate::docx::{InlineItem, ParagraphFieldEvent};
    use ooxmlsdk_fonts::WordprocessingFontSlot::{Ascii, ComplexScript};

    for (text, expected) in [
      ("A1", vec![("A1", ComplexScript)]),
      ("中1", vec![("中1", ComplexScript)]),
      ("1A", vec![("1A", Ascii)]),
      ("1 A", vec![("1", Ascii), (" A", ComplexScript)]),
    ] {
      let mut inlines = vec![InlineItem::Text(TextRun {
        text: text.to_owned(),
        style: TextStyle {
          font_family: Some(Arc::from("Calibri")),
          complex_font_family: Some(Arc::from("Times New Roman")),
          right_to_left: Some(true),
          wordprocessingml_font_slots: true,
          ..Default::default()
        },
        hyperlink_url: Some("https://example.com/".to_owned()),
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })];
      let mut events = vec![
        ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 1 },
        ParagraphFieldEvent::ReferenceResultSpan {
          reference_kind: crate::docx::field_reference::Kind::Explicit,
          field_id: 7,
          bookmark_name: "target".to_owned(),
          inline_start: 0,
          inline_end: 1,
          merge_format: false,
          copy_text: true,
          numbering_only: false,
          separator_style: None,
        },
      ];
      resolve_wordprocessingml_rtl_font_portions(&mut inlines, &mut events);
      assert_eq!(inlines.len(), expected.len());
      for (item, (text, slot)) in inlines.iter().zip(&expected) {
        let InlineItem::Text(run) = item else {
          panic!("literal text")
        };
        assert_eq!(run.text, *text);
        assert_eq!(run.style.wordprocessingml_resolved_font_slot, Some(*slot));
        assert_eq!(
          run.style.complex_font_family.as_deref(),
          Some("Times New Roman")
        );
        assert_eq!(run.hyperlink_url.as_deref(), Some("https://example.com/"));
        // Formatting either side of a CJK/number boundary independently
        // retains the slot selected from the complete source portion.
        for character in run.text.chars() {
          let mut buffer = [0; 4];
          let shaped = ooxmlsdk_fonts::script_direction_runs_with_options(
            character.encode_utf8(&mut buffer),
            ooxmlsdk_fonts::FontSize(11.0),
            crate::fonts::script_scan_options(&run.style, false),
          );
          assert!(
            shaped
              .iter()
              .all(|part| part.wordprocessingml_font_slot == Some(*slot))
          );
        }
      }
      assert!(
        matches!(events[0], ParagraphFieldEvent::DeferredParagraphBreak { inline_offset }
        if inline_offset == expected.len())
      );
      assert!(
        matches!(events[1], ParagraphFieldEvent::ReferenceResultSpan { inline_start: 0, inline_end, .. }
        if inline_end == expected.len())
      );
    }
  }

  #[test]
  fn identical_rtl_runs_with_cjk_metrics_share_font_selection_context() {
    use crate::docx::InlineItem;
    use ooxmlsdk_fonts::WordprocessingFontSlot::ComplexScript;

    let run = |text: &str| {
      let mut style = TextStyle {
        font_family: Some(Arc::from("Calibri")),
        complex_font_family: Some(Arc::from("Times New Roman")),
        right_to_left: Some(true),
        wordprocessingml_font_slots: true,
        ..Default::default()
      };
      apply_wordprocessingml_cjk_text_metrics(text, &mut style);
      InlineItem::Text(TextRun {
        text: text.to_owned(),
        style,
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    let mut inlines = vec![run("中"), run("1")];
    merge_adjacent_continuous_text_runs(&mut inlines, &mut []);
    resolve_wordprocessingml_rtl_font_portions(&mut inlines, &mut []);
    assert_eq!(inlines.len(), 1);
    let InlineItem::Text(run) = &inlines[0] else {
      panic!("literal text")
    };
    assert_eq!(run.text, "中1");
    assert!(run.style.wordprocessingml_cjk_line_metrics);
    assert_eq!(
      run.style.wordprocessingml_resolved_font_slot,
      Some(ComplexScript)
    );
  }

  #[test]
  fn literal_pdf_sequences_keep_native_metrics_and_field_boundaries() {
    use crate::docx::{InlineItem, ParagraphFieldEvent};
    let run = |text: &str| {
      InlineItem::Text(TextRun {
        text: text.to_owned(),
        style: TextStyle {
          complex_font_family: Some(Arc::from("Times New Roman")),
          font_size_pt: 15.0,
          complex_font_size_pt: Some(15.0),
          right_to_left: Some(true),
          wordprocessingml_font_slots: true,
          ..Default::default()
        },
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    let mut resolver = crate::fonts::FontResolver::default();
    for count in [1, 2, 6] {
      let controls = "\u{202c}".repeat(count);
      for split in [false, true] {
        let source = format!("A{controls}B");
        let mut inlines = if split {
          std::iter::once(run("A"))
            .chain((0..count).map(|_| run("\u{202c}")))
            .chain([run("B")])
            .collect()
        } else {
          vec![run(&source)]
        };
        let mut events = vec![ParagraphFieldEvent::DeferredParagraphBreak {
          inline_offset: inlines.len(),
        }];
        preserve_interior_direction_control_metrics(&mut inlines, &mut events);
        let mut joined = String::new();
        let mut width = 0.0;
        for item in &inlines {
          let InlineItem::Text(run) = item else {
            unreachable!()
          };
          joined.push_str(&run.text);
          if run.style.wordprocessing_nominal_control_metrics {
            let shaped = resolver.shape_text_runs(&run.text, &run.style).unwrap();
            width += shaped
              .iter()
              .flat_map(|run| run.glyphs.iter())
              .map(|glyph| glyph.x_advance_pt)
              .sum::<f32>();
          }
        }
        assert_eq!(joined, source);
        // Actual Word GetGlyphPlacements: TNR U+202C=1536/2048 em.
        let expected = if count >= 2 {
          count as f32 * 11.25
        } else {
          0.0
        };
        assert!(
          (width - expected).abs() < 0.0001,
          "{count} {split}: {width}"
        );
        assert!(
          matches!(events[0], ParagraphFieldEvent::DeferredParagraphBreak {
          inline_offset
        } if inline_offset == inlines.len())
        );
      }
    }
    for count in [1, 2, 6] {
      let controls = "\u{202c}".repeat(count);
      let mut item = run(&format!("A{controls}B"));
      let InlineItem::Text(text) = &mut item else {
        unreachable!()
      };
      text.style.wordprocessing_bidi_scopes =
        Some(Arc::from(vec![crate::model::WordprocessingBidiScope {
          id: 1,
          right_to_left: true,
          override_direction: false,
        }]));
      let mut inlines = vec![item];
      preserve_interior_direction_control_metrics(&mut inlines, &mut []);
      let InlineItem::Text(last) = inlines.last().unwrap() else {
        unreachable!()
      };
      assert_eq!(last.text, "B");
      assert_eq!(
        last.style.wordprocessing_bidi_prefix.as_deref(),
        Some(controls.as_str())
      );
    }
    for surrounding in [false, true] {
      for control in [false, true] {
        let mut inlines = vec![run("AAA"), run("\u{202c}\u{202c}"), run("BBB")];
        for (index, item) in inlines.iter_mut().enumerate() {
          let InlineItem::Text(text) = item else {
            unreachable!()
          };
          text.style.right_to_left = Some(if index == 1 { control } else { surrounding });
        }
        preserve_interior_direction_control_metrics(&mut inlines, &mut []);
        let InlineItem::Text(text) = &inlines[1] else {
          unreachable!()
        };
        assert_eq!(text.style.wordprocessing_nominal_control_metrics, control);
      }
    }
    for (family, advance) in [
      ("Traditional Arabic", 45.0),
      ("Times New Roman", 67.5),
      ("Arial", 0.0),
    ] {
      let mut item = run("\u{202c}\u{202c}\u{202c}\u{202c}\u{202c}\u{202c}");
      let InlineItem::Text(text) = &mut item else {
        unreachable!()
      };
      text.style.complex_font_family = Some(Arc::from(family));
      text.style.wordprocessing_nominal_control_metrics = true;
      let shaped = resolver.shape_text_runs(&text.text, &text.style).unwrap();
      let width = shaped.iter().map(|run| run.advance_pt).sum::<f32>();
      assert!((width - advance).abs() < 0.0001, "{family}: {width}");
      // A covered zero-advance glyph is authoritative; fallback applies only
      // when the authored face has no cmap entry for the nominal control.
      text.style.wordprocessing_nominal_control_metrics = false;
      let hidden = resolver.shape_text_runs(&text.text, &text.style).unwrap();
      assert_eq!(hidden.iter().map(|run| run.advance_pt).sum::<f32>(), 0.0);
    }
    for source in [
      "\u{202c}\u{202c}AB",
      "AB\u{202c}\u{202c}",
      "A\u{202a}\u{202a}B",
      "A\u{202b}\u{202b}B",
      "A\u{202d}\u{202d}B",
      "A\u{202e}\u{202e}B",
      "A\u{200e}\u{200e}B",
      "A\u{202c}B",
    ] {
      let mut inlines = vec![run(source)];
      preserve_interior_direction_control_metrics(&mut inlines, &mut []);
      assert!(
        inlines
          .iter()
          .all(|item| matches!(item, InlineItem::Text(run)
        if !run.style.wordprocessing_nominal_control_metrics)),
        "{source:?}"
      );
    }
  }

  #[test]
  fn scoped_pdf_inheritance_distinguishes_rtl_and_ltr_property_regions() {
    use crate::docx::InlineItem;
    let scope = Arc::from(vec![crate::model::WordprocessingBidiScope {
      id: 1,
      right_to_left: false,
      override_direction: false,
    }]);
    for control_rtl in [false, true] {
      let mut inlines = [
        ("أول", true),
        (" ", false),
        ("\u{202c}", control_rtl),
        ("ثاني (", true),
        ("Latin", false),
        (") ثالث", true),
      ]
      .into_iter()
      .map(|(text, rtl)| {
        InlineItem::Text(TextRun {
          text: text.to_owned(),
          style: TextStyle {
            right_to_left: Some(rtl),
            wordprocessing_bidi_scopes: Some(Arc::clone(&scope)),
            ..Default::default()
          },
          hyperlink_url: None,
          dynamic_field: None,
          style_ref_keys: Vec::new(),
          style_ref_text: None,
          style_ref_numbering_text: None,
          preserve_text_portion: false,
        })
      })
      .collect::<Vec<_>>();
      preserve_interior_direction_control_metrics(&mut inlines, &mut []);
      inherit_scoped_rtl_controls(&mut inlines);
      for item in &inlines[3..] {
        let InlineItem::Text(run) = item else {
          unreachable!()
        };
        assert_eq!(
          run.style.wordprocessing_bidi_prefix.as_deref(),
          control_rtl.then_some("\u{202c}"),
          "{}",
          run.text
        );
      }
    }
  }

  #[test]
  fn scoped_tab_closes_inherited_embedding_without_losing_text_or_field_offsets() {
    use crate::docx::{InlineItem, ParagraphFieldEvent};
    for rtl in [false, true] {
      for direction in [false, true] {
        let mut inlines = vec![InlineItem::Text(TextRun {
          text: "أول\tثاني".into(),
          style: TextStyle {
            right_to_left: Some(rtl),
            wordprocessing_bidi_scopes: Some(Arc::from(vec![
              crate::model::WordprocessingBidiScope {
                id: 1,
                right_to_left: direction,
                override_direction: false,
              },
            ])),
            ..Default::default()
          },
          hyperlink_url: None,
          dynamic_field: None,
          style_ref_keys: Vec::new(),
          style_ref_text: None,
          style_ref_numbering_text: None,
          preserve_text_portion: false,
        })];
        let mut events = vec![ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 1 }];
        preserve_interior_direction_control_metrics(&mut inlines, &mut events);
        inherit_scoped_rtl_controls(&mut inlines);
        let texts = inlines
          .iter()
          .map(|item| {
            let InlineItem::Text(text) = item else {
              unreachable!()
            };
            text
          })
          .collect::<Vec<_>>();
        assert_eq!(
          texts
            .iter()
            .map(|run| run.text.as_str())
            .collect::<Vec<_>>(),
          ["أول", "\t", "ثاني"]
        );
        assert_eq!(texts[0].style.wordprocessing_bidi_prefix, None);
        assert_eq!(
          texts[2].style.wordprocessing_bidi_prefix.as_deref(),
          Some("\u{202c}")
        );
        assert!(matches!(
          events[0],
          ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 3 }
        ));
      }
    }
  }

  #[test]
  fn arabic_leading_marks_keep_color_context_and_language_boundaries() {
    use crate::docx::InlineItem;

    let run = |text: &str, language: &str, size: f32| {
      InlineItem::Text(TextRun {
        text: text.to_string(),
        style: TextStyle {
          complex_font_family: Some(Arc::from("Traditional Arabic")),
          complex_font_size_pt: Some(size),
          right_to_left: Some(true),
          bidi_language: Some(Arc::from(language)),
          ..Default::default()
        },
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    for (text, language, size, attached) in [
      ("َ", "ar-EG", 15.0, true),
      ("َ", "ar-JO", 15.0, false),
      ("َ", "ar-EG", 18.0, false),
      ("َي", "ar-JO", 15.0, true),
      ("َي", "ar-EG", 18.0, false),
    ] {
      let mut inlines = vec![run("هدف", "ar-EG", 15.0), run(text, language, size)];
      let InlineItem::Text(mark) = &mut inlines[1] else {
        unreachable!()
      };
      mark.style.color = crate::model::RgbColor { r: 255, g: 0, b: 0 };
      attach_arabic_leading_mark_context(&mut inlines);
      let InlineItem::Text(mark) = &inlines[1] else {
        unreachable!()
      };
      assert_eq!(
        mark.style.shaping_context.is_some(),
        attached,
        "{text} {language} {size}"
      );
      if let Some(context) = &mark.style.shaping_context {
        assert_eq!(&*context.before, "هدف");
        assert!(context.leading_marks_only);
      }
    }
    let mut inlines = vec![run("Latin", "ar-EG", 15.0), run("َ", "ar-EG", 15.0)];
    attach_arabic_leading_mark_context(&mut inlines);
    let InlineItem::Text(mark) = &inlines[1] else {
      unreachable!()
    };
    assert!(mark.style.shaping_context.is_none());
  }

  #[test]
  fn rtl_arabic_region_changes_keep_ligatures_and_independent_marks() {
    use crate::docx::InlineItem;

    let run = |text: &str, language: &str| {
      InlineItem::Text(TextRun {
        text: text.to_owned(),
        style: TextStyle {
          complex_font_family: Some(Arc::from("Traditional Arabic")),
          complex_font_size_pt: Some(15.0),
          right_to_left: Some(true),
          resolved_bidi_level: Some(1),
          wordprocessingml_font_slots: true,
          bidi_language: Some(Arc::from(language)),
          ..Default::default()
        },
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    let mut resolver = crate::fonts::FontResolver::default();
    // Actual Office controls retain these ligatures under each Arabic
    // region, while a separately tagged marks-only run keeps two circles.
    for language in ["ar-JO", "ar-EG", "ar-MA"] {
      for (left, right, native) in [
        ("ب", "القضاء", [160, 418, 468, 492, 499, 682].as_slice()),
        ("ب", "َي", [200, 314].as_slice()),
      ] {
        let mut inlines = vec![run(left, "ar-SA"), run(right, language)];
        merge_adjacent_continuous_text_runs(&mut inlines, &mut []);
        assert_eq!(inlines.len(), 1, "{language} {left} {right}");
        let InlineItem::Text(joined) = &inlines[0] else {
          unreachable!()
        };
        let shaped = resolver
          .shape_text_runs(&joined.text, &joined.style)
          .unwrap();
        let glyphs = shaped
          .iter()
          .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.glyph_id))
          .collect::<Vec<_>>();
        assert_eq!(glyphs, native, "{language} {left} {right}");
      }
      let mut inlines = vec![run("ب", "ar-SA"), run("ِّ", language), run("م", "ar-SA")];
      merge_adjacent_continuous_text_runs(&mut inlines, &mut []);
      attach_arabic_leading_mark_context(&mut inlines);
      assert_eq!(inlines.len(), 3);
      let InlineItem::Text(mark) = &inlines[1] else {
        unreachable!()
      };
      assert!(mark.style.shaping_context.is_none());
      let shaped = resolver.shape_text_runs(&mark.text, &mark.style).unwrap();
      assert_eq!(
        shaped
          .iter()
          .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.glyph_id))
          .collect::<Vec<_>>(),
        [202, 588, 203, 588]
      );
    }
    for language in ["fa-IR", "en-GB"] {
      let mut inlines = vec![run("ب", "ar-SA"), run("القضاء 12/34", language)];
      merge_adjacent_continuous_text_runs(&mut inlines, &mut []);
      assert_eq!(inlines.len(), 2, "{language}");
      let InlineItem::Text(right) = &inlines[1] else {
        unreachable!()
      };
      assert_eq!(right.style.bidi_language.as_deref(), Some(language));
    }
    // Native three-portion controls pin both the final language owner and
    // the distinction between a marks-only run and one followed by a base.
    for (parts, count, native) in [
      (
        [("ب", "ar-SA"), ("ا", "ar-JO"), ("َ", "ar-JO")],
        1,
        [200, 682].as_slice(),
      ),
      (
        [("ب", "ar-SA"), ("ا", "ar-JO"), ("َ", "ar-SA")],
        2,
        [682, 200, 588].as_slice(),
      ),
      (
        [("ب", "ar-SA"), ("ِّ", "ar-JO"), ("م", "ar-JO")],
        1,
        [202, 203, 312].as_slice(),
      ),
      (
        [("ب", "ar-SA"), ("ِّ", "ar-JO"), ("م", "ar-EG")],
        3,
        [167, 202, 588, 203, 588, 191].as_slice(),
      ),
    ] {
      let mut inlines = parts.map(|(text, language)| run(text, language)).to_vec();
      merge_adjacent_continuous_text_runs(&mut inlines, &mut []);
      attach_arabic_leading_mark_context(&mut inlines);
      assert_eq!(inlines.len(), count, "{parts:?}");
      let mut glyphs = Vec::new();
      for inline in &inlines {
        let InlineItem::Text(run) = inline else {
          unreachable!()
        };
        glyphs.extend(
          resolver
            .shape_text_runs(&run.text, &run.style)
            .unwrap()
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.glyph_id)),
        );
      }
      assert_eq!(glyphs, native, "{parts:?}");
    }
  }

  #[test]
  fn rtl_foreign_region_whitespace_keeps_native_space_advances() {
    use crate::docx::InlineItem;

    let run = |text: &str, language: &str| {
      InlineItem::Text(TextRun {
        text: text.to_owned(),
        style: TextStyle {
          complex_font_family: Some(Arc::from("Traditional Arabic")),
          complex_font_size_pt: Some(15.0),
          right_to_left: Some(true),
          resolved_bidi_level: Some(1),
          wordprocessingml_font_slots: true,
          bidi_language: Some(Arc::from(language)),
          horizontal_scale: Some(1.03),
          wordprocessing_font_width_percent: Some(103),
          wordprocessing_legacy_font_measurement: Some(true),
          wordprocessing_kashida: Some(Arc::new(crate::common::WordprocessingKashida {
            retain_trailing_blank: false,
            unshaped_blanks: false,
            glyph_advances: Vec::new(),
            font_width_percent: 103,
            space_expansions: Vec::new(),
          })),
          ..Default::default()
        },
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    let mut metrics = crate::text_metrics::TextMetrics::new();
    for language in ["ar-EG", "ar-JO", "ar-SA", "ar-MA", "en-GB"] {
      for blank in [" ", "  ", "\u{00a0}", "\u{202f}"] {
        let mut inlines = vec![
          run("هيمنةً", "ar-EG"),
          run(blank, language),
          run("كبيرةً", "ar-EG"),
        ];
        merge_adjacent_continuous_text_runs(&mut inlines, &mut []);
        let count = if language == "ar-EG" { 1 } else { 3 };
        assert_eq!(inlines.len(), count, "{language} {blank:?}");
        if !matches!(blank, " " | "\u{202f}") || (blank == "\u{202f}" && count == 1) {
          continue;
        }
        let InlineItem::Text(text) = &inlines[if count == 1 { 0 } else { 1 }] else {
          unreachable!()
        };
        let shaped = metrics.shape_text(&text.text, &text.style).unwrap();
        let space = if blank == " " {
          shaped.glyphs.iter().find(|glyph| glyph.glyph_id == 3)
        } else {
          // The native XPS font is Times New Roman; its U+202F maps to
          // glyph3031 and keeps a twenty-six-pixel advance on this grid.
          shaped.glyphs.iter().find(|glyph| glyph.glyph_id == 3031)
        }
        .unwrap();
        // Native exact-source controls: the same-region marked-word context
        // realizes a twelve-pixel space, while the independent blank retains
        // its thirty-one-pixel natural width before justification.
        let expected = if blank == "\u{202f}" {
          26
        } else if count == 1 {
          12
        } else {
          31
        };
        assert_eq!(
          (space.x_advance_em * space.font_size_pt / 0.12).round() as i32,
          expected,
          "{language}"
        );
      }
    }
  }

  #[test]
  fn rtl_run_compaction_keeps_field_spans_and_deferred_breaks_at_their_text() {
    use crate::docx::{InlineItem, ParagraphFieldEvent};
    let run = |text: &str| {
      InlineItem::Text(TextRun {
        text: text.to_string(),
        style: TextStyle {
          right_to_left: Some(true),
          ..Default::default()
        },
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    let mut inlines = vec![run("کتاب‌های"), run("ی"), run("آن"), run("‌ها"), run("پس")];
    let mut events = vec![
      ParagraphFieldEvent::ReferenceResultSpan {
        reference_kind: crate::docx::field_reference::Kind::Explicit,
        field_id: 1,
        bookmark_name: "target".into(),
        inline_start: 2,
        inline_end: 4,
        merge_format: false,
        copy_text: true,
        numbering_only: false,
        separator_style: None,
      },
      ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 4 },
    ];
    merge_adjacent_continuous_text_runs(&mut inlines, &mut events);
    let texts = inlines
      .iter()
      .map(|inline| match inline {
        InlineItem::Text(run) => run.text.as_str(),
        _ => unreachable!(),
      })
      .collect::<Vec<_>>();
    assert_eq!(texts, ["کتاب‌هایی", "آن‌ها", "پس"]);
    assert!(matches!(
      events[0],
      ParagraphFieldEvent::ReferenceResultSpan {
        inline_start: 1,
        inline_end: 2,
        ..
      }
    ));
    assert_eq!(
      events[1],
      ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 2 }
    );

    let mut styled = vec![run("کتاب‌های"), run("ی")];
    let InlineItem::Text(second) = &mut styled[1] else {
      unreachable!()
    };
    second.style.bold = true;
    merge_adjacent_continuous_text_runs(&mut styled, &mut []);
    assert_eq!(styled.len(), 2);

    let mut hinted = vec![run("کر"), run("ی"), run("م")];
    for (inline, hint) in hinted.iter_mut().zip([
      ooxmlsdk_fonts::WordprocessingFontTypeHint::EastAsia,
      ooxmlsdk_fonts::WordprocessingFontTypeHint::ComplexScript,
      ooxmlsdk_fonts::WordprocessingFontTypeHint::Default,
    ]) {
      let InlineItem::Text(run) = inline else {
        unreachable!()
      };
      run.style.wordprocessingml_font_hint = Some(hint);
    }
    merge_adjacent_continuous_text_runs(&mut hinted, &mut []);
    assert_eq!(hinted.len(), 1);
    let InlineItem::Text(joined) = &hinted[0] else {
      unreachable!()
    };
    assert_eq!(joined.text, "کریم");
  }

  #[test]
  fn adjacent_punctuation_compaction_preserves_field_and_formatting_boundaries() {
    use crate::docx::{InlineItem, ParagraphFieldEvent};
    let run = |text: &str| {
      InlineItem::Text(TextRun {
        text: text.into(),
        style: TextStyle {
          font_family: Some("ＭＳ 明朝".into()),
          east_asia_font_family: Some("ＭＳ 明朝".into()),
          font_size_pt: 12.0,
          wordprocessingml_font_slots: true,
          wordprocessingml_punctuation_spacing: true,
          ..TextStyle::default()
        },
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    let mut plain = vec![run("漢。"), run("（漢")];
    let InlineItem::Text(second) = &mut plain[1] else {
      unreachable!()
    };
    second.style.wordprocessingml_cjk_line_metrics = true;
    merge_adjacent_continuous_text_runs(&mut plain, &mut []);
    assert_eq!(plain.len(), 1);
    let InlineItem::Text(joined) = &plain[0] else {
      unreachable!()
    };
    assert_eq!(joined.text, "漢。（漢");
    assert!(joined.style.wordprocessingml_cjk_line_metrics);
    // Native split and unsplit12pt controls have the same42pt logical width.
    let mut metrics = crate::text_metrics::TextMetrics::new();
    assert!((metrics.measure_text(&joined.text, &joined.style) - 42.0).abs() < 0.001);
    let mut styled = vec![run("漢。"), run("（漢")];
    let InlineItem::Text(second) = &mut styled[1] else {
      unreachable!()
    };
    second.style.bold = true;
    merge_adjacent_continuous_text_runs(&mut styled, &mut []);
    assert_eq!(styled.len(), 2);
    resolve_cross_run_punctuation(&mut styled, &mut []);
    let [
      InlineItem::Text(prefix),
      InlineItem::Text(stop),
      InlineItem::Text(following),
    ] = styled.as_slice()
    else {
      panic!("expected a separately formatted punctuation pair")
    };
    assert_eq!(
      (&*prefix.text, &*stop.text, &*following.text),
      ("漢", "。", "（漢")
    );
    assert_eq!(stop.style.wordprocessing_paired_punctuation_em, 0.5);
    assert!(!stop.style.bold && following.style.bold);
    let mut fields = vec![run("漢。"), run("（漢")];
    let mut events = [ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 1 }];
    merge_adjacent_continuous_text_runs(&mut fields, &mut events);
    resolve_cross_run_punctuation(&mut fields, &mut events);
    assert_eq!(fields.len(), 2);
    assert!(matches!(
      events[0],
      ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 1 }
    ));
  }

  #[test]
  fn latin_word_compaction_preserves_field_and_formatting_boundaries() {
    use crate::docx::{InlineItem, ParagraphFieldEvent};
    let run = |text: &str| {
      InlineItem::Text(TextRun {
        text: text.to_string(),
        style: TextStyle::default(),
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    let texts = |inlines: &[InlineItem]| {
      inlines
        .iter()
        .map(|inline| match inline {
          InlineItem::Text(run) => run.text.clone(),
          _ => unreachable!(),
        })
        .collect::<Vec<_>>()
    };
    let mut field_inlines = vec![run("Associate WID F"), run("o"), run("cal Point")];
    let mut events = vec![ParagraphFieldEvent::ReferenceResultSpan {
      reference_kind: crate::docx::field_reference::Kind::Explicit,
      field_id: 1,
      bookmark_name: "target".into(),
      inline_start: 2,
      inline_end: 3,
      merge_format: false,
      copy_text: true,
      numbering_only: false,
      separator_style: None,
    }];
    merge_adjacent_continuous_text_runs(&mut field_inlines, &mut events);
    assert_eq!(texts(&field_inlines), ["Associate WID Fo", "cal Point"]);
    assert!(matches!(
      events[0],
      ParagraphFieldEvent::ReferenceResultSpan {
        inline_start: 1,
        inline_end: 2,
        ..
      }
    ));

    for preserve_portion in [false, true] {
      let mut styled = vec![run("Associate WID F"), run("o"), run("cal Point")];
      let InlineItem::Text(second) = &mut styled[1] else {
        unreachable!()
      };
      if preserve_portion {
        second.preserve_text_portion = true;
      } else {
        second.style.bold = true;
      }
      merge_adjacent_continuous_text_runs(&mut styled, &mut []);
      assert_eq!(texts(&styled), ["Associate WID F", "o", "cal Point"]);
    }

    let mut separate_words = vec![run("Focal "), run("Point")];
    merge_adjacent_continuous_text_runs(&mut separate_words, &mut []);
    assert_eq!(texts(&separate_words), ["Focal ", "Point"]);
  }

  #[test]
  fn split_underscore_form_line_is_one_continuous_text_portion() {
    use crate::docx::{InlineItem, ParagraphFieldEvent};
    let run = |text: &str| {
      InlineItem::Text(TextRun {
        text: text.to_string(),
        style: TextStyle::default(),
        hyperlink_url: None,
        dynamic_field: None,
        style_ref_keys: Vec::new(),
        style_ref_text: None,
        style_ref_numbering_text: None,
        preserve_text_portion: false,
      })
    };
    let mut inlines = vec![
      run("label ____________________________"),
      run("_____"),
      run("_________________________________________________, next"),
    ];
    merge_adjacent_continuous_text_runs(&mut inlines, &mut []);
    assert_eq!(inlines.len(), 1);
    let InlineItem::Text(joined) = &inlines[0] else {
      unreachable!()
    };
    assert!(joined.text.contains(&"_".repeat(82)));

    let mut field_inlines = vec![run("____"), run("____")];
    let mut events = vec![ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 1 }];
    merge_adjacent_continuous_text_runs(&mut field_inlines, &mut events);
    assert_eq!(field_inlines.len(), 2);
    assert!(matches!(
      events[0],
      ParagraphFieldEvent::DeferredParagraphBreak { inline_offset: 1 }
    ));
  }

  #[test]
  fn cjk_text_metrics_require_a_visible_east_asian_script() {
    let style = TextStyle::default();
    for text in ["預期結果", "かな", "カナ", "결과", "ㄅㄆㄇ"] {
      assert!(wordprocessingml_cjk_text_metrics(text, &style), "{text}");
    }
    for text in ["Expected Result", "نتيجةمتوقعة", "（）"] {
      assert!(!wordprocessingml_cjk_text_metrics(text, &style), "{text}");
    }

    let generated_resource = TextStyle {
      line_height_override_pt: Some(16.32),
      ..Default::default()
    };
    assert!(!wordprocessingml_cjk_text_metrics(
      "错误!使用资源",
      &generated_resource
    ));
  }

  #[test]
  fn paragraph_style_ref_text_excludes_the_separate_list_label() {
    let inlines = [super::super::InlineItem::Text(TextRun {
      text: "Comment-Based Help".to_string(),
      style: TextStyle::default(),
      hyperlink_url: None,
      dynamic_field: None,
      style_ref_keys: Vec::new(),
      style_ref_text: None,
      style_ref_numbering_text: None,
      preserve_text_portion: false,
    })];

    // The caller retains "A. " in Paragraph::list_label and exposes its
    // numbering-only STYLEREF value through style_ref_numbering_text.
    assert_eq!(
      paragraph_style_ref_text(&inlines).as_deref(),
      Some("Comment-Based Help")
    );
  }

  #[test]
  fn proportional_auto_line_spacing_keeps_windows_baseline_metrics() {
    for line_units in [276.0, 360.0] {
      let format = ParagraphFormat {
        line_height_rule: LineHeightRule::Auto,
        line_height_pt: Some(line_units / units::WORD_LINE_HEIGHT_UNITS_PER_LINE),
        ..Default::default()
      };

      assert!(paragraph_uses_windows_font_metrics(&format, true));
      assert!(!paragraph_uses_windows_font_metrics(&format, false));

      let justified = ParagraphFormat {
        justification: ParagraphJustification {
          adjust: ParagraphAdjust::Block,
          ..Default::default()
        },
        justification_set: true,
        ..format
      };
      assert!(paragraph_uses_windows_font_metrics(&justified, true));
      assert!(!paragraph_uses_windows_font_metrics(&justified, false));
    }
  }

  #[test]
  fn only_inline_drawings_participate_in_host_line_metrics() {
    assert!(ImagePlacement::Inline.participates_in_host_line_metrics());

    let floating = ImagePlacement::Floating(FloatingImagePlacement {
      horizontal_relative_to: HorizontalImageReference::Margin,
      vertical_relative_to: VerticalImageReference::Paragraph,
      horizontal_alignment: None,
      vertical_alignment: None,
      alignment_extent: None,
      group_child_offset_x_pt: 0.0,
      group_child_offset_y_pt: 0.0,
      horizontal_offset_pt: 0.0,
      vertical_offset_pt: 0.0,
      horizontal_offset_pct: None,
      vertical_offset_pct: None,
      wrap: ImageWrapMode::None,
      wrap_side: ImageWrapSide::BothSides,
      behind_text: true,
      layout_in_cell: true,
      layout_in_cell_forced: false,
      allow_overlap: true,
      paint_order: FloatingPaintOrder::UNSPECIFIED,
      relative_width_to: None,
      relative_width_pct: None,
      relative_height_to: None,
      relative_height_pct: None,
      margin_top_pt: 0.0,
      margin_right_pt: 0.0,
      margin_bottom_pt: 0.0,
      margin_left_pt: 0.0,
    });
    assert!(!floating.participates_in_host_line_metrics());
  }

  #[test]
  fn non_proportional_line_spacing_keeps_windows_baseline_metrics() {
    for (line_height_rule, line_height_pt) in [
      (LineHeightRule::Auto, None),
      (LineHeightRule::Auto, Some(0.9)),
      (LineHeightRule::Auto, Some(1.0)),
      (
        LineHeightRule::Auto,
        Some(259.0 / units::WORD_LINE_HEIGHT_UNITS_PER_LINE),
      ),
      (LineHeightRule::AtLeast, Some(18.0)),
      (LineHeightRule::Exact, Some(18.0)),
    ] {
      let format = ParagraphFormat {
        line_height_rule,
        line_height_pt,
        ..Default::default()
      };

      assert!(paragraph_uses_windows_font_metrics(&format, false));
    }
  }
}
