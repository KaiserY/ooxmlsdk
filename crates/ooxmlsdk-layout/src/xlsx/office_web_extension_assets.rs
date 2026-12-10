use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;

// Excel supplies the associated RGB and coverage samples for its stock icon
// at the print and screen sample grids. Drawing bounds stay the same.
const PRINT_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAB8AAAAfCAMAAAAocOYLAAAAIGNIUk0AAHomAACAhAAA+gAAAIDoAAB1MAAA6mAAADqYAAAXcJy6UTwAAABRUExURQAAAAAYKgBOhwAQHQBMhQBSjwBwxABUkwBuvwBMhQA0WwA+bAApSQBptwBDdABgqAAuUQBJfwBuvwBmsgBXmABBcQBgqAAeNQBHfAByxv///3p0JWgAAAAZdFJOUwA4sCatuv2/+Kx2jF/sl9lqpPfnxZPaRqJvcddwAAAAAWJLR0QadWfkMgAAAAlwSFlzAAALEgAACxIB0t1+/AAAAAd0SU1FB+oHGhIdLVOevtgAAAAldEVYdGRhdGU6Y3JlYXRlADIwMjYtMDctMjZUMTg6Mjk6MTErMDA6MDC6VuUgAAAAJXRFWHRkYXRlOm1vZGlmeQAyMDI2LTA3LTI2VDE4OjI5OjExKzAwOjAwywtdnAAAACh0RVh0ZGF0ZTp0aW1lc3RhbXAAMjAyNi0wNy0yNlQxODoyOTo0NSswMDowMCCxVjQAAABgSURBVCjP3dI5DoAwDERRs++EHeb+F2WPQIldUQC/nCeliYm+FRxJXSx5nPrYC+wcQheZGuNWwryte52nyATP160oOVfHWjF+rvVTTpI35llcvLV9brdxPwAjex0T/a8ZktoZLzxqanIAAAAASUVORK5CYII=";
const SCREEN_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAA8AAAAPCAYAAAA71pVKAAAAVUlEQVR42mNgGGbAKq2VoejYf4aiY/9xKWHEKopLQ58VinomojVikWOixGdU1CyuYYzC//X9G/Gao+edQeFPceamnrPRQhs1qnjF5RlS1z8gpGmIAwAGLRbZlWCo7gAAAABJRU5ErkJggg==";

pub(super) fn content_add_in_placeholder_png(screen: bool) -> Bytes {
  static PRINT: LazyLock<Bytes> = LazyLock::new(|| decode(PRINT_PNG));
  static SCREEN: LazyLock<Bytes> = LazyLock::new(|| decode(SCREEN_PNG));
  if screen {
    SCREEN.clone()
  } else {
    PRINT.clone()
  }
}

fn decode(encoded: &str) -> Bytes {
  Bytes::from(
    STANDARD
      .decode(encoded)
      .expect("valid built-in Excel placeholder PNG"),
  )
}
