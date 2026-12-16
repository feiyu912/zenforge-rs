//! A model client whose backing model can be replaced at runtime.
//!
//! [`SwappableModelClient`] wraps an `Arc<dyn ModelClient>` behind a lock so a
//! server can hot-swap the provider without restarting: every `complete` and
//! `complete_streamed` call briefly clones the current inner client, releases
//! the lock, and runs against that snapshot. A swap therefore only affects
//! calls that start after it, and never blocks a call in flight.

use std::sync::{Arc, PoisonError, RwLock};

use async_trait::async_trait;
use zf_core::Result;

use crate::{CompletionRequest, CompletionResponse, ModelClient, StreamDelta};

pub struct SwappableModelClient {
    inner: RwLock<Arc<dyn ModelClient>>,
}

impl SwappableModelClient {
    /// Wraps `model` as the initially active client.
    pub fn new(model: Arc<dyn ModelClient>) -> Self {
        Self {
            inner: RwLock::new(model),
        }
    }

    /// Replaces the active client; calls in flight keep the old one.
    pub fn swap(&self, model: Arc<dyn ModelClient>) {
        let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        *guard = model;
    }

    /// Returns a snapshot of the active client.
    pub fn current(&self) -> Arc<dyn ModelClient> {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl ModelClient for SwappableModelClient {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        self.current().complete(request).await
    }

    async fn complete_streamed(
        &self,
        request: CompletionRequest,
        delta: Option<tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<CompletionResponse> {
        self.current().complete_streamed(request, delta).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FakeModel;
    use zf_core::Message;

    fn request() -> CompletionRequest {
        CompletionRequest::new(vec![Message::user("hi")])
    }

    #[tokio::test]
    async fn complete_calls_the_current_inner_client() {
        let swappable =
            SwappableModelClient::new(Arc::new(FakeModel::new(vec![CompletionResponse::text(
                "first",
            )])));

        let response = swappable.complete(request()).await.unwrap();
        assert_eq!(response.content, "first");
    }

    #[tokio::test]
    async fn swap_routes_later_calls_to_the_new_client() {
        let swappable =
            SwappableModelClient::new(Arc::new(FakeModel::new(vec![CompletionResponse::text(
                "old",
            )])));

        assert_eq!(swappable.complete(request()).await.unwrap().content, "old");

        swappable.swap(Arc::new(FakeModel::new(vec![CompletionResponse::text(
            "new",
        )])));

        assert_eq!(swappable.complete(request()).await.unwrap().content, "new");
    }

    #[tokio::test]
    async fn streamed_calls_follow_the_swap_too() {
        let swappable =
            SwappableModelClient::new(Arc::new(FakeModel::new(vec![CompletionResponse::text(
                "ignored",
            )])));
        swappable.swap(Arc::new(FakeModel::new(vec![CompletionResponse::text(
            "streamed",
        )])));

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let response = swappable
            .complete_streamed(request(), Some(tx))
            .await
            .unwrap();

        assert_eq!(response.content, "streamed");
        assert_eq!(rx.try_recv(), Ok(StreamDelta::Text("streamed".to_string())));
    }
}
