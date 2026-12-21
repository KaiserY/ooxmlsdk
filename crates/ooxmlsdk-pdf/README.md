# ooxmlsdk-pdf

Convert Word, Excel and PowerPoint files to PDF in Rust. Requires Rust 1.96.
Conversion runs locally without an Office installation.

```sh
cargo add ooxmlsdk-pdf
```

```rust,no_run
use ooxmlsdk_pdf::{PdfOptions, convert_docx};
use std::fs::{self, File};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pdf = convert_docx(File::open("input.docx")?, PdfOptions::default())?;
    fs::write("output.pdf", pdf)?;
    Ok(())
}
```

| Input | Reader | Opened document |
| --- | --- | --- |
| DOCX | `convert_docx` | `convert_wordprocessing_document` |
| XLSX | `convert_xlsx` | `convert_spreadsheet_document` |
| PPTX | `convert_pptx` | `convert_presentation_document` |
| DOC | `convert_doc` | `convert_doc_file` |
| XLS | `convert_xls` | `convert_xls_file` |
| PPT | `convert_ppt` | `convert_ppt_file` |

OOXML readers require `Read + Seek`. Binary readers require `Read` and use
[olecfsdk](https://docs.rs/olecfsdk) directly. Both paths share the same
layout and rendering code.

From the workspace root, run the example with a file from either family.

```sh
cargo run -p ooxmlsdk-pdf --example office_to_pdf -- input.xls output.pdf
```

## Output and diagnostics

- Configure page ranges, images, metadata and tagging with `PdfOptions`.
  `resolve_pdf_options` reports the effective settings and any adjustments.
- Each reader has `_with_diagnostics` and `_with_font_audit` variants. The first
  includes text and glyph data. The second returns a bounded font report.
- Install the document fonts on the conversion host. Font substitution,
  field updates, locale and spreadsheet recalculation can affect output.
  Support for pre-97 files is limited.

## License

MIT OR Apache-2.0. The image size estimator adapted from zlib carries the
Zlib notice in `src/render/image/office_deflate_size.rs`. This software is
based in part on the work of the Independent JPEG Group.
The compact sRGB profile is distributed under CC0-1.0.
See [profile provenance](https://github.com/KaiserY/ooxmlsdk/blob/main/crates/ooxmlsdk-pdf/assets/icc/README.md).

[API](https://docs.rs/ooxmlsdk-pdf) · [Release notes](https://github.com/KaiserY/ooxmlsdk/blob/main/CHANGELOG.md#ooxmlsdk-pdf)
