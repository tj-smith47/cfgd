//! Concurrent spawns through `cfgd_core::command_output` hand no child a
//! sibling's pipe on Apple targets, where `std` marks a child's stdio pipes
//! close-on-exec only after creating them and cfgd closes that gap with one
//! spawn lock.
//!
//! These tests live in a test binary of their own because a child's inherited
//! descriptors are a fact about EVERY thread in the process: in the library's
//! unit-test binary, sibling tests running in parallel spawn through
//! `Command::output`, tokio and their stand-ins without taking the lock, and a
//! probe child forked during one of those spawns inherits a foreign pipe while
//! the lock is working. A serial attribute only excludes other serial tests.
//! Cargo runs each test binary as its own process, one after another, so the
//! only threads spawning here are the ones these tests start, and
//! [`ONE_WORKLOAD_AT_A_TIME`] keeps the two tests here from running together
//! under `--include-ignored`.
#![cfg(target_vendor = "apple")]

use std::collections::BTreeSet;
use std::process::{Command, Output, Stdio};

/// The probe each child runs: the numbers of the descriptors from 3 to 255 it
/// can duplicate, space-separated on one line. The probe's own `2>/dev/null`
/// makes `/bin/sh` hold descriptors of its own while it runs (bash 3.2 on
/// macOS saves stderr at 10 and 11), so a child's list means something only
/// against the list a child with nothing inherited prints.
const LIST_OPEN_DESCRIPTORS: &str = "fd=3; while [ $fd -le 255 ]; do \
     if { true >&\"$fd\"; } 2>/dev/null; then printf '%s ' $fd; fi; fd=$((fd+1)); \
     done; echo";

/// Held by each test for its whole workload: the unlocked workload's spawns
/// would otherwise race the locked one's.
static ONE_WORKLOAD_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

const THREADS: usize = 16;
const SPAWNS_PER_THREAD: usize = 150;

/// One child's [`LIST_OPEN_DESCRIPTORS`] answer, run through `output`.
fn open_descriptors(output: fn(&mut Command) -> std::io::Result<Output>) -> BTreeSet<u32> {
    // No test in this binary changes PATH; the read guard is what every raw
    // spawn in test code holds.
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let output =
        output(Command::new("/bin/sh").args(["-c", LIST_OPEN_DESCRIPTORS])).expect("sh runs");
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .map(|fd| fd.parse().expect("sh printed a descriptor number"))
        .collect()
}

/// `command_output` without the spawn lock: the stdio it sets, then a bare
/// `spawn`, for the ignored test that shows the race the lock closes.
fn spawn_unserialized(cmd: &mut Command) -> std::io::Result<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.spawn()?.wait_with_output()
}

/// Sixteen threads each spawning 150 children at once through `output`.
/// Answers the baseline list one child printed before any worker started, and,
/// for every concurrent child whose list differs from it, the descriptors it
/// held beyond the baseline (empty when it held fewer).
fn concurrent_descriptor_lists(
    output: fn(&mut Command) -> std::io::Result<Output>,
) -> (BTreeSet<u32>, Vec<Vec<u32>>) {
    let baseline = open_descriptors(output);
    let expected = &baseline;
    let differing = std::thread::scope(|scope| {
        // thread-env-ok: each worker spawns /bin/sh by absolute path and resolves no directory
        let workers: Vec<_> = (0..THREADS)
            .map(|_| {
                scope.spawn(move || {
                    (0..SPAWNS_PER_THREAD)
                        .map(|_| open_descriptors(output))
                        .filter(|held| held != expected)
                        .map(|held| held.difference(expected).copied().collect())
                        .collect::<Vec<Vec<u32>>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("worker"))
            .collect()
    });
    (baseline, differing)
}

/// Sixteen threads spawning at once through the chokepoint never hand a child
/// a descriptor a child with nothing inherited does not hold. Every
/// descriptor this process opens is close-on-exec, so an extra one is a
/// sibling's pipe end the child inherited between that pipe's creation and its
/// close-on-exec mark, the race the spawn lock closes. The baseline is taken
/// single-threaded before any worker starts, so the probe's own descriptors
/// cannot count. A standalone reproduction without the lock caught the race in
/// 1585 of 48000 spawns, about one in thirty, so 2400 spawns would see it
/// dozens of times.
#[test]
fn concurrent_spawns_hand_no_child_a_siblings_pipe() {
    let _alone = ONE_WORKLOAD_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (baseline, differing) = concurrent_descriptor_lists(cfgd_core::command_output);
    assert!(
        differing.is_empty(),
        "{} of {} children held descriptors a child with nothing inherited \
         ({baseline:?}) does not; the extra ones: {differing:?}",
        differing.len(),
        THREADS * SPAWNS_PER_THREAD
    );
}

/// The same workload with the spawn lock left out ([`spawn_unserialized`]),
/// to show what the lock prevents. It demonstrates the race and is expected to
/// FAIL on macOS, finding children that held extra descriptors; run it by name
/// with `--ignored`.
#[test]
#[ignore = "demonstrates the race the spawn lock closes; expected to find extra descriptors"]
fn concurrent_unserialized_spawns_hand_children_a_siblings_pipe() {
    let _alone = ONE_WORKLOAD_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (baseline, differing) = concurrent_descriptor_lists(spawn_unserialized);
    assert!(
        differing.is_empty(),
        "{} of {} children held descriptors a child with nothing inherited \
         ({baseline:?}) does not; the extra ones: {differing:?}",
        differing.len(),
        THREADS * SPAWNS_PER_THREAD
    );
}
