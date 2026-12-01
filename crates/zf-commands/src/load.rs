//! Layered loading: workspace catalog shadowing the per-user catalog.

use std::path::Path;

use crate::catalog::Catalog;
use crate::discover::load;
use crate::error::Result;
use crate::layer::Layer;

/// Loads the workspace and per-user catalogs and merges them.
///
/// A workspace definition wins over a user definition of the same name because
/// the project's own definition is the more specific intent. The replaced user
/// definition is retained so the listing can mark it. A missing directory on
/// either side is an empty layer, not an error.
pub fn load_layers(workspace_dir: impl AsRef<Path>, user_dir: impl AsRef<Path>) -> Result<Catalog> {
    let workspace = load(workspace_dir, Layer::Workspace)?;
    let user = load(user_dir, Layer::User)?;
    Ok(Catalog::merge(workspace, user))
}

/// Loads one layer without merging, for tools that only want a single catalog.
pub fn load_layer(dir: impl AsRef<Path>, layer: Layer) -> Result<Catalog> {
    load(dir, layer)
}
