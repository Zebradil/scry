//! Execution on the fake seam. Each target is a small state machine behind an
//! `Arc<Mutex<…>>` that the fake's rules read and change: its profile, current and booted
//! system, boot ID and failed units, and how a reboot goes. Hooks run on this machine and may
//! send a Ctrl-C. Assertions are on events and outcomes only.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::*;
use crate::apply::prepare::ROOT;
use crate::apply::types::{Group, Hooks, Units};
use crate::exec::fake::{Fake, exit, ok};
use crate::transport::machine::Remote;

const OLD: &str = "/nix/store/6hm2f9b0xr1a4dwj8ck3ls7qy5zp0g1v-nixos-system-26.05.1";
const BOOT_ID: &str = "3f1c9a52-6b0e-4d7a-9c21-8e5f0b7a2d64";
const NEW_BOOT_ID: &str = "9b2d7e41-0c3a-4f58-8e16-5a7c2b9d0f13";

fn toplevel(name: &str) -> String {
    format!("/nix/store/4fz8bq3l0x9a0dvh7kcm2sb2hw5r1j6y-nixos-system-{name}-26.05.2")
}

/// A target as the fake plays it.
#[derive(Debug, Clone)]
struct Target {
    profile: String,
    current: String,
    booted: String,
    boot_id: String,
    failed: Vec<String>,
    /// Units that fail once the new toplevel is active.
    breaks: Vec<String>,
    /// `systemd-run` fails with this stderr.
    switch_fails: Option<&'static str>,
    /// `switch-to-configuration switch` passes but leaves the running system as it was.
    stuck: bool,
    /// `systemd-run` loses the connection; `systemctl show` then answers these, one per poll,
    /// the last one for good.
    dropped: Vec<&'static str>,
    /// Commands that fail with an ssh error after `systemctl reboot`.
    down: u32,
    /// After `systemctl reboot` and every failed connection, the master hangs until reset.
    hangs: bool,
    hung: bool,
    /// Never comes back after `systemctl reboot`.
    never_back: bool,
    gone: bool,
}

impl Default for Target {
    fn default() -> Self {
        Self {
            profile: OLD.to_owned(),
            current: OLD.to_owned(),
            booted: OLD.to_owned(),
            boot_id: BOOT_ID.to_owned(),
            failed: vec!["old.service".to_owned()],
            breaks: Vec::new(),
            switch_fails: None,
            stuck: false,
            dropped: Vec::new(),
            down: 0,
            hangs: false,
            hung: false,
            never_back: false,
            gone: false,
        }
    }
}

type Fleet = Arc<Mutex<BTreeMap<String, Target>>>;

fn name_of(remote: &Remote) -> &str {
    remote.target.as_str().trim_start_matches("root@")
}

/// The fake plus what it does not cover: `reset`, which unsticks a hung master.
struct Seam {
    fake: Fake,
    fleet: Fleet,
}

impl Exec for Seam {
    fn run<'a>(
        &'a self,
        machine: &'a Machine,
        command: Command,
    ) -> BoxFuture<'a, Result<Output, ExecError>> {
        self.fake.run(machine, command)
    }

    fn reset<'a>(&'a self, remote: &'a Remote) -> BoxFuture<'a, ()> {
        if let Some(target) = self.fleet.lock().unwrap().get_mut(name_of(remote)) {
            target.hung = false;
        }
        Box::pin(async {})
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// Answers a command on a target from its state, and changes the state as the command would.
fn answer(t: &mut Target, command: &Command) -> Output {
    let unreachable = || {
        exit(
            255,
            "ssh: connect to host web-a port 22: Connection refused\n",
        )
    };
    if t.gone || t.down > 0 {
        t.down = t.down.saturating_sub(1);
        t.hung = t.hangs;
        return unreachable();
    }
    let root =
        command.program == "sh" && command.args.get(1).map(String::as_str) == Some(ROOT.text());
    let argv: Vec<&str> = if root {
        command.args[3..].iter().map(String::as_str).collect()
    } else {
        std::iter::once(command.program.as_str())
            .chain(command.args.iter().map(String::as_str))
            .collect()
    };
    match argv.as_slice() {
        ["nix-env", "-p", PROFILE, "--set", path] => {
            t.profile = (*path).to_owned();
            ok("")
        }
        ["systemd-run", .., action] => {
            if let Some(stderr) = t.switch_fails {
                return exit(4, stderr);
            }
            if *action == "switch" && !t.stuck {
                t.current = t.profile.clone();
                t.failed.append(&mut t.breaks);
            }
            if !t.dropped.is_empty() {
                return exit(255, "Connection to web-a closed by remote host.\n");
            }
            let mut output = ok("");
            output.stderr = format!("activating the configuration... ({action})\n").into_bytes();
            output
        }
        ["systemctl", "show", ..] => {
            let state = if t.dropped.len() > 1 {
                t.dropped.remove(0)
            } else {
                t.dropped[0]
            };
            ok(state)
        }
        ["systemctl", "reboot"] => {
            t.booted = t.profile.clone();
            t.current = t.profile.clone();
            t.boot_id = NEW_BOOT_ID.to_owned();
            t.failed.append(&mut t.breaks);
            t.down = 2;
            t.hung = t.hangs;
            t.gone = t.never_back;
            exit(255, "Connection to web-a closed by remote host.\n")
        }
        ["cat", "/proc/sys/kernel/random/boot_id"] => ok(format!("{}\n", t.boot_id)),
        ["sh", "-c", script, "sh", paths @ ..] if *script == verify::READ.text() => {
            let mut out = String::new();
            for path in paths {
                let resolved = match *path {
                    "/run/current-system" => &t.current,
                    "/run/booted-system" => &t.booted,
                    PROFILE => &t.profile,
                    _ => panic!("unexpected path {path}"),
                };
                out.push_str(&format!("{resolved}\n"));
            }
            ok(format!("{out}{}\n", t.boot_id))
        }
        ["sh", "-c", script, "sh"] if *script == verify::SETTLE.text() => {
            let state = if t.failed.is_empty() {
                "running"
            } else {
                "degraded"
            };
            let failed: String = t
                .failed
                .iter()
                .map(|u| format!("{u} loaded failed failed {u}\n"))
                .collect();
            ok(format!("{state}\n::scry failed\n{failed}"))
        }
        _ => panic!("unexpected command on a target: {argv:?}"),
    }
}

/// A seam for `targets`, hooks on this machine, and `ctrl_c` for the hooks `ctrl-c` (sends
/// one, passes), `ctrl-c-twice` (sends two, passes) and `hold` (sends one, never ends).
fn seam(targets: Vec<(&str, Target)>, ctrl_c: mpsc::UnboundedSender<()>) -> Seam {
    let fleet: Fleet = Arc::new(Mutex::new(
        targets
            .into_iter()
            .map(|(name, t)| (name.to_owned(), t))
            .collect(),
    ));
    let (hung, state) = (Arc::clone(&fleet), Arc::clone(&fleet));
    let hold = ctrl_c.clone();
    let fake = Fake::new()
        .hang(move |m, c| match m {
            Machine::Remote(r) => hung.lock().unwrap()[name_of(r)].hung,
            Machine::Local if c.program == "/hooks/bin/hold" => {
                hold.send(()).unwrap();
                true
            }
            Machine::Local => false,
        })
        .rule(move |m, c| match m {
            Machine::Remote(r) => Some(answer(
                state.lock().unwrap().get_mut(name_of(r)).unwrap(),
                c,
            )),
            Machine::Local => None,
        })
        .rule(move |m, c| {
            let name = c.program.strip_prefix("/hooks/bin/")?;
            assert_eq!(*m, Machine::Local);
            let var = |key: &str| {
                c.env
                    .iter()
                    .find(|(k, _)| k == key)
                    .map_or("", |(_, v)| v.as_str())
                    .to_owned()
            };
            Some(match name {
                "drain" => ok(format!("drained {}\n", var("SCRY_HOST"))),
                "ctrl-c" => {
                    ctrl_c.send(()).unwrap();
                    ok("")
                }
                "ctrl-c-twice" => {
                    ctrl_c.send(()).unwrap();
                    ctrl_c.send(()).unwrap();
                    ok("")
                }
                _ if name.starts_with("fail") => exit(1, "refused\n"),
                _ => ok(""),
            })
        });
    Seam { fake, fleet }
}

/// A chosen host, owned.
struct Chosen {
    name: String,
    machine: Machine,
    toplevel: String,
    action: Action,
    prepared: Prepared,
}

fn chosen(name: &str, action: Action) -> Chosen {
    Chosen {
        name: name.to_owned(),
        machine: Machine::Remote(Remote {
            target: format!("root@{name}").parse().unwrap(),
            port: None,
            ssh_options: vec![],
        }),
        toplevel: toplevel(name),
        action,
        prepared: Prepared {
            pending: false,
            units: Units {
                restart: vec!["nginx.service".to_owned()],
                ..Units::default()
            },
            critical: Vec::new(),
            reboot: Vec::new(),
            facts: Vec::new(),
            boot_id: BOOT_ID.to_owned(),
            failed_units: vec!["old.service".to_owned()],
            local: false,
        },
    }
}

fn hook(name: &str) -> Hook {
    Hook {
        exe: format!("/hooks/bin/{name}"),
        installables: vec![],
    }
}

fn hooks(pre: &[&str], post: &[&str]) -> Hooks {
    Hooks {
        check: vec![],
        pre: pre.iter().map(|n| hook(n)).collect(),
        post: post.iter().map(|n| hook(n)).collect(),
    }
}

fn group(members: &[&str], concurrency: usize) -> Group {
    Group {
        members: members.iter().map(|&m| m.to_owned()).collect(),
        concurrency,
        ..Group::default()
    }
}

/// Executes `chosen` on `seam` and returns the summary and every event.
async fn execute_on(
    seam: &Seam,
    policy: &Policy,
    chosen: &[Chosen],
    jobs: usize,
    interrupts: mpsc::UnboundedReceiver<()>,
) -> (Summary, Vec<Event>) {
    let hosts: Vec<Host<'_>> = chosen
        .iter()
        .map(|c| Host {
            name: &c.name,
            machine: &c.machine,
            toplevel: &c.toplevel,
            action: c.action,
            prepared: &c.prepared,
        })
        .collect();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let jobs = NonZeroUsize::new(jobs).unwrap();
    let summary = execute(seam, policy, &hosts, jobs, interrupts, &tx).await;
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    (summary, events)
}

/// A run without Ctrl-C.
async fn run(
    targets: Vec<(&str, Target)>,
    policy: &Policy,
    chosen: &[Chosen],
    jobs: usize,
) -> (Summary, Vec<Event>) {
    let (ctrl_c, interrupts) = mpsc::unbounded_channel();
    let seam = seam(targets, ctrl_c);
    execute_on(&seam, policy, chosen, jobs, interrupts).await
}

fn outcomes(summary: &Summary) -> Vec<(&str, Outcome)> {
    summary
        .hosts
        .iter()
        .map(|(h, o)| (h.as_str(), o.clone()))
        .collect()
}

fn failed(reason: &str) -> Outcome {
    Outcome::Failed(reason.to_owned())
}

fn blocked(by: &str) -> Outcome {
    Outcome::Blocked { by: by.to_owned() }
}

/// `host`'s steps in order.
fn steps_of(events: &[Event], host: &str) -> Vec<Step> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Step { host: h, step } if h == host => Some(step.clone()),
            _ => None,
        })
        .collect()
}

fn position(events: &[Event], wanted: impl Fn(&Event) -> bool) -> usize {
    events.iter().position(wanted).expect("the event")
}

fn first_step(events: &[Event], host: &str) -> usize {
    position(
        events,
        |e| matches!(e, Event::Step { host: h, .. } if h == host),
    )
}

fn end_of(events: &[Event], host: &str) -> usize {
    position(
        events,
        |e| matches!(e, Event::Ended { host: h, .. } if h == host),
    )
}

fn run_hook_events(events: &[Event]) -> Vec<Event> {
    events
        .iter()
        .filter(|e| matches!(e, Event::RunHook { .. } | Event::RunHookEnded { .. }))
        .cloned()
        .collect()
}

fn pre(hook: &str) -> Step {
    Step::Hook {
        phase: Phase::Pre,
        hook: hook.to_owned(),
    }
}

fn post(hook: &str) -> Step {
    Step::Hook {
        phase: Phase::Post,
        hook: hook.to_owned(),
    }
}

#[tokio::test(start_paused = true)]
async fn switch_runs_hooks_at_every_level_around_the_procedure() {
    let policy = Policy {
        hooks: hooks(&["lock"], &["unlock"]),
        groups: BTreeMap::from([(
            "web".to_owned(),
            Group {
                hooks: hooks(&["drain"], &["undrain"]),
                ..group(&["web-a"], 1)
            },
        )]),
        hosts: BTreeMap::from([(
            "web-a".to_owned(),
            crate::apply::types::HostPolicy {
                hooks: hooks(&["warm"], &["check-a"]),
                ..Default::default()
            },
        )]),
        ..Policy::default()
    };
    let (summary, events) = run(
        vec![("web-a", Target::default())],
        &policy,
        &[chosen("web-a", Action::Switch)],
        4,
    )
    .await;
    let step = |step| Event::Step {
        host: "web-a".to_owned(),
        step,
    };
    let run_hook = |phase, hook: &str| Event::RunHook {
        phase,
        hook: hook.to_owned(),
    };
    let run_hook_ok = |phase, hook: &str| Event::RunHookEnded {
        phase,
        hook: hook.to_owned(),
        error: None,
    };
    let output = |line: &str| Event::Output {
        host: Some("web-a".to_owned()),
        line: line.to_owned(),
    };
    assert_eq!(
        events,
        [
            Event::Started {
                hosts: vec!["web-a".to_owned()]
            },
            run_hook(Phase::Pre, "lock"),
            run_hook_ok(Phase::Pre, "lock"),
            step(pre("drain")),
            output("drained web-a"),
            step(pre("warm")),
            step(Step::SetProfile),
            step(Step::Activate(Action::Switch)),
            output("activating the configuration... (switch)"),
            step(Step::Verify),
            step(post("check-a")),
            step(post("undrain")),
            Event::Ended {
                host: "web-a".to_owned(),
                outcome: Outcome::Verified
            },
            run_hook(Phase::Post, "unlock"),
            run_hook_ok(Phase::Post, "unlock"),
            Event::Finished,
        ]
    );
    assert!(summary.success());
}

#[tokio::test(start_paused = true)]
async fn boot_points_the_profile_and_leaves_the_running_system() {
    let (summary, events) = run(
        vec![("web-a", Target::default())],
        &Policy::default(),
        &[chosen("web-a", Action::Boot)],
        4,
    )
    .await;
    assert_eq!(
        steps_of(&events, "web-a"),
        [Step::SetProfile, Step::Activate(Action::Boot), Step::Verify]
    );
    assert_eq!(outcomes(&summary), [("web-a", Outcome::Verified)]);
}

#[tokio::test(start_paused = true)]
async fn a_switch_that_leaves_the_old_system_running_fails() {
    let target = Target {
        stuck: true,
        ..Target::default()
    };
    let (summary, _) = run(
        vec![("web-a", target)],
        &Policy::default(),
        &[chosen("web-a", Action::Switch)],
        4,
    )
    .await;
    assert_eq!(
        outcomes(&summary),
        [(
            "web-a",
            failed(&format!(
                "/run/current-system is {OLD}, not the planned toplevel"
            ))
        )]
    );
}

#[tokio::test(start_paused = true)]
async fn reboot_waits_down_and_up_and_reconnects() {
    let (summary, events) = run(
        vec![("node-a", Target::default())],
        &Policy::default(),
        &[chosen("node-a", Action::Reboot)],
        4,
    )
    .await;
    assert_eq!(
        steps_of(&events, "node-a"),
        [
            Step::SetProfile,
            Step::Activate(Action::Reboot),
            Step::Reboot,
            Step::WaitDown,
            Step::WaitUp,
            Step::Verify,
        ]
    );
    assert_eq!(outcomes(&summary), [("node-a", Outcome::Verified)]);
}

/// The old master hangs after the reboot, and so does each one started while the host is
/// down: only a reset after every failed poll gets through.
#[tokio::test(start_paused = true)]
async fn reboot_gets_past_a_hung_master_by_resetting() {
    let target = Target {
        hangs: true,
        ..Target::default()
    };
    let (summary, _) = run(
        vec![("node-a", target)],
        &Policy::default(),
        &[chosen("node-a", Action::Reboot)],
        4,
    )
    .await;
    assert_eq!(outcomes(&summary), [("node-a", Outcome::Verified)]);
}

#[tokio::test(start_paused = true)]
async fn reboot_pending_only_reboots() {
    let target = Target {
        profile: toplevel("node-a"),
        current: toplevel("node-a"),
        ..Target::default()
    };
    let mut host = chosen("node-a", Action::Reboot);
    host.prepared.pending = true;
    host.prepared.units = Units::default();
    let (summary, events) = run(vec![("node-a", target)], &Policy::default(), &[host], 4).await;
    assert_eq!(
        steps_of(&events, "node-a"),
        [Step::Reboot, Step::WaitDown, Step::WaitUp, Step::Verify]
    );
    assert_eq!(outcomes(&summary), [("node-a", Outcome::Verified)]);
}

#[tokio::test(start_paused = true)]
async fn a_host_that_never_comes_back_fails_at_the_up_timeout() {
    let policy = Policy {
        groups: BTreeMap::from([(
            "nodes".to_owned(),
            Group {
                timeouts: Timeouts {
                    reboot_up: Some(900),
                    ..Timeouts::default()
                },
                ..group(&["node-a", "node-b"], 1)
            },
        )]),
        ..Policy::default()
    };
    let target = Target {
        never_back: true,
        ..Target::default()
    };
    let (summary, events) = run(
        vec![("node-a", target), ("node-b", Target::default())],
        &policy,
        &[
            chosen("node-a", Action::Reboot),
            chosen("node-b", Action::Reboot),
        ],
        4,
    )
    .await;
    assert_eq!(
        outcomes(&summary),
        [
            ("node-a", failed("rebootUp: timeout after 900 s")),
            ("node-b", blocked("node-a")),
        ]
    );
    assert_eq!(steps_of(&events, "node-a").last(), Some(&Step::WaitUp));
    assert!(steps_of(&events, "node-b").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_dropped_connection_during_the_switch_polls_its_unit() {
    let running = "ActiveState=active\nResult=success\n";
    let passed = Target {
        dropped: vec![running, running, "ActiveState=inactive\nResult=success\n"],
        ..Target::default()
    };
    let broke = Target {
        dropped: vec!["ActiveState=failed\nResult=exit-code\n"],
        ..Target::default()
    };
    let (summary, _) = run(
        vec![("web-a", passed), ("web-b", broke)],
        &Policy::default(),
        &[
            chosen("web-a", Action::Switch),
            chosen("web-b", Action::Switch),
        ],
        4,
    )
    .await;
    assert_eq!(
        outcomes(&summary),
        [
            ("web-a", Outcome::Verified),
            (
                "web-b",
                failed("switch-to-configuration switch failed: Result=exit-code")
            ),
        ]
    );
}

/// `after.web-a = [ db-a ]`, `after.db-a = [ store-a ]`: `db-a` starts once `store-a` is
/// verified, fails on a unit that broke, and blocks `web-a`; `cache-a` is on its own lane.
#[tokio::test(start_paused = true)]
async fn an_after_chain_stops_at_a_failure() {
    let policy = Policy {
        after: BTreeMap::from([
            ("web-a".to_owned(), vec!["db-a".to_owned()]),
            ("db-a".to_owned(), vec!["store-a".to_owned()]),
        ]),
        hosts: BTreeMap::from([(
            "db-a".to_owned(),
            crate::apply::types::HostPolicy {
                hooks: hooks(&[], &["notify"]),
                ..Default::default()
            },
        )]),
        ..Policy::default()
    };
    let db = Target {
        breaks: vec!["postgresql.service".to_owned()],
        ..Target::default()
    };
    let cache = Target {
        switch_fails: Some(
            "warning: the following units failed: x.service\nError: activation failed\n",
        ),
        ..Target::default()
    };
    let (summary, events) = run(
        vec![
            ("store-a", Target::default()),
            ("db-a", db),
            ("web-a", Target::default()),
            ("cache-a", cache),
        ],
        &policy,
        &[
            chosen("store-a", Action::Switch),
            chosen("db-a", Action::Switch),
            chosen("web-a", Action::Switch),
            chosen("cache-a", Action::Switch),
        ],
        4,
    )
    .await;
    assert_eq!(
        outcomes(&summary),
        [
            (
                "cache-a",
                failed("switch-to-configuration switch failed: Error: activation failed")
            ),
            ("store-a", Outcome::Verified),
            ("db-a", failed("new failed units: postgresql.service")),
            ("web-a", blocked("db-a")),
        ]
    );
    assert!(end_of(&events, "store-a") < first_step(&events, "db-a"));
    assert_eq!(steps_of(&events, "db-a").last(), Some(&Step::Verify));
}

#[tokio::test(start_paused = true)]
async fn a_group_rolls_one_member_at_a_time() {
    let policy = Policy {
        groups: BTreeMap::from([(
            "nodes".to_owned(),
            group(&["node-c", "node-a", "node-b"], 1),
        )]),
        ..Policy::default()
    };
    let names = ["node-a", "node-b", "node-c", "web-a"];
    let (summary, events) = run(
        names.iter().map(|&n| (n, Target::default())).collect(),
        &policy,
        &names.map(|n| chosen(n, Action::Reboot)),
        4,
    )
    .await;
    assert!(summary.success());
    for [before, after] in [["node-c", "node-a"], ["node-a", "node-b"]] {
        assert!(
            end_of(&events, before) < first_step(&events, after),
            "{after} started before {before} ended"
        );
    }
    // A host in no group runs beside the group.
    assert!(first_step(&events, "web-a") < end_of(&events, "node-c"));
}

/// One failing hook per level, each in its own run: which hosts it fails or blocks, and which
/// run-level hooks still run.
#[tokio::test(start_paused = true)]
async fn a_failing_hook_fails_what_its_level_covers() {
    let refused = |hook: &str| failed(&format!("`{hook}` failed (exit 1): refused"));
    let web = |group_hooks: Hooks, host_hooks: Hooks| Policy {
        hooks: hooks(&["lock"], &["unlock"]),
        groups: BTreeMap::from([(
            "web".to_owned(),
            Group {
                hooks: group_hooks,
                ..group(&["web-a", "web-b"], 1)
            },
        )]),
        hosts: BTreeMap::from([(
            "web-a".to_owned(),
            crate::apply::types::HostPolicy {
                hooks: host_hooks,
                ..Default::default()
            },
        )]),
        ..Policy::default()
    };
    let none = || hooks(&[], &[]);
    let cases = [
        (
            "group pre",
            web(hooks(&["fail-drain"], &[]), none()),
            vec![refused("fail-drain"), blocked("web-a"), Outcome::Verified],
        ),
        (
            "host pre",
            web(none(), hooks(&["fail-warm"], &[])),
            vec![refused("fail-warm"), blocked("web-a"), Outcome::Verified],
        ),
        (
            "host post",
            web(hooks(&[], &["undrain"]), hooks(&[], &["fail-check"])),
            vec![refused("fail-check"), blocked("web-a"), Outcome::Verified],
        ),
        (
            "group post",
            web(hooks(&[], &["fail-undrain"]), none()),
            vec![refused("fail-undrain"), blocked("web-a"), Outcome::Verified],
        ),
    ];
    for (level, policy, expected) in cases {
        let (summary, events) = run(
            ["web-a", "web-b", "cache-a"]
                .map(|n| (n, Target::default()))
                .into(),
            &policy,
            &["web-a", "web-b", "cache-a"].map(|n| chosen(n, Action::Switch)),
            4,
        )
        .await;
        let got: Vec<Outcome> = ["web-a", "web-b", "cache-a"]
            .iter()
            .map(|h| {
                summary
                    .hosts
                    .iter()
                    .find(|(n, _)| n == h)
                    .unwrap()
                    .1
                    .clone()
            })
            .collect();
        assert_eq!(got, expected, "{level}");
        assert!(summary.failed_hooks.is_empty(), "{level}");
        assert_eq!(
            run_hook_events(&events).len(),
            4,
            "{level}: lock and unlock"
        );
        // A failure stops the host where it is: the group's post hook after the host's does not run.
        assert!(
            !steps_of(&events, "web-a").contains(&post("undrain")),
            "{level}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_failing_run_level_pre_hook_blocks_every_host_and_post_hooks_still_run() {
    let policy = Policy {
        hooks: hooks(&["fail-lock", "lock"], &["unlock", "fail-notify", "report"]),
        ..Policy::default()
    };
    let (summary, events) = run(
        vec![("web-a", Target::default()), ("web-b", Target::default())],
        &policy,
        &[
            chosen("web-a", Action::Switch),
            chosen("web-b", Action::Switch),
        ],
        4,
    )
    .await;
    assert_eq!(
        outcomes(&summary),
        [
            ("web-a", blocked("fail-lock")),
            ("web-b", blocked("fail-lock"))
        ]
    );
    assert_eq!(summary.failed_hooks, ["fail-lock", "fail-notify"]);
    let ended = |phase, hook: &str, error: Option<&str>| {
        [
            Event::RunHook {
                phase,
                hook: hook.to_owned(),
            },
            Event::RunHookEnded {
                phase,
                hook: hook.to_owned(),
                error: error.map(str::to_owned),
            },
        ]
    };
    let refused = |hook: &str| format!("`{hook}` failed (exit 1): refused");
    assert_eq!(
        run_hook_events(&events),
        [
            ended(Phase::Pre, "fail-lock", Some(&refused("fail-lock"))),
            ended(Phase::Post, "unlock", None),
            ended(Phase::Post, "fail-notify", Some(&refused("fail-notify"))),
            ended(Phase::Post, "report", None),
        ]
        .concat()
    );
    assert!(steps_of(&events, "web-a").is_empty() && steps_of(&events, "web-b").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_failing_run_level_post_hook_fails_the_run() {
    let policy = Policy {
        hooks: hooks(&[], &["fail-unlock"]),
        ..Policy::default()
    };
    let (summary, _) = run(
        vec![("web-a", Target::default())],
        &policy,
        &[chosen("web-a", Action::Switch)],
        4,
    )
    .await;
    assert_eq!(outcomes(&summary), [("web-a", Outcome::Verified)]);
    assert_eq!(summary.failed_hooks, ["fail-unlock"]);
    assert!(!summary.success());
}

/// `node-a` sends Ctrl-C from its `pre` hook and is mid-reboot when it lands: it finishes,
/// `web-a` (held back by `--jobs`) never starts, and the run-level `post` hook runs.
#[tokio::test(start_paused = true)]
async fn ctrl_c_once_lets_started_hosts_finish() {
    let policy = Policy {
        hooks: hooks(&[], &["unlock"]),
        hosts: BTreeMap::from([(
            "node-a".to_owned(),
            crate::apply::types::HostPolicy {
                hooks: hooks(&["ctrl-c"], &["undrain"]),
                ..Default::default()
            },
        )]),
        ..Policy::default()
    };
    let (summary, events) = run(
        vec![("node-a", Target::default()), ("web-a", Target::default())],
        &policy,
        &[
            chosen("node-a", Action::Reboot),
            chosen("web-a", Action::Switch),
        ],
        1,
    )
    .await;
    assert_eq!(
        outcomes(&summary),
        [
            ("node-a", Outcome::Verified),
            ("web-a", Outcome::Interrupted)
        ]
    );
    let stopping = position(&events, |e| *e == Event::Stopping);
    assert!(stopping < end_of(&events, "web-a"));
    assert!(end_of(&events, "web-a") < end_of(&events, "node-a"));
    assert!(steps_of(&events, "web-a").is_empty());
    assert_eq!(steps_of(&events, "node-a").last(), Some(&post("undrain")));
    assert_eq!(run_hook_events(&events).len(), 2, "unlock ran");
    assert_eq!(events.last(), Some(&Event::Finished));
}

/// `web-a`'s `pre` hook sends Ctrl-C and hangs; a second Ctrl-C a minute later kills it.
#[tokio::test(start_paused = true)]
async fn ctrl_c_twice_stops_waiting() {
    let policy = Policy {
        hooks: hooks(&["lock"], &["unlock"]),
        hosts: BTreeMap::from([(
            "web-a".to_owned(),
            crate::apply::types::HostPolicy {
                hooks: hooks(&["hold"], &[]),
                ..Default::default()
            },
        )]),
        ..Policy::default()
    };
    let (ctrl_c, interrupts) = mpsc::unbounded_channel();
    let seam = seam(
        vec![("web-a", Target::default()), ("web-b", Target::default())],
        ctrl_c.clone(),
    );
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        ctrl_c.send(()).unwrap();
    });
    let (summary, events) = execute_on(
        &seam,
        &policy,
        &[
            chosen("web-a", Action::Switch),
            chosen("web-b", Action::Switch),
        ],
        1,
        interrupts,
    )
    .await;
    assert_eq!(
        outcomes(&summary),
        [
            ("web-a", Outcome::Interrupted),
            ("web-b", Outcome::Interrupted)
        ]
    );
    let ends: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Ended { host, .. } => Some(host.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        ends,
        ["web-b", "web-a"],
        "web-b at the first, web-a at the second"
    );
    assert_eq!(steps_of(&events, "web-a"), [pre("hold")]);
    // `lock` ran; `unlock` did not.
    assert_eq!(run_hook_events(&events).len(), 2);
    assert_eq!(events.last(), Some(&Event::Finished));
}

/// A Ctrl-C sent by a run-level hook that passes lands between two hooks.
#[tokio::test(start_paused = true)]
async fn ctrl_c_between_run_level_hooks() {
    let names = |events: &[Event]| -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::RunHook { phase, hook } => Some(format!("{} {hook}", phase.as_str())),
                _ => None,
            })
            .collect()
    };
    // The first starts no further `pre` hook and no host; `post` hooks run.
    let policy = Policy {
        hooks: hooks(&["ctrl-c", "lock"], &["unlock"]),
        ..Policy::default()
    };
    let (summary, events) = run(
        vec![("web-a", Target::default())],
        &policy,
        &[chosen("web-a", Action::Switch)],
        4,
    )
    .await;
    assert_eq!(names(&events), ["pre ctrl-c", "post unlock"]);
    assert_eq!(outcomes(&summary), [("web-a", Outcome::Interrupted)]);
    assert!(summary.failed_hooks.is_empty());

    // The second starts no further hook at all.
    let policy = Policy {
        hooks: hooks(&[], &["ctrl-c-twice", "unlock"]),
        ..Policy::default()
    };
    let (summary, events) = run(
        vec![("web-a", Target::default())],
        &policy,
        &[chosen("web-a", Action::Switch)],
        4,
    )
    .await;
    assert_eq!(names(&events), ["post ctrl-c-twice"]);
    assert_eq!(outcomes(&summary), [("web-a", Outcome::Verified)]);
    assert!(summary.failed_hooks.is_empty());
}
