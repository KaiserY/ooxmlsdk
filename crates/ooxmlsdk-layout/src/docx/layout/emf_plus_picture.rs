//! Word prints a supported EMF+ presentation as an ordered vector form.
//! MS-EMFPLUS §1.3 assigns classic records to a separate Dual fallback,
//! except between GetDC and the next EMF+ record. If an active operation
//! cannot be represented, keep the original image for complete playback.

use std::collections::HashMap;

use emfsdk::SdkEnumValue;
use emfsdk::emf::{EmfMetafileRef, EmfRecordData, EmfRecordType, EmrComment, EmrPublicComment};
use emfsdk::emfplus::{
  EmfPlusBrushData, EmfPlusBrushRef, EmfPlusCombineMode, EmfPlusObjectAssembler, EmfPlusObjectData,
  EmfPlusRecordData, EmfPlusRect, EmfPlusRegionNodeData, EmfPlusUnitType,
};
use kurbo::{Affine, BezPath, Rect, Shape};

use crate::common::{self, DisplayItem, Fill, Pt};
use crate::model::{common_point, common_rect};

mod geometry;
mod picture;
mod text;

pub(super) fn display(image: &common::ImageItem<'_>) -> Option<DisplayItem<'static>> {
  if image.metafile_fixed_output_profile != common::MetafileFixedOutputProfile::WordInlineVmlPicture
    || image.rotation_degrees != 0.0
    || image.flip_horizontal
    || image.flip_vertical
    || !image.clip_path.is_empty()
    || image.hyperlink_url.is_some()
    || image
      .alt_text
      .as_deref()
      .is_some_and(|text| !text.is_empty())
    || image.floating
    || image.metafile_background_color.is_some()
    || image.signature_line.is_some()
    || emfsdk::detect_format(&image.bytes) != Some(emfsdk::Format::Emf)
  {
    return None;
  }
  let source = if image.metafile_semantic_text_includes_raster_backdrop {
    Presentation::Document
  } else {
    Presentation::Picture
  };
  let scene = replay(&image.bytes, source)?;
  // The picture frame specifies the visible rectangle. Leave the recording
  // intact so that paths and GetDC labels share one transform and one clip.
  let source = source_rect(scene.frame, image.crop.unwrap_or_default())?;
  let mut frame = image.bounds;
  (frame.origin.x.0, frame.size.width.0) =
    crate::units::word_inline_metafile_axis_pt(frame.origin.x.0, frame.size.width.0);
  (frame.origin.y.0, frame.size.height.0) =
    crate::units::word_inline_metafile_axis_pt(frame.origin.y.0, frame.size.height.0);
  if frame.size.width.0 <= 0.0 || frame.size.height.0 <= 0.0 {
    return None;
  }
  let scale = Affine::scale_non_uniform(
    f64::from(frame.size.width.0) / source.width(),
    f64::from(frame.size.height.0) / source.height(),
  );
  let placement = Affine::translate((f64::from(frame.origin.x.0), f64::from(frame.origin.y.0)))
    * scale
    * Affine::translate((-source.x0, -source.y0));
  Some(group(scene.items, placement, Some(frame.into()), 1.0))
}

fn source_rect(frame: Rect, crop: common::ImageCrop) -> Option<Rect> {
  let source = Rect::new(
    frame.x0 + f64::from(crop.left) * frame.width(),
    frame.y0 + f64::from(crop.top) * frame.height(),
    frame.x1 - f64::from(crop.right) * frame.width(),
    frame.y1 - f64::from(crop.bottom) * frame.height(),
  );
  (source.is_finite() && source.width() > 0.0 && source.height() > 0.0).then_some(source)
}

// Word embeds display-device recordings in both printer and display
// presentations. A child owns its DC and objects and cannot open a child.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Presentation {
  Document,
  Picture,
  Embedded,
}

fn replay(bytes: &[u8], source: Presentation) -> Option<Scene> {
  let file = EmfMetafileRef::from_bytes(bytes).ok()?;
  let mut records = file.records();
  let EmfRecordData::Header(header) = records.next()?.parse_data().ok()? else {
    return None;
  };
  // Frame is in .01 mm. Word includes the terminal reference-device pixel on
  // both axes before fitting the form into the independently sized VML frame.
  let axis = |near: i32, far: i32, pixels: i32, mm: i32| {
    let per_unit = f64::from(pixels) / (100.0 * f64::from(mm));
    let origin = f64::from(near) * per_unit;
    let size = (f64::from(far) - f64::from(near)) * per_unit + 1.0;
    (pixels > 0 && mm > 0 && size.is_finite() && size > 0.0).then_some((origin, size))
  };
  let (x, w) = axis(
    header.frame.left,
    header.frame.right,
    header.device.cx,
    header.millimeters.cx,
  )?;
  let (y, h) = axis(
    header.frame.top,
    header.frame.bottom,
    header.device.cy,
    header.millimeters.cy,
  )?;
  let mut scene = Scene {
    frame: Rect::new(x, y, x + w, y + h),
    ..Default::default()
  };
  let mut started = false;
  let mut ended = false;
  let mut get_dc = false;
  let mut dc = text::DeviceContext::default();
  let mut group_depth = 0usize;
  let mut parent = None;
  for record in records {
    match record.record_kind()? {
      EmfRecordType::Comment => {
        let records = match record.parse_data().ok()? {
          EmfRecordData::Comment(EmrComment::EmfPlus { records, .. }) => records,
          // Application comments carry no GDI paint. In particular they
          // do not end the interval started by GetDC.
          EmfRecordData::Comment(EmrComment::Public {
            comment: EmrPublicComment::BeginGroup(_),
            ..
          }) => {
            group_depth += 1;
            continue;
          }
          EmfRecordData::Comment(EmrComment::Public {
            comment: EmrPublicComment::EndGroup,
            ..
          }) => {
            group_depth = group_depth.saturating_sub(1);
            continue;
          }
          EmfRecordData::Comment(EmrComment::PrivateData { .. } | EmrComment::Raw { .. }) => {
            continue;
          }
          _ if started && !get_dc => continue,
          _ => return None,
        };
        for r in records {
          let in_dc = std::mem::take(&mut get_dc);
          let flags = r.flags;
          match r.parse_data().ok()? {
            EmfPlusRecordData::Header(h)
              if !ended && (h.video_display() || source == Presentation::Document) =>
            {
              if started {
                // A GDI public group can replay a second Dual presentation
                // inside GetDC. It has its own objects and graphics state.
                // Both streams share the recording's device and classic DC.
                if !in_dc || group_depth == 0 || parent.is_some() {
                  return None;
                }
                let child = Scene {
                  frame: scene.frame,
                  ..Default::default()
                };
                parent = Some((std::mem::replace(&mut scene, child), group_depth));
              }
              scene.allow_metafile = source != Presentation::Embedded;
              started = true;
              scene.dpi = [h.logical_dpi_x as f64, h.logical_dpi_y as f64];
            }
            EmfPlusRecordData::Eof if started && !ended => {
              scene.assembler.finish().ok()?;
              if !scene.containers.is_empty() {
                return None;
              }
              if let Some((mut outer, depth)) = parent.take() {
                if depth != group_depth {
                  return None;
                }
                outer.items.push(group(
                  scene.items,
                  Affine::IDENTITY,
                  outer.state.clip.clone(),
                  1.0,
                ));
                scene = outer;
                get_dc = true;
              } else {
                ended = true;
              }
            }
            EmfPlusRecordData::GetDc if started && !ended => get_dc = true,
            data if started && !ended => scene.record(data, flags)?,
            _ => return None,
          }
        }
      }
      EmfRecordType::Eof => break,
      _ if !started || ended => return None,
      _ if get_dc => dc.record(&mut scene, bytes, record.parse_data().ok()?)?,
      _ => {}
    }
  }
  if !ended || scene.items.is_empty() || !dc.complete() {
    return None;
  }
  Some(scene)
}

#[derive(Clone, Default)]
struct GraphicsState {
  world: Affine,
  page: Affine,
  clip: Option<common::GroupClip>,
  half_pixel: bool,
}

#[derive(Default)]
struct Scene {
  state: GraphicsState,
  saved: Vec<(u32, GraphicsState)>,
  containers: Vec<(u32, GraphicsState)>,
  allow_metafile: bool,
  objects: HashMap<u8, EmfPlusObjectData>,
  assembler: EmfPlusObjectAssembler,
  frame: Rect,
  dpi: [f64; 2],
  items: Vec<DisplayItem<'static>>,
}

// MS-EMFPLUS 2.3.7 uses separate indices for saved states and containers.
// Restoring either discards its newer entries. Objects and paint survive.
fn restore(stack: &mut Vec<(u32, GraphicsState)>, index: u32) -> Option<GraphicsState> {
  let entry = stack.iter().rposition(|(id, _)| *id == index)?;
  Some(stack.drain(entry..).next()?.1)
}

impl Scene {
  fn matrix(&self) -> Affine {
    self.state.page * self.state.world
  }

  fn record(&mut self, r: EmfPlusRecordData<'_>, flags: u16) -> Option<()> {
    use EmfPlusRecordData as R;
    match r {
      R::Save(state) => self.saved.push((state.stack_index, self.state.clone())),
      R::Restore(state) => self.state = restore(&mut self.saved, state.stack_index)?,
      // A transformed or clipped parent needs a separate outer group.
      // Keep those recordings on the complete playback path.
      R::BeginContainerNoParams(state)
        if self.matrix() == Affine::IDENTITY && self.state.clip.is_none() =>
      {
        self
          .containers
          .push((state.stack_index, std::mem::take(&mut self.state)));
      }
      R::EndContainer(state) => self.state = restore(&mut self.containers, state.stack_index)?,
      R::Object(fragment) => {
        if let Some((id, object)) = self.assembler.push_for_playback(fragment).ok()? {
          self.objects.insert(id, object);
        }
      }
      R::SetPageTransform(page) => {
        let unit = EmfPlusUnitType::from_raw(u32::from(flags & 0xff))?;
        let sx = unit_scale(unit, self.dpi[0])? * f64::from(page.page_scale);
        let sy = unit_scale(unit, self.dpi[1])? * f64::from(page.page_scale);
        if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
          return None;
        }
        self.state.page = Affine::scale_non_uniform(sx, sy);
      }
      R::SetWorldTransform(m) => {
        let transform = affine(m);
        if !transform.is_finite() || transform.determinant() == 0.0 {
          return None;
        }
        self.state.world = transform;
      }
      R::MultiplyWorldTransform(m) => {
        let transform = affine(m.data);
        let next = if m.post_multiply {
          transform * self.state.world
        } else {
          self.state.world * transform
        };
        if !next.is_finite() || next.determinant() == 0.0 {
          return None;
        }
        self.state.world = next;
      }
      R::ResetWorldTransform => self.state.world = Affine::IDENTITY,
      R::SetClipPath(c) => {
        let mut path = self.matrix() * self.path(c.object_id)?;
        match c.combine_mode_kind()? {
          EmfPlusCombineMode::Replace => {}
          EmfPlusCombineMode::Intersect if self.state.clip.is_none() => {}
          EmfPlusCombineMode::Exclude if self.state.clip.is_none() => {
            // The enclosing picture already clips to the frame, so an
            // even-odd frame plus path cuts out exactly the excluded area.
            path.extend(self.frame.path_elements(0.01));
          }
          _ => return None,
        }
        self.state.clip = Some(path_clip(path));
      }
      R::ResetClip => self.state.clip = None,
      R::SetClipRect(c) => {
        self.state.clip = Some(self.clip_rect(c.clip_rect, c.combine_mode_kind()?)?)
      }
      R::SetClipRegion(c) if c.combine_mode_kind() == Some(EmfPlusCombineMode::Replace) => {
        let EmfPlusObjectData::Region(region) = self.objects.get(&c.object_id)? else {
          return None;
        };
        let nodes = region.parse_region_nodes().ok()?;
        self.state.clip = match nodes.as_slice() {
          [n] if matches!(n.data, EmfPlusRegionNodeData::Infinite) => None,
          [n] => match &n.data {
            EmfPlusRegionNodeData::Rect(rect) => {
              Some(self.clip_rect(*rect, EmfPlusCombineMode::Replace)?)
            }
            EmfPlusRegionNodeData::Path(p) => {
              Some(path_clip(self.matrix() * geometry::path(p.path()?)?))
            }
            _ => return None,
          },
          _ => return None,
        };
      }
      R::FillRects(f) => {
        for rect in f.rects {
          let rect = geometry::rect(rect);
          let path = self.matrix() * rect.to_path(0.01);
          self.push(self.fill(path, f.brush)?, Affine::IDENTITY);
        }
      }
      R::FillPath(f) => {
        let item = self.fill(self.matrix() * self.path(f.object_id)?, f.brush)?;
        self.push(item, Affine::IDENTITY);
      }
      R::DrawPath(d) => {
        let EmfPlusObjectData::Pen(p) = self.objects.get(&d.pen_id)? else {
          return None;
        };
        let item = geometry::stroke(self.path(d.object_id)?, p)?;
        self.push(item, self.matrix());
      }
      R::DrawImagePoints(d) => picture::draw(self, &d)?,
      R::DrawDriverString(d) if self.state.clip.is_none() => {
        let items = text::driver_string(self, &d)?;
        self.items.extend(items);
      }
      // Rendering origin only locates hatch/dither patterns. The vector
      // paints accepted here use solid colors or continuous gradients.
      R::SetRenderingOrigin(_)
      | R::SetCompositingQuality(_)
      | R::SetAntiAliasMode(_)
      | R::SetTextRenderingHint(_)
      | R::SetTextContrast(_)
      | R::SetInterpolationMode(_) => {}
      R::SetPixelOffsetMode(mode) => {
        use emfsdk::emfplus::EmfPlusPixelOffsetMode as Mode;
        self.state.half_pixel = matches!(mode.pixel_offset_mode()?, Mode::Half | Mode::HighQuality);
      }
      _ => return None,
    }
    Some(())
  }

  fn clip_rect(&self, rect: emfsdk::RectF, mode: EmfPlusCombineMode) -> Option<common::GroupClip> {
    let matrix = self.matrix();
    let [_, b, c, ..] = matrix.as_coeffs();
    if b != 0.0 || c != 0.0 {
      return None;
    }
    let mut region = matrix.transform_rect_bbox(geometry::rect(EmfPlusRect::Float(rect)));
    if !region.is_finite() {
      return None;
    }
    match (mode, &self.state.clip) {
      (EmfPlusCombineMode::Replace, _) | (EmfPlusCombineMode::Intersect, None) => {}
      (EmfPlusCombineMode::Intersect, Some(common::GroupClip::Rect(clip))) => {
        let previous = Rect::from_origin_size(
          (f64::from(clip.origin.x.0), f64::from(clip.origin.y.0)),
          (f64::from(clip.size.width.0), f64::from(clip.size.height.0)),
        );
        region = previous.intersect(region);
      }
      _ => return None,
    }
    Some(bounds(region).into())
  }

  fn push(&mut self, item: DisplayItem<'static>, transform: Affine) {
    self.items.push(
      if self.state.clip.is_none() && transform == Affine::IDENTITY {
        item
      } else {
        group(vec![item], transform, self.state.clip.clone(), 1.0)
      },
    );
  }

  fn path(&self, id: u8) -> Option<BezPath> {
    let EmfPlusObjectData::Path(path) = self.objects.get(&id)? else {
      return None;
    };
    geometry::path(path)
  }

  fn fill(&self, path: BezPath, brush: EmfPlusBrushRef) -> Option<DisplayItem<'static>> {
    let b = match brush {
      EmfPlusBrushRef::Color(c) => return Some(shape(path, Fill::Solid(color(c)), None)),
      EmfPlusBrushRef::ObjectId(id) => self.objects.get(&u8::try_from(id).ok()?)?,
    };
    let EmfPlusObjectData::Brush(b) = b else {
      return None;
    };
    match b.parse_brush_data().ok()? {
      EmfPlusBrushData::Solid(b) => Some(shape(path, Fill::Solid(color(b.solid_color)), None)),
      EmfPlusBrushData::LinearGradient(b) => geometry::linear_gradient(path, &b, self.matrix()),
      EmfPlusBrushData::PathGradient(b) => {
        geometry::path_gradient(path, &b, self.matrix(), self.dpi)
      }
      _ => None,
    }
  }
}

fn unit_scale(unit: EmfPlusUnitType, dpi: f64) -> Option<f64> {
  Some(match unit {
    EmfPlusUnitType::World | EmfPlusUnitType::Display | EmfPlusUnitType::Pixel => 1.0,
    EmfPlusUnitType::Point => dpi / 72.0,
    EmfPlusUnitType::Inch => dpi,
    EmfPlusUnitType::Document => dpi / 300.0,
    EmfPlusUnitType::Millimeter => dpi / 25.4,
  })
}

fn affine(m: emfsdk::types::XForm) -> Affine {
  Affine::new([m.m11, m.m12, m.m21, m.m22, m.dx, m.dy].map(f64::from))
}

fn color(c: emfsdk::EmfPlusArgb) -> common::Color {
  common::Color {
    r: c.red,
    g: c.green,
    b: c.blue,
    a: c.alpha,
  }
}

fn bounds(b: Rect) -> common::Rect {
  common_rect(
    b.x0 as f32,
    b.y0 as f32,
    b.width() as f32,
    b.height() as f32,
  )
}

fn path_clip(path: BezPath) -> common::GroupClip {
  common::GroupClip::EvenOddPath(common::drawingml_geometry::bez_path_commands(path).into())
}

fn group(
  items: Vec<DisplayItem<'static>>,
  a: Affine,
  clip: Option<common::GroupClip>,
  opacity: f32,
) -> DisplayItem<'static> {
  let [m11, m12, m21, m22, dx, dy] = a.as_coeffs().map(|n| n as f32);
  DisplayItem::Group(common::CompositingGroup {
    items,
    mask: None,
    clip,
    transform: (a != Affine::IDENTITY).then_some(common::Transform {
      m11,
      m12,
      m21,
      m22,
      dx: Pt(dx),
      dy: Pt(dy),
    }),
    blend_mode: common::BlendMode::Normal,
    opacity,
    flatten_identity: true,
    inherit_text_line_owner: false,
  })
}

fn shape(
  path: BezPath,
  fill: Fill<'static>,
  stroke: Option<common::Stroke<'static>>,
) -> DisplayItem<'static> {
  DisplayItem::Path(common::PathItem {
    bounds: bounds(path.bounding_box()),
    commands: common::drawingml_geometry::bez_path_commands(path),
    fill,
    stroke,
    ..Default::default()
  })
}

#[cfg(test)]
mod tests {
  use super::*;
  use emfsdk::emfplus::EmfPlusStackIndexData;

  #[test]
  fn crop_preserves_the_recording_origin_and_outsets() {
    let frame = Rect::new(10.0, -5.0, 110.0, 75.0);
    let mut crop = common::ImageCrop {
      left: -0.25,
      right: 0.5,
      top: 0.125,
      bottom: 0.25,
    };
    assert_eq!(
      source_rect(frame, crop),
      Some(Rect::new(-15.0, 5.0, 60.0, 55.0))
    );
    crop.left = 0.5;
    assert!(source_rect(frame, crop).is_none());
  }

  #[test]
  fn picture_container_and_save_restore_their_own_graphics_states() {
    use EmfPlusRecordData as R;

    let mut scene = Scene::default();
    let index = EmfPlusStackIndexData { stack_index: 1 };
    scene.state.half_pixel = true;
    scene.record(R::Save(index), 0).unwrap();
    scene.state.half_pixel = false;
    scene.record(R::BeginContainerNoParams(index), 0).unwrap();
    scene.state.world = Affine::scale(2.0);
    scene.record(R::EndContainer(index), 0).unwrap();
    assert_eq!(scene.matrix(), Affine::IDENTITY);
    assert!(!scene.state.half_pixel);
    assert!(scene.record(R::EndContainer(index), 0).is_none());
    scene.record(R::Restore(index), 0).unwrap();
    assert!(scene.state.half_pixel);
  }

  #[test]
  fn restore_recovers_device_clip_and_discards_later_saves() {
    let mut scene = Scene::default();
    let rect = emfsdk::RectF {
      x: 0.0,
      y: 0.0,
      width: 20.0,
      height: 10.0,
    };
    scene.state.world = Affine::translate((5.0, 2.0));
    scene.state.clip = scene.clip_rect(rect, EmfPlusCombineMode::Replace);
    let index = |stack_index| EmfPlusStackIndexData { stack_index };
    scene.record(EmfPlusRecordData::Save(index(2)), 0).unwrap();
    scene.state.world = Affine::IDENTITY;
    scene.state.clip = scene.clip_rect(rect, EmfPlusCombineMode::Intersect);
    assert_eq!(
      scene.state.clip,
      Some(common_rect(5.0, 2.0, 15.0, 8.0).into())
    );
    scene.record(EmfPlusRecordData::Save(index(3)), 0).unwrap();
    scene
      .record(EmfPlusRecordData::Restore(index(2)), 0)
      .unwrap();
    assert_eq!(scene.state.world, Affine::translate((5.0, 2.0)));
    assert_eq!(
      scene.state.clip,
      Some(common_rect(5.0, 2.0, 20.0, 10.0).into())
    );
    assert!(
      scene
        .record(EmfPlusRecordData::Restore(index(3)), 0)
        .is_none()
    );
  }
}
