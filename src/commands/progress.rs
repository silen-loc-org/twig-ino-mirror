//! What the CLI tells the user while a release runs.
//!
//! In a terminal this prints the usual lines. With `--events json` every
//! message becomes one JSON object per line on stdout, so another program (the
//! Ino console) can show the same progress. The release logic itself is the
//! same in both modes.

use std::{
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde_json::{Map, Value, json};

const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

static EVENTS_JSON: AtomicBool = AtomicBool::new(false);
/// Keeps each JSON line whole when output from several threads is emitted.
static EVENT_WRITER: Mutex<()> = Mutex::new(());

/// Selects JSON events on stdout instead of terminal messages.
pub fn set_events_json(enabled: bool) {
    EVENTS_JSON.store(enabled, Ordering::Relaxed);
}

fn events_json() -> bool {
    EVENTS_JSON.load(Ordering::Relaxed)
}

fn emit(event: &Value) {
    let _guard = EVENT_WRITER.lock().unwrap_or_else(PoisonError::into_inner);
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{event}");
    let _ = stdout.flush();
}

/// Prints what is starting next, for stages whose own output may be quiet.
pub fn step(message: &str) {
    if events_json() {
        emit(&json!({ "type": "step", "message": message }));
    } else {
        println!("{message}...");
    }
}

/// Reports something the user should know, without stopping the release.
pub fn notice(message: &str) {
    if events_json() {
        emit(&json!({ "type": "notice", "message": message }));
    } else {
        println!("{message}");
    }
}

/// Reports the release outcome. `details` holds the structured fields that
/// go with the terminal sentence.
pub fn done(message: &str, details: Value) {
    if events_json() {
        let mut event = Map::new();
        event.insert("type".to_owned(), json!("done"));
        event.insert("message".to_owned(), json!(message));
        if let Value::Object(fields) = details {
            event.extend(fields);
        }
        emit(&Value::Object(event));
    } else {
        println!("{message}");
    }
}

/// Reports a failure in JSON mode. Terminal mode prints the error itself.
pub fn error(message: &str) {
    if events_json() {
        emit(&json!({ "type": "error", "message": message }));
    }
}

/// Runs one command of a release step. In a terminal its output goes straight
/// to the terminal. With events, each line of its output is sent as an
/// `output` event, so the JSON stream stays intact.
pub fn run_command(command: &mut Command) -> io::Result<ExitStatus> {
    if !events_json() {
        return command.status();
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    thread::scope(|scope| {
        if let Some(stdout) = stdout {
            scope.spawn(move || relay(stdout, "stdout"));
        }
        if let Some(stderr) = stderr {
            scope.spawn(move || relay(stderr, "stderr"));
        }
    });
    child.wait()
}

fn relay(source: impl Read, stream: &str) {
    for line in BufReader::new(source).lines() {
        let Ok(line) = line else { break };
        emit(&json!({ "type": "output", "stream": stream, "line": line }));
    }
}

/// Shows that a long wait is running until it is dropped. On a terminal the
/// message animates on stderr and is cleared when the wait ends. Otherwise the
/// message is printed once, so logs still show what started.
pub struct Spinner {
    done: Option<Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl Spinner {
    pub fn start(message: impl Into<String>) -> Self {
        let message = message.into();
        if events_json() {
            step(&message);
            return Self {
                done: None,
                handle: None,
            };
        }
        if !io::stderr().is_terminal() {
            println!("{message}...");
            return Self {
                done: None,
                handle: None,
            };
        }

        let (done, stopped) = mpsc::channel();
        let handle = thread::spawn(move || {
            for frame in FRAMES.iter().cycle() {
                eprint!("\r{frame} {message}...");
                let _ = io::stderr().flush();
                match stopped.recv_timeout(Duration::from_millis(80)) {
                    Err(RecvTimeoutError::Timeout) => {}
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            eprint!("\r\x1b[2K");
            let _ = io::stderr().flush();
        });
        Self {
            done: Some(done),
            handle: Some(handle),
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.done.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
