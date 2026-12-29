# Visio package and parts

The [Visio declarations](../../schemas/extensions/visio.json) and
[Visio schemas](../../schemas/VisioXMLSchema/README.md) define the package
relationships and root elements. The [importer](../../crates/ooxmlsdk-build/README.md)
writes the merged part definitions to [data/parts](../../data/parts/).
The generated `VisioDocument` opens all six package kinds.

## Namespace

Drawing files use the following namespace on the document XML.

```text
http://schemas.microsoft.com/office/visio/2012/main
```

The published schema file uses `http://schemas.microsoft.com/office/visio/2011/1/core`.
The importer keeps the original XSD and assigns the 2012 URI to the merged schema.
The schema prefix in this crate is `visio`. Written parts declare the
namespace as the default and name their elements without a prefix, as drawing
files do.

## Six content types

One package type, `VisioDocument`, covers the family. The document part's
content type selects the kind. The part JSON records only the drawing type.
`VisioDocumentType` accepts all six, and the document part stays classified
as that part after the content type changes.

| Kind | Content type |
| --- | --- |
| Drawing | `application/vnd.ms-visio.drawing.main+xml` |
| MacroEnabledDrawing | `application/vnd.ms-visio.drawing.macroEnabled.main+xml` |
| Stencil | `application/vnd.ms-visio.stencil.main+xml` |
| MacroEnabledStencil | `application/vnd.ms-visio.stencil.macroEnabled.main+xml` |
| Template | `application/vnd.ms-visio.template.main+xml` |
| MacroEnabledTemplate | `application/vnd.ms-visio.template.macroEnabled.main+xml` |

`VisioDocument::create` starts from the requested kind. Adding the document
part first installs the drawing content type from the part descriptor.
`change_document_type` then writes the kind that was requested.

There is no extension table. Word packages in this SDK also have no table
from `.docx` to a content type.

## Parts

The document part is required and supports the following optional children.

- pages (`application/vnd.ms-visio.pages+xml`), which owns page parts
- masters
- connections, recordsets, comments and extensions
- windows, validation and a solution index with one part per solution
- the shared theme part
- `vbaProject.bin` through the existing `VbaProjectPart`

A stencil opens with no pages part. A drawing opens the same way. Pages are
not required for the package to load.

Macro-enabled kinds may carry `VbaProjectPart`. The part stores bytes. This
layer does not interpret VBA.

Relationship types for Visio parts use
`http://schemas.microsoft.com/visio/2010/relationships/`. The VBA relationship
is the existing Office one,
`http://schemas.microsoft.com/office/2006/relationships/vbaProject`.

## Additional drawing parts

| Accessor on `VisioDocumentPart` | New part location | Root |
| --- | --- | --- |
| `visio_windows_part` | `visio/windows.xml` | `Windows` |
| `visio_validation_part` | `visio/validation.xml` | `Validation` |
| `visio_solutions_part` | `visio/solutions/solutions.xml` | `Solutions` |

Each root preserves `xml:space`. The SDK keeps a missing window ID as
`None` and uses `i64` for `ParentWindow` to preserve both the unsigned
32-bit IDs in the schema and the `-1` found in some drawings.

One Aspose drawing uses the default `application/xml` content type for
`validation.xml`. Its Visio validation relationship identifies the typed
part. Saving keeps that content type. New validation parts use
`application/vnd.ms-visio.validation+xml`.

The solution index links to `solution1.xml`, `solution2.xml` and so on
in its own directory. Use `visio_solution_parts` on the index and match the
relationship ID in `Solution.rel`. Each part exposes the application's
original XML bytes through `write_data_to`. The separate `Cell.solution_xml`
field describes an inline element.

## What this layer does not do

- It does not evaluate ShapeSheet formulas.
- It does not draw pages to PDF.
- It does not parse legacy `.vsd` files.

Constructing further pages, images, and comments is specified in
`visio_authoring.md`.
