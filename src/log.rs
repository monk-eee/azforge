//! Log lines go to stderr on a thread of their own, so that nobody waits for a
//! pipe that nobody reads.

use azuniverse_runtime::{DroppedLines, LogWriter, PanicGuard};
use std::{
    fmt::Debug,
    io::{self, Write},
    sync::LazyLock,
};
use tracing::{Event, Metadata, Subscriber, field::Field};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

/// None when there is no thread to write; then nothing is logged.
static STDERR: LazyLock<Option<LogWriter>> =
    LazyLock::new(|| LogWriter::start(io::stderr(), missing).ok());

fn missing(dropped: &DroppedLines) -> String {
    match dropped.failure {
        None => format!(
            "dropped {} log lines because nobody read them fast enough\n",
            dropped.lines
        ),
        Some(_) => format!("{dropped}\n"),
    }
}

pub fn line(text: impl Into<String>) {
    if let Some(log) = &*STDERR {
        // The writer takes whole lines, so add the line break first.
        let _ = log.clone().write_all((text.into() + "\n").as_bytes());
    }
}

/// Waits until everything logged so far is written, but not for long. Call it
/// last: writing to stderr directly could wait for a full pipe again.
pub fn flush() {
    if let Some(log) = &*STDERR
        && let Err(error) = log.drain()
    {
        // Some lines may be lost. Queue the reason behind them instead of
        // waiting for stderr; the exit code stays the same.
        line(error.to_string());
    }
}

/// Rust reports a panic straight to stderr, and would wait there as well.
pub fn catch_panics() {
    if let Some(log) = &*STDERR {
        log.catch_panics();
    }
}

/// Keeps Azforge running after a panic in one request or connection. Anywhere
/// else, a panic still stops it.
pub static GUARD: LazyLock<PanicGuard> =
    LazyLock::new(|| PanicGuard::new(|panic| line(panic.to_string())));

/// Two parts of the shared code report through `tracing`: the HTTPS listener
/// when it can't accept clients, and the one that keeps other users out of files
/// when it can't. The listener also reports every failed handshake, with the
/// client's address. Those are the client's problem and would fill the log.
struct Shared;

impl<S: Subscriber> Layer<S> for Shared {
    fn enabled(&self, event: &Metadata<'_>, _: Context<'_, S>) -> bool {
        match event.target() {
            "azuniverse_runtime::tls_listener" => event.fields().field("peer").is_none(),
            target => target == PRIVATE_FILES,
        }
    }

    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let private = event.metadata().target() == PRIVATE_FILES;
        event.record(&mut |field: &Field, value: &dyn Debug| match field.name() {
            "message" if private => line(format!("Warning: {value:?}")),
            "error" if !private => line(format!("listener accept failed ({value:?}); retrying")),
            _ => {}
        });
    }
}

const PRIVATE_FILES: &str = "azuniverse_runtime::private_files";

pub fn catch_shared_reports() {
    // Fails only if this was called before.
    let _ = tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Shared));
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Runs itself again, because the panic hook belongs to the whole process.
    #[test]
    fn a_panic_nobody_reads_does_not_block() {
        const CHILD: &str = "LOG_TEST_PANICS";
        if std::env::var_os(CHILD).is_some() {
            catch_panics();
            // More than a pipe holds.
            let thread = std::thread::spawn(|| panic!("{}", "x".repeat(1 << 18)));
            assert!(thread.join().is_err());
            return;
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "log::tests::a_panic_nobody_reads_does_not_block"])
            .arg("--nocapture")
            .env(CHILD, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            if started.elapsed() > Duration::from_secs(30) {
                child.kill().unwrap();
                panic!("the panic waited for its pipe");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(child.wait().unwrap().success());
    }
}
