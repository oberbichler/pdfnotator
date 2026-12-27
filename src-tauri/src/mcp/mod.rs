//! pdfnotator's part of the agent connection: its own tool `open_pdf` and the
//! texts agents see (instructions, the review prompt, rendered feedback).
//! Protocol, transports and the standard tools come from notator-core.

pub mod text;
pub mod tools;
