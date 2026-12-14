//! The single model call that produces a verdict.

use async_trait::async_trait;
use zf_core::Message;
use zf_model::CompletionRequest;

use crate::error::{Result, ReviewError};
use crate::finding::Verdict;
use crate::parse::parse_verdict;
use crate::prompt::{REVIEW_PROMPT, format_request};
use crate::request::Request;
use crate::reviewer::{DEFAULT_MAX_FINDINGS, DEFAULT_MAX_TOKENS, ModelReviewer, Reviewer};

#[async_trait]
impl Reviewer for ModelReviewer {
    fn name(&self) -> &str {
        self.label()
    }

    async fn review(&self, request: &Request) -> Result<Verdict> {
        let model = self.model.as_ref().ok_or(ReviewError::MissingModel)?;
        let prompt = self
            .prompt
            .as_deref()
            .filter(|prompt| !prompt.trim().is_empty())
            .unwrap_or(REVIEW_PROMPT);
        let max_tokens = if self.max_tokens == 0 {
            DEFAULT_MAX_TOKENS
        } else {
            self.max_tokens
        };

        let completion = CompletionRequest::new(vec![
            Message::system(prompt),
            Message::user(format_request(request)),
        ])
        .with_max_tokens(max_tokens);

        let response = model.complete(completion).await?;
        let mut verdict = parse_verdict(&response.content)?;
        let max_findings = if self.max_findings == 0 {
            DEFAULT_MAX_FINDINGS
        } else {
            self.max_findings
        };
        verdict.findings.truncate(max_findings);
        verdict.model = self.name().to_string();
        Ok(verdict)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use zf_core::Result as CoreResult;
    use zf_model::{CompletionResponse, FakeModel};

    use super::*;
    use crate::decision::Decision;

    /// A client that records what the reviewer sent, so the prompt can be
    /// checked without a live model.
    struct Recorder(Mutex<Vec<CompletionRequest>>);

    #[async_trait]
    impl zf_model::ModelClient for Recorder {
        async fn complete(&self, request: CompletionRequest) -> CoreResult<CompletionResponse> {
            self.0
                .lock()
                .map_err(|_| zf_core::ZfError::Model("recorder poisoned".into()))?
                .push(request);
            Ok(CompletionResponse::text(
                r#"{"decision":"approve","summary":"no problems"}"#,
            ))
        }
    }

    #[tokio::test]
    async fn sends_the_run_and_parses_the_answer() {
        let fake = Arc::new(FakeModel::new(vec![CompletionResponse::text(
            "```json\n{\"decision\":\"approve\",\"summary\":\"no problems\"}\n```",
        )]));
        let reviewer = ModelReviewer::new(fake).with_label("guardian");
        let request = Request {
            task: "fix the build".into(),
            output: "fixed".into(),
            files: vec!["src/main.rs".into()],
            diff: "--- a/src/main.rs\n+++ b/src/main.rs\n".into(),
            ..Request::default()
        };

        let verdict = reviewer.review(&request).await.unwrap();
        assert_eq!(verdict.decision, Decision::Approve);
        assert_eq!(verdict.model, "guardian");
    }

    #[tokio::test]
    async fn the_prompt_carries_the_task_and_bounds_the_call() {
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        let reviewer = ModelReviewer {
            model: Some(recorder.clone()),
            max_tokens: 64,
            ..ModelReviewer::default()
        };
        reviewer
            .review(&Request::new("fix the build"))
            .await
            .unwrap();

        let sent = recorder.0.lock().unwrap();
        let request = sent.first().expect("one call");
        assert_eq!(request.max_tokens, Some(64));
        assert_eq!(request.messages.len(), 2);
        assert_eq!(request.messages[0].content, REVIEW_PROMPT);
        assert!(request.messages[1].content.contains("fix the build"));
    }

    #[tokio::test]
    async fn a_missing_or_failing_model_is_an_error() {
        let error = ModelReviewer::default()
            .review(&Request::default())
            .await
            .unwrap_err();
        assert!(matches!(error, ReviewError::MissingModel));

        let exhausted = ModelReviewer::new(Arc::new(FakeModel::new(vec![])));
        assert!(exhausted.review(&Request::default()).await.is_err());

        let unparsable =
            ModelReviewer::new(Arc::new(FakeModel::new(vec![CompletionResponse::text(
                "looks fine to me",
            )])));
        assert!(unparsable.review(&Request::default()).await.is_err());
    }
}
