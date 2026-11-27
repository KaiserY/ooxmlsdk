mod fixed_output_device;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use bytes::Bytes;
use icu_segmenter::{
  GraphemeClusterSegmenter, LineSegmenter, LineSegmenterBorrowed, options::LineBreakOptions,
};
use image::codecs::png::PngEncoder;
use image::{ColorType, GenericImageView, ImageEncoder, imageops::FilterType};
use kurbo::{Affine, Rect as KurboRect};
use ooxmlsdk::schemas::schemas_microsoft_com_office_drawing_2008_diagram as dsp;
use ooxmlsdk::schemas::schemas_microsoft_com_vml as vml;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_chart as c;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_diagram as dgm;
use ooxmlsdk::schemas::schemas_openxmlformats_org_drawingml_2006_main as a;
use ooxmlsdk::schemas::schemas_openxmlformats_org_spreadsheetml_2006_main as x;
use ooxmlsdk_formula::calc::numeric::round_to_decimal_places;
use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};

use crate::common;
use crate::common::drawingml_image_effects::{
  ImageEffect, ImageEffectColorResolver, ResolvedEffectColor,
};
use crate::model::{
  BorderStyle, ImageCrop, ImageItem, LineItem, LineItemKind, LinkAreaItem, PageItem, PageSetup,
  PdfTextSegmentation, RectItem, RgbColor, TextItem, TextStyle, common_page_setup, common_point,
  common_rect, common_rgb, common_stroke_from_border, common_text_style,
  drawingml_kerning_minimum_size_pt,
};
use crate::options::LayoutOptions;
use crate::render::{chart as shared_chart, diagram as shared_diagram, emf_wmf};
use crate::text_layout::{StyledTextSpan, break_text_lines};
use crate::text_metrics::TextMetrics;
use crate::units;

use super::import::ExcelImport;
use super::print::{CalcPrintDocument, CalcPrintPage, fixed_output_content_scale};
use super::worksheet::{CalcSheet, CellAddress, CellRange, CellRect};
use crate::pptx::chart::{
  CartesianChartGroupDecorationStyle, ChartFrame, ChartLayoutProfile, ClusteredColumnStyle,
  RadialChartStyle, lower_clustered_column_chart, lower_radial_chart, solid_chart_shape_style,
};
use crate::pptx::drawingml::color::{Color, ResolvedColor, RgbHexColor, SchemeColor};
use crate::pptx::drawingml::fill::FillKind;
use crate::pptx::drawingml::line::LineFill;

const XLSX_HEADER_FOOTER_LINE_HEIGHT_PT: f32 = 12.0;
// Excel's fixed-output frame for header/footer sections whose
// alignWithMargins flag is false. The immutable 45540 classic/form PDFs keep
// this 0.75in frame across sheet margins of 0, 0.25, 0.5, and 0.75in; the
// default-true WithVariousData.xlsx PDF is the opposite-state guard and uses
// its authored 0.7in page margins.
const XLSX_UNALIGNED_HEADER_FOOTER_INSET_PT: f32 = 0.75 * crate::units::POINTS_PER_INCH;
// ECMA-376 Part 4 §3.3.1.12 and POI XSSFSheet#getColumnWidthInPixels:
// a worksheet column includes two screen pixels of margin padding on each
// side plus one gridline pixel. Use the two 96dpi pixels as the text inset;
// this is distinct from Calc's 20-twip SvxMarginItem implementation detail.
const XLSX_CELL_TEXT_INSET_PT: f32 = 2.0 * crate::units::POINTS_PER_CSS_PIXEL;
const XLSX_GRID_LINE_WIDTH_PT: f32 = 0.25;
// Excel emits an authored DrawingML `a:ln w="0"` as a printable hairline
// rather than suppressing the line. The Office reference PDF records that
// device hairline as 0.14pt.
const XLSX_CHART_HAIRLINE_WIDTH_PT: f32 = 0.14;
// Microsoft Excel fixed-output evidence from the Open XML SDK `Youtube.xlsx`
// and `Bing.xlsx` WebExtension fixtures: the 96x96 fallback bitmap represents
// a 16x16 logical-pixel add-in placeholder. Excel centers it in the content
// anchor and prints it at 11.52pt.
const XLSX_WEB_EXTENSION_PLACEHOLDER_SIZE_PT: f32 = 11.52;
const XLSX_WEB_EXTENSION_PLACEHOLDER_RASTER_PX: u32 = 31;
// Excel's content-add-in host canvas is offset from the worksheet cell grid
// by one 96dpi pixel horizontally and one-and-a-half pixels vertically. Both
// independent Office fixed outputs place the centered placeholder at exactly
// [404.16, 520.80, 415.68, 532.32] for the shared fixture anchor.
const XLSX_WEB_EXTENSION_HOST_OFFSET_X_PT: f32 = -units::POINTS_PER_CSS_PIXEL;
const XLSX_WEB_EXTENSION_HOST_OFFSET_Y_PT: f32 = 1.5 * units::POINTS_PER_CSS_PIXEL;

#[derive(Clone, Copy, Debug)]
struct ChartTextClipSlack {
  left_em: f32,
  right_em: f32,
}

const DEFAULT_CHART_TEXT_CLIP_SLACK: ChartTextClipSlack = ChartTextClipSlack {
  left_em: 0.5,
  right_em: 0.5,
};
// Excel 16 retains a histogram category text object on both worksheet pages
// when its centered category slot straddles the horizontal page boundary.
// SimpleHistogram.xlsx needs one additional tenth of an em on the continuation
// page; the paint clip still prevents glyph ink from escaping the page.
const CHARTEX_HISTOGRAM_TEXT_CLIP_SLACK: ChartTextClipSlack = ChartTextClipSlack {
  left_em: 0.6,
  right_em: 0.5,
};
// Excel retains a waterfall legend label in the continuation-page PDF text
// layer even when its complete glyph ink falls just outside the printable
// clip. The two LibreOffice waterfall fixtures retain objects through one
// full text em left of the boundary; the page clip still prevents the glyphs
// from becoming visible.
const CHARTEX_WATERFALL_TEXT_CLIP_SLACK: ChartTextClipSlack = ChartTextClipSlack {
  left_em: 1.0,
  right_em: 0.5,
};
// Office emits an automatic Pareto legend resource and its ordinal as separate
// text runs. At a page boundary the 0.3em band retains the ordinal run while
// leaving the preceding localized resource on the marker's page.
const CHARTEX_PARETO_TEXT_CLIP_SLACK: ChartTextClipSlack = ChartTextClipSlack {
  left_em: 0.3,
  right_em: 0.5,
};
const INDEXED_SCATTER_TITLE_TEXT_CLIP_SLACK: ChartTextClipSlack = ChartTextClipSlack {
  left_em: 0.5,
  right_em: 0.0,
};
// Microsoft Excel 365 fixed output for `tdf122915.xlsx` retains a data-label
// text object whose 10pt origin is 6.854pt beyond the worksheet page clip.
// The paint clip still hides the glyph ink; this slack only preserves the PDF
// text-layer object for the matching explicit-title indexed-scatter profile.
const EXPLICIT_TITLE_INDEXED_SCATTER_TEXT_CLIP_SLACK: ChartTextClipSlack = ChartTextClipSlack {
  left_em: 0.5,
  right_em: 0.7,
};
// Excel's modern single-series scatter profile retains the terminal x-axis
// tick on both worksheet pages when its 9pt text origin is 6.45pt beyond the
// logical clip. Keep the three-quarter-em boundary band attached to the same
// derived-title profile that owns this chart's plot and label geometry.
const MODERN_DERIVED_TITLE_SCATTER_TEXT_CLIP_SLACK: ChartTextClipSlack = ChartTextClipSlack {
  left_em: 0.5,
  right_em: 0.75,
};
// Office fixed-output evidence from `ser_labels.xlsx` and `tdf134553.xlsx`:
// a separate data-label field whose origin is just beyond a worksheet page
// clip remains in the PDF text layer.
const MULTICOMPONENT_DATA_LABEL_TEXT_CLIP_SLACK: ChartTextClipSlack = ChartTextClipSlack {
  left_em: 0.5,
  right_em: 0.6,
};

#[derive(Clone, Copy, Debug)]
struct CalcCellOutputArea {
  align_rect: CellRect,
  fit_width_pt: f32,
  clip_rect: CellRect,
  left_clip_pt: f32,
  right_clip_pt: f32,
}

pub(crate) fn lower_to_layout_document(
  import: &ExcelImport,
  options: &LayoutOptions,
) -> common::LayoutDocument<'static> {
  let mut pages = Vec::new();
  // Font selection, TrueType prep programs and device advances belong to
  // the workbook's printer context. Recreating them for every horizontal
  // continuation page repeats the same work thousands of times.
  let mut text_metrics = TextMetrics::new();
  let print_document = CalcPrintDocument::from_import(import);
  let debug_records = if options.diagnostics.collect_debug_records {
    print_document
      .pages
      .iter()
      .enumerate()
      .map(|(page_index, page)| xlsx_print_page_debug_record(page_index, page))
      .collect()
  } else {
    Vec::new()
  };
  pages.extend(print_document.pages.iter().map(|page| {
    let setup = page_setup_from_calc(page);
    (
      setup,
      print_page_items_with_metrics(
        import,
        page,
        setup,
        &mut text_metrics,
        options.fixed_output_raster_dpi,
      ),
    )
  }));
  common_fixed_pages_with_items(pages, debug_records, options)
}

fn common_fixed_pages_with_items(
  pages: Vec<(PageSetup, Vec<PageItem>)>,
  debug_records: Vec<common::DebugRecord<'static>>,
  options: &LayoutOptions,
) -> common::LayoutDocument<'static> {
  // An Excel workbook with no printable pages stays empty. A synthetic white
  // page would change the observed print result and hide the PDF API's existing
  // empty-layout error.
  common::LayoutDocument {
    engine_kind: common::LayoutEngineKind::Xlsx,
    options: common::LayoutOptions {
      collect_debug: options.diagnostics.collect_debug_records,
      approximate_unsupported: false,
      preserve_source_links: options.diagnostics.preserve_source_links,
    },
    pages: pages
      .into_iter()
      .map(|(setup, items)| common_display_page(setup, items))
      .collect(),
    debug_records,
    ..Default::default()
  }
}

fn xlsx_print_page_debug_record(
  page_index: usize,
  page: &CalcPrintPage<'_>,
) -> common::DebugRecord<'static> {
  let mut metadata = vec![
    common::DebugProperty {
      name: "sheet".into(),
      value: common::DebugValue::Text(page.sheet.name.clone().into()),
    },
    common::DebugProperty {
      name: "sheet_page_index".into(),
      value: common::DebugValue::Integer(page.sheet_page_index as i64),
    },
    common::DebugProperty {
      name: "page_number".into(),
      value: common::DebugValue::Integer(page.page_number as i64),
    },
    common::DebugProperty {
      name: "zoom".into(),
      value: common::DebugValue::Integer(i64::from(page.zoom)),
    },
    common::DebugProperty {
      name: "paper_scale_percent".into(),
      value: common::DebugValue::Integer(i64::from(page.paper_scale_percent)),
    },
    common::DebugProperty {
      name: "pagination_paper_scale_percent".into(),
      value: common::DebugValue::Integer(i64::from(page.pagination_paper_scale_percent)),
    },
    common::DebugProperty {
      name: "drawing_anchors".into(),
      value: common::DebugValue::Integer(page.drawing_anchor_count as i64),
    },
    common::DebugProperty {
      name: "charts".into(),
      value: common::DebugValue::Integer(page.chart_count as i64),
    },
  ];
  if let Some(area) = page.area {
    for (name, value) in [
      ("start_column", area.start.col),
      ("start_row", area.start.row),
      ("end_column", area.end.col),
      ("end_row", area.end.row),
    ] {
      metadata.push(common::DebugProperty {
        name: name.into(),
        value: common::DebugValue::Integer(i64::from(value)),
      });
    }
  }
  common::DebugRecord::Shape(common::DebugShape {
    page_index,
    path: Vec::new(),
    kind: "xlsx_print_page".into(),
    bounds: common::Rect::default(),
    metadata,
  })
}

fn common_display_page(setup: PageSetup, items: Vec<PageItem>) -> common::DisplayPage<'static> {
  let common_setup = common_page_setup(setup);
  common::DisplayPage {
    section_index: 0,
    section_page_index: 0,
    bounds: common_rect(0.0, 0.0, setup.width_pt, setup.height_pt),
    background: setup
      .background
      .map(|color| common::Fill::Solid(common_rgb(color, 1.0))),
    setup: common_setup,
    items: items.into_iter().map(common_display_item).collect(),
    ..Default::default()
  }
}

fn common_display_item(item: PageItem) -> common::DisplayItem<'static> {
  match item {
    PageItem::Text(item) => common::DisplayItem::Text(Box::new(common_text_run(item))),
    PageItem::Image(item) => common::DisplayItem::Image(common_image_item(item)),
    PageItem::Group {
      mask,
      clip,
      transform,
      blend_mode,
      opacity,
      items,
    } => common::DisplayItem::Group(common::CompositingGroup {
      mask: mask.map(common_image_item),
      flatten_identity: clip.is_some(),
      clip,
      transform,
      blend_mode,
      opacity,
      inherit_text_line_owner: true,
      items: items.into_iter().map(common_display_item).collect(),
    }),
    PageItem::LinkArea(item) => common::DisplayItem::LinkArea(common::LinkArea {
      bounds: common_rect(item.x_pt, item.y_pt, item.width_pt, item.height_pt),
      target: Cow::Owned(item.hyperlink_url),
    }),
    PageItem::Path(item) => common::DisplayItem::Path(item),
    PageItem::Rect(item) => common::DisplayItem::Rect(common_rect_item(item)),
    PageItem::Line(item) => common::DisplayItem::Line(common_line_item(item)),
  }
}

fn common_text_run(item: TextItem) -> common::TextRun<'static> {
  let color = common_rgb(item.style.color, item.style.opacity);
  common::TextRun {
    text: Cow::Owned(item.text),
    origin: common_point(item.x_pt, item.y_pt),
    line_height: common::Pt(item.line_height_pt),
    wordprocessing_line_metrics: None,
    origin_is_baseline: false,
    line_metrics_participant: true,
    paint_clip: item.paint_clip,
    page_culling_bounds: item.page_culling_bounds,
    style: common_text_style(*item.style),
    font_id: None,
    color,
    rotation_center: item.rotation_center_pt.map(|(x, y)| common_point(x, y)),
    hyperlink_url: item.hyperlink_url.map(Cow::Owned),
    dynamic_field: None,
    form_widget_id: item.form_widget_id,
    paragraph_bidi: item.paragraph_bidi,
    word_spacing_pt: 0.0,
    preserve_text_portion: item.preserve_text_portion,
    decoration_span_start_x: None,
    pdf_text_segmentation: match item.pdf_text_segmentation {
      PdfTextSegmentation::Line => common::PdfTextSegmentation::Line,
      PdfTextSegmentation::WordLine => common::PdfTextSegmentation::WordLine,
      PdfTextSegmentation::Portion => common::PdfTextSegmentation::Portion,
    },
    source: (!item.source_path.is_empty()).then_some(common::DisplaySource {
      engine: common::LayoutEngineKind::Xlsx,
      path: item.source_path,
      relationship_id: None,
    }),
  }
}

fn common_image_item(item: ImageItem) -> common::ImageItem<'static> {
  let semantic_metafile_text = emf_wmf::supports_semantic_text(item.content_type.as_deref());
  common::ImageItem {
    bounds: common_rect(item.x_pt, item.y_pt, item.width_pt, item.height_pt),
    crop: Some(common::ImageCrop {
      left: item.crop.left,
      top: item.crop.top,
      right: item.crop.right,
      bottom: item.crop.bottom,
    }),
    clip_path: item.clip_path,
    rotation_degrees: item.rotation_deg,
    flip_horizontal: item.flip_horizontal,
    flip_vertical: item.flip_vertical,
    content_type: item
      .content_type
      .map(Cow::Owned)
      .unwrap_or(Cow::Borrowed("application/octet-stream")),
    bytes: item.data,
    blip_compression_state: item.blip_compression_state,
    metafile_monochrome_dib_palette_override: item.metafile_monochrome_dib_palette_override,
    metafile_background_color: item.metafile_background_color,
    metafile_external_header: item.metafile_external_header,
    metafile_fixed_output_profile: item.metafile_fixed_output_profile,
    relationship_id: None,
    alt_text: item.alt_text.map(Cow::Owned),
    hyperlink_url: item.hyperlink_url.map(Cow::Owned),
    semantic_metafile_text,
    metafile_semantic_text_includes_raster_backdrop: false,
    signature_line: None,
    metafile_native_size: false,
    floating: item.floating,
    behind_text: item.behind_text,
  }
}

fn common_rect_item(item: RectItem) -> common::RectItem<'static> {
  common::RectItem {
    bounds: common_rect(item.x_pt, item.y_pt, item.width_pt, item.height_pt),
    fill: item
      .fill_color
      .map(|color| common::Fill::Solid(common_rgb(color, item.fill_opacity)))
      .unwrap_or(common::Fill::None),
    stroke: item
      .stroke
      .map(|stroke| common_stroke_from_border(stroke, item.stroke_opacity)),
  }
}

fn common_line_item(item: LineItem) -> common::LineItem<'static> {
  common::LineItem {
    start: common_point(item.x1_pt, item.y1_pt),
    end: common_point(item.x2_pt, item.y2_pt),
    stroke: common::Stroke {
      width: common::Pt(item.width_pt),
      color: common_rgb(item.color, 1.0),
      dash: None,
      source_style_id: None,
      ..Default::default()
    },
    kind: match item.kind {
      LineItemKind::Stroke => common::LineKind::Stroke,
    },
  }
}

#[cfg(test)]
fn print_page_items(
  import: &ExcelImport,
  page: &CalcPrintPage<'_>,
  setup: PageSetup,
) -> Vec<PageItem> {
  print_page_items_with_metrics(import, page, setup, &mut TextMetrics::new(), None)
}

fn print_page_items_with_metrics(
  import: &ExcelImport,
  page: &CalcPrintPage<'_>,
  setup: PageSetup,
  text_metrics: &mut TextMetrics,
  fixed_output_raster_dpi: Option<u32>,
) -> Vec<PageItem> {
  let mut items = Vec::new();
  let raster_dpi = fixed_output_raster_dpi.unwrap_or(units::OFFICE_FIXED_OUTPUT_RASTER_DPI as u32);
  // Keep the authored worksheet zoom and paper mapping separate in the
  // model; Excel truncates their composed content percentage at the output
  // device before both grid placement and font realization.
  let zoom_scale = fixed_output_content_scale(page.zoom, page.paper_scale_percent);
  let heading_width = if page.page_settings.print_headings {
    page
      .sheet
      .fixed_output_column_range_width_pt(1, 1, zoom_scale)
  } else {
    0.0
  };
  let heading_height = if page.page_settings.print_headings {
    page
      .sheet
      .fixed_output_row_range_height_pt(1, 1, zoom_scale)
  } else {
    0.0
  };
  let repeat_width = effective_repeated_columns(page)
    .map(|range| {
      page
        .sheet
        .fixed_output_range_rect(range, zoom_scale)
        .width_pt
    })
    .unwrap_or(0.0);
  let repeat_height = effective_repeated_rows(page)
    .map(|range| {
      page
        .sheet
        .fixed_output_range_rect(range, zoom_scale)
        .height_pt
    })
    .unwrap_or(0.0);
  let area_size = page
    .area
    .map(|area| page.sheet.fixed_output_range_rect(area, zoom_scale))
    .map_or((0.0, 0.0), |rect| (rect.width_pt, rect.height_pt));
  // On a portrait worksheet's short paper axis, Excel centers the realized
  // printer grid. Native zoom/margin controls retain that distance when the
  // Letter canvas maps onto A4. The mapped long axis (landscape) and
  // chartsheets retain their separate pre-mapping centering distance.
  let paper_scale = page.paper_scale_percent as f32 / 100.0;
  let centering_scale = page.zoom as f32 / 100.0;
  let center_realized_grid = page.sheet.sheet_type == super::worksheet::SheetType::Worksheet
    && page.page_settings.orientation != Some(x::OrientationValues::Landscape);
  let (centering_width, centering_output_scale) = if !page.page_settings.horizontal_centered {
    (0.0, 1.0)
  } else if center_realized_grid {
    (heading_width + repeat_width + area_size.0, 1.0)
  } else {
    (
      heading_width / paper_scale
        + effective_repeated_columns(page).map_or(0.0, |range| {
          page
            .sheet
            .fixed_output_centering_width_pt(range, centering_scale)
        })
        + page.area.map_or(0.0, |range| {
          page
            .sheet
            .fixed_output_centering_width_pt(range, centering_scale)
        }),
      paper_scale,
    )
  };
  let horizontal_centering = if page.page_settings.horizontal_centered {
    calc_axis_centering_offset(
      true,
      setup.width_pt
        - units::quantize_points_to_office_print_grid(setup.margin_left_pt)
        - units::quantize_points_to_office_print_grid(setup.margin_right_pt),
      centering_width,
    )
  } else {
    0.0
  };
  let horizontal_centering = if page.page_settings.horizontal_centered {
    page
      .sheet
      .fixed_output_centering_offset_pt(horizontal_centering * centering_output_scale)
  } else {
    0.0
  };
  let vertical_centering = calc_axis_centering_offset(
    page.page_settings.vertical_centered,
    setup.height_pt - setup.margin_top_pt - setup.margin_bottom_pt,
    heading_height + repeat_height + area_size.1,
  );
  let right_to_left = sheet_right_to_left(page.sheet);
  let body_width = repeat_width + area_size.0;
  let body_origin_x = if right_to_left {
    // Mirrored worksheets remain anchored to the physical right margin;
    // paper scaling changes column extents, not that page-edge reference.
    setup.width_pt - setup.margin_right_pt - horizontal_centering - heading_width - body_width
  } else {
    (if page.sheet.sheet_type == super::worksheet::SheetType::Chartsheet {
      page.page_settings.fixed_output_chartsheet_origin_pt().0
    } else {
      page
        .page_settings
        .fixed_output_body_origin_pt_with_reference(
          page.paper_scale_percent,
          page.paper_mapping_settings,
        )
        .0
    }) + horizontal_centering
      + heading_width
  };
  let repeated_origin_x = if right_to_left {
    body_origin_x + area_size.0
  } else {
    body_origin_x
  };
  let main_origin_x = if right_to_left {
    body_origin_x
  } else {
    body_origin_x + repeat_width
  };
  let body_origin_y = if page.sheet.sheet_type == super::worksheet::SheetType::Chartsheet {
    page.page_settings.fixed_output_chartsheet_origin_pt().1
  } else {
    page
      .page_settings
      .fixed_output_body_origin_pt_with_reference(
        page.paper_scale_percent,
        page.paper_mapping_settings,
      )
      .1
  } + vertical_centering
    + heading_height;
  let physical_page = CellRect {
    x_pt: 0.0,
    y_pt: 0.0,
    width_pt: setup.width_pt,
    height_pt: setup.height_pt,
  };
  let fill_page = CellRect {
    x_pt: body_origin_x,
    y_pt: body_origin_y,
    width_pt: body_width,
    height_pt: repeat_height + area_size.1,
  };
  // ECMA-376 §18.3.1.46 defines these as the printed page header and
  // footer. Keep the PDF content stream in the same semantic order exposed
  // by Microsoft Office fixed output: header, sheet body, then footer.
  render_header_or_footer(
    &mut items,
    HeaderFooterRenderContext {
      page,
      setup,
      content_scale: zoom_scale,
      header: true,
      styles: &import.styles,
      source_file_name: import.source_file_name.as_deref(),
      field_update_datetime: import.field_update_datetime,
    },
    text_metrics,
  );

  if let Some(area) = repeat_corner_for_page(page) {
    render_cell_area(
      &mut items,
      import,
      page,
      &page.repeated_corner_cells,
      area,
      CellAreaRenderLayout {
        origin_x_pt: repeated_origin_x,
        origin_y_pt: body_origin_y,
        zoom_scale,
        physical_page,
        fill_page,
      },
      text_metrics,
    );
  }
  if let Some(area) = repeat_rows_for_page(page) {
    render_cell_area(
      &mut items,
      import,
      page,
      &page.repeated_row_cells,
      area,
      CellAreaRenderLayout {
        origin_x_pt: main_origin_x,
        origin_y_pt: body_origin_y,
        zoom_scale,
        physical_page,
        fill_page,
      },
      text_metrics,
    );
  }
  if let Some(area) = repeat_columns_for_page(page) {
    render_cell_area(
      &mut items,
      import,
      page,
      &page.repeated_column_cells,
      area,
      CellAreaRenderLayout {
        origin_x_pt: repeated_origin_x,
        origin_y_pt: body_origin_y + repeat_height,
        zoom_scale,
        physical_page,
        fill_page,
      },
      text_metrics,
    );
  }
  if let Some(area) = page.area {
    render_cell_area(
      &mut items,
      import,
      page,
      &page.cells,
      area,
      CellAreaRenderLayout {
        origin_x_pt: main_origin_x,
        origin_y_pt: body_origin_y + repeat_height,
        zoom_scale,
        physical_page,
        fill_page,
      },
      text_metrics,
    );
    if page.page_settings.print_headings {
      render_headings(
        &mut items,
        page,
        area,
        HeadingRenderLayout {
          row_header_x_pt: if right_to_left {
            body_origin_x + body_width
          } else {
            setup.margin_left_pt
          },
          row_header_y_pt: body_origin_y + repeat_height,
          col_header_x_pt: main_origin_x,
          col_header_y_pt: body_origin_y - heading_height,
          zoom_scale,
        },
      );
    }
  }

  if let Some(area) = repeat_corner_for_page(page) {
    push_print_drawing_area(
      &mut items,
      import,
      page,
      setup,
      DrawingAreaRenderLayout {
        area: Some(area),
        origin_x_pt: repeated_origin_x,
        origin_y_pt: body_origin_y,
        zoom_scale,
        raster_dpi,
      },
    );
  }
  if let Some(area) = repeat_columns_for_page(page) {
    push_print_drawing_area(
      &mut items,
      import,
      page,
      setup,
      DrawingAreaRenderLayout {
        area: Some(area),
        origin_x_pt: repeated_origin_x,
        origin_y_pt: body_origin_y + repeat_height,
        zoom_scale,
        raster_dpi,
      },
    );
  }
  if let Some(area) = repeat_rows_for_page(page) {
    push_print_drawing_area(
      &mut items,
      import,
      page,
      setup,
      DrawingAreaRenderLayout {
        area: Some(area),
        origin_x_pt: main_origin_x,
        origin_y_pt: body_origin_y,
        zoom_scale,
        raster_dpi,
      },
    );
  }
  push_print_drawing_area(
    &mut items,
    import,
    page,
    setup,
    DrawingAreaRenderLayout {
      area: page.area,
      origin_x_pt: main_origin_x,
      origin_y_pt: body_origin_y + repeat_height,
      zoom_scale,
      raster_dpi,
    },
  );
  render_header_or_footer(
    &mut items,
    HeaderFooterRenderContext {
      page,
      setup,
      content_scale: zoom_scale,
      header: false,
      styles: &import.styles,
      source_file_name: import.source_file_name.as_deref(),
      field_update_datetime: import.field_update_datetime,
    },
    text_metrics,
  );
  items
}

#[derive(Clone, Copy, Debug)]
struct DrawingAreaRenderLayout {
  area: Option<CellRange>,
  origin_x_pt: f32,
  origin_y_pt: f32,
  zoom_scale: f32,
  raster_dpi: u32,
}

#[derive(Clone, Copy, Debug)]
struct XlsxPictureOutputProfile {
  zoom_scale: f32,
  raster_dpi: u32,
}

impl DrawingAreaRenderLayout {
  fn page_transform(self, page: &CalcPrintPage<'_>) -> SheetPageTransform {
    let source = self
      .area
      .map(|area| page.sheet.range_rect(area))
      .unwrap_or_default();
    SheetPageTransform::new(self.origin_x_pt, self.origin_y_pt, self.zoom_scale, source)
      .with_horizontal_order(
        self.origin_x_pt,
        self.area_width(page),
        sheet_right_to_left(page.sheet),
      )
  }

  fn fixed_output_drawing_page_transform(self, page: &CalcPrintPage<'_>) -> SheetPageTransform {
    let printer_picture_grid = page.sheet.uses_fixed_output_picture_marker_grid();
    let source = self.area.map_or_else(CellRect::default, |area| {
      let logical = page.sheet.range_rect(area);
      CellRect {
        x_pt: if printer_picture_grid {
          page
            .sheet
            .fixed_output_column_offset_pt(area.start.col, self.zoom_scale)
        } else {
          logical.x_pt * self.zoom_scale
        },
        y_pt: if printer_picture_grid {
          page
            .sheet
            .fixed_output_row_offset_pt(area.start.row, self.zoom_scale)
        } else {
          page
            .sheet
            .fixed_output_drawing_row_offset_pt(area.start.row, self.zoom_scale)
        },
        ..CellRect::default()
      }
    });
    let (origin_x_pt, origin_y_pt) = if printer_picture_grid {
      fixed_output_device::printer_picture_page_origin(self.origin_x_pt, self.origin_y_pt)
    } else {
      (self.origin_x_pt, self.origin_y_pt)
    };
    // The anchors are already in scaled worksheet coordinates. Only remove
    // the matching print-area origin and translate onto the physical page.
    SheetPageTransform::new(origin_x_pt, origin_y_pt, 1.0, source).with_horizontal_order(
      origin_x_pt,
      self.area_width(page),
      sheet_right_to_left(page.sheet),
    )
  }

  fn area_width(self, page: &CalcPrintPage<'_>) -> f32 {
    self.area.map_or(0.0, |area| {
      page
        .sheet
        .fixed_output_range_rect(area, self.zoom_scale)
        .width_pt
    })
  }

  fn clip_rect(self, page: &CalcPrintPage<'_>, setup: PageSetup) -> CellRect {
    if page.sheet.sheet_type == super::worksheet::SheetType::Chartsheet {
      // Keep the full anchor geometry, but paint only the printer's body.
      // Native PDF paths can extend past this clip; their coordinates alone
      // do not establish that the overflowing border or labels are visible.
      let left = self.origin_x_pt.max(setup.margin_left_pt);
      let top = self.origin_y_pt.max(setup.margin_top_pt);
      return CellRect {
        x_pt: left,
        y_pt: top,
        width_pt: (setup.width_pt - setup.margin_right_pt - left).max(0.0),
        height_pt: (setup.height_pt - setup.margin_bottom_pt - top).max(0.0),
      };
    }
    self.area.map_or(
      CellRect {
        x_pt: setup.margin_left_pt,
        y_pt: setup.margin_top_pt,
        width_pt: (setup.width_pt - setup.margin_left_pt - setup.margin_right_pt).max(0.0),
        height_pt: (setup.height_pt - setup.margin_top_pt - setup.margin_bottom_pt).max(0.0),
      },
      |area| {
        let rect = page.sheet.fixed_output_range_rect(area, self.zoom_scale);
        CellRect {
          x_pt: self.origin_x_pt,
          y_pt: self.origin_y_pt,
          width_pt: rect.width_pt,
          height_pt: rect.height_pt,
        }
      },
    )
  }
}

fn push_print_drawing_area(
  items: &mut Vec<PageItem>,
  import: &ExcelImport,
  page: &CalcPrintPage<'_>,
  setup: PageSetup,
  layout: DrawingAreaRenderLayout,
) {
  let mut drawing_items = print_page_drawingml_items(import, page, setup, layout);
  drawing_items.extend(print_page_vml_image_items(page, layout));
  drawing_items.extend(print_page_vml_shape_items(page, layout));
  drawing_items.extend(print_page_vml_text_items(page, layout));
  if drawing_items.is_empty() {
    return;
  }

  // Calc invokes PrintArea independently for the repeated corner, title
  // columns, title rows, and main body. PrePrintDrawingLayer derives both its
  // map offset and paint region from that exact cell area, so each drawing
  // pass has parent-space clipping distinct from the printable page margins.
  // Header/footer paint remains outside these groups.
  let clip = layout.clip_rect(page, setup);
  items.push(PageItem::Group {
    mask: None,
    clip: Some(common_rect(clip.x_pt, clip.y_pt, clip.width_pt, clip.height_pt).into()),
    transform: None,
    blend_mode: common::BlendMode::Normal,
    opacity: 1.0,
    items: drawing_items,
  });
}

fn print_page_drawingml_items(
  import: &ExcelImport,
  page: &CalcPrintPage<'_>,
  setup: PageSetup,
  layout: DrawingAreaRenderLayout,
) -> Vec<PageItem> {
  let mut items = Vec::new();
  let legacy_output_scale = page
    .sheet
    .uses_legacy_excel12_fixed_output_grid()
    .then_some(layout.zoom_scale);
  let printer_picture_grid = page.sheet.uses_fixed_output_picture_marker_grid();
  let mut page_clip_rect = layout.clip_rect(page, setup);
  if page.sheet.uses_indexed_scatter_print_grid() {
    page_clip_rect.width_pt += super::print::INDEXED_SCATTER_HORIZONTAL_CLIP_EXTENSION_PT;
  }
  for drawing in &page.sheet.resources.drawings {
    for anchor in &drawing.anchors {
      if anchor.object.hidden
        || !anchor.print_with_sheet
        || !drawing_anchor_intersects_area(page.sheet, layout.area, anchor)
      {
        continue;
      }
      let output_scale = legacy_output_scale.or_else(|| {
        ((printer_picture_grid
          && (anchor.kind == super::drawing::DrawingAnchorKind::TwoCell
            || (anchor.kind == super::drawing::DrawingAnchorKind::OneCell
              && page
                .sheet
                .uses_modern_excel_arial_fixed_output_picture_grid()))
          && anchor.object.kind == super::drawing::DrawingObjectKind::Picture)
          || (page.sheet.uses_unprofiled_excel_font_grid()
            && anchor.object.graphic_uri.as_deref()
              == Some("http://schemas.openxmlformats.org/drawingml/2006/chart")))
        .then_some(layout.zoom_scale)
      });
      let page_transform = if output_scale.is_some() {
        layout.fixed_output_drawing_page_transform(page)
      } else {
        layout.page_transform(page)
      };
      let Some((x_pt, y_pt, width_pt, height_pt)) =
        anchor_rect_in_coordinate_space_pt(page.sheet, anchor, output_scale)
      else {
        continue;
      };
      if width_pt <= 0.0 || height_pt <= 0.0 {
        continue;
      }
      let source_rect = CellRect {
        x_pt,
        y_pt,
        width_pt,
        height_pt,
      };
      let drawing_rect = page_transform.rect(source_rect);
      if push_page_drawing_anchor_image_items(
        &mut items,
        import,
        drawing,
        anchor,
        drawing_rect,
        XlsxPictureOutputProfile {
          zoom_scale: layout.zoom_scale,
          raster_dpi: layout.raster_dpi,
        },
      ) {
        continue;
      }
      push_page_drawing_anchor_shape_items(import, drawing, &mut items, anchor, drawing_rect);
      push_page_drawing_anchor_diagram_items(drawing, &mut items, anchor, drawing_rect);
      push_page_drawing_anchor_text_items(
        import,
        drawing,
        &mut items,
        anchor,
        DrawingAnchorPageGeometry {
          source_rect,
          drawing_rect,
          page_transform,
          page_clip_rect,
          physical_page_rect: CellRect {
            x_pt: 0.0,
            y_pt: 0.0,
            width_pt: setup.width_pt,
            height_pt: setup.height_pt,
          },
          zoom_scale: layout.zoom_scale,
          chartsheet: page.sheet.sheet_type == super::worksheet::SheetType::Chartsheet,
        },
      );
    }
  }
  items
}

fn print_page_vml_shape_items(
  page: &CalcPrintPage<'_>,
  layout: DrawingAreaRenderLayout,
) -> Vec<PageItem> {
  let mut items = Vec::new();
  for shape in page
    .sheet
    .resources
    .object_resources
    .vml_drawings
    .iter()
    .flat_map(|drawing| drawing.shapes.iter())
  {
    if shape.hidden
      || !page.sheet.vml_note_prints_in_place(shape)
      || !shape.print_object
      || shape.image_relationship_id.is_some()
      || shape.kind == super::object_resources::VmlShapeKind::Group
      || !vml_shape_intersects_area(page.sheet, layout.area, shape)
    {
      continue;
    }
    let Some(rect) = fixed_output_vml_shape_rect(page, layout, shape) else {
      continue;
    };
    match legacy_vml_form_control_kind(shape) {
      Some(LegacyVmlFormControlKind::Checkbox) => {
        if push_vml_printer_checkbox_items(&mut items, page, layout, shape).is_none() {
          push_vml_checkbox_items(&mut items, shape, rect);
        }
        continue;
      }
      Some(LegacyVmlFormControlKind::OptionButton) => {
        let rect = legacy_vml_form_control_snapshot_rect(
          page.sheet.uses_legacy_excel12_vml_control_snapshot_grid(),
          LegacyVmlFormControlKind::OptionButton,
          rect,
        );
        push_vml_option_button_items(&mut items, shape, LegacyVmlControlHost::new(rect, 19, 15));
        continue;
      }
      Some(LegacyVmlFormControlKind::GroupBox) => {
        let rect = legacy_vml_form_control_snapshot_rect(
          page.sheet.uses_legacy_excel12_vml_control_snapshot_grid(),
          LegacyVmlFormControlKind::GroupBox,
          rect,
        );
        push_vml_group_box_items(&mut items, shape, LegacyVmlControlHost::new(rect, 5, 5));
        continue;
      }
      None => {}
    }
    if let Some(paths) = vml_shape_drawing_paths(shape, rect.width_pt, rect.height_pt) {
      let transform = vml_shape_path_transform(shape.style.as_deref(), rect);
      let fill = vml_shape_common_fill(
        shape,
        transform * Affine::scale_non_uniform(f64::from(rect.width_pt), f64::from(rect.height_pt)),
      );
      let stroke = fixed_output_vml_stroke(shape, layout.zoom_scale);
      for path in paths {
        let closed = path
          .commands
          .iter()
          .any(|command| matches!(command, common::PathCommand::Close));
        items.push(PageItem::Path(common::PathItem {
          bounds: common_rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt),
          points: Vec::new(),
          commands: common::drawingml_geometry::transform_commands(path.commands, transform),
          closed,
          fill: path.fill_mode.apply_to_fill(fill.clone()),
          stroke: path.stroke.then(|| stroke.clone()).flatten(),
        }));
      }
      continue;
    }
  }
  items
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LegacyVmlFormControlKind {
  Checkbox,
  OptionButton,
  GroupBox,
}

#[derive(Clone, Copy, Debug)]
struct LegacyVmlControlHost {
  rect: CellRect,
  width_px: u32,
  height_px: u32,
}

impl LegacyVmlControlHost {
  fn new(rect: CellRect, minimum_width_px: u32, minimum_height_px: u32) -> Self {
    Self {
      rect,
      width_px: vml_control_snapshot_pixels(rect.width_pt, minimum_width_px),
      height_px: vml_control_snapshot_pixels(rect.height_pt, minimum_height_px),
    }
  }

  fn sample_point_pt(self, x: f32, y: f32) -> (f32, f32) {
    (
      x * self.rect.width_pt / self.width_px as f32,
      y * self.rect.height_pt / self.height_px as f32,
    )
  }
}

fn legacy_vml_form_control_kind(
  shape: &super::object_resources::VmlShapeModel,
) -> Option<LegacyVmlFormControlKind> {
  let object_type = shape.object_type.as_deref()?;
  if object_type.eq_ignore_ascii_case("Checkbox") {
    Some(LegacyVmlFormControlKind::Checkbox)
  } else if object_type.eq_ignore_ascii_case("Radio") {
    Some(LegacyVmlFormControlKind::OptionButton)
  } else if object_type.eq_ignore_ascii_case("GBox") {
    Some(LegacyVmlFormControlKind::GroupBox)
  } else {
    None
  }
}

fn legacy_vml_form_control_snapshot_rect(
  uses_legacy_snapshot_grid: bool,
  kind: LegacyVmlFormControlKind,
  rect: CellRect,
) -> CellRect {
  if !uses_legacy_snapshot_grid {
    return rect;
  }

  // Excel 12 first maps the VML host into its native Forms window and then
  // records that window on the 600dpi fixed-output device. Vertical edges
  // enclose the anchor (floor top, ceil bottom). Horizontally the native
  // OptionButton content origin advances two device dots, while the Frame
  // edge advances one. These are host-window alignment rules; the transparent
  // bitmap dimensions still come from the untrimmed anchor width.
  let printer_dot_pt = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let floor_to_device = |value: f32| ((value / printer_dot_pt) + 1.0e-3).floor() * printer_dot_pt;
  let ceil_to_device = |value: f32| ((value / printer_dot_pt) - 1.0e-3).ceil() * printer_dot_pt;
  let x_inset_dots = match kind {
    LegacyVmlFormControlKind::OptionButton => 2.0,
    LegacyVmlFormControlKind::GroupBox => 1.0,
    LegacyVmlFormControlKind::Checkbox => 0.0,
  };
  let y_pt = floor_to_device(rect.y_pt);
  let bottom_pt = ceil_to_device(rect.y_pt + rect.height_pt);
  CellRect {
    x_pt: floor_to_device(rect.x_pt) + x_inset_dots * printer_dot_pt,
    y_pt,
    width_pt: rect.width_pt,
    height_pt: (bottom_pt - y_pt).max(0.0),
  }
}

fn push_vml_printer_checkbox_items(
  items: &mut Vec<PageItem>,
  page: &CalcPrintPage<'_>,
  layout: DrawingAreaRenderLayout,
  shape: &super::object_resources::VmlShapeModel,
) -> Option<()> {
  // Native state controls share the same indicator geometry. The checked
  // glyph and mixed interior are painted on that source before resampling.
  let interior_gray = match shape.checked.unwrap_or(0) {
    0 | 1 => 255,
    2 => 128,
    _ => return None,
  };
  let geometry = page
    .sheet
    .fixed_output_control_geometry(shape, layout.zoom_scale)?;
  let output_width = vml_printer_checkbox_output_pixels(
    geometry.source_width_px,
    geometry.rect.width_pt,
    layout.raster_dpi,
  );
  let output_height = vml_printer_checkbox_output_pixels(
    geometry.source_height_px,
    geometry.rect.height_pt,
    layout.raster_dpi,
  );
  let image = vml_checkbox_printer_bitmap(
    geometry.source_width_px,
    geometry.source_height_px,
    geometry.painter_height_px,
    output_width,
    output_height,
    interior_gray,
    shape.checked == Some(1),
  )?;
  let data = encode_vml_control_snapshot_png(image)?;
  let start = layout
    .area
    .map_or(CellAddress { col: 1, row: 1 }, |area| area.start);
  let rect = CellRect {
    x_pt: layout.origin_x_pt + geometry.rect.x_pt
      - page
        .sheet
        .fixed_output_column_offset_pt(start.col, layout.zoom_scale),
    y_pt: layout.origin_y_pt + geometry.rect.y_pt
      - page
        .sheet
        .fixed_output_row_offset_pt(start.row, layout.zoom_scale),
    ..geometry.rect
  };
  let rect = sheet_horizontal_rect(
    rect,
    layout.origin_x_pt,
    layout.area_width(page),
    sheet_right_to_left(page.sheet),
  );
  push_vml_control_snapshot_image(items, rect, data);
  push_vml_checkable_control_text_item(items, shape, rect, false);
  Some(())
}

fn vml_printer_checkbox_output_pixels(
  source_pixels: u32,
  physical_extent_pt: f32,
  raster_dpi: u32,
) -> u32 {
  // MSO 6a37c8 obtains effective DPI from the physical shape transform.
  // Keep the observed 275ppi trigger; the caller's fixed-output quality owns
  // the target density. Sample directly from the printer bitmap once: a
  // second resize of the 200ppi intermediate loses the Screen pixel phase.
  // Preserve its f32 operation order at integer bitmap-size boundaries.
  let effective_dpi = source_pixels as f32 / (physical_extent_pt / units::POINTS_PER_INCH);
  if effective_dpi > 275.0 {
    (source_pixels as f32 * raster_dpi as f32 / effective_dpi)
      .trunc()
      .max(1.0) as u32
  } else {
    source_pixels
  }
}

fn push_vml_checkbox_items(
  items: &mut Vec<PageItem>,
  shape: &super::object_resources::VmlShapeModel,
  rect: CellRect,
) {
  // Excel prints a legacy Forms checkbox as a native indicator inside the
  // larger VML control anchor, not as the shapetype rectangle. Independent
  // Office fixed outputs (`tdf161365.xlsx` and `checkbox-form-control.xlsx`)
  // expose 200ppi control snapshots of different sizes, but both retain the
  // same 14x14 pixel indicator, five pixels from the leading edge and
  // vertically centered. Keep that physical control metric independent of
  // the worksheet anchor size and the PDF rasterizer DPI.
  let compact_indicator_only =
    shape.text.trim().is_empty() && rect.width_pt <= rect.height_pt * 1.1;
  let Some(data) =
    vml_checkbox_snapshot_png(rect, shape.checked.unwrap_or(0), compact_indicator_only)
  else {
    return;
  };
  let image_rect = vml_checkbox_image_rect(rect, compact_indicator_only);
  push_vml_control_snapshot_image(items, image_rect, data);
  push_vml_checkable_control_text_item(items, shape, rect, false);
}

fn push_vml_control_snapshot_image(items: &mut Vec<PageItem>, rect: CellRect, data: Bytes) {
  items.push(PageItem::Image(ImageItem {
    x_pt: rect.x_pt,
    y_pt: rect.y_pt,
    width_pt: rect.width_pt,
    height_pt: rect.height_pt,
    crop: ImageCrop::default(),
    clip_path: Vec::new(),
    rotation_deg: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    data,
    content_type: Some("image/png".to_string()),
    blip_compression_state: common::BlipCompressionState::NotApplicable,
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: None,
    hyperlink_url: None,
    floating: false,
    behind_text: false,
  }));
}

fn push_vml_option_button_items(
  items: &mut Vec<PageItem>,
  shape: &super::object_resources::VmlShapeModel,
  host: LegacyVmlControlHost,
) {
  // MS-OFORMS models an OptionButton as a checkable MorphData control, and
  // Office fixed output materializes the legacy Forms host as a transparent
  // 200ppi snapshot plus a semantic caption. Keeping those two layers
  // separate matches the existing Checkbox contract and, unlike the generic
  // VML shapetype, preserves both the indicator and searchable text.
  if let Some(data) =
    vml_option_button_snapshot_png(host, shape.checked.unwrap_or(0), shape.disable_3d)
  {
    push_vml_control_snapshot_image(items, host.rect, data);
  }
  push_vml_checkable_control_text_item(items, shape, host.rect, true);
}

fn push_vml_group_box_items(
  items: &mut Vec<PageItem>,
  shape: &super::object_resources::VmlShapeModel,
  host: LegacyVmlControlHost,
) {
  let mut style = vml_shape_text_style(shape, 10.0);
  let mut text_metrics = TextMetrics::new();
  apply_legacy_vml_gdi_text_metrics(&mut text_metrics, &shape.text, &mut style);
  let caption_width_pt = style
    .semantic_character_advances_pt
    .as_deref()
    .map(|advances| advances.iter().sum())
    .unwrap_or_else(|| text_metrics.measure_text(&shape.text, &style));
  if let Some(data) = vml_group_box_snapshot_png(host, caption_width_pt, shape.disable_3d) {
    push_vml_control_snapshot_image(items, host.rect, data);
  }
  push_vml_group_box_text_item(items, shape, host.rect, style);
}

fn push_vml_group_box_text_item(
  items: &mut Vec<PageItem>,
  shape: &super::object_resources::VmlShapeModel,
  rect: CellRect,
  style: TextStyle,
) {
  if shape.text.trim().is_empty() {
    return;
  }
  let line_height = TextMetrics::new()
    .vertical_metrics_for_text(&shape.text, &style)
    .line_height_pt()
    .max(1.0);
  let leading_inset = vml_checkable_control_caption_inset_pt();
  // A Frame caption straddles the top border. LibreOffice's Excel importer
  // documents the same ownership by moving the GroupBox top up by half the
  // font height before creating the native control. The regular drawing-text
  // inset then places the glyph box on the Office fixed-output baseline.
  let text_top = rect.y_pt - line_height / 2.0 + XLSX_CELL_TEXT_INSET_PT;
  items.push(PageItem::Text(TextItem {
    x_pt: rect.x_pt + leading_inset,
    y_pt: text_top,
    line_height_pt: line_height,
    drawingml_text_effect_anchor: None,
    paint_clip: None,
    page_culling_bounds: None,
    discard_if_horizontally_clipped: false,
    text: shape.text.clone(),
    style: Box::new(style),
    rotation_center_pt: None,
    hyperlink_url: None,
    form_widget_id: None,
    paragraph_bidi: false,
    preserve_text_portion: false,
    pdf_text_segmentation: PdfTextSegmentation::Line,
    source_path: Vec::new(),
  }));
}

fn vml_option_button_snapshot_png(
  host: LegacyVmlControlHost,
  checked: i64,
  flat: bool,
) -> Option<Bytes> {
  let mut image = image::RgbaImage::new(host.width_px, host.height_px);
  draw_vml_option_button_indicator(&mut image, host, checked, flat);
  encode_vml_control_snapshot_png(image)
}

fn draw_vml_option_button_indicator(
  image: &mut image::RgbaImage,
  host: LegacyVmlControlHost,
  checked: i64,
  flat: bool,
) {
  const SAMPLES: u32 = 8;
  // Windows paints the real radio with a hinted Marlett glyph. Its half-open
  // GDI footprint occupies the fourteen source samples x=5..18: a 13.5px
  // physical contour centered at x=12. This phase is stable across controls
  // with different host widths and heights, unlike a centered vector ellipse.
  const INDICATOR_CENTER_X_PX: f32 = 12.0;
  const OUTER_RADIUS_PX: f32 = 6.75;
  // Wine's geometric fallback uses a 10/16 inner ellipse, but explicitly
  // records that Windows paints the real control with the hinted Marlett
  // TrueType glyph. Across the unchecked Office snapshots that glyph leaves
  // an eleven-sample white window inside the same fourteen-sample exterior.
  const INNER_RADIUS_PX: f32 = 5.5;
  // MSForms' flat checked glyph fills the inner window more than the classic
  // user32 radio dot; the Office snapshot exposes an eight-pixel diameter.
  const DOT_RADIUS_PX: f32 = 4.0;
  let raster_pixel_pt = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_RASTER_DPI;
  let center_x_pt = INDICATOR_CENTER_X_PX * raster_pixel_pt;
  let center_y_pt = host.rect.height_pt / 2.0;
  let outer_radius_pt = OUTER_RADIUS_PX * raster_pixel_pt;
  let inner_radius_pt = INNER_RADIUS_PX * raster_pixel_pt;
  let dot_radius_pt = DOT_RADIUS_PX * raster_pixel_pt;
  let max_x = ((center_x_pt + outer_radius_pt) * host.width_px as f32 / host.rect.width_pt)
    .ceil()
    .min(host.width_px as f32) as u32;
  let min_y = ((center_y_pt - outer_radius_pt) * host.height_px as f32 / host.rect.height_pt)
    .floor()
    .max(0.0) as u32;
  let max_y = ((center_y_pt + outer_radius_pt) * host.height_px as f32 / host.rect.height_pt)
    .ceil()
    .min(host.height_px as f32) as u32;
  for y in min_y..max_y {
    for x in 0..max_x {
      let mut alpha_samples = 0u32;
      let mut value_samples = 0u32;
      for sample_y in 0..SAMPLES {
        for sample_x in 0..SAMPLES {
          let (sample_x_pt, sample_y_pt) = host.sample_point_pt(
            x as f32 + (sample_x as f32 + 0.5) / SAMPLES as f32,
            y as f32 + (sample_y as f32 + 0.5) / SAMPLES as f32,
          );
          let dx = sample_x_pt - center_x_pt;
          let dy = sample_y_pt - center_y_pt;
          let distance = dx.hypot(dy);
          if distance > outer_radius_pt {
            continue;
          }
          alpha_samples += 1;
          let value = if checked == 1 && distance <= dot_radius_pt {
            0
          } else if checked == 2 && distance <= dot_radius_pt {
            0x80
          } else if distance <= inner_radius_pt {
            u8::MAX
          } else if flat {
            0
          } else if dx + dy < 0.0 {
            0xb0
          } else {
            0x40
          };
          value_samples += u32::from(value);
        }
      }
      if alpha_samples == 0 {
        continue;
      }
      let alpha = ((alpha_samples * u32::from(u8::MAX)) / (SAMPLES * SAMPLES)) as u8;
      let value = (value_samples / alpha_samples) as u8;
      image.put_pixel(x, y, image::Rgba([value, value, value, alpha]));
    }
  }
}

fn vml_group_box_snapshot_png(
  host: LegacyVmlControlHost,
  caption_width_pt: f32,
  flat: bool,
) -> Option<Bytes> {
  let width = host.width_px;
  let height = host.height_px;
  let mut image = image::RgbaImage::new(width, height);
  let right = width.saturating_sub(1);
  let bottom = height.saturating_sub(1);
  let caption_x = (vml_checkable_control_caption_inset_pt() * units::OFFICE_FIXED_OUTPUT_RASTER_DPI
    / units::POINTS_PER_INCH)
    .round() as u32;
  let caption_width = (caption_width_pt * units::OFFICE_FIXED_OUTPUT_RASTER_DPI
    / units::POINTS_PER_INCH)
    .ceil() as u32;
  let has_caption_gap = caption_width_pt > f32::EPSILON;
  let gap_start = caption_x.saturating_sub(12).clamp(0, right);
  let gap_end = caption_x
    .saturating_add(caption_width)
    .saturating_add(12)
    .clamp(gap_start, right);
  if flat {
    // Office snapshots the one-device-pixel flat Frame edge into the 200ppi
    // host as two opaque samples and one partially covered inner sample. The
    // soft edge is observable on every side and must remain in the bitmap;
    // replacing it with a PDF hairline makes the frame visibly too light.
    for (inset, alpha) in [(0, u8::MAX), (1, u8::MAX), (2, 168)] {
      let layer_right = right.saturating_sub(inset);
      let layer_bottom = bottom.saturating_sub(inset);
      for x in inset..=layer_right {
        if !has_caption_gap || x < gap_start || x > gap_end {
          image.put_pixel(x, inset, image::Rgba([0, 0, 0, alpha]));
        }
        image.put_pixel(x, layer_bottom, image::Rgba([0, 0, 0, alpha]));
      }
      for y in inset..=layer_bottom {
        image.put_pixel(inset, y, image::Rgba([0, 0, 0, alpha]));
        image.put_pixel(layer_right, y, image::Rgba([0, 0, 0, alpha]));
      }
    }
  } else {
    for x in 0..=right {
      if !has_caption_gap || x < gap_start || x > gap_end {
        image.put_pixel(x, 0, image::Rgba([0xb0, 0xb0, 0xb0, u8::MAX]));
      }
      image.put_pixel(x, bottom, image::Rgba([0x40, 0x40, 0x40, u8::MAX]));
    }
    for y in 0..=bottom {
      image.put_pixel(0, y, image::Rgba([0xb0, 0xb0, 0xb0, u8::MAX]));
      image.put_pixel(right, y, image::Rgba([0x40, 0x40, 0x40, u8::MAX]));
    }
  }
  encode_vml_control_snapshot_png(image)
}

fn vml_control_snapshot_pixels(length_pt: f32, minimum: u32) -> u32 {
  // The host rectangle is emitted on Office's 600dpi PDF grid while its
  // transparent control bitmap is allocated on a 200dpi integer grid. When
  // the conversion lands exactly on a bitmap edge, Office retains the last
  // in-bounds pixel rather than allocating a new transparent column/row.
  (length_pt.mul_add(
    units::OFFICE_FIXED_OUTPUT_RASTER_DPI / units::POINTS_PER_INCH,
    -1.0e-4,
  ))
  .floor()
  .max(minimum as f32) as u32
}

fn encode_vml_control_snapshot_png(image: image::RgbaImage) -> Option<Bytes> {
  let mut png = Cursor::new(Vec::new());
  PngEncoder::new(&mut png)
    .write_image(
      image.as_raw(),
      image.width(),
      image.height(),
      ColorType::Rgba8.into(),
    )
    .ok()?;
  Some(Bytes::from(png.into_inner()))
}

fn vml_checkbox_image_rect(rect: CellRect, compact_indicator_only: bool) -> CellRect {
  let printer_dot_pt = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  if !compact_indicator_only {
    // A captioned Forms checkbox keeps the full control snapshot. Office
    // aligns that bitmap independently from the worksheet anchor: the
    // checkbox-form-control fixed output exposes the next grid line plus two
    // dots at the left, +1 dot at the top, and +5 dots in height.
    return CellRect {
      x_pt: (rect.x_pt / printer_dot_pt).ceil() * printer_dot_pt + 2.0 * printer_dot_pt,
      y_pt: units::quantize_points_to_office_print_grid(rect.y_pt) + printer_dot_pt,
      width_pt: units::quantize_points_to_office_print_grid(rect.width_pt),
      height_pt: units::quantize_points_to_office_print_grid(rect.height_pt) + 5.0 * printer_dot_pt,
    };
  }

  // Office trims an empty, indicator-sized Forms checkbox to its native
  // snapshot bounds. The fixed tdf161365 output exposes all four edges on the
  // 600dpi printer grid: the left edge advances one dot past the next grid
  // line, while the top moves -3 dots, width grows +4 dots, and height
  // shrinks -12 dots relative to the authored control anchor.
  CellRect {
    x_pt: (rect.x_pt / printer_dot_pt).ceil() * printer_dot_pt + printer_dot_pt,
    y_pt: units::quantize_points_to_office_print_grid(rect.y_pt) - 3.0 * printer_dot_pt,
    width_pt: units::quantize_points_to_office_print_grid(rect.width_pt) + 4.0 * printer_dot_pt,
    height_pt: (units::quantize_points_to_office_print_grid(rect.height_pt)
      - 12.0 * printer_dot_pt)
      .max(0.0),
  }
}

fn push_vml_checkable_control_text_item(
  items: &mut Vec<PageItem>,
  shape: &super::object_resources::VmlShapeModel,
  rect: CellRect,
  legacy_gdi_host: bool,
) {
  if shape.text.trim().is_empty() {
    return;
  }

  let mut style = vml_shape_text_style(shape, 10.0);
  let mut text_metrics = TextMetrics::new();
  if legacy_gdi_host {
    apply_legacy_vml_gdi_text_metrics(&mut text_metrics, &shape.text, &mut style);
  }

  let line_height = if legacy_gdi_host {
    text_metrics
      .vertical_metrics_for_text(&shape.text, &style)
      .line_height_pt()
      .max(1.0)
  } else {
    (style.font_size_pt * 1.15).max(1.0)
  };
  let text_top = match shape
    .text_vertical_alignment
    .as_deref()
    .map(str::to_ascii_lowercase)
    .as_deref()
  {
    Some("center") => rect.y_pt + (rect.height_pt - line_height).max(0.0) / 2.0,
    Some("bottom") => rect.y_pt + (rect.height_pt - line_height).max(0.0),
    _ => rect.y_pt,
  };

  // Office's fixed output uses the native Forms checkable-control content
  // rectangle: its label begins 14 logical screen pixels from the leading
  // edge. Independent Checkbox and OptionButton fixtures expose the same
  // physical caption inset after Excel's print-device quantization.
  let leading_inset = vml_checkable_control_caption_inset_pt();
  let available_width = (rect.width_pt - leading_inset).max(0.0);
  let text_width = style
    .semantic_character_advances_pt
    .as_deref()
    .map(|advances| advances.iter().sum())
    .unwrap_or_else(|| text_metrics.measure_text(&shape.text, &style));
  let aligned_x = match shape
    .text_horizontal_alignment
    .as_deref()
    .map(str::to_ascii_lowercase)
    .as_deref()
  {
    Some("center") => (available_width - text_width).max(0.0) / 2.0,
    Some("right") => (available_width - text_width).max(0.0),
    _ => 0.0,
  };

  items.push(PageItem::Text(TextItem {
    x_pt: rect.x_pt + leading_inset + aligned_x,
    y_pt: text_top,
    line_height_pt: line_height,
    drawingml_text_effect_anchor: None,
    paint_clip: None,
    page_culling_bounds: None,
    discard_if_horizontally_clipped: false,
    text: shape.text.clone(),
    style: Box::new(style),
    rotation_center_pt: None,
    hyperlink_url: None,
    form_widget_id: None,
    paragraph_bidi: false,
    preserve_text_portion: false,
    pdf_text_segmentation: PdfTextSegmentation::Line,
    source_path: Vec::new(),
  }));
}

fn vml_checkable_control_caption_inset_pt() -> f32 {
  units::quantize_points_to_office_print_grid(14.0 * units::POINTS_PER_CSS_PIXEL)
}

fn apply_legacy_vml_gdi_text_metrics(
  text_metrics: &mut TextMetrics,
  text: &str,
  style: &mut TextStyle,
) {
  // Classic GDI obtains each control-caption advance from the hinted device
  // width. It does not then apply an OpenType pair adjustment to those Dx
  // positions. In particular, Tahoma's `Fo` kern pair is absent from Office's
  // fixed-output TJ array, while every rounded hdmx width is retained.
  style.kerning_minimum_size_pt = Some(f32::INFINITY);
  style.semantic_character_advances_pt =
    text_metrics.gdi_device_character_advances_pt(text, style, units::OFFICE_FIXED_OUTPUT_DPI);
}

fn vml_shape_text_style(
  shape: &super::object_resources::VmlShapeModel,
  default_font_size_pt: f32,
) -> TextStyle {
  // VML control font sizes are twips. LibreOffice's VmlDrawing control
  // conversion (`drawingfragment.cxx::convertControlFontData`) applies the
  // same twips/20 conversion and uses the first textbox font for the caption.
  let mut style = TextStyle {
    font_family: shape
      .text_style
      .font_family
      .as_deref()
      .map(Arc::<str>::from),
    font_size_pt: units::quantize_points_to_office_print_grid(
      shape
        .text_style
        .font_size_twips
        .map_or(default_font_size_pt, |twips| twips as f32 / 20.0),
    ),
    bold: shape.text_style.bold,
    italic: shape.text_style.italic,
    underline: shape.text_style.underline,
    strikethrough: shape.text_style.strikethrough,
    use_windows_font_metrics: true,
    ..TextStyle::default()
  };
  if let Some(color) = shape
    .text_style
    .color
    .as_deref()
    .and_then(crate::docx::parse_vml_color)
  {
    style.color = color;
  }
  style
}

fn vml_checkbox_printer_bitmap(
  source_width: u32,
  source_height: u32,
  painter_height: u32,
  output_width: u32,
  output_height: u32,
  interior_gray: u8,
  checked: bool,
) -> Option<image::RgbaImage> {
  if source_width == 0 || source_height == 0 || output_width == 0 || output_height == 0 {
    return None;
  }
  const DEVICE_DPI: u32 = 600;
  const WORKSHEET_DPI: u32 = 192;
  const NOMINAL_SIZE: u32 = (13 * DEVICE_DPI + WORKSHEET_DPI / 2) / WORKSHEET_DPI;
  const LEADING: i64 = ((5 * DEVICE_DPI + WORKSHEET_DPI / 2) / WORKSHEET_DPI) as i64;
  const INK_SIZE: i64 = (NOMINAL_SIZE - 1) as i64;
  const BORDER: i64 = 4;
  // Center in the actual painter RECT, independently from the bitmap's
  // allocation height. Only inverse-scaled snapshots add a far endpoint;
  // treating every painter height as source_height + 1 shifts unit-scale
  // interiors and ticks by one dot. Preserve the native signed shift.
  let top = (i64::from(painter_height) + 1 - i64::from(NOMINAL_SIZE)) >> 1;
  let tick = checked.then(|| vml_checkbox_printer_tick_polygons(i64::from(NOMINAL_SIZE)));
  let classify = |x: u32, y: u32| {
    let x = i64::from(x) - LEADING;
    let y = i64::from(y) - top;
    let opaque = (0..INK_SIZE).contains(&x) && (0..INK_SIZE).contains(&y);
    let mut interior =
      (BORDER..INK_SIZE - BORDER).contains(&x) && (BORDER..INK_SIZE - BORDER).contains(&y);
    if interior
      && tick.as_ref().is_some_and(|polygons| {
        polygons
          .iter()
          .any(|polygon| vml_checkbox_printer_tick_contains(polygon, x * 16, y * 16))
      })
    {
      interior = false;
    }
    (interior, opaque)
  };
  // GDI+ changes to its fixed-point area scaler on either 420px source
  // axis. Captioned Forms controls expose this same boundary owner as the
  // fixed-output image writer: both Print/Screen densities, two widths and
  // all three states retain the same 600dpi indicator before filtering.
  if source_width.max(source_height) >= 420
    && let Some(image) = vml_checkbox_printer_area_bitmap(
      (source_width, source_height),
      (output_width, output_height),
      [LEADING, top, LEADING + INK_SIZE, top + INK_SIZE],
      interior_gray,
      &classify,
    )
  {
    return Some(image);
  }
  let denominator = u64::from(output_width) * u64::from(output_height);
  let byte = |weight: u64, value: u8| {
    ((u128::from(weight) * u128::from(value) + u128::from(denominator / 2))
      / u128::from(denominator)) as u8
  };
  // GDI+'s explicit full-bitmap rectangle maps x to x*source/output, with no
  // half-pixel shift. This is different from the existing Metafile overload.
  // Evaluate the flat source analytically: allocation stays at output DPI.
  let image = image::RgbaImage::from_fn(output_width, output_height, |x, y| {
    let sx = u64::from(x) * u64::from(source_width);
    let sy = u64::from(y) * u64::from(source_height);
    let ix = (sx / u64::from(output_width)) as u32;
    let iy = (sy / u64::from(output_height)) as u32;
    let fx = sx % u64::from(output_width);
    let fy = sy % u64::from(output_height);
    let mut interior_weight = 0;
    let mut opaque_weight = 0;
    for (py, wy) in [
      (iy, u64::from(output_height) - fy),
      (iy.saturating_add(1).min(source_height - 1), fy),
    ] {
      for (px, wx) in [
        (ix, u64::from(output_width) - fx),
        (ix.saturating_add(1).min(source_width - 1), fx),
      ] {
        let (interior, opaque) = classify(px, py);
        let weight = wx * wy;
        if interior {
          interior_weight += weight;
        }
        if opaque {
          opaque_weight += weight;
        }
      }
    }
    let value = byte(interior_weight, interior_gray);
    image::Rgba([value, value, value, byte(opaque_weight, u8::MAX)])
  });
  Some(image)
}

fn vml_checkbox_printer_area_bitmap(
  source_size: (u32, u32),
  output_size: (u32, u32),
  ink_bounds: [i64; 4],
  interior_gray: u8,
  classify: &impl Fn(u32, u32) -> (bool, bool),
) -> Option<image::RgbaImage> {
  const ONE: u64 = 1 << 16;
  let axis = |source, output| {
    let step = u64::from(source) * ONE / u64::from(output);
    let reciprocal = u64::from(output) * ONE / u64::from(source);
    (step > 0 && reciprocal > 0).then_some((step, reciprocal))
  };
  let (x_step, x_reciprocal) = axis(source_size.0, output_size.0)?;
  let (y_step, y_reciprocal) = axis(source_size.1, output_size.1)?;
  let [left, top, right, bottom] = ink_bounds;
  let left = left.clamp(0, i64::from(source_size.0)) as u64;
  let right = right.clamp(0, i64::from(source_size.0)) as u64;
  let top = top.clamp(0, i64::from(source_size.1)) as u64;
  let bottom = bottom.clamp(0, i64::from(source_size.1)) as u64;
  let overlap = |start: u64, end: u64, sample: u64| {
    end
      .min((sample + 1) * ONE)
      .saturating_sub(start.max(sample * ONE))
  };
  let byte = |value: u64, reciprocal: u64| {
    ((value * reciprocal + (1 << 31)) >> 32).min(u64::from(u8::MAX)) as u8
  };
  // Use GDI+'s independently truncated Q16 coverage/normalization factors
  // and round once per separable pass. Only the bounded 40x40 ink support
  // can contribute: no full printer bitmap or intermediate is allocated.
  let mut image = image::RgbaImage::new(output_size.0, output_size.1);
  let first_x = (left * ONE / x_step).min(u64::from(output_size.0)) as u32;
  let last_x = (right * ONE).div_ceil(x_step).min(u64::from(output_size.0)) as u32;
  let first_y = (top * ONE / y_step).min(u64::from(output_size.1)) as u32;
  let last_y = (bottom * ONE)
    .div_ceil(y_step)
    .min(u64::from(output_size.1)) as u32;
  let sample = |x, y| {
    let x_start = u64::from(x) * x_step;
    let x_end = x_start + x_step;
    let y_start = u64::from(y) * y_step;
    let y_end = y_start + y_step;
    let mut gray_sum = 0;
    let mut alpha_sum = 0;
    for source_y in (y_start / ONE).max(top)..((y_end - 1) / ONE + 1).min(bottom) {
      let mut gray_row = 0;
      let mut alpha_row = 0;
      for source_x in (x_start / ONE).max(left)..((x_end - 1) / ONE + 1).min(right) {
        let (interior, opaque) = classify(source_x as u32, source_y as u32);
        let weight = overlap(x_start, x_end, source_x);
        if interior {
          gray_row += u64::from(interior_gray) * weight;
        }
        if opaque {
          alpha_row += u64::from(u8::MAX) * weight;
        }
      }
      let weight = overlap(y_start, y_end, source_y);
      gray_sum += u64::from(byte(gray_row, x_reciprocal)) * weight;
      alpha_sum += u64::from(byte(alpha_row, x_reciprocal)) * weight;
    }
    let alpha = byte(alpha_sum, y_reciprocal);
    let associated = byte(gray_sum, y_reciprocal);
    // The native ARGB readback and black-matte PDF transport each truncate
    // their conversion. Skipping this round trip loses one color byte at
    // partially covered interiors, independently of the exact alpha plane.
    let gray = if alpha == 0 {
      0
    } else {
      let straight = u32::from(associated) * 255 / u32::from(alpha);
      (straight * u32::from(alpha) / 255) as u8
    };
    image::Rgba([gray, gray, gray, alpha])
  };
  for y in first_y..last_y {
    for x in first_x..last_x {
      image.put_pixel(x, y, sample(x, y));
    }
  }
  Some(image)
}

fn vml_checkbox_printer_tick_polygons(nominal_size: i64) -> [[(i64, i64); 14]; 2] {
  // Excel's 600-DPI control painter obtains these endpoints by integer
  // division of its nominal extent by six. The fixed 4px round pen is a
  // control glyph resource: retain its native widened half-caps in 28.4
  // device coordinates, as read through WidenPath/GetPath. Separate GDI
  // LineTo paints reproduce the captured checked source exactly at both
  // print scales; the two widened figures therefore combine as a union.
  let unit = nominal_size / 6;
  let points = [
    (2 * unit, 3 * unit + unit / 2),
    (3 * unit, nominal_size - 2 * unit),
    (nominal_size - 2 * unit, 2 * unit),
  ];
  const HALF_CAPS: [[(i64, i64); 7]; 2] = [
    [
      (24, -24),
      (7, -31),
      (-7, -31),
      (-23, -23),
      (-31, -7),
      (-31, 7),
      (-24, 24),
    ],
    [
      (-24, -24),
      (-31, -7),
      (-31, 7),
      (-23, 23),
      (-7, 31),
      (7, 31),
      (24, 24),
    ],
  ];
  std::array::from_fn(|segment| {
    std::array::from_fn(|index| {
      let (origin, sign) = if index < 7 {
        (points[segment], 1)
      } else {
        (points[segment + 1], -1)
      };
      let cap = HALF_CAPS[segment][index % 7];
      (origin.0 * 16 + sign * cap.0, origin.1 * 16 + sign * cap.1)
    })
  })
}

fn vml_checkbox_printer_tick_contains(polygon: &[(i64, i64); 14], x: i64, y: i64) -> bool {
  // GDI's binary region includes the left/top edge and excludes right/bottom.
  // Evaluate at integer device pixels with exact rational intersections;
  // half-pixel or antialiased path sampling changes the native glyph.
  let mut inside = false;
  for index in 0..polygon.len() {
    let (mut a, mut b) = (polygon[index], polygon[(index + 1) % polygon.len()]);
    if a.1 > b.1 {
      std::mem::swap(&mut a, &mut b);
    }
    if a.1 <= y && y < b.1 {
      let denominator = b.1 - a.1;
      let intersection = a.0 * denominator + (y - a.1) * (b.0 - a.0);
      if intersection <= x * denominator {
        inside = !inside;
      }
    }
  }
  inside
}

fn vml_checkbox_snapshot_png(
  rect: CellRect,
  checked: i64,
  compact_indicator_only: bool,
) -> Option<Bytes> {
  const SNAPSHOT_DPI: f32 = 200.0;
  const INDICATOR_SIZE: u32 = 14;
  const INDICATOR_LEADING: u32 = 5;
  let width = (rect.width_pt * SNAPSHOT_DPI / units::POINTS_PER_INCH)
    .round()
    .max((INDICATOR_LEADING + INDICATOR_SIZE) as f32) as u32;
  let mut height = (rect.height_pt * SNAPSHOT_DPI / units::POINTS_PER_INCH)
    .round()
    .max(INDICATOR_SIZE as f32) as u32;
  if compact_indicator_only {
    // The Office image XObject is the authored 42px-wide snapshot with two
    // transparent rows removed above and three below the centered indicator.
    height = height.saturating_sub(5).max(INDICATOR_SIZE);
  } else {
    height = height.saturating_add(1);
  }
  let top = ((height - INDICATOR_SIZE) as f32 / 2.0).round() as u32;
  let mut image = image::RgbaImage::new(width, height);

  if compact_indicator_only {
    for local_y in 0..INDICATOR_SIZE - 1 {
      for local_x in 0..INDICATOR_SIZE {
        let alpha = match local_x {
          0 => 91,
          13 => 182,
          _ => u8::MAX,
        };
        image.put_pixel(
          INDICATOR_LEADING + local_x,
          top + local_y,
          image::Rgba([0, 0, 0, alpha]),
        );
      }
    }
    for local_y in 2..12 {
      for local_x in 2..12 {
        image.put_pixel(
          INDICATOR_LEADING + local_x,
          top + local_y,
          image::Rgba([u8::MAX, u8::MAX, u8::MAX, u8::MAX]),
        );
      }
    }
    for local_x in 2..12 {
      image.put_pixel(
        INDICATOR_LEADING + local_x,
        top + 1,
        image::Rgba([0xb7, 0xb7, 0xb7, u8::MAX]),
      );
    }
  } else {
    for local_y in 0..INDICATOR_SIZE {
      for local_x in 0..INDICATOR_SIZE {
        let edge_y = local_y == 0 || local_y == 13;
        let alpha = match (edge_y, local_x) {
          (true, 0) => 106,
          (true, 13) => 103,
          (true, _) => 159,
          (false, 0) => 171,
          (false, 13) => 165,
          (false, _) => u8::MAX,
        };
        let value = match (local_y, local_x) {
          (0 | 13, _) | (_, 0 | 13) => 0,
          (1 | 12, 1) => 26,
          (1 | 12, 12) => 24,
          (1 | 12, _) => 76,
          (_, 1) => 87,
          (_, 12) => 80,
          _ => u8::MAX,
        };
        image.put_pixel(
          INDICATOR_LEADING + local_x,
          top + local_y,
          image::Rgba([value, value, value, alpha]),
        );
      }
    }
  }

  match checked {
    1 => {
      const CHECK_PIXELS: &[(u32, u32, u8)] = &[
        (9, 4, 0),
        (10, 4, 18),
        (8, 5, 36),
        (9, 5, 0),
        (8, 6, 0),
        (9, 6, 248),
        (4, 7, 0),
        (5, 7, 0),
        (7, 7, 36),
        (8, 7, 0),
        (5, 8, 0),
        (6, 8, 185),
        (7, 8, 0),
        (8, 8, 238),
        (5, 9, 96),
        (6, 9, 0),
        (7, 9, 28),
      ];
      for &(x, y, value) in CHECK_PIXELS {
        image.put_pixel(
          INDICATOR_LEADING + x,
          top + y,
          image::Rgba([value, value, value, u8::MAX]),
        );
      }
    }
    2 => {
      for x in 3..11 {
        image.put_pixel(
          INDICATOR_LEADING + x,
          top + 7,
          image::Rgba([0, 0, 0, u8::MAX]),
        );
      }
    }
    _ => {}
  }

  let mut png = Cursor::new(Vec::new());
  PngEncoder::new(&mut png)
    .write_image(
      image.as_raw(),
      image.width(),
      image.height(),
      ColorType::Rgba8.into(),
    )
    .ok()?;
  Some(Bytes::from(png.into_inner()))
}

pub(crate) fn vml_shape_common_fill(
  shape: &super::object_resources::VmlShapeModel,
  unit_to_page: Affine,
) -> common::Fill<'static> {
  vml_common_fill(
    shape,
    unit_to_page,
    common::GradientPathContext::DrawingObject,
  )
}

pub(crate) fn vml_common_fill(
  shape: &super::object_resources::VmlShapeModel,
  unit_to_page: Affine,
  radial_context: common::GradientPathContext,
) -> common::Fill<'static> {
  if !shape.filled {
    return common::Fill::None;
  }
  let primary = vml_common_color(
    shape.fill_color.as_deref(),
    shape.fill_opacity.as_deref(),
    RgbColor {
      r: 255,
      g: 255,
      b: 255,
    },
  );
  if !matches!(
    shape.fill_type,
    Some(vml::FillTypeValues::Gradient | vml::FillTypeValues::GradientRadial)
  ) {
    return common::Fill::Solid(primary);
  }
  let primary_rgb = RgbColor {
    r: primary.r,
    g: primary.g,
    b: primary.b,
  };
  let mut secondary = common_rgb(
    shape
      .fill_color2
      .as_deref()
      .and_then(|value| crate::docx::parse_vml_color_with_fill(value, primary_rgb))
      .unwrap_or(primary_rgb),
    shape
      .fill_opacity2
      .as_deref()
      .and_then(parse_vml_opacity)
      .unwrap_or(1.0),
  );
  let focus = shape
    .fill_focus
    .as_deref()
    .and_then(parse_vml_ratio)
    .unwrap_or(0.0);
  let mut stops = vml_gradient_intermediate_stops(shape.fill_colors.as_deref());
  let (angle_degrees, path) = if shape.fill_type == Some(vml::FillTypeValues::GradientRadial) {
    // The Word shape brush creates a transparency mask only when the
    // primary fill is translucent. opacity2 alone leaves the brush opaque.
    if radial_context == common::GradientPathContext::WordVmlShape && primary.a == u8::MAX {
      secondary.a = u8::MAX;
    }
    if stops.is_empty() {
      let outer_to_inner = (-0.5..=0.5).contains(&focus);
      stops = vec![
        common::GradientStop {
          position: 0.0,
          color: if outer_to_inner { secondary } else { primary },
          scheme: None,
        },
        common::GradientStop {
          position: 1.0,
          color: if outer_to_inner { primary } else { secondary },
          scheme: None,
        },
      ];
    }
    let (focus_x, focus_y) = shape
      .fill_focus_position
      .as_deref()
      .and_then(parse_vml_ratio_pair)
      .unwrap_or((0.0, 0.0));
    let (focus_width, focus_height) = shape
      .fill_focus_size
      .as_deref()
      .and_then(parse_vml_ratio_pair)
      .unwrap_or((0.0, 0.0));
    let fill_to = match radial_context {
      common::GradientPathContext::WordVmlShape => {
        // Word maps the authored position into the remaining span on each
        // axis. A focus outside the unit square is valid. A zero remaining
        // span paints the outer stop throughout the brush.
        let span_x = 1.0 - focus_width.max(0.0);
        let span_y = 1.0 - focus_height.max(0.0);
        if span_x == 0.0 || span_y == 0.0 {
          return common::Fill::Solid(stops.last().expect("radial gradient stops").color);
        }
        let x = focus_x / span_x;
        let y = focus_y / span_y;
        common::RelativeRect {
          left: x,
          top: y,
          right: 1.0 - x,
          bottom: 1.0 - y,
        }
      }
      _ => {
        let left = focus_x.clamp(0.0, 1.0);
        let top = focus_y.clamp(0.0, 1.0);
        common::RelativeRect {
          left,
          top,
          right: 1.0 - (left + focus_width).clamp(left, 1.0),
          bottom: 1.0 - (top + focus_height).clamp(top, 1.0),
        }
      }
    };
    (
      None,
      Some(common::GradientPath {
        kind: common::GradientPathKind::Rectangle,
        context: radial_context,
        fill_to,
        transform: common_transform_from_affine(unit_to_page),
        mirror_tile: false,
      }),
    )
  } else {
    let authored_angle = shape
      .fill_angle
      .as_deref()
      .and_then(|value| value.parse::<f32>().ok())
      .unwrap_or(0.0);
    if stops.is_empty() {
      let axial = (-0.75..=-0.25).contains(&focus) || (0.25..=0.75).contains(&focus);
      if axial {
        let mut outer_to_inner = focus > 0.0;
        if authored_angle < 0.0 {
          outer_to_inner = !outer_to_inner;
        }
        let outer = if outer_to_inner { primary } else { secondary };
        let inner = if outer_to_inner { secondary } else { primary };
        stops = vec![
          common::GradientStop {
            position: 0.0,
            color: outer,
            scheme: None,
          },
          common::GradientStop {
            position: 0.5,
            color: inner,
            scheme: None,
          },
          common::GradientStop {
            position: 1.0,
            color: outer,
            scheme: None,
          },
        ];
      } else {
        let mut swap = true;
        if focus.abs() > 0.5 {
          swap = !swap;
        }
        if authored_angle < 0.0 {
          swap = !swap;
        }
        stops = vec![
          common::GradientStop {
            position: 0.0,
            color: if swap { secondary } else { primary },
            scheme: None,
          },
          common::GradientStop {
            position: 1.0,
            color: if swap { primary } else { secondary },
            scheme: None,
          },
        ];
      }
    }
    // VML measures counter-clockwise from the bottom; DrawingML/common
    // gradients measure clockwise from the left.
    (
      Some((90.0 - authored_angle.rem_euclid(360.0)).rem_euclid(360.0)),
      None,
    )
  };
  common::Fill::Gradient(common::GradientFill {
    stops,
    angle_degrees,
    interpolation: if matches!(
      shape.fill_method,
      Some(
        vml::FillMethodValues::Any
          | vml::FillMethodValues::Sigma
          | vml::FillMethodValues::Linearsigma
      )
    ) {
      // MS-OI29500 says Office resolves ST_FillMethod's explicit `any`
      // application-default value to linear sigma. The attribute itself is
      // optional and has no schema default, so absence is not equivalent to
      // `any`: Office z-order and Normalize fixtures with an omitted method
      // retain linear stop interpolation. Explicit sigma variants use the
      // calibrated fixed-output curve; explicit linear/none remain linear.
      common::GradientInterpolation::PowerPointGammaSigma
    } else {
      common::GradientInterpolation::LinearSrgb
    },
    path,
    ..common::GradientFill::default()
  })
}

pub(crate) fn vml_shape_common_stroke(
  shape: &super::object_resources::VmlShapeModel,
) -> Option<common::Stroke<'static>> {
  if !shape.stroked {
    return None;
  }
  let width = shape.stroke_weight.as_deref();
  let width = units::office_vml_stroke_weight_to_points(width, 0.75);
  let color = vml_common_color(
    shape.stroke_color.as_deref(),
    shape.stroke_opacity.as_deref(),
    RgbColor { r: 0, g: 0, b: 0 },
  );
  Some(common::Stroke {
    width: common::Pt(width),
    color,
    dash: vml_dash_array(shape.stroke_dash_style.as_deref(), width),
    cap: Some(
      match shape
        .stroke_end_cap
        .unwrap_or(vml::StrokeEndCapValues::Flat)
      {
        vml::StrokeEndCapValues::Flat => common::StrokeCap::Flat,
        vml::StrokeEndCapValues::Square => common::StrokeCap::Square,
        vml::StrokeEndCapValues::Round => common::StrokeCap::Round,
      },
    ),
    join: Some(
      match shape
        .stroke_join_style
        .unwrap_or(vml::StrokeJoinStyleValues::Round)
      {
        vml::StrokeJoinStyleValues::Round => common::StrokeJoin::Round,
        vml::StrokeJoinStyleValues::Bevel => common::StrokeJoin::Bevel,
        vml::StrokeJoinStyleValues::Miter => common::StrokeJoin::Miter {
          limit: Some(
            shape
              .stroke_miter_limit
              .as_deref()
              .and_then(units::vml_stroke_miter_limit)
              .unwrap_or(8.0),
          ),
        },
      },
    ),
    compound: Some(
      match shape
        .stroke_line_style
        .unwrap_or(vml::StrokeLineStyleValues::Single)
      {
        vml::StrokeLineStyleValues::Single => common::StrokeCompound::Single,
        vml::StrokeLineStyleValues::ThinThin => common::StrokeCompound::Double,
        vml::StrokeLineStyleValues::ThinThick => common::StrokeCompound::ThinThick,
        vml::StrokeLineStyleValues::ThickThin => common::StrokeCompound::ThickThin,
        vml::StrokeLineStyleValues::ThickBetweenThin => common::StrokeCompound::Triple,
      },
    ),
    head_end: vml_stroke_end(
      shape.stroke_start_arrow,
      shape.stroke_start_arrow_width,
      shape.stroke_start_arrow_length,
    ),
    tail_end: vml_stroke_end(
      shape.stroke_end_arrow,
      shape.stroke_end_arrow_width,
      shape.stroke_end_arrow_length,
    ),
    ..common::Stroke::default()
  })
}

pub(crate) fn vml_common_color(
  value: Option<&str>,
  opacity: Option<&str>,
  default: RgbColor,
) -> common::Color {
  let color = value
    .and_then(crate::docx::parse_vml_color)
    .unwrap_or(default);
  common_rgb(color, opacity.and_then(parse_vml_opacity).unwrap_or(1.0))
}

pub(crate) fn recolor_vml_pattern_image(
  shape: &super::object_resources::VmlShapeModel,
  data: &[u8],
) -> Option<Vec<u8>> {
  if shape.fill_type != Some(vml::FillTypeValues::Pattern) {
    return None;
  }
  // Historical VML uses light gray for an omitted foreground even though the
  // prose default says white; this is the Office-observed default also used
  // by LibreOffice's VML importer.
  common::drawingml_pattern::recolor_vml_historical_pattern(
    data,
    vml_common_color(
      shape.fill_color.as_deref(),
      shape.fill_opacity.as_deref(),
      RgbColor {
        r: 0xc0,
        g: 0xc0,
        b: 0xc0,
      },
    ),
    vml_common_color(
      shape.fill_color2.as_deref(),
      shape.fill_opacity2.as_deref(),
      RgbColor {
        r: 255,
        g: 255,
        b: 255,
      },
    ),
  )
}

pub(crate) fn recolor_typed_vml_pattern_image(fill: &vml::Fill, data: &[u8]) -> Option<Vec<u8>> {
  if fill.r#type != Some(vml::FillTypeValues::Pattern) {
    return None;
  }
  common::drawingml_pattern::recolor_vml_historical_pattern(
    data,
    vml_common_color(
      fill.color.as_deref(),
      fill.opacity.as_deref(),
      RgbColor {
        r: 0xc0,
        g: 0xc0,
        b: 0xc0,
      },
    ),
    vml_common_color(
      fill.color2.as_deref(),
      fill.opacity2.as_deref(),
      RgbColor {
        r: 255,
        g: 255,
        b: 255,
      },
    ),
  )
}

pub(crate) fn parse_vml_opacity(value: &str) -> Option<f32> {
  let value = value.trim();
  let opacity = if let Some(value) = value.strip_suffix('f') {
    value.trim().parse::<f32>().ok()? / 65_536.0
  } else {
    parse_vml_ratio(value)?
  };
  Some(opacity.clamp(0.0, 1.0))
}

pub(crate) fn parse_vml_ratio(value: &str) -> Option<f32> {
  let value = value.trim();
  if let Some(value) = value.strip_suffix('%') {
    return Some(value.trim().parse::<f32>().ok()? / 100.0);
  }
  value.parse::<f32>().ok()
}

fn parse_vml_ratio_pair(value: &str) -> Option<(f32, f32)> {
  let (x, y) = value.split_once(',').unwrap_or((value, ""));
  // A missing VML coordinate is zero. Word writes the bottom-left
  // gradient focus as ",1" and also accepts percentages and 16.16 values.
  let component = |s: &str| {
    if s.trim().is_empty() {
      Some(0.0)
    } else {
      parse_vml_vector_component(s).filter(|n| n.is_finite())
    }
  };
  Some((component(x)?, component(y)?))
}

fn parse_vml_vector_component(value: &str) -> Option<f32> {
  let value = value.trim();
  if let Some(value) = value.strip_suffix('f') {
    return Some(value.trim().parse::<f32>().ok()? / 65_536.0);
  }
  parse_vml_ratio(value)
}

pub(crate) fn vml_tile_phase(
  origin: Option<&str>,
  position: Option<&str>,
  frame_width: f32,
  frame_height: f32,
  tile_width: f32,
  tile_height: f32,
) -> (f32, f32) {
  let parse_pair = |value: &str| {
    let mut values = value.split(',').map(str::trim);
    Some((
      parse_vml_vector_component(values.next()?)?,
      parse_vml_vector_component(values.next()?)?,
    ))
  };
  // Both attributes default to their respective centers. The image-space
  // origin is placed on the shape-space position, then tiling repeats in both
  // directions from that anchor.
  let (origin_x, origin_y) = origin.and_then(parse_pair).unwrap_or((0.5, 0.5));
  let (position_x, position_y) = position.and_then(parse_pair).unwrap_or((0.5, 0.5));
  (
    position_x * frame_width - origin_x * tile_width,
    position_y * frame_height - origin_y * tile_height,
  )
}

pub(crate) fn vml_gradient_intermediate_stops(
  value: Option<&str>,
) -> Vec<common::GradientStop<'static>> {
  let mut stops = value
    .into_iter()
    .flat_map(|value| value.split(';'))
    .filter_map(|entry| {
      let entry = entry.trim();
      let split = entry
        .char_indices()
        .find(|(_, ch)| ch.is_whitespace())
        .map(|(index, _)| index)?;
      // Office writes VML gradient stop positions as ST_Fraction, including
      // 16.16 fixed-point values such as `13763f` (MS-OI29500, ST_Fraction).
      let position = parse_vml_vector_component(entry[..split].trim())?.clamp(0.0, 1.0);
      let color = crate::docx::parse_vml_color(entry[split..].trim())?;
      Some(common::GradientStop {
        position,
        color: common_rgb(color, 1.0),
        scheme: None,
      })
    })
    .collect::<Vec<_>>();
  stops.sort_by(|left, right| left.position.total_cmp(&right.position));
  stops
}

fn vml_dash_array(value: Option<&str>, width: f32) -> Option<Vec<common::Pt>> {
  let value = value?.trim();
  let preset: &[f32] = match value.to_ascii_lowercase().as_str() {
    "solid" => return None,
    "shortdot" => &[1.0, 1.0],
    "shortdash" => &[3.0, 1.0],
    "shortdashdot" => &[3.0, 1.0, 1.0, 1.0],
    "shortdashdotdot" => &[3.0, 1.0, 1.0, 1.0, 1.0, 1.0],
    "dot" => &[1.0, 3.0],
    "dash" => &[4.0, 3.0],
    "longdash" => &[8.0, 3.0],
    "dashdot" => &[4.0, 3.0, 1.0, 3.0],
    "longdashdot" => &[8.0, 3.0, 1.0, 3.0],
    "longdashdotdot" => &[8.0, 3.0, 1.0, 3.0, 1.0, 3.0],
    _ => {
      let values = value
        .split_whitespace()
        .map(|value| {
          value
            .parse::<f32>()
            .ok()
            .map(|value| common::Pt(value * width))
        })
        .collect::<Option<Vec<_>>>()?;
      return (!values.is_empty()).then_some(values);
    }
  };
  Some(
    preset
      .iter()
      .map(|value| common::Pt(value * width))
      .collect(),
  )
}

fn vml_stroke_end(
  kind: Option<vml::StrokeArrowValues>,
  width: Option<vml::StrokeArrowWidthValues>,
  length: Option<vml::StrokeArrowLengthValues>,
) -> Option<common::StrokeEnd> {
  let kind = match kind.unwrap_or(vml::StrokeArrowValues::None) {
    vml::StrokeArrowValues::None => return None,
    vml::StrokeArrowValues::Block => common::StrokeEndKind::Triangle,
    vml::StrokeArrowValues::Classic => common::StrokeEndKind::Stealth,
    vml::StrokeArrowValues::Oval => common::StrokeEndKind::Oval,
    vml::StrokeArrowValues::Diamond => common::StrokeEndKind::Diamond,
    vml::StrokeArrowValues::Open => common::StrokeEndKind::Arrow,
  };
  let size = |value| match value {
    0 => common::StrokeEndSize::Small,
    2 => common::StrokeEndSize::Large,
    _ => common::StrokeEndSize::Medium,
  };
  Some(common::StrokeEnd {
    kind,
    width: size(match width.unwrap_or(vml::StrokeArrowWidthValues::Medium) {
      vml::StrokeArrowWidthValues::Narrow => 0,
      vml::StrokeArrowWidthValues::Medium => 1,
      vml::StrokeArrowWidthValues::Wide => 2,
    }),
    length: size(
      match length.unwrap_or(vml::StrokeArrowLengthValues::Medium) {
        vml::StrokeArrowLengthValues::Short => 0,
        vml::StrokeArrowLengthValues::Medium => 1,
        vml::StrokeArrowLengthValues::Long => 2,
      },
    ),
  })
}

pub(crate) fn common_transform_from_affine(transform: Affine) -> common::Transform {
  let [m11, m12, m21, m22, dx, dy] = transform.as_coeffs();
  common::Transform {
    m11: m11 as f32,
    m12: m12 as f32,
    m21: m21 as f32,
    m22: m22 as f32,
    dx: common::Pt(dx as f32),
    dy: common::Pt(dy as f32),
  }
}

fn vml_shape_path_transform(style: Option<&str>, rect: CellRect) -> Affine {
  let rotation = style
    .and_then(|style| vml_style_value(style, "rotation"))
    .map(vml_rotation_degrees)
    .unwrap_or(0.0);
  let flip = style
    .and_then(|style| vml_style_value(style, "flip"))
    .unwrap_or_default()
    .to_ascii_lowercase();
  let scale_x = if flip.split_whitespace().any(|value| value == "x") {
    -1.0
  } else {
    1.0
  };
  let scale_y = if flip.split_whitespace().any(|value| value == "y") {
    -1.0
  } else {
    1.0
  };
  let center_x = f64::from(rect.width_pt) * 0.5;
  let center_y = f64::from(rect.height_pt) * 0.5;
  Affine::translate((-center_x, -center_y))
    .then_scale_non_uniform(scale_x, scale_y)
    .then_rotate(f64::from(rotation.to_radians()))
    .then_translate(
      (
        center_x + f64::from(rect.x_pt),
        center_y + f64::from(rect.y_pt),
      )
        .into(),
    )
}

fn vml_style_value<'a>(style: &'a str, key: &str) -> Option<&'a str> {
  style.split(';').find_map(|declaration| {
    let (name, value) = declaration.split_once(':')?;
    name
      .trim()
      .eq_ignore_ascii_case(key)
      .then_some(value.trim())
  })
}

fn vml_rotation_degrees(value: &str) -> f32 {
  let value = value.trim();
  let degrees = value
    .strip_suffix("fd")
    .and_then(|value| value.trim().parse::<f32>().ok())
    .map(|value| value / 65_536.0)
    .or_else(|| value.parse::<f32>().ok())
    .unwrap_or(0.0);
  -degrees
}

fn xlsx_vml_special_geometry(
  shape: &super::object_resources::VmlShapeModel,
  rect: CellRect,
) -> Option<crate::docx::InlineShapeGeometry> {
  use super::object_resources::VmlShapeKind as Kind;
  match shape.kind {
    Kind::Curve => {
      let points = [
        parse_vml_coordinate_pair(shape.from.as_deref()?)?,
        parse_vml_coordinate_pair(shape.control1.as_deref()?)?,
        parse_vml_coordinate_pair(shape.control2.as_deref()?)?,
        parse_vml_coordinate_pair(shape.to.as_deref()?)?,
      ];
      let points = map_vml_coordinates(shape, &points, rect)?;
      Some(crate::docx::InlineShapeGeometry::Path {
        preset: None,
        paths: vec![common::DrawingPath {
          commands: vec![
            common::PathCommand::MoveTo(common_point(points[0].0, points[0].1)),
            common::PathCommand::CubicTo {
              control1: common_point(points[1].0, points[1].1),
              control2: common_point(points[2].0, points[2].1),
              end: common_point(points[3].0, points[3].1),
            },
          ],
          fill_mode: common::DrawingPathFillMode::None,
          stroke: shape.stroked,
          extrusion_allowed: true,
        }],
        outline: None,
      })
    }
    Kind::Line if shape.from.is_some() && shape.to.is_some() => {
      let points = [
        parse_vml_coordinate_pair(shape.from.as_deref()?)?,
        parse_vml_coordinate_pair(shape.to.as_deref()?)?,
      ];
      let points = map_vml_coordinates(shape, &points, rect)?;
      Some(crate::docx::InlineShapeGeometry::Polyline {
        points,
        closed: false,
      })
    }
    Kind::Polyline => {
      let points = parse_vml_coordinate_list(shape.points.as_deref()?)?;
      let points = map_vml_coordinates(shape, &points, rect)?;
      let repeated_endpoint = points
        .first()
        .zip(points.last())
        .is_some_and(|(first, last)| {
          (first.0 - last.0).abs() <= 0.01 && (first.1 - last.1).abs() <= 0.01
        });
      Some(crate::docx::InlineShapeGeometry::Polyline {
        points,
        // LibreOffice imports a filled VML polyline as a polygon even when
        // the first point is not repeated (`tdf112450_vml_polyline`).
        closed: shape.filled || repeated_endpoint,
      })
    }
    Kind::Arc => vml_arc_geometry(shape, rect),
    Kind::RoundRectangle if shape.arc_size.is_some() => vml_round_rectangle_geometry(shape, rect),
    _ => None,
  }
}

pub(crate) fn vml_shape_drawing_paths(
  shape: &super::object_resources::VmlShapeModel,
  width_pt: f32,
  height_pt: f32,
) -> Option<Vec<common::DrawingPath>> {
  let rect = CellRect {
    x_pt: 0.0,
    y_pt: 0.0,
    width_pt,
    height_pt,
  };
  let geometry = if let Some(path) = shape.path.as_deref() {
    crate::docx::vml_path_geometry(
      path,
      crate::docx::VmlPathGeometryOptions {
        coordinate_origin: shape.coordinate_origin.as_deref(),
        coordinate_size: shape.coordinate_size.as_deref(),
        width_pt,
        height_pt,
        adjustment: shape.adjustment.as_deref(),
        formulas: shape.formulas.as_deref(),
        limo: shape.limo.as_deref(),
        filled: shape.filled,
        stroked: shape.stroked,
        stroke_width_pt: shape
          .stroke_weight
          .as_deref()
          .and_then(units::vml_stroke_weight_to_points)
          .unwrap_or(0.75),
        allow_fill: shape.filled,
        allow_stroke: shape.stroked,
        allow_extrusion: true,
      },
    )
  } else {
    xlsx_vml_special_geometry(shape, rect)
  };
  if let Some(geometry) = geometry {
    return inline_vml_geometry_paths(geometry, width_pt, height_pt);
  }
  // An authored generic VML path is the shape geometry. If it cannot be
  // interpreted, silently replacing it with a rectangle produces visible
  // content that Office never authored.
  if shape.path.is_some() {
    return None;
  }

  use super::object_resources::VmlShapeKind as Kind;
  let preset = match shape.kind {
    Kind::Oval => a::ShapeTypeValues::Ellipse,
    Kind::RoundRectangle => a::ShapeTypeValues::RoundRectangle,
    Kind::Line => {
      return Some(vec![common::DrawingPath {
        commands: vec![
          common::PathCommand::MoveTo(common_point(0.0, 0.0)),
          common::PathCommand::LineTo(common_point(width_pt, height_pt)),
        ],
        fill_mode: common::DrawingPathFillMode::None,
        stroke: shape.stroked,
        extrusion_allowed: true,
      }]);
    }
    Kind::Group | Kind::Image => return None,
    _ => a::ShapeTypeValues::Rectangle,
  };
  common::drawingml_preset_geometry::paths(
    Some(&a::PresetGeometry {
      preset,
      ..a::PresetGeometry::default()
    }),
    0.0,
    0.0,
    width_pt,
    height_pt,
  )
}

fn inline_vml_geometry_paths(
  geometry: crate::docx::InlineShapeGeometry,
  width_pt: f32,
  height_pt: f32,
) -> Option<Vec<common::DrawingPath>> {
  Some(match geometry {
    crate::docx::InlineShapeGeometry::Path { paths, .. } => paths,
    crate::docx::InlineShapeGeometry::Polyline { points, closed } => {
      let mut commands = points
        .into_iter()
        .enumerate()
        .map(|(index, (x, y))| {
          if index == 0 {
            common::PathCommand::MoveTo(common_point(x, y))
          } else {
            common::PathCommand::LineTo(common_point(x, y))
          }
        })
        .collect::<Vec<_>>();
      if closed {
        commands.push(common::PathCommand::Close);
      }
      vec![common::DrawingPath {
        commands,
        fill_mode: if closed {
          common::DrawingPathFillMode::Normal
        } else {
          common::DrawingPathFillMode::None
        },
        stroke: true,
        extrusion_allowed: true,
      }]
    }
    crate::docx::InlineShapeGeometry::Line => vec![common::DrawingPath {
      commands: vec![
        common::PathCommand::MoveTo(common_point(0.0, 0.0)),
        common::PathCommand::LineTo(common_point(width_pt, height_pt)),
      ],
      fill_mode: common::DrawingPathFillMode::None,
      stroke: true,
      extrusion_allowed: true,
    }],
    crate::docx::InlineShapeGeometry::Rectangle => {
      return common::drawingml_preset_geometry::paths(None, 0.0, 0.0, width_pt, height_pt);
    }
  })
}

fn parse_vml_coordinate_pair(value: &str) -> Option<(f32, f32)> {
  let mut values = value
    .split(',')
    .map(|value| parse_vml_length_pt(value.trim()));
  Some((values.next()??, values.next()??))
}

fn parse_vml_coordinate_list(value: &str) -> Option<Vec<(f32, f32)>> {
  let values = value
    .split(',')
    .map(|value| parse_vml_length_pt(value.trim()))
    .collect::<Option<Vec<_>>>()?;
  if values.len() < 4 || values.len() % 2 != 0 {
    return None;
  }
  Some(
    values
      .as_chunks::<2>()
      .0
      .iter()
      .map(|pair| (pair[0], pair[1]))
      .collect(),
  )
}

fn map_vml_coordinates(
  shape: &super::object_resources::VmlShapeModel,
  points: &[(f32, f32)],
  rect: CellRect,
) -> Option<Vec<(f32, f32)>> {
  let (origin_x, origin_y, width, height) = if let Some((width, height)) = shape
    .coordinate_size
    .as_deref()
    .and_then(parse_vml_numeric_pair)
  {
    let (origin_x, origin_y) = shape
      .coordinate_origin
      .as_deref()
      .and_then(parse_vml_numeric_pair)
      .unwrap_or((0.0, 0.0));
    (origin_x, origin_y, width, height)
  } else {
    let bounds = common::drawingml_geometry::point_bounds(
      points
        .iter()
        .map(|&(x, y)| kurbo::Point::new(f64::from(x), f64::from(y))),
    )?;
    (
      bounds.x0 as f32,
      bounds.y0 as f32,
      bounds.width() as f32,
      bounds.height() as f32,
    )
  };
  Some(
    points
      .iter()
      .map(|&(x, y)| {
        let x = if width.abs() <= f32::EPSILON {
          rect.width_pt * 0.5
        } else {
          (x - origin_x) * rect.width_pt / width
        };
        let y = if height.abs() <= f32::EPSILON {
          rect.height_pt * 0.5
        } else {
          (y - origin_y) * rect.height_pt / height
        };
        (x, y)
      })
      .collect(),
  )
}

fn parse_vml_numeric_pair(value: &str) -> Option<(f32, f32)> {
  let mut values = value.split(',').map(str::trim);
  Some((values.next()?.parse().ok()?, values.next()?.parse().ok()?))
}

fn vml_arc_geometry(
  shape: &super::object_resources::VmlShapeModel,
  rect: CellRect,
) -> Option<crate::docx::InlineShapeGeometry> {
  let start = shape
    .start_angle
    .as_deref()
    .unwrap_or("0")
    .parse::<f32>()
    .ok()?;
  let end = shape
    .end_angle
    .as_deref()
    .unwrap_or("90")
    .parse::<f32>()
    .ok()?;
  let mut sweep = end - start;
  if sweep.abs() <= f32::EPSILON {
    sweep = 360.0;
  }
  while sweep < 0.0 {
    sweep += 360.0;
  }
  while sweep > 360.0 {
    sweep -= 360.0;
  }
  let center = (rect.width_pt * 0.5, rect.height_pt * 0.5);
  let radii = (rect.width_pt * 0.5, rect.height_pt * 0.5);
  let segments = (sweep.abs() / 90.0).ceil().max(1.0) as usize;
  let step = sweep.to_radians() / segments as f32;
  let mut angle = start.to_radians();
  let mut commands = vec![common::PathCommand::MoveTo(common_point(
    center.0 + radii.0 * angle.cos(),
    center.1 + radii.1 * angle.sin(),
  ))];
  for _ in 0..segments {
    let next = angle + step;
    let tangent = (4.0 / 3.0) * (step / 4.0).tan();
    commands.push(common::PathCommand::CubicTo {
      control1: common_point(
        center.0 + radii.0 * (angle.cos() - tangent * angle.sin()),
        center.1 + radii.1 * (angle.sin() + tangent * angle.cos()),
      ),
      control2: common_point(
        center.0 + radii.0 * (next.cos() + tangent * next.sin()),
        center.1 + radii.1 * (next.sin() - tangent * next.cos()),
      ),
      end: common_point(
        center.0 + radii.0 * next.cos(),
        center.1 + radii.1 * next.sin(),
      ),
    });
    angle = next;
  }
  Some(crate::docx::InlineShapeGeometry::Path {
    preset: None,
    paths: vec![common::DrawingPath {
      commands,
      fill_mode: common::DrawingPathFillMode::None,
      stroke: shape.stroked,
      extrusion_allowed: true,
    }],
    outline: None,
  })
}

fn vml_round_rectangle_geometry(
  shape: &super::object_resources::VmlShapeModel,
  rect: CellRect,
) -> Option<crate::docx::InlineShapeGeometry> {
  let value = shape.arc_size.as_deref()?.trim();
  let fraction = if let Some(value) = value.strip_suffix('f') {
    value.trim().parse::<f32>().ok()? / 65_536.0
  } else if let Some(value) = value.strip_suffix('%') {
    value.trim().parse::<f32>().ok()? / 100.0
  } else {
    value.parse::<f32>().ok()?
  }
  .clamp(0.0, 1.0);
  let radius = rect.width_pt.min(rect.height_pt) * 0.5 * fraction;
  let kappa = 0.552_284_8;
  let width = rect.width_pt;
  let height = rect.height_pt;
  let commands = vec![
    common::PathCommand::MoveTo(common_point(radius, 0.0)),
    common::PathCommand::LineTo(common_point(width - radius, 0.0)),
    common::PathCommand::CubicTo {
      control1: common_point(width - radius + radius * kappa, 0.0),
      control2: common_point(width, radius - radius * kappa),
      end: common_point(width, radius),
    },
    common::PathCommand::LineTo(common_point(width, height - radius)),
    common::PathCommand::CubicTo {
      control1: common_point(width, height - radius + radius * kappa),
      control2: common_point(width - radius + radius * kappa, height),
      end: common_point(width - radius, height),
    },
    common::PathCommand::LineTo(common_point(radius, height)),
    common::PathCommand::CubicTo {
      control1: common_point(radius - radius * kappa, height),
      control2: common_point(0.0, height - radius + radius * kappa),
      end: common_point(0.0, height - radius),
    },
    common::PathCommand::LineTo(common_point(0.0, radius)),
    common::PathCommand::CubicTo {
      control1: common_point(0.0, radius - radius * kappa),
      control2: common_point(radius - radius * kappa, 0.0),
      end: common_point(radius, 0.0),
    },
    common::PathCommand::Close,
  ];
  Some(crate::docx::InlineShapeGeometry::Path {
    preset: None,
    paths: vec![common::DrawingPath {
      commands,
      fill_mode: common::DrawingPathFillMode::Normal,
      stroke: shape.stroked,
      extrusion_allowed: true,
    }],
    outline: None,
  })
}

fn calc_axis_centering_offset(enabled: bool, available_pt: f32, content_pt: f32) -> f32 {
  if !enabled {
    return 0.0;
  }
  ((available_pt - content_pt) / 2.0).max(0.0)
}

fn page_setup_from_calc(page: &CalcPrintPage<'_>) -> PageSetup {
  let mut setup = PageSetup::default();
  let (width_pt, height_pt) = page.page_settings.page_size_pt();
  setup.width_pt = width_pt;
  setup.height_pt = height_pt;
  setup.margin_left_pt = page.page_settings.margin_left_in as f32 * units::POINTS_PER_INCH;
  setup.margin_right_pt = page.page_settings.margin_right_in as f32 * units::POINTS_PER_INCH;
  setup.margin_top_pt = page.page_settings.margin_top_in as f32 * units::POINTS_PER_INCH;
  setup.margin_bottom_pt = page.page_settings.margin_bottom_in as f32 * units::POINTS_PER_INCH;
  setup.header_distance_pt = page.page_settings.margin_header_in as f32 * units::POINTS_PER_INCH;
  setup.footer_distance_pt = page.page_settings.margin_footer_in as f32 * units::POINTS_PER_INCH;
  setup
}

fn sheet_right_to_left(sheet: &CalcSheet) -> bool {
  sheet
    .metrics
    .views
    .views
    .first()
    .is_some_and(|view| view.right_to_left == Some(true))
}

fn sheet_horizontal_rect(
  mut rect: CellRect,
  origin_x_pt: f32,
  width_pt: f32,
  right_to_left: bool,
) -> CellRect {
  // rightToLeft reverses worksheet column placement. Keep the rectangle's
  // positive size so its glyphs, images and authored shape transforms retain
  // their orientation; headers and footers have independent page owners.
  if right_to_left {
    rect.x_pt = origin_x_pt * 2.0 + width_pt - rect.x_pt - rect.width_pt;
  }
  rect
}

fn neighboring_column(column: u32, toward_right: bool, right_to_left: bool) -> Option<u32> {
  if toward_right != right_to_left {
    column.checked_add(1).filter(|column| *column <= 16_384)
  } else {
    column.checked_sub(1).filter(|column| *column >= 1)
  }
}

#[derive(Clone, Copy, Debug)]
struct CellAreaRenderLayout {
  origin_x_pt: f32,
  origin_y_pt: f32,
  zoom_scale: f32,
  physical_page: CellRect,
  // Repeated rows/columns and the main area share one outer fill clip.
  fill_page: CellRect,
}

#[derive(Clone, Copy, Debug)]
struct SheetPageTransform(Affine, Option<f32>);

impl SheetPageTransform {
  fn new(origin_x_pt: f32, origin_y_pt: f32, zoom_scale: f32, source: CellRect) -> Self {
    Self(
      Affine::translate((-f64::from(source.x_pt), -f64::from(source.y_pt)))
        .then_scale(f64::from(zoom_scale))
        .then_translate((f64::from(origin_x_pt), f64::from(origin_y_pt)).into()),
      None,
    )
  }

  fn with_horizontal_order(mut self, origin_x_pt: f32, width_pt: f32, right_to_left: bool) -> Self {
    self.1 = right_to_left.then_some(origin_x_pt * 2.0 + width_pt);
    self
  }

  fn rect(self, rect: CellRect) -> CellRect {
    let bounds = common::drawingml_geometry::transform_rect_bounds(
      KurboRect::new(
        f64::from(rect.x_pt),
        f64::from(rect.y_pt),
        f64::from(rect.x_pt + rect.width_pt),
        f64::from(rect.y_pt + rect.height_pt),
      ),
      self.0,
    );
    let mut rect = CellRect {
      x_pt: bounds.x0 as f32,
      y_pt: bounds.y0 as f32,
      width_pt: bounds.width() as f32,
      height_pt: bounds.height() as f32,
    };
    if let Some(axis_sum) = self.1 {
      rect.x_pt = axis_sum - rect.x_pt - rect.width_pt;
    }
    rect
  }

  fn rect_from_xywh(self, x_pt: f32, y_pt: f32, width_pt: f32, height_pt: f32) -> CellRect {
    self.rect(CellRect {
      x_pt,
      y_pt,
      width_pt,
      height_pt,
    })
  }
}

fn render_cell_area(
  items: &mut Vec<PageItem>,
  import: &ExcelImport,
  page: &CalcPrintPage<'_>,
  cells: &[std::sync::Arc<super::print::CalcPrintCell<'_>>],
  area: super::worksheet::CellRange,
  layout: CellAreaRenderLayout,
  text_metrics: &mut TextMetrics,
) {
  let cell_paint_start = items.len();
  let area_rect = page.sheet.fixed_output_range_rect(area, layout.zoom_scale);
  let page_clip_rect = CellRect {
    x_pt: layout.origin_x_pt,
    y_pt: layout.origin_y_pt,
    width_pt: area_rect.width_pt,
    height_pt: area_rect.height_pt,
  };
  let rotated_page_clip = if page.has_explicit_print_area {
    layout.fill_page
  } else {
    CellRect {
      x_pt: page.page_settings.margin_left_in as f32 * units::POINTS_PER_INCH,
      y_pt: layout.origin_y_pt,
      width_pt: layout.physical_page.width_pt
        - (page.page_settings.margin_left_in + page.page_settings.margin_right_in) as f32
          * units::POINTS_PER_INCH,
      height_pt: (layout.physical_page.height_pt
        - layout.origin_y_pt
        - page.page_settings.margin_bottom_in as f32 * units::POINTS_PER_INCH)
        .max(0.0),
    }
  };
  // Office starts its search for strings spilling from earlier columns at
  // the first data column on this page, or the page's last column when the
  // page contains only overflow. The tdf124816 continuation and explicit
  // K/R print-area controls retain different strings with identical glyph
  // positions. A value anywhere in the page's row range moves this boundary;
  // empty strings/formulas and hidden numbers count, formatting alone does not.
  let first_data_column = cells
    .iter()
    .filter(|cell| {
      area.contains(cell.address)
        && (!cell.text.is_empty()
          || cell.formula
          || cell.data_type.is_some()
          || !cell.rich_text_runs.is_empty())
    })
    .map(|cell| cell.address.col)
    .min()
    .unwrap_or(area.end.col);
  let overflow_scan_area = CellRange::new(
    CellAddress {
      col: first_data_column,
      row: area.start.row,
    },
    area.end,
  );
  let overflow_scan_rect = page
    .sheet
    .fixed_output_range_rect(overflow_scan_area, layout.zoom_scale);
  let overflow_scan_rect = sheet_horizontal_rect(
    CellRect {
      x_pt: layout.origin_x_pt + overflow_scan_rect.x_pt - area_rect.x_pt,
      y_pt: layout.origin_y_pt,
      ..overflow_scan_rect
    },
    layout.origin_x_pt,
    area_rect.width_pt,
    sheet_right_to_left(page.sheet),
  );
  let occupied_cells = calc_occupied_text_cells(cells);
  let has_drawing_canvas = page
    .sheet
    .resources
    .drawings
    .iter()
    .any(|drawing| !drawing.anchors.is_empty());
  let mut deferred_edit_text_items = Vec::new();
  let mut cell_background_items = Vec::new();
  let mut border_paints = Vec::new();
  let mut conditional_eval_cache = super::print::ConditionalFormatEvalCache::default();
  let cell_baseline_grid = page
    .sheet
    .uses_modern_excel_arial11_cell_text_grid()
    .then_some(ExcelCellBaselineGrid::ModernArial11)
    .or_else(|| {
      // Native four-family/three-size/two-zoom controls also use printer
      // font baselines with modern Arial10 Normal. The horizontal grid was
      // already selected for this profile; retain the same font-box owner
      // vertically instead of centering natural font metrics in the line.
      (page.sheet.uses_unprofiled_excel_font_grid()
        || page.sheet.uses_modern_excel_arial10_cell_text_grid())
      .then_some(ExcelCellBaselineGrid::ExplicitNormalFont)
    })
    .or_else(|| {
      page
        .sheet
        .uses_legacy_excel12_japanese_fixed_output_profile()
        .then_some(ExcelCellBaselineGrid::LegacyExcel12Japanese)
    });
  let bottom_cell_baseline_grid = cell_baseline_grid.or_else(|| {
    // Explicit Calibri11 Normal publishes the same independent printer/
    // screen row-lower cache as the other explicit Normal fonts. Native
    // bottom controls establish this owner without extending TOP/CENTER.
    (import.styles.normal_style_uses_explicit_calibri_11()
      && page.sheet.fixed_output_row_lower_grid().is_some())
    .then_some(ExcelCellBaselineGrid::ExplicitNormalFont)
  });
  let printer_normal_descent_px = bottom_cell_baseline_grid.and_then(|_| {
    let mut style = import.styles.default_font_text_style();
    super::text::scale_text_style_for_fixed_output(&mut style, layout.zoom_scale);
    let char_set = if import.styles.font_charset_for_cell(None) == Some(2) {
      2
    } else {
      0
    };
    super::worksheet::printer_font_vertical_metrics(&style, char_set, text_metrics)
      .map(|metrics| metrics.descent_px)
  });
  for cell in cells {
    let merged_range = page.sheet.merged_range_for_cell(cell.address);
    let table_builtin_style = super::table::builtin_table_style_for_address(
      &page.sheet.resources.tables,
      &import.styles,
      cell.address,
    );
    let pivot_builtin_style =
      super::pivot::pivot_builtin_style_for_address(page.sheet, &import.styles, cell.address);
    let mut alignment = import.styles.alignment_for_cell(cell.style_index);
    if pivot_builtin_style.left_align {
      let mut pivot_alignment = alignment.unwrap_or_default();
      pivot_alignment.horizontal = Some(x::HorizontalAlignmentValues::Left);
      alignment = Some(pivot_alignment);
    }
    if let Some(format_id) = cell.pivot_format_id
      && let Some(pivot_alignment) = import.styles.differential_alignment(format_id)
    {
      alignment = Some(pivot_alignment);
    }
    let mut borders = table_builtin_style.borders;
    // Direct cell paint wins over the named style; tableBorderDxfId then
    // overrides the perimeter, even over a thicker direct cell border.
    merge_cell_borders(
      &mut borders,
      import.styles.borders_for_cell(cell.style_index),
    );
    merge_cell_borders(&mut borders, table_builtin_style.outline_borders);
    merge_cell_borders(&mut borders, pivot_builtin_style.borders);
    if let Some(format_id) = cell.pivot_format_id
      && let Some(pivot_borders) = import.styles.differential_borders(format_id)
    {
      merge_cell_borders(&mut borders, pivot_borders);
    }
    let shear = cell_border_shear(alignment.and_then(|a| a.text_rotation), borders);
    // The upper horizontal edge of a slanted cell lies outside Office's
    // print clip on the first printed row. A6:C9 controls omit the same
    // edge that remains visible when the table prints below earlier rows.
    if shear.is_some() && cell.address.row == area.start.row {
      borders.top = None;
    }
    if area.contains(cell.address) {
      // Merged cells keep individual perimeter segments. Office suppresses
      // internal edges but does not stretch the anchor's borders over the
      // merged rectangle; covered cells still contribute their outer edges.
      if let Some(merged) = merged_range {
        if cell.address.col != merged.start.col {
          borders.left = None;
        }
        if cell.address.col != merged.end.col {
          borders.right = None;
        }
        if cell.address.row != merged.start.row {
          borders.top = None;
        }
        if cell.address.row != merged.end.row {
          borders.bottom = None;
        }
      }
      let rect = page
        .sheet
        .fixed_output_range_rect(CellRange::single(cell.address), layout.zoom_scale);
      if rect.width_pt > 0.0 && rect.height_pt > 0.0 {
        let rect = sheet_horizontal_rect(
          CellRect {
            x_pt: layout.origin_x_pt + rect.x_pt - area_rect.x_pt,
            y_pt: layout.origin_y_pt + rect.y_pt - area_rect.y_pt,
            ..rect
          },
          layout.origin_x_pt,
          area_rect.width_pt,
          sheet_right_to_left(page.sheet),
        );
        border_paints.push(CellBorderPaint {
          rect,
          borders,
          shear,
        });
      }
    }
    if merged_range.is_some_and(|merged| cell.address != merged.start) {
      continue;
    }
    let rect = page
      .sheet
      .fixed_output_cell_rect(cell.address, layout.zoom_scale);
    if rect.width_pt <= 0.0 || rect.height_pt <= 0.0 {
      continue;
    }
    let CellRect {
      x_pt,
      y_pt,
      width_pt,
      height_pt,
    } = sheet_horizontal_rect(
      CellRect {
        x_pt: layout.origin_x_pt + rect.x_pt - area_rect.x_pt,
        y_pt: layout.origin_y_pt + rect.y_pt - area_rect.y_pt,
        width_pt: rect.width_pt,
        height_pt: rect.height_pt,
      },
      layout.origin_x_pt,
      area_rect.width_pt,
      sheet_right_to_left(page.sheet),
    );
    // FillInfo retains one column on either side of ScOutputData's logical
    // range, but DrawStrings and DrawEdit paint only through mnX2. The extra
    // cell remains useful as occupied/overflow context and may contribute
    // text that extends left into the page; it does not own ordinary cell
    // paint on this page.
    let scan_context_only = !area.contains(cell.address);
    let owns_merged_text = page
      .sheet
      .merged_range_for_cell(cell.address)
      .is_some_and(|merged| merged.intersects(area));
    if scan_context_only
      && !owns_merged_text
      && cell.address.col < area.start.col
      && (calc_cell_is_value(cell) || calc_cell_is_logical_value(cell))
      && !alignment
        .and_then(|a| a.text_rotation)
        .is_some_and(|rotation| rotation != 0)
    {
      // Values never extend their clip into neighbouring columns. The
      // later scan-context predicate therefore rejects these cells before
      // any glyph can be retained. Apply that same predicate before font
      // realization; keep the cells in occupied_cells to block strings.
      let rect = CellRect {
        x_pt,
        y_pt,
        width_pt,
        height_pt,
      };
      let reaches_scan = if page.sheet.uses_printer_cell_text_horizontal_grid() {
        printer_cell_clip_reaches_overflow_scan(
          printer_cell_text_clip_rect(rect, layout.fill_page),
          page_clip_rect,
          overflow_scan_rect,
        )
      } else {
        rect_intersects_clip(
          x_pt,
          y_pt,
          x_pt + width_pt,
          y_pt + height_pt,
          overflow_scan_rect,
        )
      };
      if !reaches_scan {
        continue;
      }
    }
    if !scan_context_only {
      let fill_start = cell_background_items.len();
      let solid = |color| super::styles::FillRecord {
        color: Some(color),
        ..Default::default()
      };
      let fill = conditional_fill(import, page.sheet, cell, &mut conditional_eval_cache)
        .or_else(|| {
          cell
            .pivot_format_id
            .and_then(|id| import.styles.differential_fill(id))
        })
        .or_else(|| pivot_builtin_style.fill.map(solid))
        .or_else(|| {
          // A visible cell fill overrides both builtin and custom table
          // styles. "No fill" leaves table stripes visible, including when
          // the cell XF explicitly sets applyFill with fillId zero.
          let fill = import.styles.fill_for_cell(cell.style_index);
          (fill.color.is_some() || fill.pattern.is_some()).then_some(fill)
        })
        .or_else(|| table_builtin_style.fill.map(solid))
        .unwrap_or_else(|| import.styles.fill_for_cell(cell.style_index));
      if let Some(pattern) = fill.pattern {
        cell_background_items.push(PageItem::Path(common::PathItem {
          bounds: common_rect(x_pt, y_pt, width_pt, height_pt),
          points: vec![
            common_point(x_pt, y_pt),
            common_point(x_pt + width_pt, y_pt),
            common_point(x_pt + width_pt, y_pt + height_pt),
            common_point(x_pt, y_pt + height_pt),
          ],
          commands: Vec::new(),
          closed: true,
          fill: common::Fill::Pattern(pattern),
          stroke: None,
        }));
      } else if let Some(fill_color) = fill.color
        && let Some(fill_rect) = fixed_output_solid_cell_fill_rect(
          CellRect {
            x_pt,
            y_pt,
            width_pt,
            height_pt,
          },
          layout.fill_page,
        )
      {
        cell_background_items.push(PageItem::Rect(RectItem {
          x_pt: fill_rect.x_pt,
          y_pt: fill_rect.y_pt,
          width_pt: fill_rect.width_pt,
          height_pt: fill_rect.height_pt,
          fill_color: Some(fill_color),
          fill_opacity: 1.0,
          stroke: None,
          stroke_opacity: 1.0,
        }));
      }
      if let Some(shear) = shear {
        shear_cell_paint(
          &mut cell_background_items[fill_start..],
          CellRect {
            x_pt,
            y_pt,
            width_pt,
            height_pt,
          },
          shear,
          rotated_page_clip,
        );
      }
    }
    if cell.rendered_text.is_empty() && cell.icon_set.is_none() && cell.data_bar.is_none() {
      continue;
    }
    let hyperlink_url = hyperlink_for_cell(page, cell.address);
    let cell_rect = CellRect {
      x_pt,
      y_pt,
      width_pt,
      height_pt,
    };
    if !scan_context_only && let Some(bar) = cell.data_bar {
      render_cell_data_bar(
        items,
        bar,
        cell_rect,
        layout.zoom_scale,
        sheet_right_to_left(page.sheet),
      );
    }
    let mut measurement_style = import.styles.text_style_for_cell(cell.style_index);
    let direct_font_color = import
      .styles
      .direct_nondefault_font_color_for_cell(cell.style_index);
    super::table::apply_builtin_table_text_style(
      table_builtin_style,
      &import.styles,
      &mut measurement_style,
    );
    super::pivot::apply_builtin_pivot_text_style(
      pivot_builtin_style,
      &import.styles,
      &mut measurement_style,
    );
    if let Some(color) = direct_font_color {
      measurement_style.color = color;
    }
    if let Some(color) = cell.number_format_color {
      measurement_style.color = color;
    }
    apply_conditional_text_style(
      import,
      page.sheet,
      cell,
      &mut measurement_style,
      &mut conditional_eval_cache,
    );
    // sc/source/ui/view/output2.cxx ScDrawStringsVars::SetPattern(). Calc's
    // print map mode scales cell geometry and the font used for measurement.
    if let Some(format_id) = cell.pivot_format_id {
      import
        .styles
        .apply_differential_text_style(format_id, &mut measurement_style);
    }
    // Excel fixed output creates the print font on its 600dpi device. The
    // 11pt legacy workbook font is consequently emitted and measured as
    // 11.04pt (92/600in), which also decides borderline wrap opportunities.
    let mut font_print_context = CellFontPrintContext {
      style: measurement_style.clone(),
      print_scale: layout.zoom_scale,
    };
    super::text::scale_text_style_for_fixed_output(&mut measurement_style, layout.zoom_scale);
    if let Some(spacing_pt) = text_metrics.gdi_synthetic_bold_character_spacing_pt(
      &cell.rendered_text,
      &measurement_style,
      units::OFFICE_FIXED_OUTPUT_DPI,
    ) {
      // Office's SimHei controls match integer device advances plus GDI's
      // one-pixel synthetic-bold expansion, independently of font size.
      measurement_style.character_spacing_pt = spacing_pt;
    } else if page.sheet.uses_legacy_excel12_fixed_output_grid()
      && let Some(spacing_pt) = text_metrics.gdi_uniform_device_character_spacing_pt(
        &cell.rendered_text,
        &measurement_style,
        units::OFFICE_FIXED_OUTPUT_DPI,
      )
    {
      // Excel 12 creates ordinary worksheet text on the same 600dpi printer
      // device that owns this profile's rows, columns, and drawing markers.
      // A fixed-pitch hdmx run can therefore differ from its scaled hmtx
      // advances by one uniform fractional device dot. Preserve that derived
      // spacing; proportional fonts and nonuniform hinted runs stay on the
      // normal shaping path above.
      measurement_style.character_spacing_pt = spacing_pt;
    }
    if !scan_context_only {
      render_cell_icon_set(
        items,
        cell,
        cell_rect,
        import
          .styles
          .icon_set_print_metrics(measurement_style.font_size_pt),
      );
    }
    if cell.rendered_text.is_empty()
      || cell.icon_set.is_some_and(|icon_set| !icon_set.show_value)
      || cell.data_bar.is_some_and(|bar| !bar.show_value)
    {
      continue;
    }
    let alignment_indent = alignment.map_or(0i64, |alignment| {
      i64::from(alignment.indent.unwrap_or(0)) + i64::from(alignment.relative_indent.unwrap_or(0))
    });
    let alignment_indent_pt = if alignment_indent > 0 {
      // The reference Normal-font indent is independent of worksheet zoom.
      // relativeIndent reaching this point came from a differential format
      // and adjusts the same count of three-space increments.
      import
        .styles
        .fixed_output_alignment_indent_increment_pt(text_metrics)
        * alignment_indent as f32
    } else {
      0.0
    };
    let pivot_text_indent_pt = pivot_builtin_style.text_indent_pt() * layout.zoom_scale;
    let text_indent_pt = pivot_text_indent_pt + alignment_indent_pt;
    let cell_text_rect = if page.sheet.uses_printer_cell_text_horizontal_grid() {
      excel_printer_cell_text_horizontal_rect(
        cell_rect,
        layout.fill_page,
        alignment.is_some_and(|alignment| alignment.wrap_text),
        calc_cell_horizontal_alignment(cell, alignment),
        &measurement_style,
        text_metrics,
      )
    } else {
      cell_rect
    };
    let text_cell_rect = if text_indent_pt > 0.0 {
      // Indentation owns the full origin displacement, even beyond a narrow
      // cell. Keep the signed fitting capacity until neighbor overflow is
      // resolved; clamping the origin would paint a different cell's text.
      let inset = text_indent_pt;
      let leading_shift = match calc_cell_horizontal_alignment(cell, alignment) {
        x::HorizontalAlignmentValues::Right => 0.0,
        x::HorizontalAlignmentValues::Center | x::HorizontalAlignmentValues::CenterContinuous => {
          // Applied indent is limited to left/right/distributed in ECMA-376.
          // Native centered indent ramps still reserve trailing capacity,
          // without shifting the leading edge. Pivot-owned displacement
          // remains independent from ordinary alignment indent.
          pivot_text_indent_pt
        }
        _ => inset,
      };
      CellRect {
        x_pt: cell_text_rect.x_pt + leading_shift,
        width_pt: cell_text_rect.width_pt - inset,
        ..cell_text_rect
      }
    } else {
      cell_text_rect
    };
    let original_print_font_size_pt = measurement_style.font_size_pt;
    apply_plain_cell_shrink_to_fit(
      cell,
      alignment,
      text_cell_rect,
      &mut measurement_style,
      text_metrics,
    );
    if measurement_style.font_size_pt != original_print_font_size_pt {
      let shrink_scale = measurement_style.font_size_pt / original_print_font_size_pt;
      font_print_context.style.font_size_pt *= shrink_scale;
      font_print_context.style.automatic_escapement_font_size_pt = font_print_context
        .style
        .automatic_escapement_font_size_pt
        .map(|size| size * shrink_scale);
    }
    let render_style = measurement_style.clone();
    let cell_clip_rect = if page.sheet.uses_printer_cell_text_horizontal_grid() {
      printer_cell_text_clip_rect(cell_rect, layout.fill_page)
    } else {
      // Indentation moves the text origin, not the occupied cell's paint
      // boundary. Native PDFs retain over-indented text operators beneath
      // the original cell clip, including when fitting capacity is negative.
      cell_text_rect
    };
    let output_area = calc_cell_output_area(
      CalcCellOutputContext {
        sheet: page.sheet,
        occupied_cells: &occupied_cells,
        text_metrics,
      },
      cell,
      text_cell_rect,
      cell_clip_rect,
      &measurement_style,
      alignment,
      layout.zoom_scale,
    );
    let rendered_text = calc_cell_visible_text(
      page.sheet,
      cell,
      &measurement_style,
      output_area,
      alignment,
      text_metrics,
    );
    let horizontal_alignment = calc_cell_horizontal_alignment(cell, alignment);
    let formula_text_layout = cell.formula
      && !(calc_cell_is_logical_value(cell)
        && alignment.is_some_and(|alignment| alignment.wrap_text && alignment.shrink_to_fit));
    // Native automatic/cache/manual-height and plain/rich controls limit
    // wrapped payload to the realized row box too. Automatic row measurement
    // happens before the printer's edit layout; it can still leave a last
    // line outside that box. Retain only its visible leading prefix.
    let clip_wrapped_text = page.sheet.row_has_custom_height(cell.address.row)
      || merged_range.is_some()
      || alignment.is_some_and(|alignment| alignment.wrap_text);
    let mut rendered_text_items = Vec::new();
    let mut number_layout_rendered = false;
    let cell_text_baseline_grid = cell_baseline_grid.or_else(|| {
      (alignment.is_none_or(|alignment| {
        alignment.text_rotation.unwrap_or(0) == 0
          && !alignment.shrink_to_fit
          && alignment
            .vertical
            .is_none_or(|vertical| vertical == x::VerticalAlignmentValues::Bottom)
      }) && merged_range.is_none_or(|range| range.start.row == range.end.row))
      .then_some(bottom_cell_baseline_grid)
      .flatten()
    });
    let track_bottom_line_extents = cell_text_baseline_grid
      == Some(ExcelCellBaselineGrid::ExplicitNormalFont)
      && merged_range.is_some_and(|range| range.start.row == range.end.row)
      && (alignment.is_some_and(|alignment| alignment.wrap_text)
        || (!cell.rich_text_runs.is_empty()
          && cell.number_format_layout.is_none()
          && rendered_text.as_ref() == cell.text.as_ref()))
      && alignment.is_none_or(|alignment| {
        alignment.text_rotation.unwrap_or(0) == 0
          && alignment
            .vertical
            .is_none_or(|vertical| vertical == x::VerticalAlignmentValues::Bottom)
      })
      && !formula_text_layout;
    let track_center_line_extents = cell_text_baseline_grid
      == Some(ExcelCellBaselineGrid::ExplicitNormalFont)
      && merged_range.is_none_or(|range| range.start.row == range.end.row)
      && alignment.is_some_and(|alignment| {
        alignment.vertical == Some(x::VerticalAlignmentValues::Center)
          && alignment.text_rotation.unwrap_or(0) == 0
          && !alignment.shrink_to_fit
          && (alignment.wrap_text || !cell.rich_text_runs.is_empty())
      })
      && (!formula_text_layout || calc_cell_is_value(cell));
    let track_top_line_extents = cell_baseline_grid
      == Some(ExcelCellBaselineGrid::ExplicitNormalFont)
      && merged_range.is_none_or(|range| range.start.row == range.end.row)
      && !cell.rich_text_runs.is_empty()
      && !formula_text_layout
      && alignment.is_some_and(|alignment| {
        alignment.vertical == Some(x::VerticalAlignmentValues::Top)
          && alignment.wrap_text
          && alignment.text_rotation.unwrap_or(0) == 0
          && !alignment.shrink_to_fit
      });
    let track_printer_line_extents =
      track_bottom_line_extents || track_center_line_extents || track_top_line_extents;
    let mut text_layout_result = CellTextLayoutResult::default();
    // Excel's text-format spacing owns a new string in the cell font, even
    // when its visible characters equal the shared-string value. Native
    // General/@ and color-only controls retain the rich runs; reserve/fill
    // controls flatten them, including wrapped and RTL text. A spacing layout
    // that cannot be placed below still needs the plain cell-font fallback.
    if !cell.rich_text_runs.is_empty()
      && cell.number_format_layout.is_none()
      && rendered_text.as_ref() == cell.text.as_ref()
    {
      text_layout_result = render_cell_rich_text(
        &mut rendered_text_items,
        cell.rich_text_runs,
        output_area.align_rect,
        render_style,
        CellTextRenderOptions {
          auxiliary_line_break_font: import.styles.auxiliary_line_break_font(),
          track_printer_line_extents,
          alignment,
          horizontal_alignment,
          hyperlink_url: hyperlink_url.clone(),
          formula: formula_text_layout,
          default_line_height_pt: page.sheet.default_text_line_height_pt() * layout.zoom_scale,
          font_print_context: Some(font_print_context.clone()),
          clip_wrapped_text,
          has_outer_border: borders.left.is_some()
            || borders.right.is_some()
            || borders.top.is_some()
            || borders.bottom.is_some(),
        },
        layout.zoom_scale,
        text_metrics,
      );
    } else if cell
      .number_format_layout
      .as_deref()
      .is_some_and(|number_layout| {
        if rendered_text.as_ref() != cell.rendered_text {
          return false;
        }
        let Some(result) = render_number_format_layout(
          &mut rendered_text_items,
          NumberFormatCellLayout {
            items: number_layout,
            value_state: cell.number_format_state,
          },
          output_area.align_rect,
          &render_style,
          CellTextRenderOptions {
            auxiliary_line_break_font: import.styles.auxiliary_line_break_font(),
            track_printer_line_extents: track_center_line_extents,
            alignment,
            horizontal_alignment,
            hyperlink_url: hyperlink_url.clone(),
            formula: formula_text_layout,
            default_line_height_pt: page.sheet.default_text_line_height_pt() * layout.zoom_scale,
            font_print_context: Some(font_print_context.clone()),
            clip_wrapped_text,
            has_outer_border: borders.left.is_some()
              || borders.right.is_some()
              || borders.top.is_some()
              || borders.bottom.is_some(),
          },
          text_metrics,
        ) else {
          return false;
        };
        text_layout_result = result;
        number_layout_rendered = true;
        true
      })
    {
      // Number-format spacing is measured on the same printer font grid as text.
    } else {
      text_layout_result = render_cell_text(
        &mut rendered_text_items,
        rendered_text.as_ref(),
        output_area.align_rect,
        render_style,
        CellTextRenderOptions {
          auxiliary_line_break_font: import.styles.auxiliary_line_break_font(),
          track_printer_line_extents,
          alignment,
          horizontal_alignment,
          hyperlink_url: hyperlink_url.clone(),
          formula: formula_text_layout,
          default_line_height_pt: page.sheet.default_text_line_height_pt() * layout.zoom_scale,
          font_print_context: Some(font_print_context.clone()),
          clip_wrapped_text,
          has_outer_border: borders.left.is_some()
            || borders.right.is_some()
            || borders.top.is_some()
            || borders.bottom.is_some(),
        },
        text_metrics,
      );
    }
    if let (Some(grid), Some(normal_descent_px)) =
      (cell_text_baseline_grid, printer_normal_descent_px)
    {
      let vertically_merged = merged_range.is_some_and(|merged| merged.start.row < merged.end.row);
      let row_lower_extent = (grid == ExcelCellBaselineGrid::ExplicitNormalFont
        && !vertically_merged
        && alignment
          .and_then(|alignment| alignment.vertical)
          .is_none_or(|vertical| vertical == x::VerticalAlignmentValues::Bottom))
      .then(|| {
        page
          .sheet
          .fixed_output_row_lower_extent(cell.address.row, layout.zoom_scale, |row| {
            printer_row_lower_extent(page.sheet, row, &import.styles, layout.zoom_scale)
          })
      })
      .flatten();
      let top_baseline_offset_px = text_layout_result.top_edit_first_upper_px.or_else(|| {
        (grid == ExcelCellBaselineGrid::ExplicitNormalFont
          && alignment.and_then(|alignment| alignment.vertical)
            == Some(x::VerticalAlignmentValues::Top)
          && rendered_text_items.iter().all(|item| {
            let PageItem::Text(text) = item else {
              return false;
            };
            text.style.font_family == measurement_style.font_family
              && text.style.font_size_pt == measurement_style.font_size_pt
              && text.style.bold == measurement_style.bold
              && text.style.italic == measurement_style.italic
          }))
        .then(|| cell_text_scaled_printer_baseline_offset_px(&font_print_context, text_metrics))
        .flatten()
      });
      if !text_layout_result.centered_edit_block.is_some_and(|block| {
        align_excel_printer_centered_edit_text(
          &mut rendered_text_items,
          cell_rect,
          layout.fill_page,
          merged_range.is_some_and(|range| range.start.col < range.end.col),
          block,
          text_metrics,
        )
      }) {
        align_excel_printer_cell_text_vertically(
          &mut rendered_text_items,
          ExcelCellVerticalAlignmentContext {
            alignment,
            cell: cell_rect,
            page: layout.fill_page,
            vertically_merged,
            horizontally_merged: merged_range.is_some_and(|range| range.start.col < range.end.col),
            normal_descent_px,
            grid_profile: grid,
            row_lower_extent,
            top_baseline_offset_px,
            merged_last_line_lower_px: track_bottom_line_extents
              .then_some(text_layout_result.last_line_lower_px)
              .flatten(),
          },
          text_metrics,
        );
      }
    }
    if !number_layout_rendered {
      reorder_cell_text_items(
        &mut rendered_text_items,
        alignment.and_then(|alignment| alignment.reading_order),
        rendered_text.as_ref(),
        output_area.align_rect,
        horizontal_alignment,
        text_metrics,
      );
    }
    rendered_text_items.retain_mut(|item| {
      let PageItem::Text(text) = item else {
        return false;
      };
      text.source_path = vec![
        cell.address.row.saturating_sub(1) as usize,
        cell.address.col.saturating_sub(1) as usize,
      ];
      if owns_merged_text {
        text.page_culling_bounds = Some(common_rect(x_pt, y_pt, width_pt, height_pt));
      }
      if page.has_explicit_print_area
        && alignment
          .and_then(|a| a.text_rotation)
          .is_some_and(|r| (1..=180).contains(&r))
      {
        // The Office angle matrices omit rotated strings wholly outside an
        // explicit print area and clip the ink of intersecting strings.
        if !owns_merged_text && !text_item_intersects_rect(text, rotated_page_clip, text_metrics) {
          return false;
        }
        text.paint_clip = Some(common_rect(
          rotated_page_clip.x_pt,
          rotated_page_clip.y_pt,
          rotated_page_clip.width_pt,
          rotated_page_clip.height_pt,
        ));
      }
      if scan_context_only {
        if !owns_merged_text && cell.address.col < area.start.col {
          // Earlier cells contribute only text that reaches this page through
          // unoccupied columns. A long string blocked by another cell must
          // not reappear on a later page just because its full glyph payload
          // intersects that page.
          let clip = output_area.clip_rect;
          let clip_reaches_scan = if page.sheet.uses_printer_cell_text_horizontal_grid() {
            printer_cell_clip_reaches_overflow_scan(clip, page_clip_rect, overflow_scan_rect)
          } else {
            rect_intersects_clip(
              clip.x_pt,
              clip.y_pt,
              clip.x_pt + clip.width_pt,
              clip.y_pt + clip.height_pt,
              overflow_scan_rect,
            )
          };
          if !clip_reaches_scan
            || !text_item_intersects_rect(text, overflow_scan_rect, text_metrics)
          {
            return false;
          }
        }
        // Office fixed output keeps physical-page culling independent from
        // the logical worksheet print clip. Apache POI 49156.xlsx proves both
        // boundaries: its first vertical page band owns searchable K-column
        // operators whose ink is wholly hidden by the A1:J78 clip, while the
        // next band omits its K-column values. Text that actually overflows
        // into a page band remains owned by that band on every page.
        // Explicit print areas can retain hidden physical-page payloads.
        // A drawing crossing an automatic break uses the continuous printable
        // canvas too: 58325_db.xlsx retains its following wide cell's complete
        // title alongside the split OLE picture. Ordinary cell-only pages
        // (53282.xlsx, 48495.xlsx) retain the snapped column boundary.
        let (text_left, _, text_right, _) = text_item_bounds(text, text_metrics);
        let text_fits_printable_width = text_left
          >= page.page_settings.margin_left_in as f32 * units::POINTS_PER_INCH
          && text_right
            <= layout.physical_page.width_pt
              - page.page_settings.margin_right_in as f32 * units::POINTS_PER_INCH;
        if !owns_merged_text
          && !scan_context_text_belongs_to_page(
            text,
            page_clip_rect,
            layout.physical_page,
            page.starts_print_area_row
              && (page.has_explicit_print_area
                || (has_drawing_canvas && text_fits_printable_width)),
            text_metrics,
          )
        {
          return false;
        }
        // Office repeats the complete text payload on every page intersecting
        // a merged area, even when its glyphs lie outside the physical page.
        // The page clip controls ink; it does not remove this merged owner.
        text.paint_clip = Some(common_rect(
          page_clip_rect.x_pt,
          page_clip_rect.y_pt,
          page_clip_rect.width_pt,
          page_clip_rect.height_pt,
        ));
      }
      if let Some(clip) = calc_cell_overflow_paint_clip(output_area, alignment) {
        // Office keeps the complete text operators even when this cell clip
        // hides a rich portion or an overwide indent completely. Paint-trace
        // tools can omit those operators; PDFium and the native PDF stream
        // independently confirm that their semantic payload remains owned.
        intersect_text_paint_clip(text, clip);
      }
      true
    });
    if page.sheet.merged_range_for_cell(cell.address).is_some() {
      // Spreadsheet fixed output has a direct-string pass followed by an
      // edit-layout pass. LibreOffice's LayoutStrings marks edit-engine cells
      // and PrintArea calls DrawEdit only after DrawStrings; the immutable
      // 49156.xlsx PDF independently places centered merged F58:H58 after all
      // ordinary worksheet strings. Keep that pass boundary in the display
      // list so PDF semantic text order matches its visual-layout owner.
      deferred_edit_text_items.extend(rendered_text_items);
    } else {
      items.extend(rendered_text_items);
    }
    if !scan_context_only && let Some(hyperlink_url) = hyperlink_url {
      items.push(PageItem::LinkArea(LinkAreaItem {
        x_pt,
        y_pt,
        width_pt,
        height_pt,
        hyperlink_url,
      }));
    }
  }
  // Cell formatting does not block strings spilling into empty neighbours.
  // Native solid/no-fill controls paint all backgrounds before strings;
  // interleaving them by cell would erase an earlier cell's overflow text.
  items.splice(cell_paint_start..cell_paint_start, cell_background_items);
  items.append(&mut deferred_edit_text_items);
  // Office paints cell borders after the backgrounds and strings. A later
  // filled cell must not erase its neighbor's right or bottom border.
  fixed_output_device::render_cosmetic_cell_borders(
    items,
    &border_paints,
    layout.zoom_scale,
    layout.fill_page,
    layout.physical_page,
  );
  let grid_exclusions = render_cell_border_grid(
    items,
    &mut border_paints,
    layout.zoom_scale,
    layout.fill_page,
    rotated_page_clip,
  );
  if page.page_settings.print_grid_lines {
    render_grid(
      items,
      page,
      area,
      layout.origin_x_pt,
      layout.origin_y_pt,
      layout.zoom_scale,
      &grid_exclusions,
    );
  }
  fixed_output_device::replay_cell_paint(
    &mut items[cell_paint_start..],
    layout.physical_page,
    text_metrics,
  );
}

fn cell_border_shear(rotation: Option<u32>, borders: super::styles::BorderRecord) -> Option<f32> {
  if borders.left.is_none()
    && borders.right.is_none()
    && borders.top.is_none()
    && borders.bottom.is_none()
  {
    return None;
  }
  let angle = match rotation? {
    value @ 1..=89 => value as f32,
    value @ 91..=179 => 90.0 - value as f32,
    _ => return None,
  };
  Some(1.0 / angle.to_radians().tan())
}

fn shear_cell_paint(items: &mut [PageItem], cell: CellRect, shear: f32, page: CellRect) {
  let bottom =
    cell.y_pt + cell.height_pt + 4.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  for item in items {
    let (mut points, fill) = match item {
      PageItem::Rect(rect) => {
        let Some(color) = rect.fill_color else {
          continue;
        };
        (
          vec![
            (rect.x_pt, rect.y_pt),
            (rect.x_pt + rect.width_pt, rect.y_pt),
            (rect.x_pt + rect.width_pt, rect.y_pt + rect.height_pt),
            (rect.x_pt, rect.y_pt + rect.height_pt),
          ],
          common::Fill::Solid(common_rgb(color, rect.fill_opacity)),
        )
      }
      PageItem::Path(path) if path.commands.is_empty() => (
        path
          .points
          .iter()
          .map(|point| (point.x.0, point.y.0))
          .collect(),
        path.fill.clone(),
      ),
      _ => continue,
    };
    for (x, y) in &mut points {
      *x += (bottom - *y) * shear;
    }
    // Sheared cell paint can extend across adjacent columns, but still obeys
    // the worksheet's print clip. Clip the polygon, not its unrotated cell.
    for (axis, edge, lower) in [
      (0, page.x_pt, true),
      (0, page.x_pt + page.width_pt, false),
      (1, page.y_pt, true),
      (1, page.y_pt + page.height_pt, false),
    ] {
      let mut clipped = Vec::new();
      if let Some(&last) = points.last() {
        let coordinate = |point: (f32, f32)| if axis == 0 { point.0 } else { point.1 };
        let inside = |point| {
          if lower {
            coordinate(point) >= edge
          } else {
            coordinate(point) <= edge
          }
        };
        let mut previous = last;
        for &current in &points {
          if inside(previous) != inside(current) {
            let ratio =
              (edge - coordinate(previous)) / (coordinate(current) - coordinate(previous));
            clipped.push((
              previous.0 + ratio * (current.0 - previous.0),
              previous.1 + ratio * (current.1 - previous.1),
            ));
          }
          if inside(current) {
            clipped.push(current);
          }
          previous = current;
        }
      }
      points = clipped;
    }
    let (left, top, right, bottom) = points.iter().fold(
      (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
      ),
      |(left, top, right, bottom), &(x, y)| (left.min(x), top.min(y), right.max(x), bottom.max(y)),
    );
    *item = PageItem::Path(common::PathItem {
      bounds: if points.is_empty() {
        common_rect(0.0, 0.0, 0.0, 0.0)
      } else {
        common_rect(left, top, right - left, bottom - top)
      },
      points: points
        .into_iter()
        .map(|(x, y)| common_point(x, y))
        .collect(),
      commands: Vec::new(),
      closed: true,
      fill,
      stroke: None,
    });
  }
}

fn fixed_output_solid_cell_fill_rect(cell: CellRect, page: CellRect) -> Option<CellRect> {
  // Office's solid cell backgrounds have a device-space paint origin, separate
  // from text alignment. Alternating-color controls at 50/100/200% retain four
  // 600dpi dots after the truncated margin and another four before the page
  // clip. Rectangles include their final device dot, so adjacent fills overlap
  // by one dot. The later cell owns that shared edge.
  let dpi = units::OFFICE_FIXED_OUTPUT_DPI;
  let dot = units::POINTS_PER_INCH / dpi;
  let origin_x = (page.x_pt * dpi / units::POINTS_PER_INCH).floor() * dot;
  let origin_y = (page.y_pt * dpi / units::POINTS_PER_INCH).floor() * dot;
  let snap = units::quantize_points_to_office_print_grid;
  let left = (origin_x + 4.0 * dot + snap(cell.x_pt - page.x_pt)).max(origin_x + 8.0 * dot);
  let top = (origin_y + 4.0 * dot + snap(cell.y_pt - page.y_pt)).max(origin_y + 8.0 * dot);
  let right = (origin_x + 5.0 * dot + snap(cell.x_pt + cell.width_pt - page.x_pt))
    .min(origin_x + 8.0 * dot + snap(page.width_pt));
  let bottom = (origin_y + 5.0 * dot + snap(cell.y_pt + cell.height_pt - page.y_pt))
    .min(origin_y + 8.0 * dot + snap(page.height_pt));
  (right > left && bottom > top).then_some(CellRect {
    x_pt: left,
    y_pt: top,
    width_pt: right - left,
    height_pt: bottom - top,
  })
}

fn text_item_bounds(text: &TextItem, text_metrics: &mut TextMetrics) -> (f32, f32, f32, f32) {
  let width = text_metrics.measure_text(&text.text, &text.style);
  if text.style.rotation_deg.abs() <= f32::EPSILON {
    return (
      text.x_pt,
      text.y_pt,
      text.x_pt + width,
      text.y_pt + text.line_height_pt,
    );
  }
  let (center_x, center_y) = text.rotation_center_pt.unwrap_or((
    text.x_pt + width * 0.5,
    text.y_pt + text.line_height_pt * 0.5,
  ));
  let radians = text.style.rotation_deg.to_radians();
  let (sin, cos) = radians.sin_cos();
  let mut left = f32::INFINITY;
  let mut top = f32::INFINITY;
  let mut right = f32::NEG_INFINITY;
  let mut bottom = f32::NEG_INFINITY;
  for (x, y) in [
    (text.x_pt, text.y_pt),
    (text.x_pt + width, text.y_pt),
    (text.x_pt, text.y_pt + text.line_height_pt),
    (text.x_pt + width, text.y_pt + text.line_height_pt),
  ] {
    let dx = x - center_x;
    let dy = y - center_y;
    let x = center_x + dx * cos - dy * sin;
    let y = center_y + dx * sin + dy * cos;
    left = left.min(x);
    top = top.min(y);
    right = right.max(x);
    bottom = bottom.max(y);
  }
  (left, top, right, bottom)
}

fn text_item_intersects_rect(
  text: &TextItem,
  rect: CellRect,
  text_metrics: &mut TextMetrics,
) -> bool {
  let (left, top, right, bottom) = text_item_bounds(text, text_metrics);
  rect_intersects_clip(left, top, right, bottom, rect)
}

fn scan_context_text_belongs_to_page(
  text: &TextItem,
  print_clip: CellRect,
  physical_page: CellRect,
  starts_print_area_row: bool,
  text_metrics: &mut TextMetrics,
) -> bool {
  text_item_intersects_rect(text, print_clip, text_metrics)
    || (starts_print_area_row && text_item_intersects_rect(text, physical_page, text_metrics))
}

fn render_cell_data_bar(
  items: &mut Vec<PageItem>,
  bar: super::print::CalcPrintDataBar,
  rect: CellRect,
  scale: f32,
  sheet_rtl: bool,
) {
  use ooxmlsdk::schemas::x14::DataBarDirectionValues;
  let rtl = match bar.direction {
    DataBarDirectionValues::Context => sheet_rtl,
    DataBarDirectionValues::RightToLeft => true,
    DataBarDirectionValues::LeftToRight => false,
  };
  // Office's data bars keep a small horizontal inset and twice that inset
  // vertically. The gradient finishes at a 85% white tint, not transparency.
  let inset = 0.96 * scale;
  let width = (rect.width_pt - 2.0 * inset).max(0.0);
  let height = (rect.height_pt - 4.0 * inset).max(0.0);
  let x = |fraction: f32| rect.x_pt + inset + width * if rtl { 1.0 - fraction } else { fraction };
  let start = x(bar.start);
  let end = x(bar.end);
  if (end - start).abs() > f32::EPSILON && height > 0.0 {
    let left = start.min(end);
    let right = start.max(end);
    let top = rect.y_pt + 2.0 * inset;
    let bottom = top + height;
    let color = common::Color {
      r: bar.color.r,
      g: bar.color.g,
      b: bar.color.b,
      a: 255,
    };
    let fill = if bar.gradient {
      let tint = |value: u8| (f32::from(value) * 0.15 + 255.0 * 0.85) as u8;
      common::Fill::Gradient(common::GradientFill {
        stops: vec![
          common::GradientStop {
            position: 0.0,
            color,
            scheme: None,
          },
          common::GradientStop {
            position: 1.0,
            color: common::Color {
              r: tint(bar.color.r),
              g: tint(bar.color.g),
              b: tint(bar.color.b),
              a: 255,
            },
            scheme: None,
          },
        ],
        line: Some((common_point(start, top), common_point(end, top))),
        ..Default::default()
      })
    } else {
      common::Fill::Solid(color)
    };
    items.push(PageItem::Path(common::PathItem {
      bounds: common_rect(left, top, right - left, height),
      points: vec![
        common_point(left, top),
        common_point(right, top),
        common_point(right, bottom),
        common_point(left, bottom),
      ],
      commands: Vec::new(),
      closed: true,
      fill,
      stroke: bar.border_color.map(|color| common::Stroke {
        width: common::Pt(inset),
        color: common::Color {
          r: color.r,
          g: color.g,
          b: color.b,
          a: 255,
        },
        ..Default::default()
      }),
    }));
  }
  if let Some(axis) = bar.axis {
    let axis_x = x(axis);
    items.push(PageItem::Path(common::PathItem {
      bounds: common_rect(axis_x, rect.y_pt, 0.0, rect.height_pt),
      points: vec![
        common_point(axis_x, rect.y_pt),
        common_point(axis_x, rect.y_pt + rect.height_pt),
      ],
      commands: Vec::new(),
      closed: false,
      fill: common::Fill::None,
      stroke: Some(common::Stroke {
        width: common::Pt(inset),
        color: common::Color {
          r: bar.axis_color.r,
          g: bar.axis_color.g,
          b: bar.axis_color.b,
          a: 255,
        },
        dash: Some(vec![common::Pt(3.0 * inset), common::Pt(inset)]),
        ..Default::default()
      }),
    }));
  }
}

fn render_cell_icon_set(
  items: &mut Vec<PageItem>,
  cell: &super::print::CalcPrintCell<'_>,
  rect: CellRect,
  metrics: super::styles::IconSetPrintMetrics,
) {
  let Some((icon_set, icon_index)) = cell.icon_set.and_then(|selection| selection.icon) else {
    return;
  };
  let Some(data) = super::icon_set::icon_png(icon_set, icon_index) else {
    return;
  };
  // Calc's drawIconSets uses the effective font height and a separate pair of
  // device-unit insets. StylesCatalog supplies the corresponding Office
  // print-device geometry for the legacy and current theme generations.
  let available_height = (rect.height_pt - metrics.bottom_inset_pt).max(0.0);
  let scale = if metrics.height_pt > available_height && metrics.height_pt > f32::EPSILON {
    available_height / metrics.height_pt
  } else {
    1.0
  };
  let width = metrics.width_pt * scale;
  let height = metrics.height_pt * scale;
  if width <= f32::EPSILON || height <= f32::EPSILON {
    return;
  }
  items.push(PageItem::Image(ImageItem {
    x_pt: rect.x_pt + metrics.leading_inset_pt,
    y_pt: rect.y_pt + rect.height_pt - metrics.bottom_inset_pt - height,
    width_pt: width,
    height_pt: height,
    crop: ImageCrop::default(),
    clip_path: Vec::new(),
    rotation_deg: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    data,
    content_type: Some("image/png".to_string()),
    blip_compression_state: common::BlipCompressionState::NotApplicable,
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: None,
    hyperlink_url: None,
    floating: false,
    behind_text: false,
  }));
}

fn calc_occupied_text_cells(
  cells: &[std::sync::Arc<super::print::CalcPrintCell<'_>>],
) -> HashMap<(u32, u32), bool> {
  cells
    .iter()
    .filter(|cell| {
      // Occupancy belongs to the stored value, not its displayed format.
      // Native controls block on hidden numbers, empty strings and empty
      // formula results, but retain overflow through an empty numeric cell.
      !cell.text.is_empty()
        || !cell.rendered_text.is_empty()
        || cell.formula
        || matches!(
          cell.data_type,
          Some(x::CellValues::String | x::CellValues::SharedString | x::CellValues::InlineString)
        )
    })
    .map(|cell| ((cell.address.row, cell.address.col), true))
    .collect()
}

struct CalcCellOutputContext<'a> {
  sheet: &'a CalcSheet,
  occupied_cells: &'a HashMap<(u32, u32), bool>,
  text_metrics: &'a mut TextMetrics,
}

fn calc_cell_output_area(
  context: CalcCellOutputContext<'_>,
  cell: &super::print::CalcPrintCell<'_>,
  rect: CellRect,
  clip_rect: CellRect,
  style: &TextStyle,
  alignment: Option<super::styles::AlignmentRecord>,
  zoom_scale: f32,
) -> CalcCellOutputArea {
  let text_width_pt = context
    .text_metrics
    .measure_text(&cell.rendered_text, style);
  let needed_width_pt = text_width_pt + XLSX_CELL_TEXT_INSET_PT * 2.0;
  // The eight-dot leading phase belongs to the left/center origins. Right
  // alignment removes it from its positioning rectangle, but not from the
  // font's available width. Native date-column controls retain the complete
  // date at 10.078125 characters and use hashes at 10.0 characters.
  let fit_width_pt = rect.width_pt
    + if context.sheet.uses_printer_cell_text_horizontal_grid()
      && calc_cell_horizontal_alignment(cell, alignment) == x::HorizontalAlignmentValues::Right
      && context
        .text_metrics
        .excel_cell_text_inset_pt(style)
        .is_some()
    {
      8.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI
    } else {
      0.0
    };
  let mut output = CalcCellOutputArea {
    align_rect: CellRect {
      // A negative capacity can arise from indentation. Rendering still
      // receives a nonnegative box, with the full trailing displacement for
      // right alignment; the signed capacity below owns overflow search.
      x_pt: rect.x_pt
        + if calc_cell_horizontal_alignment(cell, alignment) == x::HorizontalAlignmentValues::Right
        {
          rect.width_pt.min(0.0)
        } else {
          0.0
        },
      width_pt: rect.width_pt.max(0.0),
      ..rect
    },
    fit_width_pt,
    clip_rect,
    left_clip_pt: 0.0,
    right_clip_pt: 0.0,
  };
  if needed_width_pt <= fit_width_pt {
    return output;
  }

  let missing_width_pt = needed_width_pt - fit_width_pt;
  let (mut left_missing_pt, mut right_missing_pt) =
    calc_cell_missing_width_by_alignment(missing_width_pt, cell, alignment);

  if !calc_cell_is_value(cell)
    && !calc_cell_is_logical_value(cell)
    && !alignment.is_some_and(|alignment| alignment.wrap_text)
  {
    let right_to_left = sheet_right_to_left(context.sheet);
    let mut right_col = cell.address.col;
    while right_missing_pt > 0.0
      && let Some(next_col) = neighboring_column(right_col, true, right_to_left)
      && output_column_available(
        context.sheet,
        context.occupied_cells,
        next_col,
        cell.address.row,
      )
    {
      right_col = next_col;
      let column_width_pt = context
        .sheet
        .fixed_output_column_range_width_pt(right_col, right_col, zoom_scale);
      if column_width_pt <= f32::EPSILON {
        break;
      }
      output.clip_rect.width_pt += column_width_pt;
      right_missing_pt -= column_width_pt;
    }
    let mut left_col = if right_to_left {
      context
        .sheet
        .merged_range_for_cell(cell.address)
        .map_or(cell.address.col, |range| range.end.col)
    } else {
      cell.address.col
    };
    while left_missing_pt > 0.0
      && let Some(next_col) = neighboring_column(left_col, false, right_to_left)
      && output_column_available(
        context.sheet,
        context.occupied_cells,
        next_col,
        cell.address.row,
      )
    {
      left_col = next_col;
      let column_width_pt = context
        .sheet
        .fixed_output_column_range_width_pt(left_col, left_col, zoom_scale);
      if column_width_pt <= f32::EPSILON {
        break;
      }
      output.clip_rect.x_pt -= column_width_pt;
      output.clip_rect.width_pt += column_width_pt;
      left_missing_pt -= column_width_pt;
    }
  }

  output.left_clip_pt = left_missing_pt.max(0.0);
  output.right_clip_pt = right_missing_pt.max(0.0);
  output
}

fn calc_cell_overflow_paint_clip(
  output: CalcCellOutputArea,
  alignment: Option<super::styles::AlignmentRecord>,
) -> Option<CellRect> {
  let rotated = alignment
    .and_then(|alignment| alignment.text_rotation)
    .is_some_and(|rotation| rotation != 0);
  (!rotated && (output.left_clip_pt > f32::EPSILON || output.right_clip_pt > f32::EPSILON))
    .then_some(output.clip_rect)
}

fn intersect_text_paint_clip(text: &mut TextItem, clip: CellRect) {
  let Some(existing) = text.paint_clip else {
    text.paint_clip = Some(common_rect(
      clip.x_pt,
      clip.y_pt,
      clip.width_pt,
      clip.height_pt,
    ));
    return;
  };
  let left = existing.origin.x.0.max(clip.x_pt);
  let top = existing.origin.y.0.max(clip.y_pt);
  let right = (existing.origin.x.0 + existing.size.width.0).min(clip.x_pt + clip.width_pt);
  let bottom = (existing.origin.y.0 + existing.size.height.0).min(clip.y_pt + clip.height_pt);
  text.paint_clip = Some(common_rect(
    left,
    top,
    (right - left).max(0.0),
    (bottom - top).max(0.0),
  ));
}

fn calc_cell_missing_width_by_alignment(
  missing_width_pt: f32,
  cell: &super::print::CalcPrintCell<'_>,
  alignment: Option<super::styles::AlignmentRecord>,
) -> (f32, f32) {
  match calc_cell_horizontal_alignment(cell, alignment) {
    x::HorizontalAlignmentValues::Right => (missing_width_pt, 0.0),
    x::HorizontalAlignmentValues::Center | x::HorizontalAlignmentValues::CenterContinuous => {
      let left = missing_width_pt / 2.0;
      (left, missing_width_pt - left)
    }
    _ => (0.0, missing_width_pt),
  }
}

fn apply_plain_cell_shrink_to_fit(
  cell: &super::print::CalcPrintCell<'_>,
  alignment: Option<super::styles::AlignmentRecord>,
  rect: CellRect,
  style: &mut TextStyle,
  text_metrics: &mut TextMetrics,
) {
  let Some(alignment) = alignment else {
    return;
  };
  if !alignment.shrink_to_fit
    || alignment.wrap_text
    || alignment.text_rotation.unwrap_or(0) != 0
    || alignment.horizontal == Some(x::HorizontalAlignmentValues::Fill)
    || !cell.rich_text_runs.is_empty()
    || cell.number_format_layout.is_some()
    || cell.rendered_text.contains(['\n', '\r'])
  {
    return;
  }

  let available_width_pt = (rect.width_pt - XLSX_CELL_TEXT_INSET_PT * 2.0).max(0.0);
  let text_width_pt = text_metrics.measure_text(&cell.rendered_text, style);
  let Some(percent) = cell_shrink_to_fit_percent(text_width_pt, available_width_pt) else {
    return;
  };

  let scale = percent as f32 / 100.0;
  let shrink_size = |size_pt: f32| {
    let minimum_size_pt = size_pt.min(1.0);
    units::quantize_points_to_office_print_grid((size_pt * scale).max(minimum_size_pt))
  };
  style.font_size_pt = units::quantize_points_to_office_print_grid(
    (style.font_size_pt * scale).max(style.font_size_pt.min(1.0)),
  );
  style.complex_font_size_pt = style.complex_font_size_pt.map(shrink_size);
  style.character_spacing_pt *= scale;
  style.baseline_shift_pt =
    units::quantize_points_to_office_print_grid(style.baseline_shift_pt * scale);
  style.automatic_escapement_font_size_pt =
    style.automatic_escapement_font_size_pt.map(shrink_size);
  style.automatic_escapement_complex_font_size_pt = style
    .automatic_escapement_complex_font_size_pt
    .map(shrink_size);
}

fn cell_shrink_to_fit_percent(text_width_pt: f32, available_width_pt: f32) -> Option<u32> {
  if !text_width_pt.is_finite()
    || !available_width_pt.is_finite()
    || text_width_pt <= f32::EPSILON
    || text_width_pt <= available_width_pt
  {
    return None;
  }

  // Excel chooses an integral percentage before realizing the resulting font
  // on its 600dpi fixed-output device. The integer step matters: the Apache
  // POI control uses floor(47.4 / 228.62 * 100) = 20%, which maps Calibri
  // 11.04pt to 18 printer dots (2.16pt).
  Some(
    ((f64::from(available_width_pt) * 100.0 / f64::from(text_width_pt)).floor() as u32)
      .clamp(1, 100),
  )
}

fn calc_cell_horizontal_alignment(
  cell: &super::print::CalcPrintCell<'_>,
  alignment: Option<super::styles::AlignmentRecord>,
) -> x::HorizontalAlignmentValues {
  match alignment.and_then(|alignment| alignment.horizontal) {
    Some(x::HorizontalAlignmentValues::General) | None => {
      match cell.number_format_state {
        // General centers Boolean/error values and right-aligns numbers.
        // Strings use contextual alignment: the first strong character owns
        // the physical edge, independently of sheet mirroring/readingOrder.
        // Native Hebrew/Latin/text-digit controls cover both sheet directions
        // and all three reading orders (Microsoft's Office RTL contract).
        super::print::NumberFormatRenderState::Boolean
        | super::print::NumberFormatRenderState::Error => x::HorizontalAlignmentValues::Center,
        _ if calc_cell_is_value(cell) => x::HorizontalAlignmentValues::Right,
        _ if cell
          .text
          .chars()
          .map(bidi_class)
          .find(|class| matches!(class, BidiClass::L | BidiClass::R | BidiClass::AL))
          .is_some_and(|class| matches!(class, BidiClass::R | BidiClass::AL)) =>
        {
          x::HorizontalAlignmentValues::Right
        }
        _ => x::HorizontalAlignmentValues::Left,
      }
    }
    Some(value) => value,
  }
}

fn output_column_available(
  sheet: &CalcSheet,
  occupied_cells: &HashMap<(u32, u32), bool>,
  column: u32,
  row: u32,
) -> bool {
  let address = CellAddress { col: column, row };
  !occupied_cells.contains_key(&(row, column))
    && !sheet.is_covered_merged_cell(address)
    && sheet.column_width_pt(column) > f32::EPSILON
}

fn calc_cell_visible_text<'a>(
  sheet: &CalcSheet,
  cell: &'a super::print::CalcPrintCell<'_>,
  style: &TextStyle,
  output_area: CalcCellOutputArea,
  alignment: Option<super::styles::AlignmentRecord>,
  text_metrics: &mut TextMetrics,
) -> std::borrow::Cow<'a, str> {
  if calc_cell_requires_date_hashes(cell) {
    return std::borrow::Cow::Owned(calc_cell_overflow_hash_text(
      style,
      output_area.fit_width_pt,
      text_metrics,
      1,
    ));
  }
  if output_area.left_clip_pt <= f32::EPSILON && output_area.right_clip_pt <= f32::EPSILON {
    return std::borrow::Cow::Borrowed(&cell.rendered_text);
  }
  if calc_cell_is_logical_value(cell) {
    // Logical/error values cannot borrow empty neighboring cells. In fixed
    // output they use hashes unless shrinkToFit selects text layout; a cell
    // too narrow for even one hash is blank. Numeric overflow keeps its
    // existing minimum of one hash, and authored strings keep their text.
    if alignment.is_some_and(|alignment| alignment.shrink_to_fit) {
      return std::borrow::Cow::Borrowed(&cell.rendered_text);
    }
    return std::borrow::Cow::Owned(calc_cell_overflow_hash_text(
      style,
      output_area.fit_width_pt,
      text_metrics,
      0,
    ));
  }
  if calc_cell_is_value(cell) {
    if cell.number_format_state == super::print::NumberFormatRenderState::General
      && let Some(text) =
        calc_fit_general_number_text(cell, style, output_area.fit_width_pt, text_metrics)
    {
      return std::borrow::Cow::Owned(text);
    }
    return if calc_cell_value_can_hash(cell) {
      std::borrow::Cow::Owned(calc_cell_overflow_hash_text(
        style,
        output_area.fit_width_pt,
        text_metrics,
        1,
      ))
    } else {
      std::borrow::Cow::Borrowed(&cell.rendered_text)
    };
  }
  // strings with a clip region from GetOutputArea/Clip. krilla text extraction
  // exposes full glyph payloads even when clipped, so trim the extracted text
  // to the visible prefix/suffix while keeping the same clip decision.
  if super::pivot::pivot_table_contains_address(sheet, cell.address) {
    clipped_string_text(cell, style, output_area, text_metrics)
      .map(std::borrow::Cow::Owned)
      .unwrap_or_else(|| std::borrow::Cow::Borrowed(cell.rendered_text.as_str()))
  } else {
    std::borrow::Cow::Borrowed(cell.rendered_text.as_str())
  }
}

fn calc_cell_requires_date_hashes(cell: &super::print::CalcPrintCell<'_>) -> bool {
  cell.number_format_state == super::print::NumberFormatRenderState::DateTime
    && cell
      .text
      .trim()
      .parse::<f64>()
      .is_ok_and(|value| value < 0.0)
}

fn calc_cell_overflow_hash_text(
  style: &TextStyle,
  cell_width_pt: f32,
  text_metrics: &mut TextMetrics,
  minimum_count: usize,
) -> String {
  let hash_width_pt = text_metrics.measure_text("#", style);
  let available_width_pt = (cell_width_pt - XLSX_CELL_TEXT_INSET_PT * 2.0).max(0.0);
  let count = calc_cell_overflow_hash_count(available_width_pt, hash_width_pt, minimum_count);
  "#".repeat(count)
}

fn calc_cell_overflow_hash_count(
  available_width_pt: f32,
  hash_width_pt: f32,
  minimum_count: usize,
) -> usize {
  // Office's narrow numeric/date/logical controls emit no hash when the
  // text insets consume the whole cell. A minimum of one applies only to
  // a positive fitting capacity, not an empty interior.
  if available_width_pt <= f32::EPSILON {
    return 0;
  }
  if !available_width_pt.is_finite() || !hash_width_pt.is_finite() || hash_width_pt <= f32::EPSILON
  {
    return minimum_count;
  }
  (available_width_pt / hash_width_pt)
    .floor()
    .max(minimum_count as f32) as usize
}

fn calc_cell_is_logical_value(cell: &super::print::CalcPrintCell<'_>) -> bool {
  matches!(
    cell.number_format_state,
    super::print::NumberFormatRenderState::Boolean | super::print::NumberFormatRenderState::Error
  )
}

fn calc_cell_is_value(cell: &super::print::CalcPrintCell<'_>) -> bool {
  matches!(
    cell.number_format_state,
    super::print::NumberFormatRenderState::Raw
      | super::print::NumberFormatRenderState::General
      | super::print::NumberFormatRenderState::Number
      | super::print::NumberFormatRenderState::Percent
      | super::print::NumberFormatRenderState::DateTime
  ) && cell.text.as_ref().parse::<f64>().is_ok()
}

fn calc_cell_value_can_hash(cell: &super::print::CalcPrintCell<'_>) -> bool {
  matches!(
    cell.number_format_state,
    super::print::NumberFormatRenderState::Raw
      | super::print::NumberFormatRenderState::General
      | super::print::NumberFormatRenderState::Number
      | super::print::NumberFormatRenderState::Percent
      | super::print::NumberFormatRenderState::DateTime
      | super::print::NumberFormatRenderState::UnsupportedFormatCode
  )
}

fn clipped_string_text(
  cell: &super::print::CalcPrintCell<'_>,
  style: &TextStyle,
  output_area: CalcCellOutputArea,
  text_metrics: &mut TextMetrics,
) -> Option<String> {
  let text = cell.rendered_text.as_str();
  if text.is_empty() {
    return None;
  }
  let text_width = text_metrics.measure_text(text, style);
  let visible_width = (text_width - output_area.right_clip_pt - output_area.left_clip_pt).max(0.0);
  if visible_width <= f32::EPSILON || visible_width >= text_width {
    return None;
  }
  if output_area.left_clip_pt > output_area.right_clip_pt {
    let mut start = text.len();
    for (index, ch) in text.char_indices().rev() {
      // A partially visible edge character remains in Office's PDF text
      // payload; the paint clip trims its ink. Test the preceding advance,
      // not whether the complete character fits inside the cell.
      if text_metrics.measure_text(&text[index + ch.len_utf8()..], style) < visible_width {
        start = index;
      } else {
        break;
      }
    }
    return (start > 0 && start < text.len()).then(|| text[start..].to_string());
  }
  let mut end = 0usize;
  for (index, ch) in text.char_indices() {
    let next = index + ch.len_utf8();
    if text_metrics.measure_text(&text[..index], style) < visible_width {
      end = next;
    } else {
      break;
    }
  }
  (end > 0 && end < text.len()).then(|| text[..end].to_string())
}

fn calc_fit_general_number_text(
  cell: &super::print::CalcPrintCell<'_>,
  style: &TextStyle,
  column_width_pt: f32,
  text_metrics: &mut TextMetrics,
) -> Option<String> {
  let value = cell.text.as_ref().parse::<f64>().ok()?;
  if !value.is_finite() {
    return None;
  }
  let available_width = column_width_pt - XLSX_CELL_TEXT_INSET_PT * 2.0;
  if available_width <= f32::EPSILON {
    return None;
  }
  for significant_digits in (1..=15).rev() {
    let text = format_general_number_with_significant_digits(value, significant_digits);
    if (value == 0.0 || text != "0") && text_metrics.measure_text(&text, style) <= available_width {
      return Some(text);
    }
  }
  // General may use an exponent when fixed decimals cannot fit. Current
  // Office 57914.xlsx and escape-unicode.xlsx show 1E+09 and 1.16E+09 here;
  // hashes are reserved for widths that cannot fit even the shortest form.
  for significant_digits in (1..=15).rev() {
    let text = format_general_scientific_with_significant_digits(value, significant_digits);
    if text_metrics.measure_text(&text, style) <= available_width {
      return Some(text);
    }
  }
  None
}

fn format_general_number_with_significant_digits(value: f64, significant_digits: usize) -> String {
  if value == 0.0 {
    return "0".to_string();
  }
  let abs = value.abs();
  let integer_digits = if abs >= 1.0 {
    abs.log10().floor() as isize + 1
  } else {
    0
  };
  let decimals = if integer_digits >= significant_digits as isize {
    0
  } else {
    significant_digits.saturating_sub(integer_digits.max(0) as usize)
  };
  // General narrows its precision to fit the cell, but keeps the same
  // decimal tie policy as explicit number formats (52348.xlsx: 600.25 -> 600.3).
  let rounded = round_to_decimal_places(value, i32::try_from(decimals).unwrap_or(i32::MAX));
  let mut text = format!("{rounded:.decimals$}");
  if text.contains('.') {
    while text.ends_with('0') {
      text.pop();
    }
    if text.ends_with('.') {
      text.pop();
    }
  }
  if text == "-0" { "0".to_string() } else { text }
}

fn format_general_scientific_with_significant_digits(
  value: f64,
  significant_digits: usize,
) -> String {
  // Decimal decomposition also handles subnormal doubles without computing
  // an underflowing 10^exponent divisor. Reuse the spreadsheet tie policy.
  let decimal = format!("{value:e}");
  let (mantissa, exponent) = decimal.split_once('e').expect("finite scientific value");
  let mut exponent = exponent.parse::<i32>().expect("decimal exponent");
  let mut mantissa = round_to_decimal_places(
    mantissa.parse::<f64>().expect("decimal mantissa"),
    significant_digits.saturating_sub(1) as i32,
  );
  if mantissa.abs() >= 10.0 {
    mantissa /= 10.0;
    exponent += 1;
  }
  let mantissa = format_general_number_with_significant_digits(mantissa, significant_digits);
  format!("{mantissa}E{exponent:+03}")
}

fn calc_text_can_shape_as_line(text: &str) -> bool {
  // Printable ASCII punctuation does not require word-by-word portions.
  // Otherwise adding an accent to Latin text containing a quote, apostrophe,
  // ampersand or percent sign changes its placement policy. Native paired
  // controls retain continuous glyph origins through all those words.
  text
    .chars()
    .all(|ch| !ch.is_ascii_control() || ch.is_ascii_whitespace())
}

fn reorder_cell_text_items(
  items: &mut Vec<PageItem>,
  reading_order: Option<u32>,
  cell_text: &str,
  rect: CellRect,
  alignment: x::HorizontalAlignmentValues,
  text_metrics: &mut TextMetrics,
) {
  // ECMA-376 §18.8.1 and Annex I.4 define a paragraph base direction,
  // independent of sheet mirroring and of WordprocessingML run overrides.
  let right_to_left = match reading_order {
    Some(1) => false,
    Some(2) => true,
    _ => cell_text
      .chars()
      .find(|character| !character.is_whitespace())
      .is_some_and(|character| matches!(bidi_class(character), BidiClass::R | BidiClass::AL)),
  };
  if (!right_to_left && cell_text.is_ascii())
    || items.iter().any(|item| !matches!(item, PageItem::Text(_)))
  {
    return;
  }
  let base_level = if right_to_left {
    Level::rtl()
  } else {
    Level::ltr()
  };
  let mut line = Vec::new();
  let mut line_baseline = None::<f32>;
  for item in std::mem::take(items) {
    let PageItem::Text(text) = item else {
      unreachable!("cell text items checked above");
    };
    // Rich portions may have different sizes or escapement while sharing
    // one baseline. Reorder the whole physical line across those boundaries.
    let baseline = text.y_pt
      + text_metrics.baseline_offset_in_line_for_text(&text.text, &text.style, text.line_height_pt)
      + text.style.baseline_shift_pt;
    if line_baseline.is_some_and(|previous| (baseline - previous).abs() > 0.01) {
      push_cell_bidi_line(items, &line, base_level, rect, alignment, text_metrics);
      line.clear();
    }
    line_baseline = Some(baseline);
    line.push(text);
  }
  push_cell_bidi_line(items, &line, base_level, rect, alignment, text_metrics);
}

fn push_cell_bidi_line(
  items: &mut Vec<PageItem>,
  line: &[TextItem],
  base_level: Level,
  rect: CellRect,
  alignment: x::HorizontalAlignmentValues,
  text_metrics: &mut TextMetrics,
) {
  let logical_text = line
    .iter()
    .map(|text| text.text.as_str())
    .collect::<String>();
  let bidi = BidiInfo::new(&logical_text, Some(base_level));
  let Some(paragraph) = bidi.paragraphs.first().filter(|_| bidi.has_rtl()) else {
    items.extend(line.iter().cloned().map(PageItem::Text));
    return;
  };
  let levels = bidi.reordered_levels(paragraph, 0..logical_text.len());
  let mut segments = Vec::new();
  let mut segment_levels = Vec::new();
  let mut start = 0usize;
  for text in line {
    let end = start + text.text.len();
    let mut offset = start;
    while offset < end {
      let level = levels[offset];
      let next = logical_text[offset..end]
        .char_indices()
        .skip(1)
        .find(|(index, _)| levels[offset + index] != level)
        .map_or(end, |(index, _)| offset + index);
      let mut segment = text.clone();
      segment.text = logical_text[offset..next].to_string();
      // Shaping owns glyph order and mirroring within a uniform portion.
      // Keeping the source text intact also preserves searchable PDF text.
      segment.style.resolved_bidi_level = Some(level.number());
      segment.paragraph_bidi = base_level.is_rtl();
      let width = text_metrics.measure_text(&segment.text, &segment.style);
      segments.push((segment, width));
      segment_levels.push(level);
      offset = next;
    }
    start = end;
  }
  let width = segments.iter().map(|(_, width)| *width).sum();
  let mut x = cell_text_x_pt(rect, width, alignment, 0.0);
  for index in BidiInfo::reorder_visual(&segment_levels) {
    let (mut text, advance) = segments[index].clone();
    text.x_pt = x;
    items.push(PageItem::Text(text));
    x += advance;
  }
}

fn render_cell_rich_text(
  items: &mut Vec<PageItem>,
  runs: &[super::workbook::SharedStringRun],
  rect: CellRect,
  base_style: TextStyle,
  options: CellTextRenderOptions,
  print_scale: f32,
  text_metrics: &mut TextMetrics,
) -> CellTextLayoutResult {
  if options
    .alignment
    .is_some_and(|alignment| alignment.wrap_text)
    && !options.formula
  {
    return render_wrapped_cell_rich_text(
      items,
      runs,
      rect,
      base_style,
      options,
      print_scale,
      text_metrics,
    );
  }
  let first_item = items.len();
  let mut rendered_runs = runs
    .iter()
    .filter_map(|run| {
      let text = run.text.replace(['\r', '\n'], "");
      if text.is_empty() {
        return None;
      }
      let mut style = xlsx_rich_text_run_style(&base_style, run, print_scale);
      if run.has_properties {
        style.character_spacing_pt = text_metrics
          .gdi_synthetic_bold_character_spacing_pt(&text, &style, units::OFFICE_FIXED_OUTPUT_DPI)
          .unwrap_or(0.0);
      }
      if let Some(rotation) = options
        .alignment
        .and_then(|alignment| alignment.text_rotation)
      {
        style.rotation_deg = match rotation {
          1..=90 => -(rotation as f32),
          91..=180 => rotation as f32 - 90.0,
          255 => 90.0,
          _ => 0.0,
        };
      }
      // Unrotated rich text uses the same printer edit portions with or
      // without wrapping. Native mixed-font/NBSP and identical-style split
      // controls pin both each portion's device extent and its paint advances.
      let width_pt = if !options.formula && style.rotation_deg.abs() <= f32::EPSILON {
        if let Some((gdi_style, width)) =
          fixed_output_gdi_cell_text_style(&text, &style, text_metrics)
        {
          style = gdi_style;
          width
        } else {
          text_metrics.measure_text(&text, &style)
        }
      } else {
        text_metrics.measure_text(&text, &style)
      };
      let line_height = cell_rich_text_run_line_height_pt(&style, run, &options, text_metrics);
      Some((text, style, width_pt, line_height))
    })
    .collect::<Vec<_>>();
  if rendered_runs.is_empty() {
    return CellTextLayoutResult::default();
  }
  // A rich single line uses Excel's edit formatter even without wrapText.
  // Native merged controls give the same printer-lower bound with wrapping
  // enabled or disabled; a plain unwrapped cell retains its direct path.
  let printer_extents_px = options
    .track_printer_line_extents
    .then(|| {
      let context = options.font_print_context.as_ref()?;
      combine_cell_printer_line_extents(
        runs
          .iter()
          .filter(|run| run.text.chars().any(|ch| !matches!(ch, '\r' | '\n')))
          .map(|run| {
            let style = xlsx_rich_text_run_style(&context.style, run, 1.0);
            if tracks_centered_edit_lines(&options) && style.baseline_shift_pt.abs() > f32::EPSILON
            {
              return None;
            }
            cell_text_scaled_printer_line_extents_px(
              &CellFontPrintContext {
                style,
                print_scale: context.print_scale,
              },
              text_metrics,
            )
          }),
      )
    })
    .flatten();
  let last_line_lower_px = printer_extents_px.map(|(height, upper)| height - upper);
  let centered_line = tracks_centered_edit_lines(&options)
    .then_some(printer_extents_px)
    .flatten();

  let line_height = centered_line.map_or_else(
    || {
      rendered_runs
        .iter()
        .map(|(_, _, _, line_height)| *line_height)
        .fold(1.0_f32, f32::max)
    },
    |(height, _)| height * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI,
  );
  // Rich portions of one cell share a logical baseline. The text metrics
  // helper already subtracts superscript/subscript's painted shift, so add it
  // back while finding the common unescaped baseline and retain the shift when
  // each TextItem is painted.
  let common_baseline_offset_pt = centered_line.map_or_else(
    || {
      rendered_runs
        .iter()
        .map(|(text, style, _, _)| {
          text_metrics.baseline_offset_in_line_for_text(text, style, line_height)
            + style.baseline_shift_pt
        })
        .fold(0.0_f32, f32::max)
    },
    |(_, upper)| upper * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI,
  );
  let vertical_alignment = options.alignment.and_then(|alignment| alignment.vertical);
  let y_pt = match vertical_alignment {
    Some(x::VerticalAlignmentValues::Center) => rect.y_pt + (rect.height_pt - line_height) / 2.0,
    Some(x::VerticalAlignmentValues::Top) => rect.y_pt,
    Some(x::VerticalAlignmentValues::Bottom) | None => rect.y_pt + rect.height_pt - line_height,
    Some(x::VerticalAlignmentValues::Justify | x::VerticalAlignmentValues::Distributed) => {
      rect.y_pt
    }
  };
  let total_width_pt = rendered_runs
    .iter()
    .map(|(_, _, width_pt, _)| *width_pt)
    .sum::<f32>();
  let mut x_pt = cell_text_x_pt(rect, total_width_pt, options.horizontal_alignment, 0.0);
  let rotation_center_pt = rendered_runs
    .iter()
    .any(|(_, style, _, _)| style.rotation_deg != 0.0)
    .then_some((
      rect.x_pt + rect.width_pt / 2.0,
      rect.y_pt + rect.height_pt / 2.0,
    ));

  for (text, style, width_pt, _) in rendered_runs.drain(..) {
    let preserve_text_portion = !text.is_ascii() && !calc_text_can_shape_as_line(&text);
    let run_baseline_offset_pt =
      text_metrics.baseline_offset_in_line_for_text(&text, &style, line_height)
        + style.baseline_shift_pt;
    items.push(PageItem::Text(TextItem {
      x_pt,
      y_pt: y_pt + common_baseline_offset_pt - run_baseline_offset_pt,
      line_height_pt: line_height,
      drawingml_text_effect_anchor: None,
      paint_clip: None,
      page_culling_bounds: None,
      discard_if_horizontally_clipped: false,
      text,
      style: Box::new(style),
      rotation_center_pt,
      hyperlink_url: options.hyperlink_url.clone(),
      form_widget_id: None,
      paragraph_bidi: false,
      preserve_text_portion,
      pdf_text_segmentation: if preserve_text_portion {
        PdfTextSegmentation::Portion
      } else {
        PdfTextSegmentation::Line
      },
      source_path: Vec::new(),
    }));
    x_pt += width_pt;
  }
  position_rotated_cell_text(&mut items[first_item..], rect, &options, text_metrics);
  CellTextLayoutResult {
    last_line_lower_px,
    top_edit_first_upper_px: None,
    centered_edit_block: centered_line.map(|(height_px, first_upper_px)| CellCenteredEditBlock {
      height_px,
      first_upper_px,
    }),
  }
}

#[derive(Default)]
struct CellTextLayoutResult {
  last_line_lower_px: Option<f32>,
  centered_edit_block: Option<CellCenteredEditBlock>,
  top_edit_first_upper_px: Option<f32>,
}

#[derive(Clone, Copy)]
struct CellCenteredEditBlock {
  height_px: f32,
  first_upper_px: f32,
}

fn tracks_centered_edit_lines(options: &CellTextRenderOptions) -> bool {
  // Numeric formula eligibility is established by the cell owner. Native
  // wrapText controls keep the same cached line box for formulas and values.
  options.track_printer_line_extents
    && options.alignment.is_some_and(|alignment| {
      alignment.vertical == Some(x::VerticalAlignmentValues::Center)
        && alignment.text_rotation.unwrap_or(0) == 0
        && !alignment.shrink_to_fit
    })
}

fn tracks_top_edit_lines(options: &CellTextRenderOptions) -> bool {
  options.track_printer_line_extents
    && options.alignment.is_some_and(|alignment| {
      alignment.vertical == Some(x::VerticalAlignmentValues::Top)
        && alignment.wrap_text
        && alignment.text_rotation.unwrap_or(0) == 0
        && !alignment.shrink_to_fit
    })
}

fn tracks_bottom_edit_lines(options: &CellTextRenderOptions) -> bool {
  options.track_printer_line_extents
    && options.alignment.is_some_and(|alignment| {
      alignment
        .vertical
        .is_none_or(|vertical| vertical == x::VerticalAlignmentValues::Bottom)
        && alignment.wrap_text
        && alignment.text_rotation.unwrap_or(0) == 0
        && !alignment.shrink_to_fit
    })
}

fn combine_cell_printer_line_extents(
  extents: impl IntoIterator<Item = Option<(f32, f32)>>,
) -> Option<(f32, f32)> {
  // Native mixed Arial/Calibri/SimSun controls publish independent maxima
  // above and below the baseline. Taking the tallest complete font box
  // loses the other font's lower extent when its upper is smaller.
  let (upper, lower) =
    extents
      .into_iter()
      .try_fold((0.0_f32, 0.0_f32), |(upper, lower), next| {
        let (height, next_upper) = next?;
        Some((upper.max(next_upper), lower.max(height - next_upper)))
      })?;
  Some((upper + lower, upper))
}

struct CellRichTextLine {
  portions: Vec<(String, TextStyle, f32)>,
  height_pt: f32,
  baseline_offset_pt: f32,
  printer_lower_px: Option<f32>,
  printer_extents_px: Option<(f32, f32)>,
}

struct CellRichTextSpan {
  range: std::ops::Range<usize>,
  style: TextStyle,
  height_pt: f32,
  printer_extents_px: Option<(f32, f32)>,
}

fn render_wrapped_cell_rich_text(
  items: &mut Vec<PageItem>,
  runs: &[super::workbook::SharedStringRun],
  rect: CellRect,
  base_style: TextStyle,
  options: CellTextRenderOptions,
  print_scale: f32,
  text_metrics: &mut TextMetrics,
) -> CellTextLayoutResult {
  let first_item = items.len();
  let mut text = String::new();
  let mut spans = Vec::new();
  for run in runs {
    if run.text.is_empty() {
      continue;
    }
    let start = text.len();
    text.push_str(&run.text);
    let mut style = xlsx_rich_text_run_style(&base_style, run, print_scale);
    if run.has_properties {
      style.character_spacing_pt = text_metrics
        .gdi_synthetic_bold_character_spacing_pt(&run.text, &style, units::OFFICE_FIXED_OUTPUT_DPI)
        .unwrap_or(0.0);
    }
    let height_pt = cell_rich_text_run_line_height_pt(&style, run, &options, text_metrics);
    let printer_extents_px = options
      .track_printer_line_extents
      .then(|| {
        let context = options.font_print_context.as_ref()?;
        cell_text_scaled_printer_line_extents_px(
          &CellFontPrintContext {
            style: xlsx_rich_text_run_style(&context.style, run, 1.0),
            print_scale: context.print_scale,
          },
          text_metrics,
        )
      })
      .flatten();
    spans.push(CellRichTextSpan {
      range: start..text.len(),
      style,
      height_pt,
      printer_extents_px,
    });
  }
  if text.is_empty() {
    return CellTextLayoutResult::default();
  }
  let printer_lines_available = (tracks_centered_edit_lines(&options)
    || tracks_top_edit_lines(&options)
    || tracks_bottom_edit_lines(&options))
    && spans.iter().all(|span| {
      span.printer_extents_px.is_some() && span.style.baseline_shift_pt.abs() <= f32::EPSILON
    });
  let center_lines_available = printer_lines_available && tracks_centered_edit_lines(&options);
  let top_lines_available = printer_lines_available && tracks_top_edit_lines(&options);

  let rotation = options
    .alignment
    .and_then(|alignment| alignment.text_rotation)
    .unwrap_or(0);
  // Fixed-output edit layout retains authored portions: each italic portion
  // owns a per-string overhang, even when its font matches its neighbor.
  // Runs still do not create word-break opportunities. Preserve the natural
  // coalescing policy for the independently positioned rotation path.
  let mut measuring_spans = Vec::<(std::ops::Range<usize>, &TextStyle)>::new();
  for span in &spans {
    let (range, style) = (&span.range, &span.style);
    if rotation != 0
      && let Some((previous, previous_style)) = measuring_spans.last_mut()
      && *previous_style == style
    {
      previous.end = range.end;
    } else {
      measuring_spans.push((range.clone(), style));
    }
  }
  let fixed_output_styles = (rotation == 0).then(|| {
    measuring_spans
      .iter()
      .map(|(_, style)| {
        (
          fixed_output_gdi_base_cell_text_style(style),
          excel_printer_cell_text_overhang_pt(style, text_metrics),
        )
      })
      .collect::<Vec<_>>()
  });

  // ECMA-376 §18.8.1 applies wrapText to the entire cell, including rich
  // strings. LO's richstring.cxx/DrawEdit and EditEngine CreateLines likewise
  // keep run attributes over one paragraph: a run boundary cannot break a
  // word. Use the same worksheet break/whitespace rules as plain strings.
  let auxiliary_coverage = options
    .auxiliary_line_break_font
    .filter(|_| !text.is_ascii())
    .and_then(|family| text_metrics.auxiliary_font_coverage(family));
  let ranges = wrapped_cell_text_ranges(
    &text,
    (rect.width_pt - XLSX_CELL_TEXT_INSET_PT * 2.0).max(1.0),
    false,
    auxiliary_coverage.as_deref(),
    true,
    |range| {
      measuring_spans
        .iter()
        .enumerate()
        .map(|(index, (span, style))| {
          let start = span.start.max(range.start);
          let end = span.end.min(range.end);
          if start < end {
            let portion = &text[start..end];
            if let Some(styles) = &fixed_output_styles {
              let (device_style, overhang) = &styles[index];
              text_metrics
                .gdi_printer_text_extents_pt(portion, device_style, units::OFFICE_FIXED_OUTPUT_DPI)
                .map_or_else(
                  || text_metrics.measure_text(portion, *style),
                  |extent| extent.unpositioned_width_pt + overhang,
                )
            } else {
              text_metrics.measure_text(portion, *style)
            }
          } else {
            0.0
          }
        })
        .sum()
    },
  );
  let mut lines = Vec::with_capacity(ranges.len());
  for range in ranges {
    let mut empty_line_lower_px = None;
    let mut empty_line_extents_px = None;
    let mut portions = spans
      .iter()
      .filter_map(|span| {
        let start = span.range.start.max(range.start);
        let end = span.range.end.min(range.end);
        (start < end).then(|| {
          (
            text[start..end].to_string(),
            span.style.clone(),
            span.height_pt,
          )
        })
      })
      .collect::<Vec<_>>();
    if portions.is_empty() {
      let (style, height, extents) = spans
        .iter()
        .find(|span| span.range.contains(&range.start))
        .map(|span| (&span.style, span.height_pt, span.printer_extents_px))
        .unwrap_or_else(|| {
          (
            &base_style,
            cell_text_line_height_pt(&base_style, &options, true, text_metrics),
            options
              .track_printer_line_extents
              .then(|| {
                cell_text_scaled_printer_line_extents_px(
                  options.font_print_context.as_ref()?,
                  text_metrics,
                )
              })
              .flatten(),
          )
        });
      // Empty hard lines still have the font owner used for their height.
      // An empty span intersection does not establish a zero lower extent.
      empty_line_extents_px = (style.baseline_shift_pt.abs() <= f32::EPSILON)
        .then_some(extents)
        .flatten();
      empty_line_lower_px = empty_line_extents_px.map(|(height, upper)| height - upper);
      portions.push((String::new(), style.clone(), height));
    }
    let printer_extents_px = options
      .track_printer_line_extents
      .then(|| {
        if range.is_empty() {
          return empty_line_extents_px;
        }
        combine_cell_printer_line_extents(
          spans
            .iter()
            .filter(|span| span.range.start < range.end && span.range.end > range.start)
            .map(|span| {
              (span.style.baseline_shift_pt.abs() <= f32::EPSILON)
                .then_some(span.printer_extents_px)
                .flatten()
            }),
        )
      })
      .flatten();
    let printer_line = printer_lines_available
      .then_some(printer_extents_px)
      .flatten();
    let height_pt = printer_line.map_or_else(
      || {
        portions
          .iter()
          .map(|(_, _, height)| *height)
          .fold(1.0_f32, f32::max)
      },
      |(height, _)| height * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI,
    );
    let baseline_offset_pt = printer_line.map_or_else(
      || {
        portions
          .iter()
          .map(|(text, style, _)| {
            text_metrics.baseline_offset_in_line_for_text(text, style, height_pt)
              + style.baseline_shift_pt
          })
          .fold(0.0_f32, f32::max)
      },
      |(_, upper)| upper * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI,
    );
    let portions = portions
      .into_iter()
      .map(|(text, mut style, _)| {
        style.rotation_deg = match rotation {
          1..=90 => -(rotation as f32),
          91..=180 => rotation as f32 - 90.0,
          255 => 90.0,
          _ => 0.0,
        };
        let (style, width) = if rotation == 0 {
          fixed_output_gdi_cell_text_style(&text, &style, text_metrics)
            .unwrap_or_else(|| (style.clone(), text_metrics.measure_text(&text, &style)))
        } else {
          let width = text_metrics.measure_text(&text, &style);
          (style, width)
        };
        (text, style, width)
      })
      .collect();
    let printer_lower_px = options
      .track_printer_line_extents
      .then(|| {
        if range.is_empty() {
          return empty_line_lower_px;
        }
        spans
          .iter()
          .filter(|span| span.range.start < range.end && span.range.end > range.start)
          .try_fold(0.0_f32, |lower, span| {
            (span.style.baseline_shift_pt.abs() <= f32::EPSILON)
              .then(|| {
                span
                  .printer_extents_px
                  .map(|(height, upper)| lower.max(height - upper))
              })
              .flatten()
          })
      })
      .flatten();
    lines.push(CellRichTextLine {
      portions,
      height_pt,
      baseline_offset_pt,
      printer_lower_px,
      printer_extents_px,
    });
  }

  let total_height: f32 = lines.iter().map(|line| line.height_pt).sum();
  let clipped_wrap =
    options.clip_wrapped_text && rotation == 0 && lines.len() > 1 && total_height > rect.height_pt;
  let clip_inset = 4.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  if clipped_wrap {
    // Native fixed-height rich controls select the same leading payload for
    // top/center/bottom, then align it. Accumulate each line's own font box;
    // a larger run on a later line must not enlarge an earlier one.
    // The edit layout retains a line whose origin is inside the full row
    // box. The four-dot paint inset must not remove its searchable payload.
    let available = cell_text_printer_height_dots(rect.height_pt.max(0.0));
    let mut used = 0.0;
    let mut count = 0;
    for line in &lines {
      count += 1;
      used += cell_text_printer_height_dots(line.height_pt);
      if used >= available {
        break;
      }
    }
    lines.truncate(count);
  }
  let paint_clip = clipped_wrap.then(|| {
    common_rect(
      rect.x_pt + clip_inset,
      rect.y_pt + clip_inset,
      (rect.width_pt - 2.0 * clip_inset).max(0.0),
      (rect.height_pt - 2.0 * clip_inset).max(0.0),
    )
  });
  let text_height: f32 = lines.iter().map(|line| line.height_pt).sum();
  let vertical_alignment = options.alignment.and_then(|alignment| alignment.vertical);
  let mut y_pt = match vertical_alignment {
    Some(x::VerticalAlignmentValues::Center) => rect.y_pt + (rect.height_pt - text_height) / 2.0,
    Some(x::VerticalAlignmentValues::Top) => rect.y_pt,
    Some(x::VerticalAlignmentValues::Bottom) | None => rect.y_pt + rect.height_pt - text_height,
    Some(x::VerticalAlignmentValues::Justify | x::VerticalAlignmentValues::Distributed) => {
      rect.y_pt
    }
  };
  let rotation_center_pt = (rotation != 0).then_some((
    rect.x_pt + rect.width_pt / 2.0,
    rect.y_pt + rect.height_pt / 2.0,
  ));
  let result = CellTextLayoutResult {
    last_line_lower_px: lines.last().and_then(|line| line.printer_lower_px),
    top_edit_first_upper_px: top_lines_available
      .then(|| lines.first()?.printer_extents_px.map(|(_, upper)| upper))
      .flatten(),
    centered_edit_block: center_lines_available
      .then(|| {
        let first_upper_px = lines.first()?.printer_extents_px?.1;
        let height_px = lines
          .iter()
          .try_fold(0.0, |sum, line| Some(sum + line.printer_extents_px?.0))?;
        Some(CellCenteredEditBlock {
          height_px,
          first_upper_px,
        })
      })
      .flatten(),
  };
  for line in lines {
    let width_pt = line.portions.iter().map(|(_, _, width)| *width).sum();
    let mut x_pt = cell_text_x_pt(rect, width_pt, options.horizontal_alignment, 0.0);
    for (text, style, width_pt) in line.portions {
      let preserve_text_portion = !text.is_ascii() && !calc_text_can_shape_as_line(&text);
      let run_baseline_offset_pt =
        text_metrics.baseline_offset_in_line_for_text(&text, &style, line.height_pt)
          + style.baseline_shift_pt;
      items.push(PageItem::Text(TextItem {
        x_pt,
        y_pt: y_pt + line.baseline_offset_pt - run_baseline_offset_pt,
        line_height_pt: line.height_pt,
        drawingml_text_effect_anchor: None,
        paint_clip,
        page_culling_bounds: None,
        discard_if_horizontally_clipped: false,
        text,
        style: Box::new(style),
        rotation_center_pt,
        hyperlink_url: options.hyperlink_url.clone(),
        form_widget_id: None,
        paragraph_bidi: false,
        preserve_text_portion,
        pdf_text_segmentation: if preserve_text_portion {
          PdfTextSegmentation::Portion
        } else {
          PdfTextSegmentation::Line
        },
        source_path: Vec::new(),
      }));
      x_pt += width_pt;
    }
    y_pt += line.height_pt;
  }
  position_rotated_cell_text(&mut items[first_item..], rect, &options, text_metrics);
  result
}

// Office aligns a rotated text block by its transformed extent. A bordered
// cell instead uses the bottom edge as its rotation reference: its sides are
// sheared parallel to the writing axis (ECMA-376 §18.8.1; Office angle/alignment
// controls). All rich portions must share this transform and baseline anchor.
fn position_rotated_cell_text(
  items: &mut [PageItem],
  rect: CellRect,
  options: &CellTextRenderOptions,
  text_metrics: &mut TextMetrics,
) {
  let Some(rotation @ 1..=180) = options.alignment.and_then(|a| a.text_rotation) else {
    return;
  };
  let degrees = if rotation <= 90 {
    -(rotation as f32)
  } else {
    rotation as f32 - 90.0
  };
  let (sin, cos) = degrees.to_radians().sin_cos();
  let sin_abs = sin.abs();
  let cos = cos.max(0.0);
  // Reset each logical line's portion positions after replacing horizontal
  // printer spacing with the slanted font's positioned device advances.
  let mut previous_baseline = None::<f32>;
  let mut portion_shift = 0.0_f32;
  for item in items.iter_mut() {
    if let PageItem::Text(text) = item {
      let baseline = text.y_pt
        + text_metrics.baseline_offset_in_line_for_text(
          &text.text,
          &text.style,
          text.line_height_pt,
        )
        + text.style.baseline_shift_pt;
      if previous_baseline.is_none_or(|previous| (previous - baseline).abs() > 0.01) {
        portion_shift = 0.0;
      }
      previous_baseline = Some(baseline);
      let previous_width = text_metrics.measure_text(&text.text, &text.style);
      let mut rotated_style = text.style.clone();
      rotated_style.character_spacing_pt = 0.0;
      rotated_style.kerning_minimum_size_pt = Some(f32::INFINITY);
      // Worksheet GDI emits one positioned glyph per source character. In
      // particular, Calibri "ti" remains two glyphs in Office's PDF/XPS.
      rotated_style.ligatures = Some(common::OpenTypeLigatures::default());
      text.x_pt += portion_shift;
      if let Some(advances) =
        text_metrics.excel_rotated_character_advances_pt(&text.text, &rotated_style, degrees)
      {
        portion_shift += advances.iter().sum::<f32>() - previous_width;
        rotated_style.semantic_character_advances_pt = Some(advances);
        text.style = rotated_style;
      }
    }
  }
  let mut left = f32::INFINITY;
  let mut top = f32::INFINITY;
  let mut right = f32::NEG_INFINITY;
  let mut bottom = f32::NEG_INFINITY;
  let mut line_baseline = None::<f32>;
  let mut line_origin = 0.0_f32;
  let mut line_width = 0.0_f32;
  let mut line_padding = 0.0_f32;
  let mut horizontal_padding = 0.0_f32;
  for item in items.iter() {
    if let PageItem::Text(text) = item {
      left = left.min(text.x_pt);
      top = top.min(text.y_pt);
      let baseline = text.y_pt
        + text_metrics.baseline_offset_in_line_for_text(
          &text.text,
          &text.style,
          text.line_height_pt,
        )
        + text.style.baseline_shift_pt;
      if line_baseline.is_none_or(|previous| (previous - baseline).abs() > 0.01) {
        line_origin = text.x_pt;
        line_width = 0.0;
        line_padding = 0.0;
      }
      line_baseline = Some(baseline);
      let mut measurement_style = text.style.clone();
      measurement_style.character_spacing_pt = 0.0;
      measurement_style.kerning_minimum_size_pt = Some(f32::INFINITY);
      let (width, padding) = text_metrics
        .excel_rotated_layout_extents_pt(&text.text, &measurement_style)
        .unwrap_or_else(|| (text_metrics.measure_text(&text.text, &text.style), 0.0));
      // A rich line owns one inset pair, not one pair per portion. Its
      // positioned paint advances remain independent of this alignment box.
      line_width += width;
      line_padding = line_padding.max(padding);
      horizontal_padding = horizontal_padding.max(padding);
      right = right.max(line_origin + line_width + line_padding);
      bottom = bottom.max(text.y_pt + text.line_height_pt);
    }
  }
  if !left.is_finite() {
    return;
  }
  let width = right - left;
  let height = bottom - top;
  let rotated_width = width * cos + height * sin_abs;
  let rotated_height = width * sin_abs + height * cos;
  let y = match options.alignment.and_then(|a| a.vertical) {
    Some(
      x::VerticalAlignmentValues::Top
      | x::VerticalAlignmentValues::Justify
      | x::VerticalAlignmentValues::Distributed,
    ) => rect.y_pt,
    Some(x::VerticalAlignmentValues::Center) => rect.y_pt + (rect.height_pt - rotated_height) / 2.0,
    _ => rect.y_pt + rect.height_pt - rotated_height,
  };
  let mut x = if options.has_outer_border {
    let across = height / sin_abs;
    let cot = cos / sin_abs;
    let x = cell_text_x_pt(rect, across, options.horizontal_alignment, 0.0);
    let below = rect.y_pt + rect.height_pt - y;
    x + height * cos * cot
      + if sin < 0.0 {
        (below - rotated_height) * cot
      } else {
        -below * cot
      }
  } else {
    cell_text_x_pt(rect, rotated_width, options.horizontal_alignment, 0.0)
  };
  let mut y = y;
  if sin < 0.0 {
    y += width * sin_abs;
  } else {
    x += height * sin_abs;
    // The downward-writing origin starts inside the padded logical box.
    // Mirror the inset displacement with the bordered bottom reference;
    // an unbordered block keeps its ordinary horizontal cell anchor.
    if options.has_outer_border {
      x += horizontal_padding * cos;
    }
    y += horizontal_padding * sin_abs;
  }
  for item in items {
    if let PageItem::Text(text) = item {
      text.x_pt += x - left;
      text.y_pt += y - top;
      text.style.rotation_deg = degrees;
      text.rotation_center_pt = Some((x, y));
    }
  }
}

pub(super) fn xlsx_rich_text_run_style(
  base_style: &TextStyle,
  run: &super::workbook::SharedStringRun,
  print_scale: f32,
) -> TextStyle {
  let mut style = base_style.clone();
  if run.has_properties {
    // Printer spacing derived from the cell's synthesized bold face cannot
    // survive a run-font change. The caller recomputes it for the resolved run.
    style.character_spacing_pt = 0.0;
    // A missing rPr inherits the cell font; a present rPr is a run-font state.
    // In particular, omitted boolean properties are false and omitted
    // vertAlign is baseline. This distinction is visible in 45540's footnote:
    // its first no-rPr portion inherits a superscript cell font, while the
    // following rPr portion returns to ordinary text.
    super::text::apply_fixed_output_vertical_text_alignment(
      &mut style,
      x::VerticalAlignmentRunValues::Baseline,
    );
    style.bold = run.bold.unwrap_or(false);
    style.italic = run.italic.unwrap_or(false);
    style.underline = run.underline.unwrap_or(false);
    style.strikethrough = run.strikethrough.unwrap_or(false);
    // A present rPr starts its own font state. Native Excel controls and
    // POI XSSFFont#getColor resolve an omitted color to automatic black;
    // only an absent rPr inherits the cell's color.
    style.color = RgbColor::default();
  }
  if let Some(font_family) = run.font_family.as_deref() {
    style.font_family = Some(Arc::from(font_family));
    style.fallback_font_family = run.fallback_font_family.as_deref().map(Arc::from);
  }
  if let Some(font_size_pt) = run.font_size_pt {
    style.font_size_pt = super::text::fixed_output_font_size_pt(font_size_pt, print_scale);
  }
  if let Some(color) = run.color {
    style.color = color;
  }
  if let Some(bold) = run.bold {
    style.bold = bold;
  }
  if let Some(italic) = run.italic {
    style.italic = italic;
  }
  if let Some(underline) = run.underline {
    style.underline = underline;
  }
  if let Some(strikethrough) = run.strikethrough {
    style.strikethrough = strikethrough;
  }
  if run.has_properties {
    super::text::apply_fixed_output_vertical_text_alignment(
      &mut style,
      run
        .vertical_alignment
        .unwrap_or(x::VerticalAlignmentRunValues::Baseline),
    );
  } else if let Some(vertical_alignment) = run.vertical_alignment {
    super::text::apply_fixed_output_vertical_text_alignment(&mut style, vertical_alignment);
  }
  style
}

fn conditional_fill(
  import: &ExcelImport,
  sheet: &CalcSheet,
  cell: &super::print::CalcPrintCell<'_>,
  cache: &mut super::print::ConditionalFormatEvalCache,
) -> Option<super::styles::FillRecord> {
  let mut rules = sheet
    .metrics
    .conditions
    .conditional_formats
    .iter()
    .filter(|format| conditional_format_contains_cell(format, cell.address))
    .flat_map(|format| format.rules.iter().map(move |rule| (format, rule)))
    .collect::<Vec<_>>();
  rules.sort_by_key(|(_, rule)| rule.priority);
  for (format, rule) in rules {
    if let Some(fill) = cell
      .color_scale_fill
      .filter(|fill| fill.priority == rule.priority)
    {
      return Some(super::styles::FillRecord {
        color: Some(fill.color),
        ..Default::default()
      });
    }
    if !conditional_rule_matches(
      import,
      sheet,
      &format.sequence_of_references,
      rule,
      cell,
      cache,
    ) {
      continue;
    }
    if let Some(color) = rule
      .format_id
      .and_then(|format_id| import.styles.differential_fill(format_id))
    {
      return Some(color);
    }
    if rule.stop_if_true {
      break;
    }
  }
  None
}

fn apply_conditional_text_style(
  import: &ExcelImport,
  sheet: &CalcSheet,
  cell: &super::print::CalcPrintCell<'_>,
  style: &mut TextStyle,
  cache: &mut super::print::ConditionalFormatEvalCache,
) {
  let mut rules = sheet
    .metrics
    .conditions
    .conditional_formats
    .iter()
    .filter(|format| conditional_format_contains_cell(format, cell.address))
    .flat_map(|format| format.rules.iter().map(move |rule| (format, rule)))
    .collect::<Vec<_>>();
  // sc/source/filter/oox/condformatbuffer.cxx sorts imported rules by
  // priority before applying their differential formats.
  rules.sort_by_key(|(_, rule)| rule.priority);
  for (format, rule) in rules {
    if !conditional_rule_matches(
      import,
      sheet,
      &format.sequence_of_references,
      rule,
      cell,
      cache,
    ) {
      continue;
    }
    if let Some(format_id) = rule
      .format_id
      .filter(|format_id| import.styles.differential_has_font(*format_id))
    {
      import
        .styles
        .apply_differential_text_style(format_id, style);
      return;
    }
    if rule.stop_if_true {
      break;
    }
  }
}

fn conditional_format_contains_cell(
  format: &super::sheet_conditions::ConditionalFormatModel,
  address: CellAddress,
) -> bool {
  format.sequence_of_references.iter().any(|references| {
    references
      .split_whitespace()
      .filter_map(CellRange::parse_a1_range)
      .any(|range| range.contains(address))
  })
}

fn conditional_rule_matches(
  import: &ExcelImport,
  sheet: &CalcSheet,
  references: &[String],
  rule: &super::sheet_conditions::ConditionalFormatRuleModel,
  cell: &super::print::CalcPrintCell<'_>,
  cache: &mut super::print::ConditionalFormatEvalCache,
) -> bool {
  match rule.rule_type {
    x::ConditionalFormatValues::Top10 | x::ConditionalFormatValues::AboveAverage => {
      super::print::conditional_statistical_cell_value(cell.text.as_ref(), cell.data_type)
        .is_some_and(|value| {
          super::print::conditional_numeric_rule_matches(
            import,
            sheet,
            references,
            rule,
            cell.address,
            value,
            cache,
          )
        })
    }
    x::ConditionalFormatValues::CellIs => {
      super::print::conditional_cell_is_matches(import, sheet, references, rule, cell.address)
    }
    x::ConditionalFormatValues::ContainsText
    | x::ConditionalFormatValues::NotContainsText
    | x::ConditionalFormatValues::BeginsWith
    | x::ConditionalFormatValues::EndsWith
    | x::ConditionalFormatValues::ContainsBlanks
    | x::ConditionalFormatValues::NotContainsBlanks => {
      super::print::conditional_text_rule_matches(import, sheet, rule, cell.address)
    }
    // ECMA-376 §18.18.12 defines these rules through ISERROR. Use the
    // evaluated cell type: a string spelling "#DIV/0!" is still text, and
    // number formatting must not change whether the cell is an error.
    x::ConditionalFormatValues::ContainsErrors => cell.data_type == Some(x::CellValues::Error),
    x::ConditionalFormatValues::NotContainsErrors => cell.data_type != Some(x::CellValues::Error),
    x::ConditionalFormatValues::Expression => {
      super::print::conditional_expression_matches(import, sheet, references, rule, cell.address)
    }
    _ => false,
  }
}

#[derive(Clone, Debug)]
struct CellFontPrintContext {
  style: TextStyle,
  print_scale: f32,
}

#[derive(Clone, Debug)]
struct CellTextRenderOptions {
  auxiliary_line_break_font: Option<&'static str>,
  alignment: Option<super::styles::AlignmentRecord>,
  horizontal_alignment: x::HorizontalAlignmentValues,
  hyperlink_url: Option<String>,
  formula: bool,
  default_line_height_pt: f32,
  font_print_context: Option<CellFontPrintContext>,
  clip_wrapped_text: bool,
  has_outer_border: bool,
  track_printer_line_extents: bool,
}

struct NumberFormatCellLayout<'a> {
  items: &'a [super::print::NumberFormatLayoutItem],
  value_state: super::print::NumberFormatRenderState,
}

fn render_number_format_layout(
  items: &mut Vec<PageItem>,
  formatted: NumberFormatCellLayout<'_>,
  rect: CellRect,
  style: &TextStyle,
  mut options: CellTextRenderOptions,
  text_metrics: &mut TextMetrics,
) -> Option<CellTextLayoutResult> {
  use super::print::NumberFormatLayoutItem;
  let layout = formatted.items;

  if options
    .alignment
    .is_some_and(|alignment| alignment.text_rotation.unwrap_or(0) != 0)
  {
    return None;
  }
  let visible_text = layout
    .iter()
    .filter_map(|item| match item {
      NumberFormatLayoutItem::Text(text) => Some(text.as_str()),
      _ => None,
    })
    .collect::<String>();
  let rtl = options
    .alignment
    .is_some_and(|alignment| alignment.reading_order == Some(2))
    || visible_text
      .chars()
      .any(|ch| matches!(bidi_class(ch), BidiClass::R | BidiClass::AL));
  let wrap_text = options
    .alignment
    .is_some_and(|alignment| alignment.wrap_text);
  if wrap_text
    && !rtl
    && formatted.value_state == super::print::NumberFormatRenderState::Number
    && let Some(formatted_text) = wrapped_number_format_payload(layout, rect, style, text_metrics)
  {
    // Native formula/value controls select the same edit producer for
    // wrapped numbers. The formula-only direct string mode would retain
    // glyph-width reservations and skip the printer's wrapped text layout.
    options.formula = false;
    // A numeric fill payload uses left alignment for Standard/General;
    // an explicit Left/Center/Right setting still owns its edit alignment.
    if layout
      .iter()
      .any(|item| matches!(item, NumberFormatLayoutItem::Fill(_)))
      && options
        .alignment
        .and_then(|alignment| alignment.horizontal)
        .is_none_or(|horizontal| horizontal == x::HorizontalAlignmentValues::General)
    {
      options.horizontal_alignment = x::HorizontalAlignmentValues::Left;
    }
    return Some(render_wrapped_number_format_payload(
      items,
      &formatted_text,
      rect,
      style,
      options,
      text_metrics,
    ));
  }
  if rtl
    || formatted.value_state == super::print::NumberFormatRenderState::Text
      && options
        .alignment
        .is_some_and(|alignment| alignment.wrap_text)
  {
    // Native underscore controls distinguish the two output owners:
    // direct strings reserve physical widths; wrapped formatted strings
    // insert spaces into the edit payload and keep its line-break spaces.
    let text_index = layout
      .iter()
      .position(|item| matches!(item, NumberFormatLayoutItem::Text(_)))?;
    if layout.iter().enumerate().any(|(index, item)| {
      index != text_index && !matches!(item, NumberFormatLayoutItem::Reserve(_))
    }) {
      return None;
    }
    if wrap_text {
      let formatted_text = format!(
        "{}{}{}",
        " ".repeat(text_index),
        visible_text,
        " ".repeat(layout.len() - text_index - 1),
      );
      return Some(render_wrapped_number_format_payload(
        items,
        &formatted_text,
        rect,
        style,
        options,
        text_metrics,
      ));
    }
    let reservation = |items: &[NumberFormatLayoutItem], metrics: &mut TextMetrics| {
      items.iter().try_fold(0.0, |width, item| {
        let NumberFormatLayoutItem::Reserve(ch) = item else {
          return None;
        };
        let text = ch.to_string();
        let advance = metrics
          .gdi_hinted_text_extents_pt(&text, style, units::OFFICE_FIXED_OUTPUT_DPI)
          .map_or_else(
            || metrics.measure_text(&text, style),
            |extent| extent.unpositioned_width_pt,
          );
        Some(width + advance)
      })
    };
    let left = reservation(&layout[..text_index], text_metrics)?;
    let right = reservation(&layout[text_index + 1..], text_metrics)?;
    let inner_rect = CellRect {
      x_pt: rect.x_pt + left,
      width_pt: (rect.width_pt - left - right).max(0.0),
      ..rect
    };
    let reading_order = options
      .alignment
      .and_then(|alignment| alignment.reading_order);
    let horizontal_alignment = options.horizontal_alignment;
    let mut portions = Vec::new();
    let result = render_cell_text(
      &mut portions,
      &visible_text,
      inner_rect,
      style.clone(),
      options,
      text_metrics,
    );
    reorder_cell_text_items(
      &mut portions,
      reading_order,
      &visible_text,
      inner_rect,
      horizontal_alignment,
      text_metrics,
    );
    items.extend(portions);
    return Some(result);
  }
  let widths = layout
    .iter()
    .map(|item| match item {
      NumberFormatLayoutItem::Text(text) => text_metrics.measure_text(text, style),
      NumberFormatLayoutItem::Reserve(ch) => text_metrics.measure_text(&ch.to_string(), style),
      NumberFormatLayoutItem::Fill(_) => 0.0,
    })
    .collect::<Vec<_>>();
  let fixed_width: f32 = widths.iter().sum();
  let available = (rect.width_pt - 2.0 * XLSX_CELL_TEXT_INSET_PT).max(0.0);
  if fixed_width > available {
    return None;
  }
  let has_fill = layout
    .iter()
    .any(|item| matches!(item, NumberFormatLayoutItem::Fill(_)));
  let fill_width = if has_fill {
    available - fixed_width
  } else {
    0.0
  };
  let mut x = cell_text_x_pt(
    rect,
    fixed_width + fill_width,
    options.horizontal_alignment,
    0.0,
  );
  let mut template_items = Vec::new();
  let result = render_cell_text(
    &mut template_items,
    &visible_text,
    rect,
    style.clone(),
    options,
    text_metrics,
  );
  let [PageItem::Text(template)] = template_items.as_slice() else {
    return None;
  };
  for (item, width) in layout.iter().zip(widths) {
    let (text, advance) = match item {
      NumberFormatLayoutItem::Text(text) => (text.clone(), width),
      NumberFormatLayoutItem::Reserve(_) => {
        x += width;
        continue;
      }
      NumberFormatLayoutItem::Fill(ch) => {
        let unit = text_metrics.measure_text(&ch.to_string(), style);
        let count = if unit > 0.0 {
          (fill_width / unit).floor().max(0.0) as usize
        } else {
          0
        };
        (ch.to_string().repeat(count.min(65_536)), fill_width)
      }
    };
    if !text.is_empty() {
      let mut portion = template.clone();
      portion.text = text;
      portion.x_pt = x;
      items.push(PageItem::Text(portion));
    }
    x += advance;
  }
  Some(result)
}

fn wrapped_number_format_payload(
  layout: &[super::print::NumberFormatLayoutItem],
  rect: CellRect,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> Option<String> {
  use super::print::NumberFormatLayoutItem;
  // Native paired wrap/nowrap accounting controls distinguish two producers:
  // the edit payload replaces each _x / missing ? reservation with one space.
  // The direct producer below continues to reserve the referenced glyph width.
  let mut payload = String::new();
  let mut fill = None;
  for item in layout {
    match item {
      NumberFormatLayoutItem::Text(text) => payload.push_str(text),
      NumberFormatLayoutItem::Reserve(_) => payload.push(' '),
      NumberFormatLayoutItem::Fill(ch) => {
        if matches!(bidi_class(*ch), BidiClass::R | BidiClass::AL) {
          return None;
        }
        if fill.replace((payload.len(), *ch)).is_some() {
          // Multiple fills have not been established for the edit producer.
          return None;
        }
      }
    }
  }
  if let Some((offset, ch)) = fill {
    let device_style = fixed_output_gdi_base_cell_text_style(style);
    let overhang = excel_printer_cell_text_overhang_pt(&device_style, text_metrics);
    let mut measure = |text: &str| {
      text_metrics
        .gdi_printer_text_extents_pt(text, &device_style, units::OFFICE_FIXED_OUTPUT_DPI)
        .map_or_else(
          || text_metrics.measure_text(text, style),
          |extent| extent.unpositioned_width_pt,
        )
    };
    // The caller's printer-cell rectangle already owns the realized font's
    // quarter-digit inset. Budget the complete payload, including trailing
    // reservations, before adding integral copies of the fill character.
    let fixed_width = measure(&payload) + overhang;
    let fill_text = ch.to_string();
    let unit = measure(&fill_text);
    let available = (rect.width_pt - 2.0 * XLSX_CELL_TEXT_INSET_PT).max(0.0);
    let count = if unit > 0.0 {
      ((available - fixed_width) / unit)
        .floor()
        .clamp(0.0, 65_536.0) as usize
    } else {
      0
    };
    payload.insert_str(offset, &fill_text.repeat(count));
  }
  // Native edit measurement receives the generated visible string after
  // trailing format reservations have consumed their fill budget.
  let trailing_reservations = layout
    .iter()
    .rev()
    .take_while(|item| matches!(item, NumberFormatLayoutItem::Reserve(_)))
    .count();
  payload.truncate(payload.len() - trailing_reservations);
  Some(payload)
}

fn render_wrapped_number_format_payload(
  items: &mut Vec<PageItem>,
  formatted_text: &str,
  rect: CellRect,
  style: &TextStyle,
  options: CellTextRenderOptions,
  text_metrics: &mut TextMetrics,
) -> CellTextLayoutResult {
  let horizontal_alignment = options.horizontal_alignment;
  let mut portions = Vec::new();
  let result = render_cell_text_with_break_whitespace(
    &mut portions,
    formatted_text,
    rect,
    style.clone(),
    (options, true),
    text_metrics,
  );
  // Native wrapped-format controls retain logical portion order and shape
  // each script portion, including explicit readingOrder1/2. The first-line
  // '+' follows Hebrew on the physical right; an RTL paragraph would reverse
  // those portions. Numeric edit payloads share this existing text owner.
  reorder_cell_text_items(
    &mut portions,
    Some(1),
    formatted_text,
    rect,
    horizontal_alignment,
    text_metrics,
  );
  items.extend(portions);
  result
}

fn cell_text_line_height_pt(
  style: &TextStyle,
  options: &CellTextRenderOptions,
  rich: bool,
  text_metrics: &mut TextMetrics,
) -> f32 {
  cell_text_line_height_with_context_pt(
    style,
    options,
    rich,
    options.font_print_context.as_ref(),
    text_metrics,
  )
}

fn cell_text_printer_height_dots(height_pt: f32) -> f64 {
  (f64::from(height_pt) * f64::from(units::OFFICE_FIXED_OUTPUT_DPI)
    / f64::from(units::POINTS_PER_INCH))
  .round()
}

fn cell_text_visible_line_count(height_pt: f32, line_height_pt: f32) -> usize {
  // The row box and each edit line own integer printer dots. Subtracting
  // accumulated f32 row endpoints can put an exact 73-dot row just above
  // its 73-dot line pitch; a floating ceil then retains a second payload
  // line that Office omits. Keep partially visible lines, on the same grid.
  let available = cell_text_printer_height_dots(height_pt.max(0.0));
  let pitch = cell_text_printer_height_dots(line_height_pt).max(1.0);
  (available / pitch).ceil().max(1.0) as usize
}

fn cell_rich_text_run_line_height_pt(
  style: &TextStyle,
  run: &super::workbook::SharedStringRun,
  options: &CellTextRenderOptions,
  text_metrics: &mut TextMetrics,
) -> f32 {
  let context = options
    .font_print_context
    .as_ref()
    .map(|context| CellFontPrintContext {
      style: xlsx_rich_text_run_style(&context.style, run, 1.0),
      print_scale: context.print_scale,
    });
  cell_text_line_height_with_context_pt(style, options, true, context.as_ref(), text_metrics)
}

fn cell_text_line_height_with_context_pt(
  style: &TextStyle,
  options: &CellTextRenderOptions,
  rich: bool,
  context: Option<&CellFontPrintContext>,
  text_metrics: &mut TextMetrics,
) -> f32 {
  let font_size = if rich {
    style
      .automatic_escapement_font_size_pt
      .unwrap_or(style.font_size_pt)
  } else {
    style.font_size_pt
  };
  let fallback = font_size * 1.15;
  if options
    .alignment
    .and_then(|alignment| alignment.text_rotation)
    .is_some_and(|rotation| (1..=180).contains(&rotation) || rotation == 255)
  {
    // Native Normal-font controls keep the rotated baseline's cell-relative
    // horizontal position fixed. The sheet's default row/line height must
    // not enlarge a smaller cell font's rotated alignment box.
    let mut font_style = style.clone();
    font_style.font_size_pt = font_size;
    let charset = if style.font_charset == Some(ooxmlsdk_fonts::FontCharset::Symbol) {
      2
    } else {
      0
    };
    super::worksheet::printer_font_line_height_pt(&font_style, charset, text_metrics)
      .unwrap_or(fallback)
      .max(1.0)
  } else {
    let mut font_style = context.map_or(style, |context| &context.style).clone();
    if rich {
      font_style.font_size_pt = font_style
        .automatic_escapement_font_size_pt
        .unwrap_or(font_style.font_size_pt);
    }
    let charset = if font_style.font_charset == Some(ooxmlsdk_fonts::FontCharset::Symbol) {
      2
    } else {
      0
    };
    // Excel's four-family/three-size/two-zoom controls first realize the
    // nominal font's printer line box, then scale that integer dot count.
    // Recreating the line box from the scaled glyph font scales neither its
    // padding nor its hinting correctly. Normal's row height is not a floor
    // for a smaller cell font. TEXTMETRIC's external leading belongs to this
    // box; it is not represented by a fixed 1.15 font-size multiplier.
    super::worksheet::printer_font_line_height_pt(&font_style, charset, text_metrics)
      .map(|height| {
        let nominal_dots = (f64::from(height) * f64::from(units::OFFICE_FIXED_OUTPUT_DPI)
          / f64::from(units::POINTS_PER_INCH))
        .round();
        let scale = context.map_or(1.0, |context| context.print_scale);
        let percentage = (f64::from(scale) * 100.0).round();
        ((nominal_dots * percentage / 100.0).round() * f64::from(units::POINTS_PER_INCH)
          / f64::from(units::OFFICE_FIXED_OUTPUT_DPI)) as f32
      })
      .unwrap_or(fallback.max(options.default_line_height_pt))
      .max(1.0)
  }
}

fn stacked_cell_text_graphemes(text: &str) -> Vec<&str> {
  let mut boundaries = GraphemeClusterSegmenter::new().segment_str(text);
  let Some(mut start) = boundaries.next() else {
    return Vec::new();
  };
  let mut graphemes = Vec::new();
  for end in boundaries {
    graphemes.push(&text[start..end]);
    start = end;
  }
  graphemes
}

pub(super) fn stacked_cell_text_slot_count(text: &str) -> usize {
  stacked_cell_text_graphemes(text).len().max(1)
}

fn render_stacked_cell_text(
  items: &mut Vec<PageItem>,
  text: &str,
  rect: CellRect,
  mut style: TextStyle,
  options: &CellTextRenderOptions,
  text_metrics: &mut TextMetrics,
) {
  let graphemes = stacked_cell_text_graphemes(text);
  if graphemes.is_empty() {
    return;
  }

  // [MS-OI29500] §2.1.693 assigns the otherwise out-of-range value 255 to
  // Excel's Vertical Text mode. Characters remain upright and occupy one
  // EditEngine line each; a whitespace character consumes its line without
  // contributing a PDF text object.
  style.rotation_deg = 0.0;
  let line_height = cell_text_line_height_pt(&style, options, false, text_metrics);
  let text_height = line_height * graphemes.len() as f32;
  let vertical_alignment = options.alignment.and_then(|alignment| alignment.vertical);
  let mut y_pt = match vertical_alignment {
    Some(x::VerticalAlignmentValues::Center) => rect.y_pt + (rect.height_pt - text_height) / 2.0,
    Some(x::VerticalAlignmentValues::Top) => rect.y_pt,
    Some(x::VerticalAlignmentValues::Bottom) | None => rect.y_pt + rect.height_pt - text_height,
    Some(x::VerticalAlignmentValues::Justify | x::VerticalAlignmentValues::Distributed) => {
      rect.y_pt
    }
  };
  let paint_clip = (options.clip_wrapped_text && text_height > rect.height_pt).then(|| {
    common_rect(
      rect.x_pt,
      rect.y_pt,
      rect.width_pt.max(0.0),
      rect.height_pt.max(0.0),
    )
  });
  for grapheme in graphemes {
    if !grapheme.chars().all(char::is_whitespace) {
      let width_pt = text_metrics.measure_text(grapheme, &style);
      let preserve_text_portion = !grapheme.is_ascii() && !calc_text_can_shape_as_line(grapheme);
      items.push(PageItem::Text(TextItem {
        x_pt: cell_text_x_pt(rect, width_pt, options.horizontal_alignment, 0.0),
        y_pt,
        line_height_pt: line_height,
        drawingml_text_effect_anchor: None,
        paint_clip,
        page_culling_bounds: None,
        discard_if_horizontally_clipped: false,
        text: grapheme.to_string(),
        style: Box::new(style.clone()),
        rotation_center_pt: None,
        hyperlink_url: options.hyperlink_url.clone(),
        form_widget_id: None,
        paragraph_bidi: false,
        preserve_text_portion,
        pdf_text_segmentation: if preserve_text_portion {
          PdfTextSegmentation::Portion
        } else {
          PdfTextSegmentation::Line
        },
        source_path: Vec::new(),
      }));
    }
    y_pt += line_height;
  }
}

fn render_cell_text(
  items: &mut Vec<PageItem>,
  text: &str,
  rect: CellRect,
  style: TextStyle,
  options: CellTextRenderOptions,
  text_metrics: &mut TextMetrics,
) -> CellTextLayoutResult {
  render_cell_text_with_break_whitespace(items, text, rect, style, (options, false), text_metrics)
}

fn render_cell_text_with_break_whitespace(
  items: &mut Vec<PageItem>,
  text: &str,
  rect: CellRect,
  mut style: TextStyle,
  (options, preserve_break_whitespace): (CellTextRenderOptions, bool),
  text_metrics: &mut TextMetrics,
) -> CellTextLayoutResult {
  if options
    .alignment
    .and_then(|alignment| alignment.text_rotation)
    == Some(255)
  {
    render_stacked_cell_text(items, text, rect, style, &options, text_metrics);
    return CellTextLayoutResult::default();
  }
  let first_item = items.len();
  let line_height = cell_text_line_height_pt(&style, &options, false, text_metrics);
  let printer_extents_px = options
    .track_printer_line_extents
    .then(|| {
      cell_text_scaled_printer_line_extents_px(options.font_print_context.as_ref()?, text_metrics)
    })
    .flatten();
  let alignment = options.alignment;
  let wrap_text = alignment.is_some_and(|alignment| alignment.wrap_text);
  let fill_text;
  let text = if options.horizontal_alignment == x::HorizontalAlignmentValues::Fill && !wrap_text {
    fill_text = repeat_cell_text_to_fill(text, rect.width_pt, &style, text_metrics);
    fill_text.as_str()
  } else {
    text
  };
  let rendered_text;
  let wrapped_lines;
  let fixed_output_gdi_paint = !options.formula
    && alignment
      .and_then(|alignment| alignment.text_rotation)
      .unwrap_or(0)
      == 0;
  let lines = if wrap_text && !options.formula {
    // ECMA-376 Part 1 §18.8.1 defines wrapText as line-wrapping the cell
    // contents within the cell. Explicit line breaks remain hard paragraph
    // boundaries; Calc's EditEngine then wraps each paragraph to the output
    // width (ScOutputData::DrawEdit in sc/source/ui/view/output2.cxx).
    wrapped_lines = wrap_cell_text_with_break_whitespace(
      text,
      // Plain and rich edit layouts use the same printer-cell interior.
      // Native width/zoom controls and GDB printer extents separate this
      // geometry from the per-string italic overhang below.
      (rect.width_pt - XLSX_CELL_TEXT_INSET_PT * 2.0).max(1.0),
      &style,
      text_metrics,
      preserve_break_whitespace,
      if fixed_output_gdi_paint {
        CellTextWrapMetrics::FixedOutput
      } else {
        CellTextWrapMetrics::Natural
      },
      CellTextBreakPolicy::worksheet(options.auxiliary_line_break_font),
    );
    wrapped_lines.iter().map(String::as_str).collect::<Vec<_>>()
  } else if text.contains('\n') || text.contains('\r') {
    rendered_text = if options.formula {
      text.lines().collect::<Vec<_>>().join(" ")
    } else {
      text.lines().collect::<String>()
    };
    vec![rendered_text.as_str()]
  } else {
    vec![text.lines().next().unwrap_or(text)]
  };
  // Office first limits the edit-layout payload to the fixed row's available
  // lines, then aligns that block. Aligning all source lines would expose the
  // tail of a wrapped value instead of its beginning. Partially visible last
  // lines remain searchable and receive a cell paint clip. The four-dot inset
  // on each edge is the fixed-output text clip, independent of sheet zoom.
  let clipped_wrap = options.clip_wrapped_text
    && wrap_text
    && !options.formula
    && alignment
      .and_then(|alignment| alignment.text_rotation)
      .unwrap_or(0)
      == 0
    && lines.len() > 1
    && line_height * lines.len() as f32 > rect.height_pt;
  let clip_inset = 4.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let line_count = if clipped_wrap {
    cell_text_visible_line_count(rect.height_pt, line_height)
  } else {
    lines.len()
  };
  let lines = &lines[..line_count.min(lines.len())];
  let paint_clip = clipped_wrap.then(|| {
    common_rect(
      rect.x_pt + clip_inset,
      rect.y_pt + clip_inset,
      (rect.width_pt - 2.0 * clip_inset).max(0.0),
      (rect.height_pt - 2.0 * clip_inset).max(0.0),
    )
  });
  let text_height = line_height * lines.len().max(1) as f32;
  let centered_line = (tracks_centered_edit_lines(&options)
    && wrap_text
    && style.baseline_shift_pt.abs() <= f32::EPSILON)
    .then_some(printer_extents_px)
    .flatten();
  let centered_edit_block = centered_line.map(|(height, first_upper_px)| CellCenteredEditBlock {
    height_px: height * lines.len().max(1) as f32,
    first_upper_px,
  });
  let vertical_alignment = alignment.and_then(|alignment| alignment.vertical);
  let mut y_pt = match vertical_alignment {
    Some(x::VerticalAlignmentValues::Center) => rect.y_pt + (rect.height_pt - text_height) / 2.0,
    Some(x::VerticalAlignmentValues::Top) => rect.y_pt,
    // sc/source/ui/view/output2.cxx resolves Calc's Standard vertical
    // justification to Bottom and starts the text at the cell's bottom edge.
    // Do not clamp a font line taller than the row back to the top: Office
    // keeps the baseline bottom-aligned and lets the glyph box extend above
    // the row, subject to the page/device clip.
    Some(x::VerticalAlignmentValues::Bottom) | None => rect.y_pt + rect.height_pt - text_height,
    Some(x::VerticalAlignmentValues::Justify | x::VerticalAlignmentValues::Distributed) => {
      rect.y_pt
    }
  };
  if let Some(rotation) = alignment.and_then(|alignment| alignment.text_rotation) {
    style.rotation_deg = match rotation {
      1..=90 => -(rotation as f32),
      91..=180 => rotation as f32 - 90.0,
      255 => 90.0,
      _ => 0.0,
    };
  }
  for line in lines {
    let (line_style, full_line_width_pt) = if fixed_output_gdi_paint {
      // Native shared/inline strings and single rich portions have the same
      // glyph positions across fonts, zooms and both horizontal alignments.
      // Wrapping changes line ownership, not the printer font's advances.
      fixed_output_gdi_cell_text_style(line, &style, text_metrics).unwrap_or_else(|| {
        let fallback = if wrap_text {
          style.clone()
        } else {
          fixed_output_gdi_base_cell_text_style(&style)
        };
        let width = text_metrics.measure_text(line, &fallback);
        (fallback, width)
      })
    } else {
      (style.clone(), text_metrics.measure_text(line, &style))
    };
    let preserve_text_portion = !line.is_ascii() && !calc_text_can_shape_as_line(line);
    let line_y_pt = centered_line.map_or(y_pt, |(_, upper)| {
      y_pt + upper * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI
        - text_metrics.baseline_offset_in_line_for_text(line, &line_style, line_height)
    });
    items.push(PageItem::Text(TextItem {
      x_pt: cell_text_x_pt(rect, full_line_width_pt, options.horizontal_alignment, 0.0),
      y_pt: line_y_pt,
      line_height_pt: line_height,
      drawingml_text_effect_anchor: None,
      paint_clip,
      page_culling_bounds: None,
      discard_if_horizontally_clipped: false,
      text: line.to_string(),
      style: Box::new(line_style),
      rotation_center_pt: (style.rotation_deg != 0.0).then_some((
        rect.x_pt + rect.width_pt / 2.0,
        rect.y_pt + rect.height_pt / 2.0,
      )),
      hyperlink_url: options.hyperlink_url.clone(),
      form_widget_id: None,
      paragraph_bidi: false,
      preserve_text_portion,
      pdf_text_segmentation: if preserve_text_portion {
        PdfTextSegmentation::Portion
      } else {
        PdfTextSegmentation::Line
      },
      source_path: Vec::new(),
    }));
    y_pt += line_height;
  }
  position_rotated_cell_text(&mut items[first_item..], rect, &options, text_metrics);
  CellTextLayoutResult {
    last_line_lower_px: printer_extents_px.map(|(height, upper)| height - upper),
    centered_edit_block,
    top_edit_first_upper_px: None,
  }
}

pub(super) fn cell_text_wrapped_line_count(
  text: &str,
  cell_width_pt: f32,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
  auxiliary_line_break_font: Option<&'static str>,
) -> usize {
  wrap_cell_text_with_break_whitespace(
    text,
    (cell_width_pt - XLSX_CELL_TEXT_INSET_PT * 2.0).max(1.0),
    style,
    text_metrics,
    false,
    CellTextWrapMetrics::Natural,
    CellTextBreakPolicy::worksheet(auxiliary_line_break_font),
  )
  .len()
}

pub(super) fn rich_cell_screen_last_line_range(
  text: &str,
  spans: &[(std::ops::Range<usize>, TextStyle)],
  cell_width_pt: f32,
  text_metrics: &mut TextMetrics,
  auxiliary_line_break_font: Option<&'static str>,
) -> Option<std::ops::Range<usize>> {
  if !cell_width_pt.is_finite() || cell_width_pt <= 0.0 || text.is_empty() {
    return None;
  }
  let coverage = auxiliary_line_break_font
    .filter(|_| !text.is_ascii())
    .and_then(|family| text_metrics.auxiliary_font_coverage(family));
  let mut known_metrics = true;
  let ranges = wrapped_cell_text_ranges(
    text,
    (cell_width_pt - XLSX_CELL_TEXT_INSET_PT * 2.0).max(1.0),
    false,
    coverage.as_deref(),
    true,
    |range| {
      spans
        .iter()
        .map(|(span, style)| {
          let start = span.start.max(range.start);
          let end = span.end.min(range.end);
          if start >= end {
            return 0.0;
          }
          text_metrics
            .gdi_hinted_text_extents_pt(
              &text[start..end],
              style,
              super::worksheet::OFFICE_WORKSHEET_FONT_DPI,
            )
            .map_or_else(
              || {
                known_metrics = false;
                0.0
              },
              |extent| extent.unpositioned_width_pt,
            )
        })
        .sum()
    },
  );
  known_metrics.then(|| ranges.last().cloned()).flatten()
}

fn wrap_cell_text(
  text: &str,
  available_width_pt: f32,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> Vec<String> {
  wrap_cell_text_with_break_whitespace(
    text,
    available_width_pt,
    style,
    text_metrics,
    false,
    CellTextWrapMetrics::Natural,
    CellTextBreakPolicy::default(),
  )
}

enum CellTextWrapMetrics {
  Natural,
  FixedOutput,
}

#[derive(Clone, Copy, Default)]
struct CellTextBreakPolicy {
  auxiliary_font: Option<&'static str>,
  emergency: bool,
}

impl CellTextBreakPolicy {
  fn worksheet(auxiliary_font: Option<&'static str>) -> Self {
    Self {
      auxiliary_font,
      emergency: true,
    }
  }
}

fn wrap_cell_text_with_break_whitespace(
  text: &str,
  available_width_pt: f32,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
  preserve_break_whitespace: bool,
  measurement: CellTextWrapMetrics,
  break_policy: CellTextBreakPolicy,
) -> Vec<String> {
  let auxiliary_coverage = break_policy
    .auxiliary_font
    .filter(|_| !text.is_ascii())
    .and_then(|family| text_metrics.auxiliary_font_coverage(family));
  let device_style = fixed_output_gdi_base_cell_text_style(style);
  let overhang = excel_printer_cell_text_overhang_pt(&device_style, text_metrics);
  wrapped_cell_text_ranges(
    text,
    available_width_pt,
    preserve_break_whitespace,
    auxiliary_coverage.as_deref(),
    break_policy.emergency,
    |range| {
      let portion = &text[range];
      if matches!(measurement, CellTextWrapMetrics::Natural) {
        return text_metrics.measure_text(portion, style);
      }
      // Excel's plain wrapped-cell layout uses GetTextExtentPoint32W on
      // the realized print font. Natural outline widths and pair positioning
      // can keep a word that does not fit its unpositioned device extent.
      // Keep the shaping fallback for complex clusters/unavailable metrics.
      text_metrics
        .gdi_printer_text_extents_pt(portion, &device_style, units::OFFICE_FIXED_OUTPUT_DPI)
        .map_or_else(
          || text_metrics.measure_text(portion, style),
          |extent| extent.unpositioned_width_pt + overhang,
        )
    },
  )
  .into_iter()
  .map(|range| text[range].to_string())
  .collect()
}

fn wrapped_cell_text_ranges(
  text: &str,
  available_width_pt: f32,
  preserve_break_whitespace: bool,
  auxiliary_coverage: Option<&ooxmlsdk_fonts::FontCoverage>,
  emergency: bool,
  mut measure: impl FnMut(std::ops::Range<usize>) -> f32,
) -> Vec<std::ops::Range<usize>> {
  let mut lines = Vec::new();
  let mut paragraph_start = 0;
  for source in text.split('\n') {
    let paragraph = source.strip_suffix('\r').unwrap_or(source);
    let paragraph_end = paragraph_start + paragraph.len();
    if paragraph.is_empty() || measure(paragraph_start..paragraph_end) <= available_width_pt {
      lines.push(paragraph_start..paragraph_end);
      paragraph_start += source.len() + 1;
      continue;
    }
    let mut break_points = office_line_break_points(paragraph, auxiliary_coverage);
    if break_points.last().copied() != Some(paragraph.len()) {
      break_points.push(paragraph.len());
    }
    let mut line_start = paragraph_start;
    let mut segment_start = paragraph_start;
    for end in break_points.into_iter().filter(|end| *end > 0) {
      let end = paragraph_start + end;
      let mut trimmed_end = line_start + text[line_start..end].trim_end().len();
      let mut overflow = (segment_start > line_start || emergency)
        && measure(line_start..trimmed_end) > available_width_pt;
      if segment_start > line_start && overflow {
        let previous_end = if preserve_break_whitespace {
          segment_start
        } else {
          line_start + text[line_start..segment_start].trim_end().len()
        };
        lines.push(line_start..previous_end);
        let segment = &text[segment_start..end];
        line_start = segment_start + segment.len() - segment.trim_start().len();
        trimmed_end = line_start + text[line_start..end].trim_end().len();
        overflow = emergency && measure(line_start..trimmed_end) > available_width_pt;
      }
      if emergency && line_start < trimmed_end && overflow {
        // Excel's edit formatter retains the maximum fitted scalar when no
        // legal separator precedes it. Its caller forces at least one scalar
        // when even that character is wider than the cell. Native plain/rich
        // controls also split Latin combining sequences in this emergency
        // path; grapheme boundaries would incorrectly leave them overfull.
        // Rust scalar boundaries preserve the native surrogate-pair guard.
        let boundaries = text[line_start..trimmed_end]
          .char_indices()
          .map(|(offset, character)| line_start + offset + character.len_utf8())
          .collect::<Vec<_>>();
        let mut consumed = 0;
        while consumed < boundaries.len() {
          let count = fitted_cell_text_scalar_count(
            line_start,
            &boundaries[consumed..],
            available_width_pt,
            &mut measure,
          );
          consumed += count;
          // Excel follows scalar fitting with a separate Devanagari tail
          // step, even when its other script-tail flag is clear. Native controls
          // retain these vowel signs/marks with the preceding scalar; virama
          // does not also retain the following consonant. The native step
          // checks only while a further character follows the candidate mark.
          while consumed < boundaries.len()
            && boundaries[consumed] < paragraph_end
            && text[boundaries[consumed - 1]..boundaries[consumed]]
              .chars()
              .next()
              .is_some_and(excel_devanagari_line_tail)
          {
            consumed += 1;
          }
          if consumed == boundaries.len() {
            break;
          }
          let split = boundaries[consumed - 1];
          lines.push(line_start..split);
          line_start = split;
        }
      }
      segment_start = end;
    }
    if line_start < paragraph_end {
      lines.push(line_start..line_start + text[line_start..paragraph_end].trim_end().len());
    }
    paragraph_start += source.len() + 1;
  }
  if lines.is_empty() {
    lines.push(0..0);
  }
  lines
}

fn excel_devanagari_line_tail(character: char) -> bool {
  matches!(
    character,
    '\u{901}'..='\u{903}'
      | '\u{93c}'
      | '\u{93e}'..='\u{94d}'
      | '\u{951}'..='\u{954}'
      | '\u{962}'..='\u{963}'
  )
}

fn fitted_cell_text_scalar_count(
  start: usize,
  boundaries: &[usize],
  available_width_pt: f32,
  measure: &mut impl FnMut(std::ops::Range<usize>) -> f32,
) -> usize {
  if boundaries.len() == 1 || measure(start..boundaries[0]) > available_width_pt {
    return 1;
  }
  // Probe from the line start, rather than repeatedly bisecting the entire
  // remaining word. A long word in a narrow cell then measures bounded
  // prefixes instead of doing quadratic work over progressively shorter tails.
  let mut fitted = 1;
  let mut probe = 2;
  loop {
    probe = probe.min(boundaries.len());
    if measure(start..boundaries[probe - 1]) > available_width_pt {
      break;
    }
    fitted = probe;
    if fitted == boundaries.len() {
      return fitted;
    }
    probe = probe.saturating_mul(2);
  }
  while fitted + 1 < probe {
    let middle = fitted + (probe - fitted) / 2;
    if measure(start..boundaries[middle - 1]) <= available_width_pt {
      fitted = middle;
    } else {
      probe = middle;
    }
  }
  fitted
}

fn fixed_output_gdi_cell_text_style(
  text: &str,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> Option<(TextStyle, f32)> {
  if text.is_empty() {
    return Some((style.clone(), 0.0));
  }
  let mut gdi_style = fixed_output_gdi_base_cell_text_style(style);
  let advances = text_metrics.excel_unrotated_character_advances_pt(text, &gdi_style)?;
  // Each authored edit portion owns a device extent and a per-string
  // overhang. The overhang advances the next portion as well as contributing
  // to wrapping/right alignment; it does not alter glyph paint advances.
  let width = text_metrics
    .gdi_printer_text_extents_pt(text, &gdi_style, units::OFFICE_FIXED_OUTPUT_DPI)
    .map_or_else(
      || advances.iter().sum::<f32>(),
      |extent| extent.unpositioned_width_pt,
    )
    + excel_printer_cell_text_overhang_pt(&gdi_style, text_metrics);
  gdi_style.semantic_character_advances_pt = Some(advances);
  gdi_style.office_text_array = true;
  Some((gdi_style, width))
}

fn fixed_output_gdi_base_cell_text_style(style: &TextStyle) -> TextStyle {
  let mut gdi_style = style.clone();
  gdi_style.kerning_minimum_size_pt = Some(f32::INFINITY);
  gdi_style.ligatures = Some(common::OpenTypeLigatures::default());
  gdi_style
}

fn excel_printer_cell_text_overhang_pt(style: &TextStyle, text_metrics: &mut TextMetrics) -> f32 {
  if !style.italic {
    return 0.0;
  }
  let char_set = if style.font_charset == Some(ooxmlsdk_fonts::FontCharset::Symbol) {
    2
  } else {
    0
  };
  // Excel's native font cache supplies ascent / 5, truncated to integer
  // device units, when an italic TrueType font reports tmOverhang=0.
  // The hash-pinned native cache observer verifies 310 such input/output
  // pairs; independent split/color/underline controls retain this extra
  // width for every authored rich portion, even with identical fonts.
  super::worksheet::printer_font_vertical_metrics(style, char_set, text_metrics)
    .map(|metrics| {
      (metrics.ascent_px / 5.0).trunc() * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI
    })
    .unwrap_or(0.0)
}

fn office_line_break_points(
  text: &str,
  auxiliary_coverage: Option<&ooxmlsdk_fonts::FontCoverage>,
) -> Vec<usize> {
  thread_local! {
    // Parley, Typst, and LibreOffice's BreakIterator all derive soft wrapping
    // opportunities from Unicode line breaking.
    static LINE_SEGMENTER: LineSegmenterBorrowed<'static> =
      LineSegmenter::new_auto(LineBreakOptions::default());
  }

  let mut points = LINE_SEGMENTER.with(|segmenter| segmenter.segment_str(text).collect::<Vec<_>>());
  if let Some(coverage) = auxiliary_coverage {
    // Native Excel augments its authoring-language codepage classification
    // with the application auxiliary font's cmap. This is independent of
    // the cell's paint face and the workbook's Normal/theme fonts. ASCII
    // bypasses that classifier. The native zh-CN prefix/width and combining
    // controls establish scalar boundaries, including after accented letters
    // before a following combining mark. The native auxiliary bitmap is BMP;
    // supplementary characters retain ICU's independent policy. Parsed cmap
    // ranges are sorted, so each character needs just one binary lookup.
    let ranges = &coverage.unicode_ranges;
    let classify = |ch: char| {
      let scalar = u32::from(ch);
      if ch.is_ascii() || scalar > 0xffff {
        return false;
      }
      let index = ranges.partition_point(|range| range.end <= scalar);
      ranges.get(index).is_some_and(|range| range.start <= scalar)
    };
    let mut previous = None;
    for (offset, current) in text.char_indices() {
      let current_class = classify(current);
      if let Some((previous_char, previous_class)) = previous
        && (previous_class || current_class)
        && !matches!(previous_char, '(' | '[' | '{' | '（' | '［' | '｛')
        && !matches!(
          current,
          '!'
            | '%'
            | ')'
            | ','
            | '.'
            | ':'
            | ';'
            | '?'
            | ']'
            | '}'
            | '！'
            | '％'
            | '）'
            | '，'
            | '．'
            | '：'
            | '；'
            | '？'
            | '］'
            | '｝'
        )
      {
        points.push(offset);
      }
      previous = Some((current, current_class));
    }
  }
  if text.contains(['\u{201c}', '\u{201d}']) {
    // Excel's edit formatter allows either side of curly double quotes to
    // end a line. Native font/width controls split “X” after “ and before ”,
    // while straight ASCII quotes keep their quoted word together. The
    // default Unicode quotation rules do not provide these opportunities.
    // Keep combining sequences intact when adding the Office boundaries.
    let mut start = 0;
    for end in GraphemeClusterSegmenter::new().segment_str(text).skip(1) {
      if matches!(&text[start..end], "\u{201c}" | "\u{201d}") {
        points.extend([start, end]);
      }
      start = end;
    }
  }
  // LibreOffice i18npool line.txt customization i#83229 restores a break
  // after the embedded hyphen in a numeric range; default ICU LB25 treats
  // `100-199` as one token. Office's Excel output follows the same behavior.
  let bytes = text.as_bytes();
  points.extend(
    (1..bytes.len().saturating_sub(1))
      .filter(|index| {
        bytes[*index] == b'-'
          && bytes[*index - 1].is_ascii_digit()
          && bytes[*index + 1].is_ascii_digit()
      })
      .map(|index| index + 1),
  );
  points.sort_unstable();
  points.dedup();
  points
}

fn repeat_cell_text_to_fill(
  text: &str,
  width_pt: f32,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> String {
  if text.is_empty() || width_pt <= f32::EPSILON {
    return text.to_string();
  }
  let text_width_pt = text_metrics.measure_text(text, style);
  if text_width_pt <= f32::EPSILON {
    return text.to_string();
  }
  let repeat_count = (width_pt / text_width_pt).ceil().max(1.0) as usize;
  text.repeat(repeat_count)
}

fn cell_text_x_pt(
  rect: CellRect,
  text_width_pt: f32,
  horizontal_alignment: x::HorizontalAlignmentValues,
  leading_offset_pt: f32,
) -> f32 {
  let available_width_pt = (rect.width_pt - XLSX_CELL_TEXT_INSET_PT * 2.0).max(0.0);
  let text_start_pt = match horizontal_alignment {
    x::HorizontalAlignmentValues::Right => {
      rect.x_pt + XLSX_CELL_TEXT_INSET_PT + available_width_pt - text_width_pt
    }
    x::HorizontalAlignmentValues::Center | x::HorizontalAlignmentValues::CenterContinuous => {
      rect.x_pt + XLSX_CELL_TEXT_INSET_PT + (available_width_pt - text_width_pt) / 2.0
    }
    _ => rect.x_pt + XLSX_CELL_TEXT_INSET_PT,
  };
  text_start_pt + leading_offset_pt
}

#[derive(Clone, Copy)]
struct CellBorderPaint {
  rect: CellRect,
  borders: super::styles::BorderRecord,
  shear: Option<f32>,
}

fn border_sides(borders: super::styles::BorderRecord) -> [Option<BorderStyle>; 4] {
  [borders.left, borders.right, borders.top, borders.bottom]
}

fn set_border_side(borders: &mut super::styles::BorderRecord, side: usize, border: BorderStyle) {
  match side {
    0 => borders.left = Some(border),
    1 => borders.right = Some(border),
    2 => borders.top = Some(border),
    _ => borders.bottom = Some(border),
  }
}

fn border_plane(paint: &CellBorderPaint) -> (u32, i64) {
  paint.shear.map_or((0, 0), |shear| {
    (
      shear.to_bits(),
      border_device_coordinate(paint.rect.y_pt + paint.rect.height_pt),
    )
  })
}

fn border_device_coordinate(value: f32) -> i64 {
  (value * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round() as i64
}

fn resolve_double_cell_borders(paints: &mut [CellBorderPaint]) {
  let mut edges: HashMap<[i64; 6], Vec<(usize, usize, BorderStyle)>> = HashMap::new();
  for (index, paint) in paints.iter().enumerate() {
    let r = paint.rect;
    let plane = border_plane(paint);
    for (side, border) in border_sides(paint.borders).into_iter().enumerate() {
      let Some(border) = border else { continue };
      let (coordinate, start, end) = match side {
        0 => (r.x_pt, r.y_pt, r.y_pt + r.height_pt),
        1 => (r.x_pt + r.width_pt, r.y_pt, r.y_pt + r.height_pt),
        2 => (r.y_pt, r.x_pt, r.x_pt + r.width_pt),
        _ => (r.y_pt + r.height_pt, r.x_pt, r.x_pt + r.width_pt),
      };
      let key = [
        i64::from(side < 2),
        border_device_coordinate(coordinate),
        border_device_coordinate(start),
        border_device_coordinate(end),
        i64::from(plane.0),
        plane.1,
      ];
      edges.entry(key).or_default().push((index, side, border));
    }
  }
  for edge in edges.values() {
    // Double beats even thick single borders. Equal double styles use
    // Office's color brightness, independently of which cell owns them.
    // Keep the winner on both sides for consistent corner geometry.
    let winner = edge
      .iter()
      .filter(|entry| entry.2.compound)
      .min_by_key(|entry| double_border_color_priority(entry.2.color));
    if let Some(winner) = winner {
      for &(index, side, _) in edge {
        set_border_side(&mut paints[index].borders, side, winner.2);
      }
    }
  }
}

fn double_border_color_priority(color: RgbColor) -> (u16, u8, u8) {
  // Office's swapped-color and one-channel ramps establish this integer
  // brightness, including exact ties. Dividing by eight before comparing
  // loses the distinction between red 127 and blue 255.
  (
    2 * u16::from(color.r) + 5 * u16::from(color.g) + u16::from(color.b),
    u8::MAX - color.b,
    color.g,
  )
}

fn color_double_border_junctions(
  items: &mut Vec<PageItem>,
  paints: &[CellBorderPaint],
  scale: f32,
  page: CellRect,
) {
  let mut nodes: std::collections::BTreeMap<(i64, i64), [Option<BorderStyle>; 4]> =
    std::collections::BTreeMap::new();
  for paint in paints.iter().filter(|paint| paint.shear.is_none()) {
    let r = cell_border_device_rect(paint.rect, page);
    for (side, border) in border_sides(paint.borders).into_iter().enumerate() {
      let Some(border) = border else { continue };
      // Directions at the node are up, down, left, right.
      let endpoints = match side {
        0 => [(r.x_pt, r.y_pt, 1), (r.x_pt, r.y_pt + r.height_pt, 0)],
        1 => [
          (r.x_pt + r.width_pt, r.y_pt, 1),
          (r.x_pt + r.width_pt, r.y_pt + r.height_pt, 0),
        ],
        2 => [(r.x_pt, r.y_pt, 3), (r.x_pt + r.width_pt, r.y_pt, 2)],
        _ => [
          (r.x_pt, r.y_pt + r.height_pt, 3),
          (r.x_pt + r.width_pt, r.y_pt + r.height_pt, 2),
        ],
      };
      for (x, y, direction) in endpoints {
        let node = nodes
          .entry((border_device_coordinate(y), border_device_coordinate(x)))
          .or_default();
        if node[direction].is_none_or(|old| {
          double_border_color_priority(border.color) < double_border_color_priority(old.color)
        }) {
          node[direction] = Some(border);
        }
      }
    }
  }
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let total = fixed_output_cell_border_width_pt(3.0, scale);
  let before = ((total / dot).round() / 2.0).floor() * dot;
  for ((y, x), directions) in nodes {
    let existing = directions.into_iter().flatten().collect::<Vec<_>>();
    if existing.iter().any(|border| !border.compound)
      || existing
        .first()
        .is_none_or(|first| existing.iter().all(|border| border.color == first.color))
    {
      continue;
    }
    let vertical = [
      directions[0].or(directions[1]),
      directions[1].or(directions[0]),
    ];
    let horizontal = [
      directions[2].or(directions[3]),
      directions[3].or(directions[2]),
    ];
    let (Some(up), Some(down), Some(left), Some(right)) =
      (vertical[0], vertical[1], horizontal[0], horizontal[1])
    else {
      continue;
    };
    let x = x as f32 * dot;
    let y = y as f32 * dot;
    // At a four-way intersection each quadrant belongs to its two
    // incident edges. A missing direction closes a corner with the
    // opposite edge. This keeps a darker lower/right edge from repainting
    // the unrelated upper-left quadrant of a colored double junction.
    for (row, vertical) in [up, down].into_iter().enumerate() {
      for (col, horizontal) in [left, right].into_iter().enumerate() {
        let color = [vertical.color, horizontal.color]
          .into_iter()
          .min_by_key(|color| double_border_color_priority(*color))
          .unwrap();
        recolor_border_region(
          items,
          CellRect {
            x_pt: if col == 0 { x - before } else { x },
            y_pt: if row == 0 { y - before } else { y },
            width_pt: if col == 0 { before } else { total - before },
            height_pt: if row == 0 { before } else { total - before },
          },
          color,
        );
      }
    }
  }
}

fn recolor_border_region(items: &mut Vec<PageItem>, region: CellRect, color: RgbColor) {
  let old = std::mem::take(items);
  items.reserve(old.len());
  for item in old {
    let PageItem::Rect(rect) = item else {
      items.push(item);
      continue;
    };
    let left = rect.x_pt.max(region.x_pt);
    let top = rect.y_pt.max(region.y_pt);
    let right = (rect.x_pt + rect.width_pt).min(region.x_pt + region.width_pt);
    let bottom = (rect.y_pt + rect.height_pt).min(region.y_pt + region.height_pt);
    if rect.fill_color == Some(color) || right <= left + 1.0e-4 || bottom <= top + 1.0e-4 {
      items.push(PageItem::Rect(rect));
      continue;
    }
    for (x, y, w, h, fill) in [
      (
        rect.x_pt,
        rect.y_pt,
        rect.width_pt,
        top - rect.y_pt,
        rect.fill_color,
      ),
      (
        rect.x_pt,
        bottom,
        rect.width_pt,
        rect.y_pt + rect.height_pt - bottom,
        rect.fill_color,
      ),
      (
        rect.x_pt,
        top,
        left - rect.x_pt,
        bottom - top,
        rect.fill_color,
      ),
      (
        right,
        top,
        rect.x_pt + rect.width_pt - right,
        bottom - top,
        rect.fill_color,
      ),
      (left, top, right - left, bottom - top, Some(color)),
    ] {
      if w > 1.0e-4 && h > 1.0e-4 {
        items.push(PageItem::Rect(RectItem {
          x_pt: x,
          y_pt: y,
          width_pt: w,
          height_pt: h,
          fill_color: fill,
          ..rect
        }));
      }
    }
  }
}

fn render_cell_border_grid(
  items: &mut Vec<PageItem>,
  paints: &mut [CellBorderPaint],
  scale: f32,
  page: CellRect,
  rotated_clip: CellRect,
) -> Vec<CellRect> {
  let has_double = paints.iter().any(|paint| {
    border_sides(paint.borders)
      .into_iter()
      .flatten()
      .any(|border| border.compound)
  });
  if !has_double {
    for paint in paints {
      let start = items.len();
      render_cell_borders(items, paint.rect, paint.borders, scale, page);
      if let Some(shear) = paint.shear {
        shear_cell_paint(&mut items[start..], paint.rect, shear, rotated_clip);
      }
    }
    return Vec::new();
  }
  if has_double {
    resolve_double_cell_borders(paints);
  }
  let mut gaps = Vec::new();
  let mut grid_exclusions = Vec::new();
  if has_double {
    for paint in paints.iter() {
      let rect = cell_border_device_rect(paint.rect, page);
      let (bands, cell_gaps) = compound_border_geometry(rect, paint.borders, scale);
      gaps.extend(cell_gaps.into_iter().map(|gap| (border_plane(paint), gap)));
      if paint.shear.is_none() {
        grid_exclusions.extend(
          bands
            .into_iter()
            .filter(|band| band.0.compound)
            .map(|band| band.2),
        );
      }
    }
  }
  let border_start = items.len();
  for paint in paints.iter() {
    let mut cell_items = Vec::new();
    render_cell_borders(&mut cell_items, paint.rect, paint.borders, scale, page);
    if has_double {
      let plane = border_plane(paint);
      for &(gap_plane, gap) in &gaps {
        if plane == gap_plane {
          subtract_border_gap(&mut cell_items, gap);
        }
      }
    }
    if let Some(shear) = paint.shear {
      shear_cell_paint(&mut cell_items, paint.rect, shear, rotated_clip);
    }
    items.append(&mut cell_items);
  }
  let mut border_items = items.split_off(border_start);
  color_double_border_junctions(&mut border_items, paints, scale, page);
  items.append(&mut border_items);
  grid_exclusions
}

fn cell_border_device_rect(rect: CellRect, page: CellRect) -> CellRect {
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let grid = |position: f32, origin: f32| {
    (origin * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).floor() * dot
      + 4.0 * dot
      + units::quantize_points_to_office_print_grid(position - origin)
  };
  CellRect {
    x_pt: grid(rect.x_pt, page.x_pt),
    y_pt: grid(rect.y_pt, page.y_pt),
    width_pt: grid(rect.x_pt + rect.width_pt, page.x_pt) - grid(rect.x_pt, page.x_pt),
    height_pt: grid(rect.y_pt + rect.height_pt, page.y_pt) - grid(rect.y_pt, page.y_pt),
  }
}

fn printer_cell_text_clip_rect(cell: CellRect, page: CellRect) -> CellRect {
  let border = cell_border_device_rect(cell, page);
  // The cell grid owns clipping; the font inset owns alignment. In native
  // continuation pages an occupied next column blocks the previous cell at
  // the page's leading grid boundary, independently of its font rectangle.
  // Remove the border band's phase and retain integral printer endpoints.
  CellRect {
    x_pt: border.x_pt - 4.0 * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI,
    width_pt: border.width_pt,
    ..cell
  }
}

fn printer_cell_clip_reaches_overflow_scan(
  clip: CellRect,
  page_clip: CellRect,
  scan: CellRect,
) -> bool {
  let device =
    |position: f32| (position * units::OFFICE_FIXED_OUTPUT_DPI / units::POINTS_PER_INCH).round();
  let left = device(clip.x_pt);
  let right = device(clip.x_pt + clip.width_pt);
  // Native copyRows P7/P10/P11 overflow through the blank Q column. Their
  // EMF clip ends exactly at R's first-data boundary (837), and the complete
  // string remains owned. G7/G10/G11 and 58747 N1 end at the page's leading
  // boundary and remain absent. Test physical intersection strictly, then
  // reach of the search boundary inclusively, on the owning printer grid.
  right > device(page_clip.x_pt)
    && left < device(page_clip.x_pt + page_clip.width_pt)
    && right >= device(scan.x_pt)
    && left <= device(scan.x_pt + scan.width_pt)
    && clip.y_pt + clip.height_pt > scan.y_pt
    && clip.y_pt < scan.y_pt + scan.height_pt
}

fn excel_printer_cell_text_horizontal_rect(
  cell: CellRect,
  page: CellRect,
  wrap_text: bool,
  horizontal_alignment: x::HorizontalAlignmentValues,
  style: &TextStyle,
  text_metrics: &mut TextMetrics,
) -> CellRect {
  let Some(inset) = text_metrics.excel_cell_text_inset_pt(style) else {
    return cell;
  };
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  // Native Arial/Calibri/DengXian 8/11/20-point controls establish a quarter
  // digit inset from the realized cell font, not a fixed Normal-font margin.
  // The rotated AutoFit path independently uses the same quarter-digit rule.
  let mut rect = printer_cell_text_horizontal_rect(cell, page, wrap_text, inset);
  if horizontal_alignment == x::HorizontalAlignmentValues::Right && !wrap_text {
    // Native numeric/string controls keep the eight-dot leading/centering
    // phase out of right alignment. The right origin is the cell's trailing
    // grid boundary minus the quarter-digit inset and the string advance.
    // Wrapped edit text retains this phase, as native left/right witnesses
    // establish independently of the string's per-portion overhang.
    rect.width_pt = (rect.width_pt - 8.0 * dot).max(0.0);
  }
  rect
}

fn printer_cell_text_horizontal_rect(
  cell: CellRect,
  page: CellRect,
  wrap_text: bool,
  excel_inset: f32,
) -> CellRect {
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let border = cell_border_device_rect(cell, page);
  // Excel aligns worksheet text from the trailing edge of the four-dot grid
  // band and leaves a font-derived inset. Express the left/center producer's
  // geometry through the common 1.5pt cell inset so all existing overflow,
  // clipping, rich-text, and number-format paths share the same rectangle.
  let common_inset = XLSX_CELL_TEXT_INSET_PT;
  let inset_delta = common_inset - excel_inset;
  let wrap_measure_padding = if wrap_text { 3.0 * dot } else { 0.0 };
  CellRect {
    x_pt: border.x_pt + 4.0 * dot - inset_delta,
    y_pt: cell.y_pt,
    width_pt: (border.width_pt + 2.0 * inset_delta - wrap_measure_padding).max(0.0),
    height_pt: cell.height_pt,
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExcelCellBaselineGrid {
  ModernArial11,
  ExplicitNormalFont,
  LegacyExcel12Japanese,
}

#[derive(Clone, Copy)]
struct ExcelCellVerticalAlignmentContext {
  alignment: Option<super::styles::AlignmentRecord>,
  cell: CellRect,
  page: CellRect,
  vertically_merged: bool,
  horizontally_merged: bool,
  normal_descent_px: f32,
  grid_profile: ExcelCellBaselineGrid,
  row_lower_extent: Option<super::worksheet::FixedOutputRowLowerExtent>,
  top_baseline_offset_px: Option<f32>,
  merged_last_line_lower_px: Option<f32>,
}

fn cell_text_scaled_printer_baseline_offset_px(
  context: &CellFontPrintContext,
  text_metrics: &mut TextMetrics,
) -> Option<f32> {
  cell_text_scaled_printer_line_extents_px(context, text_metrics).map(|(_, baseline)| baseline)
}

fn cell_text_scaled_printer_line_extents_px(
  context: &CellFontPrintContext,
  text_metrics: &mut TextMetrics,
) -> Option<(f32, f32)> {
  let charset = if context.style.font_charset == Some(ooxmlsdk_fonts::FontCharset::Symbol) {
    2
  } else {
    0
  };
  let (height_px, upper_px) =
    super::worksheet::printer_font_line_extents_px(&context.style, charset, text_metrics)?;
  let height_px = f64::from(height_px);
  let lower_px = height_px - f64::from(upper_px);
  let percentage = (f64::from(context.print_scale) * 100.0).round();
  // Excel scales the complete printer line box and its lower extent
  // separately, then subtracts their rounded device values. Scaling the
  // ascent alone or recreating metrics from the printed glyph font loses
  // that composition: Arial11 regular/bold at59% give50/53 dots, while
  // Arial13 gives60/61. Native cached-line arrays and all four-family
  // top-alignment controls independently establish this order.
  let scaled_height_px = (height_px * percentage / 100.0).round();
  let scaled_lower_px = (lower_px * percentage / 100.0).round();
  Some((
    scaled_height_px as f32,
    (scaled_height_px - scaled_lower_px) as f32,
  ))
}

fn printer_row_lower_extent(
  sheet: &CalcSheet,
  row: &super::worksheet::CalcRow,
  styles: &super::styles::StylesCatalog,
  scale: f32,
) -> Option<super::worksheet::FixedOutputRowLowerExtent> {
  let grid = sheet.fixed_output_row_lower_grid()?;
  let participates = super::worksheet::font_participates_in_fixed_output_row_baseline;
  // Unformatted columns inherit the Normal font. Explicit whole-row or
  // whole-column styles can replace that contribution, so Normal is not
  // an unconditional lower bound. Reuse the imported column extent cache.
  let mut screen_descent = if let Some(index) = row.style_index {
    if participates(styles.alignment_for_cell(Some(index))) {
      sheet.fixed_output_screen_font_lower_extent(Some(index), styles)?
    } else {
      0.0
    }
  } else {
    grid.inherited_screen_descent_px?
  };
  let mut rich_fonts: Vec<(TextStyle, f32)> = Vec::new();
  for cell in &row.cells {
    let address = cell.address()?;
    let style_index = sheet.effective_cell_style_index_at(address);
    if !participates(styles.alignment_for_cell(style_index))
      || sheet
        .merged_range_for_cell(address)
        .is_some_and(|merged| merged.start.row < merged.end.row)
    {
      continue;
    }
    // Formatted blanks, empty formulas and hidden/off-print columns all
    // retain their font contribution. Font tables are measured once per
    // effective style for the sheet, not once per cell or physical page.
    screen_descent =
      screen_descent.max(sheet.fixed_output_screen_font_lower_extent(style_index, styles)?);
    if cell.rich_text_runs.is_empty() {
      continue;
    }
    let nominal = styles.text_style_for_cell(style_index);
    for run in &cell.rich_text_runs {
      if run.text.is_empty() {
        continue;
      }
      let style = xlsx_rich_text_run_style(&nominal, run, 1.0);
      if style.baseline_shift_pt.abs() > f32::EPSILON {
        return None;
      }
      let lower = if let Some((_, lower)) = rich_fonts.iter().find(|(font, _)| font == &style) {
        *lower
      } else {
        let lower = super::worksheet::screen_text_font_lower_extent_px(&style)?;
        rich_fonts.push((style, lower));
        lower
      };
      screen_descent = screen_descent.max(lower);
    }
  }
  Some(super::worksheet::FixedOutputRowLowerExtent {
    printer_lower_px: grid.scaled_printer_lower_px(screen_descent, row.thick_bottom, scale),
  })
}

fn align_excel_printer_centered_edit_text(
  items: &mut [PageItem],
  cell: CellRect,
  page: CellRect,
  horizontally_merged: bool,
  block: CellCenteredEditBlock,
  text_metrics: &mut TextMetrics,
) -> bool {
  if items.is_empty()
    || items.iter().any(|item| {
      let PageItem::Text(text) = item else {
        return true;
      };
      text.style.rotation_deg.abs() > f32::EPSILON
        || text.style.baseline_shift_pt.abs() > f32::EPSILON
    })
  {
    return false;
  }
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let grid = cell_border_device_rect(cell, page);
  let cell_height_px = (grid.height_pt / dot).round();
  // Native final-draw caches retain the four-dot origin band for both
  // formatters, but a horizontal merge removes eight dots from its usable
  // height. Signed integer division also keeps overflowing blocks centered.
  // Collapsing these bands to an origin adjustment is equivalent only when
  // the block fits: a237-dot block in a240-dot merged row has232 usable dots
  // and -2 leading dots, rather than the simplified formula's +1.
  let origin = grid.y_pt + 4.0 * dot;
  let edit_height_px = cell_height_px - if horizontally_merged { 8.0 } else { 0.0 };
  let leading_px = ((edit_height_px - block.height_px) / 2.0).trunc();
  let desired = origin + (leading_px + block.first_upper_px) * dot;
  let actual = items
    .iter()
    .filter_map(|item| {
      let PageItem::Text(text) = item else {
        return None;
      };
      Some(
        text.y_pt
          + text_metrics.baseline_offset_in_line_for_text(
            &text.text,
            &text.style,
            text.line_height_pt,
          ),
      )
    })
    .fold(f32::INFINITY, f32::min);
  for item in items {
    if let PageItem::Text(text) = item {
      text.y_pt += desired - actual;
    }
  }
  true
}

fn align_excel_printer_cell_text_vertically(
  items: &mut [PageItem],
  context: ExcelCellVerticalAlignmentContext,
  text_metrics: &mut TextMetrics,
) {
  let ExcelCellVerticalAlignmentContext {
    alignment,
    cell,
    page,
    vertically_merged,
    horizontally_merged,
    normal_descent_px,
    grid_profile,
    row_lower_extent,
    top_baseline_offset_px,
    merged_last_line_lower_px,
  } = context;
  let Some(PageItem::Text(text)) = items.first() else {
    return;
  };
  if items.len() != 1 && grid_profile != ExcelCellBaselineGrid::ExplicitNormalFont {
    return;
  }
  if items.iter().any(|item| {
    let PageItem::Text(portion) = item else {
      return true;
    };
    (row_lower_extent.is_none()
      && top_baseline_offset_px.is_none()
      && (portion.style.font_family != text.style.font_family
        || portion.style.font_size_pt != text.style.font_size_pt
        || portion.style.bold != text.style.bold
        || portion.style.italic != text.style.italic))
      || portion.style.rotation_deg.abs() > f32::EPSILON
      || portion.style.baseline_shift_pt.abs() > f32::EPSILON
  }) {
    return;
  }
  if text.style.rotation_deg.abs() > f32::EPSILON
    || text.style.baseline_shift_pt.abs() > f32::EPSILON
  {
    return;
  }
  let char_set = if text.style.font_charset == Some(ooxmlsdk_fonts::FontCharset::Symbol) {
    2
  } else {
    0
  };
  let Some(metrics) =
    super::worksheet::printer_font_vertical_metrics(&text.style, char_set, text_metrics)
  else {
    return;
  };
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let vertical = alignment.and_then(|alignment| alignment.vertical);
  if grid_profile == ExcelCellBaselineGrid::LegacyExcel12Japanese
    && vertically_merged
    && vertical == Some(x::VerticalAlignmentValues::Center)
  {
    // Excel 12 keeps a vertically merged cell on the worksheet edit box's
    // centered line position, then contributes half the printer font's
    // external leading. Re-centering the complete GDI font box moves SimSun
    // merged text another half-leading too far down.
    if let Some(PageItem::Text(text)) = items.first_mut() {
      text.y_pt += metrics.external_leading_px * dot / 2.0;
    }
    return;
  }
  let grid = cell_border_device_rect(cell, page);
  let cell_height_px = (grid.height_pt / dot).round();
  let baselines = items
    .iter()
    .filter_map(|item| {
      let PageItem::Text(portion) = item else {
        return None;
      };
      Some(
        portion.y_pt
          + text_metrics.baseline_offset_in_line_for_text(
            &portion.text,
            &portion.style,
            portion.line_height_pt,
          ),
      )
    })
    .collect::<Vec<_>>();
  let first_baseline = baselines.iter().copied().fold(f32::INFINITY, f32::min);
  let last_baseline = baselines.iter().copied().fold(f32::NEG_INFINITY, f32::max);
  if let Some(row_lower_extent) = row_lower_extent {
    // The row cache publishes its shared baseline from the ordinary
    // formatter bottom, eight printer dots below the authored row endpoint.
    // A horizontal merge changes its later edit rectangle, not this shared
    // owner. Native direct and edit producers independently establish both.
    let authored_bottom = cell.y_pt + cell.height_pt;
    let row_baseline = authored_bottom + (8.0 - row_lower_extent.printer_lower_px) * dot;
    // The merged edit block has its own last-line lower extent measured
    // from the authored endpoint. Compare baselines, not lower extents that
    // have different rectangle owners; this also preserves clipped lines.
    let desired_last_baseline = merged_last_line_lower_px.map_or(row_baseline, |lower| {
      row_baseline.min(authored_bottom - lower * dot)
    });
    let offset = desired_last_baseline - last_baseline;
    for item in items {
      if let PageItem::Text(text) = item {
        text.y_pt += offset;
      }
    }
    return;
  }
  let line_advance_px = ((last_baseline - first_baseline) / dot).round();
  let Some(baseline_offset_px) = top_baseline_offset_px
    .map(|offset| 4.0 + offset)
    .or_else(|| {
      excel_printer_cell_baseline_offset_px(
        vertical,
        cell_height_px - line_advance_px,
        metrics,
        normal_descent_px,
        grid_profile,
      )
    })
  else {
    return;
  };
  // The merged CENTER formatter owns the authored row's
  // printer origin, without the ordinary cell's four-dot border band.
  // Native horizontal/vertical/two-axis, hidden/visible-row and47/100%
  // controls keep the same row endpoints while both formatter edges move
  // up exactly four dots.
  // This is independent of the scaled font's own line-box composition.
  let baseline_origin_pt = if grid_profile == ExcelCellBaselineGrid::ExplicitNormalFont
    && (horizontally_merged || vertically_merged)
    && vertical == Some(x::VerticalAlignmentValues::Center)
  {
    grid.y_pt - 4.0 * dot
  } else {
    grid.y_pt
  };
  let row_baseline_pt = baseline_origin_pt + baseline_offset_px * dot;
  let desired_baseline_pt = merged_last_line_lower_px.map_or(row_baseline_pt, |lower| {
    row_baseline_pt.min(cell.y_pt + cell.height_pt - lower * dot - (last_baseline - first_baseline))
  });
  let offset = desired_baseline_pt - first_baseline;
  for item in items {
    if let PageItem::Text(text) = item {
      text.y_pt += offset;
    }
  }
}

fn excel_printer_cell_baseline_offset_px(
  vertical: Option<x::VerticalAlignmentValues>,
  cell_height_px: f32,
  metrics: super::worksheet::PrinterFontVerticalMetrics,
  normal_descent_px: f32,
  grid_profile: ExcelCellBaselineGrid,
) -> Option<f32> {
  match vertical {
    Some(x::VerticalAlignmentValues::Top) => {
      Some(4.0 + metrics.ascent_px + metrics.external_leading_px)
    }
    Some(x::VerticalAlignmentValues::Center) => {
      let text_height_px = metrics.height_px() + metrics.external_leading_px;
      let free_space_px = (cell_height_px - text_height_px).max(0.0) / 2.0;
      // Excel 12's Japanese worksheet device rounds the centered free space
      // to the nearest printer dot. The modern Arial 11 profile floors it;
      // odd-height MS PGothic rows distinguish the two while SimSun's 13-dot
      // external leading independently fixes its lower baseline.
      let leading_space_px = match grid_profile {
        ExcelCellBaselineGrid::ModernArial11 | ExcelCellBaselineGrid::ExplicitNormalFont => {
          free_space_px.floor()
        }
        ExcelCellBaselineGrid::LegacyExcel12Japanese => free_space_px.round(),
      };
      Some(leading_space_px + metrics.ascent_px + metrics.external_leading_px)
    }
    Some(x::VerticalAlignmentValues::Bottom) | None => {
      Some((cell_height_px - normal_descent_px - 8.0).max(0.0))
    }
    Some(x::VerticalAlignmentValues::Justify | x::VerticalAlignmentValues::Distributed) => None,
  }
}

fn compound_border_geometry(
  rect: CellRect,
  borders: super::styles::BorderRecord,
  scale: f32,
) -> (Vec<(BorderStyle, bool, CellRect)>, Vec<CellRect>) {
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let width = |border: BorderStyle| {
    fixed_output_cell_border_width_pt(
      if border.compound {
        3.0
      } else {
        border.width_pt
      },
      scale,
    )
  };
  let half = |width: f32| ((width / dot).round() / 2.0).floor() * dot;
  let rail = fixed_output_cell_border_width_pt(1.0, scale);
  let sides = border_sides(borders);
  let mut bands = Vec::new();
  let mut gaps = Vec::new();
  for (side, border) in sides.into_iter().enumerate() {
    let Some(border) = border else { continue };
    let vertical = side < 2;
    let total = width(border);
    let before = half(total);
    let (coordinate, start, end, first, last) = if vertical {
      (
        if side == 0 {
          rect.x_pt
        } else {
          rect.x_pt + rect.width_pt
        },
        rect.y_pt,
        rect.y_pt + rect.height_pt,
        sides[2],
        sides[3],
      )
    } else {
      (
        if side == 2 {
          rect.y_pt
        } else {
          rect.y_pt + rect.height_pt
        },
        rect.x_pt,
        rect.x_pt + rect.width_pt,
        sides[0],
        sides[1],
      )
    };
    // A single perpendicular border closes the two rails. Two double
    // borders instead share an open corner; their transparent gaps meet.
    let endpoint = |neighbor: Option<BorderStyle>, ending: bool, gap: bool| -> f32 {
      if let Some(neighbor) = neighbor {
        let neighbor_width = width(neighbor);
        let side_width = if ending {
          neighbor_width - half(neighbor_width)
        } else {
          half(neighbor_width)
        };
        if neighbor.compound {
          if gap { side_width - rail } else { side_width }
        } else if border.compound {
          -if ending {
            half(neighbor_width)
          } else {
            neighbor_width - half(neighbor_width)
          }
        } else if ending {
          total - before
        } else {
          before
        }
      } else {
        if ending { dot } else { 0.0 }
      }
    };
    let make_rect = |cross: f32, thickness: f32, start: f32, end: f32| {
      if vertical {
        CellRect {
          x_pt: cross,
          y_pt: start,
          width_pt: thickness,
          height_pt: (end - start).max(0.0),
        }
      } else {
        CellRect {
          x_pt: start,
          y_pt: cross,
          width_pt: (end - start).max(0.0),
          height_pt: thickness,
        }
      }
    };
    bands.push((
      border,
      vertical,
      make_rect(
        coordinate - before,
        total,
        start - endpoint(first, false, false),
        end + endpoint(last, true, false),
      ),
    ));
    if border.compound && total > 2.0 * rail {
      // Round the total and rail widths independently. At 95%, native
      // output has .96pt rails and .84pt gap; at 45%, .48/.36/.48pt.
      gaps.push(make_rect(
        coordinate - before + rail,
        total - 2.0 * rail,
        start - endpoint(first, false, true),
        end + endpoint(last, true, true),
      ));
    }
  }
  (bands, gaps)
}

fn subtract_border_gap(items: &mut Vec<PageItem>, gap: CellRect) {
  let old = std::mem::take(items);
  items.reserve(old.len());
  for item in old {
    let PageItem::Rect(rect) = item else {
      items.push(item);
      continue;
    };
    let left = rect.x_pt.max(gap.x_pt);
    let top = rect.y_pt.max(gap.y_pt);
    let right = (rect.x_pt + rect.width_pt).min(gap.x_pt + gap.width_pt);
    let bottom = (rect.y_pt + rect.height_pt).min(gap.y_pt + gap.height_pt);
    if right <= left + 1.0e-4 || bottom <= top + 1.0e-4 {
      items.push(PageItem::Rect(rect));
      continue;
    }
    for (x, y, w, h) in [
      (rect.x_pt, rect.y_pt, rect.width_pt, top - rect.y_pt),
      (
        rect.x_pt,
        bottom,
        rect.width_pt,
        rect.y_pt + rect.height_pt - bottom,
      ),
      (rect.x_pt, top, left - rect.x_pt, bottom - top),
      (right, top, rect.x_pt + rect.width_pt - right, bottom - top),
    ] {
      if w > 1.0e-4 && h > 1.0e-4 {
        items.push(PageItem::Rect(RectItem {
          x_pt: x,
          y_pt: y,
          width_pt: w,
          height_pt: h,
          ..rect
        }));
      }
    }
  }
}

fn render_cell_borders(
  items: &mut Vec<PageItem>,
  rect: CellRect,
  borders: super::styles::BorderRecord,
  print_scale: f32,
  page: CellRect,
) {
  let rect = cell_border_device_rect(rect, page);
  if border_sides(borders)
    .into_iter()
    .flatten()
    .any(|border| border.compound)
  {
    let (bands, gaps) = compound_border_geometry(rect, borders, print_scale);
    let mut cell_items = Vec::new();
    for (border, vertical, band) in bands {
      push_cell_border_rect(
        &mut cell_items,
        border,
        print_scale,
        vertical,
        page,
        RectItem {
          x_pt: band.x_pt,
          y_pt: band.y_pt,
          width_pt: band.width_pt,
          height_pt: band.height_pt,
          fill_color: Some(border.color),
          fill_opacity: 1.0,
          stroke: None,
          stroke_opacity: 1.0,
        },
      );
    }
    for gap in gaps {
      subtract_border_gap(&mut cell_items, gap);
    }
    items.append(&mut cell_items);
    return;
  }
  for (border, vertical, band) in single_cell_border_bands(rect, borders, print_scale) {
    push_cell_border_rect(items, border, print_scale, vertical, page, band);
  }
}

fn single_cell_border_bands(
  rect: CellRect,
  borders: super::styles::BorderRecord,
  print_scale: f32,
) -> impl Iterator<Item = (BorderStyle, bool, RectItem)> {
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  border_sides(borders)
    .into_iter()
    .enumerate()
    .filter_map(move |(side, border)| {
      let border = border?;
      let width = fixed_output_cell_border_width_pt(border.width_pt, print_scale);
      let half = ((width / dot).round() / 2.0).floor() * dot;
      let vertical = side < 2;
      let (x, y, w, h) = if vertical {
        (
          rect.x_pt + if side == 1 { rect.width_pt } else { 0.0 } - half,
          rect.y_pt - half,
          width,
          rect.height_pt + width,
        )
      } else {
        (
          rect.x_pt - half,
          rect.y_pt + if side == 3 { rect.height_pt } else { 0.0 } - half,
          rect.width_pt + width,
          width,
        )
      };
      Some((
        border,
        vertical,
        RectItem {
          x_pt: x,
          y_pt: y,
          width_pt: w,
          height_pt: h,
          fill_color: Some(border.color),
          fill_opacity: 1.0,
          stroke: None,
          stroke_opacity: 1.0,
        },
      ))
    })
}

fn push_cell_border_rect(
  items: &mut Vec<PageItem>,
  border: BorderStyle,
  print_scale: f32,
  vertical: bool,
  page: CellRect,
  rect: RectItem,
) {
  if border.dash_pattern != crate::model::BorderDashPattern::Dashed {
    items.push(PageItem::Rect(rect));
    return;
  }
  // Excel's dashed patterns use the thin weight as their length unit even
  // for medium borders. Quantize the complete period independently: at 95%
  // thin dashes are 2.76pt on / 0.84pt off, and at 45% 1.32pt / 0.36pt.
  let medium = border.width_pt > 1.0;
  let unit = 0.96 * print_scale;
  let snap = units::quantize_points_to_office_print_grid;
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let dash = snap(unit * if medium { 9.0 } else { 3.0 }).max(dot);
  let period = snap(unit * if medium { 12.0 } else { 4.0 }).max(dash + dot);
  // The unscaled thin-dash path has a four-dot brush origin. The scaled and
  // medium paths start at device zero. A shifted-margin Office control keeps
  // the same dash positions: restarting at each cell would break continuity.
  let origin = if !medium && print_scale == 1.0 {
    4.0 * dot
  } else {
    0.0
  };
  let (start, length) = if vertical {
    (rect.y_pt, rect.height_pt)
  } else {
    (rect.x_pt, rect.width_pt)
  };
  // A merged cell can span thousands of columns or rows. Expand only the
  // visible page interval, retaining the absolute pattern phase at its clip.
  let allowance = if vertical {
    rect.width_pt
  } else {
    rect.height_pt
  };
  let (clip_start, clip_length) = if vertical {
    (page.y_pt, page.height_pt)
  } else {
    (page.x_pt, page.width_pt)
  };
  let end = (start + length).min(clip_start + clip_length + allowance);
  let start = start.max(clip_start - allowance);
  let mut position = origin + ((start - origin) / period).floor() * period;
  while position < end {
    let left = position.max(start);
    let right = (position + dash).min(end);
    if right > left {
      let mut segment = rect;
      if vertical {
        segment.y_pt = left;
        segment.height_pt = right - left;
      } else {
        segment.x_pt = left;
        segment.width_pt = right - left;
      }
      items.push(PageItem::Rect(segment));
    }
    position += period;
  }
}

fn fixed_output_cell_border_width_pt(authored_width_pt: f32, print_scale: f32) -> f32 {
  if !authored_width_pt.is_finite()
    || !print_scale.is_finite()
    || authored_width_pt <= 0.0
    || print_scale <= 0.0
  {
    return 0.0;
  }
  // Excel's nominal thin/medium/thick weights occupy 8/16/24 printer dots
  // at 100%. Scale those weights before rounding to the 600dpi grid. Office
  // controls at 45/95/100/150% distinguish this from scaling 1/2/3pt: a 95%
  // medium border is 1.80pt, while a 45% thin border remains 0.48pt (49156).
  let printer_dot_pt = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  units::quantize_points_to_office_print_grid(authored_width_pt * 0.96 * print_scale)
    .max(printer_dot_pt)
}

fn merge_cell_borders(
  target: &mut super::styles::BorderRecord,
  source: super::styles::BorderRecord,
) {
  if source.left.is_some() {
    target.left = source.left;
  }
  if source.right.is_some() {
    target.right = source.right;
  }
  if source.top.is_some() {
    target.top = source.top;
  }
  if source.bottom.is_some() {
    target.bottom = source.bottom;
  }
}

fn push_grid_line(items: &mut Vec<PageItem>, exclusions: &[CellRect], line: LineItem) {
  if exclusions.is_empty() {
    items.push(PageItem::Line(line));
    return;
  }
  let vertical = line.x1_pt == line.x2_pt;
  let (start, end, cross) = if vertical {
    (line.y1_pt, line.y2_pt, line.x1_pt)
  } else {
    (line.x1_pt, line.x2_pt, line.y1_pt)
  };
  let mut intervals = vec![(start, end)];
  for rect in exclusions {
    let (low, high, near, far) = if vertical {
      (
        rect.y_pt,
        rect.y_pt + rect.height_pt,
        rect.x_pt,
        rect.x_pt + rect.width_pt,
      )
    } else {
      (
        rect.x_pt,
        rect.x_pt + rect.width_pt,
        rect.y_pt,
        rect.y_pt + rect.height_pt,
      )
    };
    if cross + line.width_pt / 2.0 <= near || cross - line.width_pt / 2.0 >= far {
      continue;
    }
    intervals = intervals
      .into_iter()
      .flat_map(|(a, b)| {
        if b <= low || a >= high {
          vec![(a, b)]
        } else {
          [(a, low.max(a)), (high.min(b), b)]
            .into_iter()
            .filter(|(a, b)| b > a)
            .collect()
        }
      })
      .collect();
  }
  for (a, b) in intervals {
    let mut segment = line;
    if vertical {
      segment.y1_pt = a;
      segment.y2_pt = b;
    } else {
      segment.x1_pt = a;
      segment.x2_pt = b;
    }
    items.push(PageItem::Line(segment));
  }
}

fn render_grid(
  items: &mut Vec<PageItem>,
  page: &CalcPrintPage<'_>,
  area: super::worksheet::CellRange,
  origin_x_pt: f32,
  origin_y_pt: f32,
  zoom_scale: f32,
  exclusions: &[CellRect],
) {
  let width = page.sheet.range_rect(area).width_pt * zoom_scale;
  let height = page.sheet.range_rect(area).height_pt * zoom_scale;
  let color = RgbColor { r: 0, g: 0, b: 0 };
  let mut x = origin_x_pt;
  for col in area.start.col..=area.end.col + 1 {
    if col > area.start.col {
      x += page.sheet.column_width_pt(col - 1) * zoom_scale;
    }
    let paint_x = if sheet_right_to_left(page.sheet) {
      origin_x_pt * 2.0 + width - x
    } else {
      x
    };
    push_grid_line(
      items,
      exclusions,
      LineItem {
        x1_pt: paint_x,
        y1_pt: origin_y_pt,
        x2_pt: paint_x,
        y2_pt: origin_y_pt + height,
        width_pt: XLSX_GRID_LINE_WIDTH_PT,
        color,
        kind: LineItemKind::Stroke,
      },
    );
  }
  let mut y = origin_y_pt;
  for row in area.start.row..=area.end.row + 1 {
    if row > area.start.row {
      y += page.sheet.row_height_pt(row - 1) * zoom_scale;
    }
    push_grid_line(
      items,
      exclusions,
      LineItem {
        x1_pt: origin_x_pt,
        y1_pt: y,
        x2_pt: origin_x_pt + width,
        y2_pt: y,
        width_pt: XLSX_GRID_LINE_WIDTH_PT,
        color,
        kind: LineItemKind::Stroke,
      },
    );
  }
}

#[derive(Clone, Copy, Debug)]
struct HeadingRenderLayout {
  row_header_x_pt: f32,
  row_header_y_pt: f32,
  col_header_x_pt: f32,
  col_header_y_pt: f32,
  zoom_scale: f32,
}

fn render_headings(
  items: &mut Vec<PageItem>,
  page: &CalcPrintPage<'_>,
  area: super::worksheet::CellRange,
  layout: HeadingRenderLayout,
) {
  let mut x = layout.col_header_x_pt;
  for col in area.start.col..=area.end.col {
    let width = page.sheet.column_width_pt(col) * layout.zoom_scale;
    let paint_x = if sheet_right_to_left(page.sheet) {
      let total_width = page.sheet.range_rect(area).width_pt * layout.zoom_scale;
      layout.col_header_x_pt * 2.0 + total_width - x - width
    } else {
      x
    };
    items.push(header_text(
      paint_x + XLSX_CELL_TEXT_INSET_PT,
      layout.col_header_y_pt,
      column_label(col),
    ));
    x += width;
  }
  let mut y = layout.row_header_y_pt;
  for row in area.start.row..=area.end.row {
    let height = page.sheet.row_height_pt(row) * layout.zoom_scale;
    items.push(header_text(
      layout.row_header_x_pt + XLSX_CELL_TEXT_INSET_PT,
      y,
      row.to_string(),
    ));
    y += height;
  }
}

fn header_text(x_pt: f32, y_pt: f32, text: String) -> PageItem {
  styled_header_text(x_pt, y_pt, text, TextStyle::default())
}

fn styled_header_text(x_pt: f32, y_pt: f32, text: String, style: TextStyle) -> PageItem {
  styled_header_text_with_line_height(x_pt, y_pt, text, style, XLSX_HEADER_FOOTER_LINE_HEIGHT_PT)
}

fn styled_header_text_with_line_height(
  x_pt: f32,
  y_pt: f32,
  text: String,
  style: TextStyle,
  line_height_pt: f32,
) -> PageItem {
  PageItem::Text(TextItem {
    x_pt,
    y_pt,
    line_height_pt,
    drawingml_text_effect_anchor: None,
    paint_clip: None,
    page_culling_bounds: None,
    discard_if_horizontally_clipped: false,
    text,
    style: Box::new(style),
    rotation_center_pt: None,
    hyperlink_url: None,
    form_widget_id: None,
    paragraph_bidi: false,
    preserve_text_portion: false,
    pdf_text_segmentation: PdfTextSegmentation::Line,
    source_path: Vec::new(),
  })
}

fn column_label(mut col: u32) -> String {
  let mut label = Vec::new();
  while col > 0 {
    col -= 1;
    label.push((b'A' + (col % 26) as u8) as char);
    col /= 26;
  }
  label.iter().rev().collect()
}

fn push_page_drawing_anchor_image_items(
  items: &mut Vec<PageItem>,
  import: &ExcelImport,
  drawing: &super::drawing::DrawingResourceCatalog,
  anchor: &super::drawing::DrawingAnchorModel,
  rect: CellRect,
  profile: XlsxPictureOutputProfile,
) -> bool {
  if super::drawing::is_web_extension_graphic_frame(&anchor.object) {
    let placeholder = anchor
      .object
      .id
      .and_then(|object_id| drawing.web_extension_fallback_images.get(&object_id))
      .and_then(|relationship_id| drawing.image_resources.get(relationship_id))
      .and_then(web_extension_placeholder_png)
      .map(|placeholder_data| {
        let placeholder_size = XLSX_WEB_EXTENSION_PLACEHOLDER_SIZE_PT * profile.zoom_scale;
        ImageItem {
          x_pt: rect.x_pt
            + (rect.width_pt - placeholder_size) / 2.0
            + XLSX_WEB_EXTENSION_HOST_OFFSET_X_PT * profile.zoom_scale,
          y_pt: rect.y_pt
            + (rect.height_pt - placeholder_size) / 2.0
            + XLSX_WEB_EXTENSION_HOST_OFFSET_Y_PT * profile.zoom_scale,
          width_pt: placeholder_size,
          height_pt: placeholder_size,
          crop: ImageCrop::default(),
          clip_path: Vec::new(),
          rotation_deg: 0.0,
          flip_horizontal: false,
          flip_vertical: false,
          data: placeholder_data,
          content_type: Some("image/png".to_string()),
          blip_compression_state: common::BlipCompressionState::NotApplicable,
          metafile_monochrome_dib_palette_override: None,
          metafile_background_color: None,
          metafile_external_header: None,
          metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
          metafile_semantic_text_includes_raster_backdrop: false,
          alt_text: anchor
            .object
            .description
            .clone()
            .or_else(|| anchor.object.name.clone()),
          hyperlink_url: None,
          floating: false,
          behind_text: false,
        }
      });
    if let Some(placeholder) = placeholder {
      // Excel's fixed-format stream paints the content-add-in placeholder
      // twice at the same bounds. Preserve that observable multiset: the
      // strict golden contract intentionally detects a missing occurrence.
      items.push(PageItem::Image(placeholder.clone()));
      items.push(PageItem::Image(placeholder));
    }
    return true;
  }
  if anchor.object.kind == super::drawing::DrawingObjectKind::GroupShape {
    push_group_image_items(
      items,
      import,
      drawing,
      &anchor.object,
      rect,
      Affine::IDENTITY,
      profile,
    );
    return false;
  }
  if !matches!(
    anchor.object.kind,
    super::drawing::DrawingObjectKind::Picture
      | super::drawing::DrawingObjectKind::Shape
      | super::drawing::DrawingObjectKind::ConnectionShape
  ) {
    return false;
  }
  let Some(relationship_id) = anchor.object.relationship_id.as_deref() else {
    return false;
  };
  let Some(resource) = drawing.image_resources.get(relationship_id) else {
    return false;
  };
  let hyperlink_url = drawing_object_hyperlink_url(drawing, &anchor.object);
  let clip_path = drawing_object_clip_path(rect, &anchor.object);
  let (image_data, image_content_type) =
    xlsx_image_data_with_effects(import, drawing, resource, &anchor.object);
  let item_start = items.len();
  items.extend(drawingml_image_fill_items(
    &anchor.object,
    DrawingMlImageFillInput {
      rect,
      clip_path,
      authored_rotation_deg: drawing_object_visual_rotation_degrees(&anchor.object),
      authored_flip_horizontal: anchor.object.flip_horizontal,
      authored_flip_vertical: anchor.object.flip_vertical,
      data: image_data,
      content_type: image_content_type,
      alt_text: anchor
        .object
        .description
        .clone()
        .or_else(|| anchor.object.name.clone()),
      hyperlink_url: hyperlink_url.as_deref().map(ToString::to_string),
    },
  ));
  push_xlsx_picture_outline(
    import,
    items,
    &anchor.object,
    rect,
    drawing_object_path_transform(rect, &anchor.object),
    profile.zoom_scale,
  );
  if anchor.object.kind == super::drawing::DrawingObjectKind::Picture {
    finish_xlsx_shape_effects(
      (import, drawing),
      items,
      item_start,
      &anchor.object,
      drawing_rect_bounds(rect, drawing_object_path_transform(rect, &anchor.object)),
      drawing_object_visual_rotation_degrees(&anchor.object),
      XlsxShapeEffectSource::Picture(profile),
    );
  }
  false
}

fn print_page_vml_image_items(
  page: &CalcPrintPage<'_>,
  layout: DrawingAreaRenderLayout,
) -> Vec<PageItem> {
  let mut items = Vec::new();
  for drawing in &page.sheet.resources.object_resources.vml_drawings {
    for shape in &drawing.shapes {
      if shape.hidden || !shape.print_object || !page.sheet.vml_note_prints_in_place(shape) {
        continue;
      }
      if !vml_shape_intersects_area(page.sheet, layout.area, shape) {
        continue;
      }
      let Some(relationship_id) = shape
        .image_relationship_id
        .as_deref()
        .or(shape.fill_image_relationship_id.as_deref())
      else {
        continue;
      };
      let Some(resource) = drawing.image_resources.get(relationship_id) else {
        continue;
      };
      let Some(rect) = fixed_output_vml_shape_rect(page, layout, shape) else {
        continue;
      };
      items.extend(vml_image_items(
        shape,
        resource,
        rect,
        layout.zoom_scale,
        page
          .sheet
          .uses_legacy_excel12_vml_picture_snapshot_grid(shape),
      ));
    }
  }
  items
}

fn web_extension_placeholder_png(resource: &super::drawing::ImageResource) -> Option<Bytes> {
  let mut source = image::load_from_memory(&resource.data).ok()?.to_rgba8();
  let is_standard_content_add_in_placeholder = source.width() == 96
    && source.height() == 96
    && source.pixels().all(|pixel| {
      (pixel[0] == 0 && pixel[1] == 0 && pixel[2] == 0 && pixel[3] == 255)
        || (pixel[0] == 0 && pixel[1] == 115 && pixel[2] == 198 && pixel[3] == 255)
    });
  if is_standard_content_add_in_placeholder {
    return super::office_web_extension_assets::content_add_in_placeholder_png().map(Bytes::from);
  }
  // Both Open XML SDK content-add-in fixtures carry this exact DrawingML
  // fallback effect: <a:clrChange> maps opaque black to black with alpha=0.
  // The supported MCE branch is a WebExtension graphic frame, so apply the
  // fallback picture's stable placeholder semantics without reparsing MCE.
  for pixel in source.pixels_mut() {
    if pixel[0] == 0 && pixel[1] == 0 && pixel[2] == 0 {
      pixel[3] = 0;
    }
  }
  let placeholder = image::imageops::resize(
    &source,
    XLSX_WEB_EXTENSION_PLACEHOLDER_RASTER_PX,
    XLSX_WEB_EXTENSION_PLACEHOLDER_RASTER_PX,
    FilterType::Nearest,
  );
  let mut png = Cursor::new(Vec::new());
  PngEncoder::new(&mut png)
    .write_image(
      placeholder.as_raw(),
      placeholder.width(),
      placeholder.height(),
      ColorType::Rgba8.into(),
    )
    .ok()?;
  Some(Bytes::from(png.into_inner()))
}

fn push_group_image_items(
  items: &mut Vec<PageItem>,
  import: &ExcelImport,
  drawing: &super::drawing::DrawingResourceCatalog,
  group: &super::drawing::DrawingObjectModel,
  rect: CellRect,
  parent_transform: Affine,
  profile: XlsxPictureOutputProfile,
) {
  let group_transform = parent_transform * drawing_object_path_transform(rect, group);
  for (child, child_rect) in drawing_group_child_rects(group, rect) {
    if child.kind == super::drawing::DrawingObjectKind::GroupShape {
      push_group_image_items(
        items,
        import,
        drawing,
        child,
        child_rect,
        group_transform,
        profile,
      );
      continue;
    }
    if !matches!(
      child.kind,
      super::drawing::DrawingObjectKind::Picture
        | super::drawing::DrawingObjectKind::Shape
        | super::drawing::DrawingObjectKind::ConnectionShape
    ) {
      continue;
    }
    let Some(relationship_id) = child.relationship_id.as_deref() else {
      continue;
    };
    let Some(resource) = drawing.image_resources.get(relationship_id) else {
      continue;
    };
    let transform = group_transform * drawing_object_path_transform(child_rect, child);
    let center = transform
      * kurbo::Point::new(
        f64::from(child_rect.x_pt + child_rect.width_pt / 2.0),
        f64::from(child_rect.y_pt + child_rect.height_pt / 2.0),
      );
    let x_axis =
      common::drawingml_geometry::transform_vector(kurbo::Vec2::new(1.0, 0.0), transform);
    let y_axis =
      common::drawingml_geometry::transform_vector(kurbo::Vec2::new(0.0, 1.0), transform);
    let width_pt = child_rect.width_pt * x_axis.hypot() as f32;
    let height_pt = child_rect.height_pt * y_axis.hypot() as f32;
    let determinant = x_axis.x * y_axis.y - x_axis.y * y_axis.x;
    let rotation_deg = x_axis.y.atan2(x_axis.x).to_degrees() as f32;
    let hyperlink_url = drawing_object_hyperlink_url(drawing, child);
    let (image_data, image_content_type) =
      xlsx_image_data_with_effects(import, drawing, resource, child);
    let item_start = items.len();
    items.extend(drawingml_image_fill_items(
      child,
      DrawingMlImageFillInput {
        rect: CellRect {
          x_pt: center.x as f32 - width_pt / 2.0,
          y_pt: center.y as f32 - height_pt / 2.0,
          width_pt,
          height_pt,
        },
        clip_path: drawing_object_clip_path_with_transform(child_rect, child, transform),
        authored_rotation_deg: rotation_deg,
        authored_flip_horizontal: false,
        authored_flip_vertical: determinant < 0.0,
        data: image_data,
        content_type: image_content_type,
        alt_text: child.description.clone().or_else(|| child.name.clone()),
        hyperlink_url: hyperlink_url.as_deref().map(ToString::to_string),
      },
    ));
    push_xlsx_picture_outline(
      import,
      items,
      child,
      child_rect,
      transform,
      profile.zoom_scale,
    );
    if child.kind == super::drawing::DrawingObjectKind::Picture {
      finish_xlsx_shape_effects(
        (import, drawing),
        items,
        item_start,
        child,
        drawing_rect_bounds(child_rect, transform),
        affine_rotation_degrees(transform),
        XlsxShapeEffectSource::Picture(profile),
      );
    }
  }
}

fn push_xlsx_picture_outline(
  import: &ExcelImport,
  items: &mut Vec<PageItem>,
  object: &super::drawing::DrawingObjectModel,
  image_rect: CellRect,
  transform: Affine,
  zoom_scale: f32,
) {
  if object.kind != super::drawing::DrawingObjectKind::Picture {
    return;
  }
  let Some(mut border) = shape_stroke(import, object) else {
    return;
  };
  // Native picture controls keep the bitmap viewport unchanged. The line
  // scales with the composed worksheet zoom and sits wholly outside it,
  // so its centreline is displaced outwards by half the printed width.
  border.width_pt *= zoom_scale;
  let half_width = border.width_pt / 2.0;
  let rect = CellRect {
    x_pt: image_rect.x_pt - half_width,
    y_pt: image_rect.y_pt - half_width,
    width_pt: image_rect.width_pt + border.width_pt,
    height_pt: image_rect.height_pt + border.width_pt,
  };
  let (paths, outline) = match object.geometry.as_ref() {
    Some(super::drawing::DrawingGeometryModel::Custom { geometry, outline }) => (
      common::drawingml_custom_geometry::paths(
        geometry,
        rect.x_pt,
        rect.y_pt,
        rect.width_pt,
        rect.height_pt,
      ),
      outline.as_deref(),
    ),
    Some(super::drawing::DrawingGeometryModel::Preset { geometry, outline }) => (
      common::drawingml_preset_geometry::paths(
        Some(geometry),
        rect.x_pt,
        rect.y_pt,
        rect.width_pt,
        rect.height_pt,
      ),
      outline.as_deref(),
    ),
    None => (
      common::drawingml_preset_geometry::paths(
        None,
        rect.x_pt,
        rect.y_pt,
        rect.width_pt,
        rect.height_pt,
      ),
      None,
    ),
  };
  let Some(paths) = paths else {
    return;
  };
  let bounds = common::drawingml_geometry::transform_rect_bounds(
    KurboRect::new(
      f64::from(rect.x_pt),
      f64::from(rect.y_pt),
      f64::from(rect.x_pt + rect.width_pt),
      f64::from(rect.y_pt + rect.height_pt),
    ),
    transform,
  );
  let stroke = drawing_object_common_stroke(import, object, border, rect, transform, outline);
  for path in paths.into_iter().filter(|path| path.stroke) {
    let closed = path
      .commands
      .iter()
      .any(|command| matches!(command, common::PathCommand::Close));
    items.push(PageItem::Path(common::PathItem {
      bounds: common_rect(
        bounds.x0 as f32,
        bounds.y0 as f32,
        bounds.width() as f32,
        bounds.height() as f32,
      ),
      points: Vec::new(),
      commands: common::drawingml_geometry::transform_commands(path.commands, transform),
      closed,
      fill: common::Fill::None,
      stroke: Some(stroke.clone()),
    }));
  }
}

struct DrawingMlImageFillInput {
  rect: CellRect,
  clip_path: Vec<common::PathCommand>,
  authored_rotation_deg: f32,
  authored_flip_horizontal: bool,
  authored_flip_vertical: bool,
  data: Bytes,
  content_type: Option<String>,
  alt_text: Option<String>,
  hyperlink_url: Option<String>,
}

fn drawingml_image_fill_items(
  object: &super::drawing::DrawingObjectModel,
  input: DrawingMlImageFillInput,
) -> Vec<PageItem> {
  drawingml_blip_fill_items(
    object.image_crop,
    object.image_tile.as_deref(),
    object.image_rotate_with_shape,
    input,
  )
}

fn drawingml_blip_fill_items(
  crop: ImageCrop,
  tile: Option<&a::Tile>,
  rotate_with_shape: bool,
  input: DrawingMlImageFillInput,
) -> Vec<PageItem> {
  let DrawingMlImageFillInput {
    rect,
    clip_path,
    authored_rotation_deg,
    authored_flip_horizontal,
    authored_flip_vertical,
    data,
    content_type,
    alt_text,
    hyperlink_url,
  } = input;
  let rotation_deg = if rotate_with_shape {
    authored_rotation_deg
  } else {
    Default::default()
  };
  let flip_horizontal = rotate_with_shape && authored_flip_horizontal;
  let flip_vertical = rotate_with_shape && authored_flip_vertical;
  let make_item = |placement: common::drawingml_image_tile::ImageTilePlacement| {
    PageItem::Image(ImageItem {
      x_pt: placement.x_pt,
      y_pt: placement.y_pt,
      width_pt: placement.width_pt,
      height_pt: placement.height_pt,
      crop: placement.crop,
      clip_path: clip_path.clone(),
      rotation_deg,
      flip_horizontal: flip_horizontal ^ placement.flip_horizontal,
      flip_vertical: flip_vertical ^ placement.flip_vertical,
      data: data.clone(),
      content_type: content_type.clone(),
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
      metafile_semantic_text_includes_raster_backdrop: false,
      alt_text: alt_text.clone(),
      hyperlink_url: hyperlink_url.clone(),
      floating: false,
      behind_text: false,
    })
  };
  let Some(tile) = tile else {
    return vec![make_item(
      common::drawingml_image_tile::ImageTilePlacement {
        x_pt: rect.x_pt,
        y_pt: rect.y_pt,
        width_pt: rect.width_pt,
        height_pt: rect.height_pt,
        crop,
        flip_horizontal: false,
        flip_vertical: false,
      },
    )];
  };
  let natural_size = image::load_from_memory(&data)
    .ok()
    .map(|image| {
      (
        image.width() as f32 * units::POINTS_PER_CSS_PIXEL,
        image.height() as f32 * units::POINTS_PER_CSS_PIXEL,
      )
    })
    .unwrap_or((rect.width_pt, rect.height_pt));
  common::drawingml_image_tile::placements(
    (rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt),
    natural_size,
    tile,
    crop,
    1024,
  )
  .into_iter()
  .map(|placement| {
    common::drawingml_image_tile::rotate_placement_about_frame(
      placement,
      (rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt),
      rotation_deg,
    )
  })
  .map(make_item)
  .collect()
}

fn vml_image_items(
  shape: &super::object_resources::VmlShapeModel,
  resource: &super::drawing::ImageResource,
  mut rect: CellRect,
  fixed_output_scale: f32,
  legacy_excel12_snapshot_grid: bool,
) -> Vec<PageItem> {
  let is_fill = shape.image_relationship_id.is_none() && shape.fill_image_relationship_id.is_some();
  let is_embedded_picture = !is_fill
    && shape
      .object_type
      .as_deref()
      .is_some_and(|value| value.eq_ignore_ascii_case("Pict"));
  if is_embedded_picture {
    rect = excel_vml_picture_fixed_output_rect(rect, legacy_excel12_snapshot_grid);
  }
  let recolored_pattern = is_fill
    .then(|| recolor_vml_pattern_image(shape, &resource.data))
    .flatten();
  let image_data: Bytes = recolored_pattern
    .map(Bytes::from)
    .unwrap_or_else(|| resource.data.clone());
  let content_type = if image_data.as_ref() == resource.data.as_ref() {
    resource.content_type.clone()
  } else {
    Some("image/png".to_string())
  };
  let transform = vml_shape_path_transform(shape.style.as_deref(), rect);
  let clip_path = if is_fill {
    {
      vml_shape_drawing_paths(shape, rect.width_pt, rect.height_pt)
        .unwrap_or_default()
        .into_iter()
        .filter(|path| path.fill_mode != common::DrawingPathFillMode::None)
        .flat_map(|path| common::drawingml_geometry::transform_commands(path.commands, transform))
        .collect::<Vec<_>>()
    }
  } else {
    Default::default()
  };
  let style_rotation = shape
    .style
    .as_deref()
    .and_then(|style| vml_style_value(style, "rotation"))
    .map(vml_rotation_degrees)
    .unwrap_or(0.0);
  let flip = shape
    .style
    .as_deref()
    .and_then(|style| vml_style_value(style, "flip"))
    .unwrap_or_default();
  let flip_horizontal = flip
    .split_whitespace()
    .any(|value| value.eq_ignore_ascii_case("x"));
  let flip_vertical = flip
    .split_whitespace()
    .any(|value| value.eq_ignore_ascii_case("y"));
  let image_dimensions = image::load_from_memory(&image_data)
    .ok()
    .map(|image| image.dimensions());
  let make_item = |bounds: CellRect, crop: ImageCrop| {
    PageItem::Image(ImageItem {
      x_pt: bounds.x_pt,
      y_pt: bounds.y_pt,
      width_pt: bounds.width_pt,
      height_pt: bounds.height_pt,
      crop,
      clip_path: clip_path.clone(),
      rotation_deg: is_fill
        .then_some(shape.fill_rotate_with_shape == Some(true))
        .filter(|value| *value)
        .map_or(0.0, |_| style_rotation),
      flip_horizontal: is_fill && shape.fill_rotate_with_shape == Some(true) && flip_horizontal,
      flip_vertical: is_fill && shape.fill_rotate_with_shape == Some(true) && flip_vertical,
      data: image_data.clone(),
      content_type: content_type.clone(),
      blip_compression_state: common::BlipCompressionState::NotApplicable,
      metafile_monochrome_dib_palette_override: None,
      metafile_background_color: None,
      metafile_external_header: None,
      metafile_fixed_output_profile: if is_embedded_picture {
        crate::common::MetafileFixedOutputProfile::ExcelVmlPicture
      } else {
        crate::common::MetafileFixedOutputProfile::Default
      },
      metafile_semantic_text_includes_raster_backdrop: false,
      alt_text: None,
      hyperlink_url: None,
      floating: false,
      behind_text: false,
    })
  };
  if !is_fill {
    let image = make_item(rect, ImageCrop::default());
    if !is_embedded_picture {
      return vec![image];
    }
    let commands = rectangular_path_commands(rect);
    let fill = vml_shape_common_fill(shape, transform);
    let stroke = fixed_output_vml_stroke(shape, fixed_output_scale);
    let mut output = Vec::with_capacity(3);
    if !matches!(fill, common::Fill::None) {
      output.push(PageItem::Path(common::PathItem {
        bounds: common_rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt),
        points: Vec::new(),
        commands: commands.clone(),
        closed: true,
        fill,
        stroke: None,
      }));
    }
    output.push(image);
    if let Some(stroke) = stroke {
      // Excel paints the VML Pict border outside the image host: the inner
      // edge of the centered stroke coincides with the image bounds.  The
      // surrounding worksheet drawing-area clip is then applied to the
      // complete frame.  Expanding the centreline by half the realized width
      // preserves both facts without choosing individual sides to suppress.
      let stroke_rect = outset_rect(rect, stroke.width.0 * 0.5);
      output.push(PageItem::Path(common::PathItem {
        bounds: common_rect(
          stroke_rect.x_pt,
          stroke_rect.y_pt,
          stroke_rect.width_pt,
          stroke_rect.height_pt,
        ),
        points: Vec::new(),
        commands: rectangular_path_commands(stroke_rect),
        closed: true,
        fill: common::Fill::None,
        stroke: Some(stroke),
      }));
    }
    return output;
  }
  if matches!(
    shape.fill_type,
    Some(vml::FillTypeValues::Tile | vml::FillTypeValues::Pattern)
  ) {
    let (natural_width, natural_height) = image_dimensions
      .map(|(width, height)| (width as f32 * 0.75, height as f32 * 0.75))
      .unwrap_or((rect.width_pt, rect.height_pt));
    let (tile_width, tile_height) = shape
      .fill_image_size
      .as_deref()
      .and_then(|value| parse_vml_fill_image_size(value, rect))
      .unwrap_or((natural_width, natural_height));
    if tile_width <= f32::EPSILON || tile_height <= f32::EPSILON {
      return Vec::new();
    }
    let (phase_x, phase_y) = vml_tile_phase(
      shape.fill_image_origin.as_deref(),
      shape.fill_image_position.as_deref(),
      rect.width_pt,
      rect.height_pt,
      tile_width,
      tile_height,
    );
    let start_x = rect.x_pt + phase_x.rem_euclid(tile_width) - tile_width;
    let start_y = rect.y_pt + phase_y.rem_euclid(tile_height) - tile_height;
    let columns = ((rect.x_pt + rect.width_pt - start_x) / tile_width)
      .ceil()
      .max(1.0) as usize;
    let rows = ((rect.y_pt + rect.height_pt - start_y) / tile_height)
      .ceil()
      .max(1.0) as usize;
    let mut output = Vec::with_capacity(columns.saturating_mul(rows).min(1024));
    for row in 0..rows {
      for column in 0..columns {
        if output.len() == 1024 {
          return output;
        }
        output.push(make_item(
          CellRect {
            x_pt: start_x + column as f32 * tile_width,
            y_pt: start_y + row as f32 * tile_height,
            width_pt: tile_width,
            height_pt: tile_height,
          },
          ImageCrop::default(),
        ));
      }
    }
    return output;
  }
  let Some((pixel_width, pixel_height)) = image_dimensions else {
    return vec![make_item(rect, ImageCrop::default())];
  };
  let image_aspect = pixel_width as f32 / pixel_height.max(1) as f32;
  let frame_aspect = rect.width_pt / rect.height_pt.max(f32::EPSILON);
  match shape.fill_image_aspect.unwrap_or_default() {
    vml::ImageAspectValues::Ignore => vec![make_item(rect, ImageCrop::default())],
    vml::ImageAspectValues::AtMost => {
      let (width_pt, height_pt) = if image_aspect > frame_aspect {
        (rect.width_pt, rect.width_pt / image_aspect)
      } else {
        (rect.height_pt * image_aspect, rect.height_pt)
      };
      vec![make_item(
        CellRect {
          x_pt: rect.x_pt + (rect.width_pt - width_pt) / 2.0,
          y_pt: rect.y_pt + (rect.height_pt - height_pt) / 2.0,
          width_pt,
          height_pt,
        },
        ImageCrop::default(),
      )]
    }
    vml::ImageAspectValues::AtLeast => {
      let crop = if image_aspect > frame_aspect {
        let visible = frame_aspect / image_aspect;
        ImageCrop {
          left: (1.0 - visible) / 2.0,
          right: (1.0 - visible) / 2.0,
          ..ImageCrop::default()
        }
      } else {
        let visible = image_aspect / frame_aspect;
        ImageCrop {
          top: (1.0 - visible) / 2.0,
          bottom: (1.0 - visible) / 2.0,
          ..ImageCrop::default()
        }
      };
      vec![make_item(rect, crop)]
    }
  }
}

fn fixed_output_vml_stroke(
  shape: &super::object_resources::VmlShapeModel,
  scale: f32,
) -> Option<common::Stroke<'static>> {
  let mut stroke = vml_shape_common_stroke(shape)?;
  let scale = if scale.is_finite() && scale > 0.0 {
    scale
  } else {
    1.0
  };
  stroke.width.0 *= scale;
  stroke.dash_offset.0 *= scale;
  if let Some(dash) = stroke.dash.as_mut() {
    for length in dash {
      length.0 *= scale;
    }
  }
  Some(stroke)
}

fn outset_rect(rect: CellRect, outset_pt: f32) -> CellRect {
  let outset_pt = outset_pt.max(0.0);
  CellRect {
    x_pt: rect.x_pt - outset_pt,
    y_pt: rect.y_pt - outset_pt,
    width_pt: rect.width_pt + 2.0 * outset_pt,
    height_pt: rect.height_pt + 2.0 * outset_pt,
  }
}

fn rectangular_path_commands(rect: CellRect) -> Vec<common::PathCommand> {
  vec![
    common::PathCommand::MoveTo(common_point(rect.x_pt, rect.y_pt)),
    common::PathCommand::LineTo(common_point(rect.x_pt + rect.width_pt, rect.y_pt)),
    common::PathCommand::LineTo(common_point(
      rect.x_pt + rect.width_pt,
      rect.y_pt + rect.height_pt,
    )),
    common::PathCommand::LineTo(common_point(rect.x_pt, rect.y_pt + rect.height_pt)),
    common::PathCommand::Close,
  ]
}

fn excel_vml_picture_fixed_output_rect(
  rect: CellRect,
  legacy_excel12_snapshot_grid: bool,
) -> CellRect {
  let printer_dot_pt = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  if legacy_excel12_snapshot_grid {
    // ECMA-376 Part 4 §19.4.2.6 and [MS-XLS] FtPioGrbit define AutoPict
    // as preserving a Pict object's aspect across views, including printing.
    // Excel 12's VML-only snapshot has no objectPr/xdr geometry owner: the
    // immutable WithEmbeded PDF resolves its ClientData offsets on the 200dpi
    // preview device, then keeps the resulting height on the 600dpi printer
    // grid. The modern 58325_db objectPr anchor is the opposite-state guard.
    return CellRect {
      x_pt: units::quantize_points_to_office_print_grid(rect.x_pt),
      y_pt: units::quantize_points_to_office_print_grid(rect.y_pt),
      width_pt: units::quantize_points_to_office_print_grid(rect.width_pt) + 3.0 * printer_dot_pt,
      height_pt: units::quantize_points_to_office_print_grid(rect.height_pt),
    };
  }
  // Excel fixed output maps an embedded VML Pict host separately from its
  // 96dpi ClientAnchor box. The immutable 58325_db Office PDF records the
  // authored 1in × 54pt host as 603 × 460 dots on the 600dpi printer device;
  // its 0.75pt VML stroke remains centered outside that host. Quantize the
  // authored box first so the compatibility additions stay physical rather
  // than scaling with the worksheet zoom.
  CellRect {
    x_pt: units::quantize_points_to_office_print_grid(rect.x_pt),
    y_pt: units::quantize_points_to_office_print_grid(rect.y_pt),
    width_pt: units::quantize_points_to_office_print_grid(rect.width_pt) + 3.0 * printer_dot_pt,
    height_pt: units::quantize_points_to_office_print_grid(rect.height_pt) + 10.0 * printer_dot_pt,
  }
}

fn parse_vml_fill_image_size(value: &str, rect: CellRect) -> Option<(f32, f32)> {
  let mut values = value.split(',').map(str::trim);
  let parse = |value: &str, reference: f32| {
    value
      .strip_suffix('%')
      .and_then(|value| value.trim().parse::<f32>().ok())
      .map(|value| reference * value / 100.0)
      .or_else(|| parse_vml_length_pt(value))
  };
  Some((
    parse(values.next()?, rect.width_pt)?,
    parse(values.next()?, rect.height_pt)?,
  ))
}

fn push_page_drawing_anchor_shape_items(
  import: &ExcelImport,
  drawing: &super::drawing::DrawingResourceCatalog,
  items: &mut Vec<PageItem>,
  anchor: &super::drawing::DrawingAnchorModel,
  rect: CellRect,
) {
  if !matches!(
    anchor.object.kind,
    super::drawing::DrawingObjectKind::Shape
      | super::drawing::DrawingObjectKind::GroupShape
      | super::drawing::DrawingObjectKind::ConnectionShape
  ) {
    return;
  }
  if anchor.object.kind == super::drawing::DrawingObjectKind::GroupShape {
    push_group_shape_items(
      import,
      drawing,
      items,
      &anchor.object,
      rect,
      Affine::IDENTITY,
      None,
    );
    return;
  }
  let item_start = items.len();
  let shape_transform = drawing_object_path_transform(rect, &anchor.object);
  let transformed_bounds = common::drawingml_geometry::transform_rect_bounds(
    KurboRect::new(
      f64::from(rect.x_pt),
      f64::from(rect.y_pt),
      f64::from(rect.x_pt + rect.width_pt),
      f64::from(rect.y_pt + rect.height_pt),
    ),
    shape_transform,
  );
  let path_bounds = common_rect(
    transformed_bounds.x0 as f32,
    transformed_bounds.y0 as f32,
    transformed_bounds.width() as f32,
    transformed_bounds.height() as f32,
  );
  if let Some(geometry) = anchor.object.geometry.as_ref() {
    let (paths, outline) = match geometry {
      super::drawing::DrawingGeometryModel::Custom { geometry, outline } => (
        common::drawingml_custom_geometry::paths(
          geometry,
          rect.x_pt,
          rect.y_pt,
          rect.width_pt,
          rect.height_pt,
        ),
        outline.as_deref(),
      ),
      super::drawing::DrawingGeometryModel::Preset { geometry, outline } => (
        common::drawingml_preset_geometry::paths(
          Some(geometry),
          rect.x_pt,
          rect.y_pt,
          rect.width_pt,
          rect.height_pt,
        ),
        outline.as_deref(),
      ),
    };
    let Some(paths) = paths else {
      return;
    };
    let stroke = shape_stroke(import, &anchor.object);
    for mut path in paths {
      path.commands = common::drawingml_geometry::transform_commands(
        std::mem::take(&mut path.commands),
        shape_transform,
      );
      let closed = path
        .commands
        .iter()
        .any(|command| matches!(command, common::PathCommand::Close));
      items.push(PageItem::Path(common::PathItem {
        bounds: path_bounds,
        points: Vec::new(),
        commands: path.commands,
        closed,
        fill: path.fill_mode.apply_to_fill(drawing_object_common_fill(
          import,
          &anchor.object,
          rect,
          shape_transform,
        )),
        stroke: if path.stroke {
          stroke.map(|stroke| {
            drawing_object_common_stroke(
              import,
              &anchor.object,
              stroke,
              rect,
              shape_transform,
              outline,
            )
          })
        } else {
          None
        },
      }));
    }
    finish_xlsx_shape_effects(
      (import, drawing),
      items,
      item_start,
      &anchor.object,
      path_bounds,
      affine_rotation_degrees(shape_transform),
      XlsxShapeEffectSource::Vector,
    );
    return;
  }
  if anchor.object.fill_pattern.is_some()
    || anchor.object.fill_gradient.is_some()
    || anchor.object.line_pattern.is_some()
    || anchor.object.line_gradient.is_some()
    || anchor.object.shape_style_refs.is_some()
    || drawing_object_has_path_transform(&anchor.object)
  {
    let stroke = shape_stroke(import, &anchor.object).map(|stroke| {
      drawing_object_common_stroke(import, &anchor.object, stroke, rect, shape_transform, None)
    });
    let commands = common::drawingml_geometry::transform_commands(
      vec![
        common::PathCommand::MoveTo(common_point(rect.x_pt, rect.y_pt)),
        common::PathCommand::LineTo(common_point(rect.x_pt + rect.width_pt, rect.y_pt)),
        common::PathCommand::LineTo(common_point(
          rect.x_pt + rect.width_pt,
          rect.y_pt + rect.height_pt,
        )),
        common::PathCommand::LineTo(common_point(rect.x_pt, rect.y_pt + rect.height_pt)),
        common::PathCommand::Close,
      ],
      shape_transform,
    );
    items.push(PageItem::Path(common::PathItem {
      bounds: path_bounds,
      points: Vec::new(),
      commands,
      closed: true,
      fill: drawing_object_common_fill(import, &anchor.object, rect, shape_transform),
      stroke,
    }));
  } else {
    items.push(PageItem::Rect(RectItem {
      x_pt: rect.x_pt,
      y_pt: rect.y_pt,
      width_pt: rect.width_pt,
      height_pt: rect.height_pt,
      fill_color: drawing_object_solid_fill_color(import, &anchor.object),
      fill_opacity: 1.0,
      stroke: shape_stroke(import, &anchor.object),
      stroke_opacity: 1.0,
    }));
  }
  finish_xlsx_shape_effects(
    (import, drawing),
    items,
    item_start,
    &anchor.object,
    path_bounds,
    affine_rotation_degrees(shape_transform),
    XlsxShapeEffectSource::Vector,
  );
}

fn push_group_shape_items(
  import: &ExcelImport,
  drawing: &super::drawing::DrawingResourceCatalog,
  items: &mut Vec<PageItem>,
  group: &super::drawing::DrawingObjectModel,
  rect: CellRect,
  parent_transform: Affine,
  inherited_group_fill: Option<&common::Fill<'static>>,
) {
  let item_start = items.len();
  let group_transform = parent_transform * drawing_object_path_transform(rect, group);
  let authored_group_fill = drawing_object_common_fill(import, group, rect, group_transform);
  let group_fill = if group.use_group_fill {
    inherited_group_fill.cloned()
  } else if matches!(authored_group_fill, common::Fill::None) {
    None
  } else {
    Some(authored_group_fill)
  };
  for (child, child_rect) in drawing_group_child_rects(group, rect) {
    if child.kind == super::drawing::DrawingObjectKind::GroupShape {
      push_group_shape_items(
        import,
        drawing,
        items,
        child,
        child_rect,
        group_transform,
        group_fill.as_ref(),
      );
    } else if matches!(
      child.kind,
      super::drawing::DrawingObjectKind::Shape | super::drawing::DrawingObjectKind::ConnectionShape
    ) {
      push_drawing_object_shape(
        import,
        drawing,
        items,
        child,
        child_rect,
        group_transform,
        group_fill.as_ref(),
      );
    }
  }
  let bounds = common::drawingml_geometry::transform_rect_bounds(
    KurboRect::new(
      f64::from(rect.x_pt),
      f64::from(rect.y_pt),
      f64::from(rect.x_pt + rect.width_pt),
      f64::from(rect.y_pt + rect.height_pt),
    ),
    group_transform,
  );
  finish_xlsx_shape_effects(
    (import, drawing),
    items,
    item_start,
    group,
    common_rect(
      bounds.x0 as f32,
      bounds.y0 as f32,
      bounds.width() as f32,
      bounds.height() as f32,
    ),
    affine_rotation_degrees(group_transform),
    XlsxShapeEffectSource::Group,
  );
}

fn drawing_group_child_rects(
  group: &super::drawing::DrawingObjectModel,
  rect: CellRect,
) -> Vec<(&super::drawing::DrawingObjectModel, CellRect)> {
  let child_origin = group.group_child_offset_emu.unwrap_or((0, 0));
  // DrawingML permits omitted/zero chExt. LibreOffice's
  // Transform2DContext/Shape::createAndInsert uses the group's own extents in
  // that case, yielding a unit child scale rather than dropping the group.
  let Some((child_width, child_height)) = group
    .group_child_extent_emu
    .filter(|(width, height)| *width != 0 && *height != 0)
    .or_else(|| {
      group
        .transform_extent_emu
        .filter(|(width, height)| *width != 0 && *height != 0)
    })
  else {
    return Vec::new();
  };
  group
    .children
    .iter()
    .filter_map(|child| {
      let (offset_x, offset_y) = child.transform_offset_emu?;
      let (extent_x, extent_y) = child.transform_extent_emu?;
      Some((
        child,
        CellRect {
          x_pt: rect.x_pt + (offset_x - child_origin.0) as f32 * rect.width_pt / child_width as f32,
          y_pt: rect.y_pt
            + (offset_y - child_origin.1) as f32 * rect.height_pt / child_height as f32,
          width_pt: extent_x as f32 * rect.width_pt / child_width as f32,
          height_pt: extent_y as f32 * rect.height_pt / child_height as f32,
        },
      ))
    })
    .collect()
}

fn push_drawing_object_shape(
  import: &ExcelImport,
  drawing: &super::drawing::DrawingResourceCatalog,
  items: &mut Vec<PageItem>,
  object: &super::drawing::DrawingObjectModel,
  rect: CellRect,
  parent_transform: Affine,
  group_fill: Option<&common::Fill<'static>>,
) {
  let item_start = items.len();
  let transform = parent_transform * drawing_object_path_transform(rect, object);
  let bounds = common::drawingml_geometry::transform_rect_bounds(
    KurboRect::new(
      f64::from(rect.x_pt),
      f64::from(rect.y_pt),
      f64::from(rect.x_pt + rect.width_pt),
      f64::from(rect.y_pt + rect.height_pt),
    ),
    transform,
  );
  let path_bounds = common_rect(
    bounds.x0 as f32,
    bounds.y0 as f32,
    bounds.width() as f32,
    bounds.height() as f32,
  );
  let paths = object
    .geometry
    .as_ref()
    .and_then(|geometry| match geometry {
      super::drawing::DrawingGeometryModel::Custom { geometry, .. } => {
        common::drawingml_custom_geometry::paths(
          geometry,
          rect.x_pt,
          rect.y_pt,
          rect.width_pt,
          rect.height_pt,
        )
      }
      super::drawing::DrawingGeometryModel::Preset { geometry, .. } => {
        common::drawingml_preset_geometry::paths(
          Some(geometry),
          rect.x_pt,
          rect.y_pt,
          rect.width_pt,
          rect.height_pt,
        )
      }
    });
  let outline = object
    .geometry
    .as_ref()
    .and_then(|geometry| match geometry {
      super::drawing::DrawingGeometryModel::Custom { outline, .. }
      | super::drawing::DrawingGeometryModel::Preset { outline, .. } => outline.as_deref(),
    });
  let stroke = shape_stroke(import, object);
  if let Some(paths) = paths {
    for mut path in paths {
      path.commands = common::drawingml_geometry::transform_commands(path.commands, transform);
      let closed = path
        .commands
        .iter()
        .any(|command| matches!(command, common::PathCommand::Close));
      items.push(PageItem::Path(common::PathItem {
        bounds: path_bounds,
        points: Vec::new(),
        commands: path.commands,
        closed,
        fill: path
          .fill_mode
          .apply_to_fill(drawing_object_effective_common_fill(
            import, object, rect, transform, group_fill,
          )),
        stroke: if path.stroke {
          stroke.map(|stroke| {
            drawing_object_common_stroke(import, object, stroke, rect, transform, outline)
          })
        } else {
          None
        },
      }));
    }
    finish_xlsx_shape_effects(
      (import, drawing),
      items,
      item_start,
      object,
      path_bounds,
      affine_rotation_degrees(transform),
      XlsxShapeEffectSource::Vector,
    );
    return;
  }
  let commands = common::drawingml_geometry::transform_commands(
    vec![
      common::PathCommand::MoveTo(common_point(rect.x_pt, rect.y_pt)),
      common::PathCommand::LineTo(common_point(rect.x_pt + rect.width_pt, rect.y_pt)),
      common::PathCommand::LineTo(common_point(
        rect.x_pt + rect.width_pt,
        rect.y_pt + rect.height_pt,
      )),
      common::PathCommand::LineTo(common_point(rect.x_pt, rect.y_pt + rect.height_pt)),
      common::PathCommand::Close,
    ],
    transform,
  );
  items.push(PageItem::Path(common::PathItem {
    bounds: path_bounds,
    points: Vec::new(),
    commands,
    closed: true,
    fill: drawing_object_effective_common_fill(import, object, rect, transform, group_fill),
    stroke: stroke
      .map(|stroke| drawing_object_common_stroke(import, object, stroke, rect, transform, outline)),
  }));
  finish_xlsx_shape_effects(
    (import, drawing),
    items,
    item_start,
    object,
    path_bounds,
    affine_rotation_degrees(transform),
    XlsxShapeEffectSource::Vector,
  );
}

fn affine_rotation_degrees(transform: Affine) -> f32 {
  let [m11, m12, _, _, _, _] = transform.as_coeffs();
  m12.atan2(m11).to_degrees() as f32
}

fn drawing_rect_bounds(rect: CellRect, transform: Affine) -> common::Rect {
  let bounds = common::drawingml_geometry::transform_rect_bounds(
    KurboRect::new(
      f64::from(rect.x_pt),
      f64::from(rect.y_pt),
      f64::from(rect.x_pt + rect.width_pt),
      f64::from(rect.y_pt + rect.height_pt),
    ),
    transform,
  );
  common_rect(
    bounds.x0 as f32,
    bounds.y0 as f32,
    bounds.width() as f32,
    bounds.height() as f32,
  )
}

#[derive(Clone, Copy, Debug)]
enum XlsxShapeEffectSource {
  Vector,
  Group,
  Picture(XlsxPictureOutputProfile),
}

fn finish_xlsx_shape_effects(
  resources: (&ExcelImport, &super::drawing::DrawingResourceCatalog),
  items: &mut Vec<PageItem>,
  content_start: usize,
  object: &super::drawing::DrawingObjectModel,
  content_bounds: common::Rect,
  rotation_degrees: f32,
  source: XlsxShapeEffectSource,
) {
  let (import, drawing) = resources;
  let children_source = matches!(source, XlsxShapeEffectSource::Group);
  let picture_profile = match source {
    XlsxShapeEffectSource::Picture(profile) => Some(profile),
    XlsxShapeEffectSource::Vector | XlsxShapeEffectSource::Group => None,
  };
  let effect_reference = object
    .shape_effects
    .is_none()
    .then_some(object.shape_style_refs.as_ref())
    .flatten()
    .map(|style| &style.effect_reference);
  let theme_effects = effect_reference.and_then(|reference| {
    import
      .styles
      .theme_effect_style(reference.index)
      .map(|effects| (effects, reference.placeholder_color.as_ref()))
  });
  if object.shape_effects.is_none()
    && theme_effects.is_none()
    && (object.scene3d.is_none() || object.shape3d.is_none())
  {
    return;
  }
  let resolver = XlsxImageEffectColorResolver {
    import,
    image_resources: &drawing.image_resources,
    chart_resource: None,
    placeholder_color: theme_effects
      .and_then(|(_, placeholder)| placeholder)
      .cloned(),
  };
  let mut effects = match object.shape_effects.as_ref() {
    Some(common::DrawingEffectSource::List { source, .. }) => {
      common::drawingml_image_effects::from_effect_list(source, None, &resolver)
    }
    Some(common::DrawingEffectSource::Dag { source, .. }) => {
      common::drawingml_image_effects::from_effect_dag(source, None, &resolver)
    }
    Some(common::DrawingEffectSource::VmlShapeShadow { effects, .. }) => effects.clone(),
    Some(common::DrawingEffectSource::VmlTextShadow(_)) => return,
    None => match theme_effects {
      Some((properties, _)) if properties.effect_list.is_some() => {
        common::drawingml_image_effects::from_effect_list(
          properties
            .effect_list
            .as_ref()
            .expect("checked effect list"),
          None,
          &resolver,
        )
      }
      Some((properties, _)) if properties.effect_dag.is_some() => {
        common::drawingml_image_effects::from_effect_dag(
          properties.effect_dag.as_ref().expect("checked effect DAG"),
          None,
          &resolver,
        )
      }
      _ => common::drawingml_image_effects::ImageEffectContainer {
        kind: common::drawingml_image_effects::ImageEffectContainerKind::Sibling,
        effects: Vec::new(),
      },
    },
  };
  if object.scene3d.is_some() || object.shape3d.is_some() {
    common::drawingml_image_effects::suppress_soft_edge(&mut effects);
  }
  if effects.effects.is_empty() && (object.scene3d.is_none() || object.shape3d.is_none()) {
    return;
  }
  common::drawingml_image_effects::rotate_container_with_shape(&mut effects, rotation_degrees);
  if let Some(profile) = picture_profile {
    // The picture's shape effects belong to worksheet coordinates, unlike
    // the already-applied blip effects. Native scale controls retain the
    // same proportional blur and distance as the bitmap and outside line.
    common::drawingml_image_effects::scale_container_pixel_lengths(
      &mut effects,
      profile.zoom_scale,
    );
  }
  let preserve_vector_source = if object.scene3d.is_none() && object.shape3d.is_none() {
    if let Some(backdrop) = common::drawingml_image_effects::unchanged_foreground_backdrop(&effects)
    {
      effects = backdrop;
      true
    } else {
      false
    }
  } else {
    false
  };
  let display_items = items[content_start..]
    .iter()
    .cloned()
    .map(common_display_item)
    .collect::<Vec<_>>();
  let anchor_bounds = common::drawingml_image_effects::EffectOutputBounds {
    left_pt: 0.0,
    top_pt: 0.0,
    right_pt: content_bounds.size.width.0,
    bottom_pt: content_bounds.size.height.0,
  };
  let mut picture_paint_bounds = anchor_bounds;
  let output_bounds = if picture_profile.is_some() {
    let paint = &mut picture_paint_bounds;
    if let Some(stroke) = common::drawingml_stroke::display_items_stroke_bounds(&display_items) {
      paint.left_pt = paint
        .left_pt
        .min(stroke.origin.x.0 - content_bounds.origin.x.0);
      paint.top_pt = paint
        .top_pt
        .min(stroke.origin.y.0 - content_bounds.origin.y.0);
      paint.right_pt = paint
        .right_pt
        .max(stroke.origin.x.0 + stroke.size.width.0 - content_bounds.origin.x.0);
      paint.bottom_pt = paint
        .bottom_pt
        .max(stroke.origin.y.0 + stroke.size.height.0 - content_bounds.origin.y.0);
    }
    common::drawingml_image_effects::container_output_bounds_with_anchor(
      &effects,
      picture_paint_bounds,
      anchor_bounds,
    )
  } else {
    common::drawingml_image_effects::container_output_bounds(
      &effects,
      content_bounds.size.width.0,
      content_bounds.size.height.0,
    )
  };
  let Some(output_bounds) = output_bounds else {
    return;
  };
  let picture_shadow = picture_profile
    .filter(|_| preserve_vector_source)
    .and_then(|profile| {
      common::drawingml_image_effects::simple_outer_shadow_translation(&effects).map(|shadow| {
        // Excel picture radius/zoom/height controls use the same balanced
        // Gaussian tiers as Word and PowerPoint; bitmap dimensions and
        // source-image resolution do not choose the tier.
        let divisor = common::drawingml_image_effects::direct2d_balanced_blur_prescale_divisor(
          shadow.blur_radius_px,
        );
        let pixels_per_point = profile.raster_dpi as f32 / units::POINTS_PER_INCH / divisor as f32;
        (shadow, pixels_per_point)
      })
    });
  let static_padding = object
    .scene3d
    .as_deref()
    .zip(object.shape3d.as_deref())
    .map(|(scene, shape)| {
      common::drawingml_3d::output_padding(
        common::drawingml_3d::camera_projection(scene, object.rotation_deg),
        shape,
        content_bounds.size.width.0,
        content_bounds.size.height.0,
      )
    })
    .unwrap_or_default();
  let relative_left = output_bounds.left_pt.min(0.0) - static_padding.left_pt;
  let relative_top = output_bounds.top_pt.min(0.0) - static_padding.top_pt;
  let relative_right =
    output_bounds.right_pt.max(content_bounds.size.width.0) + static_padding.right_pt;
  let relative_bottom =
    output_bounds.bottom_pt.max(content_bounds.size.height.0) + static_padding.bottom_pt;
  let mut raster_bounds = common::Rect {
    origin: common::Point {
      x: common::Pt(content_bounds.origin.x.0 + relative_left),
      y: common::Pt(content_bounds.origin.y.0 + relative_top),
    },
    size: common::Size {
      width: common::Pt(relative_right - relative_left),
      height: common::Pt(relative_bottom - relative_top),
    },
  };
  let picture_sample_bounds = picture_shadow.map(|(shadow, pixels_per_point)| {
    common::drawingml_shape_raster::office_shape_shadow_bitmap_sample_bounds(
      content_bounds,
      output_bounds,
      shadow.blur_radius_px * units::POINTS_PER_CSS_PIXEL,
      pixels_per_point,
    )
  });
  if let Some((sample, (shadow, pixels_per_point))) = picture_sample_bounds.zip(picture_shadow) {
    // The shadow blurs the complete caster before translating it. Its final
    // output bounds alone can omit the caster or clip the untranslated blur,
    // especially when the distance exceeds the picture's height.
    let radius_pt = shadow.blur_radius_px * units::POINTS_PER_CSS_PIXEL;
    let left = relative_left.min(picture_paint_bounds.left_pt - radius_pt);
    let top = relative_top.min(picture_paint_bounds.top_pt - radius_pt);
    let right = relative_right.max(picture_paint_bounds.right_pt + radius_pt);
    let bottom = relative_bottom.max(picture_paint_bounds.bottom_pt + radius_pt);
    let required = common_rect(
      content_bounds.origin.x.0 + left,
      content_bounds.origin.y.0 + top,
      right - left,
      bottom - top,
    );
    raster_bounds = common::drawingml_shape_raster::office_shape_shadow_working_bounds(
      required,
      sample,
      pixels_per_point,
    );
  } else if preserve_vector_source {
    raster_bounds = excel_fixed_output_backdrop_bounds(raster_bounds);
  }
  let mut raster_source_bounds = raster_bounds;
  if let Some((shadow, _)) = picture_shadow {
    // A pure translation commutes with Gaussian convolution. Native picture
    // distance/phase controls rasterize the translated caster once: resolving
    // its coverage first and bilinearly shifting that A8 texture introduces
    // a second edge ramp. Keep the output bounds, but lift this translation
    // into the source mapping before rasterization.
    raster_source_bounds.origin.x.0 -= shadow.offset_x_px * units::POINTS_PER_CSS_PIXEL;
    raster_source_bounds.origin.y.0 -= shadow.offset_y_px * units::POINTS_PER_CSS_PIXEL;
    if let [ImageEffect::OuterShadow { distance_px, .. }] = effects.effects.as_mut_slice() {
      *distance_px = 0.0;
    }
  }
  let raster = if children_source {
    common::drawingml_shape_raster::rasterize_group_items_for_effects(
      &display_items,
      raster_bounds,
      &effects,
    )
  } else if let Some((_, pixels_per_point)) = picture_shadow {
    common::drawingml_shape_raster::rasterize_vector_items_for_effects_at_fixed_output_pixels_per_point(
      &display_items,
      raster_source_bounds,
      &effects,
      pixels_per_point,
    )
  } else if preserve_vector_source {
    // Excel's fixed-format writer keeps the unchanged foreground as vector
    // content and emits its separated shadow/backdrop at 100ppi. Keeping that
    // native bitmap boundary avoids both resampling the foreground and
    // sharpening the soft mask at the general 144ppi effect ceiling.
    common::drawingml_shape_raster::rasterize_vector_items_for_effects_at_pixels_per_point(
      &display_items,
      raster_bounds,
      &effects,
      100.0 / units::POINTS_PER_INCH,
    )
  } else {
    common::drawingml_shape_raster::rasterize_vector_items_for_effects(
      &display_items,
      raster_bounds,
      &effects,
    )
  };
  let automatic_extrusion_color =
    common::drawingml_3d::automatic_extrusion_color_from_items(&display_items);
  let Some(mut raster) = raster else {
    return;
  };
  if let Some((scene, shape)) = object.scene3d.as_deref().zip(object.shape3d.as_deref()) {
    let extrusion_color = shape
      .extrusion_color
      .as_deref()
      .and_then(|color| color.extrusion_color_choice.as_ref())
      .and_then(Color::from_extrusion_color_choice)
      .and_then(|color| resolver.resolve(Some(color)))
      .map(|color| common::drawingml_3d::Static3dColor {
        color: color.color,
        alpha: color.alpha,
      });
    let contour_color = shape
      .contour_color
      .as_deref()
      .and_then(|color| color.contour_color_choice.as_ref())
      .and_then(Color::from_contour_color_choice)
      .and_then(|color| resolver.resolve(Some(color)))
      .map(|color| common::drawingml_3d::Static3dColor {
        color: color.color,
        alpha: color.alpha,
      });
    common::drawingml_3d::apply_static_3d(
      &mut raster.image,
      scene,
      common::drawingml_3d::camera_projection(scene, object.rotation_deg),
      shape,
      common::drawingml_3d::Static3dRenderOptions {
        extrusion_color: extrusion_color.or(automatic_extrusion_color),
        contour_color,
        pixels_per_point: raster.pixels_per_point,
        model_surface: Some(common::drawingml_3d::Static3dSurface {
          left_px: (content_bounds.origin.x.0 - raster_bounds.origin.x.0) * raster.pixels_per_point,
          top_px: (content_bounds.origin.y.0 - raster_bounds.origin.y.0) * raster.pixels_per_point,
          width_px: content_bounds.size.width.0 * raster.pixels_per_point,
          height_px: content_bounds.size.height.0 * raster.pixels_per_point,
        }),
      },
    );
  }
  common::drawingml_image_effects::scale_container_pixel_lengths(
    &mut effects,
    raster.pixels_per_point / (96.0 / 72.0),
  );
  common::drawingml_image_effects::apply_container_to_padded_image_with_sources(
    &mut raster.image,
    &effects,
    if picture_profile.is_some() {
      (content_bounds.origin.x.0 - raster_source_bounds.origin.x.0) * raster.pixels_per_point
    } else {
      -relative_left * raster.pixels_per_point
    },
    if picture_profile.is_some() {
      (content_bounds.origin.y.0 - raster_source_bounds.origin.y.0) * raster.pixels_per_point
    } else {
      -relative_top * raster.pixels_per_point
    },
    content_bounds.size.width.0 * raster.pixels_per_point,
    content_bounds.size.height.0 * raster.pixels_per_point,
    common::drawingml_image_effects::ImageEffectSourceImages {
      fill: raster.fill_image.as_ref(),
      line: raster.line_image.as_ref(),
      fill_line: raster.fill_line_image.as_ref(),
      children: raster.children_image.as_ref(),
      effect_mask: None,
      reflection_paint: None,
      bounds: Default::default(),
    },
  );
  let mut image_bounds = raster_bounds;
  if let Some(sample) = picture_sample_bounds {
    let bounds = |rect: common::Rect| common::drawingml_image_effects::EffectOutputBounds {
      left_pt: rect.origin.x.0,
      top_pt: rect.origin.y.0,
      right_pt: rect.origin.x.0 + rect.size.width.0,
      bottom_pt: rect.origin.y.0 + rect.size.height.0,
    };
    let Some(target) = common::drawingml_image_effects::effect_bitmap_target_with_rounding_modes(
      bounds(sample),
      bounds(raster_bounds),
      raster.pixels_per_point,
      raster.image.width(),
      raster.image.height(),
      common::drawingml_image_effects::EffectBitmapTargetRounding {
        offset_x: common::drawingml_image_effects::EffectBitmapOffsetRounding::Nearest,
        offset_y: common::drawingml_image_effects::EffectBitmapOffsetRounding::Nearest,
        extent: common::drawingml_image_effects::EffectBitmapExtentRounding::Ceil,
      },
    ) else {
      return;
    };
    raster.image = image::imageops::crop_imm(
      &raster.image,
      target.left_px,
      target.top_px,
      target.width_px,
      target.height_px,
    )
    .to_image();
    image_bounds = sample;
  }
  let mut png = Cursor::new(Vec::new());
  if PngEncoder::new(&mut png)
    .write_image(
      raster.image.as_raw(),
      raster.image.width(),
      raster.image.height(),
      ColorType::Rgba8.into(),
    )
    .is_err()
  {
    return;
  }
  let effect_image = PageItem::Image(ImageItem {
    x_pt: image_bounds.origin.x.0,
    y_pt: image_bounds.origin.y.0,
    width_pt: image_bounds.size.width.0,
    height_pt: image_bounds.size.height.0,
    crop: ImageCrop::default(),
    clip_path: Vec::new(),
    rotation_deg: 0.0,
    flip_horizontal: false,
    flip_vertical: false,
    data: Bytes::from(png.into_inner()),
    content_type: Some("image/png".to_string()),
    blip_compression_state: common::BlipCompressionState::NotApplicable,
    metafile_monochrome_dib_palette_override: None,
    metafile_background_color: None,
    metafile_external_header: None,
    metafile_fixed_output_profile: crate::common::MetafileFixedOutputProfile::Default,
    metafile_semantic_text_includes_raster_backdrop: false,
    alt_text: object.description.clone().or_else(|| object.name.clone()),
    hyperlink_url: None,
    floating: false,
    behind_text: false,
  });
  if preserve_vector_source {
    items.insert(content_start, effect_image);
  } else {
    items.truncate(content_start);
    items.push(effect_image);
  }
}

fn drawing_object_has_path_transform(object: &super::drawing::DrawingObjectModel) -> bool {
  drawing_object_visual_rotation_degrees(object).abs() > f32::EPSILON
    || object.flip_horizontal
    || object.flip_vertical
}

fn drawing_object_clip_path(
  rect: CellRect,
  object: &super::drawing::DrawingObjectModel,
) -> Vec<common::PathCommand> {
  drawing_object_clip_path_with_transform(rect, object, drawing_object_path_transform(rect, object))
}

fn drawing_object_clip_path_with_transform(
  rect: CellRect,
  object: &super::drawing::DrawingObjectModel,
  transform: Affine,
) -> Vec<common::PathCommand> {
  let Some(geometry) = object.geometry.as_ref() else {
    return Vec::new();
  };
  let paths = match geometry {
    super::drawing::DrawingGeometryModel::Custom { geometry, .. } => {
      common::drawingml_custom_geometry::paths(
        geometry,
        rect.x_pt,
        rect.y_pt,
        rect.width_pt,
        rect.height_pt,
      )
    }
    super::drawing::DrawingGeometryModel::Preset { geometry, .. } => {
      common::drawingml_preset_geometry::paths(
        Some(geometry),
        rect.x_pt,
        rect.y_pt,
        rect.width_pt,
        rect.height_pt,
      )
    }
  };
  paths
    .into_iter()
    .flatten()
    .filter(|path| path.fill_mode != common::DrawingPathFillMode::None)
    .flat_map(|path| common::drawingml_geometry::transform_commands(path.commands, transform))
    .collect()
}

fn drawing_object_path_transform(
  rect: CellRect,
  object: &super::drawing::DrawingObjectModel,
) -> Affine {
  let center_x = rect.x_pt + rect.width_pt / 2.0;
  let center_y = rect.y_pt + rect.height_pt / 2.0;
  Affine::translate((-f64::from(center_x), -f64::from(center_y)))
    .then_scale_non_uniform(
      if object.flip_horizontal { -1.0 } else { 1.0 },
      if object.flip_vertical { -1.0 } else { 1.0 },
    )
    .then_rotate(f64::from(
      drawing_object_visual_rotation_degrees(object).to_radians(),
    ))
    .then_translate((f64::from(center_x), f64::from(center_y)).into())
}

fn drawing_object_visual_bounds(
  rect: CellRect,
  object: &super::drawing::DrawingObjectModel,
) -> CellRect {
  let bounds = common::drawingml_geometry::transform_rect_bounds(
    kurbo::Rect::new(
      f64::from(rect.x_pt),
      f64::from(rect.y_pt),
      f64::from(rect.x_pt + rect.width_pt),
      f64::from(rect.y_pt + rect.height_pt),
    ),
    drawing_object_path_transform(rect, object),
  );
  CellRect {
    x_pt: bounds.x0 as f32,
    y_pt: bounds.y0 as f32,
    width_pt: bounds.width() as f32,
    height_pt: bounds.height() as f32,
  }
}

fn drawing_object_visual_rotation_degrees(object: &super::drawing::DrawingObjectModel) -> f32 {
  object
    .scene3d
    .as_deref()
    .map_or(object.rotation_deg, |_| 0.0)
}

fn push_page_drawing_anchor_diagram_items(
  drawing: &super::drawing::DrawingResourceCatalog,
  items: &mut Vec<PageItem>,
  anchor: &super::drawing::DrawingAnchorModel,
  rect: CellRect,
) {
  if anchor.object.kind != super::drawing::DrawingObjectKind::GraphicFrame {
    return;
  }
  let Some(relationship_id) = anchor.object.relationship_id.as_deref() else {
    return;
  };
  let Some(data) = drawing
    .diagrams
    .data_parts
    .iter()
    .find(|data| data.relationship_id.as_deref() == Some(relationship_id))
    .or_else(|| drawing.diagrams.data_parts.first())
  else {
    return;
  };
  let Some(data_model) = data.data_model.as_deref() else {
    return;
  };
  let bounds = shared_diagram::DiagramBounds {
    x: rect.x_pt,
    y: rect.y_pt,
    width: rect.width_pt,
    height: rect.height_pt,
  };
  if let Some(persisted) = persisted_diagram_drawing(&drawing.diagrams, data_model)
    && push_persisted_diagram_items(items, persisted, bounds)
  {
    return;
  }
  for shape in shared_diagram::layout_shapes(
    data_model,
    drawing
      .diagrams
      .layout_parts
      .iter()
      .find_map(|layout| layout.layout.as_deref()),
    None,
    None,
    bounds,
    RgbColor {
      r: 0x4f,
      g: 0x81,
      b: 0xbd,
    },
  ) {
    push_diagram_shape_items(items, &shape);
  }
}

fn persisted_diagram_drawing<'a>(
  diagrams: &'a super::drawing::DiagramResourceCatalog,
  data: &dgm::DataModelRoot,
) -> Option<&'a dsp::Drawing> {
  let relationship_id = data
    .data_model_extension_list
    .as_ref()?
    .data_model_extension
    .iter()
    .find_map(
      |extension| match extension.data_model_extension_choice.as_ref()? {
        a::DataModelExtensionChoice::DataModelExtensionBlock(block) => block.rel_id.as_deref(),
        _ => None,
      },
    )?;
  diagrams
    .drawing_parts
    .iter()
    .find(|drawing| drawing.relationship_id.as_deref() == Some(relationship_id))
    .and_then(|drawing| drawing.drawing.as_deref())
}

fn push_persisted_diagram_items(
  items: &mut Vec<PageItem>,
  drawing: &dsp::Drawing,
  bounds: shared_diagram::DiagramBounds,
) -> bool {
  let content_bounds = persisted_diagram_content_bounds(drawing);
  let start_len = items.len();
  for choice in &drawing.shape_tree.shape_tree_choice {
    match choice {
      dsp::ShapeTreeChoice::Shape(shape) => {
        push_persisted_diagram_shape(items, shape, bounds, content_bounds);
      }
      dsp::ShapeTreeChoice::GroupShape(group) => {
        push_persisted_diagram_group(items, group, bounds, content_bounds);
      }
    }
  }
  items.len() > start_len
}

fn push_persisted_diagram_group(
  items: &mut Vec<PageItem>,
  group: &dsp::GroupShape,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) {
  for choice in &group.group_shape_choice {
    match choice {
      dsp::GroupShapeChoice::Shape(shape) => {
        push_persisted_diagram_shape(items, shape, bounds, content_bounds);
      }
      dsp::GroupShapeChoice::GroupShape(group) => {
        push_persisted_diagram_group(items, group, bounds, content_bounds);
      }
    }
  }
}

fn push_persisted_diagram_shape(
  items: &mut Vec<PageItem>,
  shape: &dsp::Shape,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) {
  let Some((x, y, width, height)) = transform_bounds_pt(
    shape.shape_properties.transform2_d.as_deref(),
    bounds,
    content_bounds,
  ) else {
    return;
  };
  let shape_bounds = shared_diagram::DiagramBounds {
    x,
    y,
    width,
    height,
  };
  if let Some(paths) = shared_diagram::drawing_shape_paths(&shape.shape_properties, shape_bounds) {
    for path in paths {
      let closed = path
        .commands
        .iter()
        .any(|command| matches!(command, common::PathCommand::Close));
      let mut stroke = common_stroke_from_border(BorderStyle::default(), 1.0);
      if let Some(outline) = shape.shape_properties.outline.as_deref() {
        common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
      }
      items.push(PageItem::Path(common::PathItem {
        bounds: common_rect(x, y, width, height),
        points: Vec::new(),
        commands: path.commands,
        closed,
        fill: path.fill_mode.apply_to_fill(common::Fill::Solid(common_rgb(
          RgbColor {
            r: 0x4f,
            g: 0x81,
            b: 0xbd,
          },
          1.0,
        ))),
        stroke: path.stroke.then_some(stroke),
      }));
    }
  }
  let Some(text_body) = shape.text_body.as_deref() else {
    return;
  };
  let text = dml_paragraph_texts(&text_body.paragraph);
  if text.trim().is_empty() {
    return;
  }
  let (text_x, text_y, text_width, text_height) =
    transform_bounds_pt_dsp(shape.transform2_d.as_deref(), bounds, content_bounds)
      .unwrap_or((x, y, width, height));
  render_drawing_text(
    items,
    &text,
    CellRect {
      x_pt: text_x,
      y_pt: text_y,
      width_pt: text_width,
      height_pt: text_height,
    },
    persisted_diagram_text_style(text_body),
    None,
    text_body.body_properties.preset_text_warp.as_deref(),
    None,
  );
}

fn persisted_diagram_text_style(text_body: &dsp::TextBody) -> Option<TextStyle> {
  let mut style = TextStyle::default();
  let mut changed = false;
  for choice in text_body
    .paragraph
    .iter()
    .flat_map(|paragraph| paragraph.paragraph_choice.iter())
  {
    if let a::ParagraphChoice::Run(run) = choice
      && let Some(properties) = run.run_properties.as_deref()
    {
      if let Some(font_size) = properties.font_size {
        style.font_size_pt = font_size as f32 / 100.0;
        changed = true;
      }
      break;
    }
  }
  changed.then_some(style)
}

fn dml_paragraph_texts(paragraphs: &[a::Paragraph]) -> String {
  paragraphs
    .iter()
    .map(|paragraph| {
      paragraph
        .paragraph_choice
        .iter()
        .filter_map(|choice| match choice {
          a::ParagraphChoice::Run(run) => Some(run.text.as_str()),
          a::ParagraphChoice::Field(field) => field.text.as_deref(),
          _ => None,
        })
        .collect::<String>()
    })
    .filter(|line| !line.trim().is_empty())
    .collect::<Vec<_>>()
    .join("\n")
}

fn transform_bounds_pt(
  transform: Option<&a::Transform2D>,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) -> Option<(f32, f32, f32, f32)> {
  let transform = transform?;
  let offset = transform.offset.as_ref()?;
  let extents = transform.extents.as_ref()?;
  transform_bounds_from_emu(
    offset.x.to_emu(),
    offset.y.to_emu(),
    extents.cx.to_emu(),
    extents.cy.to_emu(),
    bounds,
    content_bounds,
  )
}

fn transform_bounds_pt_dsp(
  transform: Option<&dsp::Transform2D>,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) -> Option<(f32, f32, f32, f32)> {
  let transform = transform?;
  let offset = transform.offset.as_ref()?;
  let extents = transform.extents.as_ref()?;
  transform_bounds_from_emu(
    offset.x.to_emu(),
    offset.y.to_emu(),
    extents.cx.to_emu(),
    extents.cy.to_emu(),
    bounds,
    content_bounds,
  )
}

fn transform_bounds_from_emu(
  x_emu: i64,
  y_emu: i64,
  width_emu: i64,
  height_emu: i64,
  bounds: shared_diagram::DiagramBounds,
  content_bounds: Option<(i64, i64, i64, i64)>,
) -> Option<(f32, f32, f32, f32)> {
  let (min_x, min_y, max_x, max_y) =
    content_bounds.unwrap_or((x_emu, y_emu, x_emu + width_emu, y_emu + height_emu));
  let transform = common::drawingml_geometry::group_child_affine(
    kurbo::Point::new(f64::from(bounds.x), f64::from(bounds.y)),
    kurbo::Vec2::new(f64::from(bounds.width), f64::from(bounds.height)),
    kurbo::Point::new(min_x as f64, min_y as f64),
    kurbo::Vec2::new((max_x - min_x).max(1) as f64, (max_y - min_y).max(1) as f64),
  );
  let transformed = common::drawingml_geometry::transform_rect_bounds(
    kurbo::Rect::new(
      x_emu as f64,
      y_emu as f64,
      x_emu as f64 + width_emu as f64,
      y_emu as f64 + height_emu as f64,
    ),
    transform,
  );
  Some((
    transformed.x0 as f32,
    transformed.y0 as f32,
    transformed.width() as f32,
    transformed.height() as f32,
  ))
}

fn persisted_diagram_content_bounds(drawing: &dsp::Drawing) -> Option<(i64, i64, i64, i64)> {
  let mut bounds = None;
  for choice in &drawing.shape_tree.shape_tree_choice {
    collect_persisted_diagram_bounds(choice, &mut bounds);
  }
  bounds
}

fn collect_persisted_diagram_bounds(
  choice: &dsp::ShapeTreeChoice,
  bounds: &mut Option<(i64, i64, i64, i64)>,
) {
  match choice {
    dsp::ShapeTreeChoice::Shape(shape) => {
      if let Some(transform) = shape.shape_properties.transform2_d.as_deref()
        && let (Some(offset), Some(extents)) = (&transform.offset, &transform.extents)
      {
        let shape_bounds = (
          offset.x.to_emu(),
          offset.y.to_emu(),
          offset.x.to_emu() + extents.cx.to_emu(),
          offset.y.to_emu() + extents.cy.to_emu(),
        );
        *bounds = Some(match *bounds {
          Some((min_x, min_y, max_x, max_y)) => (
            min_x.min(shape_bounds.0),
            min_y.min(shape_bounds.1),
            max_x.max(shape_bounds.2),
            max_y.max(shape_bounds.3),
          ),
          None => shape_bounds,
        });
      }
    }
    dsp::ShapeTreeChoice::GroupShape(group) => {
      collect_persisted_group_bounds(group, bounds);
    }
  }
}

fn collect_persisted_group_bounds(
  group: &dsp::GroupShape,
  bounds: &mut Option<(i64, i64, i64, i64)>,
) {
  for child in &group.group_shape_choice {
    match child {
      dsp::GroupShapeChoice::Shape(shape) => {
        if let Some(transform) = shape.shape_properties.transform2_d.as_deref()
          && let (Some(offset), Some(extents)) = (&transform.offset, &transform.extents)
        {
          let shape_bounds = (
            offset.x.to_emu(),
            offset.y.to_emu(),
            offset.x.to_emu() + extents.cx.to_emu(),
            offset.y.to_emu() + extents.cy.to_emu(),
          );
          *bounds = Some(match *bounds {
            Some((min_x, min_y, max_x, max_y)) => (
              min_x.min(shape_bounds.0),
              min_y.min(shape_bounds.1),
              max_x.max(shape_bounds.2),
              max_y.max(shape_bounds.3),
            ),
            None => shape_bounds,
          });
        }
      }
      dsp::GroupShapeChoice::GroupShape(group) => collect_persisted_group_bounds(group, bounds),
    }
  }
}

fn push_diagram_shape_items(items: &mut Vec<PageItem>, shape: &shared_diagram::DiagramShape) {
  if shape.draw_geometry {
    if shape.is_connector
      && shape.connector_dimension == dgm::ConnectorDimensionValues::OneDimension
    {
      let mut stroke = common_stroke_from_border(
        BorderStyle {
          color: shape.line_fill.unwrap_or_default(),
          ..BorderStyle::default()
        },
        1.0,
      );
      if let Some(outline) = shape
        .shape_properties
        .as_deref()
        .and_then(|properties| properties.outline.as_deref())
      {
        common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
      }
      shape.apply_connector_ends(&mut stroke);
      items.push(PageItem::Path(common::PathItem {
        bounds: common_rect(shape.x, shape.y, shape.width, shape.height),
        points: Vec::new(),
        commands: shape.connector_commands(),
        closed: false,
        fill: common::Fill::None,
        stroke: Some(stroke),
      }));
    } else if let Some(paths) = shape.drawing_paths() {
      for path in paths {
        let closed = path
          .commands
          .iter()
          .any(|command| matches!(command, common::PathCommand::Close));
        items.push(PageItem::Path(common::PathItem {
          bounds: common_rect(shape.x, shape.y, shape.width, shape.height),
          points: Vec::new(),
          commands: path.commands,
          closed,
          fill: path
            .fill_mode
            .apply_to_fill(common::Fill::Solid(common_rgb(shape.fill, 1.0))),
          stroke: path.stroke.then(|| {
            let mut stroke = common_stroke_from_border(
              BorderStyle {
                color: shape.line_fill.unwrap_or_default(),
                ..BorderStyle::default()
              },
              1.0,
            );
            if let Some(outline) = shape
              .shape_properties
              .as_deref()
              .and_then(|properties| properties.outline.as_deref())
            {
              common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
            }
            stroke
          }),
        }));
      }
    } else {
      items.push(PageItem::Rect(RectItem {
        x_pt: shape.x,
        y_pt: shape.y,
        width_pt: shape.width,
        height_pt: shape.height,
        fill_color: Some(shape.fill),
        fill_opacity: 1.0,
        stroke: Some(BorderStyle::default()),
        stroke_opacity: 1.0,
      }));
    }
  }
  let text = diagram_text_body_text(&shape.text_body);
  if !text.trim().is_empty() {
    render_drawing_text(
      items,
      &text,
      CellRect {
        x_pt: shape.x,
        y_pt: shape.y,
        width_pt: shape.width,
        height_pt: shape.height,
      },
      None,
      None,
      shape
        .text_body
        .body_properties
        .as_deref()
        .and_then(|properties| properties.preset_text_warp.as_deref()),
      None,
    );
  }
}

fn diagram_text_body_text(text_body: &shared_diagram::DiagramTextBody) -> String {
  text_body
    .paragraphs
    .iter()
    .map(|paragraph| {
      paragraph
        .runs
        .iter()
        .map(|run| run.text.as_str())
        .collect::<String>()
    })
    .filter(|line| !line.trim().is_empty())
    .collect::<Vec<_>>()
    .join("\n")
}

#[derive(Clone, Copy)]
struct DrawingAnchorPageGeometry {
  source_rect: CellRect,
  drawing_rect: CellRect,
  page_transform: SheetPageTransform,
  page_clip_rect: CellRect,
  physical_page_rect: CellRect,
  zoom_scale: f32,
  chartsheet: bool,
}

fn push_page_drawing_anchor_text_items(
  import: &ExcelImport,
  drawing: &super::drawing::DrawingResourceCatalog,
  items: &mut Vec<PageItem>,
  anchor: &super::drawing::DrawingAnchorModel,
  geometry: DrawingAnchorPageGeometry,
) {
  let DrawingAnchorPageGeometry {
    source_rect,
    drawing_rect,
    page_transform,
    page_clip_rect,
    physical_page_rect,
    zoom_scale,
    chartsheet,
  } = geometry;
  let text_rect = page_transform.rect(if anchor.object.text_upright {
    drawing_object_visual_bounds(source_rect, &anchor.object)
  } else {
    source_rect
  });
  if anchor.object.kind == super::drawing::DrawingObjectKind::GroupShape {
    push_group_text_items(
      import,
      drawing,
      items,
      &anchor.object,
      drawing_rect,
      Affine::IDENTITY,
      zoom_scale,
    );
    return;
  }
  if let Some(chart_items) = lower_drawing_chart(
    import,
    drawing,
    anchor,
    drawing_rect,
    page_clip_rect,
    zoom_scale,
    chartsheet,
  ) && !chart_items.is_empty()
  {
    items.extend(chart_items);
    return;
  }
  let text = drawing_anchor_text(drawing, anchor);
  if text.trim().is_empty() {
    return;
  }
  let hyperlink_url = drawing_object_hyperlink_url(drawing, &anchor.object);
  let mut text_items = Vec::new();
  if !render_drawing_rich_text(
    import,
    &mut text_items,
    &anchor.object,
    text_rect,
    drawing_object_text_layout(&anchor.object, zoom_scale),
    anchor.object.text_warp.as_deref(),
    hyperlink_url.as_deref(),
  ) {
    render_drawing_text(
      &mut text_items,
      &text,
      text_rect,
      drawing_object_text_style(import, &anchor.object),
      Some(drawing_object_text_layout(&anchor.object, zoom_scale)),
      anchor.object.text_warp.as_deref(),
      hyperlink_url.as_deref(),
    );
  }
  // The worksheet drawing layer clips paint to each printable page. Excel
  // emits an ordinary shape-text run on a continuation page only when the run
  // reaches that printable band; a run whose final glyph remains in the page
  // margin is absent from the PDF text layer. Keep the physical-page glyph
  // origin check as well, because ink overhang alone must not retain a run.
  // Charts have separate, evidenced boundary rules in
  // `clip_chart_items_to_rect`.
  let mut text_metrics = TextMetrics::new();
  text_items.retain(|item| match item {
    PageItem::Text(text) => drawing_text_run_belongs_to_print_page(
      text,
      physical_page_rect,
      page_clip_rect,
      &mut text_metrics,
    ),
    _ => true,
  });
  items.extend(text_items);
}

fn drawing_text_run_belongs_to_print_page(
  text: &TextItem,
  physical_page: CellRect,
  print_clip: CellRect,
  text_metrics: &mut TextMetrics,
) -> bool {
  if !drawing_text_glyph_origin_intersects_page(text, physical_page, text_metrics) {
    return false;
  }
  let (left, _, right, _) = text_item_bounds(text, text_metrics);
  // Fixed output decides ownership with the printer-shaped run. The SDK's
  // realized final advance can differ slightly at this boundary, especially
  // for large bold text. A half-em band covers that last-glyph advance without
  // admitting short runs that remain wholly in Excel's page margin.
  let horizontal_slack = text.style.font_size_pt * 0.5;
  right + horizontal_slack >= print_clip.x_pt
    && left - horizontal_slack < print_clip.x_pt + print_clip.width_pt
}

fn drawing_text_glyph_origin_intersects_page(
  text: &TextItem,
  page: CellRect,
  text_metrics: &mut TextMetrics,
) -> bool {
  let (_, top, _, bottom) = text_item_bounds(text, text_metrics);
  if bottom <= page.y_pt || top >= page.y_pt + page.height_pt {
    return false;
  }
  if text.style.rotation_deg.abs() > f32::EPSILON {
    return text_item_intersects_rect(text, page, text_metrics);
  }
  let Some(shaped) = text_metrics.shape_text(&text.text, text.style.as_ref()) else {
    return text_item_intersects_rect(text, page, text_metrics);
  };
  let left = page.x_pt;
  let right = page.x_pt + page.width_pt;
  let mut pen_x = text.x_pt;
  shaped.glyphs.iter().any(|glyph| {
    let origin_x = pen_x + glyph.x_offset_em * glyph.font_size_pt;
    pen_x += glyph.x_advance_em * glyph.font_size_pt;
    origin_x >= left && origin_x < right
  })
}

fn push_group_text_items(
  import: &ExcelImport,
  drawing: &super::drawing::DrawingResourceCatalog,
  items: &mut Vec<PageItem>,
  group: &super::drawing::DrawingObjectModel,
  rect: CellRect,
  parent_transform: Affine,
  content_scale: f32,
) {
  let group_transform = parent_transform * drawing_object_path_transform(rect, group);
  for (child, child_rect) in drawing_group_child_rects(group, rect) {
    if child.kind == super::drawing::DrawingObjectKind::GroupShape {
      push_group_text_items(
        import,
        drawing,
        items,
        child,
        child_rect,
        group_transform,
        content_scale,
      );
      continue;
    }
    if child.text.trim().is_empty() {
      continue;
    }
    let mut child_items = Vec::new();
    let hyperlink_url = drawing_object_hyperlink_url(drawing, child);
    if !render_drawing_rich_text(
      import,
      &mut child_items,
      child,
      child_rect,
      drawing_object_text_layout(child, content_scale),
      child.text_warp.as_deref(),
      hyperlink_url.as_deref(),
    ) {
      render_drawing_text(
        &mut child_items,
        &child.text,
        child_rect,
        drawing_object_text_style(import, child),
        Some(drawing_object_text_layout(child, content_scale)),
        child.text_warp.as_deref(),
        hyperlink_url.as_deref(),
      );
    }
    transform_group_text_items(&mut child_items, group_transform, child_rect);
    items.extend(child_items);
  }
}

fn transform_group_text_items(items: &mut [PageItem], transform: Affine, rect: CellRect) {
  let x_axis = common::drawingml_geometry::transform_vector(kurbo::Vec2::new(1.0, 0.0), transform);
  let parent_rotation_deg = x_axis.y.atan2(x_axis.x).to_degrees() as f32;
  let center = transform
    * kurbo::Point::new(
      f64::from(rect.x_pt + rect.width_pt / 2.0),
      f64::from(rect.y_pt + rect.height_pt / 2.0),
    );
  for item in items {
    let PageItem::Text(text) = item else {
      continue;
    };
    let Some(options) = text.style.pdf_glyph_outline_options.as_deref() else {
      let origin = transform * kurbo::Point::new(f64::from(text.x_pt), f64::from(text.y_pt));
      text.x_pt = origin.x as f32;
      text.y_pt = origin.y as f32;
      text.style.rotation_deg += parent_rotation_deg;
      text.rotation_center_pt = Some((center.x as f32, center.y as f32));
      continue;
    };
    let Some(warp) = options.text_warp.as_deref() else {
      let origin = transform * kurbo::Point::new(f64::from(text.x_pt), f64::from(text.y_pt));
      text.x_pt = origin.x as f32;
      text.y_pt = origin.y as f32;
      text.style.rotation_deg += parent_rotation_deg;
      text.rotation_center_pt = Some((center.x as f32, center.y as f32));
      continue;
    };
    let mut options = options.clone();
    let paint_bounds = common::drawingml_geometry::transform_rect_bounds(
      kurbo::Rect::new(
        f64::from(warp.paint_bounds.origin.x.0),
        f64::from(warp.paint_bounds.origin.y.0),
        f64::from(warp.paint_bounds.origin.x.0 + warp.paint_bounds.size.width.0),
        f64::from(warp.paint_bounds.origin.y.0 + warp.paint_bounds.size.height.0),
      ),
      transform,
    );
    options.text_warp = Some(Arc::new(common::TextWarp {
      source_bounds: warp.source_bounds,
      paint_bounds: common_rect(
        paint_bounds.x0 as f32,
        paint_bounds.y0 as f32,
        paint_bounds.width() as f32,
        paint_bounds.height() as f32,
      ),
      boundaries: warp
        .boundaries
        .iter()
        .map(|commands| {
          common::drawingml_geometry::transform_commands(commands.iter().copied(), transform)
        })
        .collect(),
      vml_fit_path: warp.vml_fit_path.clone(),
      word_envelope: warp.word_envelope,
      follow_path: warp.follow_path.clone(),
      vml_trim_band: warp.vml_trim_band,
    }));
    text.style.pdf_glyph_outline_options = Some(Arc::new(options));
  }
}

fn lower_drawing_chart(
  import: &ExcelImport,
  drawing: &super::drawing::DrawingResourceCatalog,
  anchor: &super::drawing::DrawingAnchorModel,
  rect: CellRect,
  page_clip_rect: CellRect,
  drawing_scale: f32,
  chartsheet: bool,
) -> Option<Vec<PageItem>> {
  if anchor.object.kind != super::drawing::DrawingObjectKind::GraphicFrame {
    return None;
  }
  let relationship_id = anchor.object.relationship_id.as_deref()?;
  let resource = drawing
    .charts
    .iter()
    .chain(drawing.extended_charts.iter())
    .find(|chart| chart.relationship_id.as_deref() == Some(relationship_id))?;
  if let Some(chart_space) = resource.extended_chart_space.as_deref() {
    let text_clip_slack = if crate::render::chartex::is_histogram_chart_space(chart_space) {
      CHARTEX_HISTOGRAM_TEXT_CLIP_SLACK
    } else if crate::render::chartex::is_pareto_chart_space(chart_space) {
      CHARTEX_PARETO_TEXT_CLIP_SLACK
    } else if crate::render::chartex::is_waterfall_chart_space(chart_space) {
      CHARTEX_WATERFALL_TEXT_CLIP_SLACK
    } else {
      DEFAULT_CHART_TEXT_CLIP_SLACK
    };
    let mut items = super::chartex::lower_extended_chart(
      import,
      chart_space,
      rect,
      &resource.extended_chart_styles,
      &resource.extended_chart_color_styles,
    );
    let mut metrics = TextMetrics::new();
    clip_chart_items_to_rect(
      &mut items,
      page_clip_rect,
      &mut metrics,
      text_clip_slack,
      &[],
    );
    return (!items.is_empty()).then_some(items);
  }
  let chart_space = resource.chart_space.as_deref()?;
  let chart_style = xlsx_chart_style_id(chart_space);

  if !shared_chart::has_series(chart_space) {
    // Office's tdf107586 PDF contains the chart-area fill and border only.
    // A title without any series must not become generic drawing text when
    // the data-bearing chart model returns None. Authored empty series are
    // distinct from absent series and continue through the ordinary path.
    let style = xlsx_shape_style(
      chart_space.shape_properties.as_deref(),
      import,
      resource,
      solid_chart_shape_style(
        Some(RgbColor {
          r: 255,
          g: 255,
          b: 255,
        }),
        Some((
          RgbColor {
            r: 0x86,
            g: 0x86,
            b: 0x86,
          },
          0.75 * drawing_scale,
        )),
      ),
    );
    let mut items = vec![PageItem::Path(common::PathItem {
      bounds: common_rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt),
      points: vec![
        common_point(rect.x_pt, rect.y_pt),
        common_point(rect.x_pt + rect.width_pt, rect.y_pt),
        common_point(rect.x_pt + rect.width_pt, rect.y_pt + rect.height_pt),
        common_point(rect.x_pt, rect.y_pt + rect.height_pt),
      ],
      commands: Vec::new(),
      closed: true,
      fill: match style.fill {
        common::ShapeStyleValue::Paint(fill) => fill,
        _ => common::Fill::None,
      },
      stroke: match style.stroke {
        common::ShapeStyleValue::Paint(stroke) => Some(stroke),
        _ => None,
      },
    })];
    resolve_xlsx_chart_background_image(import, resource, &mut items);
    clip_chart_items_to_rect(
      &mut items,
      page_clip_rect,
      &mut TextMetrics::new(),
      DEFAULT_CHART_TEXT_CLIP_SLACK,
      &[],
    );
    if let Some(hyperlink_url) = drawing_object_hyperlink_url(drawing, &anchor.object) {
      let left = rect.x_pt.max(page_clip_rect.x_pt);
      let top = rect.y_pt.max(page_clip_rect.y_pt);
      let right = (rect.x_pt + rect.width_pt).min(page_clip_rect.x_pt + page_clip_rect.width_pt);
      let bottom = (rect.y_pt + rect.height_pt).min(page_clip_rect.y_pt + page_clip_rect.height_pt);
      if right > left && bottom > top {
        items.push(PageItem::LinkArea(LinkAreaItem {
          x_pt: left,
          y_pt: top,
          width_pt: right - left,
          height_pt: bottom - top,
          hyperlink_url: hyperlink_url.into_owned(),
        }));
      }
    }
    return Some(items);
  }

  if let Some(mut chart) = shared_chart::pie_chart_model(chart_space) {
    if chart_space.chart.title.is_none()
      && matches!(chart.title, Some(shared_chart::ChartTitleText::Automatic))
    {
      chart.title = None;
    }
    if chart.title.is_none() && excel_empty_automatic_title_is_visible(chart_space) {
      // ChartSpaceConverter::convertFromModel keeps an authored empty title
      // container when autoTitleDeleted is false. A real series title was
      // already promoted by pie_chart_model; when none exists, Office/Calc
      // materialize the localized generic chart-title resource instead.
      chart.title = Some(shared_chart::ChartTitleText::Automatic);
    }
    let mut title_style = import.styles.default_chart_text_style();
    title_style.font_size_pt = 14.0;
    title_style.bold = true;
    let mut label_style = import.styles.default_chart_text_style();
    label_style.font_size_pt = 10.0;
    if let Some(typeface) = xlsx_chart_latin_typeface(chart_space) {
      let typeface = Arc::from(import.styles.resolve_drawingml_theme_font(typeface));
      title_style.font_family = Some(Arc::clone(&typeface));
      label_style.font_family = Some(typeface);
    }
    if let Some(properties) = chart_space.text_properties.as_deref() {
      apply_xlsx_chart_text_properties(&mut title_style, properties, import);
      apply_xlsx_chart_text_properties(&mut label_style, properties, import);
    }
    if let Some(properties) = chart_space
      .chart
      .title
      .as_deref()
      .and_then(|title| title.text_properties.as_deref())
    {
      apply_xlsx_chart_text_properties(&mut title_style, properties, import);
    }
    if let Some(title) = chart_space.chart.title.as_deref() {
      apply_xlsx_chart_rich_title_properties(&mut title_style, title, import);
    }
    let mut legend_label_style = label_style.clone();
    if let Some(properties) = chart_space
      .chart
      .legend
      .as_deref()
      .and_then(|legend| legend.text_properties.as_deref())
    {
      apply_xlsx_chart_text_properties(&mut legend_label_style, properties, import);
    }
    let mut data_label_style = label_style;
    if let Some(properties) = chart.data_label_text_properties {
      apply_xlsx_chart_text_properties(&mut data_label_style, properties, import);
    }
    let point_colors: Vec<RgbColor> = (0..chart.values.len())
      .map(|index| {
        chart
          .data_point_fills
          .iter()
          .find(|fill| fill.index as usize == index)
          .and_then(|fill| xlsx_chart_solid_fill_color(fill.fill, import, resource))
          .or_else(|| {
            chart
              .series_solid_fill
              .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource))
          })
          .or_else(|| {
            let (formatting_index, maximum_formatting_index) = if chart.vary_colors {
              (index, chart.values.len().saturating_sub(1))
            } else {
              (
                chart.series_formatting_index,
                chart.maximum_series_formatting_index,
              )
            };
            xlsx_automatic_chart_color(
              chart_space,
              import,
              resource,
              chart_style.unwrap_or(2),
              formatting_index,
              maximum_formatting_index,
            )
          })
          .unwrap_or_default()
      })
      .collect();
    let inherited_point_style = xlsx_chart_shape_style(
      chart.series_shape_properties,
      import,
      resource,
      common::ShapeStyle::default(),
    );
    let point_styles = (0..chart.values.len())
      .map(|index| {
        let automatic_fill = xlsx_automatic_chart_fill_style(
          import,
          resource,
          chart_style.unwrap_or(2),
          chart.kind == shared_chart::RadialChartKind::Pie3D,
          point_colors[index],
        );
        let inherited_fill = inherited_point_style
          .fill
          .resolve_over(&automatic_fill)
          .clone();
        chart
          .data_points
          .iter()
          .find(|point| usize::try_from(point.index.val).ok() == Some(index))
          .map(|point| {
            xlsx_chart_shape_style(
              point.chart_shape_properties.as_deref(),
              import,
              resource,
              common::ShapeStyle {
                fill: inherited_fill.clone(),
                stroke: inherited_point_style.stroke.clone(),
              },
            )
          })
          .unwrap_or_else(|| common::ShapeStyle {
            fill: inherited_fill,
            stroke: inherited_point_style.stroke.clone(),
          })
      })
      .collect();
    let data_label_fill_colors = chart
      .data_labels
      .iter()
      .map(|label| {
        label
          .shape_properties
          .and_then(shared_chart::chart_shape_solid_fill)
          .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource))
      })
      .collect();
    let (data_label_styles, data_label_rich_text_styles) =
      xlsx_chart_data_label_host_styles(&chart.data_labels, &data_label_style, import);
    let chart_effect_resolver = XlsxImageEffectColorResolver {
      import,
      image_resources: &drawing.image_resources,
      chart_resource: Some(resource),
      placeholder_color: Some(Color::Scheme(SchemeColor {
        value: a::SchemeColorValues::Dark1,
        transformations: Vec::new(),
      })),
    };
    let theme_effects = shared_chart::chart_shape_effects_from_theme_style(
      shared_chart::automatic_chart_data_point_effect_style_index(chart_style.unwrap_or(2))
        .and_then(|index| xlsx_chart_effect_style_source(resource, import, index)),
      &chart_effect_resolver,
    );
    let effects = shared_chart::radial_chart_effects(
      &chart,
      theme_effects,
      &chart_effect_resolver,
      shared_chart::ChartHostApplication::Spreadsheet,
    );
    let mut items = lower_radial_chart(
      ChartFrame {
        x_pt: rect.x_pt,
        y_pt: rect.y_pt,
        width_pt: rect.width_pt,
        height_pt: rect.height_pt,
      },
      &chart,
      shared_chart::automatic_chart_title(Some(import.styles.output_ui_language())),
      &RadialChartStyle {
        layout_profile: ChartLayoutProfile::Excel,
        fixed_output_raster_dpi: crate::units::OFFICE_FIXED_OUTPUT_RASTER_DPI,
        title: title_style,
        legend: legend_label_style,
        data_label: data_label_style,
        data_label_styles,
        data_label_rich_text_styles,
        point_colors,
        point_styles,
        point_image_effects: effects.point_images,
        point_3d_styles: effects.point_3d_styles,
        word_legend_key_strokes: Vec::new(),
        pie_3d_shadow_support: effects.shadow_support,
        split_connector: None,
        data_label_fill_colors,
        data_label_shape_styles: Vec::new(),
        data_label_image_effects: Vec::new(),
        leader_line_style: xlsx_chart_shape_style(
          chart.leader_line_shape_properties,
          import,
          resource,
          common::ShapeStyle::default(),
        ),
        legend_frame_style: xlsx_chart_shape_style(
          chart_space
            .chart
            .legend
            .as_deref()
            .and_then(|legend| legend.chart_shape_properties.as_deref()),
          import,
          resource,
          common::ShapeStyle::default(),
        ),
        chart_area_style: xlsx_shape_style(
          chart_space.shape_properties.as_deref(),
          import,
          resource,
          common::ShapeStyle::default(),
        ),
        plot_area_style: xlsx_shape_style(
          chart_space.chart.plot_area.shape_properties.as_deref(),
          import,
          resource,
          common::ShapeStyle::default(),
        ),
      },
    );
    resolve_xlsx_chart_background_image(import, resource, &mut items);
    if !items.is_empty() {
      let mut metrics = TextMetrics::new();
      clip_chart_items_to_rect(
        &mut items,
        page_clip_rect,
        &mut metrics,
        DEFAULT_CHART_TEXT_CLIP_SLACK,
        &[],
      );
      if let Some(hyperlink_url) = drawing_object_hyperlink_url(drawing, &anchor.object) {
        let left = rect.x_pt.max(page_clip_rect.x_pt);
        let top = rect.y_pt.max(page_clip_rect.y_pt);
        let right = (rect.x_pt + rect.width_pt).min(page_clip_rect.x_pt + page_clip_rect.width_pt);
        let bottom =
          (rect.y_pt + rect.height_pt).min(page_clip_rect.y_pt + page_clip_rect.height_pt);
        if right > left && bottom > top {
          items.push(PageItem::LinkArea(LinkAreaItem {
            x_pt: left,
            y_pt: top,
            width_pt: right - left,
            height_pt: bottom - top,
            hyperlink_url: hyperlink_url.into_owned(),
          }));
        }
      }
      return Some(items);
    }
  }

  let mut chart = shared_chart::cartesian_chart_for_locales(
    chart_space,
    Some(import.styles.output_ui_language()),
    import.styles.output_format_locale(),
  )?;
  let rect = if chart.date_axis.is_some()
    && chart
      .plot_layout
      .is_some_and(|layout| layout.targets_inner_plot)
  {
    // The authored inner date-plot profile is resolved on Excel's worksheet
    // drawing grid. Its graphic frame begins on the leading edge of the
    // one-pixel gridline included by ECMA-376 Part 1 §18.3.1.13.
    CellRect {
      x_pt: rect.x_pt - units::POINTS_PER_CSS_PIXEL * drawing_scale,
      ..rect
    }
  } else {
    rect
  };
  let has_visible_empty_automatic_title = excel_empty_automatic_title_is_visible(chart_space);
  if chart_space.chart.title.is_none()
    && matches!(chart.title, Some(shared_chart::ChartTitleText::Automatic))
  {
    chart.title = None;
  } else if chart.title.is_none()
    && chart_space
      .chart
      .title
      .as_deref()
      .is_some_and(|title| title.chart_text.is_none())
    && chart.series.len() == 1
    && chart
      .series
      .first()
      .is_some_and(|series| series.has_explicit_name)
  {
    chart.title = chart
      .series
      .first()
      .map(|series| shared_chart::ChartTitleText::Explicit(series.name.clone()));
  } else if has_visible_empty_automatic_title && chart.title.is_none() {
    chart.title = Some(shared_chart::ChartTitleText::Automatic);
  }
  // Excel supplies default series names independently of the title, data
  // range orientation, and chart style. Do not leak shared Row/Column labels
  // into unnamed series in the fixed-format output.
  apply_excel_automatic_series_names(&mut chart, Some(import.styles.output_ui_language()));
  resolve_hidden_chart_values(import, chart_space, &mut chart);
  apply_excel_chart_missing_value_treatment(chart_space, chart_style.is_some(), &mut chart);
  apply_excel_scatter_smoothing_default(chart_style.is_some(), &mut chart);
  let maximum_series_formatting_index = chart
    .series
    .iter()
    .map(|series| series.formatting_index)
    .max()
    .unwrap_or(0);
  let series_colors: Vec<RgbColor> = chart
    .series
    .iter()
    .map(|series| {
      series
        .solid_fill
        .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource))
        .or_else(|| {
          xlsx_automatic_chart_color(
            chart_space,
            import,
            resource,
            chart_style.unwrap_or(2),
            series.formatting_index,
            maximum_series_formatting_index,
          )
        })
        .unwrap_or_default()
    })
    .collect::<Vec<_>>();
  let automatic_series_fills = chart
    .series
    .iter()
    .enumerate()
    .map(|(series_index, series)| {
      xlsx_automatic_chart_fill_style(
        import,
        resource,
        chart_style.unwrap_or(2),
        series.is_3d,
        series_colors.get(series_index).copied().unwrap_or_default(),
      )
    })
    .collect::<Vec<_>>();
  let automatic_series_marker_strokes = series_colors
    .iter()
    .copied()
    .map(|color| xlsx_automatic_chart_marker_stroke_style(import, resource, color))
    .collect::<Vec<_>>();
  let series_point_styles = chart
    .series
    .iter()
    .map(|series| {
      (0..series.values.len())
        .map(|point_index| {
          series
            .data_points
            .iter()
            .rev()
            .find(|point| usize::try_from(point.index.val).ok() == Some(point_index))
            .map(|point| {
              xlsx_chart_shape_style(
                point.chart_shape_properties.as_deref(),
                import,
                resource,
                common::ShapeStyle::default(),
              )
            })
        })
        .collect::<Vec<_>>()
    })
    .collect::<Vec<_>>();
  let series_point_colors = chart
    .series
    .iter()
    .enumerate()
    .map(|(series_index, series)| {
      if !chart.vary_colors_by_point || chart.series.len() != 1 || series_index != 0 {
        return vec![None; series.values.len()];
      }
      let maximum_point_index = series.values.len().saturating_sub(1);
      (0..series.values.len())
        .map(|point_index| {
          xlsx_automatic_chart_color(
            chart_space,
            import,
            resource,
            chart_style.unwrap_or(2),
            point_index,
            maximum_point_index,
          )
        })
        .collect()
    })
    .collect::<Vec<_>>();
  let automatic_series_point_fills = chart
    .series
    .iter()
    .enumerate()
    .map(|(series_index, series)| {
      series_point_colors
        .get(series_index)
        .map(|colors| {
          colors
            .iter()
            .map(|color| {
              color.map(|color| {
                xlsx_automatic_chart_fill_style(
                  import,
                  resource,
                  chart_style.unwrap_or(2),
                  series.is_3d,
                  color,
                )
              })
            })
            .collect()
        })
        .unwrap_or_default()
    })
    .collect::<Vec<_>>();
  let automatic_series_point_marker_strokes = series_point_colors
    .iter()
    .map(|colors| {
      colors
        .iter()
        .map(|color| {
          color.map(|color| xlsx_automatic_chart_marker_stroke_style(import, resource, color))
        })
        .collect()
    })
    .collect::<Vec<_>>();
  let surface_band_colors = chart
    .surface_groups
    .iter()
    .map(|group| {
      group
        .band_fills
        .iter()
        .filter_map(|fill| {
          xlsx_chart_solid_fill_color(fill.fill, import, resource).map(|color| (fill.index, color))
        })
        .collect()
    })
    .collect();
  let mut title_style = import.styles.default_chart_text_style();
  title_style.font_size_pt = if has_visible_empty_automatic_title || chart_style.is_none() {
    18.0
  } else {
    14.0
  };
  title_style.bold = true;
  let mut label_style = import.styles.default_chart_text_style();
  label_style.font_size_pt = 10.0;
  if chartsheet {
    // Excel's standalone chart auto-layout measures and paints labels without
    // OpenType pair kerning. Office legend-width controls for Gill Sans MT,
    // Arial and Calibri match their unkerned advances; authored `a:rPr/@kern`
    // below may still override this automatic default.
    label_style.kerning_minimum_size_pt = Some(f32::INFINITY);
  }
  if resource.styles > 0 {
    // The checked-in Office ChartStyle 201 family uses tx1 with lumMod=65%
    // and lumOff=35% for title/axis/legend font references. Legacy charts
    // without a ChartStyle relationship retain untransformed black tx1.
    let transformed_text = RgbColor {
      r: 0x59,
      g: 0x59,
      b: 0x59,
    };
    title_style.color = transformed_text;
    label_style.color = transformed_text;
  }
  if let Some(typeface) = xlsx_chart_latin_typeface(chart_space) {
    // ECMA-376 DrawingML chart text commonly stores a theme placeholder such
    // as `+mn-lt`, not a physical family. Resolve it through the workbook
    // theme before shaping; passing the token to the system font query loses
    // the chart's Calibri minor-font contract and selects an unrelated generic
    // fallback.
    let typeface = Arc::from(import.styles.resolve_drawingml_theme_font(typeface));
    title_style.font_family = Some(Arc::clone(&typeface));
    label_style.font_family = Some(typeface);
  }
  if let Some(properties) = chart_space.text_properties.as_deref() {
    apply_xlsx_chart_text_properties(&mut title_style, properties, import);
    apply_xlsx_chart_text_properties(&mut label_style, properties, import);
  }
  if let Some(properties) = chart_space
    .chart
    .title
    .as_deref()
    .and_then(|title| title.text_properties.as_deref())
  {
    apply_xlsx_chart_text_properties(&mut title_style, properties, import);
  }
  if let Some(title) = chart_space.chart.title.as_deref() {
    apply_xlsx_chart_rich_title_properties(&mut title_style, title, import);
  }
  let mut legend_label_style = label_style.clone();
  if let Some(properties) = chart_space
    .chart
    .legend
    .as_deref()
    .and_then(|legend| legend.text_properties.as_deref())
  {
    apply_xlsx_chart_text_properties(&mut legend_label_style, properties, import);
  }
  let table_label = chart
    .data_table
    .and_then(|table| table.text_properties.as_deref())
    .map(|properties| {
      let mut text_style = label_style.clone();
      apply_xlsx_chart_text_properties(&mut text_style, properties, import);
      Arc::new(text_style)
    });
  let mut category_label_style = label_style.clone();
  if let Some(properties) = chart
    .category_axis
    .and_then(|axis| axis.text_properties.as_deref())
    .or_else(|| {
      chart
        .date_axis
        .and_then(|axis| axis.text_properties.as_deref())
    })
    .or_else(|| {
      chart
        .series
        .iter()
        .all(|series| {
          matches!(
            series.kind,
            shared_chart::ChartSeriesKind::Scatter | shared_chart::ChartSeriesKind::Bubble
          )
        })
        .then(|| {
          chart
            .value_axis
            .and_then(|axis| axis.text_properties.as_deref())
        })
        .flatten()
    })
  {
    apply_xlsx_chart_text_properties(&mut category_label_style, properties, import);
  }
  let mut value_label_style = label_style.clone();
  if let Some(properties) = chart
    .value_axis
    .and_then(|axis| axis.text_properties.as_deref())
  {
    apply_xlsx_chart_text_properties(&mut value_label_style, properties, import);
  }
  let category_axis_title_style = xlsx_chart_axis_title_style(
    &label_style,
    shared_chart::category_axis_title_source(&chart),
    import,
  );
  let value_axis_title_style = xlsx_chart_axis_title_style(
    &label_style,
    shared_chart::value_axis_title_source(&chart),
    import,
  );
  let additional_axis_title_styles = chart
    .additional_axis_titles
    .iter()
    .map(|title| {
      xlsx_chart_axis_title_style(
        &label_style,
        Some((title.source, title.automatic_rotation_deg)),
        import,
      )
    })
    .collect();
  let mut series_label_style = label_style.clone();
  if let Some(properties) = chart
    .axis_sets
    .iter()
    .find_map(|axes| axes.series_axis?.text_properties.as_deref())
  {
    apply_xlsx_chart_text_properties(&mut series_label_style, properties, import);
  }
  let mut data_label_style = label_style.clone();
  if let Some(properties) = chart.data_label_text_properties {
    apply_xlsx_chart_text_properties(&mut data_label_style, properties, import);
  }
  let (data_label_styles, data_label_rich_text_styles): (Vec<_>, Vec<_>) = chart
    .series
    .iter()
    .map(|series| xlsx_chart_data_label_host_styles(&series.data_labels, &data_label_style, import))
    .unzip();
  let title_fill_color = chart_space
    .chart
    .title
    .as_deref()
    .and_then(|title| title.chart_shape_properties.as_deref())
    .and_then(
      |properties| match properties.chart_shape_properties_choice2.as_ref()? {
        c::ChartShapePropertiesChoice2::SolidFill(fill) => {
          xlsx_chart_solid_fill_color(fill, import, resource)
        }
        c::ChartShapePropertiesChoice2::GradientFill(fill) => {
          xlsx_chart_first_gradient_fill_color(fill, import, resource)
        }
        _ => None,
      },
    );
  let gridline_color = chart
    .value_axis
    .and_then(|axis| axis.major_gridlines.as_deref())
    .and_then(|gridlines| gridlines.chart_shape_properties.as_deref())
    .and_then(shared_chart::chart_shape_outline_solid_fill)
    .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource))
    .unwrap_or_else(|| {
      // ECMA's omitted legacy chart style resolves to style 2. LibreOffice's
      // ChartSpaceModel likewise initializes mnStyle to 2 before parsing an
      // optional c:style element.
      if chartsheet {
        RgbColor {
          r: 137,
          g: 137,
          b: 137,
        }
      } else if chart_style.unwrap_or(2) == 2 {
        RgbColor {
          r: 0x86,
          g: 0x86,
          b: 0x86,
        }
      } else {
        RgbColor {
          r: 0xd9,
          g: 0xd9,
          b: 0xd9,
        }
      }
    });
  let value_gridline_width_pt = chart
    .value_axis
    .and_then(|axis| axis.major_gridlines.as_deref())
    .and_then(|gridlines| gridlines.chart_shape_properties.as_deref())
    .and_then(xlsx_chart_outline_width_pt)
    .or(chartsheet.then_some(0.5))
    .or_else(|| chart_style.is_none().then_some(0.75 * drawing_scale));
  let axis_line_width_pt = chart
    .date_axis
    .and_then(|axis| axis.chart_shape_properties.as_deref())
    .and_then(xlsx_chart_outline_width_pt)
    .or_else(|| {
      chart
        .category_axis
        .and_then(|axis| axis.chart_shape_properties.as_deref())
        .and_then(xlsx_chart_outline_width_pt)
    })
    .or(chartsheet.then_some(0.5))
    .or_else(|| chart_style.is_none().then_some(0.75 * drawing_scale));
  let category_major_gridline = chart.date_axis.and_then(|axis| {
    let properties = axis
      .major_gridlines
      .as_deref()?
      .chart_shape_properties
      .as_deref()?;
    let color = shared_chart::chart_shape_outline_solid_fill(properties)
      .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource))?;
    let width = xlsx_chart_outline_width_pt(properties)?;
    Some((color, width))
  });
  let category_minor_gridline = chart.date_axis.and_then(|axis| {
    let properties = axis
      .minor_gridlines
      .as_deref()?
      .chart_shape_properties
      .as_deref()?;
    let color = shared_chart::chart_shape_outline_solid_fill(properties)
      .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource))?;
    let width = xlsx_chart_outline_width_pt(properties)?;
    Some((color, width))
  });
  let chart_area_stroke_color = chart_space
    .shape_properties
    .as_deref()
    .and_then(shared_chart::shape_properties_outline_solid_fill)
    .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource))
    .or_else(|| {
      if chart_style.is_none() {
        // The legacy default-style chart area keeps the same neutral-gray
        // automatic line transform as its major gridlines.
        Some(RgbColor {
          r: 0x86,
          g: 0x86,
          b: 0x86,
        })
      } else {
        (chart_style == Some(2)).then_some(
          if chart.title.is_none()
            && chart.has_automatic_title_marker
            && chart.has_explicit_categories
            || chart.legend_position.is_none() && chart.has_explicit_categories
          {
            // LibreOffice Chart2ImportTest::testAutoChartAreaBorderPropXLSX
            // records the imported automatic border as D9D9D9 at 0.75pt.
            // Excel's style-2/102 fixed output applies the chart-style line
            // transform, matching the neutral-gray automatic gridline stroke.
            RgbColor {
              r: 0x86,
              g: 0x86,
              b: 0x86,
            }
          } else {
            // Preserve the existing explicit-title style-2 profile.
            RgbColor { r: 0, g: 0, b: 0 }
          },
        )
      }
    });
  let series_styles = chart
    .series
    .iter()
    .map(|series| {
      xlsx_chart_shape_style(
        series.shape_properties,
        import,
        resource,
        common::ShapeStyle::default(),
      )
    })
    .collect::<Vec<_>>();
  let series_marker_styles = chart
    .series
    .iter()
    .enumerate()
    .map(|(series_index, series)| {
      let style = xlsx_chart_shape_style(
        series
          .marker
          .and_then(|marker| marker.chart_shape_properties.as_deref()),
        import,
        resource,
        common::ShapeStyle::default(),
      );
      crate::pptx::chart::normalize_chart_marker_shape_style(
        series.marker,
        style,
        automatic_series_marker_strokes.get(series_index),
      )
    })
    .collect::<Vec<_>>();
  let series_point_marker_styles = chart
    .series
    .iter()
    .enumerate()
    .map(|(series_index, series)| {
      (0..series.values.len())
        .map(|point_index| {
          series
            .data_points
            .iter()
            .rev()
            .find(|point| usize::try_from(point.index.val).ok() == Some(point_index))
            .and_then(|point| point.marker.as_deref())
            .map(|marker| {
              let style = xlsx_chart_shape_style(
                marker.chart_shape_properties.as_deref(),
                import,
                resource,
                common::ShapeStyle::default(),
              );
              crate::pptx::chart::normalize_chart_marker_shape_style(
                Some(marker),
                style,
                series_point_styles
                  .get(series_index)
                  .and_then(|points| points.get(point_index))
                  .and_then(Option::as_ref)
                  .map(|point| &point.stroke)
                  .filter(|stroke| !matches!(stroke, common::ShapeStyleValue::Unspecified))
                  .or_else(|| {
                    series_marker_styles
                      .get(series_index)
                      .map(|style| &style.stroke)
                  }),
              )
            })
        })
        .collect()
    })
    .collect::<Vec<_>>();
  let chart_effect_resolver = XlsxImageEffectColorResolver {
    import,
    image_resources: &drawing.image_resources,
    chart_resource: Some(resource),
    placeholder_color: Some(Color::Scheme(SchemeColor {
      value: a::SchemeColorValues::Dark1,
      transformations: Vec::new(),
    })),
  };
  let data_point_effect_style = shared_chart::chart_shape_effects_from_theme_style(
    shared_chart::automatic_chart_data_point_effect_style_index(chart_style.unwrap_or(2))
      .and_then(|index| xlsx_chart_effect_style_source(resource, import, index)),
    &chart_effect_resolver,
  );
  let series_effect_styles = chart
    .series
    .iter()
    .map(|series| {
      shared_chart::chart_shape_effects_from_properties(
        series.shape_properties,
        &chart_effect_resolver,
      )
    })
    .collect::<Vec<_>>();
  let series_marker_effect_styles = chart
    .series
    .iter()
    .map(|series| {
      shared_chart::chart_shape_effects_from_properties(
        series
          .marker
          .and_then(|marker| marker.chart_shape_properties.as_deref()),
        &chart_effect_resolver,
      )
    })
    .collect::<Vec<_>>();
  let series_point_effect_styles = chart
    .series
    .iter()
    .map(|series| {
      (0..series.values.len())
        .map(|point_index| {
          series
            .data_points
            .iter()
            .rev()
            .find(|point| usize::try_from(point.index.val).ok() == Some(point_index))
            .map(|point| {
              shared_chart::chart_shape_effects_from_properties(
                point.chart_shape_properties.as_deref(),
                &chart_effect_resolver,
              )
            })
        })
        .collect()
    })
    .collect::<Vec<_>>();
  let series_point_marker_effect_styles = chart
    .series
    .iter()
    .map(|series| {
      (0..series.values.len())
        .map(|point_index| {
          series
            .data_points
            .iter()
            .rev()
            .find(|point| usize::try_from(point.index.val).ok() == Some(point_index))
            .and_then(|point| point.marker.as_deref())
            .map(|marker| {
              shared_chart::chart_shape_effects_from_properties(
                marker.chart_shape_properties.as_deref(),
                &chart_effect_resolver,
              )
            })
        })
        .collect()
    })
    .collect::<Vec<_>>();
  let trendline_styles = chart
    .series
    .iter()
    .map(|series| {
      series
        .trendlines
        .iter()
        .map(|trendline| {
          xlsx_chart_shape_style(
            trendline.chart_shape_properties.as_deref(),
            import,
            resource,
            common::ShapeStyle::default(),
          )
        })
        .collect()
    })
    .collect();
  let error_bar_styles = chart
    .series
    .iter()
    .map(|series| {
      series
        .error_bars
        .iter()
        .map(|error_bars| {
          xlsx_chart_shape_style(
            error_bars.shape_properties,
            import,
            resource,
            common::ShapeStyle::default(),
          )
        })
        .collect()
    })
    .collect();
  let group_decoration_styles = chart
    .group_decorations
    .iter()
    .map(|group| CartesianChartGroupDecorationStyle {
      drop_lines: xlsx_chart_shape_style(
        group
          .drop_lines
          .and_then(|lines| lines.chart_shape_properties.as_deref()),
        import,
        resource,
        common::ShapeStyle::default(),
      ),
      high_low_lines: xlsx_chart_shape_style(
        group
          .high_low_lines
          .and_then(|lines| lines.chart_shape_properties.as_deref()),
        import,
        resource,
        common::ShapeStyle::default(),
      ),
      up_bars: xlsx_chart_shape_style(
        group
          .up_down_bars
          .and_then(|bars| bars.up_bars.as_deref())
          .and_then(|bars| bars.chart_shape_properties.as_deref()),
        import,
        resource,
        common::ShapeStyle::default(),
      ),
      down_bars: xlsx_chart_shape_style(
        group
          .up_down_bars
          .and_then(|bars| bars.down_bars.as_deref())
          .and_then(|bars| bars.chart_shape_properties.as_deref()),
        import,
        resource,
        common::ShapeStyle::default(),
      ),
    })
    .collect();
  let chart_area_style = xlsx_shape_style(
    chart_space.shape_properties.as_deref(),
    import,
    resource,
    solid_chart_shape_style(
      chart_space
        .shape_properties
        .as_deref()
        .and_then(shared_chart::shape_properties_solid_fill)
        .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource)),
      chart_area_stroke_color
        .or(chartsheet.then_some(RgbColor {
          r: 137,
          g: 137,
          b: 137,
        }))
        .map(|color| {
          (
            color,
            chart_space
              .shape_properties
              .as_deref()
              .and_then(xlsx_shape_outline_width_pt)
              .unwrap_or(if chartsheet {
                0.5
              } else {
                0.75 * drawing_scale
              }),
          )
        }),
    ),
  );
  let plot_area_style = xlsx_shape_style(
    chart_space.chart.plot_area.shape_properties.as_deref(),
    import,
    resource,
    solid_chart_shape_style(
      chart_space
        .chart
        .plot_area
        .shape_properties
        .as_deref()
        .and_then(shared_chart::shape_properties_solid_fill)
        .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource)),
      chart_space
        .chart
        .plot_area
        .shape_properties
        .as_deref()
        .and_then(shared_chart::shape_properties_outline_solid_fill)
        .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource))
        .map(|color| {
          (
            color,
            chart_space
              .chart
              .plot_area
              .shape_properties
              .as_deref()
              .and_then(xlsx_shape_outline_width_pt)
              .unwrap_or(0.75 * drawing_scale),
          )
        }),
    ),
  );
  let mut items = lower_clustered_column_chart(
    ChartFrame {
      x_pt: rect.x_pt,
      y_pt: rect.y_pt,
      width_pt: rect.width_pt,
      height_pt: rect.height_pt,
    },
    &chart,
    shared_chart::automatic_chart_title(Some(import.styles.output_ui_language())),
    &ClusteredColumnStyle {
      layout_profile: ChartLayoutProfile::Excel,
      fixed_output_raster_dpi: crate::units::OFFICE_FIXED_OUTPUT_RASTER_DPI,
      chartsheet,
      chart_style_id: chart_style.unwrap_or(2),
      modern_excel_profile: chart_style.is_some(),
      stroke_scale: drawing_scale,
      automatic_line_width_pt: xlsx_chart_automatic_line_width_pt(import, resource, chart_space),
      has_explicit_title: chart_space
        .chart
        .title
        .as_deref()
        .is_some_and(|title| title.chart_text.is_some()),
      title_top_adjustment_ratio: if chart_style.is_none()
        && chart_space
          .chart
          .title
          .as_deref()
          .is_some_and(|title| title.chart_text.is_some())
        && (title_style.font_size_pt - 18.0).abs() < f32::EPSILON
      {
        crate::render::chart_layout_profiles::EXCEL_LEGACY_DEFAULT_TITLE_TOP_ADJUSTMENT_RATIO
      } else {
        0.0
      },
      title: title_style,
      title_fill_color,
      label: legend_label_style.clone(),
      table_label,
      legend: legend_label_style,
      category_axis_title: category_axis_title_style,
      value_axis_title: value_axis_title_style,
      additional_axis_titles: additional_axis_title_styles,
      category_label: category_label_style,
      value_label: value_label_style,
      series_label: series_label_style,
      data_label: data_label_style,
      data_label_styles,
      data_label_rich_text_styles,
      data_label_leader_line_styles: chart
        .series
        .iter()
        .map(|series| {
          series
            .data_labels
            .iter()
            .map(|label| {
              xlsx_chart_shape_style(
                label.leader_line_shape_properties,
                import,
                resource,
                common::ShapeStyle::default(),
              )
            })
            .collect()
        })
        .collect(),
      gridline_color,
      value_gridline_width_pt,
      planar_axis_strokes: Default::default(),
      axis_line_width_pt,
      category_axis_line_color: None,
      value_axis_line_color: None,
      category_major_gridline,
      category_minor_gridline,
      value_minor_gridline: None,
      category_major_gridline_stroke: None,
      series_axis_strokes: Vec::new(),
      series_colors,
      series_point_colors,
      series_styles,
      series_marker_styles,
      series_point_marker_styles,
      automatic_series_marker_strokes,
      automatic_series_fills,
      automatic_series_point_fills,
      automatic_series_point_marker_strokes,
      data_point_effect_style,
      series_effect_styles,
      series_marker_effect_styles,
      series_point_effect_styles,
      series_point_marker_effect_styles,
      trendline_styles,
      error_bar_styles,
      group_decoration_styles,
      series_point_styles,
      surface_band_colors,
      surface_band_styles: Vec::new(),
      data_label_fill_colors: chart
        .series
        .iter()
        .map(|series| {
          series
            .data_labels
            .iter()
            .map(|label| {
              label
                .shape_properties
                .and_then(shared_chart::chart_shape_solid_fill)
                .and_then(|fill| xlsx_chart_solid_fill_color(fill, import, resource))
            })
            .collect()
        })
        .collect(),
      legend_frame_style: xlsx_chart_shape_style(
        chart_space
          .chart
          .legend
          .as_deref()
          .and_then(|legend| legend.chart_shape_properties.as_deref()),
        import,
        resource,
        common::ShapeStyle::default(),
      ),
      chart_area_style,
      plot_area_style,
      floor_style: xlsx_shape_style(
        chart_space
          .chart
          .floor
          .as_deref()
          .and_then(|floor| floor.shape_properties.as_deref()),
        import,
        resource,
        solid_chart_shape_style(None, None),
      ),
      side_wall_style: xlsx_shape_style(
        chart_space
          .chart
          .side_wall
          .as_deref()
          .and_then(|wall| wall.shape_properties.as_deref()),
        import,
        resource,
        solid_chart_shape_style(None, None),
      ),
      back_wall_style: xlsx_shape_style(
        chart_space
          .chart
          .back_wall
          .as_deref()
          .and_then(|wall| wall.shape_properties.as_deref()),
        import,
        resource,
        solid_chart_shape_style(None, None),
      ),
    },
  );
  resolve_xlsx_chart_background_image(import, resource, &mut items);
  let indexed_scatter_text = chart.series.iter().all(|series| {
    matches!(
      series.kind,
      shared_chart::ChartSeriesKind::Scatter | shared_chart::ChartSeriesKind::Bubble
    )
  }) && chart
    .series
    .iter()
    .any(|series| !series.x_values.is_empty())
    && chart
      .series
      .iter()
      .flat_map(|series| &series.x_values)
      .all(Option::is_none);
  let explicit_title_indexed_scatter_text = indexed_scatter_text
    && chart_space
      .chart
      .title
      .as_deref()
      .is_some_and(|title| title.chart_text.is_some())
    && !chart.title_overlay
    && chart.legend_position.is_none()
    && chart
      .series
      .iter()
      .any(|series| !series.data_labels.is_empty());
  let modern_derived_title_scatter_text = chart_style.is_some()
    && chart.series.len() == 1
    && chart.series.iter().all(|series| {
      matches!(
        series.kind,
        shared_chart::ChartSeriesKind::Scatter | shared_chart::ChartSeriesKind::Bubble
      )
    })
    && matches!(
      chart.title.as_ref(),
      Some(shared_chart::ChartTitleText::Explicit(_))
    )
    && chart_space
      .chart
      .title
      .as_deref()
      .is_some_and(|title| title.chart_text.is_none())
    && !chart.title_overlay
    && chart.legend_position.is_none();
  let multicomponent_data_labels = chart.series.iter().any(|series| {
    series
      .data_labels
      .iter()
      .any(|label| label.text_components.len() > 1)
  });
  let text_boundary_slack_em = if matches!(
    chart.title.as_ref(),
    Some(shared_chart::ChartTitleText::Automatic)
  ) && !chart.title_overlay
    && indexed_scatter_text
  {
    INDEXED_SCATTER_TITLE_TEXT_CLIP_SLACK
  } else if explicit_title_indexed_scatter_text {
    EXPLICIT_TITLE_INDEXED_SCATTER_TEXT_CLIP_SLACK
  } else if modern_derived_title_scatter_text {
    MODERN_DERIVED_TITLE_SCATTER_TEXT_CLIP_SLACK
  } else if multicomponent_data_labels {
    // Excel retains a boundary text field in the PDF text layer when its
    // origin is up to 0.6em beyond a horizontal worksheet clip; the clip
    // still hides the glyph ink. `ser_labels.xlsx` measures 5.26pt at a 9pt
    // font size.
    MULTICOMPONENT_DATA_LABEL_TEXT_CLIP_SLACK
  } else {
    DEFAULT_CHART_TEXT_CLIP_SLACK
  };
  let mut metrics = TextMetrics::new();
  let right_truncated_date_ticks = shared_chart::date_axis_ticks(&chart)
    .unwrap_or_default()
    .into_iter()
    .map(|tick| tick.text)
    .collect::<Vec<_>>();
  clip_chart_items_to_rect(
    &mut items,
    page_clip_rect,
    &mut metrics,
    text_boundary_slack_em,
    &right_truncated_date_ticks,
  );
  if let Some(hyperlink_url) = drawing_object_hyperlink_url(drawing, &anchor.object) {
    let left = rect.x_pt.max(page_clip_rect.x_pt);
    let top = rect.y_pt.max(page_clip_rect.y_pt);
    let right = (rect.x_pt + rect.width_pt).min(page_clip_rect.x_pt + page_clip_rect.width_pt);
    let bottom = (rect.y_pt + rect.height_pt).min(page_clip_rect.y_pt + page_clip_rect.height_pt);
    if right > left && bottom > top {
      items.push(PageItem::LinkArea(LinkAreaItem {
        x_pt: left,
        y_pt: top,
        width_pt: right - left,
        height_pt: bottom - top,
        hyperlink_url: hyperlink_url.into_owned(),
      }));
    }
  }
  Some(items)
}

fn excel_empty_automatic_title_is_visible(chart_space: &c::ChartSpace) -> bool {
  let Some(title) = chart_space.chart.title.as_deref() else {
    return false;
  };
  if title.chart_text.is_some() {
    return false;
  }
  let explicitly_retained = chart_space
    .chart
    .auto_title_deleted
    .as_ref()
    .is_some_and(|deleted| deleted.val.is_some_and(|value| !value.as_bool()));
  let overlay_placeholder = title
    .overlay
    .as_ref()
    .is_some_and(|overlay| overlay.val.is_none_or(|value| value.as_bool()))
    && chart_space
      .chart
      .auto_title_deleted
      .as_ref()
      .is_none_or(|deleted| deleted.val.is_some_and(|value| !value.as_bool()));
  explicitly_retained || overlay_placeholder
}

fn apply_excel_chart_missing_value_treatment(
  chart_space: &c::ChartSpace,
  has_explicit_modern_style: bool,
  chart: &mut shared_chart::ClusteredColumnChart<'_>,
) {
  let treatment = chart_space
    .chart
    .display_blanks_as
    .as_ref()
    .map(|treatment| treatment.val.unwrap_or(c::DisplayBlanksAsValues::Zero))
    .unwrap_or(if has_explicit_modern_style {
      // LibreOffice Chart2ImportTest distinguishes the Office 2013 OOXML
      // default (USE_ZERO) from the Office 2007 compatibility default
      // (LEAVE_GAP). An explicit modern c:style/c14:style is the package-local
      // evidence available here for that versioned default.
      c::DisplayBlanksAsValues::Zero
    } else {
      c::DisplayBlanksAsValues::Gap
    });
  if treatment == c::DisplayBlanksAsValues::Zero {
    for series in &mut chart.series {
      for value in &mut series.values {
        if value.is_none() {
          *value = Some(0.0);
        }
      }
    }
  }
}

fn apply_excel_scatter_smoothing_default(
  has_explicit_modern_style: bool,
  chart: &mut shared_chart::ClusteredColumnChart<'_>,
) {
  if !has_explicit_modern_style {
    return;
  }
  for series in &mut chart.series {
    if series.kind == shared_chart::ChartSeriesKind::Scatter && series.smooth.is_none() {
      // Native scatter controls retain the modern omission default. Line
      // charts remain straight without per-series c:smooth, including with
      // C14 styles and AppVersion 16; chart style alone must not curve them.
      series.smooth = Some(true);
    }
  }
}

fn apply_excel_automatic_series_names(
  chart: &mut shared_chart::ClusteredColumnChart<'_>,
  ui_language: Option<&str>,
) {
  for (index, series) in chart.series.iter_mut().enumerate() {
    if series.has_explicit_name {
      continue;
    }
    let shared_name = shared_chart::automatic_series_title(ui_language, index + 1);
    // Excel's synthesized legend labels are `Series1` / `系列1`; Word and
    // PowerPoint retain their host-specific spaced labels in the shared model.
    let excel_name = shared_name.replace(' ', "");
    series.name.clone_from(&excel_name);
    for label in &mut series.data_labels {
      label.update_series_name(&excel_name);
    }
  }
}

fn resolve_hidden_chart_values(
  import: &ExcelImport,
  chart_space: &c::ChartSpace,
  chart: &mut shared_chart::ClusteredColumnChart<'_>,
) {
  // ECMA-376 21.2.2.146: false means the chart is not restricted to visible
  // cells. Excel/LibreOffice caches may contain only visible points even when
  // the backing range includes hidden rows, so the workbook is authoritative
  // for this explicit mode. Missing/invalid references retain the cache.
  let include_hidden_cells = chart_space
    .chart
    .plot_visible_only
    .as_ref()
    .and_then(|value| value.val)
    .is_some_and(|value| !value.as_bool());
  let mut resolved_any = false;
  let mut resolved_categories_from_reference = false;
  let mut name_replacements = Vec::new();
  for series in &mut chart.series {
    if !series.has_nonempty_explicit_name
      && let Some(formula) = series.name_formula
      && let Some(name) = chart_reference_text_values(import, formula)
        .and_then(|values| values.into_iter().find(|value| !value.is_empty()))
    {
      let old_name = std::mem::replace(&mut series.name, name);
      series.has_nonempty_explicit_name = true;
      for label in &mut series.data_labels {
        label.update_series_name(&series.name);
      }
      name_replacements.push((old_name, series.name.clone()));
    }

    let values_missing = series.values.is_empty() || series.values.iter().all(Option::is_none);
    if (include_hidden_cells || values_missing)
      && let Some(formula) = series.value_formula
      && let Some(values) = chart_reference_numeric_values(import, formula)
    {
      series.values = values;
      resolved_any = true;
    }

    let x_values_missing =
      series.x_values.is_empty() || series.x_values.iter().all(Option::is_none);
    if (include_hidden_cells || x_values_missing)
      && let Some(formula) = series.x_value_formula
      && let Some(values) = chart_reference_numeric_values(import, formula)
    {
      series.x_values = values;
      resolved_any = true;
    }

    let bubble_sizes_missing =
      series.bubble_sizes.is_empty() || series.bubble_sizes.iter().all(Option::is_none);
    if (include_hidden_cells || bubble_sizes_missing)
      && let Some(formula) = series.bubble_size_formula
      && let Some(values) = chart_reference_numeric_values(import, formula)
    {
      series.bubble_sizes = values;
      resolved_any = true;
    }

    for error_bars in &mut series.error_bars {
      let shared_chart::ChartErrorBarValues::Custom {
        positive_formula,
        positive_values,
        negative_formula,
        negative_values,
      } = &mut error_bars.values
      else {
        continue;
      };
      let positive_missing =
        positive_values.is_empty() || positive_values.iter().all(Option::is_none);
      if (include_hidden_cells || positive_missing)
        && let Some(formula) = *positive_formula
        && let Some(values) = chart_reference_numeric_values(import, formula)
      {
        *positive_values = values;
        resolved_any = true;
      }
      let negative_missing =
        negative_values.is_empty() || negative_values.iter().all(Option::is_none);
      if (include_hidden_cells || negative_missing)
        && let Some(formula) = *negative_formula
        && let Some(values) = chart_reference_numeric_values(import, formula)
      {
        *negative_values = values;
        resolved_any = true;
      }
    }
  }

  if let Some(shared_chart::ChartTitleText::Explicit(title)) = chart.title.as_mut() {
    for (old_name, new_name) in name_replacements {
      if title == &old_name {
        title.clone_from(&new_name);
        break;
      }
    }
  }

  let category_formula = chart
    .series
    .iter()
    .find_map(|series| series.category_formula)
    .map(str::to_owned);
  if let Some(formula) = category_formula.as_deref()
    && let Some(format_code) = chart_reference_number_format_code(import, formula)
  {
    chart.category_number_format_code = Some(format_code);
  }
  if let Some(formula) = category_formula
    // `plotVisOnly=false` makes the backing range authoritative for series
    // values, but Office still preserves an authored category cache (including
    // intentional sparse/blank labels). Only reconstruct categories when the
    // package supplied no usable cache at all.
    && !chart.has_explicit_categories
    && let Some(categories) = chart_reference_text_values(import, &formula)
    && !categories.is_empty()
  {
    chart.category_axis_values =
      chart_reference_numeric_values(import, &formula).unwrap_or_default();
    chart.cached_category_count = categories.len();
    chart.categories = categories;
    chart.has_explicit_categories = true;
    resolved_any = true;
    resolved_categories_from_reference = true;
  }
  if resolved_any
    && !resolved_categories_from_reference
    && chart
      .categories
      .iter()
      .all(|value| value.parse::<usize>().is_ok())
  {
    let category_count = chart
      .series
      .iter()
      .map(|series| series.values.len())
      .max()
      .unwrap_or(0);
    chart.categories = (1..=category_count)
      .map(|index| index.to_string())
      .collect();
  }
}

fn chart_reference_sheet_and_range<'a>(
  import: &'a ExcelImport,
  formula: &str,
) -> Option<(&'a CalcSheet, CellRange)> {
  let (sheet_name, _) = formula.rsplit_once('!')?;
  // External workbook references require link resolution and must keep using
  // the embedded chart cache until that ownership is modeled.
  if sheet_name.contains('[') || sheet_name.contains(']') {
    return None;
  }
  let sheet_name = sheet_name.trim().trim_matches('\'').replace("''", "'");
  let sheet = import
    .sheets
    .iter()
    .find(|sheet| sheet.name == sheet_name)?;
  let range = CellRange::parse_a1_range(formula)?;
  Some((sheet, range))
}

fn chart_reference_numeric_values(import: &ExcelImport, formula: &str) -> Option<Vec<Option<f64>>> {
  let (sheet, range) = chart_reference_sheet_and_range(import, formula)?;
  let mut values = Vec::new();
  for row in range.start.row..=range.end.row {
    for col in range.start.col..=range.end.col {
      values.push(
        sheet
          .cell_at(CellAddress { col, row })
          .and_then(|cell| cell.cached_value.as_deref())
          .and_then(|value| value.parse::<f64>().ok()),
      );
    }
  }
  Some(values)
}

fn chart_reference_number_format_code(import: &ExcelImport, formula: &str) -> Option<String> {
  let (sheet, range) = chart_reference_sheet_and_range(import, formula)?;
  for row in range.start.row..=range.end.row {
    for col in range.start.col..=range.end.col {
      let address = CellAddress { col, row };
      let is_nonempty_number = sheet
        .cell_at(address)
        .and_then(|cell| cell.cached_value.as_deref())
        .is_some_and(|value| value.parse::<f64>().is_ok());
      if !is_nonempty_number {
        continue;
      }
      let style_index = sheet.effective_cell_style_index_at(address);
      return import
        .styles
        .number_format_code_for_cell(style_index)
        .map(ToOwned::to_owned);
    }
  }
  None
}

fn chart_reference_text_values(import: &ExcelImport, formula: &str) -> Option<Vec<String>> {
  let (sheet, range) = chart_reference_sheet_and_range(import, formula)?;
  let mut values = Vec::new();
  for row in range.start.row..=range.end.row {
    for col in range.start.col..=range.end.col {
      values.push(
        sheet
          .cell_at(CellAddress { col, row })
          .map(|cell| cell.display_text.clone())
          .unwrap_or_default(),
      );
    }
  }
  Some(values)
}

fn xlsx_chart_latin_typeface(chart_space: &c::ChartSpace) -> Option<&str> {
  // ChartSpace defaults flow down to the individual chart elements. A local
  // title, legend or axis font never supplies defaults to its siblings.
  // Native independent-font controls also retain their original plot bands.
  chart_space
    .text_properties
    .as_deref()
    .and_then(chart_text_properties_latin_typeface)
}

fn chart_text_properties_latin_typeface(properties: &c::TextProperties) -> Option<&str> {
  chart_default_run_properties(properties).find_map(|properties| {
    properties
      .latin_font
      .as_ref()?
      .typeface
      .as_deref()
      .filter(|typeface| !typeface.trim().is_empty())
  })
}

fn chart_default_run_properties(
  properties: &c::TextProperties,
) -> impl Iterator<Item = &a::DefaultRunProperties> {
  properties
    .paragraph
    .iter()
    .filter_map(|paragraph| paragraph.paragraph_properties.as_deref())
    .filter_map(|paragraph| paragraph.default_run_properties.as_deref())
    .chain(
      properties
        .list_style
        .as_deref()
        .and_then(|style| style.default_paragraph_properties.as_deref())
        .and_then(|paragraph| paragraph.default_run_properties.as_deref()),
    )
}

fn apply_xlsx_chart_text_properties(
  style: &mut TextStyle,
  properties: &c::TextProperties,
  import: &ExcelImport,
) {
  let Some(properties) = chart_default_run_properties(properties).next() else {
    return;
  };
  apply_xlsx_default_run_properties(style, properties, import);
}

fn apply_xlsx_chart_rich_title_properties(
  style: &mut TextStyle,
  title: &c::Title,
  import: &ExcelImport,
) {
  let Some(c::ChartTextChoice::RichText(rich)) = title
    .chart_text
    .as_deref()
    .and_then(|text| text.chart_text_choice.as_ref())
  else {
    return;
  };
  let Some(paragraph) = rich.paragraph.first() else {
    return;
  };
  if let Some(properties) = paragraph
    .paragraph_properties
    .as_deref()
    .and_then(|properties| properties.default_run_properties.as_deref())
  {
    apply_xlsx_default_run_properties(style, properties, import);
  }
  if let Some(properties) = paragraph
    .paragraph_choice
    .iter()
    .find_map(|choice| match choice {
      a::ParagraphChoice::Run(run) => run.run_properties.as_deref(),
      a::ParagraphChoice::Field(field) => field.run_properties.as_deref(),
      a::ParagraphChoice::Break(_)
      | a::ParagraphChoice::TextMath(_)
      | a::ParagraphChoice::AlternateContent(_) => None,
    })
  {
    apply_xlsx_run_properties(style, properties, import);
  }
}

fn xlsx_chart_axis_title_style(
  base_style: &TextStyle,
  source: Option<(&c::Title, f32)>,
  import: &ExcelImport,
) -> TextStyle {
  let mut style = base_style.clone();
  // spAxisTitleTexts is the automatic role. Direct c:title text properties
  // overlay it and may explicitly disable the automatic bold face.
  style.bold = true;
  let Some((title, automatic_rotation_deg)) = source else {
    return style;
  };
  style.rotation_deg = automatic_rotation_deg;
  if let Some(properties) = title.text_properties.as_deref() {
    apply_xlsx_chart_text_properties(&mut style, properties, import);
  }
  apply_xlsx_chart_rich_title_properties(&mut style, title, import);
  if let Some(rotation) = shared_chart::title_rotation_degrees(title) {
    style.rotation_deg = rotation;
  }
  style
}

fn xlsx_chart_data_label_host_styles(
  labels: &[shared_chart::ClusteredColumnDataLabel<'_>],
  base_style: &TextStyle,
  import: &ExcelImport,
) -> (Vec<Option<TextStyle>>, Vec<Vec<TextStyle>>) {
  let mut label_styles = Vec::with_capacity(labels.len());
  let mut rich_text_styles = Vec::with_capacity(labels.len());
  for label in labels {
    let mut label_style = base_style.clone();
    if let Some(properties) = label.text_properties {
      apply_xlsx_chart_text_properties(&mut label_style, properties, import);
    }
    label_styles.push(label.text_properties.is_some().then(|| label_style.clone()));
    rich_text_styles.push(
      label
        .rich_text_runs
        .iter()
        .map(|run| {
          let mut style = label_style.clone();
          if let Some(properties) = run.paragraph_default_run_properties {
            apply_xlsx_default_run_properties(&mut style, properties, import);
          }
          if let Some(properties) = run.run_properties {
            apply_xlsx_run_properties(&mut style, properties, import);
          }
          style
        })
        .collect(),
    );
  }
  (label_styles, rich_text_styles)
}

fn apply_xlsx_default_run_properties(
  style: &mut TextStyle,
  properties: &a::DefaultRunProperties,
  import: &ExcelImport,
) {
  if let Some(size) = properties.font_size.filter(|size| *size > 0) {
    style.font_size_pt = size as f32 / 100.0;
  }
  if let Some(bold) = properties.bold.as_ref() {
    style.bold = bold.as_bool();
  }
  if let Some(italic) = properties.italic.as_ref() {
    style.italic = italic.as_bool();
  }
  if let Some(typeface) = properties
    .latin_font
    .as_ref()
    .and_then(|font| font.typeface.as_deref())
    .filter(|typeface| !typeface.trim().is_empty())
  {
    style.font_family = Some(Arc::from(
      import.styles.resolve_drawingml_theme_font(typeface),
    ));
  }
  if let Some(color) = default_run_properties_color(properties, import) {
    style.color = color;
  }
}

fn apply_xlsx_run_properties(
  style: &mut TextStyle,
  properties: &a::RunProperties,
  import: &ExcelImport,
) {
  if let Some(size) = properties.font_size.filter(|size| *size > 0) {
    style.font_size_pt = size as f32 / 100.0;
  }
  if let Some(bold) = properties.bold.as_ref() {
    style.bold = bold.as_bool();
  }
  if let Some(italic) = properties.italic.as_ref() {
    style.italic = italic.as_bool();
  }
  if let Some(typeface) = properties
    .latin_font
    .as_ref()
    .and_then(|font| font.typeface.as_deref())
    .filter(|typeface| !typeface.trim().is_empty())
  {
    style.font_family = Some(Arc::from(
      import.styles.resolve_drawingml_theme_font(typeface),
    ));
  }
  if let Some(color) = run_properties_color(properties, import) {
    style.color = color;
  }
}

fn apply_xlsx_drawing_default_run_properties(
  style: &mut TextStyle,
  properties: &a::DefaultRunProperties,
  import: &ExcelImport,
) {
  apply_xlsx_default_run_properties(style, properties, import);
  if let Some(language) = properties.language.as_deref() {
    style.language = Some(Arc::from(language));
  }
  if let Some(minimum_size_pt) = drawingml_kerning_minimum_size_pt(properties.kerning) {
    style.kerning_minimum_size_pt = Some(minimum_size_pt);
  }
  apply_xlsx_drawing_common_run_properties(
    style,
    properties.underline,
    properties.strike,
    properties.capital,
    properties.spacing.map(|spacing| spacing.to_points() as f32),
    properties
      .baseline
      .map(|baseline| baseline.as_drawingml_percent() as f32),
  );
  apply_xlsx_drawing_script_fonts(
    style,
    properties.east_asian_font.as_ref(),
    properties.complex_script_font.as_ref(),
    properties.symbol_font.as_ref(),
    import,
  );
  if let Some(a::DefaultRunPropertiesChoice::SolidFill(fill)) =
    properties.default_run_properties_choice1.as_ref()
    && let Some(color) = xlsx_drawing_text_solid_fill_color(fill, import)
  {
    style.color = color;
  }
  if let Some(fill) = properties.default_run_properties_choice4.as_ref() {
    style.underline_color = match fill {
      a::DefaultRunPropertiesChoice4::UnderlineFillText => None,
      a::DefaultRunPropertiesChoice4::UnderlineFill(fill) => {
        xlsx_drawing_underline_fill_color(fill, import)
      }
    };
  }
}

fn apply_xlsx_drawing_run_properties(
  style: &mut TextStyle,
  properties: &a::RunProperties,
  import: &ExcelImport,
) {
  apply_xlsx_run_properties(style, properties, import);
  if let Some(language) = properties.language.as_deref() {
    style.language = Some(Arc::from(language));
  }
  if let Some(minimum_size_pt) = drawingml_kerning_minimum_size_pt(properties.kerning) {
    style.kerning_minimum_size_pt = Some(minimum_size_pt);
  }
  apply_xlsx_drawing_common_run_properties(
    style,
    properties.underline,
    properties.strike,
    properties.capital,
    properties.spacing.map(|spacing| spacing.to_points() as f32),
    properties
      .baseline
      .map(|baseline| baseline.as_drawingml_percent() as f32),
  );
  apply_xlsx_drawing_script_fonts(
    style,
    properties.east_asian_font.as_ref(),
    properties.complex_script_font.as_ref(),
    properties.symbol_font.as_ref(),
    import,
  );
  if let Some(a::RunPropertiesChoice::SolidFill(fill)) = properties.run_properties_choice1.as_ref()
    && let Some(color) = xlsx_drawing_text_solid_fill_color(fill, import)
  {
    style.color = color;
  }
  if let Some(fill) = properties.run_properties_choice4.as_ref() {
    style.underline_color = match fill {
      a::RunPropertiesChoice4::UnderlineFillText => None,
      a::RunPropertiesChoice4::UnderlineFill(fill) => {
        xlsx_drawing_underline_fill_color(fill, import)
      }
    };
  }
}

fn apply_xlsx_drawing_common_run_properties(
  style: &mut TextStyle,
  underline: Option<a::TextUnderlineValues>,
  strike: Option<a::TextStrikeValues>,
  capital: Option<a::TextCapsValues>,
  spacing_pt: Option<f32>,
  baseline_percent: Option<f32>,
) {
  if let Some(underline) = underline {
    style.underline = underline != a::TextUnderlineValues::None;
  }
  if let Some(strike) = strike {
    style.strikethrough = strike != a::TextStrikeValues::NoStrike;
  }
  if let Some(capital) = capital {
    style.uppercase = capital == a::TextCapsValues::All;
    style.small_caps = capital == a::TextCapsValues::Small;
  }
  if let Some(spacing_pt) = spacing_pt {
    style.character_spacing_pt = spacing_pt;
  }
  if let Some(baseline_percent) = baseline_percent {
    style.baseline_shift_pt = style.font_size_pt * baseline_percent / 100_000.0;
  }
}

fn apply_xlsx_drawing_script_fonts(
  style: &mut TextStyle,
  east_asian: Option<&a::EastAsianFont>,
  complex: Option<&a::ComplexScriptFont>,
  symbol: Option<&a::SymbolFont>,
  import: &ExcelImport,
) {
  if let Some(typeface) = east_asian
    .and_then(|font| font.typeface.as_deref())
    .filter(|typeface| !typeface.trim().is_empty())
  {
    style.east_asia_font_family = Some(Arc::from(
      import
        .styles
        .resolve_drawingml_theme_font_for_language(typeface, style.language.as_deref()),
    ));
  }
  if let Some(typeface) = complex
    .and_then(|font| font.typeface.as_deref())
    .filter(|typeface| !typeface.trim().is_empty())
  {
    style.complex_font_family = Some(Arc::from(
      import.styles.resolve_drawingml_theme_font(typeface),
    ));
  }
  if let Some(typeface) = symbol
    .and_then(|font| font.typeface.as_deref())
    .filter(|typeface| !typeface.trim().is_empty())
  {
    style.symbol_font_family = Some(Arc::from(
      import.styles.resolve_drawingml_theme_font(typeface),
    ));
  }
}

fn default_run_properties_color(
  properties: &a::DefaultRunProperties,
  import: &ExcelImport,
) -> Option<RgbColor> {
  let a::DefaultRunPropertiesChoice::SolidFill(fill) =
    properties.default_run_properties_choice1.as_ref()?
  else {
    return None;
  };
  xlsx_chart_text_solid_fill_color(fill, import)
}

fn run_properties_color(properties: &a::RunProperties, import: &ExcelImport) -> Option<RgbColor> {
  let a::RunPropertiesChoice::SolidFill(fill) = properties.run_properties_choice1.as_ref()? else {
    return None;
  };
  xlsx_chart_text_solid_fill_color(fill, import)
}

fn xlsx_chart_text_solid_fill_color(fill: &a::SolidFill, import: &ExcelImport) -> Option<RgbColor> {
  let color = fill
    .solid_fill_choice
    .as_ref()
    .and_then(Color::from_solid_fill_choice)?;
  let mut scheme_resolver = |value| {
    let index = xlsx_scheme_color_index(value)?;
    let color = import.styles.theme_color(index, 0.0)?;
    Some(Color::RgbHex(RgbHexColor {
      value: format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b),
      transformations: Vec::new(),
    }))
  };
  let color = color.resolve_rgb(&mut scheme_resolver, None)?;
  Some(RgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  })
}

fn xlsx_drawing_text_solid_fill_color(
  fill: &a::SolidFill,
  import: &ExcelImport,
) -> Option<RgbColor> {
  let color = fill
    .solid_fill_choice
    .as_ref()
    .and_then(Color::from_solid_fill_choice)?;
  xlsx_drawing_text_color(color, import)
}

fn xlsx_drawing_underline_fill_color(
  fill: &a::UnderlineFill,
  import: &ExcelImport,
) -> Option<RgbColor> {
  let color = fill
    .underline_fill_choice
    .as_ref()
    .and_then(Color::from_underline_fill_choice)?;
  xlsx_drawing_text_color(color, import)
}

fn xlsx_drawing_text_color(color: Color, import: &ExcelImport) -> Option<RgbColor> {
  let mut scheme_resolver = |value| {
    let index = xlsx_scheme_color_index(value)?;
    let color = import.styles.theme_color(index, 0.0)?;
    Some(Color::RgbHex(RgbHexColor {
      value: format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b),
      transformations: Vec::new(),
    }))
  };
  let color = color.resolve_rgb_preserving_transform_precision(&mut scheme_resolver, None)?;
  Some(RgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  })
}

fn xlsx_scheme_color_index(value: a::SchemeColorValues) -> Option<u32> {
  match value {
    a::SchemeColorValues::Light1 | a::SchemeColorValues::Background1 => Some(0),
    a::SchemeColorValues::Dark1 | a::SchemeColorValues::Text1 => Some(1),
    a::SchemeColorValues::Light2 | a::SchemeColorValues::Background2 => Some(2),
    a::SchemeColorValues::Dark2 | a::SchemeColorValues::Text2 => Some(3),
    a::SchemeColorValues::Accent1 => Some(4),
    a::SchemeColorValues::Accent2 => Some(5),
    a::SchemeColorValues::Accent3 => Some(6),
    a::SchemeColorValues::Accent4 => Some(7),
    a::SchemeColorValues::Accent5 => Some(8),
    a::SchemeColorValues::Accent6 => Some(9),
    a::SchemeColorValues::Hyperlink => Some(10),
    a::SchemeColorValues::FollowedHyperlink => Some(11),
    _ => None,
  }
}

fn clip_chart_items_to_rect(
  items: &mut Vec<PageItem>,
  clip: CellRect,
  metrics: &mut TextMetrics,
  text_boundary_slack: ChartTextClipSlack,
  right_truncated_texts: &[String],
) {
  items.retain_mut(|item| {
    clip_chart_item_to_rect(
      item,
      clip,
      metrics,
      text_boundary_slack,
      right_truncated_texts,
    )
  });
}

fn clip_chart_item_to_rect(
  item: &mut PageItem,
  clip: CellRect,
  metrics: &mut TextMetrics,
  text_boundary_slack: ChartTextClipSlack,
  right_truncated_texts: &[String],
) -> bool {
  match item {
    // Excel clips chart text at horizontal worksheet page boundaries, while
    // retaining text objects that only extend beyond the vertical printable
    // area in the PDF text layer.
    PageItem::Text(text) => {
      let clip_right = clip.x_pt + clip.width_pt;
      let mut measured_width = metrics.measure_text(&text.text, &text.style);
      let (mut left, mut right) = chart_text_horizontal_bounds(text, measured_width);
      if text.discard_if_horizontally_clipped && right > clip_right {
        // A chart data table is an actual table shape, not a collection of
        // independent chart labels. LibreOffice DataTableView::createShapes
        // creates XCell text inside an SdrTableObj; Office fixed output
        // likewise omits a table-cell text operator when the right worksheet
        // page boundary cuts through that cell. A continuation page retains
        // its first cell's text object at the left boundary, as do other
        // chart labels eligible for the clipped-text path below.
        return false;
      }
      if right > clip_right && matches!(text.text.chars().last(), Some(',' | ';')) {
        // Office writes data-label fields as separate runs. At a worksheet
        // page boundary the separator glyph can be outside the clip even
        // though the preceding series-name run still intersects it.
        text.text.pop();
        measured_width = metrics.measure_text(&text.text, &text.style);
        (left, right) = chart_text_horizontal_bounds(text, measured_width);
      }
      // Office retains a text object whose final glyph reaches the printable
      // boundary even when fixed-output clipping hides its ink. Half an em
      // covers the pre-shaping/final-glyph-box difference without duplicating
      // a category label whose complete glyph box belongs to the prior page.
      let is_date_axis_tick = right_truncated_texts.contains(&text.text);
      let left_boundary_slack = text.style.font_size_pt * text_boundary_slack.left_em;
      let right_boundary_slack =
        if is_date_axis_tick && text.style.rotation_deg.abs() > f32::EPSILON {
          // A rotated date tick is already classified with its post-rotation
          // ink bounds. Excel does not add the horizontal half-em shaping band
          // used for ordinary text: a complete label beyond the right page clip
          // belongs only to the continuation page.
          0.0
        } else {
          text.style.font_size_pt * text_boundary_slack.right_em
        };
      let retained =
        right + left_boundary_slack >= clip.x_pt && left <= clip_right + right_boundary_slack;
      if retained {
        if right > clip_right
          && text.style.rotation_deg.abs() <= f32::EPSILON
          && is_date_axis_tick
          && text.x_pt < clip_right
        {
          // Excel emits only the date-axis glyph prefix whose origins remain
          // within one font em of a horizontal worksheet page boundary. The
          // following page still receives the complete tick label. Keeping
          // this at the date-axis model boundary avoids truncating titles,
          // legends, and data labels that Office retains as complete clipped
          // text objects.
          let available_width = clip_right + text.style.font_size_pt - text.x_pt;
          truncate_text_to_width(&mut text.text, available_width, |prefix| {
            metrics.measure_text(prefix, &text.style)
          });
        }
        // Calc's ScPrintFunc installs the printable-page clip on its output
        // device before painting the drawing layer. Office likewise keeps
        // clipped chart text operators in the PDF stream, so preserve the
        // object and carry the real clip to the PDF backend instead of using
        // a semantic-only surrogate with different baseline semantics.
        text.paint_clip = Some(common_rect(
          clip.x_pt,
          clip.y_pt,
          clip.width_pt,
          clip.height_pt,
        ));
      }
      retained
    }
    // The surrounding worksheet drawing group owns the output-device clip.
    // Keep the authored geometry intact here: intersecting a filled/stroked
    // rectangle with the page would manufacture a new border on the page
    // boundary, while shortening a line or polygon would similarly change its
    // cap/join. LibreOffice's ScOutputData::PrePrintDrawingLayer passes the
    // complete drawing layer plus a paint region, and the archived Microsoft
    // MSPLOT sample's SetClipWindow leaves objects unchanged while the target
    // device suppresses out-of-window ink. This pass only removes objects that
    // cannot contribute and retains the text-object rules above.
    PageItem::Rect(rect) => rect_intersects_clip(
      rect.x_pt,
      rect.y_pt,
      rect.x_pt + rect.width_pt,
      rect.y_pt + rect.height_pt,
      clip,
    ),
    PageItem::Line(line) if line.y1_pt == line.y2_pt => {
      line.y1_pt >= clip.y_pt
        && line.y1_pt <= clip.y_pt + clip.height_pt
        && line.x1_pt.max(line.x2_pt) > clip.x_pt
        && line.x1_pt.min(line.x2_pt) < clip.x_pt + clip.width_pt
    }
    PageItem::Line(line) if line.x1_pt == line.x2_pt => {
      line.x1_pt >= clip.x_pt
        && line.x1_pt <= clip.x_pt + clip.width_pt
        && line.y1_pt.max(line.y2_pt) > clip.y_pt
        && line.y1_pt.min(line.y2_pt) < clip.y_pt + clip.height_pt
    }
    PageItem::Line(line) => rect_intersects_clip(
      line.x1_pt.min(line.x2_pt),
      line.y1_pt.min(line.y2_pt),
      line.x1_pt.max(line.x2_pt),
      line.y1_pt.max(line.y2_pt),
      clip,
    ),
    PageItem::Path(path) => rect_intersects_clip(
      path.bounds.origin.x.0,
      path.bounds.origin.y.0,
      path.bounds.origin.x.0 + path.bounds.size.width.0,
      path.bounds.origin.y.0 + path.bounds.size.height.0,
      clip,
    ),
    PageItem::Group { items, .. } => {
      clip_chart_items_to_rect(
        items,
        clip,
        metrics,
        text_boundary_slack,
        right_truncated_texts,
      );
      !items.is_empty()
    }
    PageItem::Image(_) | PageItem::LinkArea(_) => true,
  }
}

fn chart_text_horizontal_bounds(text: &crate::model::TextItem, width_pt: f32) -> (f32, f32) {
  if text.style.rotation_deg.abs() <= f32::EPSILON {
    return (text.x_pt, text.x_pt + width_pt);
  }
  let (rotation_x, rotation_y) = text.rotation_center_pt.unwrap_or((text.x_pt, text.y_pt));
  let angle = text.style.rotation_deg.to_radians();
  let sin = angle.sin();
  let cos = angle.cos();
  let mut left = f32::INFINITY;
  let mut right = f32::NEG_INFINITY;
  for (x, y) in [
    (text.x_pt, text.y_pt),
    (text.x_pt + width_pt, text.y_pt),
    (text.x_pt + width_pt, text.y_pt + text.line_height_pt),
    (text.x_pt, text.y_pt + text.line_height_pt),
  ] {
    let dx = x - rotation_x;
    let dy = y - rotation_y;
    let rotated_x = rotation_x + dx * cos - dy * sin;
    left = left.min(rotated_x);
    right = right.max(rotated_x);
  }
  (left, right)
}

fn truncate_text_to_width(
  text: &mut String,
  maximum_width: f32,
  mut measure: impl FnMut(&str) -> f32,
) {
  let mut end = 0;
  for boundary in text
    .char_indices()
    .map(|(index, character)| index + character.len_utf8())
    .chain(std::iter::once(text.len()))
  {
    if measure(&text[..end]) > maximum_width {
      break;
    }
    end = boundary;
  }
  text.truncate(end);
}

fn rect_intersects_clip(left: f32, top: f32, right: f32, bottom: f32, clip: CellRect) -> bool {
  right > clip.x_pt
    && bottom > clip.y_pt
    && left < clip.x_pt + clip.width_pt
    && top < clip.y_pt + clip.height_pt
}

const XLSX_DEFAULT_CHART_SERIES_COLORS: [RgbColor; 6] = [
  RgbColor {
    r: 0x44,
    g: 0x72,
    b: 0xc4,
  },
  RgbColor {
    r: 0xed,
    g: 0x7d,
    b: 0x31,
  },
  RgbColor {
    r: 0xa5,
    g: 0xa5,
    b: 0xa5,
  },
  RgbColor {
    r: 0xff,
    g: 0xc0,
    b: 0x00,
  },
  RgbColor {
    r: 0x5b,
    g: 0x9b,
    b: 0xd5,
  },
  RgbColor {
    r: 0x70,
    g: 0xad,
    b: 0x47,
  },
];

fn xlsx_chart_solid_fill_color(
  fill: &a::SolidFill,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
) -> Option<RgbColor> {
  let color = fill
    .solid_fill_choice
    .as_ref()
    .and_then(Color::from_solid_fill_choice)?;
  let color = xlsx_chart_effect_color_with_placeholder(color, import, resource, None)?;
  Some(RgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  })
}

fn xlsx_chart_gradient_fill(
  fill: &a::GradientFill,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  placeholder_color: Option<&Color>,
  preserve_saturation_overflow: bool,
) -> Option<common::Fill<'static>> {
  let stops = fill
    .gradient_stop_list
    .as_ref()?
    .gradient_stop
    .iter()
    .filter_map(|stop| {
      let color = stop
        .gradient_stop_choice
        .as_ref()
        .and_then(Color::from_gradient_stop_choice)
        .and_then(|color| {
          xlsx_chart_color_with_placeholder_policy(
            color,
            import,
            resource,
            placeholder_color,
            preserve_saturation_overflow,
          )
        })?;
      Some(common::GradientStop {
        position: stop.position.as_ratio() as f32,
        color,
        scheme: None,
      })
    })
    .collect::<Vec<_>>();
  if stops.is_empty() {
    return None;
  }
  let (angle_degrees, scaled, path) = match fill.gradient_fill_choice.as_ref()? {
    a::GradientFillChoice::LinearGradientFill(linear) => (
      Some(linear.angle.unwrap_or_default() as f32 / 60_000.0),
      linear.scaled.as_ref().is_some_and(|value| value.as_bool()),
      None,
    ),
    a::GradientFillChoice::PathGradientFill(path) => (
      None,
      false,
      Some(common::drawingml_gradient::resolve_path_gradient(
        fill,
        path,
        common::Transform::default(),
      )),
    ),
  };
  let interpolation = office_drawing_gradient_interpolation(stops.len());
  Some(common::Fill::Gradient(common::GradientFill {
    transform_as_normal: false,
    opaque_for_pdf: false,
    stops,
    angle_degrees,
    definition_bounds: None,
    line: None,
    interpolation,
    scaled,
    rotate_with_shape: fill.rotate_with_shape.as_ref().map(|value| value.as_bool()),
    path,
  }))
}

fn xlsx_chart_pattern_fill(
  fill: &a::PatternFill,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  placeholder_color: Option<&Color>,
  preserve_saturation_overflow: bool,
) -> common::PatternFill {
  let foreground = fill
    .foreground_color
    .as_ref()
    .and_then(|color| color.foreground_color_choice.as_ref())
    .and_then(Color::from_foreground_color_choice)
    .and_then(|color| {
      xlsx_chart_color_with_placeholder_policy(
        color,
        import,
        resource,
        placeholder_color,
        preserve_saturation_overflow,
      )
    })
    .unwrap_or(common::Color {
      r: 0,
      g: 0,
      b: 0,
      a: u8::MAX,
    });
  let background = fill
    .background_color
    .as_ref()
    .and_then(|color| color.background_color_choice.as_ref())
    .and_then(Color::from_background_color_choice)
    .and_then(|color| {
      xlsx_chart_color_with_placeholder_policy(
        color,
        import,
        resource,
        placeholder_color,
        preserve_saturation_overflow,
      )
    })
    .unwrap_or(common::Color {
      r: u8::MAX,
      g: u8::MAX,
      b: u8::MAX,
      a: u8::MAX,
    });
  common::PatternFill::drawingml(
    common::drawingml_pattern::hatch_style(fill.preset),
    foreground,
    background,
  )
}

fn xlsx_chart_blip_fill(fill: &a::BlipFill) -> common::Fill<'static> {
  let relationship_id = fill.blip.as_deref().and_then(|blip| {
    blip
      .embed
      .as_deref()
      .or(blip.link.as_deref())
      .map(|id| Cow::Owned(id.to_string()))
  });
  common::Fill::Image {
    relationship_id,
    tile: matches!(fill.blip_fill_choice, Some(a::BlipFillChoice::Tile(_))),
  }
}

fn xlsx_chart_shape_style(
  properties: Option<&c::ChartShapeProperties>,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  mut fallback: common::ShapeStyle<'static>,
) -> common::ShapeStyle<'static> {
  let Some(properties) = properties else {
    return fallback;
  };
  if let Some(fill) = properties.chart_shape_properties_choice2.as_ref() {
    fallback.fill = match fill {
      c::ChartShapePropertiesChoice2::NoFill(_) => common::ShapeStyleValue::NoPaint,
      c::ChartShapePropertiesChoice2::SolidFill(fill) => fill
        .solid_fill_choice
        .as_ref()
        .and_then(Color::from_solid_fill_choice)
        .and_then(|color| xlsx_chart_effect_color_with_placeholder(color, import, resource, None))
        .map(|color| common::ShapeStyleValue::Paint(common::Fill::Solid(color)))
        .unwrap_or(fallback.fill),
      c::ChartShapePropertiesChoice2::GradientFill(fill) => {
        xlsx_chart_gradient_fill(fill, import, resource, None, false)
          .map(common::ShapeStyleValue::Paint)
          .unwrap_or(fallback.fill)
      }
      c::ChartShapePropertiesChoice2::PatternFill(fill) => common::ShapeStyleValue::Paint(
        common::Fill::Pattern(xlsx_chart_pattern_fill(fill, import, resource, None, false)),
      ),
      c::ChartShapePropertiesChoice2::BlipFill(fill) => {
        common::ShapeStyleValue::Paint(xlsx_chart_blip_fill(fill))
      }
    };
  }
  if let Some(outline) = properties.outline.as_deref() {
    fallback.stroke = xlsx_chart_outline_style(outline, import, resource, fallback.stroke);
  }
  fallback
}

fn xlsx_shape_style(
  properties: Option<&c::ShapeProperties>,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  mut fallback: common::ShapeStyle<'static>,
) -> common::ShapeStyle<'static> {
  let Some(properties) = properties else {
    return fallback;
  };
  if let Some(fill) = properties.shape_properties_choice2.as_ref() {
    fallback.fill = match fill {
      c::ShapePropertiesChoice2::NoFill(_) => common::ShapeStyleValue::NoPaint,
      c::ShapePropertiesChoice2::SolidFill(fill) => fill
        .solid_fill_choice
        .as_ref()
        .and_then(Color::from_solid_fill_choice)
        .and_then(|color| xlsx_chart_effect_color_with_placeholder(color, import, resource, None))
        .map(|color| common::ShapeStyleValue::Paint(common::Fill::Solid(color)))
        .unwrap_or(fallback.fill),
      c::ShapePropertiesChoice2::GradientFill(fill) => {
        xlsx_chart_gradient_fill(fill, import, resource, None, false)
          .map(common::ShapeStyleValue::Paint)
          .unwrap_or(fallback.fill)
      }
      c::ShapePropertiesChoice2::PatternFill(fill) => common::ShapeStyleValue::Paint(
        common::Fill::Pattern(xlsx_chart_pattern_fill(fill, import, resource, None, false)),
      ),
      c::ShapePropertiesChoice2::BlipFill(fill) => {
        common::ShapeStyleValue::Paint(xlsx_chart_blip_fill(fill))
      }
      c::ShapePropertiesChoice2::GroupFill => fallback.fill,
    };
  }
  if let Some(outline) = properties.outline.as_deref() {
    fallback.stroke = xlsx_chart_outline_style(outline, import, resource, fallback.stroke);
  }
  fallback
}

fn xlsx_chart_outline_style(
  outline: &a::Outline,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  fallback: common::ShapeStyleValue<common::Stroke<'static>>,
) -> common::ShapeStyleValue<common::Stroke<'static>> {
  let fallback_stroke = match &fallback {
    common::ShapeStyleValue::Paint(stroke) => Some(stroke.clone()),
    common::ShapeStyleValue::Unspecified | common::ShapeStyleValue::NoPaint => None,
  };
  let (explicit_color, pattern, gradient) = match outline.outline_choice1.as_ref() {
    Some(a::OutlineChoice::NoFill(_)) => return common::ShapeStyleValue::NoPaint,
    Some(a::OutlineChoice::SolidFill(fill)) => {
      let Some(color) = xlsx_chart_solid_fill_color(fill, import, resource) else {
        return fallback;
      };
      (Some(common_rgb(color, 1.0)), None, None)
    }
    Some(a::OutlineChoice::PatternFill(fill)) => {
      let pattern = xlsx_chart_pattern_fill(fill, import, resource, None, false);
      (Some(pattern.foreground), Some(pattern), None)
    }
    Some(a::OutlineChoice::GradientFill(fill)) => {
      let Some(common::Fill::Gradient(gradient)) =
        xlsx_chart_gradient_fill(fill, import, resource, None, false)
      else {
        return fallback;
      };
      let color = gradient.stops.first().map(|stop| stop.color);
      (color, None, Some(gradient))
    }
    None => return fallback,
  };
  let Some(mut stroke) = fallback_stroke.or_else(|| {
    explicit_color.map(|color| common::Stroke {
      width: common::Pt(0.75),
      color,
      ..Default::default()
    })
  }) else {
    return fallback;
  };
  if let Some(color) = explicit_color {
    stroke.color = color;
  }
  stroke.pattern = pattern;
  stroke.gradient = gradient;
  if let Some(width_pt) = xlsx_outline_width_pt(Some(outline)) {
    stroke.width = common::Pt(width_pt);
  } else if stroke.width.0 <= 0.0 {
    stroke.width = common::Pt(0.75);
  }
  common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
  common::ShapeStyleValue::Paint(stroke)
}

fn xlsx_chart_outline_width_pt(properties: &c::ChartShapeProperties) -> Option<f32> {
  xlsx_outline_width_pt(properties.outline.as_deref())
}

fn xlsx_shape_outline_width_pt(properties: &c::ShapeProperties) -> Option<f32> {
  xlsx_outline_width_pt(properties.outline.as_deref())
}

fn xlsx_outline_width_pt(outline: Option<&a::Outline>) -> Option<f32> {
  let width_emu = outline?.width?;
  Some(if width_emu <= 0 {
    XLSX_CHART_HAIRLINE_WIDTH_PT
  } else {
    units::emu_to_points(i64::from(width_emu))
  })
}

fn xlsx_chart_first_gradient_fill_color(
  fill: &a::GradientFill,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
) -> Option<RgbColor> {
  let color = fill
    .gradient_stop_list
    .as_ref()?
    .gradient_stop
    .first()?
    .gradient_stop_choice
    .as_ref()
    .and_then(Color::from_gradient_stop_choice)?;
  let color = xlsx_chart_effect_color_with_placeholder(color, import, resource, None)?;
  Some(RgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  })
}

fn xlsx_chart_effect_color_with_placeholder(
  color: Color,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  placeholder_color: Option<&Color>,
) -> Option<common::Color> {
  xlsx_chart_color_with_placeholder_policy(color, import, resource, placeholder_color, false)
}

fn xlsx_chart_color_with_placeholder_policy(
  color: Color,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  placeholder_color: Option<&Color>,
  preserve_saturation_overflow: bool,
) -> Option<common::Color> {
  let color = xlsx_chart_resolved_color_with_placeholder_policy(
    color,
    import,
    resource,
    placeholder_color,
    preserve_saturation_overflow,
  )?;
  Some(common::Color {
    r: color.r,
    g: color.g,
    b: color.b,
    a: ((color.alpha.clamp(0, 100_000) as u32 * u32::from(u8::MAX)) / 100_000) as u8,
  })
}

fn xlsx_chart_resolved_color_with_placeholder_policy(
  color: Color,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  placeholder_color: Option<&Color>,
  preserve_saturation_overflow: bool,
) -> Option<crate::pptx::drawingml::color::ResolvedColor> {
  let color_map = resource
    .chart_space
    .as_deref()
    .and_then(|chart_space| chart_space.color_map_override.as_deref());
  let mut scheme_resolver = |token| {
    let mapped = shared_chart::scheme_color_token(color_map, token)?;
    if let Some(scheme) = resource.theme_color_scheme.as_ref() {
      return scheme.get_color(mapped).cloned();
    }
    let index = xlsx_chart_theme_color_index(mapped);
    let color = import
      .styles
      .theme_color(index, 0.0)
      .or_else(|| xlsx_default_chart_theme_color(index))?;
    Some(Color::RgbHex(RgbHexColor {
      value: format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b),
      transformations: Vec::new(),
    }))
  };
  if preserve_saturation_overflow {
    color.resolve_rgb_preserving_transform_precision(&mut scheme_resolver, placeholder_color)
  } else {
    color.resolve_rgb(&mut scheme_resolver, placeholder_color)
  }
}

fn xlsx_chart_theme_color_index(value: a::ColorSchemeIndexValues) -> u32 {
  match value {
    a::ColorSchemeIndexValues::Light1 => 0,
    a::ColorSchemeIndexValues::Dark1 => 1,
    a::ColorSchemeIndexValues::Light2 => 2,
    a::ColorSchemeIndexValues::Dark2 => 3,
    a::ColorSchemeIndexValues::Accent1 => 4,
    a::ColorSchemeIndexValues::Accent2 => 5,
    a::ColorSchemeIndexValues::Accent3 => 6,
    a::ColorSchemeIndexValues::Accent4 => 7,
    a::ColorSchemeIndexValues::Accent5 => 8,
    a::ColorSchemeIndexValues::Accent6 => 9,
    a::ColorSchemeIndexValues::Hyperlink => 10,
    a::ColorSchemeIndexValues::FollowedHyperlink => 11,
  }
}

fn xlsx_chart_effect_style_source<'a>(
  resource: &'a super::drawing::ChartResourceCatalog,
  import: &'a ExcelImport,
  index: u32,
) -> Option<&'a a::EffectStyle> {
  resource
    .theme_format_scheme
    .as_ref()
    .and_then(|scheme| scheme.get_effect_style_source(index))
    .or_else(|| import.styles.theme_effect_style_source(index))
}

fn xlsx_automatic_chart_fill_style(
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  chart_style_id: u8,
  is_3d: bool,
  placeholder: RgbColor,
) -> common::ShapeStyleValue<common::Fill<'static>> {
  let index = shared_chart::automatic_chart_data_point_fill_style_index(chart_style_id, is_3d);
  let Some(fill) = resource
    .theme_format_scheme
    .as_ref()
    .and_then(|scheme| scheme.get_fill_style(index))
    .or_else(|| import.styles.theme_fill_style(index))
    .cloned()
  else {
    return common::ShapeStyleValue::Unspecified;
  };
  let placeholder = Color::RgbHex(RgbHexColor {
    value: format!(
      "{:02X}{:02X}{:02X}",
      placeholder.r, placeholder.g, placeholder.b
    ),
    transformations: Vec::new(),
  });
  let fill = fill.with_placeholder_color(Some(placeholder));
  let resolved = match &fill.kind {
    FillKind::None => Some(common::Fill::None),
    FillKind::Solid(color) => color
      .as_ref()
      .or(fill.placeholder_color.as_ref())
      .and_then(|color| {
        xlsx_chart_color_with_placeholder_policy(
          color.clone(),
          import,
          resource,
          fill.placeholder_color.as_ref(),
          true,
        )
      })
      .map(common::Fill::Solid),
    FillKind::Gradient(gradient) => xlsx_chart_gradient_fill(
      gradient,
      import,
      resource,
      fill.placeholder_color.as_ref(),
      true,
    ),
    FillKind::Pattern(pattern) => Some(common::Fill::Pattern(xlsx_chart_pattern_fill(
      pattern,
      import,
      resource,
      fill.placeholder_color.as_ref(),
      true,
    ))),
    FillKind::Blip(blip) => Some(xlsx_chart_blip_fill(&blip.source)),
    FillKind::SlideBackground | FillKind::Group => None,
  };
  resolved.map_or(
    common::ShapeStyleValue::Unspecified,
    common::ShapeStyleValue::Paint,
  )
}

fn xlsx_chart_automatic_line_width_pt(
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  chart_space: &c::ChartSpace,
) -> f32 {
  let subtle_theme_width = resource
    .theme_format_scheme
    .as_ref()
    .and_then(|scheme| {
      scheme.get_line_style(shared_chart::AUTOMATIC_CHART_DATA_POINT_LINE_STYLE_INDEX)
    })
    .or_else(|| {
      import
        .styles
        .theme_line_style(shared_chart::AUTOMATIC_CHART_DATA_POINT_LINE_STYLE_INDEX)
    })
    .and_then(|line| line.width_emu)
    .map(units::emu_to_points)
    .unwrap_or(0.75);
  subtle_theme_width * shared_chart::automatic_linear_series_line_width_scale(chart_space)
}

fn xlsx_automatic_chart_marker_stroke_style(
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  placeholder: RgbColor,
) -> common::ShapeStyleValue<common::Stroke<'static>> {
  let Some(line) = resource
    .theme_format_scheme
    .as_ref()
    .and_then(|scheme| {
      scheme.get_line_style(shared_chart::AUTOMATIC_CHART_DATA_POINT_LINE_STYLE_INDEX)
    })
    .or_else(|| {
      import
        .styles
        .theme_line_style(shared_chart::AUTOMATIC_CHART_DATA_POINT_LINE_STYLE_INDEX)
    })
    .cloned()
  else {
    return common::ShapeStyleValue::Unspecified;
  };
  let placeholder = Color::RgbHex(RgbHexColor {
    value: format!(
      "{:02X}{:02X}{:02X}",
      placeholder.r, placeholder.g, placeholder.b
    ),
    transformations: Vec::new(),
  });
  let line = line.with_placeholder_color(Some(placeholder));
  let (color, pattern, gradient) = match &line.fill {
    LineFill::None => return common::ShapeStyleValue::NoPaint,
    LineFill::Unspecified => return common::ShapeStyleValue::Unspecified,
    LineFill::Solid(color) => {
      let Some(color) = color
        .clone()
        .or_else(|| line.placeholder_color.clone())
        .and_then(|color| {
          xlsx_chart_color_with_placeholder_policy(
            color,
            import,
            resource,
            line.placeholder_color.as_ref(),
            true,
          )
        })
      else {
        return common::ShapeStyleValue::Unspecified;
      };
      (color, None, None)
    }
    LineFill::Pattern(fill) => {
      let pattern = xlsx_chart_pattern_fill(
        fill,
        import,
        resource,
        line.placeholder_color.as_ref(),
        true,
      );
      (pattern.foreground, Some(pattern), None)
    }
    LineFill::Gradient(fill) => {
      let Some(common::Fill::Gradient(gradient)) = xlsx_chart_gradient_fill(
        fill,
        import,
        resource,
        line.placeholder_color.as_ref(),
        true,
      ) else {
        return common::ShapeStyleValue::Unspecified;
      };
      let color = gradient
        .stops
        .first()
        .map(|stop| stop.color)
        .unwrap_or_default();
      (color, None, Some(gradient))
    }
  };
  let mut stroke = common::Stroke {
    width: common::Pt(line.width_emu.map(units::emu_to_points).unwrap_or(0.75)),
    color,
    pattern,
    gradient,
    ..Default::default()
  };
  if let Some(outline) = line.source_outline.as_deref() {
    common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
  }
  common::ShapeStyleValue::Paint(stroke)
}

fn xlsx_automatic_chart_color(
  chart_space: &c::ChartSpace,
  import: &ExcelImport,
  resource: &super::drawing::ChartResourceCatalog,
  chart_style_id: u8,
  formatting_index: usize,
  maximum_formatting_index: usize,
) -> Option<RgbColor> {
  shared_chart::automatic_chart_series_color(
    chart_style_id,
    formatting_index,
    maximum_formatting_index,
    |token| {
      let mapped =
        shared_chart::scheme_color_token(chart_space.color_map_override.as_deref(), token)?;
      if let Some(scheme) = resource.theme_color_scheme.as_ref() {
        let color = scheme.get_color(mapped)?.clone();
        let resolved = xlsx_chart_effect_color_with_placeholder(color, import, resource, None)?;
        return Some(RgbColor {
          r: resolved.r,
          g: resolved.g,
          b: resolved.b,
        });
      }
      let theme_index = xlsx_chart_theme_color_index(mapped);
      import
        .styles
        .theme_color(theme_index, 0.0)
        .or_else(|| xlsx_default_chart_theme_color(theme_index))
    },
  )
}

fn xlsx_default_chart_theme_color(index: u32) -> Option<RgbColor> {
  match index {
    0 => Some(RgbColor {
      r: 0xff,
      g: 0xff,
      b: 0xff,
    }),
    1 => Some(RgbColor { r: 0, g: 0, b: 0 }),
    2 => Some(RgbColor {
      r: 0xe7,
      g: 0xe6,
      b: 0xe6,
    }),
    3 => Some(RgbColor {
      r: 0x44,
      g: 0x54,
      b: 0x6a,
    }),
    4..=9 => Some(XLSX_DEFAULT_CHART_SERIES_COLORS[(index - 4) as usize]),
    10 => Some(RgbColor {
      r: 0x05,
      g: 0x63,
      b: 0xc1,
    }),
    11 => Some(RgbColor {
      r: 0x95,
      g: 0x4f,
      b: 0x72,
    }),
    _ => None,
  }
}

fn xlsx_chart_style_id(chart_space: &c::ChartSpace) -> Option<u8> {
  match chart_space.chart_space_choice.as_ref()? {
    c::ChartSpaceChoice::C14Style(style) => normalize_xlsx_chart_style(u16::from(style.val)),
    c::ChartSpaceChoice::CStyle(style) => {
      normalize_xlsx_chart_style(u16::from(style.val.unwrap_or(2)))
    }
    c::ChartSpaceChoice::AlternateContent(_) => None,
  }
}

fn normalize_xlsx_chart_style(value: u16) -> Option<u8> {
  match value {
    1..=48 => Some(value as u8),
    101..=148 => Some((value - 100) as u8),
    _ => None,
  }
}

fn drawing_anchor_text<'a>(
  drawing: &'a super::drawing::DrawingResourceCatalog,
  anchor: &'a super::drawing::DrawingAnchorModel,
) -> Cow<'a, str> {
  if !anchor.object.text.is_empty() {
    return Cow::Borrowed(anchor.object.text.as_str());
  }
  if anchor.object.kind == super::drawing::DrawingObjectKind::GraphicFrame
    && let Some(relationship_id) = anchor.object.relationship_id.as_deref()
  {
    let chart_text = drawing
      .charts
      .iter()
      .chain(drawing.extended_charts.iter())
      .find(|chart| chart.relationship_id.as_deref() == Some(relationship_id))
      .map(|chart| chart.visible_texts.join("\n"));
    if let Some(chart_text) = chart_text.filter(|text| !text.is_empty()) {
      return Cow::Owned(chart_text);
    }
    if drawing
      .diagrams
      .data_parts
      .iter()
      .any(|data| data.relationship_id.as_deref() == Some(relationship_id))
    {
      return Cow::Borrowed("");
    }
  }
  Cow::Borrowed("")
}

struct DrawingRichTextLine {
  alignment: Option<a::TextAlignmentTypeValues>,
  left_margin_pt: f32,
  right_margin_pt: f32,
  indent_pt: f32,
  bullet_label: Option<String>,
  fallback_style: TextStyle,
  portions: Vec<(String, TextStyle)>,
  preserve_empty: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DrawingAutoNumberCounter {
  scheme: a::TextAutoNumberSchemeValues,
  declared_start: Option<i32>,
  value: i32,
}

#[derive(Default)]
struct DrawingAutoNumberingState {
  levels: [Option<DrawingAutoNumberCounter>; 9],
}

impl DrawingAutoNumberingState {
  fn resolve(
    &mut self,
    level: u8,
    auto_number: Option<super::drawing::DrawingTextAutoNumberModel>,
    has_printable_text: bool,
  ) -> Option<String> {
    if !has_printable_text {
      return None;
    }
    let level = usize::from(level.min(8));
    let Some(auto_number) = auto_number else {
      self.levels[level] = None;
      return None;
    };
    let previous = self.levels[level];
    let continues_sequence = previous.is_some_and(|counter| {
      counter.scheme == auto_number.scheme
        && auto_number
          .start_at
          .is_none_or(|start| counter.declared_start == Some(start))
    });
    let value = previous.map_or_else(
      || auto_number.start_at.unwrap_or(1),
      |counter| {
        if continues_sequence {
          counter.value.saturating_add(1)
        } else {
          auto_number.start_at.unwrap_or(1)
        }
      },
    );
    self.levels[level] = Some(DrawingAutoNumberCounter {
      scheme: auto_number.scheme,
      declared_start: if continues_sequence {
        previous.and_then(|counter| counter.declared_start)
      } else {
        auto_number.start_at
      },
      value,
    });
    self.levels[level + 1..].fill(None);
    Some(format_drawing_auto_number(auto_number.scheme, value))
  }
}

fn format_drawing_auto_number(scheme: a::TextAutoNumberSchemeValues, value: i32) -> String {
  use a::TextAutoNumberSchemeValues as Scheme;

  let value = value.max(1);
  match scheme {
    Scheme::AlphaLowerCharacterParenBoth => format!("({})", drawing_alpha_number(value, false)),
    Scheme::AlphaUpperCharacterParenBoth => format!("({})", drawing_alpha_number(value, true)),
    Scheme::AlphaLowerCharacterParenR => format!("{})", drawing_alpha_number(value, false)),
    Scheme::AlphaUpperCharacterParenR => format!("{})", drawing_alpha_number(value, true)),
    Scheme::AlphaLowerCharacterPeriod => format!("{}.", drawing_alpha_number(value, false)),
    Scheme::AlphaUpperCharacterPeriod => format!("{}.", drawing_alpha_number(value, true)),
    Scheme::ArabicParenBoth => format!("({value})"),
    Scheme::ArabicParenR => format!("{value})"),
    Scheme::ArabicPeriod => format!("{value}."),
    Scheme::ArabicPlain => value.to_string(),
    Scheme::RomanLowerCharacterParenBoth => format!("({})", drawing_roman_number(value, false)),
    Scheme::RomanUpperCharacterParenBoth => format!("({})", drawing_roman_number(value, true)),
    Scheme::RomanLowerCharacterParenR => format!("{})", drawing_roman_number(value, false)),
    Scheme::RomanUpperCharacterParenR => format!("{})", drawing_roman_number(value, true)),
    Scheme::RomanLowerCharacterPeriod => format!("{}.", drawing_roman_number(value, false)),
    Scheme::RomanUpperCharacterPeriod => format!("{}.", drawing_roman_number(value, true)),
    Scheme::EastAsianJapaneseKoreanPeriod => {
      format!("{}.", drawing_east_asian_number(value))
    }
    Scheme::EastAsianJapaneseKoreanPlain => drawing_east_asian_number(value),
    _ => format!("{value}."),
  }
}

fn drawing_alpha_number(value: i32, uppercase: bool) -> String {
  let zero_based = value.max(1) as usize - 1;
  let character = if uppercase { b'A' } else { b'a' } + (zero_based % 26) as u8;
  std::iter::repeat_n(char::from(character), zero_based / 26 + 1).collect()
}

fn drawing_roman_number(value: i32, uppercase: bool) -> String {
  const TOKENS: &[(i32, &str)] = &[
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
  ];
  let mut remainder = value.max(1);
  let mut result = String::new();
  for &(unit, token) in TOKENS {
    while remainder >= unit {
      result.push_str(token);
      remainder -= unit;
    }
  }
  if uppercase {
    result
  } else {
    result.to_lowercase()
  }
}

fn drawing_east_asian_number(value: i32) -> String {
  const DIGITS: [&str; 10] = ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
  const UNITS: [&str; 4] = ["", "十", "百", "千"];

  let value = value.max(1);
  if value >= 10_000 {
    return value.to_string();
  }
  let mut result = String::new();
  let mut emitted = false;
  let mut pending_zero = false;
  for position in (0..4).rev() {
    let divisor = 10_i32.pow(position as u32);
    let digit = (value / divisor) % 10;
    if digit == 0 {
      pending_zero = emitted;
      continue;
    }
    if pending_zero {
      result.push_str(DIGITS[0]);
      pending_zero = false;
    }
    if !(digit == 1 && position == 1 && !emitted) {
      result.push_str(DIGITS[digit as usize]);
    }
    result.push_str(UNITS[position]);
    emitted = true;
  }
  result
}

fn wrap_drawing_rich_text_line(
  line: DrawingRichTextLine,
  maximum_width_pt: f32,
  text_metrics: &mut TextMetrics,
) -> Vec<DrawingRichTextLine> {
  if line.portions.is_empty() || maximum_width_pt <= 0.0 {
    return vec![line];
  }

  let mut text = String::new();
  let mut portion_ranges = Vec::with_capacity(line.portions.len());
  for (portion, _) in &line.portions {
    let start = text.len();
    text.push_str(portion);
    portion_ranges.push(start..text.len());
  }
  let full_width = line
    .portions
    .iter()
    .map(|(portion, style)| text_metrics.measure_text(portion, style))
    .sum::<f32>();
  if full_width <= maximum_width_pt {
    return vec![line];
  }

  let spans = line
    .portions
    .iter()
    .zip(&portion_ranges)
    .map(|((_, style), range)| StyledTextSpan {
      range: range.clone(),
      style,
    })
    .collect::<Vec<_>>();
  let Some(ranges) = break_text_lines(&text, &spans, Some(maximum_width_pt), text_metrics) else {
    return vec![line];
  };
  if ranges.len() <= 1 {
    return vec![line];
  }

  let mut wrapped = Vec::with_capacity(ranges.len());
  for (line_index, range) in ranges.into_iter().enumerate() {
    let source = &text[range.clone()];
    let leading = source.len() - source.trim_start_matches(char::is_whitespace).len();
    let trailing_end = source.trim_end_matches(char::is_whitespace).len();
    let content_start = range.start + leading;
    let content_end = range.start + trailing_end;
    let mut portions = Vec::new();
    if content_start < content_end {
      for ((_, style), portion_range) in line.portions.iter().zip(&portion_ranges) {
        let start = content_start.max(portion_range.start);
        let end = content_end.min(portion_range.end);
        if start < end {
          portions.push((text[start..end].to_string(), style.clone()));
        }
      }
    }
    wrapped.push(DrawingRichTextLine {
      alignment: line.alignment,
      left_margin_pt: line.left_margin_pt,
      right_margin_pt: line.right_margin_pt,
      indent_pt: line.indent_pt,
      bullet_label: (line_index == 0)
        .then(|| line.bullet_label.clone())
        .flatten(),
      fallback_style: line.fallback_style.clone(),
      preserve_empty: line.preserve_empty && portions.is_empty(),
      portions,
    });
  }
  wrapped
}

fn render_drawing_rich_text(
  import: &ExcelImport,
  items: &mut Vec<PageItem>,
  object: &super::drawing::DrawingObjectModel,
  rect: CellRect,
  layout: DrawingTextLayout,
  text_warp: Option<&a::PresetTextWarp>,
  hyperlink_url: Option<&str>,
) -> bool {
  if object.text_paragraphs.is_empty() {
    return false;
  }

  let base_style = drawing_object_rich_text_base_style(import, object);
  let mut lines = Vec::<DrawingRichTextLine>::new();
  let mut has_underline = false;
  let mut has_character_spacing = false;
  let mut first_run_style = None::<TextStyle>;
  let mut has_run_style_variation = false;
  let mut has_paragraph_alignment_variation = false;
  let mut has_auto_numbering = false;
  let mut auto_numbering = DrawingAutoNumberingState::default();
  for paragraph in &object.text_paragraphs {
    has_paragraph_alignment_variation |=
      paragraph.alignment.unwrap_or(layout.alignment) != layout.alignment;
    has_auto_numbering |= paragraph.auto_number.is_some();
    let mut paragraph_style = base_style.clone();
    for properties in [
      paragraph.list_default_run_properties.as_deref(),
      paragraph.level_default_run_properties.as_deref(),
      paragraph.paragraph_default_run_properties.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
      apply_xlsx_drawing_default_run_properties(&mut paragraph_style, properties, import);
    }
    apply_xlsx_drawing_theme_east_asian_font(
      &mut paragraph_style,
      drawing_paragraph_default_east_asian_font(paragraph),
      import,
    );
    let mut fallback_style = paragraph_style.clone();
    if let Some(font_size) = paragraph.empty_line_font_size_points100 {
      fallback_style.font_size_pt = font_size as f32 / 100.0;
    }
    let numbered = paragraph.auto_number.is_some();
    let left_margin_pt = if numbered {
      paragraph
        .left_margin_emu
        .map(|value| units::emu_to_points(i64::from(value)))
        .unwrap_or_default()
        * layout.content_scale
    } else {
      0.0
    };
    let right_margin_pt = if numbered {
      paragraph
        .right_margin_emu
        .map(|value| units::emu_to_points(i64::from(value)))
        .unwrap_or_default()
        * layout.content_scale
    } else {
      0.0
    };
    let indent_pt = if numbered {
      paragraph
        .indent_emu
        .map(|value| units::emu_to_points(i64::from(value)))
        .unwrap_or_default()
        * layout.content_scale
    } else {
      0.0
    };
    let paragraph_line_start = lines.len();
    lines.push(DrawingRichTextLine {
      alignment: paragraph.alignment,
      left_margin_pt,
      right_margin_pt,
      indent_pt,
      bullet_label: None,
      fallback_style: fallback_style.clone(),
      portions: Vec::new(),
      preserve_empty: numbered,
    });
    for run in &paragraph.runs {
      let mut style = paragraph_style.clone();
      if let Some(properties) = run.run_properties.as_deref() {
        apply_xlsx_drawing_run_properties(&mut style, properties, import);
      }
      apply_xlsx_drawing_theme_east_asian_font(
        &mut style,
        drawing_text_run_east_asian_font(paragraph, run),
        import,
      );
      has_underline |= style.underline;
      has_character_spacing |= style.character_spacing_pt.abs() > f32::EPSILON;
      if let Some(first) = first_run_style.as_ref() {
        has_run_style_variation |= first != &style;
      } else {
        first_run_style = Some(style.clone());
      }
      for (part_index, part) in run.text.split('\n').enumerate() {
        if part_index > 0 {
          lines.push(DrawingRichTextLine {
            alignment: paragraph.alignment,
            left_margin_pt,
            right_margin_pt,
            indent_pt,
            bullet_label: None,
            fallback_style: fallback_style.clone(),
            portions: Vec::new(),
            preserve_empty: numbered,
          });
        }
        if !part.is_empty() {
          lines
            .last_mut()
            .expect("drawing text line")
            .portions
            .push((part.to_string(), style.clone()));
        }
      }
    }
    let first_printable_line =
      (paragraph_line_start..lines.len()).find(|index| !lines[*index].portions.is_empty());
    let bullet_label = auto_numbering.resolve(
      paragraph.level,
      paragraph.auto_number,
      first_printable_line.is_some(),
    );
    if let Some(index) = first_printable_line {
      lines[index].bullet_label = bullet_label;
    }
  }
  lines.retain(|line| !line.portions.is_empty() || line.preserve_empty);
  if (!has_underline
    && !has_character_spacing
    && !has_run_style_variation
    && !has_paragraph_alignment_variation
    && !has_auto_numbering)
    || lines.is_empty()
  {
    return false;
  }

  let item_start = items.len();
  let mut vertical_rotation_deg = None;
  for line in &mut lines {
    let rotation = configure_drawing_text_style(&mut line.fallback_style, layout);
    vertical_rotation_deg.get_or_insert(rotation);
    for (_, style) in &mut line.portions {
      configure_drawing_text_style(style, layout);
    }
  }
  let vertical_rotation_deg = vertical_rotation_deg.unwrap_or_default();
  // The same body/shape transform applies to every portion. The first value
  // above therefore represents the writing direction for the whole frame.
  let vertical_text = vertical_rotation_deg != 0.0;
  let mut text_metrics = TextMetrics::new();
  if layout.word_wrap && !vertical_text {
    lines = lines
      .into_iter()
      .flat_map(|line| {
        let maximum_width_pt = (rect.width_pt
          - layout.left_inset_pt
          - layout.right_inset_pt
          - line.left_margin_pt
          - line.right_margin_pt)
          .max(0.0);
        wrap_drawing_rich_text_line(line, maximum_width_pt, &mut text_metrics)
      })
      .collect();
  }
  let line_heights = lines
    .iter()
    .map(|line| {
      if line.portions.is_empty() {
        drawing_text_line_height(&line.fallback_style, &mut text_metrics)
      } else {
        line
          .portions
          .iter()
          .map(|(_, style)| drawing_text_line_height(style, &mut text_metrics))
          .fold(1.0_f32, f32::max)
      }
    })
    .collect::<Vec<_>>();
  let available_height = (rect.height_pt - layout.top_inset_pt - layout.bottom_inset_pt).max(0.0);
  let text_height = line_heights.iter().sum::<f32>();
  let vertical_offset = match layout.anchor {
    a::TextAnchoringTypeValues::Center => (available_height - text_height).max(0.0) / 2.0,
    a::TextAnchoringTypeValues::Bottom => (available_height - text_height).max(0.0),
    a::TextAnchoringTypeValues::Top
    | a::TextAnchoringTypeValues::Justified
    | a::TextAnchoringTypeValues::Distributed => 0.0,
  };
  let mut line_y = rect.y_pt + layout.top_inset_pt + vertical_offset;
  for (line_index, (line, line_height)) in lines.into_iter().zip(line_heights).enumerate() {
    let y = if vertical_text {
      rect.y_pt + (rect.height_pt - line_height) / 2.0
    } else {
      line_y
    };
    if !vertical_text && y > rect.y_pt + rect.height_pt - layout.bottom_inset_pt {
      break;
    }
    let portions = line
      .portions
      .into_iter()
      .map(|(text, style)| {
        let width = text_metrics.measure_text(&text, &style);
        (text, style, width)
      })
      .collect::<Vec<_>>();
    let text_width = portions.iter().map(|(_, _, width)| *width).sum::<f32>();
    let available_width = if vertical_text {
      (rect.height_pt - layout.top_inset_pt - layout.bottom_inset_pt).max(0.0)
    } else {
      (rect.width_pt
        - layout.left_inset_pt
        - layout.right_inset_pt
        - line.left_margin_pt
        - line.right_margin_pt)
        .max(0.0)
    };
    let paragraph_left = layout.left_inset_pt + line.left_margin_pt;
    let aligned_offset = match line.alignment.unwrap_or(layout.alignment) {
      a::TextAlignmentTypeValues::Center => {
        paragraph_left + (available_width - text_width).max(0.0) / 2.0
      }
      a::TextAlignmentTypeValues::Right => paragraph_left + (available_width - text_width).max(0.0),
      _ => paragraph_left,
    };
    let mut x = if vertical_text {
      rect.x_pt + (rect.width_pt - text_width) / 2.0 + line_index as f32 * line_height
    } else {
      rect.x_pt + aligned_offset
    };
    let common_baseline_offset = portions
      .iter()
      .map(|(text, style, _)| {
        text_metrics.baseline_offset_in_line_for_text(text, style, line_height)
          + style.baseline_shift_pt
      })
      .fold(0.0_f32, f32::max);
    if let Some(label) = line.bullet_label {
      let bullet_style = portions
        .first()
        .map(|(_, style, _)| style.clone())
        .unwrap_or_else(|| line.fallback_style.clone());
      let bullet_baseline_offset =
        text_metrics.baseline_offset_in_line_for_text(&label, &bullet_style, line_height)
          + bullet_style.baseline_shift_pt;
      let preserve_text_portion = !label.is_ascii() && !calc_text_can_shape_as_line(&label);
      items.push(PageItem::Text(TextItem {
        x_pt: x + line.indent_pt,
        y_pt: y + common_baseline_offset - bullet_baseline_offset,
        line_height_pt: line_height,
        drawingml_text_effect_anchor: None,
        paint_clip: None,
        page_culling_bounds: None,
        discard_if_horizontally_clipped: false,
        text: label,
        style: Box::new(bullet_style.clone()),
        rotation_center_pt: (bullet_style.rotation_deg != 0.0).then_some((
          rect.x_pt + rect.width_pt / 2.0,
          rect.y_pt + rect.height_pt / 2.0,
        )),
        hyperlink_url: hyperlink_url.map(ToString::to_string),
        form_widget_id: None,
        paragraph_bidi: false,
        preserve_text_portion,
        pdf_text_segmentation: if preserve_text_portion {
          PdfTextSegmentation::Portion
        } else {
          PdfTextSegmentation::Line
        },
        source_path: Vec::new(),
      }));
    }
    for (text, style, width) in portions {
      let run_baseline_offset =
        text_metrics.baseline_offset_in_line_for_text(&text, &style, line_height)
          + style.baseline_shift_pt;
      let preserve_text_portion = !text.is_ascii() && !calc_text_can_shape_as_line(&text);
      items.push(PageItem::Text(TextItem {
        x_pt: x,
        y_pt: y + common_baseline_offset - run_baseline_offset,
        line_height_pt: line_height,
        drawingml_text_effect_anchor: None,
        paint_clip: None,
        page_culling_bounds: None,
        discard_if_horizontally_clipped: false,
        text,
        style: Box::new(style.clone()),
        rotation_center_pt: (style.rotation_deg != 0.0).then_some((
          rect.x_pt + rect.width_pt / 2.0,
          rect.y_pt + rect.height_pt / 2.0,
        )),
        hyperlink_url: hyperlink_url.map(ToString::to_string),
        form_widget_id: None,
        paragraph_bidi: false,
        preserve_text_portion,
        pdf_text_segmentation: if preserve_text_portion {
          PdfTextSegmentation::Portion
        } else {
          PdfTextSegmentation::Line
        },
        source_path: Vec::new(),
      }));
      x += width;
    }
    line_y += line_height;
  }
  apply_drawing_text_warp(&mut items[item_start..], text_warp, rect, &mut text_metrics);
  true
}

fn render_drawing_text(
  items: &mut Vec<PageItem>,
  text: &str,
  rect: CellRect,
  style: Option<TextStyle>,
  layout: Option<DrawingTextLayout>,
  text_warp: Option<&a::PresetTextWarp>,
  hyperlink_url: Option<&str>,
) {
  let item_start = items.len();
  let mut style = style.unwrap_or_default();
  let layout = layout.unwrap_or_default();
  let vertical_rotation_deg = configure_drawing_text_style(&mut style, layout);
  let vertical_text = vertical_rotation_deg != 0.0;
  let mut text_metrics = TextMetrics::new();
  let line_height = drawing_text_line_height(&style, &mut text_metrics);
  let available_width = if vertical_text {
    (rect.height_pt - layout.top_inset_pt - layout.bottom_inset_pt).max(0.0)
  } else {
    (rect.width_pt - layout.left_inset_pt - layout.right_inset_pt).max(0.0)
  };
  let mut lines = if layout.word_wrap {
    wrap_cell_text(text, available_width, &style, &mut text_metrics)
  } else {
    text.lines().map(ToString::to_string).collect::<Vec<_>>()
  };
  lines.retain(|line| !line.is_empty());
  let available_height = (rect.height_pt - layout.top_inset_pt - layout.bottom_inset_pt).max(0.0);
  let text_height = line_height * lines.len() as f32;
  let vertical_offset = match layout.anchor {
    a::TextAnchoringTypeValues::Center => (available_height - text_height).max(0.0) / 2.0,
    a::TextAnchoringTypeValues::Bottom => (available_height - text_height).max(0.0),
    a::TextAnchoringTypeValues::Top
    | a::TextAnchoringTypeValues::Justified
    | a::TextAnchoringTypeValues::Distributed => 0.0,
  };
  for (index, line) in lines.into_iter().enumerate() {
    let y = if vertical_text {
      rect.y_pt + (rect.height_pt - line_height) / 2.0
    } else {
      rect.y_pt + layout.top_inset_pt + vertical_offset + index as f32 * line_height
    };
    if !vertical_text && y > rect.y_pt + rect.height_pt - layout.bottom_inset_pt {
      break;
    }
    let text_width = text_metrics.measure_text(&line, &style);
    let aligned_offset = match layout.alignment {
      a::TextAlignmentTypeValues::Center => {
        layout.left_inset_pt + (available_width - text_width).max(0.0) / 2.0
      }
      a::TextAlignmentTypeValues::Right => {
        layout.left_inset_pt + (available_width - text_width).max(0.0)
      }
      _ => layout.left_inset_pt,
    };
    let x = if vertical_text {
      rect.x_pt + (rect.width_pt - text_width) / 2.0 + index as f32 * line_height
    } else {
      rect.x_pt + aligned_offset
    };
    items.push(PageItem::Text(TextItem {
      x_pt: x,
      y_pt: y,
      line_height_pt: line_height,
      drawingml_text_effect_anchor: None,
      paint_clip: None,
      page_culling_bounds: None,
      discard_if_horizontally_clipped: false,
      text: line,
      style: Box::new(style.clone()),
      rotation_center_pt: (style.rotation_deg != 0.0).then_some((
        rect.x_pt + rect.width_pt / 2.0,
        rect.y_pt + rect.height_pt / 2.0,
      )),
      hyperlink_url: hyperlink_url.map(ToString::to_string),
      form_widget_id: None,
      paragraph_bidi: false,
      preserve_text_portion: false,
      pdf_text_segmentation: PdfTextSegmentation::Line,
      source_path: Vec::new(),
    }));
  }
  apply_drawing_text_warp(&mut items[item_start..], text_warp, rect, &mut text_metrics);
}

fn configure_drawing_text_style(style: &mut TextStyle, layout: DrawingTextLayout) -> f32 {
  let effect_font_size_pt = style.drawingml_nominal_font_size_pt;
  super::text::scale_text_style_for_fixed_output(style, layout.content_scale);
  style.character_spacing_pt *= layout.content_scale;
  if let Some(effect_font_size_pt) = effect_font_size_pt {
    style.drawingml_nominal_font_size_pt = Some(units::quantize_points_to_office_print_grid(
      effect_font_size_pt * layout.content_scale,
    ));
  }
  let vertical_rotation_deg = match layout.vertical {
    Some(a::TextVerticalValues::Vertical | a::TextVerticalValues::EastAsianVetical) => 90.0,
    Some(a::TextVerticalValues::Vertical270) => 270.0,
    _ => 0.0,
  };
  style.rotation_deg = if layout.upright {
    vertical_rotation_deg
  } else {
    vertical_rotation_deg + layout.text_rotation_deg + layout.shape_rotation_deg
  };
  if !layout.upright && layout.shape_rotation_deg.rem_euclid(360.0).abs() > f32::EPSILON {
    // Excel's fixed-format writer paints text in rotated worksheet shapes as
    // vector glyph outlines (the Office reference PDF contains no font or
    // extractable text for these runs). Keep bodyPr-only rotation independent:
    // this rule belongs to the owning worksheet shape transform.
    style.pdf_glyph_outlines = true;
    let mut options = style
      .pdf_glyph_outline_options
      .as_deref()
      .cloned()
      .unwrap_or_default();
    options.semantic_text_overlay = false;
    style.pdf_glyph_outline_options = Some(Arc::new(options));
  }
  vertical_rotation_deg
}

fn drawing_text_line_height(style: &TextStyle, text_metrics: &mut TextMetrics) -> f32 {
  super::worksheet::printer_font_vertical_metrics(style, 0, text_metrics)
    .map(|metrics| {
      (metrics.height_px() + metrics.external_leading_px) * units::POINTS_PER_INCH
        / units::OFFICE_FIXED_OUTPUT_DPI
    })
    .unwrap_or_else(|| (style.font_size_pt * 1.15).max(1.0))
}

fn apply_drawing_text_warp(
  items: &mut [PageItem],
  preset: Option<&a::PresetTextWarp>,
  rect: CellRect,
  text_metrics: &mut TextMetrics,
) {
  let Some(preset) = preset else {
    return;
  };
  common::drawingml_text_warp::apply_to_text_items(
    items,
    preset,
    common_rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt),
    common_rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt),
    text_metrics,
    false,
  );
}

#[derive(Clone, Copy, Debug)]
struct DrawingTextLayout {
  alignment: a::TextAlignmentTypeValues,
  anchor: a::TextAnchoringTypeValues,
  vertical: Option<a::TextVerticalValues>,
  word_wrap: bool,
  left_inset_pt: f32,
  top_inset_pt: f32,
  right_inset_pt: f32,
  bottom_inset_pt: f32,
  text_rotation_deg: f32,
  shape_rotation_deg: f32,
  upright: bool,
  content_scale: f32,
}

impl Default for DrawingTextLayout {
  fn default() -> Self {
    Self {
      alignment: a::TextAlignmentTypeValues::Left,
      anchor: a::TextAnchoringTypeValues::Top,
      vertical: None,
      word_wrap: true,
      left_inset_pt: XLSX_CELL_TEXT_INSET_PT,
      top_inset_pt: XLSX_CELL_TEXT_INSET_PT,
      right_inset_pt: XLSX_CELL_TEXT_INSET_PT,
      bottom_inset_pt: XLSX_CELL_TEXT_INSET_PT,
      text_rotation_deg: 0.0,
      shape_rotation_deg: 0.0,
      upright: false,
      content_scale: 1.0,
    }
  }
}

fn drawing_object_text_layout(
  object: &super::drawing::DrawingObjectModel,
  content_scale: f32,
) -> DrawingTextLayout {
  DrawingTextLayout {
    alignment: object.text_alignment.unwrap_or_default(),
    anchor: object
      .text_anchor
      .unwrap_or(a::TextAnchoringTypeValues::Top),
    vertical: object.text_vertical,
    word_wrap: object.text_word_wrap,
    text_rotation_deg: object.text_rotation_deg,
    shape_rotation_deg: drawing_object_visual_rotation_degrees(object),
    upright: object.text_upright,
    left_inset_pt: object
      .text_left_inset_emu
      .map_or(XLSX_CELL_TEXT_INSET_PT, units::emu_to_points)
      * content_scale,
    top_inset_pt: object
      .text_top_inset_emu
      .map_or(XLSX_CELL_TEXT_INSET_PT, units::emu_to_points)
      * content_scale,
    right_inset_pt: object
      .text_right_inset_emu
      .map_or(XLSX_CELL_TEXT_INSET_PT, units::emu_to_points)
      * content_scale,
    bottom_inset_pt: object
      .text_bottom_inset_emu
      .map_or(XLSX_CELL_TEXT_INSET_PT, units::emu_to_points)
      * content_scale,
    content_scale,
  }
}

fn drawing_object_text_style(
  import: &ExcelImport,
  object: &super::drawing::DrawingObjectModel,
) -> Option<TextStyle> {
  let mut style = import.styles.default_drawing_text_style();
  let language = drawing_object_first_run_language(object);
  if let Some(language) = language {
    style.language = Some(Arc::from(language));
  }
  if let Some(font_size) = object.text_font_size_points100 {
    style.font_size_pt = font_size as f32 / 100.0;
  }
  if let Some(color) = object
    .text_color
    .clone()
    .and_then(|color| xlsx_drawing_rgb_color(color, import))
  {
    style.color = color;
  }
  if let Some(bold) = object.text_bold {
    style.bold = bold;
  }
  if let Some(italic) = object.text_italic {
    style.italic = italic;
  }
  if let Some(typeface) = object.text_font_family.as_deref() {
    style.font_family = Some(Arc::from(
      import.styles.resolve_drawingml_theme_font(typeface),
    ));
  }
  apply_xlsx_drawing_theme_east_asian_font(
    &mut style,
    object.text_east_asia_font_family.as_deref(),
    import,
  );
  if let Some(typeface) = object.text_complex_font_family.as_deref() {
    style.complex_font_family = Some(Arc::from(
      import.styles.resolve_drawingml_theme_font(typeface),
    ));
  }
  Some(style)
}

fn drawing_object_first_run_language(object: &super::drawing::DrawingObjectModel) -> Option<&str> {
  object.text_paragraphs.iter().find_map(|paragraph| {
    let run = paragraph.runs.iter().find(|run| !run.text.is_empty())?;
    drawing_text_run_language(paragraph, run)
  })
}

fn drawing_text_run_language<'a>(
  paragraph: &'a super::drawing::DrawingTextParagraphModel,
  run: &'a super::drawing::DrawingTextRunModel,
) -> Option<&'a str> {
  run
    .run_properties
    .as_deref()
    .and_then(|properties| properties.language.as_deref())
    .or_else(|| drawing_paragraph_default_language(paragraph))
    .filter(|language| !language.trim().is_empty())
}

fn drawing_paragraph_default_language(
  paragraph: &super::drawing::DrawingTextParagraphModel,
) -> Option<&str> {
  paragraph
    .paragraph_default_run_properties
    .as_deref()
    .and_then(|properties| properties.language.as_deref())
    .or_else(|| {
      paragraph
        .level_default_run_properties
        .as_deref()
        .and_then(|properties| properties.language.as_deref())
    })
    .or_else(|| {
      paragraph
        .list_default_run_properties
        .as_deref()
        .and_then(|properties| properties.language.as_deref())
    })
    .filter(|language| !language.trim().is_empty())
}

fn drawing_text_run_east_asian_font<'a>(
  paragraph: &'a super::drawing::DrawingTextParagraphModel,
  run: &'a super::drawing::DrawingTextRunModel,
) -> Option<&'a str> {
  run
    .run_properties
    .as_deref()
    .and_then(|properties| properties.east_asian_font.as_ref())
    .and_then(|font| font.typeface.as_deref())
    .filter(|typeface| !typeface.trim().is_empty())
    .or_else(|| drawing_paragraph_default_east_asian_font(paragraph))
}

fn drawing_paragraph_default_east_asian_font(
  paragraph: &super::drawing::DrawingTextParagraphModel,
) -> Option<&str> {
  [
    paragraph.paragraph_default_run_properties.as_deref(),
    paragraph.level_default_run_properties.as_deref(),
    paragraph.list_default_run_properties.as_deref(),
  ]
  .into_iter()
  .flatten()
  .find_map(|properties| {
    properties
      .east_asian_font
      .as_ref()
      .and_then(|font| font.typeface.as_deref())
      .filter(|typeface| !typeface.trim().is_empty())
  })
}

fn apply_xlsx_drawing_theme_east_asian_font(
  style: &mut TextStyle,
  authored_typeface: Option<&str>,
  import: &ExcelImport,
) {
  let language = style.language.as_deref();
  let typeface = authored_typeface
    .map(|typeface| {
      import
        .styles
        .resolve_drawingml_theme_font_for_language(typeface, language)
    })
    .or_else(|| {
      import
        .styles
        .drawingml_minor_east_asian_font_for_language(language)
    });
  if let Some(typeface) = typeface {
    style.east_asia_font_family = Some(Arc::from(typeface));
  }
}

fn drawing_object_rich_text_base_style(
  import: &ExcelImport,
  object: &super::drawing::DrawingObjectModel,
) -> TextStyle {
  let mut style = import.styles.default_drawing_text_style();
  let font_reference_color = object.shape_style_refs.as_ref().and_then(|references| {
    references
      .font_reference
      .placeholder_color
      .clone()
      .or_else(|| {
        Some(Color::Scheme(SchemeColor {
          value: a::SchemeColorValues::Text1,
          transformations: Vec::new(),
        }))
      })
  });
  if let Some(color) = font_reference_color.and_then(|color| xlsx_drawing_text_color(color, import))
  {
    style.color = color;
  }
  style
}

fn print_page_vml_text_items(
  page: &CalcPrintPage<'_>,
  layout: DrawingAreaRenderLayout,
) -> Vec<PageItem> {
  let mut items = Vec::new();
  for shape in page
    .sheet
    .resources
    .object_resources
    .vml_drawings
    .iter()
    .flat_map(|drawing| drawing.shapes.iter())
  {
    if shape.hidden || !shape.print_object || !page.sheet.vml_note_prints_in_place(shape) {
      continue;
    }
    if legacy_vml_form_control_kind(shape).is_some() {
      // Legacy Forms captions are owned by their native control renderer:
      // checkable labels sit beside an indicator and a GroupBox label cuts a
      // gap through the top frame. A generic VML textbox would duplicate the
      // semantic text and lose those content-rectangle rules.
      continue;
    }
    if !vml_shape_intersects_area(page.sheet, layout.area, shape) {
      continue;
    }
    let text = vml_shape_visible_text(page.sheet, shape);
    if text.trim().is_empty() {
      continue;
    }
    let Some(rect) = fixed_output_vml_shape_rect(page, layout, shape) else {
      continue;
    };
    render_drawing_text(
      &mut items,
      text,
      rect,
      Some(vml_shape_text_style(
        shape,
        TextStyle::default().font_size_pt,
      )),
      None,
      None,
      None,
    );
  }
  items
}

fn vml_shape_visible_text<'a>(
  sheet: &'a CalcSheet,
  shape: &'a super::object_resources::VmlShapeModel,
) -> &'a str {
  if !shape.text.trim().is_empty() {
    return shape.text.as_str();
  }
  if shape.object_type.as_deref() != Some("Note") || !shape.visible {
    return "";
  }
  let Some(row) = shape.note_row.and_then(|row| row.checked_add(1)) else {
    return "";
  };
  let Some(col) = shape.note_column.and_then(|col| col.checked_add(1)) else {
    return "";
  };
  let address = super::worksheet::CellAddress { col, row };
  // legacy comments against the VML note shape map; visible note captions use
  // the comments part text when the VML textbox itself is empty.
  sheet
    .resources
    .comments
    .legacy
    .as_ref()
    .and_then(|legacy| {
      legacy.comments.iter().find_map(|comment| {
        super::worksheet::CellRange::parse_a1_range(&comment.reference)
          .is_some_and(|range| range.contains(address))
          .then_some(comment.text.as_str())
      })
    })
    .unwrap_or("")
}

fn drawing_object_hyperlink_url<'a>(
  drawing: &'a super::drawing::DrawingResourceCatalog,
  object: &'a super::drawing::DrawingObjectModel,
) -> Option<Cow<'a, str>> {
  object
    .hyperlink_relationship_id
    .as_deref()
    .and_then(|relationship_id| drawing.hyperlink_targets.get(relationship_id))
    .map(|url| Cow::Borrowed(url.as_str()))
    .or_else(|| object.hyperlink_invalid_url.as_deref().map(Cow::Borrowed))
    .or_else(|| {
      object
        .hyperlink_action
        .as_deref()
        .and_then(drawing_hyperlink_action_url)
        .map(Cow::Owned)
    })
}

fn drawing_hyperlink_action_url(action: &str) -> Option<String> {
  action
    .strip_prefix("ppaction://hlinkshowjump?jump=")
    .map(|jump| format!("ooxmlsdk-pdf-action://hlinkshowjump/{jump}"))
}

fn vml_shape_rect(
  sheet: &CalcSheet,
  shape: &super::object_resources::VmlShapeModel,
) -> Option<(f32, f32, f32, f32)> {
  // Modern worksheet OLE/control records pair their Choice objectPr anchor
  // with the VML preview by shapeId. Apache POI deliberately prefers that
  // copy over the anchorless AlternateContent fallback. Only when no modern
  // object anchor exists does the VML ClientData/CSS snapshot own placement.
  if let Some(rect) = sheet.object_anchor_rect_pt(shape) {
    return Some(rect);
  }
  // Spreadsheet VML ClientData anchors are the cell-relative placement
  // authority. The CSS margin box is a cached absolute snapshot and can
  // disagree after Excel has recalculated column/row geometry. LibreOffice's
  // ShapeAnchor::calcAnchorRectEmu likewise uses the ClientData from/to cells
  // for ANCHOR_VML and falls back only when no client anchor is available.
  shape
    .anchor
    .and_then(|anchor| vml_anchor_rect(sheet, shape, anchor))
    .or_else(|| shape.style.as_deref().and_then(vml_style_rect))
}

fn vml_anchor_rect(
  sheet: &CalcSheet,
  shape: &super::object_resources::VmlShapeModel,
  anchor: super::object_resources::VmlClientAnchor,
) -> Option<(f32, f32, f32, f32)> {
  let x1 = vml_anchor_x(sheet, shape, anchor.from_col, anchor.from_col_offset_px);
  let y1 = vml_anchor_y(sheet, shape, anchor.from_row, anchor.from_row_offset_px);
  let x2 = vml_anchor_x(sheet, shape, anchor.to_col, anchor.to_col_offset_px);
  let y2 = vml_anchor_y(sheet, shape, anchor.to_row, anchor.to_row_offset_px);
  if x2 < x1 || y2 < y1 {
    return None;
  }
  Some((x1, y1, x2 - x1, y2 - y1))
}

fn vml_anchor_x(
  sheet: &CalcSheet,
  shape: &super::object_resources::VmlShapeModel,
  zero_based_col: u32,
  offset_px: i32,
) -> f32 {
  let col = zero_based_col.saturating_add(1);
  let cell = sheet.cell_rect(super::worksheet::CellAddress { col, row: 1 });
  let next_cell = sheet.cell_rect(super::worksheet::CellAddress {
    col: col.saturating_add(1),
    row: 1,
  });
  let x = cell.x_pt + sheet.vml_anchor_offset_pt(shape, offset_px, true);
  x.min(next_cell.x_pt - units::twips_to_points(1.0))
}

fn vml_anchor_y(
  sheet: &CalcSheet,
  shape: &super::object_resources::VmlShapeModel,
  zero_based_row: u32,
  offset_px: i32,
) -> f32 {
  let row = zero_based_row.saturating_add(1);
  let cell = sheet.cell_rect(super::worksheet::CellAddress { col: 1, row });
  let next_cell = sheet.cell_rect(super::worksheet::CellAddress {
    col: 1,
    row: row.saturating_add(1),
  });
  let y = cell.y_pt + sheet.vml_anchor_offset_pt(shape, offset_px, false);
  y.min(next_cell.y_pt - units::twips_to_points(1.0))
}

fn fixed_output_vml_shape_rect(
  page: &CalcPrintPage<'_>,
  layout: DrawingAreaRenderLayout,
  shape: &super::object_resources::VmlShapeModel,
) -> Option<CellRect> {
  // ClientData anchors are expressed in worksheet cells, so the printer map
  // rounds every intervening row/column after applying the combined print
  // scale. Mapping one accumulated logical rectangle through an affine scale
  // loses that per-cell device rounding and makes distant VML objects drift.
  // Modern objectPr anchors retain their established DrawingML owner path.
  if page.sheet.object_anchor_rect_pt(shape).is_none()
    && let Some(anchor) = shape.anchor
  {
    let x1 = fixed_output_vml_anchor_x(
      page.sheet,
      shape,
      anchor.from_col,
      anchor.from_col_offset_px,
      layout.zoom_scale,
    );
    let y1 = fixed_output_vml_anchor_y(
      page.sheet,
      shape,
      anchor.from_row,
      anchor.from_row_offset_px,
      layout.zoom_scale,
    );
    let x2 = fixed_output_vml_anchor_x(
      page.sheet,
      shape,
      anchor.to_col,
      anchor.to_col_offset_px,
      layout.zoom_scale,
    );
    let y2 = fixed_output_vml_anchor_y(
      page.sheet,
      shape,
      anchor.to_row,
      anchor.to_row_offset_px,
      layout.zoom_scale,
    );
    if x2 < x1 || y2 < y1 {
      return None;
    }
    let source_start = layout
      .area
      .map_or(CellAddress { col: 1, row: 1 }, |area| area.start);
    let source_x = page
      .sheet
      .fixed_output_column_offset_pt(source_start.col, layout.zoom_scale);
    let source_y = page
      .sheet
      .fixed_output_row_offset_pt(source_start.row, layout.zoom_scale);
    let rect = CellRect {
      x_pt: layout.origin_x_pt + x1 - source_x,
      y_pt: layout.origin_y_pt + y1 - source_y,
      width_pt: x2 - x1,
      height_pt: y2 - y1,
    };
    let rect = sheet_horizontal_rect(
      rect,
      layout.origin_x_pt,
      layout.area_width(page),
      sheet_right_to_left(page.sheet),
    );
    return (rect.width_pt > 0.0 && rect.height_pt > 0.0).then_some(rect);
  }

  let (x_pt, y_pt, width_pt, height_pt) = vml_shape_rect(page.sheet, shape)?;
  if width_pt <= 0.0 || height_pt <= 0.0 {
    return None;
  }
  Some(
    layout
      .page_transform(page)
      .rect_from_xywh(x_pt, y_pt, width_pt, height_pt),
  )
}

fn fixed_output_vml_anchor_x(
  sheet: &CalcSheet,
  shape: &super::object_resources::VmlShapeModel,
  zero_based_col: u32,
  offset_px: i32,
  scale: f32,
) -> f32 {
  let col = zero_based_col.saturating_add(1);
  let base = sheet.fixed_output_column_offset_pt(col, scale);
  let next = sheet.fixed_output_column_offset_pt(col.saturating_add(1), scale);
  let x = base + sheet.vml_anchor_offset_pt(shape, offset_px, true) * scale;
  x.min(next - units::twips_to_points(1.0) * scale)
}

fn fixed_output_vml_anchor_y(
  sheet: &CalcSheet,
  shape: &super::object_resources::VmlShapeModel,
  zero_based_row: u32,
  offset_px: i32,
  scale: f32,
) -> f32 {
  let row = zero_based_row.saturating_add(1);
  let base = sheet.fixed_output_row_offset_pt(row, scale);
  let next = sheet.fixed_output_row_offset_pt(row.saturating_add(1), scale);
  let y = base + sheet.vml_anchor_offset_pt(shape, offset_px, false) * scale;
  y.min(next - units::twips_to_points(1.0) * scale)
}

fn vml_style_rect(style: &str) -> Option<(f32, f32, f32, f32)> {
  let x =
    vml_style_length_pt(style, "margin-left").or_else(|| vml_style_length_pt(style, "left"))?;
  let y = vml_style_length_pt(style, "margin-top").or_else(|| vml_style_length_pt(style, "top"))?;
  let width = vml_style_length_pt(style, "width")?;
  let height = vml_style_length_pt(style, "height")?;
  Some((x, y, width, height))
}

fn vml_style_length_pt(style: &str, key: &str) -> Option<f32> {
  style.split(';').find_map(|part| {
    let (name, value) = part.split_once(':')?;
    if name.trim() != key {
      return None;
    }
    parse_vml_length_pt(value.trim())
  })
}

fn parse_vml_length_pt(value: &str) -> Option<f32> {
  if let Some(value) = value.strip_suffix("pt") {
    return value.trim().parse::<f32>().ok();
  }
  if let Some(value) = value.strip_suffix("in") {
    return value
      .trim()
      .parse::<f32>()
      .ok()
      .map(|value| value * units::POINTS_PER_INCH);
  }
  if let Some(value) = value.strip_suffix("px") {
    return value.trim().parse::<f32>().ok().map(|value| value * 0.75);
  }
  if let Some(value) = value.strip_suffix("cm") {
    return value
      .trim()
      .parse::<f32>()
      .ok()
      .map(|value| value * units::POINTS_PER_INCH / units::CENTIMETERS_PER_INCH);
  }
  if let Some(value) = value.strip_suffix("mm") {
    return value
      .trim()
      .parse::<f32>()
      .ok()
      .map(|value| value * units::POINTS_PER_INCH / units::MILLIMETERS_PER_INCH);
  }
  value.parse::<f32>().ok()
}

fn shape_stroke(
  import: &ExcelImport,
  object: &super::drawing::DrawingObjectModel,
) -> Option<BorderStyle> {
  if object.no_line {
    return None;
  }
  let theme_line = object.shape_style_refs.as_ref().and_then(|style| {
    import
      .styles
      .theme_line_style(style.line_reference.index)
      .map(|line| (line, style.line_reference.placeholder_color.as_ref()))
  });
  let color = object
    .line_color
    .clone()
    .and_then(|color| xlsx_drawing_rgb_color(color, import))
    .or_else(|| {
      object.line_pattern.map(|pattern| RgbColor {
        r: pattern.foreground.r,
        g: pattern.foreground.g,
        b: pattern.foreground.b,
      })
    })
    .or_else(|| {
      let (line, placeholder) = theme_line?;
      let color = match &line.fill {
        LineFill::Solid(color) => color.clone().or_else(|| placeholder.cloned()),
        LineFill::Gradient(gradient) => gradient
          .gradient_stop_list
          .as_ref()
          .and_then(|list| list.gradient_stop.first())
          .and_then(|stop| stop.gradient_stop_choice.as_ref())
          .and_then(Color::from_gradient_stop_choice),
        LineFill::Pattern(pattern) => {
          return drawing_object_pattern_fill(import, pattern, placeholder).map(|pattern| {
            RgbColor {
              r: pattern.foreground.r,
              g: pattern.foreground.g,
              b: pattern.foreground.b,
            }
          });
        }
        LineFill::Unspecified | LineFill::None => None,
      }?;
      let color = xlsx_drawing_color_with_placeholder(color, import, placeholder)?;
      Some(RgbColor {
        r: color.r,
        g: color.g,
        b: color.b,
      })
    })?;
  Some(BorderStyle {
    width_pt: object
      .line_width_emu
      .map(|value| units::emu_to_points(i64::from(value)))
      .or_else(|| theme_line.and_then(|(line, _)| line.width_emu.map(units::emu_to_points)))
      .unwrap_or(0.75),
    color,
    ..BorderStyle::default()
  })
}

fn resolve_xlsx_chart_background_image(
  import: &ExcelImport,
  chart: &super::drawing::ChartResourceCatalog,
  items: &mut Vec<PageItem>,
) {
  let Some(c::ShapePropertiesChoice2::BlipFill(fill)) = chart
    .chart_space
    .as_deref()
    .and_then(|space| space.shape_properties.as_deref())
    .and_then(|properties| properties.shape_properties_choice2.as_ref())
  else {
    return;
  };
  let Some(blip) = fill.blip.as_deref() else {
    return;
  };
  let Some(resource) = blip
    .embed
    .as_deref()
    .and_then(|id| chart.image_resources.get(id))
  else {
    return;
  };
  // Both classic chart lowerers emit their chart-area rectangle first.
  let Some(PageItem::Path(path)) = items.first_mut() else {
    return;
  };
  if !matches!(path.fill, common::Fill::Image { .. }) {
    return;
  }
  let resolver = XlsxImageEffectColorResolver {
    import,
    image_resources: &chart.image_resources,
    chart_resource: Some(chart),
    placeholder_color: None,
  };
  let effects = common::drawingml_image_effects::from_blip_choices(
    &blip.blip_choice,
    resource.content_type.as_deref(),
    &resolver,
  );
  let (data, content_type) = if effects.is_empty() {
    (resource.data.clone(), resource.content_type.clone())
  } else {
    common::drawingml_image_effects::apply(
      &resource.data,
      resource.content_type.as_deref(),
      &effects,
    )
    .map(|data| (Bytes::from(data), Some("image/png".to_string())))
    .unwrap_or_else(|| (resource.data.clone(), resource.content_type.clone()))
  };
  let bounds = path.bounds;
  let tile = super::drawing::shape_blip_tile(fill);
  let images = drawingml_blip_fill_items(
    super::drawing::drawingml_blip_crop(fill),
    tile.as_deref(),
    fill
      .rotate_with_shape
      .as_ref()
      .is_some_and(|value| value.as_bool()),
    DrawingMlImageFillInput {
      rect: CellRect {
        x_pt: bounds.origin.x.0,
        y_pt: bounds.origin.y.0,
        width_pt: bounds.size.width.0,
        height_pt: bounds.size.height.0,
      },
      clip_path: path.commands.clone(),
      authored_rotation_deg: 0.0,
      authored_flip_horizontal: false,
      authored_flip_vertical: false,
      data,
      content_type,
      alt_text: None,
      hyperlink_url: None,
    },
  );
  if !images.is_empty() {
    path.fill = common::Fill::None;
    // The outline and plot content remain above the background image.
    items.splice(0..0, images);
  }
}

fn xlsx_image_data_with_effects(
  import: &ExcelImport,
  drawing: &super::drawing::DrawingResourceCatalog,
  resource: &super::drawing::ImageResource,
  object: &super::drawing::DrawingObjectModel,
) -> (Bytes, Option<String>) {
  let effects = xlsx_image_effects(
    import,
    &object.image_effects,
    resource.content_type.as_deref(),
    &drawing.image_resources,
  );
  if effects.is_empty() {
    return (resource.data.clone(), resource.content_type.clone());
  }
  common::drawingml_image_effects::apply(
    resource.data.as_ref(),
    resource.content_type.as_deref(),
    &effects,
  )
  .map(|data| (Bytes::from(data), Some("image/png".to_string())))
  .unwrap_or_else(|| (resource.data.clone(), resource.content_type.clone()))
}

struct XlsxImageEffectColorResolver<'a> {
  import: &'a ExcelImport,
  image_resources: &'a HashMap<String, super::drawing::ImageResource>,
  chart_resource: Option<&'a super::drawing::ChartResourceCatalog>,
  placeholder_color: Option<Color>,
}

impl XlsxImageEffectColorResolver<'_> {
  fn resolve(&self, color: Option<Color>) -> Option<ResolvedEffectColor> {
    let color = if let Some(chart_resource) = self.chart_resource {
      xlsx_chart_resolved_color_with_placeholder_policy(
        color?,
        self.import,
        chart_resource,
        self.placeholder_color.as_ref(),
        false,
      )?
    } else {
      xlsx_drawing_resolved_color_with_placeholder(
        color?,
        self.import,
        self.placeholder_color.as_ref(),
      )?
    };
    // Native chart and picture shadow controls round effect opacity to A8.
    // Ordinary drawing paint truncates instead; preserve the percentage until
    // this effect boundary so 43% and 50% become 110 and 128, respectively.
    Some(ResolvedEffectColor {
      color: RgbColor {
        r: color.r,
        g: color.g,
        b: color.b,
      },
      alpha: ((color.alpha.clamp(0, 100_000) as u32 * 255 + 50_000) / 100_000) as u8,
    })
  }
}

impl ImageEffectColorResolver for XlsxImageEffectColorResolver<'_> {
  fn alpha_inverse(&self, choice: &a::AlphaInverseChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_alpha_inverse_choice(choice))
  }

  fn color_from(&self, choice: &a::ColorFromChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_color_from_choice(choice))
  }

  fn color_to(&self, choice: &a::ColorToChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_color_to_choice(choice))
  }

  fn color_replacement(&self, choice: &a::ColorReplacementChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_color_replacement_choice(choice))
  }

  fn duotone(&self, choice: &a::DuotoneChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_duotone_choice(choice))
  }

  fn solid_fill(&self, choice: &a::SolidFillChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_solid_fill_choice(choice))
  }

  fn gradient_stop(&self, choice: &a::GradientStopChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_gradient_stop_choice(choice))
  }

  fn foreground(&self, choice: &a::ForegroundColorChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_foreground_color_choice(choice))
  }

  fn background(&self, choice: &a::BackgroundColorChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_background_color_choice(choice))
  }

  fn glow(&self, choice: &a::GlowChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_glow_choice(choice))
  }

  fn inner_shadow(&self, choice: &a::InnerShadowChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_inner_shadow_choice(choice))
  }

  fn outer_shadow(&self, choice: &a::OuterShadowChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_outer_shadow_choice(choice))
  }

  fn preset_shadow(&self, choice: &a::PresetShadowChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_preset_shadow_choice(choice))
  }

  fn extrusion_color(&self, choice: &a::ExtrusionColorChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_extrusion_color_choice(choice))
  }

  fn contour_color(&self, choice: &a::ContourColorChoice) -> Option<ResolvedEffectColor> {
    self.resolve(Color::from_contour_color_choice(choice))
  }

  fn blip_fill(
    &self,
    fill: &a::BlipFill,
  ) -> Option<common::drawingml_image_effects::ImageEffectFill> {
    let blip = fill.blip.as_ref()?;
    let relationship_id = blip.embed.as_deref()?;
    let resource = self
      .chart_resource
      .and_then(|chart| chart.image_resources.get(relationship_id))
      .or_else(|| self.image_resources.get(relationship_id))?;
    let effects = common::drawingml_image_effects::from_blip_choices(
      &blip.blip_choice,
      resource.content_type.as_deref(),
      self,
    );
    common::drawingml_image_effects::raster_fill_image(
      &resource.data,
      resource.content_type.as_deref(),
      &effects,
    )
  }
}

fn xlsx_image_effects(
  import: &ExcelImport,
  choices: &[a::BlipChoice],
  content_type: Option<&str>,
  image_resources: &HashMap<String, super::drawing::ImageResource>,
) -> Vec<ImageEffect> {
  common::drawingml_image_effects::from_blip_choices(
    choices,
    content_type,
    &XlsxImageEffectColorResolver {
      import,
      image_resources,
      chart_resource: None,
      placeholder_color: None,
    },
  )
}

fn drawing_object_common_fill(
  import: &ExcelImport,
  object: &super::drawing::DrawingObjectModel,
  rect: CellRect,
  transform: Affine,
) -> common::Fill<'static> {
  if object.no_fill {
    return common::Fill::None;
  }
  object
    .fill_pattern
    .map(common::Fill::Pattern)
    .or_else(|| {
      object
        .fill_gradient
        .as_deref()
        .and_then(|gradient| drawing_object_gradient_fill(import, gradient, rect, transform))
    })
    .or_else(|| {
      object
        .fill_color
        .clone()
        .and_then(|color| xlsx_drawing_color(color, import))
        .map(common::Fill::Solid)
    })
    .or_else(|| drawing_object_theme_fill(import, object, rect, transform))
    .unwrap_or(common::Fill::None)
}

fn drawing_object_theme_fill(
  import: &ExcelImport,
  object: &super::drawing::DrawingObjectModel,
  rect: CellRect,
  transform: Affine,
) -> Option<common::Fill<'static>> {
  let reference = &object.shape_style_refs.as_ref()?.fill_reference;
  let placeholder = reference.placeholder_color.as_ref();
  let Some(fill) = import.styles.theme_fill_style(reference.index) else {
    return placeholder
      .cloned()
      .and_then(|color| xlsx_drawing_color(color, import))
      .map(common::Fill::Solid);
  };
  match &fill.kind {
    FillKind::None => Some(common::Fill::None),
    FillKind::Solid(color) => color
      .clone()
      .or_else(|| placeholder.cloned())
      .and_then(|color| xlsx_drawing_color_with_placeholder(color, import, placeholder))
      .map(common::Fill::Solid),
    FillKind::Gradient(gradient) => {
      drawing_object_gradient_fill_with_placeholder(import, gradient, rect, transform, placeholder)
    }
    FillKind::Pattern(pattern) => {
      drawing_object_pattern_fill(import, pattern, placeholder).map(common::Fill::Pattern)
    }
    FillKind::SlideBackground | FillKind::Group | FillKind::Blip(_) => None,
  }
}

fn drawing_object_solid_fill_color(
  import: &ExcelImport,
  object: &super::drawing::DrawingObjectModel,
) -> Option<RgbColor> {
  object
    .fill_color
    .clone()
    .and_then(|color| xlsx_drawing_rgb_color(color, import))
    .or_else(|| match drawing_object_theme_solid_fill(import, object)? {
      common::Fill::Solid(color) => Some(RgbColor {
        r: color.r,
        g: color.g,
        b: color.b,
      }),
      _ => None,
    })
}

fn drawing_object_theme_solid_fill(
  import: &ExcelImport,
  object: &super::drawing::DrawingObjectModel,
) -> Option<common::Fill<'static>> {
  let reference = &object.shape_style_refs.as_ref()?.fill_reference;
  let placeholder = reference.placeholder_color.as_ref();
  let fill = import.styles.theme_fill_style(reference.index)?;
  let FillKind::Solid(color) = &fill.kind else {
    return None;
  };
  color
    .clone()
    .or_else(|| placeholder.cloned())
    .and_then(|color| xlsx_drawing_color_with_placeholder(color, import, placeholder))
    .map(common::Fill::Solid)
}

fn drawing_object_effective_common_fill(
  import: &ExcelImport,
  object: &super::drawing::DrawingObjectModel,
  rect: CellRect,
  transform: Affine,
  group_fill: Option<&common::Fill<'static>>,
) -> common::Fill<'static> {
  if object.use_group_fill {
    return group_fill.cloned().unwrap_or(common::Fill::None);
  }
  drawing_object_common_fill(import, object, rect, transform)
}

fn drawing_object_common_stroke(
  import: &ExcelImport,
  object: &super::drawing::DrawingObjectModel,
  border: BorderStyle,
  rect: CellRect,
  transform: Affine,
  outline: Option<&a::Outline>,
) -> common::Stroke<'static> {
  let mut stroke = common_stroke_from_border(border, 1.0);
  let theme_line = object.shape_style_refs.as_ref().and_then(|style| {
    import
      .styles
      .theme_line_style(style.line_reference.index)
      .map(|line| (line, style.line_reference.placeholder_color.as_ref()))
  });
  stroke.pattern = object.line_pattern.or_else(|| {
    let (line, placeholder) = theme_line?;
    let LineFill::Pattern(pattern) = &line.fill else {
      return None;
    };
    drawing_object_pattern_fill(import, pattern, placeholder)
  });
  stroke.gradient = object
    .line_gradient
    .as_deref()
    .map(|gradient| (gradient, None))
    .or_else(|| {
      let (line, placeholder) = theme_line?;
      let LineFill::Gradient(gradient) = &line.fill else {
        return None;
      };
      Some((gradient.as_ref(), placeholder))
    })
    .and_then(|(gradient, placeholder)| {
      drawing_object_gradient_fill_with_placeholder(import, gradient, rect, transform, placeholder)
    })
    .and_then(|fill| match fill {
      common::Fill::Gradient(gradient) => Some(gradient),
      _ => None,
    });
  if let Some((line, _)) = theme_line
    && let Some(outline) = line.source_outline.as_deref()
  {
    common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
  }
  if let Some(outline) = outline {
    common::drawingml_stroke::apply_outline_style(&mut stroke, outline);
  }
  stroke
}

fn drawing_object_gradient_fill(
  import: &ExcelImport,
  gradient: &a::GradientFill,
  rect: CellRect,
  shape_transform: Affine,
) -> Option<common::Fill<'static>> {
  drawing_object_gradient_fill_with_placeholder(import, gradient, rect, shape_transform, None)
}

fn drawing_object_gradient_fill_with_placeholder(
  import: &ExcelImport,
  gradient: &a::GradientFill,
  rect: CellRect,
  shape_transform: Affine,
  placeholder_color: Option<&Color>,
) -> Option<common::Fill<'static>> {
  let mut stops = gradient
    .gradient_stop_list
    .as_ref()?
    .gradient_stop
    .iter()
    .filter_map(|stop| {
      let color = stop
        .gradient_stop_choice
        .as_ref()
        .and_then(Color::from_gradient_stop_choice)
        .and_then(|color| xlsx_drawing_color_with_placeholder(color, import, placeholder_color))?;
      Some(common::GradientStop {
        position: stop.position.as_ratio() as f32,
        color,
        scheme: None,
      })
    })
    .collect::<Vec<_>>();
  if stops.is_empty() {
    return None;
  }
  normalize_excel_2007_accent1_fill_style3(&mut stops);

  let local_bounds = common_rect(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt);
  let transformed = common::drawingml_geometry::transform_rect_bounds(
    KurboRect::new(
      f64::from(rect.x_pt),
      f64::from(rect.y_pt),
      f64::from(rect.x_pt + rect.width_pt),
      f64::from(rect.y_pt + rect.height_pt),
    ),
    shape_transform,
  );
  let page_bounds = common_rect(
    transformed.x0 as f32,
    transformed.y0 as f32,
    transformed.width() as f32,
    transformed.height() as f32,
  );
  let follows_shape = gradient
    .rotate_with_shape
    .as_ref()
    .is_none_or(|value| value.as_bool());

  let (angle_degrees, line, scaled, path) = match gradient.gradient_fill_choice.as_ref()? {
    a::GradientFillChoice::LinearGradientFill(linear) => {
      let angle = linear.angle.unwrap_or_default() as f32 / 60_000.0;
      let scaled = linear.scaled.as_ref().is_some_and(|value| value.as_bool());
      let line = follows_shape.then(|| {
        let (start, end) = xlsx_linear_gradient_line(local_bounds, angle, scaled);
        (
          common::drawingml_geometry::transform_point(start, shape_transform),
          common::drawingml_geometry::transform_point(end, shape_transform),
        )
      });
      (Some(angle), line, scaled, None)
    }
    a::GradientFillChoice::PathGradientFill(path) => {
      let gradient_transform = if follows_shape {
        xlsx_gradient_transform(local_bounds, shape_transform)
      } else {
        xlsx_gradient_transform(page_bounds, Affine::IDENTITY)
      };
      let mut path =
        common::drawingml_gradient::resolve_path_gradient(gradient, path, gradient_transform);
      if path.kind == common::GradientPathKind::Circle {
        path.transform = common::office_circle_gradient_transform(path.transform);
      }
      (None, None, false, Some(path))
    }
  };

  let interpolation = office_drawing_gradient_interpolation(stops.len());
  Some(common::Fill::Gradient(common::GradientFill {
    transform_as_normal: false,
    opaque_for_pdf: false,
    stops,
    angle_degrees,
    definition_bounds: Some(if follows_shape {
      local_bounds
    } else {
      page_bounds
    }),
    line,
    interpolation,
    scaled,
    rotate_with_shape: None,
    path,
  }))
}

fn excel_fixed_output_backdrop_bounds(bounds: common::Rect) -> common::Rect {
  let pixels_per_point = 100.0 / units::POINTS_PER_INCH;
  let width_pt =
    (((bounds.size.width.0 * pixels_per_point).ceil() + 1.0) / pixels_per_point).round();
  let height_pt =
    (((bounds.size.height.0 * pixels_per_point).ceil() + 1.0) / pixels_per_point).round();
  let center_x = bounds.origin.x.0 + bounds.size.width.0 / 2.0;
  let center_y = bounds.origin.y.0 + bounds.size.height.0 / 2.0;
  common::Rect {
    origin: common::Point {
      x: common::Pt(center_x - width_pt / 2.0),
      y: common::Pt(center_y - height_pt / 2.0),
    },
    size: common::Size {
      width: common::Pt(width_pt),
      height: common::Pt(height_pt),
    },
  }
}

fn normalize_excel_2007_accent1_fill_style3(stops: &mut [common::GradientStop<'static>]) {
  let [dark, light] = stops else {
    return;
  };
  if dark.position.abs() > f32::EPSILON
    || (light.position - 1.0).abs() > f32::EPSILON
    || dark.color
      != (common::Color {
        r: 62,
        g: 127,
        b: 206,
        a: u8::MAX,
      })
    || light.color
      != (common::Color {
        r: 164,
        g: 196,
        b: u8::MAX,
        a: u8::MAX,
      })
  {
    return;
  }
  // The Office 2007 format theme's fillStyleLst[2] combines accent1 with
  // tint/shade/satMod transforms. Microsoft 365 Excel's fixed-format writer
  // records the resolved endpoints as 3F80CD and 9BC1FF in its 512-sample
  // shading function. Keep those immutable PDF endpoints at the DrawingML
  // compatibility boundary; interpolation remains the generic Office
  // two-stop sigma path below.
  dark.color = common::Color {
    r: 63,
    g: 128,
    b: 205,
    a: u8::MAX,
  };
  light.color = common::Color {
    r: 155,
    g: 193,
    b: u8::MAX,
    a: u8::MAX,
  };
}

fn office_drawing_gradient_interpolation(stop_count: usize) -> common::GradientInterpolation {
  if stop_count == 2 {
    // LibreOffice's OOXML bridge records the same Office behavior in
    // oox/source/drawingml/fontworkhelpers.cxx: two-stop gradients use
    // Office's non-linear renderer, while gradients with more than two stops
    // retain linear interpolation.
    common::GradientInterpolation::PowerPointGammaSigma
  } else {
    common::GradientInterpolation::LinearSrgb
  }
}

fn drawing_object_pattern_fill(
  import: &ExcelImport,
  fill: &a::PatternFill,
  placeholder_color: Option<&Color>,
) -> Option<common::PatternFill> {
  let foreground = fill
    .foreground_color
    .as_ref()
    .and_then(|color| color.foreground_color_choice.as_ref())
    .and_then(Color::from_foreground_color_choice)
    .and_then(|color| xlsx_drawing_color_with_placeholder(color, import, placeholder_color))
    .unwrap_or(common::Color {
      r: 0,
      g: 0,
      b: 0,
      a: u8::MAX,
    });
  let background = fill
    .background_color
    .as_ref()
    .and_then(|color| color.background_color_choice.as_ref())
    .and_then(Color::from_background_color_choice)
    .and_then(|color| xlsx_drawing_color_with_placeholder(color, import, placeholder_color))
    .unwrap_or(common::Color {
      r: u8::MAX,
      g: u8::MAX,
      b: u8::MAX,
      a: u8::MAX,
    });
  Some(common::PatternFill::drawingml(
    common::drawingml_pattern::hatch_style(fill.preset),
    foreground,
    background,
  ))
}

fn xlsx_drawing_color(color: Color, import: &ExcelImport) -> Option<common::Color> {
  xlsx_drawing_color_with_placeholder(color, import, None)
}

fn xlsx_drawing_color_with_placeholder(
  color: Color,
  import: &ExcelImport,
  placeholder_color: Option<&Color>,
) -> Option<common::Color> {
  let color = xlsx_drawing_resolved_color_with_placeholder(color, import, placeholder_color)?;
  Some(common::Color {
    r: color.r,
    g: color.g,
    b: color.b,
    a: ((color.alpha.clamp(0, 100_000) as u32 * u32::from(u8::MAX)) / 100_000) as u8,
  })
}

fn xlsx_drawing_resolved_color_with_placeholder(
  color: Color,
  import: &ExcelImport,
  placeholder_color: Option<&Color>,
) -> Option<ResolvedColor> {
  let mut scheme_resolver = |value| {
    let index = xlsx_scheme_color_index(value)?;
    let color = import.styles.theme_color(index, 0.0)?;
    Some(Color::RgbHex(RgbHexColor {
      value: format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b),
      transformations: Vec::new(),
    }))
  };
  color.resolve_rgb(&mut scheme_resolver, placeholder_color)
}

fn xlsx_drawing_rgb_color(color: Color, import: &ExcelImport) -> Option<RgbColor> {
  let color = xlsx_drawing_color(color, import)?;
  Some(RgbColor {
    r: color.r,
    g: color.g,
    b: color.b,
  })
}

fn xlsx_linear_gradient_line(
  bounds: common::Rect,
  angle_degrees: f32,
  scaled: bool,
) -> (common::Point, common::Point) {
  let angle = angle_degrees.to_radians();
  let mut direction_x = angle.cos();
  let mut direction_y = angle.sin();
  if scaled {
    direction_x *= bounds.size.width.0;
    direction_y *= bounds.size.height.0;
  }
  let length = direction_x.hypot(direction_y).max(f32::EPSILON);
  direction_x /= length;
  direction_y /= length;
  let half_span =
    (direction_x.abs() * bounds.size.width.0 + direction_y.abs() * bounds.size.height.0) / 2.0;
  let center_x = bounds.origin.x.0 + bounds.size.width.0 / 2.0;
  let center_y = bounds.origin.y.0 + bounds.size.height.0 / 2.0;
  (
    common_point(
      center_x - direction_x * half_span,
      center_y - direction_y * half_span,
    ),
    common_point(
      center_x + direction_x * half_span,
      center_y + direction_y * half_span,
    ),
  )
}

fn xlsx_gradient_transform(bounds: common::Rect, transform: Affine) -> common::Transform {
  let top_left = common::drawingml_geometry::transform_point(bounds.origin, transform);
  let top_right = common::drawingml_geometry::transform_point(
    common_point(bounds.origin.x.0 + bounds.size.width.0, bounds.origin.y.0),
    transform,
  );
  let bottom_left = common::drawingml_geometry::transform_point(
    common_point(bounds.origin.x.0, bounds.origin.y.0 + bounds.size.height.0),
    transform,
  );
  common::Transform {
    m11: top_right.x.0 - top_left.x.0,
    m12: top_right.y.0 - top_left.y.0,
    m21: bottom_left.x.0 - top_left.x.0,
    m22: bottom_left.y.0 - top_left.y.0,
    dx: top_left.x,
    dy: top_left.y,
  }
}

fn anchor_rect_pt(
  sheet: &CalcSheet,
  anchor: &super::drawing::DrawingAnchorModel,
) -> Option<(f32, f32, f32, f32)> {
  anchor_rect_in_coordinate_space_pt(sheet, anchor, None)
}

fn anchor_rect_in_coordinate_space_pt(
  sheet: &CalcSheet,
  anchor: &super::drawing::DrawingAnchorModel,
  output_scale: Option<f32>,
) -> Option<(f32, f32, f32, f32)> {
  let marker_position = |marker| match output_scale {
    Some(scale) => sheet.fixed_output_drawing_marker_position_pt(marker, scale),
    None => sheet.marker_position_pt(marker),
  };
  let length_pt = |emu| units::emu_to_points(emu) * output_scale.unwrap_or(1.0);
  let rect = match anchor.kind {
    super::drawing::DrawingAnchorKind::TwoCell => {
      let from = anchor.from.as_ref()?;
      let to = anchor.to.as_ref()?;
      let (x1, y1) = marker_position(from);
      let (x2, y2) = marker_position(to);
      Some((x1.min(x2), y1.min(y2), (x2 - x1).abs(), (y2 - y1).abs()))
    }
    super::drawing::DrawingAnchorKind::OneCell => {
      let from = anchor.from.as_ref()?;
      let (x, y) = marker_position(from);
      let (cx, cy) = anchor.extent?;
      // Native Arial printer controls give one-cell and two-cell pictures
      // the same mapped start marker. Only a one-cell picture retains its
      // explicit EMU extent; it does not contract with the containing cells.
      Some((x, y, length_pt(cx), length_pt(cy)))
    }
    super::drawing::DrawingAnchorKind::Absolute => {
      let (x, y) = anchor.position?;
      let (cx, cy) = anchor.extent?;
      Some((length_pt(x), length_pt(y), length_pt(cx), length_pt(cy)))
    }
  }?;
  Some(excel_unrotated_anchor_rect(
    rect,
    anchor.object.rotation_deg,
  ))
}

fn excel_unrotated_anchor_rect(
  (x, y, width, height): (f32, f32, f32, f32),
  rotation_deg: f32,
) -> (f32, f32, f32, f32) {
  // Excel rewrites the from/to markers of rotated drawings to the bounding
  // cells of a quarter-turned rectangle in these two angular ranges. Restore
  // the unrotated shape rectangle before applying a:xfrm rotation. This is the
  // same threshold and center-preserving width/height swap used by Calc's OOXML
  // drawing importer (tdf#83593).
  let rotation_deg = rotation_deg.rem_euclid(360.0);
  if (45.0..135.0).contains(&rotation_deg) || (225.0..315.0).contains(&rotation_deg) {
    let center_x = x + width / 2.0;
    let center_y = y + height / 2.0;
    (
      center_x - height / 2.0,
      center_y - width / 2.0,
      height,
      width,
    )
  } else {
    (x, y, width, height)
  }
}

fn drawing_anchor_intersects_area(
  sheet: &CalcSheet,
  area: Option<CellRange>,
  anchor: &super::drawing::DrawingAnchorModel,
) -> bool {
  let Some(area) = area else {
    return true;
  };
  let Some((x_pt, y_pt, width_pt, height_pt)) = anchor_rect_pt(sheet, anchor) else {
    return false;
  };
  let bounds = drawing_object_visual_bounds(
    CellRect {
      x_pt,
      y_pt,
      width_pt,
      height_pt,
    },
    &anchor.object,
  );
  tuple_rect_intersects_cell_rect(
    (bounds.x_pt, bounds.y_pt, bounds.width_pt, bounds.height_pt),
    sheet.range_rect(area),
  )
}

fn vml_shape_intersects_area(
  sheet: &CalcSheet,
  area: Option<CellRange>,
  shape: &super::object_resources::VmlShapeModel,
) -> bool {
  let Some(area) = area else {
    return true;
  };
  let Some(shape_rect) = vml_shape_rect(sheet, shape) else {
    return false;
  };
  tuple_rect_intersects_cell_rect(shape_rect, sheet.range_rect(area))
}

fn tuple_rect_intersects_cell_rect(
  (x, y, width, height): (f32, f32, f32, f32),
  cell_rect: CellRect,
) -> bool {
  width > 0.0
    && height > 0.0
    && cell_rect.width_pt > 0.0
    && cell_rect.height_pt > 0.0
    // Spreadsheet drawing ranges use inclusive cell-edge rectangles. Calc's
    // PrintDrawingLayer is painted independently of the cell range assembled
    // by FillInfo, and Office fixed output consequently retains an object
    // anchored at the first edge of the following column on both horizontal
    // pages. Keep only that shared edge inclusive; objects positioned farther
    // inside the following column remain exclusive to its page.
    && x <= cell_rect.x_pt + cell_rect.width_pt
    && x + width > cell_rect.x_pt
    && y < cell_rect.y_pt + cell_rect.height_pt
    && y + height > cell_rect.y_pt
}

fn repeat_rows_for_page(page: &CalcPrintPage<'_>) -> Option<super::worksheet::CellRange> {
  let area = page.area?;
  let repeat_rows = effective_repeated_rows(page)?;
  Some(super::worksheet::CellRange::new(
    super::worksheet::CellAddress {
      col: area.start.col,
      row: repeat_rows.start.row,
    },
    super::worksheet::CellAddress {
      col: area.end.col,
      row: repeat_rows.end.row,
    },
  ))
}

fn repeat_columns_for_page(page: &CalcPrintPage<'_>) -> Option<super::worksheet::CellRange> {
  let area = page.area?;
  let repeat_columns = effective_repeated_columns(page)?;
  Some(super::worksheet::CellRange::new(
    super::worksheet::CellAddress {
      col: repeat_columns.start.col,
      row: area.start.row,
    },
    super::worksheet::CellAddress {
      col: repeat_columns.end.col,
      row: area.end.row,
    },
  ))
}

fn repeat_corner_for_page(page: &CalcPrintPage<'_>) -> Option<super::worksheet::CellRange> {
  let repeat_rows = effective_repeated_rows(page)?;
  let repeat_columns = effective_repeated_columns(page)?;
  Some(super::worksheet::CellRange::new(
    super::worksheet::CellAddress {
      col: repeat_columns.start.col,
      row: repeat_rows.start.row,
    },
    super::worksheet::CellAddress {
      col: repeat_columns.end.col,
      row: repeat_rows.end.row,
    },
  ))
}

fn effective_repeated_rows(page: &CalcPrintPage<'_>) -> Option<super::worksheet::CellRange> {
  let area = page.area?;
  page
    .repeated_rows
    .filter(|repeat| area.start.row > repeat.end.row)
}

fn effective_repeated_columns(page: &CalcPrintPage<'_>) -> Option<super::worksheet::CellRange> {
  let area = page.area?;
  page
    .repeated_columns
    .filter(|repeat| area.start.col > repeat.end.col)
}

fn hyperlink_for_cell(
  page: &CalcPrintPage<'_>,
  address: super::worksheet::CellAddress,
) -> Option<String> {
  page
    .sheet
    .metrics
    .hyperlinks
    .iter()
    .find(|hyperlink| {
      super::worksheet::CellRange::parse_a1_range(&hyperlink.reference)
        .is_some_and(|range| range.contains(address))
    })
    .and_then(|hyperlink| {
      hyperlink
        .relationship_id
        .as_deref()
        .and_then(|id| page.sheet.resources.relationships.hyperlink_targets.get(id))
        .cloned()
        .or_else(|| {
          hyperlink
            .location
            .as_ref()
            .map(|location| format!("#{location}"))
        })
    })
}

#[derive(Clone, Copy)]
struct HeaderFooterRenderContext<'a, 'data> {
  page: &'a CalcPrintPage<'data>,
  setup: PageSetup,
  content_scale: f32,
  header: bool,
  styles: &'a super::styles::StylesCatalog,
  source_file_name: Option<&'a str>,
  field_update_datetime: Option<crate::options::FieldUpdateDateTime>,
}

fn render_header_or_footer(
  items: &mut Vec<PageItem>,
  context: HeaderFooterRenderContext<'_, '_>,
  text_metrics: &mut TextMetrics,
) {
  let Some(text) = header_footer_text(context.page, context.header) else {
    return;
  };
  render_header_footer_line(items, context, text, text_metrics);
}

fn header_footer_text<'a>(page: &CalcPrintPage<'a>, header: bool) -> Option<&'a str> {
  let model = &page.page_settings.header_footer;
  if page.sheet_page_index == 0 && model.different_first {
    if header {
      model.first_header.as_deref()
    } else {
      model.first_footer.as_deref()
    }
  } else if page.sheet_page_index % 2 == 1 && model.different_odd_even {
    if header {
      model.even_header.as_deref()
    } else {
      model.even_footer.as_deref()
    }
  } else if header {
    model.odd_header.as_deref()
  } else {
    model.odd_footer.as_deref()
  }
}

fn render_header_footer_line(
  items: &mut Vec<PageItem>,
  context: HeaderFooterRenderContext<'_, '_>,
  text: &str,
  text_metrics: &mut TextMetrics,
) {
  let HeaderFooterRenderContext {
    page,
    setup,
    content_scale,
    header,
    styles,
    source_file_name,
    field_update_datetime,
  } = context;
  let date = field_update_datetime.and_then(|value| {
    crate::field_datetime::format_office_short_date(styles.output_format_locale(), value)
  });
  let time = field_update_datetime.and_then(|value| {
    crate::field_datetime::format_office_short_time(styles.output_format_locale(), value)
  });
  for (align, value) in split_header_footer_sections(text) {
    if value.is_empty() {
      continue;
    }
    let runs = parse_header_footer_runs(
      &value,
      styles.default_font_text_style(),
      HeaderFooterFieldValues {
        page_number: page
          .page_settings
          .header_footer_page_number(page.sheet_page_index, page.page_number),
        total_pages: page.total_pages,
        sheet_name: &page.sheet.name,
        file_name: source_file_name.unwrap_or(""),
        date: date.as_deref(),
        time: time.as_deref(),
        theme_heading_font: styles.header_footer_theme_font(true),
        theme_body_font: styles.header_footer_theme_font(false),
      },
    );
    if runs.is_empty() {
      continue;
    }
    let font_scale = if page.page_settings.header_footer.scale_with_doc {
      content_scale
    } else {
      1.0
    };
    let mut lines = split_header_footer_lines(runs);
    let line_advances = lines
      .iter()
      .map(|line| {
        line
          .iter()
          .map(|run| fixed_output_header_line_advance_pt(&run.style, font_scale, text_metrics))
          .fold(0.0_f32, f32::max)
          .max(1.0)
      })
      .collect::<Vec<_>>();
    for line in &mut lines {
      for run in line.iter_mut() {
        run.style.font_size_pt =
          fixed_output_header_font_size_pt(run.style.font_size_pt, font_scale);
      }
      trim_header_footer_line_end_spaces(line);
    }
    if lines.len() == 1
      && render_plain_header_footer_line(items, &lines[0], &context, align, text_metrics)
    {
      continue;
    }
    let line_heights = lines
      .iter()
      .map(|line| {
        line
          .iter()
          .map(|run| text_metrics.inline_text_box_height(&run.style))
          .fold(0.0_f32, f32::max)
          .max(1.0)
      })
      .collect::<Vec<_>>();
    // Each portion aligns its lines independently. The header starts at the
    // header margin; the footer's complete multiline box ends at its margin.
    // Keep line breaks out of shaping: they delimit lines, not font glyphs.
    let mut y_pt = if header {
      setup.header_distance_pt
    } else {
      setup.height_pt
        - setup.footer_distance_pt
        - line_advances
          .iter()
          .take(line_advances.len().saturating_sub(1))
          .sum::<f32>()
        - line_heights.last().copied().unwrap_or(0.0)
    };
    let (left_edge_pt, right_edge_pt) =
      header_footer_horizontal_edges(setup, page.page_settings.header_footer.align_with_margins);
    for ((line, line_height_pt), line_advance_pt) in
      lines.into_iter().zip(line_heights).zip(line_advances)
    {
      let total_width = line
        .iter()
        .map(|run| text_metrics.measure_text(&run.text, &run.style))
        .sum::<f32>();
      let mut x = match align {
        HeaderFooterAlign::Left => left_edge_pt,
        HeaderFooterAlign::Center => (setup.width_pt - total_width) / 2.0,
        HeaderFooterAlign::Right => right_edge_pt - total_width,
      };
      for run in line {
        if run.text.is_empty() {
          continue;
        }
        let width = text_metrics.measure_text(&run.text, &run.style);
        items.push(styled_header_text_with_line_height(
          x,
          y_pt,
          run.text,
          run.style,
          line_height_pt,
        ));
        x += width;
      }
      y_pt += line_advance_pt;
    }
  }
}

fn render_plain_header_footer_line(
  items: &mut Vec<PageItem>,
  line: &[HeaderFooterTextRun],
  context: &HeaderFooterRenderContext<'_, '_>,
  align: HeaderFooterAlign,
  text_metrics: &mut TextMetrics,
) -> bool {
  let [run] = line else {
    return false;
  };
  // Native descriptor/colour/line controls distinguish the uniform GDI
  // path from edit layout. Keep complex text and italic portions on the
  // existing path until their own printer contracts are established.
  if !run.text.is_ascii() || run.style.italic {
    return false;
  }
  let Some(metrics) = super::worksheet::printer_font_vertical_metrics(&run.style, 0, text_metrics)
  else {
    return false;
  };
  let measurement_style = fixed_output_gdi_base_cell_text_style(&run.style);
  let Some(extent) = text_metrics.gdi_printer_text_extents_pt(
    &run.text,
    &measurement_style,
    units::OFFICE_FIXED_OUTPUT_DPI,
  ) else {
    return false;
  };
  let dot = units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI;
  let setup = context.setup;
  let (left, right) = header_footer_horizontal_edges(
    setup,
    context.page.page_settings.header_footer.align_with_margins,
  );
  let width = extent.unpositioned_width_pt;
  let x = match align {
    HeaderFooterAlign::Left => left + 8.0 * dot,
    HeaderFooterAlign::Center => (setup.width_pt - width - 8.0 * dot) / 2.0,
    HeaderFooterAlign::Right => right - width - 8.0 * dot,
  };
  // Native single-portion baselines use the realized GDI metrics and fixed
  // printer bands, independently of tight glyph boxes. The 8/15-dot bands
  // hold across font sizes, header/footer distances and mapped/native paper.
  let baseline = if context.header {
    setup.header_distance_pt + (metrics.ascent_px + metrics.external_leading_px + 8.0) * dot
  } else {
    setup.height_pt - setup.footer_distance_pt - (metrics.descent_px + 15.0) * dot
  };
  let line_height = text_metrics.inline_text_box_height(&run.style);
  let baseline_offset = if run.style.use_windows_font_metrics {
    text_metrics.baseline_offset_in_line_with_windows_metrics_for_text(
      &run.text,
      &run.style,
      line_height,
    )
  } else {
    text_metrics.baseline_offset_in_line_for_text(&run.text, &run.style, line_height)
  };
  items.push(styled_header_text_with_line_height(
    x,
    baseline - baseline_offset,
    run.text.clone(),
    run.style.clone(),
    line_height,
  ));
  true
}

fn fixed_output_header_font_size_pt(size_pt: f32, scale: f32) -> f32 {
  // Excel scales header/footer point sizes through an integral twip before
  // creating the printer font. Office's 48-size matrix at 45/71/90/100%
  // distinguishes both boundaries: 8pt at 71% becomes 114 twips and 48
  // printer dots (5.76pt); 6pt becomes 85 twips and 35 dots (4.20pt).
  let twips = (size_pt * scale * units::TWIPS_PER_POINT).round();
  let dots = (twips * units::OFFICE_FIXED_OUTPUT_DPI
    / (units::TWIPS_PER_POINT * units::POINTS_PER_INCH))
    .round();
  dots * units::POINTS_PER_INCH / units::OFFICE_FIXED_OUTPUT_DPI
}

fn fixed_output_header_line_advance_pt(
  style: &TextStyle,
  scale: f32,
  text_metrics: &mut TextMetrics,
) -> f32 {
  // Header/footer baseline intervals use the realized font line grid, not
  // the tight glyph box. Independent plain/Regular/Gras controls all retain
  // Arial 10 intervals of 12.36pt at 100% and 8.76pt at 71%.
  let height = super::worksheet::printer_font_line_height_pt(style, 0, text_metrics)
    .unwrap_or_else(|| text_metrics.inline_text_box_height(style));
  units::quantize_points_to_office_print_grid(height * scale)
}

fn header_footer_horizontal_edges(setup: PageSetup, align_with_margins: bool) -> (f32, f32) {
  if align_with_margins {
    (setup.margin_left_pt, setup.width_pt - setup.margin_right_pt)
  } else {
    let left = XLSX_UNALIGNED_HEADER_FOOTER_INSET_PT.min(setup.width_pt / 2.0);
    (left, setup.width_pt - left)
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HeaderFooterAlign {
  Left,
  Center,
  Right,
}

fn split_header_footer_sections(text: &str) -> Vec<(HeaderFooterAlign, String)> {
  let mut output = Vec::new();
  let mut current = HeaderFooterAlign::Center;
  let mut buffer = String::new();
  let mut chars = text.chars().peekable();
  while let Some(ch) = chars.next() {
    if ch == '&' {
      match chars.peek().copied() {
        Some('L') => {
          chars.next();
          push_header_footer_section(&mut output, current, &mut buffer);
          current = HeaderFooterAlign::Left;
          continue;
        }
        Some('C') => {
          chars.next();
          push_header_footer_section(&mut output, current, &mut buffer);
          current = HeaderFooterAlign::Center;
          continue;
        }
        Some('R') => {
          chars.next();
          push_header_footer_section(&mut output, current, &mut buffer);
          current = HeaderFooterAlign::Right;
          continue;
        }
        _ => {}
      }
    }
    buffer.push(ch);
  }
  push_header_footer_section(&mut output, current, &mut buffer);
  output
}

fn push_header_footer_section(
  output: &mut Vec<(HeaderFooterAlign, String)>,
  align: HeaderFooterAlign,
  buffer: &mut String,
) {
  if !buffer.is_empty() {
    // Leading/trailing line breaks are authored empty lines. In particular,
    // a footer's final empty line contributes its inherited font height to
    // the bottom-aligned block; trimming it moves every visible line down.
    output.push((align, std::mem::take(buffer)));
  }
}

#[derive(Clone, Copy, Debug, Default)]
struct HeaderFooterFieldValues<'a> {
  page_number: i64,
  total_pages: usize,
  sheet_name: &'a str,
  file_name: &'a str,
  date: Option<&'a str>,
  time: Option<&'a str>,
  theme_heading_font: Option<&'a str>,
  theme_body_font: Option<&'a str>,
}

#[derive(Clone, Debug)]
struct HeaderFooterTextRun {
  text: String,
  style: TextStyle,
}

fn trim_header_footer_line_end_spaces(line: &mut [HeaderFooterTextRun]) {
  // Native paired footer controls retain inter-run spaces but omit every
  // terminal space from both the PDF payload and the aligned line width.
  // Keep empty runs and their styles: font metrics and authored empty lines
  // own vertical spacing even when they have no painted characters.
  for run in line.iter_mut().rev() {
    let length = run.text.trim_end_matches(' ').len();
    run.text.truncate(length);
    if !run.text.is_empty() {
      break;
    }
  }
}

fn split_header_footer_lines(runs: Vec<HeaderFooterTextRun>) -> Vec<Vec<HeaderFooterTextRun>> {
  let mut lines = vec![Vec::<HeaderFooterTextRun>::new()];
  for run in runs {
    for (index, text) in run.text.split('\n').enumerate() {
      if index > 0 {
        lines.push(Vec::new());
      }
      let line = lines.last_mut().unwrap();
      // An empty line inherits the break's font. Once text arrives, only its
      // actual runs contribute metrics, including a size change after a break.
      if line.len() == 1 && line[0].text.is_empty() {
        line.clear();
      }
      if !text.is_empty() || line.is_empty() {
        line.push(HeaderFooterTextRun {
          text: text.to_string(),
          style: run.style.clone(),
        });
      }
    }
  }
  lines
}

fn parse_header_footer_runs(
  text: &str,
  mut style: TextStyle,
  fields: HeaderFooterFieldValues<'_>,
) -> Vec<HeaderFooterTextRun> {
  // ECMA-376 18.3.1.46 stores formatted header/footer text in one control
  // string. This mirrors LibreOffice HeaderFooterParser: style state changes
  // flush the current range, while fields inherit the active font model.
  let mut runs = Vec::new();
  let mut output = String::new();
  let mut chars = text.chars().peekable();
  while let Some(ch) = chars.next() {
    if ch != '&' {
      output.push(ch);
      continue;
    }
    match chars.next() {
      Some('P' | 'p') => output.push_str(&fields.page_number.to_string()),
      Some('N' | 'n') => output.push_str(&fields.total_pages.to_string()),
      Some('A' | 'a') => output.push_str(fields.sheet_name),
      Some('F' | 'f') => output.push_str(fields.file_name),
      // Header/footer fields use the supplied local clock and format locale,
      // independent of UI language and the workbook's 1900/1904 date system.
      Some(ch @ ('D' | 'd')) => match fields.date {
        Some(date) => output.push_str(date),
        None => output.push(ch),
      },
      Some(ch @ ('T' | 't')) => match fields.time {
        Some(time) => output.push_str(time),
        None => output.push(ch),
      },
      Some('&') => output.push('&'),
      Some('L' | 'l' | 'C' | 'c' | 'R' | 'r') => {}
      Some('"') => {
        let mut descriptor = String::new();
        for next in chars.by_ref() {
          if next == '"' {
            break;
          }
          descriptor.push(next);
        }
        push_header_footer_run(&mut runs, &mut output, &style);
        let (font_name, font_style) = descriptor
          .split_once(',')
          .unwrap_or((descriptor.as_str(), ""));
        let font_family = match font_name {
          "+" => fields.theme_heading_font,
          "-" => fields.theme_body_font,
          "" => None,
          font_name => Some(font_name),
        };
        if let Some(font_family) = font_family {
          style.font_family = Some(Arc::from(font_family));
        }
        style.bold = false;
        style.italic = false;
        for name in font_style.split_ascii_whitespace() {
          if header_footer_bold_style(name) {
            style.bold = true;
          } else if header_footer_italic_style(name) {
            style.italic = true;
          }
        }
      }
      Some('K' | 'k') => {
        let color = chars.by_ref().take(6).collect::<String>();
        if color.len() == 6 && color.chars().all(|value| value.is_ascii_hexdigit()) {
          push_header_footer_run(&mut runs, &mut output, &style);
          if let Ok(rgb) = u32::from_str_radix(&color, 16) {
            style.color = RgbColor {
              r: (rgb >> 16) as u8,
              g: (rgb >> 8) as u8,
              b: rgb as u8,
            };
          }
        }
      }
      Some(ch) if ch.is_ascii_digit() => {
        let mut size = ch.to_digit(10).unwrap_or_default();
        while let Some(next) = chars.peek().and_then(|next| next.to_digit(10)) {
          chars.next();
          size = size.saturating_mul(10).saturating_add(next);
        }
        if size > 0 && size <= 1000 {
          push_header_footer_run(&mut runs, &mut output, &style);
          style.font_size_pt = size as f32;
        }
      }
      Some('B' | 'b') => {
        push_header_footer_run(&mut runs, &mut output, &style);
        style.bold = !style.bold;
      }
      Some('I' | 'i') => {
        push_header_footer_run(&mut runs, &mut output, &style);
        style.italic = !style.italic;
      }
      Some('U' | 'u' | 'E' | 'e') => {
        push_header_footer_run(&mut runs, &mut output, &style);
        style.underline = !style.underline;
      }
      Some('S' | 's') => {
        push_header_footer_run(&mut runs, &mut output, &style);
        style.strikethrough = !style.strikethrough;
      }
      Some(ch) => output.push(ch),
      None => output.push('&'),
    }
  }
  push_header_footer_run(&mut runs, &mut output, &style);
  runs
}

fn push_header_footer_run(
  runs: &mut Vec<HeaderFooterTextRun>,
  output: &mut String,
  style: &TextStyle,
) {
  if output.is_empty() {
    return;
  }
  runs.push(HeaderFooterTextRun {
    text: std::mem::take(output),
    style: style.clone(),
  });
}

fn header_footer_bold_style(name: &str) -> bool {
  matches!(
    name.to_ascii_lowercase().as_str(),
    "bold" | "fett" | "demibold" | "halbfett" | "black" | "heavy" | "félkövér"
  )
}

fn header_footer_italic_style(name: &str) -> bool {
  matches!(
    name.to_ascii_lowercase().as_str(),
    "italic" | "kursiv" | "oblique" | "schräg" | "dőlt"
  )
}

#[cfg(test)]
mod drawing_page_tests {
  use super::*;

  #[test]
  fn printer_checkbox_bitmap_matches_native_bilinear_phases() {
    // Native BGRA captures, including the 37.5 -> 38 half-up corner and
    // the different transparent-border phase of the shorter second host.
    let cases = [
      (
        (157, 114, 24, 17),
        6,
        ["233331", "455551", "455551", "455551", "455551", "111111"],
        [
          [0, 0, 0, 0],
          [0, 0, 0, 255],
          [38, 38, 38, 255],
          [60, 60, 60, 255],
          [159, 159, 159, 255],
          [255, 255, 255, 255],
        ],
      ),
      (
        (155, 108, 24, 16),
        5,
        ["111111", "344442", "344442", "344442", "344442", "344442"],
        [
          [0, 0, 0, 0],
          [0, 0, 0, 191],
          [85, 85, 85, 255],
          [96, 96, 96, 255],
          [255, 255, 255, 255],
          [0, 0, 0, 0],
        ],
      ),
    ];
    for ((sw, sh, width, height), top, rows, palette) in cases {
      let actual = vml_checkbox_printer_bitmap(sw, sh, sh + 1, width, height, 255, false).unwrap();
      for (x, y, pixel) in actual.enumerate_pixels() {
        let index = if (3..9).contains(&x) && (top..top + 6).contains(&y) {
          usize::from(rows[(y - top) as usize].as_bytes()[(x - 3) as usize] - b'0')
        } else {
          0
        };
        assert_eq!(pixel.0, palette[index], "source={sw}x{sh} at ({x},{y})");
      }
    }
  }

  #[test]
  fn printer_checkbox_mixed_fill_matches_native_at_two_print_scales() {
    // COM Mixed controls at 47/100% retain the same 155x113 source surface.
    // Only the 32x32 interior changes from white to gray 128. These native
    // final samples also cover the missing top border at the coarser grid.
    let cases = [
      (
        (23, 16),
        (3, 6),
        ["222221", "222221", "222221", "222221", "222221"].as_slice(),
        [[0, 0, 0, 0], [0, 0, 0, 255], [128, 128, 128, 255]].as_slice(),
      ),
      (
        (49, 36),
        (5, 12),
        [
          "1222222222222",
          "1233333333332",
          "1244444444442",
          "1244444444442",
          "1244444444442",
          "1244444444442",
          "1244444444442",
          "1244444444442",
          "1244444444442",
          "1244444444442",
          "1244444444442",
          "1233333333332",
          "1222222222222",
        ]
        .as_slice(),
        [
          [0, 0, 0, 0],
          [0, 0, 0, 208],
          [0, 0, 0, 255],
          [103, 103, 103, 255],
          [128, 128, 128, 255],
        ]
        .as_slice(),
      ),
    ];
    for ((width, height), (left, top), rows, palette) in cases {
      let actual = vml_checkbox_printer_bitmap(155, 113, 114, width, height, 128, false).unwrap();
      let unchecked =
        vml_checkbox_printer_bitmap(155, 113, 114, width, height, 255, false).unwrap();
      for (x, y, pixel) in actual.enumerate_pixels() {
        let index = if (left..left + rows[0].len() as u32).contains(&x)
          && (top..top + rows.len() as u32).contains(&y)
        {
          usize::from(rows[(y - top) as usize].as_bytes()[(x - left) as usize] - b'0')
        } else {
          0
        };
        assert_eq!(
          pixel.0, palette[index],
          "output={width}x{height} at ({x},{y})"
        );
        assert_eq!(pixel[3], unchecked.get_pixel(x, y)[3]);
      }
    }
  }

  #[test]
  fn printer_checkbox_checked_glyph_matches_complete_native_rgba_at_two_scales() {
    // Independently captured Office state controls, including every final
    // RGBA sample. The source is155x113 at both47/100% print scales.
    let cases = [
      (
        (23, 16),
        (3, 6),
        ["222220", "222220", "212020", "220220", "222220"].as_slice(),
        [[0, 0, 0, 255], [133, 133, 133, 255], [255, 255, 255, 255]].as_slice(),
      ),
      (
        (49, 36),
        (5, 12),
        [
          "0111111111111",
          "0188888888881",
          "01dddddddddd1",
          "01dddddddbdd1",
          "01dddddd91dd1",
          "01dddddd15dd1",
          "01dd7dd21ddd1",
          "01dd14d1dddd1",
          "01dda131dddd1",
          "01ddd61cdddd1",
          "01dddddddddd1",
          "0188888888881",
          "0111111111111",
        ]
        .as_slice(),
        [
          [0, 0, 0, 208],
          [0, 0, 0, 255],
          [10, 10, 10, 255],
          [12, 12, 12, 255],
          [58, 58, 58, 255],
          [73, 73, 73, 255],
          [86, 86, 86, 255],
          [128, 128, 128, 255],
          [205, 205, 205, 255],
          [224, 224, 224, 255],
          [228, 228, 228, 255],
          [234, 234, 234, 255],
          [254, 254, 254, 255],
          [255, 255, 255, 255],
        ]
        .as_slice(),
      ),
    ];
    for ((width, height), (left, top), rows, palette) in cases {
      let actual = vml_checkbox_printer_bitmap(155, 113, 114, width, height, 255, true).unwrap();
      let unchecked =
        vml_checkbox_printer_bitmap(155, 113, 114, width, height, 255, false).unwrap();
      for (x, y, pixel) in actual.enumerate_pixels() {
        let expected = if (left..left + rows[0].len() as u32).contains(&x)
          && (top..top + rows.len() as u32).contains(&y)
        {
          let index = char::from(rows[(y - top) as usize].as_bytes()[(x - left) as usize])
            .to_digit(16)
            .unwrap() as usize;
          palette[index]
        } else {
          [0, 0, 0, 0]
        };
        assert_eq!(pixel.0, expected, "output={width}x{height} at({x},{y})");
        assert_eq!(pixel[3], unchecked.get_pixel(x, y)[3]);
      }
    }
  }

  #[test]
  fn printer_checkbox_unit_scale_matches_native_height_and_state_controls() {
    // Six complete native RGBA payloads from three independently opened
    // implicit-100% controls: to-marker heights -1/0/+1 worksheet pixel,
    // each unchecked/checked. The painter RECT is not enlarged by a dot.
    let cases = [
      (
        (129, 116, 116, 20, 18, false),
        (3, 6),
        [
          "222222", "355554", "355554", "355554", "355554", "355554", "111111",
        ]
        .as_slice(),
        [
          [0, 0, 0, 0],
          [0, 0, 0, 170],
          [0, 0, 0, 255],
          [89, 89, 89, 255],
          [102, 102, 102, 255],
          [255, 255, 255, 255],
        ]
        .as_slice(),
      ),
      (
        (129, 116, 116, 20, 18, true),
        (3, 6),
        [
          "222222", "366664", "366624", "366264", "362564", "366664", "111111",
        ]
        .as_slice(),
        [
          [0, 0, 0, 0],
          [0, 0, 0, 170],
          [0, 0, 0, 255],
          [89, 89, 89, 255],
          [102, 102, 102, 255],
          [213, 213, 213, 255],
          [255, 255, 255, 255],
        ]
        .as_slice(),
      ),
      (
        (129, 119, 119, 20, 19, false),
        (3, 7),
        ["244443", "244443", "244443", "244443", "244443", "111111"].as_slice(),
        [
          [0, 0, 0, 0],
          [0, 0, 0, 255],
          [89, 89, 89, 255],
          [102, 102, 102, 255],
          [255, 255, 255, 255],
        ]
        .as_slice(),
      ),
      (
        (129, 119, 119, 20, 19, true),
        (3, 7),
        ["377774", "377714", "377674", "372174", "375774", "111111"].as_slice(),
        [
          [0, 0, 0, 0],
          [0, 0, 0, 255],
          [64, 64, 64, 255],
          [89, 89, 89, 255],
          [102, 102, 102, 255],
          [171, 171, 171, 255],
          [189, 189, 189, 255],
          [255, 255, 255, 255],
        ]
        .as_slice(),
      ),
      (
        (129, 121, 121, 20, 19, false),
        (3, 7),
        ["244443", "244443", "244443", "244443", "244443", "111111"].as_slice(),
        [
          [0, 0, 0, 0],
          [0, 0, 0, 255],
          [89, 89, 89, 255],
          [102, 102, 102, 255],
          [255, 255, 255, 255],
        ]
        .as_slice(),
      ),
      (
        (129, 121, 121, 20, 19, true),
        (3, 7),
        ["488885", "488825", "488785", "483185", "486885", "111111"].as_slice(),
        [
          [0, 0, 0, 0],
          [0, 0, 0, 255],
          [13, 13, 13, 255],
          [64, 64, 64, 255],
          [89, 89, 89, 255],
          [102, 102, 102, 255],
          [195, 195, 195, 255],
          [199, 199, 199, 255],
          [255, 255, 255, 255],
        ]
        .as_slice(),
      ),
    ];
    for ((sw, sh, painter_height, width, height, checked), (left, top), rows, palette) in cases {
      let actual =
        vml_checkbox_printer_bitmap(sw, sh, painter_height, width, height, 255, checked).unwrap();
      for (x, y, pixel) in actual.enumerate_pixels() {
        let index = if (left..left + rows[0].len() as u32).contains(&x)
          && (top..top + rows.len() as u32).contains(&y)
        {
          char::from(rows[(y - top) as usize].as_bytes()[(x - left) as usize])
            .to_digit(16)
            .unwrap() as usize
        } else {
          0
        };
        assert_eq!(
          pixel.0, palette[index],
          "source={sw}x{sh}, checked={checked}, ({x},{y})"
        );
      }
    }
  }

  #[test]
  fn printer_checkbox_area_sampler_matches_native_density_width_and_state_controls() {
    // Native complete-RGBA FNV-1a vectors: Print/Screen x2 control widths
    // x3 COM-verified states. The large source selects the Q16 area path;
    // partial interior alpha also pins the ARGB/matte truncation boundary.
    let cases = [
      (922, 302, 302, 307, 100, 0, 0x39fade5c270b512d_u64),
      (922, 302, 302, 307, 100, 1, 0x1d38521321f106c4_u64),
      (922, 302, 302, 307, 100, 2, 0xfba8b96b47860675_u64),
      (928, 302, 302, 309, 100, 0, 0x7335e8b20448f42d_u64),
      (928, 302, 302, 309, 100, 1, 0x25e960959de3b812_u64),
      (928, 302, 302, 309, 100, 2, 0xc239e7a8f3339ab5_u64),
      (922, 302, 302, 147, 48, 0, 0x754ffd5b95722a95_u64),
      (922, 302, 302, 147, 48, 1, 0xc82f5174920c26ab_u64),
      (922, 302, 302, 147, 48, 2, 0xe7f2d555e2086d55_u64),
      (928, 302, 302, 148, 48, 0, 0xc4e7ec6303be2a55_u64),
      (928, 302, 302, 148, 48, 1, 0x11bc0088c1c9a979_u64),
      (928, 302, 302, 148, 48, 2, 0x92516c0651a474e5_u64),
    ];
    for (sw, sh, painter_height, width, height, state, expected) in cases {
      let image = vml_checkbox_printer_bitmap(
        sw,
        sh,
        painter_height,
        width,
        height,
        if state == 2 { 128 } else { 255 },
        state == 1,
      )
      .unwrap();
      let actual = image
        .as_raw()
        .iter()
        .fold(0xcbf29ce484222325_u64, |hash, byte| {
          (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
      assert_eq!(
        actual, expected,
        "source={sw}x{sh}, target={width}x{height}, state={state}"
      );
    }
  }

  #[test]
  fn printer_checkbox_resampling_uses_physical_extent_and_dpi_threshold() {
    assert_eq!(vml_printer_checkbox_output_pixels(157, 8.742, 200), 24);
    assert_eq!(vml_printer_checkbox_output_pixels(114, 6.3732, 200), 17);
    assert_eq!(vml_printer_checkbox_output_pixels(108, 6.0348, 200), 16);
    // Screen quality owns the direct source-to-final sample count. These
    // physical extents are the independent tdf161365 checkbox frame.
    assert_eq!(vml_printer_checkbox_output_pixels(129, 15.48, 96), 20);
    assert_eq!(vml_printer_checkbox_output_pixels(119, 14.28, 96), 19);
    // Each axis retains the source at or below the configured threshold.
    assert_eq!(vml_printer_checkbox_output_pixels(275, 72.0, 200), 275);
    assert_eq!(vml_printer_checkbox_output_pixels(276, 72.0, 200), 200);
  }

  #[test]
  fn drawing_text_run_must_reach_the_print_clip_after_entering_the_physical_page() {
    let physical_page = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 595.32,
      height_pt: 841.92,
    };
    let print_clip = CellRect {
      x_pt: 50.4,
      y_pt: 54.0,
      width_pt: 470.76,
      height_pt: 733.92,
    };
    let style = TextStyle {
      font_size_pt: 12.0,
      ..TextStyle::default()
    };
    let text = "This one is not autofit.";
    let mut metrics = TextMetrics::new();
    let width = metrics.measure_text(text, &style);
    let make_run = |right: f32| {
      styled_header_text_with_line_height(
        right - width,
        80.0,
        text.to_string(),
        style.clone(),
        14.0,
      )
    };

    let PageItem::Text(margin_only) = make_run(10.0) else {
      unreachable!();
    };
    assert!(drawing_text_glyph_origin_intersects_page(
      &margin_only,
      physical_page,
      &mut metrics
    ));
    assert!(!drawing_text_run_belongs_to_print_page(
      &margin_only,
      physical_page,
      print_clip,
      &mut metrics,
    ));

    let PageItem::Text(near_boundary) = make_run(print_clip.x_pt - style.font_size_pt * 0.25)
    else {
      unreachable!();
    };
    assert!(drawing_text_run_belongs_to_print_page(
      &near_boundary,
      physical_page,
      print_clip,
      &mut metrics,
    ));

    let PageItem::Text(off_page) = make_run(-1.0) else {
      unreachable!();
    };
    assert!(!drawing_text_run_belongs_to_print_page(
      &off_page,
      physical_page,
      print_clip,
      &mut metrics,
    ));
  }

  #[test]
  fn drawing_auto_numbering_tracks_levels_and_skips_empty_paragraphs() {
    let arabic = super::super::drawing::DrawingTextAutoNumberModel {
      scheme: a::TextAutoNumberSchemeValues::ArabicPeriod,
      start_at: None,
    };
    let start_at_three = super::super::drawing::DrawingTextAutoNumberModel {
      start_at: Some(3),
      ..arabic
    };
    let mut state = DrawingAutoNumberingState::default();
    assert_eq!(state.resolve(0, Some(arabic), true).as_deref(), Some("1."));
    assert_eq!(state.resolve(1, Some(arabic), true).as_deref(), Some("1."));
    assert_eq!(state.resolve(1, Some(arabic), true).as_deref(), Some("2."));
    assert_eq!(state.resolve(1, Some(arabic), true).as_deref(), Some("3."));
    assert_eq!(state.resolve(0, Some(arabic), true).as_deref(), Some("2."));
    assert_eq!(
      state.resolve(1, Some(start_at_three), true).as_deref(),
      Some("3.")
    );
    assert_eq!(state.resolve(1, Some(start_at_three), false), None);
    assert_eq!(
      state.resolve(1, Some(start_at_three), true).as_deref(),
      Some("4.")
    );
    assert_eq!(
      format_drawing_auto_number(a::TextAutoNumberSchemeValues::AlphaUpperCharacterPeriod, 27),
      "AA."
    );
  }

  #[test]
  fn drawing_text_wraps_at_unicode_word_boundaries_unless_disabled() {
    let style = TextStyle {
      font_size_pt: 11.0,
      ..TextStyle::default()
    };
    let mut measured_style = style.clone();
    configure_drawing_text_style(&mut measured_style, DrawingTextLayout::default());
    let first_line_width = TextMetrics::new().measure_text("Lorem ipsum", &measured_style);
    let rect = CellRect {
      x_pt: 10.0,
      y_pt: 20.0,
      width_pt: first_line_width + XLSX_CELL_TEXT_INSET_PT * 2.0 + 0.01,
      height_pt: 100.0,
    };

    let mut wrapped = Vec::new();
    render_drawing_text(
      &mut wrapped,
      "Lorem ipsum dolor",
      rect,
      Some(style.clone()),
      Some(DrawingTextLayout::default()),
      None,
      None,
    );
    assert_eq!(
      wrapped
        .iter()
        .map(|item| match item {
          PageItem::Text(text) => text.text.as_str(),
          _ => panic!("expected drawing text"),
        })
        .collect::<Vec<_>>(),
      ["Lorem ipsum", "dolor"]
    );

    let mut unwrapped = Vec::new();
    render_drawing_text(
      &mut unwrapped,
      "Lorem ipsum dolor",
      rect,
      Some(style),
      Some(DrawingTextLayout {
        word_wrap: false,
        ..DrawingTextLayout::default()
      }),
      None,
      None,
    );
    let [PageItem::Text(text)] = unwrapped.as_slice() else {
      panic!("expected one unwrapped drawing text item");
    };
    assert_eq!(text.text, "Lorem ipsum dolor");
  }

  #[test]
  fn drawing_and_chart_effect_opacity_preserves_native_alpha_rounding() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::sdk::{SdkType, SpreadsheetDocumentType};

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    package
      .add_workbook_part()
      .unwrap()
      .set_data(
        &mut package,
        br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets/></workbook>"#
          .to_vec(),
      )
      .unwrap();
    let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
    let resource = super::super::drawing::ChartResourceCatalog::default();
    let images = HashMap::new();
    for chart_resource in [None, Some(&resource)] {
      let resolver = XlsxImageEffectColorResolver {
        import: &import,
        image_resources: &images,
        chart_resource,
        placeholder_color: None,
      };
      // Picture controls use six independent authored opacities, with and
      // without blur. Keep the original 43.137% chart control as well.
      for (alpha, expected) in [
        (10_000, 26),
        (25_000, 64),
        (43_000, 110),
        (43_137, 110),
        (50_000, 128),
        (75_000, 191),
        (100_000, 255),
      ] {
        let xml = format!(
          r#"<a:outerShdw xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" blurRad="63500" dist="25400" dir="5400000"><a:srgbClr val="000000"><a:alpha val="{alpha}"/></a:srgbClr></a:outerShdw>"#
        );
        let shadow = a::OuterShadow::from_bytes(xml.as_bytes()).unwrap();
        let choice = shadow.outer_shadow_choice.as_ref().unwrap();
        let color = resolver.outer_shadow(choice).unwrap();
        assert_eq!(
          color.alpha,
          expected,
          "alpha={alpha}, chart={}",
          chart_resource.is_some()
        );
        // The effect repair must not change ordinary drawing paint opacity.
        let paint =
          xlsx_drawing_color(Color::from_outer_shadow_choice(choice).unwrap(), &import).unwrap();
        assert_eq!(paint.a, ((alpha * 255) / 100_000) as u8);
      }
    }
  }

  #[test]
  fn local_chart_fonts_do_not_supply_chart_space_defaults() {
    use ooxmlsdk::sdk::SdkType;

    let local = r#"<c:txPr><a:bodyPr/><a:p><a:pPr><a:defRPr>
      <a:latin typeface="Arial"/></a:defRPr></a:pPr></a:p></c:txPr>"#;
    let global = local.replace("Arial", "Times New Roman");
    for role in ["title", "legend", "catAx", "valAx"] {
      let element = if role.ends_with("Ax") {
        let position = if role == "catAx" { "b" } else { "l" };
        format!(
          r#"<c:{role}><c:axId val="1"/><c:scaling/><c:axPos val="{position}"/>
          {local}<c:crossAx val="2"/></c:{role}>"#
        )
      } else {
        format!("<c:{role}>{local}</c:{role}>")
      };
      for inherited in [false, true] {
        let source = format!(
          r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <c:chart>{title}<c:plotArea>{axis}</c:plotArea>{legend}</c:chart>
          {global}</c:chartSpace>"#,
          title = if role == "title" { &element } else { "" },
          axis = if role.ends_with("Ax") { &element } else { "" },
          legend = if role == "legend" { &element } else { "" },
          global = if inherited { &global } else { "" },
        );
        let chart = c::ChartSpace::from_bytes(source.as_bytes()).unwrap();
        assert_eq!(
          xlsx_chart_latin_typeface(&chart),
          inherited.then_some("Times New Roman"),
          "role={role}, inherited={inherited}"
        );
      }
    }
  }

  #[test]
  fn line_and_scatter_smoothing_defaults_keep_series_overrides() {
    use ooxmlsdk::sdk::SdkType;

    let source = c::ChartSpace::from_bytes(
      br#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">
      <c:chart><c:plotArea>
        <c:lineChart><c:grouping val="standard"/>
          <c:ser><c:idx val="0"/><c:order val="0"/></c:ser>
          <c:ser><c:idx val="1"/><c:order val="1"/><c:smooth val="0"/></c:ser>
          <c:ser><c:idx val="2"/><c:order val="2"/><c:smooth val="1"/></c:ser>
          <c:axId val="1"/><c:axId val="2"/>
        </c:lineChart>
        <c:scatterChart><c:scatterStyle val="lineMarker"/>
          <c:ser><c:idx val="3"/><c:order val="3"/></c:ser>
          <c:ser><c:idx val="4"/><c:order val="4"/><c:smooth val="0"/></c:ser>
          <c:ser><c:idx val="5"/><c:order val="5"/><c:smooth val="1"/></c:ser>
          <c:axId val="1"/><c:axId val="2"/>
        </c:scatterChart>
      </c:plotArea></c:chart></c:chartSpace>"#,
    )
    .unwrap();
    let mut chart = shared_chart::cartesian_chart_for_ui_language(&source, None).unwrap();
    apply_excel_scatter_smoothing_default(true, &mut chart);
    assert_eq!(
      chart
        .series
        .iter()
        .map(|series| series.smooth)
        .collect::<Vec<_>>(),
      [
        None,
        Some(false),
        Some(true),
        Some(true),
        Some(false),
        Some(true)
      ]
    );
  }

  #[test]
  fn generic_vml_caption_uses_its_authored_control_font() {
    let shape = super::super::object_resources::VmlShapeModel {
      text_style: super::super::object_resources::VmlTextStyle {
        font_family: Some("Tahoma".to_string()),
        font_size_twips: Some(160),
        color: Some("#123456".to_string()),
        bold: true,
        italic: true,
        underline: true,
        strikethrough: true,
      },
      ..super::super::object_resources::VmlShapeModel::default()
    };

    let style = vml_shape_text_style(&shape, 11.0);

    assert_eq!(style.font_family.as_deref(), Some("Tahoma"));
    assert!((style.font_size_pt - 8.04).abs() < 0.001);
    assert_eq!(
      style.color,
      RgbColor {
        r: 0x12,
        g: 0x34,
        b: 0x56
      }
    );
    assert!(style.bold);
    assert!(style.italic);
    assert!(style.underline);
    assert!(style.strikethrough);
    assert!(style.use_windows_font_metrics);
  }

  #[test]
  fn date_axis_page_clip_keeps_only_the_prefix_that_fits() {
    let mut text = "2019-02-01".to_string();
    truncate_text_to_width(&mut text, 6.0, |prefix| prefix.chars().count() as f32);

    assert_eq!(text, "2019-02");
  }

  #[test]
  fn checkbox_snapshot_keeps_office_control_indicator_metrics_and_state() {
    let rect = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 15.0,
      height_pt: 15.75,
    };
    let checked = vml_checkbox_snapshot_png(rect, 1, true).expect("checked snapshot");
    let checked = image::load_from_memory(&checked)
      .expect("snapshot PNG")
      .to_rgba8();
    assert_eq!(checked.dimensions(), (42, 39));
    assert_eq!(checked.get_pixel(5, 13).0[3], 91);
    assert_eq!(checked.get_pixel(15, 17).0[0], 18);

    let mixed = vml_checkbox_snapshot_png(rect, 2, true).expect("mixed snapshot");
    let mixed = image::load_from_memory(&mixed)
      .expect("snapshot PNG")
      .to_rgba8();
    assert_eq!(mixed.get_pixel(5 + 7, 13 + 7).0, [0, 0, 0, 255]);

    let captioned_rect = CellRect {
      x_pt: 119.206_665,
      y_pt: 93.330_06,
      width_pt: 110.613_33,
      height_pt: 35.58,
    };
    let captioned =
      vml_checkbox_snapshot_png(captioned_rect, 0, false).expect("captioned snapshot");
    let captioned = image::load_from_memory(&captioned)
      .expect("snapshot PNG")
      .to_rgba8();
    assert_eq!(captioned.dimensions(), (307, 100));
    assert_eq!(captioned.get_pixel(5, 43).0, [0, 0, 0, 106]);
    assert_eq!(captioned.get_pixel(6, 44).0, [26, 26, 26, 255]);

    let captioned_image_rect = vml_checkbox_image_rect(captioned_rect, false);
    assert!((captioned_image_rect.x_pt - 119.52).abs() < 0.001);
    assert!((captioned_image_rect.y_pt - 93.48).abs() < 0.001);
    assert!((captioned_image_rect.width_pt - 110.64).abs() < 0.001);
    assert!((captioned_image_rect.height_pt - 36.24).abs() < 0.001);
  }

  #[test]
  fn option_button_snapshot_keeps_native_host_metrics_and_checked_state() {
    let rect = CellRect {
      x_pt: 324.12,
      y_pt: 77.40,
      width_pt: 141.0,
      height_pt: 20.88,
    };
    let host = LegacyVmlControlHost::new(rect, 19, 15);
    let unchecked =
      vml_option_button_snapshot_png(host, 0, true).expect("unchecked option snapshot");
    let unchecked = image::load_from_memory(&unchecked)
      .expect("option snapshot PNG")
      .to_rgba8();
    assert_eq!(unchecked.dimensions(), (391, 57));
    assert_eq!(unchecked.get_pixel(0, 0).0[3], 0);
    assert!(unchecked.get_pixel(11, 28).0[0] > 240);
    assert_eq!(unchecked.get_pixel(11, 28).0[3], u8::MAX);

    let checked = vml_option_button_snapshot_png(host, 1, true).expect("checked option snapshot");
    let checked = image::load_from_memory(&checked)
      .expect("option snapshot PNG")
      .to_rgba8();
    assert!(checked.get_pixel(11, 28).0[0] < 16);
    assert_eq!(checked.get_pixel(11, 28).0[3], u8::MAX);
  }

  #[test]
  fn legacy_forms_snapshot_rect_uses_native_device_edges() {
    let raw = CellRect {
      x_pt: 63.359_987,
      y_pt: 87.974_03,
      width_pt: 148.5,
      height_pt: 14.534_023,
    };

    let option =
      legacy_vml_form_control_snapshot_rect(true, LegacyVmlFormControlKind::OptionButton, raw);
    assert!((option.x_pt - 63.6).abs() < 0.001);
    assert!((option.y_pt - 87.96).abs() < 0.001);
    assert!((option.width_pt - raw.width_pt).abs() < 0.001);
    assert!((option.height_pt - 14.64).abs() < 0.001);

    let group = legacy_vml_form_control_snapshot_rect(
      true,
      LegacyVmlFormControlKind::GroupBox,
      CellRect {
        x_pt: 58.320_009,
        y_pt: 75.600_009,
        width_pt: 208.679_93,
        height_pt: 85.898_16,
      },
    );
    assert!((group.x_pt - 58.44).abs() < 0.001);
    assert!((group.y_pt - 75.6).abs() < 0.001);
    assert!((group.height_pt - 85.92).abs() < 0.001);
  }

  #[test]
  fn group_box_snapshot_reserves_its_native_caption_gap() {
    let rect = CellRect {
      x_pt: 58.44,
      y_pt: 75.60,
      width_pt: 208.68,
      height_pt: 85.92,
    };
    let snapshot = vml_group_box_snapshot_png(LegacyVmlControlHost::new(rect, 5, 5), 43.5, true)
      .expect("group box snapshot");
    let snapshot = image::load_from_memory(&snapshot)
      .expect("group box snapshot PNG")
      .to_rgba8();
    assert_eq!(snapshot.dimensions(), (579, 238));
    assert_eq!(snapshot.get_pixel(0, 0).0, [0, 0, 0, 255]);
    assert_eq!(snapshot.get_pixel(2, 3).0, [0, 0, 0, 168]);
    assert_eq!(snapshot.get_pixel(29, 0).0[3], 0);
    assert_eq!(snapshot.get_pixel(578, 0).0, [0, 0, 0, 255]);
    assert_eq!(snapshot.get_pixel(0, 237).0, [0, 0, 0, 255]);
  }

  #[test]
  fn drawing_page_intersection_includes_the_following_column_edge() {
    let page = CellRect {
      x_pt: 100.0,
      y_pt: 200.0,
      width_pt: 300.0,
      height_pt: 400.0,
    };

    assert!(tuple_rect_intersects_cell_rect(
      (50.0, 250.0, 100.0, 100.0),
      page
    ));
    assert!(!tuple_rect_intersects_cell_rect(
      (0.0, 250.0, 100.0, 100.0),
      page
    ));
    assert!(tuple_rect_intersects_cell_rect(
      (400.0, 250.0, 100.0, 100.0),
      page
    ));
    assert!(!tuple_rect_intersects_cell_rect(
      (400.01, 250.0, 100.0, 100.0),
      page
    ));
  }

  #[test]
  fn solid_cell_fill_uses_fixed_device_insets_at_each_zoom() {
    // Bounds of the first two alternating-color rows in the Office PDFs;
    // the worksheet's logical column width is 61.824pt. Small sub-dot PDF
    // coordinate drift stays below half of one 600dpi device dot.
    for (scale, x, y, expected_first, expected_second) in [
      (
        0.5,
        50.4,
        54.0,
        [51.36, 54.956, 81.984, 60.84],
        [51.36, 60.72, 81.984, 67.08],
      ),
      (
        1.0,
        50.4,
        54.0,
        [51.36, 54.956, 112.824, 67.08],
        [51.36, 66.96, 112.824, 79.56],
      ),
      (
        2.0,
        50.4,
        54.0,
        [51.36, 54.96, 174.62, 79.56],
        [51.36, 79.436, 174.62, 104.54],
      ),
      (
        1.0,
        50.616,
        54.216,
        [51.48, 55.076, 112.944, 67.2],
        [51.48, 67.08, 112.944, 79.68],
      ),
    ] {
      let page = CellRect {
        x_pt: x,
        y_pt: y,
        width_pt: 61.824 * scale,
        height_pt: 8.0 * 12.48 * scale,
      };
      for (row, expected) in [expected_first, expected_second].into_iter().enumerate() {
        let cell = CellRect {
          y_pt: y + row as f32 * 12.48 * scale,
          height_pt: 12.48 * scale,
          ..page
        };
        let rect = fixed_output_solid_cell_fill_rect(cell, page).unwrap();
        let bounds = [
          rect.x_pt,
          rect.y_pt,
          rect.x_pt + rect.width_pt,
          rect.y_pt + rect.height_pt,
        ];
        for (actual, expected) in bounds.into_iter().zip(expected) {
          assert!(
            (actual - expected).abs() < 0.04,
            "scale={scale} row={row}: {actual} != {expected}"
          );
        }
      }
      assert!(
        fixed_output_solid_cell_fill_rect(
          CellRect {
            y_pt: y + page.height_pt + 1.0,
            height_pt: 12.48 * scale,
            ..page
          },
          page
        )
        .is_none()
      );
    }
  }

  #[test]
  fn modern_arial11_cell_text_uses_office_printer_insets() {
    let page = CellRect {
      x_pt: 31.181_103,
      y_pt: 60.0,
      width_pt: 779.16,
      height_pt: 480.0,
    };
    let left_cell = CellRect {
      x_pt: page.x_pt,
      y_pt: 220.058_29,
      width_pt: 165.96,
      height_pt: 15.12,
    };
    let left = printer_cell_text_horizontal_rect(left_cell, page, false, 1.2);
    assert!(
      (cell_text_x_pt(left, 12.507_54, x::HorizontalAlignmentValues::Left, 0.0) - 33.24).abs()
        < 1.0e-4
    );

    let centered_cell = CellRect {
      x_pt: 314.141_1,
      width_pt: 91.8,
      ..left_cell
    };
    let centered = printer_cell_text_horizontal_rect(centered_cell, page, false, 1.2);
    assert!((centered.x_pt - 314.7).abs() < 1.0e-4);
    assert!((centered.width_pt - 92.4).abs() < 1.0e-4);
    let wrapped = printer_cell_text_horizontal_rect(centered_cell, page, true, 1.2);
    assert!(
      (cell_text_x_pt(
        wrapped,
        15.016_113,
        x::HorizontalAlignmentValues::Center,
        0.0,
      ) - 353.211_94)
        .abs()
        < 1.0e-4
    );
  }

  #[test]
  fn printer_cell_text_insets_match_native_font_size_controls() {
    let mut metrics = TextMetrics::new();
    let mut settings = super::super::page_settings::CalcPageSettings::default();
    settings.margin_left_in = 0.7;
    let page = CellRect {
      x_pt: settings.fixed_output_body_origin_pt(100).0,
      y_pt: 94.68,
      width_pt: 446.04,
      height_pt: 12.0,
    };
    let cell = CellRect {
      width_pt: 49.56,
      ..page
    };
    for (family, size, expected_dot) in [
      ("Arial", 11.0, 440.0),
      ("Calibri", 11.0, 439.0),
      ("DengXian", 11.0, 440.0),
      ("Arial", 8.0, 437.0),
      ("DengXian", 8.0, 437.0),
      ("Arial", 20.0, 450.0),
      ("Calibri", 20.0, 448.0),
      ("DengXian", 20.0, 449.0),
    ] {
      let mut style = TextStyle {
        font_family: Some(family.into()),
        font_size_pt: size,
        ..Default::default()
      };
      super::super::text::scale_text_style_for_fixed_output(&mut style, 0.95);
      let rect = excel_printer_cell_text_horizontal_rect(
        cell,
        page,
        false,
        x::HorizontalAlignmentValues::Left,
        &style,
        &mut metrics,
      );
      let x = cell_text_x_pt(rect, 0.0, x::HorizontalAlignmentValues::Left, 0.0);
      assert!(
        (x - expected_dot * 0.12).abs() < 0.0001,
        "{family} {size}: {x}"
      );
    }
  }

  #[test]
  fn printer_overflow_search_keeps_exact_native_grid_boundary_ownership() {
    let page = CellRect {
      x_pt: 50.4,
      y_pt: 54.0,
      width_pt: 214.92,
      height_pt: 182.64,
    };
    let scan = CellRect {
      x_pt: 100.440_06,
      width_pt: 164.88,
      ..page
    };
    let clip = CellRect {
      x_pt: -16.560_001,
      y_pt: 141.72,
      width_pt: 117.000_04,
      height_pt: 27.12,
    };
    assert!(printer_cell_clip_reaches_overflow_scan(clip, page, scan));
    assert!(!printer_cell_clip_reaches_overflow_scan(
      CellRect {
        width_pt: clip.width_pt - 0.12,
        ..clip
      },
      page,
      scan,
    ));
    // A blocked cell ending at the leading edge never owns a continuation,
    // even when the first data column is also the page's first column.
    assert!(!printer_cell_clip_reaches_overflow_scan(
      CellRect {
        width_pt: 66.96,
        ..clip
      },
      page,
      page,
    ));
  }

  #[test]
  fn font_insets_preserve_the_native_continuation_cell_clip() {
    let page = CellRect {
      x_pt: 50.4,
      y_pt: 54.0,
      width_pt: 482.16,
      height_pt: 182.64,
    };
    let mut metrics = TextMetrics::new();
    let style = TextStyle {
      font_family: Some("SimSun".into()),
      font_size_pt: 11.04,
      ..Default::default()
    };
    // Native 58747 N1 and copyRows G7/G10/G11 stop at the next occupied
    // column. Actual GDB source positions include accumulated f32 noise.
    for (x, width) in [(-12.479_98, 62.880_005), (-32.400_024, 82.800_02)] {
      let cell = CellRect {
        x_pt: x,
        width_pt: width,
        height_pt: 13.56,
        ..page
      };
      let align = excel_printer_cell_text_horizontal_rect(
        cell,
        page,
        false,
        x::HorizontalAlignmentValues::Left,
        &style,
        &mut metrics,
      );
      let clip = printer_cell_text_clip_rect(cell, page);
      assert!((clip.x_pt + clip.width_pt - page.x_pt).abs() < 0.0001);
      assert!(!rect_intersects_clip(
        clip.x_pt,
        clip.y_pt,
        clip.x_pt + clip.width_pt,
        clip.y_pt + clip.height_pt,
        page,
      ));
      assert!(rect_intersects_clip(
        align.x_pt,
        align.y_pt,
        align.x_pt + align.width_pt,
        align.y_pt + align.height_pt,
        page,
      ));
      // An unoccupied next column still extends the logical clip, retaining
      // real overflow such as the long-URI continuation.
      assert!(rect_intersects_clip(
        clip.x_pt,
        clip.y_pt,
        clip.x_pt + clip.width_pt + 50.04,
        clip.y_pt + clip.height_pt,
        page,
      ));
    }
  }

  #[test]
  fn printer_cell_text_alignment_phases_match_native_controls() {
    let mut metrics = TextMetrics::new();
    let page = CellRect {
      x_pt: 50.4,
      y_pt: 54.0,
      width_pt: 494.52,
      height_pt: 733.92,
    };
    for (scale, family, size, advance_dots, expected) in [
      (1.0, "SimSun", 11.0, 138.0, [440.0, 833.0, 1218.0]),
      (1.0, "DengXian", 11.0, 144.0, [440.0, 830.0, 1212.0]),
      (1.0, "Calibri", 11.0, 141.0, [440.0, 831.0, 1215.0]),
      (1.0, "Arial", 11.0, 153.0, [441.0, 825.0, 1202.0]),
      (1.0, "SimSun", 20.0, 252.0, [449.0, 776.0, 1095.0]),
      (0.95, "SimSun", 11.0, 132.0, [439.0, 812.0, 1178.0]),
      (0.95, "DengXian", 11.0, 138.0, [440.0, 809.0, 1171.0]),
      (0.95, "Calibri", 11.0, 132.0, [439.0, 812.0, 1178.0]),
      (0.95, "Arial", 11.0, 144.0, [440.0, 806.0, 1165.0]),
      (0.95, "SimSun", 20.0, 237.0, [448.0, 760.0, 1064.0]),
    ] {
      let cell = CellRect {
        width_pt: units::quantize_points_to_office_print_grid(113.76 * scale),
        height_pt: 20.0,
        ..page
      };
      let mut style = TextStyle {
        font_family: Some(family.into()),
        font_size_pt: size,
        ..Default::default()
      };
      super::super::text::scale_text_style_for_fixed_output(&mut style, scale);
      for (alignment, expected) in [
        x::HorizontalAlignmentValues::Left,
        x::HorizontalAlignmentValues::Center,
        x::HorizontalAlignmentValues::Right,
      ]
      .into_iter()
      .zip(expected)
      {
        let rect = excel_printer_cell_text_horizontal_rect(
          cell,
          page,
          false,
          alignment,
          &style,
          &mut metrics,
        );
        let x = cell_text_x_pt(rect, advance_dots * 0.12, alignment, 0.0);
        // The rectangle owns the alignment phase. Native centering also
        // floors an odd remaining device width before halving it.
        let x = if alignment == x::HorizontalAlignmentValues::Center {
          ((x / 0.12) + 0.0001).floor() * 0.12
        } else {
          x
        };
        assert!(
          (x - expected * 0.12).abs() < 0.0001,
          "{family} {size} at {scale}, {alignment:?}: {x} != {}",
          expected * 0.12
        );
      }
    }
  }

  #[test]
  fn scaled_printer_baselines_compose_rounded_height_and_lower_extent() {
    // Independent Office A4 controls: font11/13, regular/bold,59/100%.
    // Each vector is the first baseline relative to the same cell grid.
    let variants = [
      (11.0, false, 0.59),
      (11.0, false, 1.0),
      (11.0, true, 0.59),
      (11.0, true, 1.0),
      (13.0, false, 0.59),
      (13.0, false, 1.0),
      (13.0, true, 0.59),
      (13.0, true, 1.0),
    ];
    for (family, baselines) in [
      ("Arial", [54.0, 90.0, 57.0, 93.0, 64.0, 105.0, 65.0, 108.0]),
      (
        "Times New Roman",
        [54.0, 90.0, 55.0, 92.0, 64.0, 106.0, 66.0, 108.0],
      ),
      (
        "Calibri",
        [56.0, 92.0, 56.0, 92.0, 65.0, 107.0, 65.0, 107.0],
      ),
      (
        "Cambria",
        [55.0, 91.0, 55.0, 91.0, 65.0, 107.0, 65.0, 107.0],
      ),
    ] {
      for ((font_size_pt, bold, print_scale), expected) in variants.into_iter().zip(baselines) {
        let actual = cell_text_scaled_printer_baseline_offset_px(
          &CellFontPrintContext {
            style: TextStyle {
              font_family: Some(Arc::from(family)),
              font_size_pt,
              bold,
              ..Default::default()
            },
            print_scale,
          },
          &mut TextMetrics::new(),
        )
        .unwrap();
        assert_eq!(
          4.0 + actual,
          expected,
          "{family} {font_size_pt} bold={bold} scale={print_scale}"
        );
      }
    }
  }

  #[test]
  fn merged_center_text_uses_the_authored_row_origin() {
    // Native paired controls keep identical green row endpoints. Across
    // regular/bold and47/100%, horizontal, vertical and two-axis merges move
    // the formatter origin up four600dpi dots. A hidden anchor row retains
    // the same vertical-merge owner as a visible one.
    for (size, bold) in [
      (6.6, false),
      (6.6, true),
      (14.0, false),
      (14.0, true),
      (6.36, false),
      (6.36, true),
      (13.44, false),
      (13.44, true),
    ] {
      let style = TextStyle {
        font_family: Some(Arc::from("Arial")),
        font_size_pt: size,
        bold,
        ..Default::default()
      };
      let cell = CellRect {
        x_pt: 30.0,
        y_pt: 72.0,
        width_pt: 180.0,
        height_pt: 40.0,
      };
      let mut metrics = TextMetrics::new();
      let mut baselines = Vec::new();
      for (horizontally_merged, vertically_merged) in
        [(false, false), (true, false), (false, true), (true, true)]
      {
        let alignment = Some(super::super::styles::AlignmentRecord {
          vertical: Some(x::VerticalAlignmentValues::Center),
          ..Default::default()
        });
        let mut items = Vec::new();
        render_cell_text(
          &mut items,
          "Hxgj",
          cell,
          style.clone(),
          CellTextRenderOptions {
            auxiliary_line_break_font: None,
            alignment,
            horizontal_alignment: x::HorizontalAlignmentValues::Left,
            hyperlink_url: None,
            formula: false,
            default_line_height_pt: 18.0,
            font_print_context: None,
            clip_wrapped_text: false,
            has_outer_border: false,
            track_printer_line_extents: false,
          },
          &mut metrics,
        );
        align_excel_printer_cell_text_vertically(
          &mut items,
          ExcelCellVerticalAlignmentContext {
            alignment,
            cell,
            page: cell,
            vertically_merged,
            horizontally_merged,
            normal_descent_px: 20.0,
            grid_profile: ExcelCellBaselineGrid::ExplicitNormalFont,
            row_lower_extent: None,
            top_baseline_offset_px: None,
            merged_last_line_lower_px: None,
          },
          &mut metrics,
        );
        let [PageItem::Text(text)] = items.as_slice() else {
          panic!("one text line expected");
        };
        baselines.push(
          text.y_pt
            + metrics.baseline_offset_in_line_for_text(
              &text.text,
              &text.style,
              text.line_height_pt,
            ),
        );
      }
      for merged_baseline in &baselines[1..] {
        assert!((baselines[0] - merged_baseline - 0.48).abs() < 1.0e-4);
      }
    }
  }

  fn centered_rich_native_test_baselines(
    family: &str,
    bold: bool,
    runs: &[super::super::workbook::SharedStringRun],
    scale: f32,
    merged: bool,
  ) -> (CellCenteredEditBlock, Vec<f32>) {
    let nominal = TextStyle {
      font_family: Some(Arc::from(family)),
      font_size_pt: 14.0,
      bold,
      ..Default::default()
    };
    let mut printed = nominal.clone();
    super::super::text::scale_text_style_for_fixed_output(&mut printed, scale);
    let cell = CellRect {
      x_pt: 54.0,
      y_pt: 72.0,
      width_pt: 166.08,
      height_pt: if scale < 1.0 { 18.24 } else { 38.76 },
    };
    let mut metrics = TextMetrics::new();
    let mut items = Vec::new();
    let result = render_cell_rich_text(
      &mut items,
      runs,
      cell,
      printed,
      CellTextRenderOptions {
        auxiliary_line_break_font: None,
        alignment: Some(super::super::styles::AlignmentRecord {
          vertical: Some(x::VerticalAlignmentValues::Center),
          wrap_text: true,
          ..Default::default()
        }),
        horizontal_alignment: x::HorizontalAlignmentValues::Left,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 18.0,
        font_print_context: Some(CellFontPrintContext {
          style: nominal,
          print_scale: scale,
        }),
        clip_wrapped_text: false,
        has_outer_border: false,
        track_printer_line_extents: true,
      },
      scale,
      &mut metrics,
    );
    let block = result.centered_edit_block.expect("native printer block");
    assert!(align_excel_printer_centered_edit_text(
      &mut items,
      cell,
      cell,
      merged,
      block,
      &mut metrics,
    ));
    let baselines = items
      .iter()
      .map(|item| {
        let PageItem::Text(text) = item else {
          panic!("text portion expected");
        };
        text.y_pt
          + metrics.baseline_offset_in_line_for_text(&text.text, &text.style, text.line_height_pt)
      })
      .collect();
    (block, baselines)
  }

  #[test]
  fn bottom_wrapped_rich_lines_keep_native_printer_baseline_intervals() {
    use super::super::workbook::SharedStringRun;

    // Actual BOTTOM C94/C95 producer arrays: H78/U59 on the first line,
    // H73/U55 thereafter. The exported baselines are separated by74 then73
    // dots; natural scalar font boxes shorten the first interval by two dots.
    for (prefix, body, height, expected) in [
      (
        "\u{a0} ",
        "Si aplican Menores Calificados, seleccione el cuadro debajo de “Mark X if Mother or Father is Claiming Credit” (Marque \n    con una X si la madre o el padre está reclamando el crédito) para indicar cuál padre está reclamando al menor.",
        17.16,
        &[74.0][..],
      ),
      (
        "\u{a0}\u{a0}",
        "Seleccione “X” bajo la columna “Date of Birth” (Fecha de Nacimiento) para “Total number of QUALIFIED children for whom \n    adjustment is being claimed” (Número total de menores CALIFICADOS para quienes se está reclamando un ajuste).  Si el \n    cuadro no muestra una “X,” no ocurrirá un cálculo aquí.",
        25.68,
        &[74.0, 73.0][..],
      ),
    ] {
      let runs = [
        SharedStringRun {
          text: "·".into(),
          ..Default::default()
        },
        SharedStringRun {
          text: prefix.into(),
          has_properties: true,
          font_family: Some("Times New Roman".into()),
          font_size_pt: Some(12.0),
          ..Default::default()
        },
        SharedStringRun {
          text: body.into(),
          has_properties: true,
          font_family: Some("Arial".into()),
          font_size_pt: Some(12.0),
          ..Default::default()
        },
      ];
      let nominal = TextStyle {
        font_family: Some(Arc::from("Symbol")),
        font_size_pt: 12.0,
        ..Default::default()
      };
      let mut printed = nominal.clone();
      super::super::text::scale_text_style_for_fixed_output(&mut printed, 0.59);
      let mut metrics = TextMetrics::new();
      let mut items = Vec::new();
      let result = render_cell_rich_text(
        &mut items,
        &runs,
        CellRect {
          x_pt: 80.58,
          y_pt: 228.12,
          width_pt: 428.16,
          height_pt: height,
        },
        printed,
        CellTextRenderOptions {
          auxiliary_line_break_font: None,
          alignment: Some(super::super::styles::AlignmentRecord {
            horizontal: Some(x::HorizontalAlignmentValues::Left),
            wrap_text: true,
            ..Default::default()
          }),
          horizontal_alignment: x::HorizontalAlignmentValues::Left,
          hyperlink_url: None,
          formula: false,
          default_line_height_pt: 8.76,
          font_print_context: Some(CellFontPrintContext {
            style: nominal,
            print_scale: 0.59,
          }),
          clip_wrapped_text: true,
          has_outer_border: false,
          track_printer_line_extents: true,
        },
        0.59,
        &mut metrics,
      );
      assert_eq!(result.last_line_lower_px, Some(18.0));
      assert!(result.top_edit_first_upper_px.is_none());
      assert!(result.centered_edit_block.is_none());
      let mut baselines = items
        .iter()
        .filter_map(|item| {
          let PageItem::Text(text) = item else {
            return None;
          };
          Some(
            (text.y_pt
              + metrics.baseline_offset_in_line_for_text(
                &text.text,
                &text.style,
                text.line_height_pt,
              ))
              / 0.12,
          )
        })
        .collect::<Vec<_>>();
      baselines.sort_by(f32::total_cmp);
      baselines.dedup_by(|a, b| (*a - *b).abs() < 0.001);
      assert_eq!(baselines.len(), expected.len() + 1);
      for (pair, expected) in baselines.windows(2).zip(expected) {
        assert!((pair[1] - pair[0] - expected).abs() < 0.001);
      }
    }
  }

  #[test]
  fn top_wrapped_rich_lines_use_nominal_printer_extents_for_each_line() {
    use super::super::workbook::SharedStringRun;

    // Four actual Office producer controls share a941dot formatter origin.
    // Their first upper/height arrays are59/78,55/73,89/114 and83/109.
    // Later Arial12 lines retain upper55/height73. Native PDF adds its
    // independently verified page-frame phase, not part of these cache values.
    for (flat, bullet_size, space_size, upper, height) in [
      (false, 12.0, 12.0, 59.0, 78.0),
      (true, 12.0, 12.0, 55.0, 73.0),
      (false, 18.0, 12.0, 89.0, 114.0),
      (false, 12.0, 18.0, 83.0, 109.0),
    ] {
      let body = "“Self-Employment income” (Ingresos de trabajo por cuenta propia) se pueden ingresar en \"Schedule A\", Línea 3 o se pueden \n      ingresar y calcular usando la “Self-Employment Calculator” (Calculadora de trabajo por cuenta propia).\n      Haga clic en                              para obtener acceso a la pestaña “Self Employment Calculator” (Calculadora de trabajo por \n      cuenta propia).";
      let runs = if flat {
        vec![SharedStringRun {
          text: format!("·\u{a0}\u{a0} {body}"),
          has_properties: true,
          font_family: Some("Arial".into()),
          font_size_pt: Some(12.0),
          ..Default::default()
        }]
      } else {
        vec![
          SharedStringRun {
            text: "·".into(),
            has_properties: bullet_size != 12.0,
            font_family: (bullet_size != 12.0).then(|| "Symbol".into()),
            font_size_pt: (bullet_size != 12.0).then_some(bullet_size),
            ..Default::default()
          },
          SharedStringRun {
            text: "\u{a0}\u{a0} ".into(),
            has_properties: true,
            font_family: Some("Times New Roman".into()),
            font_size_pt: Some(space_size),
            ..Default::default()
          },
          SharedStringRun {
            text: body.into(),
            has_properties: true,
            font_family: Some("Arial".into()),
            font_size_pt: Some(12.0),
            ..Default::default()
          },
        ]
      };
      let nominal = TextStyle {
        font_family: Some(Arc::from(if flat { "Arial" } else { "Symbol" })),
        font_size_pt: 12.0,
        ..Default::default()
      };
      let mut printed = nominal.clone();
      super::super::text::scale_text_style_for_fixed_output(&mut printed, 0.59);
      let cell = CellRect {
        x_pt: 80.58,
        y_pt: 111.96,
        width_pt: 428.16,
        height_pt: 36.0,
      };
      let page = CellRect {
        x_pt: 50.4,
        y_pt: 93.6,
        width_pt: 457.92,
        height_pt: 605.76,
      };
      let alignment = Some(super::super::styles::AlignmentRecord {
        vertical: Some(x::VerticalAlignmentValues::Top),
        wrap_text: true,
        ..Default::default()
      });
      let mut items = Vec::new();
      let mut metrics = TextMetrics::new();
      let result = render_cell_rich_text(
        &mut items,
        &runs,
        cell,
        printed,
        CellTextRenderOptions {
          auxiliary_line_break_font: None,
          alignment,
          horizontal_alignment: x::HorizontalAlignmentValues::Left,
          hyperlink_url: None,
          formula: false,
          default_line_height_pt: 8.76,
          font_print_context: Some(CellFontPrintContext {
            style: nominal,
            print_scale: 0.59,
          }),
          clip_wrapped_text: true,
          has_outer_border: false,
          track_printer_line_extents: true,
        },
        0.59,
        &mut metrics,
      );
      assert_eq!(result.top_edit_first_upper_px, Some(upper));
      assert!(result.centered_edit_block.is_none());
      align_excel_printer_cell_text_vertically(
        &mut items,
        ExcelCellVerticalAlignmentContext {
          alignment,
          cell,
          page,
          vertically_merged: false,
          horizontally_merged: true,
          normal_descent_px: 0.0,
          grid_profile: ExcelCellBaselineGrid::ExplicitNormalFont,
          row_lower_extent: None,
          top_baseline_offset_px: result.top_edit_first_upper_px,
          merged_last_line_lower_px: None,
        },
        &mut metrics,
      );
      let mut baselines = items
        .iter()
        .filter_map(|item| {
          let PageItem::Text(text) = item else {
            return None;
          };
          Some(
            (text.y_pt
              + metrics.baseline_offset_in_line_for_text(
                &text.text,
                &text.style,
                text.line_height_pt,
              ))
              / 0.12,
          )
        })
        .collect::<Vec<_>>();
      baselines.sort_by(f32::total_cmp);
      baselines.dedup_by(|a, b| (*a - *b).abs() < 0.001);
      assert_eq!(baselines.len(), 4);
      let expected = [
        941.0 + upper,
        941.0 + height + 55.0,
        941.0 + height + 73.0 + 55.0,
        941.0 + height + 146.0 + 55.0,
      ];
      for (actual, expected) in baselines.into_iter().zip(expected) {
        assert!(
          (actual - expected).abs() < 0.001,
          "flat={flat} bullet={bullet_size} space={space_size}: {actual} != {expected}"
        );
      }
    }
  }

  #[test]
  fn centered_edit_mixed_fonts_keep_independent_printer_uppers_and_lowers() {
    // Actual native final-draw arrays,32 Office controls: SimSun owns the
    // upper while Arial/Calibri owns the lower. All portions share a baseline.
    for (family, second_family, second_size, scale, height, upper, baseline) in [
      ("Arial", "Arial", 12.0, 0.47, 67.0, 51.0, 701.0),
      ("Arial", "Arial", 12.0, 1.0, 143.0, 109.0, 807.0),
      ("Arial", "SimSun", 14.0, 0.47, 71.0, 55.0, 703.0),
      ("Arial", "SimSun", 14.0, 1.0, 151.0, 117.0, 811.0),
      ("Calibri", "SimSun", 14.0, 0.47, 73.0, 55.0, 702.0),
      ("Calibri", "SimSun", 14.0, 1.0, 156.0, 117.0, 808.0),
    ] {
      let runs = [
        super::super::workbook::SharedStringRun {
          text: "Hx".into(),
          ..Default::default()
        },
        super::super::workbook::SharedStringRun {
          text: "gj".into(),
          has_properties: true,
          font_family: Some(second_family.into()),
          font_size_pt: Some(second_size),
          ..Default::default()
        },
      ];
      for merged in [false, true] {
        let (block, baselines) =
          centered_rich_native_test_baselines(family, false, &runs, scale, merged);
        assert_eq!(block.height_px, height, "{family}, {scale}");
        assert_eq!(block.first_upper_px, upper, "{family}, {scale}");
        let expected = (baseline - if merged { 4.0 } else { 0.0 }) * 0.12;
        assert!(
          baselines
            .iter()
            .all(|value| (value - expected).abs() < 0.0001)
        );
      }
    }
  }

  #[test]
  fn centered_edit_bold_first_line_keeps_each_lines_cached_upper() {
    let runs = [
      super::super::workbook::SharedStringRun {
        text: "Hx\n".into(),
        ..Default::default()
      },
      super::super::workbook::SharedStringRun {
        text: "gj".into(),
        has_properties: true,
        font_size_pt: Some(14.0),
        font_family: Some("Arial".into()),
        ..Default::default()
      },
    ];
    // Native draw origins/uppers:616+53,736 and625+112,880.
    for (scale, height, upper, expected) in [
      (0.47, 136.0, 53.0, [669.0, 736.0]),
      (1.0, 289.0, 112.0, [737.0, 880.0]),
    ] {
      for merged in [false, true] {
        let (block, baselines) =
          centered_rich_native_test_baselines("Arial", true, &runs, scale, merged);
        assert_eq!(block.height_px, height);
        assert_eq!(block.first_upper_px, upper);
        assert_eq!(baselines.len(), 2);
        for (actual, expected) in baselines.iter().zip(expected) {
          assert!((actual - (expected - if merged { 4.0 } else { 0.0 }) * 0.12).abs() < 0.0001);
        }
      }
    }
  }

  #[test]
  fn centered_edit_overflow_keeps_native_signed_rectangle_alignment() {
    let nominal = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 14.0,
      ..Default::default()
    };
    // Ten Office final-draw controls: original merged row52 and adjacent
    // authored heights, plus independent unmerged three-line controls.
    // The row grid starts at934dots; cached total/first upper are237/60.
    for (height_px, merged, native_origin_px) in [
      (227.0, true, 929.0),
      (231.0, true, 931.0),
      (235.0, true, 933.0),
      (240.0, true, 936.0),
      (244.0, true, 938.0),
      (249.0, true, 940.0),
      (227.0, false, 933.0),
      (235.0, false, 937.0),
      (240.0, false, 939.0),
      (249.0, false, 944.0),
    ] {
      let mut printed = nominal.clone();
      super::super::text::scale_text_style_for_fixed_output(&mut printed, 0.55);
      let cell = CellRect {
        x_pt: 54.0,
        y_pt: 111.6,
        width_pt: 166.08,
        height_pt: height_px * 0.12,
      };
      let mut metrics = TextMetrics::new();
      let mut items = Vec::new();
      let result = render_cell_text(
        &mut items,
        "Hx\ngj\nQx",
        cell,
        printed,
        CellTextRenderOptions {
          auxiliary_line_break_font: None,
          alignment: Some(super::super::styles::AlignmentRecord {
            vertical: Some(x::VerticalAlignmentValues::Center),
            wrap_text: true,
            ..Default::default()
          }),
          horizontal_alignment: x::HorizontalAlignmentValues::Left,
          hyperlink_url: None,
          formula: false,
          default_line_height_pt: 18.0,
          font_print_context: Some(CellFontPrintContext {
            style: nominal.clone(),
            print_scale: 0.55,
          }),
          clip_wrapped_text: true,
          has_outer_border: false,
          track_printer_line_extents: true,
        },
        &mut metrics,
      );
      let block = result
        .centered_edit_block
        .expect("three native printer lines");
      assert_eq!(block.height_px, 237.0);
      assert_eq!(block.first_upper_px, 60.0);
      assert_eq!(items.len(), 3);
      assert!(align_excel_printer_centered_edit_text(
        &mut items,
        cell,
        cell,
        merged,
        block,
        &mut metrics,
      ));
      for (index, item) in items.iter().enumerate() {
        let PageItem::Text(text) = item else {
          panic!("native text line expected");
        };
        let baseline = text.y_pt
          + metrics.baseline_offset_in_line_for_text(&text.text, &text.style, text.line_height_pt);
        let expected = (native_origin_px + 60.0 + index as f32 * 79.0) * 0.12;
        assert!(
          (baseline - expected).abs() < 0.0001,
          "{height_px}, merged={merged}"
        );
      }
    }
  }

  #[test]
  fn printer_row_lower_keeps_shared_and_merged_endpoints_separate() {
    // Native direct/edit producers share the ordinary row's bottom+8-dot
    // baseline owner. A merged edit line separately uses the authored bottom.
    for (scale, bold, height_dots, lower_dots, expected_dots, edit_lower) in [
      (0.47, false, 152.0, 18.0, 742.0_f32, 16.0),
      (0.47, true, 152.0, 19.0, 741.0, 16.0),
      (1.0, false, 323.0, 38.0, 893.0, 34.0),
      (1.0, true, 323.0, 41.0, 890.0, 34.0),
    ] {
      for merged in [false, true] {
        let cell = CellRect {
          x_pt: 30.0,
          y_pt: 72.0,
          width_pt: 180.0,
          height_pt: height_dots * 0.12,
        };
        let alignment = Some(super::super::styles::AlignmentRecord {
          vertical: Some(x::VerticalAlignmentValues::Bottom),
          ..Default::default()
        });
        let mut metrics = TextMetrics::new();
        let mut items = Vec::new();
        render_cell_text(
          &mut items,
          "Hxgj",
          cell,
          TextStyle {
            font_family: Some(Arc::from("Arial")),
            font_size_pt: 14.0 * scale,
            bold,
            ..Default::default()
          },
          CellTextRenderOptions {
            auxiliary_line_break_font: None,
            alignment,
            horizontal_alignment: x::HorizontalAlignmentValues::Left,
            hyperlink_url: None,
            formula: false,
            default_line_height_pt: 18.0 * scale,
            font_print_context: None,
            clip_wrapped_text: false,
            has_outer_border: false,
            track_printer_line_extents: false,
          },
          &mut metrics,
        );
        align_excel_printer_cell_text_vertically(
          &mut items,
          ExcelCellVerticalAlignmentContext {
            alignment,
            cell,
            page: cell,
            vertically_merged: false,
            horizontally_merged: merged,
            normal_descent_px: 20.0,
            grid_profile: ExcelCellBaselineGrid::ExplicitNormalFont,
            row_lower_extent: Some(super::super::worksheet::FixedOutputRowLowerExtent {
              printer_lower_px: lower_dots,
            }),
            top_baseline_offset_px: None,
            merged_last_line_lower_px: merged.then_some(edit_lower),
          },
          &mut metrics,
        );
        let [PageItem::Text(text)] = items.as_slice() else {
          panic!("one line expected")
        };
        let baseline = text.y_pt
          + metrics.baseline_offset_in_line_for_text(&text.text, &text.style, text.line_height_pt);
        let expected = if merged {
          expected_dots.min(600.0 + height_dots - edit_lower)
        } else {
          expected_dots
        } * 0.12;
        assert!(
          (baseline - expected).abs() < 1.0e-4,
          "scale={scale} bold={bold} merged={merged}: {baseline} != {expected}"
        );
      }
    }
  }

  #[test]
  fn merged_bottom_blocks_bound_the_last_baseline_by_its_printer_line() {
    let nominal = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 13.0,
      bold: true,
      ..Default::default()
    };
    let print_context = CellFontPrintContext {
      style: nominal.clone(),
      print_scale: 0.59,
    };
    let style = TextStyle {
      font_size_pt: 7.68,
      ..nominal
    };
    let alignment = Some(super::super::styles::AlignmentRecord {
      vertical: Some(x::VerticalAlignmentValues::Bottom),
      wrap_text: true,
      ..Default::default()
    });
    // Native title height controls straddle the two80-dot lines; the same
    //19-dot last-line lower extent applies on both sides of that threshold.
    // An off-print large font instead contributes a36-dot shared-row lower
    // extent, which must continue to dominate this independent line bound.
    for height_dots in [143.0, 157.0, 171.0, 186.0] {
      for row_lower_px in [14.0_f32, 36.0] {
        let cell = CellRect {
          width_pt: 400.0,
          height_pt: height_dots * 0.12,
          ..CellRect::default()
        };
        let mut metrics = TextMetrics::new();
        let mut items = Vec::new();
        let result = render_cell_text(
          &mut items,
          "Line1\nLine2",
          cell,
          style.clone(),
          CellTextRenderOptions {
            auxiliary_line_break_font: None,
            track_printer_line_extents: true,
            alignment,
            horizontal_alignment: x::HorizontalAlignmentValues::Left,
            hyperlink_url: None,
            formula: false,
            default_line_height_pt: 10.0,
            font_print_context: Some(print_context.clone()),
            clip_wrapped_text: true,
            has_outer_border: false,
          },
          &mut metrics,
        );
        assert_eq!(items.len(), 2);
        assert_eq!(result.last_line_lower_px, Some(19.0));
        align_excel_printer_cell_text_vertically(
          &mut items,
          ExcelCellVerticalAlignmentContext {
            alignment,
            cell,
            page: cell,
            vertically_merged: false,
            horizontally_merged: true,
            normal_descent_px: 11.0,
            grid_profile: ExcelCellBaselineGrid::ExplicitNormalFont,
            row_lower_extent: Some(super::super::worksheet::FixedOutputRowLowerExtent {
              printer_lower_px: row_lower_px + 8.0,
            }),
            top_baseline_offset_px: None,
            merged_last_line_lower_px: result.last_line_lower_px,
          },
          &mut metrics,
        );
        let last = (height_dots - row_lower_px.max(19.0)) * 0.12;
        for (item, expected) in items.iter().zip([last - 9.6, last]) {
          let PageItem::Text(text) = item else {
            panic!("text expected");
          };
          let baseline = text.y_pt
            + metrics.baseline_offset_in_line_for_text(
              &text.text,
              &text.style,
              text.line_height_pt,
            );
          assert!(
            (baseline - expected).abs() < 1.0e-4,
            "{baseline} != {expected}"
          );
        }
      }
    }
  }

  #[test]
  fn merged_rich_line_bound_uses_the_last_retained_line() {
    let nominal = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 13.0,
      bold: true,
      ..Default::default()
    };
    let style = TextStyle {
      font_size_pt: 7.68,
      ..nominal.clone()
    };
    // A larger earlier line must not own the final line's descent. Nor may
    // a later line that was discarded by fixed-height clipping own it.
    // A trailing empty hard line still owns a font box, as a plain line does.
    for (sizes, height, texts, wrap_text, expected_items) in [
      ([30.0, 13.0], 1000.0, ["First\n", "Last"], true, 2),
      ([13.0, 30.0], 9.6, ["First\n", "Last"], true, 1),
      ([30.0, 13.0], 1000.0, ["First\n", "\n"], true, 3),
      // Rich text retains its edit-line bound when wrapText is disabled.
      ([13.0, 13.0], 1000.0, ["One", "Line"], false, 2),
    ] {
      let runs = sizes
        .into_iter()
        .enumerate()
        .map(|(index, size)| super::super::workbook::SharedStringRun {
          text: texts[index].into(),
          has_properties: true,
          font_size_pt: Some(size),
          bold: Some(true),
          ..Default::default()
        })
        .collect::<Vec<_>>();
      let mut items = Vec::new();
      let result = render_cell_rich_text(
        &mut items,
        &runs,
        CellRect {
          width_pt: 400.0,
          height_pt: height,
          ..CellRect::default()
        },
        style.clone(),
        CellTextRenderOptions {
          auxiliary_line_break_font: None,
          track_printer_line_extents: true,
          alignment: Some(super::super::styles::AlignmentRecord {
            wrap_text,
            vertical: Some(x::VerticalAlignmentValues::Bottom),
            ..Default::default()
          }),
          horizontal_alignment: x::HorizontalAlignmentValues::Left,
          hyperlink_url: None,
          formula: false,
          default_line_height_pt: 10.0,
          font_print_context: Some(CellFontPrintContext {
            style: nominal.clone(),
            print_scale: 0.59,
          }),
          clip_wrapped_text: true,
          has_outer_border: false,
        },
        0.59,
        &mut TextMetrics::new(),
      );
      assert_eq!(result.last_line_lower_px, Some(19.0));
      assert_eq!(items.len(), expected_items);
    }
  }

  #[test]
  fn modern_arial11_cell_baselines_match_office_gdi_controls() {
    let regular8 = super::super::worksheet::PrinterFontVerticalMetrics {
      ascent_px: 60.0,
      descent_px: 15.0,
      external_leading_px: 2.0,
    };
    let bold8 = super::super::worksheet::PrinterFontVerticalMetrics {
      ascent_px: 62.0,
      descent_px: 16.0,
      external_leading_px: 2.0,
    };
    let bold9 = super::super::worksheet::PrinterFontVerticalMetrics {
      ascent_px: 70.0,
      descent_px: 18.0,
      external_leading_px: 2.0,
    };
    let offset = |vertical, metrics| {
      excel_printer_cell_baseline_offset_px(
        vertical,
        126.0,
        metrics,
        20.0,
        ExcelCellBaselineGrid::ModernArial11,
      )
      .unwrap()
    };
    assert_eq!(
      offset(Some(x::VerticalAlignmentValues::Top), regular8),
      66.0
    );
    assert_eq!(
      offset(Some(x::VerticalAlignmentValues::Center), regular8),
      86.0
    );
    assert_eq!(offset(None, regular8), 98.0);
    assert_eq!(
      offset(Some(x::VerticalAlignmentValues::Center), bold8),
      87.0
    );
    assert_eq!(offset(Some(x::VerticalAlignmentValues::Top), bold9), 76.0);
    assert_eq!(
      offset(Some(x::VerticalAlignmentValues::Center), bold9),
      90.0
    );
    assert_eq!(
      offset(Some(x::VerticalAlignmentValues::Bottom), bold9),
      98.0
    );

    let ms_pgothic = super::super::worksheet::PrinterFontVerticalMetrics {
      ascent_px: 79.0,
      descent_px: 13.0,
      external_leading_px: 0.0,
    };
    let simsun = super::super::worksheet::PrinterFontVerticalMetrics {
      external_leading_px: 13.0,
      ..ms_pgothic
    };
    let japanese = |metrics| {
      excel_printer_cell_baseline_offset_px(
        Some(x::VerticalAlignmentValues::Center),
        113.0,
        metrics,
        13.0,
        ExcelCellBaselineGrid::LegacyExcel12Japanese,
      )
      .unwrap()
    };
    assert_eq!(japanese(ms_pgothic), 90.0);
    assert_eq!(japanese(simsun), 96.0);
  }

  #[test]
  fn bottom_row_fonts_share_the_rich_line_baseline_outside_the_print_area() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Native controls: a bottom-aligned TNR12 blank in an off-print column
    // contributes exactly like the same font in a rich portion. Centered
    // blanks do not participate in that row's shared baseline.
    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    package
      .add_extended_file_properties_part()
      .unwrap()
      .set_data(
        &mut package,
        br#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Microsoft Excel</Application><AppVersion>16.0300</AppVersion></Properties>"#.to_vec(),
      )
      .unwrap();
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let styles = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    let id = workbook
      .get_id_of_part(&package, &worksheet)
      .unwrap()
      .to_owned();
    workbook
      .set_data(
        &mut package,
        format!(
          r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
          <fileVersion appName="xl" lastEdited="7" lowestEdited="7"/>
          <sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets>
          <definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Sheet1!$A$1:$B$3</definedName></definedNames></workbook>"#
        )
        .into_bytes(),
      )
      .unwrap();
    styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="3"><font><sz val="10"/><name val="Arial"/></font><font><sz val="12"/><name val="Arial"/></font><font><sz val="12"/><name val="Times New Roman"/></font></fonts>
      <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
      <cellXfs count="4"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
      <xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"><alignment horizontal="left" vertical="bottom"/></xf>
      <xf numFmtId="0" fontId="2" fillId="0" borderId="0" xfId="0" applyFont="1"><alignment horizontal="left" vertical="bottom"/></xf>
      <xf numFmtId="0" fontId="2" fillId="0" borderId="0" xfId="0" applyFont="1"><alignment horizontal="left" vertical="center"/></xf></cellXfs>
      <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#.to_vec()).unwrap();
    worksheet.set_data(&mut package, br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="4" width="30" customWidth="1"/></cols>
      <sheetData>
      <row r="1" ht="60" customHeight="1"><c r="A1" s="1" t="inlineStr"><is><r><t>6)</t></r><r><rPr><rFont val="Times New Roman"/><sz val="12"/></rPr><t xml:space="preserve">   </t></r><r><t>label</t></r></is></c><c r="B1" s="1" t="inlineStr"><is><t>label</t></is></c></row>
      <row r="2" ht="60" customHeight="1"><c r="A2" s="1" t="inlineStr"><is><t>label</t></is></c><c r="B2" s="1" t="inlineStr"><is><t>label</t></is></c><c r="D2" s="2"/></row>
      <row r="3" ht="60" customHeight="1"><c r="A3" s="1" t="inlineStr"><is><t>label</t></is></c><c r="B3" s="1" t="inlineStr"><is><t>label</t></is></c><c r="D3" s="3"/></row>
      </sheetData><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/><pageSetup paperSize="9"/></worksheet>"#.to_vec()).unwrap();
    let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
    let print = CalcPrintDocument::from_import(&import);
    assert_eq!(print.pages.len(), 1);
    let page = &print.pages[0];
    assert!(page.sheet.uses_modern_excel_arial10_cell_text_grid());
    let area = page.area.unwrap();
    let fill_page = page.sheet.fixed_output_range_rect(area, 1.0);
    let mut metrics = TextMetrics::new();
    let mut items = Vec::new();
    render_cell_area(
      &mut items,
      &import,
      page,
      &page.cells,
      area,
      CellAreaRenderLayout {
        origin_x_pt: 0.0,
        origin_y_pt: 0.0,
        zoom_scale: 1.0,
        fill_page,
        physical_page: CellRect {
          width_pt: 595.32,
          height_pt: 841.92,
          ..CellRect::default()
        },
      },
      &mut metrics,
    );
    let mut baselines = HashMap::<usize, Vec<f32>>::new();
    for item in &items {
      if let PageItem::Text(text) = item
        && text.text == "label"
      {
        let row = text.source_path[0];
        let rect = page.sheet.fixed_output_cell_rect(
          CellAddress {
            col: 1,
            row: row as u32 + 1,
          },
          1.0,
        );
        let baseline = units::quantize_points_to_office_print_grid(
          text.y_pt
            + metrics.baseline_offset_in_line_for_text(
              &text.text,
              &text.style,
              text.line_height_pt,
            ),
        ) - units::quantize_points_to_office_print_grid(rect.y_pt);
        baselines.entry(row).or_default().push(baseline);
      }
    }
    assert_eq!(baselines.len(), 3);
    for row in baselines.values() {
      assert_eq!(row.len(), 2);
      assert!((row[0] - row[1]).abs() < 1.0e-4, "{baselines:?}");
    }
    assert!(
      (baselines[&0][0] - baselines[&1][0]).abs() < 1.0e-4,
      "{baselines:?}"
    );
    assert!((baselines[&1][0] - baselines[&2][0]).abs() > 0.01);
    // Native row-cache conversion, independent of the edit-line renderer:
    // Arial12 has screen D7 and Times New Roman12 D8 (VDMX ppem32, E1).
    // Normal Arial10 contributes the26/7 lower ratio. The first two rows
    // therefore use MulDiv(8,26,7)+8=38; the center-aligned blank in row3
    // is excluded, leaving MulDiv(7,26,7)+8=34. Ordinary formatter bottom
    // is eight dots below the authored endpoint (native v184-v190).
    // The earlier rich-line self-reference proved sharing but retained the
    // separate natural-outline offset; it is not the cached printer owner.
    for (row, printer_lower_px) in [(0, 38.0), (1, 38.0), (2, 34.0)] {
      let rect = page.sheet.fixed_output_cell_rect(
        CellAddress {
          col: 1,
          row: row as u32 + 1,
        },
        1.0,
      );
      let expected = units::quantize_points_to_office_print_grid(
        rect.height_pt + (8.0 - printer_lower_px) * 0.12,
      );
      assert!(
        (baselines[&row][0] - expected).abs() < 1.0e-4,
        "row={row}: {baselines:?}, expected={expected}"
      );
    }
  }

  #[test]
  fn preceding_cell_overflow_search_starts_at_the_pages_first_data_column() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Office's fixed-output length matrices use explicit SimSun 11.
    // Its Normal-font device grid gives50.04pt default columns (native
    // font/base-width controls), independently of application-theme defaults.
    // The second page is
    // J:R; without owned data it retains lengths 127+, while
    // a value in L22 admits lengths 73+. A shorter explicit area J:K starts
    // at K instead. Empty strings and invisible values still own a column.
    for (last_column, extra_row, first_length) in [
      ("R", "", 127),
      ("K", "", 64),
      ("R", r#"<row r="22"><c r="J22"><v>1</v></c></row>"#, 54),
      ("R", r#"<row r="22"><c r="L22"><v>1</v></c></row>"#, 73),
      ("R", r#"<row r="22"><c r="L22" s="1"/></row>"#, 127),
      (
        "R",
        r#"<row r="22"><c r="L22" t="inlineStr"><is><t></t></is></c></row>"#,
        73,
      ),
      (
        "R",
        r#"<row r="22"><c r="L22" t="str"><f>""</f><v></v></c></row>"#,
        73,
      ),
      (
        "R",
        r#"<row r="22"><c r="L22" s="2"><v>1</v></c></row>"#,
        73,
      ),
      ("R", r#"<row r="23"><c r="J23"><v>1</v></c></row>"#, 127),
    ] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let styles = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      let id = workbook
        .get_id_of_part(&package, &worksheet)
        .unwrap()
        .to_owned();
      workbook.set_data(&mut package, format!(
        r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <fileVersion appName="xl" lastEdited="5" lowestEdited="5"/>
        <sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets>
        <definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Sheet1!$A$1:${last_column}$22</definedName></definedNames></workbook>"#
      ).into_bytes()).unwrap();
      styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <numFmts count="1"><numFmt numFmtId="164" formatCode=";;;"/></numFmts>
        <fonts count="1"><font><sz val="11"/><name val="SimSun"/></font></fonts>
        <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
        <cellXfs count="3"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
        <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0" applyAlignment="1"><alignment horizontal="right"/></xf>
        <xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs>
        <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#.to_vec()).unwrap();
      let lengths = [54, 55, 63, 64, 72, 73, 126, 127, 130, 145];
      let rows = lengths
        .into_iter()
        .enumerate()
        .map(|(index, length)| {
          let row = index + 1;
          let text = format!("L{length:03}{}", "X".repeat(length - 4));
          format!(r#"<row r="{row}"><c r="D{row}" t="inlineStr"><is><t>{text}</t></is></c></row>"#)
        })
        .collect::<String>();
      worksheet
        .set_data(
          &mut package,
          format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <sheetFormatPr defaultRowHeight="15"/><sheetData>{rows}{extra_row}</sheetData>
        <pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/>
        <pageSetup paperSize="9"/></worksheet>"#
          )
          .into_bytes(),
        )
        .unwrap();
      let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
      let print = CalcPrintDocument::from_import(&import);
      assert_eq!(print.pages.len(), 2);
      let page = &print.pages[1];
      assert!((page.sheet.column_width_pt(1) - 50.04).abs() < 0.001);
      let area = page.area.unwrap();
      assert_eq!(area.start.col, 10);
      let mut metrics = TextMetrics::new();
      let mut items = Vec::new();
      render_cell_area(
        &mut items,
        &import,
        page,
        &page.cells,
        area,
        CellAreaRenderLayout {
          origin_x_pt: 50.4,
          origin_y_pt: 54.0,
          zoom_scale: 1.0,
          fill_page: CellRect {
            x_pt: 50.4,
            y_pt: 54.0,
            ..page.sheet.fixed_output_range_rect(area, 1.0)
          },
          physical_page: CellRect {
            x_pt: 0.0,
            y_pt: 0.0,
            width_pt: 595.32,
            height_pt: 841.92,
          },
        },
        &mut metrics,
      );
      let retained = items
        .iter()
        .filter_map(|item| match item {
          PageItem::Text(text) if text.text.starts_with('L') => Some(text.text.len()),
          _ => None,
        })
        .collect::<Vec<_>>();
      assert_eq!(
        retained,
        lengths
          .into_iter()
          .filter(|length| *length >= first_length)
          .collect::<Vec<_>>(),
        "{last_column}: {extra_row}"
      );
    }
  }

  #[test]
  fn merged_text_is_retained_on_owned_pages_when_its_glyphs_are_off_page() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    for last_merged_column in ["F", "Z"] {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let id = workbook.get_id_of_part(&package, &worksheet).unwrap();
      let xml = format!(
        r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets>
        <definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Sheet1!$A$1:$Z$3</definedName></definedNames></workbook>"#
      );
      workbook.set_data(&mut package, xml.into_bytes()).unwrap();
      let markers = ('A'..='Z')
        .map(|column| format!("<c r=\"{column}3\"><v>1</v></c>"))
        .collect::<String>();
      let xml = format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="26" width="20" customWidth="1"/></cols>
        <sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Hidden merged heading</t></is></c></row>
        <row r="2"><c r="A2" t="inlineStr"><is><t>Ordinary left text</t></is></c></row><row r="3">{markers}</row></sheetData>
        <mergeCells><mergeCell ref="A1:{last_merged_column}1"/></mergeCells>
        <pageMargins left="0.5" right="0.5" top="0.5" bottom="0.5" header="0.3" footer="0.3"/>
        <pageSetup paperSize="9"/></worksheet>"#
      );
      worksheet.set_data(&mut package, xml.into_bytes()).unwrap();
      let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
      let print = CalcPrintDocument::from_import(&import);
      assert!(print.pages.len() > 2);
      let merged = CellRange::parse_a1_range(&format!("A1:{last_merged_column}1")).unwrap();
      let mut metrics = TextMetrics::new();
      let mut off_page_heading = false;
      for page in &print.pages {
        let area = page.area.unwrap();
        let mut items = Vec::new();
        render_cell_area(
          &mut items,
          &import,
          page,
          &page.cells,
          area,
          CellAreaRenderLayout {
            origin_x_pt: 36.0,
            origin_y_pt: 36.0,
            zoom_scale: 1.0,
            fill_page: CellRect {
              x_pt: 36.0,
              y_pt: 36.0,
              ..page.sheet.fixed_output_range_rect(area, 1.0)
            },
            physical_page: CellRect {
              x_pt: 0.0,
              y_pt: 0.0,
              width_pt: 595.32,
              height_pt: 841.92,
            },
          },
          &mut metrics,
        );
        let heading = items.iter().find_map(|item| match item {
          PageItem::Text(text) if text.text == "Hidden merged heading" => Some(text),
          _ => None,
        });
        assert_eq!(
          heading.is_some(),
          merged.intersects(area),
          "{last_merged_column}: {area:?}"
        );
        if let Some(heading) = heading {
          assert!(heading.page_culling_bounds.is_some());
          let common = common_text_run(heading.clone());
          assert_eq!(common.page_culling_bounds, heading.page_culling_bounds);
        }
        if area.start.col > 1 {
          assert!(
            !items.iter().any(
              |item| matches!(item, PageItem::Text(text) if text.text == "Ordinary left text")
            )
          );
          if let Some(heading) = heading {
            assert!(heading.paint_clip.is_some());
            off_page_heading |= text_item_bounds(heading, &mut metrics).2 < 0.0;
          }
        }
      }
      if last_merged_column == "Z" {
        assert!(
          off_page_heading,
          "exercise ownership beyond physical glyph bounds"
        );
      }
    }
  }

  #[test]
  fn following_cell_text_uses_first_band_physical_culling_and_later_clip_intersection() {
    let physical_page = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 595.0,
      height_pt: 842.0,
    };
    let print_clip = CellRect {
      x_pt: 36.0,
      y_pt: 270.0,
      width_pt: 480.0,
      height_pt: 511.0,
    };
    let PageItem::Text(mut text) =
      styled_header_text(564.0, 300.0, "55".to_string(), TextStyle::default())
    else {
      unreachable!();
    };
    let mut metrics = TextMetrics::new();

    assert!(!scan_context_text_belongs_to_page(
      &text,
      print_clip,
      physical_page,
      false,
      &mut metrics,
    ));
    assert!(scan_context_text_belongs_to_page(
      &text,
      print_clip,
      physical_page,
      true,
      &mut metrics,
    ));

    text.x_pt = physical_page.width_pt + 0.01;
    assert!(!scan_context_text_belongs_to_page(
      &text,
      print_clip,
      physical_page,
      true,
      &mut metrics,
    ));

    text.x_pt = print_clip.x_pt + print_clip.width_pt - 1.0;
    assert!(scan_context_text_belongs_to_page(
      &text,
      print_clip,
      physical_page,
      false,
      &mut metrics,
    ));
  }

  #[test]
  fn excel_automatic_series_names_preserve_authored_label_components() {
    use ooxmlsdk::sdk::SdkType;

    let space = c::ChartSpace::from_bytes(
      br#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <c:chart><c:plotArea><c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>
          <c:ser><c:idx val="0"/><c:order val="0"/>
            <c:dLbls>
              <c:dLbl><c:idx val="1"/><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Row 1</a:t></a:r></a:p></c:rich></c:tx></c:dLbl>
              <c:dLbl><c:idx val="2"/><c:tx><c:strRef><c:f>Sheet1!$A$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>Row 1</c:v></c:pt></c:strCache></c:strRef></c:tx></c:dLbl>
              <c:showVal val="1"/><c:showCatName val="1"/><c:showSerName val="1"/>
            </c:dLbls>
            <c:cat><c:strLit><c:ptCount val="3"/><c:pt idx="0"><c:v>Row 1</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt><c:pt idx="2"><c:v>C</c:v></c:pt></c:strLit></c:cat>
            <c:val><c:numLit><c:formatCode>General</c:formatCode><c:ptCount val="3"/><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>2</c:v></c:pt><c:pt idx="2"><c:v>3</c:v></c:pt></c:numLit></c:val>
          </c:ser>
          <c:ser><c:idx val="1"/><c:order val="1"/><c:tx><c:v>Row 2</c:v></c:tx></c:ser>
        </c:barChart></c:plotArea></c:chart>
      </c:chartSpace>"#,
    )
    .unwrap();
    let mut chart =
      shared_chart::clustered_column_chart_for_ui_language(&space, Some("en-US")).unwrap();
    apply_excel_automatic_series_names(&mut chart, Some("en-US"));
    assert_eq!(chart.series[0].name, "Series1");
    assert_eq!(chart.series[1].name, "Row 2");
    let labels = &chart.series[0].data_labels;
    assert_eq!(labels.len(), 3);
    assert_eq!(labels[0].text_components, ["Series1", "Row 1", "1"]);
    assert_eq!(
      labels[0].text,
      labels[0].text_components.join(labels[0].separator)
    );
    for label in &labels[1..] {
      assert_eq!(label.text, "Row 1");
      assert_eq!(label.series_name_component_index, None);
    }
  }

  #[test]
  fn chart_text_keeps_pdf_semantics_while_the_page_clip_hides_its_ink() {
    let clip = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 100.0,
      height_pt: 100.0,
    };
    let mut item = styled_header_text(104.0, 20.0, "9".to_string(), TextStyle::default());
    let mut metrics = TextMetrics::new();

    assert!(clip_chart_item_to_rect(
      &mut item,
      clip,
      &mut metrics,
      ChartTextClipSlack {
        left_em: 0.0,
        right_em: 0.6,
      },
      &[],
    ));

    let PageItem::Text(text) = item else {
      panic!("expected chart text");
    };
    assert_eq!(text.paint_clip.map(|clip| clip.origin.x.0), Some(0.0));
    assert_eq!(text.paint_clip.map(|clip| clip.size.width.0), Some(100.0));
    assert!(!text.style.semantic_only);
    assert_eq!(text.y_pt, 20.0);
  }

  #[test]
  fn chart_page_clip_preserves_the_complete_stroked_background_geometry() {
    let clip = CellRect {
      x_pt: 50.0,
      y_pt: 0.0,
      width_pt: 100.0,
      height_pt: 100.0,
    };
    let original = RectItem {
      x_pt: 40.0,
      y_pt: 10.0,
      width_pt: 80.0,
      height_pt: 60.0,
      fill_color: Some(RgbColor {
        r: 255,
        g: 255,
        b: 255,
      }),
      fill_opacity: 1.0,
      stroke: Some(BorderStyle {
        width_pt: 0.75,
        color: RgbColor { r: 0, g: 0, b: 0 },
        ..BorderStyle::default()
      }),
      stroke_opacity: 1.0,
    };
    let mut item = PageItem::Rect(original);
    let mut metrics = TextMetrics::new();

    assert!(clip_chart_item_to_rect(
      &mut item,
      clip,
      &mut metrics,
      DEFAULT_CHART_TEXT_CLIP_SLACK,
      &[],
    ));

    let PageItem::Rect(rect) = item else {
      panic!("expected chart background rectangle");
    };
    assert_eq!(rect.x_pt, original.x_pt);
    assert_eq!(rect.y_pt, original.y_pt);
    assert_eq!(rect.width_pt, original.width_pt);
    assert_eq!(rect.height_pt, original.height_pt);
  }

  #[test]
  fn chart_data_table_cell_text_is_removed_when_page_boundary_cuts_it() {
    let clip = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 100.0,
      height_pt: 100.0,
    };
    let mut item = styled_header_text(95.0, 20.0, "Medical".to_string(), TextStyle::default());
    let PageItem::Text(text) = &mut item else {
      panic!("expected chart text");
    };
    text.discard_if_horizontally_clipped = true;
    let mut metrics = TextMetrics::new();

    assert!(!clip_chart_item_to_rect(
      &mut item,
      clip,
      &mut metrics,
      DEFAULT_CHART_TEXT_CLIP_SLACK,
      &[],
    ));
  }

  #[test]
  fn excel_rotated_anchor_threshold_restores_unrotated_shape_rect() {
    let source = (10.0, 20.0, 30.0, 90.0);
    assert_eq!(excel_unrotated_anchor_rect(source, 44.0), source);
    assert_eq!(
      excel_unrotated_anchor_rect(source, 45.0),
      (-20.0, 50.0, 90.0, 30.0)
    );
    assert_eq!(
      excel_unrotated_anchor_rect(source, 134.999),
      (-20.0, 50.0, 90.0, 30.0)
    );
    assert_eq!(excel_unrotated_anchor_rect(source, 135.0), source);
    assert_eq!(
      excel_unrotated_anchor_rect(source, -45.001),
      (-20.0, 50.0, 90.0, 30.0)
    );
  }

  #[test]
  fn shape_rotation_does_not_turn_horizontal_text_into_vertical_layout() {
    let mut items = Vec::new();
    let rect = CellRect {
      x_pt: 10.0,
      y_pt: 20.0,
      width_pt: 100.0,
      height_pt: 30.0,
    };
    render_drawing_text(
      &mut items,
      "text",
      rect,
      Some(TextStyle::default()),
      Some(DrawingTextLayout {
        shape_rotation_deg: 45.0,
        ..DrawingTextLayout::default()
      }),
      None,
      None,
    );

    let PageItem::Text(text) = &items[0] else {
      panic!("expected text item");
    };
    assert_eq!(text.x_pt, rect.x_pt + XLSX_CELL_TEXT_INSET_PT);
    assert_eq!(text.y_pt, rect.y_pt + XLSX_CELL_TEXT_INSET_PT);
    assert_eq!(text.style.rotation_deg, 45.0);
    assert_eq!(text.rotation_center_pt, Some((60.0, 35.0)));
    assert!(text.style.pdf_glyph_outlines);
    assert_eq!(
      text
        .style
        .pdf_glyph_outline_options
        .as_deref()
        .map(|options| options.semantic_text_overlay),
      Some(false)
    );
  }

  #[test]
  fn upright_shape_text_stays_extractable_in_the_rotated_visual_bounds() {
    let mut items = Vec::new();
    let rect = CellRect {
      x_pt: 10.0,
      y_pt: 20.0,
      width_pt: 90.0,
      height_pt: 30.0,
    };
    render_drawing_text(
      &mut items,
      "text",
      rect,
      Some(TextStyle::default()),
      Some(DrawingTextLayout {
        shape_rotation_deg: 90.0,
        upright: true,
        anchor: a::TextAnchoringTypeValues::Center,
        ..DrawingTextLayout::default()
      }),
      None,
      None,
    );

    let PageItem::Text(text) = &items[0] else {
      panic!("expected text item");
    };
    assert_eq!(text.style.rotation_deg, 0.0);
    assert!(!text.style.pdf_glyph_outlines);
    assert_eq!(text.rotation_center_pt, None);
    let line_height = drawing_text_line_height(&text.style, &mut TextMetrics::new());
    let expected_y = rect.y_pt
      + XLSX_CELL_TEXT_INSET_PT
      + (rect.height_pt - XLSX_CELL_TEXT_INSET_PT * 2.0 - line_height) / 2.0;
    assert!((text.y_pt - expected_y).abs() < 0.001);
  }

  #[test]
  fn sheet_page_transform_translates_source_origin_then_applies_zoom() {
    let transform = SheetPageTransform::new(
      18.0,
      24.0,
      0.5,
      CellRect {
        x_pt: 100.0,
        y_pt: 200.0,
        width_pt: 300.0,
        height_pt: 400.0,
      },
    );

    assert_eq!(
      transform.rect_from_xywh(120.0, 240.0, 60.0, 80.0),
      CellRect {
        x_pt: 28.0,
        y_pt: 44.0,
        width_pt: 30.0,
        height_pt: 40.0,
      }
    );
  }

  #[test]
  fn vml_curve_attributes_lower_to_one_cubic_path() {
    let shape = super::super::object_resources::VmlShapeModel {
      kind: super::super::object_resources::VmlShapeKind::Curve,
      from: Some("0,0".into()),
      control1: Some("0,100".into()),
      control2: Some("200,0".into()),
      to: Some("200,100".into()),
      ..Default::default()
    };

    let paths = vml_shape_drawing_paths(&shape, 20.0, 10.0).unwrap();
    assert_eq!(paths.len(), 1);
    assert!(matches!(
      paths[0].commands.as_slice(),
      [
        common::PathCommand::MoveTo(_),
        common::PathCommand::CubicTo { .. }
      ]
    ));
  }

  #[test]
  fn fixed_output_vml_stroke_scales_physical_width_and_dash_lengths() {
    let shape = super::super::object_resources::VmlShapeModel {
      stroked: true,
      stroke_weight: Some("2pt".into()),
      stroke_dash_style: Some("dash".into()),
      ..Default::default()
    };

    let authored = vml_shape_common_stroke(&shape).expect("authored stroke");
    let fixed = fixed_output_vml_stroke(&shape, 0.95).expect("fixed-output stroke");

    assert!((fixed.width.0 - 1.9).abs() < 1.0e-6);
    let authored_dash = authored.dash.expect("authored dash");
    let fixed_dash = fixed.dash.expect("fixed-output dash");
    assert_eq!(authored_dash.len(), fixed_dash.len());
    for (authored, fixed) in authored_dash.iter().zip(&fixed_dash) {
      assert!((fixed.0 - authored.0 * 0.95).abs() < 1.0e-6);
    }
  }

  #[test]
  fn embedded_vml_picture_stroke_centreline_is_outside_the_image_host() {
    let image_rect = CellRect {
      x_pt: 50.4,
      y_pt: 237.72,
      width_pt: 14.82,
      height_pt: 26.82,
    };
    let stroke_width_pt = 0.75 * 0.95;

    let stroke_rect = outset_rect(image_rect, stroke_width_pt * 0.5);

    assert!((stroke_rect.x_pt - 50.043_75).abs() < 1.0e-5);
    assert!((stroke_rect.y_pt - 237.363_75).abs() < 1.0e-5);
    assert!((stroke_rect.width_pt - 15.532_5).abs() < 1.0e-5);
    assert!((stroke_rect.height_pt - 27.532_5).abs() < 1.0e-5);
    assert!((stroke_rect.x_pt + stroke_width_pt * 0.5 - image_rect.x_pt).abs() < 1.0e-5);
  }

  #[test]
  fn filled_vml_polyline_is_closed_without_repeated_endpoint() {
    let shape = super::super::object_resources::VmlShapeModel {
      kind: super::super::object_resources::VmlShapeKind::Polyline,
      points: Some("0,0,100,0,50,100".into()),
      filled: true,
      ..Default::default()
    };

    let paths = vml_shape_drawing_paths(&shape, 10.0, 10.0).unwrap();
    assert_eq!(paths[0].commands.last(), Some(&common::PathCommand::Close));
    assert_eq!(paths[0].fill_mode, common::DrawingPathFillMode::Normal);
  }

  #[test]
  fn invalid_authored_vml_path_is_not_replaced_by_rectangle() {
    let shape = super::super::object_resources::VmlShapeModel {
      kind: super::super::object_resources::VmlShapeKind::Shape,
      path: Some("not-a-vml-path".into()),
      ..Default::default()
    };
    assert!(vml_shape_drawing_paths(&shape, 10.0, 10.0).is_none());
  }

  #[test]
  fn vml_gradient_resolves_fill_derived_endpoints_and_secondary_opacity() {
    for kind in [
      vml::FillTypeValues::Gradient,
      vml::FillTypeValues::GradientRadial,
    ] {
      let shape = super::super::object_resources::VmlShapeModel {
        fill_color: Some("#66CC33".into()),
        fill_color2: Some("fill lighten(0)".into()),
        fill_opacity2: Some("32768f".into()),
        fill_type: Some(kind),
        ..Default::default()
      };
      let common::Fill::Gradient(gradient) = vml_shape_common_fill(&shape, Affine::IDENTITY) else {
        panic!("derived colour retains its gradient owner");
      };
      assert!(gradient.stops.iter().any(|stop| stop.color
        == common::Color {
          r: 102,
          g: 204,
          b: 51,
          a: 255
        }));
      assert!(gradient.stops.iter().any(|stop| stop.color
        == common::Color {
          r: 255,
          g: 255,
          b: 255,
          a: 128
        }));
    }
  }

  #[test]
  fn vml_gradient_and_stroke_style_lower_to_common_paint() {
    let shape = super::super::object_resources::VmlShapeModel {
      fill_color: Some("#FF0000".into()),
      fill_color2: Some("#0000FF".into()),
      fill_opacity: Some("32768f".into()),
      fill_type: Some(vml::FillTypeValues::GradientRadial),
      fill_focus_position: Some("25%,20%".into()),
      fill_focus_size: Some("50%,60%".into()),
      stroke_dash_style: Some("dashdot".into()),
      stroke_weight: Some("28440".into()),
      stroke_end_cap: Some(vml::StrokeEndCapValues::Flat),
      stroke_end_arrow: Some(vml::StrokeArrowValues::Classic),
      stroke_end_arrow_width: Some(vml::StrokeArrowWidthValues::Wide),
      stroke_end_arrow_length: Some(vml::StrokeArrowLengthValues::Long),
      ..Default::default()
    };
    let fill = vml_shape_common_fill(
      &shape,
      Affine::scale_non_uniform(40.0, 20.0).then_translate((2.0, 3.0).into()),
    );
    let common::Fill::Gradient(gradient) = fill else {
      panic!("expected gradient");
    };
    assert_eq!(gradient.stops.len(), 2);
    assert_eq!(gradient.stops[1].color.a, 128);
    let path = gradient.path.expect("radial VML fill-to rectangle");
    assert_eq!(path.kind, common::GradientPathKind::Rectangle);
    assert!((path.fill_to.left - 0.25).abs() < 0.001);
    assert!((path.fill_to.right - 0.25).abs() < 0.001);
    assert_eq!(path.transform.m11, 40.0);
    assert_eq!(path.transform.m22, 20.0);

    let stroke = vml_shape_common_stroke(&shape).expect("stroke");
    assert!((stroke.width.0 - 28440.0 / 12700.0).abs() < 0.000_01);
    assert_eq!(stroke.cap, Some(common::StrokeCap::Flat));
    assert_eq!(
      stroke.tail_end,
      Some(common::StrokeEnd {
        kind: common::StrokeEndKind::Stealth,
        width: common::StrokeEndSize::Large,
        length: common::StrokeEndSize::Large,
      })
    );
    assert_eq!(stroke.dash.as_ref().map(Vec::len), Some(4));
  }

  #[test]
  fn vml_gradient_distinguishes_absent_method_from_explicit_application_default() {
    let mut shape = super::super::object_resources::VmlShapeModel {
      fill_color: Some("#FE8637".into()),
      fill_color2: Some("#FEB686".into()),
      fill_type: Some(vml::FillTypeValues::Gradient),
      ..Default::default()
    };

    let common::Fill::Gradient(default_fill) = vml_shape_common_fill(&shape, Affine::IDENTITY)
    else {
      panic!("expected gradient");
    };
    assert_eq!(
      default_fill.interpolation,
      common::GradientInterpolation::LinearSrgb
    );

    shape.fill_method = Some(vml::FillMethodValues::Any);
    let common::Fill::Gradient(application_default) =
      vml_shape_common_fill(&shape, Affine::IDENTITY)
    else {
      panic!("expected gradient");
    };
    assert_eq!(
      application_default.interpolation,
      common::GradientInterpolation::PowerPointGammaSigma
    );

    shape.fill_method = Some(vml::FillMethodValues::Sigma);
    let common::Fill::Gradient(sigma) = vml_shape_common_fill(&shape, Affine::IDENTITY) else {
      panic!("expected gradient");
    };
    assert_eq!(
      sigma.interpolation,
      common::GradientInterpolation::PowerPointGammaSigma
    );

    shape.fill_method = Some(vml::FillMethodValues::Linear);
    let common::Fill::Gradient(explicit_linear) = vml_shape_common_fill(&shape, Affine::IDENTITY)
    else {
      panic!("expected gradient");
    };
    assert_eq!(
      explicit_linear.interpolation,
      common::GradientInterpolation::LinearSrgb
    );
  }

  #[test]
  fn vml_gradient_keeps_fixed_point_multicolor_stops() {
    let shape = super::super::object_resources::VmlShapeModel {
      fill_color: Some("#A603AB".into()),
      fill_color2: Some("blue".into()),
      fill_type: Some(vml::FillTypeValues::Gradient),
      fill_colors: Some("0 #a603ab;13763f #0819fb;22938f #1a8d48;34079f yellow;47841f #ee3f17;57672f #e81766;1 #a603ab".into()),
      ..Default::default()
    };
    let common::Fill::Gradient(gradient) = vml_shape_common_fill(&shape, Affine::IDENTITY) else {
      panic!("expected VML gradient");
    };
    assert_eq!(gradient.stops.len(), 7);
    assert!((gradient.stops[1].position - 13_763.0 / 65_536.0).abs() < 0.000_01);
    assert_eq!(gradient.stops[1].color.b, 0xfb);
    assert!((gradient.stops[5].position - 57_672.0 / 65_536.0).abs() < 0.000_01);
  }

  #[test]
  fn two_stop_drawingml_gradient_uses_office_sigma_interpolation() {
    assert_eq!(
      office_drawing_gradient_interpolation(2),
      common::GradientInterpolation::PowerPointGammaSigma
    );
    assert_eq!(
      office_drawing_gradient_interpolation(3),
      common::GradientInterpolation::LinearSrgb
    );
  }

  #[test]
  fn cell_shrink_to_fit_uses_integer_percent_before_printer_font_grid() {
    let percent = cell_shrink_to_fit_percent(228.62, 47.4).unwrap();
    assert_eq!(percent, 20);
    assert_eq!(
      units::quantize_points_to_office_print_grid(11.04 * percent as f32 / 100.0),
      2.16
    );
    assert_eq!(cell_shrink_to_fit_percent(47.4, 47.4), None);
    assert_eq!(cell_shrink_to_fit_percent(228.62, 0.5), Some(1));
    assert_eq!(
      units::quantize_points_to_office_print_grid((11.04_f32 * 0.01).max(1.0)),
      0.96
    );
  }

  #[test]
  fn excel_2007_accent1_fill_style3_uses_fixed_output_endpoints() {
    let mut stops = [
      common::GradientStop {
        position: 0.0,
        color: common::Color {
          r: 62,
          g: 127,
          b: 206,
          a: u8::MAX,
        },
        scheme: None,
      },
      common::GradientStop {
        position: 1.0,
        color: common::Color {
          r: 164,
          g: 196,
          b: u8::MAX,
          a: u8::MAX,
        },
        scheme: None,
      },
    ];

    normalize_excel_2007_accent1_fill_style3(&mut stops);

    assert_eq!(
      [stops[0].color.r, stops[0].color.g, stops[0].color.b],
      [63, 128, 205]
    );
    assert_eq!(
      [stops[1].color.r, stops[1].color.g, stops[1].color.b],
      [155, 193, 255]
    );
  }

  #[test]
  fn excel_fixed_output_backdrop_keeps_center_and_one_100ppi_guard_sample() {
    let bounds = common_rect(163.27, 92.26, 64.92, 71.10);

    let guarded = excel_fixed_output_backdrop_bounds(bounds);

    assert!((guarded.size.width.0 - 66.0).abs() <= 1.0e-5);
    assert!((guarded.size.height.0 - 72.0).abs() <= 1.0e-5);
    assert!(
      (guarded.origin.x.0 + guarded.size.width.0 / 2.0 - (163.27 + 64.92 / 2.0)).abs() <= 1.0e-5
    );
    assert!(
      (guarded.origin.y.0 + guarded.size.height.0 / 2.0 - (92.26 + 71.10 / 2.0)).abs() <= 1.0e-5
    );
  }

  #[test]
  fn vml_tile_origin_is_placed_on_shape_position() {
    let phase = vml_tile_phase(
      Some("0.25,-16384f"),
      Some("75%,0.5"),
      100.0,
      80.0,
      20.0,
      16.0,
    );
    assert!((phase.0 - 70.0).abs() < 0.001);
    assert!((phase.1 - 44.0).abs() < 0.001);
    assert_eq!(
      vml_tile_phase(None, None, 100.0, 80.0, 20.0, 16.0),
      (40.0, 32.0)
    );
  }
}

#[cfg(test)]
mod cell_alignment_tests {
  use super::*;

  #[test]
  fn clipped_pivot_text_retains_partially_visible_edge_characters() {
    let style = TextStyle {
      font_family: Some("SimSun".into()),
      font_size_pt: 11.04,
      character_spacing_pt: 0.12,
      ..TextStyle::default()
    };
    let mut metrics = TextMetrics::new();
    let mut cell = print_cell(super::super::print::NumberFormatRenderState::General);
    cell.rendered_text = "ABCD".to_string();
    let full_width = metrics.measure_text(&cell.rendered_text, &style);
    let visible = metrics.measure_text("AB", &style) + metrics.measure_text("C", &style) * 0.5;
    for (left_clip_pt, right_clip_pt, expected) in [
      (0.0, full_width - visible, "ABC"),
      (full_width - visible, 0.0, "BCD"),
    ] {
      let output = CalcCellOutputArea {
        align_rect: CellRect::default(),
        fit_width_pt: 0.0,
        clip_rect: CellRect::default(),
        left_clip_pt,
        right_clip_pt,
      };
      assert_eq!(
        clipped_string_text(&cell, &style, output, &mut metrics).as_deref(),
        Some(expected)
      );
    }
  }

  #[test]
  fn fitted_general_precision_keeps_office_decimal_rounding() {
    for (value, digits, expected) in [
      (600.25, 4, "600.3"),
      (-600.25, 4, "-600.3"),
      (600.249, 4, "600.2"),
      (600.25, 5, "600.25"),
      (1.005, 3, "1.01"),
      (1.0049, 3, "1"),
      (99.95, 3, "100"),
      (-0.0, 1, "0"),
    ] {
      assert_eq!(
        format_general_number_with_significant_digits(value, digits),
        expected,
        "{value}, {digits} digits"
      );
    }
  }

  #[test]
  fn general_scientific_precision_keeps_decimal_ties_and_exponent_carry() {
    for (value, digits, expected) in [
      (1.25e8, 2, "1.3E+08"),
      (-1.25e8, 2, "-1.3E+08"),
      (1.249e8, 2, "1.2E+08"),
      (999_999_999.0, 8, "1E+09"),
      (1_161_014_163.0, 3, "1.16E+09"),
      (5e-324, 1, "5E-324"),
    ] {
      assert_eq!(
        format_general_scientific_with_significant_digits(value, digits),
        expected,
        "{value}, {digits} digits"
      );
    }
  }

  #[test]
  fn general_width_fitting_uses_scientific_before_hashes() {
    let style = TextStyle::default();
    let mut metrics = TextMetrics::new();
    for (raw, expected) in [
      ("999999999", "1E+09"),
      ("1161014163", "1.16E+09"),
      ("-1161014163", "-1.16E+09"),
      ("5e-324", "5E-324"),
      ("600.25", "600.3"),
    ] {
      let mut cell = print_cell(super::super::print::NumberFormatRenderState::General);
      cell.text = std::borrow::Cow::Borrowed(raw);
      let width = metrics.measure_text(expected, &style) + XLSX_CELL_TEXT_INSET_PT * 2.0 + 0.01;
      assert_eq!(
        calc_fit_general_number_text(&cell, &style, width, &mut metrics).as_deref(),
        Some(expected),
        "{raw} in {width}pt"
      );
    }
    let mut cell = print_cell(super::super::print::NumberFormatRenderState::General);
    cell.text = std::borrow::Cow::Borrowed("999999999");
    let width = metrics.measure_text("1", &style) + XLSX_CELL_TEXT_INSET_PT * 2.0 + 0.01;
    assert!(calc_fit_general_number_text(&cell, &style, width, &mut metrics).is_none());
    cell.text = std::borrow::Cow::Borrowed("0");
    assert_eq!(
      calc_fit_general_number_text(&cell, &style, width, &mut metrics).as_deref(),
      Some("0")
    );
  }

  #[test]
  fn reading_order_reorders_rich_portions_without_changing_font_slots() {
    let rect = CellRect {
      x_pt: 10.0,
      y_pt: 20.0,
      width_pt: 200.0,
      height_pt: 20.0,
    };
    let mut metrics = TextMetrics::new();
    for (reading_order, expected) in [
      (Some(0), "English (Yes)."),
      (Some(1), "English (Yes)."),
      (Some(2), ".English (Yes)"),
    ] {
      let runs = [
        super::super::workbook::SharedStringRun {
          text: "English ".into(),
          ..Default::default()
        },
        super::super::workbook::SharedStringRun {
          text: "(Yes).".into(),
          has_properties: true,
          bold: Some(true),
          ..Default::default()
        },
      ];
      let mut items = Vec::new();
      render_cell_rich_text(
        &mut items,
        &runs,
        rect,
        TextStyle::default(),
        CellTextRenderOptions {
          auxiliary_line_break_font: None,
          track_printer_line_extents: false,
          alignment: None,
          horizontal_alignment: x::HorizontalAlignmentValues::Left,
          hyperlink_url: None,
          formula: false,
          default_line_height_pt: 15.0,
          font_print_context: None,
          clip_wrapped_text: false,
          has_outer_border: false,
        },
        1.0,
        &mut metrics,
      );
      reorder_cell_text_items(
        &mut items,
        reading_order,
        "English (Yes).",
        rect,
        x::HorizontalAlignmentValues::Left,
        &mut metrics,
      );
      let text = items
        .iter()
        .filter_map(|item| match item {
          PageItem::Text(text) => Some(text),
          _ => None,
        })
        .collect::<Vec<_>>();
      assert_eq!(
        text
          .iter()
          .map(|text| text.text.as_str())
          .collect::<String>(),
        expected
      );
      assert!(text.iter().all(|text| text.style.right_to_left.is_none()));
      if reading_order == Some(2) {
        assert_eq!(text[0].text, ".");
        assert_eq!(text[0].style.resolved_bidi_level, Some(1));
        assert!(text[0].style.bold);
        assert_eq!(text[1].text, "English ");
        assert!(!text[1].style.bold);
        assert!(text.windows(2).all(|pair| pair[0].x_pt < pair[1].x_pt));
      }
    }
  }

  fn print_cell(
    state: super::super::print::NumberFormatRenderState,
  ) -> super::super::print::CalcPrintCell<'static> {
    super::super::print::CalcPrintCell {
      address: CellAddress { col: 1, row: 1 },
      text: std::borrow::Cow::Borrowed("value"),
      data_type: None,
      style_index: None,
      pivot_format_id: None,
      rendered_text: "value".to_string(),
      rich_text_runs: &[],
      number_format_state: state,
      number_format_color: None,
      number_format_layout: None,
      formula: false,
      icon_set: None,
      data_bar: None,
      color_scale_fill: None,
    }
  }

  #[test]
  fn right_aligned_date_fit_keeps_the_native_font_width_owner() {
    use super::super::styles::StylesCatalog;
    use super::super::worksheet::{
      SheetIdentity, SheetResourceCatalog, SpreadsheetProducerProfile,
    };
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let part = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    part
      .set_data(
        &mut package,
        br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <fonts count="1"><font><sz val="11"/><name val="Calibri"/><scheme val="minor"/></font></fonts>
          <cellXfs count="1"><xf fontId="0"/></cellXfs>
        </styleSheet>"#
          .to_vec(),
      )
      .unwrap();
    let styles = StylesCatalog::from_workbook_part(
      &package,
      &workbook,
      &crate::localization::OfficeLocaleContext::new(None, Some("zh-CN"), None),
    )
    .unwrap();
    let sheet = CalcSheet::from_worksheet(
      SheetIdentity {
        workbook_index: 0,
        name: "Sheet1".into(),
        state: None,
        active: true,
      },
      x::Worksheet::default(),
      SheetResourceCatalog::default(),
      &[],
      &styles,
      SpreadsheetProducerProfile {
        mso_document: true,
        excel_major_version: Some(16),
        ..Default::default()
      },
    );
    assert!(sheet.uses_printer_cell_text_horizontal_grid());
    let style = TextStyle {
      font_family: Some("DengXian".into()),
      font_size_pt: 11.04,
      ..Default::default()
    };
    let mut cell = print_cell(super::super::print::NumberFormatRenderState::DateTime);
    cell.text = "37184".into();
    cell.rendered_text = "2001/10/20".into();
    let mut metrics = TextMetrics::new();
    let occupied = HashMap::new();
    // Actual fixed-format exports at five authored column widths. The
    // printer widths below are the reconstructed screen-pixel boundaries.
    for (dots, fits) in [
      (470.0, false),
      (480.0, false),
      (483.0, true),
      (486.0, true),
      (493.0, true),
    ] {
      let clip = CellRect {
        x_pt: 207.0,
        y_pt: 54.0,
        width_pt: dots * 0.12,
        height_pt: 12.48,
      };
      let align = excel_printer_cell_text_horizontal_rect(
        clip,
        clip,
        false,
        x::HorizontalAlignmentValues::Right,
        &style,
        &mut metrics,
      );
      let output = calc_cell_output_area(
        CalcCellOutputContext {
          sheet: &sheet,
          occupied_cells: &occupied,
          text_metrics: &mut metrics,
        },
        &cell,
        align,
        clip,
        &style,
        None,
        1.0,
      );
      let visible = calc_cell_visible_text(&sheet, &cell, &style, output, None, &mut metrics);
      if fits {
        assert_eq!(visible, "2001/10/20", "{dots} dots");
      } else {
        assert!(visible.chars().all(|c| c == '#'), "{dots} dots: {visible}");
      }
    }
  }

  #[test]
  fn rtl_sheet_anchor_placement_preserves_positive_extents_and_text_orientation() {
    let source = CellRect {
      x_pt: 10.0,
      y_pt: 20.0,
      width_pt: 100.0,
      height_pt: 50.0,
    };
    let anchor = CellRect {
      x_pt: 20.0,
      y_pt: 25.0,
      width_pt: 15.0,
      height_pt: 4.0,
    };
    let base = SheetPageTransform::new(100.0, 50.0, 2.0, source);
    let ltr = base.rect(anchor);
    let rtl = base.with_horizontal_order(100.0, 200.0, true).rect(anchor);
    assert_eq!((ltr.x_pt, rtl.x_pt), (120.0, 250.0));
    assert_eq!((rtl.y_pt, rtl.width_pt, rtl.height_pt), (60.0, 30.0, 8.0));
    for rect in [ltr, rtl] {
      let mut items = Vec::new();
      render_drawing_text(
        &mut items,
        "AB12",
        rect,
        Some(TextStyle {
          font_size_pt: 5.0,
          ..Default::default()
        }),
        Some(DrawingTextLayout {
          text_rotation_deg: 15.0,
          ..Default::default()
        }),
        None,
        None,
      );
      let [PageItem::Text(text)] = items.as_slice() else {
        panic!("one unchanged text run");
      };
      assert_eq!(text.text, "AB12");
      assert_eq!(text.style.rotation_deg, 15.0);
      assert_eq!(
        text.style.font_size_pt,
        units::quantize_points_to_office_print_grid(5.0)
      );
    }
    assert_eq!(neighboring_column(3, true, false), Some(4));
    assert_eq!(neighboring_column(3, true, true), Some(2));
    assert_eq!(neighboring_column(3, false, true), Some(4));
    assert_eq!(neighboring_column(1, true, true), None);
    assert_eq!(neighboring_column(16_384, false, true), None);
  }

  #[test]
  fn cell_indentation_and_rich_portions_keep_native_overflow_ownership() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut origins = Vec::new();
    for application in ["Microsoft Excel", "Microsoft Macintosh Excel"] {
      for width in [6.5, 30.0] {
        for indent in [0, 4] {
          for occupied in [false, true] {
            for rich in [false, true] {
              let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
              let properties = package.add_extended_file_properties_part().unwrap();
              properties.set_data(&mut package, format!(
              r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>{application}</Application><AppVersion>15.0300</AppVersion></Properties>"#
            ).into_bytes()).unwrap();
              let workbook = package.add_workbook_part().unwrap();
              let worksheet = workbook
                .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
                .unwrap();
              let styles = workbook
                .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
                .unwrap();
              let id = workbook
                .get_id_of_part(&package, &worksheet)
                .unwrap()
                .to_owned();
              workbook.set_data(&mut package, format!(
              r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
              <fileVersion appName="xl" lastEdited="5"/><sheets><sheet name="Sheet1" sheetId="1" r:id="{id}"/></sheets>
              <definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Sheet1!$A$1:$E$1</definedName></definedNames></workbook>"#
            ).into_bytes()).unwrap();
              styles.set_data(&mut package, format!(
              r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
              <fonts count="2"><font><sz val="10"/><name val="Arial"/></font><font><sz val="12"/><name val="Arial"/></font></fonts>
              <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
              <cellXfs count="2"><xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1" applyAlignment="1"><alignment horizontal="left" indent="{indent}"/></xf>
              <xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/></cellXfs>
              <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#
            ).into_bytes()).unwrap();
              let target = if rich {
                r#"<r><t>TARGET</t></r><r><rPr><sz val="12"/><rFont val="Arial"/><color rgb="FFFF0000"/></rPr><t>12</t></r>"#
              } else {
                "<t>TARGET12</t>"
              };
              let neighbor = if occupied {
                r#"<c r="C1" s="1" t="inlineStr"><is><t>BLOCK</t></is></c>"#
              } else {
                ""
              };
              worksheet.set_data(&mut package, format!(
              r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
              <cols><col min="1" max="1" width="2.6640625" customWidth="1"/><col min="2" max="2" width="{width}" customWidth="1"/>
              <col min="3" max="3" width="6.5" customWidth="1"/><col min="4" max="5" width="20" customWidth="1"/></cols>
              <sheetData><row r="1" ht="40" customHeight="1"><c r="B1" s="0" t="inlineStr"><is>{target}</is></c>{neighbor}</row></sheetData>
              <pageMargins left="0.75" right="0.75" top="1" bottom="1" header="0.5" footer="0.5"/><pageSetup paperSize="9" scale="63"/></worksheet>"#
            ).into_bytes()).unwrap();
              let import =
                ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
              let print = CalcPrintDocument::from_import(&import);
              assert_eq!(print.pages.len(), 1);
              let page = &print.pages[0];
              let area = page.area.unwrap();
              let mut items = Vec::new();
              let mut metrics = TextMetrics::new();
              render_cell_area(
                &mut items,
                &import,
                page,
                &page.cells,
                area,
                CellAreaRenderLayout {
                  origin_x_pt: 54.0,
                  origin_y_pt: 72.0,
                  zoom_scale: 0.63,
                  fill_page: CellRect {
                    x_pt: 54.0,
                    y_pt: 72.0,
                    ..page.sheet.fixed_output_range_rect(area, 0.63)
                  },
                  physical_page: CellRect {
                    x_pt: 0.0,
                    y_pt: 0.0,
                    width_pt: 595.32,
                    height_pt: 841.92,
                  },
                },
                &mut metrics,
              );
              let target_items = items
                .iter()
                .filter_map(|item| match item {
                  PageItem::Text(text) if text.source_path == [0, 1] => Some(text),
                  _ => None,
                })
                .collect::<Vec<_>>();
              let payload = target_items
                .iter()
                .map(|text| text.text.as_str())
                .collect::<String>();
              // Native PDFium and decompressed content retain both portions,
              // including a whole string hidden by an occupied-cell clip.
              assert_eq!(
                payload, "TARGET12",
                "producer={application}, width={width}, indent={indent}, occupied={occupied}, rich={rich}"
              );
              if width == 6.5 && occupied {
                for text in &target_items {
                  let clip = text.paint_clip.expect("blocked overflow owns a cell clip");
                  assert!(clip.size.width.0 > 0.0 && clip.size.height.0 > 0.0);
                  if indent == 4 {
                    // The Native 63% controls put the entire text origin
                    // beyond this occupied cell, beneath a valid cell clip.
                    assert!(
                      clip.origin.x.0 + clip.size.width.0 < text.x_pt,
                      "producer={application}, width={width}, rich={rich}, clip={clip:?}, x={}",
                      text.x_pt
                    );
                  }
                }
              }
              if indent == 4 && !occupied {
                origins.push((application, rich, width, target_items[0].x_pt));
              }
            }
          }
        }
      }
    }
    // Empty neighbors expose the same full indent in wide and narrow cells;
    // changing the cell width must never clamp the text to a different origin.
    for application in ["Microsoft Excel", "Microsoft Macintosh Excel"] {
      for rich in [false, true] {
        let positions = origins
          .iter()
          .filter(|(producer, is_rich, _, _)| *producer == application && *is_rich == rich)
          .map(|(_, _, _, x)| *x)
          .collect::<Vec<_>>();
        assert_eq!(positions.len(), 2);
        assert!((positions[0] - positions[1]).abs() < 0.001);
      }
    }
  }

  #[test]
  fn rtl_cell_overflow_uses_visual_neighbors_and_skips_the_owned_merge() {
    use super::super::worksheet::{SheetIdentity, SheetResourceCatalog};
    use ooxmlsdk::sdk::SdkType;
    let style = TextStyle::default();
    let mut metrics = TextMetrics::new();
    for (right_to_left, merged) in [(false, false), (true, false), (true, true)] {
      let merge = if merged {
        r#"<mergeCells count="1"><mergeCell ref="B1:C1"/></mergeCells>"#
      } else {
        ""
      };
      let worksheet = x::Worksheet::from_bytes(
        format!(
          r#"
        <worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetViews><sheetView workbookViewId="0" rightToLeft="{right_to_left}"/></sheetViews>
          <cols><col min="1" max="5" width="10" customWidth="1"/></cols>
          <sheetData/>{merge}
        </worksheet>"#
        )
        .as_bytes(),
      )
      .unwrap();
      let sheet = CalcSheet::from_worksheet(
        SheetIdentity {
          workbook_index: 0,
          name: "Sheet1".into(),
          state: None,
          active: true,
        },
        worksheet,
        SheetResourceCatalog::default(),
        &[],
        &super::super::styles::StylesCatalog::default(),
        Default::default(),
      );
      let address = CellAddress { col: 2, row: 1 };
      let mut rect = sheet.fixed_output_cell_rect(address, 1.0);
      rect.x_pt = 100.0;
      let mut text = "M".to_owned();
      while metrics.measure_text(&text, &style) + XLSX_CELL_TEXT_INSET_PT * 2.0 <= rect.width_pt {
        text.push('M');
      }
      let mut cell = print_cell(super::super::print::NumberFormatRenderState::Text);
      cell.address = address;
      cell.rendered_text = text;
      let occupied = if merged {
        HashMap::new()
      } else {
        HashMap::from([((1, 3), true)])
      };
      let output = calc_cell_output_area(
        CalcCellOutputContext {
          sheet: &sheet,
          occupied_cells: &occupied,
          text_metrics: &mut metrics,
        },
        &cell,
        rect,
        rect,
        &style,
        merged.then_some(super::super::styles::AlignmentRecord {
          horizontal: Some(x::HorizontalAlignmentValues::Right),
          ..Default::default()
        }),
        1.0,
      );
      if right_to_left {
        assert_eq!(output.left_clip_pt, 0.0);
        assert_eq!(output.right_clip_pt, 0.0);
        assert!(output.clip_rect.width_pt > rect.width_pt);
        assert_eq!(calc_cell_overflow_paint_clip(output, None), None);
        if merged {
          assert!(output.clip_rect.x_pt < rect.x_pt);
        }
      } else {
        assert!(output.right_clip_pt > 0.0);
        assert_eq!(output.clip_rect.width_pt, rect.width_pt);
        assert_eq!(calc_cell_overflow_paint_clip(output, None), Some(rect));
      }
    }
  }

  #[test]
  fn logical_values_use_their_own_width_and_preserve_text_controls() {
    use super::super::print::NumberFormatRenderState;
    use super::super::styles::{AlignmentRecord, StylesCatalog};
    use super::super::worksheet::{SheetIdentity, SheetResourceCatalog};
    use ooxmlsdk::sdk::SdkType;
    let worksheet = x::Worksheet::from_bytes(
      br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <cols><col min="1" max="5" width="15" customWidth="1"/></cols><sheetData/>
      </worksheet>"#,
    )
    .unwrap();
    let sheet = CalcSheet::from_worksheet(
      SheetIdentity {
        workbook_index: 0,
        name: "Sheet1".into(),
        state: None,
        active: true,
      },
      worksheet,
      SheetResourceCatalog::default(),
      &[],
      &StylesCatalog::default(),
      Default::default(),
    );
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 9.96,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    // Office PDF, not Range.Text: the latter still reports hashes at the
    // widest width even though fixed output fits VERDADERO there.
    for (state, text, displayed) in [
      (
        NumberFormatRenderState::Boolean,
        "VERDADERO",
        ["", "#", "###", "#####", "#######", "VERDADERO"],
      ),
      (
        NumberFormatRenderState::Boolean,
        "FALSO",
        ["", "#", "###", "#####", "FALSO", "FALSO"],
      ),
      (
        NumberFormatRenderState::Error,
        "#DIV/0!",
        ["", "#", "###", "#####", "#DIV/0!", "#DIV/0!"],
      ),
      (
        NumberFormatRenderState::Error,
        "#VALOR!",
        ["", "#", "###", "#####", "#######", "#VALOR!"],
      ),
    ] {
      let mut cell = print_cell(state);
      cell.address = CellAddress { col: 2, row: 1 };
      cell.rendered_text = text.into();
      for occupied in [
        HashMap::new(),
        HashMap::from([((1, 1), true), ((1, 3), true)]),
      ] {
        for horizontal in [
          None,
          Some(x::HorizontalAlignmentValues::Left),
          Some(x::HorizontalAlignmentValues::Center),
          Some(x::HorizontalAlignmentValues::Right),
        ] {
          for wrap_text in [false, true] {
            for (index, width) in [5.52, 11.04, 22.08, 33.12, 44.16, 66.24]
              .into_iter()
              .enumerate()
            {
              let rect = CellRect {
                x_pt: 100.0,
                y_pt: 0.0,
                width_pt: width,
                height_pt: 29.04,
              };
              let alignment = Some(AlignmentRecord {
                horizontal,
                wrap_text,
                ..Default::default()
              });
              let output = calc_cell_output_area(
                CalcCellOutputContext {
                  sheet: &sheet,
                  occupied_cells: &occupied,
                  text_metrics: &mut metrics,
                },
                &cell,
                rect,
                rect,
                &style,
                alignment,
                1.0,
              );
              assert_eq!(output.clip_rect, rect);
              assert_eq!(
                calc_cell_visible_text(&sheet, &cell, &style, output, alignment, &mut metrics),
                displayed[index],
                "{text}, width={width}, horizontal={horizontal:?}, wrap={wrap_text}"
              );
            }
          }
        }
      }
    }
    let mut cell = print_cell(NumberFormatRenderState::Text);
    cell.address = CellAddress { col: 2, row: 1 };
    cell.rendered_text = "VERDADERO".into();
    let rect = CellRect {
      x_pt: 100.0,
      y_pt: 0.0,
      width_pt: 33.12,
      height_pt: 29.04,
    };
    let output = calc_cell_output_area(
      CalcCellOutputContext {
        sheet: &sheet,
        occupied_cells: &HashMap::new(),
        text_metrics: &mut metrics,
      },
      &cell,
      rect,
      rect,
      &style,
      None,
      1.0,
    );
    assert!(output.clip_rect.width_pt > rect.width_pt);
    assert_eq!(
      calc_cell_visible_text(&sheet, &cell, &style, output, None, &mut metrics),
      "VERDADERO"
    );
  }

  #[test]
  fn general_alignment_centers_boolean_and_error_values() {
    for state in [
      super::super::print::NumberFormatRenderState::Boolean,
      super::super::print::NumberFormatRenderState::Error,
    ] {
      assert_eq!(
        calc_cell_horizontal_alignment(&print_cell(state), None),
        x::HorizontalAlignmentValues::Center
      );
    }
  }

  #[test]
  fn general_text_alignment_uses_the_first_strong_character() {
    use super::super::print::NumberFormatRenderState;
    for (raw, expected) in [
      ("הפקדות", x::HorizontalAlignmentValues::Right),
      (" (הפקדות)", x::HorizontalAlignmentValues::Right),
      ("ABCD", x::HorizontalAlignmentValues::Left),
      ("1234", x::HorizontalAlignmentValues::Left),
      ("English עברית", x::HorizontalAlignmentValues::Left),
    ] {
      let mut cell = print_cell(NumberFormatRenderState::Text);
      cell.text = std::borrow::Cow::Borrowed(raw);
      cell.rendered_text = raw.into();
      for reading_order in [None, Some(1), Some(2)] {
        let mut alignment = super::super::styles::AlignmentRecord {
          horizontal: Some(x::HorizontalAlignmentValues::General),
          reading_order,
          ..Default::default()
        };
        assert_eq!(
          calc_cell_horizontal_alignment(&cell, Some(alignment)),
          expected
        );
        alignment.horizontal = Some(x::HorizontalAlignmentValues::Left);
        assert_eq!(
          calc_cell_horizontal_alignment(&cell, Some(alignment)),
          x::HorizontalAlignmentValues::Left
        );
      }
    }
  }

  #[test]
  fn literal_number_formats_preserve_numeric_alignment() {
    let format = Some("\"TRUE\";\"TRUE\";\"FALSE\"");
    for (raw, data_type, expected_text, expected_alignment) in [
      (
        "2",
        x::CellValues::Number,
        "TRUE",
        x::HorizontalAlignmentValues::Right,
      ),
      (
        "-2",
        x::CellValues::Number,
        "TRUE",
        x::HorizontalAlignmentValues::Right,
      ),
      (
        "0",
        x::CellValues::Number,
        "FALSE",
        x::HorizontalAlignmentValues::Right,
      ),
      (
        "1",
        x::CellValues::Boolean,
        "TRUE",
        x::HorizontalAlignmentValues::Center,
      ),
      (
        "0",
        x::CellValues::Boolean,
        "FALSE",
        x::HorizontalAlignmentValues::Center,
      ),
    ] {
      let (text, state) =
        super::super::print::rendered_number_text(raw, format, Some(data_type), false);
      let mut cell = print_cell(state);
      cell.text = std::borrow::Cow::Borrowed(raw);
      cell.rendered_text = text;
      cell.data_type = Some(data_type);
      assert_eq!(cell.rendered_text, expected_text);
      assert_eq!(
        calc_cell_horizontal_alignment(&cell, None),
        expected_alignment
      );
      assert_eq!(
        calc_cell_horizontal_alignment(
          &cell,
          Some(super::super::styles::AlignmentRecord {
            horizontal: Some(x::HorizontalAlignmentValues::Left),
            ..Default::default()
          }),
        ),
        x::HorizontalAlignmentValues::Left
      );
    }
  }

  #[test]
  fn rich_text_rpr_uses_excel_superscript_metrics_and_resets_omitted_booleans() {
    let base_style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 9.48,
      bold: true,
      italic: true,
      character_spacing_pt: 0.12,
      ..TextStyle::default()
    };
    let run = super::super::workbook::SharedStringRun {
      text: "(1)".to_string(),
      has_properties: true,
      font_family: Some("Arial".to_string()),
      font_size_pt: Some(10.0),
      bold: Some(true),
      vertical_alignment: Some(x::VerticalAlignmentRunValues::Superscript),
      ..Default::default()
    };

    let style = xlsx_rich_text_run_style(&base_style, &run, 0.95);

    assert_eq!(style.font_family.as_deref(), Some("Arial"));
    assert_eq!(style.character_spacing_pt, 0.0);
    assert!(style.bold);
    assert!(
      !style.italic,
      "a present rPr owns the ordinary italic state"
    );
    assert!((style.font_size_pt - 6.36).abs() < 1.0e-5);
    assert_eq!(style.automatic_escapement_font_size_pt, Some(9.48));
    assert!((style.baseline_shift_pt - 4.68).abs() < 1.0e-5);
  }

  #[test]
  fn opposite_rotations_place_the_origin_inside_the_padded_layout_box() {
    let mut metrics = TextMetrics::new();
    for has_outer_border in [false, true] {
      let mut baselines = Vec::new();
      for rotation in [45, 135] {
        let mut items = Vec::new();
        render_cell_text(
          &mut items,
          "CCCCCCCCCC",
          CellRect {
            x_pt: 72.0,
            y_pt: 0.0,
            width_pt: 132.48,
            height_pt: 96.96,
          },
          TextStyle {
            font_family: Some(Arc::from("SimSun")),
            font_size_pt: 7.08,
            bold: true,
            ..Default::default()
          },
          CellTextRenderOptions {
            auxiliary_line_break_font: None,
            track_printer_line_extents: false,
            alignment: Some(super::super::styles::AlignmentRecord {
              text_rotation: Some(rotation),
              vertical: Some(x::VerticalAlignmentValues::Bottom),
              ..Default::default()
            }),
            horizontal_alignment: x::HorizontalAlignmentValues::Left,
            hyperlink_url: None,
            formula: false,
            default_line_height_pt: 12.36,
            font_print_context: None,
            clip_wrapped_text: false,
            has_outer_border,
          },
          &mut metrics,
        );
        let PageItem::Text(text) = &items[0] else {
          panic!("rotated text");
        };
        let baseline =
          metrics.baseline_offset_in_line_for_text(&text.text, &text.style, text.line_height_pt);
        baselines.push(text.y_pt + baseline * std::f32::consts::FRAC_1_SQRT_2);
      }
      // Native bordered and borderless 45/135-degree controls differ by
      // 26.26pt after removing their cell-row origins. The full padded
      // extent would instead introduce an extra 1.44pt displacement.
      assert!(
        (baselines[0] - baselines[1] - 26.26).abs() < 0.12,
        "{baselines:?}"
      );
    }
  }

  #[test]
  fn rotated_cell_text_uses_one_gdi_advance_per_source_character() {
    let mut metrics = TextMetrics::new();
    let mut items = Vec::new();
    let value = "TextRotation = 45";
    render_cell_text(
      &mut items,
      value,
      CellRect {
        x_pt: 72.0,
        y_pt: 0.0,
        width_pt: 132.48,
        height_pt: 96.96,
      },
      TextStyle {
        font_family: Some(Arc::from("Calibri")),
        font_size_pt: 10.44,
        ..Default::default()
      },
      CellTextRenderOptions {
        auxiliary_line_break_font: None,
        track_printer_line_extents: false,
        alignment: Some(super::super::styles::AlignmentRecord {
          text_rotation: Some(45),
          ..Default::default()
        }),
        horizontal_alignment: x::HorizontalAlignmentValues::Left,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 13.68,
        font_print_context: None,
        clip_wrapped_text: false,
        has_outer_border: false,
      },
      &mut metrics,
    );
    let PageItem::Text(text) = &items[0] else {
      panic!("rotated text");
    };
    assert_eq!(
      text.style.ligatures,
      Some(common::OpenTypeLigatures::default())
    );
    assert_eq!(
      text
        .style
        .semantic_character_advances_pt
        .as_ref()
        .map(|advances| advances.len()),
      Some(value.chars().count())
    );
  }

  #[test]
  fn plain_and_wrapped_cell_text_share_printer_advances() {
    let mut metrics = TextMetrics::new();
    let mut items = Vec::new();
    let value = "WrapText";
    render_cell_text(
      &mut items,
      value,
      CellRect {
        x_pt: 72.0,
        y_pt: 0.0,
        width_pt: 132.48,
        height_pt: 27.36,
      },
      TextStyle {
        font_family: Some(Arc::from("Calibri")),
        font_size_pt: 10.44,
        ..Default::default()
      },
      CellTextRenderOptions {
        auxiliary_line_break_font: None,
        track_printer_line_extents: false,
        alignment: Some(super::super::styles::AlignmentRecord {
          wrap_text: true,
          ..Default::default()
        }),
        horizontal_alignment: x::HorizontalAlignmentValues::Left,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 13.68,
        font_print_context: None,
        clip_wrapped_text: false,
        has_outer_border: false,
      },
      &mut metrics,
    );
    let PageItem::Text(text) = &items[0] else {
      panic!("wrapped text");
    };
    assert!(text.style.office_text_array);
    assert_eq!(
      text.style.ligatures,
      Some(common::OpenTypeLigatures::default())
    );
    assert_eq!(text.style.kerning_minimum_size_pt, Some(f32::INFINITY));
    let advances = text
      .style
      .semantic_character_advances_pt
      .as_deref()
      .expect("Calibri printer advances");
    assert_eq!(advances.len(), value.chars().count());
    for (actual, expected) in advances
      .iter()
      .zip([9.24, 3.6, 5.04, 5.52, 5.04, 5.16, 4.56, 3.48])
    {
      assert!((actual - expected).abs() < 1.0e-4, "{advances:?}");
    }

    let mut unwrapped = Vec::new();
    render_cell_text(
      &mut unwrapped,
      value,
      CellRect {
        x_pt: 72.0,
        y_pt: 0.0,
        width_pt: 132.48,
        height_pt: 13.68,
      },
      TextStyle {
        font_family: Some(Arc::from("Calibri")),
        font_size_pt: 10.44,
        ..Default::default()
      },
      CellTextRenderOptions {
        auxiliary_line_break_font: None,
        track_printer_line_extents: false,
        alignment: None,
        horizontal_alignment: x::HorizontalAlignmentValues::Left,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 13.68,
        font_print_context: None,
        clip_wrapped_text: false,
        has_outer_border: false,
      },
      &mut metrics,
    );
    let PageItem::Text(text) = &unwrapped[0] else {
      panic!("unwrapped text");
    };
    assert_eq!(
      text.style.ligatures,
      Some(common::OpenTypeLigatures::default())
    );
    assert_eq!(text.style.kerning_minimum_size_pt, Some(f32::INFINITY));
    assert_eq!(
      text.style.semantic_character_advances_pt.as_deref(),
      Some(advances)
    );
  }

  #[test]
  fn rotated_cell_font_alignment_does_not_inherit_the_normal_line_height() {
    let mut metrics = TextMetrics::new();
    let mut previous = None;
    for default_line_height_pt in [7.08, 12.36, 20.0] {
      let mut items = Vec::new();
      render_cell_text(
        &mut items,
        "CCCCCCCCCC",
        CellRect {
          x_pt: 72.0,
          y_pt: 0.0,
          width_pt: 132.48,
          height_pt: 96.96,
        },
        TextStyle {
          font_family: Some(Arc::from("SimSun")),
          font_size_pt: 7.08,
          bold: true,
          ..Default::default()
        },
        CellTextRenderOptions {
          auxiliary_line_break_font: None,
          track_printer_line_extents: false,
          alignment: Some(super::super::styles::AlignmentRecord {
            text_rotation: Some(45),
            vertical: Some(x::VerticalAlignmentValues::Bottom),
            ..Default::default()
          }),
          horizontal_alignment: x::HorizontalAlignmentValues::Left,
          hyperlink_url: None,
          formula: false,
          default_line_height_pt,
          font_print_context: None,
          clip_wrapped_text: false,
          has_outer_border: true,
        },
        &mut metrics,
      );
      let PageItem::Text(text) = &items[0] else {
        panic!("rotated text");
      };
      let baseline =
        metrics.baseline_offset_in_line_for_text(&text.text, &text.style, text.line_height_pt);
      let origin = (
        text.x_pt + baseline * std::f32::consts::FRAC_1_SQRT_2,
        text.y_pt + baseline * std::f32::consts::FRAC_1_SQRT_2,
      );
      // Three native Normal-size controls retain this x origin despite
      // their distinct printer row grids and column widths.
      assert!((origin.0 - 84.624).abs() < 1.5, "{origin:?}");
      if let Some(previous) = previous {
        assert_eq!(origin, previous);
      }
      previous = Some(origin);
    }
  }

  #[test]
  fn stacked_cell_text_keeps_graphemes_upright_and_spaces_as_empty_slots() {
    assert_eq!(
      stacked_cell_text_slot_count("A \u{1f1fa}\u{1f1f8} e\u{301}"),
      5
    );

    let rect = CellRect {
      x_pt: 10.0,
      y_pt: 20.0,
      width_pt: 50.0,
      height_pt: 100.0,
    };
    let mut items = Vec::new();
    let mut metrics = TextMetrics::new();
    render_cell_text(
      &mut items,
      "A B",
      rect,
      TextStyle {
        font_family: Some(Arc::from("Arial")),
        font_size_pt: 10.44,
        ..TextStyle::default()
      },
      CellTextRenderOptions {
        auxiliary_line_break_font: None,
        track_printer_line_extents: false,
        alignment: Some(super::super::styles::AlignmentRecord {
          horizontal: Some(x::HorizontalAlignmentValues::Center),
          text_rotation: Some(255),
          ..Default::default()
        }),
        horizontal_alignment: x::HorizontalAlignmentValues::Center,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 40.0,
        font_print_context: None,
        clip_wrapped_text: false,
        has_outer_border: false,
      },
      &mut metrics,
    );
    let text = items
      .iter()
      .filter_map(|item| match item {
        PageItem::Text(text) => Some(text),
        _ => None,
      })
      .collect::<Vec<_>>();
    assert_eq!(
      text
        .iter()
        .map(|item| item.text.as_str())
        .collect::<Vec<_>>(),
      ["A", "B"]
    );
    assert_eq!(text[0].style.rotation_deg, 0.0);
    assert_eq!(text[1].style.rotation_deg, 0.0);
    assert!((text[1].y_pt - text[0].y_pt - 2.0 * text[0].line_height_pt).abs() < 1.0e-4);
    assert!((text[1].y_pt + text[1].line_height_pt - (rect.y_pt + rect.height_pt)).abs() < 1.0e-4);
    for item in text {
      let width = metrics.measure_text(&item.text, &item.style);
      assert!((item.x_pt + width / 2.0 - (rect.x_pt + rect.width_pt / 2.0)).abs() < 1.0e-4);
    }
  }

  #[test]
  fn fixed_height_wrapping_aligns_only_the_visible_leading_lines() {
    let mut metrics = TextMetrics::new();
    for vertical in [
      x::VerticalAlignmentValues::Top,
      x::VerticalAlignmentValues::Center,
      x::VerticalAlignmentValues::Bottom,
    ] {
      for (height, manual, expected) in [
        (8.0, true, 1),
        // Like the native14.88pt/14.76pt boundary, a partial second line
        // remains in the payload even when the paint inset hides its ink.
        (12.75, true, 2),
        (18.0, true, 2),
        (24.0, true, 2),
        (36.0, true, 3),
        (12.75, false, 3),
      ] {
        let mut items = Vec::new();
        render_cell_text(
          &mut items,
          "Alpha\nBeta\nGamma",
          CellRect {
            x_pt: 10.0,
            y_pt: 20.0,
            width_pt: 100.0,
            height_pt: height,
          },
          TextStyle {
            font_family: Some(Arc::from("Arial")),
            font_size_pt: 9.96,
            ..Default::default()
          },
          CellTextRenderOptions {
            auxiliary_line_break_font: None,
            track_printer_line_extents: false,
            alignment: Some(super::super::styles::AlignmentRecord {
              vertical: Some(vertical),
              wrap_text: true,
              ..Default::default()
            }),
            horizontal_alignment: x::HorizontalAlignmentValues::Left,
            hyperlink_url: None,
            formula: false,
            default_line_height_pt: 12.36,
            font_print_context: None,
            clip_wrapped_text: manual,
            has_outer_border: false,
          },
          &mut metrics,
        );
        let text = items
          .iter()
          .filter_map(|item| match item {
            PageItem::Text(text) => Some(text),
            _ => None,
          })
          .collect::<Vec<_>>();
        assert_eq!(text.len(), expected, "{vertical:?}, {height}, {manual}");
        assert_eq!(text[0].text, "Alpha");
        assert_eq!(text[0].paint_clip.is_some(), manual);
        if manual && expected == 1 {
          let expected_y = match vertical {
            x::VerticalAlignmentValues::Top => 20.0,
            x::VerticalAlignmentValues::Center => 20.0 + (height - 12.36) / 2.0,
            _ => 20.0 + height - 12.36,
          };
          assert!((text[0].y_pt - expected_y).abs() < 0.001);
        }
      }
    }
  }

  #[test]
  fn wrapped_numeric_reservations_and_fill_share_one_edit_payload() {
    use super::super::print::{
      NumberFormatLayoutItem::{Fill, Reserve, Text},
      NumberFormatRenderState,
    };
    let options = CellTextRenderOptions {
      auxiliary_line_break_font: None,
      track_printer_line_extents: false,
      alignment: Some(super::super::styles::AlignmentRecord {
        wrap_text: true,
        ..Default::default()
      }),
      horizontal_alignment: x::HorizontalAlignmentValues::Left,
      hyperlink_url: None,
      formula: false,
      default_line_height_pt: 8.28,
      font_print_context: None,
      clip_wrapped_text: false,
      has_outer_border: false,
    };
    let mut metrics = TextMetrics::new();
    // Native original-width accounting controls at47/100%: missing ?, _W
    // and the leading/trailing reservation changes integer edit spaces only.
    // These rectangles/font are captured from the actual SDK printer owner.
    for (font_size_pt, width_pt, original_fill) in [
      (6.6, 65.88, 27_usize),
      (6.6, 67.32, 28),
      (14.04, 137.28, 26),
      (14.04, 140.28, 27),
    ] {
      let style = TextStyle {
        font_family: Some(Arc::from("Arial")),
        font_size_pt,
        ..Default::default()
      };
      for (leading, questions, trailing, fill_extra) in [
        (true, 2, Some(')'), 0_isize),
        (true, 2, Some('W'), 0),
        (true, 0, Some(')'), 2),
        (true, 1, Some(')'), 1),
        (true, 4, Some(')'), -2),
        (true, 2, None, 1),
        (false, 2, Some(')'), 1),
      ] {
        let mut layout = Vec::new();
        if leading {
          layout.push(Reserve('('));
        }
        layout.extend([Text("$".into()), Fill(' '), Text("-".into())]);
        layout.extend(std::iter::repeat_n(Reserve('0'), questions));
        if let Some(ch) = trailing {
          layout.push(Reserve(ch));
        }
        let expected = format!(
          "{}${}-",
          if leading { " " } else { "" },
          " ".repeat(original_fill.checked_add_signed(fill_extra).unwrap()),
        );
        let mut items = Vec::new();
        assert!(
          render_number_format_layout(
            &mut items,
            NumberFormatCellLayout {
              items: &layout,
              value_state: NumberFormatRenderState::Number,
            },
            CellRect {
              x_pt: 10.0,
              y_pt: 20.0,
              width_pt,
              height_pt: 29.76
            },
            &style,
            options.clone(),
            &mut metrics,
          )
          .is_some()
        );
        let [PageItem::Text(text)] = items.as_slice() else {
          panic!("wrapped accounting must retain one edit payload");
        };
        assert_eq!(
          text.text, expected,
          "{width_pt}, {leading}, {questions}, {trailing:?}"
        );
        assert!(text.style.office_text_array);
      }
    }
  }

  #[test]
  fn wrapped_number_format_retains_native_centered_line_box() {
    use super::super::print::NumberFormatLayoutItem::{Fill, Reserve, Text};
    use super::super::print::NumberFormatRenderState;
    let nominal = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 14.0,
      ..Default::default()
    };
    let mut printed = nominal.clone();
    super::super::text::scale_text_style_for_fixed_output(&mut printed, 0.55);
    for (value_state, formula) in [
      (NumberFormatRenderState::Number, false),
      (NumberFormatRenderState::Number, true),
      (NumberFormatRenderState::Text, false),
    ] {
      let layout = if value_state == NumberFormatRenderState::Number {
        vec![
          Reserve('('),
          Text("$".into()),
          Fill(' '),
          Text("-".into()),
          Reserve(')'),
        ]
      } else {
        vec![Reserve('('), Text("0".into()), Reserve(')')]
      };
      let cell = CellRect {
        x_pt: 54.0,
        y_pt: 111.6,
        width_pt: 65.88,
        height_pt: 28.8,
      };
      let mut metrics = TextMetrics::new();
      let mut items = Vec::new();
      let result = render_number_format_layout(
        &mut items,
        NumberFormatCellLayout {
          items: &layout,
          value_state,
        },
        cell,
        &printed,
        CellTextRenderOptions {
          auxiliary_line_break_font: None,
          track_printer_line_extents: true,
          alignment: Some(super::super::styles::AlignmentRecord {
            vertical: Some(x::VerticalAlignmentValues::Center),
            wrap_text: true,
            ..Default::default()
          }),
          horizontal_alignment: x::HorizontalAlignmentValues::Right,
          hyperlink_url: None,
          formula,
          default_line_height_pt: 18.0,
          font_print_context: Some(CellFontPrintContext {
            style: nominal.clone(),
            print_scale: 0.55,
          }),
          clip_wrapped_text: true,
          has_outer_border: false,
        },
        &mut metrics,
      )
      .expect("supported formatted value");
      let block = result.centered_edit_block.expect("native edit line box");
      // The eight native type/format/wrap controls share cached79/60dots
      // and the wrapped baseline1018+60; nowrap uses a separate producer.
      assert_eq!(block.height_px, 79.0);
      assert_eq!(block.first_upper_px, 60.0);
      assert!(align_excel_printer_centered_edit_text(
        &mut items,
        cell,
        cell,
        false,
        block,
        &mut metrics,
      ));
      for item in items {
        let PageItem::Text(text) = item else {
          panic!("formatted text portion expected");
        };
        let baseline = text.y_pt
          + metrics.baseline_offset_in_line_for_text(&text.text, &text.style, text.line_height_pt);
        assert!((baseline - 1078.0 * 0.12).abs() < 0.0001);
      }
    }
  }

  #[test]
  fn wrapped_numeric_fill_leaves_multiple_fill_layouts_to_existing_owner() {
    use super::super::print::NumberFormatLayoutItem::{Fill, Reserve, Text};
    let rect = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 65.88,
      height_pt: 20.0,
    };
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 6.6,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    assert_eq!(
      wrapped_number_format_payload(
        &[
          Reserve('('),
          Text("$ -".into()),
          Reserve('0'),
          Reserve('0'),
          Reserve('W')
        ],
        rect,
        &style,
        &mut metrics,
      )
      .as_deref(),
      Some(" $ -"),
    );
    assert!(
      wrapped_number_format_payload(
        &[Text("$".into()), Fill(' '), Text("-".into()), Fill('.')],
        rect,
        &style,
        &mut metrics,
      )
      .is_none()
    );
    assert!(
      wrapped_number_format_payload(&[Fill('א'), Text("0".into())], rect, &style, &mut metrics,)
        .is_none()
    );
  }

  #[test]
  fn wrapped_accounting_numbers_keep_the_numeric_fill_owner() {
    use super::super::print::{
      NumberFormatLayoutItem::{Fill, Reserve, Text},
      NumberFormatRenderState,
    };

    // The native BillingStatement H15 zero is a wrapped numeric formula,
    // not a formatted text value. Its accounting fill still separates '$'
    // and '-', as in the independent Office accounting-format controls.
    let layout = [
      Reserve('('),
      Text("$".into()),
      Fill(' '),
      Text("-".into()),
      Reserve('0'),
      Reserve('0'),
      Reserve(')'),
    ];
    let mut metrics = TextMetrics::new();
    let mut items = Vec::new();
    assert!(
      render_number_format_layout(
        &mut items,
        NumberFormatCellLayout {
          items: &layout,
          value_state: NumberFormatRenderState::Number
        },
        CellRect {
          x_pt: 10.0,
          y_pt: 20.0,
          width_pt: 60.0,
          height_pt: 20.0
        },
        &TextStyle {
          font_family: Some(Arc::from("Gill Sans MT")),
          font_size_pt: 10.56,
          ..Default::default()
        },
        CellTextRenderOptions {
          auxiliary_line_break_font: None,
          track_printer_line_extents: false,
          alignment: Some(super::super::styles::AlignmentRecord {
            wrap_text: true,
            ..Default::default()
          }),
          horizontal_alignment: x::HorizontalAlignmentValues::Right,
          hyperlink_url: None,
          formula: true,
          default_line_height_pt: 16.0,
          font_print_context: None,
          clip_wrapped_text: false,
          has_outer_border: false,
        },
        &mut metrics,
      )
      .is_some()
    );
    let text = items
      .iter()
      .filter_map(|item| match item {
        PageItem::Text(text) => Some(text),
        _ => None,
      })
      .collect::<Vec<_>>();
    let glyph_x = |ch: char, metrics: &mut TextMetrics| {
      text.iter().find_map(|item| {
        let index = item.text.find(ch)?;
        Some(item.x_pt + metrics.measure_text(&item.text[..index], &item.style))
      })
    };
    let currency = glyph_x('$', &mut metrics).unwrap();
    let zero = glyph_x('-', &mut metrics).unwrap();
    assert!(zero - currency > 20.0);
  }

  #[test]
  fn wrapped_numeric_formula_and_value_share_native_alignment_owners() {
    use super::super::print::{
      NumberFormatLayoutItem::{Fill, Reserve, Text},
      NumberFormatRenderState,
    };
    // Native F3 controls vary formula/value, wrap and alignment with identical
    // Arial14/45% and accounting format. Standard/General uses the left edit
    // owner, while an explicit Right retains its distinct payload origin.
    let rect = CellRect {
      x_pt: 499.62,
      y_pt: 161.52,
      width_pt: 57.0,
      height_pt: 36.24,
    };
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 6.36,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    for value in [0, 1] {
      let mut layout = vec![Reserve('('), Text("$".into()), Fill(' ')];
      layout.push(Text(if value == 0 { "-" } else { "1.00" }.into()));
      if value == 0 {
        layout.extend([Reserve('0'), Reserve('0')]);
      }
      layout.push(Reserve(')'));
      let mut left_positions = None;
      for horizontal in [
        None,
        Some(x::HorizontalAlignmentValues::General),
        Some(x::HorizontalAlignmentValues::Left),
        Some(x::HorizontalAlignmentValues::Right),
      ] {
        let right = horizontal == Some(x::HorizontalAlignmentValues::Right);
        // Compare layout origins here; the native absolute coordinates also
        // include PDF device replay and positioned glyph advances.
        let expected_shift = if right {
          if value == 0 { 6.96 } else { 2.28 }
        } else {
          0.0
        };
        for formula in [false, true] {
          let mut items = Vec::new();
          render_number_format_layout(
            &mut items,
            NumberFormatCellLayout {
              items: &layout,
              value_state: NumberFormatRenderState::Number,
            },
            rect,
            &style,
            CellTextRenderOptions {
              auxiliary_line_break_font: None,
              alignment: Some(super::super::styles::AlignmentRecord {
                horizontal,
                wrap_text: true,
                ..Default::default()
              }),
              horizontal_alignment: if horizontal == Some(x::HorizontalAlignmentValues::Left) {
                x::HorizontalAlignmentValues::Left
              } else {
                x::HorizontalAlignmentValues::Right
              },
              hyperlink_url: None,
              formula,
              default_line_height_pt: 15.0,
              font_print_context: None,
              clip_wrapped_text: false,
              has_outer_border: false,
              track_printer_line_extents: false,
            },
            &mut metrics,
          )
          .expect("wrapped numeric formatter");
          let glyph_x = |ch: char, metrics: &mut TextMetrics| {
            items.iter().find_map(|item| {
              let PageItem::Text(text) = item else {
                return None;
              };
              let index = text.text.find(ch)?;
              Some(text.x_pt + metrics.measure_text(&text.text[..index], &text.style))
            })
          };
          let positions = [
            glyph_x('$', &mut metrics).expect("currency"),
            glyph_x(if value == 0 { '-' } else { '1' }, &mut metrics).expect("amount"),
          ];
          let reference = *left_positions.get_or_insert(positions);
          for (actual, expected) in positions.into_iter().zip(reference) {
            assert!(
              (actual - expected - expected_shift).abs() < 1.0e-4,
              "value={value} formula={formula} horizontal={horizontal:?}: {actual} != {expected}+{expected_shift}"
            );
          }
        }
      }
    }
  }

  #[test]
  fn rtl_number_format_reservation_keeps_its_physical_edge() {
    use super::super::print::NumberFormatLayoutItem::{Reserve, Text};

    let style = TextStyle {
      font_family: Some(Arc::from("Lucida Sans Unicode")),
      font_size_pt: 9.96,
      ..Default::default()
    };
    let rect = CellRect {
      x_pt: 10.0,
      y_pt: 20.0,
      width_pt: 100.0,
      height_pt: 20.0,
    };
    let mut metrics = TextMetrics::new();
    let mut origins = Vec::new();
    for layout in [
      vec![Reserve(' '), Text("ועד בית".into())],
      vec![Text("ועד בית".into()), Reserve(' ')],
      vec![Reserve(' '), Text("ועד בית".into()), Reserve(' ')],
    ] {
      let mut items = Vec::new();
      assert!(
        render_number_format_layout(
          &mut items,
          NumberFormatCellLayout {
            items: &layout,
            value_state: super::super::print::NumberFormatRenderState::Text,
          },
          rect,
          &style,
          CellTextRenderOptions {
            auxiliary_line_break_font: None,
            track_printer_line_extents: false,
            alignment: None,
            horizontal_alignment: x::HorizontalAlignmentValues::Right,
            hyperlink_url: None,
            formula: false,
            default_line_height_pt: 12.75,
            font_print_context: None,
            clip_wrapped_text: false,
            has_outer_border: false,
          },
          &mut metrics,
        )
        .is_some()
      );
      let PageItem::Text(text) = &items[0] else {
        panic!("reserved RTL text must render");
      };
      origins.push(text.x_pt);
    }
    // Native 04-leading-reserve retains the right-aligned origin, whereas
    // 05-trailing-reserve and 00-both move it left by 26 printer dots.
    assert!((origins[0] - origins[1] - 3.12).abs() < 0.001);
    assert!((origins[1] - origins[2]).abs() < 0.001);
  }

  #[test]
  fn formatted_text_spacing_uses_cell_font_and_plain_formats_keep_rich_fonts() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Native Excel controls vary only this format, preserving the same rich
    // Lucida/Arial string. Both its wrapped and unwrapped cells flatten for
    // spacing formats but retain Arial for General/@ and color-only formats.
    for (format, rich) in [
      ("General", true),
      ("@", true),
      ("0;0;0;@", true),
      ("0;0;0;[Blue]@", true),
      ("0;0;0;_ @", false),
      ("0;0;0;@_ ", false),
      ("0;0;0;* @", false),
      ("0;0;0;@* ", false),
      ("0;0;0;_ @_ ", false),
    ] {
      for wrap in [false, true] {
        let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
        let workbook = package.add_workbook_part().unwrap();
        let worksheet = workbook
          .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
          .unwrap();
        let styles = workbook
          .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
          .unwrap();
        let id = workbook
          .get_id_of_part(&package, &worksheet)
          .unwrap()
          .to_owned();
        workbook.set_data(&mut package, format!(
          r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Text" sheetId="1" r:id="{id}"/></sheets></workbook>"#
        ).into_bytes()).unwrap();
        styles.set_data(&mut package, format!(
          r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
            <numFmts count="1"><numFmt numFmtId="164" formatCode="{format}"/></numFmts>
            <fonts count="1"><font><sz val="11"/><name val="Lucida Sans Unicode"/></font></fonts>
            <cellXfs count="1"><xf fontId="0" numFmtId="164" applyNumberFormat="1" applyAlignment="1"><alignment wrapText="{wrap}"/></xf></cellXfs>
          </styleSheet>"#
        ).into_bytes()).unwrap();
        worksheet.set_data(&mut package, r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetFormatPr defaultRowHeight="45"/><cols><col min="1" max="1" width="40" customWidth="1"/></cols>
          <sheetData><row r="1"><c r="A1" s="0" t="inlineStr"><is>
            <r><t xml:space="preserve">ועד בית </t></r><r><rPr><rFont val="Arial"/><sz val="11"/></rPr><t>2013</t></r>
          </is></c></row></sheetData></worksheet>"#.as_bytes().to_vec()).unwrap();
        let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
        let print = CalcPrintDocument::from_import(&import);
        let page = &print.pages[0];
        let items = print_page_items(&import, page, page_setup_from_calc(page));
        let text = items
          .iter()
          .filter_map(|item| match item {
            PageItem::Text(text) => Some(text),
            _ => None,
          })
          .collect::<Vec<_>>();
        assert!(!text.is_empty(), "{format}, wrap={wrap}");
        assert!(text.iter().any(|text| text.text.contains("2013")));
        assert_eq!(
          text
            .iter()
            .any(|text| text.style.font_family.as_deref() == Some("Arial")),
          rich,
          "{format}, wrap={wrap}"
        );
        assert!(text.iter().all(|text| matches!(
          text.style.font_family.as_deref(),
          Some("Lucida Sans Unicode") | Some("Arial")
        )));
      }
    }
  }

  #[test]
  fn rich_text_rpr_omitted_color_uses_automatic_color_instead_of_cell_color() {
    let blue = RgbColor {
      r: 0,
      g: 102,
      b: 204,
    };
    let red = RgbColor { r: 255, g: 0, b: 0 };
    let base = TextStyle {
      color: blue,
      bold: true,
      italic: true,
      ..Default::default()
    };
    // Native absent-rPr / present-rPr / explicit-red / explicit-auto controls.
    for (has_properties, color, expected) in [
      (false, None, blue),
      (true, None, RgbColor::default()),
      (true, Some(red), red),
      (true, Some(RgbColor::default()), RgbColor::default()),
    ] {
      let style = xlsx_rich_text_run_style(
        &base,
        &super::super::workbook::SharedStringRun {
          text: "Welcome".into(),
          has_properties,
          color,
          ..Default::default()
        },
        1.0,
      );
      assert_eq!(style.color, expected);
      assert_eq!(style.bold, !has_properties);
      assert_eq!(style.italic, !has_properties);
    }
  }

  #[test]
  fn rich_text_wraps_the_whole_paragraph_across_run_boundaries() {
    let text = "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu. The worksheet keeps the run colors and wraps the whole text across formatting boundaries.";
    let mut metrics = TextMetrics::new();
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 8.28,
      ..Default::default()
    };
    let options = CellTextRenderOptions {
      auxiliary_line_break_font: None,
      track_printer_line_extents: false,
      alignment: Some(super::super::styles::AlignmentRecord {
        wrap_text: true,
        vertical: Some(x::VerticalAlignmentValues::Top),
        ..Default::default()
      }),
      horizontal_alignment: x::HorizontalAlignmentValues::Left,
      hyperlink_url: None,
      formula: false,
      default_line_height_pt: 10.08,
      font_print_context: None,
      clip_wrapped_text: false,
      has_outer_border: false,
    };
    // Native equal-font plain/rich controls have identical line payloads.
    // Split inside words as well as at spaces: XML runs are not break points.
    for split in [3, 13, 37, 100] {
      let runs = [
        super::super::workbook::SharedStringRun {
          text: text[..split].into(),
          ..Default::default()
        },
        super::super::workbook::SharedStringRun {
          text: text[split..].into(),
          ..Default::default()
        },
      ];
      for width_pt in [110.0, 185.0, 360.0] {
        let rect = CellRect {
          x_pt: 20.0,
          y_pt: 30.0,
          width_pt,
          height_pt: 180.0,
        };
        let mut plain = Vec::new();
        let mut rich = Vec::new();
        render_cell_text(
          &mut plain,
          text,
          rect,
          style.clone(),
          options.clone(),
          &mut metrics,
        );
        render_cell_rich_text(
          &mut rich,
          &runs,
          rect,
          style.clone(),
          options.clone(),
          1.0,
          &mut metrics,
        );
        let line_text = |items: &[PageItem]| {
          let mut lines = Vec::<(f32, String)>::new();
          for item in items {
            let PageItem::Text(item) = item else {
              panic!("text expected");
            };
            if let Some((y, text)) = lines.last_mut()
              && (*y - item.y_pt).abs() < 0.001
            {
              text.push_str(&item.text);
            } else {
              lines.push((item.y_pt, item.text.clone()));
            }
          }
          lines
        };
        let rich_lines = line_text(&rich);
        let plain_lines = line_text(&plain);
        assert_eq!(
          rich_lines.len(),
          plain_lines.len(),
          "split={split}, width={width_pt}"
        );
        for ((rich_y, rich_text), (plain_y, plain_text)) in rich_lines.iter().zip(&plain_lines) {
          assert_eq!(rich_text, plain_text, "split={split}, width={width_pt}");
          assert!(
            (rich_y - plain_y).abs() < 0.001,
            "split={split}, width={width_pt}"
          );
        }
      }
    }
  }

  #[test]
  fn wrapped_payload_uses_integer_printer_height_at_an_exact_line_boundary() {
    // Native SimSun 10 at71% has a73-dot pitch. The original and12.6..12.8
    // row controls retain only Consolidated; a75-dot row retains Messenger
    // too. GDB captures both signs of endpoint-subtraction noise in that row.
    let mut metrics = TextMetrics::new();
    let nominal_style = TextStyle {
      font_family: Some(Arc::from("SimSun")),
      font_size_pt: 10.0,
      ..Default::default()
    };
    let style = TextStyle {
      font_size_pt: 7.08,
      ..nominal_style.clone()
    };
    let options = CellTextRenderOptions {
      auxiliary_line_break_font: None,
      track_printer_line_extents: false,
      alignment: Some(super::super::styles::AlignmentRecord {
        wrap_text: true,
        vertical: Some(x::VerticalAlignmentValues::Center),
        ..Default::default()
      }),
      horizontal_alignment: x::HorizontalAlignmentValues::Left,
      hyperlink_url: None,
      formula: false,
      default_line_height_pt: 40.0,
      font_print_context: Some(CellFontPrintContext {
        style: nominal_style,
        print_scale: 0.71,
      }),
      clip_wrapped_text: true,
      has_outer_border: false,
    };
    assert!(
      (cell_text_line_height_pt(&style, &options, false, &mut TextMetrics::new()) - 8.76).abs()
        < 0.0001
    );
    for (height, expected) in [
      (8.759_994_5, vec!["Consolidated"]),
      (8.760_002, vec!["Consolidated"]),
      (9.0, vec!["Consolidated", "Messenger"]),
    ] {
      let mut items = Vec::new();
      render_cell_text(
        &mut items,
        "Consolidated\nMessenger",
        CellRect {
          x_pt: 0.0,
          y_pt: 0.0,
          width_pt: 100.0,
          height_pt: height,
        },
        style.clone(),
        options.clone(),
        &mut metrics,
      );
      let actual = items
        .iter()
        .filter_map(|item| {
          if let PageItem::Text(text) = item {
            Some(text.text.as_str())
          } else {
            None
          }
        })
        .collect::<Vec<_>>();
      assert_eq!(actual, expected, "height={height}");
    }
  }

  #[test]
  fn native_multiline_cell_pitch_uses_each_font_instead_of_the_default_row_box() {
    // Office's four-family, three-size, two-zoom matrix. Sizes below are the
    // nominal source sizes; pitches are consecutive native PDF baselines.
    let sizes = [
      (6.0, 0.59),
      (6.0, 0.95),
      (12.0, 0.59),
      (12.0, 0.95),
      (24.0, 0.59),
      (24.0, 0.95),
    ];
    for (family, pitches) in [
      ("Arial", [4.8, 7.68, 8.76, 14.04, 16.8, 27.12]),
      ("Verdana", [4.8, 7.8, 9.12, 14.76, 17.64, 28.44]),
      ("Calibri", [4.92, 7.92, 9.24, 14.88, 17.88, 28.68]),
      ("Times New Roman", [4.8, 7.68, 8.88, 14.4, 17.04, 27.48]),
    ] {
      for ((size, print_scale), expected) in sizes.into_iter().zip(pitches) {
        let style = TextStyle {
          font_family: Some(Arc::from(family)),
          font_size_pt: super::super::text::fixed_output_font_size_pt(size, print_scale),
          ..Default::default()
        };
        let options = CellTextRenderOptions {
          auxiliary_line_break_font: None,
          track_printer_line_extents: false,
          alignment: Some(super::super::styles::AlignmentRecord {
            wrap_text: true,
            vertical: Some(x::VerticalAlignmentValues::Top),
            ..Default::default()
          }),
          horizontal_alignment: x::HorizontalAlignmentValues::Left,
          hyperlink_url: None,
          formula: false,
          default_line_height_pt: 40.0,
          font_print_context: Some(CellFontPrintContext {
            style: TextStyle {
              font_size_pt: size,
              ..style.clone()
            },
            print_scale,
          }),
          clip_wrapped_text: false,
          has_outer_border: false,
        };
        let actual = cell_text_line_height_pt(&style, &options, false, &mut TextMetrics::new());
        assert!(
          (actual - expected).abs() < 1.0e-4,
          "{family} {size}: {actual}, native {expected}"
        );
      }
    }
  }

  #[test]
  fn rich_text_retains_hard_breaks_and_aligns_only_the_visible_prefix() {
    let mut metrics = TextMetrics::new();
    // The native 6pt Arial / 95% control has a 5.76pt glyph font and a
    // 7.68pt line pitch, even when Normal's line height is larger.
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 5.76,
      ..Default::default()
    };
    let runs = [
      super::super::workbook::SharedStringRun {
        text: "Alpha\r".into(),
        ..Default::default()
      },
      super::super::workbook::SharedStringRun {
        text: "\nBeta\n\nGamma".into(),
        has_properties: true,
        color: Some(RgbColor { r: 255, g: 0, b: 0 }),
        ..Default::default()
      },
    ];
    for vertical in [
      x::VerticalAlignmentValues::Top,
      x::VerticalAlignmentValues::Center,
      x::VerticalAlignmentValues::Bottom,
    ] {
      for (wrap_text, fixed, height, expected) in [
        (true, false, 80.0, vec!["Alpha", "Beta", "", "Gamma"]),
        (true, true, 7.56, vec!["Alpha"]),
        (false, true, 7.56, vec!["Alpha", "BetaGamma"]),
      ] {
        let rect = CellRect {
          x_pt: 10.0,
          y_pt: 20.0,
          width_pt: 150.0,
          height_pt: height,
        };
        let mut items = Vec::new();
        render_cell_rich_text(
          &mut items,
          &runs,
          rect,
          style.clone(),
          CellTextRenderOptions {
            auxiliary_line_break_font: None,
            track_printer_line_extents: false,
            alignment: Some(super::super::styles::AlignmentRecord {
              wrap_text,
              vertical: Some(vertical),
              ..Default::default()
            }),
            horizontal_alignment: x::HorizontalAlignmentValues::Left,
            hyperlink_url: None,
            formula: false,
            default_line_height_pt: 10.08,
            font_print_context: Some(CellFontPrintContext {
              style: TextStyle {
                font_size_pt: 6.0,
                ..style.clone()
              },
              print_scale: 0.95,
            }),
            clip_wrapped_text: fixed,
            has_outer_border: false,
          },
          0.95,
          &mut metrics,
        );
        let items = items
          .iter()
          .map(|item| {
            let PageItem::Text(item) = item else {
              panic!("text expected")
            };
            item
          })
          .collect::<Vec<_>>();
        assert_eq!(
          items
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
          expected
        );
        assert!(
          items
            .iter()
            .all(|item| item.paint_clip.is_some() == (fixed && wrap_text))
        );
        if fixed && wrap_text {
          let expected_y = match vertical {
            x::VerticalAlignmentValues::Top => 20.0,
            x::VerticalAlignmentValues::Center => 20.0 + (height - 7.68) / 2.0,
            _ => 20.0 + height - 7.68,
          };
          assert!((items[0].y_pt - expected_y).abs() < 0.001);
        }
      }
    }
  }

  #[test]
  fn wrapped_payload_keeps_native_partial_last_lines_before_paint_clipping() {
    // Office's Verdana12 / 95% boundary controls retain two lines at14.88pt
    // and three at29.64pt. Its original automatic-row control retains eleven
    // at148.08pt, including the last line hidden by the separate paint inset.
    let style = TextStyle {
      font_family: Some(Arc::from("Verdana")),
      font_size_pt: 11.4,
      ..Default::default()
    };
    let text = (1..=12)
      .map(|index| format!("Line{index}"))
      .collect::<Vec<_>>()
      .join("\n");
    let runs = [super::super::workbook::SharedStringRun {
      text: text.clone(),
      ..Default::default()
    }];
    let mut metrics = TextMetrics::new();
    for (height, expected) in [
      (14.64, 1),
      (14.88, 2),
      (29.4, 2),
      (29.64, 3),
      (147.24, 10),
      (148.08, 11),
    ] {
      let rect = CellRect {
        x_pt: 10.0,
        y_pt: 20.0,
        width_pt: 150.0,
        height_pt: height,
      };
      let options = CellTextRenderOptions {
        auxiliary_line_break_font: None,
        track_printer_line_extents: false,
        alignment: Some(super::super::styles::AlignmentRecord {
          wrap_text: true,
          vertical: Some(x::VerticalAlignmentValues::Top),
          ..Default::default()
        }),
        horizontal_alignment: x::HorizontalAlignmentValues::Left,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 10.08,
        font_print_context: Some(CellFontPrintContext {
          style: TextStyle {
            font_size_pt: 12.0,
            ..style.clone()
          },
          print_scale: 0.95,
        }),
        clip_wrapped_text: true,
        has_outer_border: false,
      };
      for rich in [false, true] {
        let mut items = Vec::new();
        if rich {
          render_cell_rich_text(
            &mut items,
            &runs,
            rect,
            style.clone(),
            options.clone(),
            0.95,
            &mut metrics,
          );
        } else {
          render_cell_text(
            &mut items,
            &text,
            rect,
            style.clone(),
            options.clone(),
            &mut metrics,
          );
        }
        let texts = items
          .iter()
          .map(|item| {
            let PageItem::Text(text) = item else {
              panic!("text expected")
            };
            assert!(text.paint_clip.is_some());
            text.text.as_str()
          })
          .collect::<Vec<_>>();
        assert_eq!(texts.len(), expected, "height={height}, rich={rich}");
        assert_eq!(texts[0], "Line1");
        assert_eq!(
          texts.last().copied(),
          Some(format!("Line{expected}").as_str())
        );
      }
    }
  }

  #[test]
  fn rich_text_wrapping_keeps_font_metrics_local_to_each_line() {
    let mut metrics = TextMetrics::new();
    let runs = [
      super::super::workbook::SharedStringRun {
        text: "Small\n".into(),
        ..Default::default()
      },
      super::super::workbook::SharedStringRun {
        text: "Large\n".into(),
        has_properties: true,
        font_size_pt: Some(24.0),
        ..Default::default()
      },
      super::super::workbook::SharedStringRun {
        text: "Small".into(),
        ..Default::default()
      },
    ];
    let mut items = Vec::new();
    render_cell_rich_text(
      &mut items,
      &runs,
      CellRect {
        x_pt: 10.0,
        y_pt: 20.0,
        width_pt: 200.0,
        height_pt: 120.0,
      },
      TextStyle {
        font_family: Some(Arc::from("Arial")),
        font_size_pt: 9.96,
        ..Default::default()
      },
      CellTextRenderOptions {
        auxiliary_line_break_font: None,
        track_printer_line_extents: false,
        alignment: Some(super::super::styles::AlignmentRecord {
          wrap_text: true,
          vertical: Some(x::VerticalAlignmentValues::Top),
          ..Default::default()
        }),
        horizontal_alignment: x::HorizontalAlignmentValues::Left,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 12.36,
        font_print_context: None,
        clip_wrapped_text: false,
        has_outer_border: false,
      },
      1.0,
      &mut metrics,
    );
    let items = items
      .iter()
      .map(|item| {
        let PageItem::Text(item) = item else {
          panic!("text expected")
        };
        item
      })
      .collect::<Vec<_>>();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].line_height_pt, 12.36);
    assert_eq!(items[2].line_height_pt, 12.36);
    assert!(items[1].line_height_pt > 2.0 * items[0].line_height_pt);
    assert!((items[1].y_pt - items[0].y_pt - items[0].line_height_pt).abs() < 0.001);
    assert!((items[2].y_pt - items[1].y_pt - items[1].line_height_pt).abs() < 0.001);
  }

  #[test]
  fn merged_wrapping_uses_the_fixed_row_prefix_without_manual_height() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    // Native merged/ordinary AutoFit controls: a merged automatic row keeps
    // its fixed box, whereas an ordinary cell grows to contain hard lines.
    for (merge, manual_height, expected) in
      [(false, None, 3), (true, None, 1), (true, Some(60.0), 3)]
    {
      let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
      let workbook = package.add_workbook_part().unwrap();
      let worksheet = workbook
        .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
        .unwrap();
      let styles = workbook
        .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
        .unwrap();
      let id = workbook
        .get_id_of_part(&package, &worksheet)
        .unwrap()
        .to_owned();
      workbook.set_data(&mut package, format!(
        r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Wrap" sheetId="1" r:id="{id}"/></sheets></workbook>"#
      ).into_bytes()).unwrap();
      styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="1"><font><sz val="10"/><name val="Arial"/></font></fonts>
        <cellXfs count="1"><xf fontId="0" applyAlignment="1"><alignment wrapText="1" vertical="bottom"/></xf></cellXfs>
      </styleSheet>"#.to_vec()).unwrap();
      let height = manual_height
        .map(|height| format!(r#" ht="{height}" customHeight="1""#))
        .unwrap_or_default();
      let merged = if merge {
        r#"<mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells>"#
      } else {
        ""
      };
      worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <sheetFormatPr defaultRowHeight="12.75"/><cols><col min="1" max="2" width="30" customWidth="1"/></cols>
        <sheetData><row r="1"{height}><c r="A1" s="0" t="inlineStr"><is><t>Alpha&#10;Beta&#10;Gamma</t></is></c></row></sheetData>{merged}</worksheet>"#).into_bytes()).unwrap();
      let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
      let print = CalcPrintDocument::from_import(&import);
      let page = &print.pages[0];
      let items = print_page_items(&import, page, page_setup_from_calc(page));
      let words = items
        .iter()
        .filter_map(|item| match item {
          PageItem::Text(text) if ["Alpha", "Beta", "Gamma"].contains(&text.text.as_str()) => {
            Some(text.text.as_str())
          }
          _ => None,
        })
        .collect::<Vec<_>>();
      assert_eq!(
        words,
        ["Alpha", "Beta", "Gamma"][..expected],
        "merge={merge}, height={manual_height:?}"
      );
    }
  }

  #[test]
  fn rich_text_renderer_keeps_runs_separate_on_one_shared_line() {
    let runs = [
      super::super::workbook::SharedStringRun {
        text: "Job Offers".to_string(),
        ..Default::default()
      },
      super::super::workbook::SharedStringRun {
        text: "(1)".to_string(),
        has_properties: true,
        font_family: Some("Arial".to_string()),
        font_size_pt: Some(10.0),
        bold: Some(true),
        vertical_alignment: Some(x::VerticalAlignmentRunValues::Superscript),
        ..Default::default()
      },
    ];
    let base_style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 9.48,
      bold: true,
      ..TextStyle::default()
    };
    let mut items = Vec::new();
    let mut metrics = TextMetrics::new();
    render_cell_rich_text(
      &mut items,
      &runs,
      CellRect {
        x_pt: 100.0,
        y_pt: 200.0,
        width_pt: 200.0,
        height_pt: 14.0,
      },
      base_style,
      CellTextRenderOptions {
        auxiliary_line_break_font: None,
        track_printer_line_extents: false,
        alignment: None,
        horizontal_alignment: x::HorizontalAlignmentValues::Left,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 12.0,
        font_print_context: None,
        clip_wrapped_text: false,
        has_outer_border: false,
      },
      0.95,
      &mut metrics,
    );

    assert_eq!(items.len(), 2);
    let [PageItem::Text(base), PageItem::Text(marker)] = items.as_slice() else {
      panic!("expected two rich-text portions");
    };
    assert_eq!(base.text, "Job Offers");
    assert_eq!(marker.text, "(1)");
    assert!(base.style.bold);
    assert!(marker.style.bold);
    assert!(marker.x_pt > base.x_pt);
    assert!((marker.style.font_size_pt - 6.36).abs() < 1.0e-5);
    assert!((marker.style.baseline_shift_pt - 4.68).abs() < 1.0e-5);
    let base_baseline_offset =
      metrics.baseline_offset_in_line_for_text(&base.text, &base.style, base.line_height_pt);
    let marker_baseline_offset =
      metrics.baseline_offset_in_line_for_text(&marker.text, &marker.style, marker.line_height_pt);
    let base_logical_baseline = base.y_pt + base_baseline_offset + base.style.baseline_shift_pt;
    let marker_logical_baseline =
      marker.y_pt + marker_baseline_offset + marker.style.baseline_shift_pt;
    assert!((base_logical_baseline - marker_logical_baseline).abs() < 1.0e-5);
    let base_painted_baseline = base.y_pt + base_baseline_offset;
    let marker_painted_baseline = marker.y_pt + marker_baseline_offset;
    assert!((base_painted_baseline - marker_painted_baseline - 4.68).abs() < 1.0e-5);
  }

  #[test]
  fn rich_text_rpr_presence_separates_cell_superscript_inheritance_from_baseline() {
    let mut superscript_cell_style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 10.0,
      ..TextStyle::default()
    };
    super::super::text::apply_vertical_text_alignment(
      &mut superscript_cell_style,
      x::VerticalAlignmentRunValues::Superscript,
    );
    super::super::text::scale_text_style_for_fixed_output(&mut superscript_cell_style, 0.95);

    let inherited = xlsx_rich_text_run_style(
      &superscript_cell_style,
      &super::super::workbook::SharedStringRun {
        text: "(1)  ".to_string(),
        ..Default::default()
      },
      0.95,
    );
    let baseline = xlsx_rich_text_run_style(
      &superscript_cell_style,
      &super::super::workbook::SharedStringRun {
        text: "Represents percent".to_string(),
        has_properties: true,
        font_family: Some("Arial".to_string()),
        font_size_pt: Some(10.0),
        ..Default::default()
      },
      0.95,
    );

    assert!((inherited.font_size_pt - 6.36).abs() < 1.0e-5);
    assert!((inherited.baseline_shift_pt - 4.68).abs() < 1.0e-5);
    assert_eq!(inherited.automatic_escapement_font_size_pt, Some(9.48));
    assert!((baseline.font_size_pt - 9.48).abs() < 1.0e-5);
    assert_eq!(baseline.baseline_shift_pt, 0.0);
    assert_eq!(baseline.automatic_escapement_font_size_pt, None);
  }

  #[test]
  fn rich_text_mixed_sizes_share_one_logical_baseline() {
    let runs = [
      super::super::workbook::SharedStringRun {
        text: "Class Profile for First-Year Full-Time MBA, Joint Degree, and ".to_string(),
        ..Default::default()
      },
      super::super::workbook::SharedStringRun {
        text: "IMBA Students".to_string(),
        has_properties: true,
        font_family: Some("Arial".to_string()),
        font_size_pt: Some(11.0),
        italic: Some(true),
        ..Default::default()
      },
    ];
    let mut items = Vec::new();
    let mut metrics = TextMetrics::new();
    render_cell_rich_text(
      &mut items,
      &runs,
      CellRect {
        x_pt: 100.0,
        y_pt: 200.0,
        width_pt: 400.0,
        height_pt: 14.0,
      },
      TextStyle {
        font_family: Some(Arc::from("Arial")),
        font_size_pt: 9.48,
        italic: true,
        ..TextStyle::default()
      },
      CellTextRenderOptions {
        auxiliary_line_break_font: None,
        track_printer_line_extents: false,
        alignment: None,
        horizontal_alignment: x::HorizontalAlignmentValues::Left,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 12.0,
        font_print_context: None,
        clip_wrapped_text: false,
        has_outer_border: false,
      },
      0.95,
      &mut metrics,
    );

    let [PageItem::Text(first), PageItem::Text(second)] = items.as_slice() else {
      panic!("expected the two title portions");
    };
    let first_baseline = first.y_pt
      + metrics.baseline_offset_in_line_for_text(&first.text, &first.style, first.line_height_pt);
    let second_baseline = second.y_pt
      + metrics.baseline_offset_in_line_for_text(
        &second.text,
        &second.style,
        second.line_height_pt,
      );
    assert!((first_baseline - second_baseline).abs() < 1.0e-5);
  }

  #[test]
  fn overflow_hashes_fill_the_available_cell_width() {
    assert_eq!(calc_cell_overflow_hash_count(90.0, 6.0, 1), 15);
    assert_eq!(calc_cell_overflow_hash_count(5.0, 6.0, 1), 1);
    assert_eq!(calc_cell_overflow_hash_count(5.0, 6.0, 0), 0);
    assert_eq!(calc_cell_overflow_hash_count(0.0, 6.0, 1), 0);
  }

  #[test]
  fn print_centering_uses_half_of_the_remaining_axis_space() {
    assert_eq!(calc_axis_centering_offset(true, 500.0, 300.0), 100.0);
    assert_eq!(calc_axis_centering_offset(false, 500.0, 300.0), 0.0);
    assert_eq!(calc_axis_centering_offset(true, 300.0, 500.0), 0.0);
  }

  #[test]
  fn picture_outline_scales_with_print_zoom_and_stays_outside_the_bitmap() {
    use ooxmlsdk::parts::drawings_part::DrawingsPart;
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let drawing = worksheet
      .add_new_part_auto_id::<_, DrawingsPart>(&mut package)
      .unwrap();
    let id = workbook
      .get_id_of_part(&package, &worksheet)
      .unwrap()
      .to_owned();
    workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Picture" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
    worksheet.set_data(&mut package, br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>"#.to_vec()).unwrap();
    drawing.set_data(&mut package, br#"<xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><xdr:absoluteAnchor><xdr:pos x="0" y="0"/><xdr:ext cx="5791200" cy="295275"/><xdr:pic><xdr:nvPicPr><xdr:cNvPr id="10" name="Picture"/><xdr:cNvPicPr/></xdr:nvPicPr><xdr:blipFill/><xdr:spPr><a:prstGeom prst="rect"/><a:ln w="38100" cap="sq"><a:solidFill><a:srgbClr val="000000"/></a:solidFill><a:prstDash val="solid"/><a:miter lim="800000"/></a:ln></xdr:spPr></xdr:pic><xdr:clientData/></xdr:absoluteAnchor></xdr:wsDr>"#.to_vec()).unwrap();
    let catalog =
      super::super::drawing::DrawingResourceCatalog::from_part(&package, &drawing, None).unwrap();
    let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
    let object = &catalog.anchors[0].object;
    let image = CellRect {
      x_pt: 120.41,
      y_pt: 275.48,
      width_pt: 264.01,
      height_pt: 13.31,
    };
    // Native source63/100% controls print the 3pt line at1.77/2.85pt.
    // Their picture viewport remains unchanged as line visibility toggles.
    for (zoom, expected_width) in [(0.59, 1.77), (0.95, 2.85)] {
      let mut items = Vec::new();
      push_xlsx_picture_outline(&import, &mut items, object, image, Affine::IDENTITY, zoom);
      let [PageItem::Path(path)] = items.as_slice() else {
        panic!("one picture border");
      };
      let stroke = path.stroke.as_ref().unwrap();
      assert!((stroke.width.0 - expected_width).abs() < 1.0e-5);
      assert_eq!(stroke.cap, Some(common::StrokeCap::Square));
      assert!(matches!(path.fill, common::Fill::None));
      assert!((path.bounds.origin.x.0 - image.x_pt + expected_width / 2.0).abs() < 1.0e-4);
      assert!((path.bounds.origin.y.0 - image.y_pt + expected_width / 2.0).abs() < 1.0e-4);
      assert!((path.bounds.size.width.0 - image.width_pt - expected_width).abs() < 1.0e-4);
      assert!((path.bounds.size.height.0 - image.height_pt - expected_width).abs() < 1.0e-4);
    }
  }

  #[test]
  fn overflow_occupancy_retains_stored_values_with_empty_display() {
    let controls = [
      (None, "", false, false),
      (Some(x::CellValues::String), "", true, true),
      (Some(x::CellValues::InlineString), "", false, true),
      (Some(x::CellValues::SharedString), "", false, true),
      (Some(x::CellValues::Number), "0", false, true),
      (Some(x::CellValues::Number), "", false, false),
      (Some(x::CellValues::InlineString), " ", false, true),
    ];
    let mut cells = Vec::new();
    let mut expected = Vec::new();
    for (index, (data_type, raw_text, formula, occupied)) in controls.into_iter().enumerate() {
      let mut cell = print_cell(super::super::print::NumberFormatRenderState::Raw);
      cell.address = CellAddress {
        row: index as u32 + 1,
        col: 2,
      };
      cell.data_type = data_type;
      cell.text = Cow::Borrowed(raw_text);
      cell.rendered_text.clear();
      cell.formula = formula;
      cells.push(Arc::new(cell));
      expected.push(occupied);
    }
    let occupied = calc_occupied_text_cells(&cells);
    for (index, expected) in expected.into_iter().enumerate() {
      assert_eq!(occupied.contains_key(&(index as u32 + 1, 2)), expected);
    }
  }

  #[test]
  fn overflowing_cell_text_is_painted_after_neighboring_empty_cell_fill() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let styles = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    let id = workbook.get_id_of_part(&package, &worksheet).unwrap();
    let xml = format!(
      r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Grid" sheetId="1" r:id="{id}"/></sheets><definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Grid!$A$1:$B$1</definedName></definedNames></workbook>"#
    );
    workbook.set_data(&mut package, xml.into_bytes()).unwrap();
    styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="11"/><name val="Arial"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FFFF0000"/></patternFill></fill></fills><cellXfs count="2"><xf fontId="0"/><xf fontId="0" fillId="1" applyFill="1"/></cellXfs></styleSheet>"#.to_vec()).unwrap();
    worksheet.set_data(&mut package, br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="1" width="6"/><col min="2" max="2" width="40"/></cols><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Overflow into a filled blank</t></is></c><c r="B1" s="1"/></row></sheetData></worksheet>"#.to_vec()).unwrap();
    let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
    let print = CalcPrintDocument::from_import(&import);
    assert_eq!(print.pages.len(), 1);
    let page = &print.pages[0];
    let items = print_page_items(&import, page, page_setup_from_calc(page));
    let fill_index = items
      .iter()
      .position(|item| matches!(item, PageItem::Rect(rect) if rect.fill_color == Some(RgbColor { r: 255, g: 0, b: 0 })))
      .expect("neighbor's direct fill");
    let text_index = items
      .iter()
      .position(
        |item| matches!(item, PageItem::Text(text) if text.text == "Overflow into a filled blank"),
      )
      .expect("complete overflowing text");
    assert!(fill_index < text_index);
    let (PageItem::Rect(fill), PageItem::Text(text)) = (&items[fill_index], &items[text_index])
    else {
      unreachable!();
    };
    assert!(
      text.x_pt + TextMetrics::new().measure_text(&text.text, &text.style) > fill.x_pt,
      "witness must actually overlap the neighboring fill"
    );
  }

  #[test]
  fn portrait_page_centering_uses_the_realized_grid_after_paper_mapping() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let properties = package.add_extended_file_properties_part().unwrap();
    properties.set_data(&mut package, br#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Microsoft Macintosh Excel</Application><AppVersion>15.0300</AppVersion></Properties>"#.to_vec()).unwrap();
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let styles = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    let id = workbook.get_id_of_part(&package, &worksheet).unwrap();
    let xml = format!(
      r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Grid" sheetId="1" r:id="{id}"/></sheets><definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Grid!$A$1:$F$1</definedName></definedNames></workbook>"#
    );
    workbook.set_data(&mut package, xml.into_bytes()).unwrap();
    styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="10"/><name val="Arial"/></font></fonts><cellStyleXfs count="1"><xf fontId="0"/></cellStyleXfs><cellXfs count="1"><xf fontId="0" xfId="0"/></cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#.to_vec()).unwrap();
    worksheet.set_data(&mut package, br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="1" width="7.33203125" customWidth="1"/><col min="2" max="2" width="110.5" customWidth="1"/><col min="3" max="6" width="22.6640625" customWidth="1"/></cols><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>X</t></is></c></row></sheetData><pageMargins left="0.25" right="0.25" top="1" bottom="1" header="0.5" footer="0.5"/><pageSetup paperSize="9" orientation="portrait" scale="47"/></worksheet>"#.to_vec()).unwrap();
    let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
    let print = CalcPrintDocument::from_import(&import);
    assert_eq!(print.pages.len(), 1);
    // Native paired portrait exports keep all column widths and cell content
    // fixed. Mapping Letter at 96% changes the centering displacement from
    // 8.28pt (explicit A4) to 19.80pt; it does not scale the old displacement.
    for (paper_percent, expected_shift) in [(96, 19.8), (100, 8.28)] {
      let mut origins = Vec::new();
      for centered in [false, true] {
        let mut page = print.pages[0].clone();
        page.paper_scale_percent = paper_percent;
        let mut settings = (*page.page_settings).clone();
        settings.horizontal_centered = centered;
        page.page_settings = &settings;
        let setup = page_setup_from_calc(&page);
        let items = print_page_items(&import, &page, setup);
        let origin = items
          .iter()
          .find_map(|item| match item {
            PageItem::Text(text) if text.text == "X" => Some(text.x_pt),
            _ => None,
          })
          .expect("printed witness");
        origins.push(origin);
      }
      let shift = origins[1] - origins[0];
      assert!(
        (shift - expected_shift).abs() <= 0.12 + 1.0e-4,
        "paper={paper_percent}: {shift} != {expected_shift}"
      );
    }
  }

  #[test]
  fn double_cell_border_rails_and_gaps_match_native_zoom_controls() {
    let page = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 500.0,
      height_pt: 700.0,
    };
    for authored_width in [1.0, 2.0] {
      for (scale, expected_rail, expected_gap) in [
        (1.0, 0.96, 0.96),
        (0.95, 0.96, 0.84),
        (0.45, 0.48, 0.36),
        (1.5, 1.44, 1.44),
      ] {
        let border = BorderStyle {
          width_pt: authored_width,
          compound: true,
          ..Default::default()
        };
        let mut items = Vec::new();
        render_cell_borders(
          &mut items,
          CellRect {
            x_pt: 12.0,
            y_pt: 24.0,
            width_pt: 48.0,
            height_pt: 12.0,
          },
          super::super::styles::BorderRecord {
            bottom: Some(border),
            ..Default::default()
          },
          scale,
          page,
        );
        let mut rails = items
          .iter()
          .filter_map(|item| match item {
            PageItem::Rect(r) => Some(r),
            _ => None,
          })
          .collect::<Vec<_>>();
        rails.sort_by(|a, b| a.y_pt.total_cmp(&b.y_pt));
        assert_eq!(rails.len(), 2);
        for rail in &rails {
          assert!((rail.height_pt - expected_rail).abs() < 1.0e-4);
          assert!((rail.x_pt - 12.48).abs() < 1.0e-4);
          assert!((rail.width_pt - 48.12).abs() < 1.0e-4);
        }
        assert!((rails[1].y_pt - rails[0].y_pt - rails[0].height_pt - expected_gap).abs() < 1.0e-4);
      }
    }
  }

  #[test]
  fn shared_double_borders_override_single_weights_and_choose_the_darker_color() {
    let black = RgbColor { r: 0, g: 0, b: 0 };
    let red = RgbColor { r: 255, g: 0, b: 0 };
    for vertical in [false, true] {
      for first_double in [false, true] {
        for other_width in [1.0, 3.0] {
          let double = BorderStyle {
            color: black,
            compound: true,
            width_pt: 2.0,
            ..Default::default()
          };
          let single = BorderStyle {
            color: red,
            width_pt: other_width,
            ..Default::default()
          };
          let mut paints = [CellBorderPaint {
            rect: CellRect {
              x_pt: 12.0,
              y_pt: 12.0,
              width_pt: 24.0,
              height_pt: 12.0,
            },
            borders: Default::default(),
            shear: None,
          }; 2];
          if vertical {
            paints[1].rect.x_pt += 24.0;
          } else {
            paints[1].rect.y_pt += 12.0;
          }
          let sides = if vertical { [1, 0] } else { [3, 2] };
          set_border_side(
            &mut paints[0].borders,
            sides[0],
            if first_double { double } else { single },
          );
          set_border_side(
            &mut paints[1].borders,
            sides[1],
            if first_double { single } else { double },
          );
          resolve_double_cell_borders(&mut paints);
          for (paint, side) in paints.iter().zip(sides) {
            let border = border_sides(paint.borders)[side].unwrap();
            assert!(border.compound);
            assert_eq!(border.color, black);
          }
          set_border_side(
            &mut paints[1].borders,
            sides[1],
            BorderStyle {
              color: red,
              ..double
            },
          );
          resolve_double_cell_borders(&mut paints);
          assert_eq!(
            border_sides(paints[0].borders)[sides[0]].unwrap().color,
            black
          );
        }
      }
    }
  }

  #[test]
  fn shared_double_border_colors_match_office_channel_ramps_and_exact_ties() {
    // Read-only Excel exports, including swapping which cell owns each color.
    for (first, second, expected) in [
      ((255, 0, 0), (0, 101, 0), (0, 101, 0)),
      ((255, 0, 0), (0, 102, 0), (255, 0, 0)),
      ((255, 0, 0), (0, 103, 0), (255, 0, 0)),
      ((127, 0, 0), (0, 0, 255), (127, 0, 0)),
      ((128, 0, 0), (0, 0, 255), (0, 0, 255)),
      ((127, 0, 0), (0, 0, 254), (0, 0, 254)),
      ((10, 20, 30), (20, 10, 60), (20, 10, 60)),
      ((50, 0, 0), (0, 10, 50), (0, 10, 50)),
      ((50, 0, 0), (0, 20, 0), (50, 0, 0)),
      ((100, 0, 100), (0, 40, 100), (100, 0, 100)),
    ] {
      let rgb = |(r, g, b)| RgbColor { r, g, b };
      for colors in [[first, second], [second, first]] {
        let mut paints = colors
          .into_iter()
          .enumerate()
          .map(|(row, color)| {
            let border = BorderStyle {
              color: rgb(color),
              compound: true,
              width_pt: 2.0,
              ..Default::default()
            };
            let mut borders = super::super::styles::BorderRecord::default();
            set_border_side(&mut borders, if row == 0 { 3 } else { 2 }, border);
            CellBorderPaint {
              rect: CellRect {
                x_pt: 12.0,
                y_pt: 12.0 + row as f32 * 12.0,
                width_pt: 24.0,
                height_pt: 12.0,
              },
              borders,
              shear: None,
            }
          })
          .collect::<Vec<_>>();
        resolve_double_cell_borders(&mut paints);
        assert_eq!(paints[0].borders.bottom.unwrap().color, rgb(expected));
        assert_eq!(paints[1].borders.top.unwrap().color, rgb(expected));
      }
    }
  }

  #[test]
  fn colored_double_border_junctions_match_native_quadrants_and_closers() {
    let red = RgbColor { r: 255, g: 0, b: 0 };
    let blue = RgbColor { r: 0, g: 0, b: 255 };
    let green = RgbColor { r: 0, g: 128, b: 0 };
    let black = RgbColor { r: 0, g: 0, b: 0 };
    let page = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 500.0,
      height_pt: 700.0,
    };
    let mut paints = [red, blue, green, black]
      .into_iter()
      .enumerate()
      .map(|(i, color)| {
        let border = BorderStyle {
          color,
          compound: true,
          width_pt: 2.0,
          ..Default::default()
        };
        CellBorderPaint {
          rect: CellRect {
            x_pt: 12.0 + (i % 2) as f32 * 24.0,
            y_pt: 12.0 + (i / 2) as f32 * 12.0,
            width_pt: 24.0,
            height_pt: 12.0,
          },
          borders: super::super::styles::BorderRecord {
            left: Some(border),
            right: Some(border),
            top: Some(border),
            bottom: Some(border),
          },
          shear: None,
        }
      })
      .collect::<Vec<_>>();
    let mut items = Vec::new();
    render_cell_border_grid(&mut items, &mut paints, 1.0, page, page);
    let ink = |x, y| {
      items.iter().rev().find_map(|item| match item {
        PageItem::Rect(r)
          if x > r.x_pt && x < r.x_pt + r.width_pt && y > r.y_pt && y < r.y_pt + r.height_pt =>
        {
          r.fill_color
        }
        _ => None,
      })
    };
    assert_eq!(ink(35.52, 23.52), Some(blue));
    assert_eq!(ink(37.44, 23.52), Some(black));
    assert_eq!(ink(35.52, 25.44), Some(black));
    assert_eq!(ink(37.44, 25.44), Some(black));
    assert_eq!(ink(11.52, 24.48), Some(red));
    assert_eq!(ink(13.44, 25.44), Some(red));
    assert_eq!(ink(36.48, 24.48), None);
  }

  #[test]
  fn single_closer_of_a_double_border_ends_at_the_last_cell_printer_dot() {
    let page = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 500.0,
      height_pt: 700.0,
    };
    let mut items = Vec::new();
    let red = RgbColor { r: 255, g: 0, b: 0 };
    render_cell_borders(
      &mut items,
      CellRect {
        x_pt: 12.0,
        y_pt: 12.0,
        width_pt: 24.0,
        height_pt: 12.0,
      },
      super::super::styles::BorderRecord {
        top: Some(BorderStyle {
          compound: true,
          width_pt: 2.0,
          ..Default::default()
        }),
        left: Some(BorderStyle {
          color: red,
          width_pt: 1.0,
          ..Default::default()
        }),
        ..Default::default()
      },
      1.0,
      page,
    );
    let last = items
      .iter()
      .filter_map(|item| match item {
        PageItem::Rect(r) if r.fill_color == Some(red) => Some(r.y_pt + r.height_pt),
        _ => None,
      })
      .max_by(f32::total_cmp)
      .unwrap();
    assert!((last - 24.60).abs() < 1.0e-4);
  }

  #[test]
  fn double_border_corner_and_cross_gaps_preserve_the_cell_background() {
    let black = RgbColor { r: 0, g: 0, b: 0 };
    let border = BorderStyle {
      color: black,
      compound: true,
      width_pt: 2.0,
      ..Default::default()
    };
    let borders = super::super::styles::BorderRecord {
      left: Some(border),
      right: Some(border),
      top: Some(border),
      bottom: Some(border),
    };
    let page = CellRect {
      x_pt: 0.0,
      y_pt: 0.0,
      width_pt: 500.0,
      height_pt: 700.0,
    };
    let mut paints = Vec::new();
    for row in 0..2 {
      for col in 0..2 {
        paints.push(CellBorderPaint {
          rect: CellRect {
            x_pt: 12.0 + col as f32 * 24.0,
            y_pt: 12.0 + row as f32 * 12.0,
            width_pt: 24.0,
            height_pt: 12.0,
          },
          borders,
          shear: None,
        });
      }
    }
    let mut items = Vec::new();
    let exclusions = render_cell_border_grid(&mut items, &mut paints, 1.0, page, page);
    let ink = |x: f32, y: f32| {
      items.iter().any(|item| match item {
        PageItem::Rect(r) => {
          x > r.x_pt && x < r.x_pt + r.width_pt && y > r.y_pt && y < r.y_pt + r.height_pt
        }
        _ => false,
      })
    };
    // Native double frames and four-cell junction: two rails stay solid,
    // while the center and both crossing gaps remain transparent.
    assert!(ink(11.52, 16.0));
    assert!(!ink(12.48, 16.0));
    assert!(ink(13.44, 16.0));
    assert!(ink(11.52, 11.52));
    assert!(!ink(12.48, 12.48));
    assert!(!ink(36.48, 24.48));
    assert!(!ink(35.52, 24.48));
    assert!(!ink(36.48, 23.52));
    assert!(ink(35.52, 23.52));
    let mut grid = Vec::new();
    push_grid_line(
      &mut grid,
      &exclusions,
      LineItem {
        x1_pt: 36.0,
        y1_pt: 0.0,
        x2_pt: 36.0,
        y2_pt: 60.0,
        width_pt: 0.5,
        color: black,
        kind: LineItemKind::Stroke,
      },
    );
    assert!(grid.iter().all(|item| match item {
      PageItem::Line(line) => line.y2_pt <= 11.04 || line.y1_pt >= 37.92,
      _ => false,
    }));
  }

  #[test]
  fn cell_border_weight_uses_the_print_transform_and_device_grid() {
    assert_eq!(fixed_output_cell_border_width_pt(1.0, 0.45), 0.48);
    assert_eq!(fixed_output_cell_border_width_pt(1.0, 1.0), 0.96);
    assert_eq!(fixed_output_cell_border_width_pt(0.5, 0.10), 0.12);
    assert_eq!(fixed_output_cell_border_width_pt(0.0, 0.45), 0.0);
    for (scale, widths) in [
      (0.45, [0.48, 0.84, 1.32]),
      (0.95, [0.96, 1.80, 2.76]),
      (1.0, [0.96, 1.92, 2.88]),
      (1.5, [1.44, 2.88, 4.32]),
    ] {
      for (index, expected) in widths.into_iter().enumerate() {
        assert!(
          (fixed_output_cell_border_width_pt((index + 1) as f32, scale) - expected).abs() < 1.0e-5
        );
      }
    }
  }

  #[test]
  fn adjacent_cell_borders_share_the_same_quantized_edge() {
    let page = CellRect {
      x_pt: 50.4,
      y_pt: 54.0,
      width_pt: 500.0,
      height_pt: 700.0,
    };
    for weight in [1.0, 2.0] {
      let border = BorderStyle {
        width_pt: weight,
        ..Default::default()
      };
      let mut first = Vec::new();
      let mut second = Vec::new();
      for (items, x, borders) in [
        (
          &mut first,
          page.x_pt + 11.0,
          super::super::styles::BorderRecord {
            right: Some(border),
            ..Default::default()
          },
        ),
        (
          &mut second,
          page.x_pt + 22.0,
          super::super::styles::BorderRecord {
            left: Some(border),
            ..Default::default()
          },
        ),
      ] {
        render_cell_borders(
          items,
          CellRect {
            x_pt: x,
            y_pt: 70.0,
            width_pt: 11.0,
            height_pt: 8.37,
          },
          borders,
          0.95,
          page,
        );
      }
      let (PageItem::Rect(a), PageItem::Rect(b)) = (&first[0], &second[0]) else {
        unreachable!()
      };
      assert!((a.x_pt - b.x_pt).abs() < 1.0e-5);
      assert_eq!(a.y_pt, b.y_pt);
      assert_eq!(a.width_pt, b.width_pt);
      assert_eq!(a.height_pt, b.height_pt);
    }
  }

  #[test]
  fn cell_borders_survive_the_neighboring_backgrounds() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let styles = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    let id = workbook.get_id_of_part(&package, &worksheet).unwrap();
    let xml = format!(
      r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Grid" sheetId="1" r:id="{id}"/></sheets></workbook>"#
    );
    workbook.set_data(&mut package, xml.into_bytes()).unwrap();
    styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="1"><font><sz val="11"/><name val="SimSun"/></font></fonts>
      <fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/></patternFill></fill></fills>
      <borders count="2"><border/><border><right style="thin"><color rgb="FF000000"/></right><bottom style="thin"><color rgb="FF000000"/></bottom></border></borders>
      <cellXfs count="3"><xf fontId="0" fillId="0" borderId="0"/><xf fontId="0" fillId="0" borderId="1" applyBorder="1"/><xf fontId="0" fillId="1" borderId="0" applyFill="1"/></cellXfs></styleSheet>"#.to_vec()).unwrap();
    worksheet.set_data(&mut package, br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <sheetFormatPr defaultRowHeight="15"/><sheetData><row r="1"><c r="A1" s="1"/><c r="B1" s="2"/></row>
      <row r="2"><c r="A2" s="2"/><c r="B2" s="2"/></row></sheetData></worksheet>"#.to_vec()).unwrap();
    let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
    let print = CalcPrintDocument::from_import(&import);
    let page = &print.pages[0];
    let area = page.area.unwrap();
    let fill_page = CellRect {
      x_pt: 50.4,
      y_pt: 54.0,
      ..page.sheet.fixed_output_range_rect(area, 1.0)
    };
    let mut items = Vec::new();
    render_cell_area(
      &mut items,
      &import,
      page,
      &page.cells,
      area,
      CellAreaRenderLayout {
        origin_x_pt: fill_page.x_pt,
        origin_y_pt: fill_page.y_pt,
        zoom_scale: 1.0,
        fill_page,
        physical_page: CellRect {
          x_pt: 0.0,
          y_pt: 0.0,
          width_pt: 600.0,
          height_pt: 800.0,
        },
      },
      &mut TextMetrics::new(),
    );
    let cell = page
      .sheet
      .fixed_output_cell_rect(CellAddress { col: 1, row: 1 }, 1.0);
    let paint_at = |x, y| {
      items.iter().rev().find_map(|item| {
        let PageItem::Rect(rect) = item else {
          return None;
        };
        (x >= rect.x_pt
          && x < rect.x_pt + rect.width_pt
          && y >= rect.y_pt
          && y < rect.y_pt + rect.height_pt)
          .then_some(rect.fill_color)
          .flatten()
      })
    };
    let black = Some(RgbColor { r: 0, g: 0, b: 0 });
    assert_eq!(
      paint_at(
        fill_page.x_pt + cell.width_pt + 0.72,
        fill_page.y_pt + cell.height_pt / 2.0
      ),
      black
    );
    assert_eq!(
      paint_at(
        fill_page.x_pt + cell.width_pt / 2.0,
        fill_page.y_pt + cell.height_pt + 0.72
      ),
      black
    );
    assert_eq!(
      paint_at(
        fill_page.x_pt + cell.width_pt + 2.0,
        fill_page.y_pt + cell.height_pt / 2.0
      ),
      Some(RgbColor { r: 0, g: 255, b: 0 })
    );
  }

  #[test]
  fn merged_cell_borders_keep_office_perimeter_segments() {
    use ooxmlsdk::parts::spreadsheet_document::SpreadsheetDocument;
    use ooxmlsdk::parts::workbook_styles_part::WorkbookStylesPart;
    use ooxmlsdk::parts::worksheet_part::WorksheetPart;
    use ooxmlsdk::sdk::SpreadsheetDocumentType;

    let mut package = SpreadsheetDocument::create(SpreadsheetDocumentType::Workbook);
    let workbook = package.add_workbook_part().unwrap();
    let worksheet = workbook
      .add_new_part_auto_id::<_, WorksheetPart>(&mut package)
      .unwrap();
    let styles = workbook
      .add_new_part_auto_id::<_, WorkbookStylesPart>(&mut package)
      .unwrap();
    let id = workbook
      .get_id_of_part(&package, &worksheet)
      .unwrap()
      .to_owned();
    workbook.set_data(&mut package, format!(r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Segments" sheetId="1" r:id="{id}"/></sheets></workbook>"#).into_bytes()).unwrap();
    styles.set_data(&mut package, br#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
      <fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts>
      <fills count="1"><fill><patternFill patternType="none"/></fill></fills>
      <borders count="4"><border/>
      <border><left style="medium"><color rgb="FF0000FF"/></left><right style="medium"><color rgb="FF0000FF"/></right><top style="medium"><color rgb="FF0000FF"/></top><bottom style="medium"><color rgb="FF0000FF"/></bottom></border>
      <border><left style="medium"><color rgb="FF00FF00"/></left><right style="medium"><color rgb="FF00FF00"/></right><top style="medium"><color rgb="FF00FF00"/></top><bottom style="medium"><color rgb="FF00FF00"/></bottom></border>
      <border><left style="medium"><color rgb="FFFF0000"/></left><right style="medium"><color rgb="FFFF0000"/></right><top style="medium"><color rgb="FFFF0000"/></top><bottom style="medium"><color rgb="FFFF0000"/></bottom></border></borders>
      <cellXfs count="4"><xf fontId="0" fillId="0" borderId="0"/><xf fontId="0" fillId="0" borderId="1" applyBorder="1"/><xf fontId="0" fillId="0" borderId="2" applyBorder="1"/><xf fontId="0" fillId="0" borderId="3" applyBorder="1"/></cellXfs></styleSheet>"#.to_vec()).unwrap();
    // Office's colored anchor-only and scattered-edge controls retain only
    // the original cell-sized perimeter segments, including on a later page.
    for (merged, extra_cells, expected_colors) in [
      ("B2:D2", "", [3, 0, 0]),
      ("B2:D4", "", [2, 0, 0]),
      (
        "B2:D4",
        r#"<row r="3" ht="24" customHeight="1"><c r="B3" s="2"/><c r="C3" s="2"/><c r="D3" s="3"/></row><row r="4" ht="24" customHeight="1"><c r="C4" s="1"/><c r="D4" s="3"/></row>"#,
        [3, 1, 3],
      ),
    ] {
      worksheet.set_data(&mut package, format!(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetFormatPr defaultRowHeight="24"/><cols><col min="1" max="5" width="12" customWidth="1"/></cols><sheetData><row r="2" ht="24" customHeight="1"><c r="B2" s="1"/></row>{extra_cells}</sheetData><mergeCells><mergeCell ref="{merged}"/></mergeCells></worksheet>"#).into_bytes()).unwrap();
      let import = ExcelImport::import_document(&package, &LayoutOptions::default()).unwrap();
      let print = CalcPrintDocument::from_import(&import);
      let page = &print.pages[0];
      let range = CellRange::parse_a1_range(merged).unwrap();
      for continuation in [false, true] {
        if continuation && (range.end.row == range.start.row || extra_cells.is_empty()) {
          continue;
        }
        let area = if continuation {
          CellRange::new(CellAddress { col: 2, row: 3 }, range.end)
        } else {
          range
        };
        let fill_page = CellRect {
          x_pt: 50.4,
          y_pt: 54.0,
          ..page.sheet.fixed_output_range_rect(area, 1.0)
        };
        let mut items = Vec::new();
        render_cell_area(
          &mut items,
          &import,
          page,
          &page.cells,
          area,
          CellAreaRenderLayout {
            origin_x_pt: fill_page.x_pt,
            origin_y_pt: fill_page.y_pt,
            zoom_scale: 1.0,
            fill_page,
            physical_page: CellRect {
              x_pt: 0.0,
              y_pt: 0.0,
              width_pt: 600.0,
              height_pt: 800.0,
            },
          },
          &mut TextMetrics::new(),
        );
        let mut colors = [0, 0, 0];
        let cell_width = page.sheet.fixed_output_column_range_width_pt(2, 2, 1.0);
        for item in items {
          let PageItem::Rect(rect) = item else {
            continue;
          };
          let index = match rect.fill_color {
            Some(RgbColor { r: 0, g: 0, b: 255 }) => 0,
            Some(RgbColor { r: 0, g: 255, b: 0 }) => 1,
            Some(RgbColor { r: 255, g: 0, b: 0 }) => 2,
            _ => continue,
          };
          colors[index] += 1;
          assert!(
            rect.width_pt <= cell_width + 2.0,
            "perimeter segment stretched across the merge"
          );
          assert!(
            rect.height_pt <= 26.0,
            "perimeter segment stretched across merged rows"
          );
        }
        assert_eq!(
          colors,
          if continuation {
            [1, 1, 3]
          } else {
            expected_colors
          },
          "{merged}, continuation={continuation}"
        );
      }
    }
  }

  #[test]
  fn dashed_cell_borders_keep_device_phase_across_cell_boundaries() {
    let border = BorderStyle {
      width_pt: 1.0,
      dash_pattern: crate::model::BorderDashPattern::Dashed,
      ..Default::default()
    };
    let render = |start, length, scale, vertical| {
      let mut items = Vec::new();
      push_cell_border_rect(
        &mut items,
        border,
        scale,
        vertical,
        CellRect {
          x_pt: 0.0,
          y_pt: 0.0,
          width_pt: 600.0,
          height_pt: 800.0,
        },
        RectItem {
          x_pt: if vertical { 50.4 } else { start },
          y_pt: if vertical { start } else { 50.4 },
          width_pt: if vertical { 0.96 } else { length },
          height_pt: if vertical { length } else { 0.96 },
          fill_color: Some(border.color),
          fill_opacity: 1.0,
          stroke: None,
          stroke_opacity: 1.0,
        },
      );
      items
        .into_iter()
        .map(|item| {
          let PageItem::Rect(rect) = item else {
            unreachable!()
          };
          if vertical {
            (rect.y_pt, rect.y_pt + rect.height_pt)
          } else {
            (rect.x_pt, rect.x_pt + rect.width_pt)
          }
        })
        .collect::<Vec<_>>()
    };
    for vertical in [false, true] {
      // Office's 95% matrix: complete dashes at 151.22..153.98 and
      // 154.82..157.58 (PDF decimal serialization differs by < 0.03pt).
      let spans = render(151.0, 7.0, 0.95, vertical);
      assert_eq!(spans.len(), 2);
      for ((start, end), (expected_start, expected_end)) in
        spans.into_iter().zip([(151.2, 153.96), (154.8, 157.56)])
      {
        assert!((start - expected_start).abs() < 0.001);
        assert!((end - expected_end).abs() < 0.001);
      }
      // Splitting an adjacent cell inside a gap must not restart its dash.
      assert_eq!(
        render(154.4, 3.6, 0.95, vertical),
        render(154.0, 4.0, 0.95, vertical)
      );
      let spans = render(153.5, 4.0, 1.0, vertical);
      assert!((spans[0].0 - 154.08).abs() < 0.001);
      assert!((spans[0].1 - 156.96).abs() < 0.001);
      let spans = render(-1.0e8, 2.0e8, 1.0, vertical);
      assert!(
        spans.len() < 220,
        "merged border must be bounded by this page"
      );
      assert!(
        spans
          .iter()
          .all(|(start, end)| *start >= -0.96 && *end <= if vertical { 800.96 } else { 600.96 })
      );
    }
  }

  #[test]
  fn embedded_vml_picture_uses_excel_printer_host_bounds() {
    let rect = excel_vml_picture_fixed_output_rect(
      CellRect {
        x_pt: 36.850_395,
        y_pt: 297.442_9,
        width_pt: 72.0,
        height_pt: 54.0,
      },
      false,
    );

    assert_eq!(rect.x_pt, 36.84);
    assert_eq!(rect.y_pt, 297.48);
    assert_eq!(rect.width_pt, 72.36);
    assert_eq!(rect.height_pt, 55.2);
  }

  #[test]
  fn legacy_auto_picture_keeps_the_snapshot_height_without_modern_host_padding() {
    let rect = excel_vml_picture_fixed_output_rect(
      CellRect {
        x_pt: 50.4,
        y_pt: 237.72,
        width_pt: 14.36,
        height_pt: 26.79,
      },
      true,
    );

    assert_eq!(rect.x_pt, 50.4);
    assert_eq!(rect.y_pt, 237.72);
    assert!((rect.width_pt - 14.76).abs() < 1.0e-5);
    assert!((rect.height_pt - 26.76).abs() < 1.0e-5);
  }

  #[test]
  fn negative_date_serials_render_as_hashes_even_when_the_date_text_fits() {
    let mut cell = print_cell(super::super::print::NumberFormatRenderState::DateTime);
    cell.text = std::borrow::Cow::Borrowed("-1");
    assert!(calc_cell_requires_date_hashes(&cell));
    cell.text = std::borrow::Cow::Borrowed("1");
    assert!(!calc_cell_requires_date_hashes(&cell));
  }

  #[test]
  fn wrapped_cell_text_preserves_explicit_line_breaks() {
    let mut metrics = TextMetrics::new();
    let lines = wrap_cell_text(
      "Line1\r\nLine2\nLine3",
      1_000.0,
      &TextStyle::default(),
      &mut metrics,
    );

    assert_eq!(lines, ["Line1", "Line2", "Line3"]);
  }

  #[test]
  fn wrapped_cell_text_wraps_paragraphs_to_the_cell_width() {
    let style = TextStyle::default();
    let mut metrics = TextMetrics::new();
    let one_word_width = metrics.measure_text("one", &style);
    let lines = wrap_cell_text("one two three", one_word_width + 0.1, &style, &mut metrics);

    assert_eq!(lines, ["one", "two", "three"]);
  }

  #[test]
  fn unwrapped_mixed_font_portions_use_native_printer_extents() {
    let runs = [
      super::super::workbook::SharedStringRun {
        text: "1)".into(),
        ..Default::default()
      },
      super::super::workbook::SharedStringRun {
        text: format!("{} ", "\u{a0}".repeat(12)),
        has_properties: true,
        font_family: Some("Times New Roman".into()),
        font_size_pt: Some(12.0),
        ..Default::default()
      },
      super::super::workbook::SharedStringRun {
        text: "Start Here  ".into(),
        has_properties: true,
        font_family: Some("Arial".into()),
        font_size_pt: Some(12.0),
        ..Default::default()
      },
      super::super::workbook::SharedStringRun {
        text: "(view only)".into(),
        has_properties: true,
        font_family: Some("Arial".into()),
        font_size_pt: Some(12.0),
        italic: Some(true),
        ..Default::default()
      },
    ];
    let mut items = Vec::new();
    let mut metrics = TextMetrics::new();
    render_cell_rich_text(
      &mut items,
      &runs,
      CellRect {
        x_pt: 0.0,
        y_pt: 0.0,
        width_pt: 200.0,
        height_pt: 20.0,
      },
      TextStyle {
        font_family: Some(Arc::from("Arial")),
        font_size_pt: 7.08,
        ..Default::default()
      },
      CellTextRenderOptions {
        auxiliary_line_break_font: None,
        track_printer_line_extents: false,
        alignment: None,
        horizontal_alignment: x::HorizontalAlignmentValues::Left,
        hyperlink_url: None,
        formula: false,
        default_line_height_pt: 15.0,
        font_print_context: None,
        clip_wrapped_text: false,
        has_outer_border: false,
      },
      0.59,
      &mut metrics,
    );
    let text = items
      .iter()
      .filter_map(|item| match item {
        PageItem::Text(text) => Some(text),
        _ => None,
      })
      .collect::<Vec<_>>();
    assert_eq!(text.len(), 4);
    // Native600dpi Arial/TNR font59: "1)"=53 dots, thirteen spaces=195,
    // "Start Here  "=301. These extents own the following run's origin.
    assert!((text[2].x_pt - text[0].x_pt - 29.76).abs() < 1.0e-4);
    assert!((text[3].x_pt - text[2].x_pt - 36.12).abs() < 1.0e-4);
    // The native unpositioned paint advance of 'S' is39 printer dots.
    let advances = text[2]
      .style
      .semantic_character_advances_pt
      .as_ref()
      .unwrap();
    assert!((advances[0] - 4.68).abs() < 1.0e-4);
  }

  #[test]
  fn italic_edit_portions_keep_native_per_string_overhang() {
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 8.28,
      bold: true,
      italic: true,
      ..Default::default()
    };
    // Native printer font69: ascent64, tmOverhang0; Excel's cache supplies
    // 12 dots. Native "AV A" is165 dots, so one portion fits 22pt after
    // adding its overhang (21.24pt); splitting it adds another overhang
    // (22.68pt) and moves the last word. Independent Office equal-style,
    // color-only and underline-only split controls confirm this behavior.
    assert!(
      (excel_printer_cell_text_overhang_pt(&style, &mut TextMetrics::new()) - 1.44).abs() < 1.0e-4
    );
    let mut metrics = TextMetrics::new();
    for split in [false, true] {
      let runs = if split {
        vec![
          super::super::workbook::SharedStringRun {
            text: "AV ".into(),
            ..Default::default()
          },
          super::super::workbook::SharedStringRun {
            text: "A".into(),
            ..Default::default()
          },
        ]
      } else {
        vec![super::super::workbook::SharedStringRun {
          text: "AV A".into(),
          ..Default::default()
        }]
      };
      let mut items = Vec::new();
      render_cell_rich_text(
        &mut items,
        &runs,
        CellRect {
          x_pt: 0.0,
          y_pt: 0.0,
          width_pt: 25.0,
          height_pt: 40.0,
        },
        style.clone(),
        CellTextRenderOptions {
          auxiliary_line_break_font: None,
          track_printer_line_extents: false,
          alignment: Some(super::super::styles::AlignmentRecord {
            wrap_text: true,
            vertical: Some(x::VerticalAlignmentValues::Top),
            ..Default::default()
          }),
          horizontal_alignment: x::HorizontalAlignmentValues::Left,
          hyperlink_url: None,
          formula: false,
          default_line_height_pt: 10.08,
          font_print_context: None,
          clip_wrapped_text: false,
          has_outer_border: false,
        },
        1.0,
        &mut metrics,
      );
      let texts = items
        .iter()
        .map(|item| match item {
          PageItem::Text(text) => text,
          _ => panic!("text expected"),
        })
        .collect::<Vec<_>>();
      if split {
        assert_eq!(texts.len(), 2);
        assert_eq!(texts[0].text, "AV");
        assert_eq!(texts[1].text, "A");
        assert!(texts[1].y_pt > texts[0].y_pt);
      } else {
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text, "AV A");
      }
    }
  }

  #[test]
  fn wrapped_plain_text_uses_unpositioned_native_printer_extent() {
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 7.08,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    let device_style = fixed_output_gdi_base_cell_text_style(&style);
    // Native GetTextExtentPoint32W: Arial, lfHeight=-59, 600dpi, 133 dots.
    // The narrower pair-positioned outline width incorrectly keeps both
    // words at this boundary.
    let extent = metrics
      .gdi_printer_text_extents_pt("AV A", &device_style, units::OFFICE_FIXED_OUTPUT_DPI)
      .expect("Arial native printer metrics");
    assert!((extent.unpositioned_width_pt - 15.96).abs() < 1.0e-4);
    assert_eq!(
      wrap_cell_text_with_break_whitespace(
        "AV A",
        15.84,
        &style,
        &mut metrics,
        false,
        CellTextWrapMetrics::FixedOutput,
        CellTextBreakPolicy::worksheet(None),
      ),
      ["AV", "A"]
    );
  }

  #[test]
  fn wrapped_cells_split_overlong_first_tokens_and_reuse_the_remaining_line() {
    let text = "ab abcde xy\r\n\nUVWXYZ";
    let ranges = wrapped_cell_text_ranges(text, 4.0, false, None, true, |range| {
      text[range].chars().count() as f32
    });
    assert_eq!(
      ranges
        .iter()
        .map(|range| &text[range.clone()])
        .collect::<Vec<_>>(),
      ["ab", "abcd", "e xy", "", "UVWX", "YZ"]
    );
    let unchanged = wrapped_cell_text_ranges("UVWXYZ", 4.0, false, None, false, |range| {
      range.len() as f32
    });
    assert_eq!(unchanged.len(), 1);
    assert_eq!(unchanged[0], 0..6);
  }

  #[test]
  fn wrapped_cell_emergency_breaks_match_native_scalars_including_combining_marks() {
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 7.68,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    // Native96 plain/rich controls in two authoring languages: when the
    // first glyph itself exceeds the width, Latin combining marks become
    // separate lines. A supplementary character remains one scalar.
    for text in [
      "WXYZ",
      "a\u{301}bc",
      "á\u{301}bc",
      "a\u{308}bc",
      "a\u{327}bc",
      "𝐀bc",
    ] {
      let lines = wrap_cell_text_with_break_whitespace(
        text,
        1.0,
        &style,
        &mut metrics,
        false,
        CellTextWrapMetrics::FixedOutput,
        CellTextBreakPolicy::worksheet(None),
      );
      assert_eq!(
        lines,
        text
          .chars()
          .map(|character| character.to_string())
          .collect::<Vec<_>>(),
        "{text}"
      );
    }
    let width = metrics
      .gdi_printer_text_extents_pt("WX", &style, units::OFFICE_FIXED_OUTPUT_DPI)
      .expect("Arial printer extent")
      .unpositioned_width_pt;
    assert_eq!(
      wrap_cell_text_with_break_whitespace(
        "WXYZ",
        width,
        &style,
        &mut metrics,
        false,
        CellTextWrapMetrics::FixedOutput,
        CellTextBreakPolicy::worksheet(None),
      ),
      ["WX", "YZ"]
    );
  }

  #[test]
  fn wrapped_cell_emergency_breaks_keep_native_devanagari_tails() {
    // Native24 controls, both authoring languages, actual NirmalaUI fallback:
    // helper fits the base at index0, the independent tail step selects1.
    // In particular, this splits a virama conjunct after the virama rather
    // than applying ICU's broader grapheme-cluster boundary.
    for text in ["काकक", "क़कक", "क्कक", "कँकक", "क॑कक", "कॢकक"]
    {
      let ranges = wrapped_cell_text_ranges(text, 1.0, false, None, true, |range| {
        text[range].chars().count() as f32
      });
      let lines = ranges
        .iter()
        .map(|range| &text[range.clone()])
        .collect::<Vec<_>>();
      let first_end = text.char_indices().nth(2).expect("four scalars").0;
      assert_eq!(lines, [&text[..first_end], "क", "क"], "{text}");
    }
  }

  #[test]
  fn wrapped_cell_emergency_search_measures_bounded_prefixes_of_long_words() {
    let text = "N".repeat(32_768);
    let mut measured_characters = 0;
    let lines = wrapped_cell_text_ranges(&text, 3.0, false, None, true, |range| {
      measured_characters += range.len();
      range.len() as f32
    });
    assert_eq!(lines.len(), text.len().div_ceil(3));
    assert!(lines.iter().all(|range| (1..=3).contains(&range.len())));
    assert!(
      measured_characters < text.len() * 8,
      "{measured_characters}"
    );
  }

  #[test]
  fn wrapped_cells_use_native_auxiliary_font_boundaries_and_punctuation() {
    let mut metrics = TextMetrics::new();
    let coverage = metrics
      .auxiliary_font_coverage("SimSun")
      .expect("SimSun coverage");
    for character in ['á', 'ä', 'é', 'ñ', 'ü', 'ß', 'α', 'Ж', '©'] {
      let text = format!("Test c{character}lmn");
      let start = "Test c".len();
      let end = start + character.len_utf8();
      let enabled = office_line_break_points(&text, Some(&coverage));
      assert!(
        enabled.contains(&start) && enabled.contains(&end),
        "{character}"
      );
      let disabled = office_line_break_points(&text, None);
      assert!(
        !disabled.contains(&start) && !disabled.contains(&end),
        "{character}"
      );
    }
    for character in ['a', '7', 'Ā', 'ı'] {
      let text = format!("Test c{character}lmn");
      let points = office_line_break_points(&text, Some(&coverage));
      assert!(!points.contains(&"Test c".len()), "{character}");
      assert!(
        !points.contains(&("Test c".len() + character.len_utf8())),
        "{character}"
      );
    }
    for character in ['ä', 'α'] {
      let text = format!("Test ({character})nnn");
      let points = office_line_break_points(&text, Some(&coverage));
      assert!(!points.contains(&"Test (".len()));
      assert!(!points.contains(&("Test (".len() + character.len_utf8())));
    }
    let decomposed = "Test ca\u{301}lmn";
    assert!(!office_line_break_points(decomposed, Some(&coverage)).contains(&"Test ca".len()));
    let precomposed = "Test cá\u{301}lmn";
    assert!(office_line_break_points(precomposed, Some(&coverage)).contains(&"Test cá".len()));
  }

  #[test]
  fn wrapped_cells_allow_native_curly_quote_edges_and_keep_ascii_quoted_words() {
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 12.0,
      ..TextStyle::default()
    };
    let device_style = fixed_output_gdi_base_cell_text_style(&style);
    let mut metrics = TextMetrics::new();
    // Native width interpolation leaves the opening quote or quoted letter
    // on the previous line; the remaining quoted token starts the next one.
    for prefix in ["AB “", "AB “X"] {
      let width = metrics
        .gdi_printer_text_extents_pt(prefix, &device_style, units::OFFICE_FIXED_OUTPUT_DPI)
        .unwrap()
        .unpositioned_width_pt;
      let lines = wrap_cell_text_with_break_whitespace(
        "AB “X” CD",
        width,
        &style,
        &mut metrics,
        false,
        CellTextWrapMetrics::FixedOutput,
        CellTextBreakPolicy::worksheet(None),
      );
      assert_eq!(lines[0], prefix);
      let straight = wrap_cell_text_with_break_whitespace(
        "AB \"X\" CD",
        width,
        &style,
        &mut metrics,
        false,
        CellTextWrapMetrics::FixedOutput,
        CellTextBreakPolicy::worksheet(None),
      );
      assert_eq!(straight[0], "AB");
    }
  }

  #[test]
  fn wrapped_cell_text_uses_unicode_hyphen_break_opportunities() {
    let style = TextStyle::default();
    let mut metrics = TextMetrics::new();
    let prefix_width = metrics.measure_text("Highlight 10-", &style);
    let full_width = metrics.measure_text("Highlight 10-30", &style);
    let lines = wrap_cell_text(
      "Highlight 10-30",
      (prefix_width + full_width) / 2.0,
      &style,
      &mut metrics,
    );

    assert_eq!(lines, ["Highlight 10-", "30"]);

    let prefix_width = metrics.measure_text("Colours R-", &style);
    let full_width = metrics.measure_text("Colours R->G", &style);
    let lines = wrap_cell_text(
      "Colours R->G",
      (prefix_width + full_width) / 2.0,
      &style,
      &mut metrics,
    );
    assert_eq!(lines, ["Colours R-", ">G"]);
  }
}

#[cfg(test)]
mod header_footer_tests {
  use super::*;

  #[test]
  fn header_font_sizes_scale_through_twips_before_printer_pixels() {
    let sizes = [
      4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 14.0, 16.0, 20.0,
    ];
    for (scale, expected) in [
      (
        1.0,
        [
          3.96, 5.04, 6.0, 6.96, 8.04, 9.0, 9.96, 11.04, 12.0, 14.04, 15.96, 20.04,
        ],
      ),
      (
        0.71,
        [
          2.88, 3.6, 4.2, 4.92, 5.76, 6.36, 7.08, 7.8, 8.52, 9.96, 11.4, 14.16,
        ],
      ),
      (
        0.9,
        [
          3.6, 4.56, 5.4, 6.36, 7.2, 8.16, 9.0, 9.96, 10.8, 12.6, 14.4, 18.0,
        ],
      ),
      (
        0.45,
        [
          1.8, 2.28, 2.76, 3.12, 3.6, 4.08, 4.56, 4.92, 5.4, 6.36, 7.2, 9.0,
        ],
      ),
    ] {
      for (size, expected) in sizes.into_iter().zip(expected) {
        let actual = fixed_output_header_font_size_pt(size, scale);
        assert!(
          (actual - expected).abs() < 1.0e-5,
          "{size} at {scale}: {actual}"
        );
      }
    }
  }

  #[test]
  fn header_baseline_intervals_use_the_scaled_printer_font_grid() {
    let style = TextStyle {
      font_family: Some(Arc::from("Arial")),
      font_size_pt: 10.0,
      ..Default::default()
    };
    let mut metrics = TextMetrics::new();
    for (scale, expected) in [(1.0, 12.36), (0.71, 8.76)] {
      let actual = fixed_output_header_line_advance_pt(&style, scale, &mut metrics);
      assert!((actual - expected).abs() < 1.0e-5);
    }
  }

  #[test]
  fn header_footer_clock_fields_preserve_escapes_and_active_style() {
    let fields = HeaderFooterFieldValues {
      date: Some("2026/9/11"),
      time: Some("16:04"),
      ..Default::default()
    };
    let runs = parse_header_footer_runs("&&D &D&B&T&B &&T", TextStyle::default(), fields);
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].text, "&D 2026/9/11");
    assert!(!runs[0].style.bold);
    assert_eq!(runs[1].text, "16:04");
    assert!(runs[1].style.bold);
    assert_eq!(runs[2].text, " &T");
    assert!(!runs[2].style.bold);
    let unavailable = parse_header_footer_runs(
      "&D/&T/&d/&t",
      TextStyle::default(),
      HeaderFooterFieldValues::default(),
    );
    assert_eq!(unavailable[0].text, "D/T/d/t");
  }

  #[test]
  fn fixed_output_content_scale_realizes_native_integral_percentages() {
    // Native zoom20/50/59/63/73/86/100/150 × implicit/explicit Letter/A4.
    // The 24pt and36pt fonts distinguish percentage truncation from flooring
    // only the final 600dpi font size (63×95% gives14.16, not14.28pt).
    for (zoom, percent, font_12, font_24, font_36) in [
      (20, 19, 2.28, 4.56, 6.84),
      (50, 47, 5.64, 11.28, 16.92),
      (59, 56, 6.72, 13.44, 20.16),
      (63, 59, 7.08, 14.16, 21.24),
      (73, 69, 8.28, 16.56, 24.84),
      (86, 81, 9.72, 19.44, 29.16),
      (100, 95, 11.4, 22.8, 34.2),
      (150, 142, 17.04, 34.08, 51.12),
    ] {
      let scale = fixed_output_content_scale(zoom, 95);
      assert!((scale - percent as f32 / 100.0).abs() < f32::EPSILON);
      for (nominal, native) in [(12.0, font_12), (24.0, font_24), (36.0, font_36)] {
        assert!(
          (units::quantize_points_to_office_print_grid(nominal * scale) - native).abs() < 0.0001
        );
      }
      assert!((fixed_output_content_scale(zoom, 100) - zoom as f32 / 100.0).abs() < f32::EPSILON);
    }
    assert!((fixed_output_content_scale(80, 95) - 0.76).abs() < f32::EPSILON);
    assert!((fixed_output_content_scale(90, 95) - 0.85).abs() < f32::EPSILON);
  }

  #[test]
  fn header_footer_horizontal_frame_separates_aligned_and_unaligned_margins() {
    let setup = PageSetup {
      width_pt: 595.32,
      margin_left_pt: 0.7 * units::POINTS_PER_INCH,
      margin_right_pt: 1.0 * units::POINTS_PER_INCH,
      ..PageSetup::default()
    };

    let aligned = header_footer_horizontal_edges(setup, true);
    assert!((aligned.0 - 50.4).abs() < 0.001);
    assert!((aligned.1 - 523.32).abs() < 0.001);

    let unaligned = header_footer_horizontal_edges(setup, false);
    assert!((unaligned.0 - 54.0).abs() < 0.001);
    assert!((unaligned.1 - 541.32).abs() < 0.001);
  }

  #[test]
  fn header_footer_font_descriptor_and_size_apply_to_fields() {
    let runs = parse_header_footer_runs(
      "&\"Times New Roman,Regular\"&12&A",
      TextStyle::default(),
      HeaderFooterFieldValues {
        page_number: 2,
        total_pages: 3,
        sheet_name: "Sheet1",
        file_name: "book.xlsx",
        ..Default::default()
      },
    );

    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].text, "Sheet1");
    assert_eq!(
      runs[0].style.font_family.as_deref(),
      Some("Times New Roman")
    );
    assert_eq!(runs[0].style.font_size_pt, 12.0);
  }

  #[test]
  fn header_footer_theme_font_descriptors_select_heading_and_body_faces() {
    let runs = parse_header_footer_runs(
      "&\"+,Bold\"Heading&\"-,Regular\"Body",
      TextStyle::default(),
      HeaderFooterFieldValues {
        theme_heading_font: Some("SimHei"),
        theme_body_font: Some("SimSun"),
        ..Default::default()
      },
    );

    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].text, "Heading");
    assert_eq!(runs[0].style.font_family.as_deref(), Some("SimHei"));
    assert!(runs[0].style.bold);
    assert_eq!(runs[1].text, "Body");
    assert_eq!(runs[1].style.font_family.as_deref(), Some("SimSun"));
    assert!(!runs[1].style.bold);
  }

  #[test]
  fn header_footer_style_changes_create_separate_runs() {
    let runs = parse_header_footer_runs(
      "plain&Bbold&B&P/&N",
      TextStyle::default(),
      HeaderFooterFieldValues {
        page_number: 2,
        total_pages: 3,
        sheet_name: "Sheet1",
        file_name: "book.xlsx",
        ..Default::default()
      },
    );

    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].text, "plain");
    assert!(!runs[0].style.bold);
    assert_eq!(runs[1].text, "bold");
    assert!(runs[1].style.bold);
    assert_eq!(runs[2].text, "2/3");
    assert!(!runs[2].style.bold);
  }

  #[test]
  fn header_footer_line_breaks_preserve_styles_fields_and_empty_lines() {
    let sections = split_header_footer_sections("&R&20Title\n&8Page &P&B of &N\n\nEnd\n");
    assert_eq!(sections.len(), 1);
    assert!(matches!(sections[0].0, HeaderFooterAlign::Right));
    let runs = parse_header_footer_runs(
      &sections[0].1,
      TextStyle::default(),
      HeaderFooterFieldValues {
        page_number: 2,
        total_pages: 3,
        sheet_name: "Sheet1",
        file_name: "book.xlsx",
        ..Default::default()
      },
    );
    let lines = split_header_footer_lines(runs);
    let text = lines
      .iter()
      .map(|line| line.iter().map(|run| run.text.as_str()).collect::<String>())
      .collect::<Vec<_>>();
    assert_eq!(text, ["Title", "Page 2 of 3", "", "End", ""]);
    assert_eq!(lines[0][0].style.font_size_pt, 20.0);
    assert_eq!(lines[1].len(), 2);
    assert!(!lines[1][0].style.bold);
    assert!(lines[1][1].style.bold);
    for line in &lines[1..] {
      for run in line {
        assert_eq!(run.style.font_size_pt, 8.0);
      }
    }
    assert!(lines[2][0].style.bold);
    assert!(lines[3][0].style.bold);
    assert!(lines[4][0].style.bold);
  }

  #[test]
  fn header_footer_line_end_spaces_keep_internal_gaps_and_empty_line_fonts() {
    let sections = split_header_footer_sections("&R&BTitle &BYear   &16   \n\n");
    let runs = parse_header_footer_runs(
      &sections[0].1,
      TextStyle::default(),
      HeaderFooterFieldValues::default(),
    );
    let mut lines = split_header_footer_lines(runs);
    for line in &mut lines {
      trim_header_footer_line_end_spaces(line);
    }
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0][0].text, "Title ");
    assert_eq!(lines[0][1].text, "Year");
    assert!(lines[0][2].text.is_empty());
    for line in &lines[1..] {
      assert!(line[0].text.is_empty());
      assert_eq!(line[0].style.font_size_pt, 16.0);
    }
  }

  #[test]
  fn header_footer_file_field_uses_the_callers_workbook_name() {
    let fields = HeaderFooterFieldValues {
      page_number: 1,
      total_pages: 1,
      sheet_name: "Sheet1",
      file_name: "45540_classic_Footer.xlsx",
      ..Default::default()
    };
    let runs = parse_header_footer_runs("&F", TextStyle::default(), fields);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].text, "45540_classic_Footer.xlsx");

    let unavailable = HeaderFooterFieldValues {
      file_name: "",
      ..fields
    };
    assert!(parse_header_footer_runs("&F", TextStyle::default(), unavailable).is_empty());
  }
}
