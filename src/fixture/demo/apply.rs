//! Apply mode on the fixture fleet (spec 11): the policy, its hooks, and each NixOS machine as
//! a small state machine that prepare, execution and verification read and change.
//!
//! The policy rolls the group `web` (`web-a`, `web-b`, `web-c`) one host at a time, between a
//! run-level `lock` and `unlock`. Its `connections` check hook reports a fact per host, and its
//! `drain` pre hook fails on `web-b`. Every changed host has a new kernel, so it reboots by
//! default; `web-c` is offline and `db-a`, this machine, is unchanged.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::apply::execute::PROFILE;
use crate::apply::prepare::ROOT;
use crate::exec::fake::{exit, ok};
use crate::exec::{Command, Output};
use crate::fixture::{Host, Node, store_path};
use crate::transport::machine::Machine;

/// This machine's Nix system in the fixture.
const SYSTEM: &str = "x86_64-linux";

/// What `dry-activate` prints for the fixture's change: `app.service` changed, `metrics.service`
/// added, and an activation script's own line.
const DRY_ACTIVATE: &str = "\
would restart the following units: app.service
would start the following units: metrics.service
setting up /etc...
";

const REBOOT_REASONS: [&str; 4] = ["kernel", "initrd", "kernel-modules", "systemd"];

/// A machine as apply sees it.
#[derive(Debug, Clone)]
pub struct Target {
    /// The toplevels it holds, old and new, for their boot entries.
    host: Host,
    booted: String,
    current: String,
    profile: String,
    boots: u32,
}

impl Target {
    /// Booted into and running `toplevel`, which `host` holds.
    pub fn new(host: Host, toplevel: &str) -> Self {
        Self {
            host,
            booted: toplevel.to_owned(),
            current: toplevel.to_owned(),
            profile: toplevel.to_owned(),
            boots: 1,
        }
    }

    fn boot_id(&self) -> String {
        format!("3f1c9a52-6b0e-4d7a-9c21-8e5f0b7a2d{:02}", self.boots)
    }

    /// `ls -ldn` of a boot entry under `dir`, which stands for `toplevel`.
    fn link(&self, dir: &str, toplevel: &str, entry: &str) -> String {
        match self.host.nodes.get(&format!("{toplevel}/{entry}")) {
            Some(Node::Link(to)) => format!(
                "lrwxrwxrwx 1 0 0 {} Jan  1  1970 {dir}/{entry} -> {to}\n",
                to.len()
            ),
            _ => String::new(),
        }
    }

    fn text(&self, toplevel: &str, entry: &str) -> String {
        match self.host.nodes.get(&format!("{toplevel}/{entry}")) {
            Some(Node::File(content)) => format!("{}\n", String::from_utf8_lossy(content)),
            _ => String::new(),
        }
    }

    /// Prepare's read of the booted system and `new`, without the parts that read as absent.
    fn read(&self, new: &str) -> String {
        let new_toplevel = if new == "/run/current-system" {
            &self.current
        } else {
            new
        };
        let mut out = String::new();
        for (side, dir, toplevel) in [
            ("booted", "/run/booted-system", self.booted.as_str()),
            ("new", new, new_toplevel),
        ] {
            for entry in REBOOT_REASONS {
                out += &format!("::scry {side} {entry}\n");
                out += &self.link(dir, toplevel, entry);
            }
            out += &format!("::scry {side} kernel-params\n");
            out += &self.text(toplevel, "kernel-params");
        }
        out + &format!(
            "::scry boot-id\n{}\n::scry systemctl-failed\n",
            self.boot_id()
        )
    }

    fn resolve(&self, link: &str) -> &str {
        match link {
            "/run/booted-system" => &self.booted,
            "/run/current-system" => &self.current,
            _ => &self.profile,
        }
    }

    /// Answers a command on this machine and changes the state as the command would; `None`
    /// for a command that is not apply's.
    fn answer(&mut self, command: &Command) -> Option<Output> {
        let argv = unwrap_root(command);
        Some(match argv.as_slice() {
            ["sh", "-c", _, "sh", new, "dry-activate"] => {
                let mut output = ok(self.read(new));
                output.stderr = DRY_ACTIVATE.into();
                output
            }
            ["sh", "-c", _, "sh", "/run/current-system", ""] => {
                ok(self.read("/run/current-system"))
            }
            ["sh", "-c", _, "sh", PROFILE, toplevel] => {
                self.profile = (*toplevel).to_owned();
                ok("")
            }
            ["sh", "-c", _, "sh", links @ ..]
                if !links.is_empty()
                    && links.iter().all(|l| {
                        ["/run/booted-system", "/run/current-system", PROFILE].contains(l)
                    }) =>
            {
                let resolved: String = links
                    .iter()
                    .map(|l| format!("{}\n", self.resolve(l)))
                    .collect();
                ok(format!("{resolved}{}\n", self.boot_id()))
            }
            ["sh", "-c", _, "sh"] => ok("running\n::scry failed\n"),
            ["systemd-run", .., action] => {
                if *action == "switch" {
                    self.current.clone_from(&self.profile);
                }
                let mut output = ok("");
                output.stderr = format!("activating the configuration... ({action})\n").into();
                output
            }
            ["systemctl", "reboot"] => {
                self.booted.clone_from(&self.profile);
                self.current.clone_from(&self.profile);
                self.boots += 1;
                exit(255, "Connection closed by remote host.\n")
            }
            ["cat", "/proc/sys/kernel/random/boot_id"] => ok(format!("{}\n", self.boot_id())),
            _ => return None,
        })
    }
}

/// The argv inside the root wrapper, or the command's own.
fn unwrap_root(command: &Command) -> Vec<&str> {
    let argv: Vec<&str> = std::iter::once(command.program.as_str())
        .chain(command.args.iter().map(String::as_str))
        .collect();
    match argv.as_slice() {
        ["sh", "-c", root, "sh", inner @ ..] if *root == ROOT.text() => inner.to_vec(),
        _ => argv,
    }
}

/// The machines, by host name; `local` is this machine.
pub type Targets = Arc<Mutex<BTreeMap<String, Target>>>;

fn key(machine: &Machine) -> String {
    match machine {
        Machine::Local => "local".to_owned(),
        Machine::Remote(remote) => {
            let target = remote.target.as_str();
            target
                .rsplit_once('@')
                .map_or(target, |(_, host)| host)
                .to_owned()
        }
    }
}

/// Apply's commands on the targets.
pub fn on_targets(targets: &Targets) -> impl Fn(&Machine, &Command) -> Option<Output> + use<> {
    let targets = Arc::clone(targets);
    move |machine, command| {
        let mut targets = targets.lock().expect("not poisoned");
        targets.get_mut(&key(machine))?.answer(command)
    }
}

fn hook_exe(name: &str) -> String {
    format!("{}/bin/{name}", store_path("hooks", name))
}

fn hook(name: &str) -> serde_json::Value {
    let drv = store_path("hooks", &format!("{name}.drv"));
    serde_json::json!({ "exe": hook_exe(name), "installables": [format!("{drv}^out")] })
}

/// `scryRollout.<system>` after scry's transform.
fn policy() -> String {
    serde_json::json!({
        "hooks": { "pre": [hook("lock")], "post": [hook("unlock")] },
        "groups": { "web": {
            "members": ["web-a", "web-b", "web-c"],
            "hooks": {
                "check": [hook("connections")],
                "pre": [hook("drain")],
                "post": [hook("undrain")],
            },
        } },
    })
    .to_string()
}

/// `nix` on this machine for apply: the system, the policy and `nix copy`.
pub fn nix(machine: &Machine, command: &Command) -> Option<Output> {
    if *machine != Machine::Local || command.program != "nix" {
        return None;
    }
    let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
    Some(match args[..] {
        [
            ..,
            "eval",
            "--impure",
            "--raw",
            "--expr",
            "builtins.currentSystem",
        ] => ok(SYSTEM),
        [
            ..,
            "eval",
            "--json",
            "--no-write-lock-file",
            installable,
            "--apply",
            _,
        ] if installable.ends_with(&format!("#scryRollout.{SYSTEM}")) => ok(policy()),
        [_, _, "copy", ..] => ok(""),
        _ => return None,
    })
}

/// The policy's hooks, on this machine.
pub fn hooks(machine: &Machine, command: &Command) -> Option<Output> {
    let (_, name) = command.program.rsplit_once("/bin/")?;
    if *machine != Machine::Local || command.program != hook_exe(name) {
        return None;
    }
    let host = command
        .env
        .iter()
        .find(|(k, _)| k == "SCRY_HOST")
        .map_or("", |(_, v)| v.as_str());
    Some(match name {
        "lock" => ok("fleet locked\n"),
        "unlock" => ok("fleet unlocked\n"),
        "connections" => ok(match host {
            "web-a" => "12 open connections\n",
            _ => "2 open connections\n",
        }),
        "drain" if host == "web-b" => exit(1, "2 connections did not close within 30 s\n"),
        "drain" => ok(format!("drained {host}\n")),
        "undrain" => ok(format!("{host} serves again\n")),
        _ => return None,
    })
}
