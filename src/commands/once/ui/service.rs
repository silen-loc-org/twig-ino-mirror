//! Background control for the local console. `start` runs `ui run` as a
//! detached process and `stop` ends it. The PID, port and log live in the Ino
//! state directory, so no root access or service manager is needed.

use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{open_browser, prepare};
use crate::commands::once::cli::ServerUiArgs;

const PID_FILE: &str = "console.pid";
const LOG_FILE: &str = "console.log";
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

pub fn start(args: &ServerUiArgs) -> Result<(), Box<dyn Error>> {
    require_unix()?;
    let dir = state_dir()?;
    fs::create_dir_all(&dir)?;
    let pid_path = dir.join(PID_FILE);
    if let Some(record) = running_record(&pid_path)? {
        println!(
            "Ino console is already running at {} (pid {})",
            console_url(record.port),
            record.pid
        );
        return Ok(());
    }

    let (server, api_key) = prepare(args)?;
    let log_path = dir.join(LOG_FILE);
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let port = args.port.to_string();
    // The key goes through the environment, so the detached process never
    // needs to prompt for it. Only this user's processes can read it.
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            "once",
            "server",
            "ui",
            "run",
            "--server",
            server.as_str(),
            "--port",
            &port,
            "--no-open",
        ])
        .env("INO_API_KEY", api_key)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    detach(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("starting the Ino console: {error}"))?;
    let pid = child.id();
    fs::write(&pid_path, format!("{pid} {}\n", args.port))?;
    if let Err(error) = wait_until_ready(&mut child, args.port, &log_path) {
        let _ = child.kill();
        let _ = remove_pid_file(&pid_path);
        return Err(error);
    }

    let url = console_url(args.port);
    println!("Ino console running in the background at {url} (pid {pid})");
    println!("Logs: {}", log_path.display());
    println!("Stop it with `ino once server ui stop`.");
    if !args.no_open {
        open_browser(&url);
    }
    Ok(())
}

pub fn stop() -> Result<(), Box<dyn Error>> {
    require_unix()?;
    let pid_path = state_dir()?.join(PID_FILE);
    let Some(record) = running_record(&pid_path)? else {
        println!("Ino console is not running");
        return Ok(());
    };
    terminate(record.pid)?;
    wait_for_exit(record.pid)?;
    remove_pid_file(&pid_path)?;
    println!("Stopped Ino console (pid {})", record.pid);
    Ok(())
}

fn require_unix() -> Result<(), Box<dyn Error>> {
    if cfg!(unix) {
        Ok(())
    } else {
        Err("the Ino console service needs a Unix-like system; use `ino once server ui run` instead".into())
    }
}

pub(super) fn state_dir() -> Result<PathBuf, Box<dyn Error>> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("state"))
        })
        .ok_or("set HOME or XDG_STATE_HOME so Ino can keep the console state")?;
    Ok(base.join("ino"))
}

fn console_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/")
}

/// Waits until the detached console answers on its port, or reports why it
/// did not start. Another process on the port does not count as ready.
fn wait_until_ready(child: &mut Child, port: u16, log_path: &Path) -> Result<(), Box<dyn Error>> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            return Err(format!(
                "the Ino console exited before it was ready ({status}); see {}",
                log_path.display()
            )
            .into());
        }
        if console_responds(address) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the Ino console did not respond on {address} within {}s; see {}",
                READY_TIMEOUT.as_secs(),
                log_path.display()
            )
            .into());
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// Asks the console for its session route, which answers 200 only for a
/// console that is serving.
fn console_responds(address: SocketAddr) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&address, POLL_INTERVAL) else {
        return false;
    };
    if stream.set_read_timeout(Some(READY_TIMEOUT)).is_err() {
        return false;
    }
    let request =
        format!("GET /_console/session HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut status_line = [0_u8; 12];
    stream.read_exact(&mut status_line).is_ok() && &status_line == b"HTTP/1.1 200"
}

fn wait_for_exit(pid: i32) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + STOP_TIMEOUT;
    while process_exists(pid) {
        if Instant::now() >= deadline {
            return Err(format!(
                "the Ino console (pid {pid}) did not stop within {}s",
                STOP_TIMEOUT.as_secs()
            )
            .into());
        }
        thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

struct Record {
    pid: i32,
    port: u16,
}

/// Returns the recorded console when its process is still alive. A record
/// for a process that has exited is removed.
fn running_record(path: &Path) -> Result<Option<Record>, Box<dyn Error>> {
    let Some(record) = read_record(path)? else {
        return Ok(None);
    };
    if process_exists(record.pid) {
        return Ok(Some(record));
    }
    remove_pid_file(path)?;
    Ok(None)
}

fn read_record(path: &Path) -> io::Result<Option<Record>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut fields = text.split_whitespace();
    let pid = fields.next().and_then(|field| field.parse::<i32>().ok());
    let port = fields.next().and_then(|field| field.parse::<u16>().ok());
    Ok(pid
        .zip(port)
        .filter(|(pid, _)| *pid > 0)
        .map(|(pid, port)| Record { pid, port }))
}

fn remove_pid_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // A separate process group keeps terminal signals, such as Ctrl+C, away
    // from the console.
    command.process_group(0);
}

#[cfg(not(unix))]
fn detach(_command: &mut Command) {}

#[cfg(unix)]
fn terminate(pid: i32) -> io::Result<()> {
    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn terminate(_pid: i32) -> io::Result<()> {
    Err(io::Error::new(
        ErrorKind::Unsupported,
        "stopping the console needs a Unix-like system",
    ))
}

#[cfg(unix)]
fn process_exists(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(not(unix))]
fn process_exists(_pid: i32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::read_record;

    #[test]
    fn pid_file_records_the_console_process_and_port() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("console.pid");

        fs::write(&path, "4242 7878\n").unwrap();
        let record = read_record(&path).unwrap().unwrap();
        assert_eq!((record.pid, record.port), (4242, 7878));

        fs::write(&path, "not a process").unwrap();
        assert!(read_record(&path).unwrap().is_none());
        assert!(
            read_record(&directory.path().join("missing.pid"))
                .unwrap()
                .is_none()
        );
    }
}
