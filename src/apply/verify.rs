//! Verification of an activated host (spec 15.9), in two round trips without root: the
//! planned toplevel is what the host runs or boots and a reboot changed the boot ID; then,
//! once the system has settled, no unit failed that had not failed at prepare. Readings: ADR
//! 0130.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};

use crate::apply::execute::{Host, PROFILE};
use crate::apply::types::Action;
use crate::exec::Exec;
use crate::source::success;
use crate::transport::script::Script;

/// Prints each argument resolved with `cd -P`, one line each, then the boot ID.
pub(super) const READ: Script = Script::new(
    r#"for p in "$@"; do cd -P "$p" && pwd -P || exit 1; done
cat /proc/sys/kernel/random/boot_id"#,
);

/// Prints the system state once it has settled, then a `::scry failed` line and the failed
/// units.
pub(super) const SETTLE: Script = Script::new(
    r#"systemctl is-system-running --wait
echo "::scry failed"
exec systemctl --failed --plain --no-legend --no-pager"#,
);

/// Verifies `host` after its action; the error is the first check that did not hold.
/// `settle` bounds the whole.
pub async fn verify(exec: &dyn Exec, host: &Host<'_>, settle: Duration) -> Result<()> {
    tokio::time::timeout(settle, checks(exec, host))
        .await
        .map_err(|_| anyhow!("settle: timeout after {} s", settle.as_secs()))?
}

async fn checks(exec: &dyn Exec, host: &Host<'_>) -> Result<()> {
    let links: &[&str] = match host.action {
        Action::Switch => &["/run/current-system"],
        Action::Boot => &[PROFILE],
        Action::Reboot => &["/run/booted-system", "/run/current-system"],
    };
    let read = READ.command(links.iter().copied());
    let stdout = success("sh", exec.run(host.machine, read).await?)?;
    let text = String::from_utf8_lossy(&stdout);
    let mut lines = text.lines().map(str::trim);
    for link in links {
        let resolved = lines.next().unwrap_or_default();
        if resolved != host.toplevel {
            bail!("{link} is {resolved}, not the planned toplevel");
        }
    }
    if host.action == Action::Reboot {
        let id = lines.next().unwrap_or_default();
        if id.is_empty() {
            bail!("no boot ID read on {}", host.machine);
        }
        if id == host.prepared.boot_id {
            bail!("the boot ID did not change");
        }
    }

    let stdout = success(
        "sh",
        exec.run(host.machine, SETTLE.command::<_, &str>([]))
            .await?,
    )?;
    let text = String::from_utf8_lossy(&stdout);
    let (state, failed) = text.split_once("::scry failed\n").unwrap_or((&text, ""));
    let state = state.trim();
    if !matches!(state, "running" | "degraded") {
        bail!("the system is {state}");
    }
    let new: Vec<&str> = failed
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|unit| !host.prepared.failed_units.iter().any(|f| f == unit))
        .collect();
    if !new.is_empty() {
        bail!("new failed units: {}", new.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::types::{Prepared, Units};
    use crate::exec::fake::{Fake, ok};
    use crate::transport::machine::{Machine, Remote};

    const NEW: &str = "/nix/store/4fz8bq3l0x9a0dvh7kcm2sb2hw5r1j6y-nixos-system-node-a-26.05.2";

    /// The rest of verification is pinned by the executor's scenarios.
    #[tokio::test]
    async fn a_reboot_without_a_boot_id_fails() {
        let machine = Machine::Remote(Remote {
            target: "root@node-a".parse().unwrap(),
            port: None,
            ssh_options: vec![],
        });
        let prepared = Prepared {
            pending: false,
            units: Units::default(),
            critical: Vec::new(),
            reboot: Vec::new(),
            facts: Vec::new(),
            boot_id: "3f1c9a52-6b0e-4d7a-9c21-8e5f0b7a2d64".to_owned(),
            failed_units: Vec::new(),
            local: false,
        };
        let host = Host {
            name: "node-a",
            machine: &machine,
            toplevel: NEW,
            action: Action::Reboot,
            prepared: &prepared,
        };
        let fake = Fake::new().rule(|_, c| {
            (c.args.get(1).map(String::as_str) == Some(READ.text()))
                .then(|| ok(format!("{NEW}\n{NEW}\n\n")))
        });
        let error = verify(&fake, &host, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "no boot ID read on root@node-a");
    }
}
