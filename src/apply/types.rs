//! The contract between the apply milestones (spec 15). Prepare (M12) produces [`Impact`], the
//! policy reader (M11) [`Policy`], the scheduler (M13) [`Preview`], the executor (M15)
//! [`Event`]s; the TUI (M16) and the progress output (M14) consume them. Changing a type here is
//! a change to every milestone that uses it: make it on `main` and say so in the hand-over.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::report::ClosureKind;

/// What activating a host's new toplevel does (spec 15.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Impact {
    /// Review found the same toplevel on both sides.
    Unchanged,
    Prepared(Box<Prepared>),
    /// The review's ssh failed; the message as spec 9 words it.
    Offline(String),
    /// The review failed for another reason, or a prepare step failed.
    PrepareFailed(String),
    /// Not a NixOS closure.
    Unsupported(ClosureKind),
}

/// The class shown in the approval list (spec 15.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Unchanged,
    ConfigOnly,
    Restarts,
    Reboot,
    /// Same toplevel, but the booted system differs in a reboot reason: only a reboot is left.
    RebootPending,
    Offline,
    PrepareFailed,
    Unsupported,
}

impl Impact {
    pub fn class(&self) -> Class {
        match self {
            Self::Unchanged => Class::Unchanged,
            Self::Prepared(p) => p.class(),
            Self::Offline(_) => Class::Offline,
            Self::PrepareFailed(_) => Class::PrepareFailed,
            Self::Unsupported(_) => Class::Unsupported,
        }
    }

    /// The actions the host offers, default first; empty when it cannot be selected.
    pub fn actions(&self) -> Vec<Action> {
        match self {
            Self::Prepared(p) => p.actions(),
            _ => Vec::new(),
        }
    }
}

/// A host that prepare finished for: closure on the target, `dry-activate` read; or, with
/// `pending`, a host already running its new toplevel that still waits for a reboot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// The new toplevel is already the current system: no copy, no `dry-activate`, no profile
    /// change; `reboot` lists why the booted system differs (spec 15.4).
    pub pending: bool,
    pub units: Units,
    /// Units from `units.stop` and `units.restart` that are critical, plus `systemd` for a
    /// systemd restart.
    pub critical: Vec<String>,
    pub reboot: Vec<RebootReason>,
    pub facts: Vec<Fact>,
    /// Read in prepare; verification after a reboot wants a different one.
    pub boot_id: String,
    /// Failed units at prepare; verification fails only on units not in this list.
    pub failed_units: Vec<String>,
    /// The configuration is this machine: `reboot` is never offered (spec 15.1).
    pub local: bool,
}

impl Prepared {
    pub fn class(&self) -> Class {
        if self.pending {
            Class::RebootPending
        } else if !self.reboot.is_empty() {
            Class::Reboot
        } else if self.units.is_empty() {
            Class::ConfigOnly
        } else {
            Class::Restarts
        }
    }

    pub fn actions(&self) -> Vec<Action> {
        let inhibited = self.reboot.iter().any(|r| {
            matches!(
                r,
                RebootReason::SwitchInhibitor(_) | RebootReason::InitInterface
            )
        });
        let order: &[Action] = if self.pending {
            &[Action::Reboot]
        } else if self.reboot.is_empty() {
            &[Action::Switch, Action::Boot, Action::Reboot]
        } else {
            &[Action::Reboot, Action::Boot, Action::Switch]
        };
        order
            .iter()
            .copied()
            .filter(|a| !(self.local && *a == Action::Reboot))
            .filter(|a| !(inhibited && *a == Action::Switch))
            .collect()
    }
}

/// Unit lists from `dry-activate` (spec 15.3), each in the order printed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Units {
    pub stop: Vec<String>,
    pub restart: Vec<String>,
    pub reload: Vec<String>,
    pub start: Vec<String>,
    /// `would restart systemd`.
    pub systemd_restart: bool,
}

impl Units {
    pub fn is_empty(&self) -> bool {
        self.stop.is_empty()
            && self.restart.is_empty()
            && self.reload.is_empty()
            && self.start.is_empty()
            && !self.systemd_restart
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebootReason {
    Kernel,
    Initrd,
    KernelModules,
    Systemd,
    KernelParams,
    /// The inhibitor key whose value changed.
    SwitchInhibitor(String),
    /// `init-interface-version` differs: `switch-to-configuration` refuses `switch` and
    /// `dry-activate` (exit 100), so prepare has no unit lists.
    InitInterface,
}

/// A check hook's trimmed stdout (spec 15.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    /// The hook's name: its executable's file name, as everywhere a hook is named.
    pub hook: String,
    pub text: String,
}

/// What execution does to a chosen host (spec 15.4). An unchecked host has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Switch,
    Boot,
    /// `boot`, then `systemctl reboot`.
    Reboot,
}

impl Action {
    /// The `switch-to-configuration` argument, also `SCRY_ACTION`.
    pub fn switch_action(self) -> &'static str {
        match self {
            Self::Switch => "switch",
            Self::Boot | Self::Reboot => "boot",
        }
    }
}

/// A hook's phase, also `SCRY_PHASE` (spec 15.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Check,
    Pre,
    /// After activation, right before the reboot; only for a host that reboots.
    PreReboot,
    Post,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Pre => "pre",
            Self::PreReboot => "preReboot",
            Self::Post => "post",
        }
    }
}

/// `scryRollout.<system>` after scry's transform (spec 15.5). Deserializing checks the shape
/// only; the policy reader validates names, cycles and ranges.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Policy {
    pub critical_units: Vec<String>,
    /// Run level: `pre` and `post` only.
    pub hooks: Hooks,
    pub timeouts: Timeouts,
    pub groups: BTreeMap<String, Group>,
    pub hosts: BTreeMap<String, HostPolicy>,
    /// Host or group to the hosts or groups it starts after.
    pub after: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Group {
    /// Configuration names in activation order.
    pub members: Vec<String>,
    pub concurrency: usize,
    pub critical_units: Vec<String>,
    pub hooks: Hooks,
    pub timeouts: Timeouts,
}

impl Default for Group {
    fn default() -> Self {
        Self {
            members: Vec::new(),
            concurrency: 1,
            critical_units: Vec::new(),
            hooks: Hooks::default(),
            timeouts: Timeouts::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct HostPolicy {
    pub critical_units: Vec<String>,
    pub hooks: Hooks,
    pub timeouts: Timeouts,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Hooks {
    pub check: Vec<Hook>,
    pub pre: Vec<Hook>,
    pub pre_reboot: Vec<Hook>,
    pub post: Vec<Hook>,
}

/// A hook string split by scry's transform (spec 15.5).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hook {
    /// The executable's path, without string context. Its file name is the hook's name.
    pub exe: String,
    /// `<drv>^<output>` for each derivation output the string's context names; built before
    /// prepare. Plain store paths in the context need no build.
    pub installables: Vec<String>,
}

/// Timeouts in seconds; `None` falls through to the next level, then [`Timeouts::DEFAULT`]
/// (spec 12, 15.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Timeouts {
    pub activation: Option<u64>,
    pub reboot_down: Option<u64>,
    pub reboot_up: Option<u64>,
    pub settle: Option<u64>,
    pub hook: Option<u64>,
}

impl Timeouts {
    pub const DEFAULT: Self = Self {
        activation: Some(600),
        reboot_down: Some(120),
        reboot_up: Some(600),
        settle: Some(300),
        hook: Some(1800),
    };
}

/// The order preview of the approval line (spec 15.7): lanes run independently, joined by `‖`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    pub lanes: Vec<Lane>,
}

/// Layers of one lane, run one after another; the stages of one layer run side by side,
/// joined by `+`. A lane is a connected part of the start graph: `after` edges plus group member
/// order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lane {
    pub layers: Vec<Vec<Stage>>,
}

/// A group (`group` set, hosts in member order) or hosts in no group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    pub group: Option<String>,
    pub hosts: Vec<String>,
    /// A group with concurrency 1 renders as `a → b`; any other stage as `a, b` (spec 15.7).
    pub concurrency: usize,
}

/// What the executor reports, in order, to the progress output (spec 15.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The chosen hosts in plan order: one progress bar each.
    Started {
        hosts: Vec<String>,
    },
    /// A run-level hook starts.
    RunHook {
        phase: Phase,
        hook: String,
    },
    /// A run-level hook ended; `error` when it failed (spec 15.8).
    RunHookEnded {
        phase: Phase,
        hook: String,
        error: Option<String>,
    },
    Step {
        host: String,
        step: Step,
    },
    /// One line of a hook's or command's output; `host` is `None` for run-level hooks.
    Output {
        host: Option<String>,
        line: String,
    },
    Ended {
        host: String,
        outcome: Outcome,
    },
    /// The first Ctrl-C: no further host starts.
    Stopping,
    Finished,
}

/// A host's current step: its progress bar's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Held back by its group, an `after` edge or `--jobs`.
    Waiting,
    /// `hook` is the hook's name, as in [`Fact`].
    Hook {
        phase: Phase,
        hook: String,
    },
    SetProfile,
    Activate(Action),
    Reboot,
    WaitDown,
    WaitUp,
    Verify,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Verified,
    /// The first check that did not hold, or the failing step's error.
    Failed(String),
    /// Held back by this failed host (spec 15.9).
    Blocked {
        by: String,
    },
    /// Cut off by the second Ctrl-C, or never started because of the first.
    Interrupted,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(reboot: Vec<RebootReason>, local: bool) -> Prepared {
        Prepared {
            pending: false,
            units: Units::default(),
            critical: Vec::new(),
            reboot,
            facts: Vec::new(),
            boot_id: String::new(),
            failed_units: Vec::new(),
            local,
        }
    }

    #[test]
    fn classes_and_offered_actions() {
        use Action::*;
        let config = prepared(vec![], false);
        assert_eq!(config.class(), Class::ConfigOnly);
        assert_eq!(config.actions(), [Switch, Boot, Reboot]);

        let mut restarts = config.clone();
        restarts.units.systemd_restart = true;
        assert_eq!(restarts.class(), Class::Restarts);

        let kernel = prepared(vec![RebootReason::Kernel], false);
        assert_eq!(kernel.class(), Class::Reboot);
        assert_eq!(kernel.actions(), [Reboot, Boot, Switch]);
        assert_eq!(
            prepared(vec![RebootReason::Kernel], true).actions(),
            [Boot, Switch]
        );

        let inhibited = prepared(vec![RebootReason::SwitchInhibitor("dbus".into())], true);
        assert_eq!(inhibited.actions(), [Boot]);
        assert!(Impact::Offline("x".into()).actions().is_empty());

        let mut pending = prepared(vec![RebootReason::KernelParams], false);
        pending.pending = true;
        assert_eq!(pending.class(), Class::RebootPending);
        assert_eq!(pending.actions(), [Reboot]);
        pending.local = true;
        assert!(pending.actions().is_empty());
    }

    #[test]
    fn policy_shape() {
        let policy: Policy = serde_json::from_str(
            r#"{
              "hooks": { "pre": [ { "exe": "/nix/store/x-lock/bin/lock", "installables": [ "/nix/store/x-lock.drv^out" ] } ] },
              "groups": { "nodes": { "members": [ "node-a", "node-b" ], "timeouts": { "rebootUp": 900 } } },
              "hosts": { "builder-a": { "criticalUnits": [ "buildkit.service" ] } },
              "after": { "web-a": [ "nodes" ] }
            }"#,
        )
        .unwrap();
        let group = &policy.groups["nodes"];
        assert_eq!(group.concurrency, 1);
        assert_eq!(group.timeouts.reboot_up, Some(900));
        assert_eq!(
            policy.hooks.pre[0].installables,
            ["/nix/store/x-lock.drv^out"]
        );
        assert!(serde_json::from_str::<Policy>(r#"{ "group": {} }"#).is_err());
    }
}
