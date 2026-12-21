# ooxmlsdk-formula

Spreadsheet formula parsing, dependency tracking and calculation. Requires
Rust 1.89.

Use `WorkbookValueModel::from_spreadsheet_document` to read a workbook from
the [OOXML SDK](https://docs.rs/ooxmlsdk). The model exposes cells, stored
results and formulas. `CellValueProvider` supplies values during evaluation.
Function coverage is partial. External data and volatile inputs can affect
recalculated values.

[API](https://docs.rs/ooxmlsdk-formula) · [PDF conversion](https://docs.rs/ooxmlsdk-pdf) · MIT OR Apache-2.0
