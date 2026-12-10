use ooxmlsdk::schemas::schemas_openxmlformats_org_presentationml_2006_main as p;

use super::drawingml::shape::{Shape, ShapeService};
use super::drawingml::text_body::{TextBody, TextParagraph, TextRun, TextRunKind};
use super::drawingml::text_list_style::TextListStyle;
use super::slide::{ShapeLocation, SlidePersist};

const MASTER_PLACEHOLDER_INDEX: u32 = u32::MAX;

#[derive(Clone, Debug)]
pub(crate) struct PptShape {
  pub(crate) shape: Shape,
  pub(crate) shape_location: ShapeLocation,
}

impl PptShape {
  pub(crate) fn new(service_name: ShapeService, shape_location: ShapeLocation) -> Self {
    let mut shape = Shape::new(service_name);
    shape.shape_location = Some(shape_location);
    Self {
      shape,
      shape_location,
    }
  }

  pub(crate) fn into_shape(mut self, slide_persist: &SlidePersist) -> Shape {
    if let Some(fill) = &mut self.shape.fill_properties {
      // Resolve the direct fill before this shape can be copied into a
      // descendant fragment that reuses the same relationship ID.
      fill.bind_bitmap(&slide_persist.image_resources);
    }
    self.set_text_master_styles(slide_persist);
    self.apply_empty_placeholder_text(slide_persist);
    self.shape
  }

  pub(crate) fn apply_placeholder(
    &mut self,
    slide_persist: &mut SlidePersist,
    placeholder: &p::PlaceholderShape,
    inherit_text: bool,
  ) {
    let sub_type = placeholder.r#type.unwrap_or(p::PlaceholderValues::Object);
    self.shape.sub_type = Some(sub_type);
    let index = placeholder
      .index
      .filter(|&index| index != MASTER_PLACEHOLDER_INDEX);
    self.shape.sub_type_index = index;

    let find_by_type = |scope| {
      let (first, second) = placeholder_candidates(sub_type);
      find_placeholder_path(&slide_persist.shapes, first, second, index, scope)
    };
    let matched = match self.shape_location {
      ShapeLocation::Master => None,
      ShapeLocation::Layout => find_by_type(PlaceholderCandidateScope::MasterOnly),
      ShapeLocation::Slide if slide_persist.is_notes => {
        find_by_type(PlaceholderCandidateScope::InheritedOnly)
      }
      ShapeLocation::Slide if placeholder.index == Some(MASTER_PLACEHOLDER_INDEX) => {
        // This sentinel selects the slide master's placeholder by type.
        find_by_type(PlaceholderCandidateScope::MasterOnly)
      }
      ShapeLocation::Slide => {
        // MS-OI29500 §2.1.1127 matches slide placeholders to their layout by
        // index. The schema default is zero. A same-index slide sibling or
        // master shape cannot supply the layout's placeholder properties.
        find_layout_placeholder(&slide_persist.shapes, index.unwrap_or_default())
      }
    };
    let Some((path, reference)) = matched else {
      return;
    };
    if reference.shape_location == Some(ShapeLocation::Layout) && !slide_persist.is_notes {
      // PowerPoint also uses the matched layout's text role when the slide
      // declares a conflicting type at this index.
      self.shape.sub_type = reference.sub_type;
    }
    // For a graphic frame or picture, keep cNvPr/@hidden and leave the
    // layout's prompt text on its own placeholder.
    let directly_hidden = !inherit_text && self.shape.hidden;
    self
      .shape
      .apply_shape_reference_with_text(&reference, inherit_text);
    if self.shape_location == ShapeLocation::Slide
      && reference.shape_location == Some(ShapeLocation::Layout)
      && let Some(body) = &mut self.shape.text_body
    {
      // The matched layout supplies the editing prompt. A local text body
      // replaces these runs while retaining the inherited body properties.
      for run in body
        .paragraphs
        .iter_mut()
        .flat_map(|paragraph| &mut paragraph.runs)
      {
        run.kind = TextRunKind::Placeholder;
      }
    }
    self.shape.hidden |= directly_hidden;
    self.shape.set_placeholder(reference);
    mark_referenced(&mut slide_persist.shapes, &path);
  }

  pub(crate) fn set_text_master_styles(&mut self, slide_persist: &SlidePersist) {
    // PPTShape::addShape merges master text list style, placeholder text body
    // style, and the current shape text body style before shape creation.
    let mut style = TextListStyle::default();
    if let Some(theme_style) = slide_persist
      .theme_text_body_defaults
      .as_ref()
      .and_then(|text_body| text_body.list_style.as_ref())
    {
      style.merge_from(theme_style);
    }
    if let Some(master_style) = slide_persist.get_sub_type_text_list_style(self.shape.sub_type) {
      style.merge_from(master_style);
    }
    if let Some(placeholder) = &self.shape.placeholder {
      // LibreOffice PPTShape::addShape only rebuilds from the resolved
      // placeholder's cached master style in the indexed-placeholder path.
      // An unindexed title placeholder keeps the slide master's titleStyle
      // and overlays only the placeholder's direct txBody/lstStyle.
      if self.shape.sub_type_index.is_some()
        && let Some(placeholder_master_style) = &placeholder.master_text_list_style
      {
        style.merge_from(placeholder_master_style);
      }
      if let Some(placeholder_text_style) = placeholder
        .text_body
        .as_ref()
        .and_then(|text_body| text_body.list_style.as_ref())
      {
        style.merge_from(placeholder_text_style);
      }
    }
    // TextBody applies its own list style after the master and placeholder.
    // Folding it into the master here also would let a local outline level
    // hide inherited default run properties before the two are combined.
    if !style.is_empty() {
      self.shape.set_master_text_list_style(style);
    }
  }

  fn apply_empty_placeholder_text(&mut self, slide_persist: &SlidePersist) {
    if self.shape_location != ShapeLocation::Slide || slide_persist.is_master {
      return;
    }
    let Some(prompt) = placeholder_prompt_text(self.shape.sub_type, slide_persist.is_notes) else {
      return;
    };
    let Some(text_body) = &mut self.shape.text_body else {
      return;
    };
    if !text_body_is_empty(text_body) {
      return;
    }
    // LibreOffice keeps localized prompt text in the imported model, but its
    // drawing primitive wraps that text in ExclusiveEditViewPrimitive2D. Keep
    // the prompt available for placeholder state without lowering it into
    // printed/slideshow output.
    if text_body.paragraphs.is_empty() {
      text_body.paragraphs.push(TextParagraph::default());
    }
    let paragraph = text_body
      .paragraphs
      .first_mut()
      .expect("placeholder text body has a paragraph");
    paragraph.runs.push(TextRun {
      text: prompt.to_string(),
      kind: TextRunKind::Placeholder,
      hyperlink_url: None,
      field_type: None,
      run_properties: None,
      math_source: None,
      field_paragraph_properties: None,
    });
  }
}

fn text_body_is_empty(text_body: &TextBody) -> bool {
  text_body
    .paragraphs
    .iter()
    .flat_map(|paragraph| paragraph.runs.iter())
    .all(|run| run.text.is_empty())
}

fn placeholder_prompt_text(
  sub_type: Option<p::PlaceholderValues>,
  is_notes: bool,
) -> Option<&'static str> {
  match (sub_type?, is_notes) {
    (p::PlaceholderValues::Title | p::PlaceholderValues::CenteredTitle, false) => {
      Some("Click to add Title")
    }
    _ => None,
  }
}

fn placeholder_candidates(
  sub_type: p::PlaceholderValues,
) -> (p::PlaceholderValues, Option<p::PlaceholderValues>) {
  let fallback = match sub_type {
    p::PlaceholderValues::CenteredTitle => Some(p::PlaceholderValues::Title),
    p::PlaceholderValues::SubTitle | p::PlaceholderValues::Object => {
      Some(p::PlaceholderValues::Body)
    }
    _ => None,
  };
  (sub_type, fallback)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlaceholderCandidateScope {
  InheritedOnly,
  MasterOnly,
}

impl PlaceholderCandidateScope {
  fn accepts(self, location: Option<ShapeLocation>) -> bool {
    match self {
      Self::InheritedOnly => location != Some(ShapeLocation::Slide),
      Self::MasterOnly => location == Some(ShapeLocation::Master),
    }
  }
}

fn find_placeholder_path(
  shapes: &[Shape],
  first: p::PlaceholderValues,
  second: Option<p::PlaceholderValues>,
  index: Option<u32>,
  scope: PlaceholderCandidateScope,
) -> Option<(Vec<usize>, Shape)> {
  let mut choices: [Option<Vec<usize>>; 5] = Default::default();
  find_placeholder_candidates(
    shapes,
    first,
    second,
    index,
    scope,
    &mut Vec::new(),
    &mut choices,
  );
  let path = choices.into_iter().flatten().next()?;
  let shape = shape_at_path(shapes, &path)?.clone();
  Some((path, shape))
}

fn find_placeholder_candidates(
  shapes: &[Shape],
  first: p::PlaceholderValues,
  second: Option<p::PlaceholderValues>,
  index: Option<u32>,
  scope: PlaceholderCandidateScope,
  path: &mut Vec<usize>,
  choices: &mut [Option<Vec<usize>>; 5],
) {
  for (shape_index, shape) in shapes.iter().enumerate().rev() {
    path.push(shape_index);
    if shape.sub_type.is_some() && scope.accepts(shape.shape_location) {
      add_placeholder_choice(shape, first, second, index, path, choices);
    }
    if !shape.children.is_empty() {
      find_placeholder_candidates(&shape.children, first, second, index, scope, path, choices);
      if choices[0].is_some() {
        path.pop();
        return;
      }
    }
    path.pop();
  }
}

fn add_placeholder_choice(
  shape: &Shape,
  first: p::PlaceholderValues,
  second: Option<p::PlaceholderValues>,
  index: Option<u32>,
  path: &[usize],
  choices: &mut [Option<Vec<usize>>; 5],
) {
  let same_first = shape.sub_type == Some(first);
  let same_second = second.is_some_and(|candidate| shape.sub_type == Some(candidate));
  let same_index = shape.sub_type_index == index;
  let priority = if same_index && same_first {
    Some(0)
  } else if !same_index && same_first {
    Some(1)
  } else if same_index && same_second {
    Some(2)
  } else if !same_index && same_second {
    Some(3)
  } else if same_index {
    Some(4)
  } else {
    None
  };
  if let Some(priority) = priority
    && choices[priority].is_none()
  {
    choices[priority] = Some(path.to_vec());
  }
}

fn shape_at_path<'a>(shapes: &'a [Shape], path: &[usize]) -> Option<&'a Shape> {
  let (&index, rest) = path.split_first()?;
  let shape = shapes.get(index)?;
  if rest.is_empty() {
    Some(shape)
  } else {
    shape_at_path(&shape.children, rest)
  }
}

fn find_layout_placeholder(shapes: &[Shape], index: u32) -> Option<(Vec<usize>, Shape)> {
  // Some authored layouts reuse index zero. PowerPoint takes the first
  // placeholder with that index in layout order, even when its type differs.
  shapes.iter().enumerate().find_map(|(position, shape)| {
    if shape.shape_location == Some(ShapeLocation::Layout)
      && shape.sub_type.is_some()
      && shape.sub_type_index.unwrap_or_default() == index
    {
      return Some((vec![position], shape.clone()));
    }
    let (mut path, reference) = find_layout_placeholder(&shape.children, index)?;
    path.insert(0, position);
    Some((path, reference))
  })
}

fn mark_referenced(shapes: &mut [Shape], path: &[usize]) {
  let Some((&index, rest)) = path.split_first() else {
    return;
  };
  let Some(shape) = shapes.get_mut(index) else {
    return;
  };
  if rest.is_empty() {
    shape.set_referenced(true);
  } else {
    mark_referenced(&mut shape.children, rest);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::pptx::slide::SlideSize;

  #[test]
  fn unindexed_layout_placeholder_leaves_ordinary_master_shapes_visible() {
    let mut slide = SlidePersist::new_layout(
      "ppt/slideLayouts/slideLayout1.xml".into(),
      SlideSize {
        width_pt: 720.0,
        height_pt: 540.0,
      },
    );
    let mut button = Shape::new(ShapeService::Outliner);
    button.shape_location = Some(ShapeLocation::Master);
    slide.shapes.push(button);

    for index in [None, Some(u32::MAX)] {
      let mut layout_title = PptShape::new(ShapeService::Outliner, ShapeLocation::Layout);
      layout_title.apply_placeholder(
        &mut slide,
        &p::PlaceholderShape {
          r#type: Some(p::PlaceholderValues::Title),
          index,
          ..Default::default()
        },
        true,
      );
      assert!(layout_title.shape.placeholder.is_none());
      assert!(!slide.shapes[0].referenced);
    }
  }

  #[test]
  fn omitted_placeholder_type_uses_object_default_before_index_matching() {
    let mut slide = SlidePersist::new_layout(
      "ppt/slideLayouts/slideLayout1.xml".to_string(),
      SlideSize {
        width_pt: 720.0,
        height_pt: 540.0,
      },
    );
    let mut body = Shape::new(ShapeService::Outliner);
    body.shape_location = Some(ShapeLocation::Master);
    body.sub_type = Some(p::PlaceholderValues::Body);
    body.sub_type_index = Some(1);
    let mut date = Shape::new(ShapeService::DateTime);
    date.shape_location = Some(ShapeLocation::Master);
    date.sub_type = Some(p::PlaceholderValues::DateAndTime);
    date.sub_type_index = Some(2);
    slide.shapes = vec![body, date];

    let mut shape = PptShape::new(ShapeService::Outliner, ShapeLocation::Layout);
    shape.apply_placeholder(
      &mut slide,
      &p::PlaceholderShape {
        r#type: None,
        index: Some(2),
        ..p::PlaceholderShape::default()
      },
      true,
    );

    assert_eq!(shape.shape.sub_type, Some(p::PlaceholderValues::Object));
    assert_eq!(
      shape
        .shape
        .placeholder
        .as_deref()
        .and_then(|placeholder| placeholder.sub_type),
      Some(p::PlaceholderValues::Body)
    );
  }
}
