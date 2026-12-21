# ooxmlsdk-render

CPU rendering for Office graphics using Vello. Requires Rust 1.89.

The `raster`, `coverage` and `gaussian` modules provide path rendering, coverage
and blur operations. `direct2d` and `gdiplus_resample` model selected Office
drawing and image sampling behavior.

Enable the `svg` feature to rasterize a parsed `usvg::Tree` with
`svg::rasterize`. The default build leaves out SVG parsing and filters.

[API](https://docs.rs/ooxmlsdk-render) · [PDF conversion](https://docs.rs/ooxmlsdk-pdf) · MIT OR Apache-2.0
