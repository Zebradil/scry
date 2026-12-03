# Apply wiring: readings of the spec

Spec 15.1, 15.2 and 15.10 leave some cases of how `--apply` runs open. These readings fill them;
`tests/apply.rs` pins them on the fixture fleet.

## Command line

- **`--base` and `--exit-code`** conflict through clap, which words the error and exits 2.
  **`--format text` and `--format json`** are checked by the run, since clap cannot make a flag
  conflict with one value of another; the message has clap's wording (`the argument '--apply'
  cannot be used with '--format json'`) and exits 2 too. `--format auto` given explicitly is
  allowed.
- **The format is checked before the terminal**, so a script that passes `--format json` learns
  that the combination is wrong rather than that it lacks a terminal.

## Policy

- **When**: right after the inventory listing (colmena's step 1, the flake's configuration
  listing), before the selection is evaluated and built. 15.2 puts it beside the inventory and
  before the build; reading it before the evaluations also fails an invalid policy fast. The hook
  build follows the read at once (ADR 0090). One line announces both: `scry: reading the rollout
  policy and building its hooks`.
- **Which flake for colmena**: the directory of the `flake.nix` that colmena's own upward search
  finds from the working directory (the search `check_lock` runs). A `hive.nix` found first is a
  hive without `flake.nix`: the default policy, without a `nix eval`.

## Prepare

- **In the review's task**: each configuration's task fetches it, sends it to the viewer, then
  prepares it and sends the impact, so a prepare result always follows its review. Fetch and
  prepare each have their own `--jobs` semaphore: a long `nix copy` holds no review back, and
  each phase stays within `--jobs` as 15.1 says.
- **Failed and unfetched configurations** (an evaluation error) go through prepare as well; its
  starting point turns the error into `offline` or `prepare failed` without a command, so the
  viewer never waits on `preparing…`.
- **The run keeps every impact it sent**, with the machine prepare used, and executes the
  chosen hosts from those. A chosen host without a prepared impact is a run error; the viewer
  never offers one.

## Exit codes and interrupts

- **Quitting at approval exits 0** whatever the review found, failed or unfinished
  configurations included: 15.10 says so without a condition, and nothing was applied. After
  execution only the chosen hosts and the run-level hooks decide the code; a review failure of a
  host not chosen does not.
- **A signal while the approval viewer is open** (`SIGTERM`, `SIGHUP`, or `SIGINT` from outside
  the terminal, since Ctrl-C there is a key) ends the run `interrupted`, exit 1, as in review.
  Ctrl-C or `q` in the viewer is the operator quitting: exit 0.
- **Signals are a channel** (`run::run`'s `interrupts`): one task holds the three listeners for
  the whole run, so no signal falls between two listeners, and execution gets the same receiver.
  A signal between the viewer's return and execution's start waits in the channel and counts as
  execution's first Ctrl-C.

## Test seams

- `run::Env::approver` swaps `tui::approve`, as `Env::viewer` swaps `tui::run`.
- `run::Env::log` opens the execution log: `run::log_to_stderr` (progress output with bars when
  stderr can show them), or a stand-in that captures the log as text.

## Fixture

The fixture fleet's hive is a flake (its upward search finds `flake.nix`), so `scry colmena
--apply` and `scry flake --apply` read the same policy: the group `web` (`web-a`, `web-b`,
`web-c`) rolled one host at a time with check, `pre` and `post` hooks, between run-level `lock`
and `unlock`. Every changed host has a new kernel and reboots by default; `web-b`'s `drain`
fails; `web-c` is offline. Each NixOS machine is a small state machine (profile, current and
booted system, boot count) that answers prepare, execution and verification by their argv's
shape. A reboot changes the boot ID at once, so the waits for down and up end on their first
poll.

## Considered options

- **One semaphore for fetch and prepare**: simpler, but a slow copy would delay the reviews of
  configurations still waiting.
- **A separate orchestration module under `apply`**: the wiring needs the run's plans, tasks and
  viewer handling, so it stays in `run`.
- **Exit 1 on quit when a review failed**, as without `--apply`: contradicts 15.10.
