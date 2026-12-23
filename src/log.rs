//! Log lines go to stderr on a thread of their own, so that nobody waits for a
//! pipe that nobody reads.

use azuniverse_runtime::LogWriter;
use std::{
    io::{self, Write},
    sync::LazyLock,
};

/// None when there is no thread to write; then nothing is logged.
static STDERR: LazyLock<Option<LogWriter>> =
    LazyLock::new(|| LogWriter::start(io::stderr(), |dropped| format!("{dropped}\n")).ok());

pub fn line(text: impl Into<String>) {
    if let Some(log) = &*STDERR {
        // The writer takes whole lines, so add the line break first.
        let _ = log.clone().write_all((text.into() + "\n").as_bytes());
    }
}

/// Waits until everything logged so far is written, but not for long. Call it
/// last: writing to stderr directly could wait for a full pipe again.
pub fn flush() {
    if let Some(log) = &*STDERR {
        log.drain();
    }
}

/// Rust reports a panic straight to stderr, and would wait there as well.
pub fn catch_panics() {
    if let Some(log) = &*STDERR {
        log.catch_panics();
    }
}
