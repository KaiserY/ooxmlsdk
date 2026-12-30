# Local schema declarations

Edit these inputs when a published schema or package definition lacks a
binding required by existing files. Run [sync and check](../../crates/ooxmlsdk-build/README.md#change-the-source-model)
and review the resulting `data/` diff. Normal code generation reads the
merged model once.

| File | Scope |
| --- | --- |
| [namespaces.json](namespaces.json) | Control default namespace output and map older URIs. Additional bindings keep their declaration order. |
| [roots.json](roots.json) | Bind an XML root to one or more parts when the upstream typed metadata omits the link. |
| [visio.json](visio.json) | Define the wire namespace, relationships, package roots and additions from the [Visio XSDs](../VisioXMLSchema/README.md). |
| [schemas/](schemas/) | Refine individual declarations. The filename is the schema module name. |

## Namespace compatibility

`ReadAliases` accepts older URIs and serializes through the canonical
namespace. `Additional` preserves distinct bindings. Each `Prefix` is a
unique metadata key. `WirePrefix` lets a preview keep its original URI
and use the finalized XML prefix. `SchemaPrefix` selects the corresponding
canonical schema. For example, `w14Preview2007` uses `w14` on the wire.
`DefaultNamespace` controls emission of unprefixed elements in a module's
own namespace.

`ElementPrefixes` corrects the namespace of a single upstream element
without changing its declaring type. For example, `dgm:extLst` on a diagram
layout uses DrawingML's `CT_OfficeArtExtensionList` and contains `a:ext`.
The importer updates the declaration and its references together.

## Editing a schema

- Select a single type with its full `Name`, such as
  `visio:Shape_Type/visio:Shape`. Use `DerivedFrom` with a positive `Count`
  to edit every direct subclass of a base. The importer checks that count.
- Identify attributes by `QName`. An unqualified attribute uses the leading
  colon, as in `:ParentWindow`. Pair a type change with `FromType`.
  `Required` controls reading. Validators describe the schema constraints.
- Use `AddTypes`, `AddAttributes` and `AddChildren` for missing declarations.
  Anchor a new child with `Before` or `After` inside its particle. A change
  to an existing child also updates references in the particle.
- `TextValueType` adds character data to a type that has none, such as the
  escaped XML in `visio:SolutionXML`. It is written before child elements.
- `Xmlns` preserves local declarations, including aliases and bindings used
  by several descendants. Use `ExtraXmlns` on the type instead for fixed
  prefixes the writer must supply, for example on `c14:style` after removing
  `mc:Choice`. It adds no field. On a text alias the declaration appears only
  when the child is written. Explicit local declarations take precedence.
- `Binding` selects a position or a group of alternatives by XML name. The
  [Visio shape rule](schemas/schemas_microsoft_com_office_visio_2012_main.json)
  records the position of `visio:Shapes` among alternatives containing
  `visio:Cell`. Use `Choice.MoveChild` for an optional child that can recur
  among the following collection's items. Word templates interleave `w:rPr`
  with run content, so the ordered list owns that element. The generated
  Rust variant names can change independently.
- `BoxedChildren` stores selected optional fields as `Option<Box<T>>`.
  Use child QNames on the parent type. Each name must resolve to one
  optional element after binding. Limit this to measured memory savings
  on common parents with sparse children, such as `x:extLst` on `x:c`.
  This changes Rust storage and construction only. It has no effect on
  the XML, occurrence constraints or validation.
- Keep reusable inference in the [importer](../../crates/ooxmlsdk-build/src/import/).
  For instance, it compares the declarations of a switch in both sources
  before refining its on/off type.

A stale selector, a duplicate declaration or an unknown local key stops
the import. When the upstream project supplies a declaration, remove the
redundant rule and verify the generated API and relevant corpus again.
