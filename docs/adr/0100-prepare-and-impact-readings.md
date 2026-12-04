# Prepare and impact: readings of the spec

Spec 15.3, 15.4, 15.6 and 15.11 leave some cases open. These readings fill them; the tests of
`apply::{dry_activate, impact, hook, prepare}` pin them.

## `dry-activate` output

The line shapes come from nixpkgs `pkgs/by-name/sw/switch-to-configuration-ng/src/main.rs` and
`nixos/modules/system/activation/switchable-system.nix` at revision
`619c39f6eac5d1ed6b8f073a9414baf7034b2356`, the nixpkgs this repository's flake locks
(2026-12-03). For `dry-activate`, `switch-to-configuration-ng` prints, all on stderr:

- `would stop swap device: <device>`, before the unit lists;
- `would stop the following units: <a>, <b>`, then `would NOT stop the following changed units:
  …`, then `would activate the configuration...` and the output of the toplevel's `dry-activate`
  script, then `would restart systemd`, then `would reload`, `would restart` and `would start the
  following units: …`. Each list is sorted case-insensitively and joined with `, `;
- a failure from `main` as `anyhow` prints it: `Error: <message>`, then `Caused by:` lines.

The per-user switch prints `would <verb> the following user units: …` (also `would NOT
restart`) in its own dry run, but at this revision the system `dry-activate` exits before it
starts the per-user switch, so these lines appear only if a later nixpkgs changes that.

The pre-switch check prints `Not checking switch inhibitors (action = dry-activate)` on its
stdout, inherited from `switch-to-configuration`. The reader takes `would <verb> the following
units: ` for exactly `stop`, `restart`, `reload` and `start`, and `would restart systemd`; every
other line, user-unit lines included, is skipped.

## One read script

The inspection and the pending-reboot read are one script, `prepare::READ`, with a `::scry
<name>` line before each section on stdout: the four link targets and `kernel-params` of
`/run/booted-system` and of the compared system, the boot ID, the failed units. For the
inspection it also reads `switch-inhibitors` and `init-interface-version` of
`/run/current-system` and the new toplevel, and ends by `exec`ing the new toplevel's
`switch-to-configuration dry-activate` with its stdout sent to stderr. So stdout holds only the
sections, stderr holds everything `dry-activate` printed, and the exit status is
`dry-activate`'s, in one round trip and one `sudo`. The pending-reboot read runs the same script
without root and without `dry-activate`, `/run/current-system` in place of the new toplevel.

The script uses only the commands 6.1 and 15.11 allow: a link target is read from `ls -ldn`
output with `tree::parse_line`, as the review's listings are; `[ -L ]` and `[ -e ]` tell an
absent entry, which is an empty section. A read that fails ends the script with `::scry failed
<program> <status>` and its stderr, as `fetch::SCRIPT` reports failures, and fails prepare
through `fetch::split_failure`: a silently empty section would invent or hide a reboot reason,
and an empty failed-unit list would let verification (15.9) report old failures as new.

The root wrapper of 15.11 is `prepare::as_root`, and sudo's refusal is `prepare::sudo_refused`,
for the executor's root steps too. On this machine the wrapper runs with scry's own `PATH`, as
every local command does (ADR 0011).

## Cases the spec leaves open

- **Offline**: the report keeps only a review error's text, so an ssh failure is recognised by
  spec 9's wording, `ssh <target>: …`, with the configuration's target. The review adds no
  context in front of it. A review `timeout` is `prepare failed` with its message.
- **Copy or not**: `prepare::Job` carries the machine the review found the new side on; the
  copy is skipped when that is the target itself (`buildOnTarget`, `--build-on-target`) or the
  configuration has no target. Machines are compared, not location strings, since an ssh alias
  may read `local`. The store URL brackets an IPv6 address (`ssh-ng://root@[fe80::1]`); whether
  Nix hands it to `ssh` without the brackets is unverified. `nix copy` takes
  `--extra-experimental-features nix-command` like every other `nix` call, and its error line is
  Nix's first `error:` line, as for evaluations.
- **sudo's refusal** counts only on a failed exit whose stderr says `sudo: a password is
  required`.
- **Timeouts**: `--timeout` bounds the pending-reboot read as well as the inspection; it is one
  round trip too, and a hung host would otherwise keep approval at `still preparing`. Both read
  `timeout after N s`. A hook's timeout reads `` `<name>`: timeout after N s ``; check hooks
  take the `hook` timeout merged host over group over run level over the default.
- **Boot ID**: prepare fails with `no boot ID read on <target>` when the boot ID is empty, since
  the reboot wait (15.8) compares against it.
- **Facts**: a check hook whose trimmed stdout is empty gives no fact; it passed, and an empty
  fact says nothing. During prepare the TUI owns the terminal, so a check hook's output lines
  go nowhere but into its fact.
- **A failed hook's line**: the last non-empty line of stderr, or of stdout when stderr is
  empty, since a hook may explain itself on stdout only. A script states its failure last;
  earlier lines are progress and tool warnings (ADR 0160: `kubectl`'s warnings came first):
  `` `idle` failed (exit 1): 3 builds running ``; `no output` when both are empty.
- **Hook environment**: every variable of 15.6 is removed from the hook's environment before
  its context's are added (`exec::Command::env_remove`), so a variable 15.6 leaves unset is not
  inherited from scry's own environment.
- **Per-host policy**: `apply::policy::{group_of, host_timeouts, host_hooks,
  host_critical_units}` merge a host's view of the policy for prepare and the executor.
- **Inhibitors** compare as JSON values. A file that is not a JSON object fails prepare, naming
  which one (`current` or `new`).
- **Critical units** of a host: those in `stop`, then `restart`, each once, then `systemd` for a
  systemd restart.

## Considered options

- **Reads and `dry-activate` as two round trips**: a second `sudo` and a second round trip per
  host, for nothing the sections cannot carry.
- **`dry-activate` output on stdout after the sections**: activation scripts print what they
  like, so a line of theirs could pass for a section.

## Consequences

- `switch-to-configuration` exits 100 before any dry-run line when the new
  `init-interface-version` differs from the current system's. Spec 15.3 now reads both files:
  when they differ, exit 100 is accepted, the host has no unit lists and gets the reboot reason
  `InitInterface`, which withholds `switch`. Exit 100 without that difference is a failure like
  any other.
- Not checked on a real host (the implementing session could not use SSH): the script under
  `sudo` on NixOS, including whether `sudo` keeps the `PATH` the preamble sets (it does unless
  `secure_path` is set), and real sops-nix lines. The acceptance run checks them.
