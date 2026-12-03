//! `--apply` end to end on the fixture fleet (spec 11, 15): policy, prepare, a stand-in for the
//! approval viewer, execution and the exit codes of spec 15.10. The log is captured as the
//! progress output writes it without a terminal.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clap::Parser;
use scry::apply::progress::Progress;
use scry::apply::types::{Class, Event, Impact};
use scry::cli::{Cli, Color};
use scry::exit::Outcome;
use scry::report::{Configuration, Report};
use scry::run::{self, Approver, Env};
use scry::tui::approval::Approval;
use scry::tui::{self, Approved, Finished};
use tempfile::TempDir;
use tokio::sync::mpsc::{self, UnboundedReceiver};

/// How long a stand-in viewer may wait for what it expects before the test fails.
const LIMIT: Duration = Duration::from_secs(5);

thread_local! {
    /// The execution log of the run on this test's thread.
    static LOG: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

struct Captured;

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        LOG.with_borrow_mut(|log| log.extend_from_slice(buf));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The log without colour or bars, at a fixed time. `#[tokio::test]` polls the run on the
/// test's thread, so [`LOG`] holds this test's log only.
fn captured(_: Color, _: Option<&OsStr>) -> Box<dyn FnMut(&Event) + Send> {
    let mut progress = Progress::new(Captured, false, Box::new(|| "12:00:00".to_owned()));
    Box::new(move |event| progress.event(event).unwrap())
}

fn env(temp: &TempDir, approver: Approver) -> Env {
    Env {
        cwd: PathBuf::from("/fleet"),
        user: Some("alice".to_owned()),
        macos: false,
        no_color: None,
        stdout_is_terminal: true,
        stdin_is_terminal: true,
        temp_dir: temp.path().to_owned(),
        viewer: tui::run,
        approver,
        log: captured,
    }
}

struct Ran {
    result: anyhow::Result<Outcome>,
    log: String,
    /// The run's temporary directories still on disk.
    left: usize,
}

impl Ran {
    fn code(&self) -> u8 {
        match &self.result {
            Ok(outcome) => outcome.exit_code(false),
            Err(error) => Outcome::of_error(error).exit_code(false),
        }
    }
}

async fn scry_with(env: Env, args: &[&str], interrupts: UnboundedReceiver<()>) -> Ran {
    LOG.with_borrow_mut(Vec::clear);
    let cli = Cli::try_parse_from(std::iter::once("scry").chain(args.iter().copied())).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let exec = Arc::new(scry::fixture::demo::fake());
    let run = run::run(exec, &cli.command, &env, &mut out, &mut err, interrupts);
    let result = tokio::time::timeout(2 * LIMIT, run)
        .await
        .expect("the run ends with its viewer");
    assert_eq!(out, b"", "the viewer writes the screen, not stdout");
    Ran {
        result,
        log: LOG.with_borrow(|log| String::from_utf8(log.clone()).unwrap()),
        left: std::fs::read_dir(&env.temp_dir).unwrap().count(),
    }
}

async fn scry(approver: Approver, args: &[&str]) -> Ran {
    let temp = TempDir::new().unwrap();
    scry_with(env(&temp, approver), args, mpsc::unbounded_channel().1).await
}

/// Receives `count` items from `rx`, failing the test after [`LIMIT`].
fn receive<T>(rx: &mut UnboundedReceiver<T>, count: usize) -> Vec<T> {
    let (mut items, since) = (Vec::new(), Instant::now());
    while items.len() < count {
        match rx.try_recv() {
            Ok(item) => items.push(item),
            Err(_) if since.elapsed() < LIMIT => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => panic!("{} of {count} arrived: {error}", items.len()),
        }
    }
    items
}

/// Checks the fixture's impacts and confirms the default choice, as `a` twice would.
fn confirm_defaults(
    _: Report,
    names: Vec<String>,
    mut events: UnboundedReceiver<Configuration>,
    apply: tui::Apply,
    _: tui::Options,
    _: &AtomicBool,
) -> std::io::Result<Approved> {
    let configurations = receive(&mut events, names.len());
    let tui::Apply {
        policy,
        jobs,
        mut impacts,
    } = apply;
    let mut approval = Approval::new(policy, jobs);
    for (name, impact) in receive(&mut impacts, names.len()) {
        let expected = match name.as_str() {
            "db-a" => Class::Unchanged,
            "mail-a" => Class::PrepareFailed,
            "web-c" => Class::Offline,
            _ => Class::Reboot,
        };
        assert_eq!(impact.class(), expected, "{name}: {impact:?}");
        if let Impact::Prepared(prepared) = &impact {
            assert_eq!(prepared.facts.len(), 1, "{name}: the check hook's fact");
        }
        approval.prepared(name, impact);
    }
    Ok(Approved {
        review: Finished {
            all_finished: true,
            configurations,
        },
        chosen: Some(approval.chosen()),
    })
}

fn quit(
    _: Report,
    _: Vec<String>,
    _: UnboundedReceiver<Configuration>,
    _: tui::Apply,
    _: tui::Options,
    _: &AtomicBool,
) -> std::io::Result<Approved> {
    Ok(Approved {
        review: Finished {
            all_finished: false,
            configurations: Vec::new(),
        },
        chosen: None,
    })
}

/// Set once [`until_told`] is open.
static OPENED: AtomicBool = AtomicBool::new(false);

/// Waits until the run tells it to quit, as on a signal.
fn until_told(
    _: Report,
    _: Vec<String>,
    _: UnboundedReceiver<Configuration>,
    _: tui::Apply,
    _: tui::Options,
    quit: &AtomicBool,
) -> std::io::Result<Approved> {
    OPENED.store(true, Ordering::Relaxed);
    let since = Instant::now();
    while !quit.load(Ordering::Relaxed) {
        assert!(since.elapsed() < LIMIT, "never told to quit");
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(Approved {
        review: Finished {
            all_finished: false,
            configurations: Vec::new(),
        },
        chosen: None,
    })
}

/// The group `web` rolls one host at a time between `lock` and `unlock`: `web-a` reboots and
/// is verified, then `web-b`'s `drain` fails it. `web-c` is offline and `db-a` unchanged, so
/// neither is chosen. A failed host exits 1.
#[tokio::test]
async fn colmena_rolls_the_group_and_a_hook_fails() {
    let ran = scry(confirm_defaults, &["colmena", "--apply"]).await;
    assert_eq!(ran.code(), 1, "{:?}", ran.result);
    insta::assert_snapshot!(ran.log);
    assert_eq!(ran.left, 0);
}

/// The flake has the same policy; `web-a` alone verifies and exits 0. `web-b`, unselected,
/// holds nothing back.
#[tokio::test]
async fn flake_with_one_host_verifies() {
    let ran = scry(confirm_defaults, &["flake", "--apply", "--on", "web-a"]).await;
    assert_eq!(ran.code(), 0, "{:?}\n{}", ran.result, ran.log);
    assert!(ran.log.contains("web-a verified"), "{}", ran.log);
    assert!(!ran.log.contains("web-b"), "{}", ran.log);
}

/// Quitting at approval runs nothing and exits 0, though a review failed (spec 15.10).
#[tokio::test]
async fn quitting_at_approval_exits_0() {
    let ran = scry(quit, &["colmena", "--apply"]).await;
    assert_eq!(ran.code(), 0, "{:?}", ran.result);
    assert_eq!(ran.log, "");
    assert_eq!(ran.left, 0);
}

/// A signal while the approval viewer is open tells it to quit, and the run ends interrupted.
#[tokio::test]
async fn a_signal_at_approval_interrupts() {
    let temp = TempDir::new().unwrap();
    let (sender, interrupts) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while !OPENED.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        sender.send(()).unwrap();
        // Kept open: a closed channel reads as no signal ever coming.
        std::future::pending::<()>().await;
    });
    let ran = scry_with(env(&temp, until_told), &["colmena", "--apply"], interrupts).await;
    assert_eq!(
        format!("{:#}", ran.result.as_ref().unwrap_err()),
        "interrupted"
    );
    assert_eq!(ran.code(), 1);
    assert_eq!(ran.left, 0);
}

/// Spec 15.1: `--format text` or `json`, and a missing terminal, are usage errors.
#[tokio::test]
async fn usage_errors() {
    for (args, error) in [
        (
            &["colmena", "--apply", "--format", "json"][..],
            "the argument '--apply' cannot be used with '--format json'",
        ),
        (
            &["flake", "--apply", "--format", "text"],
            "the argument '--apply' cannot be used with '--format text'",
        ),
    ] {
        let ran = scry(quit, args).await;
        assert_eq!(format!("{:#}", ran.result.as_ref().unwrap_err()), error);
        assert_eq!(ran.code(), 2);
    }
    let temp = TempDir::new().unwrap();
    for (stdin, stdout) in [(false, true), (true, false)] {
        let env = Env {
            stdin_is_terminal: stdin,
            stdout_is_terminal: stdout,
            ..env(&temp, quit)
        };
        let ran = scry_with(env, &["colmena", "--apply"], mpsc::unbounded_channel().1).await;
        let error = ran.result.as_ref().unwrap_err();
        assert_eq!(format!("{error:#}"), "--apply needs a terminal");
        assert_eq!(ran.code(), 2);
    }
}
