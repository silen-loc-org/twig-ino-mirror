use std::{
    io::{self, IsTerminal, Write},
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::Duration,
};

const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Prints what is starting next, for stages whose own output may be quiet.
pub fn step(message: &str) {
    println!("{message}...");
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
