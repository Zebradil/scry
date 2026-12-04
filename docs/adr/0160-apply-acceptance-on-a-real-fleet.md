# Acceptance check 11: apply mode on a real fleet

Spec 11.1 check 11, run on 2026-12-04 from the author's Mac (aarch64-darwin) against their colmena
hive of six NixOS hosts, with the user at the keyboard approving in the TUI. Host names here are
generic: `server` is the k3s server, `agent-a`, `agent-b` and `agent-c` are k3s agents, `builder`
is a standalone host, `laptop` was switched off. The hive's `scryRollout` puts `server` and the
three agents in group `k3s` (concurrency 1, server first, `k3s.service` critical) with a `pre`
hook that drains a host that reboots and a `post` hook that waits for the node's new boot ID and
Ready, then uncordons it; `agent-a` also marks its DNS service critical.

scry was commit 090095a of the apply integration branch, a release build. Each stage ran in tmux,
stderr also written to a file, so the progress log there is the plain log of 15.10.

## Stages

1. **Fixture fleet** (`SCRY_FIXTURE=1 scry colmena --apply`): approved and executed; exit 1, as
   the fixture's failing drain hook makes one host fail.
2. **Prepare only** (`scry colmena --apply`, quit at approval): every host prepared; `builder`
   `restarts`, `laptop` `offline`, the rest `config only`. Exit 0. The Mac cannot build the
   x86_64-linux closures itself, so this and the later stages ran with `--build-on-target`.
3. **One `config only` host**: `--on agent-c` failed in its `post` hook: the hook called `kubectl`
   without a context, and none was selected, so it dialled `localhost:8080`. Profile, activation
   and verification had succeeded; the failed hook failed the host and the run exited 1, as 15.9
   says. The policy was fixed to pin the cluster's context (it could otherwise reach any cluster in
   the kubeconfig), and `--on agent-b` then ran drain (a no-op without reboot), set profile,
   `switch`, verify, `k3s-ready`: `verified`, exit 0, 3 s.
4. **Full rollout** (whole hive): `builder` `switch` with unit restarts beside the group;
   `server` then `agent-a` `switch`, the second started only once the first was verified. All
   three `verified`, exit 0. The operator had not cycled the group's actions to `reboot`, so this
   run checked group order but not reboots.
5. **Reboots through the group** (`--on server,agent-a` after a marker file in `/etc` made both
   `config only` again; `o` set both to `reboot`; the summary read `apply 2 hosts (2 reboot)`):
   - `server`: cordoned and drained (10 pods evicted, 18 s), `boot`, reboot, down after 40 s, up
     after 15 s more, verified (new boot ID, `/run/booted-system`), `k3s-ready` saw the new boot
     and Ready, uncordoned: 84 s in all.
   - `agent-a` started when `server` ended: drained in 32 s, down after 36 s, up after 35 s,
     verified and uncordoned: 110 s.
   - Exit 0. The two outages (the k3s API, then the LAN resolver) did not overlap.

## Checked here, not on the fake seam

The inspection script and the root wrapper under real `sudo -n` on NixOS; real `dry-activate`
output with sops-nix lines skipped; `nix copy` riding the run's master; `systemd-run` activation
of `switch` and `boot` with the unit's output streamed into the log; `systemctl reboot` over a
master that dies with the host, the reset, and the reconnect; verification by boot ID; hooks with
real `kubectl` output, including a failing one.

## Not checked

A switch inhibitor or init-interface change, a host that never comes back, Ctrl-C during
execution, sudo-rs, IPv6 targets, and a reboot reason found by prepare (every reboot here was
chosen with `o`).

## Follow-ups

- A failed hook's message quotes its first stderr line; in stage 3 that was a `kubectl` warning,
  not the decisive "connection refused" line.
