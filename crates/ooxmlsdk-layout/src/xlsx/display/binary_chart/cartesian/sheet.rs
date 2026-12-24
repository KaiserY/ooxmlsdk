//! BIFF chart sheets. All dimensions here are points on the unscaled
//! printer canvas. Excel places text and axes on a 192 dpi screen grid.
use super::super::{Chart, TextStyle, printer, remap_anchor, screen, text_style};
use super::{
  BLACK, CellRect, ChartData, ExcelImport, PIXEL, Paint, Plot, fill, outline, rectangle,
};
use crate::pptx::chart::{chart_guidance_line_ranges, chart_text_as_outlines};
use olecfsdk::xls::{ChartFontBasisRecord, ChartLegendFlags};

pub(super) fn font_size(basis: &ChartFontBasisRecord, frame: CellRect) -> f32 {
  // Fbi has a basis in twips. Chart sheets use the full frame and
  // realize the scaled font on a half-point grid.
  let scale =
    (frame.width_pt / f32::from(basis.x_basis)).min(frame.height_pt / f32::from(basis.y_basis));
  (f32::from(basis.height_basis) * scale * 2.)
    .round()
    .clamp(2., 818.)
    * 0.5
}

fn scaled_style(
  chart: &Chart,
  import: &ExcelImport,
  id: Option<u16>,
  frame: CellRect,
) -> TextStyle {
  let mut style = text_style(import, id);
  if let Some(basis) = chart.font_basis(id) {
    style.font_size_pt = font_size(basis, frame);
  }
  style
}

// In vertical mode Excel wraps the long categories at about 22% of the
// available height. This band also limits the inner plot.
fn vertical_label_width(height: f32) -> f32 {
  height * 0.22
}

pub(super) struct Layout {
  frame: CellRect,
  pub(super) plot: [f32; 4],
  angle: f32,
  legend: [f32; 4],
  key_widths: Vec<f32>,
  vertical_key: bool,
}

impl Layout {
  pub(super) fn measure(
    paint: &mut Paint<'_>,
    data: &ChartData<'_>,
    frame: CellRect,
    style: &TextStyle,
    tick_width: f32,
    key: &TextStyle,
    labels: &[String],
  ) -> Self {
    let chart = data.chart;
    let CellRect {
      x_pt: x,
      y_pt: y,
      width_pt: w,
      height_pt: h,
    } = frame;
    let f = style.font_size_pt;
    if data.days.is_some()
      && let (Some(pos), Some([ox, oy, ow, oh])) = (chart.plot, chart.saved_plot)
      && ow > 0
      && oh > 0
    {
      // Pos includes the labels. Varying its four margins independently
      // leaves a 44-pixel band for the side/bottom labels and 18 above.
      // The value labels can push the inner axes further into the plot.
      let value_margin = tick_width + 0.86 * f + 4. * PIXEL;
      let band = 44. * PIXEL;
      let left = value_margin.max(screen(w * pos.x1 as f32 / 4000.) + band);
      let right =
        w - value_margin.max(screen(w * (4000. - pos.x1 as f32 - pos.x2 as f32) / 4000.) + band);
      let top = (h * pos.y1 as f32 / (4000. * PIXEL)).ceil() * PIXEL + 18. * PIXEL;
      let bottom =
        h - screen(h * (4000. - pos.y1 as f32 - pos.y2 as f32) / 4000.) - band.max(1.44 * f + 1.5);
      let key_widths = labels
        .iter()
        .map(|name| paint.metrics.measure_text(name, key) + 3.75 * key.font_size_pt)
        .collect::<Vec<_>>();
      // The saved legend center follows the original AxisParent. Its
      // printed size is recalculated from the keys and their captions.
      let key_w = screen(key_widths.iter().sum::<f32>() + 9. * PIXEL);
      let key_h = screen(1.8 * key.font_size_pt);
      let legend = if let (Some(legend), Some(anchor)) = (chart.legend, chart.legend_position) {
        let cx = remap_anchor(
          anchor.x1 as f32 + legend.width as f32 / 2.,
          ox as f32,
          ow as f32,
          0.,
          w,
          left,
          right - left,
        );
        let cy = remap_anchor(
          anchor.y1 as f32 + legend.height as f32 / 2.,
          oy as f32,
          oh as f32,
          0.,
          h,
          top,
          bottom - top,
        );
        [
          x + screen(cx - key_w * 0.5 + PIXEL),
          y + screen(cy - key_h * 0.5 + PIXEL).max(0.),
          key_w,
          key_h,
        ]
      } else {
        [x + screen((w - key_w) * 0.5), y, key_w, key_h]
      };
      return Self {
        frame,
        plot: [x + left, y + top, x + right, y + bottom],
        angle: 0.,
        legend,
        key_widths,
        vertical_key: false,
      };
    }
    let widths: Vec<_> = data
      .categories
      .iter()
      .map(|t| paint.metrics.measure_text(t, style))
      .collect();
    let max_width = widths.iter().copied().fold(0., f32::max);
    let count = widths.len().max(1) as f32;
    let angle = chart
      .horizontal
      .label_rotation()
      .unwrap_or(if max_width + f > w / count { -45. } else { 0. });
    let vertical = angle.abs() == 90.;
    let side = chart.plot.is_none()
      && chart
        .legend
        .is_some_and(|l| l.flags.contains(ChartLegendFlags::AUTO_POSITION))
      && chart.legend_position.is_some_and(|p| p.x1 >= 2000);
    // Excel reserves the full screen advances at the chart font size
    // before drawing the key in the smaller printer font. At 10 pt,
    // sixteen Arial I and W differ by 320 pixels (8 versus 28 each).
    let vertical_key = side
      && chart
        .legend
        .is_some_and(|l| l.flags.contains(ChartLegendFlags::VERTICAL));
    let em = (f / PIXEL).round();
    let key_inset = super::side_legend_inset_px(chart, em);
    let key_widths = labels
      .iter()
      .map(|t| {
        if !side {
          return paint.metrics.measure_text(t, key) + 2. * key.font_size_pt;
        }
        super::screen_text_width(paint, t, style) + key_inset * PIXEL
      })
      .collect::<Vec<_>>();
    let key_w = screen(if vertical_key {
      key_widths.iter().copied().fold(0., f32::max)
    } else {
      key_widths.iter().sum()
    });
    // Estimate the legend and title bands from the screen font, before
    // rounding the label glyphs to the printer.
    let key_h = (1.72 * (key.font_size_pt / PIXEL).round()).floor() * PIXEL;
    let scatter_sheet = data.scatter.is_some() && chart.legend.is_none() && chart.plot.is_none();
    if side || scatter_sheet {
      let title_height = if data.title.is_empty() {
        0.
      } else {
        let title = chart.font_basis(chart.title.font);
        title.map_or(f, |b| font_size(b, frame))
      };
      let left_margin = screen(tick_width + if scatter_sheet { 1.6 } else { 1.575 } * f);
      // The edge labels are centered on the scatter endpoints. The value
      // axis can cross in the interior, or move to the right when reversed.
      let (left, trailing) = if let Some(axis) = &data.scatter {
        let half_label = screen(max_width * 0.5);
        let cross = axis.crossing(&chart.horizontal);
        let left = if cross == 0. {
          left_margin
        } else {
          7.5 + half_label
        };
        let right = if cross == 1. && axis.scale.reversed {
          left_margin + 7. * PIXEL
        } else if scatter_sheet {
          7.5 + half_label
        } else {
          27. * PIXEL + half_label
        };
        (left, right)
      } else {
        (left_margin, 23. * PIXEL)
      };
      let top = if title_height == 0. && chart.title.position.is_none() {
        screen(1.45 * f)
      } else {
        screen(3.45 * f + 1.5 * title_height.max(f))
      };
      let right = w - trailing - if side { key_w + 2. * PIXEL } else { 0. };
      let bottom = h - screen(3. * f);
      let key_h = if vertical_key {
        screen(1.5 * em * PIXEL * labels.len() as f32)
      } else {
        key_h
      };
      return Self {
        frame,
        plot: [x + left, y + top, x + right, y + bottom],
        angle,
        legend: [
          x + w - key_w - 2. * PIXEL,
          y + screen((top + bottom - key_h) * 0.5),
          key_w,
          key_h,
        ],
        key_widths,
        vertical_key,
      };
    }
    // Pos is the outer plot on the full chart-sheet grid. A deleted
    // axis retains its scale but no longer reserves a tick label band.
    if data.scatter.is_some()
      && let Some(p) = chart.plot
      && chart.horizontal.deleted()
      && chart.axes[0].deleted()
    {
      let left = x + screen(p.x1 as f32 * w / 4000.);
      let top = y + screen(p.y1 as f32 * h / 4000.);
      return Self {
        frame,
        plot: [
          left,
          top,
          left + screen(p.x2 as f32 * w / 4000.),
          top + screen(p.y2 as f32 * h / 4000.),
        ],
        angle,
        legend: [0.; 4],
        key_widths,
        vertical_key,
      };
    }
    let title = if data.title.is_empty() {
      0.
    } else {
      screen(f * 2.8)
    };
    let key_top = screen(12. + title);
    let key_bottom = if chart.legend.is_some() {
      key_top + key_h
    } else {
      title
    };
    let axis_caption = if chart.axes[0].title.text.is_empty() {
      0.
    } else {
      screen(1.75 * f)
    };
    let manual = chart.plot;
    // Pos describes the outer plot including tick labels, in 1/4000
    // units. Manual and automatic boxes use different title reserves.
    let (start, top, right, end) = if let Some(p) = manual {
      let dx = (w + 2. * PIXEL) / 4000.;
      let dy = (h + 18. * PIXEL) / 4000.;
      (
        p.x1 as f32 * dx,
        screen(8. + p.y1 as f32 * dy),
        screen((p.x1 as f32 + p.x2 as f32) * dx),
        h - 1. - (4000. - p.y1 as f32 - p.y2 as f32) * dy,
      )
    } else {
      (
        axis_caption + 9. * PIXEL,
        screen(key_bottom + 1.6 * f),
        w - 6.,
        h - if vertical { 0.8 * f } else { 0.77 * f },
      )
    };
    // A tilted category can extend farther left than the value labels.
    // Its own slot moves as the inner plot narrows.
    let (sin, cos) = angle.abs().to_radians().sin_cos();
    let base = start + tick_width + 1.25 * f;
    let mut left = base;
    for _ in 0..4 {
      let step = (right - left) / count;
      let overhang = if angle < 0. && !vertical {
        widths
          .iter()
          .enumerate()
          .map(|(i, width)| width * cos - (i as f32 + 0.5) * step)
          .fold(0., f32::max)
      } else {
        0.
      };
      left = screen(base.max(start + overhang + 1.45 * f));
    }
    let band = if vertical {
      vertical_label_width(h)
    } else {
      max_width * sin
    };
    let bottom = screen(end - band - if vertical { 0. } else { 1.75 * f });
    let (key_x, key_y) = if let (Some(legend), Some(pos), Some([ox, oy, ow, oh])) =
      (chart.legend, chart.legend_position, chart.saved_plot)
      && !legend.flags.contains(ChartLegendFlags::AUTO_POSITION)
      && ow != 0
      && oh != 0
    {
      (
        remap_anchor(
          pos.x1 as f32,
          ox as f32,
          ow as f32,
          0.,
          w,
          left,
          right - left,
        ) - 0.8 * f,
        remap_anchor(
          pos.y1 as f32,
          oy as f32,
          oh as f32,
          0.,
          h,
          top,
          bottom - top,
        ) - 2. * PIXEL,
      )
    } else {
      ((left + right - key_w) * 0.5 + 2. * PIXEL, key_top)
    };
    Self {
      frame,
      plot: [x + left, y + top, x + right, y + bottom],
      angle,
      legend: [x + screen(key_x), y + screen(key_y), key_w, key_h],
      key_widths,
      vertical_key,
    }
  }

  pub(super) fn captions(
    &self,
    paint: &mut Paint<'_>,
    import: &ExcelImport,
    data: &ChartData<'_>,
    plot: Plot,
    style: &TextStyle,
    nominal_size: f32,
  ) {
    let chart = data.chart;
    let frame = self.frame;
    let f = style.font_size_pt;
    let mut label = style.clone();
    let vertical = self.angle.abs() == 90.;
    if !vertical && self.angle != 0. {
      label.font_size_pt = nominal_size;
      label.kerning_minimum_size_pt = Some(f32::INFINITY);
      chart_text_as_outlines(&mut label);
    }
    for (i, text) in data.categories.iter().enumerate().filter(|_| {
      data.days.is_none()
        && !(data.scatter.is_some()
          && (chart.horizontal.deleted() || !chart.horizontal.labels_visible()))
    }) {
      let x = data.label_x(plot, i);
      if vertical {
        let lines =
          chart_guidance_line_ranges(text, vertical_label_width(frame.height_pt), false, |r| {
            paint.metrics.measure_text(&text[r], &label)
          });
        let longest = lines
          .iter()
          .map(|r| paint.metrics.measure_text(&text[r.clone()], &label))
          .fold(0., f32::max);
        for (j, line) in lines.iter().enumerate() {
          let offset = (j as f32 - (lines.len() as f32 - 1.) * 0.5) * f * 1.15;
          super::rotated(
            paint,
            (
              x + 0.35 * f + offset,
              plot.bottom + 0.63 * f + longest * 0.5,
            ),
            self.angle,
            0.5,
            &text[line.clone()],
            &label,
          );
        }
      } else if self.angle != 0. {
        crate::pptx::chart::excel_chart::push_oblique_category(
          &mut paint.items,
          paint.metrics,
          (x, plot.bottom),
          self.angle,
          text,
          &label,
        );
      } else {
        paint.text(x, plot.bottom + 1.5 * f, 0.5, text, &label);
      }
    }
    let axis = &chart.axes[0].title;
    if !axis.text.is_empty() {
      let mut style = scaled_style(chart, import, axis.font, frame);
      style.font_size_pt = printer(style.font_size_pt);
      let x = frame.x_pt
        + if chart.plot.is_some() {
          1.09 * f
        } else {
          1.77 * f
        };
      let center = (plot.top + plot.bottom) * 0.5
        + if chart.plot.is_some() {
          2. * PIXEL
        } else {
          5. * PIXEL
        };
      super::rotated(paint, (x, center), -90., 0.5, &axis.text, &style);
    }
    if !data.title.is_empty() {
      let mut style = scaled_style(
        chart,
        import,
        chart.title.font.or(chart.default_font),
        frame,
      );
      style.font_size_pt = printer(style.font_size_pt);
      let (x, y, anchor) =
        if data.scatter.is_some() && chart.automatic_title && chart.legend.is_none() {
          // Excel centers the localized placeholder before linking the
          // series name. A longer name keeps the same leading edge. Pos
          // translates that box in units of 1/4000 of the chart.
          let placeholder =
            crate::render::chart::automatic_chart_title(Some(import.styles.output_ui_language()));
          let width = super::screen_text_width(paint, placeholder, &style);
          let (dx, dy) = chart
            .title
            .position
            .filter(|p| p.top_left_mode == 2)
            .map_or((0., 0.), |p| {
              (
                screen(frame.width_pt * p.x1 as f32 / 4000.),
                screen(frame.height_pt * p.y1 as f32 / 4000.),
              )
            });
          (
            frame.x_pt + screen((frame.width_pt - width) * 0.5) + dx,
            frame.y_pt + 10. + 0.99 * style.font_size_pt + dy,
            0.,
          )
        } else {
          (
            frame.x_pt + frame.width_pt * 0.5 + 4. * PIXEL,
            frame.y_pt + 10. + 0.98 * style.font_size_pt,
            0.5,
          )
        };
      paint.text(x, y, anchor, data.title, &style);
    }
  }

  pub(super) fn legend(
    &self,
    paint: &mut Paint<'_>,
    import: &ExcelImport,
    data: &ChartData<'_>,
    mut style: TextStyle,
    labels: &[String],
  ) {
    let [x, y, w, h] = self.legend;
    let f = style.font_size_pt;
    // The chart key uses the lower printer dot at half-dot font sizes.
    let dot = crate::units::POINTS_PER_INCH / crate::units::OFFICE_FIXED_OUTPUT_DPI;
    style.font_size_pt = (f / dot - 0.5).ceil() * dot;
    if data.chart.legend_shadow {
      rectangle(paint, [x + 2., y + 2., w, h], Some(BLACK), None);
    }
    rectangle(
      paint,
      self.legend,
      fill(data.chart.legend_fill, Some(super::rgb(0xffffff))),
      outline(data.chart.legend_frame, 0.25),
    );
    let vertical = self.vertical_key;
    let row = if vertical {
      h / labels.len().max(1) as f32
    } else {
      h
    };
    let widest = if vertical {
      labels
        .iter()
        .map(|label| paint.metrics.measure_text(label, &style))
        .fold(0., f32::max)
    } else {
      0.
    };
    let mut next = if data.days.is_some() && !vertical {
      x + PIXEL
    } else if vertical {
      x
    } else {
      x + (w - self.key_widths.iter().sum::<f32>()) * 0.5
    };
    for (i, series) in data.chart.series.iter().enumerate() {
      let mid = if vertical {
        y + (data.legend_slot(i, vertical) as f32 + 0.5) * row
      } else {
        y + h * 0.5
      };
      if data.chart.columns.is_none() {
        let trace = super::TraceStyle::new(import, series, i);
        let label_width = if vertical {
          widest
        } else {
          paint.metrics.measure_text(&labels[i], &style)
        };
        let width = if vertical { w } else { self.key_widths[i] };
        let (start, sample, gap) = if data.days.is_some() && !vertical {
          let sample = 19.2;
          let gap = 2.1;
          (next + width - label_width - sample - gap, sample, gap)
        } else {
          trace.legend_sample(next, width, label_width, PIXEL, 1.)
        };
        if let Some((color, weight)) = trace.line {
          paint.line((start, mid), (start + sample, mid), weight, color);
        }
        paint.draw_marker(
          trace.marker,
          (start + sample * 0.5, mid),
          72.,
          trace.marker_width,
          1.,
        );
        paint.text(
          start + sample + gap,
          mid + if data.days.is_some() { 0.31 } else { 0.32 } * f,
          0.,
          &labels[i],
          &style,
        );
        if !vertical {
          next += width;
        }
        continue;
      }
      let palette = import
        .styles
        .binary_shape_color(0x08000000 | (24 + i as u32 % 32));
      rectangle(
        paint,
        [next + f, mid - 0.25 * f, 0.5 * f, 0.5 * f],
        fill(series.style.area, palette),
        outline(series.style.line, 1.),
      );
      paint.text(next + 1.7 * f, mid + 0.32 * f, 0., &labels[i], &style);
      if !vertical {
        next += self.key_widths[i] - PIXEL * (if data.chart.plot.is_some() { 6. } else { 8. });
      }
    }
  }
}
