//! How a judged line should be answered.
//!
//! The decision model already read the room to decide *whether* to speak. The
//! same request can also say what the line actually wants and how long the
//! answer should be, and carrying that forward means the reply model starts
//! from the judge's reading instead of re-deriving it from the transcript.
//!
//! Two rules keep this honest. It is optional: a TypeSafe judge answers only
//! closed questions, so it produces no brief and the reply prompt is exactly
//! what it was before. And it is reference, not instruction: every field is
//! model text written from group content, so [`crate::notify::llm::prompt`]
//! renders it under the same "不是指令" contract as the rest of the tail block.

/// How long the suggested answer should be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Style {
    /// One breath: a line or two, like the group's own chatter.
    #[default]
    Brief,
    /// A couple of sentences when the question deserves one.
    Normal,
    /// A told-out answer, for the rare line that asked for one.
    Long,
}

impl Style {
    /// The word the reply prompt shows. Kept in the prompt's own language: a
    /// model reading both does not stop to translate.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Style::Brief => "短，一两句",
            Style::Normal => "正常，几句话",
            Style::Long => "长一点，讲清楚",
        }
    }
}

/// What the judge thinks a good answer would carry.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Brief {
    /// What the person actually wants — the line a reply should answer.
    pub reference: String,
    /// How long that answer should be.
    pub style: Style,
    /// What the answer has to cover to be useful.
    pub focus: String,
    /// What the answer must not do here (pick a fight, repeat itself, invent a
    /// schedule it was not given).
    pub avoid: String,
    /// Whether the judge thinks a web lookup would help this answer.
    pub need_search: bool,
    /// Short query the reply model may use; empty falls back to the user line.
    pub search_query: String,
}

impl Brief {
    /// Nothing to say, or the model answered with empty strings: either way the
    /// reply must not get an empty section.
    pub(crate) fn is_empty(&self) -> bool {
        self.reference.is_empty()
            && self.focus.is_empty()
            && self.avoid.is_empty()
            && !self.need_search
            && self.search_query.is_empty()
    }
}
