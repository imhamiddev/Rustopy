//! Single-instance plumbing: the first Rustopy process listens on a local
//! socket (a named pipe on Windows); later launches hand their request over
//! and exit.

use interprocess::local_socket::{prelude::*, GenericNamespaced, ListenerOptions, Stream};
use rustopy_core::JobKind;
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;

const SOCKET_NAME: &str = "rustopy-ipc-v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Start (or extend) a transfer.
    Transfer { kind: JobKind, dest: PathBuf, sources: Vec<PathBuf> },
    /// Bring every Rustopy window to the front.
    Show,
    Settings,
    Quit,
}

fn socket_name(suffix: &str) -> io::Result<interprocess::local_socket::Name<'static>> {
    use interprocess::local_socket::ToNsName;
    format!("{SOCKET_NAME}{suffix}").to_ns_name::<GenericNamespaced>()
}

/// Sends `request` to a running instance. `Err` means nobody is listening.
pub fn send(request: &Request) -> io::Result<()> {
    send_to("", request)
}

fn send_to(suffix: &str, request: &Request) -> io::Result<()> {
    let mut stream = Stream::connect(socket_name(suffix)?)?;
    let mut line = serde_json::to_string(request).map_err(io::Error::other)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

/// Starts listening on a background thread; `handler` is called for every
/// request that arrives. Fails if another instance already owns the socket.
pub fn listen<F>(handler: F) -> io::Result<()>
where
    F: Fn(Request) + Send + 'static,
{
    listen_on("", handler)
}

fn listen_on<F>(suffix: &str, handler: F) -> io::Result<()>
where
    F: Fn(Request) + Send + 'static,
{
    let listener = ListenerOptions::new().name(socket_name(suffix)?).create_sync()?;
    std::thread::Builder::new().name("rustopy-ipc".into()).spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let mut reader = BufReader::new(conn);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() {
                match serde_json::from_str::<Request>(line.trim()) {
                    Ok(request) => handler(request),
                    Err(e) => tracing::warn!(error = %e, "ignoring malformed IPC message"),
                }
            }
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn request_json_is_stable() {
        let r = Request::Transfer {
            kind: JobKind::Move,
            dest: PathBuf::from("D:/out"),
            sources: vec![PathBuf::from("C:/a.txt")],
        };
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains(r#""cmd":"transfer""#));
        assert!(json.contains(r#""kind":"move""#));
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), r);
        assert_eq!(serde_json::to_string(&Request::Show).unwrap(), r#"{"cmd":"show"}"#);
    }

    #[test]
    fn requests_reach_the_listener() {
        let suffix = format!("-test-{}", std::process::id());
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        listen_on(&suffix, move |r| {
            tx.lock().unwrap().send(r).unwrap();
        })
        .unwrap();

        let req = Request::Transfer {
            kind: JobKind::Copy,
            dest: PathBuf::from("/tmp/dest"),
            sources: vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")],
        };
        send_to(&suffix, &req).unwrap();
        send_to(&suffix, &Request::Quit).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), req);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Request::Quit);
    }

    #[test]
    fn sending_without_a_listener_fails() {
        assert!(send_to("-nobody-home", &Request::Show).is_err());
    }
}
