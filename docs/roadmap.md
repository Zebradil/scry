# Roadmap

Implementation plan for [`spec.md`](spec.md). This file is the hand-over point: whoever picks the work
up reads this file, [`handover.md`](handover.md), `GLOSSARY.md` and `docs/architecture.md`, then continues with the first milestone
that is not done.

## How the work runs

- An orchestrating agent runs one subagent per milestone, each in its own worktree under
  `.worktrees/` on a branch `wt/<yymmdd>-<HHMMSS>-<slug>`. Milestones without a dependency between
  them run in parallel.
- A milestone is done when `nix develop -c cargo test` and
  `nix develop -c cargo clippy --all-targets -- -D warnings` pass, a review subagent found no open
  defect against the spec, and the branch is merged into `main`. Merging into `main` needs no approval.
- Decisions taken while implementing go to `docs/adr/` as numbered ADRs (`NNNN-slug.md`).
- The user is asked only for real blockers: an ambiguity in the spec that changes behaviour, or a
  missing resource (a target machine, credentials).

## Milestones

| # | Scope | Spec | Depends on | Status |
|---|---|---|---|---|
| M0 | Scaffold: cargo crate, flake (package, clippy check, dev shell, treefmt), clap CLI with every flag, exit codes, `--version`, module skeleton, report types, `docs/architecture.md` | 4, 8.1, 11, 13 | — | done |
| M1 | Packages core: store names, `parseDrvName`, `compareVersions` with the git-revision rule, path-info JSON, sizes, package comparison | 7.1, 7.2 | M0 | done |
| M2 | Files core: listing parsing, level walk state, file statuses, binary detection, churn, unified diff, word highlight, reference pairing; Boot comparison | 5, 6.2, 7.3–7.5 | M0 | done |
| M3 | Report rendering: JSON, text, shared changes, colour; snapshot tests | 8.1–8.3, 8.5 | M1, M2 | done |
| M4 | Command seam (real and fake), ssh invocation, connection sharing, remote script wrapping, per-connection limit, kill on timeout | 6.1, 9, 11 | M0 | done |
| M5 | Fetch pipeline: probe, level listing, content fetch, references and small rebuilds; pipeline tests | 6.2, 6.3, 7.4 | M1, M2, M4 | done |
| M6 | Sources and run: selection, colmena, flake, paths, build step, revision mode, parallelism, cleanup, exit codes | 4.1–4.8, 6.3, 9 | M3, M5 | done |
| M7 | TUI: state, rendering, keys, filter, tree view, wrap, live status, OSC 52 | 8.4 | M3 | done |
| M8 | Fixture run mode, dynamic shell completions, README | 10, 11, 13 | M6, M7 | done |
| M9 | Acceptance checks on real machines, recorded as ADRs | 11.1 | all | done |
| M10 | Apply contract: spec 15 and the 6.1/14 changes, GLOSSARY, ADR 0080, module map, `apply::types`, submodule skeleton, `indicatif`; seam additions (`Command::env`, `run_lines`, `ssh_options`, `reset`) | 15 | — | done |
| M11 | Policy reader: `nix eval` of `scryRollout.<system>` with the hook transform, validation, missing output means defaults, hook builds | 15.5 | M10 | done |
| M12 | Prepare and impact: copy, root inspection, `dry-activate` reader, reboot reasons incl. switch inhibitors, failed-unit snapshot, critical units, check hooks; the hook runner shared with M15 | 15.3, 15.4, 15.6, 15.11 | M10 | done |
| M13 | Scheduler, pure: groups, concurrency, `after`, `--jobs`, unchosen hosts, failure propagation, order preview | 15.8, 15.9 | M10 | done |
| M14 | Progress output: event log `HH:MM:SS host step message`, indicatif bars, log only when not a terminal; snapshot tests | 15.10 | M10 | done |
| M15 | Executor and verification: per-host procedure, `systemd-run`, reboot wait and reconnect, verification, Ctrl-C semantics, on the M13 scheduler; stateful fake-seam scenarios | 15.8–15.11 | M12, M13 | done |
| M16 | TUI approval: checkbox and impact columns, Activation block, `o` actions, order preview line, armed `a` | 15.7 | M12, M13 | done |
| M17 | Wiring: `--apply` flag and its conflicts, run flow, exit codes, fixture apply scenarios, completions, README | 15.1, 15.2, 15.10, 11 | M11, M14–M16 | done |
| M18 | Acceptance on a real fleet, staged; recorded as an ADR with generic names | 11.1 check 11 | all, plus the fleet's policy | done |

Apply mode runs in waves: M11–M14 in parallel (the fleet's policy output is written alongside,
outside this repository), then M15 and M16, then M17, then M18 with the user present. Each
milestone numbers its ADRs from its own block: M11 0090, M12 0100, M13 0110, M14 0120, M15 0130,
M16 0140, M17 0150, M18 0160.

## Follow-ups (not in this plan)

Tracked as issues in the GitHub repository `zebradil/scry` (created 2026-11-13, public since
2026-11-14): #1 check 4 with builds on Linux, #2 check 8 with fish, #3 CI and binary cache,
#4 release-please, #5 licence, #6 nixpkgs pin, #7 TUI and completion on Linux.

## Log

- 2026-11-12: plan set. Project is personal; spec adjusted to drop employer assumptions.
- 2026-11-12: M0 merged (ADRs 0001–0006, `docs/architecture.md`). `flake.lock` pins an August
  nixpkgs-unstable: the current one has no cached rustfmt for aarch64-darwin and builds LLVM from
  source; held until the 2026-11-14 update below.
- 2026-11-12: `store::name::{store_name, parse_drv_name}` written on main ahead of wave 2, so M1
  and M2 share one split. Wave 2 (M1, M2, M4) started in parallel. Wave-2 agents number new ADRs
  from 0010 (M4) to avoid collisions; renumber on merge if needed.
- 2026-11-12: M1, M4, M2 merged after review rounds. M4's review corrected the spec: Nix splits
  `NIX_SSHOPTS` shell-style. M2's review moved links to `ls -ldn` and added newline detection to
  the listing script. `docs/handover.md` written: process, prompt shapes and notes per milestone.
- 2026-11-13: wave 3 (M3, M5) started.
- 2026-11-13: M5 and M7 merged after review rounds (ADRs 0030, 0031, 0040). M6 implemented and
  reviewed; review fixes and TUI wiring pending (ADRs 0050, 0051). Commits waited for the user's
  1Password approval from 05:20 to 08:30.
- 2026-11-13: M6 merged after three review rounds; the TUI is wired into the run. M8 implemented
  (ADRs 0060, 0061), in review.
- 2026-11-13: M8 merged after three review rounds (bash completion needed its own registration).
  M9 local checks pass (ADR 0070); SSH checks running against the user's hive.
- 2026-11-13: M9 merged: acceptance checks recorded in ADRs 0070 and 0071. Two fixes came out of
  them: home-manager follows three more entries, and ssh errors show ssh's last stderr line.
- 2026-11-14: nixpkgs-unstable updated to 2026-11-12 (Rust 1.99.1, #6). The whole toolchain
  comes from the cache on aarch64-darwin; clippy and rustfmt needed no source changes. Before a
  future `nix flake update`, run `nix build --dry-run` on the outputs and stop if it builds LLVM
  or rustc.
- 2026-11-14: repository made public. CI (#3) builds packages, checks and dev shells on
  x86_64-linux, aarch64-linux and aarch64-darwin through `zebradil/nix-ci` and pushes them to the
  Zebradil cache, the same setup as sito and znix.
- 2026-11-14: check 8 with fish as login shell passed against `daddy` (ADR 0072, issue #2).
- 2026-11-14: check 4 with builds and Ctrl-C during a build passed on `daddy` (ADR 0073, issue #1).
- 2026-12-03: apply mode planned (M10–M18). Privilege facts checked over SSH on five NixOS
  hosts and recorded in ADR 0080: passwordless `sudo -n`, the target user is a trusted Nix user,
  `dry-activate` needs root. Gaps settled with the user: Ctrl-C finishes started hosts, exit codes
  0/1/2, timeouts with policy override, an armed `a` confirm, a per-system policy with
  `lib.getExe` hooks, `nix copy --substitute-on-destination`, `sudo -n` only, a changed switch
  inhibitor is a reboot reason. M10 written in the main session: spec 15, `apply::types`.
- 2026-12-03: M10 review (PR #72) fixed before merge: seam additions for env, streamed lines, ssh
  options and reset; a run-level hook end event; hook installables per output with out-links;
  duplicate members and start-graph cycles rejected; `kernel-params` as a reboot reason; a
  `reboot pending` class; `a` waits for every prepare; the switch unit without `--collect`; reboot
  waits read the boot ID; root decided by `id -u` on the target, `sudo` under `LC_ALL=C`.
