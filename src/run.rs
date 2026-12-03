//! The run (spec 4, 6.3): evaluate the selected configurations, build them, fetch each one in
//! its own task, and render the report. With `--apply` (spec 15.2) it also reads the policy,
//! prepares each configuration once its review has ended, asks the approval TUI which hosts to
//! activate, and executes them. The base worktree, the out-links and the seam's SSH masters are
//! released when the run ends, also on an error or Ctrl-C.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, ValueEnum};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use crate::apply::impact::{self, Start};
use crate::apply::progress::Progress;
use crate::apply::types::{Event, Impact, Policy};
use crate::apply::{execute, policy, prepare};
use crate::cli::{Cli, ColmenaArgs, Command, CommonArgs, FlakeArgs, Format};
use crate::exec::process::Process;
use crate::exec::{Exec, ExecError};
use crate::exit::{Outcome, UsageError, ignore_broken_pipe};
use crate::fetch::{self, BuildStep, Job, Toplevel, Wanted};
use crate::report::{self, ClosureKind, Configuration, Mode, Report, Side, Source, Status};
use crate::revision::{self, Cleanup, Revision};
use crate::source::select::{self, Candidate};
use crate::source::{Evaluated, Selected, colmena, flake, paths};
use crate::transport::machine::Machine;
use crate::{build_step, fixture, render, shared, tui};

/// The binary's entry point: parses the command line (clap exits 2 on a usage error), runs the
/// subcommand, prints a fatal error as `scry: <message>` (spec 9) and maps the outcome to the
/// exit code (spec 4.7).
pub fn main() -> ExitCode {
    crate::completions::complete_from_env();
    let cli = Cli::parse();
    let diff_style = cli.command.common().is_some_and(|common| common.exit_code);
    let outcome = dispatch(&cli.command).unwrap_or_else(|error| {
        // Not `eprintln!`, which panics when stderr is a terminal that hung up.
        let _ = writeln!(std::io::stderr(), "scry: {error:#}");
        Outcome::of_error(&error)
    });
    ExitCode::from(outcome.exit_code(diff_style))
}

fn dispatch(command: &Command) -> Result<Outcome> {
    if let Command::Completions { shell } = command {
        let mut stdout = std::io::stdout().lock();
        let written = crate::completions::registration(*shell, &mut stdout);
        ignore_broken_pipe(written).context("writing the completion script")?;
        return Ok(Outcome::NoChanges);
    }
    if fixture::demo::enabled() {
        eprintln!(
            "scry: {} is set: a synthetic fleet, no machine is contacted",
            fixture::demo::ENV
        );
    }
    let runtime = tokio::runtime::Runtime::new().context("starting the async runtime")?;
    let outcome = runtime.block_on(async {
        let exec = exec_from_env()?;
        let env = Env::from_process()?;
        let (sender, interrupts) = mpsc::unbounded_channel();
        tokio::spawn(signals(sender));
        // Not locked: the viewer writes to stdout from its own thread.
        let mut stdout = std::io::BufWriter::new(std::io::stdout());
        run(
            exec,
            command,
            &env,
            &mut stdout,
            &mut std::io::stderr(),
            interrupts,
        )
        .await
    });
    // A viewer thread stuck on a hung-up terminal must not keep the process alive.
    runtime.shutdown_background();
    outcome
}

/// The command seam: the fixture's fake when `SCRY_FIXTURE` is set (spec 11), else real
/// processes.
pub fn exec_from_env() -> Result<Arc<dyn Exec>> {
    if fixture::demo::enabled() {
        return Ok(Arc::new(fixture::demo::fake()));
    }
    Ok(Arc::new(Process::from_env()?))
}

/// Sends one message per `SIGINT`, `SIGTERM` or `SIGHUP` until the run stops listening.
/// Children run in their own process groups (ADR 0012), so the terminal's Ctrl-C reaches only
/// scry, which drops its work, closes the viewer and cleans up for each of them alike (ADR
/// 0051); in execution the first one stops starting hosts and the second stops waiting (spec
/// 15.10). The listeners live as long as this task, so no signal falls between two of them.
async fn signals(sender: mpsc::UnboundedSender<()>) {
    use tokio::signal::unix::{Signal, SignalKind, signal};
    async fn next(signal: &mut Option<Signal>) {
        let received = match signal {
            Some(signal) => signal.recv().await,
            None => None,
        };
        if received.is_none() {
            std::future::pending().await
        }
    }
    let [mut interrupt, mut terminate, mut hangup] = [
        SignalKind::interrupt(),
        SignalKind::terminate(),
        SignalKind::hangup(),
    ]
    .map(|kind| signal(kind).ok());
    loop {
        tokio::select! {
            () = next(&mut interrupt) => {}
            () = next(&mut terminate) => {}
            () = next(&mut hangup) => {}
        }
        if sender.send(()).is_err() {
            return;
        }
    }
}

/// The next message on `interrupts`; never, once no sender is left.
async fn interrupted(interrupts: &mut UnboundedReceiver<()>) {
    if interrupts.recv().await.is_none() {
        std::future::pending().await
    }
}

/// The viewer: [`tui::run`], or a stand-in in tests.
pub type Viewer = fn(
    Report,
    Vec<String>,
    mpsc::UnboundedReceiver<Configuration>,
    tui::Options,
    &AtomicBool,
) -> std::io::Result<tui::Finished>;

/// The approval viewer of `--apply`: [`tui::approve`], or a stand-in in tests.
pub type Approver = fn(
    Report,
    Vec<String>,
    mpsc::UnboundedReceiver<Configuration>,
    tui::Apply,
    tui::Options,
    &AtomicBool,
) -> std::io::Result<tui::Approved>;

/// Opens the execution log for `--color` and `NO_COLOR`, and returns what writes each event:
/// [`log_to_stderr`], or a stand-in in tests.
pub type Log = fn(crate::cli::Color, Option<&OsStr>) -> Box<dyn FnMut(&Event) + Send>;

/// The execution log on stderr, with progress bars when stderr can show them (spec 15.10).
pub fn log_to_stderr(
    color: crate::cli::Color,
    no_color: Option<&OsStr>,
) -> Box<dyn FnMut(&Event) + Send> {
    let mut progress = Progress::stderr(color, no_color);
    // Nothing to do when stderr is gone; execution goes on.
    Box::new(move |event| drop(progress.event(event)))
}

/// What the run reads from its surroundings, apart from the command seam.
#[derive(Debug, Clone)]
pub struct Env {
    /// colmena searches for the hive from here; a relative flake reference starts here.
    pub cwd: PathBuf,
    /// `$USER`, for the flake default selection and local targets (spec 4.8).
    pub user: Option<String>,
    /// Whether `scutil --get LocalHostName` names this machine too (spec 4.2).
    pub macos: bool,
    pub no_color: Option<OsString>,
    pub stdout_is_terminal: bool,
    /// `--apply` needs a terminal on stdin and stdout (spec 15.1).
    pub stdin_is_terminal: bool,
    /// The run's temporary directory goes here: out-links and the base worktree (spec 4.4, 4.5).
    pub temp_dir: PathBuf,
    /// Opened for `--format auto` when stdout is a terminal.
    pub viewer: Viewer,
    /// Opened instead of `viewer` with `--apply`.
    pub approver: Approver,
    /// Where execution's events go with `--apply`.
    pub log: Log,
}

impl Env {
    pub fn from_process() -> Result<Self> {
        Ok(Self {
            cwd: std::env::current_dir().context("reading the current directory")?,
            user: std::env::var("USER").ok().filter(|user| !user.is_empty()),
            macos: cfg!(target_os = "macos"),
            no_color: std::env::var_os("NO_COLOR"),
            stdout_is_terminal: std::io::stdout().is_terminal(),
            stdin_is_terminal: std::io::stdin().is_terminal(),
            temp_dir: std::env::temp_dir(),
            viewer: tui::run,
            approver: tui::approve,
            log: log_to_stderr,
        })
    }
}

/// Runs one comparing subcommand and writes its report to `out`, or shows it in the viewer.
/// Warnings and the build step's output go to `err`, before the viewer opens. Each message on
/// `interrupts` is one Ctrl-C (or `SIGTERM`, `SIGHUP`). The run ends early on the first one
/// before the viewer opens, while the viewer is open, or, without the viewer, before the report
/// is complete: its commands are killed by drop and the run fails as with unfinished
/// configurations (spec 4.7, 6.3). With `--apply`, execution counts them itself (spec 15.10).
/// However it ends, the base worktree, the temporary directory and the seam's connections are
/// released.
pub async fn run(
    exec: Arc<dyn Exec>,
    command: &Command,
    env: &Env,
    out: &mut impl Write,
    err: &mut impl Write,
    interrupts: UnboundedReceiver<()>,
) -> Result<Outcome> {
    let temp = tempfile::Builder::new()
        .prefix("scry-")
        .tempdir_in(&env.temp_dir)
        .context("creating the run's temporary directory")?;
    let cleanup = Cleanup::default();
    let result = work(
        &exec,
        command,
        env,
        temp.path(),
        &cleanup,
        out,
        err,
        interrupts,
    )
    .await;
    cleanup.remove(&*exec).await;
    exec.shutdown().await;
    drop(temp);
    result
}

/// A selected configuration after evaluation and build: fetch it, or it is already final.
#[derive(Debug)]
enum Plan {
    Fetch(Job),
    Done(Configuration),
}

/// How long the run waits for the viewer to restore the terminal once told to quit.
const VIEWER_GRACE: Duration = Duration::from_secs(1);

/// `--format auto` on a terminal opens the viewer (spec 4.6).
fn viewer(format: Format, stdout_is_terminal: bool) -> bool {
    format == Format::Auto && stdout_is_terminal
}

#[allow(clippy::too_many_arguments)]
async fn work(
    exec: &Arc<dyn Exec>,
    command: &Command,
    env: &Env,
    temp: &Path,
    cleanup: &Cleanup,
    out: &mut impl Write,
    err: &mut impl Write,
    mut interrupts: UnboundedReceiver<()>,
) -> Result<Outcome> {
    if let Some(common) = command.common().filter(|_| command.apply()) {
        check_apply(common, env)?;
    }
    let inventory = async {
        Ok(match command {
            Command::Colmena(args) => {
                let (mode, plans, policy) = colmena(exec, args, env, temp, cleanup, err).await?;
                (&args.common, mode, plans, policy)
            }
            Command::Flake(args) => {
                let (mode, plans, policy) = flake(exec, args, env, temp, cleanup, err).await?;
                (&args.common, mode, plans, policy)
            }
            Command::Paths(args) => (
                &args.common,
                Mode::Paths,
                vec![Plan::Fetch(paths::job(args))],
                None,
            ),
            Command::Completions { .. } => {
                bail!("`scry completions` prints a script, not a report")
            }
        })
    };
    let (common, mode, plans, policy) = tokio::select! {
        prepared = inventory => prepared?,
        () = interrupted(&mut interrupts) => bail!("interrupted"),
    };
    let mut report = Report {
        schema_version: report::SCHEMA_VERSION,
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
        mode,
        configurations: Vec::new(),
        shared: Vec::new(),
    };
    let mut names: Vec<String> = plans
        .iter()
        .map(|plan| match plan {
            Plan::Fetch(job) => job.name.clone(),
            Plan::Done(configuration) => configuration.name.clone(),
        })
        .collect();
    names.sort();
    let color = render::color_enabled(
        common.color,
        env.no_color.as_deref(),
        env.stdout_is_terminal,
    );
    let options = tui::Options {
        expand_churn: common.expand_churn,
        color,
        word_highlight: common.word_highlight,
    };
    if let Some(policy) = policy {
        let review = Review {
            header: report,
            names,
            plans,
            options,
        };
        return apply(exec, env, common, review, policy, interrupts).await;
    }
    let (sender, events) = mpsc::unbounded_channel();
    let fetching = fetch_all(exec, plans, common, sender, None);

    if viewer(common.format, env.stdout_is_terminal) {
        let header = report.clone();
        let quit = Arc::new(AtomicBool::new(false));
        let shown = Arc::clone(&quit);
        let open = env.viewer;
        // A thread of its own, so the tasks fetch while the viewer blocks.
        let mut viewer =
            tokio::task::spawn_blocking(move || open(header, names, events, options, &shown));
        tokio::pin!(fetching);
        let mut fetched = false;
        // In raw mode Ctrl-C is a key that quits the viewer; a signal, or a failure here,
        // tells it to quit, and the run waits for the terminal to be restored before it ends.
        let failure = loop {
            tokio::select! {
                finished = &mut viewer => {
                    let finished = finished
                        .map_err(|error| anyhow!("the viewer failed: {error}"))?
                        .context("running the viewer")?;
                    // Returning drops `fetching`, which kills what still runs.
                    report.configurations = finished.configurations;
                    return Ok(Outcome::of_report(&report, !finished.all_finished));
                }
                fetched_all = &mut fetching, if !fetched => match fetched_all {
                    Ok(_) => fetched = true,
                    Err(error) => break error,
                },
                () = interrupted(&mut interrupts) => break anyhow!("interrupted"),
            }
        };
        quit.store(true, Ordering::Relaxed);
        // A viewer blocked reading a terminal that hung up never sees the flag (crossterm's
        // poll blocks in `read` on such a tty), so the run cleans up without it; `dispatch`
        // does not wait for its thread either.
        let _ = tokio::time::timeout(VIEWER_GRACE, viewer).await;
        return Err(failure);
    }

    drop((names, events));
    report.configurations = tokio::select! {
        fetched = fetching => fetched?.into_iter().map(|f| f.configuration).collect(),
        () = interrupted(&mut interrupts) => bail!("interrupted"),
    };
    report.configurations.sort_by(|a, b| a.name.cmp(&b.name));
    report.shared = shared::shared(&report.configurations);
    let written = match common.format {
        Format::Json => render::json::write(&report, out),
        Format::Text | Format::Auto => {
            let options = render::text::Options {
                color,
                expand_churn: common.expand_churn,
                word_highlight: common.word_highlight,
            };
            render::text::write(&report, options, out)
        }
    };
    ignore_broken_pipe(written.and_then(|()| out.flush())).context("writing the report")?;
    Ok(Outcome::of_report(&report, false))
}

/// Apply mode's prepare step, beside each configuration's review (spec 15.3).
#[derive(Clone)]
struct Preparing {
    policy: Arc<Policy>,
    /// Each configuration's impact, sent once when its prepare has ended.
    impacts: mpsc::UnboundedSender<(String, Impact)>,
}

/// A configuration whose review, and in apply mode prepare, has ended.
struct Fetched {
    configuration: Configuration,
    /// The impact, and the machine the configuration is activated on.
    prepared: Option<(Impact, Machine)>,
}

/// Fetches every configuration in its own task, at most `--jobs` at once, each sent on
/// `events` as soon as it is final. With `preparing`, each one is then prepared, at most
/// `--jobs` at once as well, and its impact sent. In plan order.
async fn fetch_all(
    exec: &Arc<dyn Exec>,
    plans: Vec<Plan>,
    common: &CommonArgs,
    events: mpsc::UnboundedSender<Configuration>,
    preparing: Option<Preparing>,
) -> Result<Vec<Fetched>> {
    let fetches = Arc::new(Semaphore::new(common.jobs.get()));
    let prepares = Arc::new(Semaphore::new(common.jobs.get()));
    let timeout = Duration::from_secs(common.timeout);
    let tasks = plans.into_iter().map(|plan| {
        let (exec, events, preparing) = (Arc::clone(exec), events.clone(), preparing.clone());
        let (fetches, prepares) = (Arc::clone(&fetches), Arc::clone(&prepares));
        async move {
            let (configuration, machines) = match plan {
                Plan::Fetch(job) => {
                    let _permit = fetches.acquire().await.expect("never closed");
                    let machines = (job.old.machine.clone(), job.new.machine.clone());
                    (fetch::configuration(&*exec, &job).await, Some(machines))
                }
                Plan::Done(configuration) => (configuration, None),
            };
            // Text and JSON do not listen.
            let _ = events.send(configuration.clone());
            let Some(preparing) = preparing else {
                return Fetched {
                    configuration,
                    prepared: None,
                };
            };
            // Only a fetched configuration has machines; any other ended in an error, whose
            // impact prepare decides without a machine.
            let (machine, new_machine) = machines.unwrap_or((Machine::Local, Machine::Local));
            let impact = match impact::start(&configuration) {
                // No step, so no permit: an offline host does not wait behind another's copy.
                Start::Final(impact) => impact,
                Start::PendingRead | Start::Steps => {
                    let _permit = prepares.acquire().await.expect("never closed");
                    let job = prepare::Job {
                        review: &configuration,
                        machine: &machine,
                        new_machine: &new_machine,
                        policy: &preparing.policy,
                        timeout,
                    };
                    prepare::prepare(&*exec, &job).await
                }
            };
            let _ = preparing
                .impacts
                .send((configuration.name.clone(), impact.clone()));
            Fetched {
                configuration,
                prepared: Some((impact, machine)),
            }
        }
    });
    // The tasks take their own permits, so a slow prepare holds no fetch back.
    each(&Arc::new(Semaphore::new(Semaphore::MAX_PERMITS)), tasks).await
}

/// `--apply`'s usage errors that clap cannot express (spec 15.1): `--format text` and `json`,
/// and a missing terminal, since approval needs the TUI.
fn check_apply(common: &CommonArgs, env: &Env) -> Result<()> {
    if common.format != Format::Auto {
        let format = common.format.to_possible_value().expect("not skipped");
        return Err(UsageError(format!(
            "the argument '--apply' cannot be used with '--format {}'",
            format.get_name()
        ))
        .into());
    }
    if !(env.stdin_is_terminal && env.stdout_is_terminal) {
        return Err(UsageError("--apply needs a terminal".to_owned()).into());
    }
    Ok(())
}

/// What the approval viewer shows of the review.
struct Review {
    header: Report,
    /// The selected configurations in name order.
    names: Vec<String>,
    plans: Vec<Plan>,
    options: tui::Options,
}

/// Apply mode after the build step (spec 15.2): review and prepare while the approval viewer
/// is open, then execution of the chosen hosts with the log on stderr, once the viewer has
/// restored the terminal. Quitting at approval exits 0; so does a run whose every chosen host
/// was verified (spec 15.10).
async fn apply(
    exec: &Arc<dyn Exec>,
    env: &Env,
    common: &CommonArgs,
    review: Review,
    policy: Policy,
    mut interrupts: UnboundedReceiver<()>,
) -> Result<Outcome> {
    let (sender, events) = mpsc::unbounded_channel();
    let (prepared, impacts) = mpsc::unbounded_channel();
    let preparing = Preparing {
        policy: Arc::new(policy.clone()),
        impacts: prepared,
    };
    let fetching = fetch_all(exec, review.plans, common, sender, Some(preparing));
    let input = tui::Apply {
        policy: policy.clone(),
        jobs: common.jobs,
        impacts,
    };
    let quit = Arc::new(AtomicBool::new(false));
    let shown = Arc::clone(&quit);
    let (open, header, names, options) =
        (env.approver, review.header, review.names, review.options);
    let mut approval =
        tokio::task::spawn_blocking(move || open(header, names, events, input, options, &shown));
    tokio::pin!(fetching);
    let mut fetched = None;
    // As with the viewer: a signal or a failure here tells it to quit.
    let ended = loop {
        tokio::select! {
            approved = &mut approval => break Ok(approved),
            fetched_all = &mut fetching, if fetched.is_none() => match fetched_all {
                Ok(all) => fetched = Some(all),
                Err(error) => break Err(error),
            },
            () = interrupted(&mut interrupts) => break Err(anyhow!("interrupted")),
        }
    };
    let approved = match ended {
        Ok(approved) => approved
            .map_err(|error| anyhow!("the viewer failed: {error}"))?
            .context("running the viewer")?,
        Err(failure) => {
            quit.store(true, Ordering::Relaxed);
            let _ = tokio::time::timeout(VIEWER_GRACE, approval).await;
            return Err(failure);
        }
    };
    // Returning drops `fetching`, which kills what still reviews or prepares.
    let Some(chosen) = approved.chosen else {
        return Ok(Outcome::of_apply(true));
    };
    // Confirming needs every prepare result, so the tasks are ending.
    let fetched = match fetched {
        Some(fetched) => fetched,
        None => fetching.await?,
    };
    let hosts = chosen
        .iter()
        .map(|(name, action)| {
            let found = fetched.iter().find(|f| f.configuration.name == *name);
            match found.map(|f| (&f.configuration.new, &f.prepared)) {
                Some((Some(new), Some((Impact::Prepared(prepared), machine)))) => {
                    Ok(execute::Host {
                        name,
                        machine,
                        toplevel: &new.path,
                        action: *action,
                        prepared,
                    })
                }
                _ => Err(anyhow!("{name} was chosen but is not prepared")),
            }
        })
        .collect::<Result<Vec<_>>>()?;

    let mut log = (env.log)(common.color, env.no_color.as_deref());
    let (sender, mut events) = mpsc::unbounded_channel();
    // `sender` goes with the execution, which closes `events` when it ends.
    let executing = async move {
        execute::execute(&**exec, &policy, &hosts, common.jobs, interrupts, &sender).await
    };
    let logging = async {
        while let Some(event) = events.recv().await {
            log(&event);
        }
    };
    let (summary, ()) = tokio::join!(executing, logging);
    Ok(Outcome::of_apply(summary.success()))
}

/// Runs each future in its own task, at most as many at once as `limit` has permits. The
/// results come in input order. A task that panicked fails the whole, so the run still
/// cleans up. Dropping this future aborts the tasks, which kills their commands.
async fn each<T, F>(limit: &Arc<Semaphore>, futures: impl IntoIterator<Item = F>) -> Result<Vec<T>>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let mut tasks = JoinSet::new();
    for (i, future) in futures.into_iter().enumerate() {
        let limit = Arc::clone(limit);
        tasks.spawn(async move {
            let _permit = limit.acquire_owned().await.expect("never closed");
            (i, future.await)
        });
    }
    let mut results: Vec<Option<T>> = std::iter::repeat_with(|| None).take(tasks.len()).collect();
    while let Some(joined) = tasks.join_next().await {
        let (i, result) = joined.map_err(|error| anyhow!("{error}"))?;
        results[i] = Some(result);
    }
    Ok(results
        .into_iter()
        .map(|r| r.expect("every task joined"))
        .collect())
}

/// The plans, and with `--apply` the policy.
type Planned = (Mode, Vec<Plan>, Option<Policy>);

/// `scry colmena` up to the plans: version check, revision, step 1, selection, with `--apply`
/// the policy, step 2 for head and base, build step.
async fn colmena(
    exec: &Arc<dyn Exec>,
    args: &ColmenaArgs,
    env: &Env,
    temp: &Path,
    cleanup: &Cleanup,
    err: &mut impl Write,
) -> Result<Planned> {
    colmena::check(&**exec).await?;
    let flake = colmena::check_lock(&**exec, &env.cwd).await?;
    let revision = match &args.source.base {
        Some(rev) => {
            let worktree = temp.join("worktree");
            let open = revision::open(&**exec, &env.cwd, HIVES, rev, &worktree, cleanup);
            Some(open.await?)
        }
        None => None,
    };
    let _ = writeln!(err, "scry: evaluating the hive");
    let mut nodes = colmena::nodes(&**exec, &env.cwd)
        .await
        .context("evaluating the hive")?;
    if args.build_on_target {
        nodes.iter_mut().for_each(|n| n.build_on_target = true);
    }
    if nodes.is_empty() {
        bail!("the hive has no nodes");
    }
    let candidates: Vec<Candidate<'_>> = nodes
        .iter()
        .map(|n| Candidate {
            name: &n.name,
            tags: &n.tags,
        })
        .collect();
    let chosen = match &args.source.on {
        Some(patterns) => select::select(&candidates, patterns, true)?,
        None => (0..nodes.len()).collect(),
    };
    let policy = if args.source.apply {
        let names: Vec<String> = nodes.iter().map(|n| n.name.clone()).collect();
        Some(rollout_policy(exec, flake.as_deref(), &names, temp, err).await?)
    } else {
        None
    };
    let selected: Vec<Selected> = chosen
        .iter()
        .map(|&i| match revision {
            Some(_) => Selected::local(&nodes[i].name, ClosureKind::Nixos),
            None => colmena::selected(&nodes[i]),
        })
        .collect();

    progress_evaluating(err, selected.len(), "node", revision.is_some());
    let evals = Arc::new(Semaphore::new(args.common.eval_jobs.get()));
    let head = selected.iter().map(|s| {
        let (exec, dir, name, error) = (
            Arc::clone(exec),
            env.cwd.clone(),
            s.name.clone(),
            s.error.clone(),
        );
        async move {
            if let Some(error) = error {
                bail!(error);
            }
            colmena::evaluate(&*exec, &dir, &name).await
        }
    });
    let base = match &revision {
        None => None,
        Some(revision) => {
            let present = async {
                if !revision.has_source(&**exec, HIVES).await? {
                    return Ok(HashSet::new());
                }
                let nodes = colmena::nodes(&**exec, &revision.dir).await?;
                anyhow::Ok(nodes.into_iter().map(|n| n.name).collect())
            };
            let present: Arc<Result<HashSet<String>, String>> =
                Arc::new(present.await.map_err(|error| format!("{error:#}")));
            Some(selected.iter().map(move |s| {
                let (exec, dir, name, present) = (
                    Arc::clone(exec),
                    revision.dir.clone(),
                    s.name.clone(),
                    Arc::clone(&present),
                );
                async move {
                    match &*present {
                        Err(error) => Err(anyhow!("{error}")),
                        Ok(names) if !names.contains(&name) => Ok(None),
                        Ok(_) => colmena::evaluate(&*exec, &dir, &name).await.map(Some),
                    }
                }
            }))
        }
    };
    let (head, base) = evaluate(&evals, head, base).await?;

    if !args.source.no_build {
        match &revision {
            None => {
                let names: Vec<String> = selected
                    .iter()
                    .zip(&head)
                    .filter(|(_, head)| head.is_ok())
                    .map(|(s, _)| s.name.clone())
                    .collect();
                let built =
                    build_step::colmena(&**exec, &env.cwd, &names, args.build_on_target).await;
                not_built(err, built);
            }
            Some(_) => build_revision(&**exec, &head, base.as_deref(), temp, err).await,
        }
    }
    let (mode, plans) = plans(
        Source::Colmena,
        revision,
        selected,
        head,
        base,
        &args.common,
        args.source.no_build,
    );
    Ok((mode, plans, policy))
}

/// `scry flake` up to the plans: `REF#name`, revision, listing, selection, with `--apply` the
/// policy, one evaluation per configuration for head and base, build step.
async fn flake(
    exec: &Arc<dyn Exec>,
    args: &FlakeArgs,
    env: &Env,
    temp: &Path,
    cleanup: &Cleanup,
    err: &mut impl Write,
) -> Result<Planned> {
    let (reference, name) = flake::split(&args.reference)?;
    if name.is_some() && args.source.on.is_some() {
        return Err(UsageError(format!(
            "{}: give either REF#name or --on, not both",
            args.reference
        ))
        .into());
    }
    let revision = match &args.source.base {
        None => None,
        // Nix reads a reference as a path only when it starts with `.` or `/`.
        Some(_) if !reference.starts_with(['.', '/']) => {
            return Err(UsageError(format!(
                "--base needs a flake in a local git checkout, such as `.`; {reference} is not a path"
            ))
            .into());
        }
        Some(rev) => {
            let source = env.cwd.join(reference);
            let worktree = temp.join("worktree");
            let open = revision::open(&**exec, &source, FLAKES, rev, &worktree, cleanup);
            Some(open.await?)
        }
    };
    let _ = writeln!(err, "scry: listing the configurations of {reference}");
    let entries = flake::list(&**exec, reference).await?;
    if entries.is_empty() {
        bail!("{reference} has no nixosConfigurations, darwinConfigurations or homeConfigurations");
    }
    let hosts = match revision {
        None => flake::hosts(&**exec, env.macos).await?,
        Some(_) => Vec::new(),
    };
    let here = flake::Here {
        hosts: &hosts,
        user: env.user.as_deref(),
    };
    let chosen = if let Some(name) = name {
        vec![flake::by_name(&entries, name)?]
    } else if let Some(patterns) = &args.source.on {
        let candidates: Vec<Candidate<'_>> = entries
            .iter()
            .map(|e| Candidate {
                name: &e.name,
                tags: &[],
            })
            .collect();
        select::select(&candidates, patterns, false)?
    } else if revision.is_some() {
        (0..entries.len()).collect()
    } else {
        let chosen = here.select(&entries);
        if chosen.is_empty() {
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            let user = env.user.as_deref().unwrap_or("unset");
            return Err(UsageError(format!(
                "no configuration of {reference} belongs to this machine (host {}, user {user}); \
                 select from {} with --on",
                hosts.join(" or "),
                names.join(", ")
            ))
            .into());
        }
        chosen
    };
    let policy = if args.source.apply {
        unique_names(&entries, &chosen)?;
        let names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
        Some(rollout_policy(exec, Some(reference), &names, temp, err).await?)
    } else {
        None
    };
    for given in &args.targets {
        if !chosen.iter().any(|&i| entries[i].name == given.name) {
            let _ = writeln!(
                err,
                "scry: warning: --target {}={}: {} is not selected",
                given.name, given.target, given.name
            );
        }
    }
    let selected: Vec<Selected> = chosen
        .iter()
        .map(|&i| match revision {
            Some(_) => Selected::local(&entries[i].name, entries[i].set.kind()),
            None => here.selected(&entries[i], &args.targets),
        })
        .collect();
    let entry = |i: usize| entries[chosen[i]].clone();

    progress_evaluating(err, selected.len(), "configuration", revision.is_some());
    let evals = Arc::new(Semaphore::new(args.common.eval_jobs.get()));
    let head = selected.iter().enumerate().map(|(i, s)| {
        let (exec, flake, entry, error) = (
            Arc::clone(exec),
            reference.to_owned(),
            entry(i),
            s.error.clone(),
        );
        async move {
            if let Some(error) = error {
                bail!(error);
            }
            flake::evaluate(&*exec, &flake, &entry).await
        }
    });
    let base = match &revision {
        None => None,
        Some(revision) => {
            let at = revision.dir.to_string_lossy().into_owned();
            let present = async {
                if !revision.has_source(&**exec, FLAKES).await? {
                    return Ok(HashSet::new());
                }
                anyhow::Ok(flake::list(&**exec, &at).await?.into_iter().collect())
            };
            let present: Arc<Result<HashSet<flake::Entry>, String>> =
                Arc::new(present.await.map_err(|error| format!("{error:#}")));
            Some((0..selected.len()).map(move |i| {
                let (exec, at, entry, present) =
                    (Arc::clone(exec), at.clone(), entry(i), Arc::clone(&present));
                async move {
                    match &*present {
                        Err(error) => Err(anyhow!("{error}")),
                        Ok(entries) if !entries.contains(&entry) => Ok(None),
                        Ok(_) => flake::evaluate(&*exec, &at, &entry).await.map(Some),
                    }
                }
            }))
        }
    };
    let (head, base) = evaluate(&evals, head, base).await?;

    if !args.source.no_build {
        match &revision {
            None => {
                let built = build_step::nix(&**exec, &drvs(&head), &temp.join("new")).await;
                not_built(err, built);
            }
            Some(_) => build_revision(&**exec, &head, base.as_deref(), temp, err).await,
        }
    }
    let (mode, plans) = plans(
        Source::Flake,
        revision,
        selected,
        head,
        base,
        &args.common,
        args.source.no_build,
    );
    Ok((mode, plans, policy))
}

/// Apply mode tells hosts apart by name: prepare, approval and execution would mix up two
/// selected configurations of one name in different sets (ADR 0150).
fn unique_names(entries: &[flake::Entry], chosen: &[usize]) -> Result<(), UsageError> {
    for (at, &i) in chosen.iter().enumerate() {
        let name = &entries[i].name;
        if let Some(&j) = chosen[at + 1..].iter().find(|&&j| entries[j].name == *name) {
            return Err(UsageError(format!(
                "--apply: {name} names a configuration in {} and in {}, which apply cannot \
                 tell apart; leave it out of the selection",
                entries[i].set.attribute(),
                entries[j].set.attribute()
            )));
        }
    }
    Ok(())
}

/// The policy of `flake` (spec 15.5), with its hooks built right after it is read, after the
/// selection and before any evaluation or build of the toplevels; `None` (a hive without `flake.nix`) has the default
/// policy. `names` are every configuration of the source.
async fn rollout_policy(
    exec: &Arc<dyn Exec>,
    flake: Option<&str>,
    names: &[String],
    temp: &Path,
    err: &mut impl Write,
) -> Result<Policy> {
    let Some(flake) = flake else {
        return Ok(Policy::default());
    };
    // Both capture their output, and a hook may need a build.
    let _ = writeln!(
        err,
        "scry: reading the rollout policy and building its hooks"
    );
    let policy = policy::read(&**exec, flake, names).await?;
    policy::build(&**exec, &policy, temp).await?;
    Ok(policy)
}

/// The files colmena and Nix look for, in their order.
const HIVES: &[&str] = &["flake.nix", "hive.nix"];
const FLAKES: &[&str] = &["flake.nix"];

type Head = Vec<Result<Evaluated>>;
type Base = Vec<Result<Option<Evaluated>>>;

/// Evaluates head and, in revision mode, base, together under `--eval-jobs`.
async fn evaluate<H, B>(
    limit: &Arc<Semaphore>,
    head: impl IntoIterator<Item = H>,
    base: Option<impl IntoIterator<Item = B>>,
) -> Result<(Head, Option<Base>)>
where
    H: Future<Output = Result<Evaluated>> + Send + 'static,
    B: Future<Output = Result<Option<Evaluated>>> + Send + 'static,
{
    let base = async {
        match base {
            Some(base) => each(limit, base).await.map(Some),
            None => Ok(None),
        }
    };
    let (head, base) = tokio::join!(each(limit, head), base);
    Ok((head?, base?))
}

fn drvs<'a>(evaluated: impl IntoIterator<Item = &'a Result<Evaluated>>) -> Vec<String> {
    evaluated
        .into_iter()
        .filter_map(|e| e.as_ref().ok())
        .map(|e| e.drv.clone())
        .collect()
}

/// Revision mode: one `nix build` per revision, everything on this machine (spec 4.4).
async fn build_revision(
    exec: &dyn Exec,
    head: &Head,
    base: Option<&[Result<Option<Evaluated>>]>,
    temp: &Path,
    err: &mut impl Write,
) {
    not_built(
        err,
        build_step::nix(exec, &drvs(head), &temp.join("new")).await,
    );
    let base: Vec<Result<Evaluated>> = base
        .unwrap_or_default()
        .iter()
        .filter_map(|b| match b {
            Ok(Some(evaluated)) => Some(Ok(evaluated.clone())),
            _ => None,
        })
        .collect();
    not_built(
        err,
        build_step::nix(exec, &drvs(&base), &temp.join("old")).await,
    );
}

/// A build that could not start gets a line of its own; the run goes on (spec 4.4).
/// Evaluation captures its output and can take seconds per configuration, so the run says what
/// it waits on (spec 4.4).
fn progress_evaluating(err: &mut impl Write, count: usize, noun: &str, revision: bool) {
    let plural = if count == 1 { "" } else { "s" };
    let sides = if revision { " at head and base" } else { "" };
    let _ = writeln!(err, "scry: evaluating {count} {noun}{plural}{sides}");
}

fn not_built(err: &mut impl Write, built: Result<(), ExecError>) {
    if let Err(error) = built {
        let _ = writeln!(err, "scry: the build step did not run: {error}");
    }
}

/// Each selected configuration as a job, or as a final configuration when its evaluation
/// failed or it is absent at base.
fn plans(
    source: Source,
    revision: Option<Revision>,
    selected: Vec<Selected>,
    head: Head,
    base: Option<Base>,
    common: &CommonArgs,
    no_build: bool,
) -> (Mode, Vec<Plan>) {
    let build = Some(if no_build {
        BuildStep::Skipped
    } else {
        BuildStep::Ran
    });
    let built = |machine: &Machine, evaluated: &Evaluated| Wanted {
        machine: machine.clone(),
        toplevel: Toplevel::Path {
            path: evaluated.out.clone(),
            build,
        },
    };
    let short = revision
        .as_ref()
        .map(|r| r.base.rev.chars().take(7).collect::<String>());
    let mut base = base.map(Vec::into_iter);
    let plans = selected
        .into_iter()
        .zip(head)
        .map(|(s, head)| {
            let base = base
                .as_mut()
                .map(|b| b.next().expect("one per configuration"));
            let done = |status: Status, new: Option<Side>| {
                Plan::Done(Configuration {
                    name: s.name.clone(),
                    source,
                    kind: ClosureKind::Unknown,
                    target: match &s.old {
                        Machine::Remote(remote) => Some(remote.target.to_string()),
                        Machine::Local => None,
                    },
                    status,
                    old: None,
                    new,
                })
            };
            let failed = |error: anyhow::Error| {
                done(
                    Status::Error {
                        error: format!("{error:#}"),
                    },
                    None,
                )
            };
            let head = match head {
                Ok(head) => head,
                Err(error) => return failed(error),
            };
            let old = match base {
                None => Wanted {
                    machine: s.old.clone(),
                    toplevel: Toplevel::Current(s.kind),
                },
                Some(Err(error)) => {
                    let short = short.as_deref().unwrap_or_default();
                    return failed(error.context(format!("at base {short}")));
                }
                Some(Ok(None)) => {
                    let new = Side {
                        path: head.out.clone(),
                        system_version: None,
                        location: s.new.location(),
                    };
                    return done(Status::AbsentAtBase, Some(new));
                }
                Some(Ok(Some(base))) => built(&Machine::Local, &base),
            };
            Plan::Fetch(Job {
                name: s.name.clone(),
                source,
                old,
                new: built(&s.new, &head),
                max_file_size: common.max_file_size,
                timeout: Duration::from_secs(common.timeout),
            })
        })
        .collect();
    let mode = match revision {
        Some(revision) => Mode::Revision {
            base: revision.base,
            head: revision.head,
        },
        None => Mode::Deployed,
    };
    (mode, plans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_only_for_auto_on_a_terminal() {
        assert!(viewer(Format::Auto, true));
        assert!(!viewer(Format::Auto, false));
        assert!(!viewer(Format::Text, true));
        assert!(!viewer(Format::Json, true));
    }
}
