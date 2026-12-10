use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::Read;

use base64::Engine;
use flate2::read::DeflateDecoder;
use ooxmlsdk::sdk::SdkType;

use super::{
  Appearance, ChartExHost, ChartExRenderOptions, DataSet, PlotRect, SeriesModel,
  apply_chartex_text_properties, apply_transformations, blend, cx, format_chart_number,
  push_gradient_or_solid_rect, push_text_at_baseline, push_worksheet_chart_title, rgb,
  snap_office_chart_rect, tint, worksheet_chart_title_band, worksheet_series_legend_name,
};
use crate::common::{
  Fill, GradientFill, GradientInterpolation, GradientStop, PathCommand, PathItem, Pt, Stroke,
};
use crate::model::{PageItem, RgbColor, TextStyle, common_point, common_rect, common_rgb};
use crate::pptx::drawingml::color::{ColorTransformation, ColorTransformationKind, ResolvedColor};
use crate::text_metrics::TextMetrics;

type Coordinate = (f64, f64);

const CACHE_LIMIT: usize = 32 * 1024 * 1024;
const MAP_MARGIN: f32 = 5.58;
const REGION_STROKE: f32 = 0.25;

fn cache_contents(cache: &cx::GeoCache) -> Option<Cow<'_, cx::Clear>> {
  if let Some(clear) = cache
    .geo_cache_choice
    .iter()
    .find_map(|choice| match choice {
      cx::GeoCacheChoice::Clear(clear) => Some(clear.as_ref()),
      _ => None,
    })
  {
    return Some(Cow::Borrowed(clear));
  }
  let cx::GeoCacheChoice::Xsdbase64Binary(encoded) = cache.geo_cache_choice.first()? else {
    return None;
  };
  if encoded.len() > 2 * CACHE_LIMIT {
    return None;
  }
  let compact: Vec<u8> = encoded
    .bytes()
    .filter(|byte| !byte.is_ascii_whitespace())
    .collect();
  let compressed = base64::engine::general_purpose::STANDARD
    .decode(compact)
    .ok()?;
  // Excel writes the same Clear structure through raw DEFLATE, sometimes
  // flushing the complete XML without a final DEFLATE block. The parsed root
  // must still be complete and the output must stay within the cache limit.
  let mut xml = Vec::new();
  let result = DeflateDecoder::new(compressed.as_slice())
    .take(CACHE_LIMIT as u64 + 1)
    .read_to_end(&mut xml);
  if result.is_err_and(|error| {
    error.kind() != std::io::ErrorKind::UnexpectedEof || !compressed.ends_with(&[0, 0, 0xff, 0xff])
  }) || xml.len() > CACHE_LIMIT
  {
    return None;
  }
  cx::Clear::from_bytes(&xml).ok().map(Cow::Owned)
}

// Bing GeoData stores versioned, delta-coded rings using the Point
// Compression format. See the Geodata API's decompression algorithm.
fn decode_ring(encoded: &str) -> Option<Vec<Coordinate>> {
  let mut value = 0_u64;
  let mut shift = 0_u32;
  let mut lon = 0_i64;
  let mut lat = 0_i64;
  let mut points = Vec::new();
  for byte in encoded.bytes() {
    let digit = match byte {
      b'A'..=b'Z' => byte - b'A',
      b'a'..=b'z' => byte - b'a' + 26,
      b'0'..=b'9' => byte - b'0' + 52,
      b'_' => 62,
      b'-' => 63,
      _ => return None,
    };
    // Coordinates in 10^-5 degrees fit well within this pairing range.
    if shift >= 60 {
      return None;
    }
    value |= u64::from(digit & 31) << shift;
    if digit & 32 != 0 {
      shift += 5;
      continue;
    }
    let paired = u128::from(value);
    let diagonal = ((8 * paired + 1).isqrt() - 1) / 2;
    let y = (paired - diagonal * (diagonal + 1) / 2) as i64;
    let x = diagonal as i64 - y;
    lon += (x >> 1) ^ -(x & 1);
    lat += (y >> 1) ^ -(y & 1);
    if !(-54_000_000..=54_000_000).contains(&lon) || !(-9_000_000..=9_000_000).contains(&lat) {
      return None;
    }
    points.push((lon as f64 * 0.00001, lat as f64 * 0.00001));
    value = 0;
    shift = 0;
  }
  (shift == 0 && points.len() >= 3).then_some(points)
}

struct Polygon {
  rings: Vec<Vec<Coordinate>>,
}

impl Polygon {
  fn decode(polygon: &cx::GeoPolygon) -> Option<Self> {
    let (version, coordinates) = polygon.pca_rings.split_once(',')?;
    if version != "1" {
      return None;
    }
    let rings = coordinates
      .split(',')
      .map(decode_ring)
      .collect::<Option<_>>()?;
    Some(Self { rings })
  }
}

struct Region<'a> {
  data: &'a cx::GeoData,
  point: Option<usize>,
  polygons: Vec<Polygon>,
}

fn point_for_region(
  region: &cx::GeoData,
  cache: &cx::Clear,
  labels: Option<&[Option<String>]>,
  ids: Option<&[Option<String>]>,
) -> Option<usize> {
  if let Some(index) = ids.and_then(|ids| {
    ids
      .iter()
      .position(|id| id.as_deref() == Some(&region.entity_id))
  }) {
    return Some(index);
  }
  let labels = labels?;
  let from_query = cache
    .geo_location_query_results
    .iter()
    .flat_map(|queries| queries.geo_location_query_result.iter())
    .find_map(|result| {
      let location = result.geo_locations.as_ref()?.geo_location.as_ref()?;
      if location.entity_name != region.entity_name {
        // The point-to-entity result bridges provider names and source
        // aliases, including translated names and different spellings.
        let results = cache.geo_data_point_to_entity_query_results.as_ref()?;
        let found = results
          .geo_data_point_to_entity_query_result
          .iter()
          .any(|result| {
            let Some((point, entity)) = result
              .geo_data_point_query
              .as_ref()
              .zip(result.geo_data_point_to_entity_query.as_ref())
            else {
              return false;
            };
            entity.entity_id == region.entity_id
              && Some(point.latitude) == location.latitude
              && Some(point.longitude) == location.longitude
          });
        if !found {
          return None;
        }
      }
      let query = result.geo_location_query.as_ref()?;
      let postal_code = query.postal_code.as_deref();
      let district = query
        .admin_district2
        .as_deref()
        .or(query.admin_district1.as_deref());
      let name = postal_code.or(district).or(query.country_region.as_deref());
      labels.iter().position(|label| {
        label.as_deref().is_some_and(|label| {
          [
            name,
            Some(location.entity_name.as_str()),
            location
              .address
              .as_ref()
              .and_then(|address| address.iso_country_code.as_deref()),
          ]
          .into_iter()
          .flatten()
          .any(|candidate| candidate.eq_ignore_ascii_case(label.trim()))
        })
      })
    });
  from_query.or_else(|| {
    labels.iter().position(|label| {
      label
        .as_deref()
        .is_some_and(|label| region.entity_name.eq_ignore_ascii_case(label.trim()))
    })
  })
}

#[derive(Clone, Copy)]
struct Extent {
  west: f64,
  south: f64,
  east: f64,
  north: f64,
}

impl Extent {
  fn measure(points: impl IntoIterator<Item = Coordinate>) -> Option<Self> {
    let mut points = points.into_iter();
    let (x, y) = points.next()?;
    let mut bounds = Self {
      west: x,
      south: y,
      east: x,
      north: y,
    };
    for (x, y) in points {
      bounds.west = bounds.west.min(x);
      bounds.south = bounds.south.min(y);
      bounds.east = bounds.east.max(x);
      bounds.north = bounds.north.max(y);
    }
    Some(bounds)
  }

  fn center(self) -> Coordinate {
    (
      (self.west + self.east) * 0.5,
      (self.south + self.north) * 0.5,
    )
  }

  fn view(self, area: PlotRect) -> Option<MapView> {
    let width = self.east - self.west;
    let height = self.north - self.south;
    let scale = (f64::from(area.width) / width).min(f64::from(area.height) / height);
    if !scale.is_finite() || scale <= 0.0 {
      return None;
    }
    let (center_x, center_y) = self.center();
    Some(MapView {
      origin: (area.x + area.width * 0.5, area.y + area.height * 0.5),
      center: (center_x, center_y),
      scale,
    })
  }
}

struct MapView {
  origin: (f32, f32),
  center: Coordinate,
  scale: f64,
}

impl MapView {
  fn map(&self, (x, y): Coordinate) -> (f32, f32) {
    (
      self.origin.0 + ((x - self.center.0) * self.scale) as f32,
      self.origin.1 - ((y - self.center.1) * self.scale) as f32,
    )
  }
}

enum Projection {
  Cylindrical { meridian: f64, latitude_factor: f64 },
  Regional { meridian: f64, pole: (f64, f64) },
}

impl Projection {
  fn new(projection: Option<cx::GeoProjectionType>, center: Coordinate) -> Self {
    let meridian = center.0;
    match projection {
      Some(cx::GeoProjectionType::Mercator) => Self::Cylindrical {
        meridian,
        latitude_factor: 1.0,
      },
      Some(cx::GeoProjectionType::Miller) => Self::Cylindrical {
        meridian,
        latitude_factor: 0.8,
      },
      // At continental extent Excel's automatic, Robinson and Albers
      // controls use the same centered equal-area view. It rotates the
      // sphere to the cached continent and scales northing by 6:5.
      _ => Self::Regional {
        meridian,
        pole: (-center.1.to_radians()).sin_cos(),
      },
    }
  }

  fn project(&self, (longitude, latitude): Coordinate) -> Coordinate {
    match *self {
      Self::Cylindrical {
        meridian,
        latitude_factor,
      } => {
        let northing = (latitude.clamp(-85.0, 85.0).to_radians() * latitude_factor)
          .tan()
          .asinh()
          / latitude_factor;
        ((longitude - meridian).to_radians(), northing)
      }
      Self::Regional {
        meridian,
        pole: (sin_pole, cos_pole),
      } => {
        let (sin_lon, cos_lon) = (longitude - meridian).to_radians().sin_cos();
        let (sin_lat, cos_lat) = latitude.to_radians().sin_cos();
        let x = (cos_lat * sin_lon).atan2(cos_lat * cos_lon * cos_pole - sin_lat * sin_pole);
        let y = sin_lat * cos_pole + cos_lat * cos_lon * sin_pole;
        (x, 1.2 * y)
      }
    }
  }
}

pub(super) fn lower(
  series: &SeriesModel<'_>,
  data: Option<&DataSet>,
  space: &cx::ChartSpace,
  title: Option<&str>,
  appearance: &Appearance,
  options: &ChartExRenderOptions<'_>,
) -> Option<Vec<PageItem>> {
  let properties = series.source.series_layout_properties.as_deref()?;
  let geography = properties.geography.as_deref()?;
  let cache = cache_contents(geography.geo_cache.as_ref()?)?;
  let results = cache.geo_data_entity_query_results.as_ref()?;
  let labels = series
    .categories
    .first()
    .map(|level| level.points.as_slice());
  let ids = data
    .and_then(|data| data.strings(cx::StringDimensionType::EntityId))
    .and_then(|dimension| dimension.levels.first())
    .map(|level| level.points.as_slice());
  let sources = results
    .geo_data_entity_query_result
    .iter()
    .filter_map(|result| {
      let entity = result.geo_data.as_deref()?;
      let kind = result
        .geo_data_entity_query
        .as_ref()
        .map(|query| query.entity_type);
      let point = point_for_region(entity, &cache, labels, ids);
      Some((entity, kind, point))
    })
    .collect::<Vec<_>>();
  let mapped_kind = sources.iter().find_map(|(_, kind, point)| point.and(*kind));
  let only_data = geography.viewed_region_type == Some(cx::GeoMappingLevel::DataOnly);
  let mut regions = sources
    .iter()
    .filter_map(|&(data, kind, point)| {
      if point.is_none() && (only_data || mapped_kind.is_some() && kind != mapped_kind) {
        return None;
      }
      let polygons = data
        .geo_polygons
        .as_ref()?
        .geo_polygon
        .iter()
        .filter_map(Polygon::decode)
        .collect::<Vec<_>>();
      (!polygons.is_empty()).then_some(Region {
        data,
        point,
        polygons,
      })
    })
    .collect::<Vec<_>>();
  regions.sort_by_key(|region| region.point.unwrap_or(usize::MAX));
  let coordinates = || {
    regions
      .iter()
      .flat_map(|region| &region.polygons)
      .flat_map(|polygon| &polygon.rings)
      .flatten()
      .copied()
  };
  let geographic_extent = Extent::measure(coordinates())?;
  let mut continents = sources
    .iter()
    .filter(|(_, kind, _)| *kind == Some(cx::EntityTypeEnum::Continent));
  let regional_center = continents
    .next()
    .filter(|_| {
      !only_data
        && mapped_kind != Some(cx::EntityTypeEnum::Continent)
        && continents.next().is_none()
    })
    .map(|(parent, _, _)| {
      Extent {
        west: parent.west,
        south: parent.south,
        east: parent.east,
        north: parent.north,
      }
      .center()
    })
    .filter(|(x, y)| x.is_finite() && y.is_finite());
  let center = regional_center.unwrap_or_else(|| geographic_extent.center());
  let projection = Projection::new(geography.projection_type, center);
  let projected_extent = Extent::measure(
    regions
      .iter_mut()
      .flat_map(|region| &mut region.polygons)
      .flat_map(|polygon| &mut polygon.rings)
      .flatten()
      .map(|point| {
        *point = projection.project(*point);
        *point
      }),
  )?;

  let frame = options.frame;
  let mut frame = snap_office_chart_rect(PlotRect {
    x: frame.x_pt,
    y: frame.y_pt,
    width: frame.width_pt,
    height: frame.height_pt,
  });
  if options.host == ChartExHost::Excel {
    // Worksheet map frames use a separate printer-grid edge inset. Native
    // width and height controls retain the same four offsets at 600 dpi.
    frame = PlotRect {
      x: frame.x + 0.96,
      y: frame.y - 1.08,
      width: frame.width - 0.48,
      height: frame.height + 0.84,
    };
  }
  let title_band = worksheet_chart_title_band(
    space
      .chart
      .chart_title
      .as_deref()
      .filter(|_| title.is_some_and(|text| !text.is_empty())),
    appearance.title_style.font_size_pt,
  );
  let mut area = PlotRect {
    x: frame.x + MAP_MARGIN,
    y: frame.y + MAP_MARGIN + title_band - 0.08,
    width: frame.width - 2.0 * MAP_MARGIN,
    height: frame.height - 2.0 * MAP_MARGIN - title_band + 0.08,
  };
  let mut metrics = TextMetrics::new();
  let ramp = ColorRamp::new(series, appearance.point_color(0, 1));
  let legend = space
    .chart
    .legend
    .as_deref()
    .zip(ramp.as_ref())
    .map(|(legend, ramp)| {
      MapLegend::allocate(
        legend,
        (frame, title_band),
        &mut area,
        series,
        ramp,
        (appearance, options.ui_language),
        &mut metrics,
      )
    });
  let view = projected_extent.view(area)?;
  let mut items = Vec::new();
  push_gradient_or_solid_rect(
    &mut items,
    frame,
    appearance.chart_fill,
    appearance.chart_gradient.as_ref(),
    appearance.theme,
    None,
    GradientInterpolation::PowerPointGammaSigma,
    appearance.chart_stroke,
  );
  let label_mode = properties
    .region_label_layout
    .as_ref()
    .map(|label| label.val)
    .unwrap_or_default();
  let mut captions = Vec::new();
  let mut copyrights = BTreeSet::new();
  for region in regions {
    let fill = region
      .point
      .and_then(|point| series.values.get(point).copied().flatten())
      .filter(|value| value.is_finite())
      .zip(ramp.as_ref())
      .map_or(rgb(224, 224, 224), |(value, ramp)| ramp.color(value));
    let mut largest = None::<PlotRect>;
    for polygon in &region.polygons {
      if let Some(bounds) = lower_polygon(&mut items, polygon, &view, fill)
        && largest
          .is_none_or(|previous| bounds.width * bounds.height > previous.width * previous.height)
      {
        largest = Some(bounds);
      }
    }
    if let Some(bounds) = largest {
      copyrights.extend(
        region
          .data
          .copyrights
          .iter()
          .flat_map(|list| &list.copyright_xsdstring)
          .map(String::as_str)
          .filter(|name| !name.is_empty()),
      );
      if region.point.is_some() || label_mode == cx::RegionLabelLayoutEnum::ShowAll {
        let style = &appearance.label_style;
        let text = &region.data.entity_name;
        let width = metrics.measure_text(text, style);
        if label_mode == cx::RegionLabelLayoutEnum::ShowAll
          || (label_mode == cx::RegionLabelLayoutEnum::BestFitOnly
            && width + 3.0 <= bounds.width * 0.58
            && style.font_size_pt * 2.0 <= bounds.height)
        {
          captions.push((bounds, text.clone(), width));
        }
      }
    }
  }
  for (bounds, caption, width) in captions {
    push_text_at_baseline(
      &mut items,
      (
        bounds.x + (bounds.width - width) * 0.5,
        bounds.y + bounds.height * 0.5 + appearance.label_style.font_size_pt * 0.33,
      ),
      caption,
      &appearance.label_style,
      &mut metrics,
    );
  }
  lower_attribution(
    &mut items,
    area,
    &geography.attribution,
    copyrights,
    appearance,
    &mut metrics,
  );
  if let Some(text) = title {
    push_worksheet_chart_title(
      &mut items,
      frame,
      None,
      text,
      &appearance.title_style,
      &mut metrics,
    );
  }
  if let Some(legend) = legend {
    legend.lower(&mut items, &mut metrics);
  }
  Some(items)
}

fn lower_polygon(
  items: &mut Vec<PageItem>,
  polygon: &Polygon,
  view: &MapView,
  color: RgbColor,
) -> Option<PlotRect> {
  let mut rings = polygon
    .rings
    .iter()
    .map(|ring| ring.iter().copied().map(|point| view.map(point)));
  let outline = rings.next()?.collect::<Vec<_>>();
  let extent = Extent::measure(outline.iter().map(|&(x, y)| (f64::from(x), f64::from(y))))?;
  let bounds = PlotRect {
    x: extent.west as f32,
    y: extent.south as f32,
    width: (extent.east - extent.west) as f32,
    height: (extent.north - extent.south) as f32,
  };
  if bounds.width < 0.12 || bounds.height < 0.12 {
    return None;
  }
  let points = |(x, y)| common_point(x, y);
  let mut commands = Vec::new();
  let mut add_ring = |ring: &mut dyn Iterator<Item = (f32, f32)>| {
    if let Some(first) = ring.next() {
      commands.push(PathCommand::MoveTo(points(first)));
      commands.extend(ring.map(|point| PathCommand::LineTo(points(point))));
      commands.push(PathCommand::Close);
    }
  };
  add_ring(&mut outline.into_iter());
  for mut hole in rings {
    add_ring(&mut hole);
  }
  items.push(PageItem::Path(PathItem {
    bounds: common_rect(bounds.x, bounds.y, bounds.width, bounds.height),
    points: Vec::new(),
    commands,
    closed: true,
    fill: Fill::Solid(common_rgb(color, 1.0)),
    stroke: Some(Stroke {
      width: Pt(REGION_STROKE),
      color: common_rgb(rgb(255, 255, 255), 1.0),
      ..Default::default()
    }),
  }));
  Some(bounds)
}

fn lower_attribution(
  items: &mut Vec<PageItem>,
  area: PlotRect,
  attribution: &str,
  copyrights: BTreeSet<&str>,
  appearance: &Appearance,
  metrics: &mut TextMetrics,
) {
  let mut style = appearance.label_style.clone();
  style.font_size_pt = 6.0;
  style.kerning_minimum_size_pt = Some(f32::INFINITY);
  let right = area.x + area.width - 0.5;
  let baseline = area.y + area.height - 1.44;
  if !copyrights.is_empty() {
    let text = format!(
      "© {}",
      copyrights.into_iter().collect::<Vec<_>>().join(", ")
    );
    let width = metrics.measure_text(&text, &style);
    push_text_at_baseline(items, (right - width, baseline), text, &style, metrics);
  }
  let width = metrics.measure_text(attribution, &style);
  push_text_at_baseline(
    items,
    (right + 0.5 - width, baseline - 7.39),
    attribution.to_owned(),
    &style,
    metrics,
  );
}

struct ColorRamp {
  minimum: f64,
  maximum: f64,
  low: RgbColor,
  high: RgbColor,
}

impl ColorRamp {
  fn new(series: &SeriesModel<'_>, base: RgbColor) -> Option<Self> {
    let mut values = series
      .values
      .iter()
      .flatten()
      .copied()
      .filter(|value| value.is_finite());
    let start = values.next()?;
    let (minimum, maximum) = values.fold((start, start), |(min, max), value| {
      (min.min(value), max.max(value))
    });
    let mut dark = ResolvedColor::new(base.r, base.g, base.b);
    apply_transformations(
      &mut dark,
      &[ColorTransformation {
        kind: ColorTransformationKind::LumMod,
        value: Some(75_000),
      }],
    );
    Some(Self {
      minimum,
      maximum,
      low: tint(base, 0.8),
      high: rgb(dark.r, dark.g, dark.b),
    })
  }

  fn color(&self, value: f64) -> RgbColor {
    let ratio = if self.maximum > self.minimum {
      ((value - self.minimum) / (self.maximum - self.minimum)) as f32
    } else {
      0.5
    };
    blend(self.low, self.high, ratio)
  }
}

struct MapLegend<'a> {
  bar: PlotRect,
  vertical: bool,
  caption_origin: (f32, f32),
  caption: String,
  labels: [String; 2],
  style: TextStyle,
  ramp: &'a ColorRamp,
}

impl<'a> MapLegend<'a> {
  fn allocate(
    source: &cx::Legend,
    (frame, title_band): (PlotRect, f32),
    area: &mut PlotRect,
    series: &SeriesModel<'_>,
    ramp: &'a ColorRamp,
    (appearance, ui_language): (&Appearance, Option<&str>),
    metrics: &mut TextMetrics,
  ) -> Self {
    let mut style = appearance.label_style.clone();
    apply_chartex_text_properties(
      &mut style,
      source.tx_pr_text_body.as_deref(),
      appearance.theme,
    );
    let em = style.font_size_pt;
    let caption = worksheet_series_legend_name(series, ui_language);
    let labels = [ramp.minimum, ramp.maximum]
      .map(|value| format_chart_number(value, series.number_format.as_deref()));
    let caption_width = metrics.measure_text(&caption, &style);
    let reserve = !source.overlay.is_some_and(|overlay| overlay.as_bool());
    let side = source.pos.unwrap_or(cx::SidePos::R);
    let vertical = matches!(side, cx::SidePos::L | cx::SidePos::R);
    let (caption_origin, bar) = if vertical {
      let width = caption_width.max(em * 2.7) + em * 1.7;
      let height = (em * 7.2).min(area.height * 0.84);
      let x = if side == cx::SidePos::L {
        frame.x + em * 1.24
      } else {
        frame.x + frame.width - width + em * 0.45
      };
      let remainder = (area.height - height - em * 3.0).max(0.0);
      let y = frame.y
        + title_band
        + em * 2.148
        + match source.align {
          Some(cx::PosAlign::Ctr) => remainder * 0.5,
          Some(cx::PosAlign::Max) => remainder,
          _ => 0.0,
        };
      if reserve {
        area.width -= width;
        if side == cx::SidePos::L {
          area.x += width;
        }
      }
      (
        (x, y),
        PlotRect {
          x: x + em * 0.35,
          y: y + em * 1.294,
          width: em * 0.8,
          height,
        },
      )
    } else {
      let height = em * 3.4;
      let width = (em * 7.2).min(area.width * 0.65);
      let center = area.x + area.width * 0.5;
      let y = if side == cx::SidePos::T {
        area.y + em
      } else {
        area.y + area.height - height + em
      };
      if reserve {
        area.height -= height;
        if side == cx::SidePos::T {
          area.y += height;
        }
      }
      (
        (center - caption_width * 0.5, y),
        PlotRect {
          x: center - width * 0.5,
          y: y + em * 0.52,
          width,
          height: em * 0.8,
        },
      )
    };
    Self {
      bar,
      vertical,
      caption_origin,
      caption,
      labels,
      style,
      ramp,
    }
  }

  fn lower(self, items: &mut Vec<PageItem>, metrics: &mut TextMetrics) {
    let PlotRect {
      x,
      y,
      width,
      height,
    } = self.bar;
    let bounds = common_rect(x, y, width, height);
    let stops = [self.ramp.low, self.ramp.high]
      .into_iter()
      .enumerate()
      .map(|(index, color)| GradientStop {
        position: index as f32,
        color: common_rgb(color, 1.0),
        scheme: None,
      })
      .collect();
    let (from, to) = if self.vertical {
      (common_point(x, y + height), common_point(x, y))
    } else {
      (common_point(x, y), common_point(x + width, y))
    };
    items.push(PageItem::Path(PathItem {
      bounds,
      points: vec![
        common_point(x, y),
        common_point(x + width, y),
        common_point(x + width, y + height),
        common_point(x, y + height),
      ],
      commands: Vec::new(),
      closed: true,
      fill: Fill::Gradient(GradientFill {
        stops,
        line: Some((from, to)),
        ..Default::default()
      }),
      stroke: Some(Stroke {
        width: Pt(0.25),
        color: common_rgb(rgb(255, 255, 255), 1.0),
        ..Default::default()
      }),
    }));
    let em = self.style.font_size_pt;
    let [min, max] = self.labels;
    let (low, high) = if self.vertical {
      (
        (x + width + em * 0.41, y + height + em * 0.34),
        (x + width + em * 0.41, y + em * 0.34),
      )
    } else {
      (
        (
          x - em * 0.35 - metrics.measure_text(&min, &self.style),
          y + height,
        ),
        (x + width + em * 0.35, y + height),
      )
    };
    push_text_at_baseline(items, low, min, &self.style, metrics);
    push_text_at_baseline(items, high, max, &self.style, metrics);
    push_text_at_baseline(
      items,
      self.caption_origin,
      self.caption,
      &self.style,
      metrics,
    );
  }
}
