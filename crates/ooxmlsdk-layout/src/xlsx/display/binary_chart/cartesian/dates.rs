//! BIFF AxcExt day axes. The source range may extend beyond the populated
//! dates. Empty cells have no slot and a missing day still occupies one.
use super::super::{Chart, TextStyle, scatter_x};
use super::{ChartData, ExcelImport, PIXEL, Paint, Plot, Series};
use olecfsdk::xls::ChartAxisOptionFlags as Flags;

#[derive(Clone, Copy)]
pub(in crate::xlsx::display::binary_chart) struct DayAxis {
  first: u32,
  pub(in crate::xlsx::display::binary_chart) count: usize,
  step: Option<usize>,
  number_format: Option<u16>,
}

impl DayAxis {
  pub(in crate::xlsx::display::binary_chart) fn new(
    chart: &Chart,
    import: &ExcelImport,
    primary: &Series,
  ) -> Option<Self> {
    let opts = chart.category_options?;
    if !opts.flags.contains(Flags::IS_DATE) || opts.base_unit != 0 || opts.major_unit != 0 {
      return None;
    }
    // MS-XLS AxcExt.fAutoDate can coexist with fDateAxis even when
    // the source is ordinary numbers, including fractional percentages.
    if opts.flags.contains(Flags::DEFAULT_DATE_SETTINGS)
      && let Some(code) = super::super::linked_number_format(import, primary, 2, 0, None)
      && !calendar_format(code)
    {
      return None;
    }
    let mut days = chart
      .series
      .iter()
      .flat_map(|s| (0..s.count).filter_map(move |i| day(import, s, i)));
    let start = days.next()?;
    let (mut first, mut last) = days.fold((start, start), |(lo, hi), d| (lo.min(d), hi.max(d)));
    if !opts.flags.contains(Flags::DEFAULT_MINIMUM) {
      first = opts.minimum_category.into();
    }
    if !opts.flags.contains(Flags::DEFAULT_MAXIMUM) {
      last = opts.maximum_category.into();
    }
    let count = last.checked_sub(first)? as usize + 1;
    let step = (!opts.flags.contains(Flags::DEFAULT_MAJOR))
      .then(|| usize::from(opts.major_unit_value.max(1)));
    let number_format = chart
      .horizontal
      .number_format
      .or(primary.links[2].number_format);
    Some(Self {
      first,
      count,
      step,
      number_format,
    })
  }

  pub(in crate::xlsx::display::binary_chart) fn slot(
    self,
    import: &ExcelImport,
    series: &Series,
    point: usize,
  ) -> Option<usize> {
    let offset = day(import, series, point)?.checked_sub(self.first)? as usize;
    (offset < self.count).then_some(offset)
  }
}

fn calendar_format(code: &str) -> bool {
  use ooxmlsdk_formula::calc::number_format::{NumberFormatAtom, number_format_atoms};
  number_format_atoms(code).is_some_and(|atoms| {
    atoms.iter().any(|atom| {
      matches!(
        atom,
        NumberFormatAtom::Syntax('y' | 'Y' | 'm' | 'M' | 'd' | 'D')
      )
    })
  })
}

fn day(import: &ExcelImport, series: &Series, point: usize) -> Option<u32> {
  if series.links[2].source.is_none() && series.categories.is_empty() {
    return None;
  }
  let serial = scatter_x(import, series, point.try_into().ok()?)?;
  ooxmlsdk_formula::calc::datetime::is_displayable_calendar_day(
    serial.floor() as i64,
    import.styles.date_system,
  )
  .then_some(serial as u32)
}

// On the chart sheet automatic day ticks use a budget of 31 intervals.
// Excel changes units at 31, 62 and 217 inclusive day slots. The saved
// major-unit value can be stale even when both date endpoints match.
fn sheet_day_step(slots: usize) -> Option<usize> {
  [1, 2, 7, 14].into_iter().find(|&days| slots < 31 * days)
}

pub(super) struct Labels {
  angle: f32,
  label_size: f32,
  major: u8,
  pub(super) position: u8,
  pub(super) extent: [f32; 2],
  ticks: Vec<(usize, String)>,
  sheet: bool,
}

impl Labels {
  pub(super) fn measure(
    paint: &mut Paint<'_>,
    import: &ExcelImport,
    data: &ChartData<'_>,
    style: &TextStyle,
    screen_width: f32,
    sheet: bool,
  ) -> Option<Self> {
    let axis = data.days?;
    let ticks = data.chart.horizontal.ticks?;
    let styles = &import.styles;
    let locale = styles.output_format_locale();
    let code = axis
      .number_format
      .and_then(|idx| styles.number_format_code(idx.into()))
      .or_else(|| styles.number_format_code(if locale == Some("zh-CN") { 31 } else { 14 }));
    let label = |slot: usize| {
      crate::xlsx::print::rendered_number_text_for_locale(
        &(axis.first + slot as u32).to_string(),
        code,
        None,
        styles.date_system,
        locale,
      )
      .0
    };
    let em = style.font_size_pt / PIXEL;
    let width = |paint: &mut Paint<'_>, text: &str| paint.metrics.measure_text(text, style) / PIXEL;
    let longest = width(paint, &label(0)).max(width(paint, &label(axis.count - 1)));
    let step = if sheet {
      axis.step.or_else(|| sheet_day_step(axis.count))
    } else {
      axis.step
    };
    let labels = if sheet {
      axis.count.div_ceil(step.unwrap_or(1))
    } else {
      axis.count
    };
    let angle =
      data
        .chart
        .horizontal
        .label_rotation()
        .unwrap_or(if longest * labels as f32 > screen_width {
          -45.
        } else {
          0.
        });
    let (s, c) = angle.to_radians().sin_cos();
    let (s, c) = (s.abs(), c.abs());
    let line = (1.5 * em).round();
    // Project the text advance and the line box separately onto
    // the integer screen grid before reserving the plot margins.
    let extent = [
      (longest * c).floor() + (line * s).floor(),
      (longest * s).floor() + (line * c).floor(),
    ];
    let plot_width = screen_width - extent[0] - 30.;
    let pitch = if s > 0. {
      (1.2 * em / s).min(longest)
    } else {
      longest + em
    };
    let capacity = (plot_width / pitch.max(1.)).floor().max(1.) as usize;
    let step = step
      .unwrap_or_else(|| axis.count.div_ceil(capacity))
      .max(axis.count.div_ceil(4096));
    let position = ticks.label_position;
    let major = ticks.major_tick_type;
    let ticks = (0..axis.count)
      .step_by(step)
      .map(|slot| (slot, label(slot)))
      .collect();
    Some(Self {
      angle,
      sheet,
      extent: if position == 0 { [0.; 2] } else { extent },
      ticks,
      position,
      major,
      label_size: style.font_size_pt,
    })
  }

  pub(super) fn draw(
    &self,
    paint: &mut Paint<'_>,
    plot: Plot,
    zero: f32,
    style: &TextStyle,
    zoom: f32,
  ) {
    let mut label = style.clone();
    if self.angle != 0. {
      crate::pptx::chart::chart_text_as_outlines(&mut label);
    }
    for (i, text) in &self.ticks {
      let mut x = plot.left + *i as f32 * plot.step;
      if *i > 0 {
        x = super::super::printer(x);
      }
      let len = if self.sheet {
        self.label_size * 0.6
      } else {
        3. * zoom
      };
      let (start, end) = match self.major {
        1 => (-len, 0.),
        2 => (0., len),
        3 => (-len * 0.5, len * 0.5),
        _ => (0., 0.),
      };
      if start != end {
        paint.line(
          (x, zero + start),
          (x, zero + end),
          0.25 * zoom,
          super::BLACK,
        );
      }
      let baseline = match self.position {
        0 => continue,
        1 => plot.bottom,
        2 => plot.top - self.extent[1] * PIXEL * zoom,
        _ => zero,
      };
      let anchor = if self.angle < 0. {
        1.
      } else if self.angle > 0. {
        0.
      } else {
        0.5
      };
      let inset = -self.angle.to_radians().sin() * 0.39 * label.font_size_pt;
      let at = (
        plot.x(*i) + inset,
        baseline
          + if self.sheet {
            1.5 * label.font_size_pt - 3.
              + crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI
          } else {
            1.5 * self.label_size * zoom
          },
      );
      super::rotated(paint, at, self.angle, anchor, text, &label);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::sheet_day_step;

  #[test]
  fn automatic_chart_sheet_ticks_include_both_dates() {
    for (last_offset, spacing) in [
      (29, 1),
      (30, 2),
      (60, 2),
      (61, 7),
      (215, 7),
      (216, 14),
      (294, 14),
    ] {
      assert_eq!(sheet_day_step(last_offset + 1), Some(spacing));
    }
  }
}
