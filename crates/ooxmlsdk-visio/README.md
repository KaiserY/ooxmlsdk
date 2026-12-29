# ooxmlsdk-visio

Visio package editing and stored ShapeSheet values for
[`ooxmlsdk`](https://crates.io/crates/ooxmlsdk). The crate shares its typed XML
and package model with the core SDK.

Version 0.1 uses `ooxmlsdk` 0.18 with the `parts` feature and requires Rust 1.89.
Add `ooxmlsdk` 0.18 directly to use the package and schema types in your code.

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
