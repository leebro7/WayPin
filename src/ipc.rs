//! Single-instance IPC over a Unix socket in `$XDG_RUNTIME_DIR/waypin`.
//!
//! The daemon listens; CLI invocations send one-line commands like `capture`,
//! `pin-clipboard`, `pick-color`, `history`, `settings`, `quit`.

use crate::config;
use anyhow::{Context, Result, anyhow};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

pub fn socket_path() -> PathBuf {
    config::ipc_socket_path()
}

/// Send a command to a running daemon. Returns the daemon's reply line.
pub fn send(command: &str) -> Result<String> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path)
        .with_context(|| format!("no running waypin daemon at {}", path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    writeln!(stream, "{command}").context("writing IPC command")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).context("reading IPC reply")?;
    let line = line.trim().to_string();
    if let Some(rest) = line.strip_prefix("ERR ") {
        return Err(anyhow!("{rest}"));
    }
    Ok(line.strip_prefix("OK ").unwrap_or(&line).to_string())
}

/// Is a daemon currently listening?
pub fn is_running() -> bool {
    UnixStream::connect(socket_path()).is_ok()
}

/// Start the IPC listener thread. Every received command line is passed to
/// `on_command` (which should hand it to the event loop), and the client gets
/// an immediate acknowledgement.
pub fn spawn_server<F>(on_command: F) -> Result<()>
where
    F: Fn(String) + Send + Sync + 'static,
{
    let path = socket_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if path.exists() {
        // Stale socket from a previous crash.
        if UnixStream::connect(&path).is_err() {
            let _ = std::fs::remove_file(&path);
        } else {
            return Err(anyhow!("another waypin daemon is already running"));
        }
    }
    let listener = UnixListener::bind(&path)
        .with_context(|| format!("binding IPC socket {}", path.display()))?;
    let on_command = std::sync::Arc::new(on_command);
    std::thread::Builder::new()
        .name("waypin-ipc".into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(stream) = conn else { continue };
                let cb = on_command.clone();
                std::thread::spawn(move || handle_client(stream, cb));
            }
        })
        .context("spawning IPC thread")?;
    Ok(())
}

fn handle_client<F>(stream: UnixStream, on_command: std::sync::Arc<F>)
where
    F: Fn(String) + Send + Sync + 'static,
{
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let cmd = line.trim().to_string();
    if cmd.is_empty() {
        return;
    }
    match cmd.as_str() {
        "ping" => {
            let _ = writeln!(writer, "OK pong");
        }
        "quit" => {
            let _ = writeln!(writer, "OK quitting");
            on_command(cmd);
        }
        _ => {
            (on_command.as_ref())(cmd);
            let _ = writeln!(writer, "OK queued");
        }
    }
}

/// Remove the socket file (called on clean shutdown).
pub fn cleanup() {
    let _ = std::fs::remove_file(socket_path());
}
