# Executor and verification: readings of the spec

Spec 15.8, 15.9, 15.10 and 15.11 leave some cases of execution open. These readings fill them;
the scenario tests in `src/apply/execute/tests.rs` pin them.

## Shape

- **The interface** is `apply::execute::execute(exec, policy, hosts, jobs, interrupts,
  events)`. Each message on `interrupts` is one Ctrl-C (or `SIGTERM`, `SIGHUP`); the run turns
  its signals into messages. Events go to an unbounded channel that the progress output drains.
  It returns a `Summary`: every chosen host's outcome in plan order and the run-level hooks that
  failed; `Summary::success` is exit 0 (15.10).
- **Hosts run as futures in the executor's own task**, polled together, not spawned: the
  procedure borrows the policy and the seam, and a second Ctrl-C drops every running host at
  once, which kills its commands (ADR 0012).
- **The run id** in `scry-switch-<run id>` is the local time execution starts, as the log's
  timestamps are local. One name serves every target of the run.

## Events

- **`Step::Waiting` is not sent**: `Event::Started` already puts every bar in `waiting`
  (ADR 0120), and a line per held-back host would only repeat it.
- **Every chosen host gets exactly one `Event::Ended`.** A host blocked by a failure ends right
  after the failed host's own `Ended`, with `blocked by` the failed host (ADR 0110).
- **Activation output streams** into the log like hook output: `switch-to-configuration`'s lines
  (units restarted, activation scripts) come through `systemd-run --pipe` as `Event::Output`.

## Timeouts and polls

Every timeout reads `<key>: timeout after N s`, with the policy's own key (`activation`,
`rebootDown`, `rebootUp`, `settle`), so the operator knows which one to raise.

- **`activation`** bounds the profile change (`nix-env --set`) and the activation, each on its
  own. 15.8 bounds only the activation, but a hung connection would otherwise hold the profile
  step forever. The activation's timeout names its unit, which keeps running (15.10):
  `activation: timeout after N s (unit scry-switch-<id> keeps running)`.
- **`systemctl reboot`** is bounded by the poll bound, 5 s, and a timeout counts as sent, like
  an ssh failure: the host going down may hang the connection instead of closing it. In both
  cases the connection is reset before waiting for the host to go down, since a hung master
  would fail every poll, which reads as down. A reboot that was not sent after all reads the old
  boot ID until `rebootDown` fails the host with `rebootDown: timeout after N s (the reboot may
  not have been sent)`; after an exit 0 the suffix is left out.
- **Polls**: each poll is followed by a 5 s sleep. While waiting for the activation's unit after
  a dropped connection, the connection is reset once at the start and again after each failed
  poll, as in the wait for the host to come up: a master started while the network restarts can
  hang like one from before a reboot.
- **Waiting up**, a poll that reads the old boot ID is not a failed poll and does not reset the
  connection: the host answered.
- **`settle`** bounds the whole verification, both round trips, since only the second one waits
  for the system and a hung first one would otherwise hold the host.

## Verification

Two round trips without root, each failure worded as below and the first one reported:

1. `cd -P` on each link 15.9 names for the action, then the boot ID: `<link> is <path>, not the
   planned toplevel`; after a reboot, `no boot ID read on <target>` (as in prepare) or `the boot
   ID did not change`.
2. `systemctl is-system-running --wait`, then the failed units (`systemctl --failed --plain
   --no-legend --no-pager`, first column, as prepare reads them): `the system is <state>` unless
   `running` or `degraded`; `new failed units: <a>, <b>` for units not in prepare's snapshot.

Settling and failed units are checked after every action, `boot` included: a `boot` changes no
unit, so they pass unless something failed meanwhile, which the operator wants to know before the
next host goes.

## Failures

- **A failed `systemd-run`** reads `switch-to-configuration <action> failed: <last stderr
  line>`, or the exit status when stderr is empty; after a dropped connection it reads
  `switch-to-configuration <action> failed: Result=<result>` (15.8). Both end in `(unit
  scry-switch-<id>)`, the unit 15.8 leaves failed for the operator to inspect. Root steps refused
  by sudo read `passwordless sudo required on <target>` (`prepare::sudo_refused`); other failed
  root steps name the program and the first stderr line, as spec 9 words them.
- **Only `switch` polls its unit after a dropped connection.** Only a switch restarts the
  network, and a unit that never started reads like one collected after success
  (`LoadState=not-found`, `Result=success`). After `switch`, verification tells them apart:
  `/run/current-system` is the planned toplevel only if the switch ran. After `boot`, it checks
  only the profile, which the step before set, so an ssh failure fails the host:
  `ssh <target>: <line> (unit scry-switch-<id>)`.
- **A toplevel collected since prepare** (15.3) is found by `[ -e ]` in the same root call as
  `nix-env --set` and reads `<toplevel> is not in the store on <target>` (spec 9), not Nix's
  own wording.
- **`reboot` on this machine** is refused before anything runs, with `rebooting this machine
  would end the run`, though approval never offers it (15.1).

## Run-level hooks

- **`pre` stops at the first failure**: later `pre` hooks do not run, and every chosen host ends
  `blocked by <hook>`.
- **`post` hooks all run**, even after one fails: they clean up (an unlock), and one failing
  notification must not leave the fleet locked. Each failure counts against the run.

## Ctrl-C

- **Ctrl-C between two steps counts**: the queue is drained before each run-level hook and
  each round of starting hosts, so one that came while a hook or host ended in the same poll is
  not missed.
- **The first Ctrl-C** ends every host not yet started `interrupted` at once, so its bar goes
  away. `Outcome::Interrupted` reads "cut off by the second Ctrl-C", but no other outcome fits a
  host that never started; the summary would show such a host `interrupted` anyway (ADR 0120).
  A host the first Ctrl-C ended stays `interrupted` when a failure would block it later.
- **During the run-level `pre` hooks**, the first Ctrl-C lets the running hook finish and starts
  no further `pre` hook and no host; the `post` hooks run, as 15.8 says they must tolerate a run
  whose `pre` hooks did not all run. During `post` hooks it changes nothing but the log line.
- **The second Ctrl-C** kills what runs. A run-level hook it kills ends with the error
  `interrupted` and counts as failed: it did not exit 0, and an unlock that was cut off is what
  the operator must see in the summary. Hosts not yet ended end `interrupted`, in plan order;
  no further run-level hook starts.

## Considered options

- **One task per host** (`JoinSet`): needs owned copies of the policy, the hosts and an
  `Arc` seam, for no gain over polling the futures in place, since every step waits on I/O.
- **One verification round trip** (`is-system-running --wait` after the reads): a system that
  never settles would hide a wrong toplevel behind the `settle` timeout.
- **Never taking an unknown unit (`LoadState=not-found`) for success**: a transient unit that
  succeeded is collected once it ends, after `systemd-run --wait` lost its connection, so the
  dropped switch that 15.8 polls for would always fail. Whether systemd reports such a unit as
  `not-found` with `Result=success` is from systemd's documented behaviour, unverified on a host.
- **Leaving hosts not started without an `Ended` after the first Ctrl-C**: their bars would read
  `waiting` until the end, as if they might still start.
