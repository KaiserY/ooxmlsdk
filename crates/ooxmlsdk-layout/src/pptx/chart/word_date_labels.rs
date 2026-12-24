use super::*;

pub(super) struct WordDateLabels {
  pub body: HorizontalCategoryLabels,
  pub ticks: Vec<ChartCategoryTick>,
  pub increment_budget: usize,
  pub paint_labels: bool,
  pub value_gap: f32,
  pub plot_left: f32,
  pub plot_right: f32,
  pub plot_bottom: f32,
  pub plot_top: f32,
}

pub(super) struct LabelSpace {
  pub frame: ChartFrame,
  pub plot_top: f32,
  pub presentation_plot_top: Option<f32>,
  pub value_label_width: f32,
}

pub(super) fn presentation_plot_top(
  frame: ChartFrame,
  device: f32,
  value_line: f32,
  title_band: f32,
) -> f32 {
  frame.y_pt + (5.0 * device + value_line * 0.5).max(11.0 * device) + title_band
}

pub(super) fn next_to_axis(chart: &ClusteredColumnChart<'_>) -> bool {
  chart.date_axis.is_some_and(|axis| {
    axis
      .tick_label_position
      .as_ref()
      .and_then(|p| p.val)
      .is_none_or(|p| p == c::TickLabelPositionValues::NextTo)
  })
}

pub(super) fn layout(
  space: LabelSpace,
  chart: &ClusteredColumnChart<'_>,
  style: &ClusteredColumnStyle,
  scale: crate::render::chart::LinearAxisScale,
  metrics: &mut TextMetrics,
) -> Option<WordDateLabels> {
  let LabelSpace {
    frame,
    plot_top,
    presentation_plot_top: measured_plot_top,
    value_label_width: maximum_value_width,
  } = space;
  let axis = chart.date_axis?;
  let presentation = style.layout_profile == ChartLayoutProfile::PowerPoint;
  let supported_legend = match chart.legend_position {
    None | Some(ChartLegendPosition::Bottom) => true,
    Some(ChartLegendPosition::Left | ChartLegendPosition::Right) => presentation,
    _ => false,
  };
  if !(style.layout_profile == ChartLayoutProfile::Word || presentation)
    || chart.view_3d.is_some()
    || chart.plot_layout.is_some()
    || chart.title_layout.is_some()
    || chart.data_table.is_some()
    || chart.axis_sets.len() > 1
    || (!presentation && chart.category_axis_shifted)
    || chart.category_axis_reversed
    || chart.category_axis_title.is_some()
    || chart.value_axis_title.is_some()
    || !chart.additional_axis_titles.is_empty()
    || chart.legend_layout.is_some()
    || chart.legend_overlay
    || !supported_legend
    || !chart.series.iter().all(|series| {
      series.kind == ChartSeriesKind::Area
        || (presentation && matches!(series.kind, ChartSeriesKind::Line | ChartSeriesKind::Column))
    })
    || !date_axis_is_visible(axis)
    || axis.axis_position.val != c::AxisPositionValues::Bottom
    || axis.tick_label_position.as_ref().is_some_and(|position| {
      matches!(
        position.val,
        Some(c::TickLabelPositionValues::None | c::TickLabelPositionValues::High)
      )
    })
    || !chart
      .value_axis
      .is_some_and(|axis| value_axis_is_visible(axis) && !value_axis_is_on_right(axis))
  {
    return None;
  }
  let properties = axis.text_properties.as_deref();
  // A PowerPoint axis txPr with no default character run still reserves
  // the internal 18pt Arial measuring box. A present empty defRPr enables
  // chart-font inheritance and paints ticks as usual. endParaRPr alone
  // does not enable them.
  let paint_labels = !presentation
    || properties.is_none_or(|properties| {
      properties.paragraph.iter().any(|p| {
        p.paragraph_properties
          .as_deref()
          .is_some_and(|p| p.default_run_properties.is_some())
      }) || properties
        .list_style
        .as_deref()
        .and_then(|s| s.default_paragraph_properties.as_deref())
        .is_some_and(|p| p.default_run_properties.is_some())
    });
  let fallback_style;
  let label_style = if paint_labels {
    &style.category_label
  } else {
    fallback_style = TextStyle {
      font_family: Some("Arial".into()),
      font_size_pt: 18.0,
      ..TextStyle::default()
    };
    &fallback_style
  };
  let automatic = properties.is_none_or(|p| p.body_properties.rotation == Some(-60_000_000));
  let authored = category_axis_text_rotation_degrees(properties);
  if !presentation && !automatic && (authored + 45.0).abs() > f32::EPSILON {
    return None;
  }
  let mut ticks = date_axis_ticks(chart)?;
  if ticks.is_empty() {
    return None;
  }
  let device = style.stroke_scale;
  let line_height = if presentation {
    word_chart_symbol_line_height
  } else {
    word_chart_natural_line_height
  };
  let value_style = chart_layout_text(&style.value_label, presentation);
  let value_vertical = metrics.vertical_metrics_for_text("0", value_style.as_ref());
  let value_line = line_height(value_vertical);
  let plot_top = if presentation {
    measured_plot_top.unwrap_or_else(|| {
      presentation_plot_top(
        frame,
        device,
        value_line,
        word_scatter_title_band(chart, style, metrics),
      )
    })
  } else {
    plot_top
  };
  let value_gap = if presentation {
    value_line * 0.5 + powerpoint_major_tick_length(value_vertical)
  } else {
    value_line * 0.76
  };
  let plot_left = frame.x_pt + 6.5 * device + maximum_value_width + value_gap;
  let plot_right = frame.x_pt + frame.width_pt - 11.0 * device;
  let legend_band = if chart.legend_position == Some(ChartLegendPosition::Bottom) {
    let slot =
      word_chart_symbol_line_height(metrics.vertical_metrics_for_text("Mg", &style.legend)) * 0.9;
    word_bottom_legend_reservation_with_slot(frame, chart, style, scale, metrics, slot)
  } else {
    0.0
  };
  let initial_height = frame.y_pt + frame.height_pt - 11.0 * device - legend_band - plot_top;
  let available_width = plot_right - plot_left;
  if initial_height <= 0.0 || available_width <= 0.0 {
    return None;
  }
  // Measure the complete band at the authored size. Rounding the em to a
  // printer dot here moves both the plot edge and the rotation center.
  let design = chart_layout_text(label_style, presentation);
  let label_style = design.as_ref();
  let vertical = metrics.vertical_metrics_for_text("0", label_style);
  let natural_line = line_height(vertical);
  let (admission_width, admission_line) = if presentation {
    // Test the first date for admission, then fit the widest visible label.
    (
      word_chart_tick_label_width(&ticks[0].text, label_style, metrics),
      natural_line,
    )
  } else {
    let maximum_width = ticks
      .iter()
      .map(|tick| word_chart_tick_label_width(&tick.text, label_style, metrics))
      .fold(0.0_f32, f32::max);
    (maximum_width, natural_line)
  };
  // Office inflates both dimensions by 1.2 for admission only. The divisor
  // is the number of dates before accounting for endpoint overhangs.
  let admission_width = admission_width * 1.2;
  let admission_line = admission_line * 1.2;
  let original_count = ticks.len();
  let first_interval = ticks.get(1).map(|tick| tick.position - ticks[0].position);
  let mut increment_budget = 500;
  if presentation && axis.major_unit.is_none() {
    // Admit calendar ticks before measuring the endpoint overhang. An
    // automatic label may turn through 90 degrees, so its smallest pitch is
    // one natural line. Fixed rotations retain their projected pitch.
    let angle = authored.abs();
    let fixed_diagonal = !automatic && angle > f32::EPSILON && angle < 90.0;
    let pitch = if fixed_diagonal {
      admission_line / angle.to_radians().sin()
    } else if automatic || angle >= 90.0 {
      admission_line
    } else {
      admission_width
    };
    let capacity = (available_width / pitch.max(f32::EPSILON)).floor().max(1.0) as usize;
    if ticks.len() > capacity {
      // Fixed diagonal captions repeatedly halve the admitted tick count.
      // Horizontal and vertical captions use the full available count.
      let capacity = if fixed_diagonal {
        let stride = original_count.div_ceil(capacity).next_power_of_two();
        original_count.div_ceil(stride)
      } else {
        capacity
      };
      increment_budget = capacity.clamp(2, 500);
      ticks = date_axis_ticks_with_maximum_auto_increment_count(chart, increment_budget)?;
      if ticks.len() > capacity && increment_budget > 2 {
        // The ordinary calendar budget can round to a finer interval. Try
        // a smaller budget only when the first set still exceeds capacity.
        let mut low = 2;
        let mut high = increment_budget - 1;
        while low < high {
          let mid = low + (high - low).div_ceil(2);
          if date_axis_ticks_with_maximum_auto_increment_count(chart, mid)?.len() <= capacity {
            low = mid;
          } else {
            high = mid - 1;
          }
        }
        increment_budget = low;
        ticks = date_axis_ticks_with_maximum_auto_increment_count(chart, low)?;
      }
    }
  }
  // Coarser majors retain the original date pitch. A two-day increment
  // occupies two daily slots, including the half slots at the endpoints.
  let spacing = if ticks.len() < original_count
    && ticks.len() > 1
    && let Some(interval) = first_interval.filter(|span| *span > 0.0)
  {
    available_width / original_count as f32
      * ((ticks[1].position - ticks[0].position) / interval) as f32
  } else {
    available_width / ticks.len() as f32
  };
  let rotation = if automatic && ticks.len() == 1 {
    0.0
  } else if automatic {
    automatic_category_label_rotation(admission_width, admission_line, spacing)
  } else {
    authored
  };
  if !presentation && rotation.abs() >= 90.0 {
    return None;
  }
  let offset = axis
    .label_offset
    .as_ref()
    .and_then(|v| v.val)
    .unwrap_or(100);
  let label_gap = if !paint_labels {
    0.0
  } else if presentation {
    powerpoint_rotated_label_gap(vertical, natural_line, offset as f32 / 100.0)
  } else {
    natural_line * (0.27 + offset as f32 / 400.0)
  };
  let mut lines = ticks
    .iter()
    .map(|tick| vec![tick.text.clone()])
    .collect::<Vec<_>>();
  let mut alignment_widths: Vec<_> = ticks
    .iter()
    .map(|tick| {
      (!paint_labels).then(|| word_chart_tick_label_width(&tick.text, label_style, metrics))
    })
    .collect();
  if rotation.abs() > f32::EPSILON {
    // The native date-axis caller passes half the initial axis height into
    // the generated label. CHART 0x101370 inverts its rotated rectangle
    // while retaining one natural line; the axis gap is outside that box.
    let (sin, cos) = rotation.to_radians().sin_cos();
    let maximum_width = ((initial_height * 0.5 - natural_line * cos.abs()) / sin.abs()).max(0.0);
    for (index, text) in ticks.iter().enumerate() {
      if word_chart_tick_label_width(&text.text, label_style, metrics) <= maximum_width {
        continue;
      }
      let overflow = properties.and_then(|p| p.body_properties.vertical_overflow);
      if !matches!(
        overflow,
        Some(a::TextVerticalOverflowValues::Ellipsis | a::TextVerticalOverflowValues::Clip)
      ) {
        return None;
      }
      // A shallow native box retains at least one grapheme. Its generated
      // ellipsis may protrude beyond the requested width, like the ordinary
      // diagonal category-label owner.
      let first_end = icu_segmenter::GraphemeClusterSegmenter::new()
        .segment_str(&text.text)
        .nth(1)
        .unwrap_or(text.text.len());
      let mut minimum = text.text[..first_end].to_string();
      if overflow == Some(a::TextVerticalOverflowValues::Ellipsis) {
        minimum.push('…');
      }
      let maximum_width = maximum_width.max(metrics.measure_text(&minimum, label_style));
      let wrapped = word_chart_text_lines(&text.text, label_style, maximum_width, metrics);
      let first = wrapped.first()?;
      let visible = if overflow == Some(a::TextVerticalOverflowValues::Ellipsis) {
        ellipsize_chart_line(first, maximum_width, label_style, metrics)
      } else {
        first.clone()
      };
      if let Some(prefix) = visible.strip_suffix('\u{2026}') {
        alignment_widths[index] = Some(word_chart_tick_label_width(prefix, label_style, metrics));
      }
      lines[index] = vec![visible];
    }
  }
  let maximum_width = lines
    .iter()
    .enumerate()
    .map(|(i, lines)| {
      alignment_widths[i]
        .unwrap_or_else(|| word_chart_tick_label_width(&lines[0], label_style, metrics))
    })
    .fold(0.0_f32, f32::max);
  let (sin, cos) = rotation.to_radians().sin_cos();
  let band_height = maximum_width * sin.abs() + natural_line * cos.abs() + label_gap;
  let bottom = frame.y_pt + frame.height_pt - legend_band;
  let mut plot_bottom = bottom - 6.5 * device - band_height;
  if presentation && next_to_axis(chart) {
    // A crossing inside the plot can already accommodate part or all of
    // the date labels. Keep the outer half of the last value label clear.
    let reserve = (6.0 * device).max(value_line * 0.5);
    let edge = bottom - 5.0 * device - reserve;
    let crossing = word_category_axis_crossing_value(chart.value_axis, scale);
    // Solve for the plot height at which the crossing reaches the caption
    // band. The value label reserve contributes only below the crossing.
    let fraction = value_y(crossing, scale, 0.0, 1.0);
    plot_bottom = if fraction > f32::EPSILON {
      let height = (plot_bottom - plot_top + reserve * (1.0 - fraction)) / fraction;
      (plot_top + height).min(edge)
    } else {
      edge
    };
  }
  Some(WordDateLabels {
    body: HorizontalCategoryLabels {
      lines,
      alignment_widths,
      rotation,
      natural_line,
      label_gap,
      band_height,
    },
    ticks,
    increment_budget,
    paint_labels,
    plot_left,
    plot_right,
    plot_top,
    plot_bottom,
    value_gap,
  })
}
