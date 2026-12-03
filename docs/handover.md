# Hand-over

State of the implementation and how to continue it in a new session. Read with
[`roadmap.md`](roadmap.md) (milestones and status), [`architecture.md`](architecture.md) (module
ownership, seam, concurrency, errors, testing) and [`../GLOSSARY.md`](../GLOSSARY.md) (terms). The
spec is [`spec.md`](spec.md).

## Where things stand

### Apply mode (M10–M18), started 2026-12-03

- M10 is done in the main session with the user: spec 15 (and 2, 3, 4, 6.1, 8.4, 11, 12, 14),
  GLOSSARY terms, ADR 0080, the `apply` module map in `architecture.md`, `src/apply/types.rs`, an
  empty file per apply submodule (declared in `src/apply.rs`, so milestones never edit it),
  `indicatif` in `Cargo.toml`, and the seam additions apply needs (`Command::env`,
  `Exec::run_lines`, `Exec::ssh_options`, `Exec::reset`, `transport::ssh::join_nix_sshopts`), so
  no apply milestone edits `exec` or `transport`.
- Next: wave 1, M11–M14 in parallel, plus the fleet's `scryRollout` output in the fleet
  repository (its own worktree there; not tracked in this roadmap). Then wave 2 (M15, M16), wave
  3 (M17), and M18 with the user at the keyboard.
- Kickoff answers (2026-12-03): apply milestones land on the integration branch
  `wt/261203-184255-apply-mode`, each milestone branch merged with `--no-ff` so its commits stay;
  the user fast-forwards `main` to it when all are done (no per-milestone PRs). Every milestone
  gets a cursor-agent review (`cursor-agent -p --mode ask --trust --model gemini-4-neon-high`, run
  by the orchestrator in the milestone worktree) besides the Claude review subagent. Call the user
  only for real blockers. Opus; effort xhigh for M11, M12, M15, high otherwise. Committed records
  use generic host names. The fleet's `scryRollout` is a PR in znix, left open for the user.
- Wave 1 (2026-12-03): M13 and M14 reviewed (Claude and Gemini), fixed and merged into the
  integration branch; their worktrees are removed. znix PR #322 (`scryRollout`) is open for the
  user. M11 (`.worktrees/wt-261203-184255-m11-policy`): both reviews done, fix round sent
  (GC-root `path`-context hooks, `builtins.currentSystem` instead of `nix config show system`,
  non-string hooks, narrower missing-attribute match, offender paths for bad numbers, build
  stderr tail, tests). M12 (`.worktrees/wt-261203-184256-m12-prepare`): implemented; Claude
  review pending at the usage-limit pause; Gemini's findings, not yet sent to an implementer:
  1. medium: the inspection script uses `readlink` (outside 6.1/15.11's commands) with
     `2>/dev/null`; without it every link section is empty and reboot reasons vanish. Use
     `ls -ldn` parsed by `tree::parse_line`, or add `readlink` to 15.11 and fail when absent.
  2. medium: `prepare.rs:175` skips the copy when `new.location == machine.location()`; a
     remote host whose SSH alias is `local` matches a locally built side. Pass whether the new
     side lives on the target instead of comparing strings.
  3. medium: `systemctl --failed` errors are swallowed; prepare succeeds with no failed units.
     Capture its status (like `fetch::SCRIPT`'s `::scry failed`) and fail prepare.
  4. low: `sudo_refused` ignores the exit status; check `!output.success()`.
  5. low: hooks inherit `SCRY_*` from scry's environment where 15.6 leaves them unset; remove
     unused ones when spawning (needs an `env_remove` on `exec::Command`, or `env -u`).
  6. low: untested: group-then-host check-hook fact order, `timeouts.hook` precedence, a
     hanging pending-reboot read.
  Claude's M12 review (done; probes in the session scratchpad `probes-M12-claude/`):
  1. medium: init-interface change: `dry-activate` and `switch` exit 100 before any unit list
     (nixpkgs `main.rs:1863-1878`), `boot` exits 0 first. Reading: a reboot reason, `switch`
     withheld as for inhibitors; READ compares `init-interface-version` of
     `/run/current-system` and the new toplevel, prepare accepts exit 100 when they differ.
     Needs a `RebootReason` variant in `apply::types` (on the integration branch, between
     waves) and a 15.3/15.4 amendment. The orchestrator takes this reading unless the user objects.
  2. medium: same as Gemini 1 and 3: reads silence errors and record no status. Use
     `::scry failed <prog> <status>` frames as `fetch::SCRIPT` does, `[ -L ]`/`[ -e ]` for absence,
     and `fetch::split_failure`.
  3. low: offline matched by error prefix; add a test from a fake 255 through to `Offline`.
  4. low: `hook.rs:101-110`: a failing hook with no output prints nothing after the colon;
     fall back to `no output`.
  5. low: hook-timeout merge order untested (paused-clock test, group and host timeouts).
  6. low, plausible: sudo-rs refusal wording unverified (check in M18).
  7. low, plausible: `ssh-ng://::1` needs brackets for IPv6 targets.
  Shared helper before M15: move `impact::group` and the timeout merge (`prepare.rs:212-221`)
  into `apply::policy` as `group_of`, `host_timeouts`, `host_hooks`, once M11 is merged.
- Review runner: `cursor-review.sh <worktree> <milestone> "<sections>" <base>` in the session
  scratchpad wraps cursor-agent with the review brief; if the scratchpad is gone, rebuild it from
  the review steps below plus the model flag above.
- Subagents cannot SSH in auto mode: M12 and M15 are tested on the fake seam only. Every
  real-machine step belongs to M18, run from the main session as one reviewable script.
- ADR blocks: M11 0090, M12 0100, M13 0110, M14 0120, M15 0130, M16 0140, M17 0150, M18 0160.

### Review (M0–M9)

- Done and merged into `main`: M0–M9. The implementation plan is complete. Every milestone passed a review
  subagent, and the review findings were fixed before the merge. Commits are signed through
  1Password and need the user's in-person approval; when the user is away a commit fails with
  "1Password: failed to fill whole buffer". Never bypass signing: keep working uncommitted and
  commit once the user is back.
- M9's acceptance checks are recorded in ADRs 0070 (local: checks 3, 6, 9, part of 4) and 0071
  (over SSH against the user's colmena hive: checks 1, 2, 7, 8 for macOS, 10), 0072 (check 8 with
  fish as login shell) and 0073 (check 4 with builds and Ctrl-C during a build, on `daddy`).
- In auto mode the classifier blocks SSH commands from subagents ("Remote Shell Writes"); a script
  run from the main session was allowed. The user approves manually when blocked.
- ADRs: 0001–0006 (M0), 0010–0012 (M4), 0020 (M3), 0030–0031 (M5), 0040 (M7), 0050–0051 (M6),
  0060–0061 (M8), 0070–0073 (M9). The
  next ADR takes the next free number after the highest.
- Remote `origin` is the public repository `zebradil/scry`, with CI on every push and pull
  request; follow-ups are its issues #1–#7 (roadmap).

## How each milestone runs

The orchestrating session keeps its own context small: it never reads implementation code in full,
only reports, diff stats and test results.

1. Create a worktree from `main`, as the user's global instructions describe:
   `branch="wt/$(date +%y%m%d-%H%M%S)-<slug>"; git worktree add -b "$branch" ".worktrees/${branch//\//-}" main`.
2. Spawn one implementer subagent per milestone: `model: opus`; `effort: xhigh` for subtle
   milestones (M5, M6, M7), `high` otherwise (M3, M8). The user asked for quality over cost and
   allowed tuning the effort. The prompt carries:
   - the worktree path and branch, "do not touch main or other worktrees";
   - Conventional Commits, with the two trailer lines the session's system reminder gives;
   - what to read: `GLOSSARY.md`, `docs/architecture.md`, `docs/adr/*`, `src/report.rs`, and the
     spec sections by number (`rg -n '^#' docs/spec.md` finds them), never the whole spec unless
     needed;
   - toolchain: `nix develop -c cargo …` (the `cargo` on PATH outside the dev shell is a nightly);
     `rg`/`fd`, GNU `sed`, `nix shell nixpkgs#<pkg>`, never brew;
   - module ownership: edit only the milestone's modules; the smallest change to an M0 interface,
     reported, when truly needed;
   - the scope as a numbered list, with the hand-over notes below for that milestone;
   - done-when: `cargo test`, `cargo clippy --all-targets -- -D warnings`, `nix fmt` without a diff,
     all committed;
   - the final message: a word limit (200–250), no code; public API, deviations, spec ambiguities
     with section numbers, done-when results.
3. Gate: in the worktree, run `nix develop -c cargo test` and the clippy command; look at
   `git diff --stat main...HEAD`.
4. Spawn a review subagent (`model: opus`, `effort: high`, `xhigh` for subtle milestones). It
   reads the same docs and spec sections, checks a numbered list of the spec's rules for the area,
   may write throwaway probes under the session scratchpad but never edits the repository, never
   connects to another host, and reports at most 400–500 words: findings ranked by severity, each
   with `file:line`, a concrete failing input → wrong output, a one-line fix, and **confirmed** or
   **plausible**. Reviews so far found real defects every time; do not skip them.
5. Send the findings back to the implementer with `SendMessage` (it keeps its context, which is
   cheaper than a new agent). Accept a deviation when it is argued from the spec or an ADR.
6. Open a PR and squash-merge it (`gh pr merge --squash`) once CI passes; its title is the
   Conventional Commit release-please reads. Resolve `Cargo.toml`/`Cargo.lock` conflicts by hand,
   remove the worktree and the branch, and mark the milestone done in `roadmap.md`. Merging needs
   no approval from the user.
7. Ask the user only for real blockers.

## Notes for the next milestones

Collected from the reports and reviews so far; pass the relevant ones to each implementer.

### M3: rendering (spec 8.1–8.3, 8.5)

- `old_versions`/`new_versions` hold the full version sets in byte order; the renderer shows the
  set difference (7.2). When one side's difference is empty (`{1.0} -> {1.0, 2.0}`), 7.2 is silent:
  show the full sets on both sides.
- Lines carry `hash_only` (ADR 0006): such a pair is dimmed without bold. M2 also marks a missing
  newline at end of file on `Line`; print `\ No newline at end of file` after that line.
- Shared changes (8.2) compare hunks after `files::churn::normalize_hashes`.
- Fields beyond the spec are in ADR 0006, among them an optional `target` used in the header when
  `old` is `null`, and the JSON of shared Boot items.
- The TUI's detail pane shows an entry "as in 8.3" and `Y` copies the text output, so build the
  text renderer on a small line or styled-span model that M7 can reuse instead of duplicating
  alignment and labels.

### M5: fetch pipeline (spec 6.2, 6.3, 7.4)

- Inputs from M1: `store::pathinfo::parse` (three JSON shapes; Nix 2.35 prints a deprecation
  warning on stderr for `--json`, which must not count as a failure), and
  `packages::compare(old, new, toplevels) -> Comparison { packages, small_rebuilds }`.
- Inputs from M2: `tree::Walk::{toplevel, reference}` with `next_roots()`, `add_listing(bytes)`
  (once per chunk) and `tree()`; the listing script is a `Script` constant in `tree`, owned by M2;
  run it on absolute roots, skip roots that do not exist, never call `find` without roots, chunk
  below the argument limit. Then `files::compare::{to_fetch, compare, sort}` (call `sort` again
  after adding reference results), `files::refs`, and `boot::{Probe, compare}`.
- Inputs from M4: `exec::Exec`, `transport::script::Script` (refuses backslashes and single quotes
  at compile time), `exec::fake::Fake` (rules, computed answers from stdin, panics on an unmatched
  command, checks the quoting of every remote command). Pipeline tests assert on output, never on
  which command ran.
- Where both sides are on one machine, their commands share round trips (6.1). Respect the round
  trip budget of 6.1.

### M6 review findings (fix before merging M6)

Send these to an implementer (effort xhigh) working in the M6 worktree; it commits
each step if signing works, else leaves the changes uncommitted:

1. High, confirmed: `src/source/flake.rs:70-73`: `nix eval` writes `flake.lock` into the user's
   repository (and `git add -N` it) when the lock is missing or outdated, in deployed and revision
   mode, even with `--no-build` (4.4: nothing written outside the run's temp dir). Fix: pass
   `--no-write-lock-file` on every `nix` invocation that takes a flake reference (eval and build);
   check whether `colmena eval`/`build` on a flake hive can write the lock too, and record it.
2. Medium, confirmed: `src/run.rs:466-471` (flake) and `src/run.rs:309-314` (colmena): when the
   base revision has no flake or hive at that path (added after `REV`), every configuration fails
   with an error that leaks the temp path; 4.5 says configurations missing at base are
   `absent-at-base`, not failures. Fix: a base path without `flake.nix`/hive is an empty listing.
3. Low, plausible: `src/revision.rs:133-140`: Ctrl-C during `git worktree add` leaves the entry
   locked ("initializing"); `remove --force` and `prune` refuse a locked worktree. Fix:
   `git worktree remove --force --force`.
4. Tests (`tests/run.rs`): `--show-prefix` is always empty (line 229), so subdirectory flakes are
   untested (add a `sub/` case); the `--target` "not selected" warning on stderr is unchecked;
   fake rules assert on argv (lines 151, 184) against the "assert on output" rule: let rules
   return `None` instead.

Review evidence: synthetic git flake in a subdirectory with names `a.b`, `q"x`, `d$x`,
`user@host` (quoting correct), local `paths` generations, SIGINT during build and `nix eval`
(no child left, worktree and temp dir removed), usage errors, `--target` warning, broken pipe,
`--exit-code`. Not checked: real colmena, `SCRY_DEBUG`, `--jobs` bounds under load.

### M6: sources and run (spec 4.1–4.8, 6.3, 9)

- Children run in their own process groups (ADR 0012), so the terminal's Ctrl-C does not reach
  them: handle it with `tokio::signal::ctrl_c`, drop the run, then `Exec::shutdown`. Build children
  (`Stderr::Inherit`) stay in scry's foreground group.
- `exec::process::Process::from_env()` returns a `Result`: a bad `NIX_SSHOPTS` is fatal.
- The fake has no "hang" answer yet; M6 may add one to `exec::fake` for timeout tests.
- A fatal error under `--exit-code` exits 2 (M0 decision). Live events are finished
  `report::Configuration`s on an unbounded channel (architecture).
- `colmena` is not installed on this machine; `nix shell nixpkgs#colmena` provides it.

### M7: TUI (spec 8.4)

Implemented (see above). What M6 calls, from the author's report:

- `tui::run(header, names, events, options) -> Finished`: blocking, on the calling thread (M6
  picks the thread; `docs/architecture.md` says "its own thread": align the doc when merging);
  restores the terminal on every exit path, including panics.
- `tui::Options { expand_churn, color }` (`color` from `render::color_enabled`).
- `tui::Finished { all_finished, configurations }` (name order); pass `!all_finished` to
  `exit::Outcome::of_report` so quitting early counts unfinished configurations as failed.
- ADR 0040 records its readings: no reverse video (8.5 forbids backgrounds), so a `>` cursor
  column and a thick border on the focused pane; the KiB in the copy notice is the OSC 52 payload
  size; `nothing to copy yet` only for a configuration still fetching; `g`/`G` act on the detail
  pane; `l` from the list only focuses the detail pane.
- Unverified by its author: terminal restore after a real panic, OSC 52 outside tmux, colours by
  eye; the panic hook stays installed after `run` returns (harmless).

### Apply milestones (spec 15)

Give each implementer spec 15 in full (it is short), the GLOSSARY's apply terms, ADR 0080 and
`src/apply/types.rs`. A change to `apply::types` is a change to every milestone that uses it:
make it on `main`, between waves, and tell the running implementers.

- **M11 policy**: the transform is an `--apply` function in Nix that walks the policy and turns
  each hook string `s` into `{ exe = builtins.unsafeDiscardStringContext s; installables = …; }`,
  mapping `builtins.getContext s` per spec 15.5: `outputs` entries to `<drv>^<out>` each,
  `allOutputs` to `<drv>^*`, `path` entries to nothing. Test a `"${./x.sh}"` hook and a
  multi-output one. Hook builds get an out-link in the run's temporary directory. `<system>` comes from `nix config show system`.
  A missing output is recognised by `does not provide attribute` on stderr (as the flake listing
  does, ADR 0051). Validation errors of 15.5 each name the offender; test every one. `Group`
  defaults `concurrency` to 1 through serde; a 0 must still be rejected. Start-graph cycles
  include group member order (spec 15.5): test `after.<member> = [ "<its group>" ]` and a
  member after a later member.
- **M12 prepare and impact**: `dry-activate` prints on stderr. Real output starts with `Not
  checking switch inhibitors (action = dry-activate)` and `would activate the configuration...`
  and contains activation scripts' own lines (sops-nix): unknown lines are skipped. Line shapes:
  nixpkgs `pkgs/by-name/sw/switch-to-configuration-ng/src/main.rs`, `would <verb> the following
  units: a, b`; user-unit lines end in `user units:` and are skipped. `switch-to-configuration`
  refuses any action unless `geteuid() == 0`: the inspection script runs under `sudo -n sh -c`
  when the target user is not root; sudo's `a password is required` becomes `passwordless sudo
  required on <target>`. Switch inhibitors: compare keys present in both JSON files, as nixpkgs'
  `switchable-system.nix` does. `nix copy` runs locally with `Command::env` setting
  `NIX_SSHOPTS` to `join_nix_sshopts(exec.ssh_options(remote))`. Root steps go through the
  `id -u` wrapper of spec 15.11 (also for this machine). `no-changes` hosts get the
  pending-reboot read (spec 15.3 case 4). Hooks run with `Exec::run_lines`; their name is the
  executable's file name.
- **M13 scheduler**: pure, no tokio; a state machine the executor feeds with "host ended with
  outcome" and asks for "hosts to start now". The order preview is `apply::types::Preview`:
  lanes are connected parts of the start graph, layers its topological levels.
  Unchosen, unchanged, offline or unselected hosts never hold back an `after` edge.
- **M14 progress**: consumes `Event`s only. Snapshot the log without bars; bars only when stderr
  is a terminal and colour is on. indicatif's `MultiProgress::println` prints above the bars.
- **M15 executor**: `systemd-run` flags exactly as spec 15.8 lists (from `nixos-rebuild-ng`, minus
  `--collect`). After `systemctl reboot` (exit 255 is expected) the master is dead or hung: call
  `Exec::reset` before waiting for the host to come up and after each failed poll. A failed
  run-level `pre` hook blocks every host but still runs the run-level `post` hooks, with
  `Event::RunHookEnded` for each. The fake seam answers by stateless rules;
  reboot scenarios capture an `Arc<Mutex<…>>` in a rule for the boot ID and
  `/run/booted-system`.
- **M16 TUI**: the approval state comes beside the report, not inside it (ADR 0080). Space in
  the list toggles the checkbox only in apply mode; without `--apply` it keeps 8.4's meaning. `a`
  reads `still preparing` until every configuration's prepare has ended. The summary line renders
  `Preview` layers with ` → `, stages within a layer with ` + `.
- **M17 wiring**: README line "scry changes nothing on any machine" gains "without `--apply`".
  `--apply` conflicts are usage errors (exit 2); the terminal check covers stdin
  and stdout. Fixture fleet scenarios: a host that reboots, a group rolled one at a time, a
  failing hook, an offline host.

### M8 and M9

- M8: fixture run mode on the fake seam, dynamic completions, README; the flake has a marked spot
  for installing completions.
- M9 needs a NixOS target over SSH and a colmena hive from the user. Unverified so far, and only
  checkable there: ADR 0010's single-handshake and master clean-up claims (acceptance check 10),
  GNU `ls`/`find` output on a real Linux target, fish as login shell. This Mac (nix-darwin plus
  home-manager) covers acceptance check 3 locally.

## Usage limits

The user wants a hand-over written before the usage limit cuts the session off, not after: a
resumed session starts with cold caches. Claude Code's status line saves the limits to
`~/.config/personal-claude/state/rate-limits.json`
(`{t, rate_limits: {five_hour: {used_percentage, resets_at}, seven_day: …}}`, `resets_at` in Unix
seconds; it is `null` until the first status line refresh with data). Read it with
`jq -c '{age_s: (now - .t | floor), rate_limits}' ~/.config/personal-claude/state/rate-limits.json`
before starting any subagent and after every merge. From 80 % of the five-hour window: start no new
subagent, let running ones finish, write their results into this file instead of starting fix
rounds, then schedule a one-shot wake-up (`CronCreate`) a few minutes after `resets_at` and continue in the same session when it fires. This file stays the fallback if the session dies.

## Cautions

- Before committing a `nix flake update`, dry-run the outputs (`nix build --dry-run`) and stop
  if it builds LLVM or rustc from source (roadmap log, 2026-11-14).
- Never commit real store contents or hostnames; fixtures are synthetic (`web-a`,
  `cache.example`).
- Never read a subagent's output file; wait for its notification.

## Starting the new session

Paste into a new Claude Code session in the main checkout:

> Continue implementing scry apply mode. Read `docs/handover.md` and follow it: ask the kickoff
> questions, then orchestrate subagents per milestone, starting with wave 1 (M11–M14) and any
> in-flight branches listed there. Call me in only for real blockers.
