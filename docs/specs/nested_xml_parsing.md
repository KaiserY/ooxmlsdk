# Nested XML and markup compatibility

## Package boundary

The default `parts` feature includes markup compatibility (MCE).
Standalone XML and schema-only
builds still use the ordinary XML reader. Choose a target version through
`OpenSettings::markup_compatibility_process_settings` before opening a package.

| Mode | First typed read | Saving ZIP or Flat OPC |
| --- | --- | --- |
| `NoProcess` (default) | Read the original XML, including modeled alternate content | Leave untouched parts alone |
| `ProcessLoadedPartsOnly` | Select compatible content | Use loaded roots, leave untouched parts alone |
| `ProcessAllParts` | Select compatible content | Load remaining typed roots before writing |

Lazy access can report an unsupported `MustUnderstand` when the part is
first read. With `ProcessAllParts`, saving can be that first read. Eager
opening loads the roots up front. The public `load_all_parts` check also
validates internal relationships. The save helper only fills the root cache.

Branch selection can discard data. Reopen the source package to pick a
different target. Editing a loaded root does not run compatibility processing
again. The previous generated `process_mce()` methods were removed.

## UTF-8 reader and writer

Part decoding handles non-UTF-8 input before the XML reader runs. The
standalone reader accepts UTF-8. A slice can borrow the source. A buffered
read consumes one root and leaves subsequent bytes for the caller.

Literal line endings are normalized before character references expand.
The writer escapes attribute whitespace so tabs and line breaks survive a
round trip. Spreadsheet escapes such as `_x000D_` belong to the application
layer. The XML reader skips document type declarations without loading
external resources or expanding custom entities.

Generated readers match ordinary attribute names directly. A prefix alias
uses the declaration on the current element or the part root. Namespace
lists are resolved after reading the attributes, including declarations
that follow their first use. The writer emits known namespace declarations
as static bytes and escapes arbitrary URIs as attribute values.

The generator follows worksheet and external-sheet rows to their cell
types. A reader can reserve space for as many cells as it read in the
preceding row. It drops the hint above 255 cells. The optional `spans`
attribute covers a group of rows and can include empty columns. Neither
the hint nor `spans` limits the number of cells read.

The writer uses fixed-width copies for short cell values and checks
longer decimal strings in two overlapping blocks. The derive also
uses schema length constraints to recognize fixed-width hex values
and short attributes such as font names. A four-byte revision ID
normally occupies eight UTF-8 bytes. Every fast path checks the actual
value before copying. Other lengths and values that need escaping use
the ordinary XML path. These hints leave validation and the public
schema types unchanged.

The SDK reserves more space for a complete part than for a standalone
element. A ZIP save reuses one buffer for rewritten XML entries and copies
untouched entries from the archive. Callers of `write_to` choose their own
buffer.

The reader inspects the opening tag of each raw `AlternateContent` child
to place the wrapper among typed siblings. A local namespace
declaration that cannot be decoded shadows the outer binding. The probe skips
that candidate and can still use a later branch. The payload stays intact.

## Markup compatibility

[compatibility.rs](../../crates/ooxmlsdk/src/common/xml/compatibility.rs)
projects a UTF-8 part before typed dispatch. A wrapper unknown to a schema
can therefore promote children that the enclosing type recognizes.

- Resolve declarations before interpreting attributes. Compare namespace
  URIs, including supported aliases, and restore outer bindings at end tags.
- Select the first Choice with a nonempty, fully supported Requires list.
  Use Fallback if no Choice qualifies. Skip unselected branches without
  applying their directives. Support nested alternatives.
- Apply Ignorable, PreserveElements, PreserveAttributes and ProcessContent
  in scope. Retain the declared part root. Carry declarations from removed
  wrappers onto promoted elements unless shadowed.
- Namespace availability comes from generated metadata. Some element names
  were introduced later. The generator resolves ambiguous cases through the
  enclosing schema types. For example, Office 2007 accepts the numbering
  start value even though the table start margin requires Office 2010.
- Borrow unchanged XML. On the first edit, copy unchanged spans into one
  output buffer. For isolated alternatives, skip ordinary spans only when
  root bindings suffice. Ambiguous markup or intervening declarations
  trigger the full scan. The typed reader still checks the projected XML.

The lexical scanner tracks open names separately from the projection frames.
A projection frame records its action and the lengths needed to unwind the
namespace and rule stacks. Skipped subtrees use the same balanced scanner.
The default path bypasses projection entirely.

## Recursive Word tables

The Apache POI fixture `document/deep-table-cell.docx` nests 5,000 tables.
The recursive edge is `Table → TableRow → TableCell → Table`. The generated
methods in [sdk_type.rs](../../crates/ooxmlsdk-derive/src/sdk_type.rs)
parse and write ordinary fields up to each recursive child. The drivers in
[table.rs](../../crates/ooxmlsdk/src/common/xml/table.rs) own the continuation
stacks for all three entry points.

- A read frame holds an incomplete value. On completion, append the child
  to its parent's choice vector and resume. A read error drains already
  completed nested tables in pending frames.
- A write frame borrows the remaining choice iterator. The driver closes
  each nested element on return. The caller closes the entry element.
- Slice, buffered and typed package reads share these drivers. MCE scans
  the flat XML before construction and never walks the resulting table tree.

The stack guarantee covers these read and write edges. It does not extend to
all recursive schemas or derived operations such as cloning or dropping a
deep tree. Use `Table::clear_recursive_tables` before dropping extremely deep
tables on small stacks. The method removes descendants and must run after
the last use of the tree. A custom Drop could prevent callers moving public
fields out of the generated structs.

## Evidence and checks

- Open XML SDK uses `MCContext.cs` and `OpenXmlCompositeElement.cs` for
  element and branch decisions. `Packaging/OpenXmlPackage.cs` handles
  unvisited parts on save. See `src/DocumentFormat.OpenXml.Framework`.
- LibreOffice uses `maContextStack` in `sax/source/fastparser/fastparser.cxx`
  and `mTableDataStack` in `sw/source/writerfilter/dmapper/TableManager.cxx`.
  Apache POI lists the deep table among the stress documents in
  `poi-integration/src/test/java/org/apache/poi/stress/TestAllFiles.java`.
- The suite's `ooxmlsdk-test` package covers branch order, promoted content,
  prefix shadowing, preservation, load and save timing and deep tables. Its
  ignored `mce_corpus` test runs the five OOXML source groups. Run ordinary
  round trips separately to check default preservation.
- The [reader tests](../../crates/ooxmlsdk/src/common/xml/tests/reader.rs)
  split input at byte boundaries. In the suite, `cargo test -p ooxmlsdk-test
  --test xml_utf8` checks decoded values against quick-xml, the XML 1.0
  character range, incomplete reads, short writes and I/O errors.
- Inspect generated code with [`ooxmlsdk-build expand`](../../crates/ooxmlsdk-build/README.md#inspect-derives)
  after changing the schemas or version lookup.
