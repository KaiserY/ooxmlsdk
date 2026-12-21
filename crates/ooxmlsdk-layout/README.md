# ooxmlsdk-layout

Page layout and display lists for Word, Excel and PowerPoint. Requires
Rust 1.96.

| Module | OOXML input | Binary Office input |
| --- | --- | --- |
| `docx` | `layout_document` | `layout_binary_document` |
| `xlsx` | `layout_document` | `layout_binary_workbook` |
| `pptx` | `layout_document` | `layout_binary_presentation` |

Pass a document from [ooxmlsdk](https://docs.rs/ooxmlsdk) or
[olecfsdk](https://docs.rs/olecfsdk) and configure the layout environment
with `LayoutOptions`. Fonts, locale and field-update settings can change
line breaks and pagination. For complete PDF export use
[ooxmlsdk-pdf](https://docs.rs/ooxmlsdk-pdf).

[API](https://docs.rs/ooxmlsdk-layout)

## License

MIT OR Apache-2.0. The VML arc functions adapted from fdlibm carry the
SunPro notice in `src/common/text_warp_projection/vml_path/arcs.rs`.
The JPEG routines below carry the IJG terms.

This software is based in part on the work of the Independent JPEG Group.
`src/render/jpeg_islow.rs` adapts the integer inverse DCT and color conversion
from [IJG 10](https://www.ijg.org/files/) (`jidctint.c` and `jdcolor.c`)
and chroma upsampling from [libjpeg-turbo](https://github.com/libjpeg-turbo/libjpeg-turbo/blob/main/src/jdsample.c).
The Rust implementation handles selected baseline scans, uses bounded buffers
and returns unsupported inputs to the caller for fallback.

- IJG routines © 1991–1998 Thomas G. Lane, modified by Guido Vollbeding
  (2002–2026). See `licenses/IJG-README`.
- Upsampling © 1991–1996 Thomas G. Lane, with changes by Pierre Ossman
  for Cendio AB, D. R. Commander, Google, Inc. and Arm Limited.
  See `licenses/libjpeg-turbo-README.ijg`.
