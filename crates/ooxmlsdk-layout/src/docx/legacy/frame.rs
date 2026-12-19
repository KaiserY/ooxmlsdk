use olecfsdk::doc::{GrpPrl, KnownSprm, Prl, SprmKind, SprmOperand};

use super::super::model::{
  FloatingFramePlacement, FrameHeightRule, FrameHorizontalAlignment, FrameHorizontalAnchor,
  FrameVerticalAlignment, FrameVerticalAnchor, FrameWrapMode, ParagraphFormat,
  ParagraphFrameProperties,
};

pub(super) fn apply(format: &mut ParagraphFormat, properties: &GrpPrl) {
  let has_position = properties.properties.iter().any(|property| {
    matches!(
      property.sprm.kind(),
      SprmKind::Known(KnownSprm::PDxaAbs | KnownSprm::PDyaAbs | KnownSprm::PPc)
    )
  });
  if format.frame.is_none() && !has_position {
    return;
  }
  let frame = format.frame.get_or_insert(ParagraphFrameProperties {
    width_pt: None,
    height_pt: None,
    height_rule: FrameHeightRule::Auto,
    placement: FloatingFramePlacement {
      vertical_alignment: Some(FrameVerticalAlignment::Inline),
      wrap: FrameWrapMode::Auto,
      ..Default::default()
    },
    vertical_anchor_explicit: false,
    drop_cap: false,
  });
  for property in &properties.properties {
    let SprmKind::Known(sprm) = property.sprm.kind() else {
      continue;
    };
    let placement = &mut frame.placement;
    match (sprm, &property.operand) {
      (KnownSprm::PPc, SprmOperand::Byte(value)) => {
        set_anchors(placement, *value);
        frame.vertical_anchor_explicit = (value >> 4) & 3 != 3;
      }
      (KnownSprm::PDxaAbs, SprmOperand::Word4(bytes)) => {
        set_horizontal_position(placement, i16::from_le_bytes(*bytes));
      }
      (KnownSprm::PDyaAbs, SprmOperand::Word4(bytes)) => {
        set_vertical_position(placement, i16::from_le_bytes(*bytes));
      }
      (KnownSprm::PDxaWidth, SprmOperand::Word4(bytes)) => {
        let width = u16::from_le_bytes(*bytes);
        frame.width_pt = (width > 0).then(|| f32::from(width) / 20.0);
      }
      (KnownSprm::PWHeightAbs, SprmOperand::Word(bytes)) => {
        let value = u16::from_le_bytes(*bytes);
        let height = value & 0x7fff;
        frame.height_pt = (height > 0).then(|| f32::from(height) / 20.0);
        frame.height_rule = match (height, value & 0x8000) {
          (0, _) => FrameHeightRule::Auto,
          (_, 0) => FrameHeightRule::Exact,
          _ => FrameHeightRule::AtLeast,
        };
      }
      (KnownSprm::PWr, SprmOperand::Byte(value)) => {
        placement.wrap = match value {
          1 => FrameWrapMode::NotBeside,
          2 => FrameWrapMode::Around,
          3 => FrameWrapMode::None,
          4 => FrameWrapMode::Tight,
          5 => FrameWrapMode::Through,
          _ => FrameWrapMode::Auto,
        };
      }
      (KnownSprm::PDxaFromText, SprmOperand::Word4(bytes)) => {
        let margin = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
        placement.margin_left_pt = margin;
        placement.margin_right_pt = margin;
      }
      (KnownSprm::PDyaFromText, SprmOperand::Word4(bytes)) => {
        let margin = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
        placement.margin_top_pt = margin;
        placement.margin_bottom_pt = margin;
      }
      _ => {}
    }
  }
}

// MS-DOC sprmPDyaAbs defaults to Inline. Resolve after style inheritance:
// the frame follows this paragraph even if PPc names the margin or page.
pub(super) fn resolve_inline_position(format: &mut ParagraphFormat) {
  if let Some(frame) = &mut format.frame
    && frame.placement.vertical_alignment == Some(FrameVerticalAlignment::Inline)
  {
    frame.placement.vertical_anchor = FrameVerticalAnchor::Text;
    frame.vertical_anchor_explicit = false;
    // Inline frames wrap to their physical top and bottom. Word reports
    // PDyaFromText in the object model but applies only PDxaFromText here.
    frame.placement.margin_top_pt = 0.0;
    frame.placement.margin_bottom_pt = 0.0;
  }
}

pub(super) fn table_placement(properties: &[Prl]) -> Option<FloatingFramePlacement> {
  let mut placement = FloatingFramePlacement {
    vertical_anchor: FrameVerticalAnchor::Margin,
    ..Default::default()
  };
  let mut anchors = None;
  let mut x = 0;
  let mut y = 0;
  for property in properties {
    let SprmKind::Known(kind) = property.sprm.kind() else {
      continue;
    };
    match (kind, &property.operand) {
      (KnownSprm::TPc, SprmOperand::Byte(value)) => anchors = Some(*value),
      (KnownSprm::TDxaAbs, SprmOperand::Word4(bytes)) => x = i16::from_le_bytes(*bytes),
      (KnownSprm::TDyaAbs, SprmOperand::Word4(bytes)) => y = i16::from_le_bytes(*bytes),
      (KnownSprm::TDxaFromText, SprmOperand::Word4(bytes)) => {
        placement.margin_left_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      (KnownSprm::TDxaFromTextRight, SprmOperand::Word4(bytes)) => {
        placement.margin_right_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      (KnownSprm::TDyaFromText, SprmOperand::Word4(bytes)) => {
        placement.margin_top_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      (KnownSprm::TDyaFromTextBottom, SprmOperand::Word4(bytes)) => {
        placement.margin_bottom_pt = f32::from(u16::from_le_bytes(*bytes)) / 20.0;
      }
      _ => {}
    }
  }
  // PositionCodeOperand can explicitly cancel a style's positioning.
  // Without TPc, a nonzero coordinate uses the column and top margin.
  match anchors {
    Some(code) if code >> 6 == 3 || (code >> 4) & 3 == 3 => return None,
    Some(code) => set_anchors(&mut placement, code),
    None if x == 0 && y == 0 => return None,
    None => {}
  }
  set_horizontal_position(&mut placement, x);
  // Word keeps TPc wrapping even with an inline (zero) TDyaAbs. Leave
  // the vertical coordinate implicit as in Word's corresponding tblpPr.
  if y != 0 {
    set_vertical_position(&mut placement, y);
  }
  Some(placement)
}

fn set_anchors(placement: &mut FloatingFramePlacement, value: u8) {
  placement.horizontal_anchor = match value >> 6 {
    1 => FrameHorizontalAnchor::Margin,
    2 => FrameHorizontalAnchor::Page,
    _ => FrameHorizontalAnchor::Text,
  };
  let vertical = (value >> 4) & 3;
  placement.vertical_anchor = match vertical {
    0 => FrameVerticalAnchor::Margin,
    1 => FrameVerticalAnchor::Page,
    _ => FrameVerticalAnchor::Text,
  };
}

// Paragraph frames and tables share MS-DOC position codes. Keep numeric values
// in Word's stored twips here. The shared layout code applies the plus-one
// adjustment for the relevant anchor and compatibility mode.
fn set_horizontal_position(placement: &mut FloatingFramePlacement, value: i16) {
  placement.horizontal_alignment = match value {
    0 => Some(FrameHorizontalAlignment::Left),
    -4 => Some(FrameHorizontalAlignment::Center),
    -8 => Some(FrameHorizontalAlignment::Right),
    -12 => Some(FrameHorizontalAlignment::Inside),
    -16 => Some(FrameHorizontalAlignment::Outside),
    _ => None,
  };
  placement.horizontal_offset_pt = if placement.horizontal_alignment.is_some() {
    0.0
  } else {
    f32::from(value) / 20.0
  };
}
fn set_vertical_position(placement: &mut FloatingFramePlacement, value: i16) {
  placement.vertical_alignment = match value {
    0 => Some(FrameVerticalAlignment::Inline),
    -4 => Some(FrameVerticalAlignment::Top),
    -8 => Some(FrameVerticalAlignment::Center),
    -12 => Some(FrameVerticalAlignment::Bottom),
    -16 => Some(FrameVerticalAlignment::Inside),
    -20 => Some(FrameVerticalAlignment::Outside),
    _ => None,
  };
  placement.vertical_offset_explicit = placement.vertical_alignment.is_none();
  placement.vertical_offset_pt = if placement.vertical_offset_explicit {
    f32::from(value) / 20.0
  } else {
    0.0
  };
}
