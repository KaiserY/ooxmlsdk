# OOXML SDK for Rust

[![crates.io](https://img.shields.io/crates/v/ooxmlsdk.svg)](https://crates.io/crates/ooxmlsdk)
[![docs.rs](https://docs.rs/ooxmlsdk/badge.svg)](https://docs.rs/ooxmlsdk)

`ooxmlsdk` is a pure-Rust library for reading, editing, writing, and
round-tripping Office Open XML documents such as `.docx`, `.xlsx`, and `.pptx`.
It provides generated schema types, XML serializers, and strongly typed package
parts modeled after the .NET [Open XML SDK](https://github.com/dotnet/Open-XML-SDK).

## OOXML editing

```bash
cargo add ooxmlsdk
```

```rust,no_run
use ooxmlsdk::parts::wordprocessing_document::WordprocessingDocument;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let document = WordprocessingDocument::new_from_file("input.docx")?;
    document.save_as_file("output.docx")?;
    Ok(())
}
```

Use `SpreadsheetDocument` and `PresentationDocument` for `.xlsx` and `.pptx`.
Typed accessors such as `main_document_part`, `workbook_part`, and
`presentation_part` expose well-known package parts and their generated root
elements.

## Office to PDF

[`ooxmlsdk-pdf`](./crates/ooxmlsdk-pdf/README.md) starts at 0.1.0 and
requires Rust 1.96. It converts DOCX, XLSX, PPTX, DOC, XLS and PPT files to PDF.
The binary formats use [`olecfsdk`](https://crates.io/crates/olecfsdk) directly.
Install the fonts used by the source documents for reproducible layout.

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

See the [PDF release notes](./CHANGELOG.md#ooxmlsdk-pdf) for the companion
crates and the [SDK release notes](./CHANGELOG.md#ooxmlsdk) for core changes.

## Visio

The experimental workspace crate
[`ooxmlsdk-visio`](./crates/ooxmlsdk-visio/) provides package authoring, shape
lookup, and stored ShapeSheet values using the core SDK's types. Real VSDX/VSDM
import still has schema compatibility gaps, so its publication is deferred.
See its [usage guide](./crates/ooxmlsdk-visio/README.md) for the current scope.

## Core SDK features

- `parts` (default) includes ZIP, Flat OPC and markup compatibility (MCE).
- `validators` adds schema and package validation APIs.

Generated schema and XML APIs remain available with `--no-default-features`.
The core SDK and derive crates require Rust 1.89. The workspace uses Rust 2024.

## API and compatibility

Office 2007 is the baseline. Checked-in metadata also covers later OOXML
namespaces and package parts from Office 2010 through newer Microsoft 365-era
extensions tracked by Open XML SDK.

Generated names stay traceable to their schemas while using Rust collections,
enums, options, and unit wrappers. Schema-defined extension and wildcard
content is preserved, and known extension children are typed where metadata is
available.

Package metadata is read eagerly, while Part payloads and typed roots are lazy.
Saving serializes loaded roots and reuses original compressed data for unloaded
payloads. Relationship-aware traversal can retain both the typed Part and its
relationship id. Use `parts::graph` to inspect part types and edit relationships
through `PartRef` values.

Set `OpenSettings::markup_compatibility_process_settings` when opening a
package. The default `NoProcess` preserves modeled `mc:AlternateContent`.
`ProcessLoadedPartsOnly` selects compatible content as typed parts load.
`ProcessAllParts` also loads untouched typed parts before ZIP or Flat OPC save.
Use `PackageOpenMode::Eager` to surface load errors at open time.
To select a different version, reopen the original package. Standalone XML
reads retain their default behavior.

## Documentation and specifications

- [Rust API documentation](https://docs.rs/ooxmlsdk)
- [Guides and examples](https://github.com/KaiserY/ooxmlsdk-doc)
- [Microsoft Open XML documentation](https://learn.microsoft.com/en-us/office/open-xml/open-xml-sdk)
- [Schema and particle model](./docs/specs/particle.md)
- [Release notes](./CHANGELOG.md)

Generator metadata under `data/` comes from Open XML SDK. Checked-in overrides
under `sdk_data/schema_extensions/` and the Open Packaging Conventions schemas
also supply generation inputs. The generator in
[`ooxmlsdk-build`](./crates/ooxmlsdk-build/) regenerates the intermediate JSON
cache and runtime Rust code from those inputs.

## Round-trip coverage

Corpus-scale validation lives in
[ooxmlsdk-test-suite](https://github.com/KaiserY/ooxmlsdk-test-suite). Manifest
exceptions remain executable open-only or invalid-package expectations rather
than skipped files.

| Corpus | Files | Round-trip candidates | Open-only | Invalid | Result |
| --- | ---: | ---: | ---: | ---: | --- |
| Apache POI | 682 | 612 | 6 | 64 | 682 passed / 0 failed |
| LibreOffice | 3388 | 3355 | 7 | 26 | 3388 passed / 0 failed |
| Open-XML-SDK | 886 | 880 | 3 | 3 | 886 passed / 0 failed |
| Pandoc | 235 | 235 | 0 | 0 | 235 passed / 0 failed |
| ClosedXML | 286 | 284 | 0 | 2 | 286 passed / 0 failed |
| **Total** | **5477** | **5366** | **16** | **95** | **5477 passed / 0 failed** |

Last full run: 2026-12-10. Per-corpus commands, classifications, and run history
are maintained in the test-suite documentation.

## Status

- There is no `serde` integration.
- Validator coverage is narrower than the core read/write path.
- Unknown-element DOM editing and MCE validator behavior are not yet exposed.
- Some schema particles are represented as generated choice enums.

The project is pre-1.0, so generated APIs can still change between releases.

## License

MIT OR Apache-2.0
