//! A scripted model whose responses never run out.
//!
//! [`CyclingFakeModel`] walks its script cyclically, one response per
//! `complete` call, so every run served by this process sees the same steps:
//! the demo script ([tool call, text]) starts again from the top for each new
//! run instead of failing once the script is consumed.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};

use zf_core::Result;
use zf_model::{CompletionRequest, CompletionResponse, ModelClient};

pub struct CyclingFakeModel {
    script: Vec<CompletionResponse>,
    cursor: Mutex<usize>,
}

impl CyclingFakeModel {
    /// Builds a model that cycles `script` forever.
    ///
    /// # Panics
    ///
    /// Panics when `script` is empty: a model with nothing to say would fail
    /// every run at the first step.
    pub fn new(script: Vec<CompletionResponse>) -> Self {
        assert!(
            !script.is_empty(),
            "a cycling model needs at least one scripted response"
        );
        Self {
            script,
            cursor: Mutex::new(0),
        }
    }
}

// `ModelClient` is declared with `#[async_trait]`, which rewrites the method
// into an associated function returning a boxed future. The impl spells that
// shape out by hand instead of pulling `async-trait` in as a dependency of
// this crate (the workspace lock file is kept untouched); the bounds below
// mirror the macro's expansion exactly.
impl ModelClient for CyclingFakeModel {
    fn complete<'a, 'async_trait>(
        &'a self,
        _request: CompletionRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CompletionResponse>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let response = {
                let mut cursor = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
                let response = self.script[*cursor % self.script.len()].clone();
                *cursor = cursor.wrapping_add(1);
                response
            };
            Ok(response)
        })
    }
}
