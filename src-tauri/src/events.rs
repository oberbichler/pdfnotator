//! Events sent from the backend to the viewer UI. The sinks and the shared
//! [`Emitter`] come from notator-core.

#[cfg(test)]
pub use notator_core::events::RecordingSink;
pub use notator_core::events::{Emitter, EventSink};

/// Event names shared with the frontend (`src/backend.ts`), besides the
/// core's `feedback-delivered` and `agent-message`.
pub mod name {
    #[cfg(test)]
    pub use notator_core::events::name::{AGENT_MESSAGE, FEEDBACK_DELIVERED};

    /// A document was opened (or re-opened) — payload `{ doc, path, version }`.
    pub const PDF_OPENED: &str = "pdf-opened";
    /// The PDF on disk changed — payload `{ doc, path, version }`.
    pub const PDF_CHANGED: &str = "pdf-changed";
    /// A document tab was closed — payload `{ doc }`.
    pub const DOC_CLOSED: &str = "doc-closed";
    /// The UI should switch to this tab — payload `{ doc }`.
    pub const FOCUS: &str = "focus";
    /// Typst finished a compile — payload `{ doc, ok, error }`.
    pub const COMPILE: &str = "compile";
    /// Server / agent status changed — payload [`crate::session::Status`].
    pub const STATUS: &str = "status";
}
