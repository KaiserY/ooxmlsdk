use super::*;

pub(super) struct WordDateLabels {
  pub body: WordHorizontalCategoryLabels,
  pub ticks: Vec<ChartCategoryTick>,
  pub increment_budget: usize,
  pub paint_labels: bool,
  pub plot_left: f32,
  pub plot_right: f32,
  pub plot_bottom: f32,
  pub plot_top: f32,
}

pub(super) struct LabelSpace {
  pub frame: ChartFrame,
  pub plot_top: f32,
  pub value_label_width: f32,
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
    || chart.category_axis_shifted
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
  let value_line = line_height(metrics.vertical_metrics_for_text("0", &style.value_label));
  let plot_top = if presentation {
    frame.y_pt
      + (5.0 * device + value_line * 0.5).max(11.0 * device)
      + word_scatter_title_band(chart, style, metrics)
  } else {
    plot_top
  };
  let plot_left = frame.x_pt + 6.5 * device + maximum_value_width + value_line * 0.76;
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
  let natural_line = line_height(metrics.vertical_metrics_for_text("0", label_style));
  let maximum_width = ticks
    .iter()
    .map(|tick| word_chart_tick_label_width(&tick.text, label_style, metrics))
    .fold(0.0_f32, f32::max);
  // Word's date-axis measurement inflates both dimensions by 1.2 for
  // admission only (CHART 16.0.20527.20088, 0x533249..0x53328d).
  // The divisor is the number of dates, not the number of intervals. This
  // precedes the endpoint-label overhangs that narrow the painted plot.
  let original_count = ticks.len();
  let first_interval = ticks.get(1).map(|tick| tick.position - ticks[0].position);
  let mut increment_budget = 500;
  if presentation && axis.major_unit.is_none() {
    // Admit calendar ticks before measuring the endpoint overhang. An
    // automatic label may turn through 90 degrees, so its smallest pitch is
    // one natural line. Fixed rotations retain their projected pitch.
    let pitch = if automatic || authored.abs() >= 90.0 {
      natural_line
    } else if authored.abs() <= f32::EPSILON {
      maximum_width
    } else {
      natural_line / authored.to_radians().sin().abs()
    } * 1.2;
    let capacity = (available_width / pitch.max(f32::EPSILON)).floor().max(1.0) as usize;
    if ticks.len() > capacity {
      let mut low = 2;
      let mut high = capacity.clamp(2, 500);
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
    word_automatic_category_label_rotation(maximum_width * 1.2, natural_line * 1.2, spacing)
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
  let label_gap = if paint_labels {
    natural_line * (0.27 + offset as f32 / 400.0)
  } else {
    0.0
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
  Some(WordDateLabels {
    body: WordHorizontalCategoryLabels {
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
    plot_bottom: frame.y_pt + frame.height_pt - 6.5 * device - legend_band - band_height,
  })
}
