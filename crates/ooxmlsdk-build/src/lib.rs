//! The public surface is the offline generator and the explicit upstream import.
mod import;
mod metadata;
mod model;
mod output;
mod sdk_code;
mod simple_type;
mod utils;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync + 'static>>;

pub use import::sync;
pub use output::generate;

pub fn workspace() -> &'static std::path::Path {
  std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
    .parent()
    .unwrap()
    .parent()
    .unwrap()
}
