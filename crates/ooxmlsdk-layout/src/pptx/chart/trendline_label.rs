use super::{
  ChartFrame, PageItem, PlotRect, TextMetrics, TextStyle, apply_manual_text_layout, c, common_rect,
  fit_measured_cartesian_caption, lower_measured_chart_title,
};
use crate::render::chart::{
  chart_text_layout, format_chart_number, is_general_chart_number_format,
};

fn display_flags(trendline: &c::Trendline, worksheet_default: Option<bool>) -> (bool, bool) {
  let omitted = worksheet_default.unwrap_or(false);
  let unspecified = worksheet_default.unwrap_or(true);
  (
    trendline.display_equation.as_ref().map_or(omitted, |flag| {
      flag.val.map_or(unspecified, |value| value.as_bool())
    }),
    trendline
      .display_r_squared_value
      .as_ref()
      .map_or(omitted, |flag| {
        flag.val.map_or(unspecified, |value| value.as_bool())
      }),
  )
}

pub(crate) fn is_displayed(trendline: &c::Trendline, worksheet_default: Option<bool>) -> bool {
  let (equation, r_squared) = display_flags(trendline, worksheet_default);
  equation || r_squared
}

pub(super) struct Placement {
  pub frame: ChartFrame,
  pub end: (f32, f32),
  pub device: f32,
  pub worksheet: Option<WorksheetPlacement>,
}

pub(super) struct WorksheetPlacement {
  pub plot: PlotRect,
  pub default_display_flags: bool,
}

pub(super) fn lower(
  items: &mut Vec<PageItem>,
  placement: Placement,
  trendline: &c::Trendline,
  (slope, intercept, r_squared): (f64, f64, f64),
  style: &TextStyle,
  metrics: &mut TextMetrics,
) {
  let Placement {
    frame,
    end,
    device,
    worksheet,
  } = placement;
  let (show_equation, show_r_squared) = display_flags(
    trendline,
    worksheet
      .as_ref()
      .map(|worksheet| worksheet.default_display_flags),
  );
  let label = trendline.trendline_label.as_deref();
  let format_code = label
    .and_then(|label| label.numbering_format.as_ref())
    .map(|format| format.format_code.as_ref())
    .filter(|code| !is_general_chart_number_format(code));
  let mut lines = Vec::new();
  if show_equation {
    lines.push(linear_equation(slope, intercept, format_code));
  }
  if show_r_squared {
    lines.push(format!("R² = {}", format_number(r_squared, format_code)));
  }
  let text = lines.join("\n");
  let body = label
    .and_then(|label| label.text_properties.as_deref())
    .map(|properties| properties.body_properties.as_ref());
  let mut fitted = fit_measured_cartesian_caption(frame, &text, style, body, device, metrics);
  // The fitted box clears the regression endpoint by 6pt and centers on it
  // vertically. Factor offsets then move that box in chart units.
  fitted.bounds.left = end.0 - fitted.bounds.width - 6.0 * device;
  fitted.bounds.top = end.1 - fitted.bounds.height * 0.5;
  if let Some(worksheet) = worksheet {
    fitted.bounds.top = fitted.bounds.top.max(worksheet.plot.top + 6.0 * device);
  }
  fitted.bounds = apply_manual_text_layout(
    frame,
    fitted.bounds,
    chart_text_layout(label.and_then(|label| label.layout.as_deref())).unwrap_or_default(),
  );
  fitted.paint_clip = Some(common_rect(
    frame.x_pt,
    frame.y_pt,
    frame.width_pt,
    frame.height_pt,
  ));
  lower_measured_chart_title(items, &fitted, None);
}

fn linear_equation(slope: f64, intercept: f64, format_code: Option<&str>) -> String {
  let sign = if slope < 0.0 { "-" } else { "" };
  let coefficient = if slope.abs() == 1.0 {
    String::new()
  } else {
    format_number(slope.abs(), format_code)
  };
  let mut equation = format!("y = {sign}{coefficient}x");
  if intercept != 0.0 {
    equation.push_str(if intercept < 0.0 { " - " } else { " + " });
    equation.push_str(&format_number(intercept.abs(), format_code));
  }
  equation
}

pub(crate) fn format_number(value: f64, format_code: Option<&str>) -> String {
  if let Some(code) = format_code {
    return format_chart_number(value, Some(code));
  }
  if value == 0.0 {
    return "0".to_owned();
  }
  // General uses six positions for the unsigned fixed-point value and
  // at most four places after the decimal. Smaller and larger magnitudes
  // use a one-digit mantissa and a signed, two-digit exponent.
  if (0.0001..1_000_000.0).contains(&value) {
    let precision = (4 - value.log10().floor() as i32).clamp(0, 4) as usize;
    let fixed = format!("{value:.precision$}");
    let compact = if precision == 0 {
      &fixed
    } else {
      fixed.trim_end_matches('0').trim_end_matches('.')
    };
    if compact.len() <= 6 {
      return compact.to_owned();
    }
  }
  let scientific = format!("{value:.0e}");
  if let Some((mantissa, exponent)) = scientific.split_once('e')
    && let Ok(exponent) = exponent.parse::<i32>()
  {
    return format!("{mantissa}E{exponent:+03}");
  }
  scientific
}
