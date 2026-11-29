//! Terminal and agent safe-output sanitization for untrusted external text.
//!
//! Delegates to [`bitefoundry_runtime::safe_text`].

pub use bitefoundry_runtime::safe_text::{sanitize_terminal_inline, sanitize_terminal_text};
