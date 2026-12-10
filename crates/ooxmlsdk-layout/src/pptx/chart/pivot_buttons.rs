use super::{
  ChartFrame, PageItem, PlotRect, RgbColor, TextMetrics, TextStyle, push_chart_box,
  push_chart_text_at_baseline, solid_chart_shape_style, word_chart_tick_label_width,
};

const BUTTON_HEIGHT_PT: f32 = 175_000.0 / 12_700.0;
const BUTTON_BAND_GAP_PT: f32 = 6.0;
const BUTTON_BORDER_PT: f32 = 0.75;

#[derive(Clone, Debug)]
pub(crate) struct PivotFieldButtons {
  pub filters: Vec<String>,
  pub values: Vec<String>,
  pub categories: Vec<String>,
  pub series: Vec<String>,
  pub text_style: TextStyle,
}

impl PivotFieldButtons {
  pub(super) fn plot_frame(&self, frame: ChartFrame, scale: f32) -> ChartFrame {
    let band = (BUTTON_HEIGHT_PT + BUTTON_BAND_GAP_PT) * scale;
    let top =
      band * (u8::from(!self.filters.is_empty()) + u8::from(!self.values.is_empty())) as f32;
    let bottom = band * u8::from(!self.categories.is_empty()) as f32;
    ChartFrame {
      y_pt: frame.y_pt + top,
      height_pt: (frame.height_pt - top - bottom).max(0.0),
      ..frame
    }
  }

  pub(super) fn series_band(&self, scale: f32) -> f32 {
    self.series.len() as f32 * BUTTON_HEIGHT_PT * scale
      + BUTTON_BORDER_PT * scale * u8::from(!self.series.is_empty()) as f32
  }

  pub(super) fn series_width(
    &self,
    legend_width: f32,
    scale: f32,
    metrics: &mut TextMetrics,
  ) -> f32 {
    if self.series.is_empty() {
      return legend_width;
    }
    self
      .series
      .iter()
      .map(|caption| self.button_width(caption, true, scale, metrics))
      .fold(legend_width, f32::max)
      + 2.0 * BUTTON_BORDER_PT * scale
  }

  pub(super) fn lower_series(
    &self,
    items: &mut Vec<PageItem>,
    mut bounds: PlotRect,
    scale: f32,
    metrics: &mut TextMetrics,
  ) {
    let inset = BUTTON_BORDER_PT * scale;
    bounds.left += inset;
    bounds.top += inset;
    bounds.width -= 2.0 * inset;
    bounds.height = BUTTON_HEIGHT_PT * scale;
    for caption in &self.series {
      self.lower_button(items, bounds, caption, scale, metrics);
      bounds.top += bounds.height;
    }
  }

  pub(super) fn lower_axis_buttons(
    &self,
    items: &mut Vec<PageItem>,
    frame: ChartFrame,
    scale: f32,
    metrics: &mut TextMetrics,
  ) {
    let gap = BUTTON_BAND_GAP_PT * scale;
    let height = BUTTON_HEIGHT_PT * scale;
    let top = frame.y_pt + gap;
    let value_top = top + (height + gap) * u8::from(!self.filters.is_empty()) as f32;
    for (captions, inset, y, dropdown) in [
      (&self.filters, 4.0, top, true),
      (&self.values, 8.0, value_top, false),
      (
        &self.categories,
        8.0,
        frame.y_pt + frame.height_pt - gap - height,
        true,
      ),
    ] {
      let mut left = frame.x_pt + inset * scale;
      for caption in captions {
        let width = self.button_width(caption, dropdown, scale, metrics);
        self.lower_button(
          items,
          PlotRect {
            left,
            top: y,
            width,
            height,
          },
          caption,
          scale,
          metrics,
        );
        left += width;
      }
    }
  }

  fn button_width(&self, text: &str, dropdown: bool, scale: f32, metrics: &mut TextMetrics) -> f32 {
    let width = word_chart_tick_label_width(text, &self.text_style, metrics);
    // The printed button keeps its screen-sized frame and drop-down reserve.
    let (padding, minimum) = if dropdown { (11.25, 28.5) } else { (2.25, 0.0) };
    let screen_dot = 0.75 * scale;
    ((width + padding * scale).max(minimum * scale) / screen_dot).ceil() * screen_dot
  }

  fn lower_button(
    &self,
    items: &mut Vec<PageItem>,
    bounds: PlotRect,
    caption: &str,
    scale: f32,
    metrics: &mut TextMetrics,
  ) {
    let white = RgbColor {
      r: 255,
      g: 255,
      b: 255,
    };
    let border = RgbColor {
      r: 217,
      g: 217,
      b: 217,
    };
    push_chart_box(
      items,
      bounds,
      &solid_chart_shape_style(Some(white), Some((border, BUTTON_BORDER_PT))).into(),
      scale,
    );
    push_chart_text_at_baseline(
      items,
      (bounds.left + 0.08 * scale, bounds.top + 11.04 * scale),
      caption,
      &self.text_style,
      metrics,
    );
  }
}
