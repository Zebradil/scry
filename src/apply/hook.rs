//! The hook runner (spec 15.6), for prepare's check hooks and the executor's `pre`, `preReboot`
//! and `post` hooks: a hook runs on this machine with stdin closed, its lines streamed, bounded by its
//! timeout.

use std::time::Duration;

use anyhow::{Result, anyhow};

use crate::apply::types::{Action, Hook, Phase, Units};
use crate::exec::{Command, Exec, ExecError, LineSink};
use crate::transport::machine::Machine;

/// What a hook runs for, which decides its environment.
#[derive(Debug, Clone, Copy)]
pub enum Context<'a> {
    Host {
        /// The configuration name.
        host: &'a str,
        /// Where the host lives: `SCRY_TARGET`, empty for this machine.
        machine: &'a Machine,
        phase: Phase,
        /// `None` in `check`, where no action is chosen yet.
        action: Option<Action>,
        toplevel: &'a str,
        /// Empty for `reboot pending`.
        units: &'a Units,
    },
    /// Around the whole run.
    Run {
        phase: Phase,
        /// The chosen hosts.
        hosts: &'a [String],
    },
}

/// A hook's name in the log, facts and progress bars: its executable's file name.
pub fn name(hook: &Hook) -> &str {
    hook.exe.rsplit('/').next().unwrap_or(&hook.exe)
}

/// Every variable of spec 15.6. A hook's command removes them all before adding those its
/// context sets, so none it leaves unset leaks in from scry's own environment.
const VARIABLES: [&str; 9] = [
    "SCRY_HOST",
    "SCRY_TARGET",
    "SCRY_PHASE",
    "SCRY_ACTION",
    "SCRY_REBOOT",
    "SCRY_TOPLEVEL",
    "SCRY_UNITS_RESTART",
    "SCRY_UNITS_STOP",
    "SCRY_HOSTS",
];

/// The variables added to scry's own environment (spec 15.6).
pub fn env(context: &Context) -> Vec<(String, String)> {
    let pairs: Vec<(&str, String)> = match *context {
        Context::Host {
            host,
            machine,
            phase,
            action,
            toplevel,
            units,
        } => {
            let target = match machine {
                Machine::Local => String::new(),
                Machine::Remote(remote) => remote.target.to_string(),
            };
            let mut pairs = vec![
                ("SCRY_HOST", host.to_owned()),
                ("SCRY_TARGET", target),
                ("SCRY_PHASE", phase.as_str().to_owned()),
            ];
            if let Some(action) = action {
                pairs.push(("SCRY_ACTION", action.switch_action().to_owned()));
                let reboot = if action == Action::Reboot { "1" } else { "0" };
                pairs.push(("SCRY_REBOOT", reboot.to_owned()));
            }
            pairs.extend([
                ("SCRY_TOPLEVEL", toplevel.to_owned()),
                ("SCRY_UNITS_RESTART", units.restart.join(" ")),
                ("SCRY_UNITS_STOP", units.stop.join(" ")),
            ]);
            pairs
        }
        Context::Run { phase, hosts } => vec![
            ("SCRY_PHASE", phase.as_str().to_owned()),
            ("SCRY_HOSTS", hosts.join(" ")),
        ],
    };
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

/// Runs `hook` on this machine and returns its stdout. Each output line also goes to `lines`
/// as it arrives. A non-zero exit or the timeout is an error naming the hook; the timeout
/// kills the hook's process group (the seam does, on drop).
pub async fn run(
    exec: &dyn Exec,
    hook: &Hook,
    context: &Context<'_>,
    timeout: Duration,
    lines: LineSink,
) -> Result<Vec<u8>> {
    let name = name(hook);
    let mut command = Command::new(&hook.exe, [] as [&str; 0]);
    command.env = env(context);
    command.env_remove = VARIABLES.map(str::to_owned).to_vec();
    let output = tokio::time::timeout(timeout, exec.run_lines(&Machine::Local, command, lines))
        .await
        .map_err(|_| anyhow!("`{name}`: timeout after {} s", timeout.as_secs()))??;
    if output.success() {
        return Ok(output.stdout);
    }
    // A hook may explain itself on stdout only, unlike the tools spec 9 words.
    let text = if output.stderr.iter().all(u8::is_ascii_whitespace) {
        &output.stdout
    } else {
        &output.stderr
    };
    // A script says why it fails last; earlier lines are progress and tool warnings.
    let text = String::from_utf8_lossy(text);
    let line = text
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or_default()
        .to_owned();
    Err(ExecError::Failed {
        program: name.to_owned(),
        code: output.code,
        line: if line.is_empty() {
            "no output".to_owned()
        } else {
            line
        },
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::fake::{Fake, exit, ok};
    use crate::transport::machine::Remote;

    fn hook(exe: &str) -> Hook {
        Hook {
            exe: exe.to_owned(),
            installables: vec![],
        }
    }

    fn env_map(context: &Context) -> std::collections::BTreeMap<String, String> {
        env(context).into_iter().collect()
    }

    #[test]
    fn names_are_file_names() {
        assert_eq!(
            name(&hook(
                "/nix/store/0a5zrywcsm3gfjpc2m8x9ibc8jvzk1xn-drain/bin/drain"
            )),
            "drain"
        );
        assert_eq!(name(&hook("drain")), "drain");
    }

    #[test]
    fn host_and_run_environments() {
        let remote = Machine::Remote(Remote {
            target: "deploy@node-a".parse().unwrap(),
            port: None,
            ssh_options: vec![],
        });
        let units = Units {
            stop: vec!["old.service".to_owned()],
            restart: vec!["a.service".to_owned(), "b.service".to_owned()],
            ..Units::default()
        };
        let pre = Context::Host {
            host: "node-a",
            machine: &remote,
            phase: Phase::Pre,
            action: Some(Action::Reboot),
            toplevel: "/nix/store/x-nixos-system-node-a",
            units: &units,
        };
        let expected: [(&str, &str); 8] = [
            ("SCRY_ACTION", "boot"),
            ("SCRY_HOST", "node-a"),
            ("SCRY_PHASE", "pre"),
            ("SCRY_REBOOT", "1"),
            ("SCRY_TARGET", "deploy@node-a"),
            ("SCRY_TOPLEVEL", "/nix/store/x-nixos-system-node-a"),
            ("SCRY_UNITS_RESTART", "a.service b.service"),
            ("SCRY_UNITS_STOP", "old.service"),
        ];
        assert_eq!(
            env_map(&pre).into_iter().collect::<Vec<_>>(),
            expected.map(|(k, v)| (k.to_owned(), v.to_owned()))
        );

        let check = Context::Host {
            host: "web-a",
            machine: &Machine::Local,
            phase: Phase::Check,
            action: None,
            toplevel: "/nix/store/x",
            units: &Units::default(),
        };
        let check = env_map(&check);
        assert!(!check.contains_key("SCRY_ACTION") && !check.contains_key("SCRY_REBOOT"));
        assert_eq!(check["SCRY_TARGET"], "");
        assert_eq!(check["SCRY_UNITS_STOP"], "");

        let switch = Context::Host {
            action: Some(Action::Switch),
            phase: Phase::Post,
            host: "web-a",
            machine: &Machine::Local,
            toplevel: "/nix/store/x",
            units: &Units::default(),
        };
        let switch = env_map(&switch);
        assert_eq!(
            (&*switch["SCRY_ACTION"], &*switch["SCRY_REBOOT"]),
            ("switch", "0")
        );

        let hosts = ["web-a".to_owned(), "node-a".to_owned()];
        let run = Context::Run {
            phase: Phase::Post,
            hosts: &hosts,
        };
        assert_eq!(
            env(&run),
            [
                ("SCRY_PHASE".to_owned(), "post".to_owned()),
                ("SCRY_HOSTS".to_owned(), "web-a node-a".to_owned()),
            ]
        );
    }

    fn run_context() -> Context<'static> {
        Context::Run {
            phase: Phase::Pre,
            hosts: &[],
        }
    }

    #[tokio::test]
    async fn streams_lines_and_returns_stdout() {
        let fake = Fake::new().rule(|m, c| {
            (*m == Machine::Local && c.program == "/hooks/bin/lock" && c.stdin.is_empty()).then(
                || {
                    let phase = &c.env.iter().find(|(k, _)| k == "SCRY_PHASE").unwrap().1;
                    let mut output = ok(format!("locked for {phase}\n"));
                    output.stderr = b"note\n".to_vec();
                    output
                },
            )
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stdout = run(
            &fake,
            &hook("/hooks/bin/lock"),
            &run_context(),
            Duration::from_secs(5),
            tx,
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"locked for pre\n");
        let mut lines = vec![];
        while let Ok(line) = rx.try_recv() {
            lines.push(line);
        }
        assert_eq!(lines, ["locked for pre", "note"]);
    }

    #[tokio::test]
    async fn failures_name_the_hook() {
        let fake = Fake::new()
            .on(
                Machine::Local,
                "/hooks/bin/drain",
                &[],
                exit(3, "warning: slow\ncannot drain node-a\n"),
            )
            .on(Machine::Local, "/hooks/bin/idle", &[], {
                let mut output = exit(1, "");
                output.stdout = b"3 builds running\n".to_vec();
                output
            })
            .on(Machine::Local, "/hooks/bin/mute", &[], exit(1, "\n"))
            .on(
                Machine::Local,
                "/hooks/bin/ready",
                &[],
                exit(1, "E1204 warning: API group list\nconnection refused\n\n"),
            );
        for (exe, error) in [
            (
                "/hooks/bin/drain",
                "`drain` failed (exit 3): cannot drain node-a",
            ),
            (
                "/hooks/bin/ready",
                "`ready` failed (exit 1): connection refused",
            ),
            (
                "/hooks/bin/idle",
                "`idle` failed (exit 1): 3 builds running",
            ),
            ("/hooks/bin/mute", "`mute` failed (exit 1): no output"),
        ] {
            let (tx, _) = tokio::sync::mpsc::unbounded_channel();
            let result = run(
                &fake,
                &hook(exe),
                &run_context(),
                Duration::from_secs(5),
                tx,
            )
            .await;
            assert_eq!(format!("{:#}", result.unwrap_err()), error);
        }
    }

    /// The fake plays a hook whose parent exported every variable of spec 15.6 and prints the
    /// names it sees.
    #[tokio::test]
    async fn variables_a_context_leaves_unset_are_unset() {
        let fake = Fake::new().rule(|_, c| {
            let mut seen: std::collections::BTreeSet<&str> = VARIABLES.into();
            for key in &c.env_remove {
                seen.remove(key.as_str());
            }
            seen.extend(c.env.iter().map(|(k, _)| k.as_str()));
            Some(ok(seen.into_iter().collect::<Vec<_>>().join(" ")))
        });
        let env_hook = hook("/hooks/bin/env");
        let seen = async |context: Context<'_>| {
            let (tx, _) = tokio::sync::mpsc::unbounded_channel();
            let stdout = run(&fake, &env_hook, &context, Duration::from_secs(5), tx).await;
            String::from_utf8(stdout.unwrap()).unwrap()
        };
        let check = Context::Host {
            host: "web-a",
            machine: &Machine::Local,
            phase: Phase::Check,
            action: None,
            toplevel: "/nix/store/x",
            units: &Units::default(),
        };
        assert_eq!(
            seen(check).await,
            "SCRY_HOST SCRY_PHASE SCRY_TARGET SCRY_TOPLEVEL SCRY_UNITS_RESTART SCRY_UNITS_STOP"
        );
        assert_eq!(seen(run_context()).await, "SCRY_HOSTS SCRY_PHASE");
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_fails_the_hook() {
        let fake = Fake::new().hang(|_, _| true);
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let error = run(
            &fake,
            &hook("/hooks/bin/wait"),
            &run_context(),
            Duration::from_secs(30),
            tx,
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "`wait`: timeout after 30 s");
    }
}
