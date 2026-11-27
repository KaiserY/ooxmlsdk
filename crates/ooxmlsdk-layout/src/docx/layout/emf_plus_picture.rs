//! Word prints a supported EMF+ presentation as an ordered vector form.
//! MS-EMFPLUS §1.3 assigns classic records to a separate Dual fallback,
//! except between GetDC and the next EMF+ record. If an active operation
//! cannot be represented, keep the original image for complete playback.

use std::collections::HashMap;

use emfsdk::SdkEnumValue;
use emfsdk::emf::{EmfMetafileRef, EmfRecordData, EmfRecordType, EmrComment};
use emfsdk::emfplus::{
  EmfPlusBrushData, EmfPlusBrushRef, EmfPlusCombineMode, EmfPlusObjectAssembler, EmfPlusObjectData,
  EmfPlusRecordData, EmfPlusRegionNodeData, EmfPlusUnitType,
};
use kurbo::{Affine, BezPath, Rect, Shape};

use crate::common::{self, DisplayItem, Fill, Pt};
use crate::model::{common_point, common_rect};

mod geometry;
mod text;

pub(super) fn display(image: &common::ImageItem<'_>) -> Option<DisplayItem<'static>> {
  if image.metafile_fixed_output_profile != common::MetafileFixedOutputProfile::WordInlineVmlPicture
    || image.rotation_degrees != 0.0
    || image.flip_horizontal
    || image.flip_vertical
    || image
      .crop
      .is_some_and(|c| c != common::ImageCrop::default())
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
  let file = EmfMetafileRef::from_bytes(&image.bytes).ok()?;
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
  let mut scene = Scene::default();
  let mut started = false;
  let mut ended = false;
  let mut get_dc = false;
  for record in records {
    match record.record_kind()? {
      EmfRecordType::Comment => {
        let records = match record.parse_data().ok()? {
          EmfRecordData::Comment(EmrComment::EmfPlus { records, .. }) => records,
          // Application comments carry no GDI paint. In particular they
          // do not end the interval started by GetDC.
          EmfRecordData::Comment(EmrComment::PrivateData { .. } | EmrComment::Raw { .. }) => {
            continue;
          }
          _ if started && !get_dc => continue,
          _ => return None,
        };
        for r in records {
          get_dc = false;
          let flags = r.flags;
          match r.parse_data().ok()? {
            EmfPlusRecordData::Header(h) if !started && h.video_display() => {
              started = true;
              scene.dpi = [h.logical_dpi_x as f64, h.logical_dpi_y as f64];
            }
            EmfPlusRecordData::Eof if started => ended = true,
            EmfPlusRecordData::GetDc if started && !ended => get_dc = true,
            data if started && !ended => scene.record(data, flags)?,
            _ => return None,
          }
        }
      }
      EmfRecordType::Eof => break,
      _ if !started || get_dc => return None,
      _ => {}
    }
  }
  scene.assembler.finish().ok()?;
  if !ended || scene.items.is_empty() {
    return None;
  }
  let mut frame = image.bounds;
  (frame.origin.x.0, frame.size.width.0) =
    crate::units::word_inline_metafile_axis_pt(frame.origin.x.0, frame.size.width.0);
  (frame.origin.y.0, frame.size.height.0) =
    crate::units::word_inline_metafile_axis_pt(frame.origin.y.0, frame.size.height.0);
  if frame.size.width.0 <= 0.0 || frame.size.height.0 <= 0.0 {
    return None;
  }
  let scale = Affine::scale_non_uniform(
    f64::from(frame.size.width.0) / w,
    f64::from(frame.size.height.0) / h,
  );
  let placement = Affine::translate((f64::from(frame.origin.x.0), f64::from(frame.origin.y.0)))
    * scale
    * Affine::translate((-x, -y));
  Some(group(scene.items, placement, Some(frame)))
}

#[derive(Default)]
struct Scene {
  objects: HashMap<u8, EmfPlusObjectData>,
  assembler: EmfPlusObjectAssembler,
  world: Affine,
  page: Affine,
  clip: Option<BezPath>,
  dpi: [f64; 2],
  items: Vec<DisplayItem<'static>>,
}

impl Scene {
  fn matrix(&self) -> Affine {
    self.page * self.world
  }

  fn record(&mut self, r: EmfPlusRecordData<'_>, flags: u16) -> Option<()> {
    use EmfPlusRecordData as R;
    match r {
      R::Object(fragment) => {
        if let Some(obj) = self.assembler.push(fragment).ok()? {
          self
            .objects
            .insert(obj.object_id, obj.parse_object_data().ok()?);
        }
      }
      R::SetPageTransform(page) => {
        let unit = EmfPlusUnitType::from_raw(u32::from(flags & 0xff))?;
        let sx = unit_scale(unit, self.dpi[0])? * f64::from(page.page_scale);
        let sy = unit_scale(unit, self.dpi[1])? * f64::from(page.page_scale);
        if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
          return None;
        }
        self.page = Affine::scale_non_uniform(sx, sy);
      }
      R::SetWorldTransform(m) => {
        let transform = affine(m);
        if !transform.is_finite() || transform.determinant() == 0.0 {
          return None;
        }
        self.world = transform;
      }
      R::ResetWorldTransform => self.world = Affine::IDENTITY,
      R::SetClipPath(c)
        if c.combine_mode_kind() == Some(EmfPlusCombineMode::Replace)
          || (c.combine_mode_kind() == Some(EmfPlusCombineMode::Intersect)
            && self.clip.is_none()) =>
      {
        self.clip = Some(self.matrix() * self.path(c.object_id)?);
      }
      R::ResetClip => self.clip = None,
      R::SetClipRegion(c) if c.combine_mode_kind() == Some(EmfPlusCombineMode::Replace) => {
        let EmfPlusObjectData::Region(region) = self.objects.get(&c.object_id)? else {
          return None;
        };
        let nodes = region.parse_region_nodes().ok()?;
        self.clip = match nodes.as_slice() {
          [n] if matches!(n.data, EmfPlusRegionNodeData::Infinite) => None,
          [n] => match &n.data {
            EmfPlusRegionNodeData::Path(p) => Some(self.matrix() * geometry::path(p.path()?)?),
            _ => return None,
          },
          _ => return None,
        };
      }
      R::FillRects(f) => {
        for rect in f.rects {
          let rect = geometry::rect(rect);
          let path = self.matrix() * rect.to_path(0.01);
          if let Some(clip) = &self.clip {
            // A clipped rectangle is the clip path painted inside the
            // rectangle. Preserve partial overlaps with a group clip.
            let transform = self.matrix().as_coeffs();
            if transform[1] != 0.0 || transform[2] != 0.0 {
              return None;
            }
            let item = self.fill(clip.clone(), f.brush)?;
            self.items.push(group(
              vec![item],
              Affine::IDENTITY,
              Some(bounds(path.bounding_box())),
            ));
          } else {
            let item = self.fill(path, f.brush)?;
            self.items.push(item);
          }
        }
      }
      R::FillPath(f) if self.clip.is_none() => {
        let item = self.fill(self.matrix() * self.path(f.object_id)?, f.brush)?;
        self.items.push(item);
      }
      R::DrawPath(d) if self.clip.is_none() => {
        let EmfPlusObjectData::Pen(p) = self.objects.get(&d.pen_id)? else {
          return None;
        };
        let pen = geometry::pen(p)?;
        let item = shape(self.path(d.object_id)?, Fill::None, Some(pen));
        self.items.push(group(vec![item], self.matrix(), None));
      }
      R::DrawDriverString(d) if self.clip.is_none() => {
        let items = text::driver_string(self, &d)?;
        self.items.extend(items);
      }
      // Rendering origin only locates hatch/dither patterns. The vector
      // paints accepted here use solid colors or continuous gradients.
      R::SetRenderingOrigin(_)
      | R::SetAntiAliasMode(_)
      | R::SetTextRenderingHint(_)
      | R::SetTextContrast(_)
      | R::SetInterpolationMode(_)
      | R::SetPixelOffsetMode(_) => {}
      _ => return None,
    }
    Some(())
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
      EmfPlusBrushData::PathGradient(b) => geometry::path_gradient(path, &b, self.matrix()),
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

fn group(
  items: Vec<DisplayItem<'static>>,
  a: Affine,
  clip: Option<common::Rect>,
) -> DisplayItem<'static> {
  let [m11, m12, m21, m22, dx, dy] = a.as_coeffs().map(|n| n as f32);
  DisplayItem::Group(common::CompositingGroup {
    items,
    mask: None,
    clip: clip.map(common::GroupClip::Rect),
    transform: (a != Affine::IDENTITY).then_some(common::Transform {
      m11,
      m12,
      m21,
      m22,
      dx: Pt(dx),
      dy: Pt(dy),
    }),
    blend_mode: common::BlendMode::Normal,
    opacity: 1.0,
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
