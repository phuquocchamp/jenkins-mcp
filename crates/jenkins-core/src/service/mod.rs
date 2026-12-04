mod diagnose;
mod logs;
mod read;
mod stages;
pub(crate) mod watch;
pub(crate) mod write;

/// Text above this size is cut so one tool result stays small.
pub(crate) const OUTPUT_CAP: usize = 64 * 1024;
