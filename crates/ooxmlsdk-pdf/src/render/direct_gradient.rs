use pdf_writer::types::{FunctionShadingType, MaskType};
use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref};

use super::direct::RefAllocator;
use super::direct_path_gradient::RasterGradient;
use super::direct_path_gradient::{
  PathGradientProfile, PathGradientRasterSampling, PathGradientResolution, rasterize,
  resolve as resolve_path_gradient, validate_raster,
};
use super::gradient::{linear_line, powerpoint_sigma_stops, stops_for_pdf};
use crate::error::{PdfError, Result};
use ooxmlsdk_layout::common;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ColorStop {
  pub(super) position: f32,
  pub(super) rgb: [f32; 3],
  pub(super) alpha: u8,
}

#[derive(Clone, Debug, PartialEq)]
struct FunctionGradientSpec {
  geometry: FunctionGradientGeometry,
  stops: Vec<ColorStop>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum FunctionGradientGeometry {
  Axial([f32; 4]),
  Radial([f32; 6]),
  Elliptical([f32; 6]),
}

impl FunctionGradientGeometry {
  fn shading_type(&self) -> FunctionShadingType {
    match self {
      Self::Axial(_) => FunctionShadingType::Axial,
      Self::Radial(_) | Self::Elliptical(_) => FunctionShadingType::Radial,
    }
  }

  fn is_radial(&self) -> bool {
    matches!(self, Self::Radial(_) | Self::Elliptical(_))
  }
}

#[derive(Clone, Debug)]
struct ExponentialFunction<const N: usize> {
  id: Ref,
  start: [f32; N],
  end: [f32; N],
}

#[derive(Clone, Debug)]
enum GradientFunction<const N: usize> {
  Exponential(ExponentialFunction<N>),
  Sampled {
    id: Ref,
    samples: Vec<u8>,
  },
  Stitching {
    id: Ref,
    segments: Vec<ExponentialFunction<N>>,
    bounds: Vec<f32>,
  },
}

impl<const N: usize> GradientFunction<N> {
  fn root_id(&self) -> Ref {
    match self {
      Self::Exponential(function) => function.id,
      Self::Stitching { id, .. } | Self::Sampled { id, .. } => *id,
    }
  }
}

#[derive(Clone, Debug)]
struct GradientResource {
  name: Vec<u8>,
  shading_id: Ref,
  spec: FunctionGradientSpec,
  function: GradientFunction<3>,
  opacity: GradientOpacity,
  soft_mask: Option<GradientSoftMaskResource>,
  exposed_as_shading: bool,
  pattern: Option<GradientPatternResource>,
}

#[derive(Clone, Debug)]
struct GradientPatternResource {
  name: Vec<u8>,
  id: Ref,
}

#[derive(Clone, Debug)]
struct GradientSoftMaskResource {
  name: Vec<u8>,
  shading_name: Vec<u8>,
  shading_id: Ref,
  function: GradientFunction<1>,
  form_id: Ref,
  ext_graphics_id: Ref,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum GradientOpacity {
  Opaque,
  Constant(u8),
  SoftMask { name: Vec<u8> },
}

#[derive(Clone, Debug)]
pub(super) enum RegisteredGradient {
  Solid(common::Color),
  Shading {
    name: Vec<u8>,
    opacity: GradientOpacity,
    rectangle: Option<super::paint::PaintClipRect>,
  },
  Pattern {
    name: Vec<u8>,
    opacity: GradientOpacity,
  },
  Raster(RasterGradient),
}

#[derive(Clone, Debug)]
pub(super) enum RegisteredGradientPattern {
  Solid(common::Color),
  Pattern {
    name: Vec<u8>,
    opacity: GradientOpacity,
  },
  Raster(RasterGradient),
}

#[derive(Debug)]
pub(super) struct DirectGradientSet {
  resources: Vec<GradientResource>,
  mask_bbox: [f32; 4],
  layout_to_stream: [f32; 6],
  path_profile: PathGradientProfile,
}

impl DirectGradientSet {
  pub(super) fn new(
    mask_bbox: [f32; 4],
    layout_to_stream: [f32; 6],
    path_profile: PathGradientProfile,
  ) -> Self {
    Self {
      resources: Vec::new(),
      mask_bbox,
      layout_to_stream,
      path_profile,
    }
  }

  pub(super) fn validate(
    gradient: &common::GradientFill<'static>,
    bounds: common::Rect,
  ) -> Result<()> {
    let profile = PathGradientProfile {
      opaque_vector_gradients: false,
      office_document: None,
      raster_sampling: PathGradientRasterSampling::BoundedPixelsPerPoint(2.0),
    };
    if let ResolvedGradient::Raster { path, stops } = resolve(gradient, bounds, profile)? {
      validate_raster(path, &stops, bounds, profile, false)?;
    }
    Ok(())
  }

  pub(super) fn stroke_is_transparent(&self, gradient: &common::GradientFill<'_>) -> Result<bool> {
    if gradient.stops.iter().any(|stop| stop.color.a != 0) {
      return Ok(false);
    }
    if !self.path_profile.opaque_vector_gradients || gradient.stops.len() < 2 {
      return Ok(true);
    }
    match gradient.path {
      None => Ok(false),
      Some(path) => Ok(matches!(
        resolve_path_gradient(path, self.path_profile)?,
        PathGradientResolution::Raster
      )),
    }
  }

  pub(super) fn register(
    &mut self,
    gradient: &common::GradientFill<'static>,
    bounds: common::Rect,
    commands: Option<&[common::PathCommand]>,
    refs: &mut RefAllocator,
  ) -> Result<RegisteredGradient> {
    let spec = match resolve(gradient, bounds, self.path_profile)? {
      ResolvedGradient::Solid(color) => return Ok(RegisteredGradient::Solid(color)),
      ResolvedGradient::Function(spec) => spec,
      ResolvedGradient::Raster { path, stops } => {
        return Ok(RegisteredGradient::Raster(rasterize(
          path,
          &stops,
          bounds,
          commands,
          self.path_profile,
        )?));
      }
    };

    let index = self.register_resource(spec, refs)?;
    if self.resources[index].spec.geometry.is_radial() {
      self.ensure_pattern(index, refs)?;
      let resource = &self.resources[index];
      let pattern = resource
        .pattern
        .as_ref()
        .expect("radial gradient pattern was registered");
      Ok(RegisteredGradient::Pattern {
        name: pattern.name.clone(),
        opacity: resource.opacity.clone(),
      })
    } else {
      let resource = &mut self.resources[index];
      resource.exposed_as_shading = true;
      Ok(RegisteredGradient::Shading {
        name: resource.name.clone(),
        opacity: resource.opacity.clone(),
        // PowerPoint records rectangular axial fills as a PDF rectangle.
        // Quarter turns can leave a few ULPs of skew in transformed corners.
        rectangle: commands
          .filter(|_| self.path_profile.office_document == Some(crate::PdfDocumentKind::Pptx))
          .and_then(|path| {
            super::paint::rectangular_path_clip_by(path, |a, b| {
              let scale = bounds
                .size
                .width
                .0
                .max(bounds.size.height.0)
                .max(a.abs())
                .max(b.abs());
              (a - b).abs() <= 2. * f32::EPSILON * scale
            })
          }),
      })
    }
  }

  pub(super) fn register_pattern(
    &mut self,
    gradient: &common::GradientFill<'static>,
    definition_bounds: common::Rect,
    raster_bounds: common::Rect,
    commands: Option<&[common::PathCommand]>,
    refs: &mut RefAllocator,
  ) -> Result<RegisteredGradientPattern> {
    let spec = match resolve(gradient, definition_bounds, self.path_profile)? {
      ResolvedGradient::Solid(color) => return Ok(RegisteredGradientPattern::Solid(color)),
      ResolvedGradient::Function(spec) => spec,
      ResolvedGradient::Raster { path, stops } => {
        return Ok(RegisteredGradientPattern::Raster(rasterize(
          path,
          &stops,
          raster_bounds,
          commands,
          self.path_profile,
        )?));
      }
    };
    self.register_function_pattern(spec, refs)
  }

  /// EMF+ has already supplied a brush axis in the local form space.
  pub(super) fn register_metafile_gradient(
    &mut self,
    geometry: FunctionGradientGeometry,
    stops: Vec<ColorStop>,
    refs: &mut RefAllocator,
  ) -> Result<Vec<u8>> {
    let index = self.register_resource(FunctionGradientSpec { geometry, stops }, refs)?;
    self.ensure_pattern(index, refs)?;
    Ok(
      self.resources[index]
        .pattern
        .as_ref()
        .expect("registered pattern")
        .name
        .clone(),
    )
  }

  fn register_function_pattern(
    &mut self,
    spec: FunctionGradientSpec,
    refs: &mut RefAllocator,
  ) -> Result<RegisteredGradientPattern> {
    let index = self.register_resource(spec, refs)?;
    self.ensure_pattern(index, refs)?;
    let resource = &self.resources[index];
    let pattern = resource
      .pattern
      .as_ref()
      .expect("gradient pattern was registered");
    Ok(RegisteredGradientPattern::Pattern {
      name: pattern.name.clone(),
      opacity: resource.opacity.clone(),
    })
  }

  fn register_resource(
    &mut self,
    spec: FunctionGradientSpec,
    refs: &mut RefAllocator,
  ) -> Result<usize> {
    if let Some(index) = self
      .resources
      .iter()
      .position(|resource| resource.spec == spec)
    {
      return Ok(index);
    }
    let index = self.resources.len();
    let shading_id = refs.alloc()?;
    let function = allocate_function(&spec.stops, refs, |stop| stop.rgb)?;
    let (opacity, soft_mask) = allocate_opacity(&spec, index, refs)?;
    self.resources.push(GradientResource {
      name: format!("Sh{index}").into_bytes(),
      shading_id,
      spec,
      function,
      opacity,
      soft_mask,
      exposed_as_shading: false,
      pattern: None,
    });
    Ok(index)
  }

  fn ensure_pattern(&mut self, index: usize, refs: &mut RefAllocator) -> Result<()> {
    if self.resources[index].pattern.is_some() {
      return Ok(());
    }
    let pattern_index = self
      .resources
      .iter()
      .filter(|resource| resource.pattern.is_some())
      .count();
    self.resources[index].pattern = Some(GradientPatternResource {
      name: format!("P{pattern_index}").into_bytes(),
      id: refs.alloc()?,
    });
    Ok(())
  }

  pub(super) fn has_shadings(&self) -> bool {
    self
      .resources
      .iter()
      .any(|resource| resource.exposed_as_shading)
  }

  pub(super) fn has_patterns(&self) -> bool {
    self
      .resources
      .iter()
      .any(|resource| resource.pattern.is_some())
  }

  pub(super) fn has_soft_masks(&self) -> bool {
    self
      .resources
      .iter()
      .any(|resource| resource.soft_mask.is_some())
  }

  pub(super) fn dictionary_entries(&self) -> impl Iterator<Item = (Name<'_>, Ref)> + '_ {
    self
      .resources
      .iter()
      .filter(|resource| resource.exposed_as_shading)
      .map(|resource| (Name(resource.name.as_slice()), resource.shading_id))
  }

  pub(super) fn pattern_dictionary_entries(&self) -> impl Iterator<Item = (Name<'_>, Ref)> + '_ {
    self.resources.iter().filter_map(|resource| {
      resource
        .pattern
        .as_ref()
        .map(|pattern| (Name(pattern.name.as_slice()), pattern.id))
    })
  }

  pub(super) fn soft_mask_dictionary_entries(&self) -> impl Iterator<Item = (Name<'_>, Ref)> + '_ {
    self.resources.iter().filter_map(|resource| {
      resource
        .soft_mask
        .as_ref()
        .map(|mask| (Name(mask.name.as_slice()), mask.ext_graphics_id))
    })
  }

  pub(super) fn write_objects(&self, pdf: &mut Pdf) {
    for resource in &self.resources {
      write_function(pdf, &resource.function);
      write_function_shading(
        pdf,
        resource.shading_id,
        &resource.spec,
        resource.function.root_id(),
        false,
      );
      if let Some(pattern) = &resource.pattern {
        let mut writer = pdf.shading_pattern(pattern.id);
        let matrix = match resource.spec.geometry {
          FunctionGradientGeometry::Elliptical(matrix) => {
            super::direct::concat_transform(self.layout_to_stream, matrix)
          }
          _ => self.layout_to_stream,
        };
        writer.shading_ref(resource.shading_id).matrix(matrix);
        writer.finish();
      }
      if let Some(mask) = &resource.soft_mask {
        write_soft_mask_objects(pdf, &resource.spec, mask, self.mask_bbox);
      }
    }
  }
}

#[derive(Clone, Debug)]
enum ResolvedGradient {
  Solid(common::Color),
  Function(FunctionGradientSpec),
  Raster {
    path: common::GradientPath,
    stops: Vec<ColorStop>,
  },
}

fn resolve(
  gradient: &common::GradientFill<'static>,
  bounds: common::Rect,
  path_profile: PathGradientProfile,
) -> Result<ResolvedGradient> {
  let powerpoint = path_profile.office_document == Some(crate::PdfDocumentKind::Pptx);
  let reflected_chart = gradient.reflect_linear_tile_for_pdf && gradient.path.is_none();
  let sampled = if powerpoint || reflected_chart {
    powerpoint_sigma_stops(gradient)
  } else {
    None
  };
  let sampled_mirror = sampled.is_some() && gradient.path.is_none();
  let mut source_stops = sampled.unwrap_or_else(|| stops_for_pdf(gradient));
  if source_stops.is_empty() {
    return Err(PdfError::Writer(
      "gradient fill must contain at least one color stop".to_string(),
    ));
  }
  if source_stops.len() == 1 {
    let stop = source_stops.remove(0);
    if !stop.position.is_finite() || !(0.0..=1.0).contains(&stop.position) {
      return Err(PdfError::Writer(format!(
        "gradient stop position {} is outside 0..=1",
        stop.position
      )));
    }
    return Ok(ResolvedGradient::Solid(stop.color));
  }

  let mut stops = Vec::<ColorStop>::with_capacity(source_stops.len() + 2);
  for stop in source_stops {
    if !stop.position.is_finite() || !(0.0..=1.0).contains(&stop.position) {
      return Err(PdfError::Writer(format!(
        "gradient stop position {} is outside 0..=1",
        stop.position
      )));
    }
    let rgb = normalized_rgb(stop.color);
    if let Some(previous) = stops.last() {
      if stop.position < previous.position {
        return Err(PdfError::Writer(
          "gradient stop positions are not monotonically increasing".to_string(),
        ));
      }
      if stop.position == previous.position && rgb == previous.rgb && stop.color.a == previous.alpha
      {
        continue;
      }
    }
    stops.push(ColorStop {
      position: stop.position,
      rgb,
      alpha: stop.color.a,
    });
  }

  if stops[0].position > 0.0 {
    let mut first = stops[0].clone();
    first.position = 0.0;
    stops.insert(0, first);
  }
  if stops.last().is_some_and(|stop| stop.position < 1.0) {
    let mut last = stops.last().expect("gradient has stops").clone();
    last.position = 1.0;
    stops.push(last);
  }

  // Excel chart brushes and PowerPoint's top-to-bottom brush cover the preceding tile.
  // PDFium samples the complete axial function, so this changes the visible
  // color steps even when all painted points lie in the second half.
  let reflect_stops = !sampled_mirror
    && gradient.path.is_none()
    && (reflected_chart
      || (powerpoint
        && gradient
          .angle_degrees
          .is_some_and(|angle| angle.rem_euclid(360.0) == 90.0)))
    && matches!(
      gradient.interpolation,
      common::GradientInterpolation::LinearSrgb | common::GradientInterpolation::PowerPointPreset
    );
  if reflect_stops {
    let mut reflected = Vec::with_capacity(stops.len() * 2 - 1);
    for stop in stops.iter().skip(1).rev() {
      reflected.push(ColorStop {
        position: (1.0 - stop.position) * 0.5,
        ..stop.clone()
      });
    }
    for mut stop in stops {
      stop.position = (1.0 + stop.position) * 0.5;
      reflected.push(stop);
    }
    stops = reflected;
  }

  let geometry = if let Some(path) = gradient.path {
    match resolve_path_gradient(path, path_profile)? {
      PathGradientResolution::Radial(coords) => FunctionGradientGeometry::Radial(coords),
      PathGradientResolution::Elliptical(matrix) => FunctionGradientGeometry::Elliptical(matrix),
      PathGradientResolution::Raster => return Ok(ResolvedGradient::Raster { path, stops }),
    }
  } else {
    FunctionGradientGeometry::Axial(axial_coordinates(
      gradient,
      bounds,
      sampled_mirror || reflect_stops,
    )?)
  };

  // PowerPoint's archival exporter omits the opacity plane from axial and
  // radial PDF shadings. Rasterized fills retain their image soft mask.
  // Choose the color interpolation from the authored stops before this step.
  if path_profile.opaque_vector_gradients {
    for stop in &mut stops {
      stop.alpha = u8::MAX;
    }
  }
  Ok(ResolvedGradient::Function(FunctionGradientSpec {
    geometry,
    stops,
  }))
}

fn axial_coordinates(
  gradient: &common::GradientFill<'static>,
  bounds: common::Rect,
  mirrored: bool,
) -> Result<[f32; 4]> {
  let (start, end) = gradient.line.unwrap_or_else(|| {
    linear_line(
      gradient.definition_bounds.unwrap_or(bounds),
      gradient.angle_degrees,
      gradient.scaled,
    )
  });
  let mut coords = [start.x.0, start.y.0, end.x.0, end.y.0];
  if mirrored {
    coords[0] -= end.x.0 - start.x.0;
    coords[1] -= end.y.0 - start.y.0;
  }
  if !coords.into_iter().all(f32::is_finite) {
    return Err(PdfError::Writer(
      "linear gradient has non-finite coordinates".to_string(),
    ));
  }
  if start == end {
    return Err(PdfError::Writer(
      "linear gradient endpoints must be distinct".to_string(),
    ));
  }

  Ok(coords)
}

fn normalized_rgb(color: common::Color) -> [f32; 3] {
  let maximum = f32::from(u8::MAX);
  [
    f32::from(color.r) / maximum,
    f32::from(color.g) / maximum,
    f32::from(color.b) / maximum,
  ]
}

fn allocate_function<const N: usize>(
  stops: &[ColorStop],
  refs: &mut RefAllocator,
  components: impl Fn(&ColorStop) -> [f32; N],
) -> Result<GradientFunction<N>> {
  // A dense uniform table of byte colors is represented exactly by a
  // type-0 function. Avoid allocating hundreds of type-2 objects for it.
  if stops.len() >= 256
    && stops
      .iter()
      .enumerate()
      .all(|(i, stop)| stop.position == i as f32 / (stops.len() - 1) as f32)
  {
    let samples = stops
      .iter()
      .flat_map(|stop| {
        components(stop).map(|value| (value * 255.0).round().clamp(0.0, 255.0) as u8)
      })
      .collect();
    return Ok(GradientFunction::Sampled {
      id: refs.alloc()?,
      samples,
    });
  }
  if let [start, end] = stops {
    return Ok(GradientFunction::Exponential(ExponentialFunction {
      id: refs.alloc()?,
      start: components(start),
      end: components(end),
    }));
  }

  let id = refs.alloc()?;
  let mut segments = Vec::with_capacity(stops.len() - 1);
  let mut bounds = Vec::with_capacity(stops.len() - 2);
  for pair in stops.windows(2) {
    // Coincident stops give the incoming and outgoing colors of a jump.
    // Keep both colors, but only allocate functions for nonempty intervals:
    // a stitching boundary selects the next interval at the discontinuity.
    if pair[0].position == pair[1].position {
      continue;
    }
    if !segments.is_empty() {
      bounds.push(pair[0].position);
    }
    segments.push(ExponentialFunction {
      id: refs.alloc()?,
      start: components(&pair[0]),
      end: components(&pair[1]),
    });
  }
  Ok(GradientFunction::Stitching {
    id,
    segments,
    bounds,
  })
}

fn write_function<const N: usize>(pdf: &mut Pdf, function: &GradientFunction<N>) {
  match function {
    GradientFunction::Exponential(function) => write_exponential(pdf, function),
    GradientFunction::Sampled { id, samples } => {
      let count = samples.len() / N;
      pdf
        .sampled_function(*id, samples)
        .domain([0.0, 1.0])
        .range((0..N).flat_map(|_| [0.0, 1.0]))
        .size([count as i32])
        .bits_per_sample(8)
        .order(pdf_writer::types::InterpolationOrder::Linear)
        .encode([0.0, (count - 1) as f32])
        .decode((0..N).flat_map(|_| [0.0, 1.0]));
    }
    GradientFunction::Stitching {
      id,
      segments,
      bounds,
    } => {
      for segment in segments {
        write_exponential(pdf, segment);
      }
      let mut stitching = pdf.stitching_function(*id);
      stitching
        .domain([0.0, 1.0])
        .range((0..N).flat_map(|_| [0.0, 1.0]))
        .functions(segments.iter().map(|segment| segment.id))
        .bounds(bounds.iter().copied())
        .encode((0..segments.len()).flat_map(|_| [0.0, 1.0]));
      stitching.finish();
    }
  }
}

fn write_exponential<const N: usize>(pdf: &mut Pdf, function: &ExponentialFunction<N>) {
  let mut exponential = pdf.exponential_function(function.id);
  exponential
    .domain([0.0, 1.0])
    .range((0..N).flat_map(|_| [0.0, 1.0]))
    .c0(function.start)
    .c1(function.end)
    .n(1.0);
  exponential.finish();
}

fn write_function_shading(
  pdf: &mut Pdf,
  id: Ref,
  spec: &FunctionGradientSpec,
  function: Ref,
  gray: bool,
) {
  let mut shading = pdf.function_shading(id);
  shading
    .shading_type(spec.geometry.shading_type())
    .anti_alias(true)
    .function(function)
    .extend([true, true]);
  match spec.geometry {
    FunctionGradientGeometry::Axial(coords) => {
      shading.coords(coords);
    }
    FunctionGradientGeometry::Radial(coords) => {
      shading.coords(coords);
    }
    FunctionGradientGeometry::Elliptical(_) => {
      shading.coords([0., 0., 0., 0., 0., 1.]);
    }
  }
  if gray {
    shading.color_space().device_gray();
  } else {
    shading.color_space().device_rgb();
  }
  shading.finish();
}

fn allocate_opacity(
  spec: &FunctionGradientSpec,
  index: usize,
  refs: &mut RefAllocator,
) -> Result<(GradientOpacity, Option<GradientSoftMaskResource>)> {
  let alpha = spec.stops[0].alpha;
  if spec.stops.iter().all(|stop| stop.alpha == alpha) {
    let opacity = if alpha == u8::MAX {
      GradientOpacity::Opaque
    } else {
      GradientOpacity::Constant(alpha)
    };
    return Ok((opacity, None));
  }

  let name = format!("GSM{index}").into_bytes();
  let mask = GradientSoftMaskResource {
    name: name.clone(),
    shading_name: format!("SMSh{index}").into_bytes(),
    shading_id: refs.alloc()?,
    function: allocate_function(&spec.stops, refs, |stop| {
      [f32::from(stop.alpha) / f32::from(u8::MAX)]
    })?,
    form_id: refs.alloc()?,
    ext_graphics_id: refs.alloc()?,
  };
  Ok((GradientOpacity::SoftMask { name }, Some(mask)))
}

fn write_soft_mask_objects(
  pdf: &mut Pdf,
  spec: &FunctionGradientSpec,
  mask: &GradientSoftMaskResource,
  bbox: [f32; 4],
) {
  write_function(pdf, &mask.function);
  write_function_shading(pdf, mask.shading_id, spec, mask.function.root_id(), true);

  let mut content = Content::new();
  content.save_state();
  if let FunctionGradientGeometry::Elliptical(matrix) = spec.geometry {
    content.transform(matrix);
  }
  content
    .shading(Name(mask.shading_name.as_slice()))
    .restore_state();
  let content = content.finish();
  let mut form = pdf.form_xobject(mask.form_id, &content);
  form.bbox(Rect::new(bbox[0], bbox[1], bbox[2], bbox[3]));
  {
    let mut resources = form.resources();
    resources
      .shadings()
      .pair(Name(mask.shading_name.as_slice()), mask.shading_id);
    resources.finish();
  }
  {
    let mut group = form.group();
    group.transparency();
    group.color_space().device_gray();
    group.finish();
  }
  form.finish();

  let mut state = pdf.ext_graphics(mask.ext_graphics_id);
  {
    let mut soft_mask = state.soft_mask();
    soft_mask
      .subtype(MaskType::Luminosity)
      .group(mask.form_id)
      .backdrop([0.0]);
    soft_mask.finish();
  }
  state.finish();
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn powerpoint_reflected_sigma_uses_ten_bit_linear_light_samples() {
    let stop = |position, r, g, b| common::GradientStop {
      position,
      color: common::Color { r, g, b, a: 255 },
      scheme: None,
    };
    let mut gradient = common::GradientFill {
      interpolation: common::GradientInterpolation::PowerPointGammaSigma,
      stops: vec![stop(0.0, 0, 102, 204), stop(1.0, 0, 47, 94)],
      ..Default::default()
    };
    let samples = powerpoint_sigma_stops(&gradient).unwrap();
    assert_eq!(samples.len(), 512);
    assert_eq!(samples[255].color, samples[256].color);
    assert_eq!(samples[0].color, samples[511].color);
    assert_eq!(samples[127].color, stop(0.0, 0, 80, 160).color);
    gradient.stops = vec![
      stop(0.0, 1, 2, 3),
      stop(0.5, 21, 37, 55),
      stop(1.0, 1, 2, 3),
    ];
    let samples = powerpoint_sigma_stops(&gradient).unwrap();
    assert_eq!(samples.len(), 1022);
    assert_eq!(samples[511].color, stop(0.0, 0, 0, 0).color);
    assert_eq!(samples[766].color, stop(0.0, 21, 37, 55).color);
  }

  #[test]
  fn uniform_gradient_samples_preserve_rgb_alpha_and_nonuniform_fallback() {
    let mut stops: Vec<_> = (0..256)
      .map(|i| ColorStop {
        position: i as f32 / 255.0,
        rgb: [i as f32 / 255.0, 1.0 - i as f32 / 255.0, 0.0],
        alpha: i as u8,
      })
      .collect();
    let color = allocate_function(&stops, &mut RefAllocator::default(), |s| s.rgb).unwrap();
    let GradientFunction::Sampled { samples, .. } = color else {
      panic!("dense table must use one sampled function");
    };
    assert_eq!(samples.len(), 768);
    assert_eq!(&samples[..3], &[0, 255, 0]);
    assert_eq!(&samples[765..], &[255, 0, 0]);
    let alpha = allocate_function(&stops, &mut RefAllocator::default(), |s| {
      [f32::from(s.alpha) / 255.0]
    })
    .unwrap();
    let GradientFunction::Sampled { samples, .. } = alpha else {
      panic!("alpha table must preserve its samples");
    };
    assert_eq!(samples, (0..=255).collect::<Vec<u8>>());
    stops[128].position += 0.0001;
    assert!(matches!(
      allocate_function(&stops, &mut RefAllocator::default(), |s| s.rgb).unwrap(),
      GradientFunction::Stitching { .. }
    ));
  }

  #[test]
  fn hard_edge_functions_keep_colors_and_alpha_without_empty_intervals() {
    for position in [0.0, 0.5, 1.0] {
      let red = ColorStop {
        position: 0.0,
        rgb: [1.0, 0.0, 0.0],
        alpha: 64,
      };
      let blue = ColorStop {
        position: 1.0,
        rgb: [0.0, 0.0, 1.0],
        alpha: 255,
      };
      let stops = [
        red.clone(),
        ColorStop { position, ..red },
        ColorStop { position, ..blue },
        blue,
      ];
      let function = allocate_function(&stops, &mut RefAllocator::default(), |s| {
        [s.rgb[0], s.rgb[1], s.rgb[2], f32::from(s.alpha) / 255.0]
      })
      .unwrap();
      let GradientFunction::Stitching {
        segments, bounds, ..
      } = function
      else {
        panic!("expected stitching")
      };
      if position == 0.5 {
        assert_eq!(bounds, vec![0.5]);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].end, [1.0, 0.0, 0.0, 64.0 / 255.0]);
        assert_eq!(segments[1].start, [0.0, 0.0, 1.0, 1.0]);
      } else {
        assert!(bounds.is_empty());
        assert_eq!(segments.len(), 1);
        let expected = if position == 0.0 {
          [0.0, 0.0, 1.0, 1.0]
        } else {
          [1.0, 0.0, 0.0, 64.0 / 255.0]
        };
        assert_eq!(segments[0].start, expected);
        assert_eq!(segments[0].end, expected);
      }
    }
  }
}
