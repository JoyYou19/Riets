use std::fmt;
use std::io;

pub mod config;
pub mod device;
pub mod embedder;
pub mod encoder;
pub mod model;
pub mod registry;

pub use config::ModelConfig;
pub use device::{Device, DevicePreference, detect_device};
pub use embedder::{EmbedLease, Embedder};
pub use model::{MODELS, ModelSpec, download_model, find_model, is_downloaded};
pub use registry::ModelRegistry;

/// int8 value = round(component * `QUANT_SCALE`). Components are within [-1, 1] after normalizing.
pub const QUANT_SCALE: f32 = 127.0;

/// Errors from downloading, loading or running a model.
pub(crate) fn model_error(e: impl fmt::Display) -> io::Error {
    io::Error::other(format!("embedding model: {e}"))
}
