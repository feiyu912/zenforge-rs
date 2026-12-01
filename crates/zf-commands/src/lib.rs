//! Custom slash-command discovery, expansion and dispatch.
//!
//! A command is a markdown file with optional front matter, discovered under a
//! directory and invoked as `/name args`. Discovery is layered: the workspace
//! catalog outranks the per-user catalog, so a checked-in `/review` cannot be
//! silently replaced by a personal one.
//!
//! Expansion is bounded and opt-in by design. Arguments are substituted first,
//! then `@path` includes are read from inside the workspace, and inline shell is
//! run only when the caller explicitly allows it. A command file alone can
//! therefore never become an execution primitive.

mod catalog;
mod command;
mod discover;
mod error;
mod expand;
mod include;
mod layer;
mod load;
mod template;

pub use catalog::{Catalog, describe};
pub use command::{Command, name_from_path, parse};
pub use discover::{DEFAULT_MAX_FILE_BYTES, load, wrap_layer_error};
pub use error::{CommandError, Result};
pub use expand::{ExpandOptions, expand};
pub use include::{DEFAULT_MAX_INCLUDE_BYTES, at_include_boundary, expand_includes, read_include};
pub use layer::Layer;
pub use load::{load_layer, load_layers};
pub use template::{split_arguments, substitute_arguments};
