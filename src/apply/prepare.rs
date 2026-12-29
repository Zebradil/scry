//! Prepare per host (spec 15.3): copy the new toplevel to its target, inspect it there as root
//! with `dry-activate` and the boot facts, run the check hooks; or, for a host whose review
//! found no changes, the pending-reboot read. Root steps go through [`as_root`] (spec 15.11),
//! which the executor uses too. See ADR 0100.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};

use crate::apply::dry_activate;
use crate::apply::hook::{self, Context};
use crate::apply::impact::{self, Boot, Start};
use crate::apply::policy;
use crate::apply::types::{Fact, Impact, Phase, Policy, Prepared, RebootReason, Units};
use crate::exec::{Command, Exec, ExecError, Output};
use crate::report::{Configuration, Side};
use crate::transport::machine::{Machine, Target};
use crate::transport::script::Script;
use crate::transport::ssh;
use crate::tree::{Listed, parse_line};

/// What the run hands over for one configuration whose review has ended.
#[derive(Debug, Clone, Copy)]
pub struct Job<'a> {
    pub review: &'a Configuration,
    /// Where the configuration is activated: its target, or this machine.
    pub machine: &'a Machine,
    /// Where the review found the new side: this machine, or `machine` when it was built there.
    pub new_machine: &'a Machine,
    pub policy: &'a Policy,
    /// `--timeout`: bounds the inspection and the pending-reboot read.
    pub timeout: Duration,
}

/// Runs a root step's argv as root: directly when the user is root on the machine, else through
/// `sudo -n`, which never prompts. `LC_ALL=C` keeps sudo's messages in English for
/// [`sudo_refused`].
pub const ROOT: Script =
    Script::new(r#"if [ "$(id -u)" -eq 0 ]; then exec "$@"; fi; exec env LC_ALL=C sudo -n "$@""#);

/// `command` as a root step (spec 15.11): `sh -c <ROOT> sh <argv…>`, on this machine too, since
/// whether sudo is needed is only known there.
pub fn as_root(command: Command) -> Command {
    let mut root = ROOT.command(std::iter::once(command.program).chain(command.args));
    root.stdin = command.stdin;
    root.stderr = command.stderr;
    root.env = command.env;
    root
}

/// The error of a root step that sudo refused because it would need a password.
pub fn sudo_refused(machine: &Machine, output: &Output) -> Option<String> {
    let refused = !output.success()
        && String::from_utf8_lossy(&output.stderr).contains("sudo: a password is required");
    refused.then(|| format!("passwordless sudo required on {machine}"))
}

/// One round trip that reads the reboot-relevant entries of `/run/booted-system` and of `$1`,
/// the boot ID and the failed units, each section after a `::scry <name>` line. With `$2` set
/// to `dry-activate` it also reads the switch inhibitors and the init interface version of
/// `/run/current-system` and `$1`, and ends in `$1`'s `dry-activate`, its stdout sent to stderr
/// with the rest of its output, so stdout holds only the sections and the exit status is
/// `dry-activate`'s.
///
/// Only commands spec 6.1 and 15.11 allow: a link target is `ls -ldn` output. A read that fails
/// ends the script with `::scry failed <program> <status>` and its stderr, as
/// [`crate::fetch::SCRIPT`] reports failures; an absent entry is an empty section.
const READ: Script = Script::new(
    r#"new=$1
nl="
"
unset QUOTING_STYLE BLOCK_SIZE LS_BLOCK_SIZE TIME_STYLE
exec 3>&1
try() {
  e=$("$@" 2>&1 >&3)
  s=$?
  if [ $s -ne 0 ]; then
    echo "::scry failed $1 $s"
    printf "%s$nl" "$e"
    exit 1
  fi
}
link() {
  echo "::scry $1"
  if [ -L "$2" ]; then try ls -ldn "$2"; fi
}
text() {
  echo "::scry $1"
  if [ -e "$2" ]; then try cat "$2"; echo; fi
}
for side in booted new; do
  d=/run/booted-system
  if [ $side = new ]; then d=$new; fi
  for f in kernel initrd kernel-modules systemd; do link "$side $f" "$d/$f"; done
  text "$side kernel-params" "$d/kernel-params"
done
text boot-id /proc/sys/kernel/random/boot_id
echo "::scry systemctl-failed"
try systemctl --failed --plain --no-legend --no-pager
if [ "$2" = dry-activate ]; then
  for f in switch-inhibitors init-interface-version; do
    text "current $f" "/run/current-system/$f"
    text "new $f" "$new/$f"
  done
  exec "$new/bin/switch-to-configuration" dry-activate >&2
fi"#,
);

const SENTINEL: &str = "::scry ";

/// Prepares one host. Never fails: a failed step becomes [`Impact::PrepareFailed`].
pub async fn prepare(exec: &dyn Exec, job: &Job<'_>) -> Impact {
    let result = match impact::start(job.review) {
        Start::Final(impact) => return impact,
        Start::PendingRead => pending(exec, job).await,
        Start::Steps => steps(exec, job).await,
    };
    result.unwrap_or_else(|error| Impact::PrepareFailed(format!("{error:#}")))
}

/// Spec 15.3 case 4: `/run/current-system` is the reviewed toplevel; does the booted system
/// differ from it? No root needed.
async fn pending(exec: &dyn Exec, job: &Job<'_>) -> Result<Impact> {
    let command = READ.command(["/run/current-system", ""]);
    let output = bounded(job.timeout, exec.run(job.machine, command)).await?;
    let reads = Reads::of(job.machine, &output.stdout)?;
    if let Some(error) = crate::fetch::unexplained(&output) {
        return Err(error.into());
    }
    let reboot = impact::reboot_reasons(&reads.booted, &reads.new);
    if reboot.is_empty() {
        return Ok(Impact::Unchanged);
    }
    Ok(Impact::Prepared(Box::new(Prepared {
        pending: true,
        units: Units::default(),
        critical: Vec::new(),
        reboot,
        facts: Vec::new(),
        boot_id: reads.boot_id(job.machine)?,
        failed_units: reads.failed_units,
        local: *job.machine == Machine::Local,
    })))
}

/// Spec 15.3 case 5: copy, inspect, check hooks.
async fn steps(exec: &dyn Exec, job: &Job<'_>) -> Result<Impact> {
    let new = job
        .review
        .new
        .as_ref()
        .context("the review has no new side")?;
    copy(exec, job, new).await?;

    let command = as_root(READ.command([new.path.as_str(), "dry-activate"]));
    let output = bounded(job.timeout, exec.run(job.machine, command)).await?;
    if let Some(error) = sudo_refused(job.machine, &output) {
        bail!(error);
    }
    let reads = Reads::of(job.machine, &output.stdout)?;
    // `switch-to-configuration` refuses a new init interface with exit 100 before it lists
    // any unit (spec 15.3): a reboot reason, not a failure.
    let [current_init, new_init] = &reads.init_interface;
    let init_changed = current_init != new_init;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.success() && !(init_changed && output.code == Some(100)) {
        bail!(dry_activate::error(&stderr));
    }
    let units = dry_activate::units(&stderr);
    let mut reboot = impact::reboot_reasons(&reads.booted, &reads.new);
    if init_changed {
        reboot.push(RebootReason::InitInterface);
    }
    let [current, next] = &reads.inhibitors;
    reboot.extend(impact::inhibitor_changes(current, next)?);
    let boot_id = reads.boot_id(job.machine)?;

    let facts = check_hooks(exec, job, &new.path, &units).await?;
    let critical = impact::critical(
        &units,
        &policy::host_critical_units(job.policy, &job.review.name),
    );
    Ok(Impact::Prepared(Box::new(Prepared {
        pending: false,
        units,
        critical,
        reboot,
        facts,
        boot_id,
        failed_units: reads.failed_units,
        local: *job.machine == Machine::Local,
    })))
}

/// `nix copy` on this machine to the target, unless the new side already lives there
/// (`buildOnTarget`, or a configuration without a target). Its own `ssh` rides the run's
/// connection through `NIX_SSHOPTS`; no timeout, like a build. The daemon skips the signature
/// check only when asked to, and only for a trusted user, so the flag gives nobody else more.
async fn copy(exec: &dyn Exec, job: &Job<'_>, new: &Side) -> Result<()> {
    let Machine::Remote(remote) = job.machine else {
        return Ok(());
    };
    if job.new_machine == job.machine {
        return Ok(());
    }
    let options = exec.ssh_options(remote).await?;
    let mut command = Command::new(
        "nix",
        [
            "--extra-experimental-features",
            "nix-command",
            "copy",
            "--no-check-sigs",
            "--substitute-on-destination",
            "--to",
            &store_url(&remote.target),
            &new.path,
        ],
    );
    command.env = vec![("NIX_SSHOPTS".to_owned(), ssh::join_nix_sshopts(&options))];
    crate::source::success("nix", exec.run(&Machine::Local, command).await?)?;
    Ok(())
}

/// `ssh-ng://<target>`, an IPv6 address in brackets as a URL needs it.
fn store_url(target: &Target) -> String {
    let target = target.as_str();
    let (user, host) = target.rsplit_once('@').unwrap_or(("", target));
    let at = if user.is_empty() { "" } else { "@" };
    if host.contains(':') {
        format!("ssh-ng://{user}{at}[{host}]")
    } else {
        format!("ssh-ng://{target}")
    }
}

/// The host's check hooks in order; each non-empty trimmed stdout becomes a fact.
async fn check_hooks(
    exec: &dyn Exec,
    job: &Job<'_>,
    toplevel: &str,
    units: &Units,
) -> Result<Vec<Fact>> {
    let name = job.review.name.as_str();
    let timeout = policy::host_timeouts(job.policy, name)
        .hook
        .unwrap_or_default();
    let context = Context::Host {
        host: name,
        machine: job.machine,
        phase: Phase::Check,
        action: None,
        toplevel,
        units,
    };
    let mut facts = Vec::new();
    for check in policy::host_hooks(job.policy, name, Phase::Check) {
        // Prepare runs while the TUI owns the terminal: there is no log for the lines to go to.
        let (lines, _) = tokio::sync::mpsc::unbounded_channel();
        let stdout = hook::run(exec, check, &context, Duration::from_secs(timeout), lines).await?;
        let text = String::from_utf8_lossy(&stdout).trim().to_owned();
        if !text.is_empty() {
            facts.push(Fact {
                hook: hook::name(check).to_owned(),
                text,
            });
        }
    }
    Ok(facts)
}

async fn bounded<T>(
    timeout: Duration,
    command: impl Future<Output = Result<T, ExecError>>,
) -> Result<T> {
    tokio::time::timeout(timeout, command)
        .await
        .map_err(|_| anyhow!("timeout after {} s", timeout.as_secs()))?
        .map_err(Into::into)
}

/// [`READ`]'s sections.
#[derive(Debug, Default, PartialEq, Eq)]
struct Reads {
    booted: Boot,
    /// The new toplevel, or `/run/current-system` for the pending-reboot read.
    new: Boot,
    /// `/run/current-system`'s and the new toplevel's; empty when absent or not read.
    inhibitors: [String; 2],
    /// Like `inhibitors`.
    init_interface: [String; 2],
    boot_id: String,
    failed_units: Vec<String>,
}

impl Reads {
    /// The sections of `stdout`, or the read that failed.
    fn of(machine: &Machine, stdout: &[u8]) -> Result<Self> {
        let (stdout, failure) = crate::fetch::split_failure(machine, stdout);
        if let Some(error) = failure {
            return Err(error.into());
        }
        Self::parse(stdout)
    }

    fn parse(stdout: &[u8]) -> Result<Self> {
        let text = String::from_utf8_lossy(stdout);
        let mut sections: BTreeMap<&str, String> = BTreeMap::new();
        let mut current = None;
        for line in text.lines() {
            if let Some(name) = line.strip_prefix(SENTINEL) {
                sections.entry(name).or_default();
                current = Some(name);
            } else if let Some(section) = current.and_then(|name| sections.get_mut(name)) {
                section.push_str(line);
                section.push('\n');
            }
        }
        let get = |name: &str| sections.get(name).map_or("", |s| s.trim()).to_owned();
        let link = |name: &str| -> Result<String> {
            let line = get(name);
            if line.is_empty() {
                return Ok(line);
            }
            match parse_line(&line) {
                Some((_, Listed::Link(target))) => Ok(target),
                _ => bail!("unreadable `ls -ldn` line for {name}: {line}"),
            }
        };
        let boot = |side: &str| -> Result<Boot> {
            Ok(Boot {
                kernel: link(&format!("{side} kernel"))?,
                initrd: link(&format!("{side} initrd"))?,
                kernel_modules: link(&format!("{side} kernel-modules"))?,
                systemd: link(&format!("{side} systemd"))?,
                kernel_params: get(&format!("{side} kernel-params")),
            })
        };
        let pair = |name: &str| [get(&format!("current {name}")), get(&format!("new {name}"))];
        Ok(Self {
            booted: boot("booted")?,
            new: boot("new")?,
            inhibitors: pair("switch-inhibitors"),
            init_interface: pair("init-interface-version"),
            boot_id: get("boot-id"),
            failed_units: get("systemctl-failed")
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .map(str::to_owned)
                .collect(),
        })
    }

    /// Execution compares the boot ID after a reboot with this one, so prepare cannot go on
    /// without it.
    fn boot_id(&self, machine: &Machine) -> Result<String> {
        if self.boot_id.is_empty() {
            bail!("no boot ID read on {machine}");
        }
        Ok(self.boot_id.clone())
    }
}

#[cfg(test)]
mod tests;
