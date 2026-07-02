//! A deterministic, in-process mock [`ModelProvider`].
//!
//! Used by the CLI headless integration tests (and any embedding consumer
//! that wants a zero-network smoke provider). It makes **no HTTP calls** and
//! reads **no API key** — the whole point is CI-safety: the test suite must
//! not depend on `OPENROUTER_API_KEY` or network reachability.
//!
//! The reply is deterministic and *self-describing*: it echoes the number of
//! user messages seen this turn and a snippet of the most recent one. That lets
//! the headless resume test assert — without parsing free-form model output —
//! that a second invocation with the same `--session` actually fed turn-1
//! history to the model (the count grows).
//!
//! An optional artificial delay (`FLUERS_MOCK_DELAY_MS`) lets the timeout-path
//! test exercise exit code `124` deterministically (delay ≫ `--turn-timeout-ms`).

use std::time::Duration;

use async_trait::async_trait;

use fluers_core::message::{AgentMessage, ContentBlock, Role};
use fluers_core::model::{
    Model, ModelProvider, ModelRequest, ModelResponse, StreamEvent, StreamEventStream,
};
use fluers_core::Result;

/// Environment variable overriding the mock's artificial per-turn delay, in
/// milliseconds. Defaults to none (instant replies).
pub const MOCK_DELAY_ENV: &str = "FLUERS_MOCK_DELAY_MS";

/// A deterministic, network-free provider for tests and embedding smoke runs.
///
/// See the [module docs](self) for the reply format and delay knob.
#[derive(Debug, Clone)]
pub struct MockProvider {
    /// Artificial delay applied before each reply (for timeout tests).
    delay: Option<Duration>,
}

impl MockProvider {
    /// Create a mock provider with no artificial delay.
    ///
    /// Reads [`MOCK_DELAY_ENV`] at construction so the CLI integration test can
    /// slow the provider down without a dedicated CLI flag (keeping the
    /// headless argv surface minimal). A missing/unparseable value means
    /// "no delay".
    #[must_use]
    pub fn new() -> Self {
        Self {
            delay: std::env::var(MOCK_DELAY_ENV)
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|&ms| ms > 0)
                .map(Duration::from_millis),
        }
    }

    /// Create a mock provider with an explicit artificial delay.
    #[must_use]
    pub fn with_delay(delay: Duration) -> Self {
        Self {
            delay: Some(delay).filter(|d| !d.is_zero()),
        }
    }

    /// Build the deterministic assistant reply for a request.
    ///
    /// Shape: `[fluers-mock] user_messages=N; last="<snippet>"`, where `N` is
    /// the count of user messages in the conversation and `<snippet>` is a
    /// short, newline-stripped prefix of the last user message. `N` growing
    /// across resumptions is the resume proof.
    fn reply(request: &ModelRequest) -> String {
        let user_msgs: Vec<&AgentMessage> = request
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .collect();
        let last_user_text = user_msgs
            .last()
            .and_then(|m| {
                m.content.iter().find_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
            })
            .unwrap_or("");
        // Collapse whitespace/newlines so the assertion is line-stable.
        let snippet: String = last_user_text
            .chars()
            .take(40)
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
        format!(
            "[fluers-mock] user_messages={}; last=\"{snippet}\"",
            user_msgs.len()
        )
    }

    /// Apply the configured delay (used by both `invoke` and `stream`).
    async fn maybe_delay(&self) {
        if let Some(delay) = self.delay {
            tokio::time::sleep(delay).await;
        }
    }
}

impl Default for MockProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ModelProvider for MockProvider {
    async fn invoke(&self, request: ModelRequest) -> Result<ModelResponse> {
        self.maybe_delay().await;
        let text = Self::reply(&request);
        // Touch the model id so unused-field/param lints stay quiet and the
        // reply is self-consistent if a caller inspects it.
        let _ = &request.model;
        let _ = Model::new("fluers/mock");
        Ok(ModelResponse {
            messages: vec![AgentMessage {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text }],
            }],
        })
    }

    fn stream(&self, request: ModelRequest) -> StreamEventStream {
        // Mirror `invoke` exactly, but emit the reply as `TextDelta` chunks
        // followed by `Done` — so headless streaming mode is exercised by the
        // same mock. The delay is applied inside the stream so the timeout
        // test path (which forces streaming) observes it.
        let delay = self.delay;
        let text = Self::reply(&request);
        let _ = &request.model;
        Box::pin(async_stream::stream! {
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            // Emit in word chunks so the headless test can assert delta-shaped
            // output without depending on exact chunk boundaries.
            let mut first = true;
            for word in text.split(' ') {
                if first {
                    first = false;
                } else {
                    yield Ok(StreamEvent::TextDelta(" ".into()));
                }
                yield Ok(StreamEvent::TextDelta(word.to_string()));
            }
            yield Ok(StreamEvent::Done);
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use fluers_core::tool::ToolDefinition;
    use futures::stream::StreamExt;

    fn user_msg(text: &str) -> AgentMessage {
        AgentMessage {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    fn request(msgs: Vec<AgentMessage>) -> ModelRequest {
        ModelRequest {
            model: Model::new("fluers/mock"),
            messages: msgs,
            tools: Vec::<ToolDefinition>::new(),
            thinking: fluers_core::thinking::ThinkingLevel::default(),
            params: std::collections::BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn invoke_echoes_user_message_count() {
        let provider = MockProvider::new();
        let resp = provider
            .invoke(request(vec![user_msg("hello world")]))
            .await
            .unwrap();
        let text = match &resp.messages[0].content[0] {
            ContentBlock::Text { text } => text.as_str(),
            _ => unreachable!("mock always emits text"),
        };
        assert!(text.contains("user_messages=1"), "got: {text}");
        assert!(text.contains("last=\"hello world\""), "got: {text}");
    }

    #[tokio::test]
    async fn invoke_count_grows_with_history() {
        // Proves the resume contract: feeding prior history raises the count.
        let provider = MockProvider::new();
        let resp = provider
            .invoke(request(vec![user_msg("turn one"), user_msg("turn two")]))
            .await
            .unwrap();
        let text = match &resp.messages[0].content[0] {
            ContentBlock::Text { text } => text.as_str(),
            _ => unreachable!("mock always emits text"),
        };
        assert!(text.contains("user_messages=2"), "got: {text}");
    }

    #[tokio::test]
    async fn stream_emits_text_then_done() {
        let provider = MockProvider::new();
        let mut s = provider.stream(request(vec![user_msg("hi")]));
        let mut collected = String::new();
        let mut saw_done = false;
        while let Some(ev) = s.next().await {
            match ev.unwrap() {
                StreamEvent::TextDelta(t) => collected.push_str(&t),
                StreamEvent::Done => saw_done = true,
                _ => {}
            }
        }
        assert!(saw_done, "stream must emit Done");
        assert!(collected.contains("user_messages=1"), "got: {collected}");
    }
}
