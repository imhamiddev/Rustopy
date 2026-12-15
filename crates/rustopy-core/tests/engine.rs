//! End-to-end tests of the transfer engine on real temp directories.

use rustopy_core::tuning::Profile;
use rustopy_core::*;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

struct Cb {
    answers: Mutex<VecDeque<Decision>>,
    fallback: Resolution,
    asked: AtomicUsize,
    failures: Mutex<Vec<String>>,
}

impl Cb {
    fn new(fallback: Resolution) -> Arc<Self> {
        Arc::new(Cb {
            answers: Mutex::new(VecDeque::new()),
            fallback,
            asked: AtomicUsize::new(0),
            failures: Mutex::new(Vec::new()),
        })
    }

    fn with_answers(answers: Vec<Decision>) -> Arc<Self> {
        let cb = Cb::new(Resolution::Skip);
        cb.answers.lock().unwrap().extend(answers);
        cb
    }
}

impl Callbacks for Cb {
    fn conflict(&self, _c: &Conflict, _ctl: &Control) -> Decision {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Decision { resolution: self.fallback.clone(), apply_to_all: false })
    }

    fn event(&self, event: &Event) {
        if let Event::ItemFailed { error, .. } = event {
            self.failures.lock().unwrap().push(error.clone());
        }
    }
}

fn profile() -> Profile {
    Profile { buffer_size: 64 * 1024, workers: 3, pipeline_min: 128 * 1024, preallocate: true }
}

fn config(kind: JobKind, dest: &Path) -> JobConfig {
    let mut cfg = JobConfig::new(kind, dest);
    cfg.profile_override = Some(profile());
    cfg
}

fn pattern(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed)).collect()
}

fn wait_done(job: &Job) -> Snapshot {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snap = job.snapshot(8, 64);
        if snap.state.is_terminal() {
            return snap;
        }
        assert!(Instant::now() < deadline, "job did not finish: {snap:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run(job: &Job, sources: Vec<PathBuf>) -> Snapshot {
    job.add_sources(sources).unwrap();
    job.start();
    wait_done(job)
}

fn parts_left(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.to_string_lossy().ends_with(".rustopy-part") {
                    found.push(p);
                }
            }
        }
    }
    found
}

#[test]
fn copies_a_whole_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("album");
    fs::create_dir_all(src.join("sub/deeper")).unwrap();
    fs::create_dir_all(src.join("empty")).unwrap();
    for i in 0..200u32 {
        fs::write(src.join(format!("f{i}.jpg")), pattern(i as u8, 1000 + i as usize)).unwrap();
    }
    fs::write(src.join("sub/deeper/big.mp4"), pattern(9, 1_500_000)).unwrap();
    let dest = tmp.path().join("out");

    let job = Job::new(config(JobKind::Copy, &dest), Cb::new(Resolution::Skip));
    let snap = run(&job, vec![src.clone()]);

    assert_eq!(snap.state, JobState::Finished);
    assert_eq!(snap.total_items, 201);
    assert_eq!(snap.done_items, 201);
    assert_eq!(snap.failed_items, 0);
    assert!((snap.percent() - 1.0).abs() < 1e-9);
    assert!(dest.join("album/empty").is_dir());
    for i in 0..200u32 {
        assert_eq!(
            fs::read(dest.join(format!("album/f{i}.jpg"))).unwrap(),
            pattern(i as u8, 1000 + i as usize)
        );
    }
    assert_eq!(fs::read(dest.join("album/sub/deeper/big.mp4")).unwrap(), pattern(9, 1_500_000));
    assert!(src.join("sub/deeper/big.mp4").exists(), "copy must keep the source");
    assert!(parts_left(&dest).is_empty());
    assert!(snap.engine.is_some());
}

#[test]
fn move_into_existing_folder_merges_and_prunes() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("docs");
    fs::create_dir_all(src.join("inner")).unwrap();
    fs::write(src.join("a.txt"), b"alpha").unwrap();
    fs::write(src.join("inner/b.txt"), b"beta").unwrap();
    let dest = tmp.path().join("out");
    // A pre-existing destination folder disables the instant-rename shortcut.
    fs::create_dir_all(dest.join("docs")).unwrap();
    fs::write(dest.join("docs/keep.txt"), b"keep").unwrap();

    let job = Job::new(config(JobKind::Move, &dest), Cb::new(Resolution::Skip));
    let snap = run(&job, vec![src.clone()]);

    assert_eq!(snap.state, JobState::Finished);
    assert_eq!(fs::read(dest.join("docs/a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::read(dest.join("docs/inner/b.txt")).unwrap(), b"beta");
    assert_eq!(fs::read(dest.join("docs/keep.txt")).unwrap(), b"keep");
    assert!(!src.exists(), "emptied source folders are removed");
}

#[test]
fn move_to_a_fresh_destination_is_an_instant_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("big_folder");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("x.bin"), pattern(1, 4096)).unwrap();
    let dest = tmp.path().join("elsewhere");

    let job = Job::new(config(JobKind::Move, &dest), Cb::new(Resolution::Skip));
    let snap = run(&job, vec![src.clone()]);

    assert_eq!(snap.state, JobState::Finished);
    assert!(!src.exists());
    assert_eq!(fs::read(dest.join("big_folder/x.bin")).unwrap(), pattern(1, 4096));
}

fn conflict_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("new.txt");
    let dest = tmp.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    fs::write(&src, b"NEW CONTENT").unwrap();
    fs::write(dest.join("new.txt"), b"old").unwrap();
    (tmp, src, dest)
}

#[test]
fn replace_policy_overwrites() {
    let (_t, src, dest) = conflict_fixture();
    let mut cfg = config(JobKind::Copy, &dest);
    cfg.conflict = ConflictPolicy::Replace;
    let snap = run(&Job::new(cfg, Cb::new(Resolution::Skip)), vec![src]);
    assert_eq!(snap.state, JobState::Finished);
    assert_eq!(fs::read(dest.join("new.txt")).unwrap(), b"NEW CONTENT");
}

#[test]
fn skip_policy_keeps_existing() {
    let (_t, src, dest) = conflict_fixture();
    let mut cfg = config(JobKind::Copy, &dest);
    cfg.conflict = ConflictPolicy::Skip;
    let snap = run(&Job::new(cfg, Cb::new(Resolution::Skip)), vec![src]);
    assert_eq!(snap.skipped_items, 1);
    assert_eq!(fs::read(dest.join("new.txt")).unwrap(), b"old");
}

#[test]
fn keep_both_policy_numbers_the_new_file() {
    let (_t, src, dest) = conflict_fixture();
    let mut cfg = config(JobKind::Copy, &dest);
    cfg.conflict = ConflictPolicy::KeepBoth;
    let snap = run(&Job::new(cfg, Cb::new(Resolution::Skip)), vec![src]);
    assert_eq!(snap.state, JobState::Finished);
    assert_eq!(fs::read(dest.join("new.txt")).unwrap(), b"old");
    assert_eq!(fs::read(dest.join("new (2).txt")).unwrap(), b"NEW CONTENT");
}

#[test]
fn replace_if_newer_compares_modification_times() {
    let (_t, src, dest) = conflict_fixture();
    // Make the existing file clearly newer than the incoming one.
    let newer = SystemTime::now() + Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(dest.join("new.txt"))
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(newer))
        .unwrap();
    let mut cfg = config(JobKind::Copy, &dest);
    cfg.conflict = ConflictPolicy::ReplaceIfNewer;
    let snap = run(&Job::new(cfg, Cb::new(Resolution::Skip)), vec![src]);
    assert_eq!(snap.skipped_items, 1);
    assert_eq!(fs::read(dest.join("new.txt")).unwrap(), b"old");
}

#[test]
fn ask_policy_honours_apply_to_all() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    let mut sources = Vec::new();
    for i in 0..4 {
        let s = tmp.path().join(format!("f{i}.txt"));
        fs::write(&s, format!("new{i}")).unwrap();
        fs::write(dest.join(format!("f{i}.txt")), b"old").unwrap();
        sources.push(s);
    }
    let cb = Cb::with_answers(vec![Decision { resolution: Resolution::Skip, apply_to_all: true }]);
    let snap = run(&Job::new(config(JobKind::Copy, &dest), cb.clone()), sources);
    assert_eq!(cb.asked.load(Ordering::SeqCst), 1, "only one prompt thanks to apply-to-all");
    assert_eq!(snap.skipped_items, 4);
    assert_eq!(fs::read(dest.join("f2.txt")).unwrap(), b"old");
}

#[test]
fn ask_policy_can_rename_the_incoming_file() {
    let (_t, src, dest) = conflict_fixture();
    let cb = Cb::with_answers(vec![Decision {
        resolution: Resolution::Rename("renamed.txt".into()),
        apply_to_all: false,
    }]);
    let snap = run(&Job::new(config(JobKind::Copy, &dest), cb), vec![src]);
    assert_eq!(snap.state, JobState::Finished);
    assert_eq!(fs::read(dest.join("new.txt")).unwrap(), b"old");
    assert_eq!(fs::read(dest.join("renamed.txt")).unwrap(), b"NEW CONTENT");
}

#[test]
fn rename_cannot_escape_the_destination_folder() {
    let (tmp, src, dest) = conflict_fixture();
    let cb = Cb::with_answers(vec![Decision {
        resolution: Resolution::Rename("..\\..\\evil.txt".into()),
        apply_to_all: false,
    }]);
    run(&Job::new(config(JobKind::Copy, &dest), cb), vec![src]);
    assert!(!tmp.path().join("evil.txt").exists());
    assert!(!tmp.path().parent().unwrap().join("evil.txt").exists());
}

#[test]
fn identical_files_are_skipped_as_duplicates_without_asking() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("photo.jpg");
    let dest = tmp.path().join("dest");
    fs::write(&src, pattern(3, 50_000)).unwrap();

    let first = Job::new(config(JobKind::Copy, &dest), Cb::new(Resolution::Replace));
    assert_eq!(run(&first, vec![src.clone()]).done_items, 1);

    let cb = Cb::new(Resolution::Replace);
    let second = Job::new(config(JobKind::Copy, &dest), cb.clone());
    let snap = run(&second, vec![src]);
    assert_eq!(snap.skipped_items, 1);
    assert_eq!(cb.asked.load(Ordering::SeqCst), 0);
}

#[test]
fn hash_detection_finds_duplicates_with_different_timestamps() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    let dest = tmp.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    fs::write(&src, pattern(5, 20_000)).unwrap();
    fs::write(dest.join("a.bin"), pattern(5, 20_000)).unwrap(); // fresh mtime

    let mut cfg = config(JobKind::Copy, &dest);
    cfg.hash_duplicates = true;
    let cb = Cb::new(Resolution::Replace);
    let snap = run(&Job::new(cfg, cb.clone()), vec![src]);
    assert_eq!(snap.skipped_items, 1);
    assert_eq!(cb.asked.load(Ordering::SeqCst), 0);
}

#[test]
fn copying_onto_itself_creates_a_numbered_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("report.pdf");
    fs::write(&src, b"pdf").unwrap();
    let job = Job::new(config(JobKind::Copy, tmp.path()), Cb::new(Resolution::Skip));
    let snap = run(&job, vec![src]);
    assert_eq!(snap.state, JobState::Finished);
    assert_eq!(fs::read(tmp.path().join("report (2).pdf")).unwrap(), b"pdf");
}

#[test]
fn pause_stops_progress_and_resume_finishes() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("many");
    fs::create_dir_all(&src).unwrap();
    for i in 0..40 {
        fs::write(src.join(format!("f{i}.bin")), pattern(i as u8, 600_000)).unwrap();
    }
    let dest = tmp.path().join("out");
    let job = Job::new(config(JobKind::Copy, &dest), Cb::new(Resolution::Skip));
    job.add_sources(vec![src]).unwrap();
    job.start();
    job.pause();
    assert_eq!(job.state(), JobState::Paused);

    std::thread::sleep(Duration::from_millis(250));
    let a = job.snapshot(4, 4);
    std::thread::sleep(Duration::from_millis(250));
    let b = job.snapshot(4, 4);
    assert_eq!(a.done_bytes, b.done_bytes, "no progress while paused");
    assert_eq!(b.speed, 0.0);

    job.resume();
    let snap = wait_done(&job);
    assert_eq!(snap.state, JobState::Finished);
    assert_eq!(snap.done_items, 40);
}

#[test]
fn cancel_leaves_no_partial_files() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("many");
    fs::create_dir_all(&src).unwrap();
    for i in 0..30 {
        fs::write(src.join(format!("f{i}.bin")), pattern(i as u8, 2_000_000)).unwrap();
    }
    let dest = tmp.path().join("out");
    let job = Job::new(config(JobKind::Copy, &dest), Cb::new(Resolution::Skip));
    job.add_sources(vec![src]).unwrap();
    job.start();
    std::thread::sleep(Duration::from_millis(15));
    job.cancel();
    let snap = wait_done(&job);
    assert!(matches!(snap.state, JobState::Cancelled | JobState::Finished));
    assert!(parts_left(&dest).is_empty());
}

#[test]
fn cancelling_a_queued_job_never_touches_the_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.txt");
    fs::write(&src, b"a").unwrap();
    let dest = tmp.path().join("out");
    let job = Job::new(config(JobKind::Copy, &dest), Cb::new(Resolution::Skip));
    job.add_sources(vec![src]).unwrap();
    job.cancel();
    assert_eq!(job.state(), JobState::Cancelled);
    assert!(!dest.exists());
}

#[test]
fn failures_are_reported_and_only_failed_files_are_retried() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("dest");
    fs::create_dir_all(dest.join("b.txt")).unwrap(); // a folder blocks b.txt
    let mut sources = Vec::new();
    for n in ["a.txt", "b.txt", "c.txt"] {
        let p = tmp.path().join(n);
        fs::write(&p, format!("content of {n}")).unwrap();
        sources.push(p);
    }
    let cb = Cb::new(Resolution::Skip);
    let job = Job::new(config(JobKind::Copy, &dest), cb.clone());
    let snap = run(&job, sources);

    assert_eq!(snap.state, JobState::FinishedWithErrors);
    assert_eq!(snap.done_items, 2, "healthy files still transfer");
    assert_eq!(snap.failed_items, 1);
    assert_eq!(snap.failed.len(), 1);
    assert_eq!(snap.failed[0].name, "b.txt");
    assert!(snap.failed[0].error.as_deref().unwrap().contains("folder"));
    assert_eq!(cb.failures.lock().unwrap().len(), 1);

    fs::remove_dir(dest.join("b.txt")).unwrap();
    assert_eq!(job.retry_failed(), 1);
    let snap = wait_done(&job);
    assert_eq!(snap.state, JobState::Finished);
    assert_eq!(snap.failed_items, 0);
    assert_eq!(snap.done_items, 3);
    assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"content of b.txt");
    assert!((snap.percent() - 1.0).abs() < 1e-9);
}

#[test]
fn missing_source_is_a_failure_not_a_crash() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("dest");
    let job = Job::new(config(JobKind::Copy, &dest), Cb::new(Resolution::Skip));
    let snap = run(&job, vec![tmp.path().join("ghost.txt")]);
    assert_eq!(snap.state, JobState::FinishedWithErrors);
    assert_eq!(snap.failed_items, 1);
}

#[test]
fn files_can_be_added_to_a_running_job() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("out");
    let first = tmp.path().join("first.bin");
    fs::write(&first, pattern(1, 300_000)).unwrap();
    let second = tmp.path().join("second.bin");
    fs::write(&second, pattern(2, 300_000)).unwrap();

    let job = Job::new(config(JobKind::Copy, &dest), Cb::new(Resolution::Skip));
    job.add_sources(vec![first]).unwrap();
    job.start();
    job.pause(); // hold the job open so the add below cannot race its completion
    job.add_sources(vec![second]).unwrap();
    job.resume();

    let snap = wait_done(&job);
    assert_eq!(snap.state, JobState::Finished);
    assert_eq!(snap.done_items, 2);
    assert_eq!(fs::read(dest.join("second.bin")).unwrap(), pattern(2, 300_000));
}

#[test]
fn adding_to_a_finished_job_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    fs::write(&a, b"a").unwrap();
    let job = Job::new(config(JobKind::Copy, &tmp.path().join("out")), Cb::new(Resolution::Skip));
    run(&job, vec![a.clone()]);
    assert!(matches!(job.add_sources(vec![a]), Err(AddError::Finished)));
}

#[test]
fn a_folder_cannot_be_copied_into_itself() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("photos");
    fs::create_dir_all(&folder).unwrap();
    let job = Job::new(config(JobKind::Copy, &folder.join("backup")), Cb::new(Resolution::Skip));
    assert!(matches!(
        job.add_sources(vec![folder]),
        Err(AddError::DestinationInsideSource(_))
    ));
}

#[test]
fn verify_mode_accepts_good_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.bin");
    fs::write(&a, pattern(8, 700_000)).unwrap();
    let mut cfg = config(JobKind::Copy, &tmp.path().join("out"));
    cfg.verify = true;
    let snap = run(&Job::new(cfg, Cb::new(Resolution::Skip)), vec![a]);
    assert_eq!(snap.state, JobState::Finished);
}

#[test]
fn snapshot_rows_describe_the_file_list() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("media");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("a.jpg"), b"1").unwrap();
    fs::write(src.join("b.mp3"), b"2").unwrap();
    fs::write(src.join("c.pdf"), b"3").unwrap();
    let job = Job::new(config(JobKind::Copy, &tmp.path().join("out")), Cb::new(Resolution::Skip));
    let snap = run(&job, vec![src]);
    let kinds: Vec<_> = snap.rows.iter().map(|r| r.media).collect();
    assert!(kinds.contains(&MediaKind::Image));
    assert!(kinds.contains(&MediaKind::Audio));
    assert!(kinds.contains(&MediaKind::Document));
    assert!(snap.rows.iter().all(|r| r.state == ItemState::Done));
    assert!(snap.started.is_some() && snap.finished.is_some());
}
