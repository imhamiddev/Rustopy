//! Command line: what Explorer integration and the user can ask Rustopy to do.

use crate::ipc::Request;
use clap::{Parser, Subcommand};
use rustopy_core::JobKind;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "rustopy", version, about = "Fast, compact file copy and move for Windows")]
pub struct Cli {
    /// Start quietly in the tray (used by "start with Windows").
    #[arg(long)]
    pub background: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Copy files or folders into a destination folder.
    Copy {
        #[arg(required = true)]
        sources: Vec<PathBuf>,
        #[arg(long, short)]
        to: PathBuf,
    },
    /// Move files or folders into a destination folder.
    Move {
        #[arg(required = true)]
        sources: Vec<PathBuf>,
        #[arg(long, short)]
        to: PathBuf,
    },
    /// Paste what is on the clipboard (files copied or cut in Explorer) here.
    Paste {
        #[arg(long, short)]
        to: PathBuf,
    },
    /// Open the settings window.
    Settings,
    /// Bring all windows to the front.
    Show,
    /// Quit the running instance.
    Quit,
}

/// What `main` should do after parsing.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Plain IPC request.
    Send(Request),
    /// Needs the clipboard of the calling process, so it is resolved by `main`.
    PasteClipboard { dest: PathBuf },
    /// No command: start (or reveal) the app.
    Launch { background: bool },
}

fn absolute(p: PathBuf) -> PathBuf {
    std::path::absolute(&p).unwrap_or(p)
}

impl Cli {
    pub fn into_action(self) -> Action {
        match self.command {
            None => Action::Launch { background: self.background },
            Some(Command::Copy { sources, to }) => Action::Send(Request::Transfer {
                kind: JobKind::Copy,
                dest: absolute(to),
                sources: sources.into_iter().map(absolute).collect(),
            }),
            Some(Command::Move { sources, to }) => Action::Send(Request::Transfer {
                kind: JobKind::Move,
                dest: absolute(to),
                sources: sources.into_iter().map(absolute).collect(),
            }),
            Some(Command::Paste { to }) => Action::PasteClipboard { dest: absolute(to) },
            Some(Command::Settings) => Action::Send(Request::Settings),
            Some(Command::Show) => Action::Send(Request::Show),
            Some(Command::Quit) => Action::Send(Request::Quit),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Action {
        Cli::try_parse_from(std::iter::once("rustopy").chain(args.iter().copied()))
            .unwrap()
            .into_action()
    }

    #[test]
    fn no_arguments_launches_the_app() {
        assert_eq!(parse(&[]), Action::Launch { background: false });
        assert_eq!(parse(&["--background"]), Action::Launch { background: true });
    }

    #[test]
    fn copy_and_move_carry_sources_and_destination() {
        match parse(&["copy", "/a/one.txt", "/a/two", "--to", "/b"]) {
            Action::Send(Request::Transfer { kind, dest, sources }) => {
                assert_eq!(kind, JobKind::Copy);
                assert_eq!(dest, std::path::absolute("/b").unwrap());
                assert_eq!(sources.len(), 2);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            parse(&["move", "/x", "-t", "/y"]),
            Action::Send(Request::Transfer { kind: JobKind::Move, .. })
        ));
    }

    #[test]
    fn relative_paths_become_absolute() {
        if let Action::Send(Request::Transfer { sources, dest, .. }) = parse(&["copy", "rel.txt", "-t", "out"]) {
            assert!(sources[0].is_absolute());
            assert!(dest.is_absolute());
        } else {
            panic!("expected transfer");
        }
    }

    #[test]
    fn copy_requires_a_source() {
        assert!(Cli::try_parse_from(["rustopy", "copy", "--to", "/b"]).is_err());
    }

    #[test]
    fn simple_commands() {
        assert_eq!(parse(&["quit"]), Action::Send(Request::Quit));
        assert_eq!(parse(&["settings"]), Action::Send(Request::Settings));
        assert_eq!(
            parse(&["paste", "-t", "/d"]),
            Action::PasteClipboard { dest: std::path::absolute("/d").unwrap() }
        );
    }
}
