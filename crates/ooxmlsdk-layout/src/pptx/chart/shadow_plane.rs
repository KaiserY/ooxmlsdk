//! Unlit, perspective-correct shadow texture shared by Office chart scenes.
use super::word_pie_scene::edge;
use crate::common::drawingml_image_effects::{
  EffectRasterScale, GlowSpreadKernel, ResolvedEffectColor, chart_shadow_texture,
};
use crate::common::drawingml_shape_raster::PageToRasterMapping;
use image::{Rgba, RgbaImage};

pub(super) const TEXTURE_SIZE: u32 = 512;

#[derive(Clone, Copy)]
pub(super) struct PlaneVertex {
  pub point: [f64; 2],
  pub texture: [f64; 3],
}

pub(super) struct ImagePlane {
  pub vertices: [PlaneVertex; 4],
  pub image: RgbaImage,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Shadow {
  pub radius_px: f32,
  pub color: ResolvedEffectColor,
}

pub(super) fn blur_texture(
  image: &mut RgbaImage,
  shadow: Shadow,
  model_scale: [f32; 2],
  independent_color_coverage: bool,
  spread_kernel: GlowSpreadKernel,
) {
  // The parsed radius is in 96-DPI pixels. Native source geometry is in
  // model units, independently of the chart's output DPI and fitted camera.
  let radius_px = shadow.radius_px * 72.0 / 96.0 * model_scale[0];
  *image = chart_shadow_texture(
    image,
    radius_px,
    EffectRasterScale {
      x: 1.0,
      y: model_scale[1] / model_scale[0],
    },
    shadow.color,
    independent_color_coverage,
    spread_kernel,
  );
}

impl ImagePlane {
  pub(super) fn affine_fill(&self) -> Option<crate::common::Fill<'static>> {
    use crate::common::drawingml_image_effects::encode_effect_png;
    use crate::common::{BlipCompressionState, Fill, Point, Pt, Size, TextureFill, Transform};

    let [origin, right, _, bottom] = self.vertices.map(|vertex| vertex.point);
    // The occupied rectangle can use a fraction of either texture axis.
    // Map that rectangle to the receiver even when depth runs backwards.
    let [uv, u, _, v] = self.vertices.map(|vertex| vertex.texture);
    let du = u[0] - uv[0];
    let dv = v[1] - uv[1];
    if du == 0.0 || dv == 0.0 {
      return None;
    }
    let axis = |i: usize| {
      let x = (right[i] - origin[i]) / du;
      let y = (bottom[i] - origin[i]) / dv;
      (
        x as f32,
        y as f32,
        (origin[i] - x * uv[0] - y * uv[1]) as f32,
      )
    };
    let (m11, m21, dx) = axis(0);
    let (m12, m22, dy) = axis(1);
    Some(Fill::Texture(Box::new(TextureFill {
      bytes: encode_effect_png(&self.image)?.into(),
      content_type: Some("image/png".to_owned()),
      tile_size: Size {
        width: Pt(1.0),
        height: Pt(1.0),
      },
      raster_sample_size: None,
      origin: Point {
        x: Pt(0.0),
        y: Pt(0.0),
      },
      transform: Transform {
        m11,
        m12,
        m21,
        m22,
        dx: Pt(dx),
        dy: Pt(dy),
      },
      alt_text: None,
      blip_compression_state: BlipCompressionState::default(),
    })))
  }

  pub(super) fn rasterize(&self, mapping: PageToRasterMapping) -> Option<RgbaImage> {
    let mut image = RgbaImage::new(mapping.width_px, mapping.height_px);
    self.rasterize_samples(mapping, false, |x, y, mask, color| {
      image.put_pixel(
        x,
        y,
        Rgba([
          (color[0] * 255.0 / color[3]).round().clamp(0.0, 255.0) as u8,
          (color[1] * 255.0 / color[3]).round().clamp(0.0, 255.0) as u8,
          (color[2] * 255.0 / color[3]).round().clamp(0.0, 255.0) as u8,
          (color[3] * f64::from(mask.count_ones()) / 8.0)
            .round()
            .clamp(0.0, 255.0) as u8,
        ]),
      );
    })?;
    Some(image)
  }

  pub(super) fn rasterize_samples(
    &self,
    mapping: PageToRasterMapping,
    centroid: bool,
    mut paint: impl FnMut(u32, u32, u8, [f64; 4]),
  ) -> Option<()> {
    use crate::common::drawingml_3d::DIRECT3D_STANDARD_8_SAMPLES as SAMPLES;
    let mut vertices = self.vertices.map(|mut vertex| {
      vertex.point = [
        vertex.point[0] * f64::from(mapping.scale_x) + f64::from(mapping.translate_x),
        vertex.point[1] * f64::from(mapping.scale_y) + f64::from(mapping.translate_y),
      ];
      vertex
    });
    if edge(vertices[0].point, vertices[1].point, vertices[2].point) < 0.0 {
      vertices.reverse();
    }
    let area = edge(vertices[0].point, vertices[1].point, vertices[2].point);
    if !area.is_finite() || area <= f64::EPSILON {
      return None;
    }
    let edges: [_; 4] = std::array::from_fn(|i| (vertices[i].point, vertices[(i + 1) % 4].point));
    let inclusive = edges.map(|(a, b)| b[1] < a[1] || (b[1] == a[1] && b[0] > a[0]));
    let barycentric = [
      (vertices[1].point, vertices[2].point),
      (vertices[2].point, vertices[0].point),
      (vertices[0].point, vertices[1].point),
    ];
    let low = |axis: usize| {
      vertices
        .iter()
        .map(|v| v.point[axis])
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0) as u32
    };
    let high = |axis: usize, limit: u32| {
      vertices
        .iter()
        .map(|v| v.point[axis])
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .clamp(0.0, f64::from(limit)) as u32
    };
    for y in low(1)..high(1, mapping.height_px) {
      for x in low(0)..high(0, mapping.width_px) {
        let mut mask = 0u8;
        for (i, (sx, sy)) in SAMPLES.into_iter().enumerate() {
          let point = [f64::from(x) + f64::from(sx), f64::from(y) + f64::from(sy)];
          if edges.iter().enumerate().all(|(i, &(a, b))| {
            let e = edge(a, b, point);
            e > 0.0 || (e == 0.0 && inclusive[i])
          }) {
            mask |= 1 << i;
          }
        }
        if mask == 0 {
          continue;
        }
        // Centroid interpolation uses the first covered sample at the
        // boundary. At grazing angles the center can miss the caster.
        let (sx, sy) = if centroid && mask != u8::MAX {
          SAMPLES[mask.trailing_zeros() as usize]
        } else {
          (0.5, 0.5)
        };
        let center = [f64::from(x) + f64::from(sx), f64::from(y) + f64::from(sy)];
        let weights = barycentric.map(|(a, b)| edge(a, b, center) / area);
        let uvw: [f64; 3] =
          std::array::from_fn(|axis| (0..3).map(|i| weights[i] * vertices[i].texture[axis]).sum());
        let color = sample(&self.image, [uvw[0] / uvw[2], uvw[1] / uvw[2]]);
        if color[3] > 0.0 {
          paint(x, y, mask, color);
        }
      }
    }
    Some(())
  }
}

fn sample(image: &RgbaImage, uv: [f64; 2]) -> [f64; 4] {
  let point = [
    uv[0].clamp(0.0, 1.0) * f64::from(image.width()) - 0.5,
    uv[1].clamp(0.0, 1.0) * f64::from(image.height()) - 0.5,
  ];
  let base = point.map(f64::floor);
  let fraction = [point[0] - base[0], point[1] - base[1]];
  let mut color = [0.0; 4];
  for (dy, wy) in [(0.0, 1.0 - fraction[1]), (1.0, fraction[1])] {
    for (dx, wx) in [(0.0, 1.0 - fraction[0]), (1.0, fraction[0])] {
      let x = (base[0] + dx).clamp(0.0, f64::from(image.width() - 1)) as u32;
      let y = (base[1] + dy).clamp(0.0, f64::from(image.height() - 1)) as u32;
      let pixel = image.get_pixel(x, y);
      let alpha = f64::from(pixel[3]);
      for i in 0..3 {
        color[i] += f64::from(pixel[i]) * alpha / 255.0 * wx * wy;
      }
      color[3] += alpha * wx * wy;
    }
  }
  color
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::model::RgbColor;

  #[test]
  fn shadow_kernel_matches_native_straight_edge_profiles() {
    // Literal A8 values from independent native CPU texture uploads. The
    // native zero-radius caster's straight edge has 55/89 pixel coverage.
    for (radius_pt, expected) in [
      (1.0, [85, 4, 0, 0, 0, 0]),
      (2.0, [87, 67, 22, 2, 0, 0]),
      (40000.0 / 12700.0, [87, 79, 59, 30, 10, 2]),
    ] {
      let mut image = RgbaImage::from_fn(TEXTURE_SIZE, 16, |x, _| {
        Rgba([255, 255, 255, if x <= 497 { 255 } else { 0 }])
      });
      let shadow = Shadow {
        radius_px: radius_pt * 96.0 / 72.0,
        color: ResolvedEffectColor {
          color: RgbColor { r: 0, g: 0, b: 0 },
          alpha: 89,
        },
      };
      blur_texture(
        &mut image,
        shadow,
        [512.0 / 212.0; 2],
        false,
        GlowSpreadKernel::Disk,
      );
      let actual: [u8; 6] = std::array::from_fn(|i| image.get_pixel(498 + i as u32, 8)[3]);
      assert_eq!(actual, expected);
    }
  }

  #[test]
  fn transparent_texels_do_not_tint_the_shadow_plane() {
    let image = RgbaImage::from_fn(2, 1, |x, _| {
      if x == 0 {
        Rgba([255, 0, 0, 128])
      } else {
        Rgba([0, 0, 255, 0])
      }
    });
    let sampled = sample(&image, [0.5, 0.5]);
    assert_eq!(sampled, [64.0, 0.0, 0.0, 64.0]);
  }
}
