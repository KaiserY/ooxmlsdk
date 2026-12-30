use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;

use crate::common::drawingml_color::Color;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LineProperties {
  pub(crate) fill: LineFill,
  pub(crate) width_emu: Option<i64>,
  pub(crate) placeholder_color: Option<Color>,
  pub(crate) source_outline: Option<Box<a::Outline>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LineFill {
  Unspecified,
  None,
  Solid(Option<Color>),
  Gradient(std::boxed::Box<a::GradientFill>),
  Pattern(std::boxed::Box<a::PatternFill>),
  ResolvedPattern(Box<crate::common::PatternFill>),
}

// The seven named CT_LineProperties elements have distinct generated
// choice enums. Normalize them before resolving theme paint and pen geometry.
pub(crate) trait ToOutline {
  fn to_outline(&self) -> a::Outline;
}

macro_rules! impl_outline {
  ($name:ident, $fill:ident: $fill_choice:ident, $dash:ident: $dash_choice:ident, $join:ident: $join_choice:ident) => {
    impl ToOutline for a::$name {
      fn to_outline(&self) -> a::Outline {
        a::Outline {
          width: self.width,
          cap_type: self.cap_type,
          compound_line_type: self.compound_line_type,
          alignment: self.alignment,
          outline_choice1: self.$fill.clone().map(|fill| match fill {
            a::$fill_choice::NoFill(v) => a::OutlineChoice::NoFill(v),
            a::$fill_choice::SolidFill(v) => a::OutlineChoice::SolidFill(v),
            a::$fill_choice::GradientFill(v) => a::OutlineChoice::GradientFill(v),
            a::$fill_choice::PatternFill(v) => a::OutlineChoice::PatternFill(v),
          }),
          outline_choice2: self.$dash.clone().map(|dash| match dash {
            a::$dash_choice::PresetDash(v) => a::OutlineChoice2::PresetDash(v),
            a::$dash_choice::CustomDash(v) => a::OutlineChoice2::CustomDash(v),
          }),
          outline_choice3: self.$join.clone().map(|join| match join {
            a::$join_choice::Round => a::OutlineChoice3::Round,
            a::$join_choice::LineJoinBevel => a::OutlineChoice3::LineJoinBevel,
            a::$join_choice::Miter(v) => a::OutlineChoice3::Miter(v),
          }),
          head_end: self.head_end.clone(),
          tail_end: self.tail_end.clone(),
          line_properties_extension_list: self.line_properties_extension_list.clone(),
          ..Default::default()
        }
      }
    }
  };
}

impl_outline!(
  Underline,
  underline_choice1: UnderlineChoice,
  underline_choice2: UnderlineChoice2,
  underline_choice3: UnderlineChoice3
);
impl_outline!(
  LeftBorderLineProperties,
  left_border_line_properties_choice1: LeftBorderLinePropertiesChoice,
  left_border_line_properties_choice2: LeftBorderLinePropertiesChoice2,
  left_border_line_properties_choice3: LeftBorderLinePropertiesChoice3
);
impl_outline!(
  RightBorderLineProperties,
  right_border_line_properties_choice1: RightBorderLinePropertiesChoice,
  right_border_line_properties_choice2: RightBorderLinePropertiesChoice2,
  right_border_line_properties_choice3: RightBorderLinePropertiesChoice3
);
impl_outline!(
  TopBorderLineProperties,
  top_border_line_properties_choice1: TopBorderLinePropertiesChoice,
  top_border_line_properties_choice2: TopBorderLinePropertiesChoice2,
  top_border_line_properties_choice3: TopBorderLinePropertiesChoice3
);
impl_outline!(
  BottomBorderLineProperties,
  bottom_border_line_properties_choice1: BottomBorderLinePropertiesChoice,
  bottom_border_line_properties_choice2: BottomBorderLinePropertiesChoice2,
  bottom_border_line_properties_choice3: BottomBorderLinePropertiesChoice3
);
impl_outline!(
  TopLeftToBottomRightBorderLineProperties,
  top_left_to_bottom_right_border_line_properties_choice1: TopLeftToBottomRightBorderLinePropertiesChoice,
  top_left_to_bottom_right_border_line_properties_choice2: TopLeftToBottomRightBorderLinePropertiesChoice2,
  top_left_to_bottom_right_border_line_properties_choice3: TopLeftToBottomRightBorderLinePropertiesChoice3
);
impl_outline!(
  BottomLeftToTopRightBorderLineProperties,
  bottom_left_to_top_right_border_line_properties_choice1: BottomLeftToTopRightBorderLinePropertiesChoice,
  bottom_left_to_top_right_border_line_properties_choice2: BottomLeftToTopRightBorderLinePropertiesChoice2,
  bottom_left_to_top_right_border_line_properties_choice3: BottomLeftToTopRightBorderLinePropertiesChoice3
);

impl LineProperties {
  pub(crate) fn from_dml_outline(outline: &a::Outline) -> Option<Self> {
    Self::from_owned_outline(outline.clone())
  }

  pub(super) fn from_dml_border(line: &impl ToOutline) -> Option<Self> {
    Self::from_owned_outline(line.to_outline())
  }

  fn from_owned_outline(outline: a::Outline) -> Option<Self> {
    let fill = match outline.outline_choice1.as_ref() {
      Some(a::OutlineChoice::NoFill(_)) => LineFill::None,
      Some(a::OutlineChoice::SolidFill(fill)) => LineFill::Solid(color_from_solid_fill(fill)),
      Some(a::OutlineChoice::GradientFill(fill)) => LineFill::Gradient(fill.clone()),
      Some(a::OutlineChoice::PatternFill(fill)) => LineFill::Pattern(fill.clone()),
      None => LineFill::Unspecified,
    };

    // A line can override only its decorations or stroke style while keeping
    // the theme's fill and width (ECMA-376 Part 1, 20.1.2.2.24/20.1.8.57).
    if fill == LineFill::Unspecified
      && outline.width.is_none()
      && outline.cap_type.is_none()
      && outline.compound_line_type.is_none()
      && outline.alignment.is_none()
      && outline.outline_choice2.is_none()
      && outline.outline_choice3.is_none()
      && outline.head_end.is_none()
      && outline.tail_end.is_none()
      && outline.line_properties_extension_list.is_none()
    {
      None
    } else {
      Some(Self {
        fill,
        width_emu: outline.width.map(i64::from),
        placeholder_color: None,
        source_outline: Some(Box::new(outline)),
      })
    }
  }

  pub(crate) fn with_placeholder_color(mut self, placeholder_color: Option<Color>) -> Self {
    self.placeholder_color = placeholder_color;
    self
  }
}

fn color_from_solid_fill(fill: &a::SolidFill) -> Option<Color> {
  fill.solid_fill_choice.as_ref().map(Color::from)
}
