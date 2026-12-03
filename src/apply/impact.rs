//! Impact classes, reboot reasons and critical units (spec 15.4). Pure: prepare reads the
//! target, this decides what the readings mean.

use std::collections::BTreeMap;

use anyhow::{Context, Result};

use crate::apply::types::{Group, Impact, Policy, RebootReason, Units};
use crate::report::{ClosureKind, Configuration, Status};

/// Critical whatever the policy says (spec 15.4).
pub const BUILT_IN_CRITICAL: [&str; 6] = [
    "sshd.service",
    "systemd-networkd.service",
    "NetworkManager.service",
    "tailscaled.service",
    "nix-daemon.service",
    "dbus.service",
];

/// Where a configuration's prepare starts, from its ended review (spec 15.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// No step: this is the impact.
    Final(Impact),
    /// `no-changes`: the pending-reboot read only.
    PendingRead,
    /// `done`: copy, inspect, check hooks.
    Steps,
}

/// The cases of spec 15.3 in its order: the review's failures first, since a review that
/// fails before the new side's probe leaves the closure kind `unknown`.
pub fn start(review: &Configuration) -> Start {
    match &review.status {
        Status::Error { error } if offline(review, error) => {
            Start::Final(Impact::Offline(error.clone()))
        }
        Status::Error { error } | Status::Timeout { error } => {
            Start::Final(Impact::PrepareFailed(error.clone()))
        }
        Status::AbsentAtBase => Start::Final(Impact::PrepareFailed("absent at base".to_owned())),
        _ if review.kind != ClosureKind::Nixos => Start::Final(Impact::Unsupported(review.kind)),
        Status::NoChanges => Start::PendingRead,
        Status::Done(_) => Start::Steps,
    }
}

/// The report keeps only the error's text, so an ssh failure is recognised by the wording spec
/// 9 gives it, `ssh <target>: …`; the review wraps no context around it.
fn offline(review: &Configuration, error: &str) -> bool {
    review
        .target
        .as_ref()
        .is_some_and(|target| error.starts_with(&format!("ssh {target}: ")))
}

/// The reboot-relevant entries of one system (spec 15.3 step 2), each empty when absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Boot {
    /// Link targets.
    pub kernel: String,
    pub initrd: String,
    pub kernel_modules: String,
    pub systemd: String,
    /// The text of `kernel-params`.
    pub kernel_params: String,
}

/// Why `new` needs a reboot when `booted` runs, in the order of [`Boot`]'s fields.
pub fn reboot_reasons(booted: &Boot, new: &Boot) -> Vec<RebootReason> {
    let fold = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    [
        (booted.kernel != new.kernel, RebootReason::Kernel),
        (booted.initrd != new.initrd, RebootReason::Initrd),
        (
            booted.kernel_modules != new.kernel_modules,
            RebootReason::KernelModules,
        ),
        (booted.systemd != new.systemd, RebootReason::Systemd),
        (
            fold(&booted.kernel_params) != fold(&new.kernel_params),
            RebootReason::KernelParams,
        ),
    ]
    .into_iter()
    .filter_map(|(differs, reason)| differs.then_some(reason))
    .collect()
}

/// The inhibitors whose value changed, by key, compared as nixpkgs' pre-switch check
/// (`switchable-system.nix`) does: only keys present in both files count. Empty text is an
/// absent file, `{}`.
pub fn inhibitor_changes(current: &str, new: &str) -> Result<Vec<RebootReason>> {
    let parse = |text: &str, which: &str| -> Result<BTreeMap<String, serde_json::Value>> {
        if text.trim().is_empty() {
            return Ok(BTreeMap::new());
        }
        serde_json::from_str(text).with_context(|| format!("{which} switch-inhibitors"))
    };
    let (current, new) = (parse(current, "current")?, parse(new, "new")?);
    Ok(current
        .into_iter()
        .filter(|(key, value)| new.get(key).is_some_and(|v| v != value))
        .map(|(key, _)| RebootReason::SwitchInhibitor(key))
        .collect())
}

/// The group `host` is a member of.
pub(crate) fn group<'a>(policy: &'a Policy, host: &str) -> Option<&'a Group> {
    policy
        .groups
        .values()
        .find(|group| group.members.iter().any(|m| m == host))
}

/// The built-in set plus the policy's `criticalUnits` for the run, `host`'s group and `host`.
pub fn critical_units(policy: &Policy, host: &str) -> Vec<String> {
    let group = group(policy, host).map(|g| &g.critical_units);
    let own = policy.hosts.get(host).map(|h| &h.critical_units);
    BUILT_IN_CRITICAL
        .iter()
        .map(|&u| u.to_owned())
        .chain(policy.critical_units.iter().cloned())
        .chain(group.into_iter().flatten().cloned())
        .chain(own.into_iter().flatten().cloned())
        .collect()
}

/// The units of `stop` and `restart` that are in `critical`, then `systemd` for a systemd
/// restart: what the approval view shows red.
pub fn critical(units: &Units, critical: &[String]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for unit in units.stop.iter().chain(&units.restart) {
        if critical.contains(unit) && !found.contains(unit) {
            found.push(unit.clone());
        }
    }
    if units.systemd_restart {
        found.push("systemd".to_owned());
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::types::{Class, HostPolicy, Prepared};
    use crate::report::{Files, Packages, Rebuilt, Sections, Source};

    fn review(status: Status, kind: ClosureKind, target: Option<&str>) -> Configuration {
        Configuration {
            name: "web-a".to_owned(),
            source: Source::Colmena,
            kind,
            target: target.map(str::to_owned),
            status,
            old: None,
            new: None,
        }
    }

    fn done() -> Status {
        Status::Done(Box::new(Sections {
            packages: Packages {
                size_old: 0,
                size_new: 0,
                changes: vec![],
                rebuilt: Rebuilt {
                    count: 0,
                    size_delta: 0,
                    items: vec![],
                },
            },
            files: Files { changes: vec![] },
            boot: None,
        }))
    }

    fn error(text: &str) -> Status {
        Status::Error {
            error: text.to_owned(),
        }
    }

    #[test]
    fn start_follows_the_order_of_spec_15_3() {
        use ClosureKind::*;
        let target = Some("root@web-a");
        let refused = "ssh root@web-a: connect to host web-a port 22: Connection refused";
        let cases = [
            (
                review(error(refused), Unknown, target),
                Start::Final(Impact::Offline(refused.to_owned())),
            ),
            (
                review(error("ssh root@web-b: x"), Unknown, target),
                Start::Final(Impact::PrepareFailed("ssh root@web-b: x".to_owned())),
            ),
            (
                review(error("ssh this: x"), Nixos, None),
                Start::Final(Impact::PrepareFailed("ssh this: x".to_owned())),
            ),
            (
                review(
                    Status::Timeout {
                        error: "timeout after 120 s".to_owned(),
                    },
                    Nixos,
                    target,
                ),
                Start::Final(Impact::PrepareFailed("timeout after 120 s".to_owned())),
            ),
            (
                review(done(), NixDarwin, target),
                Start::Final(Impact::Unsupported(NixDarwin)),
            ),
            (
                review(Status::NoChanges, HomeManager, None),
                Start::Final(Impact::Unsupported(HomeManager)),
            ),
            (review(Status::NoChanges, Nixos, target), Start::PendingRead),
            (review(done(), Nixos, target), Start::Steps),
        ];
        for (review, start_point) in cases {
            assert_eq!(start(&review), start_point, "{:?}", review.status);
        }
    }

    fn boot() -> Boot {
        Boot {
            kernel: "/nix/store/0a5zrywcsm3gfjpc2m8x9ibc8jvzk1xn-linux-6.12.48/bzImage".to_owned(),
            initrd: "/nix/store/1b2k7fsk3gq4f0x6rkf6w0bxm6v1jm0d-initrd-linux-6.12.48/initrd"
                .to_owned(),
            kernel_modules: "/nix/store/2c9dk1r4sl4g6ab5x0d2yb0ib6xvl8hz-kernel-modules".to_owned(),
            systemd: "/nix/store/3dlb0xg7z2z2q4w6s8b7c9pjd3s5f6hk-systemd-258".to_owned(),
            kernel_params: "loglevel=4 lsm=landlock,yama,bpf".to_owned(),
        }
    }

    #[test]
    fn every_entry_is_a_reboot_reason() {
        use RebootReason::*;
        let booted = boot();
        assert!(reboot_reasons(&booted, &booted).is_empty());
        let changed = |change: fn(&mut Boot)| {
            let mut new = boot();
            change(&mut new);
            reboot_reasons(&booted, &new)
        };
        assert_eq!(changed(|b| b.kernel.push('x')), [Kernel]);
        assert_eq!(changed(|b| b.initrd.push('x')), [Initrd]);
        assert_eq!(changed(|b| b.kernel_modules.clear()), [KernelModules]);
        assert_eq!(changed(|b| b.systemd.push('x')), [Systemd]);
        assert_eq!(
            changed(|b| b.kernel_params.push_str(" quiet")),
            [KernelParams]
        );
        let mut all = boot();
        all.kernel.clear();
        all.systemd.clear();
        assert_eq!(reboot_reasons(&booted, &all), [Kernel, Systemd]);
    }

    #[test]
    fn kernel_params_compare_with_whitespace_folded() {
        let mut new = boot();
        new.kernel_params = "  loglevel=4\tlsm=landlock,yama,bpf\n".to_owned();
        assert!(reboot_reasons(&boot(), &new).is_empty());
    }

    #[test]
    fn inhibitors_count_only_keys_in_both_files() {
        let current = r#"{ "dbus": "/nix/store/a-dbus", "network": "networkd", "gone": "x" }"#;
        let new = r#"{
          "dbus": "/nix/store/b-dbus",
          "network": "networkd",
          "added": "y"
        }"#;
        assert_eq!(
            inhibitor_changes(current, new).unwrap(),
            [RebootReason::SwitchInhibitor("dbus".to_owned())]
        );
        assert!(inhibitor_changes("", new).unwrap().is_empty());
        assert!(inhibitor_changes(current, "{}\n").unwrap().is_empty());
        let error = inhibitor_changes("{", new).unwrap_err();
        assert!(format!("{error:#}").starts_with("current switch-inhibitors: "));
    }

    #[test]
    fn critical_units_merge_every_level() {
        let policy: Policy = serde_json::from_str(
            r#"{
              "criticalUnits": [ "run.service" ],
              "groups": { "nodes": { "members": [ "node-a" ], "criticalUnits": [ "k3s.service" ] } },
              "hosts": { "node-a": { "criticalUnits": [ "etcd.service" ] } }
            }"#,
        )
        .unwrap();
        let node = critical_units(&policy, "node-a");
        assert_eq!(node[..6], BUILT_IN_CRITICAL.map(str::to_owned));
        assert_eq!(node[6..], ["run.service", "k3s.service", "etcd.service"]);
        assert_eq!(critical_units(&policy, "web-a")[6..], ["run.service"]);
        let mut hosts_only = Policy::default();
        hosts_only
            .hosts
            .insert("web-a".to_owned(), HostPolicy::default());
        assert_eq!(critical_units(&hosts_only, "web-a").len(), 6);
    }

    #[test]
    fn critical_picks_stopped_and_restarted_units_and_systemd() {
        let critical_set = critical_units(&Policy::default(), "web-a");
        let units = Units {
            stop: vec!["dbus.service".to_owned()],
            restart: vec!["nginx.service".to_owned(), "sshd.service".to_owned()],
            reload: vec!["NetworkManager.service".to_owned()],
            start: vec!["tailscaled.service".to_owned()],
            systemd_restart: true,
        };
        assert_eq!(
            critical(&units, &critical_set),
            ["dbus.service", "sshd.service", "systemd"]
        );
        assert!(critical(&Units::default(), &critical_set).is_empty());
    }

    /// The four classes a prepared host can have, from the readings this module produces.
    #[test]
    fn prepared_classes() {
        let prepared = |units: Units, reboot: Vec<RebootReason>, pending| Prepared {
            pending,
            units,
            critical: vec![],
            reboot,
            facts: vec![],
            boot_id: "b".to_owned(),
            failed_units: vec![],
            local: false,
        };
        let restart = Units {
            restart: vec!["nginx.service".to_owned()],
            ..Units::default()
        };
        let mut new = boot();
        new.kernel.push('x');
        let reasons = reboot_reasons(&boot(), &new);
        for (prepared, class) in [
            (prepared(Units::default(), vec![], false), Class::ConfigOnly),
            (prepared(restart.clone(), vec![], false), Class::Restarts),
            (prepared(restart, reasons.clone(), false), Class::Reboot),
            (
                prepared(Units::default(), reasons, true),
                Class::RebootPending,
            ),
        ] {
            assert_eq!(Impact::Prepared(Box::new(prepared)).class(), class);
        }
    }
}
