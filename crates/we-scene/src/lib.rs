//! Scene description: layered asset filesystem, user properties and the
//! scene/object/material/effect model parsed from Wallpaper Engine JSON.

pub mod dump;
pub mod model;
pub mod value;
pub mod vfs;

pub use model::*;
pub use value::*;
pub use vfs::{default_assets_dir, resolve_project, steam_roots, Vfs};

/// Why a wallpaper could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("asset not found: {0}")]
    NotFound(String),
    #[error("{0}: {1}")]
    Parse(String, String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Formats(#[from] we_formats::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn parse_err<T>(ctx: &str, msg: impl Into<String>) -> Result<T> {
    Err(Error::Parse(ctx.to_string(), msg.into()))
}
