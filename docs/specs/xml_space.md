# XML whitespace in Office documents

**Assessment, 2026-12-24.** Keep the typed model selective. Word needs a
document default and a local override. Excel needs inheritance along specific
paths in each XML part. PowerPoint preserved run boundaries without a flag.
Adding a field to every struct would still miss text stored as a bare string.

This study measures import and PDF output. It proposes no change to the public
API, the reader or the acceptance criteria. Visio is outside the experiment.

## What the attribute means

[XML 1.0 §2.10](https://www.w3.org/TR/xml/#sec-white-space) distinguishes the
characters passed to the application from the application's treatment of
whitespace. In XML, an omitted declaration inherits the surrounding intent.
An explicit `default` restores application-defined behavior. It does not
instruct a generic reader to trim text. `preserve` requests preservation.
The declaration applies to element content. It does not preserve original
entity spellings or control whitespace in attribute values.

Three questions have different answers.

- **Validity.** The vocabulary decides where a conforming producer can put
  the attribute. For example, [WML](../../schemas/OfficeOpenXML-XMLSchema-Transitional/wml.xsd)
  declares it on `CT_Text`. [DrawingML](../../schemas/OfficeOpenXML-XMLSchema-Transitional/dml-main.xsd)
  declares the text of `CT_RegularTextRun` as `xsd:string`.
- **Round trip.** An editor may need to retain a declaration even when it makes
  no visible difference. Moving an inherited flag onto each leaf loses where
  the author set it and changes the behavior of later edits.
- **Rendering.** Office applications interpret the same XML differently.
  The experiments deliberately include attributes outside the XSD. Acceptance
  by Office does not establish schema validity.

## Results from constructed documents

Tested 56 synthetic files (17 DOCX, 33 XLSX, 6 PPTX) with desktop Office
16.0.20625.20232, LibreOffice 26.2.6.3 and the retained SDK PDF build
`0fe06038`. Each engine exported its own PDFs. Office COM supplied the
imported strings independently of PDF extraction. These were controlled
experiments outside the configured golden set.

For each path below, independently omit the attribute, set `preserve` or set
`default` at **every** listed level. The output is either `A M Z` or `AMZ`
for a middle run containing ` M `. The last row uses a single string value
` M ` or `M`. A mismatch counts a distinct input combination whose handling
of the edge spaces differed from Office. One file contains many combinations.

| Path, outermost first | Combinations | Office kept spaces | SDK mismatches | LO mismatches |
| --- | ---: | ---: | ---: | ---: |
| Word `document / body / p / r / t` | 243 | 108 | 27 | 39 |
| Excel `sst / si / r / t` | 81 | 40 | 13 | 41 |
| Excel `worksheet / sheetData / row / c / is / r / t` | 2,187 | 1,093 | 364 | 1,094 |
| Excel `worksheet / sheetData / row / c / v`, `c@t="str"` | 243 | 121 | 122 | 122 |
| **Total** | **2,754** | **1,362** | **526** | **1,296** |

The rules below matched all 2,754 Office COM results and PDF observations.
The inputs deliberately overrepresent unusual declarations. The totals do
not estimate prevalence in documents or predict the golden pixel threshold.

### Word

For the tested `w:t` text, use the local declaration when present. Otherwise
use `w:document`, falling back to the application default. Word ignored the
intervening `w:body`, `w:p` and `w:r` declarations. A separate table probe
also found no effect from `w:tbl`. Default processing removed edge spaces
and kept internal spaces. A space-only run disappeared in default mode.

| Document | Paragraph or run | Text | Word | SDK PDF |
| --- | --- | --- | --- | --- |
| absent | preserve | absent | `AMZ` | `AMZ` |
| preserve | default | absent | `A M Z` | `A M Z` |
| preserve | absent | default | `AMZ` | `A M Z` |

The last row explains all 27 Word differences. In
[DOCX layout](../../crates/ooxmlsdk-layout/src/docx.rs), `word_text_value`
and `append_word_text` combine two booleans with OR. That loses the
distinction between an omitted local value and an explicit reset.

- In a separate three-part document, `w:document` also set the default for
  text in the referenced header and footer. Setting `w:hdr` or `w:ftr`
  alone had no effect. Local `w:t` overrides still worked. The SDK PDF
  missed the document default in those parts. This is Word behavior across
  parts, beyond XML inheritance.
- Locked `QUOTE` fields exposed the same root and leaf rule in
  `Field.Code.Text` for `w:instrText`. The cached result was held constant.
- In the math probe Word kept spaces in `m:t` even with `default`. This matches
  [MS-OI29500](https://learn.microsoft.com/en-us/openspecs/office_standards/ms-oi29500/)
  §2.1.1710 on ISO 29500-1 §22.1.2.116. Keep math separate from ordinary runs.

### Excel

The nearest explicit declaration won at every level tested in the table.
A closer `default` cancelled an inherited `preserve`. Without a declaration,
Excel removed edge XML whitespace. In separate tests, `workbook` did not
propagate to the worksheet or shared strings. A cell referencing a shared
string uses the text in the SST part, regardless of the cell's own mode.
Microsoft documents an Excel extension for
[spreadsheet text](https://learn.microsoft.com/en-us/openspecs/office_standards/ms-oi29500/82ad64a7-401b-4f34-9319-3600b16b2791)
and [cell values](https://learn.microsoft.com/en-us/openspecs/office_standards/ms-oi29500/b9d01770-b85b-4fb2-a387-f5811719a1af).

- [Text decoding](../../crates/ooxmlsdk-layout/src/xlsx/text.rs) currently
  tests only the leaf. [Cell import](../../crates/ooxmlsdk-layout/src/xlsx/worksheet.rs)
  kept both edges on every tested string-valued `v`. These probes used
  `t="str"` with no formula. They say nothing about numeric values, shared
  string indices or formula recalculation.
- A literal space and `&#32;` had the same default behavior. Excel preserved
  the space encoded as `_x0020_` and the nonbreaking space U+00A0. Preserve
  the order of XML decoding, edge handling and Excel escape decoding.
- In the [header and footer](../../crates/ooxmlsdk-layout/src/xlsx/page_settings.rs)
  experiment, the centered header ended in five spaces and the centered
  footer in a newline. Setting `preserve` on `worksheet`, `headerFooter`
  or the individual leaves moved the header left by about 8.2 pt and the
  footer up by 12.4 pt in Excel's PDF. A container reset cancelled the
  worksheet setting. Only leaf declarations affected the SDK output.

### PowerPoint

Three slides varied `p:sld` and `p:txBody` with combinations of `a:p`,
`a:r` and `a:t` inside. Three more varied only `a:t` on centered paragraphs
with leading, trailing, internal and whitespace-only text, tabs and line
breaks. Each group produced pixel-identical pages **within each engine**.
The engines were not compared for pixel equality with one another. PowerPoint
kept the three spaces on both sides of the middle run without a declaration.
The experiment covers slide text boxes. Charts, SmartArt and other hosts
of DrawingML need independent evidence.

## Reproducing the comparison

1. Use the three states above in the listed order. In nine Word files, fix
   `document` and `body` per file. Enumerate `p`, `r`, `t` in 27 paragraphs.
   Use separate runs for a two-digit row number followed by A, the padded M,
   and Z. Only the middle run and its leaf get run-specific settings.
2. In nine Excel files, fix `worksheet` and `sheetData` per file. Enumerate
   `row`, `c`, `is` in 27 rows. Use columns A–I for the nine middle
   `r` and `t` combinations. Column J references 27 SST entries varying
   `si`, `r`, `t`. Cycle the SST root through all three states. Columns K–M
   vary `v` on string cells. Count each distinct path once and check repeated
   observations for consistency.
3. Read Word ranges and Excel `Value2` before direct PDF export. Compare
   the Word markers after removing the row number. For Excel, calibrate
   each renderer and column with literal `AMZ` and `A M Z`, or `M` and
   ` M ` under explicit preservation. Measure A-to-Z advance or the M
   origin in the PDF. Classify by the closer control. All observations
   were within 0.55 pt of a control. A PDF extractor can omit leading spaces.
4. For PowerPoint, compare imported text and rasterize each group's pages
   with PyMuPDF at 72 dpi. Compare pixels, excluding PDF metadata.

The matrix uses **18 files** plus one Excel calibration file. The other
37 files isolate individual scopes, character encodings and layout effects.

The corpus alone did not exercise reset precedence. Of 5,478 package
fixtures scanned, 5,401 opened as ZIPs and completed the scan. The scan
skipped 77 unreadable packages and encountered 28 XML parse errors. The
parsed content included no nested declarations. None of the 980 readable
presentation packages used the attribute in a scanned XML part.

## Other implementations

- LibreOffice Writer used nearest-ancestor inheritance in the Word grid.
  Its [importer](https://github.com/LibreOffice/core/blob/6c78dc0187a590accf1b70e3a8e30b1bfc12be74/sw/source/writerfilter/ooxml/OOXMLFastContextHandler.cxx#L962-L971)
  searches parents for the first declaration. Calc kept the edge spaces
  in every tested spreadsheet grid cell. Its [rich string importer](https://github.com/LibreOffice/core/blob/6c78dc0187a590accf1b70e3a8e30b1bfc12be74/sc/source/filter/oox/richstringcontext.cxx)
  reads attributes on text elements.
- Apache POI was reviewed in source only. [XWPF](https://github.com/apache/poi/blob/a621a6d00469a75ebd3d4bf25567c5422f2ae93f/poi-ooxml/src/main/java/org/apache/poi/xwpf/usermodel/XWPFRun.java#L211-L225)
  and [XSSF](https://github.com/apache/poi/blob/a621a6d00469a75ebd3d4bf25567c5422f2ae93f/poi-ooxml/src/main/java/org/apache/poi/xssf/usermodel/XSSFRichTextString.java#L484-L500)
  add a leaf declaration when writing significant edge whitespace.
  [XSLF](https://github.com/apache/poi/blob/a621a6d00469a75ebd3d4bf25567c5422f2ae93f/poi-ooxml/src/main/java/org/apache/poi/xslf/usermodel/XSLFTextRun.java#L83-L98)
  gets and sets the run text directly. These are useful authoring examples.

## Cost of static fields

At SDK revision `448aa028`, 13 named structures already store the
attribute. Tuple wrappers reuse those fields. Two disposable models added
an optional `SpaceProcessingModeValues` field to selected structs. The
eight-type model targets `Worksheet`, `SheetData`, `Row`, `Cell`,
`InlineString`, `SharedStringItem`, `Run` and `HeaderFooter` in SpreadsheetML.
`SharedStringTable` already has the field.

| Measurement | Current | Eight Excel types | All eligible structs |
| --- | ---: | ---: | ---: |
| New fields | 0 | 8 | 3,784 |
| Types growing in memory | 0 | 6 | 3,451 |
| Struct `SdkType` expansion tokens | 3,346,302 | 3,346,871 | 3,605,400 |
| Core metadata, bytes | 72,443,114 | 72,448,103 | 73,923,819 |
| `x:Cell`, bytes | 264 | 264 | 272 |
| `x:Row`, bytes | 160 | 160 | 168 |
| `x:Run`, bytes | 32 | 40 | 48 |
| `x:SharedStringItem`, bytes | 112 | 120 | 120 |
| `w:Run`, bytes | 104 | 104 | 112 |
| `a:Run`, bytes | 32 | 32 | 40 |

Measurements used rustc 1.100.1 on x86-64 Linux with the default features.
The baseline layout model matched `size_of` for all 5,118 schema structs
and enums. Counts include growth propagated through enclosing types. One
million materialized cells would cost about 7.6 MiB more for cell storage
alone in the broad model. Allocation contents and parse throughput were
not measured.

The token counts use the [current derive expansion](../../crates/ooxmlsdk-derive/src/sdk_type.rs) for schema structs,
counting both group delimiters and excluding built-in derives. The broad
model added 7.74% to that count and 2.04% to core metadata. Non-incremental
`rustc --emit=metadata` took 32.0–32.1 s for the baseline, 32.7 s for the
eight-type model and 35.0 s for the broad model. Each variant ran once.
These timings cover type checking and metadata emission only.

The broad model first failed at six complete OPC struct literals. The
measurement supplied `None` at those sites in a disposable copy.
Either design can break downstream complete literals.

**Coverage limit.** The broad model covers named structs with an SDK XML
name. It leaves simple text children untouched. For example, `a:t` is a
string field in [DrawingML](../../crates/ooxmlsdk/src/schemas/schemas_openxmlformats_org_drawingml_2006_main.rs).
Preserving arbitrary declarations there would need wrappers or separate
storage for the original attributes. This cost is outside both estimates.

## Recommendation

Keep decoded characters intact in the shared reader. For Office PDF fidelity,
first use explicit leaf precedence and the document default in Word. Then
evaluate the eight Excel containers with a local mode passed down each
part's text paths. Keep typed storage of the declaration separate from
the effective mode. If the goal expands to lossless preservation on arbitrary
elements, assess that as a separate round-trip feature. The slide text tests
give no rendering reason to change the public type of `a:t`.
