//! Port of zenforge's `applypatch` package.
//!
//! Implements the Codex/zenforge `*** Begin Patch` grammar: add, update,
//! delete and move operations with context-based fuzzy matching. Every path
//! is resolved through [`crate::paths`] so patches cannot escape the
//! workspace root.
