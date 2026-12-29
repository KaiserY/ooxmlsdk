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
- `Xmlns` lists the types that store namespace declarations. `Binding` selects
  a position or a group of alternatives by XML name. For example, the
  [Visio shape rule](schemas/schemas_microsoft_com_office_visio_2012_main.json)
  records the position of `visio:Shapes` among alternatives containing
  `visio:Cell`. The generated Rust variant names can change independently.
- Keep reusable inference in the [importer](../../crates/ooxmlsdk-build/src/import/).
  For instance, it compares the declarations of a switch in both sources
  before refining its on/off type.

A stale selector, a duplicate declaration or an unknown local key stops
the import. When the upstream project supplies a declaration, remove the
redundant rule and verify the generated API and relevant corpus again.
