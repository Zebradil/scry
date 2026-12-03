//! Execution (spec 15.8, 15.10): the run-level hooks around the chosen hosts, and each host's
//! procedure in the order [`Schedule`] gives: `pre` hooks, system profile, activation through
//! `systemd-run`, reboot and reconnect, verification ([`verify`]), `post` hooks. Ctrl-C stops
//! starting hosts; a second one stops waiting. Readings of the spec: ADR 0130.

use std::collections::BTreeMap;
use std::future::Future;
use std::num::NonZeroUsize;
use std::task::Poll;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::apply::hook::{self, Context};
use crate::apply::policy;
use crate::apply::prepare::{as_root, sudo_refused};
use crate::apply::schedule::Schedule;
use crate::apply::types::{Action, Event, Hook, Outcome, Phase, Policy, Prepared, Step, Timeouts};
use crate::apply::verify;
use crate::exec::{BoxFuture, Command, Exec, ExecError, LineSink, Output};
use crate::transport::machine::Machine;

/// The system profile; `nix-env --set` points it at the planned toplevel.
pub const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The interval of every poll on a target, and the bound of each one (spec 15.8).
const POLL: Duration = Duration::from_secs(5);

/// A chosen host and what to do to it.
#[derive(Debug, Clone, Copy)]
pub struct Host<'a> {
    /// The configuration name.
    pub name: &'a str,
    /// Where it is activated: its target, or this machine.
    pub machine: &'a Machine,
    /// The planned toplevel: the reviewed new toplevel.
    pub toplevel: &'a str,
    pub action: Action,
    pub prepared: &'a Prepared,
}

/// How execution ended, for the exit code (spec 15.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    /// Every chosen host in plan order.
    pub hosts: Vec<(String, Outcome)>,
    /// The run-level hooks that failed, by name.
    pub failed_hooks: Vec<String>,
}

impl Summary {
    /// Every host verified and no run-level hook failed: exit 0.
    pub fn success(&self) -> bool {
        self.failed_hooks.is_empty() && self.hosts.iter().all(|(_, o)| *o == Outcome::Verified)
    }
}

/// Executes the chosen hosts: the run-level `pre` hooks, the hosts as the scheduler starts them
/// (at most `jobs` at once outside groups), the run-level `post` hooks. Each message on
/// `interrupts` is one Ctrl-C (or `SIGTERM`, `SIGHUP`). Every chosen host ends with one
/// [`Event::Ended`]; the events go to `events` in the order [`Event`] documents.
pub async fn execute(
    exec: &dyn Exec,
    policy: &Policy,
    hosts: &[Host<'_>],
    jobs: NonZeroUsize,
    interrupts: UnboundedReceiver<()>,
    events: &UnboundedSender<Event>,
) -> Summary {
    let unit = format!("scry-switch-{}", run_id());
    let mut schedule = Schedule::new(policy, hosts.iter().map(|h| h.name), jobs);
    let plan = schedule.plan();
    let mut run = Run {
        ctx: Ctx {
            exec,
            policy,
            events,
            unit: &unit,
        },
        interrupts,
        ctrl_c: 0,
        outcomes: BTreeMap::new(),
        failed_hooks: Vec::new(),
    };
    run.ctx.emit(Event::Started {
        hosts: plan.clone(),
    });
    run.phases(&mut schedule, hosts, &plan).await;
    run.ctx.emit(Event::Finished);
    Summary {
        hosts: plan
            .into_iter()
            .map(|host| {
                let outcome = run.outcomes.remove(&host).unwrap_or(Outcome::Interrupted);
                (host, outcome)
            })
            .collect(),
        failed_hooks: run.failed_hooks,
    }
}

/// What every host's procedure shares.
#[derive(Clone, Copy)]
struct Ctx<'a> {
    exec: &'a dyn Exec,
    policy: &'a Policy,
    events: &'a UnboundedSender<Event>,
    /// `scry-switch-<run id>`: one name per run, on every target.
    unit: &'a str,
}

impl Ctx<'_> {
    fn emit(&self, event: Event) {
        // The progress output may be gone; execution goes on regardless.
        let _ = self.events.send(event);
    }

    fn step(&self, host: &str, step: Step) {
        self.emit(Event::Step {
            host: host.to_owned(),
            step,
        });
    }
}

/// The second Ctrl-C: stop waiting.
struct Stopped;

struct Run<'a> {
    ctx: Ctx<'a>,
    interrupts: UnboundedReceiver<()>,
    ctrl_c: usize,
    /// Hosts that have ended.
    outcomes: BTreeMap<String, Outcome>,
    failed_hooks: Vec<String>,
}

impl Run<'_> {
    async fn phases(&mut self, schedule: &mut Schedule, hosts: &[Host<'_>], plan: &[String]) {
        let ran = match self.run_hooks(Phase::Pre, plan).await {
            Ok(None) => self.hosts(schedule, hosts, plan).await,
            Ok(Some(hook)) => {
                self.end_rest(plan, &Outcome::Blocked { by: hook });
                Ok(())
            }
            Err(Stopped) => Err(Stopped),
        };
        match ran {
            // A second Ctrl-C during the `post` hooks leaves nothing else to end.
            Ok(()) => {
                let _ = self.run_hooks(Phase::Post, plan).await;
            }
            Err(Stopped) => self.end_rest(plan, &Outcome::Interrupted),
        }
    }

    /// Runs the run-level hooks of `phase` in order. `pre` stops at the first failure and
    /// returns its name, and after a Ctrl-C starts no further hook; `post` hooks all run, since
    /// they clean up, until a second Ctrl-C.
    async fn run_hooks(
        &mut self,
        phase: Phase,
        plan: &[String],
    ) -> Result<Option<String>, Stopped> {
        let ctx = self.ctx;
        let hooks = match phase {
            Phase::Pre => &ctx.policy.hooks.pre,
            Phase::Check | Phase::Post => &ctx.policy.hooks.post,
        };
        let timeout = seconds(ctx.policy.timeouts.hook.or(Timeouts::DEFAULT.hook));
        for hook in hooks {
            self.drain();
            if self.ctrl_c >= 2 {
                return Err(Stopped);
            }
            if phase == Phase::Pre && self.ctrl_c > 0 {
                break;
            }
            let name = hook::name(hook).to_owned();
            ctx.emit(Event::RunHook {
                phase,
                hook: name.clone(),
            });
            let context = Context::Run { phase, hosts: plan };
            let ran = self
                .guard(with_lines(ctx.events, None, |sink| {
                    hook::run(ctx.exec, hook, &context, timeout, sink)
                }))
                .await;
            let error = match &ran {
                Some(Ok(_)) => None,
                Some(Err(error)) => Some(format!("{error:#}")),
                None => Some("interrupted".to_owned()),
            };
            if error.is_some() {
                self.failed_hooks.push(name.clone());
            }
            ctx.emit(Event::RunHookEnded {
                phase,
                hook: name.clone(),
                error: error.clone(),
            });
            match ran {
                None => return Err(Stopped),
                Some(Err(_)) if phase == Phase::Pre => return Ok(Some(name)),
                Some(_) => {}
            }
        }
        Ok(None)
    }

    /// Starts hosts as the scheduler allows and ends each one; after the first Ctrl-C starts
    /// none, ending the hosts not started `interrupted`.
    async fn hosts(
        &mut self,
        schedule: &mut Schedule,
        hosts: &[Host<'_>],
        plan: &[String],
    ) -> Result<(), Stopped> {
        let ctx = self.ctx;
        let mut running: Vec<(String, BoxFuture<'_, Outcome>)> = Vec::new();
        loop {
            self.drain();
            if self.ctrl_c >= 2 {
                return Err(Stopped);
            }
            if self.ctrl_c == 0 {
                for name in schedule.start() {
                    let host = *hosts
                        .iter()
                        .find(|h| h.name == name)
                        .expect("the scheduler starts chosen hosts");
                    running.push((name, Box::pin(procedure(ctx, host))));
                }
            } else {
                for name in plan {
                    if !self.outcomes.contains_key(name) && !running.iter().any(|(r, _)| r == name)
                    {
                        self.end(name, Outcome::Interrupted);
                    }
                }
            }
            if running.is_empty() {
                debug_assert!(self.ctrl_c > 0 || schedule.done());
                return Ok(());
            }
            tokio::select! {
                biased;
                Some(()) = self.interrupts.recv() => self.interrupt(),
                (name, outcome) = next_end(&mut running) => {
                    let blocked = schedule.end(&name, &outcome);
                    self.end(&name, outcome);
                    for host in blocked {
                        // Hosts the first Ctrl-C ended stay `interrupted`.
                        if !self.outcomes.contains_key(&host) {
                            self.end(&host, Outcome::Blocked { by: name.clone() });
                        }
                    }
                }
            }
        }
    }

    /// Awaits `work`, counting Ctrl-C meanwhile; `None` when the second one cuts it off.
    async fn guard<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(work);
        while self.ctrl_c < 2 {
            tokio::select! {
                biased;
                Some(()) = self.interrupts.recv() => self.interrupt(),
                out = &mut work => return Some(out),
            }
        }
        None
    }

    /// Counts the Ctrl-C that came while nothing listened, such as while a host or hook ended
    /// in the same poll.
    fn drain(&mut self) {
        while self.interrupts.try_recv().is_ok() {
            self.interrupt();
        }
    }

    fn interrupt(&mut self) {
        self.ctrl_c += 1;
        if self.ctrl_c == 1 {
            self.ctx.emit(Event::Stopping);
        }
    }

    fn end(&mut self, host: &str, outcome: Outcome) {
        self.ctx.emit(Event::Ended {
            host: host.to_owned(),
            outcome: outcome.clone(),
        });
        self.outcomes.insert(host.to_owned(), outcome);
    }

    /// Ends every host that has not ended, in plan order.
    fn end_rest(&mut self, plan: &[String], outcome: &Outcome) {
        for host in plan {
            if !self.outcomes.contains_key(host) {
                self.end(host, outcome.clone());
            }
        }
    }
}

/// The first of `running` to end, removed from it. Never ends when `running` is empty.
fn next_end<'r, 'f>(
    running: &'r mut Vec<(String, BoxFuture<'f, Outcome>)>,
) -> impl Future<Output = (String, Outcome)> + 'r {
    std::future::poll_fn(move |cx| {
        for i in 0..running.len() {
            if let Poll::Ready(outcome) = running[i].1.as_mut().poll(cx) {
                let (name, _) = running.swap_remove(i);
                return Poll::Ready((name, outcome));
            }
        }
        Poll::Pending
    })
}

/// One host's procedure (spec 15.8): verified, or failed with the first error.
async fn procedure(ctx: Ctx<'_>, host: Host<'_>) -> Outcome {
    match steps(ctx, host).await {
        Ok(()) => Outcome::Verified,
        Err(error) => Outcome::Failed(format!("{error:#}")),
    }
}

async fn steps(ctx: Ctx<'_>, host: Host<'_>) -> Result<()> {
    let timeouts = policy::host_timeouts(ctx.policy, host.name);
    for hook in policy::host_hooks(ctx.policy, host.name, Phase::Pre) {
        run_hook(ctx, host, Phase::Pre, hook, seconds(timeouts.hook)).await?;
    }
    if !host.prepared.pending {
        let activation = seconds(timeouts.activation);
        ctx.step(host.name, Step::SetProfile);
        let set = Command::new("nix-env", ["-p", PROFILE, "--set", host.toplevel]);
        bounded("activation", activation, root(ctx.exec, host.machine, set)).await??;
        ctx.step(host.name, Step::Activate(host.action));
        bounded("activation", activation, activate(ctx, host)).await??;
    }
    if host.action == Action::Reboot {
        reboot(ctx, host, &timeouts).await?;
    }
    ctx.step(host.name, Step::Verify);
    verify::verify(ctx.exec, &host, seconds(timeouts.settle)).await?;
    for hook in policy::host_hooks(ctx.policy, host.name, Phase::Post) {
        run_hook(ctx, host, Phase::Post, hook, seconds(timeouts.hook)).await?;
    }
    Ok(())
}

async fn run_hook(
    ctx: Ctx<'_>,
    host: Host<'_>,
    phase: Phase,
    hook: &Hook,
    timeout: Duration,
) -> Result<()> {
    ctx.step(
        host.name,
        Step::Hook {
            phase,
            hook: hook::name(hook).to_owned(),
        },
    );
    let context = Context::Host {
        host: host.name,
        machine: host.machine,
        phase,
        action: Some(host.action),
        toplevel: host.toplevel,
        units: &host.prepared.units,
    };
    with_lines(ctx.events, Some(host.name), |sink| {
        hook::run(ctx.exec, hook, &context, timeout, sink)
    })
    .await?;
    Ok(())
}

/// `switch-to-configuration` in a transient unit, so it survives a dropped connection; flags as
/// `nixos-rebuild` passes them for a remote host, without `--collect`, so a failed switch
/// leaves its unit for the operator.
async fn activate(ctx: Ctx<'_>, host: Host<'_>) -> Result<()> {
    let action = host.action.switch_action();
    let unit = format!("--unit={}", ctx.unit);
    let switch = format!("{}/bin/switch-to-configuration", host.toplevel);
    let command = as_root(Command::new(
        "systemd-run",
        [
            "-E",
            "LOCALE_ARCHIVE",
            "-E",
            "NIXOS_INSTALL_BOOTLOADER",
            "--no-ask-password",
            "--pipe",
            "--quiet",
            "--service-type=exec",
            &unit,
            "--wait",
            &switch,
            action,
        ],
    ));
    let ran = with_lines(ctx.events, Some(host.name), |sink| {
        ctx.exec.run_lines(host.machine, command, sink)
    })
    .await;
    match ran {
        Ok(output) if output.success() => Ok(()),
        Ok(output) => {
            if let Some(error) = sudo_refused(host.machine, &output) {
                bail!(error);
            }
            bail!(
                "switch-to-configuration {action} failed: {}",
                last_line(&output)
            )
        }
        // A network restart dropped the connection; the switch runs on in its unit.
        Err(ExecError::Ssh { .. }) => wait_for_unit(ctx, host).await,
        Err(error) => Err(error.into()),
    }
}

/// Polls the activation's unit until it has ended, resetting the connection first and after
/// each failed poll.
async fn wait_for_unit(ctx: Ctx<'_>, host: Host<'_>) -> Result<()> {
    let action = host.action.switch_action();
    reset(ctx.exec, host.machine).await;
    loop {
        let show = Command::new(
            "systemctl",
            ["show", "--property=ActiveState,Result", ctx.unit],
        );
        match tokio::time::timeout(POLL, ctx.exec.run(host.machine, show)).await {
            Ok(Ok(output)) if output.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                let property = |key: &str| {
                    text.lines()
                        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                        .unwrap_or_default()
                        .trim()
                        .to_owned()
                };
                let state = property("ActiveState");
                if !matches!(state.as_str(), "active" | "activating" | "deactivating") {
                    // An unloaded unit, collected after success, reports `success` too.
                    let result = property("Result");
                    if result == "success" {
                        return Ok(());
                    }
                    bail!("switch-to-configuration {action} failed: Result={result}");
                }
            }
            _ => reset(ctx.exec, host.machine).await,
        }
        tokio::time::sleep(POLL).await;
    }
}

/// `systemctl reboot`, then the waits for the host to go down and to come up again, each read
/// against prepare's boot ID.
async fn reboot(ctx: Ctx<'_>, host: Host<'_>, timeouts: &Timeouts) -> Result<()> {
    ctx.step(host.name, Step::Reboot);
    let command = as_root(Command::new("systemctl", ["reboot"]));
    match tokio::time::timeout(POLL, ctx.exec.run(host.machine, command)).await {
        // The connection drops, or hangs, as the host goes down: sent. A reboot that was not
        // sent after all shows in the wait for the host to go down.
        Err(_) | Ok(Err(ExecError::Ssh { .. })) => {}
        Ok(Ok(output)) => succeeded(host.machine, "systemctl", &output)?,
        Ok(Err(error)) => return Err(error.into()),
    }
    let old = host.prepared.boot_id.as_str();
    ctx.step(host.name, Step::WaitDown);
    // A failed or slow poll means down; so does a new boot ID, since a fast reboot can come
    // back between two polls.
    let down = async {
        while boot_id(ctx.exec, host.machine).await.as_deref() == Some(old) {
            tokio::time::sleep(POLL).await;
        }
    };
    bounded("rebootDown", seconds(timeouts.reboot_down), down).await?;
    // The master died with the old boot, or hangs on its dead connection (ADR 0010).
    reset(ctx.exec, host.machine).await;
    ctx.step(host.name, Step::WaitUp);
    let up = async {
        loop {
            match boot_id(ctx.exec, host.machine).await {
                Some(id) if id != old => return,
                Some(_) => {}
                None => reset(ctx.exec, host.machine).await,
            }
            tokio::time::sleep(POLL).await;
        }
    };
    bounded("rebootUp", seconds(timeouts.reboot_up), up).await
}

/// The target's boot ID; `None` when the poll failed or took longer than [`POLL`].
async fn boot_id(exec: &dyn Exec, machine: &Machine) -> Option<String> {
    let command = Command::new("cat", ["/proc/sys/kernel/random/boot_id"]);
    let output = tokio::time::timeout(POLL, exec.run(machine, command))
        .await
        .ok()?
        .ok()?;
    let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.success() && !id.is_empty()).then_some(id)
}

/// Runs `command` as a root step that must succeed.
async fn root(exec: &dyn Exec, machine: &Machine, command: Command) -> Result<()> {
    let program = command.program.clone();
    let output = exec.run(machine, as_root(command)).await?;
    succeeded(machine, &program, &output)
}

fn succeeded(machine: &Machine, program: &str, output: &Output) -> Result<()> {
    if output.success() {
        return Ok(());
    }
    if let Some(error) = sudo_refused(machine, output) {
        bail!(error);
    }
    Err(ExecError::Failed {
        program: program.to_owned(),
        code: output.code,
        line: crate::fetch::first_line(&String::from_utf8_lossy(&output.stderr)),
    }
    .into())
}

/// The last non-empty stderr line, or the exit status when there is none.
fn last_line(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    match stderr.lines().map(str::trim).rfind(|l| !l.is_empty()) {
        Some(line) => line.to_owned(),
        None => match output.code {
            Some(code) => format!("exit {code}"),
            None => "killed by a signal".to_owned(),
        },
    }
}

async fn reset(exec: &dyn Exec, machine: &Machine) {
    if let Machine::Remote(remote) = machine {
        exec.reset(remote).await;
    }
}

/// Runs `work` with a line sink whose lines become [`Event::Output`]s of `host`.
async fn with_lines<F: Future>(
    events: &UnboundedSender<Event>,
    host: Option<&str>,
    work: impl FnOnce(LineSink) -> F,
) -> F::Output {
    let (sink, mut lines) = unbounded_channel();
    // Ends when `work` drops the sink.
    let forward = async {
        while let Some(line) = lines.recv().await {
            let _ = events.send(Event::Output {
                host: host.map(str::to_owned),
                line,
            });
        }
    };
    tokio::join!(work(sink), forward).0
}

/// `work`, failing with `<name>: timeout after N s` when it takes longer than `limit`; `name`
/// is the policy's timeout key, so the operator knows which one to raise.
async fn bounded<T>(name: &str, limit: Duration, work: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(limit, work)
        .await
        .map_err(|_| anyhow!("{name}: timeout after {} s", limit.as_secs()))
}

/// [`policy::host_timeouts`] sets every field.
fn seconds(timeout: Option<u64>) -> Duration {
    Duration::from_secs(timeout.unwrap_or_default())
}

/// The local time as `YYYYmmddHHMMSS`, read through `localtime_r` since std has no time zones;
/// the seconds since the epoch when it cannot be read.
fn run_id() -> String {
    // SAFETY: `time` with a null pointer only returns; `localtime_r` writes into `tm` only.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&now, &mut tm).is_null()).then_some(tm)
    };
    match tm {
        Some(tm) => format!(
            "{:04}{:02}{:02}{:02}{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        ),
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            .to_string(),
    }
}

#[cfg(test)]
mod tests;
