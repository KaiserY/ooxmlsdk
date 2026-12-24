//! Preserve a completed Word line's source geometry until fixed-output paint.
use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct FixedShapeStory {
  pub bottom_pt: f32,
  pub last_paragraph: bool,
  pub source_frame: bool,
  pub grouped_extent: Option<[f64; 2]>,
}

pub(super) struct Placement {
  pub frame_width_pt: f64,
  pub cell_baseline_reference_pt: Option<f32>,
  pub closing_shape_bottom_pt: Option<f32>,
  pub y: f32,
  pub height: f32,
  pub before: f32,
  pub after: f32,
  pub border_before: f32,
  pub border_after: f32,
  pub text_extents: WordLineTextExtents,
}

#[derive(Debug, PartialEq)]
struct LineBox {
  height: f32,
  below: f32,
  before: f32,
  after: f32,
}

impl LineBox {
  fn paint_metrics(
    &self,
    frame_width_pt: f64,
    frame_origin_offset_x_pt: f64,
    bottom_offset_pt: f32,
  ) -> common::WordprocessingLineMetrics {
    common::WordprocessingLineMetrics {
      frame_origin_offset_x_pt,
      frame_width_pt,
      alignment: None,
      bottom_offset_pt,
      height_pt: self.height,
      baseline_from_bottom_pt: self.below,
      spacing_before_pt: self.before,
      spacing_after_pt: self.after,
    }
  }

  fn baseline(&self, placement: &Placement, bottom: f32) -> f32 {
    let metrics = self.paint_metrics(placement.frame_width_pt, 0.0, bottom - placement.y);
    common::wordprocessing_device::line_baseline(metrics, placement.y)
      .unwrap_or(bottom - self.below)
  }

  fn with_borders(self, before: f32, after: f32) -> Option<Self> {
    if before == 0.0 && after == 0.0 {
      return Some(self);
    }
    // Word converts each BRC reserve before adding it to the line's ideal
    // components. Native single/double/shadow, paragraph margins and Exact/
    // Auto controls all retain these complete inputs to the shared balancer.
    let before = word_fixed_output_reference_units(before)?;
    let after = word_fixed_output_reference_units(after)?;
    let add = |points, extra| {
      let units = word_fixed_output_reference_units(points)?.checked_add(extra)?;
      (units <= i64::from(i32::MAX)).then_some(units as f32 / 4096.0)
    };
    Some(Self {
      height: add(self.height, before.checked_add(after)?)?,
      below: add(self.below, after)?,
      before: add(self.before, before)?,
      after: add(self.after, after)?,
    })
  }

  fn exact(height: f32, before: f32, after: f32) -> Option<Self> {
    // Native Exact-line inputs retain independently converted components.
    // For example, 11.15pt + .15pt is 45670 + 614 ideal units, not the
    // rounded conversion of their sum (46285). The fixed baseline leaves
    // one fifth of the authored line below it, independent of the font.
    let height = word_fixed_output_reference_units(height)?;
    let before = word_fixed_output_reference_units(before)?;
    let after = word_fixed_output_reference_units(after)?;
    // Word truncates this fixed-line fraction in ideal units, before the
    // separately converted lower paragraph space. Native plain/numbered
    // 18pt controls retain14745 below, rather than rounding it to14746.
    let below = (height / 5).checked_add(after)?;
    let complete = height.checked_add(before)?.checked_add(after)?;
    if height == 0 || complete > i64::from(i32::MAX) {
      return None;
    }
    let points = |units: i64| units as f32 / 4096.0;
    Some(Self {
      height: points(complete),
      below: points(below),
      before: points(before),
      after: points(after),
    })
  }
}

pub(super) struct CellLineFrame {
  pub top: f32,
  pub height: f32,
  pub upper: f32,
  pub lower: f32,
  pub lower_border: f32,
}

/// Preserve a whole single-line cell's independently converted source box.
/// Flow keeps its existing cursor; this endpoint belongs only to paint.
pub(super) fn cell_line_bottom(
  cell: &TableCell,
  measured_height: f32,
  frame: CellLineFrame,
) -> Option<f32> {
  let [Block::Paragraph(paragraph)] = cell.blocks.as_slice() else {
    return None;
  };
  let format = &paragraph.format;
  if !matches!(format.line_height_rule, LineHeightRule::Exact)
    || format.vertical_text_flow.is_some()
    || format
      .spacing_before_lines
      .is_some_and(|value| value != 0.0)
    || format.spacing_after_lines.is_some_and(|value| value != 0.0)
    || format.spacing_before_auto == Some(true)
    || format.spacing_after_auto == Some(true)
    || paragraph.list_label_image.is_some()
    || paragraph
      .inlines
      .iter()
      .any(|inline| matches!(inline, InlineItem::PageBreak))
    || !paragraph
      .inlines
      .iter()
      .all(InlineItem::leaves_host_line_metrics_text_owned)
  {
    return None;
  }
  let height = format.line_height_pt?;
  let expected_height = cell.margins.top_pt
    + format.spacing_before_pt
    + height
    + format.spacing_after_pt
    + cell.margins.bottom_pt;
  // The measurement must describe exactly one authored text box. Admit only
  // f32 accumulation error, not an extra line, border, object or grid reserve.
  let error = f32::EPSILON * measured_height.abs().max(expected_height.abs()).max(1.0) * 8.0;
  if !measured_height.is_finite() || (measured_height - expected_height).abs() > error {
    return None;
  }
  let line = LineBox::exact(height, format.spacing_before_pt, format.spacing_after_pt)?;
  let units = |points| {
    word_fixed_output_reference_units(points).filter(|value| *value <= i64::from(i32::MAX))
  };
  let line_height = units(line.height)?;
  let top = units(frame.top)?;
  let upper = units(frame.upper)?;
  let lower = units(frame.lower)?;
  let available = units(frame.height)? - upper - lower;
  // Native fixed-cell controls retain the integer half of the available
  // source space. Rounding a floating half can move the complete bottom by
  // one ideal unit, enough to cross a later 600-DPI half-pixel boundary.
  let offset = match cell.vertical_alignment {
    TableCellVerticalAlignment::Top => 0,
    TableCellVerticalAlignment::Center => {
      (available - units(frame.lower_border)? - line_height).max(0) / 2
    }
    TableCellVerticalAlignment::Bottom => (available - line_height).max(0),
  };
  let bottom = top
    .checked_add(upper)?
    .checked_add(offset)?
    .checked_add(line_height)?;
  (bottom <= i64::from(i32::MAX)).then_some(bottom as f32 / 4096.0)
}

fn bind_text_metrics(
  items: &mut [PageItem],
  flow: FlowContext,
  placement: &Placement,
  bottom: f32,
  line: &LineBox,
) {
  for item in items {
    if let PageItem::Line(rule) = item
      && let LineItemKind::LegacyEquationRule {
        y1_from_baseline_pt,
        y2_from_baseline_pt,
      } = rule.kind
    {
      let baseline = line.baseline(placement, bottom);
      // Minimum-height and mixed-size alignment can already have moved a
      // provisional graphic independently of its text. Keep the equation's
      // relative ordinates until this completed common baseline is known.
      rule.y1_pt = baseline + y1_from_baseline_pt;
      rule.y2_pt = baseline + y2_from_baseline_pt;
      rule.kind = LineItemKind::Stroke;
      continue;
    }
    if let PageItem::LegacyFormCheckBox(control) = item
      && control.table_cell_resolved_baseline
      && placement.cell_baseline_reference_pt.is_some()
    {
      // The square follows the completed line's common baseline. Preserve
      // the line origin for its full-height highlight.
      let baseline = line.baseline(placement, bottom);
      control.line_top_offset_pt += control.y_pt - baseline;
      control.y_pt = baseline;
      continue;
    }
    let PageItem::Text(text) = item else { continue };
    if text.wordprocessing_effect_host.is_some() {
      // Flattening a floating WPS story does not transfer its baseline to
      // the enclosing paragraph. Its host retains the native paint origin.
      continue;
    }
    let frame_width = flow
      .fixed_shape_story
      .and_then(|story| story.grouped_extent.map(|[width, _]| width))
      .filter(|_| !text.style.wordprocessing_flat_text_scene)
      .unwrap_or(placement.frame_width_pt);
    text.wordprocessing_line_metrics = Some(line.paint_metrics(
      frame_width,
      f64::from(flow.content_left_pt) - f64::from(text.x_pt),
      bottom - text.y_pt,
    ));
  }
}

pub(super) use common::wordprocessing_device::authored_points as frame_width;

pub(super) fn mixed_math_height(
  items: &[PageItem],
  paragraph: &crate::docx::Paragraph,
  flow: FlowContext,
  current_height: f32,
  text_metrics: &mut TextMetrics,
) -> f32 {
  if !matches!(paragraph.format.line_height_rule, LineHeightRule::Auto)
    // Compressed formula lines have a separate clipping/spacing contract.
    || paragraph
      .format
      .line_height_pt
      .is_some_and(|multiple| !multiple.is_finite() || multiple < 1.0)
    || !paragraph_has_mixed_office_math(paragraph)
    || document_grid_line_metrics(
      current_height,
      paragraph,
      flow.setup,
      flow.text_segmentation,
    )
    .is_some()
  {
    return current_height;
  }
  let mut ascent = 0.0_f32;
  let mut descent = 0.0_f32;
  let mut font_height = 0.0_f32;
  let mut has_math = false;
  let mut has_text = false;
  for item in items {
    if let PageItem::Text(text) = item
      && text.line_metrics_participant
      && text.wordprocessing_effect_host.is_none()
    {
      let metrics = text_metrics.line_vertical_metrics_for_text(&text.text, &text.style);
      let shift = if text.style.automatic_escapement_font_size_pt.is_some() {
        0.0
      } else {
        text.style.baseline_shift_pt
      };
      ascent = ascent.max(metrics.directwrite_baseline_offset_pt + shift);
      descent =
        descent.max(metrics.line_height_pt() - metrics.directwrite_baseline_offset_pt - shift);
      font_height = font_height.max(metrics.line_height_pt());
      has_text = true;
    }
    if is_office_math_alignment_item(item)
      && let Some(image) = inline_alignment_image(item)
    {
      // The SVG carrier includes paint-only protection on both sides. Native
      // line metrics own the formula bounds inside that canvas, not its inset.
      let padding = crate::docx::math::MATH_CANVAS_PADDING_PT;
      ascent = ascent.max(image.height_pt + image.inline_baseline_gap_pt - padding);
      descent = descent.max(-image.inline_baseline_gap_pt - padding);
      has_math = true;
    }
  }
  if !has_math || !has_text {
    return current_height;
  }
  // Native Word mixed text/math controls take independent ascent/descent
  // maxima. Proportional leading is additional flow space below that union,
  // and the largest text font contributes even when it follows the formula.
  // Do not feed this trailing space back into the already aligned paint box.
  let multiple = paragraph.format.line_height_pt.unwrap_or(1.0).max(1.0);
  current_height.max(ascent + descent + font_height * (multiple - 1.0))
}

pub(super) fn bind(
  items: &mut [PageItem],
  paragraph: &crate::docx::Paragraph,
  flow: FlowContext,
  placement: Placement,
  text_metrics: &mut TextMetrics,
) {
  let placement = if flow.text_segmentation.uses_paragraph_line_metrics() {
    placement
  } else {
    // Tables, drawing text and notes retain their own border geometry.
    Placement {
      border_before: 0.0,
      border_after: 0.0,
      ..placement
    }
  };
  for item in &mut *items {
    if let PageItem::Image(image) = item
      && image.inline_baseline_participant
      && let Some(pending) = &mut image.pending_picture_3d
    {
      pending.line_clip_offsets = Some([
        placement.y - placement.before - image.y_pt,
        placement.y + placement.height + placement.after - image.y_pt,
      ]);
    }
  }
  bind_line(items, paragraph, flow, placement, text_metrics);
  side_ruby::materialize(items, flow, text_metrics);
}

fn projected_scene_run(text: &TextItem, group: bool) -> bool {
  use common::drawingml_3d;
  drawingml_3d::resolve_static_3d_style(
    text.style.drawingml_text_static3d.as_ref(),
    text.style.wordprocessing_text_3d_parts.as_ref(),
  )
  .is_some_and(|style| {
    let camera = drawingml_3d::camera_projection(&style.scene, text.style.rotation_deg);
    drawingml_3d::wordprocessing_text_shape_has_effective_3d_geometry(&style.shape)
      && if group {
        !camera.parallel && camera.has_independent_horizontal_axis()
      } else {
        drawingml_3d::projection_preserves_source_plane_coverage(camera)
      }
  })
}

pub(super) fn realize_shape_scene_line(
  items: &mut [PageItem],
  host: WordprocessingTextEffectHost,
  text_metrics: &mut TextMetrics,
) {
  let Some(PageItem::Text(first)) = items.first() else {
    return;
  };
  let Some(line) = first.wordprocessing_line_metrics else {
    return;
  };
  let Some(host_y) = host.paint_source_origin_y_pt else {
    return;
  };
  if !items.iter().all(|item| {
    matches!(item, PageItem::Text(text)
      if text.style.wordprocessing_flat_text_scene == first.style.wordprocessing_flat_text_scene
        && text.wordprocessing_line_metrics.is_some()
        && text.wordprocessing_effect_host.is_none()
        && !text.origin_is_baseline)
  }) {
    return;
  }
  // The mesh consumes these cells after projection setup. Its effect source
  // still needs the logical line top, so only commit horizontal advances here.
  if !first.style.wordprocessing_flat_text_scene {
    if (host.scene_source_frame.is_some() || host.fixed_group_text)
      && projected_scene_run(first, host.fixed_group_text)
    {
      realize_wordprocessing_shape_line_character_cells_at_origin(
        items,
        first.x_pt,
        None,
        WordCharacterCellMode::Tracked,
        text_metrics,
      );
    }
    return;
  }
  // GDI retains one local path while the containing drawing moves. Convert
  // its line endpoints before adding the separately realized host; converting
  // a combined page point loses the native half-cell anchor phase.
  let printer_point = |point| {
    common::wordprocessing_device::source_coordinate(point) as f32 * units::POINTS_PER_INCH
      / WORD_FIXED_OUTPUT_PRINTER_DPI as f32
  };
  let Some(local_baseline) =
    common::wordprocessing_device::line_baseline(line, first.y_pt - host_y)
  else {
    return;
  };
  let baseline = printer_point(host_y) + local_baseline;
  let host_x = host.shape_bounds.x_pt;
  let origin = printer_point(host_x)
    + common::wordprocessing_device::line_origin(
      first.x_pt - host_x,
      line.frame_origin_offset_x_pt,
      line.alignment,
    );
  let bottom = f64::from(first.y_pt) + f64::from(line.bottom_offset_pt);
  let frame_left = f64::from(first.x_pt) + line.frame_origin_offset_x_pt;
  // Native GDI submits the same completed glyph path to the shadow surface
  // and printer foreground. Retain its whole-line carry before effects split
  // these items; PDF's later advance realization cannot repair an A8 source.
  realize_wordprocessing_shape_line_character_cells_at_origin(
    items,
    origin,
    Some(baseline),
    WordCharacterCellMode::Tracked,
    text_metrics,
  );
  for item in items {
    if let PageItem::Text(text) = item
      && text.origin_is_baseline
      && let Some(line) = &mut text.wordprocessing_line_metrics
    {
      line.bottom_offset_pt = (bottom - f64::from(text.y_pt)) as f32;
      line.frame_origin_offset_x_pt = frame_left - f64::from(text.x_pt);
    }
  }
}

fn bind_line(
  items: &mut [PageItem],
  paragraph: &crate::docx::Paragraph,
  flow: FlowContext,
  placement: Placement,
  text_metrics: &mut TextMetrics,
) {
  if paragraph.format.wordprocessing_shape_mixed_vertical_text
    && paragraph.format.line_height_rule != LineHeightRule::Exact
  {
    // Mixed vertical WPS stories rotate only after horizontal formatting.
    // Retain the logical line top and common baseline across that boundary;
    // TextItem's provisional y may already contain external font leading.
    // The column transform consumes and clears this geometry before paint.
    let extents = placement.text_extents;
    if !extents.has_text {
      return;
    }
    let natural_height = extents.height_pt();
    let leading = if paragraph.format.line_height_rule == LineHeightRule::AtLeast {
      // Minimum-height native columns put the complete excess before the
      // font cell in either column direction. Auto multiples advance the
      // next column without displacing this one. Exact keeps its independent
      // fixed-line baseline path.
      (placement.height - natural_height).max(0.0)
    } else {
      0.0
    };
    let baseline = extents.ascent_pt.max(extents.effect_ascent_pt);
    bind_text_metrics(
      items,
      flow,
      &placement,
      placement.y + leading + natural_height,
      &LineBox {
        height: natural_height,
        below: natural_height - baseline,
        before: 0.0,
        after: 0.0,
      },
    );
    return;
  }
  wordprocessing_auto_gap::materialize(items, &paragraph.format, flow, text_metrics);
  // Native Line Services receives the complete line box for natural,
  // minimum-height and ordinary fixed-height text, including text numbers.
  // Story, grid and object lines keep their separate baseline contracts.
  let minimum = matches!(paragraph.format.line_height_rule, LineHeightRule::AtLeast);
  let resolved_cell = flow.text_segmentation == TextSegmentation::TableCell
    && flow.layout_cell_bounds.is_some()
    && flow.horizontal_table_cell
    && !flow.table_cell_cursor_is_line_top;
  let body_picture = paragraph.list_label_image.as_ref().filter(|_| {
    flow.text_segmentation == TextSegmentation::Body
      && paragraph.format.vertical_text_flow.is_none()
  });
  let exact_picture = body_picture.filter(|_| {
    matches!(
      paragraph.base_style.line_vertical_alignment,
      common::LineVerticalAlignment::Auto | common::LineVerticalAlignment::Baseline
    )
  });
  let exact_line = matches!(paragraph.format.line_height_rule, LineHeightRule::Exact)
    && (flow.text_segmentation.uses_paragraph_line_metrics() || resolved_cell)
    && (paragraph.list_label_image.is_none() || exact_picture.is_some())
    && paragraph.format.vertical_text_flow.is_none()
    && !paragraph.format.bidi
    && (placement.text_extents.has_text || exact_picture.is_some())
    // Page-top suppression can replace the authored fixed box. Its resolved
    // first-line baseline is not the ordinary Exact-line input contract.
    && paragraph.format.line_height_pt.is_some_and(|height| {
      word_fixed_output_reference_units(height)
        == word_fixed_output_reference_units(placement.height)
    })
    && !items.iter().any(|item| {
      matches!(item, PageItem::Text(text)
        if text.origin_is_baseline
          || !matches!(text.style.line_vertical_alignment,
            common::LineVerticalAlignment::Auto | common::LineVerticalAlignment::Baseline))
    });
  // Text numbers in both body and repeating stories share the line's
  // printer frame and baseline. The frame must survive centering. Their
  // ascent reserve is independent of proportional spacing; their descent
  // never replaces the body's. Native cell controls retain that same ascent
  // reserve, but their cursor already includes the provisional body ascent.
  // CJK gap and recovered numbering keep their separate contracts.
  let centered_picture = placement
    .text_extents
    .numbering
    .filter(|numbering| numbering.centered_picture_height_pt.is_some());
  let picture_grid_pitch =
    if paragraph.list_label_image.is_some() && paragraph.format.snap_to_grid.unwrap_or(true) {
      doc_grid_line_pitch_for_segment(
        flow.setup,
        flow.text_segmentation,
        paragraph.format.wordprocessing_shape_story,
      )
    } else {
      None
    };
  let grid_numbering = (placement.text_extents.numbering.is_some()
    && grid_numbering_uses_body_descent(paragraph, flow))
    || picture_grid_pitch.is_some();
  let numbered_text = matches!(paragraph.format.line_height_rule, LineHeightRule::Auto)
    && (flow.text_segmentation.uses_paragraph_line_metrics()
      || (resolved_cell
        && placement
          .text_extents
          .numbering
          .is_some_and(|numbering| !numbering.centered_font_gap)))
    && paragraph.list_label.is_some()
    && (!paragraph.format.office_recovered_line_height || grid_numbering)
    && paragraph.format.vertical_text_flow.is_none()
    && (placement.text_extents.has_text || placement.text_extents.has_blank_line_metrics)
    && !paragraph_has_cjk_text(paragraph);
  // Picture numbering uses the body font's baseline for automatic and
  // minimum lines. A larger bitmap reserves ascent; proportional leading is
  // below that union. Native independent run/mark/font controls establish
  // this separately from textual numbering's legacy spacing contract.
  let picture_body = matches!(
    paragraph.format.line_height_rule,
    LineHeightRule::Auto | LineHeightRule::AtLeast
  ) && body_picture.is_some()
    && (placement.text_extents.has_text || placement.text_extents.has_blank_line_metrics);
  // Flat character effects enlarge the completed line, not each foreground
  // independently. Native glow/shadow/reflection controls, with plain text
  // on either side and compressed/single/expanded auto spacing, all retain
  // one baseline. Reuse the reference-device outsets already accumulated
  // during flow; hosted/3-D/rotated effect stories retain their own owner.
  let flat_effect_line = matches!(paragraph.format.line_height_rule, LineHeightRule::Auto)
    && flow.text_segmentation == TextSegmentation::Body
    && paragraph.format.vertical_text_flow.is_none()
    // A flat effect on a text label still shares the body's baseline.
    // Keep the ordinary numbering checks for grid, recovery and CJK text.
    && (paragraph.list_label.is_none() || numbered_text)
    && paragraph.list_label_image.is_none()
    && items.iter().any(|item| {
      matches!(item, PageItem::Text(text)
        if text.style.text_glow.is_some()
          || text.style.text_shadow.is_some()
          || text.style.text_reflection.is_some())
    })
    && items.iter().all(|item| match item {
      PageItem::Text(text) => {
        text.style.use_windows_font_metrics
          && text.style.rotation_deg == 0.0
          && !text.origin_is_baseline
          && text.wordprocessing_effect_host.is_none()
          && text.style.wordprocessing_text_3d_parts.is_none()
          && text.style.drawingml_text_static3d.is_none()
          && text.style.drawingml_text_effects.is_none()
          && text.style.pdf_glyph_outline_options.is_none()
          && matches!(
            text.style.line_vertical_alignment,
            common::LineVerticalAlignment::Auto | common::LineVerticalAlignment::Baseline
          )
      }
      _ => true,
    });
  // Fixed WPS stories submit a completed line to the printer. The
  // projected glyphs in a physical scene also need its alignment and
  // baseline before their individual outlines are built.
  let hosted_shape_line = flow.fixed_shape_story.is_some()
    && paragraph.format.wordprocessing_shape_story
    && matches!(paragraph.format.line_height_rule, LineHeightRule::Auto)
    && paragraph.format.vertical_text_flow.is_none()
    && !paragraph.format.bidi
    && paragraph.list_label.is_none()
    && paragraph.list_label_image.is_none()
    && placement.text_extents.has_text
    && items.iter().all(|item| match item {
      PageItem::Text(text) => {
        (text.style.wordprocessing_flat_text_scene
          || (flow.fixed_shape_story.is_some_and(|story| {
            (story.source_frame || story.grouped_extent.is_some())
              && projected_scene_run(text, story.grouped_extent.is_some())
          })))
          && text.style.use_windows_font_metrics
          && text.style.rotation_deg == 0.0
          && text.style.baseline_shift_pt == 0.0
          && text.style.automatic_escapement_font_size_pt.is_none()
          && !text.style.semantic_only
          && !text.origin_is_baseline
          && text.wordprocessing_effect_host.is_none()
          && text.style.drawingml_text_effects.is_none()
          && text
            .wordprocessing_auto_line_spacing_units
            .is_some_and(|units| units >= 240)
          && text
            .style
            .pdf_glyph_outline_options
            .as_deref()
            .is_none_or(|options| {
              !options.vml_fitted_text && options.transform.is_none() && options.text_warp.is_none()
            })
          && matches!(
            text.style.line_vertical_alignment,
            common::LineVerticalAlignment::Auto | common::LineVerticalAlignment::Baseline
          )
      }
      _ => false,
    });
  let text_owned = if hosted_shape_line {
    true
  } else if minimum || numbered_text || picture_body || exact_line {
    (paragraph.list_label_image.is_none() || picture_body || exact_line)
      && paragraph
        .inlines
        .iter()
        .all(InlineItem::leaves_host_line_metrics_text_owned)
  } else {
    paragraph_line_spacing_base_covers_line_height(paragraph)
      // An inline picture on another line does not own this line's text
      // ascent. The alignment-image check below retains the picture line.
      || (flow.compatibility_mode == 11
        && flow.text_segmentation == TextSegmentation::Body
        && paragraph.list_label.is_none()
        && paragraph.list_label_image.is_none()
        && paragraph.inlines.iter().all(|inline| {
          inline.leaves_host_line_metrics_text_owned()
            || matches!(inline, InlineItem::Image(image) if body_picf(image, flow))
        }))
      || (placement.cell_baseline_reference_pt.is_some()
        && auto_line_height_is_text_owned(paragraph, flow))
  };
  if (!matches!(paragraph.format.line_height_rule, LineHeightRule::Auto | LineHeightRule::AtLeast)
    && !exact_line)
    || (paragraph.format.wordprocessing_shape_story && !hosted_shape_line)
    || paragraph.format.word_text_frame_story
    // Shape text borrows TableCell segmentation and ancestor cell bounds.
    // Its own text-frame formatter owns the baseline; bounds alone do not
    // establish the ordinary table's already-resolved-baseline contract.
    || (flow.text_segmentation == TextSegmentation::TableCell
      && (!flow.horizontal_table_cell || flow.table_cell_cursor_is_line_top)
      && !hosted_shape_line)
    // Inline shapes may flatten their own text story directly into these
    // items. Their host paragraph must not replace that story's baseline.
    || !text_owned
    || paragraph_has_mixed_office_math(paragraph)
    || (!grid_numbering && document_grid_line_metrics(
      placement.height,
      paragraph,
      flow.setup,
      flow.text_segmentation,
    )
    .is_some())
    || items
      .iter()
      .any(|item| inline_alignment_image(item).is_some())
    // Hosted and transformed effects still have a separate surface owner.
    || (!flat_effect_line && !hosted_shape_line && items.iter().any(|item| {
      matches!(item, PageItem::Text(text)
        if text.style.text_glow.is_some()
          || text.style.text_shadow.is_some()
          || text.style.text_reflection.is_some()
          || text.style.wordprocessing_text_3d_parts.is_some()
          || text.style.drawingml_text_effects.is_some()
          || text.style.pdf_glyph_outline_options.is_some())
    }))
  {
    return;
  }
  if exact_line {
    // A fixed line owns the number's baseline as well as the body font's.
    // Native 4/12pt bodies and4/24pt labels receive the same completed box.
    // Preserve each provisional origin and bind its distance to that box;
    // realigning the number first would alter PDF's inferred font union.
    if let Some(line) = LineBox::exact(placement.height, placement.before, placement.after)
      .and_then(|line| line.with_borders(placement.border_before, placement.border_after))
    {
      // Real horizontal cells retain a resolved baseline cursor. Native
      // 34e78 controls use the same complete fixed box as body text, after
      // removing its provisional 80% ascent. Convert the complete endpoints
      // at paint instead of independently snapping that provisional baseline.
      let cursor_offset = if resolved_cell {
        placement.height * WORD_FIXED_LINE_ASCENT_RATIO
      } else {
        0.0
      };
      let bottom = if resolved_cell {
        flow.table_cell_exact_line_bottom_pt
      } else {
        None
      }
      .unwrap_or(placement.y - cursor_offset + placement.height + placement.after)
        + placement.border_after;
      bind_text_metrics(items, flow, &placement, bottom, &line);
      if let Some(label) = exact_picture {
        // The fixed line owns the bitmap's bottom even when the text is
        // empty or the bitmap is taller than the line.
        realize_picture_numbering(items, &label.image, flow, line.baseline(&placement, bottom));
      }
    }
    return;
  }
  let top_aligned_text = items.iter().any(|item| matches!(item, PageItem::Text(_)))
    && items.iter().all(|item| match item {
      PageItem::Text(text) => {
        text.style.wordprocessingml_font_slots
          && text.style.line_vertical_alignment == common::LineVerticalAlignment::Top
          && text.style.automatic_escapement_font_size_pt.is_none()
          && !text.origin_is_baseline
      }
      _ => false,
    });
  let metrics = if flat_effect_line
    || hosted_shape_line
    || top_aligned_text
    || placement.text_extents.has_non_text_extents
  {
    Some(WordprocessingLineMetrics {
      ascent_pt: placement
        .text_extents
        .ascent_pt
        .max(placement.text_extents.effect_ascent_pt),
      descent_pt: placement
        .text_extents
        .descent_pt
        .max(placement.text_extents.effect_descent_pt),
      top_aligned: false,
    })
  } else if numbered_text || picture_body || placement.text_extents.has_blank_line_metrics {
    Some(WordprocessingLineMetrics {
      ascent_pt: placement.text_extents.font_ascent_pt,
      descent_pt: placement.text_extents.font_descent_pt,
      top_aligned: false,
    })
  } else {
    items
      .iter()
      .filter_map(|item| match item {
        PageItem::Text(text)
          if text.line_metrics_participant && text.wordprocessing_effect_host.is_none() =>
        {
          wordprocessing_line_metrics(item, text_metrics)
        }
        _ => None,
      })
      .reduce(WordprocessingLineMetrics::include)
  };
  let Some(metrics) = metrics else {
    return;
  };
  let natural = metrics.content_height_pt();
  if natural <= 0.0 || !natural.is_finite() {
    return;
  }
  let line_units = if grid_numbering {
    240
  } else {
    wordprocessing_auto_line_spacing_units(paragraph)
      .unwrap_or(240)
      .min(240)
  };
  let scaled = |pt| {
    let ideal = word_fixed_output_reference_units(pt).unwrap_or(0);
    word_fixed_output_positive_mul_div_round(ideal, i64::from(line_units), 240) as f32 / 4096.0
  };
  let numbering_ascent = if picture_body {
    paragraph.list_label_image.as_ref().map_or(0.0, |label| {
      let has_marker = items
        .iter()
        .any(|item| picture_numbering_image(item, &label.image).is_some());
      if has_marker {
        let image = numbering_image_metrics(label, flow.content_width, &paragraph.list_label_style);
        let ascent = if let Some(numbering) = centered_picture {
          numbering.ascent_for(&placement.text_extents)
        } else {
          inline_image_ascent(image)
        };
        (ascent - metrics.ascent_pt).max(0.0)
      } else {
        0.0
      }
    })
  } else if numbered_text {
    placement.text_extents.numbering.map_or(0.0, |numbering| {
      (numbering.ascent_for(&placement.text_extents) - placement.text_extents.font_ascent_pt)
        .max(0.0)
    })
  } else {
    0.0
  };
  let compressed_legacy_reference = !minimum
    && flow.compatibility_mode < 15
    && line_units < 240
    && items.iter().any(|item| {
      matches!(item, PageItem::Text(text)
        if text.line_metrics_participant
          && text.hyperlink_url.as_deref().and_then(page_note_link_parts)
            .is_some_and(|(_, backlink, _)| !backlink))
    });
  // Native Word's old-mode compressed reference lines retain the scaled
  // natural descent, but apply the ordinary-text spacing adjustment to the
  // complete height. Their ascent is the remainder, not the independently
  // scaled original ascent. This gives no positive gap below the line.
  let natural = if compressed_legacy_reference {
    placement.height
  } else {
    scaled(natural) + numbering_ascent
  };
  let extra = (placement.height - natural).max(0.0);
  // Word's minimum-line controls retain the natural descent and place all
  // excess above the font box. Auto multiples instead place it below.
  // A snapped grid centers the completed ascent/body-descent union; it does
  // not center each font independently or apply proportional leading again.
  let leading_above = if minimum && let Some(pitch) = picture_grid_pitch {
    // The grid centers the natural line. Any extra height needed to reach
    // the paragraph minimum sits above that snapped box.
    let snapped = snap_line_height_to_doc_grid(natural, Some(pitch));
    extra - (snapped - natural).clamp(0.0, extra) / 2.0
  } else if grid_numbering {
    extra / 2.0
  } else if minimum {
    extra
  } else {
    0.0
  };
  let leading_below = extra - leading_above;
  let ascent = if compressed_legacy_reference {
    natural - scaled(metrics.descent_pt)
  } else {
    scaled(metrics.ascent_pt) + numbering_ascent + leading_above
  };
  let cursor_offset =
    if flow.text_segmentation == TextSegmentation::TableCell && flow.layout_cell_bounds.is_some() {
      // A table cursor is already the current line's resolved baseline.
      // A following line can change fonts after a soft break; the first
      // paragraph font's ascent no longer owns this cursor-to-top conversion.
      if minimum {
        // Minimum cell cursors retain their initial Windows-metrics owner.
        // Its first-line delta removes the difference between the natural
        // initial box and the paragraph's authored minimum box.
        let style = paragraph_base_line_style(paragraph);
        let height = paragraph_line_height_for_setup(
          paragraph,
          &style,
          flow.setup,
          flow.text_segmentation,
          text_metrics,
        );
        table_cell_initial_baseline_offset(&style, height, text_metrics)
          + flow.table_cell_baseline_delta_pt
      } else {
        // A mixed-size cell line can still carry the first run's provisional
        // baseline, plus its source-only hard-break coordinate conversion.
        // Its common paint ascent is resolved above from the complete line.
        // Keep this correction in paint geometry: native NEXT/AFTER controls
        // establish that line advance and row height were already correct.
        placement.cell_baseline_reference_pt.unwrap_or({
          if numbered_text {
            // The first cell cursor contains the body font's ascent, not
            // the number's reserve. Subtracting the enlarged common ascent
            // would cancel exactly the adjustment that paint must retain.
            metrics.ascent_pt
          } else {
            ascent
          }
        })
      }
    } else {
      0.0
    };
  let mut bottom = placement.y - cursor_offset + placement.height + placement.after;
  let mut line = LineBox {
    height: placement.before + placement.height + placement.after,
    below: placement.height - ascent + placement.after,
    before: placement.before + leading_above,
    after: placement.after + leading_below,
  };
  if hosted_shape_line && let Some(frame_bottom) = placement.closing_shape_bottom_pt {
    // Native WPS metric inputs close the last line at the text-frame bottom
    // by enlarging its trailing space. Overflow keeps the ordinary line box.
    // The independently rounded complete height can change residue assigned
    // to ascent/descent; snapping an isolated run cannot recover that result.
    let frame_bottom = flow.fixed_shape_story.and_then(|story|story.grouped_extent)
      .filter(|_| matches!(items.first(),Some(PageItem::Text(text)) if !text.style.wordprocessing_flat_text_scene))
      .map_or(frame_bottom, |[_,height]| flow.content_top_pt + height as f32);
    let extension = (frame_bottom - bottom).max(0.0);
    bottom += extension;
    line.height += extension;
    line.below += extension;
    line.after += extension;
  }
  let Some(line) = line.with_borders(placement.border_before, placement.border_after) else {
    return;
  };
  bottom += placement.border_after;
  bind_text_metrics(items, flow, &placement, bottom, &line);
  if picture_body && let Some(label) = paragraph.list_label_image.as_ref() {
    let baseline = line.baseline(&placement, bottom);
    let picture_baseline = if let Some(numbering) = centered_picture {
      let image = numbering_image_metrics(label, flow.content_width, &paragraph.list_label_style);
      baseline + inline_image_ascent(image) - numbering.ascent_for(&placement.text_extents)
    } else {
      baseline
    };
    realize_picture_numbering(items, &label.image, flow, picture_baseline);
  }
}

fn picture_numbering_image<'a>(
  item: &'a PageItem,
  source: &crate::docx::InlineImage,
) -> Option<&'a ImageItem> {
  let PageItem::InlineObjectGroup(parts) = item else {
    return None;
  };
  parts.iter().find_map(|part| {
    let PageItem::Image(image) = part else {
      return None;
    };
    (image.data == source.data).then_some(image)
  })
}

fn realize_picture_numbering(
  items: &mut [PageItem],
  source: &crate::docx::InlineImage,
  flow: FlowContext,
  baseline: f32,
) {
  // Paint-only resized surfaces retain their separate host contract.
  if source.picture_paint_size_pt.is_some() {
    return;
  }
  let device = wordprocessing_table_device::source_coordinate_precise;
  let frame_x = f64::from(flow.content_left_pt);
  let baseline = device(f64::from(baseline));
  for item in items {
    let Some(mut image) = picture_numbering_image(item, source).cloned() else {
      continue;
    };
    let x = device(frame_x) + device(f64::from(image.x_pt) - frame_x);
    let width = device(f64::from(image.width_pt));
    let height = device(f64::from(image.height_pt));
    let y = baseline - height - device(f64::from(image.inline_baseline_gap_pt));
    (image.x_pt, image.width_pt) = crate::docx::picture_bullet::paint_axis(x, width);
    (image.y_pt, image.height_pt) = crate::docx::picture_bullet::paint_axis(y, height);
    // Regenerate the host's fill, stroke, clipping and effects in the same
    // realized box as its bitmap.
    let mut parts = Vec::new();
    push_docx_picture_image(
      &mut parts,
      source,
      image,
      flow.fixed_output_raster_dpi,
      flow.setup,
    );
    *item = PageItem::InlineObjectGroup(parts);
  }
}

/// Move line content within its frame without transferring the frame's origin.
pub(super) fn align(
  item: &mut PageItem,
  alignment: ParagraphAlignment,
  logical_offset: f32,
  bounds: (f32, f32, f32),
) {
  match item {
    PageItem::Text(text) => {
      let Some(metrics) = &mut text.wordprocessing_line_metrics else {
        return;
      };
      let frame = f64::from(text.x_pt) + metrics.frame_origin_offset_x_pt;
      let (left, right, width) = bounds;
      let device = wordprocessing_table_device::source_coordinate_precise;
      // Native line-input/convert/draw controls distinguish the complete
      // frame width, both paragraph indents and text width. Center uses the
      // remaining whole printer dots, truncating an odd remainder.
      let start = device(f64::from(left) - frame);
      let end =
        device(metrics.frame_width_pt) - device(frame + metrics.frame_width_pt - f64::from(right));
      let remaining = (end - start - device(f64::from(width))).max(0);
      let offset = match alignment {
        ParagraphAlignment::Center => remaining / 2,
        ParagraphAlignment::Right => remaining,
        ParagraphAlignment::Left | ParagraphAlignment::Justify => 0,
      };
      // shift_item_x writes an f32 position. Subtract that actual movement,
      // rather than its requested delta, to keep the original frame exactly.
      let actual_offset = f64::from(text.x_pt + logical_offset) - f64::from(text.x_pt);
      metrics.alignment =
        i32::try_from(offset)
          .ok()
          .map(|device_offset_px| common::WordprocessingLineAlignment {
            logical_offset_pt: actual_offset,
            device_offset_px,
          });
      metrics.frame_origin_offset_x_pt -= actual_offset;
    }
    PageItem::Group(items)
    | PageItem::InlineObjectGroup(items)
    | PageItem::CompositingGroup { items, .. } => {
      for item in items {
        align(item, alignment, logical_offset, bounds);
      }
    }
    // A separately positioned text story moves its own frame with the host.
    _ => {}
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn paragraph_borders_complete_native_line_inputs_before_printer_balancing() {
    // Actual WWLIB input tuples: ordinary/double/shadow borders, Auto1/2,
    // Exact12 and independently authored 3.05/4.95pt paragraph margins.
    for (plain, before, after, expected) in [
      ([37680, 7088, 0, 0], 1.75, 1.75, [52016, 14256, 7168, 7168]),
      ([51810, 9746, 0, 0], 4.0, 4.0, [84578, 26130, 16384, 16384]),
      (
        [65940, 12404, 0, 0],
        5.5,
        5.5,
        [110996, 34932, 22528, 22528],
      ),
      (
        [70448, 27363, 12493, 20275],
        1.75,
        1.75,
        [84784, 34531, 19661, 27443],
      ),
      (
        [75360, 44768, 0, 37680],
        1.75,
        1.75,
        [89696, 51936, 7168, 44848],
      ),
      ([49152, 9830, 0, 0], 1.75, 1.75, [63488, 16998, 7168, 7168]),
    ] {
      let points = |n: i32| n as f32 / 4096.0;
      let line = LineBox {
        height: points(plain[0]),
        below: points(plain[1]),
        before: points(plain[2]),
        after: points(plain[3]),
      }
      .with_borders(before, after)
      .unwrap();
      assert_eq!(
        [line.height, line.below, line.before, line.after].map(|p| (p * 4096.0) as i32),
        expected,
      );
    }
  }

  fn render_cell(paragraph: &crate::docx::Paragraph) -> (Page, f32) {
    let mut flow = flow_context(
      PageSetup::default(),
      0,
      SectionColumns::default(),
      0,
      0,
      36.0,
    );
    flow.text_segmentation = TextSegmentation::TableCell;
    flow.horizontal_table_cell = true;
    flow.layout_cell_bounds = Some(FrameBounds {
      x_pt: 36.0,
      y_pt: 36.0,
      width_pt: 400.0,
      height_pt: 600.0,
    });
    let mut page = empty_page(flow.setup, 0);
    let mut pages = Vec::new();
    let mut metrics = TextMetrics::new();
    let (_, next_y) = layout_paragraph(
      paragraph,
      flow,
      ParagraphLayoutTarget {
        current: &mut page,
        pages: &mut pages,
        anchor_pages: None,
        text_metrics: &mut metrics,
      },
      100.0,
      100.0,
      0.0,
    );
    assert!(pages.is_empty());
    (page, next_y)
  }

  #[test]
  fn legacy_form_checkbox_and_cell_text_share_the_tallest_ascent() {
    // Native 9pt label baselines are 117.74pt and 126.14pt. Reversing
    // the two checkboxes leaves the baseline unchanged.
    let render = |sizes: [f32; 2]| {
      let style = TextStyle {
        font_family: Some(Arc::from("Times New Roman")),
        font_size_pt: 9.0,
        use_windows_font_metrics: true,
        ..TextStyle::default()
      };
      let Block::Paragraph(mut paragraph) =
        crate::docx::simple_text_block("Yes".into(), style.clone())
      else {
        unreachable!()
      };
      for size in sizes {
        let control =
          crate::docx::LegacyFormControl::check_box(style.clone(), None, false, Some(size))
            .unwrap();
        paragraph
          .inlines
          .push(InlineItem::LegacyFormControl(control));
      }
      let (page, _) = render_cell(&paragraph);
      let [
        PageItem::Text(text),
        PageItem::LegacyFormCheckBox(first),
        PageItem::LegacyFormCheckBox(second),
      ] = page.items.as_slice()
      else {
        panic!("expected a label and two checkboxes");
      };
      let baseline = common::wordprocessing_device::line_baseline(
        text.wordprocessing_line_metrics.unwrap(),
        text.y_pt,
      )
      .unwrap();
      for control in [first, second] {
        assert!((control.y_pt - baseline).abs() < LAYOUT_EPSILON_PT);
      }
      baseline
    };
    let small = render([7.0, 9.0]);
    for pair in [[7.0, 18.0], [18.0, 7.0]] {
      assert!((render(pair) - small - 8.4).abs() < 0.13);
    }
  }

  #[test]
  fn numbered_cell_paints_reserved_ascent_without_changing_following_flow() {
    // Word 36-control matrix: Calibri 10/18pt body, bold Times New Roman
    // 8/16/24pt numbers, automatic 120/257/360. Large labels add the same
    // first-line ascent independently of spacing; following lines keep their
    // already-correct advance. Exercise both terminal and wrapped completion.
    fn render(body_size: f32, label_size: f32, units: f32, multiline: bool) -> (Vec<f32>, f32) {
      let style = TextStyle {
        font_family: Some(Arc::from("Calibri")),
        high_ansi_font_family: Some(Arc::from("Calibri")),
        font_size_pt: body_size,
        use_windows_font_metrics: true,
        ..TextStyle::default()
      };
      let Block::Paragraph(mut paragraph) = crate::docx::simple_text_block(
        if multiline { "FIRST\nNEXT" } else { "FIRST" }.into(),
        style,
      ) else {
        unreachable!()
      };
      paragraph.format.line_height_pt = Some(units / 240.0);
      paragraph.format.line_height_set = true;
      paragraph.format.numbering_level_font_size_set = true;
      paragraph.list_label = Some("A.\t".into());
      paragraph.list_label_style = TextStyle {
        font_family: Some(Arc::from("Times New Roman")),
        high_ansi_font_family: Some(Arc::from("Times New Roman")),
        font_size_pt: label_size,
        bold: true,
        use_windows_font_metrics: true,
        ..TextStyle::default()
      };
      let (page, next_y) = render_cell(&paragraph);
      let baselines = page
        .items
        .iter()
        .filter_map(|item| {
          let PageItem::Text(text) = item else {
            return None;
          };
          Some(text.wordprocessing_line_metrics.map_or(text.y_pt, |line| {
            text.y_pt + line.bottom_offset_pt - line.baseline_from_bottom_pt
          }))
        })
        .collect::<Vec<_>>();
      assert_eq!(baselines.len(), if multiline { 3 } else { 2 });
      assert!((baselines[0] - baselines[1]).abs() < 0.001);
      (baselines, next_y)
    }
    for multiline in [false, true] {
      for units in [120.0, 257.0, 360.0] {
        for (body_size, label_size, native_extra) in [
          (10.0, 16.0, 5.4),
          (10.0, 24.0, 12.84),
          (18.0, 16.0, 0.0),
          (18.0, 24.0, 5.28),
        ] {
          let (small, small_end) = render(body_size, 8.0, units, multiline);
          let (large, large_end) = render(body_size, label_size, units, multiline);
          assert!(
            (large[1] - small[1] - native_extra).abs() < 0.12,
            "body={body_size}, label={label_size}, units={units}: {small:?} -> {large:?}"
          );
          assert!((large_end - small_end - native_extra).abs() < 0.12);
          if multiline {
            assert!((large[2] - small[2] - native_extra).abs() < 0.12);
          }
        }
      }
    }
  }

  #[test]
  fn exact_line_box_preserves_native_independent_components() {
    // Current Word34104/34193 readbacks, two font families and eight
    // paragraph-before phases. Font metrics do not own these fixed boxes.
    for (height, before, expected) in [
      (11.15, 0.0, [45670, 9134, 0, 0]),
      (11.15, 0.05, [45875, 9134, 205, 0]),
      (11.15, 0.15, [46284, 9134, 614, 0]),
      (11.15, 0.35, [47104, 9134, 1434, 0]),
      (11.2, 0.0, [45875, 9175, 0, 0]),
      (11.2, 0.15, [46489, 9175, 614, 0]),
      (11.2, 0.35, [47309, 9175, 1434, 0]),
      (11.55, 0.0, [47309, 9461, 0, 0]),
      (18.0, 0.0, [73728, 14745, 0, 0]),
    ] {
      let line = LineBox::exact(height, before, 0.0).expect("native fixed line");
      assert_eq!(
        [line.height, line.below, line.before, line.after].map(|pt| (pt * 4096.0) as i32),
        expected,
      );
    }
    assert!(LineBox::exact(f32::NAN, 0.0, 0.0).is_none());
    assert!(LineBox::exact(0.0, 0.0, 0.0).is_none());
    assert!(LineBox::exact(11.2, -1.0, 0.0).is_none());
  }

  #[test]
  fn native_full_frame_width_keeps_its_source_precision() {
    // Native WWLIB supplies 3100262 ideal units for the 756.9pt frame.
    // Its f32 encoding is 756.9000244140625; rounding that encoding instead
    // would manufacture 3100263 units and add a printer dot.
    assert_eq!((frame_width(756.9) * 4096.0).round(), 3100262.0);
    let resolved = 3100262.0_f32 / 4096.0;
    assert_eq!(frame_width(resolved), f64::from(resolved));
    assert_eq!(frame_width(117.225), f64::from(117.225_f32));
  }
}
