# ooxmlsdk-fonts

Font discovery, fallback, shaping and metrics for Office documents. Requires
Rust 1.96.

Use `FontRegistry` to register system fonts, font files or in-memory faces.
`FontRequest` describes the family and style to resolve. The registry uses
Fontique for discovery and HarfRust for shaping.

Install the same font versions on each machine when comparing line breaks or
page counts. This crate ships no fonts.

[API](https://docs.rs/ooxmlsdk-fonts) · [PDF conversion](https://docs.rs/ooxmlsdk-pdf) · MIT OR Apache-2.0
