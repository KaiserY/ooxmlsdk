use super::{Rect, Static3dTextFinalGrid};
use crate::units;

const DEVICE_TILE_EDGE: u32 = 512;

/// A projected surface spans a printer rectangle and one or more device
/// bitmaps. The two grids divide their extents independently.
#[derive(Debug, PartialEq)]
pub(crate) struct PictureTileGrid {
  x: Vec<AxisTile>,
  y: Vec<AxisTile>,
}

#[derive(Debug, PartialEq)]
struct AxisTile {
  surface_start: f32,
  surface_end: f32,
  raster_start: f32,
  raster_end: f32,
  surface_per_pixel: f32,
}

impl PictureTileGrid {
  pub(crate) fn new(
    printer_bounds: [i64; 4],
    camera: Rect,
    raster_origin: [f32; 2],
    pixels: [u32; 2],
  ) -> Option<Self> {
    // Native 547, 1,049, 1,982 and 2,049 px targets split into two through
    // five tiles. Word rounds the regular tile up in each grid, then crops
    // the last tile to the remaining extent. Only the exterior tile edges
    // inherit the sub-dot camera window.
    if pixels.into_iter().all(|value| value <= DEVICE_TILE_EDGE) {
      return None;
    }
    let axis = |i: usize, near: f32, span: f32| {
      let count = pixels[i].div_ceil(DEVICE_TILE_EDGE);
      let pixel_step = pixels[i].div_ceil(count);
      let dots = printer_bounds[i + 2] - printer_bounds[i];
      let dot_step = (dots + i64::from(count) - 1) / i64::from(count);
      let mut raster_start = raster_origin[i];
      let mut surface_start = raster_start;
      (1..=count)
        .map(|k| {
          let end = if k == count {
            pixels[i]
          } else {
            k * pixel_step
          };
          let surface_end = if k == count {
            raster_origin[i] + pixels[i] as f32
          } else {
            let dot = printer_bounds[i] + i64::from(k) * dot_step;
            let cut = dot as f64 * f64::from(units::POINTS_PER_INCH)
              / f64::from(units::OFFICE_FIXED_OUTPUT_DPI);
            raster_origin[i]
              + ((cut - f64::from(near)) * f64::from(pixels[i]) / f64::from(span)) as f32
          };
          let raster_end = raster_origin[i] + end as f32;
          let tile = AxisTile {
            surface_start,
            surface_end,
            raster_start,
            raster_end,
            surface_per_pixel: (surface_end - surface_start) / (raster_end - raster_start),
          };
          surface_start = surface_end;
          raster_start = raster_end;
          tile
        })
        .collect()
    };
    Some(Self {
      x: axis(0, camera.origin.x.0, camera.size.width.0),
      y: axis(1, camera.origin.y.0, camera.size.height.0),
    })
  }

  pub(crate) fn powerpoint_mesh(printer_size: [i64; 2], pixels: [u32; 2]) -> Option<Self> {
    if pixels.into_iter().all(|value| value <= DEVICE_TILE_EDGE)
      || printer_size.into_iter().any(|value| value <= 0)
    {
      return None;
    }
    let axis = |dots: i64, pixels: u32| {
      let count = pixels.div_ceil(DEVICE_TILE_EDGE);
      let pixel_step = pixels.div_ceil(count);
      let dot_step = (dots + i64::from(count) - 1) / i64::from(count);
      // GFX divides the continuous projection by the rounded printer-tile
      // fractions. The last tile keeps the regular backing allocation and
      // maps its full projection interval onto the remaining output pixels.
      let surface_edge = |index| {
        (f64::from(pixels) * (i64::from(index) * dot_step).min(dots) as f64 / dots as f64) as f32
      };
      (0..count)
        .map(|index| {
          let surface_start = surface_edge(index);
          let surface_end = surface_edge(index + 1);
          let raster_start = (index * pixel_step) as f32;
          let raster_end = ((index + 1) * pixel_step).min(pixels) as f32;
          AxisTile {
            surface_start,
            surface_end,
            raster_start,
            raster_end,
            surface_per_pixel: (surface_end - surface_start) / (raster_end - raster_start),
          }
        })
        .collect()
    };
    Some(Self {
      x: axis(printer_size[0], pixels[0]),
      y: axis(printer_size[1], pixels[1]),
    })
  }

  /// A diagram member covers only part of the shared projection. Keep
  /// the enclosing printer cuts when rendering into its local bitmap.
  pub(crate) fn cropped(mut self, origin: [f32; 2], size: [u32; 2]) -> Self {
    for (axis, start, span) in [
      (&mut self.x, origin[0], size[0]),
      (&mut self.y, origin[1], size[1]),
    ] {
      axis.retain_mut(|tile| {
        let left = tile.raster_start.max(start);
        let right = tile.raster_end.min(start + span as f32);
        if left >= right {
          return false;
        }
        tile.surface_start += (left - tile.raster_start) * tile.surface_per_pixel - start;
        tile.surface_end -= (tile.raster_end - right) * tile.surface_per_pixel + start;
        tile.raster_start = left - start;
        tile.raster_end = right - start;
        true
      });
    }
    self
  }

  pub(super) fn mesh_targets(
    &self,
  ) -> impl Iterator<Item = ([u32; 2], Static3dTextFinalGrid)> + '_ {
    self.y.iter().flat_map(|y| {
      self.x.iter().filter_map(move |x| {
        let target = Static3dTextFinalGrid::new(
          (x.raster_end - x.raster_start) as u32,
          (y.raster_end - y.raster_start) as u32,
          x.surface_start,
          y.surface_start,
          x.surface_end - x.surface_start,
          y.surface_end - y.surface_start,
        )?;
        Some(([x.raster_start as u32, y.raster_start as u32], target))
      })
    })
  }

  pub(crate) fn surface_to_raster(&self, (x, y): (f32, f32)) -> (f32, f32) {
    let project = |tiles: &[AxisTile], value| {
      let index = tiles
        .partition_point(|tile| tile.surface_end <= value)
        .min(tiles.len() - 1);
      let tile = &tiles[index];
      tile.raster_start + (value - tile.surface_start) / tile.surface_per_pixel
    };
    (project(&self.x, x), project(&self.y, y))
  }

  pub(super) fn raster_to_surface(&self, (x, y): (f32, f32)) -> (f32, f32) {
    let project = |tiles: &[AxisTile], value| {
      let index = tiles
        .partition_point(|tile| tile.raster_end <= value)
        .min(tiles.len() - 1);
      let tile = &tiles[index];
      tile.surface_start + (value - tile.raster_start) * tile.surface_per_pixel
    };
    (project(&self.x, x), project(&self.y, y))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn member_crop_preserves_the_scene_tile_boundary() {
    let grid = PictureTileGrid::powerpoint_mesh([3598, 1375], [1200, 459])
      .unwrap()
      .cropped([350.0, -16.0], [200, 120]);
    let tiles = grid.mesh_targets().collect::<Vec<_>>();
    assert_eq!(tiles.len(), 2);
    assert_eq!(tiles[0].0, [0, 16]);
    assert_eq!(tiles[0].1.width_px, 50);
    assert_eq!(tiles[1].0, [50, 16]);
    assert_eq!(tiles[1].1.width_px, 150);
    let cut = 1200.0 * 1200.0 / 3598.0 - 350.0;
    assert!((tiles[1].1.source_left_px - cut).abs() < 0.0001);
    assert!((tiles[0].1.source_left_px + tiles[0].1.source_width_px - cut).abs() < 0.0001);
  }

  #[test]
  fn powerpoint_mesh_maps_the_last_interval_onto_the_remaining_pixels() {
    let grid = PictureTileGrid::powerpoint_mesh([1682, 1681], [561, 561]).unwrap();
    let tiles = grid.mesh_targets().collect::<Vec<_>>();
    assert_eq!(
      tiles.iter().map(|(origin, _)| *origin).collect::<Vec<_>>(),
      [[0, 0], [281, 0], [0, 281], [281, 281]]
    );
    assert_eq!(
      tiles
        .iter()
        .map(|(_, tile)| [tile.width_px, tile.height_px])
        .collect::<Vec<_>>(),
      [[281, 281], [280, 281], [281, 280], [280, 280]]
    );
    let split_y = 561.0 * 841.0 / 1681.0;
    let last = tiles[3].1;
    assert_eq!(last.source_left_px, 280.5);
    assert!((last.source_top_px - split_y).abs() < 0.0001);
    assert_eq!(last.source_left_px + last.source_width_px, 561.0);
    assert_eq!(last.source_top_px + last.source_height_px, 561.0);
  }

  #[test]
  fn printer_and_bitmap_round_the_first_tile_independently() {
    // Page-edge derivatives isolate the first tile of each complete Word
    // picture. The remaining camera fraction depends on the physical origin.
    for (dots, pixels, first_dots, first_pixels) in [
      (3415, 547, 1708, 274),
      (6553, 1049, 2185, 350),
      (12386, 1982, 3097, 496),
      (12803, 2049, 2561, 410),
    ] {
      let left = 13.73;
      let width = (114 + dots) as f32 * 0.12 - left;
      let camera = crate::model::common_rect(left, 6.0, width, 72.0);
      let grid = PictureTileGrid::new(
        [114, 50, 114 + dots, 650],
        camera,
        [17.0, 0.0],
        [pixels, 96],
      )
      .unwrap();
      let cut = ((114 + first_dots) as f32 * 0.12 - left) * pixels as f32 / width + 17.0;
      let raster_cut = first_pixels as f32 + 17.0;
      assert!((grid.surface_to_raster((cut, 0.0)).0 - raster_cut).abs() < 0.001);
      assert!((grid.raster_to_surface((raster_cut, 0.0)).0 - cut).abs() < 0.001);
      let last = (pixels as f32 + 17.0, 96.0);
      assert_eq!(grid.raster_to_surface(last), last);
    }
  }
}
