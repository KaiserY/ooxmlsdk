use olecfsdk::doc::{ColorRef, Shd, Shd80, SprmOperand};

use super::super::model::{RgbColor, ShadingPaint};

pub(super) fn text(operand: &SprmOperand) -> Option<ShadingPaint> {
  let paint = match operand {
    SprmOperand::Word(bytes) => indexed(Shd80::from_raw(u16::from_le_bytes(*bytes))),
    SprmOperand::Shading(value) => direct(*value),
    _ => return None,
  };
  Some(super::super::text_background_shading(paint))
}

pub(super) fn indexed(shading: Shd80) -> ShadingPaint {
  paint(
    u16::from(shading.pattern),
    super::indexed_color(shading.foreground_color_index),
    super::indexed_color(shading.background_color_index),
  )
}

pub(super) fn direct(shading: Shd) -> ShadingPaint {
  let color = |value: ColorRef| (value.auto != 0xff).then(|| super::rgb(value));
  paint(
    shading.pattern,
    color(shading.foreground),
    color(shading.background),
  )
}

pub(super) fn is_nil(shading: Shd) -> bool {
  const NIL_COLOR: ColorRef = ColorRef {
    red: 0xff,
    green: 0xff,
    blue: 0xff,
    auto: 0xff,
  };
  shading.pattern == 0xffff
    || (shading.pattern == 0 && shading.foreground == NIL_COLOR && shading.background == NIL_COLOR)
}

fn paint(pattern: u16, foreground: Option<RgbColor>, background: Option<RgbColor>) -> ShadingPaint {
  use ooxmlsdk::schemas::schemas_openxmlformats_org_wordprocessingml_2006_main::ShadingPatternValues as Pattern;

  // MS-DOC Ipat percentages are in thousandths, including the denser range
  // with increments between the original Ipat values.
  const DENSITIES: [u16; 12] = [50, 100, 200, 250, 300, 400, 500, 600, 700, 750, 800, 900];
  const EXTENDED_DENSITIES: [u16; 27] = [
    25, 75, 125, 150, 175, 225, 275, 325, 350, 375, 425, 450, 475, 525, 550, 575, 625, 650, 675,
    725, 775, 825, 850, 875, 925, 950, 975,
  ];
  let pattern = match pattern {
    0x00 => Pattern::Clear,
    0x01 => Pattern::Solid,
    0x02..=0x0d => {
      return super::super::word_percentage_shading(
        foreground,
        background,
        DENSITIES[usize::from(pattern - 0x02)],
      );
    }
    0x0e => Pattern::HorizontalStripe,
    0x0f => Pattern::VerticalStripe,
    0x10 => Pattern::ReverseDiagonalStripe,
    0x11 => Pattern::DiagonalStripe,
    0x12 => Pattern::HorizontalCross,
    0x13 => Pattern::DiagonalCross,
    0x14 => Pattern::ThinHorizontalStripe,
    0x15 => Pattern::ThinVerticalStripe,
    0x16 => Pattern::ThinReverseDiagonalStripe,
    0x17 => Pattern::ThinDiagonalStripe,
    0x18 => Pattern::ThinHorizontalCross,
    0x19 => Pattern::ThinDiagonalCross,
    0x23..=0x3d => {
      return super::super::word_percentage_shading(
        foreground,
        background,
        EXTENDED_DENSITIES[usize::from(pattern - 0x23)],
      );
    }
    _ => return ShadingPaint::None,
  };
  super::super::word_shading_paint(pattern, foreground, background)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn binary_text_shading_keeps_fractional_densities_and_explicit_clears() {
    let white = ColorRef {
      red: 255,
      green: 255,
      blue: 255,
      auto: 0,
    };
    let auto = ColorRef {
      red: 0,
      green: 0,
      blue: 0,
      auto: 255,
    };
    for (pattern, gray) in [(6, 178), (43, 166), (44, 159)] {
      let indexed = SprmOperand::Word(((pattern << 10) | 0x100u16).to_le_bytes());
      let direct = SprmOperand::Shading(Shd {
        foreground: auto,
        background: white,
        pattern,
      });
      let expected = Some(ShadingPaint::Solid(RgbColor {
        r: gray,
        g: gray,
        b: gray,
      }));
      assert_eq!(text(&indexed), expected);
      assert_eq!(text(&direct), expected);
    }
    assert_eq!(text(&SprmOperand::Word([0; 2])), Some(ShadingPaint::None));
    assert_eq!(text(&SprmOperand::Word([255; 2])), Some(ShadingPaint::None));
  }
}
