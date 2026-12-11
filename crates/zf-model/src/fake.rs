use std::collections::VecDeque;

use async_trait::async_trait;
use tokio::sync::Mutex;
use zf_core::{Result, ZfError};

use crate::{CompletionRequest, CompletionResponse, ModelClient};

pub struct FakeModel {
    scripted: Mutex<VecDeque<CompletionResponse>>,
}

impl FakeModel {
    pub fn new(responses: Vec<CompletionResponse>) -> Self {
        Self {
            scripted: Mutex::new(responses.into()),
        }
    }
}

#[async_trait]
impl ModelClient for FakeModel {
    async fn complete(&self, _request: CompletionRequest) -> Result<CompletionResponse> {
        self.scripted
            .lock()
            .await
            .pop_front()
            .ok_or_else(|| ZfError::Model("fake model script exhausted".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompletionRequest, CompletionResponse};

    #[tokio::test]
    async fn consumes_script_in_order_then_errors() {
        let model = FakeModel::new(vec![
            CompletionResponse::text("first"),
            CompletionResponse::text("second"),
        ]);
        let request = CompletionRequest { messages: vec![] };

        assert_eq!(
            model.complete(request.clone()).await.unwrap().content,
            "first"
        );
        assert_eq!(
            model.complete(request.clone()).await.unwrap().content,
            "second"
        );
        assert!(model.complete(request).await.is_err());
    }
}
