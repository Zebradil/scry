//! Reads `switch-to-configuration dry-activate`'s stderr (spec 15.3). The line shapes are those
//! of nixpkgs' `switch-to-configuration-ng` (ADR 0100). Everything else on stderr is skipped: the
//! switch-inhibitor notice, `would NOT stop the following changed units`, user-unit and
//! swap-device lines, and activation scripts' own dry-run output (sops-nix prints some).

use crate::apply::types::Units;

/// The unit lists and the systemd restart, each list in the order printed.
pub fn units(stderr: &str) -> Units {
    let mut units = Units::default();
    for line in stderr.lines() {
        if line == "would restart systemd" {
            units.systemd_restart = true;
            continue;
        }
        let Some((verb, names)) = line
            .strip_prefix("would ")
            .and_then(|rest| rest.split_once(" the following units: "))
        else {
            continue;
        };
        let list = match verb {
            "stop" => &mut units.stop,
            "restart" => &mut units.restart,
            "reload" => &mut units.reload,
            "start" => &mut units.start,
            _ => continue,
        };
        list.extend(
            names
                .split(", ")
                .filter(|n| !n.is_empty())
                .map(str::to_owned),
        );
    }
    units
}

/// Why a failed `dry-activate` failed: its last `Error:` line (an `anyhow` error from `main`),
/// else its last non-empty line. The lines before an error are the switch-inhibitor notice and
/// activation scripts' output.
pub fn error(stderr: &str) -> String {
    let lines = || stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    lines()
        .rfind(|l| l.starts_with("Error:"))
        .or_else(|| lines().next_back())
        .unwrap_or("no output")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like a real run: the pre-switch check's notice, a sops-nix import, the order in
    /// which `switch-to-configuration-ng` prints, and lines that must not count.
    const STDERR: &str = "\
Not checking switch inhibitors (action = dry-activate)
would stop swap device: /dev/disk/by-label/swap
would stop the following units: old-agent.service, old-agent.timer
would NOT stop the following changed units: systemd-journald.service
would activate the configuration...
sops-install-secrets: Imported /etc/ssh/ssh_host_ed25519_key as age key with fingerprint age1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq
setting up /etc...
WARN: restarting or reloading systemd units from the activation script is deprecated and will be removed in NixOS 26.11.
would restart systemd
would reload the following units: dbus.service
would restart the following units: nginx.service, sshd.service
would start the following units: new-agent.service, new-agent.timer
would stop the following user units: app-agent.service
would NOT restart the following user units: app-shell.service
would start the following user units: app-new.service
";

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|&n| n.to_owned()).collect()
    }

    #[test]
    fn reads_every_verb_and_skips_the_rest() {
        let units = units(STDERR);
        assert_eq!(
            units.stop,
            strings(&["old-agent.service", "old-agent.timer"])
        );
        assert_eq!(units.reload, strings(&["dbus.service"]));
        assert_eq!(units.restart, strings(&["nginx.service", "sshd.service"]));
        assert_eq!(
            units.start,
            strings(&["new-agent.service", "new-agent.timer"])
        );
        assert!(units.systemd_restart);
    }

    #[test]
    fn nothing_to_do_is_empty() {
        let quiet = "Not checking switch inhibitors (action = dry-activate)\n\
                     would activate the configuration...\n\
                     setting up /etc...\n";
        assert!(units(quiet).is_empty());
        assert!(units("").is_empty());
    }

    #[test]
    fn error_line() {
        let failed = "Not checking switch inhibitors (action = dry-activate)\n\
                      sops-install-secrets: Imported a key\n\
                      Error: Failed to parse os-release\n\
                      \n\
                      Caused by:\n    No such file or directory (os error 2)\n";
        assert_eq!(error(failed), "Error: Failed to parse os-release");
        let not_root = "Error: switch-to-configuration must be run as the root user\n";
        assert_eq!(
            error(not_root),
            "Error: switch-to-configuration must be run as the root user"
        );
        let plain = "Not checking switch inhibitors (action = dry-activate)\n\
                     Could not acquire lock\n\n";
        assert_eq!(error(plain), "Could not acquire lock");
        assert_eq!(error(""), "no output");
    }
}
