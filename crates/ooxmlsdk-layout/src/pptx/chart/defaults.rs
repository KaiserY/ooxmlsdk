use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart as c;
use ooxmlsdk::simple_type::BooleanValue;

/// Resolve producer-dependent booleans on the render-owned chart copy.
pub(in crate::pptx) fn apply(chart: &mut c::ChartSpace, legacy: bool) {
  let enabled = !legacy;
  if let Some(legend) = &mut chart.chart.legend {
    resolve_boolean(&mut legend.overlay, enabled, |element| &mut element.val);
  }
  let plot = &mut chart.chart.plot_area;
  for axis in &mut plot.plot_area_choice2 {
    let delete = match axis {
      c::PlotAreaChoice2::CategoryAxis(axis) => &mut axis.delete,
      c::PlotAreaChoice2::ValueAxis(axis) => &mut axis.delete,
      c::PlotAreaChoice2::DateAxis(axis) => &mut axis.delete,
      c::PlotAreaChoice2::SeriesAxis(axis) => &mut axis.delete,
    };
    // The axis still owns its scale, gridlines and series placement when
    // Office hides its line, ticks and captions.
    resolve_boolean(delete, enabled, |element| &mut element.val);
  }
  for group in &mut plot.plot_area_choice1 {
    let (vary, labels, series) = match group {
      c::PlotAreaChoice::LineChart(chart) => {
        // Only the series controls smoothing. Missing and empty c:smooth
        // both select straight lines for Office 2007 and curves from 2010.
        for series in &mut chart.line_chart_series {
          resolve_boolean(&mut series.smooth, enabled, |element| &mut element.val);
        }
        continue;
      }
      c::PlotAreaChoice::PieChart(chart) => (
        &mut chart.vary_colors,
        &mut chart.data_labels,
        &mut chart.pie_chart_series,
      ),
      c::PlotAreaChoice::Pie3DChart(chart) => (
        &mut chart.vary_colors,
        &mut chart.data_labels,
        &mut chart.pie_chart_series,
      ),
      c::PlotAreaChoice::DoughnutChart(chart) => (
        &mut chart.vary_colors,
        &mut chart.data_labels,
        &mut chart.pie_chart_series,
      ),
      c::PlotAreaChoice::OfPieChart(chart) => (
        &mut chart.vary_colors,
        &mut chart.data_labels,
        &mut chart.pie_chart_series,
      ),
      _ => continue,
    };
    resolve_boolean(vary, enabled, |element| &mut element.val);
    if let Some(labels) = labels {
      resolve_radial_labels(labels, enabled);
    }
    for series in series {
      if let Some(labels) = &mut series.data_labels {
        resolve_radial_labels(labels, enabled);
      }
    }
  }
}

fn resolve_boolean<T: Default>(
  element: &mut Option<T>,
  enabled: bool,
  value: impl FnOnce(&mut T) -> &mut Option<BooleanValue>,
) {
  if enabled {
    element.get_or_insert_with(T::default);
  }
  if let Some(element) = element {
    value(element).get_or_insert(enabled.into());
  }
}

fn resolve_radial_labels(labels: &mut c::DataLabels, enabled: bool) {
  let choice = &mut labels.data_labels_choice;
  if let Some(c::DataLabelsChoice::Delete(delete)) = choice {
    let value = delete.val.get_or_insert(enabled.into());
    if enabled && !value.as_bool() {
      *choice = Some(c::DataLabelsChoice::Sequence(Default::default()));
    }
  } else if enabled && choice.is_none() {
    *choice = Some(c::DataLabelsChoice::Sequence(Default::default()));
  }
  if let Some(c::DataLabelsChoice::Sequence(sequence)) = choice {
    // A modern series label definition starts with the modern defaults,
    // including when the chart group supplies a different selection.
    resolve_boolean(&mut sequence.show_legend_key, enabled, |element| {
      &mut element.val
    });
    resolve_boolean(&mut sequence.show_value, enabled, |element| {
      &mut element.val
    });
    resolve_boolean(&mut sequence.show_category_name, enabled, |element| {
      &mut element.val
    });
    resolve_boolean(&mut sequence.show_series_name, enabled, |element| {
      &mut element.val
    });
    resolve_boolean(&mut sequence.show_percent, enabled, |element| {
      &mut element.val
    });
  }
  for label in &mut labels.data_label {
    for choice in &mut label.data_label_choice {
      match choice {
        c::DataLabelChoice::Delete(delete) => {
          delete.val.get_or_insert(enabled.into());
        }
        c::DataLabelChoice::Sequence(sequence) => {
          // An individual point only replaces its authored components.
          for value in [
            sequence
              .show_legend_key
              .as_mut()
              .map(|element| &mut element.val),
            sequence.show_value.as_mut().map(|element| &mut element.val),
            sequence
              .show_category_name
              .as_mut()
              .map(|element| &mut element.val),
            sequence
              .show_series_name
              .as_mut()
              .map(|element| &mut element.val),
            sequence
              .show_percent
              .as_mut()
              .map(|element| &mut element.val),
          ]
          .into_iter()
          .flatten()
          {
            value.get_or_insert(enabled.into());
          }
        }
      }
    }
  }
}
