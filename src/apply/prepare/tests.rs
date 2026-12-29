//! Prepare on the fake seam: each rule plays a target or this machine and answers with output
//! shaped like the real commands'. Assertions are on the impact only.

use std::time::Duration;

use super::*;
use crate::apply::types::{Action, RebootReason};
use crate::exec::fake::{Fake, exit, ok};
use crate::report::{ClosureKind, Files, Packages, Rebuilt, Sections, Source, Status};
use crate::transport::machine::Remote;

const NEW: &str = "/nix/store/4fz8bq3l0x9a0dvh7kcm2sb2hw5r1j6y-nixos-system-web-a-26.05";
const KERNEL: &str = "/nix/store/0a5zrywcsm3gfjpc2m8x9ibc8jvzk1xn-linux-6.12.48/bzImage";
const NEW_KERNEL: &str = "/nix/store/5gk1d8a9wq0z3r7y2c6b4x1f8hj0m2sn-linux-6.12.50/bzImage";
const BOOT_ID: &str = "3f1c9a52-6b0e-4d7a-9c21-8e5f0b7a2d64";

/// Shaped like a real `dry-activate` with sops-nix: notices, activation script lines, units.
const DRY: &str = "\
Not checking switch inhibitors (action = dry-activate)
would stop the following units: old-agent.service
would activate the configuration...
sops-install-secrets: Imported /etc/ssh/ssh_host_ed25519_key as age key with fingerprint age1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq
setting up /etc...
would reload the following units: dbus.service
would restart the following units: nginx.service, sshd.service
would start the following units: new-agent.service
";

/// `switch-to-configuration`'s refusal of a new init interface, with exit 100.
const INIT_WARNING: &str = "\
Not checking switch inhibitors (action = dry-activate)
Warning: the new NixOS configuration has an ‘init’ that is
incompatible with the current configuration.  The new configuration
won't take effect until you reboot the system.

";

const POLICY: &str = r#"{
  "groups": { "web": {
    "members": [ "web-a", "web-b" ],
    "hooks": { "check": [ { "exe": "/hooks/bin/idle", "installables": [] } ] }
  } },
  "hosts": { "web-a": {
    "hooks": { "check": [ { "exe": "/hooks/bin/quiet", "installables": [] } ] }
  } }
}"#;

fn policy() -> Policy {
    serde_json::from_str(POLICY).unwrap()
}

fn remote(target: &str) -> Machine {
    Machine::Remote(Remote {
        target: target.parse().unwrap(),
        port: Some(2222),
        ssh_options: vec!["-o".to_owned(), "IdentityFile=/k/my key".to_owned()],
    })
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

/// A review of `name` on `machine`, its new side built on `built_on`.
fn review(name: &str, machine: &Machine, status: Status, built_on: &Machine) -> Configuration {
    let side = |path: &str| Side {
        path: path.to_owned(),
        system_version: Some("26.05".to_owned()),
        location: built_on.location(),
    };
    Configuration {
        name: name.to_owned(),
        source: Source::Colmena,
        kind: ClosureKind::Nixos,
        target: match machine {
            Machine::Local => None,
            Machine::Remote(remote) => Some(remote.target.to_string()),
        },
        status,
        old: Some(side(
            "/nix/store/6hm2f9b0xr1a4dwj8ck3ls7qy5zp0g1v-nixos-system-web-a-26.05",
        )),
        new: Some(side(NEW)),
    }
}

/// [`READ`]'s stdout on a target: booted and new alike unless `changes` say otherwise.
fn reads(changes: &[(&str, &str)]) -> Vec<u8> {
    let mut sections: BTreeMap<String, String> = BTreeMap::new();
    for side in ["booted", "new"] {
        for (entry, value) in [
            ("kernel", KERNEL),
            (
                "initrd",
                "/nix/store/1b2k7fsk3gq4f0x6rkf6w0bxm6v1jm0d-initrd-linux-6.12.48/initrd",
            ),
            (
                "kernel-modules",
                "/nix/store/2c9dk1r4sl4g6ab5x0d2yb0ib6xvl8hz-kernel-modules",
            ),
            (
                "systemd",
                "/nix/store/3dlb0xg7z2z2q4w6s8b7c9pjd3s5f6hk-systemd-258",
            ),
            ("kernel-params", "loglevel=4 lsm=landlock,yama,bpf\n"),
        ] {
            sections.insert(format!("{side} {entry}"), value.to_owned());
        }
    }
    sections.insert("boot-id".to_owned(), BOOT_ID.to_owned());
    sections.insert(
        "systemctl-failed".to_owned(),
        "old.service loaded failed failed Old\n".to_owned(),
    );
    for side in ["current", "new"] {
        sections.insert(
            format!("{side} init-interface-version"),
            "systemd".to_owned(),
        );
    }
    for &(name, value) in changes {
        sections.insert(name.to_owned(), value.to_owned());
    }
    sections
        .into_iter()
        .map(|(name, value)| format!("::scry {name}\n{}\n", ls(&name, &value)))
        .collect::<String>()
        .into_bytes()
}

/// A link section's value as `ls -ldn` prints the link; any other value as it is.
fn ls(name: &str, value: &str) -> String {
    let Some((side, entry)) = name.split_once(' ') else {
        return value.to_owned();
    };
    let dir = match side {
        "booted" => "/run/booted-system",
        _ => NEW,
    };
    let link = ["kernel", "initrd", "kernel-modules", "systemd"].contains(&entry);
    if !link || !value.starts_with('/') {
        return value.to_owned();
    }
    format!(
        "lrwxrwxrwx 1 0 0 {} Jan  1  1970 {dir}/{entry} -> {value}",
        value.len()
    )
}

/// A new kernel and a changed `dbus` inhibitor, plus one that only the new system has.
fn inspected() -> Vec<u8> {
    reads(&[
        ("new kernel", NEW_KERNEL),
        (
            "current switch-inhibitors",
            r#"{"dbus":"/nix/store/a-dbus"}"#,
        ),
        (
            "new switch-inhibitors",
            "{\n  \"dbus\": \"/nix/store/b-dbus\",\n  \"added\": \"x\"\n}",
        ),
    ])
}

/// Answers the inspection on `machine`, as root steps are run.
fn inspect(fake: Fake, machine: Machine, output: Output) -> Fake {
    let expected = as_root(READ.command([NEW, "dry-activate"]));
    fake.rule(move |m, c| (*m == machine && *c == expected).then(|| output.clone()))
}

fn dry_ok(stdout: Vec<u8>) -> Output {
    let mut output = ok(stdout);
    output.stderr = DRY.as_bytes().to_vec();
    output
}

/// The read script's stdout when `program` failed during the reads: sections so far, then
/// the failure frame; the script then exits 1.
fn read_failed(program: &str, stderr: &str) -> Output {
    let mut output = exit(1, "");
    output.stdout =
        format!("::scry booted kernel\n::scry failed {program} 1\n{stderr}\n").into_bytes();
    output
}

/// `nix copy` on this machine, answered only with the connection's options in `NIX_SSHOPTS` and
/// without the signature check, which refuses locally built paths even for a trusted user.
fn copy(fake: Fake, output: Output) -> Fake {
    let sshopts = "-o BatchMode=yes -o 'IdentityFile=/k/my key' -p 2222";
    fake.rule(move |m, c| {
        let copy = *m == Machine::Local
            && c.program == "nix"
            && c.args.contains(&"copy".into())
            && c.args.contains(&"--no-check-sigs".into());
        (copy && c.env == [("NIX_SSHOPTS".to_owned(), sshopts.to_owned())]).then(|| output.clone())
    })
}

/// The check hooks of [`POLICY`]: `idle` reports from its environment, `quiet` prints nothing.
fn hooks(fake: Fake) -> Fake {
    fake.rule(|m, c| {
        let var = |name: &str| {
            c.env
                .iter()
                .find(|(k, _)| k == name)
                .map_or("unset", |(_, v)| v.as_str())
                .to_owned()
        };
        match (m, c.program.as_str()) {
            (Machine::Local, "/hooks/bin/idle") => Some(ok(format!(
                "  {} {} for {}: restart {}\n",
                var("SCRY_PHASE"),
                var("SCRY_ACTION"),
                var("SCRY_HOST"),
                var("SCRY_UNITS_RESTART"),
            ))),
            (Machine::Local, "/hooks/bin/quiet") => Some(ok("\n")),
            _ => None,
        }
    })
}

/// Prepares `review` with its new side on the machine it is activated on.
async fn run(fake: &Fake, review: &Configuration, machine: &Machine) -> Impact {
    run_built_on(fake, review, machine, machine).await
}

/// Prepares a `done` review of `name` whose new side was built on this machine.
async fn run_done(fake: &Fake, name: &str, machine: &Machine) -> Impact {
    let review = review(name, machine, done(), &Machine::Local);
    run_built_on(fake, &review, machine, &Machine::Local).await
}

async fn run_built_on(
    fake: &Fake,
    review: &Configuration,
    machine: &Machine,
    new_machine: &Machine,
) -> Impact {
    let policy = policy();
    let job = Job {
        review,
        machine,
        new_machine,
        policy: &policy,
        timeout: Duration::from_secs(60),
    };
    prepare(fake, &job).await
}

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|&w| w.to_owned()).collect()
}

#[tokio::test]
async fn root_and_non_root_targets_prepare_alike() {
    for (name, target) in [("web-a", "root@web-a"), ("web-b", "deploy@web-b")] {
        let machine = remote(target);
        let fake = hooks(copy(
            inspect(Fake::new(), machine.clone(), dry_ok(inspected())),
            ok(""),
        ));
        let impact = run_done(&fake, name, &machine).await;
        let expected = Prepared {
            pending: false,
            units: Units {
                stop: strings(&["old-agent.service"]),
                restart: strings(&["nginx.service", "sshd.service"]),
                reload: strings(&["dbus.service"]),
                start: strings(&["new-agent.service"]),
                systemd_restart: false,
            },
            critical: strings(&["sshd.service"]),
            reboot: vec![
                RebootReason::Kernel,
                RebootReason::SwitchInhibitor("dbus".to_owned()),
            ],
            facts: vec![Fact {
                hook: "idle".to_owned(),
                text: format!("check unset for {name}: restart nginx.service sshd.service"),
            }],
            boot_id: BOOT_ID.to_owned(),
            failed_units: strings(&["old.service"]),
            local: false,
        };
        assert_eq!(impact, Impact::Prepared(Box::new(expected)), "{target}");
        // The changed inhibitor makes `switch` refuse.
        assert_eq!(impact.actions(), [Action::Reboot, Action::Boot]);
    }
}

#[tokio::test]
async fn failed_steps_fail_prepare() {
    let machine = remote("deploy@web-b");
    let lacks =
        "error: cannot add path '/nix/store/x' because it lacks a signature by a trusted key";
    let cases: [(Output, Output, &str); 9] = [
        (
            exit(1, format!("copying 1 paths...\n{lacks}\n")),
            dry_ok(inspected()),
            "`nix` failed (exit 1): error: cannot add path '/nix/store/x' because it lacks a signature by a trusted key",
        ),
        (
            ok(""),
            exit(1, "sudo: a password is required\n"),
            "passwordless sudo required on deploy@web-b",
        ),
        (
            ok(""),
            {
                let mut output = exit(
                    1,
                    "Not checking switch inhibitors (action = dry-activate)\n\
                     sops-install-secrets: Imported a key\n\
                     Error: Failed to parse os-release\n\nCaused by:\n    gone\n",
                );
                output.stdout = inspected();
                output
            },
            "Error: Failed to parse os-release",
        ),
        (
            ok(""),
            exit(
                255,
                "ssh: connect to host web-b port 2222: Connection refused\n",
            ),
            "ssh deploy@web-b: connect to host web-b port 2222: Connection refused",
        ),
        (
            ok(""),
            dry_ok(reads(&[("boot-id", "")])),
            "no boot ID read on deploy@web-b",
        ),
        (
            ok(""),
            read_failed("ls", "ls: /run/booted-system/kernel: Permission denied"),
            "`ls` failed (exit 1): ls: /run/booted-system/kernel: Permission denied",
        ),
        (
            ok(""),
            read_failed(
                "systemctl",
                "Failed to connect to bus: No such file or directory",
            ),
            "`systemctl` failed (exit 1): Failed to connect to bus: No such file or directory",
        ),
        (
            ok(""),
            dry_ok(reads(&[("new kernel", "garbage")])),
            "unreadable `ls -ldn` line for new kernel: garbage",
        ),
        (
            ok(""),
            {
                let mut output = exit(100, INIT_WARNING);
                output.stdout = inspected();
                output
            },
            "won't take effect until you reboot the system.",
        ),
    ];
    for (copied, inspection, error) in cases {
        let fake = hooks(copy(
            inspect(Fake::new(), machine.clone(), inspection),
            copied,
        ));
        let impact = run_done(&fake, "web-b", &machine).await;
        assert_eq!(impact, Impact::PrepareFailed(error.to_owned()));
    }
}

/// A new init interface: `dry-activate` exits 100 without unit lists, which is a reboot reason
/// that withholds `switch`, not a failure.
#[tokio::test]
async fn new_init_interface_is_a_reboot_reason() {
    let machine = remote("root@web-a");
    let mut output = exit(100, INIT_WARNING);
    output.stdout = reads(&[
        ("new kernel", NEW_KERNEL),
        ("current init-interface-version", ""),
        ("new init-interface-version", "systemd"),
    ]);
    let fake = hooks(copy(inspect(Fake::new(), machine.clone(), output), ok("")));
    let impact = run_done(&fake, "web-a", &machine).await;
    let Impact::Prepared(prepared) = &impact else {
        panic!("{impact:?}");
    };
    assert_eq!(
        prepared.reboot,
        [RebootReason::Kernel, RebootReason::InitInterface]
    );
    assert!(prepared.units.is_empty());
    assert_eq!(impact.actions(), [Action::Reboot, Action::Boot]);
}

#[tokio::test]
async fn failing_check_hook_fails_prepare() {
    let machine = remote("root@web-a");
    let fake = copy(
        inspect(Fake::new(), machine.clone(), dry_ok(inspected())),
        ok(""),
    )
    .on(
        Machine::Local,
        "/hooks/bin/idle",
        &[],
        exit(1, "builder-a has 3 builds running\n"),
    );
    let impact = run_done(&fake, "web-a", &machine).await;
    assert_eq!(
        impact,
        Impact::PrepareFailed("`idle` failed (exit 1): builder-a has 3 builds running".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn inspection_is_bounded_by_the_timeout() {
    let machine = remote("root@web-a");
    let fake = copy(Fake::new(), ok("")).hang(|m, _| matches!(m, Machine::Remote(_)));
    let impact = run_done(&fake, "web-a", &machine).await;
    assert_eq!(
        impact,
        Impact::PrepareFailed("timeout after 60 s".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn pending_read_is_bounded_by_the_timeout() {
    let machine = remote("deploy@web-b");
    let no_changes = review("web-b", &machine, Status::NoChanges, &machine);
    let fake = Fake::new().hang(|_, _| true);
    assert_eq!(
        run(&fake, &no_changes, &machine).await,
        Impact::PrepareFailed("timeout after 60 s".to_owned())
    );
}

/// Prepares a `done` review of `web-a` on this machine under `policy`, with nothing to do.
async fn prepare_here(fake: Fake, policy: &Policy) -> Impact {
    let fake = inspect(fake, Machine::Local, dry_ok(reads(&[])));
    let review = review("web-a", &Machine::Local, done(), &Machine::Local);
    let job = Job {
        review: &review,
        machine: &Machine::Local,
        new_machine: &Machine::Local,
        policy,
        timeout: Duration::from_secs(60),
    };
    prepare(&fake, &job).await
}

fn check_policy(group: &[&str], host: &[&str]) -> Policy {
    let hooks = |names: &[&str]| -> String {
        let hooks: Vec<String> = names
            .iter()
            .map(|n| format!(r#"{{ "exe": "/hooks/bin/{n}", "installables": [] }}"#))
            .collect();
        format!(r#"{{ "check": [ {} ] }}"#, hooks.join(", "))
    };
    serde_json::from_str(&format!(
        r#"{{
          "groups": {{ "web": {{ "members": [ "web-a" ], "hooks": {} }} }},
          "hosts": {{ "web-a": {{ "hooks": {} }} }}
        }}"#,
        hooks(group),
        hooks(host),
    ))
    .unwrap()
}

#[tokio::test]
async fn facts_follow_group_then_host_order() {
    let fake = Fake::new().rule(|_, c| {
        let name = c.program.strip_prefix("/hooks/bin/")?;
        Some(ok(format!("{name} ok\n")))
    });
    let impact = prepare_here(fake, &check_policy(&["drain", "idle"], &["lag"])).await;
    let Impact::Prepared(prepared) = impact else {
        panic!("{impact:?}");
    };
    let facts: Vec<(&str, &str)> = prepared
        .facts
        .iter()
        .map(|f| (f.hook.as_str(), f.text.as_str()))
        .collect();
    assert_eq!(
        facts,
        [
            ("drain", "drain ok"),
            ("idle", "idle ok"),
            ("lag", "lag ok")
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn check_hooks_take_the_host_timeout_over_group_over_run_level() {
    // Run level, group, host: the timeout set there, 0 for none; then the one that applies.
    for ([run_level, group, host], seconds) in [
        ([60, 50, 20], 20),
        ([60, 50, 0], 50),
        ([60, 0, 0], 60),
        ([0, 0, 0], 1800),
    ] {
        let set = |seconds: u64| (seconds > 0).then_some(seconds);
        let mut policy = check_policy(&["idle"], &[]);
        policy.timeouts.hook = set(run_level);
        policy.groups.get_mut("web").unwrap().timeouts.hook = set(group);
        policy.hosts.get_mut("web-a").unwrap().timeouts.hook = set(host);
        let fake = Fake::new().hang(|_, c| c.program == "/hooks/bin/idle");
        let started = tokio::time::Instant::now();
        let impact = prepare_here(fake, &policy).await;
        assert_eq!(
            impact,
            Impact::PrepareFailed(format!("`idle`: timeout after {seconds} s"))
        );
        assert_eq!(started.elapsed(), Duration::from_secs(seconds));
    }
}

/// The review's own ssh failure, from the fetch through to prepare: offline, recognised by its
/// wording alone.
#[tokio::test]
async fn a_review_that_lost_ssh_is_offline() {
    use crate::fetch::{BuildStep, Toplevel, Wanted};
    let machine = remote("root@web-c");
    let fake = Fake::new().rule(|m, _| {
        matches!(m, Machine::Remote(_)).then(|| {
            exit(
                255,
                "ssh: connect to host web-c port 2222: Connection refused\n",
            )
        })
    });
    let job = crate::fetch::Job {
        name: "web-c".to_owned(),
        source: Source::Colmena,
        old: Wanted {
            machine: machine.clone(),
            toplevel: Toplevel::Current(ClosureKind::Nixos),
        },
        new: Wanted {
            machine: machine.clone(),
            toplevel: Toplevel::Path {
                path: NEW.to_owned(),
                build: Some(BuildStep::Ran),
            },
        },
        max_file_size: 4096,
        timeout: Duration::from_secs(60),
    };
    let review = crate::fetch::configuration(&fake, &job).await;
    assert_eq!(
        run(&fake, &review, &machine).await,
        Impact::Offline(
            "ssh root@web-c: connect to host web-c port 2222: Connection refused".to_owned()
        )
    );
}

/// This machine runs root steps through the same wrapper and needs no copy; neither does a
/// target that built its own new side. A local host never offers `reboot`.
#[tokio::test]
async fn new_side_in_place_skips_the_copy() {
    let quiet = dry_ok(reads(&[]));
    for machine in [Machine::Local, remote("root@web-a")] {
        let fake = hooks(inspect(Fake::new(), machine.clone(), quiet.clone()));
        let impact = run(
            &fake,
            &review("web-a", &machine, done(), &machine),
            &machine,
        )
        .await;
        let Impact::Prepared(prepared) = &impact else {
            panic!("{impact:?}");
        };
        assert!(prepared.reboot.is_empty());
        assert_eq!(prepared.local, machine == Machine::Local);
        let offered = if machine == Machine::Local {
            vec![Action::Switch, Action::Boot]
        } else {
            vec![Action::Switch, Action::Boot, Action::Reboot]
        };
        assert_eq!(impact.actions(), offered);
    }
}

/// A target whose ssh alias reads `local` is still a target: a new side built here goes there.
#[tokio::test]
async fn target_named_local_gets_the_copy() {
    let machine = remote("local");
    let fake = copy(Fake::new(), exit(1, "error: copy refused\n"));
    assert_eq!(
        run_done(&fake, "web-a", &machine).await,
        Impact::PrepareFailed("`nix` failed (exit 1): error: copy refused".to_owned())
    );
}

#[test]
fn store_urls_bracket_ipv6_addresses() {
    for (target, url) in [
        ("web-a", "ssh-ng://web-a"),
        ("root@web-a", "ssh-ng://root@web-a"),
        ("::1", "ssh-ng://[::1]"),
        ("root@fe80::1", "ssh-ng://root@[fe80::1]"),
    ] {
        assert_eq!(store_url(&target.parse().unwrap()), url);
    }
}

#[tokio::test]
async fn failed_reviews_take_no_step() {
    let machine = remote("root@web-c");
    let refused = "ssh root@web-c: connect to host web-c port 2222: Connection refused";
    let mut offline = review(
        "web-c",
        &machine,
        Status::Error {
            error: refused.to_owned(),
        },
        &Machine::Local,
    );
    offline.kind = ClosureKind::Unknown;
    let mut darwin = review("web-c", &machine, done(), &Machine::Local);
    darwin.kind = ClosureKind::NixDarwin;
    // No rule: any command would panic.
    let fake = Fake::new();
    assert_eq!(
        run(&fake, &offline, &machine).await,
        Impact::Offline(refused.to_owned())
    );
    assert_eq!(
        run(&fake, &darwin, &machine).await,
        Impact::Unsupported(ClosureKind::NixDarwin)
    );
}

#[tokio::test]
async fn no_changes_hosts_get_the_pending_reboot_read() {
    let pending_read = |fake: Fake, machine: Machine, stdout: Vec<u8>| {
        let expected = READ.command(["/run/current-system", ""]);
        fake.rule(move |m, c| (*m == machine && *c == expected).then(|| ok(stdout.clone())))
    };
    let machine = remote("deploy@web-b");
    let no_changes = review("web-b", &machine, Status::NoChanges, &machine);

    let fake = pending_read(Fake::new(), machine.clone(), reads(&[]));
    assert_eq!(run(&fake, &no_changes, &machine).await, Impact::Unchanged);

    let failed = read_failed(
        "systemctl",
        "Failed to connect to bus: No such file or directory",
    );
    let fake = Fake::new().rule(move |_, _| Some(failed.clone()));
    assert_eq!(
        run(&fake, &no_changes, &machine).await,
        Impact::PrepareFailed(
            "`systemctl` failed (exit 1): Failed to connect to bus: No such file or directory"
                .to_owned()
        )
    );

    let params = reads(&[(
        "new kernel-params",
        "loglevel=4 lsm=landlock,yama,bpf quiet",
    )]);
    let fake = pending_read(Fake::new(), machine.clone(), params.clone());
    let impact = run(&fake, &no_changes, &machine).await;
    let expected = Prepared {
        pending: true,
        units: Units::default(),
        critical: vec![],
        reboot: vec![RebootReason::KernelParams],
        facts: vec![],
        boot_id: BOOT_ID.to_owned(),
        failed_units: strings(&["old.service"]),
        local: false,
    };
    assert_eq!(impact, Impact::Prepared(Box::new(expected)));
    assert_eq!(impact.actions(), [Action::Reboot]);

    let local = review("web-a", &Machine::Local, Status::NoChanges, &Machine::Local);
    let fake = pending_read(Fake::new(), Machine::Local, params);
    let impact = run(&fake, &local, &Machine::Local).await;
    assert_eq!(impact.class(), crate::apply::types::Class::RebootPending);
    assert!(impact.actions().is_empty());

    let failed =
        Fake::new().rule(|_, _| Some(exit(2, "sh: 1: Syntax error: end of file unexpected\n")));
    assert_eq!(
        run(&failed, &no_changes, &machine).await,
        Impact::PrepareFailed(
            "`sh` failed (exit 2): sh: 1: Syntax error: end of file unexpected".to_owned()
        )
    );
}

/// The wrapper itself, run by `sh` here with stand-ins for `id` and `sudo` first on `PATH`.
#[tokio::test]
async fn root_wrapper_uses_sudo_only_when_not_root() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let exec = crate::exec::process::Process::from_env().unwrap();
    let run = |uid: &'static str, sudo: &'static str| {
        crate::exec::write_script(&bin.join("id"), &format!("#!/bin/sh\necho {uid}\n"));
        crate::exec::write_script(&bin.join("sudo"), &format!("#!/bin/sh\n{sudo}\n"));
        let mut command = as_root(Command::new("echo", ["as", "root"]));
        command.env = vec![("PATH".to_owned(), path.clone())];
        let exec = &exec;
        async move { exec.run(&Machine::Local, command).await.unwrap() }
    };

    let output = run("0", "exit 9").await;
    assert_eq!(output.stdout, b"as root\n");

    let output = run("1000", r#"echo "LC_ALL=$LC_ALL sudo $*""#).await;
    assert_eq!(output.stdout, b"LC_ALL=C sudo -n echo as root\n");
    assert_eq!(sudo_refused(&Machine::Local, &output), None);

    let output = run("1000", "echo 'sudo: a password is required' >&2").await;
    assert_eq!(sudo_refused(&Machine::Local, &output), None);

    let output = run("1000", "echo 'sudo: a password is required' >&2; exit 1").await;
    assert_eq!(
        sudo_refused(&Machine::Local, &output).as_deref(),
        Some("passwordless sudo required on this machine")
    );
}

/// [`READ`] run by `sh` here against a stand-in toplevel, with a stand-in `systemctl` first on
/// `PATH`: the new side's sections, and `dry-activate`'s stdout and stderr both on stderr.
/// Nothing is asserted about this machine's own `/run/booted-system`, which may or may not
/// exist.
#[tokio::test]
async fn read_script_sections() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().join("toplevel");
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(top.join("bin")).unwrap();
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(NEW_KERNEL, top.join("kernel")).unwrap();
    std::fs::write(top.join("kernel-params"), "loglevel=4 quiet").unwrap();
    std::fs::write(top.join("switch-inhibitors"), r#"{"dbus":"x"}"#).unwrap();
    std::fs::write(top.join("init-interface-version"), "systemd").unwrap();
    crate::exec::write_script(
        &top.join("bin/switch-to-configuration"),
        "#!/bin/sh\necho \"Not checking switch inhibitors (action = $1)\"\n\
         echo 'would restart the following units: a.service' >&2\nexit 4\n",
    );
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let top = top.to_str().unwrap();
    let exec = crate::exec::process::Process::from_env().unwrap();
    let run = |args: [&str; 2], systemctl: &str| {
        crate::exec::write_script(&bin.join("systemctl"), &format!("#!/bin/sh\n{systemctl}\n"));
        let mut command = READ.command(args);
        command.env = vec![("PATH".to_owned(), path.clone())];
        let exec = &exec;
        async move { exec.run(&Machine::Local, command).await.unwrap() }
    };
    let units = "echo \"old.service loaded failed failed Old\"";

    let output = run([top, "dry-activate"], units).await;
    assert_eq!(output.code, Some(4));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "Not checking switch inhibitors (action = dry-activate)\n\
         would restart the following units: a.service\n"
    );
    let reads = Reads::of(&Machine::Local, &output.stdout).unwrap();
    assert_eq!(reads.new.kernel, NEW_KERNEL);
    assert_eq!(reads.new.initrd, "");
    assert_eq!(reads.new.kernel_params, "loglevel=4 quiet");
    assert_eq!(reads.inhibitors[1], r#"{"dbus":"x"}"#);
    assert_eq!(reads.init_interface[1], "systemd");
    assert_eq!(reads.failed_units, ["old.service"]);

    let output = run([top, ""], units).await;
    assert!(output.success());
    let reads = Reads::of(&Machine::Local, &output.stdout).unwrap();
    assert_eq!(reads.new.kernel, NEW_KERNEL);
    assert_eq!(reads.inhibitors, [String::new(), String::new()]);

    let output = run(
        [top, "dry-activate"],
        "echo 'Failed to connect to bus' >&2; exit 1",
    )
    .await;
    let error = Reads::of(&Machine::Local, &output.stdout).unwrap_err();
    assert_eq!(
        error.to_string(),
        "`systemctl` failed (exit 1): Failed to connect to bus"
    );
}
