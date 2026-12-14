//! Layered configuration, managed requirements, and hierarchical project
//! instructions.
//!
//! This is the Rust port of ZenForge's `configlayer` and `instructions`
//! packages. Every merged configuration document keeps per-leaf
//! provenance, and administrator requirements can only tighten values
//! (fail-closed) — they never loosen them.

pub mod error;
pub mod instructions;
pub mod layer;
pub mod requirements;

pub use error::{ConfigError, Result};
pub use instructions::{Config as InstructionsConfig, Entry, Loaded, Scope, discover};
pub use layer::{
    Kind, Layer, Merged, Source, Stack, extract_profile, get, project_config_path,
    requirements_path, set, system_config_path, user_config_dir, user_config_path,
    without_profiles,
};
pub use requirements::Requirements;
