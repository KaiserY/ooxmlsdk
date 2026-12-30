# ooxmlsdk-visio

Visio package editing and stored ShapeSheet values for
[`ooxmlsdk`](https://crates.io/crates/ooxmlsdk). The crate shares its typed XML
and package model with the core SDK.

The published 0.1.0 release uses `ooxmlsdk` 0.18. This checkout uses 0.19.
When using package and schema types directly, depend on the matching version
of `ooxmlsdk` with `parts` enabled. The minimum Rust version is 1.89.

```sh
cargo add ooxmlsdk-visio
```

```rust,no_run
use ooxmlsdk_visio::{Ids, minimal_drawing};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ids = Ids::new();
    let drawing = minimal_drawing(&mut ids, "8.5", "11")?;
    drawing.save_as_file("drawing.vsdx")?;
    Ok(())
}
```

Use `Ids::from_package` when adding pages, masters or shapes to an existing
drawing. ID allocation returns an error when the range is exhausted.

You can read stored cell values and formula text, follow master and style
inheritance, and edit geometry rows, text, formatting marks, images,
connections and comments. The core SDK supports drawing, stencil and template
packages, including their macro-enabled forms.

Rewriting a typed part can drop attributes outside the schema. The crate
does not evaluate formulas, lay out pages, render PDF or parse legacy binary
`.vsd` files.

- [API documentation](https://docs.rs/ooxmlsdk-visio)
- [Package model](https://github.com/KaiserY/ooxmlsdk/blob/main/docs/specs/visio_parts.md)
- [ShapeSheet lookup](https://github.com/KaiserY/ooxmlsdk/blob/main/docs/specs/visio_shapesheet.md)
- [Stored-value authoring](https://github.com/KaiserY/ooxmlsdk/blob/main/docs/specs/visio_authoring.md)

Licensed under MIT OR Apache-2.0.
