mod common;

use common::{wait_for, TempDir};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};
use verity_runtime::{git, process};

fn fixture(mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--ignored", "--exact", "checker_fixture"])
        .env("VERITY_TEST_PROCESS_MODE", mode);
    command
}

#[test]
#[ignore = "spawned by the process lifecycle tests"]
#[allow(clippy::zombie_processes)]
fn checker_fixture() {
    let Ok(mode) = std::env::var("VERITY_TEST_PROCESS_MODE") else {
        return;
    };
    let scratch = PathBuf::from(std::env::var_os("VERITY_TEST_PROCESS_DIR").unwrap());
    match mode.as_str() {
        "leaf" => {
            let mut connection =
                TcpStream::connect(std::env::var("VERITY_TEST_PROCESS_ADDR").unwrap()).unwrap();
            connection.write_all(b"R").unwrap();
            fs::write(scratch.join("ready"), b"").unwrap();
            thread::sleep(Duration::from_secs(16));
            connection.write_all(b"S").unwrap();
        }
        "middle" => {
            fixture("leaf").spawn().unwrap();
            wait_for(
                || scratch.join("ready").is_file(),
                Duration::from_secs(8),
                "leaf ready",
            );
        }
        "success" | "cancel" => {
            let mut middle = fixture("middle").spawn().unwrap();
            assert!(middle.wait().unwrap().success());
            if mode == "cancel" {
                fs::write(scratch.join("checker-live"), b"").unwrap();
                thread::sleep(Duration::from_secs(16));
            }
        }
        _ => panic!("unexpected fixture mode {mode}"),
    }
}

fn checker_tree(mode: &'static str) {
    let scratch = TempDir::new("verity-process");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut command = fixture(mode);
    command
        .env(
            "VERITY_TEST_PROCESS_ADDR",
            listener.local_addr().unwrap().to_string(),
        )
        .env("VERITY_TEST_PROCESS_DIR", scratch.path());
    let evidence = scratch.path().join("checker");
    let cancelled = Arc::new(AtomicBool::new(false));
    let token = cancelled.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = process::capture(&mut command, &evidence, Duration::from_secs(10), &token);
        let _ = tx.send(result);
    });

    let mut connection = None;
    wait_for(
        || match listener.accept() {
            Ok((stream, _)) => {
                connection = Some(stream);
                true
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => false,
            Err(error) => panic!("{error}"),
        },
        Duration::from_secs(8),
        "leaf tcp connection",
    );
    let mut connection = connection.unwrap();
    connection
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut byte = [0];
    connection.read_exact(&mut byte).unwrap();
    assert_eq!(&byte, b"R");
    if mode == "cancel" {
        wait_for(
            || scratch.path().join("checker-live").is_file(),
            Duration::from_secs(3),
            "checker-live",
        );
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap()
                .err()
                .as_deref(),
            Some("cancelled")
        );
    } else {
        assert!(rx
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap()
            .status
            .success());
    }
    match connection.read(&mut byte) {
        Ok(0) => {}
        Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
        result => panic!("checker grandchild kept its live socket: {result:?}"),
    }
}

#[test]
fn successful_checker_stops_grandchild_before_returning_evidence() {
    checker_tree("success");
}

#[test]
fn live_checker_cancellation_stops_grandchild() {
    checker_tree("cancel");
}

#[test]
fn git_honors_a_shared_deadline_and_live_cancellation() {
    for cancel_live in [false, true] {
        let scratch = TempDir::new("verity-process");
        assert!(git::run_git(scratch.path(), &["init"])
            .unwrap()
            .status
            .success());
        let token = Arc::new(AtomicBool::new(false));
        let cancelled = token.clone();
        let repo = scratch.path().to_path_buf();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let started = if cancel_live {
                Instant::now()
            } else {
                Instant::now() - Duration::from_secs(9)
            };
            let result = git::with_deadline(started, Duration::from_secs(10), &cancelled, || {
                git::run_git(
                    &repo,
                    &[
                        "-c",
                        "alias.verity-wait=!echo ready > git-ready; sleep 12",
                        "verity-wait",
                    ],
                )
            });
            let unscoped = git::run_git(&repo, &["rev-parse", "--git-dir"]);
            let _ = tx.send((result, unscoped));
        });
        wait_for(
            || scratch.path().join("git-ready").is_file(),
            Duration::from_secs(4),
            "git-ready",
        );
        if cancel_live {
            token.store(true, Ordering::Relaxed);
        }
        let (result, unscoped) = rx.recv_timeout(Duration::from_secs(5)).expect("Git hung");
        let expected = if cancel_live {
            "cancelled"
        } else {
            "delegation wall-clock timeout"
        };
        assert_eq!(result.unwrap_err(), git::GitError::Io(expected.into()));
        assert!(unscoped.unwrap().status.success());
    }
}
