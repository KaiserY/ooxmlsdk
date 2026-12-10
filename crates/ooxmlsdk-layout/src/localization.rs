use std::borrow::Cow;
use std::sync::Arc;

use icu_locale::fallback::LocaleFallbacker;
use icu_locale::{DataLocale, Locale, LocaleCanonicalizer, LocaleDirectionality, LocaleExpander};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OfficeNumberSeparators {
  pub decimal: char,
  pub grouping: char,
}

impl Default for OfficeNumberSeparators {
  fn default() -> Self {
    Self {
      decimal: '.',
      grouping: ',',
    }
  }
}

impl OfficeNumberSeparators {
  fn for_format_locale(locale: Option<&str>) -> Self {
    use icu_decimal::{DecimalFormatter, input::Decimal, parts};
    use std::fmt;
    use writeable::{Part, PartsWrite, Writeable};

    // Consume ICU's annotated symbols, independently of its digit shapes,
    // signs and grouping sizes. This happens once at document import; text
    // measurement retains its existing per-layout width cache.
    struct Symbols {
      value: OfficeNumberSeparators,
      part: Option<Part>,
    }
    impl fmt::Write for Symbols {
      fn write_str(&mut self, text: &str) -> fmt::Result {
        if let Some(character) = text.chars().next() {
          match self.part {
            Some(parts::DECIMAL) => self.value.decimal = character,
            Some(parts::GROUP) => self.value.grouping = character,
            _ => {}
          }
        }
        Ok(())
      }
    }
    impl PartsWrite for Symbols {
      type SubPartsWrite = Self;

      fn with_part(
        &mut self,
        part: Part,
        mut write: impl FnMut(&mut Self) -> fmt::Result,
      ) -> fmt::Result {
        let previous = self.part.replace(part);
        let result = write(self);
        self.part = previous;
        result
      }
    }

    let Some(locale) = locale.and_then(canonical_locale) else {
      return Self::default();
    };
    let Ok(formatter) = DecimalFormatter::try_new(locale.into(), Default::default()) else {
      return Self::default();
    };
    let mut number = Decimal::from(1234567);
    number.multiply_pow10(-1);
    let mut symbols = Symbols {
      value: Self::default(),
      part: None,
    };
    let _ = formatter.format(&number).write_to_parts(&mut symbols);
    symbols.value
  }
}

/// The locale dimensions needed while reproducing application output.
///
/// Office UI resources, value formatting, and document authoring defaults
/// are separate inputs. A missing format or authoring locale deliberately
/// follows the UI locale only as a backwards-compatible fallback.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct OfficeLocaleContext {
  ui_language: Option<Arc<str>>,
  format_locale: Option<Arc<str>>,
  default_document_language: Option<Arc<str>>,
  resource_locale: OfficeResourceLocale,
}

impl OfficeLocaleContext {
  pub(crate) fn new(
    ui_language: Option<&str>,
    format_locale: Option<&str>,
    default_document_language: Option<&str>,
  ) -> Self {
    let ui_language = canonical_locale_tag(ui_language);
    let format_locale = canonical_locale_tag(format_locale).or_else(|| ui_language.clone());
    let default_document_language =
      canonical_locale_tag(default_document_language).or_else(|| ui_language.clone());
    let resource_locale = resolve_resource_locale(ui_language.as_deref());
    Self {
      ui_language,
      format_locale,
      default_document_language,
      resource_locale,
    }
  }

  pub(crate) fn ui_language(&self) -> Option<&str> {
    self.ui_language.as_deref()
  }

  pub(crate) fn ui_language_or_default(&self) -> &str {
    self.ui_language().unwrap_or("en-US")
  }

  pub(crate) fn format_locale(&self) -> Option<&str> {
    self.format_locale.as_deref()
  }

  pub(crate) fn number_separators(&self) -> OfficeNumberSeparators {
    // Word decimal tabs follow the system's number format, not w:lang or
    // w:decimalSymbol (the latter belongs to field-code evaluation).
    OfficeNumberSeparators::for_format_locale(self.format_locale())
  }

  pub(crate) fn default_document_language(&self) -> Option<&str> {
    self.default_document_language.as_deref()
  }

  pub(crate) fn default_document_resource_locale(&self) -> OfficeResourceLocale {
    resolve_resource_locale(self.default_document_language())
  }

  pub(crate) fn resource_locale(&self) -> OfficeResourceLocale {
    self.resource_locale
  }

  pub(crate) fn excel_auxiliary_line_break_font(&self) -> Option<&'static str> {
    // Excel selects the auxiliary character classifier from the authoring
    // language. Native zh-CN controls identify SimSun's cmap and keep the
    // same breaks across six display languages and independent cell fonts.
    self
      .default_document_resource_locale()
      .is_simplified_chinese()
      .then_some("SimSun")
  }

  pub(crate) fn field_invalid_citation_source(&self) -> &'static str {
    // This resource has independently verified language coverage. Resolve it
    // from the canonical UI tag, without changing the full resource pack or
    // document font defaults when only one translated key is available.
    ui_string_overrides(self.ui_language())
      .and_then(|strings| strings.invalid_citation_source)
      .unwrap_or("Invalid source specified.")
  }
}

// Per-key coverage can grow independently from complete locale packs. None
// retains that key's existing fallback; these resources never translate
// authored document text or change the document's font-locale selection.
struct OfficeUiStringOverrides {
  language: &'static str,
  chart_title: Option<&'static str>,
  chart_series_prefix: Option<&'static str>,
  chart_axis_title: Option<&'static str>,
  pie_aggregate_category: Option<&'static str>,
  waterfall_legend: Option<[&'static str; 3]>,
  invalid_citation_source: Option<&'static str>,
  excel_pivot_captions: Option<(&'static str, &'static str)>,
}

const OFFICE_UI_STRING_OVERRIDES: &[OfficeUiStringOverrides] = &[
  OfficeUiStringOverrides {
    // Current Office UI exports: tdf137505 and testCustomPosDataLabels.
    language: "es",
    pie_aggregate_category: Some("Otros"),
    chart_title: Some("Título del gráfico"),
    chart_series_prefix: None,
    // Current Of16-06.docx Office PDF, automatic ChartEx axis/legend text.
    chart_axis_title: Some("Título del eje"),
    waterfall_legend: Some(["Aumento", "Disminución", "Total"]),
    invalid_citation_source: None,
    excel_pivot_captions: None,
  },
  OfficeUiStringOverrides {
    // Current Office UI export: tdf127777.
    language: "fr",
    pie_aggregate_category: Some("Autre"),
    chart_title: Some("Titre du graphique"),
    chart_series_prefix: Some("Série"),
    chart_axis_title: Some("Titre de l'axe"),
    waterfall_legend: None,
    invalid_citation_source: None,
    excel_pivot_captions: None,
  },
  OfficeUiStringOverrides {
    language: "de",
    pie_aggregate_category: Some("Andere"),
    // Current Office tdf121744.docx PDF, automatic c:title without c:tx.
    chart_title: Some("Diagrammtitel"),
    chart_series_prefix: Some("Datenreihen"),
    // Current Office DisplayUnits.docx PDF, automatic c:catAx/c:title.
    chart_axis_title: Some("Achsentitel"),
    waterfall_legend: None,
    invalid_citation_source: None,
    excel_pivot_captions: None,
  },
  OfficeUiStringOverrides {
    language: "ja",
    pie_aggregate_category: Some("その他"),
    chart_title: Some("グラフ タイトル"),
    chart_series_prefix: Some("系列"),
    // Current Office testChartDataTable.docx PDF, automatic bare c:catAx/c:title.
    chart_axis_title: Some("軸ラベル"),
    waterfall_legend: None,
    // sdt-citation-run.docx uses English bibliography language (1033),
    // but the unresolved-field diagnostic follows Japanese Office UI.
    invalid_citation_source: Some("無効な資料文献が指定されました。"),
    excel_pivot_captions: None,
  },
  OfficeUiStringOverrides {
    language: "ko",
    pie_aggregate_category: Some("기타"),
    // Current Office legend_manual_layout.xlsx chart-sheet PDF.
    chart_title: Some("차트 제목"),
    chart_series_prefix: Some("계열"),
    // Native independent ChartEx category/value-title controls, Korean UI.
    chart_axis_title: Some("축 제목"),
    // Word's automatic ChartEx roles use UI resources (Of16-01.docx),
    // independently of its Chinese format and authoring locales.
    waterfall_legend: Some(["증가", "감소", "합계"]),
    invalid_citation_source: None,
    excel_pivot_captions: Some(("행 레이블", "총합계")),
  },
];

fn ui_string_overrides(ui_language: Option<&str>) -> Option<&'static OfficeUiStringOverrides> {
  let locale = canonical_locale(ui_language?)?;
  OFFICE_UI_STRING_OVERRIDES
    .iter()
    .find(|strings| strings.language == locale.id.language.as_str())
}

pub(crate) fn office_excel_pivot_captions(
  ui_language: &str,
) -> Option<(&'static str, &'static str)> {
  ui_string_overrides(Some(ui_language))?.excel_pivot_captions
}

pub(crate) fn office_excel_table_column_prefix(ui_language: &str) -> &'static str {
  // Query table captions are regenerated using the installed Excel UI pack.
  match canonical_locale(ui_language)
    .map(|locale| locale.id.to_string())
    .as_deref()
  {
    Some("zh-CN" | "ja-JP") => "列",
    Some("zh-TW") => "欄",
    Some("ko-KR") => "열",
    Some("de-DE") => "Spalte",
    Some("es-MX") => "Columna",
    Some("fr-CA") => "Colonne",
    _ => "Column",
  }
}

pub(crate) fn office_automatic_chart_title(ui_language: Option<&str>) -> &'static str {
  ui_string_overrides(ui_language)
    .and_then(|strings| strings.chart_title)
    .unwrap_or_else(|| OfficeStringCatalog::for_ui_language(ui_language).chart_title())
}

pub(crate) fn office_empty_pivot_chart_guidance(ui_language: Option<&str>) -> &'static str {
  // The empty PivotChart text is an Excel UI resource. The chart's c:lang
  // and the document's authoring locale remain independent.
  match ui_string_overrides(ui_language).map(|strings| strings.language) {
    Some("de") => {
      "Zum Erstellen eines PivotCharts wählen Sie Felder aus der PivotChart-Feldliste aus."
    }
    Some("es") => {
      "Para crear un gráfico dinámico, elija los campos en la lista de campos del gráfico dinámico."
    }
    Some("fr") => {
      "Pour générer un graphique croisé dynamique, choisissez des champs dans la liste des champs de graphique croisé dynamique."
    }
    Some("ja") => {
      "ピボットグラフを作成するには、ピボットグラフのフィールドリストからフィールドを選択します。"
    }
    Some("ko") => "피벗 차트를 작성하려면 피벗 차트 필드 목록에서 필드를 선택하세요.",
    _ => match resolve_resource_locale(ui_language) {
      OfficeResourceLocale::SimplifiedChinese => {
        "若要生成数据透视图，请从数据透视表字段列表中选择字段。"
      }
      OfficeResourceLocale::TraditionalChinese => {
        "若要建立樞紐分析圖，請自 [樞紐分析圖欄位清單] 選擇欄位。"
      }
      OfficeResourceLocale::English => {
        "To build a PivotChart, choose fields from the PivotChart Field List."
      }
    },
  }
}

pub(crate) fn office_chart_series_prefix(ui_language: Option<&str>) -> &'static str {
  // Word, PowerPoint and Excel resolve absent c:tx from the Office UI.
  // The hosts choose their own separator before the ordinal.
  ui_string_overrides(ui_language)
    .and_then(|strings| strings.chart_series_prefix)
    .unwrap_or_else(|| OfficeStringCatalog::for_ui_language(ui_language).chart_series)
}

pub(crate) fn office_automatic_chart_axis_title(ui_language: Option<&str>) -> &'static str {
  ui_string_overrides(ui_language)
    .and_then(|strings| strings.chart_axis_title)
    .unwrap_or_else(|| OfficeStringCatalog::for_ui_language(ui_language).chart_axis_title())
}

pub(crate) fn office_pie_aggregate_category(ui_language: Option<&str>) -> &'static str {
  ui_string_overrides(ui_language)
    .and_then(|strings| strings.pie_aggregate_category)
    .unwrap_or_else(|| {
      if resolve_resource_locale(ui_language).is_chinese() {
        "其他"
      } else {
        "Other"
      }
    })
}

pub(crate) fn office_waterfall_legend(ui_language: Option<&str>) -> [&'static str; 3] {
  ui_string_overrides(ui_language)
    .and_then(|strings| strings.waterfall_legend)
    .unwrap_or_else(|| OfficeStringCatalog::for_ui_language(ui_language).waterfall_legend())
}

pub(crate) fn office_spreadsheet_error_text<'a>(
  ui_language: Option<&str>,
  error: &'a str,
) -> &'a str {
  let Some(locale) = ui_language.and_then(canonical_locale) else {
    return error;
  };
  // Fixed-output controls verify these installed UI variants independently.
  // In particular, es-MX prints #N¡NUM! and fr-CA keeps #GETTING_DATA.
  // Do not infer another regional resource pack from the language alone.
  match (locale.id.to_string().as_str(), error) {
    ("de-DE", "#VALUE!") => "#WERT!",
    ("de-DE", "#REF!") => "#BEZUG!",
    ("de-DE", "#NUM!") => "#ZAHL!",
    ("de-DE", "#N/A") => "#NV",
    ("de-DE", "#GETTING_DATA") => "#DATEN_ABRUFEN",
    ("es-MX", "#NULL!") => "#NULO!",
    ("es-MX", "#VALUE!") => "#VALOR!",
    ("es-MX", "#NAME?") => "#NOMBRE?",
    ("es-MX", "#NUM!") => "#N¡NUM!",
    ("es-MX", "#N/A") => "#N/D",
    ("es-MX", "#GETTING_DATA") => "#OBTENIENDO_DATOS",
    ("fr-CA", "#NULL!") => "#NUL!",
    ("fr-CA", "#VALUE!") => "#VALEUR!",
    ("fr-CA", "#NAME?") => "#NOM?",
    ("fr-CA", "#NUM!") => "#NOMBRE!",
    ("zh-CN" | "zh-TW", "#SPILL!") => "#溢出!",
    _ => error,
  }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum OfficeResourceLocale {
  #[default]
  English,
  SimplifiedChinese,
  TraditionalChinese,
}

impl OfficeResourceLocale {
  pub(crate) fn is_simplified_chinese(self) -> bool {
    self == Self::SimplifiedChinese
  }

  pub(crate) fn is_chinese(self) -> bool {
    matches!(self, Self::SimplifiedChinese | Self::TraditionalChinese)
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChartDisplayUnit {
  Hundreds,
  Thousands,
  TenThousands,
  HundredThousands,
  Millions,
  TenMillions,
  HundredMillions,
  Billions,
  Trillions,
}

pub(crate) fn office_chart_display_unit(
  ui_language: Option<&str>,
  unit: ChartDisplayUnit,
) -> &'static str {
  match (
    ui_string_overrides(ui_language).map(|strings| strings.language),
    unit,
  ) {
    // Current Office DisplayUnits.docx PDF, c:builtInUnit val="billions".
    (Some("de"), ChartDisplayUnit::Billions) => "Milliarden",
    _ => OfficeStringCatalog::for_ui_language(ui_language).chart_display_unit(unit),
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum ChartTrendlineKind {
  Linear,
  Logarithmic,
  Exponential,
  Power,
  Polynomial,
  MovingAverage,
}

pub(crate) fn office_chart_trendline_legend_title(
  ui_language: Option<&str>,
  kind: ChartTrendlineKind,
  series_name: &str,
) -> String {
  if matches!(
    (
      ui_string_overrides(ui_language).map(|strings| strings.language),
      kind,
    ),
    (Some("ja"), ChartTrendlineKind::Power)
  ) {
    // Current Japanese Word fixed output for bubblechart.docx. Microsoft also
    // names this Office trendline type `累乗近似曲線` in its Japanese UI docs.
    return format!("累乗 ({series_name})");
  }
  OfficeStringCatalog::for_ui_language(ui_language).chart_trendline_legend_title(kind, series_name)
}

/// Cross-crate resource needed by the PDF lowering layer.
///
/// This is public only because `ooxmlsdk-pdf` is a separate crate; callers
/// should select application locale through `LayoutOptions` or `PdfOptions`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OfficeMissingLinkedImageResource {
  pub text: &'static str,
  pub font_family: &'static str,
}

#[doc(hidden)]
pub fn office_missing_linked_image_resource(
  ui_language: Option<&str>,
) -> OfficeMissingLinkedImageResource {
  let strings = OfficeStringCatalog::for_ui_language(ui_language);
  OfficeMissingLinkedImageResource {
    text: strings.missing_linked_image_text,
    font_family: strings.missing_linked_image_font_family,
  }
}

/// Returns the application text painted by PowerPoint when it blocks an
/// external picture download. This differs from the generic broken-link text
/// used by the other Office applications.
///
/// This is public only because `ooxmlsdk-pdf` is a separate crate; callers
/// should select application locale through `LayoutOptions` or `PdfOptions`.
#[doc(hidden)]
pub fn office_powerpoint_blocked_linked_image_resource(
  ui_language: Option<&str>,
) -> OfficeMissingLinkedImageResource {
  if resolve_resource_locale(ui_language) == OfficeResourceLocale::SimplifiedChinese {
    return OfficeMissingLinkedImageResource {
      // Current zh-CN PowerPoint fixed output for Apache POI 56812.pptx.
      text: "为了帮助保护您的隐私，PowerPoint 已阻止自动下载此图片。",
      font_family: "SimSun",
    };
  }
  if ui_language
    .and_then(canonical_locale)
    .is_some_and(|locale| locale.id.language.as_str() == "fr")
  {
    return OfficeMissingLinkedImageResource {
      text: "Afin de vous aider à protéger votre confidentialité, PowerPoint a bloqué le téléchargement automatique de cette image.",
      font_family: "Arial",
    };
  }
  office_missing_linked_image_resource(ui_language)
}

pub(crate) fn drawingml_missing_picture_message(
  ui_language: Option<&str>,
  missing_part_id: Option<&str>,
) -> (Cow<'static, str>, &'static str) {
  if resolve_resource_locale(ui_language).is_simplified_chinese() {
    let text = missing_part_id.map_or(Cow::Borrowed("无法显示该图片。"), |id| {
      Cow::Owned(format!("文件中找不到关系 ID 为 {id} 的图像部件。"))
    });
    return (text, "SimSun");
  }
  if ui_language
    .and_then(canonical_locale)
    .is_some_and(|locale| locale.id.language.as_str() == "fr")
  {
    let text = missing_part_id.map_or(
      Cow::Borrowed("Nous ne pouvons pas afficher l’image."),
      |id| {
        Cow::Owned(format!(
          "La partie de l'image avec l'ID de relation {id} n'a pas été trouvé dans le fichier."
        ))
      },
    );
    return (text, "Arial");
  }
  let text = missing_part_id.map_or(Cow::Borrowed("The picture can't be displayed."), |id| {
    Cow::Owned(format!(
      "The image part with relationship ID {id} was not found in the file."
    ))
  });
  (text, "Arial")
}

pub(crate) fn drawingml_theme_script(value: &str) -> Option<Arc<str>> {
  let locale = maximized_locale(value)?;
  // Office's theme vocabulary is mostly ISO 15924, but its documented LCID
  // mapping has three language-specific keys that differ from CLDR's likely
  // script: Korean `Hang` instead of aggregate `Kore`, Vietnamese `Viet`
  // instead of `Latn`, and Uyghur `Uigh` instead of `Arab`.
  match locale.id.language.as_str() {
    "ko" => Some(Arc::from("Hang")),
    "vi" => Some(Arc::from("Viet")),
    "ug" => Some(Arc::from("Uigh")),
    _ => locale.id.script.map(|script| Arc::from(script.as_str())),
  }
}

pub(crate) fn locale_is_right_to_left(value: &str) -> bool {
  canonical_locale(value)
    .is_some_and(|locale| LocaleDirectionality::new_extended().is_right_to_left(&locale.id))
}

fn maximized_locale(value: &str) -> Option<Locale> {
  let mut locale = canonical_locale(value)?;
  LocaleExpander::new_extended().maximize(&mut locale.id);
  Some(locale)
}

/// Compile-time-complete Office application string pack.
///
/// These are application-generated resources, never replacements for
/// explicit OOXML text or captions. Adding a locale requires initializing
/// every field, which keeps missing keys visible during review.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OfficeStringCatalog {
  resource_locale: OfficeResourceLocale,
  chart_title: &'static str,
  chart_axis_title: &'static str,
  chart_series: &'static str,
  chart_row: &'static str,
  chart_column: &'static str,
  chart_trendlines: [&'static str; 6],
  waterfall_increase: &'static str,
  waterfall_decrease: &'static str,
  waterfall_total: &'static str,
  chart_display_units: [&'static str; 9],
  // LibreOffice Calc's DataPilot resources are the owner for the explicit
  // compatibility refresh path. Keep these separate from cached OOXML text;
  // the latter is never translated by this catalog.
  pivot_total: &'static str,
  pivot_result: &'static str,
  pivot_data: &'static str,
  pivot_row_labels: &'static str,
  pivot_column_labels: &'static str,
  pivot_empty: &'static str,
  pivot_all: &'static str,
  pivot_multiple: &'static str,
  field_undefined_bookmark: &'static str,
  field_reference_source_not_found: &'static str,
  field_bookmark_name_not_specified: &'static str,
  field_empty_table_of_contents: &'static str,
  field_empty_index: &'static str,
  field_above: &'static str,
  field_below: &'static str,
  missing_linked_image_text: &'static str,
  missing_linked_image_font_family: &'static str,
}

impl OfficeStringCatalog {
  pub(crate) fn for_ui_language(ui_language: Option<&str>) -> &'static Self {
    Self::for_resource_locale(resolve_resource_locale(ui_language))
  }

  pub(crate) fn for_resource_locale(locale: OfficeResourceLocale) -> &'static Self {
    match locale {
      OfficeResourceLocale::English => &OFFICE_STRINGS_EN,
      OfficeResourceLocale::SimplifiedChinese => &OFFICE_STRINGS_ZH_HANS,
      OfficeResourceLocale::TraditionalChinese => &OFFICE_STRINGS_ZH_HANT,
    }
  }

  pub(crate) fn resource_locale(self) -> OfficeResourceLocale {
    self.resource_locale
  }

  pub(crate) fn chart_title(self) -> &'static str {
    self.chart_title
  }

  pub(crate) fn chart_axis_title(self) -> &'static str {
    self.chart_axis_title
  }

  pub(crate) fn chart_series_title(self, index: usize) -> String {
    format!("{} {index}", self.chart_series)
  }

  pub(crate) fn chart_row_title(self, index: usize) -> String {
    format!("{} {index}", self.chart_row)
  }

  pub(crate) fn chart_column_title(self, index: usize) -> String {
    format!("{} {index}", self.chart_column)
  }

  pub(crate) fn chart_trendline_legend_title(
    self,
    kind: ChartTrendlineKind,
    series_name: &str,
  ) -> String {
    let type_name = self.chart_trendlines[kind as usize];
    match self.resource_locale {
      OfficeResourceLocale::English => format!("{type_name} ({series_name})"),
      OfficeResourceLocale::SimplifiedChinese | OfficeResourceLocale::TraditionalChinese => {
        format!("{type_name}({series_name})")
      }
    }
  }

  pub(crate) fn waterfall_legend(self) -> [&'static str; 3] {
    [
      self.waterfall_increase,
      self.waterfall_decrease,
      self.waterfall_total,
    ]
  }

  pub(crate) fn chart_display_unit(self, unit: ChartDisplayUnit) -> &'static str {
    self.chart_display_units[unit as usize]
  }

  pub(crate) fn pivot_total(self) -> &'static str {
    self.pivot_total
  }

  pub(crate) fn pivot_result(self) -> &'static str {
    self.pivot_result
  }

  pub(crate) fn pivot_data(self) -> &'static str {
    self.pivot_data
  }

  pub(crate) fn pivot_row_labels(self) -> &'static str {
    self.pivot_row_labels
  }

  pub(crate) fn pivot_column_labels(self) -> &'static str {
    self.pivot_column_labels
  }

  pub(crate) fn pivot_empty(self) -> &'static str {
    self.pivot_empty
  }

  pub(crate) fn excel_pivot_blank(self) -> &'static str {
    if self.resource_locale.is_chinese() {
      "(空白)"
    } else {
      "(blank)"
    }
  }

  pub(crate) fn excel_repaired_pivot_grand_total(self) -> Option<&'static str> {
    self
      .resource_locale
      .is_simplified_chinese()
      .then_some("总计")
  }

  pub(crate) fn pivot_all(self) -> &'static str {
    self.pivot_all
  }

  pub(crate) fn pivot_multiple(self) -> &'static str {
    self.pivot_multiple
  }

  pub(crate) fn field_undefined_bookmark(self) -> &'static str {
    self.field_undefined_bookmark
  }

  pub(crate) fn field_reference_source_not_found(self) -> &'static str {
    self.field_reference_source_not_found
  }

  pub(crate) fn field_bookmark_name_not_specified(self) -> &'static str {
    self.field_bookmark_name_not_specified
  }

  pub(crate) fn field_empty_table_of_contents(self) -> &'static str {
    self.field_empty_table_of_contents
  }

  pub(crate) fn field_empty_index(self) -> &'static str {
    self.field_empty_index
  }

  pub(crate) fn field_above(self) -> &'static str {
    self.field_above
  }

  pub(crate) fn field_below(self) -> &'static str {
    self.field_below
  }

  pub(crate) fn field_missing_style(self, style_name: &str) -> String {
    match self.resource_locale {
      OfficeResourceLocale::English => format!(
        "Error! Use the Home tab to apply {style_name} to the text that you want to appear here."
      ),
      OfficeResourceLocale::SimplifiedChinese => {
        format!("错误!使用“开始”选项卡将 {style_name} 应用于要在此处显示的文字。")
      }
      OfficeResourceLocale::TraditionalChinese => {
        format!("錯誤!請使用 [常用] 索引標籤將 {style_name} 套用到您想要在此顯示的文字。")
      }
    }
  }

  pub(crate) fn field_on_page(self, page_number: &str) -> String {
    match self.resource_locale {
      OfficeResourceLocale::English => format!("on page {page_number}"),
      OfficeResourceLocale::SimplifiedChinese => format!("第 {page_number} 页"),
      OfficeResourceLocale::TraditionalChinese => format!("第 {page_number} 頁"),
    }
  }
}

const OFFICE_STRINGS_EN: OfficeStringCatalog = OfficeStringCatalog {
  resource_locale: OfficeResourceLocale::English,
  chart_title: "Chart Title",
  chart_axis_title: "Axis Title",
  chart_series: "Series",
  chart_row: "Row",
  chart_column: "Column",
  chart_trendlines: [
    "Linear",
    "Logarithmic",
    "Exponential",
    "Power",
    "Polynomial",
    "Moving Average",
  ],
  waterfall_increase: "Increase",
  waterfall_decrease: "Decrease",
  waterfall_total: "Total",
  chart_display_units: [
    "Hundreds",
    "Thousands",
    "Ten Thousands",
    "Hundred Thousands",
    "Millions",
    "Ten Millions",
    "Hundred Millions",
    "Billions",
    "Trillions",
  ],
  pivot_total: "Total",
  pivot_result: "Result",
  pivot_data: "Data",
  pivot_row_labels: "Row Labels",
  pivot_column_labels: "Column Labels",
  pivot_empty: "(empty)",
  pivot_all: "- all -",
  pivot_multiple: "- multiple -",
  field_undefined_bookmark: "Error! Bookmark not defined.",
  field_reference_source_not_found: "Error! Reference source not found.",
  field_bookmark_name_not_specified: "Error! No bookmark name given.",
  field_empty_table_of_contents: "No table of contents entries found.",
  field_empty_index: "No index entries found.",
  field_above: "above",
  field_below: "below",
  missing_linked_image_text: "The linked image cannot be displayed. The file may have been moved, renamed, or deleted. Verify that the link points to the correct file and location.",
  missing_linked_image_font_family: "Arial",
};

const OFFICE_STRINGS_ZH_HANS: OfficeStringCatalog = OfficeStringCatalog {
  resource_locale: OfficeResourceLocale::SimplifiedChinese,
  chart_title: "图表标题",
  chart_axis_title: "坐标轴标题",
  chart_series: "系列",
  chart_row: "行",
  chart_column: "列",
  chart_trendlines: ["线性", "对数", "指数", "乘幂", "多项式", "移动平均"],
  waterfall_increase: "增加",
  waterfall_decrease: "减少",
  waterfall_total: "汇总",
  chart_display_units: [
    "百", "千", "万", "十万", "百万", "千万", "亿", "十亿", "万亿",
  ],
  pivot_total: "合计",
  pivot_result: "结果",
  pivot_data: "数据",
  pivot_row_labels: "行标签",
  pivot_column_labels: "列标签",
  pivot_empty: "(空白)",
  pivot_all: "- 全部 -",
  pivot_multiple: "- 多选 -",
  field_undefined_bookmark: "错误!未定义书签。",
  field_reference_source_not_found: "错误!未找到引用源。",
  field_bookmark_name_not_specified: "错误!未指定书签。",
  field_empty_table_of_contents: "错误!未找到目录项。",
  field_empty_index: "未找到索引项。",
  field_above: "上方",
  field_below: "下方",
  missing_linked_image_text: "无法显示链接的图像。该文件可能已被移动、重命名或删除。请验证该链接是否指向正确的文件和位置。",
  missing_linked_image_font_family: "SimSun",
};

const OFFICE_STRINGS_ZH_HANT: OfficeStringCatalog = OfficeStringCatalog {
  resource_locale: OfficeResourceLocale::TraditionalChinese,
  chart_title: "圖表標題",
  chart_axis_title: "座標軸標題",
  chart_series: "數列",
  chart_row: "列",
  chart_column: "欄",
  chart_trendlines: ["線性", "對數", "指數", "乘冪", "多項式", "移動平均"],
  waterfall_increase: "增加",
  waterfall_decrease: "減少",
  waterfall_total: "合計",
  // The retained fixed-output evidence establishes only the existing Chinese
  // display-unit spellings. Keep those exact resources until a Traditional
  // Chinese Office sample establishes a distinct pack.
  chart_display_units: OFFICE_STRINGS_ZH_HANS.chart_display_units,
  pivot_total: "總計",
  pivot_result: "結果",
  pivot_data: "資料",
  pivot_row_labels: "列標籤",
  pivot_column_labels: "欄標籤",
  pivot_empty: "(空缺)",
  pivot_all: "- 全部 -",
  pivot_multiple: "- 多項 -",
  field_undefined_bookmark: "錯誤！ 書籤未定義。",
  field_reference_source_not_found: "錯誤! 找不到參照來源。",
  field_bookmark_name_not_specified: "錯誤! 未提供書籤名稱。",
  field_empty_table_of_contents: "錯誤! 找不到目錄項目。",
  field_empty_index: "找不到索引項目。",
  field_above: "上面",
  field_below: "下面",
  // No Traditional Chinese Office fixed-output sample establishes this
  // resource yet. Fall back to the complete English resource instead of
  // inventing a translation.
  missing_linked_image_text: OFFICE_STRINGS_EN.missing_linked_image_text,
  missing_linked_image_font_family: OFFICE_STRINGS_EN.missing_linked_image_font_family,
};

fn canonical_locale_tag(value: Option<&str>) -> Option<Arc<str>> {
  canonical_locale(value?).map(|locale| Arc::from(locale.to_string()))
}

pub(crate) fn canonical_locale(value: &str) -> Option<Locale> {
  let value = value.trim();
  if value.is_empty() {
    return None;
  }
  let normalized = value.replace('_', "-");
  let mut locale = normalized.parse::<Locale>().ok()?;
  LocaleCanonicalizer::new_extended().canonicalize(&mut locale);
  Some(locale)
}

/// Canonical BCP 47 document language shared with the PDF lowering crate.
///
/// This is public only because `ooxmlsdk-pdf` is a separate crate. Office
/// resource selection remains internal to the layout layer.
#[doc(hidden)]
pub fn canonical_office_locale_tag(value: Option<&str>) -> Option<String> {
  canonical_locale_tag(value).map(|locale| locale.to_string())
}

fn resolve_resource_locale(ui_language: Option<&str>) -> OfficeResourceLocale {
  let Some(locale) =
    canonical_locale_tag(ui_language).and_then(|language| language.parse::<Locale>().ok())
  else {
    return OfficeResourceLocale::English;
  };
  let fallbacker = LocaleFallbacker::new();
  let mut fallback = fallbacker
    .for_config(Default::default())
    .fallback_for(DataLocale::from(locale));
  loop {
    let locale = fallback.get();
    match locale.language.as_str() {
      "en" => return OfficeResourceLocale::English,
      "zh" => {
        if let Some(script) = locale.script {
          match script.as_str() {
            "Hant" => return OfficeResourceLocale::TraditionalChinese,
            "Hans" => return OfficeResourceLocale::SimplifiedChinese,
            _ => {}
          }
        } else {
          if locale
            .region
            .is_some_and(|region| matches!(region.as_str(), "TW" | "HK" | "MO"))
          {
            return OfficeResourceLocale::TraditionalChinese;
          }
          if locale
            .region
            .is_some_and(|region| matches!(region.as_str(), "CN" | "SG"))
            || locale.region.is_none()
          {
            return OfficeResourceLocale::SimplifiedChinese;
          }
        }
      }
      "und" => return OfficeResourceLocale::English,
      _ => {}
    }
    fallback.step();
  }
}

#[cfg(test)]
mod number_separator_tests {
  use super::*;

  #[test]
  fn decimal_tab_symbols_follow_format_locale_independently_of_text_and_ui() {
    for (format, decimal, grouping) in [
      ("zh-CN", '.', ','),
      ("en-US", '.', ','),
      ("fr-FR", ',', '\u{202f}'),
      ("de-DE", ',', '.'),
      ("ar-EG", '\u{066b}', '\u{066c}'),
    ] {
      let context = OfficeLocaleContext::new(Some("ja-JP"), Some(format), Some("fr-FR"));
      assert_eq!(
        context.number_separators(),
        OfficeNumberSeparators { decimal, grouping },
        "{format}",
      );
    }
    assert_eq!(
      OfficeLocaleContext::default().number_separators(),
      OfficeNumberSeparators::default()
    );
  }
}

#[cfg(test)]
mod excel_auxiliary_line_break_tests {
  use super::*;

  #[test]
  fn excel_auxiliary_break_font_follows_the_authoring_language() {
    for ui in ["zh-CN", "ja-JP", "en-US", "de-DE", "ko-KR", "zh-TW"] {
      let chinese = OfficeLocaleContext::new(Some(ui), Some("en-US"), Some("zh-CN"));
      assert_eq!(chinese.excel_auxiliary_line_break_font(), Some("SimSun"));
      let english = OfficeLocaleContext::new(Some(ui), Some("zh-CN"), Some("en-US"));
      assert_eq!(english.excel_auxiliary_line_break_font(), None);
    }
    assert_eq!(
      OfficeLocaleContext::default().excel_auxiliary_line_break_font(),
      None
    );
  }
}
