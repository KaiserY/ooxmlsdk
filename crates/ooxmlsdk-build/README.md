# SDK generator

Run from the workspace root. `ooxmlsdk-build` is a development tool. Library
builds use the checked-in Rust files.

```text
Open XML SDK data + schemas/ XSDs + schemas/extensions/ JSON
    sync         → data/
    generate     → crates/ooxmlsdk/src/ and crates/ooxmlsdk-derive/src/
```

## Check or regenerate Rust

```sh
cargo run -p ooxmlsdk-build -- check
cargo run -p ooxmlsdk-build -- generate
cargo fmt --all
cargo test -p ooxmlsdk-build
```

`check` and `generate` read [`data/`](../../data/) directly. The generator
resolves references and builds the Rust declarations in memory. It formats a
temporary workspace in `target/` with `cargo fmt --all` before comparing
files. `check` fails on drift. `generate` replaces changed modules and removes
stale files bearing the generator header. Handwritten modules are preserved.

## Change the source model

The [upstream data](https://github.com/dotnet/Open-XML-SDK/tree/431ab05cf160248cc3885a4a766026d4f8243792/data)
used for this revision has Git tree `d6ffbbfa1d748bc16d1d1aa70d6ff709103f16a5`.
Pass a local copy of that directory or the revision under review.

```sh
cargo run -p ooxmlsdk-build -- sync --upstream ../Open-XML-SDK/data
cargo run -p ooxmlsdk-build -- sync --upstream ../Open-XML-SDK/data --write
cargo run -p ooxmlsdk-build -- generate
cargo run -p ooxmlsdk-build -- check --upstream ../Open-XML-SDK/data
```

`sync` previews changes unless given `--write`. It validates the staged model
before updating `data/`. Review removals explicitly. `check --upstream` verifies
both stages. [`upstream.sha256`](../../data/upstream.sha256) records the source
directory by relative path and file content. The importer copies auxiliary
files, preserves untouched JSON verbatim, skips dotfiles and reports
unexpected directories. Duplicate JSON keys stop the import. The fingerprint
contains no local paths or timestamps. To review the differences from upstream, run
`git diff --no-index --stat ../Open-XML-SDK/data data`. Differences are
expected, including the source fingerprint.

| Input | Responsibility |
| --- | --- |
| Open XML SDK | XML types, names, versions, validators, documentation and package definitions |
| [Transitional XSDs](../../schemas/OfficeOpenXML-XMLSchema-Transitional/) | Refine measurement types, on/off elements, table widths and repeated groups |
| [OPC](../../schemas/OpenPackagingConventions-XMLSchema/) and [MCE](../../schemas/mce/) | Package metadata and markup compatibility types |
| [Visio XSDs](../../schemas/VisioXMLSchema/) | Type graph, ShapeSheet alternatives, mixed content and triggers |
| [Local declarations](../../schemas/extensions/) | Package roots, part relationships, missing declarations, observed compatibility rules and binding choices |

The importer preserves unknown upstream keys and reports them for review.
Local rules reject unknown keys. Transitional XSD imports with a file name
must match the local file and its namespace. Typed roots must agree with the
schema module, element and part. Class and enum names must be unique within
their module. Only concrete elements can be children. A missing or ambiguous
selector, duplicate binding or stale precondition stops the import. Retain
`Occurs: [{}]` for an optional unbounded particle. An omitted `Occurs` means
exactly one. An empty `PropertyComments` suppresses fallback documentation.

## Code map

| Layer | Responsibility |
| --- | --- |
| [import](src/import.rs) | Read external metadata, project XSD types and apply local declarations. The projection tests live in [oracle](src/import/oracle.rs). |
| [metadata](src/metadata.rs) | Read the [on-disk records](src/metadata/open_xml.rs) and retain upstream fields. |
| [model](src/model.rs) | Resolve classes, references, particles and binding positions in memory. |
| [sdk_code](src/sdk_code.rs) | Generate the SDK and derive declarations. |
| [output](src/output.rs) | Format, compare and publish the generated files. |

[Schema generation](src/sdk_code/schemas.rs) emits a choice enum and its
field annotation together. Keep independent choice groups in schema order.
The derive checks that a child name identifies one group. Word tables use
a separate reader because the same range markers can occur on either side
of the table properties.

[Shared attribute readers](src/sdk_code/simple_type_mapping.rs) require the
same field types, names, aliases and empty-value rules. Each public type
keeps its own validators and error context.

[Table hints](src/sdk_code/simple_type_mapping.rs) follow the schema's row,
cell and value types. They affect allocation and escaping paths only. For
example, a worksheet cell and a calculation-chain entry both use `x:c`.
Inspect their expansions as `Cell` and `CalculationCell` in module `x`.

## Inspect derives

```sh
cargo run -p ooxmlsdk-build -- expand --module visio --type Cell
cargo run -p ooxmlsdk-build -- expand --file parts/main_document_part.rs --type MainDocumentPartSpec
cargo run -p ooxmlsdk-build -- expand --stats
```

`--module` accepts a schema module or its public alias. `--file` is relative
to `crates/ooxmlsdk/src/`. Statistics count tokens emitted by the SDK derives
on the checked-in declarations, including delimiters. The CLI builds the
`expand` example only for this command so a clean generation can start
without generated derive sources. No nightly compiler is required.

After a schema change, review the generated diff, then check the feature
combinations, schema-derived floating-point rules and round trips in the
[test suite](https://github.com/KaiserY/ooxmlsdk-test-suite/blob/main/AGENTS.md).
