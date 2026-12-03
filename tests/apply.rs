//! `--apply` end to end on the fixture fleet (spec 11, 15): policy, prepare, a stand-in for the
//! approval viewer, execution and the exit codes of spec 15.10. The log is captured as the
//! progress output writes it without a terminal. [`Seam`] puts test hooks over the fixture's
//! fake: answers of its own, Ctrl-C from a hook, and the hooks' out-link as Nix makes it.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use scry::apply::progress::Progress;
use scry::apply::types::{Class, Event, Impact};
use scry::cli::{Cli, Color};
use scry::exec::fake::{Fake, ok};
use scry::exec::{BoxFuture, Command, Exec, ExecError, Output};
use scry::exit::Outcome;
use scry::report::{Configuration, Report};
use scry::run::{self, Approver, Env};
use scry::source::LOCATE;
use scry::transport::machine::Machine;
use scry::tui::approval::Approval;
use scry::tui::{self, Approved, Finished};
use tempfile::TempDir;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

/// How long a stand-in viewer may wait for what it expects before the test fails.
const LIMIT: Duration = Duration::from_secs(5);

thread_local! {
    /// The execution log of the run on this test's thread.
    static LOG: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// Sends one Ctrl-C when the run opens the log: after approval, before execution starts.
    static AT_START: RefCell<Option<UnboundedSender<()>>> = const { RefCell::new(None) };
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
    if let Some(sender) = AT_START.take() {
        sender.send(()).unwrap();
    }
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

type Rule = Box<dyn Fn(&Machine, &Command) -> Option<Output> + Send + Sync>;

/// The fixture's fake with test hooks on top.
struct Seam {
    fixture: Fake,
    /// Answers before the fixture.
    first: Option<Rule>,
    ran: Mutex<Vec<Command>>,
    /// Sends this many Ctrl-C on the channel when `drain` runs for `web-a`; with more than one,
    /// the hook then hangs.
    on_drain: Mutex<Option<(UnboundedSender<()>, usize)>>,
    /// The hooks' out-link, made as `nix build` makes it.
    out_link: Mutex<Option<PathBuf>>,
    /// The out-link was there when the run-level `lock` ran.
    linked_at_lock: AtomicBool,
}

impl Seam {
    fn new(first: Option<Rule>) -> Arc<Self> {
        Arc::new(Self {
            fixture: scry::fixture::demo::fake(),
            first,
            ran: Mutex::new(Vec::new()),
            on_drain: Mutex::new(None),
            out_link: Mutex::new(None),
            linked_at_lock: AtomicBool::new(false),
        })
    }

    fn ran(&self, what: impl Fn(&Command) -> bool) -> bool {
        self.ran.lock().unwrap().iter().any(what)
    }
}

fn has(command: &Command, word: &str) -> bool {
    command.args.iter().any(|a| a.contains(word))
}

/// `nix build` or `colmena build`.
fn builds(command: &Command) -> bool {
    command.args.iter().any(|a| a == "build")
}

impl Exec for Seam {
    fn run<'a>(
        &'a self,
        machine: &'a Machine,
        command: Command,
    ) -> BoxFuture<'a, Result<Output, ExecError>> {
        self.ran.lock().unwrap().push(command.clone());
        if let Some(output) = self.first.as_ref().and_then(|rule| rule(machine, &command)) {
            return Box::pin(async { Ok(output) });
        }
        let args = &command.args;
        if let Some(at) = args.iter().position(|a| a == "--out-link")
            && args[at + 1].ends_with("/hooks")
        {
            let link = PathBuf::from(&args[at + 1]);
            std::os::unix::fs::symlink("/nix/store/x-hooks", &link).unwrap();
            *self.out_link.lock().unwrap() = Some(link);
        }
        if command.program.ends_with("/bin/lock") {
            let link = self.out_link.lock().unwrap();
            let linked = link.as_ref().is_some_and(|l| l.symlink_metadata().is_ok());
            self.linked_at_lock.store(linked, Ordering::Relaxed);
        }
        let web_a = command
            .env
            .iter()
            .any(|(k, v)| k == "SCRY_HOST" && v == "web-a");
        if command.program.ends_with("/bin/drain")
            && web_a
            && let Some((sender, count)) = self.on_drain.lock().unwrap().take()
        {
            for _ in 0..count {
                sender.send(()).unwrap();
            }
            // The fake answers at once, so only a hook that hangs gives the second Ctrl-C
            // something to stop waiting for.
            if count > 1 {
                return Box::pin(std::future::pending());
            }
        }
        self.fixture.run(machine, command)
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct Ran {
    result: anyhow::Result<Outcome>,
    stderr: String,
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

impl Ran {
    fn error(&self) -> String {
        format!("{:#}", self.result.as_ref().unwrap_err())
    }
}

async fn scry_on(
    seam: &Arc<Seam>,
    env: Env,
    args: &[&str],
    interrupts: UnboundedReceiver<()>,
) -> Ran {
    LOG.with_borrow_mut(Vec::clear);
    let cli = Cli::try_parse_from(std::iter::once("scry").chain(args.iter().copied())).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let exec: Arc<dyn Exec> = seam.clone();
    let run = run::run(exec, &cli.command, &env, &mut out, &mut err, interrupts);
    let result = tokio::time::timeout(2 * LIMIT, run)
        .await
        .expect("the run ends with its viewer");
    assert_eq!(out, b"", "the viewer writes the screen, not stdout");
    Ran {
        result,
        stderr: String::from_utf8(err).unwrap(),
        log: LOG.with_borrow(|log| String::from_utf8(log.clone()).unwrap()),
        left: std::fs::read_dir(&env.temp_dir).unwrap().count(),
    }
}

async fn scry_with(env: Env, args: &[&str], interrupts: UnboundedReceiver<()>) -> Ran {
    scry_on(&Seam::new(None), env, args, interrupts).await
}

async fn scry(approver: Approver, args: &[&str]) -> Ran {
    let temp = TempDir::new().unwrap();
    scry_with(env(&temp, approver), args, mpsc::unbounded_channel().1).await
}

/// Runs `args` on `seam` with the default choice confirmed, and a channel for Ctrl-C.
async fn confirmed(seam: &Arc<Seam>, args: &[&str]) -> (Ran, UnboundedSender<()>) {
    let temp = TempDir::new().unwrap();
    let (sender, interrupts) = mpsc::unbounded_channel();
    let ran = scry_on(seam, env(&temp, confirm_defaults), args, interrupts).await;
    (ran, sender)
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
    // The fixture's policy has a check hook for every changed host; the default policy none.
    let facts = usize::from(!policy.groups.is_empty());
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
            assert_eq!(prepared.facts.len(), facts, "{name}: the check hook's fact");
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
    let seam = Seam::new(None);
    let (ran, _) = confirmed(&seam, &["colmena", "--apply"]).await;
    assert_eq!(ran.code(), 1, "{:?}", ran.result);
    insta::assert_snapshot!(ran.log);
    assert!(
        ran.stderr
            .contains("scry: reading the rollout policy and building its hooks\n"),
        "{}",
        ran.stderr
    );
    assert!(
        seam.linked_at_lock.load(Ordering::Relaxed),
        "the hooks' out-link"
    );
    assert_eq!(ran.left, 0);
}

/// Spec 15.5: `--no-build` skips the toplevels' build, not the hooks'.
#[tokio::test]
async fn no_build_still_builds_the_hooks() {
    let seam = Seam::new(None);
    let args = ["flake", "--apply", "--no-build", "--on", "web-a"];
    let (ran, _) = confirmed(&seam, &args).await;
    assert_eq!(ran.code(), 0, "{:?}\n{}", ran.result, ran.log);
    assert!(seam.linked_at_lock.load(Ordering::Relaxed));
    let toplevels = |c: &Command| builds(c) && !has(c, "/hooks");
    assert!(!seam.ran(toplevels), "no toplevel build");
}

/// A hive without `flake.nix` has the default policy, without a `nix eval`: every changed host
/// at once, no hooks.
#[tokio::test]
async fn a_hive_nix_hive_has_the_default_policy() {
    let seam = Seam::new(Some(Box::new(|_, c| {
        let hive_search =
            c.program == "sh" && c.args.get(1).map(String::as_str) == Some(LOCATE.text());
        hive_search.then(|| ok("/hive.nix"))
    })));
    let (ran, _) = confirmed(&seam, &["colmena", "--apply"]).await;
    assert_eq!(ran.code(), 0, "{:?}\n{}", ran.result, ran.log);
    assert!(!seam.ran(|c| has(c, "scryRollout")));
    assert!(!ran.log.contains("lock"), "{}", ran.log);
    assert!(ran.log.contains("web-a verified") && ran.log.contains("web-b verified"));
}

/// An invalid policy fails the run before the selection is evaluated or built; a selection
/// that matches nothing is a usage error before the policy is read.
#[tokio::test]
async fn the_policy_is_read_after_the_selection_and_before_evaluation() {
    let invalid = || {
        Seam::new(Some(Box::new(|_, c| {
            has(c, "scryRollout")
                .then(|| ok(r#"{ "groups": { "web": { "members": [ "web-z" ] } } }"#))
        })))
    };
    let seam = invalid();
    let (ran, _) = confirmed(&seam, &["colmena", "--apply"]).await;
    assert_eq!(ran.code(), 1);
    assert!(ran.error().contains("web-z"), "{}", ran.error());
    let evaluated = |c: &Command| has(c, "config.system.build.toplevel");
    assert!(!seam.ran(evaluated), "no node evaluated");
    assert!(!seam.ran(builds), "nothing built");

    let seam = invalid();
    let (ran, _) = confirmed(&seam, &["colmena", "--apply", "--on", "nope"]).await;
    assert_eq!(ran.code(), 2, "{}", ran.error());
    assert!(!seam.ran(|c| has(c, "scryRollout")));
}

/// Apply tells hosts apart by name, so a name selected in two sets is a usage error.
#[tokio::test]
async fn a_name_in_two_sets_is_a_usage_error() {
    let seam = Seam::new(Some(Box::new(|_, c| {
        let listing = has(c, "#homeConfigurations") && has(c, "builtins.attrNames");
        listing.then(|| ok(r#"["web-a"]"#))
    })));
    let (ran, _) = confirmed(&seam, &["flake", "--apply", "--on", "web-*"]).await;
    assert_eq!(ran.code(), 2, "{:?}", ran.result);
    assert!(
        ran.error()
            .starts_with("--apply: web-a names a configuration in "),
        "{}",
        ran.error()
    );
    assert!(!seam.ran(|c| has(c, "scryRollout")));
}

/// A Ctrl-C waiting when execution starts: no run-level `pre` hook, no host, but the `post`
/// hooks (spec 15.10).
#[tokio::test]
async fn ctrl_c_before_execution_starts_nothing() {
    let seam = Seam::new(None);
    let temp = TempDir::new().unwrap();
    let (sender, interrupts) = mpsc::unbounded_channel();
    AT_START.set(Some(sender.clone()));
    let ran = scry_on(
        &seam,
        env(&temp, confirm_defaults),
        &["colmena", "--apply"],
        interrupts,
    )
    .await;
    assert_eq!(ran.code(), 1);
    assert!(!ran.log.contains("pre lock"), "{}", ran.log);
    assert!(ran.log.contains("post unlock ok"), "{}", ran.log);
    assert!(ran.log.contains("web-a  interrupted"), "{}", ran.log);
    assert!(ran.log.contains("web-b  interrupted"), "{}", ran.log);
}

/// The first Ctrl-C lets `web-a` finish and starts no further host; the second stops waiting
/// and skips the run-level `post` hooks (spec 15.10).
#[tokio::test]
async fn first_and_second_ctrl_c_during_execution() {
    for (count, web_a, unlock) in [(1, "verified", true), (2, "interrupted", false)] {
        let seam = Seam::new(None);
        let temp = TempDir::new().unwrap();
        let (sender, interrupts) = mpsc::unbounded_channel();
        *seam.on_drain.lock().unwrap() = Some((sender, count));
        let args = ["colmena", "--apply"];
        let ran = scry_on(&seam, env(&temp, confirm_defaults), &args, interrupts).await;
        assert_eq!(ran.code(), 1, "{count}");
        assert!(ran.log.contains("stopping"), "{}", ran.log);
        assert!(ran.log.contains(&format!("web-a  {web_a}")), "{}", ran.log);
        assert!(ran.log.contains("web-b  interrupted"), "{}", ran.log);
        assert_eq!(ran.log.contains("post unlock"), unlock, "{}", ran.log);
    }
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
