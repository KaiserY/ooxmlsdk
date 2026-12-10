use super::{
  CellRect, DEFAULT_CHART_TEXT_CLIP_SLACK, clip_chart_items_to_rect, intersect_cell_paint_rect,
};
use crate::localization::office_empty_pivot_chart_guidance;
use crate::model::{PageItem, common_rect};
use crate::pptx::chart::pivot_buttons::PivotFieldButtons;
use crate::pptx::chart::{chart_guidance_line_ranges, push_chart_text_at_baseline};
use crate::text_layout::{drawingml_printer_text_portions, is_drawingml_printer_dash};
use crate::text_metrics::TextMetrics;
use crate::xlsx::ExcelImport;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart as c;

pub(super) fn field_buttons(
  import: &ExcelImport,
  chart: &c::ChartSpace,
  scale: f32,
) -> Option<PivotFieldButtons> {
  let (table, _) = super::super::pivot::chart_pivot_table(import, chart.pivot_source.as_deref()?)?;
  let options = chart
    .chart_space_extension_list
    .as_ref()?
    .chart_space_extension
    .iter()
    .find_map(|ext| match ext.chart_space_extension_choice.as_ref()? {
      c::ChartSpaceExtensionChoice::PivotOptions(options) => Some(options.as_ref()),
      _ => None,
    })?;
  if !options
    .drop_zones_visible
    .as_ref()
    .and_then(|flag| flag.val)
    .is_some_and(|value| value.as_bool())
  {
    return None;
  }
  let names = |enabled: Option<ooxmlsdk::simple_type::BooleanValue>, names: &[String]| {
    enabled
      .filter(|value| value.as_bool())
      .map_or_else(Vec::new, |_| names.to_vec())
  };
  let filters = options
    .drop_zone_filter
    .as_ref()
    .and_then(|flag| flag.val)
    .filter(|value| value.as_bool())
    .map_or_else(Vec::new, |_| {
      table
        .page_field_models
        .iter()
        .map(|field| field.field_name.clone())
        .collect()
    });
  let mut text_style = import.styles.default_chart_text_style();
  text_style.font_size_pt = 9.96 * scale;
  Some(PivotFieldButtons {
    filters,
    values: names(
      options.drop_zone_data.as_ref().and_then(|flag| flag.val),
      &table.data_field_names,
    ),
    categories: names(
      options
        .drop_zone_categories
        .as_ref()
        .and_then(|flag| flag.val),
      &table.row_field_names,
    ),
    series: names(
      options.drop_zone_series.as_ref().and_then(|flag| flag.val),
      &table.column_field_names,
    ),
    text_style,
  })
}

pub(super) fn push_empty_chart_labels(
  items: &mut Vec<PageItem>,
  import: &ExcelImport,
  name: Option<&str>,
  frame: CellRect,
  page: CellRect,
  scale: f32,
) {
  let clip = intersect_cell_paint_rect(
    frame,
    common_rect(page.x_pt, page.y_pt, page.width_pt, page.height_pt),
  );
  if clip.width_pt <= 0.0 || clip.height_pt <= 0.0 {
    return;
  }

  let language = Some(import.styles.output_ui_language());
  let ui_language = language.and_then(|tag| tag.split('-').next());
  let mut style = import.styles.default_chart_text_style();
  style.font_size_pt = 18.0 * scale;
  style.ligatures = Some(crate::common::OpenTypeLigatures::default());
  let (body_baseline, pitch, east_asian) = match ui_language {
    Some("ja") => {
      style.drawingml_japanese_font_family = Some("MS PGothic".into());
      (56.62, 23.4, true)
    }
    Some("ko") => {
      style.east_asia_font_family = Some("Malgun Gothic".into());
      (61.66, 31.2, true)
    }
    Some("zh") => (56.62, 23.4, true),
    _ => (55.66, 21.96, false),
  };
  let mut metrics = TextMetrics::new();
  let mut labels = Vec::new();
  let center = frame.x_pt + frame.width_pt / 2.0;
  let bottom = frame.y_pt + frame.height_pt;
  let title_baseline = frame.y_pt + 24.67 * scale;
  if let Some(name) = name
    && title_baseline + style.font_size_pt * 0.25 <= bottom
  {
    let mut bold = style.clone();
    bold.bold = true;
    let x = center - metrics.measure_text(name, &bold) / 2.0;
    push_chart_text_at_baseline(&mut labels, (x, title_baseline), name, &bold, &mut metrics);
  }

  let text = office_empty_pivot_chart_guidance(language);
  // A localized Latin resource uses its Latin face for the entire run.
  // Splitting accented letters into a separate font slot loses pair kerning.
  style.wordprocessingml_font_slots = east_asian;
  let width = frame.width_pt - 6.0 * scale;
  if width > 0.0 {
    // Match the widths the chart painter uses. Korean guidance keeps each
    // Hangul word together, while the other CJK languages permit character breaks.
    let lines = chart_guidance_line_ranges(text, width, ui_language == Some("ko"), |range| {
      metrics.measure_text(&text[range], &style)
    });
    for (index, range) in lines.into_iter().enumerate() {
      let baseline = frame.y_pt + (body_baseline + index as f32 * pitch) * scale;
      // Excel emits only complete guidance lines inside the chart frame.
      if baseline + pitch * scale / 4.0 > bottom {
        break;
      }
      let line = text[range].trim_end();
      // Excel centers the wrapped line, then admits each hyphen-delimited
      // printer portion independently on horizontal continuation pages.
      let portions = drawingml_printer_text_portions(line, is_drawingml_printer_dash)
        .map(|portion| (portion, metrics.measure_text(portion, &style)))
        .collect::<Vec<_>>();
      let width: f32 = portions.iter().map(|(_, width)| width).sum();
      let mut x = center - width / 2.0;
      for (portion, width) in portions {
        push_chart_text_at_baseline(&mut labels, (x, baseline), portion, &style, &mut metrics);
        x += width;
      }
    }
  }
  clip_chart_items_to_rect(
    &mut labels,
    clip,
    &mut metrics,
    super::ChartTextClipSlack {
      clip_vertically: true,
      ..DEFAULT_CHART_TEXT_CLIP_SLACK
    },
    &[],
  );
  items.extend(labels);
}
