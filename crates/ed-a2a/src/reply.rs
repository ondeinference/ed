//! A product's say over how a finished turn is reported.

use a2a::Part;

/// How a turn ended.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplyOutcome {
    /// The model answered. The text may be empty.
    Completed(String),
    /// The model refused. The text is whatever it said first.
    Refused(String),
    /// The turn, or the session it needed, failed. The text is the error.
    Failed(String),
}

/// What a [`ReplyHook`] is told.
#[derive(Debug, Clone)]
pub struct ReplyInput {
    /// The caller's text that started the turn.
    pub prompt: String,
    pub outcome: ReplyOutcome,
}

/// Rewrites a finished turn, for an agent whose answer has a contract of its own: a data part
/// next to the text, or a safe default where a failed task would be read as "no objection".
///
/// With a hook set, the model's text is not streamed as it arrives, because the hook has not
/// seen it yet. A cancelled task never reaches the hook.
pub trait ReplyHook: Send + Sync {
    /// The parts of the reply artifact, which completes the task. `None` reports the turn as
    /// it would be without a hook. An error fails the task without the model's text. Called on a
    /// blocking thread.
    fn reply(&self, input: ReplyInput) -> Result<Option<Vec<Part>>, String>;
}
