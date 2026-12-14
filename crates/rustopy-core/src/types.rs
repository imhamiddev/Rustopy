//! Plain data types shared between the engine and the UI.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::SystemTime;

/// What a job does with its sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobKind {
    Copy,
    Move,
}

impl JobKind {
    /// Progressive form used in titles: "Copying 12 items…".
    pub fn progressive(self) -> &'static str {
        match self {
            JobKind::Copy => "Copying",
            JobKind::Move => "Moving",
        }
    }

    /// Past form used in summaries: "Copied 12 items".
    pub fn past(self) -> &'static str {
        match self {
            JobKind::Copy => "Copied",
            JobKind::Move => "Moved",
        }
    }
}

/// What to do automatically when a destination file already exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    /// Ask the user for every conflict.
    #[default]
    Ask,
    /// Overwrite the existing file.
    Replace,
    /// Leave the existing file and skip the incoming one.
    Skip,
    /// Keep both: the incoming file gets a numbered name.
    KeepBoth,
    /// Overwrite only when the incoming file is newer.
    ReplaceIfNewer,
}

/// A concrete answer to a single conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Replace,
    Skip,
    /// Save the incoming file under this new name (in the same folder).
    Rename(String),
    /// Save the incoming file as "name (2).ext".
    KeepBoth,
}

/// A resolution plus whether it should be reused for every later conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub resolution: Resolution,
    pub apply_to_all: bool,
}

/// Basic facts about one side of a conflict.
#[derive(Clone, Debug)]
pub struct FileInfo {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Both sides of a "destination already exists" situation.
#[derive(Clone, Debug)]
pub struct Conflict {
    pub incoming: FileInfo,
    pub existing: FileInfo,
    /// Same size and modification time: very likely the same content.
    pub looks_identical: bool,
}

/// Lifecycle of one file (or folder) inside a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemState {
    Pending,
    Active,
    Done,
    Failed,
    Skipped,
}

/// Lifecycle of a whole job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    /// Created but waiting for its turn in the queue.
    Queued,
    Running,
    Paused,
    /// Finished and every item succeeded or was skipped on purpose.
    Finished,
    /// Finished but some items failed.
    FinishedWithErrors,
    Cancelled,
}

impl JobState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobState::Finished | JobState::FinishedWithErrors | JobState::Cancelled
        )
    }
}
