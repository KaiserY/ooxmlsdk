use ooxmlsdk::schemas::{c, cdr};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ChartShapeAnchor {
  Relative {
    from: (f64, f64),
    to: (f64, f64),
  },
  Absolute {
    from: (f64, f64),
    extent_emu: (i64, i64),
  },
}

impl ChartShapeAnchor {
  pub(crate) fn bounds(
    self,
    (frame_width, frame_height): (f64, f64),
    units_per_emu: f64,
  ) -> Option<kurbo::Rect> {
    let is_fraction = |value: f64| (0.0..=1.0).contains(&value);
    let (Self::Relative {
      from: (left, top), ..
    }
    | Self::Absolute {
      from: (left, top), ..
    }) = self;
    if !(is_fraction(left) && is_fraction(top)) {
      return None;
    }
    let (x, y) = (left * frame_width, top * frame_height);
    let (right, bottom) = match self {
      Self::Relative {
        to: (right, bottom),
        ..
      } => {
        if !(is_fraction(right) && is_fraction(bottom)) {
          return None;
        }
        (right * frame_width, bottom * frame_height)
      }
      Self::Absolute {
        extent_emu: (width, height),
        ..
      } => (
        (x + width as f64 * units_per_emu).min(frame_width),
        (y + height as f64 * units_per_emu).min(frame_height),
      ),
    };
    (right >= x && bottom >= y).then(|| kurbo::Rect::new(x, y, right, bottom))
  }
}

pub(crate) fn anchored_shapes(
  drawing: &c::UserShapes,
) -> impl Iterator<Item = (ChartShapeAnchor, &cdr::Shape)> {
  anchored_objects(drawing).filter_map(|(anchor, object)| match object {
    ChartDrawingObject::Shape(shape) => Some((anchor, shape)),
    ChartDrawingObject::Group(_) | ChartDrawingObject::Picture(_) => None,
  })
}

pub(crate) enum ChartDrawingObject<'a> {
  Shape(&'a cdr::Shape),
  Group(&'a cdr::GroupShape),
  Picture(&'a cdr::Picture),
}

pub(crate) fn anchored_objects(
  drawing: &c::UserShapes,
) -> impl Iterator<Item = (ChartShapeAnchor, ChartDrawingObject<'_>)> {
  drawing
    .user_shapes_choice
    .iter()
    .filter_map(|choice| match choice {
      c::UserShapesChoice::RelativeAnchorSize(anchor) => {
        let object = match anchor.relative_anchor_size_choice.as_ref()? {
          cdr::RelativeAnchorSizeChoice::Shape(shape) => ChartDrawingObject::Shape(shape),
          cdr::RelativeAnchorSizeChoice::GroupShape(group) => ChartDrawingObject::Group(group),
          cdr::RelativeAnchorSizeChoice::Picture(picture) => ChartDrawingObject::Picture(picture),
          _ => return None,
        };
        Some((
          ChartShapeAnchor::Relative {
            from: (anchor.from_anchor.x_position, anchor.from_anchor.y_position),
            to: (anchor.to_anchor.x_position, anchor.to_anchor.y_position),
          },
          object,
        ))
      }
      c::UserShapesChoice::AbsoluteAnchorSize(anchor) => {
        let object = match anchor.absolute_anchor_size_choice.as_ref()? {
          cdr::AbsoluteAnchorSizeChoice::Shape(shape) => ChartDrawingObject::Shape(shape),
          cdr::AbsoluteAnchorSizeChoice::GroupShape(group) => ChartDrawingObject::Group(group),
          cdr::AbsoluteAnchorSizeChoice::Picture(picture) => ChartDrawingObject::Picture(picture),
          _ => return None,
        };
        Some((
          ChartShapeAnchor::Absolute {
            from: (anchor.from_anchor.x_position, anchor.from_anchor.y_position),
            extent_emu: (anchor.extent.cx, anchor.extent.cy),
          },
          object,
        ))
      }
    })
}
