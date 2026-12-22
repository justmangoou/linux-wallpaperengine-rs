//! Thin Vulkan layer: instance/device bring-up, validation-error accounting and an
//! offscreen render target with CPU readback (used for headless screenshots/tests).

mod cmd;
mod context;
mod drivers;
mod target;

pub use cmd::{barrier, color_layers, color_range, submit_once};
pub use context::{set_debug_label, Context, ContextOptions};
pub use target::OffscreenTarget;

/// Why the Vulkan setup failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("vulkan loader: {0}")]
    Load(#[from] ash::LoadingError),
    #[error("vulkan: {0}")]
    Vk(#[from] ash::vk::Result),
    #[error("allocator: {0}")]
    Alloc(#[from] gpu_allocator::AllocationError),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;
