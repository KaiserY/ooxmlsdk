use ooxmlsdk::schemas::{a, cdr, p};

use std::collections::HashMap;

use crate::common::drawingml_color::Color;
use crate::pptx::slide::ImageResource;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FillProperties {
  pub(crate) kind: FillKind,
  pub(crate) placeholder_color: Option<Color>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FillKind {
  None,
  /// Paint the portion of the slide background directly behind the shape.
  ///
  /// PresentationML `p:sp/@useBgFill` is not equivalent to `a:noFill`: it
  /// retains a distinct, page-relative fill mode through layout lowering.
  SlideBackground,
  Solid(Option<Color>),
  Group,
  Gradient(std::boxed::Box<a::GradientFill>),
  Blip(Box<BitmapFill>),
  Pattern(std::boxed::Box<a::PatternFill>),
  /// Native OfficeArt brushes already resolved against the slide color scheme.
  ResolvedBrush(Box<crate::common::Fill<'static>>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BitmapFill {
  pub(crate) source: a::BlipFill,
  image: BitmapImage,
}

#[derive(Clone, Debug, PartialEq)]
enum BitmapImage {
  SlideRelationship,
  PartRelationship(Option<ImageResource>),
}

impl BitmapFill {
  fn lookup<'a>(&self, images: &'a HashMap<String, ImageResource>) -> Option<&'a ImageResource> {
    images.get(self.source.blip.as_ref()?.embed.as_deref()?)
  }

  pub(crate) fn image<'a>(
    &'a self,
    images: &'a HashMap<String, ImageResource>,
  ) -> Option<&'a ImageResource> {
    match &self.image {
      BitmapImage::SlideRelationship => self.lookup(images),
      BitmapImage::PartRelationship(image) => image.as_ref(),
    }
  }
}

impl FillKind {
  pub(crate) fn resolved_bitmap(source: a::BlipFill, image: Option<ImageResource>) -> Self {
    Self::Blip(Box::new(BitmapFill {
      source,
      image: BitmapImage::PartRelationship(image),
    }))
  }

  pub(crate) fn bitmap(source: &a::BlipFill) -> Self {
    Self::Blip(Box::new(BitmapFill {
      source: source.clone(),
      image: BitmapImage::SlideRelationship,
    }))
  }
}

// These schema choices all carry the same DrawingML fill alternatives.
macro_rules! drawingml_fill_choices {
  ($schema:ident, $($method:ident($choice:ident)),+ $(,)?) => {
    $(
      pub(crate) fn $method(choice: &$schema::$choice) -> Self {
        use $schema::$choice as Choice;
        Self {
          kind: match choice {
            Choice::NoFill(_) => FillKind::None,
            Choice::SolidFill(fill) => FillKind::Solid(color_from_solid_fill(fill)),
            Choice::GradientFill(fill) => FillKind::Gradient(fill.clone()),
            Choice::BlipFill(fill) => FillKind::bitmap(fill),
            Choice::PatternFill(fill) => FillKind::Pattern(fill.clone()),
            Choice::GroupFill => FillKind::Group,
          },
          placeholder_color: None,
        }
      }
    )+
  };
}

impl FillProperties {
  pub(crate) fn bind_bitmap(&mut self, images: &HashMap<String, ImageResource>) {
    if let FillKind::Blip(bitmap) = &mut self.kind {
      bitmap.image = BitmapImage::PartRelationship(bitmap.lookup(images).cloned());
    }
  }

  drawingml_fill_choices!(
    a,
    from_fill_overlay_choice(FillOverlayChoice),
    from_fill_choice(FillPropertiesChoice),
    from_fill_style_choice(FillStyleListChoice),
    from_background_fill_style_choice(BackgroundFillStyleListChoice),
    from_table_properties_choice(TablePropertiesChoice),
    from_table_cell_properties_choice(TableCellPropertiesChoice),
  );
  drawingml_fill_choices!(
    p,
    from_pml_shape_fill(ShapePropertiesChoice2),
    from_pml_group_shape_fill(GroupShapePropertiesChoice),
  );
  drawingml_fill_choices!(cdr, from_chart_shape_fill(ShapePropertiesChoice2));

  pub(crate) fn from_dml_fill_properties(properties: &a::FillProperties) -> Option<Self> {
    properties
      .fill_properties_choice
      .as_ref()
      .map(Self::from_fill_choice)
  }

  pub(crate) fn with_placeholder_color(mut self, placeholder_color: Option<Color>) -> Self {
    self.placeholder_color = placeholder_color;
    self
  }
}

fn color_from_solid_fill(fill: &a::SolidFill) -> Option<Color> {
  fill.solid_fill_choice.as_ref().map(Color::from)
}
