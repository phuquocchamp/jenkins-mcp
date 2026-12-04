use std::fmt;

use serde::Serialize;

/// Error category, stable for callers (the model reads it in tool errors).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Code {
    Config,
    Usage,
    PolicyDenied,
    NeedsConfirmation,
    NotFound,
    Unauthorized,
    Forbidden,
    Conflict,
    Upstream,
    Cancelled,
}

/// Errors from the core. Messages never contain the token.
#[derive(Debug, Clone, Serialize)]
pub struct CoreError {
    pub code: Code,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl CoreError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            retryable: false,
            details: None,
        }
    }
    pub fn config(m: impl Into<String>) -> Self {
        Self::new(Code::Config, m)
    }
    pub fn usage(m: impl Into<String>) -> Self {
        Self::new(Code::Usage, m)
    }
    pub fn not_found(m: impl Into<String>) -> Self {
        Self::new(Code::NotFound, m)
    }
    pub fn denied(m: impl Into<String>) -> Self {
        Self::new(Code::PolicyDenied, m)
    }
    pub fn upstream(m: impl Into<String>) -> Self {
        Self::new(Code::Upstream, m)
    }

    pub fn hint(mut self, h: impl Into<String>) -> Self {
        self.hint = Some(h.into());
        self
    }
    /// Sets the hint only when none is set yet.
    pub fn hint_if_none(mut self, code: Code, h: &str) -> Self {
        if self.code == code && self.hint.is_none() {
            self.hint = Some(h.to_owned());
        }
        self
    }
    pub fn retryable(mut self, r: bool) -> Self {
        self.retryable = r;
        self
    }
    pub fn details(mut self, d: impl Serialize) -> Self {
        self.details = serde_json::to_value(d).ok();
        self
    }
    pub fn is(&self, code: Code) -> bool {
        self.code == code
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(h) = &self.hint {
            write!(f, " (hint: {h})")?;
        }
        Ok(())
    }
}

impl std::error::Error for CoreError {}

pub type Result<T, E = CoreError> = std::result::Result<T, E>;
