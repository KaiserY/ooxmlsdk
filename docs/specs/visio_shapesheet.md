# Visio ShapeSheet cells, text, and connects

**Purpose:** How `ooxmlsdk-visio` reads the sheet that the generated XML types
store. The effective value is the saved `V` attribute, or the cell text when
`V` is absent. This note does not define a formula engine or a PDF renderer.

**Sources used:** `schemas/VisioXMLSchema/visio-main.xsd`, the mixed
`Cell_Type` in `ms-vsdx.xsd`, the generated types in
`schemas_microsoft_com_office_visio_2012_main`, and
[[MS-VSDX]](https://learn.microsoft.com/en-us/openspecs/sharepoint_protocols/ms-vsdx/).
Section numbers below refer to [MS-VSDX]. Examples are original.

## Cell and section

A sheet cell is one `Cell` element. The attributes this layer reads are:

| Attribute | Meaning here |
| --- | --- |
| `N` | Cell name, such as `PinX` or `X` |
| `V` | Stored value. This is the effective value. |
| `F` | Formula text. It is not evaluated. |
| `U` | Unit token, such as `IN` |
| `E` | Stored error text |

Visio stores some values, such as multi-line ones, as the cell text and writes
no `V`:

```xml
<Cell N="Copyright">First line
Second line</Cell>
```

Reading such a cell returns the text. An explicit `V=""` takes precedence
even when the cell contains text. Writing a value sets `V` and removes the
old text.

The [Visio import](../../schemas/extensions/visio.json) maps `ExtendableCell_Type` from `visio-main.xsd` to an optional `SolutionXML`
child after `RefBy`. Drawing files store its XML as escaped text, which
`SolutionXml::xml_content` holds. Child elements go to `xml_children`.
Declare custom namespaces on the payload itself. The shared `Cell` type does
not store namespace declarations.

`xsd:alternative` entries that only assert `@N` or `@T` do not become Rust
types. `PinX` stays a `Cell`. Alternatives that add rows are folded into the
`Section` element the file actually contains. That section holds direct cells
and one row shape. The row can carry `Del`, `N`, `LocalName`, `IX`, `T`,
repeated cells, triggers and `Tab`.

The SDK stores a [`Trigger`](../../schemas/VisioXMLSchema/README.md#mixed-content)
as a name and zero or more `RefBy` entries. Sheet, section and row choices
keep it in order. A cell named `Trigger` remains a cell.

`Shape.shapes` holds the nested group. `shapes_position` records the number
of preceding `shape_choice` entries when the group has following siblings.
`None` places the group last. `write_shape_text` and `attach_image` maintain
the position when replacing entries. When editing `shape_choice` directly,
adjust the position for insertions or removals before the group. The writer
clamps positions beyond the end of the list.

Standalone solution data uses a separate relationship. Follow
`visio_solutions_part` to the typed index and `visio_solution_parts` to the
application payloads. Read or replace those bytes with `write_data_to` and
`set_data`. A standalone solution can use a different XML vocabulary from
the `Cell.solution_xml` element.

A geometry line looks like this:

```xml
<Section N="Geometry" IX="0">
  <Cell N="NoFill" V="0"/>
  <Row T="LineTo" IX="1">
    <Cell N="X" V="1" F="Width*0.5" U="IN"/>
    <Cell N="Y" V="2"/>
  </Row>
</Section>
```

`Width*0.5` stays a string. The stored value remains `1`.

## Identity

`Ids` allocates page, master, and shape ids on separate counters. `Ids::new`
starts each at 1. `Ids::from_package` continues after the largest id stored in
a package. It scans pages, masters and master shortcuts, and all shapes in
pages and masters, including nested shapes. Deleted shapes retain their IDs
except for the deletion marker `ID="4294967295" Del="1"`. Allocation stops
before that marker and reports exhaustion.

The following elements use these IDs.

- `Pages` / `Page/@ID`
- `Masters` / `Master/@ID`
- `Shapes` / `Shape/@ID`, including shapes nested under another shape

## Inheritance

A shape with `Master` is an instance of that master. A subshape of an instance
usually has no `Master`; its `MasterShape` names a shape in the master of the
nearest ancestor that has one. When `Master` is present, `MasterShape` is
ignored (2.3.4.2.88) and the shape inherits from the master's top-level shape.
`master_shape` applies this to a shape id on a page.

`effective_cell` addresses a direct `Cell`, or a `Cell` in a section, and
returns the first one stored in this order:

1. the shape;
2. the master shape;
3. the style sheet chain of the slot.

[MS-VSDX] defines master and style inheritance without ordering one before the
other. `Del="1"` on a section or row ends the search for its cells
(2.3.4.2.81, 2.3.4.2.85). `F="Inh"`, `V="Themed"`, and formula text are
returned as stored. Nothing is recalculated.

## Styles

`LineStyle`, `FillStyle`, and `TextStyle` are style sheet ids on the document
(2.2.5.4.2). A master shape names the styles it inherits from with them
(2.2.5.4.3), and a style sheet names its parents (2.2.5.4.4). The id comes from
the shape, or from the master shape when the shape has none. The search follows
the parents of the slot and ends on a cycle.

Limits: an instance of a master with several top-level shapes has no shape to
inherit from (2.2.5.4.1). The caller picks the style slot that governs a cell.
A shape can have several `Geometry` sections, so the caller passes `IX` for the
section and for the row.

## Text

`Text` children are read in order and written back in that order:

- `cp` is a character-row index
- `pp` is a paragraph-row index
- `tp` is a tabs-row index
- `fld` is a field index plus its text

Other shape children, such as `PinX`, stay in place when text is replaced.

## Connects

Each `Connect` on a page names `FromSheet` and `ToSheet`. Both must be shape
ids on that same page, including nested shapes. A missing id is an error.
`FromCell` and `ToCell` are carried as stored names.

## Out of scope

Formula evaluation, dependency recalculation, theme function results, and PDF
rendering are not part of this layer. Writes for cells, geometry, text,
images, groups, layers, comments, hyperlinks, and shape data are specified in
`visio_authoring.md`.
