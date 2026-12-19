use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;

use crate::common::drawingml_image_effects::{self, ImageEffect, ImageEffectColorSpace};
use crate::common::{Color, Fill, GradientFill, PatternFill, Stroke};
use crate::model::{PageItem, RgbColor, TextStyle};

#[derive(Clone, Copy)]
pub(super) enum Drawing {
  Shape,
  Text,
  Picture,
  Chart,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Tone {
  Black,
  White,
  Gray,
}

impl Tone {
  fn rgb(self, color: RgbColor) -> RgbColor {
    let level = match self {
      Self::Black => 0,
      Self::White => 255,
      Self::Gray => drawingml_image_effects::srgb_luminance(color.r, color.g, color.b),
    };
    RgbColor {
      r: level,
      g: level,
      b: level,
    }
  }

  fn color(self, color: &mut Color) {
    let rgb = self.rgb(RgbColor {
      r: color.r,
      g: color.g,
      b: color.b,
    });
    [color.r, color.g, color.b] = [rgb.r, rgb.g, rgb.b];
  }

  fn pattern(self, pattern: &mut PatternFill) {
    self.color(&mut pattern.foreground);
    self.color(&mut pattern.background);
  }

  fn gradient(self, gradient: &mut GradientFill<'static>) {
    for stop in &mut gradient.stops {
      self.color(&mut stop.color);
    }
  }

  fn stroke(self, stroke: &mut Stroke<'static>) {
    self.color(&mut stroke.color);
    if let Some(pattern) = &mut stroke.pattern {
      self.pattern(pattern);
    }
    if let Some(gradient) = &mut stroke.gradient {
      self.gradient(gradient);
    }
  }
}

fn text_ink(style: &mut TextStyle, tone: Tone) {
  style.color = tone.rgb(style.color);
  style.outline_color = style.outline_color.map(|color| tone.rgb(color));
  style.underline_color = style.underline_color.map(|color| tone.rgb(color));
}

pub(super) fn black_text(style: &mut TextStyle) {
  text_ink(style, Tone::Black);
}

// Shape paint and standalone pictures share black ink and white fills.
// Picture samples and every chart color use their luminance. Apply this
// to the resolved paint so the worksheet switch never alters layout.
pub(super) fn paint_drawing(items: &mut [PageItem], drawing: Drawing) {
  let (ink, fill, image) = match drawing {
    Drawing::Shape => (Tone::Black, Tone::White, Tone::White),
    Drawing::Text => (Tone::Black, Tone::Black, Tone::Black),
    Drawing::Picture => (Tone::Black, Tone::White, Tone::Gray),
    Drawing::Chart => (Tone::Gray, Tone::Gray, Tone::Gray),
  };
  DrawingPaint {
    ink,
    fill,
    image,
    images: HashMap::new(),
  }
  .items(items);
}

struct DrawingPaint {
  ink: Tone,
  fill: Tone,
  image: Tone,
  images: HashMap<(Bytes, Tone), Option<Bytes>>,
}

impl DrawingPaint {
  fn items(&mut self, items: &mut [PageItem]) {
    for item in items {
      match item {
        PageItem::Text(text) => {
          text_ink(&mut text.style, self.ink);
          text.style.highlight = text.style.highlight.map(|color| self.fill.rgb(color));
          if let Some(fill) = &mut text.style.drawingml_underline_fill {
            self.fill(Arc::make_mut(fill), self.ink);
          }
        }
        PageItem::Image(image) => {
          self.raster(&mut image.data, &mut image.content_type, self.image);
        }
        PageItem::Group { items, .. } => self.items(items),
        PageItem::Path(path) => {
          self.fill(&mut path.fill, self.fill);
          if let Some(stroke) = &mut path.stroke {
            self.ink.stroke(stroke);
          }
        }
        PageItem::Rect(rect) => {
          rect.fill_color = rect.fill_color.map(|color| self.fill.rgb(color));
          if let Some(stroke) = &mut rect.stroke {
            stroke.color = self.ink.rgb(stroke.color);
          }
        }
        PageItem::Line(line) => line.color = self.ink.rgb(line.color),
        PageItem::LinkArea(_) => {}
      }
    }
  }

  fn fill(&mut self, fill: &mut Fill<'static>, tone: Tone) {
    match fill {
      Fill::Solid(color) => tone.color(color),
      Fill::Pattern(pattern) => tone.pattern(pattern),
      Fill::Gradient(gradient) => tone.gradient(gradient),
      Fill::Texture(texture) => self.raster(&mut texture.bytes, &mut texture.content_type, tone),
      Fill::None | Fill::Theme(_) | Fill::Image { .. } => {}
    }
  }

  fn raster(&mut self, bytes: &mut Bytes, content_type: &mut Option<String>, tone: Tone) {
    if tone == Tone::Gray
      && content_type.as_deref()
        == Some(crate::common::EXCEL_METAFILE_GRAYSCALE_BITMAP_CONTENT_TYPE)
    {
      // The EMF effect pass has already applied grayscale before reduction.
      return;
    }
    let data = self.images.entry((bytes.clone(), tone)).or_insert_with(|| {
      let effect = match tone {
        Tone::Gray => ImageEffect::Grayscale,
        _ => ImageEffect::ColorReplacement(tone.rgb(RgbColor::default())),
      };
      drawingml_image_effects::apply(
        bytes,
        content_type.as_deref(),
        &[effect],
        ImageEffectColorSpace::SourceSamples,
      )
      .map(Bytes::from)
    });
    if let Some(data) = data {
      *bytes = data.clone();
      *content_type = Some("image/png".to_owned());
    }
  }
}
