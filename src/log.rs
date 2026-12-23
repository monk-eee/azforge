//! Writes log lines on a thread of their own, so that nobody waits for a pipe
//! that nobody reads. The queue works like the one in Azuifer.

use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// What may wait. When it is full, lines are dropped and counted until half of
/// it is written, so a slow reader gets a few long gaps, not a notice per line.
const WAITING_BYTES: usize = 1 << 20;
/// How long a stopping server waits for the last lines to be written.
const FLUSH_LIMIT: Duration = Duration::from_secs(1);

static STDERR: LazyLock<Log> = LazyLock::new(|| Log::start(io::stderr(), WAITING_BYTES));

pub fn line(text: impl Into<String>) {
    STDERR.push(text.into());
}

/// Waits until everything logged so far is written, but not for long. Call it
/// last: writing to stderr directly could wait for a full pipe again.
pub fn flush() {
    STDERR.flush();
}

/// Rust reports a panic straight to stderr, and would wait there as well.
pub fn catch_panics() {
    std::panic::set_hook(Box::new(|panic| {
        let trace = std::backtrace::Backtrace::capture();
        if trace.status() == std::backtrace::BacktraceStatus::Captured {
            line(format!("{panic}\n{trace}"));
        } else {
            line(panic.to_string());
        }
        // A panic here ends the process without returning to main.
        if std::thread::current().name() == Some("main") {
            flush();
        }
    }));
}

enum Entry {
    Line(String),
    /// Stands where the dropped lines would have been.
    Dropped(u64),
}

impl Entry {
    fn cost(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Line(text) => text.len(),
                Self::Dropped(_) => 0,
            }
    }
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Entry>,
    bytes: usize,
    /// Entries ever queued and ever written, so a flush knows what to wait for.
    queued: u64,
    written: u64,
}

struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
    limit: usize,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_to(&self, mut output: impl Write) {
        let mut queue = self.lock();
        loop {
            let Some(entry) = queue.waiting.pop_front() else {
                queue = self
                    .changed
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            queue.bytes -= entry.cost();
            drop(queue);
            let text = match entry {
                Entry::Line(text) => format!("{text}\n"),
                Entry::Dropped(lines) => {
                    format!("dropped {lines} log lines because nobody read them fast enough\n")
                }
            };
            // There is nowhere left to report a failed write.
            let _ = output
                .write_all(text.as_bytes())
                .and_then(|()| output.flush());
            queue = self.lock();
            queue.written += 1;
            self.changed.notify_all();
        }
    }
}

/// None when there is no thread to write; then nothing is logged.
struct Log(Option<Arc<Shared>>);

impl Log {
    fn start(output: impl Write + Send + 'static, limit: usize) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            changed: Condvar::new(),
            limit,
        });
        let writer = shared.clone();
        // Not part of the runtime, because it may block for ever.
        let thread = std::thread::Builder::new()
            .name("azforge-log".into())
            .spawn(move || writer.write_to(output));
        Self(thread.is_ok().then_some(shared))
    }

    fn push(&self, text: String) {
        let Some(shared) = &self.0 else { return };
        let entry = Entry::Line(text);
        let mut queue = shared.lock();
        let room = queue.waiting.is_empty() || queue.bytes + entry.cost() <= shared.limit;
        let half_empty = queue.bytes <= shared.limit / 2;
        let entry = match queue.waiting.back_mut() {
            Some(Entry::Dropped(lines)) if !(room && half_empty) => {
                *lines += 1;
                return;
            }
            _ if room => entry,
            _ => Entry::Dropped(1),
        };
        queue.bytes += entry.cost();
        queue.queued += 1;
        queue.waiting.push_back(entry);
        drop(queue);
        shared.changed.notify_all();
    }

    fn flush(&self) {
        let Some(shared) = &self.0 else { return };
        let queue = shared.lock();
        let last = queue.queued;
        let _ = shared
            .changed
            .wait_timeout_while(queue, FLUSH_LIMIT, |queue| queue.written < last);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    /// Holds up every write until `wait` returns.
    struct Output<W> {
        wait: W,
        written: Arc<Mutex<String>>,
    }

    impl<W: FnMut()> Write for Output<W> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            (self.wait)();
            let text = std::str::from_utf8(data).unwrap();
            self.written.lock().unwrap().push_str(text);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn start(wait: impl FnMut() + Send + 'static, lines: usize) -> (Log, impl Fn() -> String) {
        let written = Arc::new(Mutex::new(String::new()));
        let output = Output {
            wait,
            written: written.clone(),
        };
        let limit = lines * Entry::Line("line 0000".into()).cost();
        let log = Log::start(output, limit);
        (log, move || written.lock().unwrap().clone())
    }

    fn dropped(text: &str) -> usize {
        text.lines()
            .filter_map(|line| line.strip_prefix("dropped "))
            .map(|rest| rest.split(' ').next().unwrap().parse::<usize>().unwrap())
            .sum()
    }

    #[test]
    fn an_unread_log_drops_lines_and_says_so_where_they_are_missing() {
        let (permit, permits) = channel::<()>();
        let blocked = move || {
            let _ = permits.recv();
        };
        let (log, read) = start(blocked, 4);
        for number in 0..100 {
            log.push(format!("line {number:04}"));
        }
        let started = std::time::Instant::now();
        log.flush();
        assert!(started.elapsed() >= FLUSH_LIMIT && read().is_empty());
        // From here on every write succeeds at once.
        drop(permit);
        log.flush();
        log.push("later".into());
        log.flush();
        let text = read();
        let kept = text.lines().filter(|l| l.starts_with("line ")).count();
        // The writer may have taken one line before the queue filled up.
        assert!((4..=5).contains(&kept), "{text}");
        assert_eq!(dropped(&text), 100 - kept, "{text}");
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[kept].starts_with("dropped "), "{text}");
        assert_eq!(lines[kept + 1..], ["later"], "{text}");
    }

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

    #[test]
    fn a_flush_finishes_a_full_queue_for_a_slow_reader() {
        let (log, read) = start(|| std::thread::sleep(Duration::from_millis(2)), 20);
        for number in 0..100 {
            log.push(format!("line {number:04}"));
        }
        log.flush();
        let text = read();
        let kept = text.lines().filter(|l| l.starts_with("line ")).count();
        assert!(kept >= 20 && dropped(&text) > 0, "{text}");
        assert_eq!(kept + dropped(&text), 100, "{text}");
    }
}
