#![cfg_attr(windows, windows_subsystem = "windows")]

use clap::Parser;
use rustopy_app::cli::{Action, Cli};
use rustopy_app::ipc::{self, Request};
use rustopy_app::{manager, settings};
use tracing_subscriber::EnvFilter;

fn init_logging() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let dir = settings::log_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let file = tracing_appender::rolling::daily(dir, "rustopy.log");
    let (writer, guard) = tracing_appender::non_blocking(file);
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();
    Some(guard)
}

fn main() {
    let _log_guard = init_logging();

    let action = match Cli::try_parse() {
        Ok(cli) => cli.into_action(),
        Err(e) => {
            tracing::warn!(error = %e, "unrecognised command line");
            Action::Launch { background: false }
        }
    };

    let initial = match action {
        Action::Send(request) => {
            // A running instance takes the request and we are done.
            if ipc::send(&request).is_ok() || matches!(request, Request::Quit) {
                return;
            }
            Some(request)
        }
        Action::PasteClipboard { dest } => {
            tracing::warn!(dest = %dest.display(), "clipboard paste is not available yet");
            return;
        }
        Action::Launch { .. } => {
            if ipc::send(&Request::Show).is_ok() {
                return;
            }
            None
        }
    };

    if let Err(e) = manager::run(initial) {
        tracing::error!(error = %e, "Rustopy stopped with an error");
    }
}
