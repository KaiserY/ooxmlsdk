//! Excel XML Spreadsheet 2003 workbook records.
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use roxmltree::{Document, Node, ParsingOptions};

use super::{
  CalcCell, CalcPageSettings, CalcRow, CalcSheet, CellAddress, CellRange, ColumnModel,
  DefinedNamesCatalog, OfficeLocaleContext, SheetIdentity, StylesCatalog, initial_metrics, x,
};
use crate::xlsx::styles::{
  BorderRecord, FillRecord, NumberFormatRecord, OrderedF64, color_from_ooxml, resolved_border_style,
};
use crate::xlsx::workbook::SharedStringRun;
use crate::xlsx::worksheet::{XLSX_MAX_COLUMN, XLSX_MAX_ROW};

const SS: &str = "urn:schemas-microsoft-com:office:spreadsheet";
const EXCEL: &str = "urn:schemas-microsoft-com:office:excel";
const HTML: &str = "http://www.w3.org/TR/REC-html40";

pub(super) fn xml_input(source: &[u8]) -> Option<Cow<'_, str>> {
  if let Some((encoding, prefix)) = encoding_rs::Encoding::for_bom(source) {
    let xml = encoding.decode_without_bom_handling_and_without_replacement(&source[prefix..])?;
    return xml.trim_start().starts_with('<').then_some(xml);
  }
  if !source.trim_ascii_start().starts_with(b"<") {
    return None;
  }
  // The declaration and its encoding label use ASCII bytes, even when
  // the first non-ASCII cell cannot be read as UTF-8.
  if source.starts_with(b"<?xml")
    && let quick_xml::events::Event::Decl(decl) =
      quick_xml::Reader::from_reader(source).read_event().ok()?
    && let Some(label) = decl.encoding()
  {
    return encoding_rs::Encoding::for_label(&label.ok()?)?
      .decode_without_bom_handling_and_without_replacement(source);
  }
  Some(Cow::Borrowed(std::str::from_utf8(source).ok()?))
}

fn elements<'a, 'input>(
  parent: Node<'a, 'input>,
  name: &'static str,
) -> impl Iterator<Item = Node<'a, 'input>> {
  parent
    .children()
    .filter(move |node| node.has_tag_name((SS, name)))
}

fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
  node.attribute((SS, name))
}

fn flag(node: Node<'_, '_>, name: &str) -> bool {
  matches!(attr(node, name), Some("1" | "true"))
}

fn index(node: Node<'_, '_>, name: &str, default: u32) -> u32 {
  attr(node, name)
    .and_then(|v| v.parse().ok())
    .unwrap_or(default)
}

// Excel XML Spreadsheet import rounds authored heights to quarter points
// before the Normal font screen-to-printer projection. For example, 49.62
// prints at the same height as 49.50, while 49.63 follows 49.75.
fn row_height(node: Node<'_, '_>, name: &str) -> Option<f64> {
  dimension(node, name)
    .filter(|h| *h <= 409.5)
    .map(|h| (h * 4.).round() / 4.)
}

fn dimension(node: Node<'_, '_>, name: &str) -> Option<f64> {
  attr(node, name)?
    .parse::<f64>()
    .ok()
    .filter(|n| n.is_finite() && *n >= 0.)
}

pub(super) fn workbook(
  xml: &str,
  locales: &OfficeLocaleContext,
) -> Option<(Vec<CalcSheet>, StylesCatalog, DefinedNamesCatalog)> {
  // Excel normalizes literal line endings and tabs to spaces, even
  // under xml:space="preserve". Character references such as &#10;
  // must reach the XML reader intact.
  let normalized;
  let xml = if xml.contains(['\r', '\n', '\t']) {
    let mut output = String::with_capacity(xml.len());
    let mut previous_cr = false;
    for ch in xml.chars() {
      if ch != '\n' || !previous_cr {
        output.push(match ch {
          '\r' | '\n' | '\t' => ' ',
          _ => ch,
        });
      }
      previous_cr = ch == '\r';
    }
    normalized = output;
    &normalized
  } else {
    xml
  };
  let doc = Document::parse_with_options(
    xml,
    ParsingOptions {
      nodes_limit: olecfsdk::limits::Limits::default().max_entries as u32,
      ..Default::default()
    },
  )
  .ok()?;
  let root = doc.root_element();
  if !root.has_tag_name((SS, "Workbook")) {
    return None;
  }
  let (styles, ids) = style_catalog(root, locales);
  let mut edge_budget = olecfsdk::limits::Limits::default().max_entries;
  let mut sheets = Vec::new();
  let mut names = DefinedNamesCatalog::default();
  for (i, sheet) in elements(root, "Worksheet").enumerate() {
    if let Some(table) = elements(sheet, "Table").next() {
      print_titles(sheet, i, &mut names);
      sheets.push(worksheet(i, sheet, table, &styles, &ids, &mut edge_budget)?);
    }
  }
  (!sheets.is_empty()).then_some((sheets, styles, names))
}

// The worksheet-local name carries absolute R1C1 axes. NamedCell
// markers in the body are not a second copy of the print range.
fn print_titles(sheet: Node<'_, '_>, index: usize, names: &mut DefinedNamesCatalog) {
  let Some(formula) = elements(sheet, "Names")
    .flat_map(|list| elements(list, "NamedRange"))
    .find(|n| attr(*n, "Name").is_some_and(|name| name.eq_ignore_ascii_case("Print_Titles")))
    .and_then(|n| attr(n, "RefersTo"))
  else {
    return;
  };
  for range in crate::xlsx::model::split_defined_name_ranges(formula) {
    let axis = range.rsplit_once('!').map_or(range, |(_, a)| a);
    let (first, last) = axis.split_once(':').unwrap_or((axis, axis));
    for (prefix, maximum) in [('R', XLSX_MAX_ROW), ('C', XLSX_MAX_COLUMN)] {
      let position = |v: &str| {
        v.strip_prefix(prefix)?
          .parse::<u32>()
          .ok()
          .filter(|v| (1..=maximum).contains(v))
      };
      let (Some(first), Some(last)) = (position(first), position(last)) else {
        continue;
      };
      let print = names.resolved_print_names.entry(index).or_default();
      if prefix == 'R' {
        print.repeat_rows = Some(CellRange::new(
          CellAddress { row: first, col: 1 },
          CellAddress { row: last, col: 1 },
        ));
      } else {
        print.repeat_columns = Some(CellRange::new(
          CellAddress { row: 1, col: first },
          CellAddress { row: 1, col: last },
        ));
      }
    }
  }
}

fn style_catalog<'a>(
  root: Node<'a, '_>,
  locales: &OfficeLocaleContext,
) -> (StylesCatalog, HashMap<&'a str, u32>) {
  let mut styles = StylesCatalog::application_defaults(locales);
  let mut ids = HashMap::new();
  styles.border_records.push(BorderRecord::default());
  styles.fill_records.push(FillRecord::default());
  if root
    .children()
    .find(|n| n.has_tag_name((EXCEL, "ExcelWorkbook")))
    .is_some_and(|n| {
      n.children()
        .any(|item| item.has_tag_name((EXCEL, "Date1904")))
    })
  {
    styles.date_system = ooxmlsdk_formula::DateSystem::Date1904;
  }
  if let Some(style_list) = elements(root, "Styles").next() {
    // An unnamed XML Default supplies formats to imported cells. It does
    // not change Normal or paint the blank cells inside a merged range.
    let base = elements(style_list, "Style")
      .find(|n| attr(*n, "ID") == Some("Default"))
      .map_or(0, |default| {
        let id = styles.import_xml_style(default, 0, attr(default, "Name").is_some());
        // Unoccupied columns still contribute the XML Default font to
        // AutoFit. Keep font_records[0] as the application Normal font.
        if id != 0 {
          styles.cell_xfs[0].font_id = styles.cell_xfs[id as usize].font_id;
          styles.cell_xfs[0].apply_font = styles.cell_xfs[id as usize].apply_font;
        }
        ids.insert("Default", id);
        id
      });
    for style in elements(style_list, "Style") {
      let Some(id) = attr(style, "ID") else {
        continue;
      };
      if id == "Default" {
        continue;
      }
      let parent = attr(style, "Parent")
        .and_then(|s| ids.get(s))
        .copied()
        .unwrap_or(base);
      let position = styles.import_xml_style(style, parent, false);
      ids.insert(id, position);
    }
  }
  (styles, ids)
}

fn worksheet(
  i: usize,
  sheet: Node<'_, '_>,
  table: Node<'_, '_>,
  styles: &StylesCatalog,
  ids: &HashMap<&str, u32>,
  edge_budget: &mut usize,
) -> Option<CalcSheet> {
  let identity = SheetIdentity {
    workbook_index: i,
    name: attr(sheet, "Name").map_or_else(|| format!("Sheet{}", i + 1), str::to_owned),
    active: i == 0,
    state: None,
  };
  let mut metrics = initial_metrics(styles);
  // Excel creates a sheet view on open. Manual heights use the worksheet
  // DPI, unlike a missing sheetView in an OPC part.
  metrics.views.views.push(super::SheetViewModel::default());
  let mut settings = CalcPageSettings::application_defaults(styles.output_ui_language());
  if let Some(options) = sheet
    .children()
    .find(|n| n.has_tag_name((EXCEL, "WorksheetOptions")))
  {
    page_settings(&mut settings, options, styles.output_ui_language());
  }
  let style = |node: Node<'_, '_>| attr(node, "StyleID").and_then(|id| ids.get(id)).copied();
  let base = ids.get("Default").copied().unwrap_or_default();
  let width = crate::xlsx::worksheet::spreadsheetml_column_width(styles);
  metrics.format.default_column_width = dimension(table, "DefaultColumnWidth").map(width);
  if let Some(h) = row_height(table, "DefaultRowHeight") {
    metrics.format.default_row_height = h;
    metrics.format.custom_height = true;
  }
  let mut next = 1;
  for col in elements(table, "Column") {
    let first = index(col, "Index", next);
    let last = first.checked_add(index(col, "Span", 0))?;
    if first < next || last > XLSX_MAX_COLUMN {
      return None;
    }
    let width = dimension(col, "Width").map(width);
    metrics.columns.push(ColumnModel {
      first,
      last,
      width,
      custom_width: width.is_some(),
      hidden: flag(col, "Hidden"),
      style_index: style(col),
      ..Default::default()
    });
    next = last + 1;
  }
  let mut rows = BTreeMap::<u32, CalcRow>::new();
  let mut edges = Vec::new();
  let mut merges = Vec::new();
  let mut next_row = 1;
  for row in elements(table, "Row") {
    let row_id = index(row, "Index", next_row);
    if row_id < next_row || row_id > XLSX_MAX_ROW {
      return None;
    }
    let model = rows.entry(row_id).or_default();
    model.row_index = Some(row_id);
    model.height = row_height(row, "Height");
    model.custom_height = model.height.is_some() && !flag(row, "AutoFitHeight");
    model.hidden = flag(row, "Hidden");
    model.style_index = style(row);
    let mut next_col = 1;
    for cell in elements(row, "Cell") {
      let col = index(cell, "Index", next_col);
      let start = CellAddress { row: row_id, col };
      let end = CellAddress {
        row: row_id.checked_add(index(cell, "MergeDown", 0))?,
        col: col.checked_add(index(cell, "MergeAcross", 0))?,
      };
      if col < next_col || end.col > XLSX_MAX_COLUMN || end.row > XLSX_MAX_ROW {
        return None;
      }
      let id = style(cell)
        .or(model.style_index)
        .or_else(|| {
          let i = metrics.columns.partition_point(|c| c.last < col);
          metrics
            .columns
            .get(i)
            .filter(|c| c.first <= col)
            .and_then(|c| c.style_index)
        })
        .unwrap_or(base);
      if start != end {
        let range = CellRange::new(start, end);
        merges.push(range);
        let border = styles.borders_for_cell(Some(id));
        if border.sides().iter().any(Option::is_some) {
          edges.push((range, id, border));
        }
      }
      let data = elements(cell, "Data").next();
      let (kind, value) = data.map_or((None, None), |data| cell_value(data, styles.date_system));
      let mut value = CalcCell::from_binary_value(start, id, kind, value);
      if kind == Some(x::CellValues::String)
        && let Some(data) =
          data.filter(|n| n.children().any(|c| c.tag_name().namespace() == Some(HTML)))
      {
        value.rich_text_runs = rich_text(data);
      }
      model.cells.push(value);
      next_col = end.col + 1;
    }
    next_row = row_id + 1;
  }
  if !edges.is_empty() {
    for (range, id, border) in edges {
      merged_edges(&mut rows, range, id, border, edge_budget)?;
    }
    for row in rows.values_mut() {
      row.cells.sort_by_key(|cell| cell.address().map(|a| a.col));
    }
  }
  let rows = rows.into_values().collect();
  metrics.merged_ranges = merges.into();
  Some(CalcSheet::from_binary_worksheet(
    identity, settings, metrics, rows, styles,
  ))
}

// SpreadsheetML describes one border around the merge. The renderer clips
// each cell to its perimeter segment, including on continuation pages. Add
// only those segments, without allocating the covered interior.
fn merged_edges(
  rows: &mut BTreeMap<u32, CalcRow>,
  range: CellRange,
  style: u32,
  border: BorderRecord,
  remaining: &mut usize,
) -> Option<()> {
  let CellRange { start, end } = range;
  let mut segment = |row, col| {
    let address = CellAddress { row, col };
    if address == start {
      return Some(());
    }
    *remaining = remaining.checked_sub(1)?;
    let model = rows.entry(row).or_default();
    model.row_index = Some(row);
    model
      .cells
      .push(CalcCell::from_binary_value(address, style, None, None));
    Some(())
  };
  let first_col = border.left.is_some() || start.col == end.col && border.right.is_some();
  let last_col = end.col != start.col && border.right.is_some();
  let top = border.top.is_some() || start.row == end.row && border.bottom.is_some();
  let bottom = end.row != start.row && border.bottom.is_some();
  if top {
    for col in start.col..=end.col {
      segment(start.row, col)?;
    }
  }
  if bottom {
    for col in start.col..=end.col {
      segment(end.row, col)?;
    }
  }
  if first_col || last_col {
    for row in start.row + u32::from(top)..=end.row - u32::from(bottom) {
      if first_col {
        segment(row, start.col)?;
      }
      if last_col {
        segment(row, end.col)?;
      }
    }
  }
  Some(())
}

fn rich_text(data: Node<'_, '_>) -> Vec<SharedStringRun> {
  let mut runs = Vec::new();
  for text in data.descendants().filter(Node::is_text) {
    let mut run = SharedStringRun {
      text: text.text().unwrap_or_default().to_owned(),
      ..Default::default()
    };
    // Innermost Font attributes take priority. An omitted attribute
    // inherits from the surrounding markup and then the cell's XF.
    for tag in text.ancestors().skip(1).take_while(|n| *n != data) {
      if tag.tag_name().namespace() != Some(HTML) {
        continue;
      }
      match tag.tag_name().name() {
        "B" => run.bold = Some(true),
        "I" => run.italic = Some(true),
        "U" => run.underline = Some(x::UnderlineValues::Single),
        "S" | "Strike" => run.strikethrough = Some(true),
        "Font" => {
          let attr = |name| tag.attribute((HTML, name));
          if run.font_family.is_none() {
            run.font_family = attr("Face").map(str::to_owned);
          }
          if run.font_size_pt.is_none() {
            run.font_size_pt = attr("Size")
              .and_then(|v| v.parse::<f32>().ok())
              .filter(|v| (1.0..=409.).contains(v));
          }
          if run.color.is_none() {
            run.color = color_from_ooxml(attr("Color").filter(|s| s.is_ascii()));
          }
        }
        _ => {}
      }
    }
    runs.push(run);
  }
  runs
}

fn cell_value(
  data: Node<'_, '_>,
  date_system: ooxmlsdk_formula::DateSystem,
) -> (Option<x::CellValues>, Option<String>) {
  use x::CellValues as Kind;
  let value: String = data
    .descendants()
    .filter(Node::is_text)
    .filter_map(|node| node.text())
    .collect();
  let kind = match attr(data, "Type") {
    Some("Number") => Kind::Number,
    Some("Boolean") => {
      return (
        Some(Kind::Boolean),
        Some(
          if matches!(value.trim(), "1" | "true") {
            "1"
          } else {
            "0"
          }
          .into(),
        ),
      );
    }
    Some("Error") => Kind::Error,
    Some("DateTime") => {
      if let Some(serial) =
        ooxmlsdk_formula::calc::datetime::spreadsheetml_date_serial(&value, date_system)
      {
        return (Some(Kind::Number), Some(serial.to_string()));
      }
      Kind::String
    }
    _ => Kind::String,
  };
  (Some(kind), Some(value))
}

fn page_settings(settings: &mut CalcPageSettings, options: Node<'_, '_>, ui: &str) {
  for n in options
    .descendants()
    .filter(|n| n.tag_name().namespace() == Some(EXCEL))
  {
    match n.tag_name().name() {
      "PageMargins" => {
        settings.has_margins = true;
        for (name, target) in [
          ("Left", &mut settings.margin_left_in),
          ("Right", &mut settings.margin_right_in),
          ("Top", &mut settings.margin_top_in),
          ("Bottom", &mut settings.margin_bottom_in),
        ] {
          if let Some(m) = n
            .attribute((EXCEL, name))
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.)
          {
            *target = m;
          }
        }
      }
      "PaperSizeIndex" => {
        if let Some(id) = n.text().and_then(|v| v.parse().ok()) {
          settings.apply_binary_paper_size(id);
        }
      }
      "Layout" => {
        let enabled = |name| matches!(n.attribute((EXCEL, name)), Some("1" | "true"));
        settings.horizontal_centered = enabled("CenterHorizontal");
        settings.vertical_centered = enabled("CenterVertical");
        settings.orientation = match n.attribute((EXCEL, "Orientation")) {
          Some("Landscape") => Some(x::OrientationValues::Landscape),
          Some("Portrait") => Some(x::OrientationValues::Portrait),
          _ => None,
        };
      }
      "FitToPage" => {
        settings.fit_to_page = !matches!(n.text().map(str::trim), Some("0" | "False" | "false"))
      }
      "FitWidth" | "FitHeight" => {
        if let Some(limit) = n.text().and_then(|v| v.trim().parse::<u16>().ok()) {
          if n.tag_name().name() == "FitWidth" {
            settings.fit_to_width = u32::from(limit);
          } else {
            settings.fit_to_height = u32::from(limit);
          }
        }
      }
      "Header" | "Footer" => {
        let (margin, text) = if n.tag_name().name() == "Header" {
          (
            &mut settings.margin_header_in,
            &mut settings.header_footer.odd_header,
          )
        } else {
          (
            &mut settings.margin_footer_in,
            &mut settings.header_footer.odd_footer,
          )
        };
        if let Some(value) = n
          .attribute((EXCEL, "Margin"))
          .and_then(|s| s.parse::<f64>().ok())
          .filter(|v| v.is_finite() && *v >= 0.)
        {
          *margin = value;
        }
        *text = n
          .attribute((EXCEL, "Data"))
          .map(|s| header_footer_codes(s, ui));
        settings.header_footer.scale_with_doc = true;
        settings.header_footer.align_with_margins = true;
      }
      "Scale" => {
        if let Some(scale) = n
          .text()
          .and_then(|v| v.parse().ok())
          .filter(|p| (10..=400).contains(p))
        {
          settings.scale = scale;
        }
      }
      _ => {}
    }
  }
}

// Excel imports these legacy codes in the UI language. The common
// header/footer renderer consumes the invariant BIFF and OOXML codes.
fn header_footer_codes(text: &str, ui: &str) -> String {
  if ui.split('-').next() != Some("es") {
    return text.to_owned();
  }
  let mut chars = text.chars();
  let mut output = String::with_capacity(text.len());
  while let Some(ch) = chars.next() {
    output.push(ch);
    if ch == '&'
      && let Some(code) = chars.next()
    {
      output.push(match code.to_ascii_uppercase() {
        'Z' => 'L',
        'D' => 'R',
        'N' => 'F',
        'F' => 'D',
        'H' => 'T',
        'R' => 'Z',
        'E' => 'B',
        _ => code,
      });
    }
  }
  output
}

fn color(n: Node<'_, '_>) -> Option<crate::model::RgbColor> {
  color_from_ooxml(attr(n, "Color").filter(|s| s.is_ascii()))
}

fn borders(node: Node<'_, '_>) -> BorderRecord {
  use x::BorderStyleValues as B;
  let mut result = BorderRecord::default();
  for edge in elements(node, "Border") {
    let weight = index(edge, "Weight", 1);
    let style = match attr(edge, "LineStyle") {
      Some("Continuous") => match weight {
        0 => B::Hair,
        1 => B::Thin,
        2 => B::Medium,
        _ => B::Thick,
      },
      Some("Double") => B::Double,
      Some("Dot") => B::Dotted,
      Some("Dash") if weight > 1 => B::MediumDashed,
      Some("Dash") => B::Dashed,
      Some("DashDot") if weight > 1 => B::MediumDashDot,
      Some("DashDot") => B::DashDot,
      Some("DashDotDot") if weight > 1 => B::MediumDashDotDot,
      Some("DashDotDot") => B::DashDotDot,
      Some("SlantDashDot") => B::SlantDashDot,
      _ => continue,
    };
    let line = Some(resolved_border_style(style, color(edge)));
    match attr(edge, "Position") {
      Some("Top") => result.top = line,
      Some("Bottom") => result.bottom = line,
      Some("Left") => result.left = line,
      Some("Right") => result.right = line,
      _ => {}
    }
  }
  result
}

impl StylesCatalog {
  fn import_xml_style(&mut self, node: Node<'_, '_>, parent: u32, normal: bool) -> u32 {
    use x::{HorizontalAlignmentValues as H, VerticalAlignmentValues as V};
    let mut format = self.cell_xfs[parent as usize].clone();
    if let Some(n) = elements(node, "Alignment").next() {
      let mut a = format.alignment.unwrap_or_default();
      if !normal && attr(node, "Parent").is_none() {
        a.vertical = Some(V::Center);
      }
      if let Some(horizontal) = attr(n, "Horizontal") {
        a.horizontal = match horizontal {
          "Right" => Some(H::Right),
          "Left" => Some(H::Left),
          "Center" => Some(H::Center),
          "Justify" => Some(H::Justify),
          "Fill" => Some(H::Fill),
          "Distributed" => Some(H::Distributed),
          "CenterAcrossSelection" => Some(H::CenterContinuous),
          _ => None,
        };
      }
      if let Some(vertical) = attr(n, "Vertical") {
        a.vertical = match vertical {
          "Top" => Some(V::Top),
          "Bottom" => Some(V::Bottom),
          "Center" => Some(V::Center),
          "Justify" => Some(V::Justify),
          "Distributed" => Some(V::Distributed),
          _ => None,
        };
      }
      for (name, field) in [
        ("WrapText", &mut a.wrap_text),
        ("ShrinkToFit", &mut a.shrink_to_fit),
      ] {
        if attr(n, name).is_some() {
          *field = flag(n, name);
        }
      }
      if let Some(indent) = attr(n, "Indent") {
        a.indent = indent.parse().ok();
      }
      if let Some(angle) = attr(n, "Rotate")
        .and_then(|v| v.parse::<i32>().ok())
        .filter(|v| (-90..=90).contains(v))
      {
        a.text_rotation = Some(if angle < 0 { 90 - angle } else { angle } as u32);
      }
      format.alignment = Some(a);
      format.has_alignment = true;
      format.apply_alignment = true;
    }
    if let Some(n) = elements(node, "Font").next() {
      let mut font = self.font_records[format.font_id.unwrap_or_default() as usize].clone();
      if let Some(name) = attr(n, "FontName") {
        font.name = Some(
          match name {
            "sans-serif" => "Arial",
            "monospace" => "Courier New",
            "serif" => "Times New Roman",
            _ => name,
          }
          .into(),
        );
        font.scheme = x::FontSchemeValues::None;
      }
      if let Some(size) = dimension(n, "Size").filter(|s| (1.0..=409.0).contains(s)) {
        font.size_pt = Some(OrderedF64::new((size * 20.).round() / 20.));
      }
      if let Some(rgb) = color(n) {
        font.color = Some(rgb);
      }
      for (name, field) in [
        ("Bold", &mut font.bold),
        ("Italic", &mut font.italic),
        ("StrikeThrough", &mut font.strikethrough),
      ] {
        if attr(n, name).is_some() {
          *field = Some(flag(n, name));
        }
      }
      if normal {
        self.font_records[0] = font;
      } else {
        format.font_id = Some(self.font_records.len() as u32);
        self.font_records.push(font);
      }
      format.apply_font = true;
    }
    if let Some(n) = elements(node, "Borders").next() {
      format.border_id = Some(self.border_records.len() as u32);
      self.border_records.push(borders(n));
      format.apply_border = true;
    }
    if let Some(rgb) = elements(node, "Interior").next().and_then(color) {
      format.fill_id = Some(self.fill_records.len() as u32);
      self.fill_records.push(FillRecord {
        color: Some(rgb),
        ..Default::default()
      });
      format.apply_fill = true;
    }
    if let Some(code) = elements(node, "NumberFormat")
      .next()
      .and_then(|n| attr(n, "Format"))
    {
      let id = 164 + self.custom_number_formats.len() as u32;
      self.custom_number_formats.push(NumberFormatRecord {
        id,
        code: code.to_owned(),
      });
      format.number_format_id = Some(id);
      format.apply_number_format = true;
    }
    if normal {
      self.cell_xfs[0] = format;
      return 0;
    }
    let id = self.cell_xfs.len() as u32;
    self.cell_xfs.push(format);
    id
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn xml_declaration_and_references_control_the_imported_characters() {
    let bytes = b"<?xml version='1.0' encoding='iso-8859-1'?><Workbook xmlns='urn:schemas-microsoft-com:office:spreadsheet'><Worksheet><Table><Row><Cell><Data>Pre\xe7o\r\nA\tB&#10;C</Data></Cell></Row></Table></Worksheet></Workbook>";
    let xml = xml_input(bytes).unwrap();
    let locales = OfficeLocaleContext::new(None, None, None);
    let (sheets, _, _) = workbook(&xml, &locales).unwrap();
    assert_eq!(sheets[0].rows[0].cells[0].display_text, "Preço A B\nC");
    assert!(xml_input(b"<?xml version='1.0' encoding='UTF-8'?><doc>\xff</doc>").is_none());
  }

  #[test]
  fn worksheet_print_options_use_the_local_titles_and_page_fields() {
    let xml = r#"<s:Workbook xmlns:s="urn:schemas-microsoft-com:office:spreadsheet" xmlns:x="urn:schemas-microsoft-com:office:excel" xmlns:h="http://www.w3.org/TR/REC-html40">
      <s:Styles><s:Style s:ID="Default"><s:Borders><s:Border s:Position="Top" s:LineStyle="Continuous"/></s:Borders></s:Style></s:Styles>
      <s:Worksheet s:Name="Prices">
        <s:Names><s:NamedRange s:Name="Print_Titles" s:RefersTo="='Prices'!R1:R2,'Prices'!C1"/></s:Names>
        <s:Table><s:Row><s:Cell><s:Data s:Type="String">A<h:B><h:Font h:Size="15">B</h:Font></h:B></s:Data></s:Cell></s:Row></s:Table>
        <x:WorksheetOptions><x:PageSetup><x:Layout x:CenterHorizontal="1"/><x:Footer x:Data="&amp;P of &amp;N &amp;&amp;N" x:Margin="0.5"/></x:PageSetup>
          <x:FitToPage/><x:Print><x:FitWidth>1</x:FitWidth><x:FitHeight>0</x:FitHeight></x:Print>
        </x:WorksheetOptions>
      </s:Worksheet>
    </s:Workbook>"#;
    let locales = OfficeLocaleContext::new(Some("es-MX"), Some("zh-CN"), Some("zh-CN"));
    let (sheets, styles, names) = workbook(xml, &locales).unwrap();
    let sheet = &sheets[0];
    let cell = &sheet.rows[0].cells[0];
    assert_eq!(cell.rich_text_runs[1].font_size_pt, Some(15.));
    assert_eq!(cell.rich_text_runs[1].bold, Some(true));
    assert!(styles.borders_for_cell(cell.style_index).top.is_some());
    assert!(styles.borders_for_cell(None).top.is_none());
    let ranges = &names.resolved_print_names[&0];
    assert_eq!(ranges.repeat_rows.unwrap().end.row, 2);
    assert_eq!(ranges.repeat_columns.unwrap().end.col, 1);
    let page = &sheet.page_settings;
    assert!(page.horizontal_centered && page.fit_to_page);
    assert_eq!((page.fit_to_width, page.fit_to_height), (1, 0));
    assert_eq!(page.margin_footer_in, 0.5);
    assert_eq!(
      page.header_footer.odd_footer.as_deref(),
      Some("&P of &F &&N")
    );
  }

  #[test]
  fn merged_border_materializes_only_the_outer_cells() {
    let xml = r#"<Workbook xmlns="urn:schemas-microsoft-com:office:spreadsheet" xmlns:ss="urn:schemas-microsoft-com:office:spreadsheet">
      <Styles><Style ss:ID="frame"><Borders>
        <Border ss:Position="Right" ss:LineStyle="Continuous"/>
        <Border ss:Position="Bottom" ss:LineStyle="Continuous"/>
      </Borders></Style></Styles>
      <Worksheet><Table>
        <Row ss:Height="24" ss:AutoFitHeight="0"><Cell ss:MergeAcross="3" ss:MergeDown="2" ss:StyleID="frame"/></Row>
      </Table></Worksheet>
    </Workbook>"#;
    let locales = OfficeLocaleContext::new(None, None, None);
    let (sheets, _, _) = workbook(xml, &locales).unwrap();
    let rows = &sheets[0].rows;
    assert_eq!(
      rows.iter().map(|r| r.cells.len()).collect::<Vec<_>>(),
      [2, 1, 4]
    );
    assert_eq!(
      rows[1].cells[0].address(),
      Some(CellAddress { row: 2, col: 4 })
    );
    assert!(sheets[0].fixed_output_row_height_pt(1, 1.) > 16.);
  }

  #[test]
  fn sparse_worksheet_imports_cached_values_and_merges() {
    let xml = r#"<s:Workbook xmlns:s="urn:schemas-microsoft-com:office:spreadsheet">
      <s:Styles><s:Style s:ID="d"><s:NumberFormat s:Format="yyyy-mm-dd"/></s:Style></s:Styles>
      <s:Worksheet s:Name="Dates"><s:Table>
        <s:Column s:Width="56.25" s:Span="1"/>
        <s:Row s:Index="4">
          <s:Cell s:Index="2" s:MergeAcross="1" s:StyleID="d"><s:Data s:Type="DateTime">2012-10-03T00:00:00.000</s:Data></s:Cell>
          <s:Cell><s:Data s:Type="String">A &amp; B</s:Data></s:Cell>
        </s:Row>
      </s:Table></s:Worksheet>
    </s:Workbook>"#;
    let locales = OfficeLocaleContext::new(Some("en-US"), Some("zh-CN"), Some("zh-CN"));
    let (sheets, styles, _) = workbook(xml, &locales).unwrap();
    let sheet = &sheets[0];
    assert_eq!(sheet.name, "Dates");
    assert_eq!(sheet.metrics.merged_ranges.len(), 1);
    assert_eq!(sheet.metrics.columns[0].last, 2);
    let cells = &sheet.rows[0].cells;
    assert_eq!(cells[0].display_text, "41185");
    assert_eq!(styles.custom_number_formats[0].code, "yyyy-mm-dd");
    assert_eq!(cells[1].address(), Some(CellAddress { row: 4, col: 4 }));
    assert_eq!(cells[1].display_text, "A & B");
    assert!(
      workbook(
        &xml.replace("MergeAcross=\"1\"", "MergeAcross=\"4294967295\""),
        &locales
      )
      .is_none()
    );
    assert!(workbook(&xml.replace(SS, "urn:unrelated"), &locales).is_none());
  }
}
